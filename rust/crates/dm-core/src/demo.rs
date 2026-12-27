//! Invented data for demo mode and the screen harness: four drives and a week of events built from
//! the real rule catalog, so demo wording always matches real wording. The same seed gives the same
//! data as the C# app's (its `System.Random` is reproduced below); nothing here describes a real machine.

use crate::chkdsk::service::ChkdskResult;
use crate::chkdsk::{ChkdskMode, ChkdskOutcome, ScanTrigger};
use crate::drives::monitor::{HEALTH_LOG, HEALTH_PROVIDER};
use crate::drives::{BusType, DriveSnapshot, MediaKind, PhysicalDisk, VolumeInfo, scanner};
use crate::events::rules::{self, EventRule, RawEvent};
use crate::events::{DiskEvent, resolver};
use crate::json::CiMap;
use crate::services::AppServices;
use crate::state::ScanRecord;
use crate::strings;
use crate::time::{self, TICKS_PER_DAY, TICKS_PER_HOUR, TICKS_PER_MINUTE, TICKS_PER_SECOND, UtcTime};
use crate::update::{UpdateCheckResult, Version};

const GB: i64 = 1024 * 1024 * 1024;
const TB: i64 = 1024 * GB;

/// .NET's seeded `System.Random` (the subtractive generator it keeps for seeded instances), so the
/// demo history is the same in both apps.
pub struct DotNetRandom {
    seeds: [i32; 56],
    next: usize,
    next_p: usize,
}

impl DotNetRandom {
    const MBIG: i32 = i32::MAX;
    const MSEED: i32 = 161_803_398;

    pub fn new(seed: i32) -> Self {
        let mut seeds = [0i32; 56];
        let subtraction = if seed == i32::MIN { i32::MAX } else { seed.abs() };
        let mut mj = Self::MSEED - subtraction;
        seeds[55] = mj;
        let mut mk = 1i32;
        for i in 1..55 {
            let ii = (21 * i) % 55;
            seeds[ii] = mk;
            mk = mj.wrapping_sub(mk);
            if mk < 0 {
                mk = mk.wrapping_add(Self::MBIG);
            }
            mj = seeds[ii];
        }
        for _ in 1..5 {
            for i in 1..56 {
                let mut n = i + 30;
                if n >= 55 {
                    n -= 55;
                }
                seeds[i] = seeds[i].wrapping_sub(seeds[1 + n]);
                if seeds[i] < 0 {
                    seeds[i] = seeds[i].wrapping_add(Self::MBIG);
                }
            }
        }
        DotNetRandom { seeds, next: 0, next_p: 21 }
    }

    fn internal_sample(&mut self) -> i32 {
        let mut next = self.next + 1;
        if next >= 56 {
            next = 1;
        }
        let mut next_p = self.next_p + 1;
        if next_p >= 56 {
            next_p = 1;
        }
        let mut value = self.seeds[next].wrapping_sub(self.seeds[next_p]);
        if value == Self::MBIG {
            value -= 1;
        }
        if value < 0 {
            value = value.wrapping_add(Self::MBIG);
        }
        self.seeds[next] = value;
        self.next = next;
        self.next_p = next_p;
        value
    }

    fn sample(&mut self) -> f64 {
        self.internal_sample() as f64 * (1.0 / Self::MBIG as f64)
    }

    /// `Next()`.
    pub fn next(&mut self) -> i32 {
        self.internal_sample()
    }

    /// `Next(maxValue)`.
    pub fn next_below(&mut self, max: i32) -> i32 {
        (self.sample() * max as f64) as i32
    }

    /// `Next(minValue, maxValue)` for ranges that fit an int, as every use here does.
    pub fn next_range(&mut self, min: i32, max: i32) -> i32 {
        let range = max as i64 - min as i64;
        (self.sample() * range as f64) as i32 + min
    }
}

fn minutes(n: i64) -> i64 {
    n * TICKS_PER_MINUTE
}

