//! "DiskMonitor.exe --self-check": prints what the monitor can see on this machine and exits.
//! Changes nothing and shows no notifications. Exit code 0 means every check passed. The report
//! has the C# app's layout.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

use crate::chkdsk::task;
use crate::drives::{DriveSnapshot, scanner};
use crate::events::monitor::EventLogMonitor;
use crate::events::store::EventStore;
use crate::events::{DiskEvent, Tier};
use crate::notify::{ToastAction, ToastRequest, build_xml, links};
use crate::settings::AppSettings;
use crate::state::StateStore;
use crate::{cli, elevation, format, paths, startup, strings};

pub fn run(args: &[String]) -> i32 {
    // A GUI executable has no console of its own; borrow the one it was started from. The Settings
    // page asks for a UTF-8 file instead (--output).
    let output_path = cli::value(args, "--output").map(String::from);
    if output_path.is_none() {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    let mut out: Box<dyn Write> = match &output_path {
        Some(path) => match std::fs::File::create(path) {
            Ok(file) => Box::new(file),
            Err(_) => return 1,
        },
        None => Box::new(std::io::stdout()),
    };
    let verbose = cli::has(args, "--verbose");
    let mut failures = 0;
    let mut check = |out: &mut Box<dyn Write>, name: &str, ok: bool, detail: &str| {
        let _ = writeln!(out, "[{}] {name}: {detail}", if ok { " OK " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };

    let _ = writeln!(
        out,
        "Disk Monitor self-check · v{} · elevated={} · installed={}",
        crate::VERSION,
        if elevation::is_elevated() { "True" } else { "False" },
        if paths::is_installed_build() { "True" } else { "False" }
    );
    let _ = writeln!(out, "Data directory: {}", paths::data_dir().display());

    let mut settings = AppSettings::load();
    if let Some(days) = cli::value(args, "--days").and_then(|d| d.parse::<i32>().ok()).filter(|&d| d > 0) {
        settings.history_days = days; // look further back than the saved setting, for this run only
    }
    let warning = settings.temperature_warning_c;
    let history_days = settings.history_days;
    let state = Arc::new(StateStore::load(false));
    let store = Arc::new(EventStore::new(state.clone()));

    let drives = scanner::scan(warning, &DriveSnapshot::default());
    check(&mut out, "Drives", !drives.disks.is_empty(), &format!("{} physical, {} volumes", drives.disks.len(), drives.volumes.len()));
    let text = |value: Option<String>| value.unwrap_or_else(|| "-".into());
    for disk in &drives.disks {
        let serial = if disk.serial.chars().count() > 4 {
            format!("…{}", disk.serial.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>())
        } else {
            disk.serial.clone()
        };
        let _ = writeln!(
            out,
            "       Disk {}: {} | {} {} | {} | sn {serial} | fw {} | health {:?}{} | temp {} C | life {}% | poh {} | realloc {} pend {} unc {} crc {} media {} | smart attrs {} | predict {} | removable {} | volumes [{}] | port {}",
            disk.number,
            disk.display_name(),
            disk.bus_label(),
            disk.media_label(),
            format::size(disk.size_bytes as f64),
            disk.firmware,
            disk.health,
            if disk.asleep { " (asleep)" } else { "" },
            text(disk.temperature_c.map(|t| format!("{t:.0}"))),
            text(disk.life_remaining_percent.map(|v| v.to_string())),
            text(disk.power_on_hours.map(|v| v.to_string())),
            text(disk.reallocated.map(|v| v.to_string())),
            text(disk.pending.map(|v| v.to_string())),
            text(disk.uncorrectable.map(|v| v.to_string())),
            text(disk.crc_errors.map(|v| v.to_string())),
            text(disk.media_errors.map(|v| v.to_string())),
            disk.attributes.len(),
            text(disk.predict_failure.map(|v| if v { "True".into() } else { "False".into() })),
            if disk.removable_media { "True" } else { "False" },
            disk.volume_letters(),
            if disk.port_device.is_empty() { "-" } else { &disk.port_device }
        );
        for note in &disk.health_notes {
            let _ = writeln!(out, "         note: {note}");
        }
    }
    for volume in &drives.volumes {
        let _ = writeln!(
            out,
            "       {} '{}' {} | {} free of {} | dirty {} | disks [{}] | {} | system {} | removable {} | foreign driver {}",
            volume.letter,
            volume.label,
            volume.file_system,
            format::size(volume.free_bytes as f64),
            format::size(volume.total_bytes as f64),
            volume.dirty.map_or("unknown".to_string(), |d| if d { "True".into() } else { "False".into() }),
            volume.disk_numbers.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(","),
            volume.nt_device,
            if volume.is_system { "True" } else { "False" },
            if volume.removable { "True" } else { "False" },
            if volume.foreign_driver { "True" } else { "False" }
        );
    }

    for volume in &drives.hidden_volumes {
        let disks = volume.disk_numbers.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        let _ = writeln!(out, "       (no letter) {} | disks [{disks}] | {}", volume.guid_path, volume.nt_device);
    }

    let snapshot = Arc::new(drives);
    let shared = Arc::new(RwLock::new(settings));
    let monitor = EventLogMonitor::new(shared, store.clone(), state.clone(), move || snapshot.clone());
    let missed: Arc<Mutex<Vec<DiskEvent>>> = Arc::default();
    {
        let missed = missed.clone();
        monitor.on_missed_events(move |events, _| missed.lock().unwrap_or_else(|e| e.into_inner()).extend(events));
    }
    let watch = Instant::now();
    monitor.start();
    let elapsed = watch.elapsed().as_millis();
    let events = store.snapshot();
    let error = monitor.last_error();
    check(
        &mut out,
        "Event logs",
        monitor.is_live() && error.is_none(),
        &format!(
            "live={}, {} providers, {} events in {history_days} days, loaded in {elapsed} ms{}",
            if monitor.is_live() { "True" } else { "False" },
            monitor.watched_provider_count(),
            events.len(),
            error.as_deref().map(|e| format!(", error: {e}")).unwrap_or_default()
        ),
    );
    monitor.dispose();
    for tier in Tier::DESCENDING {
        let _ = writeln!(out, "       {:<8} {}", strings::tier_name(tier), events.iter().filter(|e| e.tier == tier).count());
    }
    let mut groups: Vec<(String, Vec<&DiskEvent>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for event in events.iter() {
        let key = event.group_key();
        match index.get(&key) {
            Some(&i) => groups[i].1.push(event),
            None => {
                index.insert(key.clone(), groups.len());
                groups.push((key, vec![event]));
            }
        }
    }
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    for (_, group) in groups.iter().take(if verbose { 40 } else { 12 }) {
        let sample = group[0];
        let _ = writeln!(
            out,
            "       {:>5}x [{:<8}] {:<16} {} | {} | scan={}",
            group.len(),
            strings::tier_name(sample.tier),
            sample.rule_id,
            sample.title,
            sample.device_text,
            if sample.suggest_scan { "True" } else { "False" }
        );
        if verbose {
            let _ = writeln!(out, "              {}", format::single_line(&sample.message, 200));
        }
    }

    let request = ToastRequest {
        title: "Critical: Bad block on disk".into(),
        line1: "Disk 0 · \"Example\" <drive> & co (C:)".into(),
        line2: "Back up this drive now.".into(),
        attribution: "System log · disk 7".into(),
        launch_uri: links::for_event("System|1|2"),
        actions: vec![
            ToastAction { label: "View details".into(), uri: links::for_event("System|1|2"), dismiss: false },
            ToastAction { label: "Not now".into(), uri: String::new(), dismiss: true },
        ],
        sticky: true,
        ..Default::default()
    };
    let xml = build_xml(&request);
    let round_trip = links::try_parse(Some(&links::for_event("System|1|2"))).is_some_and(|c| c.verb == links::VERB_EVENT && c.get("key") == Some("System|1|2"));
    let well_formed = is_well_formed(&xml);
    check(&mut out, "Toast content", well_formed && xml.starts_with("<toast") && round_trip, &format!("{} characters of well-formed XML, links round-trip", xml.encode_utf16().count()));
    check(&mut out, "Startup entry", true, if startup::is_enabled() { "enabled" } else { "not enabled" });
    check(&mut out, "Prompt-free scans", true, if task::is_registered(false) { "task registered" } else { "not registered (scans will ask for approval)" });
    let _ = writeln!(out, "{}", if failures == 0 { "Self-check passed.".to_string() } else { format!("Self-check found {failures} problem(s).") });
    let _ = out.flush();
    if failures == 0 { 0 } else { 1 }
}

/// A small check that tags nest properly and attribute quotes close: enough to catch a broken
/// toast template (no entity or DTD handling, which the toast XML never uses).
fn is_well_formed(xml: &str) -> bool {
    let mut stack: Vec<&str> = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>').map(|e| start + e) else {
            return false;
        };
        let tag = &rest[start + 1..end];
        if tag.matches('"').count() % 2 != 0 {
            return false;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if stack.pop() != Some(name.trim()) {
                return false;
            }
        } else if !tag.ends_with('/') {
            stack.push(tag.split_whitespace().next().unwrap_or(""));
        }
        rest = &rest[end + 1..];
    }
    stack.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_check() {
        assert!(is_well_formed("<a x=\"1\"><b/><c>t</c></a>"));
        assert!(!is_well_formed("<a><b></a>"));
        assert!(!is_well_formed("<a x=\"1>"));
    }
}
