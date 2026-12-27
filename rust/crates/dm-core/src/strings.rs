//! Every user-facing string the app produces outside the rule catalog, exactly as the C# app
//! (and the plans) wrote them. Strings with values are functions, so plurals and word order live
//! in one place.

use crate::chkdsk::{ChkdskMode, ChkdskOutcome, ScanTrigger};
use crate::drives::{BusType, HealthStatus, MediaKind};
use crate::events::{ErrorKind, Tier};
use crate::format::{self, count, number};
use crate::time::{self, UtcTime};

// --- Product and shared pieces -------------------------------------------------------------------

pub const APP_NAME: &str = "Disk Monitor";
pub const SEPARATOR: &str = " · ";
pub const ELLIPSIS: &str = "…";
pub const DASH: &str = "—";
pub const SIZE_UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
pub const DEGREES_SUFFIX: &str = " °C";

pub fn monitor_read_failed(log: &str, reason: &str) -> String {
    format!("Could not read the {log} log: {reason}")
}
pub fn monitor_watch_failed(log: &str, reason: &str) -> String {
    format!("Could not watch the {log} log: {reason}")
}

pub const TODAY: &str = "Today";
pub const TODAY_LOWER: &str = "today";
pub const YESTERDAY: &str = "Yesterday";
pub const YESTERDAY_LOWER: &str = "yesterday";
pub const DAY_MONTH_PATTERN: &str = "d MMM";
pub const DAY_MONTH_YEAR_PATTERN: &str = "d MMM yyyy";

pub fn duration_seconds(seconds: i64) -> String {
    format!("{seconds} s")
}
pub fn duration_minutes(minutes: i64) -> String {
    format!("{minutes} min")
}
pub fn duration_hours(hours: i64, minutes: i64) -> String {
    if minutes == 0 { format!("{hours} h") } else { format!("{hours} h {minutes} min") }
}
pub fn about(duration: &str) -> String {
    format!("About {duration}")
}
pub fn age_hours(hours: i64) -> String {
    format!("{hours} h")
}
pub fn age_days(days: i64) -> String {
    format!("{} days", number(days))
}
pub fn age_years(years: f64) -> String {
    format!("{} years", format::fixed(years, 1))
}

pub const SWITCH_ON: &str = "On";
pub const SWITCH_OFF: &str = "Off";
pub const TEST_EVENT_MESSAGE: &str =
    "This is a test event raised with --simulate. It was not logged by Windows and disappears at the next history reload.";

pub fn events(n: i64) -> String {
    count(n, "event", "events")
}
pub fn drives(n: i64) -> String {
    count(n, "drive", "drives")
}

// --- Tiers, kinds, health ------------------------------------------------------------------------

pub fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Critical => "Critical",
        Tier::High => "High",
        Tier::Medium => "Medium",
        Tier::Low => "Low",
    }
}

pub fn kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Physical => "Physical",
        ErrorKind::Logical => "File system",
        ErrorKind::Health => "Drive health",
        ErrorKind::Capacity => "Capacity",
        ErrorKind::Other => "Other",
    }
}

pub fn health_name(health: HealthStatus) -> &'static str {
    match health {
        HealthStatus::Good => "Healthy",
        HealthStatus::Caution => "Caution",
        HealthStatus::Bad => "Failing",
        HealthStatus::Unknown => "No health data",
    }
}

// --- Drives and devices --------------------------------------------------------------------------

pub fn bus_name(bus: BusType) -> &'static str {
    match bus {
        BusType::Nvme => "NVMe",
        BusType::Sata => "SATA",
        BusType::Ata => "ATA",
        BusType::Usb => "USB",
        BusType::Sas => "SAS",
        BusType::Scsi => "SCSI",
        BusType::Raid => "RAID",
        BusType::Sd => "SD card",
        BusType::Mmc => "MMC",
        BusType::Iscsi => "iSCSI",
        BusType::Spaces => "Storage Space",
        BusType::Virtual | BusType::FileBackedVirtual => "Virtual",
        BusType::Ufs => "UFS",
        BusType::Ieee1394 => "FireWire",
        BusType::Fibre => "Fibre Channel",
        _ => "Disk",
    }
}

pub fn media_name(media: MediaKind, removable: bool) -> &'static str {
    match media {
        MediaKind::Ssd => "SSD",
        MediaKind::Hdd => "HDD",
        MediaKind::Unknown if removable => "Removable",
        MediaKind::Unknown => "",
    }
}

pub fn disk_name(number: i32) -> String {
    format!("Disk {number}")
}
pub fn volume_name(letter: &str, label: &str) -> String {
    if label.trim().is_empty() { letter.to_string() } else { format!("{letter} {label}") }
}
pub fn device_volume_on_disk(letter: &str, disk: i32) -> String {
    format!("{letter} · Disk {disk}")
}
pub fn device_volume_on_named_disk(letter: &str, name: &str, disk: i32) -> String {
    format!("{letter} · {name} (Disk {disk})")
}
pub fn device_disk_missing(disk: i32) -> String {
    format!("Disk {disk} (not connected)")
}
pub fn device_disk(disk: i32, name: &str) -> String {
    format!("Disk {disk} · {name}")
}
pub fn device_disk_with_letters(disk: i32, name: &str, letters: &str) -> String {
    format!("Disk {disk} · {name} ({letters})")
}
pub fn device_volume(letter: &str) -> String {
    format!("Volume {letter}")
}
/// For an event that names only a controller with several disks: "Disk 0, 1 or 2 (same controller)".
pub fn device_same_controller(disks: &[i32]) -> String {
    let mut text = String::from("Disk ");
    for (index, disk) in disks.iter().enumerate() {
        let separator = if index == 0 {
            ""
        } else if index + 1 == disks.len() {
            " or "
        } else {
            ", "
        };
        text.push_str(&format!("{separator}{disk}"));
    }
    text + " (same controller)"
}

// Health notes (subplan 06, section 3)
pub const NOTE_FAILURE_PREDICTED: &str = "The drive predicts its own failure";
pub const NOTE_SPARE_LOW: &str = "Spare capacity is below the drive's threshold";
pub const NOTE_RELIABILITY: &str = "The drive reports degraded reliability";
pub const NOTE_READ_ONLY: &str = "The drive has switched to read-only mode";
pub const NOTE_BACKUP_FAILED: &str = "The drive's memory backup has failed";
pub const NOTE_TEMPERATURE_FLAG: &str = "The drive reports a temperature outside its limits";

pub fn note_reallocated(n: i64) -> String {
    if n == 1 { "1 reallocated sector".into() } else { format!("{} reallocated sectors", number(n)) }
}
pub fn note_pending(n: i64) -> String {
    if n == 1 { "1 sector pending reallocation".into() } else { format!("{} sectors pending reallocation", number(n)) }
}
pub fn note_uncorrectable(n: i64) -> String {
    if n == 1 { "1 uncorrectable sector".into() } else { format!("{} uncorrectable sectors", number(n)) }
}
pub fn note_media_errors(n: i64) -> String {
    if n == 1 { "1 media error".into() } else { format!("{} media errors", number(n)) }
}
pub fn note_life_remaining(percent: i32) -> String {
    format!("{percent}% of rated life remaining")
}
pub fn note_hot(temperature: f64, warning: i32) -> String {
    format!("Running at {}, at or above the {warning} °C warning level", format::temperature(temperature))
}