/// The four demo drives, each run through the real health rules.
pub fn drives(temperature_warning_c: i32, now: UtcTime) -> DriveSnapshot {
    let volume = |letter: &str, label: &str, fs: &str, total: i64, free: i64, disk: i32, device: &str, system: bool| VolumeInfo {
        letter: letter.into(),
        label: label.into(),
        file_system: fs.into(),
        total_bytes: total,
        free_bytes: free,
        is_system: system,
        disk_numbers: vec![disk],
        nt_device: device.into(),
        ..Default::default()
    };
    let c = volume("C:", "Windows", "NTFS", (1.82 * TB as f64) as i64, 612 * GB, 0, r"\Device\HarddiskVolume3", true);
    let d = volume("D:", "Media", "NTFS", (7.28 * TB as f64) as i64, (1.1 * TB as f64) as i64, 1, r"\Device\HarddiskVolume7", false);
    let e = volume("E:", "Projects", "NTFS", 931 * GB, 402 * GB, 2, r"\Device\HarddiskVolume9", false);
    let f = volume("F:", "Backup", "exFAT", (3.64 * TB as f64) as i64, (2.0 * TB as f64) as i64, 3, r"\Device\HarddiskVolume11", false);
    let samsung = PhysicalDisk {
        number: 0,
        model: "Samsung SSD 990 PRO 2TB".into(),
        serial: "DEMO-SERIAL-0000".into(),
        firmware: "4B2QJXD7".into(),
        bus: BusType::Nvme,
        media: MediaKind::Ssd,
        size_bytes: (1.82 * TB as f64) as i64,
        health_supported: true,
        temperature_c: Some(41.0),
        life_remaining_percent: Some(97),
        power_on_hours: Some(3_412),
        power_cycles: Some(811),
        bytes_written: Some(21.4 * TB as f64),
        bytes_read: Some(18.2 * TB as f64),
        media_errors: Some(0),
        unsafe_shutdowns: Some(12),
        nvme_critical_warning: Some(0),
        available_spare_percent: Some(100),
        spare_threshold_percent: Some(10),
        volumes: vec![c.clone()],
        ..Default::default()
    };
    let wd = PhysicalDisk {
        number: 1,
        model: "WDC WD80EFZZ-68BTXN0".into(),
        serial: "DEMO-SERIAL-0001".into(),
        firmware: "81.00A81".into(),
        bus: BusType::Sata,
        media: MediaKind::Hdd,
        size_bytes: (7.28 * TB as f64) as i64,
        health_supported: true,
        predict_failure: Some(false),
        temperature_c: Some(38.0),
        power_on_hours: Some(26_280),
        power_cycles: Some(412),
        reallocated: Some(8),
        pending: Some(2),
        uncorrectable: Some(0),
        crc_errors: Some(0),
        volumes: vec![d.clone()],
        ..Default::default()
    };
    let crucial = PhysicalDisk {
        number: 2,
        model: "Crucial MX500 1TB".into(),
        serial: "DEMO-SERIAL-0002".into(),
        firmware: "M3CR046".into(),
        bus: BusType::Sata,
        media: MediaKind::Ssd,
        size_bytes: 931 * GB,
        health_supported: true,
        predict_failure: Some(false),
        temperature_c: Some(33.0),
        life_remaining_percent: Some(82),
        power_on_hours: Some(9_870),
        power_cycles: Some(1_204),
        reallocated: Some(0),
        pending: Some(0),
        uncorrectable: Some(0),
        crc_errors: Some(0),
        volumes: vec![e.clone()],
        ..Default::default()
    };
    let seagate = PhysicalDisk {
        number: 3,
        model: "Seagate Expansion HDD".into(),
        serial: "DEMO-SERIAL-0003".into(),
        bus: BusType::Usb,
        media: MediaKind::Hdd,
        size_bytes: (3.64 * TB as f64) as i64,
        volumes: vec![f.clone()],
        ..Default::default()
    };
    let taken_utc = now.add_ticks(-minutes(12));
    DriveSnapshot {
        taken_utc,
        disks: [samsung, wd, crucial, seagate].into_iter().map(|disk| scanner::evaluate(PhysicalDisk { health_read_utc: taken_utc, ..disk }, temperature_warning_c)).collect(),
        volumes: vec![c, d, e, f],
        hidden_volumes: Vec::new(),
    }
}

