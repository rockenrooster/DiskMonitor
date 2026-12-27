//! Polls drive health on a timer and raises an alert when a drive's own counters get worse.
//! Counters are compared with the last values seen, so a long-standing condition alerts once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use super::{DriveSnapshot, PhysicalDisk, VolumeInfo, scanner};
use crate::events::store::EventStore;
use crate::events::{DiskEvent, resolver, rules};
use crate::settings::SharedSettings;
use crate::state::{DiskBaseline, PersistedState, StateStore, VolumeBaseline};
use crate::{strings, time};

const TEMPERATURE_HYSTERESIS_C: f64 = 5.0;
const LOW_SPACE_HYSTERESIS_PERCENT: f64 = 2.0;
const SMALLEST_VOLUME_FOR_SPACE_ALERTS: i64 = 8 * 1024 * 1024 * 1024;

/// Log and provider names of health-check events; they name the source, they are not UI text.
pub const HEALTH_LOG: &str = "Disk Monitor";
pub const HEALTH_PROVIDER: &str = "Health check";

type Callback = Box<dyn Fn() + Send + Sync>;
type AlertCallback = Box<dyn Fn(DiskEvent) + Send + Sync>;

struct Timer {
    /// Bumped to restart the countdown; `None` until started.
    generation: Option<u64>,
    stopped: bool,
}

struct Inner {
    settings: SharedSettings,
    state: Arc<StateStore>,
    store: Arc<EventStore>,
    current: RwLock<Arc<DriveSnapshot>>,
    refreshing: AtomicBool,
    scan_gate: Mutex<()>,
    timer: (Mutex<Timer>, Condvar),
    on_updated: Mutex<Vec<Callback>>,
    on_alert: Mutex<Option<AlertCallback>>,
}

#[derive(Clone)]
pub struct DriveMonitor {
    inner: Arc<Inner>,
}

impl DriveMonitor {
    pub fn new(settings: SharedSettings, state: Arc<StateStore>, store: Arc<EventStore>) -> Self {
        DriveMonitor {
            inner: Arc::new(Inner {
                settings,
                state,
                store,
                current: RwLock::new(Arc::new(DriveSnapshot::default())),
                refreshing: AtomicBool::new(false),
                scan_gate: Mutex::new(()),
                timer: (Mutex::new(Timer { generation: None, stopped: false }), Condvar::new()),
                on_updated: Mutex::new(Vec::new()),
                on_alert: Mutex::new(None),
            }),
        }
    }

    /// Called when a scan starts and after every scan, on a background thread.
    pub fn on_updated(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.inner.on_updated.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    /// A drive or volume condition got worse.
    pub fn on_alert(&self, callback: impl Fn(DiskEvent) + Send + Sync + 'static) {
        *self.inner.on_alert.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(callback));
    }

    pub fn current(&self) -> Arc<DriveSnapshot> {
        self.inner.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// True while a drive scan runs, so the Drives page can show that it is checking.
    pub fn is_refreshing(&self) -> bool {
        self.inner.refreshing.load(Ordering::Relaxed)
    }

    fn raise_updated(&self) {
        for callback in self.inner.on_updated.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback();
        }
    }

