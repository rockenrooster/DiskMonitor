//! Everything Disk Monitor remembers between runs that is not a user setting: `state.json` in
//! the C# app's format, saved shortly after each change.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::chkdsk::ChkdskOutcome;
use crate::events::DiskEvent;
use crate::json::{self, CiMap, null_default};
use crate::time::UtcTime;
use crate::{errlog, paths};

/// Last known health counters of one drive, so only changes raise alerts.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DiskBaseline {
    pub reallocated: i64,
    pub pending: i64,
    pub uncorrectable: i64,
    pub crc_errors: i64,
    pub media_errors: i64,
    pub predict_failure: bool,
    pub critical_warning: i32,
    pub hot_alerted: bool,
    pub wear_alerted: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct VolumeBaseline {
    pub low_space_alerted: bool,
    pub dirty_alerted: bool,
}

/// Outcome of the most recent CHKDSK run on a volume.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ScanRecord {
    pub time_utc: UtcTime,
    #[serde(deserialize_with = "null_default")]
    pub mode: String,
    pub exit_code: i32,
    pub clean: bool,
    pub automatic: bool,
    #[serde(deserialize_with = "null_default")]
    pub summary: String,
    /// A `ChkdskOutcome` name; empty in records written before it existed.
    #[serde(deserialize_with = "null_default")]
    pub outcome: String,
}

impl ScanRecord {
    /// How the run ended. A record from before outcomes existed only says whether it was clean.
    pub fn outcome(&self) -> ChkdskOutcome {
        ChkdskOutcome::from_name(&self.outcome).unwrap_or(if self.clean { ChkdskOutcome::Clean } else { ChkdskOutcome::Problems })
    }

    /// True when CHKDSK looked at the file system; it did not when it could not run, or waits for a restart.
    pub fn checked(&self) -> bool {
        !matches!(self.outcome(), ChkdskOutcome::Failed | ChkdskOutcome::Scheduled)
    }
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PersistedState {
    /// Events at or before this moment count as read.
    pub read_up_to_utc: UtcTime,
    /// Individually read events newer than `read_up_to_utc`.
    #[serde(deserialize_with = "null_default", serialize_with = "sorted_set")]
    pub read_keys: HashSet<String>,
    /// Time of the newest event already processed; later ones were missed while not running.
    pub last_seen_utc: UtcTime,
    /// Alerts raised by Disk Monitor's own checks. They exist in no Windows log.
    #[serde(deserialize_with = "null_default")]
    pub health_events: Vec<DiskEvent>,
    #[serde(deserialize_with = "null_default")]
    pub disks: BTreeMap<String, DiskBaseline>,
    #[serde(deserialize_with = "null_default")]
    pub volumes: BTreeMap<String, VolumeBaseline>,
    pub scans: CiMap<ScanRecord>,
    #[serde(rename = "AutoScanUtc")]
    pub auto_scan_utc: CiMap<UtcTime>,
    pub last_routine_scan_utc: UtcTime,
    pub last_routine_prompt_utc: UtcTime,
    pub snooze_until_utc: UtcTime,
    pub update_notice_version: Option<String>,
    pub startup_hint_dismissed: bool,
    /// The one-time "still running in the notification area" balloon has been shown.
    pub tray_hint_shown: bool,
}

fn sorted_set<S: serde::Serializer>(set: &HashSet<String>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut keys: Vec<&String> = set.iter().collect();
    keys.sort();
    keys.serialize(serializer)
}

const SAVE_DELAY: Duration = Duration::from_millis(1500);

struct Shared {
    state: PersistedState,
    /// When the pending save is due; each change moves it 1.5 s past itself.
    due: Option<Instant>,
    stopped: bool,
}

/// Thread-safe owner of [`PersistedState`] that saves 1.5 s after the last change.
pub struct StateStore {
    inner: Arc<(Mutex<Shared>, Condvar)>,
    persist: bool,
}

impl StateStore {
    /// Loads the saved state. With `persist` false nothing is ever written back, for diagnostics
    /// and previews that must leave the real state untouched.
    pub fn load(persist: bool) -> StateStore {
        let state = match json::read::<PersistedState>(&paths::state_file()) {
            Ok(state) => state.unwrap_or_default(),
            Err(error) => {
                errlog::write("State load", &error);
                PersistedState::default()
            }
        };
        Self::with_state(state, persist)
    }

    pub fn with_state(state: PersistedState, persist: bool) -> StateStore {
        let inner = Arc::new((Mutex::new(Shared { state, due: None, stopped: false }), Condvar::new()));
        if persist {
            let saver = inner.clone();
            std::thread::Builder::new().name("state-save".into()).spawn(move || save_loop(&saver)).ok();
        }
        StateStore { inner, persist }
    }