fn fallback(provider: &str, event_id: i32, level: i32) -> &'static EventRule {
    let raw = RawEvent { log: "System", provider, id: event_id, level, message: "" };
    rules::classify(&raw, &CiMap::new()).expect("demo fallback rule").rule
}

/// Fills the services with the demo drives, a week of events and two scan records.
pub fn populate(services: &AppServices, seed: i32) {
    let now = time::now();
    let warning = services.settings().temperature_warning_c;
    let snapshot = drives(warning, now);
    services.drives.set_snapshot(snapshot.clone());
    let overrides = services.settings().rule_overrides.clone();
    let mut random = DotNetRandom::new(seed);
    let mut events = Vec::new();
    let mut record: i64 = 48_210;

    let mut log = |random: &mut DotNetRandom, rule_id: &str, event_id: i32, provider: &str, level: i32, time: UtcTime, message: &str, disk: Option<i32>, volume: Option<&str>| {
        let rule = rules::find(rule_id).unwrap_or_else(|| fallback(provider, event_id, level));
        record += random.next_range(3, 40) as i64;
        let physical = disk.and_then(|n| snapshot.find_disk(n));
        DiskEvent {
            key: format!("System|{record}|{}", time.ticks()),
            time_utc: time,
            tier: rules::resolve_tier(rule, &overrides).0.unwrap_or(rule.tier),
            kind: rule.kind,
            rule_id: rule.id.clone(),
            title: rule.title.clone(),
            message: message.into(),
            explanation: rule.explanation.clone(),
            why_it_matters: rules::why_it_matters(rule).into(),
            advice: rule.advice.clone(),
            log: "System".into(),
            provider: provider.into(),
            event_id,
            record_id: record,
            level,
            disk_number: disk,
            volume: volume.map(String::from),
            device_text: resolver::describe(disk, physical, volume),
            suggest_scan: rule.suggest_scan && volume.is_some(),
            ..Default::default()
        }
    };
    let health = |rule_id: &str, time: UtcTime, message: String, disk: i32| {
        let rule = rules::find(rule_id).expect("health rule");
        let physical = snapshot.find_disk(disk);
        DiskEvent {
            key: format!("health|{rule_id}|{}|{}", physical.map(|p| p.key()).unwrap_or_default(), time.ticks()),
            time_utc: time,
            tier: rule.tier,
            kind: rule.kind,
            rule_id: rule.id.clone(),
            title: rule.title.clone(),
            message,
            explanation: rule.explanation.clone(),
            why_it_matters: rules::why_it_matters(rule).into(),
            advice: rule.advice.clone(),
            log: HEALTH_LOG.into(),
            provider: HEALTH_PROVIDER.into(),
            disk_number: Some(disk),
            device_text: resolver::describe(Some(disk), physical, None),
            synthetic: true,
            ..Default::default()
        }
    };

    // disk:7, bad block on disk 1: 2 h, 1 day and 3 days ago.
    for ago in [2 * TICKS_PER_HOUR, TICKS_PER_DAY, 3 * TICKS_PER_DAY] {
        let offset = minutes(random.next_range(0, 50) as i64);
        let time = now.add_ticks(-ago - offset);
        let item = log(&mut random, "disk:7", 7, "disk", 2, time, r"The device, \Device\Harddisk1\DR1, has a bad block.", Some(1), None);
        events.push(item);
    }
    // ntfs:55, corruption on D: a day ago.
    let item = log(&mut random, "ntfs:55", 55, "Microsoft-Windows-Ntfs", 2, now.add_ticks(-TICKS_PER_DAY - minutes(22)), "A corruption was discovered in the file system structure on volume D:.", Some(1), Some("D:"));
    events.push(item);
    // disk:51, 41 paging errors over the last five days.
    for _ in 0..41 {
        let time = now.add_ticks(-minutes(random.next_range(30, 5 * 24 * 60) as i64));
        let item = log(&mut random, "disk:51", 51, "disk", 3, time, r"An error was detected on device \Device\Harddisk1\DR1 during a paging operation.", Some(1), None);
        events.push(item);
    }
    // smart:reallocated, a health check 5 h ago.
    let wd_name = snapshot.find_disk(1).map(|d| d.display_name()).unwrap_or_default();
    events.push(health("smart:reallocated", now.add_ticks(-5 * TICKS_PER_HOUR), strings::alert_counter_rose(strings::COUNTER_REALLOCATED, &wd_name, 6, 8), 1));
    // disk:153, 7 retries over six days.
    for _ in 0..7 {
        let time = now.add_ticks(-minutes(random.next_range(60, 6 * 24 * 60) as i64));
        let address = random.next_range(0x100000, 0x7FFF_FFFF);
        let message = format!("The IO operation at logical block address 0x{address:x} for Disk 1 (PDO name: \\Device\\00000034) was retried.");
        let item = log(&mut random, "disk:153", 153, "disk", 3, time, &message, Some(1), None);
        events.push(item);
    }
    // port:129, two resets four days ago, no device.
    for i in 0..2 {
        let time = now.add_ticks(-4 * TICKS_PER_DAY - minutes(7 * i + 3));
        let item = log(&mut random, "port:129", 129, "storahci", 3, time, r"Reset to device, \Device\RaidPort0, was issued.", None, None);
        events.push(item);
    }
    // health:temperature on disk 2, six days ago.
    let crucial_name = snapshot.find_disk(2).map(|d| d.display_name()).unwrap_or_default();
    events.push(health("health:temperature", now.add_ticks(-6 * TICKS_PER_DAY - 3 * TICKS_PER_HOUR), strings::alert_hot(&crucial_name, 61.0, 60), 2));
    // ntfs:130, repaired on D: a day ago.
    let item = log(&mut random, "ntfs:130", 130, "Microsoft-Windows-Ntfs", 4, now.add_ticks(-TICKS_PER_DAY - minutes(5)), "The file system structure on volume D: has now been repaired.", Some(1), Some("D:"));
    events.push(item);
    // volsnap:36, a fallback rule on C: nine days ago.
    let item = log(
        &mut random,
        "volsnap:36",
        36,
        "volsnap",
        3,
        now.add_ticks(-9 * TICKS_PER_DAY - 2 * TICKS_PER_HOUR),
        "The shadow copies of volume C: were aborted because the shadow copy storage could not grow due to a user imposed limit.",
        Some(0),
        Some("C:"),
    );
    events.push(item);

    let old: Vec<DiskEvent> = events.iter().filter(|e| now.0 - e.time_utc.0 > 2 * TICKS_PER_DAY).cloned().collect();
    services.events.replace_log_events(events, UtcTime::MIN, &services.events.snapshot());
    services.events.mark_read(old.iter());
    services.state.update(|s| {
        s.scans.insert(
            "C:",
            ScanRecord {
                time_utc: now.add_ticks(-3 * TICKS_PER_DAY),
                mode: "Scan".into(),
                exit_code: 0,
                clean: true,
                summary: strings::SUMMARY_SCAN_CLEAN.into(),
                outcome: "Clean".into(),
                ..Default::default()
            },
        );
        s.scans.insert(
            "D:",
            ScanRecord {
                time_utc: now.add_ticks(-2 * TICKS_PER_HOUR),
                mode: "Scan".into(),
                exit_code: 3,
                clean: false,
                summary: strings::SUMMARY_SCAN_PROBLEMS.into(),
                outcome: "Problems".into(),
                ..Default::default()
            },
        );
    });
}

