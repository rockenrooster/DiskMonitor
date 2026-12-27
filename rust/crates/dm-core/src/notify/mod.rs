//! Decides which events deserve a toast (tier options, snooze, quiet hours, repeat grouping, burst
//! limit) and shows them. Safe to call from any thread. Toast text never contains the raw event
//! message, file names or paths: toasts can appear on the lock screen.

pub mod links;
pub mod shell;
pub mod toast;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::chkdsk::service::ChkdskResult;
use crate::events::{DiskEvent, Tier};
use crate::format;
use crate::settings::{SharedSettings, TierOptions};
use crate::state::StateStore;
use crate::strings;
use crate::time::{self, TICKS_PER_HOUR, TICKS_PER_MINUTE, TICKS_PER_SECOND, UtcTime};
use crate::update::crypto;
use crate::win::strip_prefix_ignore_case;
use toast::ToastSetting;

const MAX_TOASTS_PER_MINUTE: usize = 4;
const MINUTES_PER_DAY: i32 = 24 * 60;
const BURST_NOTICE_INTERVAL: i64 = 5 * TICKS_PER_MINUTE;

/// A toast button. A dismiss button closes the toast without waking the app.
#[derive(Clone, PartialEq, Debug)]
pub struct ToastAction {
    pub label: String,
    pub uri: String,
    pub dismiss: bool,
}

