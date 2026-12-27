//! The in-memory list of disk events, newest first, plus which of them the user has read.
//! Safe to use from any thread; change callbacks run on the thread that made the change.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::{DiskEvent, Tier};
use crate::state::StateStore;
use crate::time::UtcTime;

const MAX_EVENTS: usize = 50_000;

/// A shared, immutable event. Snapshots hand out these, so copying the list copies pointers.
pub type EventRef = Arc<DiskEvent>;

/// Which events are read at one moment: a cheap copy, to ask about many events without locking the
/// store for each, and to undo "Mark as read" exactly.
#[derive(Clone, Debug, Default)]
pub struct ReadState {
    pub read_up_to_utc: UtcTime,
    pub read_keys: Arc<HashSet<String>>,
}

impl ReadState {
    pub fn is_unread(&self, item: &DiskEvent) -> bool {
        item.time_utc > self.read_up_to_utc && !self.read_keys.contains(&item.key)
    }
}

/// Unread counts per tier at one moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct UnreadSummary {
    pub critical: i64,
    pub high: i64,
    pub medium: i64,
    pub low: i64,
}

impl UnreadSummary {
    pub fn total(&self) -> i64 {
        self.critical + self.high + self.medium + self.low
    }

    pub fn highest(&self) -> Option<Tier> {
        if self.critical > 0 {
            Some(Tier::Critical)
        } else if self.high > 0 {
            Some(Tier::High)
        } else if self.medium > 0 {
            Some(Tier::Medium)
        } else if self.low > 0 {
            Some(Tier::Low)
        } else {
            None
        }
    }

    pub fn for_tier(&self, tier: Tier) -> i64 {
        match tier {
            Tier::Critical => self.critical,
            Tier::High => self.high,
            Tier::Medium => self.medium,
            Tier::Low => self.low,
        }
    }
}

struct Inner {
    keys: HashSet<String>,
    read: ReadState,
    events: Vec<EventRef>,
    snapshot: Option<Arc<Vec<EventRef>>>,
}

type Callback = Box<dyn Fn() + Send + Sync>;

pub struct EventStore {
    state: Arc<StateStore>,
    inner: Mutex<Inner>,
    changed: Mutex<Vec<Callback>>,
}

/// The moment of an event, which is the last part of its key.
fn time_in_key(key: &str) -> Option<UtcTime> {
    key.rsplit('|').next()?.parse().ok().map(UtcTime)
}

fn newest_first(left: &DiskEvent, right: &DiskEvent) -> std::cmp::Ordering {
    right.time_utc.cmp(&left.time_utc).then_with(|| right.key.cmp(&left.key))
}