    /// Replaces the snapshot without scanning. Used by demo mode.
    pub fn set_snapshot(&self, snapshot: DriveSnapshot) {
        *self.inner.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snapshot);
        self.raise_updated();
    }

    /// Starts periodic polling. The first scan is expected to have been run already.
    pub fn start_timer(&self) {
        let (lock, wake) = &self.inner.timer;
        let mut timer = lock.lock().unwrap_or_else(|e| e.into_inner());
        if timer.generation.is_some() {
            return;
        }
        timer.generation = Some(0);
        drop(timer);
        wake.notify_all();
        let monitor = self.clone();
        std::thread::Builder::new().name("drive-timer".into()).spawn(move || monitor.timer_loop()).ok();
    }

    fn timer_loop(&self) {
        let (lock, wake) = &self.inner.timer;
        let mut timer = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let generation = timer.generation;
            let minutes = self.inner.settings.read().map_or(15, |s| s.health_interval_minutes).max(1);
            let due = Instant::now() + Duration::from_secs(minutes as u64 * 60);
            // Wait out the interval unless it is restarted or the monitor stops.
            loop {
                if timer.stopped {
                    return;
                }
                if timer.generation != generation {
                    break;
                }
                let now = Instant::now();
                if now >= due {
                    drop(timer);
                    self.refresh();
                    timer = lock.lock().unwrap_or_else(|e| e.into_inner());
                    break;
                }
                timer = wake.wait_timeout(timer, due - now).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }

    /// Applies a changed polling interval or threshold: restarts the countdown and scans now.
    pub fn apply_settings(&self) {
        {
            let (lock, wake) = &self.inner.timer;
            let mut timer = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(generation) = timer.generation.as_mut() {
                *generation += 1;
            }
            wake.notify_all();
        }
        self.refresh_async();
    }

    pub fn refresh_async(&self) {
        let monitor = self.clone();
        std::thread::Builder::new().name("drive-scan".into()).spawn(move || monitor.refresh()).ok();
    }

    /// Scans now, on the calling thread. Concurrent callers wait and share the result.
    pub fn refresh(&self) -> Arc<DriveSnapshot> {
        {
            let _gate = self.inner.scan_gate.lock().unwrap_or_else(|e| e.into_inner());
            self.inner.refreshing.store(true, Ordering::Relaxed);
            self.raise_updated();
            let warning = self.inner.settings.read().map_or(60, |s| s.temperature_warning_c);
            let snapshot = Arc::new(scanner::scan(warning, &self.current()));
            *self.inner.current.write().unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
            self.detect_alerts(&snapshot);
            self.inner.refreshing.store(false, Ordering::Relaxed);
        }
        self.raise_updated();
        self.current()
    }

    pub fn stop(&self) {
        let (lock, wake) = &self.inner.timer;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        wake.notify_all();
    }

    fn detect_alerts(&self, snapshot: &DriveSnapshot) {
        let mut alerts = Vec::new();
        self.inner.state.update_if(|state| {
            let before = (state.disks.clone(), state.volumes.clone());
            let keys: Vec<String> = snapshot.disks.iter().map(|d| d.key()).collect();
            for (disk, key) in snapshot.disks.iter().zip(&keys) {
                if disk.health_supported && !disk.asleep {
                    // A dock can report one serial number for both its drives. Sharing one set of
                    // counters, they would alert again at every poll.
                    let shared = keys.iter().filter(|k| *k == key).count() > 1;
                    let key = if shared { format!("{key}|#{}", disk.number) } else { key.clone() };
                    self.check_disk(disk, key, state, &mut alerts);
                }
            }
            for volume in &snapshot.volumes {
                self.check_volume(volume, snapshot, state, &mut alerts);
            }
            // Most polls find what the last one found: no reason to write the file.
            ((), before.0 != state.disks || before.1 != state.volumes)
        });
        for alert in alerts {
            if self.inner.store.add(alert.clone())
                && let Some(callback) = self.inner.on_alert.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            {
                callback(alert);
            }
        }
    }

    fn check_disk(&self, disk: &PhysicalDisk, key: String, state: &mut PersistedState, alerts: &mut Vec<DiskEvent>) {
        let first_sight = !state.disks.contains_key(&key);
        let baseline: &mut DiskBaseline = state.disks.entry(key).or_default();
        let name = disk.display_name();
        let mut existing = Vec::new();
        let mut counter = |value: Option<i64>, previous: &mut i64, rule_id: &str, counter: &str, report_existing: bool, alerts: &mut Vec<DiskEvent>| {
            let Some(current) = value else {
                return;
            };
            if first_sight {
                if current > 0 && report_existing {
                    existing.push(strings::alert_existing_part(counter, current));
                }
            } else if current > *previous {
                self.add_alert(alerts, rule_id, strings::alert_counter_rose(counter, &name, *previous, current), Some(disk), None);
            }
            *previous = current;
        };
        counter(disk.reallocated, &mut baseline.reallocated, "smart:reallocated", strings::COUNTER_REALLOCATED, true, alerts);
        counter(disk.pending, &mut baseline.pending, "smart:pending", strings::COUNTER_PENDING, true, alerts);
        counter(disk.uncorrectable, &mut baseline.uncorrectable, "smart:uncorrectable", strings::COUNTER_UNCORRECTABLE, true, alerts);
        counter(disk.media_errors, &mut baseline.media_errors, "nvme:media", strings::COUNTER_MEDIA_ERRORS, true, alerts);
        counter(disk.crc_errors, &mut baseline.crc_errors, "smart:crc", strings::COUNTER_CRC_ERRORS, false, alerts);
        if !existing.is_empty() {
            self.add_alert(alerts, "smart:existing", strings::alert_existing(&name, &existing), Some(disk), None);
        }

        let predicted = disk.predict_failure == Some(true);
        if predicted && !baseline.predict_failure {
            self.add_alert(alerts, "smart:predict", strings::alert_predict(&name), Some(disk), None);
        }
        baseline.predict_failure = predicted;

        let warning = disk.nvme_critical_warning.unwrap_or(0) as i32 & 0x1D; // every flag except the temperature one
        let new_flags = warning & !baseline.critical_warning;
        if new_flags != 0 {
            self.add_alert(alerts, "nvme:critical", strings::alert_nvme(&name, &describe_warning_flags(new_flags)), Some(disk), None);
        }
        baseline.critical_warning = warning;

        if let Some(life) = disk.life_remaining_percent {
            if life <= 10 && !baseline.wear_alerted {
                self.add_alert(alerts, "health:wear", strings::alert_wear(&name, life), Some(disk), None);
                baseline.wear_alerted = true;
            } else if life > 10 {
                baseline.wear_alerted = false;
            }
        }

        if let Some(temperature) = disk.temperature_c {
            let threshold = self.inner.settings.read().map_or(60, |s| s.temperature_warning_c);
            if temperature >= threshold as f64 && !baseline.hot_alerted {
                self.add_alert(alerts, "health:temperature", strings::alert_hot(&name, temperature, threshold), Some(disk), None);
                baseline.hot_alerted = true;
            } else if temperature <= threshold as f64 - TEMPERATURE_HYSTERESIS_C {
                baseline.hot_alerted = false;
            }
        }
    }

    fn check_volume(&self, volume: &VolumeInfo, snapshot: &DriveSnapshot, state: &mut PersistedState, alerts: &mut Vec<DiskEvent>) {
        let key = if volume.guid_path.is_empty() { volume.letter.clone() } else { volume.guid_path.clone() };
        let baseline: &mut VolumeBaseline = state.volumes.entry(key).or_default();
        let disk = if volume.disk_numbers.len() == 1 { snapshot.find_disk(volume.disk_numbers[0]) } else { None };

        if volume.dirty == Some(true) && !baseline.dirty_alerted {
            self.add_alert(alerts, "volume:dirty", strings::alert_dirty(&volume.display_name()), disk, Some(volume));
            baseline.dirty_alerted = true;
        } else if volume.dirty == Some(false) {
            baseline.dirty_alerted = false;
        }

        let threshold = self.inner.settings.read().map_or(5, |s| s.low_space_percent) as f64;
        let eligible = threshold > 0.0 && !volume.removable && volume.total_bytes >= SMALLEST_VOLUME_FOR_SPACE_ALERTS;
        if eligible && volume.free_percent() < threshold && !baseline.low_space_alerted {
            let message = strings::alert_low_space(&volume.display_name(), volume.free_bytes, volume.total_bytes, volume.free_percent());
            self.add_alert(alerts, "volume:space", message, disk, Some(volume));
            baseline.low_space_alerted = true;
        } else if !eligible || volume.free_percent() >= threshold + LOW_SPACE_HYSTERESIS_PERCENT {
            baseline.low_space_alerted = false;
        }
    }

    fn add_alert(&self, alerts: &mut Vec<DiskEvent>, rule_id: &str, message: String, disk: Option<&PhysicalDisk>, volume: Option<&VolumeInfo>) {
        let Some(rule) = rules::find(rule_id) else {
            return;
        };
        let tier = {
            let settings = self.inner.settings.read().unwrap_or_else(|e| e.into_inner());
            rules::resolve_tier(rule, &settings.rule_overrides).0
        };
        let Some(tier) = tier else {
            return;
        };
        alerts.push(build_alert(rule, tier, message, disk, volume, time::now()));
    }
}

