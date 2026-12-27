//! Enumerates physical disks and volumes and reads each drive's self-reported health.

use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::native::{self, DeviceIdentity};
use super::{BusType, DriveSnapshot, HealthStatus, HiddenVolume, MediaKind, PhysicalDisk, SmartAttribute, VolumeInfo};
use crate::time::UtcTime;
use crate::win::{Handle, QuietDriveErrors, bytes, from_wide_nul, to_wide};
use crate::{elevation, strings};

const MAX_DISK_NUMBER: i32 = 64;
const ATTR_REALLOCATED: u8 = 0x05;
const ATTR_POWER_ON_HOURS: u8 = 0x09;
const ATTR_POWER_CYCLES: u8 = 0x0C;
const ATTR_AIRFLOW_TEMPERATURE: u8 = 0xBE;
const ATTR_TEMPERATURE: u8 = 0xC2;
const ATTR_PENDING: u8 = 0xC5;
const ATTR_UNCORRECTABLE: u8 = 0xC6;
const ATTR_CRC_ERRORS: u8 = 0xC7;
/// Attributes whose normalized value counts down from 100 as an SSD wears, most trustworthy first.
const WEAR_ATTRIBUTES: [u8; 4] = [0xE7, 0xB1, 0xCA, 0xA9];
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

pub fn scan(temperature_warning_c: i32, previous: &DriveSnapshot) -> DriveSnapshot {
    let _quiet = QuietDriveErrors::new();
    let volumes = scan_volumes();
    let mut disks = Vec::new();
    for number in 0..MAX_DISK_NUMBER {
        if let Some(mut disk) = scan_disk(number, temperature_warning_c, previous.find_disk(number)) {
            disk.volumes = volumes.iter().filter(|v| v.disk_numbers.contains(&number)).cloned().collect();
            disks.push(disk);
        }
    }
    let hidden_volumes = scan_hidden_volumes(&volumes);
    DriveSnapshot { taken_utc: UtcTime::now(), disks, volumes, hidden_volumes }
}

/// Applies the health rules to a disk's raw readings.
pub fn evaluate(mut disk: PhysicalDisk, temperature_warning_c: i32) -> PhysicalDisk {
    let mut notes = Vec::new();
    let mut status = if disk.health_supported { HealthStatus::Good } else { HealthStatus::Unknown };
    let mut raise = |level: HealthStatus, note: String| {
        if level > status {
            status = level;
        }
        notes.push(note);
    };
    if disk.predict_failure == Some(true) {
        raise(HealthStatus::Bad, strings::NOTE_FAILURE_PREDICTED.into());
    }
    if let Some(warning) = disk.nvme_critical_warning {
        if warning & 0x01 != 0 {
            raise(HealthStatus::Bad, strings::NOTE_SPARE_LOW.into());
        }
        if warning & 0x04 != 0 {
            raise(HealthStatus::Bad, strings::NOTE_RELIABILITY.into());
        }
        if warning & 0x08 != 0 {
            raise(HealthStatus::Bad, strings::NOTE_READ_ONLY.into());
        }
        if warning & 0x10 != 0 {
            raise(HealthStatus::Bad, strings::NOTE_BACKUP_FAILED.into());
        }
        if warning & 0x02 != 0 {
            raise(HealthStatus::Caution, strings::NOTE_TEMPERATURE_FLAG.into());
        }
    }
    if let Some(n) = disk.reallocated.filter(|&n| n > 0) {
        raise(HealthStatus::Caution, strings::note_reallocated(n));
    }
    if let Some(n) = disk.pending.filter(|&n| n > 0) {
        raise(HealthStatus::Caution, strings::note_pending(n));
    }
    if let Some(n) = disk.uncorrectable.filter(|&n| n > 0) {
        raise(HealthStatus::Caution, strings::note_uncorrectable(n));
    }
    if let Some(n) = disk.media_errors.filter(|&n| n > 0) {
        raise(HealthStatus::Caution, strings::note_media_errors(n));
    }
    if let Some(life) = disk.life_remaining_percent.filter(|&l| l <= 10) {
        raise(HealthStatus::Caution, strings::note_life_remaining(life));
    }
    if let Some(temperature) = disk.temperature_c.filter(|&t| t >= temperature_warning_c as f64) {
        raise(HealthStatus::Caution, strings::note_hot(temperature, temperature_warning_c));
    }
    disk.health = status;
    disk.health_notes = notes;
    disk
}

