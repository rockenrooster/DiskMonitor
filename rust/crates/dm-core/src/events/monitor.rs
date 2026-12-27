//! Reads disk problems from the Windows event logs: a history pass at start-up, then push
//! subscriptions that deliver each new record the moment Windows writes it (wevtapi).

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use windows_sys::Win32::System::EventLog::{
    EVT_HANDLE, EVT_SUBSCRIBE_NOTIFY_ACTION, EVT_VARIANT, EvtClose, EvtCreateRenderContext, EvtFormatMessage, EvtFormatMessageEvent, EvtNext,
    EvtOpenPublisherMetadata, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender, EvtRenderContextSystem, EvtRenderContextUser,
    EvtRenderEventValues, EvtSubscribe, EvtSubscribeActionDeliver, EvtSubscribeToFutureEvents, EvtSystemEventID, EvtSystemEventRecordId,
    EvtSystemLevel, EvtSystemProviderName, EvtSystemTimeCreated,
};

use super::resolver;
use super::rules::{self, RawEvent};
use super::store::{EventRef, EventStore};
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
const LOGS: [(&str, &str); 2] = [(SYSTEM_LOG, SYSTEM_FILTER), (APPLICATION_LOG, APPLICATION_FILTER)];
const WAITS: Waits = Waits { watch_again: Duration::from_secs(30), watch_again_longest: Duration::from_secs(600), read_again: Duration::from_secs(60) };
/// How often a log that could not be read is tried again before the app makes do with what it has.
const READ_RETRIES: u32 = 5;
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

/// How long to wait before another attempt; the tests wait less.
struct Waits {
    /// Doubles with every attempt, up to `watch_again_longest`.
    watch_again: Duration,
    watch_again_longest: Duration,
    read_again: Duration,
}

/// How one log is watched.
#[derive(Default)]
struct Watch {
    subscription: Option<Evt>,
    /// Why nothing arrives from this log: it could not be watched, or its subscription broke.
    error: Option<String>,
}

#[derive(Default)]
struct Watches {
    /// In the order of `Inner::logs`.
    logs: [Watch; 2],
    /// A thread is trying to watch the logs that failed again.
    recovering: bool,
}

impl Watches {
    fn all_live(&self) -> bool {
        self.logs.iter().all(|log| log.subscription.is_some() && log.error.is_none())
    }
}

/// The history load. It is one state behind one lock, so that no request falls between a load's last
/// look for requests and its end.
#[derive(Default)]
struct Load {
    running: bool,
    again: bool,
    /// Passes in a row that could not read a log to its end.
    failures: u32,
    /// A thread is waiting to load again after such a pass.
    retrying: bool,
}

impl Load {
    /// Starts a load. False when one is running: that one makes another pass then.
    fn begin(&mut self) -> bool {
        self.again = self.running;
        !std::mem::replace(&mut self.running, true)
    }

    /// Ends a pass, and the load with it unless another was asked for. True when it was.
    fn end_pass(&mut self) -> bool {
        self.running = std::mem::take(&mut self.again);
        self.running
    }
}

struct Inner {
    settings: SharedSettings,
    store: Arc<EventStore>,
    state: Arc<StateStore>,
    drives: DriveSource,
    /// The logs and which of their records matter.
    logs: [(&'static str, &'static str); 2],
    waits: Waits,
    system_providers: RwLock<HashSet<String>>,
    publishers: Mutex<HashMap<String, Option<Evt>>>,
    watches: Mutex<Watches>,
    /// MIN until started.
    started_utc: Mutex<UtcTime>,
    /// The last problem processed before this start (MIN on the first run ever), until the problems
    /// logged between the two have been reported.
    missed_since: Mutex<Option<UtcTime>>,
    load: Mutex<Load>,
    /// Both logs were read once, or at least tried.
    loaded: AtomicBool,
    read_error: Mutex<Option<String>>,
    disposed: (Mutex<bool>, Condvar),
    on_event: Mutex<Option<EventCallback>>,
    on_missed: Mutex<Option<MissedCallback>>,
    on_status: Mutex<Option<StatusCallback>>,
}