// Health-check alert messages (the event message of a synthetic event)
pub const COUNTER_REALLOCATED: &str = "reallocated sectors";
pub const COUNTER_PENDING: &str = "pending sectors";
pub const COUNTER_UNCORRECTABLE: &str = "uncorrectable sectors";
pub const COUNTER_MEDIA_ERRORS: &str = "media errors";
pub const COUNTER_CRC_ERRORS: &str = "interface CRC errors";

pub fn alert_counter_rose(counter: &str, disk: &str, previous: i64, current: i64) -> String {
    let mut chars = counter.chars();
    let first: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    format!("{first}{} on {disk} rose from {} to {}.", chars.as_str(), number(previous), number(current))
}
pub fn alert_existing_part(counter: &str, value: i64) -> String {
    format!("{counter}: {}", number(value))
}
pub fn alert_existing(disk: &str, parts: &[String]) -> String {
    format!("{disk} already reports {}.", parts.join(", "))
}
pub fn alert_predict(disk: &str) -> String {
    format!("{disk} reports that it is about to fail.")
}
pub fn alert_nvme(disk: &str, flags: &[&str]) -> String {
    format!("{disk}: {}.", flags.join("; "))
}
pub const FLAG_SPARE: &str = "spare capacity has fallen below the drive's threshold";
pub const FLAG_RELIABILITY: &str = "reliability is degraded";
pub const FLAG_READ_ONLY: &str = "the drive has switched to read-only mode";
pub const FLAG_BACKUP: &str = "the volatile memory backup has failed";
pub fn alert_wear(disk: &str, life: i32) -> String {
    format!("{disk} has {life}% of its rated life remaining.")
}
pub fn alert_hot(disk: &str, temperature: f64, warning: i32) -> String {
    format!("{disk} is at {} (warning level {warning} °C).", format::temperature(temperature))
}
pub fn alert_dirty(volume: &str) -> String {
    format!("Volume {volume} is marked dirty. Windows will check it at the next restart.")
}
pub fn alert_low_space(volume: &str, free: i64, total: i64, percent: f64) -> String {
    format!("Volume {volume} has {} free of {} ({}).", format::size(free as f64), format::size(total as f64), format::percent(percent))
}

// --- Windows toasts ------------------------------------------------------------------------------

pub const TOAST_BURST_TITLE: &str = "Disk events are arriving rapidly";
pub const TOAST_BURST_LINE1: &str = "More disk problems are being logged than can be shown one by one.";
pub const TOAST_BURST_LINE2: &str = "Open Disk Monitor to review them.";
pub const ACTION_REVIEW_EVENTS: &str = "Review events";
pub const ACTION_VIEW_DETAILS: &str = "View details";
pub const ACTION_NOT_NOW: &str = "Not now";
pub const ACTION_OPEN_CHECK_DISK: &str = "Open Check Disk";
pub const ACTION_OPEN_SETTINGS: &str = "Open Settings";
pub const ACTION_OPEN_APP: &str = "Open Disk Monitor";
pub const ATTRIBUTION_CHECK_DISK: &str = "Check Disk";
pub const ATTRIBUTION_HEALTH_CHECK: &str = "Disk Monitor · Health check";
pub const ATTRIBUTION_TEST: &str = "Disk Monitor · Test";

pub fn action_scan_volume(volume: &str) -> String {
    format!("Scan {volume}…")
}
pub fn toast_missed_title(n: i64, first_run: bool) -> String {
    let problems = count(n, "disk problem", "disk problems");
    if first_run { format!("Found {problems} in recent history") } else { format!("{problems} while Disk Monitor was not running") }
}
pub fn toast_missed_part(n: i64, tier: Tier) -> String {
    format!("{} {}", number(n), tier_name(tier).to_lowercase())
}
pub fn toast_latest(title: &str, device: &str) -> String {
    if device.is_empty() { format!("Latest: {title}") } else { format!("Latest: {title} · {device}") }
}
/// The title for a finished scan or repair; `good` means that nothing is left to do.
pub fn toast_scan_title(volume: &str, repair: bool, good: bool) -> String {
    match (repair, good) {
        (false, true) => format!("Scan of {volume} found no problems"),
        (true, true) => scan_finished_toast(volume, repair),
        (_, false) => format!("{} needs your attention", finished_heading(volume, repair)),
    }
}
pub fn toast_scan_wanted_title(volume: &str) -> String {
    format!("Scan {volume} for file system errors?")
}
pub const TOAST_SCAN_WANTED_LINE2: &str = "The scan is read-only and needs administrator approval.";
pub fn scan_wanted_reason(title: &str) -> String {
    format!("{title} was reported on this volume.")
}
pub const TOAST_ROUTINE_TITLE: &str = "Routine disk scan is due";
pub const TOAST_ROUTINE_LINE1: &str = "Open Check Disk to scan your volumes for file system errors.";
pub fn toast_update_title(version: &str) -> String {
    format!("Disk Monitor {version} is available")
}
pub const TOAST_UPDATE_LINE1: &str = "Open Settings to download and install the update.";
pub fn toast_test_title(tier: Tier) -> String {
    format!("{}: Test notification", tier_name(tier))
}
pub const TOAST_TEST_LINE1: &str = "Disk 0 · Example drive (C:)";
pub fn toast_test_line2(tier: Tier) -> String {
    format!("This is how a {} disk alert looks and sounds.", tier_name(tier).to_lowercase())
}
pub fn toast_event_title(tier: Tier, title: &str, repeats: i64) -> String {
    if repeats > 0 { format!("{}: {title} (+{} more)", tier_name(tier), number(repeats)) } else { format!("{}: {title}", tier_name(tier)) }
}
pub fn attribution_log(log: &str, provider: &str, event_id: i32) -> String {
    format!("{log} log · {provider} {event_id}")
}
pub fn toast_rejected(hr: i32) -> String {
    format!("Windows rejected the notification (0x{:08X}).", hr as u32)
}

// --- CHKDSK --------------------------------------------------------------------------------------

pub fn mode_name(mode: ChkdskMode) -> &'static str {
    match mode {
        ChkdskMode::Scan => "Scan",
        ChkdskMode::SpotFix => "Spot fix",
        ChkdskMode::Fix => "Repair",
        ChkdskMode::FixAndRecover => "Repair and scan for bad sectors",
    }
}

pub const SCAN_STARTING: &str = "Starting…";
pub const SCAN_RUNNING_TEXT: &str = "Running…";
pub const SCAN_WAITING_APPROVAL: &str = "Waiting for administrator approval…";
pub const SCAN_CANCELLED_SUMMARY: &str = "The scan was cancelled.";
pub const SUMMARY_SCHEDULED: &str = "The volume is in use, so the check is scheduled for the next restart.";
pub const SUMMARY_SCAN_CLEAN: &str = "No problems found.";
pub const SUMMARY_SCAN_PROBLEMS: &str = "Problems were found. Review the output, then run a repair.";
pub const SUMMARY_NO_SNAPSHOT: &str = "CHKDSK could not take the snapshot it works from. Free some space on the volume, then try again.";
pub const SUMMARY_NOT_CHECKED: &str = "CHKDSK could not check this volume. Its output says why.";
pub const SUMMARY_REPAIR_CLEAN: &str = "Completed. No errors were found.";
pub const SUMMARY_REPAIR_FIXED: &str = "Completed. Errors were found and fixed.";
pub const SUMMARY_REPAIR_CLEANUP_SKIPPED: &str = "Completed, but disk cleanup was skipped.";
pub const SUMMARY_REPAIR_FAILED: &str = "CHKDSK could not finish the repair. Review the output.";
pub const ERROR_DECLINED: &str = "Administrator approval was declined, so nothing was changed.";
pub const ERROR_HELPER_STOPPED: &str = "The scan helper stopped before CHKDSK finished.";
pub const ERROR_HELPER_NO_START: &str = "The scan helper could not start. Administrator rights are required to run CHKDSK.";
pub const ERROR_HELPER_TIMEOUT: &str = "The scan helper did not respond in time.";
pub const ERROR_REFS: &str = "ReFS volumes repair themselves online and cannot be checked with CHKDSK.";
pub const ERROR_FOREIGN_DRIVER: &str =
    "This volume only looks like NTFS: another driver runs it, as in a drive pool. CHKDSK can check the drives behind it, not the pool.";
