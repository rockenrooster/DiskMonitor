//! Owns every long-lived service and wires them together. One instance per process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crate::chkdsk::proactive::ProactiveService;
use crate::chkdsk::service::{ChkdskResult, ChkdskService};
use crate::drives::DriveSnapshot;
use crate::drives::monitor::DriveMonitor;
use crate::events::monitor::EventLogMonitor;
use crate::events::store::EventStore;
use crate::events::{DiskEvent, resolver, rules};
use crate::notify::{NotificationService, PostToUi};
use crate::settings::{AppSettings, SharedSettings};
use crate::state::{PersistedState, StateStore};
use crate::update::{UpdateService, Version};
use crate::{json, paths, strings, time};

/// Log name of injected test events; it names the source, it is not UI text.
pub const TEST_LOG: &str = "Test";

type WindowActive = Arc<dyn Fn() -> bool + Send + Sync>;
type ScanFinished = Arc<dyn Fn(ChkdskResult) + Send + Sync>;

pub struct AppServices {
    pub demo_mode: bool,
    pub settings: SharedSettings,
    pub state: Arc<StateStore>,
    pub events: Arc<EventStore>,
    pub drives: DriveMonitor,
    pub monitor: Arc<EventLogMonitor>,
    pub notifier: Arc<NotificationService>,
    pub chkdsk: Arc<ChkdskService>,
    pub proactive: Arc<ProactiveService>,
    pub updates: Arc<UpdateService>,
    post_to_ui: PostToUi,
    started: AtomicBool,
    /// Set by the UI: true while the main window is in front of the user. Read on background threads.
    is_window_active: Arc<Mutex<Option<WindowActive>>>,
    /// Called on the UI thread when a scan the user is watching finishes (an in-app toast).
    watched_scan_finished: Arc<Mutex<Option<ScanFinished>>>,
    settings_changed: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl AppServices {
    pub fn new(post_to_ui: PostToUi, demo_mode: bool) -> Arc<AppServices> {
        if !demo_mode {
            json::keep_damaged::<AppSettings>(&paths::settings_file());
            json::keep_damaged::<PersistedState>(&paths::state_file());
        }
        let settings: SharedSettings = Arc::new(RwLock::new(AppSettings::load()));
        let state = Arc::new(StateStore::load(!demo_mode));
        let events = Arc::new(EventStore::new(state.clone()));
        let drives = DriveMonitor::new(settings.clone(), state.clone(), events.clone());
        let notifier = Arc::new(NotificationService::new(settings.clone(), state.clone(), post_to_ui.clone()));
        notifier.set_enabled(!demo_mode);
        let drive_source = {
            let drives = drives.clone();
            move || drives.current()
        };
        let monitor = Arc::new(EventLogMonitor::new(settings.clone(), events.clone(), state.clone(), drive_source.clone()));
        let chkdsk = ChkdskService::new(settings.clone(), state.clone(), notifier.clone());
        let proactive = ProactiveService::new(settings.clone(), state.clone(), chkdsk.clone(), notifier.clone(), Arc::new(drive_source));
        let updates = Arc::new(UpdateService::new(Version::current()));
        let services = Arc::new(AppServices {
            demo_mode,
            settings,
            state,
            events,
            drives,
            monitor,
            notifier,
            chkdsk,
            proactive,
            updates,
            post_to_ui,
            started: AtomicBool::new(false),
            is_window_active: Arc::new(Mutex::new(None)),
            watched_scan_finished: Arc::new(Mutex::new(None)),
            settings_changed: Mutex::new(Vec::new()),
        });

        let on_new_event = {
            let notifier = services.notifier.clone();
            let proactive = services.proactive.clone();
            Arc::new(move |item: DiskEvent| {
                notifier.notify_event(&item);
                proactive.on_event(&item);
            })
        };
        {
            let handler = on_new_event.clone();
            services.monitor.on_event_arrived(move |item| handler(item));
        }
        {
            let notifier = services.notifier.clone();
            services.monitor.on_missed_events(move |missed, first_run| notifier.notify_missed(&missed, first_run));
        }
        {
            let handler = on_new_event.clone();
            services.drives.on_alert(move |item| handler(item));
        }
        {
            let drives = services.drives.clone();
            let notifier = services.notifier.clone();
            let settings = services.settings.clone();
            let active = services.is_window_active.clone();
            let watched = services.watched_scan_finished.clone();
            let post = services.post_to_ui.clone();
            services.chkdsk.on_completed(move |result| {
                drives.refresh_async(); // a repair can clear the dirty bit
                if result.cancelled || result.error.is_some() {
                    return;
                }
                // Scans the user is watching need no Windows toast; the shell shows an in-app one
                // instead. Background ones report problems, and clean results on request.
                let is_active = active.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let watching = !result.automatic && is_active.is_some_and(|f| f());
                if watching {
                    let watched = watched.clone();
                    let result = result.clone();
                    post(Box::new(move || {
                        let callback = watched.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(callback) = callback {
                            callback(result);
                        }
                    }));
                } else if !result.clean || !result.automatic || settings.read().is_ok_and(|s| s.notify_clean_scan) {
                    notifier.notify_scan_result(&result.volume, result.clean, &result.summary);
                }
            });
        }
        services
    }

    pub fn set_window_active_probe(&self, probe: impl Fn() -> bool + Send + Sync + 'static) {
        *self.is_window_active.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(probe));
    }