impl ToastAction {
    fn open(label: impl Into<String>, uri: String) -> Self {
        ToastAction { label: label.into(), uri, dismiss: false }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct ToastRequest {
    pub title: String,
    pub line1: String,
    pub line2: String,
    pub attribution: String,
    pub launch_uri: String,
    pub actions: Vec<ToastAction>,
    pub silent: bool,
    pub sticky: bool,
    pub tag: Option<String>,
    pub group: String,
    pub tier: Option<Tier>,
    /// Set for test toasts, which show whatever the snooze and quiet hours say.
    pub ignore_quiet_hours: bool,
}

impl Default for ToastRequest {
    fn default() -> Self {
        ToastRequest {
            title: String::new(),
            line1: String::new(),
            line2: String::new(),
            attribution: String::new(),
            launch_uri: String::new(),
            actions: Vec::new(),
            silent: false,
            sticky: false,
            tag: None,
            group: "events".into(),
            tier: None,
            ignore_quiet_hours: false,
        }
    }
}

struct RepeatEntry {
    last_shown: UtcTime,
    suppressed: i64,
}

/// A temporary mute for one rule family on one volume.
struct Suppression {
    id: u64,
    rule_prefix: String,
    volume: Option<String>,
    until: UtcTime,
}

struct Inner {
    recent: HashMap<String, RepeatEntry>,
    /// When the toasts of the last minute were shown, and their tiers.
    shown_times: VecDeque<(UtcTime, Tier)>,
    suppressions: Vec<Suppression>,
    last_burst_notice: UtcTime,
    snooze_until: UtcTime,
}

/// What happens to an event that may notify.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Decision {
    /// Its toast shows; `repeats` earlier ones were held back since the problem's last toast.
    Show { repeats: i64 },
    /// Too many toasts in a minute: one notice says so instead.
    BurstNotice,
    /// Nothing shows; it counts towards the problem's next toast.
    HoldBack,
}

pub type PostToUi = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;
type Balloon = Arc<dyn Fn(&str, &str, Option<Tier>) -> bool + Send + Sync>;

pub struct NotificationService {
    settings: SharedSettings,
    state: Arc<StateStore>,
    post_to_ui: PostToUi,
    inner: Mutex<Inner>,
    next_suppression: AtomicU64,
    enabled: AtomicBool,
    last_error: Arc<Mutex<Option<String>>>,
    balloon: Arc<Mutex<Option<Balloon>>>,
    on_snooze_changed: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl NotificationService {
    pub fn new(settings: SharedSettings, state: Arc<StateStore>, post_to_ui: PostToUi) -> Self {
        let snooze_until = state.read(|s| s.snooze_until_utc);
        NotificationService {
            settings,
            state,
            post_to_ui,
            inner: Mutex::new(Inner {
                recent: HashMap::new(),
                shown_times: VecDeque::new(),
                suppressions: Vec::new(),
                last_burst_notice: UtcTime::MIN,
                snooze_until,
            }),
            next_suppression: AtomicU64::new(1),
            enabled: AtomicBool::new(true),
            last_error: Arc::new(Mutex::new(None)),
            balloon: Arc::new(Mutex::new(None)),
            on_snooze_changed: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called on the caller's thread when the snooze starts or ends.
    pub fn on_snooze_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.on_snooze_changed.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    /// False in demo, render and self-check runs, where nothing may reach the user's screen.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Used when Windows rejects a toast: title, body, tier. Returns true if shown.
    pub fn set_balloon_fallback(&self, fallback: impl Fn(&str, &str, Option<Tier>) -> bool + Send + Sync + 'static) {
        *self.balloon.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(fallback));
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn snooze_until_utc(&self) -> UtcTime {
        self.lock().snooze_until
    }

    pub fn is_snoozed(&self) -> bool {
        time::now() < self.snooze_until_utc()
    }

    /// True while quiet hours are on and the local time is inside them.
    pub fn is_quiet_time(&self) -> bool {
        let (enabled, start, end) = {
            let s = self.settings.read().unwrap_or_else(|e| e.into_inner());
            (s.quiet_hours_enabled, s.quiet_hours_start, s.quiet_hours_end)
        };
        enabled && is_within_quiet_hours(start, end, time::now().to_local().minute_of_day() as i32)
    }

    /// Silences toasts for `seconds`; `None` resumes them. Events are still recorded.
    pub fn snooze(&self, seconds: Option<f64>) {
        self.snooze_until(seconds.map_or(UtcTime::MIN, |s| time::now().add_seconds(s)));
    }

    /// Silences toasts until a moment; `UtcTime::MIN` resumes them.
    pub fn snooze_until(&self, until: UtcTime) {
        self.lock().snooze_until = until;
        self.state.update(|s| s.snooze_until_utc = until);
        for callback in self.on_snooze_changed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            callback();
        }
    }

    /// Holds back toasts for matching events, used while a CHKDSK run reports its own result.
    pub fn suppress_rule(&self, rule_prefix: &str, volume: Option<&str>, seconds: f64) -> u64 {
        let id = self.next_suppression.fetch_add(1, Ordering::Relaxed);
        let until = UtcTime::now().add_seconds(seconds);
        self.lock().suppressions.push(Suppression { id, rule_prefix: rule_prefix.to_string(), volume: volume.map(String::from), until });
        id
    }

    /// Ends a suppression after `seconds` instead of its original duration.
    pub fn shorten(&self, id: u64, seconds: f64) {
        let until = UtcTime::now().add_seconds(seconds);
        if let Some(suppression) = self.lock().suppressions.iter_mut().find(|s| s.id == id) {
            suppression.until = until;
        }
    }

    fn options_for(&self, tier: Tier) -> TierOptions {
        *self.settings.read().unwrap_or_else(|e| e.into_inner()).options_for(tier)
    }

    pub fn notify_event(&self, item: &DiskEvent) {
        let options = self.options_for(item.tier);
        if !options.toast {
            return;
        }
        let coalesce_minutes = self.settings.read().map_or(15, |s| s.coalesce_minutes);
        let decision = {
            let mut inner = self.lock();
            let now = UtcTime::now();
            if time::now() < inner.snooze_until || is_suppressed(&mut inner, item, now) {
                return;
            }
            decide(&mut inner, &item.group_key(), item.tier, coalesce_minutes, now)
        };
        match decision {
            Decision::HoldBack => {}
            Decision::Show { repeats } => self.show(build_event_toast(item, repeats, options)),
            Decision::BurstNotice => self.show(ToastRequest {
                title: strings::TOAST_BURST_TITLE.into(),
                line1: strings::TOAST_BURST_LINE1.into(),
                line2: strings::TOAST_BURST_LINE2.into(),
                attribution: strings::APP_NAME.into(),
                launch_uri: links::for_page("Events"),
                actions: vec![ToastAction::open(strings::ACTION_REVIEW_EVENTS, links::for_page("Events"))],
                silent: true,
                tag: Some("burst".into()),
                tier: Some(item.tier),
                ..Default::default()
            }),
        }
    }

    /// One summary toast for problems logged while the app was not running.
    pub fn notify_missed(&self, missed: &[DiskEvent], first_run: bool) {
        let Some(highest) = missed.iter().map(|e| e.tier).max() else {
            return;
        };
        let options = self.options_for(highest);
        if !options.toast || self.is_snoozed() {
            return;
        }
        let breakdown: Vec<String> = Tier::DESCENDING
            .iter()
            .map(|&tier| (tier, missed.iter().filter(|e| e.tier == tier).count()))
            .filter(|(_, count)| *count > 0)
            .map(|(tier, count)| strings::toast_missed_part(count as i64, tier))
            .collect();
        // The newest event (the first of equals, as C#'s MaxBy).
        let mut newest = &missed[0];
        for event in missed {
            if event.time_utc > newest.time_utc {
                newest = event;
            }
        }
        self.show(ToastRequest {
            title: strings::toast_missed_title(missed.len() as i64, first_run),
            line1: breakdown.join(", "),
            line2: strings::toast_latest(&newest.title, &newest.device_text),
            attribution: strings::APP_NAME.into(),
            launch_uri: links::for_page("Events"),
            actions: vec![ToastAction::open(strings::ACTION_REVIEW_EVENTS, links::for_page("Events"))],
            silent: !options.sound,
            sticky: options.sticky,
            tag: Some("missed".into()),
            tier: Some(highest),
            ..Default::default()
        });
    }

    pub fn notify_scan_result(&self, result: &ChkdskResult) {
        if self.is_snoozed() {
            return;
        }
        let high_sound = self.settings.read().map_or(true, |s| s.high.sound);
        self.show(scan_result_toast(result, high_sound));
    }

    /// Offers a scan when one is wanted but cannot run without an administrator prompt.
    pub fn notify_scan_wanted(&self, volume: &str, reason: &str) {
        if self.is_snoozed() {
            return;
        }
        self.show(ToastRequest {
            title: strings::toast_scan_wanted_title(volume),
            line1: reason.to_string(),
            line2: strings::TOAST_SCAN_WANTED_LINE2.into(),
            attribution: strings::ATTRIBUTION_CHECK_DISK.into(),
            launch_uri: links::for_scan(volume),
            actions: vec![
                ToastAction::open(strings::action_scan_volume(volume), links::for_scan(volume)),
                ToastAction { label: strings::ACTION_NOT_NOW.into(), uri: String::new(), dismiss: true },
            ],
            silent: true,
            tag: Some(format!("scan-ask-{}", volume.trim_end_matches(':'))),
            group: "scans".into(),
            ..Default::default()
        });
    }

    pub fn notify_routine_scan_due(&self) {
        if self.is_snoozed() {
            return;
        }
        self.show(ToastRequest {
            title: strings::TOAST_ROUTINE_TITLE.into(),
            line1: strings::TOAST_ROUTINE_LINE1.into(),
            attribution: strings::ATTRIBUTION_CHECK_DISK.into(),
            launch_uri: links::for_page("CheckDisk"),
            actions: vec![ToastAction::open(strings::ACTION_OPEN_CHECK_DISK, links::for_page("CheckDisk"))],
            silent: true,
            tag: Some("routine".into()),
            group: "scans".into(),
            ..Default::default()
        });
    }

    pub fn notify_update_available(&self, version: &str) {
        self.show(ToastRequest {
            title: strings::toast_update_title(version),
            line1: strings::TOAST_UPDATE_LINE1.into(),
            attribution: strings::APP_NAME.into(),
            launch_uri: links::for_page("Settings"),
            actions: vec![ToastAction::open(strings::ACTION_OPEN_SETTINGS, links::for_page("Settings"))],
            silent: true,
            tag: Some("update".into()),
            group: "app".into(),
            ..Default::default()
        });
    }

    /// Shows a sample toast for a tier, ignoring snooze and quiet hours, so its options can be tried out.
    pub fn send_test(&self, tier: Tier) {
        let options = self.options_for(tier);
        self.show(ToastRequest {
            title: strings::toast_test_title(tier),
            line1: strings::TOAST_TEST_LINE1.into(),
            line2: strings::toast_test_line2(tier),
            attribution: strings::ATTRIBUTION_TEST.into(),
            launch_uri: links::for_page("Settings"),
            actions: vec![ToastAction::open(strings::ACTION_OPEN_APP, links::for_page("Overview"))],
            silent: !options.sound,
            sticky: options.sticky,
            tag: Some("test".into()),
            group: "app".into(),
            tier: Some(tier),
            ignore_quiet_hours: true,
        });
    }

    /// What Windows allows; call on the UI thread.
    pub fn query_windows_setting(&self) -> ToastSetting {
        if self.is_enabled() { toast::query_setting(&shell::app_user_model_id()) } else { ToastSetting::Unknown }
    }

    fn show(&self, mut request: ToastRequest) {
        if !self.is_enabled() {
            return;
        }
        // During quiet hours a toast lands silently in the notification centre without popping up.
        // A Critical one still pops up when the user allows it. Balloons always pop up, so they are skipped.
        let allow_critical = self.settings.read().map_or(true, |s| s.quiet_hours_allow_critical);
        let quiet = !request.ignore_quiet_hours && self.is_quiet_time() && !(request.tier == Some(Tier::Critical) && allow_critical);
        if quiet {
            request.silent = true;
            request.sticky = false;
        }
        let last_error = self.last_error.clone();
        let balloon = self.balloon.clone();
        (self.post_to_ui)(Box::new(move || {
            let hr = toast::show(&shell::app_user_model_id(), &build_xml(&request), request.tag.as_deref(), Some(&request.group), quiet);
            if hr >= 0 {
                *last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            }
            let message = strings::toast_rejected(hr);
            crate::errlog::write("Toast", &message);
            *last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
            if !quiet {
                let body: Vec<&str> = [request.line1.as_str(), request.line2.as_str()].into_iter().filter(|l| !l.is_empty()).collect();
                let fallback = balloon.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(fallback) = fallback {
                    fallback(&request.title, &body.join("\r\n"), request.tier);
                }
            }
        }));
    }
}

/// Whether `now` (minutes after midnight) falls in the window from `start` to `end`. A window
/// that crosses midnight works; a window whose start equals its end is empty (quiet hours off).
pub fn is_within_quiet_hours(start: i32, end: i32, now: i32) -> bool {
    let wrap = |value: i32| ((value % MINUTES_PER_DAY) + MINUTES_PER_DAY) % MINUTES_PER_DAY;
    let (start, end, now) = (wrap(start), wrap(end), wrap(now));
    if start == end {
        return false;
    }
    if start < end { now >= start && now < end } else { now >= start || now < end }
}

/// Whether a problem (`group_key`) notifies now, and the bookkeeping that goes with the answer. Only
/// toasts at least as urgent count against the limit, so a run of warnings never hides a failing
/// drive. What is held back was not shown: the problem's next toast is no repeat of it, and says how
/// many came before.
fn decide(inner: &mut Inner, group_key: &str, tier: Tier, coalesce_minutes: i32, now: UtcTime) -> Decision {
    // After the clock is set back these times lie in the future; they count as long ago.
    let within = |since: UtcTime, ticks: i64| (0..ticks).contains(&(now.0 - since.0));
    let Inner { recent, shown_times, last_burst_notice, .. } = inner;
    if recent.len() > 512 && !recent.contains_key(group_key) {
        recent.retain(|_, entry| entry.suppressed > 0 || within(entry.last_shown, 6 * TICKS_PER_HOUR));
    }
    let entry = recent.entry(group_key.to_string()).or_insert(RepeatEntry { last_shown: UtcTime::MIN, suppressed: 0 });
    if within(entry.last_shown, coalesce_minutes as i64 * TICKS_PER_MINUTE) {
        entry.suppressed += 1;
        return Decision::HoldBack;
    }
    shown_times.retain(|(shown, _)| within(*shown, TICKS_PER_MINUTE));
    if shown_times.iter().filter(|(_, shown)| *shown >= tier).count() >= MAX_TOASTS_PER_MINUTE {
        entry.suppressed += 1;
        if within(*last_burst_notice, BURST_NOTICE_INTERVAL) {
            return Decision::HoldBack;
        }
        *last_burst_notice = now;
        return Decision::BurstNotice;
    }
    shown_times.push_back((now, tier));
    entry.last_shown = now;
    Decision::Show { repeats: std::mem::take(&mut entry.suppressed) }
}

fn is_suppressed(inner: &mut Inner, item: &DiskEvent, now: UtcTime) -> bool {
    inner.suppressions.retain(|s| s.until > now);
    inner.suppressions.iter().any(|s| {
        strip_prefix_ignore_case(&item.rule_id, &s.rule_prefix).is_some()
            && match (&s.volume, &item.volume) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => true,
            }
    })
}

/// The toast for one event. Line 1 names the device (or the kind of problem), line 2 says what to
/// do. The event message never appears: it can hold file names and paths.
pub fn build_event_toast(item: &DiskEvent, repeats: i64, options: TierOptions) -> ToastRequest {
    let mut actions = vec![ToastAction::open(strings::ACTION_VIEW_DETAILS, links::for_event(&item.key))];
    if item.suggest_scan
        && let Some(volume) = &item.volume
    {
        actions.push(ToastAction::open(strings::action_scan_volume(volume), links::for_scan(volume)));
    }
    ToastRequest {
        title: strings::toast_event_title(item.tier, &item.title, repeats),
        line1: if item.device_text.is_empty() { strings::kind_name(item.kind).into() } else { item.device_text.clone() },
        line2: format::single_line(&item.advice, 180),
        attribution: if item.synthetic { strings::ATTRIBUTION_HEALTH_CHECK.into() } else { strings::attribution_log(&item.log, &item.provider, item.event_id) },
        launch_uri: links::for_event(&item.key),
        actions,
        silent: !options.sound,
        sticky: options.sticky,
        tag: Some(hash_tag(&item.group_key())),
        tier: Some(item.tier),
        ..Default::default()
    }
}

/// The first 8 bytes of the key's SHA-256, as uppercase hex.
fn hash_tag(key: &str) -> String {
    crypto::sha256(key.as_bytes()).map(|digest| crypto::hex(&digest[..8]).to_uppercase()).unwrap_or_default()
}

pub fn build_xml(request: &ToastRequest) -> String {
    let mut xml = String::with_capacity(1024);
    xml.push_str("<toast activationType=\"protocol\" launch=\"");
    xml.push_str(&escape(&request.launch_uri));
    xml.push('"');
    if request.sticky && !request.actions.is_empty() {
        xml.push_str(" scenario=\"reminder\"");
    }
    xml.push_str("><visual><binding template=\"ToastGeneric\">");
    xml.push_str(&format!("<text>{}</text>", escape(&request.title)));
    for line in [&request.line1, &request.line2] {
        if !line.is_empty() {
            xml.push_str(&format!("<text>{}</text>", escape(line)));
        }
    }
    if !request.attribution.is_empty() {
        xml.push_str(&format!("<text placement=\"attribution\">{}</text>", escape(&request.attribution)));
    }
    xml.push_str("</binding></visual>");
    if !request.actions.is_empty() {
        xml.push_str("<actions>");
        for action in request.actions.iter().take(5) {
            xml.push_str("<action content=\"");
            xml.push_str(&escape(&action.label));
            if action.dismiss {
                xml.push_str("\" activationType=\"system\" arguments=\"dismiss\"/>");
            } else {
                xml.push_str("\" activationType=\"protocol\" arguments=\"");
                xml.push_str(&escape(&action.uri));
                xml.push_str("\"/>");
            }
        }
        xml.push_str("</actions>");
    }
    xml.push_str(if request.silent { "<audio silent=\"true\"/>" } else { "<audio src=\"ms-winsoundevent:Notification.Default\"/>" });
    xml.push_str("</toast>");
    xml
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            // Control characters other than tab and line breaks are not legal in XML 1.0.
            c if c >= ' ' || matches!(c, '\t' | '\n' | '\r') => escaped.push(c),
            _ => {}
        }
    }
    escaped
}