pub const ERROR_SPOT_FIX_NTFS: &str = "Spot fix is only available on NTFS volumes.";
pub const ERROR_NOT_DRIVE_LETTER: &str = "That is not a drive letter.";
pub const ERROR_CHKDSK_NO_START: &str = "CHKDSK could not be started.";
pub const ERROR_REQUEST_NOT_UNDERSTOOD: &str = "The scan request was not understood.";
pub const ERROR_CHECK_NOT_SUPPORTED: &str = "The requested check is not supported.";
pub const ERROR_CANCELLED: &str = "Cancelled.";
pub fn error_volume_unavailable(letter: &str) -> String {
    format!("Volume {letter} is not available.")
}

// --- Shell (subplan 03) --------------------------------------------------------------------------

pub fn window_title(version: &str) -> String {
    format!("Disk Monitor {version}")
}
pub const ERROR_DIALOG_TITLE: &str = "Something went wrong";
pub const ERROR_DIALOG_TEXT: &str = "Disk Monitor will keep running. Details were saved to the log.";
pub const ERROR_DIALOG_OPEN_LOG: &str = "Open log";
pub const BUTTON_CLOSE: &str = "Close";
pub const PAGE_OVERVIEW: &str = "Overview";
pub const PAGE_EVENTS: &str = "Events";
pub const PAGE_DRIVES: &str = "Drives";
pub const PAGE_CHECK_DISK: &str = "Check Disk";
pub const PAGE_SETTINGS: &str = "Settings";
pub const NAV_UPDATE_AVAILABLE: &str = "Update available";
pub const BADGE_OVERFLOW: &str = "999+";

pub fn tray_snoozed(until: UtcTime) -> String {
    format!("Disk Monitor · notifications snoozed until {}", snooze_time(until))
}
pub fn tray_unread(total: i64, critical: i64) -> String {
    if critical > 0 {
        format!("Disk Monitor · {} unread ({} critical)", number(total), number(critical))
    } else {
        format!("Disk Monitor · {} unread", number(total))
    }
}
pub const TRAY_FAILING: &str = "Disk Monitor · a drive is failing";
pub const TRAY_ATTENTION: &str = "Disk Monitor · a drive needs attention";
pub const TRAY_LIMITED: &str = "Disk Monitor · monitoring is limited";
pub const TRAY_ALL_CLEAR: &str = "Disk Monitor · all clear";
pub const MENU_OPEN: &str = "Open Disk Monitor";
pub fn menu_unread(total: i64, critical: i64) -> String {
    let alerts = count(total, "unread alert", "unread alerts");
    if critical > 0 { format!("{alerts} ({} critical)", number(critical)) } else { alerts }
}
pub const MENU_NO_UNREAD: &str = "No unread alerts";
pub const MENU_MARK_ALL_READ: &str = "Mark all as read";
pub const MENU_SNOOZE: &str = "Snooze notifications";
pub const SNOOZE_HOUR: &str = "For 1 hour";
pub const SNOOZE_FOUR_HOURS: &str = "For 4 hours";
pub const SNOOZE_TOMORROW: &str = "Until tomorrow 08:00";
pub const MENU_RESUME: &str = "Resume notifications";
pub const MENU_CHECK_DISK: &str = "Check Disk…";
pub fn menu_install(version: &str) -> String {
    format!("Install version {version}…")
}
pub const MENU_CHECK_UPDATES: &str = "Check for updates";
pub const MENU_EXIT: &str = "Exit Disk Monitor";
pub const TRAY_HINT_TITLE: &str = "Disk Monitor is still running";
pub const TRAY_HINT_TEXT: &str = "It keeps watching your drives from the notification area. Right-click the icon to exit.";

pub fn strip_scanning(volume: &str, percent: Option<i32>, left_seconds: Option<f64>, repair: bool, narrow: bool) -> String {
    let verb = if repair { format!("Repairing {volume}") } else { format!("Scanning {volume}") };
    let Some(percent) = percent else {
        return verb;
    };
    let text = format!("{verb} · {percent}%");
    match left_seconds {
        Some(left) if !narrow => format!("{text} · about {} left", format::duration(left, false)),
        _ => text,
    }
}
pub fn strip_waiting(volume: &str) -> String {
    format!("Waiting for administrator approval to scan {volume}…")
}
pub const STRIP_READING: &str = "Reading event history…";
pub const BUTTON_STOP: &str = "Stop";
pub const STOP_DIALOG_TITLE: &str = "Stop this scan?";
pub const STOP_DIALOG_TEXT: &str = "Nothing on the disk was changed. You can scan again at any time.";
pub const STOP_DIALOG_CONFIRM: &str = "Stop scan";
pub const STOP_DIALOG_CANCEL: &str = "Keep scanning";
pub const PLACEHOLDER_PAGE: &str = "This page is being built.";
/// Windows shows this while it waits to shut down or restart.
pub fn shutdown_blocked(volume: &str) -> String {
    format!("Disk Monitor is repairing {volume}. Stopping now can damage the volume.")
}

// Results of a CHKDSK run (subplan 07, result info bars). Volumes include the colon, as in "C:".
pub fn scan_finished_toast(volume: &str, repair: bool) -> String {
    format!("{} finished", finished_heading(volume, repair))
}
pub fn result_clean(volume: &str) -> String {
    format!("{volume} no problems found.")
}
pub fn result_problems(volume: &str) -> String {
    format!("{volume} problems found. A repair can fix them.")
}
pub fn result_fixed(volume: &str) -> String {
    format!("{volume} errors were found and fixed.")
}
pub fn result_scheduled(volume: &str) -> String {
    format!("{volume} the repair runs at the next restart.")
}
pub fn result_cancelled(volume: &str) -> String {
    format!("{volume} the scan was stopped. Nothing was changed.")
}
pub fn result_failed(volume: &str, reason: &str, repair: bool) -> String {
    if repair { format!("{volume} {reason}") } else { format!("{volume} the scan could not run. {reason}") }
}

/// Time of day for a snooze end: the time, with the weekday when it is not today.
pub fn snooze_time(until: UtcTime) -> String {
    let local = until.to_local();
    let now = time::now().to_local();
    if local.date() == now.date() { format::short_time(local) } else { format::recent_date(until, true, None) }
}

// --- Overview (subplan 04) -----------------------------------------------------------------------