    pub fn on_watched_scan_finished(&self, callback: impl Fn(ChkdskResult) + Send + Sync + 'static) {
        *self.watched_scan_finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(callback));
    }

    /// True once the events of the past are in the list (demo data always is).
    pub fn history_loaded(&self) -> bool {
        self.demo_mode || self.monitor.has_loaded()
    }

    pub fn settings(&self) -> std::sync::RwLockReadGuard<'_, AppSettings> {
        self.settings.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn settings_mut(&self) -> std::sync::RwLockWriteGuard<'_, AppSettings> {
        self.settings.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Begins monitoring in the background: drives first, so events can be matched to them.
    pub fn start(self: &Arc<Self>) {
        if self.demo_mode || self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let services = self.clone();
        std::thread::Builder::new()
            .name("start".into())
            .spawn(move || {
                services.drives.refresh();
                services.drives.start_timer();
                services.monitor.start();
                services.proactive.start();
            })
            .ok();
    }

    /// After the PC wakes, drives may have changed: rescan after the hardware settles.
    pub fn on_resume(self: &Arc<Self>) {
        if self.demo_mode {
            return;
        }
        let drives = self.drives.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            drives.refresh();
        });
    }

    /// Called after settings are saved (C#'s SettingsChanged).
    pub fn on_settings_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.settings_changed.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    /// Persists settings and tells the UI. Demo mode never writes.
    pub fn save_settings(&self) {
        if !self.demo_mode {
            self.settings().try_save();
        }
        for callback in self.settings_changed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback();
        }
    }

    /// Saves, then re-reads history because what counts as an event (or its tier) changed.
    pub fn save_and_reload_events(&self) {
        self.save_settings();
        if !self.demo_mode {
            self.monitor.reload();
        }
    }

    /// Saves, then re-evaluates drive health with the new thresholds and interval.
    pub fn save_and_refresh_drives(&self) {
        self.save_settings();
        if !self.demo_mode {
            self.drives.apply_settings();
        }
    }

    /// Re-tiers or mutes a rule; `None` restores its built-in tier.
    pub fn set_rule_override(&self, rule_id: &str, value: Option<&str>) {
        {
            let mut settings = self.settings_mut();
            match value {
                Some(value) => settings.rule_overrides.insert(rule_id, value.to_string()),
                None => {
                    settings.rule_overrides.remove(rule_id);
                }
            }
        }
        self.save_and_reload_events();
    }

    /// Pushes a realistic sample event through the real pipeline. For development only (`--simulate`).
    pub fn inject_test_event(&self, kind: &str) {
        let rule_id = match kind.to_ascii_lowercase().as_str() {
            "critical" => "disk:7",
            "high" => "disk:51",
            "medium" => "disk:153",
            "low" => "ntfs:130",
            "logical" => "ntfs:55",
            _ => return,
        };
        let Some(rule) = rules::find(rule_id) else {
            return;
        };
        let drives: Arc<DriveSnapshot> = self.drives.current();
        let logical = rule_id == "ntfs:55";
        let volume = if logical { drives.volumes.iter().find(|v| v.is_system).or(drives.volumes.first()) } else { None };
        let disk = match volume {
            Some(v) if !v.disk_numbers.is_empty() => drives.find_disk(v.disk_numbers[0]),
            _ => drives.disks.first(),
        };
        let now = time::now();
        let tier = rules::resolve_tier(rule, &self.settings().rule_overrides).0.unwrap_or(rule.tier);
        let mut id_parts = rule.id.split(':');
        let provider = id_parts.next().unwrap_or_default().to_string();
        let item = DiskEvent {
            key: format!("test|{}", now.ticks()),
            time_utc: now,
            tier,
            kind: rule.kind,
            rule_id: rule.id.clone(),
            title: rule.title.clone(),
            message: strings::TEST_EVENT_MESSAGE.into(),
            explanation: rule.explanation.clone(),
            why_it_matters: rules::why_it_matters(rule).into(),
            advice: rule.advice.clone(),
            log: TEST_LOG.into(),
            // The rule id names the provider and event ("disk:7"), as a logged record would.
            provider,
            event_id: id_parts.next().and_then(|id| id.parse().ok()).unwrap_or(0),
            disk_number: disk.map(|d| d.number),
            volume: volume.map(|v| v.letter.clone()),
            device_text: resolver::describe(disk.map(|d| d.number), disk, volume.map(|v| v.letter.as_str())),
            suggest_scan: logical && volume.is_some(),
            ..Default::default()
        };
        // Such an event disappears at the next history reload, which is the intent.
        if self.events.add(item.clone()) {
            self.notifier.notify_event(&item);
            self.proactive.on_event(&item);
        }
    }

    /// Stops background work and saves; the process is about to exit.
    pub fn shutdown(&self) {
        self.proactive.stop();
        self.drives.stop();
        self.monitor.dispose();
        if !self.demo_mode {
            self.monitor.mark_seen(time::UtcTime::now());
            self.settings().try_save();
        }
        self.state.flush();
    }
}