/// Seconds in a duration of hours, for callers of `suppress_rule` and `snooze`.
pub const SECONDS_PER_HOUR: f64 = (TICKS_PER_HOUR / TICKS_PER_SECOND) as f64;

/// The notification for a finished scan or repair. It asks for attention only when something is left to do.
fn scan_result_toast(result: &ChkdskResult, high_sound: bool) -> ToastRequest {
    let good = result.outcome.is_good();
    ToastRequest {
        title: strings::toast_scan_title(&result.volume, !result.mode.is_read_only(), good),
        line1: result.summary.clone(),
        attribution: strings::ATTRIBUTION_CHECK_DISK.into(),
        launch_uri: links::for_page("CheckDisk"),
        actions: vec![ToastAction::open(strings::ACTION_OPEN_CHECK_DISK, links::for_page("CheckDisk"))],
        silent: good || !high_sound,
        tag: Some(format!("scan-{}", result.volume.trim_end_matches(':'))),
        group: "scans".into(),
        tier: if good { None } else { Some(Tier::High) },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chkdsk::{ChkdskMode, ChkdskOutcome};
    use crate::events::ErrorKind;

    #[test]
    fn a_repair_that_worked_asks_for_no_attention() {
        use ChkdskOutcome::*;
        let quiet = |title: &str| (title.to_string(), None, true);
        let attention = |title: &str| (title.to_string(), Some(Tier::High), false);
        let toast = |mode, outcome| {
            let toast = scan_result_toast(&ChkdskResult { volume: "D:".into(), mode, outcome, ..Default::default() }, true);
            (toast.title, toast.tier, toast.silent)
        };
        assert_eq!(toast(ChkdskMode::Scan, Clean), quiet("Scan of D: found no problems"));
        for outcome in [Problems, Failed] {
            assert_eq!(toast(ChkdskMode::Scan, outcome), attention("Scan of D: needs your attention"));
        }
        for mode in [ChkdskMode::SpotFix, ChkdskMode::Fix, ChkdskMode::FixAndRecover] {
            for outcome in [Clean, Fixed] {
                assert_eq!(toast(mode, outcome), quiet("Repair of D: finished"));
            }
            for outcome in [Scheduled, Failed] {
                assert_eq!(toast(mode, outcome), attention("Repair of D: needs your attention"));
            }
        }
        assert_eq!(strings::scan_finished_toast("D:", false), "Scan of D: finished");
        assert_eq!(strings::result_failed("D:", strings::SUMMARY_REPAIR_FAILED, true), "D: CHKDSK could not finish the repair. Review the output.");
    }

    #[test]
    fn quiet_hours_cross_midnight() {
        assert!(is_within_quiet_hours(22 * 60, 7 * 60, 23 * 60));
        assert!(is_within_quiet_hours(22 * 60, 7 * 60, 6 * 60 + 59));
        assert!(!is_within_quiet_hours(22 * 60, 7 * 60, 7 * 60));
        assert!(!is_within_quiet_hours(600, 600, 600));
        assert!(is_within_quiet_hours(60, 120, 90));
    }

    fn quiet_minute() -> Inner {
        Inner { recent: HashMap::new(), shown_times: VecDeque::new(), suppressions: Vec::new(), last_burst_notice: UtcTime::MIN, snooze_until: UtcTime::MIN }
    }

    fn at(seconds: f64) -> UtcTime {
        UtcTime::from_parts(2026, 12, 26, 12, 0, 0).add_seconds(seconds)
    }

    const SHOWN: Decision = Decision::Show { repeats: 0 };

    #[test]
    fn warnings_never_hold_back_a_critical_problem() {
        let mut inner = quiet_minute();
        for i in 0..4 {
            assert_eq!(decide(&mut inner, &format!("medium-{i}"), Tier::Medium, 15, at(i as f64)), SHOWN);
        }
        assert_eq!(decide(&mut inner, "bad-block", Tier::Critical, 15, at(5.0)), SHOWN);
        // The Critical toast counts against the lower tiers as well as against its own.
        assert_ne!(decide(&mut inner, "medium-4", Tier::Medium, 15, at(6.0)), SHOWN);
        for i in 0..3 {
            assert_eq!(decide(&mut inner, &format!("critical-{i}"), Tier::Critical, 15, at(7.0)), SHOWN);
        }
        assert_ne!(decide(&mut inner, "critical-3", Tier::Critical, 15, at(8.0)), SHOWN, "the limit holds within a tier");
    }

    #[test]
    fn a_burst_gives_one_notice_in_five_minutes() {
        let mut inner = quiet_minute();
        for i in 0..4 {
            assert_eq!(decide(&mut inner, &format!("medium-{i}"), Tier::Medium, 15, at(0.0)), SHOWN);
        }
        assert_eq!(decide(&mut inner, "medium-4", Tier::Medium, 15, at(1.0)), Decision::BurstNotice);
        assert_eq!(decide(&mut inner, "medium-5", Tier::Medium, 15, at(2.0)), Decision::HoldBack);
        // Another burst while the notice is recent stays quiet; a later one is told again.
        for (start, expected) in [(240.0, Decision::HoldBack), (400.0, Decision::BurstNotice)] {
            for i in 0..4 {
                assert_eq!(decide(&mut inner, &format!("burst-{start}-{i}"), Tier::Medium, 15, at(start)), SHOWN);
            }
            assert_eq!(decide(&mut inner, &format!("burst-{start}-4"), Tier::Medium, 15, at(start + 1.0)), expected);
        }
    }

    #[test]
    fn a_held_back_problem_shows_afterwards_with_its_count() {
        let mut inner = quiet_minute();
        for i in 0..4 {
            decide(&mut inner, &format!("medium-{i}"), Tier::Medium, 15, at(0.0));
        }
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(1.0)), Decision::BurstNotice);
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(2.0)), Decision::HoldBack);
        // Not shown yet, so the repeat window (15 minutes) has not started.
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(90.0)), Decision::Show { repeats: 2 });
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(91.0)), Decision::HoldBack, "now it is a repeat");
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(91.0 + 15.0 * 60.0)), Decision::Show { repeats: 1 });
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 0, at(92.0 + 15.0 * 60.0)), SHOWN, "repeats are not combined");
    }

    #[test]
    fn a_clock_set_back_does_not_silence_problems() {
        let mut inner = quiet_minute();
        for i in 0..4 {
            decide(&mut inner, &format!("medium-{i}"), Tier::Medium, 15, at(5.0 * 3600.0));
        }
        assert_eq!(decide(&mut inner, "medium-0", Tier::Medium, 15, at(0.0)), SHOWN);
    }

    #[test]
    fn pruning_keeps_what_was_held_back() {
        let mut inner = quiet_minute();
        for i in 0..4 {
            decide(&mut inner, &format!("medium-{i}"), Tier::Medium, 15, at(0.0));
        }
        decide(&mut inner, "late", Tier::Medium, 15, at(1.0));
        for i in 0..600 {
            decide(&mut inner, &format!("critical-{i}"), Tier::Critical, 15, at(60.0 * i as f64));
        }
        assert!(inner.recent.len() < 600, "problems shown hours ago are forgotten");
        assert_eq!(decide(&mut inner, "late", Tier::Medium, 15, at(60.0 * 700.0)), Decision::Show { repeats: 1 });
    }

    #[test]
    fn event_toast_xml_matches_csharp() {
        let item = DiskEvent {
            key: "System|7|1".into(),
            tier: Tier::Critical,
            kind: ErrorKind::Physical,
            title: "Bad block on disk".into(),
            advice: "Back up <now> & check".into(),
            device_text: "Disk 0 · Samsung".into(),
            log: "System".into(),
            provider: "disk".into(),
            event_id: 7,
            rule_id: "disk:7".into(),
            disk_number: Some(0),
            ..Default::default()
        };
        let request = build_event_toast(&item, 2, TierOptions { toast: true, sound: true, sticky: true });
        assert_eq!(request.tag.as_deref().map(str::len), Some(16));
        let xml = build_xml(&request);
        assert_eq!(
            xml,
            "<toast activationType=\"protocol\" launch=\"diskmonitor:event?key=System%7C7%7C1\" scenario=\"reminder\"><visual><binding template=\"ToastGeneric\">\
             <text>Critical: Bad block on disk (+2 more)</text><text>Disk 0 · Samsung</text><text>Back up &lt;now&gt; &amp; check</text>\
             <text placement=\"attribution\">System log · disk 7</text></binding></visual><actions><action content=\"View details\" activationType=\"protocol\" \
             arguments=\"diskmonitor:event?key=System%7C7%7C1\"/></actions><audio src=\"ms-winsoundevent:Notification.Default\"/></toast>"
        );
    }
}