impl EventStore {
    pub fn new(state: Arc<StateStore>) -> EventStore {
        let (read_up_to_utc, read_keys, health) = state.read(|s| (s.read_up_to_utc, s.read_keys.clone(), s.health_events.clone()));
        let mut keys = HashSet::new();
        let mut events: Vec<EventRef> = Vec::new();
        for event in health {
            if keys.insert(event.key.clone()) {
                events.push(Arc::new(event));
            }
        }
        events.sort_by(|a, b| newest_first(a, b));
        EventStore {
            state,
            inner: Mutex::new(Inner { keys, read: ReadState { read_up_to_utc, read_keys: Arc::new(read_keys) }, events, snapshot: None }),
            changed: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called after the list or the read state changes.
    pub fn on_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.changed.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    fn raise_changed(&self) {
        for callback in self.changed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback();
        }
    }

    /// All events, newest first. The returned list is never mutated.
    pub fn snapshot(&self) -> Arc<Vec<EventRef>> {
        let mut inner = self.lock();
        if inner.snapshot.is_none() {
            inner.snapshot = Some(Arc::new(inner.events.clone()));
        }
        inner.snapshot.clone().unwrap_or_default()
    }

    /// Swaps in a fresh read of the Windows logs, keeping the alerts Disk Monitor raised itself.
    /// `before` is the list as it was when that read began: what the logs delivered since then stays,
    /// as the read may have missed it.
    pub fn replace_log_events(&self, log_events: Vec<DiskEvent>, oldest_kept_utc: UtcTime, before: &[EventRef]) {
        let before: HashSet<*const DiskEvent> = before.iter().map(Arc::as_ptr).collect();
        let fresh: HashSet<&str> = log_events.iter().map(|e| e.key.as_str()).collect();
        let stays = |e: &EventRef| {
            if e.synthetic { e.time_utc >= oldest_kept_utc } else { !before.contains(&Arc::as_ptr(e)) && !fresh.contains(e.key.as_str()) }
        };
        let read_keys = {
            let mut inner = self.lock();
            let mut merged: Vec<EventRef> = inner.events.iter().filter(|e| stays(e)).cloned().collect();
            inner.keys.clear();
            for kept in &merged {
                inner.keys.insert(kept.key.clone());
            }
            for event in log_events {
                if merged.len() >= MAX_EVENTS {
                    break;
                }
                if inner.keys.insert(event.key.clone()) {
                    merged.push(Arc::new(event));
                }
            }
            merged.sort_by(|a, b| newest_first(a, b));
            inner.events = merged;
            inner.snapshot = None;
            // An event that is gone may come back, still read: its rule was muted, CHKDSK results were
            // turned off. Only its age ends that.
            let Inner { keys, read, .. } = &mut *inner;
            Arc::make_mut(&mut read.read_keys).retain(|key| keys.contains(key) || time_in_key(key).is_some_and(|time| time >= oldest_kept_utc));
            HashSet::clone(&read.read_keys)
        };
        self.state.update_if(|s| {
            let alerts = s.health_events.len();
            s.health_events.retain(|e| e.time_utc >= oldest_kept_utc);
            let changed = s.health_events.len() != alerts || s.read_keys != read_keys;
            s.read_keys = read_keys;
            ((), changed)
        });
        self.raise_changed();
    }

    /// Adds one event. False if it was already present.
    pub fn add(&self, item: DiskEvent) -> bool {
        let item = Arc::new(item);
        {
            let mut inner = self.lock();
            if !inner.keys.insert(item.key.clone()) {
                return false;
            }
            let index = inner.events.partition_point(|e| newest_first(e, &item) == std::cmp::Ordering::Less);
            inner.events.insert(index, item.clone());
            if inner.events.len() > MAX_EVENTS
                && let Some(oldest) = inner.events.pop()
            {
                inner.keys.remove(&oldest.key);
            }
            inner.snapshot = None;
        }
        if item.synthetic {
            let event = (*item).clone();
            self.state.update(|s| s.health_events.push(event));
        }
        self.raise_changed();
        true
    }

    /// Which events are read now.
    pub fn read_view(&self) -> ReadState {
        self.lock().read.clone()
    }

    pub fn unread(&self) -> UnreadSummary {
        let inner = self.lock();
        let mut summary = UnreadSummary::default();
        for item in &inner.events {
            if item.time_utc <= inner.read.read_up_to_utc {
                break; // newest first: everything after this is read
            }
            if !inner.read.is_unread(item) {
                continue;
            }
            match item.tier {
                Tier::Critical => summary.critical += 1,
                Tier::High => summary.high += 1,
                Tier::Medium => summary.medium += 1,
                Tier::Low => summary.low += 1,
            }
        }
        summary
    }

    pub fn mark_read<'a>(&self, items: impl IntoIterator<Item = &'a DiskEvent>) {
        let read_keys = {
            let mut inner = self.lock();
            let mut changed = false;
            for item in items {
                if inner.read.is_unread(item) {
                    changed |= Arc::make_mut(&mut inner.read.read_keys).insert(item.key.clone());
                }
            }
            if !changed {
                return;
            }
            HashSet::clone(&inner.read.read_keys)
        };
        self.state.update(|s| s.read_keys = read_keys);
        self.raise_changed();
    }

    pub fn mark_all_read(&self) {
        let now = UtcTime::now();
        self.lock().read = ReadState { read_up_to_utc: now, read_keys: Arc::default() };
        self.state.update(|s| {
            s.read_up_to_utc = now;
            s.read_keys.clear();
        });
        self.raise_changed();
    }

