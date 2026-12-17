//! Reads disk problems from the Windows event logs: a history pass at start-up, then push
//! subscriptions that deliver each new record the moment Windows writes it (wevtapi).

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows_sys::Win32::System::EventLog::{
    EVT_HANDLE, EVT_SUBSCRIBE_NOTIFY_ACTION, EVT_VARIANT, EvtClose, EvtCreateRenderContext, EvtFormatMessage, EvtFormatMessageEvent, EvtNext,
    EvtOpenPublisherMetadata, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender, EvtRenderContextSystem, EvtRenderContextUser,
    EvtRenderEventValues, EvtSubscribe, EvtSubscribeActionDeliver, EvtSubscribeToFutureEvents, EvtSystemEventID, EvtSystemEventRecordId,
    EvtSystemLevel, EvtSystemProviderName, EvtSystemTimeCreated,
};

use super::resolver;
use super::rules::{self, RawEvent};
use super::store::EventStore;
use super::{DiskEvent, Tier};
use crate::drives::DriveSnapshot;
use crate::settings::SharedSettings;
use crate::state::StateStore;
use crate::time::{TICKS_PER_DAY, UtcTime};
use crate::win::registry::{Hive, RegKey, View};
use crate::win::{fold_case, from_wide_nul, from_wide_ptr, last_error, to_wide};
use crate::{errlog, strings};

const SYSTEM_LOG: &str = "System";
const APPLICATION_LOG: &str = "Application";
// Warnings and worse from any provider (filtered by provider in code), plus the informational
// NTFS volume-state record, which carries repair requests as free text.
const SYSTEM_FILTER: &str = "(Level=1 or Level=2 or Level=3) or (Provider[@Name='Microsoft-Windows-Ntfs'] and EventID=98)";
const APPLICATION_FILTER: &str =
    "Provider[@Name='Chkdsk' or @Name='Microsoft-Windows-Chkdsk' or @Name='Wininit' or @Name='Microsoft-Windows-Wininit']";
const MAX_HISTORY_EVENTS: usize = 40_000;
const MAX_MESSAGE_LENGTH: usize = 16_000;

const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_EVT_UNRESOLVED_VALUE_INSERT: u32 = 15029;
const ERROR_EVT_UNRESOLVED_PARAMETER_INSERT: u32 = 15030;
const ERROR_EVT_MAX_INSERTS_REACHED: u32 = 15031;

type DriveSource = Box<dyn Fn() -> Arc<DriveSnapshot> + Send + Sync>;
type EventCallback = Box<dyn Fn(DiskEvent) + Send + Sync>;
type MissedCallback = Box<dyn Fn(Vec<DiskEvent>, bool) + Send + Sync>;
type StatusCallback = Box<dyn Fn() + Send + Sync>;

/// An owned wevtapi handle.
struct Evt(EVT_HANDLE);

unsafe impl Send for Evt {}
unsafe impl Sync for Evt {}

impl Drop for Evt {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { EvtClose(self.0) };
        }
    }
}

struct Inner {
    settings: SharedSettings,
    store: Arc<EventStore>,
    state: Arc<StateStore>,
    drives: DriveSource,
    system_providers: RwLock<HashSet<String>>,
    publishers: Mutex<HashMap<String, Option<Evt>>>,
    subscriptions: Mutex<Vec<Evt>>,
    started_utc: Mutex<UtcTime>,
    loading: AtomicBool,
    reload_requested: AtomicBool,
    live: AtomicBool,
    disposed: AtomicBool,
    last_error: Mutex<Option<String>>,
    on_event: Mutex<Option<EventCallback>>,
    on_missed: Mutex<Option<MissedCallback>>,
    on_status: Mutex<Option<StatusCallback>>,
}

pub struct EventLogMonitor {
    inner: Arc<Inner>,
}

impl EventLogMonitor {
    pub fn new(settings: SharedSettings, store: Arc<EventStore>, state: Arc<StateStore>, drives: impl Fn() -> Arc<DriveSnapshot> + Send + Sync + 'static) -> Self {
        EventLogMonitor {
            inner: Arc::new(Inner {
                settings,
                store,
                state,
                drives: Box::new(drives),
                system_providers: RwLock::new(rules::build_system_provider_set(&[])),
                publishers: Mutex::new(HashMap::new()),
                subscriptions: Mutex::new(Vec::new()),
                started_utc: Mutex::new(UtcTime::now()),
                loading: AtomicBool::new(false),
                reload_requested: AtomicBool::new(false),
                live: AtomicBool::new(false),
                disposed: AtomicBool::new(false),
                last_error: Mutex::new(None),
                on_event: Mutex::new(None),
                on_missed: Mutex::new(None),
                on_status: Mutex::new(None),
            }),
        }
    }