pub const OVERVIEW_REFRESH_TIP: &str = "Reload events and drive health";
pub fn info_limited(error: &str) -> String {
    format!("Monitoring is limited: {error}")
}
pub fn info_snoozed(until: UtcTime) -> String {
    format!("Notifications are snoozed until {}.", snooze_time(until))
}
pub const INFO_RESUME: &str = "Resume";
pub fn info_reading_history(days: i32) -> String {
    format!("Reading the last {days} days of disk events…")
}
pub const CARD_DRIVES: &str = "DRIVES";
pub const CARD_EVENTS: &str = "EVENTS";
pub const CARD_CHECK_DISK: &str = "CHECK DISK";
pub const CARD_BY_DRIVE: &str = "BY DRIVE";
pub const CARD_NEXT_STEPS: &str = "RECOMMENDED NEXT STEPS";
pub const CARD_RECENT_EVENTS: &str = "RECENT EVENTS";
pub fn drives_of_healthy(ok: i64, total: i64) -> String {
    format!("{ok} of {total}")
}
pub const DRIVES_HEALTHY_SUFFIX: &str = " healthy";
pub fn drives_need_attention(n: i64) -> String {
    if n == 1 { "1 drive needs attention".into() } else { format!("{n} drives need attention") }
}
pub fn drives_no_health_data(n: i64) -> String {
    if n == 1 { "1 drive reports no health data".into() } else { format!("{n} drives report no health data") }
}
pub const DRIVES_NONE_REPORT: &str = "No drive reports its health";
pub const EVENTS_UNREAD_SUFFIX: &str = " unread";
pub const EVENTS_NO_NEW_PROBLEMS: &str = "No new problems";
pub fn events_latest(title: &str, utc: UtcTime) -> String {
    format!("Latest: {title}{SEPARATOR}{}", format::recent_date(utc, false, None))
}
pub fn events_in_days(n: i64, days: i32) -> String {
    format!("{} in {days} days", events(n))
}
pub const CHECK_DISK_LAST: &str = "Last";
pub const CHECK_DISK_NEXT: &str = "Next";
pub fn check_disk_last_value(volume: &str, outcome: ChkdskOutcome, utc: UtcTime) -> String {
    let result = match outcome {
        ChkdskOutcome::Clean => "clean",
        ChkdskOutcome::Fixed => "repaired",
        ChkdskOutcome::Scheduled => "repair scheduled",
        ChkdskOutcome::Failed => "could not run",
        _ => "problems found",
    };
    format!("{volume} {result}{SEPARATOR}{}", format::recent_date(utc, false, None))
}
pub const CHECK_DISK_NEVER_SCANNED: &str = "No volume has been scanned yet";
pub fn check_disk_next_value(utc: UtcTime) -> String {
    format!("{}{SEPARATOR}routine scan", format::recent_date(utc, false, None))
}
pub const CHECK_DISK_NO_ROUTINE: &str = "No routine scans";
pub fn tile_plus24(n: i64) -> String {
    if n == 0 { "None in 24 h".into() } else { format!("+{} in 24 h", number(n)) }
}
// What screen readers call the cards and tiles of the Overview.
pub fn drives_card_name(ok: i64, total: i64) -> String {
    let state = if total == 0 { DRIVES_NONE_REPORT.to_string() } else { drives_of_healthy(ok, total) + DRIVES_HEALTHY_SUFFIX };
    format!("{PAGE_DRIVES}: {state}")
}
pub fn events_card_name(unread: i64) -> String {
    format!("{PAGE_EVENTS}: {}{EVENTS_UNREAD_SUFFIX}", number(unread))
}
pub fn check_disk_card_name(last: Option<&str>) -> String {
    format!("{PAGE_CHECK_DISK}: {}", last.unwrap_or(CHECK_DISK_NEVER_SCANNED))
}
pub fn tile_name(tier: Tier, unread: i64, last_day: i64) -> String {
    format!("{}: {}{EVENTS_UNREAD_SUFFIX}, {}", tier_name(tier), number(unread), tile_plus24(last_day))
}
pub fn drive_row_name(name: &str, letters: &str) -> String {
    if letters.is_empty() { name.to_string() } else { format!("{name} ({letters})") }
}
pub fn drive_row_count(n: i64) -> String {
    if n == 0 { "No events".into() } else { events(n) }
}
pub fn segment_tip(tier: Tier, n: i64) -> String {
    format!("{}: {}", tier_name(tier), number(n))
}
pub const NOTHING_TO_DO: &str = "Nothing needs doing right now.";
pub fn rec_failing_title(name: &str) -> String {
    format!("{name} reports that it is failing")
}
pub const REC_FAILING_DETAIL: &str = "Back up its data now";
pub const REC_OPEN_DRIVE: &str = "Open drive";
pub fn rec_critical_title(n: i64) -> String {
    if n == 1 { "1 critical event needs attention".into() } else { format!("{} critical events need attention", number(n)) }
}
pub fn rec_latest(title: &str, device: &str) -> String {
    if device.is_empty() { format!("Latest: {title}") } else { format!("Latest: {title}{SEPARATOR}{device}") }
}
pub const REC_REVIEW: &str = "Review";
pub fn rec_damage_title(volume: &str) -> String {
    format!("Windows reported file system damage on {volume}")
}
pub const REC_DAMAGE_DETAIL: &str = "A read-only scan shows what CHKDSK would repair";
pub fn rec_scan_button(volume: &str) -> String {
    format!("Scan {volume}…")
}
pub fn rec_high_title(n: i64) -> String {
    if n == 1 { "1 high-severity event to review".into() } else { format!("{} high-severity events to review", number(n)) }
}
pub fn rec_caution_title(name: &str, note: &str) -> String {
    format!("{name}: {note}")
}
pub const REC_CAUTION_DETAIL: &str = "Keep its backups current";
pub const REC_BLOCKED_TITLE: &str = "Windows is blocking Disk Monitor's notifications";
pub const REC_BLOCKED_DETAIL: &str = "Alerts cannot reach you until they are allowed";
pub const REC_OPEN_SETTINGS: &str = "Open settings";
pub const REC_STARTUP_TITLE: &str = "Disk Monitor does not start with Windows";
pub const REC_STARTUP_DETAIL: &str = "It only watches while it runs";
pub const REC_TURN_ON: &str = "Turn on";
pub const REC_STARTUP_TOAST: &str = "Disk Monitor now starts with Windows";
pub const REC_NO_SCAN_TITLE: &str = "No volume has been scanned in 30 days";
pub const REC_NO_SCAN_DETAIL: &str = "Routine scans can do this on their own";
pub const REC_CHECK_DISK: &str = "Check Disk";
pub fn recent_per_day(days: i32) -> String {
    format!("Events per day, last {days} days")
}
pub fn recent_none(days: i32) -> String {
    format!("No events in {days} days.")
}
pub const UNDO: &str = "Undo";

// --- Events (subplan 05) -------------------------------------------------------------------------