    pub fn read<T>(&self, reader: impl FnOnce(&PersistedState) -> T) -> T {
        let shared = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        reader(&shared.state)
    }

    pub fn update<T>(&self, change: impl FnOnce(&mut PersistedState) -> T) -> T {
        self.update_if(|state| (change(state), true))
    }

    /// Like [`update`](Self::update) for a change that may turn out to be none: `change` also returns
    /// whether it was one, and only then the file is written again.
    pub fn update_if<T>(&self, change: impl FnOnce(&mut PersistedState) -> (T, bool)) -> T {
        let (lock, wake) = &*self.inner;
        let mut shared = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (result, changed) = change(&mut shared.state);
        if changed {
            shared.due = Some(Instant::now() + SAVE_DELAY); // without `persist` nobody acts on it
            wake.notify_all();
        }
        result
    }

    /// Whether there was a change to save since the last call.
    #[cfg(test)]
    pub fn take_unsaved_change(&self) -> bool {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner()).due.take().is_some()
    }

    /// Writes a pending change now.
    pub fn flush(&self) {
        if !self.persist {
            return;
        }
        let mut shared = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        if shared.due.is_some() && json::try_write(&paths::state_file(), &shared.state, "State save") {
            shared.due = None;
        }
    }
}

impl Drop for StateStore {
    fn drop(&mut self) {
        self.flush();
        let (lock, wake) = &*self.inner;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        wake.notify_all();
    }
}

fn save_loop(inner: &(Mutex<Shared>, Condvar)) {
    let (lock, wake) = inner;
    let mut shared = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !shared.stopped {
        match shared.due {
            None => shared = wake.wait(shared).unwrap_or_else(|e| e.into_inner()),
            Some(due) => {
                let now = Instant::now();
                if now >= due {
                    if json::try_write(&paths::state_file(), &shared.state, "State save") {
                        shared.due = None;
                    } else {
                        // Retry later rather than spin on a failing disk.
                        shared.due = Some(now + Duration::from_secs(30));
                    }
                } else {
                    shared = wake.wait_timeout(shared, due - now).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSHARP_FILE: &str = include_str!("../tests/fixtures/state.json");

    #[test]
    fn round_trips_the_csharp_file() {
        let state: PersistedState = serde_json::from_str(CSHARP_FILE).unwrap();
        assert!(!state.health_events.is_empty());
        assert!(state.scans.get("c:").is_some_and(|scan| scan.clean));
        assert!(state.last_routine_scan_utc.is_min());
        let written = serde_json::to_string_pretty(&state).unwrap();
        let mut original: serde_json::Value = serde_json::from_str(CSHARP_FILE).unwrap();
        let mut again: serde_json::Value = serde_json::from_str(&written).unwrap();
        // ReadKeys is a set: its order is not meaningful.
        for value in [&mut original, &mut again] {
            if let Some(keys) = value.get_mut("ReadKeys").and_then(|k| k.as_array_mut()) {
                keys.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
        }
        assert_eq!(original, again, "every field keeps its C# name and value");
    }

    #[test]
    fn only_a_change_is_saved() {
        let store = StateStore::with_state(PersistedState::default(), false);
        assert_eq!(store.update_if(|_| ("nothing new", false)), "nothing new");
        assert!(!store.take_unsaved_change());
        store.update_if(|s| (s.tray_hint_shown = true, true));
        assert!(store.take_unsaved_change());
        store.update(|s| s.tray_hint_shown = false);
        assert!(store.take_unsaved_change());
    }

    #[test]
    fn records_know_their_outcome() {
        let record = |clean: bool, outcome: &str| ScanRecord { clean, outcome: outcome.into(), ..Default::default() };
        // Written before outcomes were recorded.
        assert_eq!((record(true, "").outcome(), record(false, "").outcome()), (ChkdskOutcome::Clean, ChkdskOutcome::Problems));
        assert_eq!(record(true, "Fixed").outcome(), ChkdskOutcome::Fixed);
        assert!(record(true, "").checked() && record(false, "").checked() && record(false, "Problems").checked() && record(true, "Fixed").checked());
        assert!(!record(false, "Failed").checked() && !record(false, "Scheduled").checked());
    }

    #[test]
    fn null_collections_load_empty() {
        let state: PersistedState = serde_json::from_str(r#"{"ReadKeys":null,"HealthEvents":null,"Disks":null,"Scans":null}"#).unwrap();
        assert!(state.read_keys.is_empty() && state.health_events.is_empty() && state.scans.is_empty());
    }
}