    /// A new disk problem was written to a Windows log while the app was running.
    pub fn on_event_arrived(&self, callback: impl Fn(DiskEvent) + Send + Sync + 'static) {
        *self.inner.on_event.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(callback));
    }

    /// Problems logged while the app was not running. The flag is true on the very first run.
    pub fn on_missed_events(&self, callback: impl Fn(Vec<DiskEvent>, bool) + Send + Sync + 'static) {
        *self.inner.on_missed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(callback));
    }

    pub fn on_status_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self.inner.on_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(callback));
    }

    /// True while at least one log subscription is active.
    pub fn is_live(&self) -> bool {
        self.inner.live.load(Ordering::Relaxed)
    }

    pub fn is_loading(&self) -> bool {
        self.inner.loading.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.inner.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn watched_provider_count(&self) -> usize {
        self.inner.system_providers.read().map_or(0, |set| set.len())
    }

    /// Subscribes to the logs, then loads history. Call once, from a background thread.
    pub fn start(&self) {
        let inner = &self.inner;
        *inner.system_providers.write().unwrap_or_else(|e| e.into_inner()) = rules::build_system_provider_set(&discover_port_drivers());
        *inner.started_utc.lock().unwrap_or_else(|e| e.into_inner()) = UtcTime::now();
        start_watcher(inner, SYSTEM_LOG, &format!("*[System[{SYSTEM_FILTER}]]"));
        start_watcher(inner, APPLICATION_LOG, &format!("*[System[{APPLICATION_FILTER}]]"));
        let live = !inner.subscriptions.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        inner.live.store(live, Ordering::Relaxed);
        load_history(inner, true);
    }

    /// Re-reads history on a background thread, for example after the history window or a
    /// rule's tier changed.
    pub fn reload(&self) {
        let inner = self.inner.clone();
        std::thread::Builder::new().name("history".into()).spawn(move || load_history(&inner, false)).ok();
    }

    /// Classifies one record. Exposed for the self-check.
    pub fn convert_record(&self, event: EVT_HANDLE, log: &str, drives: &DriveSnapshot) -> Option<DiskEvent> {
        convert(&self.inner, event, log, drives)
    }

    /// Records that everything up to `time` has been processed.
    pub fn mark_seen(&self, time: UtcTime) {
        mark_seen(&self.inner, time);
    }

    pub fn dispose(&self) {
        let inner = &self.inner;
        inner.disposed.store(true, Ordering::Relaxed);
        // Closing a subscription waits for a callback that is running.
        let subscriptions: Vec<Evt> = std::mem::take(&mut *inner.subscriptions.lock().unwrap_or_else(|e| e.into_inner()));
        drop(subscriptions);
        inner.live.store(false, Ordering::Relaxed);
    }
}

impl Drop for EventLogMonitor {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn set_error(inner: &Inner, error: Option<String>) {
    *inner.last_error.lock().unwrap_or_else(|e| e.into_inner()) = error;
}

fn raise_status(inner: &Inner) {
    if let Some(callback) = inner.on_status.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        callback();
    }
}

fn mark_seen(inner: &Inner, time: UtcTime) {
    inner.state.update(|s| {
        if time > s.last_seen_utc {
            s.last_seen_utc = time;
        }
    });
}