pub const EVENTS_REFRESH_TIP: &str = "Reload from the Windows logs";
pub const EVENTS_EXPORT: &str = "Export";
pub const EVENTS_MARK_ALL_READ: &str = "Mark all as read";
pub const EVENTS_NOTHING_UNREAD: &str = "Nothing is unread";
pub const CHIP_ALL: &str = "All";
pub const DROP_DRIVE: &str = "Drive";
pub const DROP_ALL_DRIVES: &str = "All drives";
pub fn drop_disk(disk: i32, model: &str) -> String {
    if model.is_empty() { format!("Disk {disk}") } else { format!("Disk {disk} · {model}") }
}
pub const DROP_SHOW: &str = "Show";
pub const SHOW_ALL: &str = "All events";
pub const SHOW_UNREAD: &str = "Unread only";
pub const DROP_RANGE: &str = "Range";
pub const RANGE24: &str = "Last 24 hours";
pub const RANGE7: &str = "Last 7 days";
pub const RANGE30: &str = "Last 30 days";
pub const RANGE_ALL: &str = "All loaded";
pub const DROP_REPEATS: &str = "Repeats";
pub const REPEATS_COMBINE: &str = "Combine repeats";
pub const REPEATS_EACH: &str = "Show each event";
pub const GROUP_BY: &str = "Group by";
pub const GROUP_TIER: &str = "Tier";
pub const GROUP_DRIVE: &str = "Drive";
pub const GROUP_NONE: &str = "None";
pub fn group_label(value: &str) -> String {
    format!("Group: {value}")
}
pub const DROP_KIND: &str = "Kind";
pub const KIND_ALL: &str = "All kinds";
pub fn showing_of(shown: i64, total: i64) -> String {
    format!("Showing {} of {}", number(shown), number(total))
}
pub const CLEAR_FILTERS: &str = "Clear filters";
pub const SEARCH_EVENTS: &str = "Search events";
pub const EVENTS_SEARCH_TIP: &str = "Search events (Ctrl+F)";
pub const TOAST_EVENT_GONE: &str = "That event is no longer in the history";
pub const NO_DRIVE: &str = "No drive";
pub fn row_device(device: &str, source: &str, event_id: i32) -> String {
    format!("{device}{SEPARATOR}{source} {event_id}")
}
pub fn row_health_check(device: &str) -> String {
    if device.is_empty() { "Health check".into() } else { format!("{device}{SEPARATOR}Health check") }
}
pub fn row_count(n: i64) -> String {
    format!("×{}", number(n))
}
pub const ROW_DETAILS: &str = "Details";
pub const MORE_ACTIONS: &str = "More actions";
pub fn new_events_pill(n: i64) -> String {
    format!("{}{SEPARATOR}Show", count(n, "new event", "new events"))
}
pub fn selected_count(n: i64) -> String {
    format!("{} selected", number(n))
}
pub const MARK_AS_READ: &str = "Mark as read";
pub const COPY: &str = "Copy";
pub const EMPTY_NO_EVENTS_TITLE: &str = "No disk problems found";
pub fn empty_no_events_text(days: i32) -> String {
    format!("Monitoring is live. Nothing was logged in the last {days} days.")
}
pub const EMPTY_FILTERED_TITLE: &str = "Nothing matches these filters";
pub const DRAWER_CLOSE: &str = "Close (Esc)";
pub const OPEN_IN_EVENT_VIEWER: &str = "Open in Event Viewer";
pub const WHAT_THIS_MEANS: &str = "What this means";
pub const WHY_IT_MATTERS_LABEL: &str = "Why it matters";
pub const WHAT_YOU_CAN_DO: &str = "What you can do";
pub const EVENT_MESSAGE: &str = "Event message";
pub fn history_row(n: i64, since: UtcTime) -> String {
    format!("History{SEPARATOR}{n} times since {}", format::recent_date(since, true, None))
}
pub const SHORTCUT_ENTER: &str = "Enter";
pub const SHORTCUT_CTRL_ENTER: &str = "Ctrl+Enter";
pub const SHORTCUT_CTRL_I: &str = "Ctrl+I";
pub const SHORTCUT_CTRL_C: &str = "Ctrl+C";
pub const TECHNICAL_DETAILS: &str = "Technical details";
pub const TECH_SOURCE: &str = "Source";
pub const TECH_EVENT_ID: &str = "Event ID";
pub const TECH_LOG: &str = "Log";
pub const TECH_LEVEL: &str = "Level";
pub const TECH_RECORD_ID: &str = "Record ID";
pub const TECH_RULE: &str = "Rule";
pub const COPY_DETAILS: &str = "Copy details";
pub const IGNORE: &str = "Ignore";
pub const CHANGE_TIER: &str = "Change tier";
pub const IGNORE_THIS_KIND: &str = "Ignore this kind of event";
pub const SHOW_ONLY_THIS_DRIVE: &str = "Show only this drive";
pub fn use_default_tier(tier: Tier) -> String {
    format!("Use default ({})", tier_name(tier))
}
pub fn level_name(level: i32) -> &'static str {
    match level {
        1 => "Critical",
        2 => "Error",
        3 => "Warning",
        4 | 0 => "Information",
        _ => "Verbose",
    }
}
pub fn toast_ignored(title: &str) -> String {
    format!("Ignored \"{title}\"")
}
pub fn toast_ignored_text(n: i64) -> String {
    format!("{} hidden. Settings › Rules can bring them back.", events(n))
}
pub fn toast_moved(title: &str, tier: Tier) -> String {
    format!("Moved \"{title}\" to {}", tier_name(tier))
}
pub fn toast_moved_default(title: &str) -> String {
    format!("Moved \"{title}\" back to its default tier")
}
pub fn toast_moved_text(n: i64) -> String {
    format!("{} changed tier.", events(n))
}
pub fn toast_marked_read(n: i64) -> String {
    format!("Marked {} as read", events(n))
}
pub const TOAST_COPIED: &str = "Copied";
pub fn toast_exported(n: i64) -> String {
    format!("Exported {}", events(n))
}
pub const OPEN_FOLDER: &str = "Open folder";
pub const TOAST_EXPORT_FAILED: &str = "Export failed";
pub fn toast_export_failed_text(reason: &str) -> String {
    format!("{reason} Choose another folder.")
}
pub const EXPORT_FILTER: &str = "CSV files (*.csv)|*.csv";
pub fn export_file_name(local_now: crate::time::LocalTime) -> String {
    format!("DiskMonitor-events-{}.csv", format::pattern(local_now, "yyyyMMdd-HHmm"))
}
pub fn copy_header(tier: Tier, title: &str) -> String {
    format!("{}: {title}", tier_name(tier))
}
pub fn copy_device(device: &str) -> String {
    format!("Device: {device}")
}
pub fn copy_source(source: &str, event_id: i32, log: &str) -> String {
    format!("Source: {source} event {event_id} ({log} log)")
}
pub fn copy_occurrences(n: i64) -> String {
    format!("Occurrences: {}", number(n))
}
pub fn copy_labelled(label: &str, text: &str) -> String {
    format!("{label}: {text}")
}
pub const CSV_COLUMNS: [&str; 13] = ["Time", "Tier", "Kind", "Title", "Device", "Volume", "Disk", "Log", "Source", "EventId", "RecordId", "Rule", "Message"];

// --- Drives (subplan 06) -------------------------------------------------------------------------

pub const CHECK_NOW: &str = "Check now";
pub const LOOKING_FOR_DRIVES: &str = "Looking for drives";
pub fn fact_firmware(firmware: &str) -> String {
    format!("Firmware {firmware}")
}
pub fn fact_serial(serial: &str) -> String {
    format!("Serial {serial}")
}
pub const NO_HEALTH_DATA: &str =
    "This drive does not report health data over this connection. That is normal for USB enclosures and virtual disks.";
