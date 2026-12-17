//! Proactive CHKDSK: scans a volume when a file system error is reported on it, and scans every
//! fixed volume on a routine schedule. Only the read-only scan ever runs automatically. When a scan
//! would need a UAC prompt, a toast asks first instead of prompting out of nowhere.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use super::service::ChkdskService;
use super::{ChkdskMode, ScanTrigger};
use crate::drives::DriveSnapshot;
use crate::events::DiskEvent;
use crate::notify::NotificationService;
use crate::settings::SharedSettings;
use crate::state::StateStore;
use crate::time::{TICKS_PER_DAY, TICKS_PER_HOUR, UtcTime};
use crate::strings;

const AUTO_SCAN_COOLDOWN: i64 = 24 * TICKS_PER_HOUR;
const PROMPT_INTERVAL: i64 = 24 * TICKS_PER_HOUR;
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(10 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

type DriveSource = Arc<dyn Fn() -> Arc<DriveSnapshot> + Send + Sync>;

pub struct ProactiveService {
    settings: SharedSettings,
    state: Arc<StateStore>,
    chkdsk: Arc<ChkdskService>,
    notifier: Arc<NotificationService>,
    drives: DriveSource,
    routine_running: AtomicBool,
    stop: (Mutex<bool>, Condvar),
}

impl ProactiveService {
    pub fn new(settings: SharedSettings, state: Arc<StateStore>, chkdsk: Arc<ChkdskService>, notifier: Arc<NotificationService>, drives: DriveSource) -> Arc<Self> {
        Arc::new(ProactiveService { settings, state, chkdsk, notifier, drives, routine_running: AtomicBool::new(false), stop: (Mutex::new(false), Condvar::new()) })
    }

    /// Checks the routine schedule 10 minutes after start, then hourly.
    pub fn start(self: &Arc<Self>) {
        let service = self.clone();
        std::thread::Builder::new()
            .name("proactive".into())
            .spawn(move || {
                let mut wait = FIRST_CHECK_DELAY;
                loop {
                    let (lock, wake) = &service.stop;
                    let deadline = Instant::now() + wait;
                    let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*stopped && Instant::now() < deadline {
                        stopped = wake.wait_timeout(stopped, deadline.saturating_duration_since(Instant::now())).unwrap_or_else(|e| e.into_inner()).0;
                    }
                    if *stopped {
                        return;
                    }
                    drop(stopped);
                    service.check_routine();
                    wait = CHECK_INTERVAL;
                }
            })
            .ok();
    }

    pub fn stop(&self) {
        *self.stop.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.stop.1.notify_all();
    }

    fn routine_interval(&self) -> Option<i64> {
        match self.settings.read().map(|s| s.routine_scan.clone()).unwrap_or_default().as_str() {
            "Weekly" => Some(7 * TICKS_PER_DAY),
            "Monthly" => Some(30 * TICKS_PER_DAY),
            _ => None,
        }
    }

    /// When the next routine scan is due, or `None` if routine scans are off.
    pub fn next_routine_utc(&self) -> Option<UtcTime> {
        let interval = self.routine_interval()?;
        let last = self.state.read(|s| s.last_routine_scan_utc);
        Some(if last.is_min() { UtcTime::now() } else { last.add_ticks(interval) })
    }

    /// Called for every new event: starts or offers a scan after a file system error.
    pub fn on_event(&self, item: &DiskEvent) {
        let auto = self.settings.read().is_ok_and(|s| s.auto_scan_on_error);
        if !auto || !item.suggest_scan || item.rule_id.to_ascii_lowercase().starts_with("chkdsk:") {
            return;
        }
        let Some(volume) = item.volume.as_deref() else {
            return;
        };
        let drives = (self.drives)();
        let Some(volume) = drives.find_volume(Some(volume)).filter(|v| v.supports_online_scan()) else {
            return;
        };
        let letter = volume.letter.clone();
        let now = UtcTime::now();
        let due = self.state.update(|s| {
            let last = s.auto_scan_utc.get(&letter).copied();
            if last.is_none_or(|last| now.0 - last.0 >= AUTO_SCAN_COOLDOWN) {
                s.auto_scan_utc.insert(&letter, now);
                true
            } else {
                false
            }
        });
        if !due {
            return;
        }
        if self.chkdsk.can_run_without_prompt(ChkdskMode::Scan) {
            self.chkdsk.run_async(&letter, ChkdskMode::Scan, true, ScanTrigger::FileSystemError);
        } else {
            self.notifier.notify_scan_wanted(&letter, &strings::scan_wanted_reason(&item.title));
        }
    }

    /// Scans every fixed volume that supports the online scan, one after another, on a new thread.
    pub fn run_routine_async(self: &Arc<Self>, automatic: bool) {
        let service = self.clone();
        std::thread::Builder::new().name("routine-scan".into()).spawn(move || service.run_routine(automatic)).ok();
    }

    fn run_routine(&self, automatic: bool) {
        if self.routine_running.swap(true, Ordering::AcqRel) {
            return;
        }
        self.state.update(|s| s.last_routine_scan_utc = UtcTime::now());
        let drives = (self.drives)();
        for volume in drives.volumes.iter().filter(|v| v.supports_online_scan() && !v.removable) {
            let trigger = if automatic { ScanTrigger::Routine } else { ScanTrigger::User };
            let result = self.chkdsk.run(&volume.letter, ChkdskMode::Scan, automatic, trigger);
            if result.cancelled || result.error.is_some() {
                break; // the user stopped it or declined approval: do not prompt once per volume
            }
        }
        self.routine_running.store(false, Ordering::Release);
    }

    fn check_routine(self: &Arc<Self>) {
        let Some(interval) = self.routine_interval() else {
            return;
        };
        if self.chkdsk.is_running() {
            return;
        }
        let now = UtcTime::now();
        let (last_scan, last_prompt) = self.state.read(|s| (s.last_routine_scan_utc, s.last_routine_prompt_utc));
        if now.0 - last_scan.0 < interval {
            return;
        }
        // A scan reads the whole file system; leave it for when the machine is plugged in.
        let mut power: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { GetSystemPowerStatus(&mut power) } != 0 && power.ACLineStatus == 0 {
            return;
        }
        if self.chkdsk.can_run_without_prompt(ChkdskMode::Scan) {
            self.run_routine_async(true);
        } else if now.0 - last_prompt.0 >= PROMPT_INTERVAL {
            self.state.update(|s| s.last_routine_prompt_utc = now);
            self.notifier.notify_routine_scan_due();
        }
    }
}