fn load_history(inner: &Arc<Inner>, mut report_missed: bool) {
    if inner.loading.swap(true, Ordering::AcqRel) {
        // A load is running; it goes round again when it finishes.
        inner.reload_requested.store(true, Ordering::Release);
        return;
    }
    loop {
        inner.reload_requested.store(false, Ordering::Release);
        raise_status(inner);
        let (days, include_chkdsk) = {
            let settings = inner.settings.read().unwrap_or_else(|e| e.into_inner());
            (settings.history_days, settings.include_chkdsk_events)
        };
        let now = UtcTime::now();
        let oldest = now.add_ticks(-(days as i64) * TICKS_PER_DAY);
        let window = format!("TimeCreated[timediff(@SystemTime) <= {}]", days as i64 * 86_400_000);
        let drives = (inner.drives)();
        let mut events = Vec::new();
        set_error(inner, None);
        read_log(inner, SYSTEM_LOG, &format!("*[System[({SYSTEM_FILTER}) and {window}]]"), &drives, &mut events);
        if include_chkdsk {
            read_log(inner, APPLICATION_LOG, &format!("*[System[{APPLICATION_FILTER} and {window}]]"), &drives, &mut events);
        }
        let missed_candidates: Vec<DiskEvent> = if report_missed {
            let last_seen = inner.state.read(|s| s.last_seen_utc);
            let started = *inner.started_utc.lock().unwrap_or_else(|e| e.into_inner());
            events.iter().filter(|e| e.time_utc > last_seen && e.time_utc < started).cloned().collect()
        } else {
            Vec::new()
        };
        let first_run = inner.state.read(|s| s.last_seen_utc.is_min());
        inner.store.replace_log_events(events, oldest);
        if report_missed {
            report_missed = false;
            if !missed_candidates.is_empty()
                && let Some(callback) = inner.on_missed.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            {
                callback(missed_candidates, first_run);
            }
        }
        mark_seen(inner, UtcTime::now());
        if !inner.reload_requested.load(Ordering::Acquire) {
            break;
        }
    }
    inner.loading.store(false, Ordering::Release);
    raise_status(inner);
}

fn read_log(inner: &Inner, log: &str, xpath: &str, drives: &DriveSnapshot, into: &mut Vec<DiskEvent>) {
    let query = unsafe { EvtQuery(0, to_wide(log).as_ptr(), to_wide(xpath).as_ptr(), EvtQueryChannelPath | EvtQueryReverseDirection) };
    if query == 0 {
        let reason = crate::win::error_message(last_error());
        set_error(inner, Some(strings::monitor_read_failed(log, &reason)));
        errlog::write(&format!("Read {log} log"), &reason);
        return;
    }
    let query = Evt(query);
    let mut batch = [0isize; 64];
    while into.len() < MAX_HISTORY_EVENTS {
        let mut returned = 0u32;
        if unsafe { EvtNext(query.0, batch.len() as u32, batch.as_mut_ptr(), u32::MAX, 0, &mut returned) } == 0 {
            let error = last_error();
            if error != ERROR_NO_MORE_ITEMS {
                let reason = crate::win::error_message(error);
                set_error(inner, Some(strings::monitor_read_failed(log, &reason)));
                errlog::write(&format!("Read {log} log"), &reason);
            }
            break;
        }
        for &handle in &batch[..returned as usize] {
            let event = Evt(handle);
            if into.len() < MAX_HISTORY_EVENTS
                && let Some(item) = convert(inner, event.0, log, drives)
            {
                into.push(item);
            }
        }
    }
}

