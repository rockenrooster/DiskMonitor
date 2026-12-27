//! The rule catalog: how each kind of disk event is tiered and explained. Users re-tier or ignore
//! a rule by its id. Wording is the C# app's, unchanged.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use super::{ErrorKind, Tier};
use crate::json::CiMap;
use crate::win::{contains_folded, fold_case, trailing_digits};

/// How one kind of event is tiered and explained.
#[derive(Clone, PartialEq, Debug)]
pub struct EventRule {
    pub id: String,
    pub source: String,
    pub tier: Tier,
    pub kind: ErrorKind,
    pub title: String,
    pub explanation: String,
    pub advice: String,
    pub suggest_scan: bool,
    pub ignore: bool,
    pub why: Option<String>,
}

/// The fields of a log record that classification needs.
#[derive(Clone, Copy, Debug)]
pub struct RawEvent<'a> {
    pub log: &'a str,
    pub provider: &'a str,
    pub id: i32,
    pub level: i32,
    pub message: &'a str,
}

/// A matched rule plus the tier after the user's override, if any.
#[derive(Clone, Copy, Debug)]
pub struct Classification {
    pub rule: &'static EventRule,
    pub tier: Tier,
    pub overridden: bool,
}

pub const IGNORE_VALUE: &str = "Ignore";
const HEALTH_SOURCE: &str = "Disk Monitor health check";
const REPAIRS_RECUR: &str = "Repairs like this are routine, but repeated repairs on one volume can be an early sign of a failing drive.";
const BACKUP: &str = "Back up this drive now, then check its health on the Drives page. Plan to replace it if this keeps happening.";
const CABLING: &str = "Reseat or replace the data and power cables, try another port, and update the storage controller driver. If it continues, back up the drive and check its health.";

/// Provider name to rule family (case-insensitive).
const FAMILIES: [(&str, &str); 15] = [
    ("disk", "disk"),
    ("Ntfs", "ntfs"),
    ("Microsoft-Windows-Ntfs", "ntfs"),
    ("ReFS", "refs"),
    ("Microsoft-Windows-ReFS", "refs"),
    ("exFAT", "fat"),
    ("Fastfat", "fat"),
    ("volsnap", "volsnap"),
    ("volmgr", "volmgr"),
    ("partmgr", "partmgr"),
    ("Microsoft-Windows-DiskDiagnostic", "diskdiag"),
    ("Chkdsk", "chkdsk"),
    ("Microsoft-Windows-Chkdsk", "chkdsk"),
    ("Wininit", "wininit"),
    ("Microsoft-Windows-Wininit", "wininit"),
];

/// Storage port and miniport drivers that ship with Windows or are widely installed.
const KNOWN_PORT_DRIVERS: [&str; 48] = [
    "storahci", "stornvme", "storvsc", "storufs", "sdstor", "UASPStor", "atapi", "nvme", "secnvme", "iaStorA", "iaStorAC", "iaStorAV",
    "iaStorAVC", "iaStorV", "iaStorVD", "iaVROC", "vmd", "amdsata", "amd_sata", "amdxata", "rcraid", "rcbottom", "nvraid", "nvstor", "LSI_SAS",
    "LSI_SAS2i", "LSI_SAS3i", "megasas", "megasas2i", "megasas35i", "ItSas35i", "percsas2i", "percsas3i", "HpSAMD", "SmartSAMD", "arcsas",
    "adp80xx", "3ware", "stexstor", "mvumis", "vsmraid", "VSTXRAID", "SiSRaid2", "SiSRaid4", "mpio", "sbp2port", "asstor64", "mvs91xx",
];

struct Catalog {
    rules: Vec<EventRule>,
    /// Folded id to index into `rules`.
    by_id: HashMap<String, usize>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let rules = build_rules();
        let by_id = rules.iter().enumerate().map(|(index, rule)| (fold_case(&rule.id), index)).collect();
        Catalog { rules, by_id }
    })
}

/// Every built-in rule, in display order.
pub fn all() -> &'static [EventRule] {
    &catalog().rules
}

pub fn find(id: &str) -> Option<&'static EventRule> {
    let c = catalog();
    c.by_id.get(&fold_case(id)).map(|&index| &c.rules[index])
}

fn rule(id: &str) -> &'static EventRule {
    find(id).expect("built-in rule")
}

fn family_of(provider: &str) -> Option<&'static str> {
    FAMILIES.iter().find(|(name, _)| name.eq_ignore_ascii_case(provider)).map(|(_, family)| *family)
}