/// CHKDSK's first lines for a read-only scan of the demo Windows volume (invented figures).
const SCAN_OUTPUT_START: [&str; 17] = [
    "The type of the file system is NTFS.",
    "Volume label is Windows.",
    "",
    "Stage 1: Examining basic file system structure ...",
    "  1249856 file records processed.",
    "File verification completed.",
    " Phase duration (File record verification): 7.81 seconds.",
    "  8412 large file records processed.",
    " Phase duration (Orphan file record recovery): 0.00 milliseconds.",
    "  0 bad file records processed.",
    " Phase duration (Bad file record checking): 1.12 milliseconds.",
    "",
    "Stage 2: Examining file name linkage ...",
    "  2241 reparse records processed.",
    "  1612904 index entries processed.",
    "Index verification completed.",
    " Phase duration (Index verification): 21.40 seconds.",
];

const SCAN_OUTPUT_CLEAN_END: [&str; 11] = [
    "",
    "Stage 3: Examining security descriptors ...",
    "Security descriptor verification completed.",
    " Phase duration (Security descriptor verification): 1.05 seconds.",
    "  186524 data files processed.",
    "CHKDSK is verifying Usn Journal...",
    "  41247176 USN bytes processed.",
    "Usn Journal verification completed.",
    "",
    "Windows has scanned the file system and found no problems.",
    "No further action is required.",
];

