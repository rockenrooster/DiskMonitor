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
    /// The elevated helper did not start or answer, so another volume would go the same way.
    pub no_helper: bool,
}

/// How far a reader has got with the output of a run ([`ChkdskService::output_after`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct OutputMark {
    run: u64,
    /// Lines dropped from the start of the run's output when the reader last looked.
    trimmed: usize,
    /// Lines the reader has, the dropped ones included.
    read: usize,
}

#[derive(Default)]
struct RunState {
    /// Counts the runs, so a reader of the output notices a new one.
    id: u64,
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
    /// Lines of this run dropped from the start of `output`.
    trimmed: usize,
}

impl RunState {
    /// Starts the output of another run.
    fn new_output(&mut self, lines: Vec<String>) {
        self.id += 1;
        self.output = lines;
        self.trimmed = 0;
    }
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

    /// Which run it is and whether it is going. Differs once a run starts or ends, and stays the same
    /// while it only makes progress.
    pub fn run_mark(&self) -> (u64, bool) {
        let run = self.lock();
        (run.id, run.running_volume.is_some())
    }

    /// The volume a repair is changing right now: neither it nor the PC should be stopped.
    pub fn repairing_volume(&self) -> Option<String> {
        let run = self.lock();
        run.running_volume.clone().filter(|_| !run.running_mode.is_read_only() && !run.waiting_for_approval)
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

    /// The lines added since `mark`, and the mark for the next call. `true` means they replace what
    /// the reader has: another run started, or the oldest lines were dropped.
    pub fn output_after(&self, mark: OutputMark) -> (OutputMark, bool, Vec<String>) {
        let run = self.lock();
        let next = OutputMark { run: run.id, trimmed: run.trimmed, read: run.trimmed + run.output.len() };
        let replace = (mark.run, mark.trimmed) != (run.id, run.trimmed);
        let known = if replace { 0 } else { mark.read - run.trimmed };
        (next, replace, run.output[known..].to_vec())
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
            run.new_output(output.iter().map(|s| s.to_string()).collect());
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
            run.new_output(Vec::new());
        }
        self.changed();

        let more_resources = self.settings.read().is_ok_and(|s| s.scan_with_more_resources);
        let ran = if elevation::is_elevated() {
            runner::run(&letter, mode, more_resources, &|c| self.on_started(c), &|l| self.add_line(l), &|p| self.on_progress(p), &cancel)
        } else {
            self.run_through_helper(&letter, mode, more_resources, &cancel)
        };
        let no_helper = matches!(ran, Err(RunError::NoHelper(_)));
        let (exit_code, outcome, summary, error) = match ran {
            Ok(code) => {
                let (outcome, summary) = conclude(mode, code, &self.output());
                (code, outcome, summary.to_string(), None)
            }
            Err(RunError::Cancelled) => (-1, ChkdskOutcome::Cancelled, strings::SCAN_CANCELLED_SUMMARY.to_string(), None),
            Err(RunError::Declined) => (-1, ChkdskOutcome::Declined, strings::ERROR_DECLINED.to_string(), Some(strings::ERROR_DECLINED.to_string())),
            Err(RunError::NoHelper(message) | RunError::Failed(message)) => (-1, ChkdskOutcome::Failed, message.clone(), Some(message)),
        };
        let clean = outcome == ChkdskOutcome::Clean;
        let result = ChkdskResult {
            volume: letter.clone(),
            mode,
            exit_code,
            clean,
            cancelled: outcome == ChkdskOutcome::Cancelled,
            automatic,
            summary: summary.clone(),
            error,
            outcome,
            trigger,
            started_utc: started,
            no_helper,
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
            .ok_or_else(|| RunError::NoHelper(strings::ERROR_HELPER_NO_START.into()))?;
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
            launcher = Some(elevation::start_self_elevated(&arguments).ok_or(RunError::Declined)?);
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
                run.trimmed += MAX_OUTPUT_LINES / 4;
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
                return Err(RunError::NoHelper(strings::ERROR_HELPER_NO_START.into()));
            }
            Wait::Stopped => return Err(RunError::Cancelled),
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(RunError::NoHelper(strings::ERROR_HELPER_TIMEOUT.into()));
        }
        // Give a helper that connected in its last moments the benefit of the doubt.
        let exited = launcher.is_some_and(|child| unsafe { WaitForSingleObject(child.raw(), 0) == WAIT_OBJECT_0 });
        if exited {
            let until = *grace.get_or_insert(now + Duration::from_millis(1500));
            if now >= until {
                return Err(RunError::NoHelper(strings::ERROR_HELPER_NO_START.into()));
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

/// What a run that ended by itself says about the volume, and the sentence that explains it.
fn conclude(mode: ChkdskMode, exit_code: i32, output: &[String]) -> (ChkdskOutcome, &'static str) {
    if was_scheduled(output) {
        return (ChkdskOutcome::Scheduled, strings::SUMMARY_SCHEDULED);
    }
    if mode.is_read_only() {
        return match exit_code {
            0 => (ChkdskOutcome::Clean, strings::SUMMARY_SCAN_CLEAN),
            _ => match why_not_checked(output) {
                Some(reason) => (ChkdskOutcome::Failed, reason),
                None => (ChkdskOutcome::Problems, strings::SUMMARY_SCAN_PROBLEMS),
            },
        };
    }
    match exit_code {
        0 => (ChkdskOutcome::Clean, strings::SUMMARY_REPAIR_CLEAN),
        1 => (ChkdskOutcome::Fixed, strings::SUMMARY_REPAIR_FIXED),
        2 => (ChkdskOutcome::Clean, strings::SUMMARY_REPAIR_CLEANUP_SKIPPED),
        _ => (ChkdskOutcome::Failed, strings::SUMMARY_REPAIR_FAILED),
    }
}

/// CHKDSK's exit code is the same when it found problems and when it could not look for any; only its
/// text tells them apart. The reason a read-only run did not check the volume, or `None` when it
/// reports problems, or says nothing known (then the exit code counts, as it does on a Windows in
/// another language).
fn why_not_checked(output: &[String]) -> Option<&'static str> {
    const FOUND: [&str; 4] = ["found problems", "found errors", "errors found", "with the /f"];
    const NOT_CHECKED: [&str; 8] = [
        "cannot open volume for direct access",
        "cannot run disk checking on this volume",
        "disk checking is not available",
        "cannot be checked with this version",
        "unable to obtain a handle",
        "an unspecified error occurred",
        "insufficient memory",
        "cannot lock",
    ];
    // Joined with spaces: CHKDSK breaks long sentences across lines.
    let text = output.join(" ").to_lowercase();
    let says = |parts: &[&str]| parts.iter().any(|part| text.contains(part));
    if says(&FOUND) {
        None
    } else if says(&["snapshot error"]) {
        Some(strings::SUMMARY_NO_SNAPSHOT)
    } else {
        says(&NOT_CHECKED).then_some(strings::SUMMARY_NOT_CHECKED)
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
        let scheduled = lines("This volume will be checked the next time the system restarts.");
        assert_eq!(conclude(ChkdskMode::Fix, 3, &scheduled), (ChkdskOutcome::Scheduled, strings::SUMMARY_SCHEDULED));
        assert_eq!(conclude(ChkdskMode::Fix, 2, &[]), (ChkdskOutcome::Clean, strings::SUMMARY_REPAIR_CLEANUP_SKIPPED));
        assert_eq!(conclude(ChkdskMode::Fix, 1, &[]), (ChkdskOutcome::Fixed, strings::SUMMARY_REPAIR_FIXED));
        assert_eq!(conclude(ChkdskMode::Scan, 0, &[]), (ChkdskOutcome::Clean, strings::SUMMARY_SCAN_CLEAN));
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    #[test]
    fn a_scan_that_could_not_run_is_no_finding() {
        let conclude = |text: &str| conclude(ChkdskMode::Scan, 3, &lines(text));
        let no_snapshot = "The type of the file system is NTFS.\nInsufficient storage available to create either the shadow copy storage file or other\nshadow copy data.\n\n\
            A snapshot error occured while scanning this drive. Run an offline scan and fix.";
        assert_eq!(conclude(no_snapshot), (ChkdskOutcome::Failed, strings::SUMMARY_NO_SNAPSHOT));
        for text in [
            "Cannot open volume for direct access.",
            "Windows cannot run disk checking on this\nvolume because it is write protected.",
            "Disk checking is not available on RAW drives.",
            "The volume is in use by another process. Chkdsk CANNOT LOCK the current drive.",
            "Insufficient memory.",
            "An unspecified error occurred (766f6c756d652e63 47e).",
        ] {
            assert_eq!(conclude(text), (ChkdskOutcome::Failed, strings::SUMMARY_NOT_CHECKED), "{text}");
        }
        // Problems stay problems, whatever else the output mentions.
        let problems = (ChkdskOutcome::Problems, strings::SUMMARY_SCAN_PROBLEMS);
        assert_eq!(conclude("Windows has scanned the file system and found problems.\nRun CHKDSK with the /spotfix option to fix them."), problems);
        assert_eq!(conclude("Insufficient memory to continue.\nErrors found.  CHKDSK cannot continue in read-only mode."), problems);
        assert_eq!(conclude("A snapshot error occured.\nRun CHKDSK with the /F (fix) option to correct these."), problems);
        assert_eq!(conclude("Des problèmes ont été trouvés."), problems, "another language: the exit code counts");
    }

    fn service() -> Arc<ChkdskService> {
        let settings = SharedSettings::default();
        let state = Arc::new(StateStore::with_state(Default::default(), false));
        let notifier = Arc::new(NotificationService::new(settings.clone(), state.clone(), Arc::new(|_| {})));
        ChkdskService::new(settings, state, notifier)
    }

    #[test]
    fn a_reader_of_the_output_gets_only_what_is_new() {
        let service = service();
        assert_eq!(service.output_after(OutputMark::default()), (OutputMark::default(), false, Vec::new()), "nothing ran yet");
        service.load_preview("C: /scan", &["one", "two"], None, None, "", None, None);
        let (mark, replace, new) = service.output_after(OutputMark::default());
        assert_eq!((replace, new), (true, vec!["one".to_string(), "two".to_string()]));
        assert_eq!(service.output_after(mark), (mark, false, Vec::new()));
        service.add_line("three");
        let (mark, replace, new) = service.output_after(mark);
        assert_eq!((replace, new), (false, vec!["three".to_string()]));

        // The oldest lines are dropped at the limit: the reader starts over with what is left.
        for i in 3..MAX_OUTPUT_LINES {
            service.add_line(&format!("line {i}"));
        }
        let (mark, replace, new) = service.output_after(mark);
        assert_eq!((replace, new.len()), (false, MAX_OUTPUT_LINES - 3));
        service.add_line("one more");
        let (mark, replace, new) = service.output_after(mark);
        assert_eq!((replace, new.len(), new.last().map(String::as_str)), (true, MAX_OUTPUT_LINES * 3 / 4 + 1, Some("one more")));
        service.add_line("and another");
        let (mark, replace, new) = service.output_after(mark);
        assert_eq!((replace, new), (false, vec!["and another".to_string()]));

        // Another run, even one with as many lines, replaces everything.
        service.load_preview("D: /scan", &["other"], None, None, "", None, None);
        assert_eq!(service.output_after(mark).1, true);
    }

    #[test]
    fn progress_is_no_other_run() {
        let service = service();
        let idle = service.run_mark();
        service.load_preview("C: /scan", &[], Some(1), None, "", None, None);
        let running = service.run_mark();
        assert_ne!(idle, running);
        service.add_line("Stage 1");
        service.on_progress("Progress: 100 of 200 done; Stage: 50%; Total: 10%; ETA:   0:00:10 ..");
        assert_eq!(service.run_mark(), running);
        service.lock().running_volume = None;
        assert_ne!(service.run_mark(), running, "it ended");
        // The next volume of a run over all of them can start before anyone looked.
        service.load_preview("D: /scan", &[], None, None, "", None, None);
        assert_ne!(service.run_mark(), running);
    }

    #[test]
    fn only_a_repair_at_work_keeps_the_pc_on() {
        let service = service();
        assert_eq!(service.repairing_volume(), None);
        service.load_preview("C: /scan", &[], None, None, "", None, None);
        assert_eq!(service.repairing_volume(), None);
        service.load_preview("D: /f", &[], None, None, "", None, None);
        assert_eq!(service.repairing_volume().as_deref(), Some("D:"));
        service.lock().waiting_for_approval = true;
        assert_eq!(service.repairing_volume(), None, "nothing runs before the prompt is answered");
    }
}