    /// Goes back to an earlier [`read_view`](Self::read_view).
    pub fn restore_read_state(&self, saved: ReadState) {
        self.lock().read = saved.clone();
        self.state.update(|s| {
            s.read_up_to_utc = saved.read_up_to_utc;
            s.read_keys = HashSet::clone(&saved.read_keys);
        });
        self.raise_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PersistedState;

    fn event(key: &str, seconds: i64, tier: Tier, synthetic: bool) -> DiskEvent {
        DiskEvent { key: key.into(), time_utc: UtcTime::from_parts(2026, 1, 1, 0, 0, 0).add_seconds(seconds as f64), tier, synthetic, ..Default::default() }
    }

    #[test]
    fn keeps_newest_first_and_counts_unread() {
        let store = EventStore::new(Arc::new(StateStore::with_state(PersistedState::default(), false)));
        assert!(store.add(event("a", 10, Tier::High, false)));
        assert!(store.add(event("b", 30, Tier::Critical, false)));
        assert!(store.add(event("c", 20, Tier::Low, true)));
        assert!(!store.add(event("a", 10, Tier::High, false)));
        assert_eq!(keys(&store), ["b", "c", "a"]);
        let unread = store.unread();
        assert_eq!((unread.total(), unread.highest()), (3, Some(Tier::Critical)));
        let snapshot = store.snapshot();
        store.mark_read([&*snapshot[0]]);
        assert_eq!(store.unread().critical, 0);
        let saved = store.read_view();
        assert!(!saved.is_unread(&snapshot[0]) && saved.is_unread(&snapshot[1]) && saved.is_unread(&snapshot[2]));
        store.mark_all_read();
        assert_eq!(store.unread().total(), 0);
        assert!(saved.is_unread(&snapshot[1]) && !store.read_view().is_unread(&snapshot[1]), "a view stays as it was");
        store.restore_read_state(saved);
        assert_eq!(store.unread().total(), 2);
        // A reload keeps recent synthetic events.
        store.replace_log_events(vec![event("d", 40, Tier::Medium, false)], UtcTime::MIN, &store.snapshot());
        assert_eq!(keys(&store), ["d", "c"]);
    }

    fn keys(store: &EventStore) -> Vec<String> {
        store.snapshot().iter().map(|e| e.key.clone()).collect()
    }

    #[test]
    fn what_arrives_during_a_reload_stays() {
        let store = EventStore::new(Arc::new(StateStore::with_state(PersistedState::default(), false)));
        store.add(event("muted since", 10, Tier::High, false));
        store.add(event("still there", 20, Tier::High, false));
        let before = store.snapshot();
        // Windows can deliver a record well after the time it carries.
        store.add(event("late", 5, Tier::Critical, false));
        store.add(event("read too", 30, Tier::High, false));
        store.replace_log_events(vec![event("still there", 20, Tier::High, false), event("read too", 30, Tier::Low, false)], UtcTime::MIN, &before);
        assert_eq!(keys(&store), ["read too", "still there", "late"]);
        assert_eq!(store.snapshot()[0].tier, Tier::Low, "the fresh read of the same record counts");
    }

    #[test]
    fn a_reload_that_changes_nothing_writes_nothing() {
        let state = Arc::new(StateStore::with_state(PersistedState::default(), false));
        let store = EventStore::new(state.clone());
        let log = || vec![event("a", 10, Tier::High, false), event("b", 20, Tier::High, false)];
        store.add(event("health", 30, Tier::Medium, true));
        store.replace_log_events(log(), UtcTime::MIN, &store.snapshot());
        store.mark_read([&*store.snapshot()[1]]);
        assert!(state.take_unsaved_change());
        store.replace_log_events(log(), UtcTime::MIN, &store.snapshot());
        assert!(!state.take_unsaved_change());
        let after_all = store.snapshot()[0].time_utc.add_seconds(1.0);
        store.replace_log_events(Vec::new(), after_all, &store.snapshot());
        assert!(state.take_unsaved_change(), "an alert and a read mark grew too old");
    }

    #[test]
    fn events_that_come_back_are_still_read() {
        let store = EventStore::new(Arc::new(StateStore::with_state(PersistedState::default(), false)));
        let at = |seconds: i64| {
            let time = UtcTime::from_parts(2026, 1, 1, 0, 0, 0).add_seconds(seconds as f64);
            event(&format!("System|{seconds}|{}", time.ticks()), seconds, Tier::High, false)
        };
        let (old, muted, shown) = (at(100), at(200), at(300));
        let reload = |events: &[&DiskEvent], oldest: &DiskEvent| store.replace_log_events(events.iter().map(|&e| e.clone()).collect(), oldest.time_utc, &store.snapshot());
        reload(&[&old, &muted, &shown], &old);
        store.mark_read([&old, &muted]);
        assert_eq!(store.unread().total(), 1);
        // The rule of two of them is muted, then no longer.
        reload(&[&shown], &old);
        reload(&[&old, &muted, &shown], &old);
        assert_eq!(store.unread().total(), 1);
        // One leaves the time that is kept: its mark goes, and only its.
        reload(&[&shown], &muted);
        assert_eq!(store.state.read(|s| s.read_keys.clone()), HashSet::from([muted.key.clone()]));
    }
}