pub struct EventLogMonitor {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl EventLogMonitor {
    pub fn new(settings: SharedSettings, store: Arc<EventStore>, state: Arc<StateStore>, drives: impl Fn() -> Arc<DriveSnapshot> + Send + Sync + 'static) -> Self {
        EventLogMonitor {
            inner: Arc::new(Inner {
                settings,
                store,
                state,
                drives: Box::new(drives),
                logs: LOGS,
                waits: WAITS,
                system_providers: RwLock::new(rules::build_system_provider_set(&[])),
                publishers: Mutex::new(HashMap::new()),
                watches: Mutex::default(),
                started_utc: Mutex::new(UtcTime::MIN),
                missed_since: Mutex::new(None),
                load: Mutex::default(),
                loaded: AtomicBool::new(false),
                read_error: Mutex::new(None),
                disposed: (Mutex::new(false), Condvar::new()),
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

    /// True while both logs are watched.
    pub fn is_live(&self) -> bool {
        lock(&self.inner.watches).all_live()
    }

    pub fn is_loading(&self) -> bool {
        lock(&self.inner.load).running
    }

    /// True once the history was read for the first time: what is not in the list then is not in the logs.
    pub fn has_loaded(&self) -> bool {
        self.inner.loaded.load(Ordering::Acquire)
    }

    /// Why problems may go unnoticed: a log that is not watched, else one that could not be read.
    pub fn last_error(&self) -> Option<String> {
        let unwatched = lock(&self.inner.watches).logs.iter().find_map(|log| log.error.clone());
        unwatched.or_else(|| lock(&self.inner.read_error).clone())
    }

    pub fn watched_provider_count(&self) -> usize {
        self.inner.system_providers.read().map_or(0, |set| set.len())
    }

    /// Subscribes to the logs, then loads history. Call once, from a background thread.
    pub fn start(&self) {
        let inner = &self.inner;
        *inner.system_providers.write().unwrap_or_else(|e| e.into_inner()) = rules::build_system_provider_set(&discover_port_drivers());
        // Read before the first live event can move it.
        *lock(&inner.missed_since) = Some(inner.state.read(|s| s.last_seen_utc));
        *lock(&inner.started_utc) = UtcTime::now();
        watch_logs(inner);
        let live = lock(&inner.watches).all_live();
        if !live {
            recover(inner);
        }
        load_history(inner);
    }

    /// Re-reads history on a background thread, for example after the history window or a
    /// rule's tier changed. Before the start there is nothing to re-read.
    pub fn reload(&self) {
        if lock(&self.inner.started_utc).is_min() {
            return;
        }
        let inner = self.inner.clone();
        std::thread::Builder::new().name("history".into()).spawn(move || load_history(&inner)).ok();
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
        let (disposed, wake) = &self.inner.disposed;
        *lock(disposed) = true;
        wake.notify_all();
        // Closing a subscription waits for a callback that is running, and that one may want the lock.
        let watches = std::mem::take(&mut lock(&self.inner.watches).logs);
        drop(watches);
    }
}

impl Drop for EventLogMonitor {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn raise_status(inner: &Inner) {
    if let Some(callback) = lock(&inner.on_status).as_ref() {
        callback();
    }
}

/// Records that everything up to `time` was processed. Not while the problems from before the start
/// are unreported: should the app end now, the next start still has to find them.
fn mark_seen(inner: &Inner, time: UtcTime) {
    if lock(&inner.missed_since).is_some() {
        return;
    }
    inner.state.update_if(|s| {
        let newer = time > s.last_seen_utc;
        if newer {
            s.last_seen_utc = time;
        }
        ((), newer)
    });
}

/// Waits before another attempt. False when the monitor was disposed of meanwhile.
fn pause(inner: &Inner, wait: Duration) -> bool {
    let (disposed, wake) = &inner.disposed;
    let (disposed, _) = wake.wait_timeout_while(lock(disposed), wait, |disposed| !*disposed).unwrap_or_else(|e| e.into_inner());
    !*disposed
}

fn load_history(inner: &Arc<Inner>) {
    if !lock(&inner.load).begin() {
        return;
    }
    loop {
        raise_status(inner);
        read_history(inner);
        inner.loaded.store(true, Ordering::Release);
        if !lock(&inner.load).end_pass() {
            break;
        }
    }
    raise_status(inner);
}

/// One pass over both logs.
fn read_history(inner: &Arc<Inner>) {
    let (days, include_chkdsk) = {
        let settings = inner.settings.read().unwrap_or_else(|e| e.into_inner());
        (settings.history_days, settings.include_chkdsk_events)
    };
    let before = inner.store.snapshot();
    let oldest = UtcTime::now().add_ticks(-(days as i64) * TICKS_PER_DAY);
    let window = format!("TimeCreated[timediff(@SystemTime) <= {}]", days as i64 * 86_400_000);
    let drives = (inner.drives)();
    let mut events = Vec::new();
    let mut unread = Vec::new();
    let mut error = None;
    for (log, filter) in inner.logs {
        if log == APPLICATION_LOG && !include_chkdsk {
            continue;
        }
        if let Err(reason) = read_log(inner, log, &format!("*[System[({filter}) and {window}]]"), &drives, &mut events) {
            unread.push(log);
            error.get_or_insert(reason);
        }
    }
    *lock(&inner.read_error) = error;
    finish_pass(inner, events, &unread, oldest, &before);
}

/// Takes over what a pass read. `unread` names the logs it could not read to the end, `before` is the
/// list as it was when the pass began.
fn finish_pass(inner: &Arc<Inner>, mut events: Vec<DiskEvent>, unread: &[&str], oldest: UtcTime, before: &[EventRef]) {
    if unread.is_empty() {
        lock(&inner.load).failures = 0;
    } else {
        // What the list has of such a log stays (`replace_log_events` skips what was read twice).
        events.extend(before.iter().filter(|e| !e.synthetic && e.time_utc >= oldest && unread.contains(&e.log.as_str())).map(|e| (**e).clone()));
    }
    let complete = unread.is_empty() || !read_again_later(inner);
    let missed = if complete { lock(&inner.missed_since).take() } else { None };
    let missed = missed.map(|since| {
        let started = *lock(&inner.started_utc);
        let missed: Vec<DiskEvent> = events.iter().filter(|e| e.time_utc > since && e.time_utc < started).cloned().collect();
        (missed, since.is_min())
    });
    inner.store.replace_log_events(events, oldest, before);
    if let Some((missed, first_run)) = missed
        && !missed.is_empty()
        && let Some(callback) = lock(&inner.on_missed).as_ref()
    {
        callback(missed, first_run);
    }
    if complete {
        mark_seen(inner, UtcTime::now());
    }
}

/// Plans another load after a log could not be read. False when that was tried often enough.
fn read_again_later(inner: &Arc<Inner>) -> bool {
    {
        let mut load = lock(&inner.load);
        load.failures += 1;
        if load.failures > READ_RETRIES {
            return false;
        }
        if std::mem::replace(&mut load.retrying, true) {
            return true;
        }
    }
    let monitor = inner.clone();
    let thread = std::thread::Builder::new().name("history-retry".into()).spawn(move || {
        let goes_on = pause(&monitor, monitor.waits.read_again);
        lock(&monitor.load).retrying = false;
        if goes_on {
            load_history(&monitor);
        }
    });
    if thread.is_err() {
        lock(&inner.load).retrying = false;
    }
    thread.is_ok()
}

/// Adds the log's records to `into`. After an error, some of them are missing.
fn read_log(inner: &Inner, log: &str, xpath: &str, drives: &DriveSnapshot, into: &mut Vec<DiskEvent>) -> Result<(), String> {
    let failed = |code: u32| {
        let reason = crate::win::error_message(code);
        errlog::write(&format!("Read {log} log"), &reason);
        Err(strings::monitor_read_failed(log, &reason))
    };
    let query = unsafe { EvtQuery(0, to_wide(log).as_ptr(), to_wide(xpath).as_ptr(), EvtQueryChannelPath | EvtQueryReverseDirection) };
    if query == 0 {
        return failed(last_error());
    }
    let query = Evt(query);
    let mut batch = [0isize; 64];
    while into.len() < MAX_HISTORY_EVENTS {
        let mut returned = 0u32;
        if unsafe { EvtNext(query.0, batch.len() as u32, batch.as_mut_ptr(), u32::MAX, 0, &mut returned) } == 0 {
            let error = last_error();
            if error != ERROR_NO_MORE_ITEMS {
                return failed(error);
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
    Ok(())
}

/// Subscribes to every log that is not watched, closing what is left of a broken subscription first.
fn watch_logs(inner: &Arc<Inner>) {
    for index in 0..inner.logs.len() {
        let broken = {
            let mut watches = lock(&inner.watches);
            let watch = &mut watches.logs[index];
            if watch.subscription.is_some() && watch.error.is_none() {
                continue;
            }
            std::mem::take(watch)
        };
        // Outside the lock: closing waits for a callback that is running, and that one may want it.
        drop(broken);
        start_watcher(inner, index);
    }
    raise_status(inner);
}

/// Watches the logs that failed again, from another thread: the event log service may need a while,
/// and a subscription must not be closed from its own callback.
fn recover(inner: &Arc<Inner>) {
    if std::mem::replace(&mut lock(&inner.watches).recovering, true) {
        return;
    }
    let monitor = inner.clone();
    let thread = std::thread::Builder::new().name("log-watch".into()).spawn(move || {
        let mut wait = monitor.waits.watch_again;
        while pause(&monitor, wait) {
            watch_logs(&monitor);
            let recovered = {
                let mut watches = lock(&monitor.watches);
                watches.recovering = !watches.all_live();
                !watches.recovering
            };
            if recovered {
                load_history(&monitor); // nothing told of what was logged meanwhile
                return;
            }
            wait = (wait * 2).min(monitor.waits.watch_again_longest);
        }
    });
    if thread.is_err() {
        lock(&inner.watches).recovering = false;
    }
}

fn start_watcher(inner: &Arc<Inner>, index: usize) {
    let (log, filter) = inner.logs[index];
    // The context is a leaked pointer pair (inner, index of the log) that lives as long as the process:
    // the subscription can deliver until it is closed, which happens at exit or after it broke.
    let context = Box::into_raw(Box::new((inner.clone(), index))) as *const c_void;
    let xpath = format!("*[System[{filter}]]");
    let handle =
        unsafe { EvtSubscribe(0, null_mut(), to_wide(log).as_ptr(), to_wide(&xpath).as_ptr(), 0, context, Some(on_record), EvtSubscribeToFutureEvents) };
    if handle == 0 {
        let reason = crate::win::error_message(last_error());
        errlog::write(&format!("Watch {log} log"), &reason);
        lock(&inner.watches).logs[index].error = Some(strings::monitor_watch_failed(log, &reason));
        unsafe { drop(Box::from_raw(context as *mut (Arc<Inner>, usize))) };
        return;
    }
    let subscription = Evt(handle);
    let mut watches = lock(&inner.watches);
    // Checked under the lock: `dispose` either finds this subscription or was seen here.
    if !*lock(&inner.disposed.0) {
        watches.logs[index].subscription = Some(subscription);
    } else {
        drop(watches);
        drop(subscription);
    }
}

unsafe extern "system" fn on_record(action: EVT_SUBSCRIBE_NOTIFY_ACTION, context: *const c_void, event: EVT_HANDLE) -> u32 {
    let (inner, index) = unsafe { &*(context as *const (Arc<Inner>, usize)) };
    let log = inner.logs[*index].0;
    if action != EvtSubscribeActionDeliver {
        // An error: `event` carries the Win32 error code, and the subscription may deliver no more.
        let reason = crate::win::error_message(event as u32);
        errlog::write(&format!("{log} subscription"), &reason);
        lock(&inner.watches).logs[*index].error = Some(strings::monitor_watch_failed(log, &reason));
        raise_status(inner);
        recover(inner);
        return 0;
    }
    if log == APPLICATION_LOG && !inner.settings.read().is_ok_and(|s| s.include_chkdsk_events) {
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
    use std::time::Instant;

    const NO_SUCH_LOG: &str = "DiskMonitor-No-Such-Log";

    fn monitor(last_seen_utc: UtcTime) -> EventLogMonitor {
        let state = Arc::new(StateStore::with_state(PersistedState { last_seen_utc, ..Default::default() }, false));
        let store = Arc::new(EventStore::new(state.clone()));
        let settings: SharedSettings = Arc::new(RwLock::new(AppSettings { history_days: 1, ..Default::default() }));
        EventLogMonitor::new(settings, store, state, || Arc::new(DriveSnapshot::default()))
    }

    fn event(log: &str, time_utc: UtcTime) -> DiskEvent {
        DiskEvent { key: format!("{log}|1|{}", time_utc.ticks()), log: log.into(), time_utc, ..Default::default() }
    }

    /// What the monitor reports as missed: how many problems, and whether as a first run.
    fn reports(monitor: &EventLogMonitor) -> Arc<Mutex<Vec<(usize, bool)>>> {
        let reports: Arc<Mutex<Vec<(usize, bool)>>> = Arc::default();
        let into = reports.clone();
        monitor.on_missed_events(move |events, first_run| lock(&into).push((events.len(), first_run)));
        reports
    }

    fn wait_until(what: &str, condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(20), "still not: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn reads_the_real_system_log() {
        let monitor = monitor(UtcTime::MIN);
        // History only (no subscriptions): it must finish without errors on any machine.
        assert!(!monitor.has_loaded());
        load_history(&monitor.inner);
        assert!(monitor.last_error().is_none(), "{:?}", monitor.last_error());
        assert!(!monitor.is_loading() && monitor.has_loaded());
        assert!(discover_port_drivers().len() < 2000);
    }

    #[test]
    fn a_live_event_does_not_hide_what_was_missed() {
        let at = |seconds: i64| UtcTime::from_parts(2026, 1, 1, 0, 0, 0).add_seconds(seconds as f64);
        for (last_seen, expected) in [(at(10), (1, false)), (UtcTime::MIN, (2, true))] {
            let monitor = monitor(last_seen);
            let reports = reports(&monitor);
            let inner = &monitor.inner;
            let seen = || inner.state.read(|s| s.last_seen_utc);
            // As `start` leaves them; then a live event arrives while history loads.
            *lock(&inner.missed_since) = Some(last_seen);
            *lock(&inner.started_utc) = at(50);
            mark_seen(inner, at(60));
            assert_eq!(seen(), last_seen, "were the app to end now, the next start would report them");
            let history = || vec![event(SYSTEM_LOG, at(5)), event(SYSTEM_LOG, at(20)), event(SYSTEM_LOG, at(60))];
            finish_pass(inner, history(), &[], at(0), &[]);
            assert_eq!(*lock(&reports), [expected]);
            assert!(seen() > at(60));
            finish_pass(inner, history(), &[], at(0), &[]);
            assert_eq!(lock(&reports).len(), 1, "reported once");
        }
    }

    #[test]
    fn a_log_that_cannot_be_read_keeps_its_events_and_is_tried_again() {
        let now = UtcTime::now();
        let failing = |read_again: Duration| {
            let mut monitor = monitor(now.add_seconds(-7200.0));
            let inner = Arc::get_mut(&mut monitor.inner).expect("not shared yet");
            inner.logs = [(NO_SUCH_LOG, "Level=1"); 2];
            inner.waits.read_again = read_again;
            *lock(&inner.missed_since) = Some(now.add_seconds(-7200.0));
            *lock(&inner.started_utc) = now;
            inner.store.add(event(NO_SUCH_LOG, now.add_seconds(-3600.0)));
            monitor
        };
        let failures = |monitor: &EventLogMonitor| lock(&monitor.inner.load).failures;

        let first = failing(Duration::from_secs(600));
        let reported = reports(&first);
        load_history(&first.inner);
        assert!(first.last_error().is_some_and(|e| e.starts_with("Could not read the DiskMonitor-No-Such-Log log: ")), "{:?}", first.last_error());
        assert_eq!(first.inner.store.snapshot().len(), 1);
        assert_eq!(first.inner.state.read(|s| s.last_seen_utc), now.add_seconds(-7200.0));
        assert!(lock(&reported).is_empty() && !first.is_loading() && lock(&first.inner.load).retrying);
        first.dispose();
        wait_until("the retry gives up when disposed of", || !lock(&first.inner.load).retrying);
        assert_eq!(failures(&first), 1, "without another pass");

        let second = failing(Duration::from_millis(1));
        let reported = reports(&second);
        load_history(&second.inner);
        wait_until("reported", || !lock(&reported).is_empty());
        assert_eq!((lock(&reported).clone(), failures(&second)), (vec![(1, false)], 1 + READ_RETRIES));
        wait_until("seen", || second.inner.state.read(|s| s.last_seen_utc) >= now);
        assert_eq!(second.inner.store.snapshot().len(), 1);
        // A pass that works starts the count again.
        finish_pass(&second.inner, Vec::new(), &[], now, &[]);
        assert_eq!(failures(&second), 0);
    }

    #[test]
    fn what_was_seen_is_written_once() {
        let monitor = monitor(UtcTime::now());
        let state = &monitor.inner.state;
        monitor.mark_seen(UtcTime::now().add_seconds(-1.0));
        assert!(!state.take_unsaved_change());
        monitor.mark_seen(UtcTime::now().add_seconds(1.0));
        assert!(state.take_unsaved_change());
    }

    #[test]
    fn no_request_to_load_is_lost() {
        let mut load = Load::default();
        assert!(load.begin(), "nothing was running");
        assert!(!load.begin() && !load.begin(), "one is running");
        assert!(load.end_pass(), "so it makes another pass");
        assert!(load.running && !load.end_pass());
        assert!(!load.running && load.begin(), "after its end the next request starts its own");
    }

    #[test]
    fn a_broken_subscription_is_reported_and_replaced() {
        let mut monitor = monitor(UtcTime::MIN);
        Arc::get_mut(&mut monitor.inner).expect("not shared yet").waits.watch_again = Duration::from_millis(1);
        monitor.reload();
        assert!(!monitor.is_live() && !monitor.is_loading(), "nothing happens before the start");
        monitor.start();
        assert!(monitor.is_live() && monitor.last_error().is_none(), "{:?}", monitor.last_error());
        assert!(lock(&monitor.inner.missed_since).is_none());

        let inner = &monitor.inner;
        lock(&inner.watches).recovering = true; // holds the recovery back
        let context = Box::into_raw(Box::new((inner.clone(), 0usize))) as *const c_void;
        unsafe { on_record(windows_sys::Win32::System::EventLog::EvtSubscribeActionError, context, 1717) };
        load_history(inner);
        assert!(!monitor.is_live());
        assert!(monitor.last_error().is_some_and(|e| e.starts_with("Could not watch the System log: ")), "reading the history does not repair it: {:?}", monitor.last_error());
        lock(&inner.watches).recovering = false;
        recover(inner);
        wait_until("live again", || monitor.is_live());
        assert_eq!(monitor.last_error(), None);
        wait_until("the recovery ended", || !lock(&inner.watches).recovering);
        monitor.dispose();
        assert!(!monitor.is_live());
        watch_logs(inner);
        assert!(!monitor.is_live(), "nothing is watched after the end");
    }

    #[test]
    fn a_log_that_cannot_be_watched_is_an_error() {
        let mut monitor = monitor(UtcTime::MIN);
        Arc::get_mut(&mut monitor.inner).expect("not shared yet").logs[0] = (NO_SUCH_LOG, "Level=1");
        monitor.start();
        assert!(!monitor.is_live(), "one of two logs is not enough");
        assert!(monitor.last_error().is_some_and(|e| e.starts_with("Could not watch the DiskMonitor-No-Such-Log log: ")), "{:?}", monitor.last_error());
        assert!(lock(&monitor.inner.watches).recovering);
    }
}