pub fn asleep(utc: UtcTime) -> String {
    format!("Asleep. Showing the reading from {}.", format::recent_date(utc, true, None))
}
pub const ASLEEP_NOT_READ: &str = "Asleep. Its health is read when it next wakes up.";
pub const COLUMN_VOLUME: &str = "VOLUME";
pub const COLUMN_FILE_SYSTEM: &str = "FILE SYSTEM";
pub const COLUMN_SPACE: &str = "SPACE";
pub const COLUMN_FREE: &str = "FREE";
pub const COLUMN_SIZE: &str = "SIZE";
pub const COLUMN_LAST_SCAN: &str = "LAST SCAN";
pub const NEEDS_CHECK: &str = "Needs check";
pub fn free_of(free: i64, total: i64) -> String {
    format!("{} free of {}", format::size(free as f64), format::size(total as f64))
}
pub const SCAN_ELLIPSIS: &str = "Scan…";
pub fn health_checked(utc: UtcTime) -> String {
    if utc.is_min() { "Health not read yet".into() } else { format!("Health checked {}", format::recent_date(utc, true, None)) }
}
pub fn events_in_last_days(n: i64, days: i32) -> String {
    format!("{} in the last {days} days", events(n))
}
pub const TILE_TEMPERATURE: &str = "TEMPERATURE";
pub const TILE_LIFE: &str = "LIFE REMAINING";
pub const TILE_POWER_ON: &str = "POWER-ON TIME";
pub const TILE_CYCLES: &str = "POWER CYCLES";
pub const TILE_WRITTEN: &str = "DATA WRITTEN";
pub const TILE_READ: &str = "DATA READ";
pub const TILE_REALLOCATED: &str = "REALLOCATED";
pub const TILE_PENDING: &str = "PENDING";
pub const TILE_UNCORRECTABLE: &str = "UNCORRECTABLE";
pub const TILE_CRC: &str = "CRC ERRORS";
pub const TILE_MEDIA: &str = "MEDIA ERRORS";
pub const TILE_UNSAFE: &str = "UNSAFE SHUTDOWNS";
pub const TILE_SPARE: &str = "SPARE CAPACITY";
pub const TIP_TEMPERATURE: &str = "The drive's own temperature sensor.";
pub const TIP_LIFE: &str = "How much of its rated write endurance an SSD has left.";
pub const TIP_POWER_ON: &str = "Total time the drive has been powered on.";
pub const TIP_CYCLES: &str = "How many times the drive has been switched on.";
pub const TIP_WRITTEN: &str = "Total data written over the drive's life.";
pub const TIP_READ: &str = "Total data read over the drive's life.";
pub const TIP_REALLOCATED: &str = "Damaged spots the drive replaced with spares. A rising count means the surface is wearing.";
pub const TIP_PENDING: &str = "Sectors the drive could not read reliably and is waiting to replace.";
pub const TIP_UNCORRECTABLE: &str = "Sectors whose data the drive could not recover.";
pub const TIP_CRC: &str = "Transfer errors between the drive and the computer, usually caused by a cable.";
pub const TIP_MEDIA: &str = "Data the drive could not recover from its flash memory.";
pub const TIP_UNSAFE: &str = "Times power was lost without the drive being told first.";
pub const TIP_SPARE: &str = "Reserve flash the drive uses to replace worn blocks.";

// --- Check Disk (subplan 07) ---------------------------------------------------------------------

pub const SCAN_ALL: &str = "Scan all";
pub const SCAN_ALREADY_RUNNING: &str = "A scan is already running";
pub fn offer_damage(volume: &str, utc: UtcTime) -> String {
    format!("Windows reported file system damage on {volume} {}.", format::recent_date(utc, true, None))
}
pub fn offer_ask(volume: &str) -> String {
    format!("Scan {volume} for file system errors?")
}
pub fn offer_action(volume: &str) -> String {
    format!("Scan {volume}")
}
pub const CARD_VOLUMES: &str = "VOLUMES";
pub const CARD_SCAN: &str = "SCAN";
pub const CARD_PROACTIVE: &str = "PROACTIVE PROTECTION";
pub const WINDOWS_SUFFIX: &str = " · Windows";
pub const WINDOWS_VOLUME_UNLABELLED: &str = "Windows";
pub fn scanning_percent(percent: Option<i32>) -> String {
    match percent {
        Some(p) => format!("Scanning… {p}%"),
        None => "Scanning…".into(),
    }
}
pub const PILL_CLEAN: &str = "Clean";
pub const PILL_PROBLEMS: &str = "Problems found";
pub const PILL_COULD_NOT_RUN: &str = "Could not run";
pub const PILL_SCHEDULED: &str = "Repair scheduled";
pub const WAS_DUE_AT_RESTART: &str = "Was due at restart";
pub const NEVER_SCANNED: &str = "Never scanned";
pub const REFS_REPAIRS_ITSELF: &str = "ReFS repairs itself";
pub const POOL_OR_VIRTUAL: &str = "Drive pool or virtual volume";
pub const MENU_SCAN_READ_ONLY: &str = "Scan (read-only)";
pub const MENU_SPOT_FIX: &str = "Spot fix…";
pub const MENU_REPAIR: &str = "Repair…";
pub const MENU_REPAIR_RECOVER: &str = "Repair and scan for bad sectors…";
pub const SPOT_FIX_NEEDS_NTFS: &str = "Spot fix needs NTFS";
pub const HINT_ADMIN: &str = "Running as administrator: no prompts.";
pub const HINT_TASK: &str = "Scans start without a prompt.";
pub const HINT_PROMPT: &str = "Each scan asks for administrator approval.";
pub const NO_SCAN_RUNNING: &str = "No scan is running";
pub fn last_scan_sentence(utc: UtcTime) -> String {
    format!("Last scan {}.", format::recent_date(utc, true, None))
}
pub const NO_VOLUME_SCANNED: &str = "No volume has been scanned yet.";
pub const WAITING_APPROVAL_HEADING: &str = "Waiting for administrator approval…";
pub fn run_heading(volume: &str, repair: bool) -> String {
    if repair { format!("Repairing {volume}") } else { format!("Scanning {volume}") }
}
pub fn finished_heading(volume: &str, repair: bool) -> String {
    if repair { format!("Repair of {volume}") } else { format!("Scan of {volume}") }
}
pub fn run_subline(mode: ChkdskMode, started: UtcTime, trigger: ScanTrigger) -> String {
    let kind = if mode == ChkdskMode::Scan { "Read-only" } else { mode_name(mode) };
    let by = match trigger {
        ScanTrigger::FileSystemError => "started after a file system error",
        ScanTrigger::Routine => "routine scan",
        ScanTrigger::User => "started by you",
    };
    format!("{kind}{SEPARATOR}started {}{SEPARATOR}{by}", format::time_of_day(started))
}
pub const TIME_LEFT: &str = "Time left";
pub const ESTIMATING: &str = "Estimating…";
pub const COPY_OUTPUT: &str = "Copy output";
pub const CONSOLE_EMPTY: &str = "CHKDSK's output appears here as it runs.";
pub fn repair_title(volume: &str) -> String {
    format!("Repair {volume}?")
}
pub const REPAIR_SPOT_FIX_TEXT: &str = "Spot fix repairs only what the last scan recorded. It usually takes seconds.";
pub const REPAIR_FIX_TEXT: &str = "A full repair checks and fixes the whole file system. The volume is unavailable while it runs.";
pub const REPAIR_RECOVER_TEXT: &str = "This also reads every sector to find bad ones. On a large drive it can take many hours, and it adds load to a drive that may already be failing. Back up important data first.";
pub fn repair_windows_text(volume: &str) -> String {
    format!("{volume} holds Windows, so the repair runs the next time the PC restarts.")
}
pub const REPAIR_OTHER_TEXT: &str = "If the volume is in use, Disk Monitor does not force it offline. The repair waits for the next restart instead.";
pub const REPAIR_APPROVAL: &str = "Administrator approval is required.";
pub fn repair_confirm(volume: &str) -> String {
    format!("Repair {volume}")
}
pub const REPAIR_SCHEDULE: &str = "Schedule repair";
pub const CANCEL: &str = "Cancel";
pub const PROACTIVE_INTRO: &str = "Let Disk Monitor look for file system damage before it grows.";
pub const PROACTIVE_AUTO_LABEL: &str = "Scan after a file system error";
pub const PROACTIVE_AUTO_HELP: &str = "Read-only, at most once a day per volume";
pub const PROACTIVE_ROUTINE_LABEL: &str = "Routine scan";
pub const PROACTIVE_ROUTINE_HELP: &str = "Every fixed NTFS volume, only when plugged in";
pub fn proactive_next(next: Option<UtcTime>) -> String {
    match next {
        Some(next) if next > time::now() => format!("Next: {}", format::recent_date(next, false, None)),
        _ => "Next: due now".into(),
    }
}
pub const ROUTINE_OFF: &str = "Off";
pub const ROUTINE_WEEKLY: &str = "Weekly";
pub const ROUTINE_MONTHLY: &str = "Monthly";
pub const PROACTIVE_CLEAN_LABEL: &str = "Tell me when a scan is clean";
pub const PROACTIVE_CLEAN_HELP: &str = "For scans Disk Monitor starts on its own";
pub const PROACTIVE_PERF_LABEL: &str = "Use more system resources";
pub const PROACTIVE_PERF_HELP: &str = "Finishes sooner; the PC may feel slower";
pub const PROACTIVE_TASK_LABEL: &str = "Start scans without a prompt";
pub const PROACTIVE_TASK_INSTALLED: &str = "Read-only scans only. Repairs always ask.";
pub const PROACTIVE_TASK_PORTABLE: &str = "Available in the installed version";
pub const PROACTIVE_TASK_ELEVATED: &str = "Not needed while running as administrator";
pub const PROACTIVE_ASKS: &str = "Automatic scans ask before they run.";
pub const NOTHING_CHANGED: &str = "Nothing changed";
pub const APPROVAL_DECLINED: &str = "Administrator approval was declined.";