/// Decodes the 30 fixed slots of an ATA S.M.A.R.T. attribute table; empty if the bytes are not one.
pub fn parse_smart_attributes(data: &[u8]) -> Vec<SmartAttribute> {
    const TABLE_OFFSET: usize = 2; // after the revision number
    const SLOT_LENGTH: usize = 12;
    const SLOT_COUNT: usize = 30;
    if data.len() < TABLE_OFFSET + SLOT_LENGTH * SLOT_COUNT {
        return Vec::new();
    }
    let mut attributes = Vec::new();
    let mut seen = [false; 256];
    for slot in 0..SLOT_COUNT {
        let entry = &data[TABLE_OFFSET + slot * SLOT_LENGTH..TABLE_OFFSET + (slot + 1) * SLOT_LENGTH];
        let id = entry[0];
        if id == 0 {
            continue;
        }
        if seen[id as usize] {
            return Vec::new(); // a real table never repeats an attribute
        }
        seen[id as usize] = true;
        let mut raw = 0i64;
        for index in (0..6).rev() {
            raw = (raw << 8) | entry[5 + index] as i64;
        }
        attributes.push(SmartAttribute { id, current: entry[3], worst: entry[4], raw });
    }
    // SCSI and USB bridges answer the same query with unrelated bytes; require a plausible table.
    let plausible = attributes.len() >= 4
        && attributes.iter().any(|a| matches!(a.id, ATTR_POWER_ON_HOURS | ATTR_POWER_CYCLES | ATTR_REALLOCATED | ATTR_TEMPERATURE));
    if plausible { attributes } else { Vec::new() }
}

fn scan_disk(number: i32, temperature_warning_c: i32, previous: Option<&PhysicalDisk>) -> Option<PhysicalDisk> {
    let device = native::open_physical_disk(number);
    if !device.is_valid() {
        return None;
    }
    let identity = native::query_identity(&device).unwrap_or_default();
    let size = native::query_size_bytes(&device);
    if size <= 0 && identity.removable_media {
        return None; // an empty card reader slot
    }
    let synthetic = matches!(identity.bus, BusType::Virtual | BusType::FileBackedVirtual | BusType::Spaces);
    let disk = PhysicalDisk {
        number,
        model: identity.model.clone(),
        serial: identity.serial.clone(),
        firmware: identity.firmware.clone(),
        bus: identity.bus,
        removable_media: identity.removable_media,
        port_device: native::query_port_device(&device),
        size_bytes: size,
        media: resolve_media(&device, &identity, synthetic),
        health_read_utc: UtcTime::now(),
        ..Default::default()
    };
    if synthetic {
        return Some(evaluate(disk, temperature_warning_c));
    }
    // Health queries wake a spun-down drive.
    if !native::is_powered_on(&device) {
        return Some(asleep(disk, previous, temperature_warning_c));
    }
    let disk = if identity.bus == BusType::Nvme { read_nvme_health(&device, disk) } else { read_ata_health(&device, disk) };
    Some(evaluate(disk, temperature_warning_c))
}

/// A sleeping drive keeps its last readings and their time, if it had any since the app started.
fn asleep(disk: PhysicalDisk, previous: Option<&PhysicalDisk>, temperature_warning_c: i32) -> PhysicalDisk {
    match previous.filter(|p| p.key() == disk.key()) {
        Some(previous) => PhysicalDisk { number: disk.number, port_device: disk.port_device, asleep: true, ..previous.clone() },
        None => evaluate(PhysicalDisk { asleep: true, health_read_utc: UtcTime::MIN, ..disk }, temperature_warning_c),
    }
}

fn resolve_media(device: &Handle, identity: &DeviceIdentity, synthetic: bool) -> MediaKind {
    if identity.bus == BusType::Nvme {
        return MediaKind::Ssd;
    }
    if synthetic || identity.removable_media {
        return MediaKind::Unknown;
    }
    match native::query_incurs_seek_penalty(device) {
        Some(true) => MediaKind::Hdd,
        Some(false) => MediaKind::Ssd,
        None => MediaKind::Unknown,
    }
}