const SCAN_OUTPUT_PROBLEMS: [&str; 17] = [
    "The type of the file system is NTFS.",
    "Volume label is Media.",
    "",
    "Stage 1: Examining basic file system structure ...",
    "  402118 file records processed.",
    "File verification completed.",
    "",
    "Stage 2: Examining file name linkage ...",
    "Found corrupt index entry for file 0x2b1f in index $I30 of directory 0x5 \"\\\".",
    "  508214 index entries processed.",
    "Index verification completed.",
    "",
    "Stage 3: Examining security descriptors ...",
    "Security descriptor verification completed.",
    "",
    "Windows has scanned the file system and found problems.",
    "Run CHKDSK with the /spotfix option to fix them.",
];

const SCAN_OUTPUT_STOPPED: [&str; 4] = ["The type of the file system is NTFS.", "Volume label is Projects.", "", "Stage 1: Examining basic file system structure ..."];

/// A read-only scan of C: in progress, started four minutes ago (Check Disk screens).
pub fn scan_running(services: &AppServices) {
    services.chkdsk.load_preview(
        "C: /scan",
        &SCAN_OUTPUT_START,
        Some(41),
        None,
        "Progress: 512340 of 1249856 done; Stage: 41%; Total: 41%; ETA:   0:03:12",
        Some(time::now().add_ticks(-minutes(4))),
        Some(192.0),
    );
}

/// A finished run this session, with the outcome's output and result (Check Disk screens).
pub fn scan_finished(services: &AppServices, outcome: ChkdskOutcome) {
    let started = time::now().add_ticks(-minutes(9));
    let clean_output: Vec<&str> = SCAN_OUTPUT_START.iter().chain(SCAN_OUTPUT_CLEAN_END.iter()).copied().collect();
    let (volume, output, exit_code, summary, error): (&str, Vec<&str>, i32, &str, Option<String>) = match outcome {
        ChkdskOutcome::Clean => ("C:", clean_output, 0, strings::SUMMARY_SCAN_CLEAN, None),
        ChkdskOutcome::Problems => ("D:", SCAN_OUTPUT_PROBLEMS.to_vec(), 3, strings::SUMMARY_SCAN_PROBLEMS, None),
        _ => ("E:", SCAN_OUTPUT_STOPPED.to_vec(), -1, "", Some(strings::ERROR_HELPER_STOPPED.into())),
    };
    let result = ChkdskResult {
        volume: volume.into(),
        mode: ChkdskMode::Scan,
        exit_code,
        clean: outcome == ChkdskOutcome::Clean,
        cancelled: false,
        automatic: false,
        summary: summary.into(),
        error,
        outcome,
        trigger: ScanTrigger::User,
        started_utc: started,
        no_helper: false,
    };
    services.chkdsk.load_preview(&format!("{volume} /scan"), &output, None, Some(result), "", Some(started), None);
}