// --- Settings (subplan 08) -----------------------------------------------------------------------

pub const SECTION_GENERAL: &str = "General";
pub const SECTION_ALERTS: &str = "Alerts";
pub const SECTION_NOTIFICATIONS: &str = "Notifications";
pub const SECTION_MONITORING: &str = "Monitoring";
pub const SECTION_RULES: &str = "Rules";
pub const SECTION_UPDATES: &str = "Updates";
pub const SECTION_ADVANCED: &str = "Advanced";
pub const SECTION_ABOUT: &str = "About";
pub const INTRO_GENERAL: &str = "How Disk Monitor looks and starts.";
pub const INTRO_ALERTS: &str = "How each tier gets your attention.";
pub const INTRO_NOTIFICATIONS: &str = "When Disk Monitor tells you something outside its window.";
pub const INTRO_MONITORING: &str = "What Disk Monitor watches and how often.";
pub const INTRO_RULES: &str = "Change how serious each kind of event is, or turn it off. Changes apply at once to the whole history.";
pub const INTRO_UPDATES: &str = "Disk Monitor updates itself from signed releases on GitHub.";
pub const INTRO_ADVANCED: &str = "For troubleshooting.";
pub const SETTING_THEME: &str = "Theme";
pub const THEME_SYSTEM: &str = "System";
pub const THEME_LIGHT: &str = "Light";
pub const THEME_DARK: &str = "Dark";
pub const SETTING_STARTUP: &str = "Start with Windows";
pub const SETTING_STARTUP_HELP: &str = "Disk Monitor only watches while it runs";
pub const SETTING_START_TRAY: &str = "Start in the notification area";
pub const SETTING_START_TRAY_HELP: &str = "When started with Windows, no window opens";
pub const SETTING_CLOSE_TO_TRAY: &str = "Keep running in the notification area when closed";
pub const SETTING_FAILED: &str = "Could not change this setting";
pub const SETTING_FAILED_REASON: &str = "Windows did not accept the change. Details were saved to the log.";
pub const COLUMN_NOTIFY: &str = "NOTIFY";
pub const COLUMN_SOUND: &str = "SOUND";
pub const COLUMN_STICKY: &str = "STAY ON SCREEN";
pub fn tier_help(tier: Tier) -> &'static str {
    match tier {
        Tier::Critical => "Data is being lost, or a drive says it is failing",
        Tier::High => "Errors that need action soon",
        Tier::Medium => "Warnings worth a look",
        Tier::Low => "Information and housekeeping",
    }
}
pub const SEND_TEST: &str = "Send test";
pub const NOTIFY_FIRST: &str = "Turn on Notify first";
pub fn alert_switch_name(tier: Tier, column: &str) -> String {
    format!("{}{SEPARATOR}{column}", tier_name(tier))
}
pub const SETTING_WINDOWS_NOTIFICATIONS: &str = "Windows notifications";
pub const NOTIFICATIONS_ALLOWED: &str = "Allowed";
pub const NOTIFICATIONS_OFF_FOR_APP: &str = "Turned off for Disk Monitor in Windows settings";
pub const NOTIFICATIONS_OFF_FOR_USER: &str = "Turned off for all apps in Windows settings";
pub const NOTIFICATIONS_OFF_BY_POLICY: &str = "Turned off by your organization";
pub const NOTIFICATIONS_UNKNOWN: &str = "Could not be checked";
pub const OPEN_WINDOWS_SETTINGS: &str = "Open Windows settings";
pub fn last_notification_failed(error: &str) -> String {
    format!("Last notification failed: {error}")
}
pub const SETTING_SNOOZE: &str = "Snooze";
pub const SETTING_SNOOZE_HELP: &str = "Events are still recorded";
pub fn snoozed_until(until: UtcTime) -> String {
    format!("Snoozed until {}", snooze_time(until))
}
pub const NOT_SNOOZED: &str = "Not snoozed";
pub const SETTING_QUIET_HOURS: &str = "Quiet hours";
pub const SETTING_QUIET_HOURS_HELP: &str = "Notifications arrive silently in the notification centre";
pub const QUIET_FROM: &str = "From";
pub const QUIET_TO: &str = "To";
pub const SETTING_QUIET_CRITICAL: &str = "Critical alerts still pop up";
pub const SETTING_QUIET_CRITICAL_HELP: &str = "During quiet hours";
pub const SETTING_COMBINE: &str = "Combine repeats";
pub const SETTING_COMBINE_HELP: &str = "One notification per problem and drive in each period";
/// A choice of minutes: "Off" for 0, "1 hour" for 60, otherwise "{n} minutes".
pub fn minutes_choice(minutes: i32) -> String {
    match minutes {
        0 => SWITCH_OFF.into(),
        60 => "1 hour".into(),
        _ => format!("{minutes} minutes"),
    }
}
pub fn days_choice(days: i32) -> String {
    if days == 365 { "1 year".into() } else { format!("{days} days") }
}
pub fn percent_choice(percent: i32) -> String {
    if percent == 0 { SWITCH_OFF.into() } else { format::percent(percent as f64) }
}
pub const SETTING_HISTORY: &str = "History";
pub const SETTING_HISTORY_HELP: &str = "How far back to read the Windows logs";
pub const SETTING_INCLUDE_CHKDSK: &str = "Include CHKDSK results";
pub const SETTING_INCLUDE_CHKDSK_HELP: &str = "Including the scans Windows runs itself";
pub const SETTING_REMOVABLE: &str = "Lower the tier for removable media";
pub const SETTING_REMOVABLE_HELP: &str = "Memory cards and USB sticks often report errors when unplugged";
pub const SETTING_HEALTH_INTERVAL: &str = "Check drive health every";
pub const SETTING_HEALTH_INTERVAL_HELP: &str = "Sleeping drives are never woken";
pub const SETTING_TEMPERATURE: &str = "Temperature warning";
pub const SETTING_TEMPERATURE_HELP: &str = "Alert when a drive reaches this temperature";
pub const SETTING_LOW_SPACE: &str = "Low free space warning";
pub const SETTING_LOW_SPACE_HELP: &str = "For fixed volumes of 8 GB or more";
pub const FILTER_RULES: &str = "Filter rules";
pub const RESET_ALL: &str = "Reset all";
pub const NOTHING_CHANGED_YET: &str = "Nothing has been changed";
pub fn unrecognised_rule(id: &str) -> String {
    format!("Unrecognised event {id}")
}
pub fn rule_meta(id: &str, kind: ErrorKind, source: &str) -> String {
    format!("{id}{SEPARATOR}{}{SEPARATOR}{source}", kind_name(kind))
}
pub fn default_is(tier: Option<Tier>) -> String {
    match tier {
        Some(t) => format!("Default is {}", tier_name(t)),
        None => "Default is off".into(),
    }
}
pub const RESET: &str = "Reset";
pub fn rule_changed_tier(n: i64) -> String {
    match n {
        0 => NO_EVENTS_CHANGED.into(),
        1 => "1 event changed tier.".into(),
        _ => format!("{} events changed tier.", number(n)),
    }
}
pub fn rule_hidden(n: i64) -> String {
    match n {
        0 => NO_EVENTS_CHANGED.into(),
        1 => "1 event is now hidden.".into(),
        _ => format!("{} events are now hidden.", number(n)),
    }
}
pub fn rule_back(n: i64) -> String {
    match n {
        0 => NO_EVENTS_CHANGED.into(),
        1 => "1 event is back.".into(),
        _ => format!("{} events are back.", number(n)),
    }
}
pub const NO_EVENTS_CHANGED: &str = "No events changed.";
pub const RESET_ALL_TITLE: &str = "Reset all rules?";
pub fn reset_all_text(n: i64) -> String {
    format!(
        "Every kind of event goes back to its built-in tier, and ignored kinds come back. {} customised.",
        count(n, "rule is", "rules are")
    )
}
pub const RESET_RULES: &str = "Reset rules";
pub fn version_line(version: &str) -> String {
    format!("Version {version}")
}
pub const DOWNLOAD_INSTALL: &str = "Download and install";
pub const INSTALL_APP: &str = "Install Disk Monitor…";
pub const UPDATE_WAITS_FOR_SCAN: &str = "Available when the running scan has finished";
pub const RELEASE_NOTES: &str = "Release notes";
pub const SETTING_AUTO_UPDATE: &str = "Check for updates automatically";
pub const SETTING_AUTO_UPDATE_HELP: &str = "At start and once a day. Nothing is installed without you.";
pub const INSTALL_TITLE: &str = "Install Disk Monitor?";
pub const INSTALL_TEXT: &str = "The signed installer is downloaded and installs Disk Monitor for all users. Windows asks for administrator approval. Disk Monitor restarts when it is done.";
pub const INSTALL_CONFIRM: &str = "Install";
pub const SETTING_LOGS: &str = "Logs";
pub const SETTING_LOGS_HELP: &str = "Errors Disk Monitor ran into";
pub const OPEN_LOGS: &str = "Open logs folder";
pub const SETTING_DATA: &str = "Data";
pub const SETTING_DATA_HELP: &str = "Settings, history read state and scan results";
pub const OPEN_DATA: &str = "Open data folder";
pub const SETTING_DIAGNOSTICS: &str = "Diagnostics";
pub const SETTING_DIAGNOSTICS_HELP: &str = "Checks what Disk Monitor can see on this PC";
pub const RUN_SELF_CHECK: &str = "Run self-check";
pub const COPY_SYSTEM_REPORT: &str = "Copy system report";
pub const SELF_CHECK_TITLE: &str = "Self-check";
pub fn system_report_header(version: &str, windows: &str) -> String {
    format!("{APP_NAME} {version}\r\n{windows}")
}
pub const ABOUT_INSTALLED: &str = "Installed";
pub const ABOUT_PORTABLE: &str = "Portable";
pub const ABOUT_ADMIN: &str = "Running as administrator";
pub const ABOUT_STANDARD: &str = "Standard user";
pub const LINK_WEBSITE: &str = "Website";
pub const LINK_LICENCES: &str = "Licences";
pub const ABOUT_PRIVACY: &str = "Disk Monitor reads the Windows event logs and drive health on this PC and sends nothing anywhere. Its only network use is the update check against GitHub.";