fn clamp_to_long(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

fn read_nvme_health(device: &Handle, disk: PhysicalDisk) -> PhysicalDisk {
    let log = native::query_log_page(device, native::PROTOCOL_TYPE_NVME, native::NVME_LOG_PAGE_HEALTH_INFO, 0);
    let Some(log) = log.filter(|log| log[..200].iter().any(|&b| b != 0)) else {
        let temperature = native::query_temperature_celsius(device);
        let predicted = native::query_predict_failure(device).map(|p| p.predicted);
        return PhysicalDisk { temperature_c: temperature, predict_failure: predicted, health_supported: temperature.is_some() || predicted.is_some(), ..disk };
    };
    // NVME_HEALTH_INFO_LOG; the 128-bit counters never exceed 64 bits in practice.
    let kelvin = bytes::u16_at(&log, 1).unwrap_or(0) as i32;
    let percentage_used = log[5] as i32; // may exceed 100 once the rated endurance is passed
    let u64_at = |offset: usize| bytes::u64_at(&log, offset).unwrap_or(0);
    PhysicalDisk {
        health_supported: true,
        nvme_critical_warning: Some(log[0]),
        temperature_c: (kelvin != 0).then(|| (kelvin - 273) as f64),
        available_spare_percent: Some(log[3] as i32),
        spare_threshold_percent: Some(log[4] as i32),
        life_remaining_percent: Some((100 - percentage_used).clamp(0, 100)),
        bytes_read: Some(u64_at(32) as f64 * 512_000.0),
        bytes_written: Some(u64_at(48) as f64 * 512_000.0),
        power_cycles: Some(clamp_to_long(u64_at(112))),
        power_on_hours: Some(clamp_to_long(u64_at(128))),
        unsafe_shutdowns: Some(clamp_to_long(u64_at(144))),
        media_errors: Some(clamp_to_long(u64_at(160))),
        ..disk
    }
}

/// One statistic from an ATA Device Statistics page; `None` unless flagged supported and valid.
pub fn parse_ata_statistic(page: &[u8], offset: usize) -> Option<i32> {
    let value = bytes::u64_at(page, offset)?;
    (value >> 62 == 3).then_some((value & 0xFF) as i32)
}

fn read_ata_health(device: &Handle, disk: PhysicalDisk) -> PhysicalDisk {
    let prediction = native::query_predict_failure(device);
    let attributes = prediction.as_ref().map_or_else(Vec::new, |p| parse_smart_attributes(&p.vendor_data));
    let mut temperature = native::query_temperature_celsius(device);
    let ata = matches!(disk.bus, BusType::Sata | BusType::Ata);
    let counter = |id: u8| attributes.iter().find(|a| a.id == id).map(|a| a.raw & 0xFFFF_FFFF);

    if temperature.is_none()
        && let Some(raw) = counter(ATTR_TEMPERATURE).or_else(|| counter(ATTR_AIRFLOW_TEMPERATURE))
        && (1..120).contains(&(raw & 0xFF))
    {
        temperature = Some((raw & 0xFF) as f64);
    }
    if temperature.is_none()
        && ata
        && let Some(page) = native::query_log_page(device, native::PROTOCOL_TYPE_ATA, native::ATA_LOG_DEVICE_STATISTICS, native::ATA_STATISTICS_PAGE_TEMPERATURE)
        && let Some(statistic) = parse_ata_statistic(&page, 8)
    {
        temperature = Some(statistic as u8 as i8 as f64);
    }

    let mut life = None;
    if disk.media != MediaKind::Hdd {
        let endurance = if ata {
            native::query_log_page(device, native::PROTOCOL_TYPE_ATA, native::ATA_LOG_DEVICE_STATISTICS, native::ATA_STATISTICS_PAGE_SOLID_STATE)
                .and_then(|page| parse_ata_statistic(&page, 8))
        } else {
            None
        };
        life = match endurance {
            Some(used) => Some((100 - used).clamp(0, 100)),
            None => WEAR_ATTRIBUTES
                .iter()
                .find_map(|id| attributes.iter().find(|a| a.id == *id).filter(|a| a.current > 0 && a.current <= 100).map(|a| a.current as i32)),
        };
    }
    let power_on_hours = counter(ATTR_POWER_ON_HOURS);
    PhysicalDisk {
        health_supported: prediction.is_some() || !attributes.is_empty() || temperature.is_some(),
        predict_failure: prediction.as_ref().map(|p| p.predicted),
        temperature_c: temperature,
        life_remaining_percent: life,
        power_on_hours: power_on_hours.filter(|&h| h <= 1_000_000), // some drives pack minutes into the raw value
        power_cycles: counter(ATTR_POWER_CYCLES),
        reallocated: counter(ATTR_REALLOCATED),
        pending: counter(ATTR_PENDING),
        uncorrectable: counter(ATTR_UNCORRECTABLE),
        crc_errors: counter(ATTR_CRC_ERRORS),
        attributes,
        ..disk
    }
}

fn system_root() -> String {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    let directory = if length == 0 { String::new() } else { from_wide_nul(&buffer) };
    directory.get(..2).filter(|root| root.ends_with(':')).unwrap_or("").to_string()
}

fn scan_volumes() -> Vec<VolumeInfo> {
    let mut volumes = Vec::new();
    let system = system_root();
    let mask = unsafe { GetLogicalDrives() };
    for index in 0..26u32 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let letter = format!("{}:", (b'A' + index as u8) as char);
        let root = to_wide(&format!("{letter}\\"));
        let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
        if drive_type != DRIVE_FIXED && drive_type != DRIVE_REMOVABLE {
            continue;
        }
        if drive_type == DRIVE_REMOVABLE && (letter == "A:" || letter == "B:") {
            continue; // probing a floppy drive is slow and noisy
        }
        let mut label = [0u16; 261];
        let mut file_system = [0u16; 261];
        let ready = unsafe {
            GetVolumeInformationW(root.as_ptr(), label.as_mut_ptr(), label.len() as u32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), file_system.as_mut_ptr(), file_system.len() as u32)
        } != 0;
        if !ready {
            continue;
        }
        let (mut total, mut free) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) } == 0 {
            continue; // the volume went away or is locked mid-scan; it will be picked up next time
        }
        let disk_numbers = {
            let handle = native::open_volume(&letter);
            if handle.is_valid() { native::query_volume_disk_numbers(&handle) } else { Vec::new() }
        };
        // The dirty bit is readable by administrators only; unelevated it stays unknown.
        let dirty = if elevation::is_elevated() {
            let readable = native::open_volume_for_read(&letter);
            if readable.is_valid() { native::query_volume_dirty(&readable) } else { None }
        } else {
            None
        };
        let file_system = from_wide_nul(&file_system);
        volumes.push(VolumeInfo {
            label: from_wide_nul(&label),
            foreign_driver: native::is_foreign_ntfs(&letter, &file_system),
            file_system,
            total_bytes: total as i64,
            free_bytes: free as i64,
            removable: drive_type == DRIVE_REMOVABLE,
            is_system: letter.eq_ignore_ascii_case(&system),
            dirty,
            nt_device: native::query_nt_device_name(&letter),
            guid_path: native::query_volume_guid_path(&letter),
            disk_numbers,
            letter,
        });
    }
    volumes
}