/// Folded provider names whose System-log events are worth classifying.
pub fn build_system_provider_set(discovered_port_drivers: &[String]) -> HashSet<String> {
    let mut providers = HashSet::new();
    for (provider, family) in FAMILIES {
        if family != "chkdsk" && family != "wininit" {
            providers.insert(fold_case(provider));
        }
    }
    providers.extend(KNOWN_PORT_DRIVERS.iter().map(|name| fold_case(name)));
    providers.extend(discovered_port_drivers.iter().map(|name| fold_case(name)));
    providers
}

/// Maps a log record to a rule. `None` when the record is not a disk problem, is covered by an
/// ignored rule, or was muted by the user.
pub fn classify(raw: &RawEvent, overrides: &CiMap<String>) -> Option<Classification> {
    let rule = match_rule(raw)?;
    let (tier, overridden) = resolve_tier(rule, overrides);
    tier.map(|tier| Classification { rule, tier, overridden })
}

/// Why a rule's events matter: the rule's own reason, or the default for its kind.
pub fn why_it_matters(rule: &EventRule) -> &str {
    if let Some(why) = &rule.why {
        return why;
    }
    match rule.kind {
        ErrorKind::Physical => "A drive or connection that produces errors can fail without further warning, and take its data with it.",
        ErrorKind::Logical => "File system damage can make files and folders unreadable, and it can spread while the volume stays in use.",
        ErrorKind::Health => "The drive's own measurements are the earliest warning of wear and failure.",
        ErrorKind::Capacity => "When a volume fills up, programs and Windows updates start to fail, and saving files can lose data.",
        ErrorKind::Other => "This is mostly informational. It matters if it keeps happening.",
    }
}

/// Parses an override value as C#'s `Enum.TryParse<Tier>(ignoreCase)`: a name or a number.
fn parse_tier(choice: &str) -> Option<Tier> {
    let choice = choice.trim();
    Tier::from_name(choice).or_else(|| choice.parse::<i64>().ok().and_then(Tier::from_index))
}

/// The tier a rule currently maps to (`None` when ignored), and whether the user chose it.
pub fn resolve_tier(rule: &EventRule, overrides: &CiMap<String>) -> (Option<Tier>, bool) {
    if let Some(choice) = overrides.get(&rule.id) {
        if choice.eq_ignore_ascii_case(IGNORE_VALUE) {
            return (None, true);
        }
        if let Some(chosen) = parse_tier(choice) {
            return (Some(chosen), true);
        }
    }
    (if rule.ignore { None } else { Some(rule.tier) }, false)
}

fn contains(text: &str, needle: &str) -> bool {
    contains_folded(text, &fold_case(needle))
}

fn match_rule(raw: &RawEvent) -> Option<&'static EventRule> {
    let family = family_of(raw.provider).unwrap_or("port");
    match family {
        "chkdsk" | "wininit" => return match_chkdsk_result(raw, family),
        "ntfs" if raw.id == 98 => return match_ntfs_volume_state(raw),
        _ => {}
    }
    find(&format!("{family}:{}", raw.id)).or_else(|| build_fallback(raw, family))
}

/// Event 98 carries the volume's repair state as free text: healthy, or one of three repair needs.
fn match_ntfs_volume_state(raw: &RawEvent) -> Option<&'static EventRule> {
    let text = raw.message;
    if contains(text, "is healthy") {
        return None;
    }
    if contains(text, "Full Chkdsk") {
        return Some(rule("ntfs:98-full"));
    }
    if contains(text, "Spot Fix") || contains(text, "taken offline") {
        return Some(rule("ntfs:98-spotfix"));
    }
    if contains(text, "Online Scan") {
        return Some(rule("ntfs:98-scan"));
    }
    // Unrecognised wording (for example a localized Windows): trust the record's own level.
    (1..=3).contains(&raw.level).then(|| rule("ntfs:98-scan"))
}

/// The number before the first "KB in bad sectors" (any case), as `(\d+) KB in bad sectors`.
fn bad_sector_kilobytes(text: &str) -> Option<i64> {
    let folded = fold_case(text);
    let needle = " KB IN BAD SECTORS";
    let mut from = 0;
    while let Some(found) = folded[from..].find(needle) {
        let at = from + found;
        let digits = trailing_digits(&folded[..at]);
        if !digits.is_empty() {
            return digits.parse().ok();
        }
        from = at + needle.len();
    }
    None
}

/// CHKDSK logs its whole console output as one informational record; only the outcome matters.
fn match_chkdsk_result(raw: &RawEvent, family: &str) -> Option<&'static EventRule> {
    if family == "wininit" && raw.id != 1001 {
        return None;
    }
    let text = raw.message;
    if bad_sector_kilobytes(text).is_some_and(|kilobytes| kilobytes > 0) {
        return Some(rule("chkdsk:bad-sectors"));
    }
    if contains(text, "found no problems") {
        return None;
    }
    if contains(text, "made corrections to the file system") || contains(text, "made repairs to the file system") {
        return Some(rule("chkdsk:fixed"));
    }
    let problems = ["found problems", "found errors", "errors found", "queued for offline repair", "cannot continue in read-only mode", "unrecoverable error"];
    problems.iter().any(|phrase| contains(text, phrase)).then(|| rule("chkdsk:problems"))
}