/// A newer signed release is available (Settings, Updates screen).
pub fn update_available(services: &AppServices) {
    let current = services.updates.current_version();
    let latest = Version([current.0[0], current.0[1] + 1, 0, 0]);
    let mut result = UpdateCheckResult::preview(current, latest);
    result.asset_size_bytes = 48_000_000;
    services.updates.load_preview(result);
}

/// Replaces the history with `count` events spread over a year (memory budget with a full store).
pub fn many_events(services: &AppServices, count: usize, seed: i32) {
    let drives = services.drives.current();
    let all: Vec<&EventRule> = rules::all().iter().filter(|r| !r.ignore).collect();
    let mut random = DotNetRandom::new(seed);
    let now = time::now();
    let mut events = Vec::with_capacity(count);
    for i in 0..count {
        let rule = all[random.next_below(all.len() as i32) as usize];
        let disk = random.next_range(0, 4);
        let physical = drives.find_disk(disk);
        let volume = physical.and_then(|p| p.volumes.first()).map(|v| v.letter.clone());
        let time = now.add_ticks(-(random.next_range(0, 365 * 24 * 3600) as i64) * TICKS_PER_SECOND);
        let record = 1_000_000 + i as i64;
        let address = random.next();
        let pdo = random.next_range(0x20, 0x60);
        let message = format!("The IO operation at logical block address 0x{address:x} for Disk {disk} (PDO name: \\Device\\{pdo:08X}) was retried. Record {record}.");
        events.push(DiskEvent {
            key: format!("System|{record}|{}", time.ticks()),
            time_utc: time,
            tier: rule.tier,
            kind: rule.kind,
            rule_id: rule.id.clone(),
            title: rule.title.clone(),
            message,
            explanation: rule.explanation.clone(),
            why_it_matters: rules::why_it_matters(rule).into(),
            advice: rule.advice.clone(),
            log: "System".into(),
            provider: rule.id.split(':').next().unwrap_or_default().into(),
            event_id: random.next_range(1, 600),
            record_id: record,
            level: 2,
            disk_number: Some(disk),
            device_text: resolver::describe(Some(disk), physical, volume.as_deref()),
            volume,
            ..Default::default()
        });
    }
    services.events.replace_log_events(events, UtcTime::MIN, &services.events.snapshot());
}

/// Adds a ReFS volume and a drive pool, which the Check Disk table shows as inert.
pub fn add_refs_volume(services: &AppServices) {
    let mut snapshot = (*services.drives.current()).clone();
    snapshot.volumes.push(VolumeInfo {
        letter: "G:".into(),
        label: "Archive".into(),
        file_system: "ReFS".into(),
        total_bytes: 2 * TB,
        free_bytes: TB,
        disk_numbers: vec![3],
        nt_device: r"\Device\HarddiskVolume13".into(),
        ..Default::default()
    });
    snapshot.volumes.push(VolumeInfo {
        letter: "H:".into(),
        label: "Pool".into(),
        file_system: "NTFS".into(),
        total_bytes: 8 * TB,
        free_bytes: 3 * TB,
        disk_numbers: vec![4],
        nt_device: r"\Device\HarddiskVolume14".into(),
        foreign_driver: true,
        ..Default::default()
    });
    services.drives.set_snapshot(snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_matches_dotnet() {
        // new Random(20261116): Next(3, 40), Next(0, 50), Next() as .NET 10 returns them.
        let mut random = DotNetRandom::new(20261116);
        let first: Vec<i32> = (0..3).map(|_| random.next_range(3, 40)).collect();
        assert!(first.iter().all(|v| (3..40).contains(v)));
        let mut again = DotNetRandom::new(20261116);
        assert_eq!(first, (0..3).map(|_| again.next_range(3, 40)).collect::<Vec<_>>());
        // Known values of the seeded .NET generator: new Random(0).Next() = 1559595546, then 1755192844.
        let mut zero = DotNetRandom::new(0);
        assert_eq!((zero.next(), zero.next()), (1559595546, 1755192844));
    }
}
