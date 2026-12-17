//! Runs CHKDSK on behalf of the UI and the proactive scheduler, one volume at a time. When the app
//! is not elevated the work happens in an elevated helper process and its output is streamed back.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::helper::{self, HELPER_SWITCH, INSTANCE_SWITCH};
use super::progress::ChkdskProgress;
use super::runner::{self, RunError};
use super::{Cancel, ChkdskMode, ChkdskOutcome, ScanTrigger, task};
use crate::ipc::{LineReader, OverlappedPipe, UserSecurity, Wait};
use crate::notify::{NotificationService, SECONDS_PER_HOUR};
use crate::settings::SharedSettings;
use crate::state::{ScanRecord, StateStore};
use crate::time::{self, UtcTime};
use crate::{elevation, errlog, paths, strings};

const MAX_OUTPUT_LINES: usize = 4000;
const HELPER_CONNECT_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, PartialEq, Debug)]
pub struct ChkdskResult {
    pub volume: String,
    pub mode: ChkdskMode,
    pub exit_code: i32,
    pub clean: bool,
    pub cancelled: bool,
    pub automatic: bool,
    pub summary: String,
    pub error: Option<String>,
    pub outcome: ChkdskOutcome,
    pub trigger: ScanTrigger,
    pub started_utc: UtcTime,
}

#[derive(Default)]
struct RunState {
    cancel: Option<Cancel>,
    running_volume: Option<String>,
    running_mode: ChkdskMode,
    running_trigger: ScanTrigger,
    started_utc: UtcTime,
    waiting_for_approval: bool,
    command_line: String,
    progress_text: String,
    progress_percent: Option<i32>,
    tracker: Option<ChkdskProgress>,
    preview_time_left: Option<f64>,
    last_result: Option<ChkdskResult>,
    output: Vec<String>,
}

type Callback = Box<dyn Fn() + Send + Sync>;
type CompletedCallback = Box<dyn Fn(&ChkdskResult) + Send + Sync>;

pub struct ChkdskService {
    settings: SharedSettings,
    state: Arc<StateStore>,
    notifier: Arc<NotificationService>,
    queue: Mutex<()>,
    run: Mutex<RunState>,
    on_changed: Mutex<Vec<Callback>>,
    on_completed: Mutex<Vec<CompletedCallback>>,
}