// --- Updates (subplan 08, Updates) ---------------------------------------------------------------

pub const UPDATE_NEVER_CHECKED: &str = "Update status has not been checked.";
pub const UPDATE_CHECKING: &str = "Checking…";
pub const UPDATE_UP_TO_DATE: &str = "Disk Monitor is up to date.";
pub const UPDATE_UNVERIFIED: &str = "Update found, but it could not be verified. Nothing was installed.";
pub const UPDATE_NO_RELEASE: &str = "No release has been published yet.";
pub const UPDATE_TIMED_OUT: &str = "The request timed out.";
pub const UPDATE_EMPTY_RESPONSE: &str = "GitHub returned an empty release response.";
pub const UPDATE_LATEST_NONE: &str = "No release";
pub const UPDATE_LATEST_UNKNOWN: &str = "Unknown";
pub const UPDATE_CHECK_FIRST: &str = "Check for updates first.";
pub const UPDATE_NOTHING_TO_DOWNLOAD: &str = "No downloadable update is available.";
pub const UPDATE_NO_INSTALLER: &str = "No signed installer is available.";
pub const UPDATE_FILE_MISSING: &str = "The downloaded update file was not found.";
pub const UPDATE_METADATA_INCOMPLETE: &str = "The update information is incomplete.";
pub const UPDATE_SIZE_MISMATCH: &str = "The downloaded update does not match its signed size. Nothing was installed.";
pub const UPDATE_HASH_MISMATCH: &str = "The downloaded update does not match its signed checksum. Nothing was installed.";
pub fn update_available(version: &str) -> String {
    format!("Version {version} is available.")
}
pub fn update_downloading(percent: f64) -> String {
    format!("Downloading {}", format::percent(percent))
}
pub fn update_error(reason: &str) -> String {
    format!("Could not check for updates. {reason}")
}
pub fn update_bad_tag(tag: &str) -> String {
    format!("The latest release tag {tag} is not a version.")
}