/// A health-check event, as the C# app built it (the key and texts are unchanged).
pub fn build_alert(rule: &rules::EventRule, tier: crate::events::Tier, message: String, disk: Option<&PhysicalDisk>, volume: Option<&VolumeInfo>, now: time::UtcTime) -> DiskEvent {
    let disk_number = disk.map(|d| d.number);
    let subject = disk.map(|d| d.key()).or_else(|| volume.map(|v| v.letter.clone())).unwrap_or_default();
    let letter = volume.map(|v| v.letter.clone());
    DiskEvent {
        key: format!("health|{}|{subject}|{}", rule.id, now.ticks()),
        time_utc: now,
        tier,
        kind: rule.kind,
        rule_id: rule.id.clone(),
        title: rule.title.clone(),
        message,
        explanation: rule.explanation.clone(),
        why_it_matters: rules::why_it_matters(rule).to_string(),
        advice: rule.advice.clone(),
        log: HEALTH_LOG.into(),
        provider: HEALTH_PROVIDER.into(),
        disk_number,
        device_text: resolver::describe(disk_number, disk, letter.as_deref()),
        suggest_scan: rule.suggest_scan && volume.is_some(),
        volume: letter,
        synthetic: true,
        ..Default::default()
    }
}

fn describe_warning_flags(flags: i32) -> Vec<&'static str> {
    let mut texts = Vec::new();
    if flags & 0x01 != 0 {
        texts.push(strings::FLAG_SPARE);
    }
    if flags & 0x04 != 0 {
        texts.push(strings::FLAG_RELIABILITY);
    }
    if flags & 0x08 != 0 {
        texts.push(strings::FLAG_READ_ONLY);
    }
    if flags & 0x10 != 0 {
        texts.push(strings::FLAG_BACKUP);
    }
    texts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;
    use crate::state::PersistedState;

    #[test]
    fn drives_with_the_same_identity_alert_once() {
        let state = Arc::new(StateStore::with_state(PersistedState::default(), false));
        let store = Arc::new(EventStore::new(state.clone()));
        let monitor = DriveMonitor::new(Arc::new(RwLock::new(AppSettings::default())), state.clone(), store.clone());
        let bay = |number: i32, reallocated: i64| PhysicalDisk { number, model: "Dock".into(), serial: "0123".into(), health_supported: true, reallocated: Some(reallocated), ..Default::default() };
        for _ in 0..3 {
            monitor.detect_alerts(&DriveSnapshot { disks: vec![bay(3, 5), bay(4, 0)], ..Default::default() });
        }
        assert_eq!(store.snapshot().iter().map(|e| (e.rule_id.as_str(), e.disk_number)).collect::<Vec<_>>(), [("smart:existing", Some(3))]);
        monitor.detect_alerts(&DriveSnapshot { disks: vec![bay(3, 5), bay(4, 1)], ..Default::default() });
        assert_eq!(store.snapshot().iter().filter(|e| e.rule_id == "smart:reallocated").map(|e| e.disk_number).collect::<Vec<_>>(), [Some(4)]);
        assert_eq!(state.read(|s| s.disks.keys().cloned().collect::<Vec<_>>()), ["Dock|0123|#3", "Dock|0123|#4"]);
    }

    #[test]
    fn a_poll_that_finds_nothing_new_writes_nothing() {
        let state = Arc::new(StateStore::with_state(PersistedState::default(), false));
        let store = Arc::new(EventStore::new(state.clone()));
        let monitor = DriveMonitor::new(Arc::new(RwLock::new(AppSettings::default())), state.clone(), store);
        let poll = |temperature: f64, crc_errors: i64| {
            let disk = PhysicalDisk { model: "Example".into(), serial: "S1".into(), health_supported: true, temperature_c: Some(temperature), crc_errors: Some(crc_errors), ..Default::default() };
            let volume = VolumeInfo { letter: "C:".into(), total_bytes: 100 << 30, free_bytes: 50 << 30, ..Default::default() };
            monitor.detect_alerts(&DriveSnapshot { disks: vec![disk], volumes: vec![volume], ..Default::default() });
            state.take_unsaved_change()
        };
        assert!(poll(40.0, 0), "a drive seen for the first time");
        assert!(!poll(41.0, 0) && !poll(39.0, 0));
        assert!(poll(39.0, 1), "a counter rose");
    }

    #[test]
    fn counters_alert_once_on_change() {
        let state = Arc::new(StateStore::with_state(PersistedState::default(), false));
        let store = Arc::new(EventStore::new(state.clone()));
        let monitor = DriveMonitor::new(Arc::new(RwLock::new(AppSettings::default())), state.clone(), store.clone());
        let disk = |reallocated: i64, temperature: f64| PhysicalDisk {
            number: 1,
            model: "Example".into(),
            serial: "S1".into(),
            health_supported: true,
            reallocated: Some(reallocated),
            temperature_c: Some(temperature),
            ..Default::default()
        };
        let snapshot = |d: PhysicalDisk| DriveSnapshot { disks: vec![d], ..Default::default() };
        monitor.detect_alerts(&snapshot(disk(2, 40.0)));
        let first: Vec<String> = store.snapshot().iter().map(|e| e.rule_id.clone()).collect();
        assert_eq!(first, ["smart:existing"]);
        assert_eq!(store.snapshot()[0].message, "Example already reports reallocated sectors: 2.");
        monitor.detect_alerts(&snapshot(disk(2, 61.0)));
        monitor.detect_alerts(&snapshot(disk(5, 62.0)));
        let rules: Vec<String> = store.snapshot().iter().map(|e| e.rule_id.clone()).collect();
        assert!(rules.contains(&"health:temperature".to_string()) && rules.contains(&"smart:reallocated".to_string()));
        assert_eq!(rules.iter().filter(|r| *r == "health:temperature").count(), 1, "hot alerts once until it cools");
        assert!(state.read(|s| s.disks.get("Example|S1").is_some_and(|b| b.reallocated == 5 && b.hot_alerted)));
    }
}