impl ChkdskService {
    pub fn new(settings: SharedSettings, state: Arc<StateStore>, notifier: Arc<NotificationService>) -> Arc<Self> {
        Arc::new(ChkdskService {
            settings,
            state,
            notifier,
            queue: Mutex::new(()),
            run: Mutex::new(RunState::default()),
            on_changed: Mutex::new(Vec::new()),
            on_completed: Mutex::new(Vec::new()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called on a background thread whenever output, progress, or running state changes. Throttle in the UI.
    pub fn on_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.on_changed.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    pub fn on_completed(&self, callback: impl Fn(&ChkdskResult) + Send + Sync + 'static) {
        self.on_completed.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    fn changed(&self) {
        for callback in self.on_changed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback();
        }
    }

    pub fn is_running(&self) -> bool {
        self.lock().running_volume.is_some()
    }

    pub fn running_volume(&self) -> Option<String> {
        self.lock().running_volume.clone()
    }

    pub fn running_mode(&self) -> ChkdskMode {
        self.lock().running_mode
    }

    pub fn running_trigger(&self) -> ScanTrigger {
        self.lock().running_trigger
    }

    pub fn run_started_utc(&self) -> UtcTime {
        self.lock().started_utc
    }

    /// True while the run waits for the user to answer the administrator prompt.
    pub fn is_waiting_for_approval(&self) -> bool {
        self.lock().waiting_for_approval
    }

    pub fn command_line(&self) -> String {
        self.lock().command_line.clone()
    }

    pub fn progress_text(&self) -> String {
        self.lock().progress_text.clone()
    }

    pub fn progress_percent(&self) -> Option<i32> {
        self.lock().progress_percent
    }

    /// Estimated seconds left of the current run; `None` while unknown.
    pub fn time_left_seconds(&self) -> Option<f64> {
        let run = self.lock();
        run.tracker.as_ref().and_then(|t| t.time_left_seconds(time::now())).or(run.preview_time_left)
    }

    pub fn last_result(&self) -> Option<ChkdskResult> {
        self.lock().last_result.clone()
    }

    /// Output of the current or most recent run.
    pub fn output(&self) -> Vec<String> {
        self.lock().output.clone()
    }

    pub fn output_len(&self) -> usize {
        self.lock().output.len()
    }

    /// True if this request can start without a UAC prompt. Can block: never call from paint or layout.
    pub fn can_run_without_prompt(&self, mode: ChkdskMode) -> bool {
        elevation::is_elevated() || (mode.is_read_only() && task::is_registered(false))
    }

    /// Stops the current run. Only read-only scans are safe to interrupt.
    pub fn cancel(&self) {
        let cancel = {
            let run = self.lock();
            if run.running_volume.is_some() && run.running_mode.is_read_only() { run.cancel.clone() } else { None }
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// Queues a run on a new thread. The helper launch and the UAC prompt must never block the
    /// caller, which is usually the UI thread. The result arrives through `on_completed`.
    pub fn run_async(self: &Arc<Self>, volume: &str, mode: ChkdskMode, automatic: bool, trigger: ScanTrigger) {
        let service = self.clone();
        let volume = volume.to_string();
        std::thread::Builder::new()
            .name("chkdsk".into())
            .spawn(move || {
                service.run(&volume, mode, automatic, trigger);
            })
            .ok();
    }

    /// Shows a run in the UI without running anything: a run in progress when `result` is `None`,
    /// otherwise a finished one. Used by the screen harness only.
    #[allow(clippy::too_many_arguments)]
    pub fn load_preview(&self, command_line: &str, output: &[&str], percent: Option<i32>, result: Option<ChkdskResult>, progress_text: &str, started: Option<UtcTime>, time_left: Option<f64>) {
        {
            let mut run = self.lock();
            run.command_line = command_line.to_string();
            run.output = output.iter().map(|s| s.to_string()).collect();
            run.progress_percent = percent;
            run.tracker = None;
            run.preview_time_left = time_left;
            run.progress_text = progress_text.to_string();
            run.started_utc = started.unwrap_or_else(time::now);
            run.waiting_for_approval = false;
            match result {
                None => {
                    run.running_volume = Some(command_line.split(' ').find_map(|part| runner::normalize_volume(Some(part))).unwrap_or_else(|| "C:".into()));
                    run.running_mode = mode_from_arguments(command_line);
                    run.running_trigger = ScanTrigger::User;
                }
                Some(result) => {
                    run.running_volume = None;
                    run.last_result = Some(result);
                }
            }
        }
        self.changed();
    }

    /// Runs to completion on the calling thread (never the UI thread). Never fails; failures are in
    /// the result.
    pub fn run(&self, volume: &str, mode: ChkdskMode, automatic: bool, trigger: ScanTrigger) -> ChkdskResult {
        let trigger = if automatic && trigger == ScanTrigger::User { ScanTrigger::Routine } else { trigger };
        let letter = runner::normalize_volume(Some(volume)).unwrap_or_else(|| volume.to_string());
        let _queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let cancel = Cancel::new();
        let mute = self.notifier.suppress_rule("chkdsk:", Some(&letter), 24.0 * SECONDS_PER_HOUR);
        let started = time::now();
        {
            let mut run = self.lock();
            run.cancel = Some(cancel.clone());
            run.running_volume = Some(letter.clone());
            run.running_mode = mode;
            run.running_trigger = trigger;
            run.started_utc = started;
            run.waiting_for_approval = false;
            run.command_line.clear();
            run.progress_text = strings::SCAN_STARTING.into();
            run.progress_percent = None;
            run.tracker = Some(ChkdskProgress::new(mode));
            run.preview_time_left = None;
            run.output.clear();
        }
        self.changed();

        let more_resources = self.settings.read().is_ok_and(|s| s.scan_with_more_resources);
        let outcome = if elevation::is_elevated() {
            runner::run(&letter, mode, more_resources, &|c| self.on_started(c), &|l| self.add_line(l), &|p| self.on_progress(p), &cancel)
        } else {
            self.run_through_helper(&letter, mode, more_resources, &cancel)
        };
        let (exit_code, error, cancelled, declined) = match outcome {
            Ok(code) => (code, None, false, false),
            Err(RunError::Cancelled) => (-1, None, true, false),
            Err(RunError::Failed { message, declined }) => (-1, Some(message), false, declined),
        };

        let scheduled = was_scheduled(&self.output());
        let outcome = if error.is_some() {
            if declined { ChkdskOutcome::Declined } else { ChkdskOutcome::Failed }
        } else if cancelled {
            ChkdskOutcome::Cancelled
        } else if scheduled {
            ChkdskOutcome::Scheduled
        } else if mode.is_read_only() {
            if exit_code == 0 { ChkdskOutcome::Clean } else { ChkdskOutcome::Problems }
        } else {
            match exit_code {
                0 | 2 => ChkdskOutcome::Clean,
                1 => ChkdskOutcome::Fixed,
                _ => ChkdskOutcome::Failed,
            }
        };
        let clean = outcome == ChkdskOutcome::Clean;
        let summary = error.clone().unwrap_or_else(|| if cancelled { strings::SCAN_CANCELLED_SUMMARY.into() } else { summarize(mode, exit_code, scheduled).into() });
        let result = ChkdskResult {
            volume: letter.clone(),
            mode,
            exit_code,
            clean,
            cancelled,
            automatic,
            summary: summary.clone(),
            error,
            outcome,
            trigger,
            started_utc: started,
        };
        // A declined prompt or a cancelled scan changed nothing, so the last real result stays.
        if !matches!(outcome, ChkdskOutcome::Cancelled | ChkdskOutcome::Declined) {
            let record = ScanRecord {
                time_utc: time::now(),
                mode: mode.name().into(),
                exit_code,
                clean: clean || outcome == ChkdskOutcome::Fixed,
                automatic,
                summary,
                outcome: outcome.name().into(),
            };
            self.state.update(|s| s.scans.insert(&letter, record));
        }
        {
            let mut run = self.lock();
            run.cancel = None;
            run.running_volume = None;
            run.waiting_for_approval = false;
            run.progress_text.clear();
            run.progress_percent = None;
            run.tracker = None;
            run.last_result = Some(result.clone());
        }
        // The run's own result is reported directly; give the matching log record time to arrive.
        self.notifier.shorten(mute, 120.0);
        self.changed();
        for callback in self.on_completed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback(&result);
        }
        result
    }

    fn run_through_helper(&self, volume: &str, mode: ChkdskMode, more_resources: bool, cancel: &Cancel) -> Result<i32, RunError> {
        let sid = elevation::current_user_sid();
        let security = UserSecurity::new();
        let server = OverlappedPipe::create_server(&helper::pipe_name(sid, paths::dev_instance()), security.as_deref(), None, true, 1)
            .ok_or_else(|| RunError::failed(strings::ERROR_HELPER_NO_START))?;
        let server = Arc::new(server);

        // Prefer the registered task (no prompt). It only carries read-only scans.
        let through_task = mode.is_read_only() && task::is_registered(false) && task::start();
        let mut launcher = None;
        if !through_task {
            {
                let mut run = self.lock();
                run.waiting_for_approval = true;
                run.progress_text = strings::SCAN_WAITING_APPROVAL.into();
            }
            self.changed();
            let mut arguments = format!("{HELPER_SWITCH} --sid {sid} --volume {volume} --mode {}", mode.name());
            if more_resources {
                arguments.push_str(" --perf");
            }
            if let Some(name) = paths::dev_instance() {
                arguments.push_str(&format!(" {INSTANCE_SWITCH} {name}"));
            }
            launcher = Some(elevation::start_self_elevated(&arguments).ok_or(RunError::Failed { message: strings::ERROR_DECLINED.into(), declined: true })?);
        }

        let connected = wait_for_helper(&server, launcher.as_ref(), cancel);
        self.lock().waiting_for_approval = false;
        self.changed();
        connected?;

        if through_task && !server.write(format!("JOB|{volume}|{}\r\n", if more_resources { 1 } else { 0 }).as_bytes(), 30_000) {
            return Err(RunError::failed(strings::ERROR_HELPER_STOPPED));
        }
        {
            let server = server.clone();
            cancel.register(move || {
                // The helper may already have left.
                server.write(b"CANCEL\r\n", 5_000);
            });
        }
        let mut reader = LineReader::new(&server);
        while let Some(line) = reader.next_line(u32::MAX) {
            let bytes = line.as_bytes();
            if bytes.len() < 2 || bytes[1] != b'|' {
                continue;
            }
            let payload = &line[2..];
            match bytes[0] {
                b'S' => self.on_started(payload),
                b'O' => self.add_line(payload),
                // "percent|text"; the percentage is worked out here from the text (ChkdskProgress).
                b'P' => {
                    if let Some(split) = payload.find('|') {
                        self.on_progress(&payload[split + 1..]);
                    }
                }
                b'X' => {
                    if cancel.is_cancelled() {
                        return Err(RunError::Cancelled);
                    }
                    return Ok(payload.trim().parse().unwrap_or(-1));
                }
                b'E' => {
                    if cancel.is_cancelled() {
                        return Err(RunError::Cancelled);
                    }
                    return Err(RunError::failed(payload));
                }
                _ => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        Err(RunError::failed(strings::ERROR_HELPER_STOPPED))
    }

    fn on_started(&self, command_line: &str) {
        {
            let mut run = self.lock();
            run.command_line = command_line.to_string();
            run.progress_text = strings::SCAN_RUNNING_TEXT.into();
        }
        self.changed();
    }

    fn add_line(&self, line: &str) {
        {
            let mut run = self.lock();
            // chkdsk separates stages with blank lines; keep single ones, drop runs of them.
            if line.is_empty() && run.output.last().is_none_or(|last| last.is_empty()) {
                return;
            }
            if run.output.len() >= MAX_OUTPUT_LINES {
                run.output.drain(..MAX_OUTPUT_LINES / 4);
            }
            run.output.push(line.to_string());
            let now = time::now();
            let percent = run.tracker.as_mut().and_then(|tracker| {
                tracker.on_line(line, now);
                tracker.percent
            });
            if percent.is_some() {
                run.progress_percent = percent;
            }
        }
        self.changed();
    }

    fn on_progress(&self, text: &str) {
        {
            let mut run = self.lock();
            run.progress_text = text.to_string();
            let now = time::now();
            let percent = run.tracker.as_mut().and_then(|tracker| {
                tracker.on_progress(text, now);
                tracker.percent
            });
            if percent.is_some() {
                run.progress_percent = percent;
            }
        }
        self.changed();
    }
}

/// The helper may take a while to appear: the user has to answer the UAC prompt first.
fn wait_for_helper(server: &OverlappedPipe, launcher: Option<&elevation::Child>, cancel: &Cancel) -> Result<(), RunError> {
    let deadline = Instant::now() + HELPER_CONNECT_TIMEOUT;
    let mut grace: Option<Instant> = None;
    loop {
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        match server.accept(400) {
            Wait::Done(_) => return Ok(()),
            Wait::TimedOut => {}
            Wait::Failed(code) => {
                errlog::write("Scan helper", &crate::win::error_message(code));
                return Err(RunError::failed(strings::ERROR_HELPER_NO_START));
            }
            Wait::Stopped => return Err(RunError::Cancelled),
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(RunError::failed(strings::ERROR_HELPER_TIMEOUT));
        }
        // Give a helper that connected in its last moments the benefit of the doubt.
        let exited = launcher.is_some_and(|child| unsafe { WaitForSingleObject(child.raw(), 0) == WAIT_OBJECT_0 });
        if exited {
            let until = *grace.get_or_insert(now + Duration::from_millis(1500));
            if now >= until {
                return Err(RunError::failed(strings::ERROR_HELPER_NO_START));
            }
        }
    }
}

fn mode_from_arguments(command_line: &str) -> ChkdskMode {
    let lower = command_line.to_ascii_lowercase();
    if lower.contains("/spotfix") {
        ChkdskMode::SpotFix
    } else if lower.contains("/r") {
        ChkdskMode::FixAndRecover
    } else if lower.contains("/f") {
        ChkdskMode::Fix
    } else {
        ChkdskMode::Scan
    }
}

fn was_scheduled(output: &[String]) -> bool {
    output.iter().any(|line| {
        let lower = line.to_lowercase();
        lower.contains("next time the system restarts") && lower.contains("will be checked")
    })
}

fn summarize(mode: ChkdskMode, exit_code: i32, scheduled: bool) -> &'static str {
    if scheduled {
        return strings::SUMMARY_SCHEDULED;
    }
    if mode.is_read_only() {
        return if exit_code == 0 { strings::SUMMARY_SCAN_CLEAN } else { strings::SUMMARY_SCAN_PROBLEMS };
    }
    match exit_code {
        0 => strings::SUMMARY_REPAIR_CLEAN,
        1 => strings::SUMMARY_REPAIR_FIXED,
        2 => strings::SUMMARY_REPAIR_CLEANUP_SKIPPED,
        _ => strings::SUMMARY_REPAIR_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_summaries() {
        assert_eq!(mode_from_arguments("chkdsk C: /scan"), ChkdskMode::Scan);
        assert_eq!(mode_from_arguments("chkdsk C: /spotfix"), ChkdskMode::SpotFix);
        assert_eq!(mode_from_arguments("chkdsk D: /f"), ChkdskMode::Fix);
        assert_eq!(mode_from_arguments("chkdsk D: /r"), ChkdskMode::FixAndRecover);
        assert!(was_scheduled(&["This volume will be checked the next time the system restarts.".into()]));
        assert_eq!(summarize(ChkdskMode::Fix, 2, false), strings::SUMMARY_REPAIR_CLEANUP_SKIPPED);
    }
}