/// The volumes that `volumes` does not list, as far as they lie on a disk (a CD drive does not).
fn scan_hidden_volumes(volumes: &[VolumeInfo]) -> Vec<HiddenVolume> {
    let mut hidden = Vec::new();
    for guid_path in native::list_volume_guid_paths() {
        if volumes.iter().any(|v| v.guid_path.eq_ignore_ascii_case(&guid_path)) {
            continue;
        }
        let device = guid_path.trim_end_matches('\\'); // with the backslash it would be the root folder
        let disk_numbers = native::query_volume_disk_numbers(&native::open_device(device));
        if !disk_numbers.is_empty() {
            let nt_device = native::query_nt_device_name(device.trim_start_matches(r"\\?\"));
            hidden.push(HiddenVolume { guid_path, nt_device, disk_numbers });
        }
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_table_parses_and_rejects_noise() {
        let mut data = vec![0u8; 512];
        let ids = [ATTR_REALLOCATED, ATTR_POWER_ON_HOURS, ATTR_POWER_CYCLES, ATTR_TEMPERATURE];
        for (slot, id) in ids.iter().enumerate() {
            let at = 2 + slot * 12;
            data[at] = *id;
            data[at + 3] = 100;
            data[at + 4] = 99;
            data[at + 5] = slot as u8 + 1;
        }
        let parsed = parse_smart_attributes(&data);
        assert_eq!(parsed.len(), 4);
        assert_eq!((parsed[1].id, parsed[1].current, parsed[1].worst, parsed[1].raw), (ATTR_POWER_ON_HOURS, 100, 99, 2));
        data[2 + 4 * 12] = ATTR_REALLOCATED; // repeated id: not a real table
        assert!(parse_smart_attributes(&data).is_empty());
        assert!(parse_smart_attributes(&[0u8; 100]).is_empty());
    }

    #[test]
    fn evaluation_follows_the_health_rules() {
        let disk = PhysicalDisk { health_supported: true, reallocated: Some(3), temperature_c: Some(61.0), ..Default::default() };
        let evaluated = evaluate(disk, 60);
        assert_eq!(evaluated.health, HealthStatus::Caution);
        assert_eq!(evaluated.health_notes, ["3 reallocated sectors", "Running at 61 °C, at or above the 60 °C warning level"]);
        let failing = evaluate(PhysicalDisk { health_supported: true, nvme_critical_warning: Some(0x04), ..Default::default() }, 60);
        assert_eq!(failing.health, HealthStatus::Bad);
        assert_eq!(evaluate(PhysicalDisk::default(), 60).health, HealthStatus::Unknown);
        assert_eq!(parse_ata_statistic(&[0, 0, 0, 0, 0, 0, 0, 0, 42, 0, 0, 0, 0, 0, 0, 0xC0], 8), Some(42));
    }

    #[test]
    fn a_sleeping_drive_keeps_its_readings_and_their_time() {
        let now = UtcTime::from_parts(2026, 12, 26, 20, 0, 0);
        let earlier = now.add_seconds(-3600.0);
        let found = |serial: &str| PhysicalDisk { number: 4, model: "Example".into(), serial: serial.into(), port_device: "new port".into(), health_read_utc: now, ..Default::default() };
        let read = evaluate(PhysicalDisk { number: 2, port_device: "old port".into(), health_supported: true, reallocated: Some(3), health_read_utc: earlier, ..found("S1") }, 60);

        let known = asleep(found("S1"), Some(&read), 60);
        assert!(known.asleep && known.health == HealthStatus::Caution && known.reallocated == Some(3));
        assert_eq!((known.number, known.port_device.as_str(), known.health_read_utc), (4, "new port", earlier));
        for previous in [None, Some(&read)] {
            let unread = asleep(found("S2"), previous, 60);
            assert!(unread.asleep && !unread.health_supported && unread.health == HealthStatus::Unknown);
            assert!(unread.health_read_utc.is_min());
            let still = asleep(found("S2"), Some(&unread), 60);
            assert!(still.health_read_utc.is_min(), "nothing was read since");
        }
    }

    #[test]
    fn scans_this_machine() {
        let snapshot = scan(60, &DriveSnapshot::default());
        assert!(!snapshot.volumes.is_empty());
        assert!(snapshot.disks.iter().all(|d| d.number >= 0 && (d.asleep || !d.health_read_utc.is_min())));
        for hidden in &snapshot.hidden_volumes {
            assert!(hidden.guid_path.starts_with(r"\\?\Volume{") && hidden.nt_device.starts_with(r"\Device\"), "{hidden:?}");
            assert!(!hidden.disk_numbers.is_empty() && snapshot.find_volume_by_guid(&hidden.guid_path).is_none(), "{hidden:?}");
        }
        // What Windows lists is either shown with its letter, or hidden, or on no disk.
        let with_letter: Vec<HiddenVolume> = scan_hidden_volumes(&[]);
        assert!(snapshot.volumes.iter().filter(|v| !v.disk_numbers.is_empty()).all(|v| with_letter.iter().any(|h| h.guid_path == v.guid_path && h.nt_device == v.nt_device)));
    }
}