fn start_watcher(inner: &Arc<Inner>, log: &'static str, xpath: &str) {
    // The context is a leaked pointer pair (inner, log) that lives as long as the process: the
    // subscription can deliver until it is closed, and closing happens at exit.
    let context = Box::into_raw(Box::new((inner.clone(), log))) as *const c_void;
    let handle =
        unsafe { EvtSubscribe(0, null_mut(), to_wide(log).as_ptr(), to_wide(xpath).as_ptr(), 0, context, Some(on_record), EvtSubscribeToFutureEvents) };
    if handle == 0 {
        let reason = crate::win::error_message(last_error());
        set_error(inner, Some(strings::monitor_watch_failed(log, &reason)));
        errlog::write(&format!("Watch {log} log"), &reason);
        unsafe { drop(Box::from_raw(context as *mut (Arc<Inner>, &'static str))) };
        return;
    }
    if inner.disposed.load(Ordering::Relaxed) {
        unsafe { EvtClose(handle) };
        return;
    }
    inner.subscriptions.lock().unwrap_or_else(|e| e.into_inner()).push(Evt(handle));
}

unsafe extern "system" fn on_record(action: EVT_SUBSCRIBE_NOTIFY_ACTION, context: *const c_void, event: EVT_HANDLE) -> u32 {
    let (inner, log) = unsafe { &*(context as *const (Arc<Inner>, &'static str)) };
    if action != EvtSubscribeActionDeliver {
        // An error: `event` carries the Win32 error code.
        let reason = crate::win::error_message(event as u32);
        set_error(inner, Some(reason.clone()));
        errlog::write(&format!("{log} subscription"), &reason);
        raise_status(inner);
        return 0;
    }
    if *log == APPLICATION_LOG && !inner.settings.read().is_ok_and(|s| s.include_chkdsk_events) {
        return 0;
    }
    let drives = (inner.drives)();
    let Some(item) = convert(inner, event, log, &drives) else {
        return 0;
    };
    let time = item.time_utc;
    if !inner.store.add(item.clone()) {
        return 0;
    }
    mark_seen(inner, time);
    if let Some(callback) = inner.on_event.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        callback(item);
    }
    0
}

/// The system values of one record.
struct SystemValues {
    provider: String,
    id: i32,
    level: i32,
    time_utc: Option<UtcTime>,
    record_id: i64,
}

fn render_values(context: EVT_HANDLE, event: EVT_HANDLE) -> Option<(Vec<u64>, u32)> {
    let mut used = 0u32;
    let mut count = 0u32;
    unsafe { EvtRender(context, event, EvtRenderEventValues, 0, null_mut(), &mut used, &mut count) };
    if last_error() != ERROR_INSUFFICIENT_BUFFER || used == 0 {
        return None;
    }
    let mut buffer = vec![0u64; (used as usize).div_ceil(8)];
    if unsafe { EvtRender(context, event, EvtRenderEventValues, used, buffer.as_mut_ptr().cast(), &mut used, &mut count) } == 0 {
        return None;
    }
    Some((buffer, count))
}

fn system_context() -> EVT_HANDLE {
    static CONTEXT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CONTEXT.get_or_init(|| unsafe { EvtCreateRenderContext(0, null(), EvtRenderContextSystem) } as usize) as EVT_HANDLE
}

fn user_context() -> EVT_HANDLE {
    static CONTEXT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CONTEXT.get_or_init(|| unsafe { EvtCreateRenderContext(0, null(), EvtRenderContextUser) } as usize) as EVT_HANDLE
}

fn read_system(event: EVT_HANDLE) -> Option<SystemValues> {
    let (buffer, count) = render_values(system_context(), event)?;
    let values = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const EVT_VARIANT, count as usize) };
    let get = |index: i32| values.get(index as usize).filter(|v| v.Type != 0);
    let provider = get(EvtSystemProviderName).map(|v| unsafe { from_wide_ptr(v.Anonymous.StringVal) }).unwrap_or_default();
    let id = get(EvtSystemEventID).map_or(0, |v| unsafe { v.Anonymous.UInt16Val } as i32);
    let level = get(EvtSystemLevel).map_or(0, |v| unsafe { v.Anonymous.ByteVal } as i32);
    let time_utc = get(EvtSystemTimeCreated).map(|v| UtcTime::from_filetime(unsafe { v.Anonymous.FileTimeVal }));
    let record_id = get(EvtSystemEventRecordId).map_or(0, |v| unsafe { v.Anonymous.UInt64Val } as i64);
    Some(SystemValues { provider, id, level, time_utc, record_id })
}

fn convert(inner: &Inner, event: EVT_HANDLE, log: &str, drives: &DriveSnapshot) -> Option<DiskEvent> {
    let system = read_system(event)?;
    if log == SYSTEM_LOG && !inner.system_providers.read().is_ok_and(|set| set.contains(&fold_case(&system.provider))) {
        return None;
    }
    let message = describe(inner, event, &system.provider);
    let raw = RawEvent { log, provider: &system.provider, id: system.id, level: system.level, message: &message };
    let (classification, reduce_removable) = {
        let settings = inner.settings.read().unwrap_or_else(|e| e.into_inner());
        (rules::classify(&raw, &settings.rule_overrides)?, settings.reduce_removable_severity)
    };
    let device = resolver::resolve(&message, drives);
    let mut tier: Tier = classification.tier;
    // Snapshot inconsistencies and pulled memory cards look like real faults but rarely are.
    if !classification.overridden && (device.shadow_copy || (reduce_removable && device.removable_media)) {
        tier = tier.lower();
    }
    let rule = classification.rule;
    let time_utc = system.time_utc.unwrap_or_else(UtcTime::now);
    Some(DiskEvent {
        key: format!("{log}|{}|{}", system.record_id, time_utc.ticks()),
        time_utc,
        tier,
        kind: rule.kind,
        rule_id: rule.id.clone(),
        title: rule.title.clone(),
        explanation: rule.explanation.clone(),
        why_it_matters: rules::why_it_matters(rule).to_string(),
        advice: rule.advice.clone(),
        log: log.to_string(),
        provider: system.provider.clone(),
        event_id: system.id,
        record_id: system.record_id,
        level: system.level,
        disk_number: device.disk_number,
        suggest_scan: rule.suggest_scan && device.volume.is_some(),
        volume: device.volume,
        device_text: device.text,
        message,
        synthetic: false,
    })
}

/// The record's formatted message, or its insertion values when the provider's message file is
/// missing; trimmed and capped.
fn describe(inner: &Inner, event: EVT_HANDLE, provider: &str) -> String {
    let mut text = format_message(inner, event, provider).unwrap_or_default();
    if text.trim().is_empty() {
        text = user_values(event).join(" ");
    }
    let text = text.trim();
    if text.chars().count() > MAX_MESSAGE_LENGTH {
        let cut: String = text.chars().take(MAX_MESSAGE_LENGTH).collect();
        format!("{cut}…")
    } else {
        text.to_string()
    }
}

fn format_message(inner: &Inner, event: EVT_HANDLE, provider: &str) -> Option<String> {
    let mut publishers = inner.publishers.lock().unwrap_or_else(|e| e.into_inner());
    let metadata = publishers
        .entry(provider.to_string())
        .or_insert_with(|| {
            let handle = unsafe { EvtOpenPublisherMetadata(0, to_wide(provider).as_ptr(), null(), 0, 0) };
            (handle != 0).then_some(Evt(handle))
        })
        .as_ref()?
        .0;
    let mut used = 0u32;
    unsafe { EvtFormatMessage(metadata, event, 0, 0, null(), EvtFormatMessageEvent, 0, null_mut(), &mut used) };
    let error = last_error();
    if used == 0 || !matches!(error, ERROR_INSUFFICIENT_BUFFER | ERROR_EVT_UNRESOLVED_VALUE_INSERT | ERROR_EVT_UNRESOLVED_PARAMETER_INSERT | ERROR_EVT_MAX_INSERTS_REACHED) {
        return None;
    }
    let mut buffer = vec![0u16; used as usize];
    let ok = unsafe { EvtFormatMessage(metadata, event, 0, 0, null(), EvtFormatMessageEvent, used, buffer.as_mut_ptr(), &mut used) } != 0;
    // Unresolved inserts are tolerated, as .NET's FormatDescription did.
    if ok || matches!(last_error(), ERROR_EVT_UNRESOLVED_VALUE_INSERT | ERROR_EVT_UNRESOLVED_PARAMETER_INSERT | ERROR_EVT_MAX_INSERTS_REACHED) {
        Some(from_wide_nul(&buffer))
    } else {
        None
    }
}

/// The record's insertion values as text (strings and numbers).
fn user_values(event: EVT_HANDLE) -> Vec<String> {
    let Some((buffer, count)) = render_values(user_context(), event) else {
        return Vec::new();
    };
    let values = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const EVT_VARIANT, count as usize) };
    values
        .iter()
        .filter_map(|v| unsafe {
            let text = match v.Type {
                1 => from_wide_ptr(v.Anonymous.StringVal),
                3 => v.Anonymous.SByteVal.to_string(),
                4 => v.Anonymous.ByteVal.to_string(),
                5 => v.Anonymous.Int16Val.to_string(),
                6 => v.Anonymous.UInt16Val.to_string(),
                7 => v.Anonymous.Int32Val.to_string(),
                8 | 20 => v.Anonymous.UInt32Val.to_string(),
                9 => v.Anonymous.Int64Val.to_string(),
                10 | 21 => v.Anonymous.UInt64Val.to_string(),
                _ => return None,
            };
            (!text.trim().is_empty()).then_some(text)
        })
        .collect()
}

/// Storage miniports register in the "SCSI Miniport" load group, whoever their vendor is.
fn discover_port_drivers() -> Vec<String> {
    let Some(services) = RegKey::open(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Services", View::Default, false) else {
        return Vec::new();
    };
    services
        .subkey_names()
        .into_iter()
        .filter(|name| {
            services
                .open_sub(name, false)
                .and_then(|service| service.get_string("Group"))
                .is_some_and(|group| group.eq_ignore_ascii_case("SCSI Miniport"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;
    use crate::state::PersistedState;

    #[test]
    fn reads_the_real_system_log() {
        let state = Arc::new(StateStore::with_state(PersistedState::default(), false));
        let store = Arc::new(EventStore::new(state.clone()));
        let settings: SharedSettings = Arc::new(RwLock::new(AppSettings::default()));
        let monitor = EventLogMonitor::new(settings, store.clone(), state, || Arc::new(DriveSnapshot::default()));
        // History only (no subscriptions): it must finish without errors on any machine.
        load_history(&monitor.inner, false);
        assert!(monitor.last_error().is_none(), "{:?}", monitor.last_error());
        assert!(!monitor.is_loading());
        assert!(discover_port_drivers().len() < 2000);
    }
}