/// Unlisted events from watched providers still surface, tiered by the record's own level. Each
/// distinct one is built once and kept for the life of the process.
fn build_fallback(raw: &RawEvent, family: &str) -> Option<&'static EventRule> {
    let by_level = match raw.level {
        1 => Tier::Critical,
        2 => Tier::High,
        3 => Tier::Medium,
        _ => return None,
    };
    let (name, cap, kind) = match family {
        "disk" => ("Disk", Tier::Critical, ErrorKind::Physical),
        "ntfs" => ("NTFS", Tier::Critical, ErrorKind::Logical),
        "refs" => ("ReFS", Tier::Critical, ErrorKind::Logical),
        "fat" => ("FAT/exFAT", Tier::High, ErrorKind::Logical),
        "volsnap" => ("Shadow copy", Tier::Low, ErrorKind::Other),
        "volmgr" => ("Volume manager", Tier::Low, ErrorKind::Other),
        "partmgr" => ("Partition manager", Tier::Low, ErrorKind::Other),
        "diskdiag" => ("Disk diagnostic", Tier::Critical, ErrorKind::Health),
        _ => ("Storage controller", Tier::High, ErrorKind::Physical),
    };
    let tier = by_level.min(cap);
    static FALLBACKS: OnceLock<Mutex<HashMap<(String, i32, Tier), &'static EventRule>>> = OnceLock::new();
    let mut cache = FALLBACKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let key = (raw.provider.to_string(), raw.id, tier);
    if let Some(rule) = cache.get(&key) {
        return Some(rule);
    }
    let rule: &'static EventRule = Box::leak(Box::new(EventRule {
        id: format!("{family}:{}", raw.id),
        source: format!("{} · Event {}", raw.provider, raw.id),
        tier,
        kind,
        title: format!("{name} event {}", raw.id),
        explanation: "Windows logged this event for a storage component. Disk Monitor has no specific guidance for it, so its tier follows the severity Windows gave it.".into(),
        advice: "Read the message below. If it keeps recurring, check the health of the drive involved.".into(),
        suggest_scan: false,
        ignore: false,
        why: None,
    }));
    cache.insert(key, rule);
    Some(rule)
}

#[allow(clippy::too_many_arguments)]
fn add(
    rules: &mut Vec<EventRule>,
    id: impl Into<String>,
    source: impl Into<String>,
    tier: Tier,
    kind: ErrorKind,
    title: &str,
    explanation: &str,
    advice: &str,
    scan: bool,
    ignore: bool,
    why: Option<&str>,
) {
    let id = id.into();
    let rule = EventRule {
        source: source.into(),
        tier,
        kind,
        title: title.into(),
        explanation: explanation.into(),
        advice: advice.into(),
        suggest_scan: scan,
        ignore,
        why: why.map(String::from),
        id: id.clone(),
    };
    // A repeated id replaces the earlier rule in place, as the C# dictionary assignment did.
    match rules.iter().position(|r| r.id.eq_ignore_ascii_case(&id)) {
        Some(index) => rules[index] = rule,
        None => rules.push(rule),
    }
}

fn build_rules() -> Vec<EventRule> {
    let mut rules = Vec::with_capacity(80);
    add(&mut rules, "disk:7", "disk · Event 7", Tier::Critical, ErrorKind::Physical, "Bad block on disk", "Windows could not read or write a sector on this disk. Bad blocks usually mean the media is wearing out or damaged.", BACKUP, false, false, None);
    add(&mut rules, "disk:11", "disk · Event 11", Tier::High, ErrorKind::Physical, "Disk controller error", "The storage controller reported an error while talking to this disk. Typical causes are a loose or damaged cable, unstable power, or a failing drive or port.", CABLING, false, false, None);
    add(&mut rules, "disk:15", "disk · Event 15", Tier::Medium, ErrorKind::Physical, "Disk not ready", "The disk was not ready when Windows tried to use it. This is common for external drives waking from sleep and more worrying for internal ones.", "If this repeats on an internal drive, check its cables and power, then its health.", false, false, None);
    add(&mut rules, "disk:51", "disk · Event 51", Tier::High, ErrorKind::Physical, "I/O error during paging operation", "Windows hit an error reading or writing this disk during paging or cached file I/O. It usually points to a failing drive, a bad cable, or a device that was unplugged while in use.", "Back up the drive and check its cabling and health. For removable drives, always use Safely Remove before unplugging.", false, false, None);
    add(&mut rules, "disk:52", "disk · Event 52", Tier::Critical, ErrorKind::Health, "Drive failure predicted", "The drive's own health report (S.M.A.R.T.) predicts that it will fail.", "Back up your data immediately and replace the drive.", false, false, None);
    add(&mut rules, "disk:153", "disk · Event 153", Tier::Medium, ErrorKind::Physical, "I/O request retried", "A read or write to this disk timed out and was retried. An occasional retry is harmless; frequent retries point to cabling, power, or drive problems.", "Check cables and power. If retries continue, review the drive's health and back it up.", false, false, None);
    add(&mut rules, "disk:154", "disk · Event 154", Tier::Critical, ErrorKind::Physical, "I/O failed with a hardware error", "A read or write failed because the disk itself reported a hardware error.", BACKUP, false, false, None);
    add(&mut rules, "disk:157", "disk · Event 157", Tier::Medium, ErrorKind::Physical, "Disk removed unexpectedly", "The disk disappeared without being safely removed. For an internal disk this suggests a loose connection, a power problem, or drive failure.", "Check the connection and power. Scan the disk's volumes afterwards, since an unexpected removal can damage the file system.", false, false, None);
    add(&mut rules, "disk:158", "disk · Event 158", Tier::Low, ErrorKind::Other, "Duplicate disk identifiers", "Two disks report the same identifiers, which usually happens with cloned disks or some multi-path setups.", "If the disks are clones, give one a new signature. Otherwise no action is needed.", false, false, None);
    add(&mut rules, "disk:9", "disk · Event 9", Tier::Medium, ErrorKind::Physical, "Disk timed out", "The disk did not respond within the time Windows allows.", CABLING, false, false, None);
    add(&mut rules, "disk:5", "disk · Event 5", Tier::High, ErrorKind::Physical, "Parity error on disk", "Data was corrupted in transit between the disk and the controller.", CABLING, false, false, None);
    add(&mut rules, "disk:32", "disk · Event 32", Tier::Low, ErrorKind::Other, "Write cache enabled", "The disk's write cache is on, so a sudden power loss could lose recently written data.", "No action is needed on a system with reliable power. Use a UPS for important data.", false, false, None);
    add(&mut rules, "port:129", "Storage controller · Event 129", Tier::Medium, ErrorKind::Physical, "Storage device was reset", "Windows reset a storage device after it stopped responding. Repeated resets often cause freezes and can come before a drive fails.", "Update storage drivers and firmware, check cables and power, and consider disabling link power management if resets continue.", false, false, None);
    add(&mut rules, "port:9", "Storage controller · Event 9", Tier::Medium, ErrorKind::Physical, "Storage device timed out", "A storage device did not respond within the time Windows allows.", CABLING, false, false, None);
    add(&mut rules, "port:11", "Storage controller · Event 11", Tier::High, ErrorKind::Physical, "Storage controller error", "The storage controller driver detected an error on one of its ports.", CABLING, false, false, None);
    add(&mut rules, "port:5", "Storage controller · Event 5", Tier::High, ErrorKind::Physical, "Parity error on storage bus", "Data was corrupted in transit between a storage device and its controller.", CABLING, false, false, None);
    add(&mut rules, "port:15", "Storage controller · Event 15", Tier::Medium, ErrorKind::Physical, "Storage device not ready", "A storage device was not ready when Windows tried to use it.", "If this repeats on an internal drive, check its cables and power, then its health.", false, false, None);
    add(&mut rules, "ntfs:55", "Ntfs · Event 55", Tier::Critical, ErrorKind::Logical, "File system corruption detected", "The file system (NTFS, which organises the files on this volume) found damage in its own structure.", "Run a scan on the volume. If corruption returns after a repair, check the health of the underlying drive.", true, false, None);
    add(&mut rules, "ntfs:98-full", "Ntfs · Event 98", Tier::High, ErrorKind::Logical, "Volume needs a full CHKDSK", "Windows found file system problems that can only be repaired while the volume is offline.", "Run a repair (chkdsk /f) on the volume. For the system drive it runs at the next restart.", true, false, None);
    add(&mut rules, "ntfs:98-spotfix", "Ntfs · Event 98", Tier::High, ErrorKind::Logical, "Volume needs an offline spot fix", "Windows found file system problems and queued a short offline repair for this volume.", "Restart to let Windows repair the volume, or run a spot fix from the Check Disk page.", true, false, None);
    add(&mut rules, "ntfs:98-scan", "Ntfs · Event 98", Tier::Medium, ErrorKind::Logical, "Volume needs an online scan", "Windows suspects file system problems on this volume and wants to scan it.", "Run a scan on the volume from the Check Disk page.", true, false, None);
    add(&mut rules, "ntfs:130", "Ntfs · Event 130", Tier::Low, ErrorKind::Logical, "File system repaired", "NTFS repaired a problem in the file system structure of this volume on its own.", "No action is needed. Repeated repairs on one volume are a reason to check the drive's health.", false, false, Some(REPAIRS_RECUR));
    add(&mut rules, "ntfs:131", "Ntfs · Event 131", Tier::Critical, ErrorKind::Logical, "File system cannot be corrected", "NTFS found a problem in this volume's file system structure that it could not repair while the volume is in use.", "Back up the volume, then run a repair (chkdsk /f) from the Check Disk page.", true, false, None);
    add(&mut rules, "ntfs:132", "Ntfs · Event 132", Tier::Medium, ErrorKind::Logical, "Many file system repairs", "NTFS made so many repairs in a short time that it stopped logging them individually.", "Run a scan on the affected volumes and check the health of their drive.", true, false, None);
    add(&mut rules, "ntfs:137", "Ntfs · Event 137", Tier::High, ErrorKind::Logical, "Transaction manager failed to start", "The NTFS transaction resource manager on this volume hit an error it could not recover from. This often follows a drive that disconnected or lost power.", "Check the drive's connection, then scan the volume.", true, false, None);
    add(&mut rules, "ntfs:140", "Ntfs · Event 140", Tier::High, ErrorKind::Logical, "Failed to flush the transaction log", "Windows could not write file system log data to this volume, so recent changes may be lost or corrupted. This usually means the drive disconnected or is failing.", "Check the drive's connection and health, then scan the volume.", true, false, None);
    add(&mut rules, "ntfs:57", "Ntfs · Event 57", Tier::High, ErrorKind::Logical, "Failed to flush the transaction log", "Windows could not write file system log data to this volume, so recent changes may be lost or corrupted. This usually means the drive disconnected or is failing.", "Check the drive's connection and health, then scan the volume.", true, false, None);
    add(&mut rules, "ntfs:50", "Ntfs · Event 50", Tier::High, ErrorKind::Logical, "Delayed write failed", "Windows lost data it was still writing to a file because the device stopped accepting writes.", "Check the drive's connection and health. Files that were being saved at that moment may be incomplete.", true, false, None);
    add(&mut rules, "ntfs:7", "Ntfs · Event 7", Tier::High, ErrorKind::Logical, "Torn write detected", "NTFS found a partially written structure on this volume, typically after power loss or a drive that drops writes.", "Scan the volume and check the drive's health and power.", true, false, None);
    add(&mut rules, "ntfs:150", "Ntfs · Event 150", Tier::High, ErrorKind::Physical, "Bad clusters relocated", "A read or write failed and NTFS moved the data elsewhere, marking the original clusters as bad. This may indicate a failing disk.", BACKUP, false, false, None);
    add(&mut rules, "ntfs:162", "Ntfs · Event 162", Tier::Critical, ErrorKind::Physical, "Data read does not match data written", "Data read back from the drive differs from what was written. That is silent corruption, usually caused by the drive, its cable or controller, or faulty memory.", "Back up the drive now. Check its health and cabling, and test the system memory.", false, false, None);
    add(&mut rules, "ntfs:163", "Ntfs · Event 163", Tier::Medium, ErrorKind::Logical, "MFT bitmap inconsistency", "NTFS keeps a map of which entries in its master file table (the index of every file on the volume) are in use. On this volume the map and the table disagree.", "Run a scan on the volume.", true, false, None);
    add(&mut rules, "ntfs:210", "Ntfs · Event 210", Tier::Low, ErrorKind::Logical, "Thin provisioning mapping repaired", "NTFS fixed a mapping problem on a thinly provisioned volume.", "No action is needed.", false, false, Some(REPAIRS_RECUR));
    add(&mut rules, "ntfs:211", "Ntfs · Event 211", Tier::High, ErrorKind::Logical, "Thin provisioning repair failed", "NTFS could not fix a mapping problem on a thinly provisioned volume, possibly because the pool is out of space.", "Free up or add capacity to the storage pool, then scan the volume.", true, false, None);
    add(&mut rules, "refs:130", "ReFS · Event 130", Tier::Low, ErrorKind::Logical, "File system repaired", "ReFS repaired a problem in the file system structure of this volume.", "No action is needed.", false, false, Some(REPAIRS_RECUR));
    add(&mut rules, "refs:131", "ReFS · Event 131", Tier::Critical, ErrorKind::Logical, "File system cannot be corrected", "ReFS found a problem in this volume's structure that it could not repair.", "Back up the volume and check the health of the drives behind it.", false, false, None);
    add(&mut rules, "refs:132", "ReFS · Event 132", Tier::Low, ErrorKind::Logical, "Checksum error corrected", "ReFS detected corrupted data and repaired it from a good copy.", "No action is needed, but repeated corrections suggest a drive is degrading.", false, false, Some(REPAIRS_RECUR));
    add(&mut rules, "refs:133", "ReFS · Event 133", Tier::Critical, ErrorKind::Physical, "Uncorrectable checksum error", "ReFS detected corrupted data and had no good copy to repair it from. The file named in the message is damaged.", "Restore the file from a backup and check the health of the drives behind this volume.", false, false, None);
    add(&mut rules, "refs:134", "ReFS · Event 134", Tier::High, ErrorKind::Physical, "Metadata write failed", "ReFS could not write file system metadata to the drive behind this volume.", BACKUP, false, false, None);
    add(&mut rules, "refs:135", "ReFS · Event 135", Tier::High, ErrorKind::Logical, "ReFS volume failed to mount", "The volume is formatted as ReFS but could not be mounted.", "Check that every drive behind the volume is connected and healthy.", false, false, None);
    add(&mut rules, "refs:137", "ReFS · Event 137", Tier::High, ErrorKind::Logical, "Log replay failed", "ReFS could not replay its log on this volume, so recent changes may be lost.", BACKUP, false, false, None);
    add(&mut rules, "refs:138", "ReFS · Event 138", Tier::High, ErrorKind::Logical, "Log could not be opened", "ReFS could not open its log on this volume.", BACKUP, false, false, None);
    add(&mut rules, "refs:139", "ReFS · Event 139", Tier::Medium, ErrorKind::Logical, "Global metadata corruption repaired", "ReFS repaired corrupted global metadata on this volume. Some space may have been leaked.", "Check the health of the drives behind this volume.", false, false, None);
    add(&mut rules, "refs:140", "ReFS · Event 140", Tier::Critical, ErrorKind::Logical, "Global metadata corruption", "ReFS found corrupted global metadata on this volume and could not repair it.", BACKUP, false, false, None);
    add(&mut rules, "refs:513", "ReFS · Event 513", Tier::High, ErrorKind::Logical, "Corrupt file removed", "ReFS found a corrupt file and removed it from the volume.", "Restore the file named in the message from a backup.", false, false, None);
    add(&mut rules, "refs:514", "ReFS · Event 514", Tier::High, ErrorKind::Logical, "Corrupt file", "ReFS found a corrupt file and may not have been able to remove it.", "Restore the file named in the message from a backup.", false, false, None);
    add(&mut rules, "refs:515", "ReFS · Event 515", Tier::High, ErrorKind::Logical, "Corrupt folder removed", "ReFS found a corrupt folder and removed its contents from the volume.", "Restore the folder named in the message from a backup.", false, false, None);
    add(&mut rules, "refs:516", "ReFS · Event 516", Tier::High, ErrorKind::Logical, "Corrupt folder", "ReFS found a corrupt folder and may not have been able to remove its contents.", "Restore the folder named in the message from a backup.", false, false, None);
    add(&mut rules, "refs:519", "ReFS · Event 519", Tier::Medium, ErrorKind::Logical, "Metadata corruption detected", "ReFS detected corruption in file system metadata.", "Check the health of the drives behind this volume.", false, false, None);
    add(&mut rules, "refs:520", "ReFS · Event 520", Tier::High, ErrorKind::Logical, "Metadata corruption", "ReFS detected corruption in file system metadata that it could not repair.", BACKUP, false, false, None);
    add(&mut rules, "refs:521", "ReFS · Event 521", Tier::Medium, ErrorKind::Logical, "Self-healing disabled", "ReFS detected metadata corruption on this volume and turned off its self-healing features.", "Back up the volume and check the health of the drives behind it.", false, false, None);
    for id in [136, 517, 518, 522, 524] {
        add(&mut rules, format!("refs:{id}"), format!("ReFS · Event {id}"), Tier::Low, ErrorKind::Other, "ReFS configuration notice", "ReFS reported a configuration condition on this volume rather than damage.", "Read the message below to see whether the configuration is intended.", false, false, None);
    }
    add(&mut rules, "volsnap:14", "volsnap · Event 14", Tier::High, ErrorKind::Physical, "Shadow copies aborted by I/O failure", "Windows lost the shadow copies (restore points) of a volume because reads or writes to a drive failed.", "Check the health and connection of the drive that holds the volume and its shadow copy storage.", false, false, None);
    add(&mut rules, "volsnap:61", "volsnap · Event 61", Tier::High, ErrorKind::Physical, "Bad sector during volume revert", "Restoring a volume from a shadow copy hit a bad sector.", "Verify the data on the volume and check the drive's health.", false, false, None);
    add(&mut rules, "volmgr:162", "volmgr · Event 162", Tier::Low, ErrorKind::Other, "Crash dump written", "Windows finished writing a crash dump file. This records a system crash, not a disk fault.", "No disk action is needed.", false, true, None);
    for id in [45, 46, 49, 161] {
        add(&mut rules, format!("volmgr:{id}"), format!("volmgr · Event {id}"), Tier::Low, ErrorKind::Other, "Crash dump configuration problem", "Windows could not set up or write a crash dump file. This affects crash diagnostics, not your data.", "Check that the page file is enabled and that the system drive has free space.", false, false, None);
    }
    for id in [58, 59] {
        add(&mut rules, format!("partmgr:{id}"), format!("partmgr · Event {id}"), Tier::Low, ErrorKind::Other, "Disk signature collision", "Two disks have the same signature, which usually happens with cloned disks. Windows keeps one of them offline.", "Bring the disk online in Disk Management to give it a new signature.", false, false, None);
    }
    add(&mut rules, "diskdiag:1", "Windows Disk Diagnostic · Event 1", Tier::Critical, ErrorKind::Health, "S.M.A.R.T. fault detected by Windows", "Windows Disk Diagnostic detected that this drive reports a S.M.A.R.T. fault. The drive may fail soon.", "Back up your data immediately and replace the drive.", false, false, None);
    add(&mut rules, "chkdsk:problems", "Chkdsk result", Tier::High, ErrorKind::Logical, "CHKDSK found file system problems", "A file system check finished and reported problems on this volume.", "Run a repair on the volume from the Check Disk page. For the system drive it runs at the next restart.", true, false, None);
    add(&mut rules, "chkdsk:bad-sectors", "Chkdsk result", Tier::High, ErrorKind::Physical, "CHKDSK reports bad sectors", "A file system check finished and the volume has clusters marked as bad sectors.", BACKUP, false, false, None);
    add(&mut rules, "chkdsk:fixed", "Chkdsk result", Tier::Low, ErrorKind::Logical, "CHKDSK repaired the file system", "A file system check found problems on this volume and repaired them.", "No action is needed. Repeated repairs on one volume are a reason to check the drive's health.", false, false, Some(REPAIRS_RECUR));
    add(&mut rules, "smart:predict", HEALTH_SOURCE, Tier::Critical, ErrorKind::Health, "Drive failure predicted", "The drive's S.M.A.R.T. self-assessment reports that it is about to fail.", "Back up your data immediately and replace the drive.", false, false, None);
    add(&mut rules, "smart:reallocated", HEALTH_SOURCE, Tier::High, ErrorKind::Health, "Reallocated sectors increased", "The drive replaced damaged sectors with spares. A growing count usually means the drive's surface is wearing out.", BACKUP, false, false, None);
    add(&mut rules, "smart:pending", HEALTH_SOURCE, Tier::High, ErrorKind::Health, "Pending sectors increased", "The drive has sectors it could not read reliably and is waiting to remap. Data in those sectors may already be lost.", BACKUP, false, false, None);
    add(&mut rules, "smart:uncorrectable", HEALTH_SOURCE, Tier::High, ErrorKind::Health, "Uncorrectable sectors increased", "The drive found sectors whose data it could not recover.", BACKUP, false, false, None);
    add(&mut rules, "smart:crc", HEALTH_SOURCE, Tier::Medium, ErrorKind::Physical, "Interface CRC errors increased", "Data was corrupted between the drive and the controller and had to be resent. The usual cause is a poor SATA cable or connector.", "Reseat or replace the drive's data cable.", false, false, None);
    add(&mut rules, "smart:existing", HEALTH_SOURCE, Tier::Medium, ErrorKind::Health, "Drive reports earlier damage", "This drive already had reallocated, pending, or uncorrectable sectors when Disk Monitor first checked it.", "Back up the drive and watch this count. Replace the drive if it grows.", false, false, None);
    add(&mut rules, "nvme:critical", HEALTH_SOURCE, Tier::Critical, ErrorKind::Health, "NVMe drive reports a critical warning", "The drive raised one of its critical warning flags: spare capacity exhausted, reliability degraded, read-only mode, or backup power failure.", "Back up your data immediately and replace the drive.", false, false, None);
    add(&mut rules, "nvme:media", HEALTH_SOURCE, Tier::High, ErrorKind::Health, "NVMe media errors increased", "The drive detected data it could not recover from its flash memory.", BACKUP, false, false, None);
    add(&mut rules, "health:wear", HEALTH_SOURCE, Tier::Medium, ErrorKind::Health, "SSD is nearly worn out", "The drive has used almost all of its rated write endurance.", "Plan to replace the drive and keep its backups current.", false, false, None);
    add(&mut rules, "health:temperature", HEALTH_SOURCE, Tier::Medium, ErrorKind::Health, "Drive is running hot", "The drive's temperature is above the warning threshold. Sustained heat can shorten a drive's life and cause slowdowns or errors.", "Improve airflow around the drive or add a heatsink. The threshold is adjustable in Settings.", false, false, None);
    add(&mut rules, "volume:dirty", HEALTH_SOURCE, Tier::Medium, ErrorKind::Logical, "Volume is marked dirty", "Windows flagged this volume as possibly inconsistent and will check it at the next restart.", "Restart when convenient to let Windows check the volume, or run a scan now.", true, false, None);
    add(&mut rules, "volume:space", HEALTH_SOURCE, Tier::Low, ErrorKind::Capacity, "Volume is low on free space", "Free space on this volume fell below the warning threshold set in Settings.", "Free up space or move data to another drive. The threshold is adjustable in Settings.", false, false, None);
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw<'a>(log: &'a str, provider: &'a str, id: i32, level: i32, message: &'a str) -> RawEvent<'a> {
        RawEvent { log, provider, id, level, message }
    }

    #[test]
    fn catalog_is_complete_and_ordered() {
        assert_eq!(all().first().map(|r| r.id.as_str()), Some("disk:7"));
        assert_eq!(all().last().map(|r| r.id.as_str()), Some("volume:space"));
        assert!(find("NTFS:55").is_some_and(|r| r.suggest_scan));
        assert!(find("volmgr:162").is_some_and(|r| r.ignore));
        assert_eq!(all().len(), 81);
    }

    #[test]
    fn classifies_like_csharp() {
        let none = CiMap::new();
        let c = classify(&raw("System", "disk", 7, 2, "bad block"), &none).unwrap();
        assert_eq!((c.rule.id.as_str(), c.tier, c.overridden), ("disk:7", Tier::Critical, false));
        assert!(classify(&raw("System", "Microsoft-Windows-Ntfs", 98, 4, "Volume C: is healthy."), &none).is_none());
        let full = classify(&raw("System", "Ntfs", 98, 4, "needs Full Chkdsk"), &none).unwrap();
        assert_eq!(full.rule.id, "ntfs:98-full");
        let chk = classify(&raw("Application", "Chkdsk", 26226, 4, "  1024 KB in bad sectors."), &none).unwrap();
        assert_eq!(chk.rule.id, "chkdsk:bad-sectors");
        assert!(classify(&raw("Application", "Chkdsk", 26226, 4, "0 KB in bad sectors. Windows has scanned the file system and found no problems."), &none).is_none());
        assert!(classify(&raw("Application", "Wininit", 1000, 4, "found errors"), &none).is_none());
        let fallback = classify(&raw("System", "stornvme", 400, 2, "x"), &none).unwrap();
        assert_eq!((fallback.rule.id.as_str(), fallback.tier, fallback.rule.title.as_str()), ("port:400", Tier::High, "Storage controller event 400"));
        let capped = classify(&raw("System", "volsnap", 999, 1, "x"), &none).unwrap();
        assert_eq!(capped.tier, Tier::Low);
        assert!(classify(&raw("System", "disk", 999, 4, "x"), &none).is_none());
    }

    #[test]
    fn bad_sectors_are_counted_after_any_character() {
        assert_eq!(bad_sector_kilobytes("  1024 KB in bad sectors."), Some(1024));
        assert_eq!(bad_sector_kilobytes("約1024 KB in bad sectors."), Some(1024));
        assert_eq!(bad_sector_kilobytes("no KB in bad sectors, 8 kb in bad sectors"), Some(8));
    }

    #[test]
    fn overrides_retier_and_ignore() {
        let mut overrides = CiMap::new();
        overrides.insert("DISK:7", "low".to_string());
        overrides.insert("disk:11", "Ignore".to_string());
        overrides.insert("disk:15", "2".to_string());
        let c = classify(&raw("System", "disk", 7, 2, ""), &overrides).unwrap();
        assert_eq!((c.tier, c.overridden), (Tier::Low, true));
        assert!(classify(&raw("System", "disk", 11, 2, ""), &overrides).is_none());
        assert_eq!(classify(&raw("System", "disk", 15, 3, ""), &overrides).unwrap().tier, Tier::High);
    }

    #[test]
    fn provider_set_ignores_case() {
        let set = build_system_provider_set(&["MyRaid".to_string()]);
        assert!(set.contains(&fold_case("STORNVME")) && set.contains(&fold_case("myraid")) && !set.contains(&fold_case("Chkdsk")));
    }
}
