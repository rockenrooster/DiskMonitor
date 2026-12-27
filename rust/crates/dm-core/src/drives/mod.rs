//! Physical disks and volumes: what they are, how healthy they are, and their history.

pub mod monitor;
pub mod native;
pub mod scanner;

use crate::strings;
use crate::time::UtcTime;

/// Values of STORAGE_BUS_TYPE.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BusType {
    #[default]
    Unknown = 0,
    Scsi = 1,
    Atapi = 2,
    Ata = 3,
    Ieee1394 = 4,
    Ssa = 5,
    Fibre = 6,
    Usb = 7,
    Raid = 8,
    Iscsi = 9,
    Sas = 10,
    Sata = 11,
    Sd = 12,
    Mmc = 13,
    Virtual = 14,
    FileBackedVirtual = 15,
    Spaces = 16,
    Nvme = 17,
    Scm = 18,
    Ufs = 19,
}

impl BusType {
    pub fn from_raw(value: i32) -> BusType {
        use BusType::*;
        [Unknown, Scsi, Atapi, Ata, Ieee1394, Ssa, Fibre, Usb, Raid, Iscsi, Sas, Sata, Sd, Mmc, Virtual, FileBackedVirtual, Spaces, Nvme, Scm, Ufs]
            .get(usize::try_from(value).unwrap_or(0))
            .copied()
            .unwrap_or(Unknown)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MediaKind {
    #[default]
    Unknown,
    Hdd,
    Ssd,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum HealthStatus {
    /// The drive does not report health data through this connection.
    #[default]
    Unknown,
    Good,
    /// The drive works but shows signs of wear or damage.
    Caution,
    /// The drive reports that it is failing.
    Bad,
}

/// One row of an ATA S.M.A.R.T. attribute table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SmartAttribute {
    pub id: u8,
    pub current: u8,
    pub worst: u8,
    pub raw: i64,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct VolumeInfo {
    /// Drive letter with colon, for example "C:".
    pub letter: String,
    pub label: String,
    pub file_system: String,
    pub total_bytes: i64,
    pub free_bytes: i64,
    pub removable: bool,
    pub is_system: bool,
    /// Whether Windows has flagged the volume for a check at restart; `None` when it cannot be read.
    pub dirty: Option<bool>,
    /// Kernel device name, for example \Device\HarddiskVolume3.
    pub nt_device: String,
    /// Volume GUID path, for example \\?\Volume{...}\.
    pub guid_path: String,
    pub disk_numbers: Vec<i32>,
    /// Says NTFS, but another driver runs it: a drive pool or a virtual volume.
    pub foreign_driver: bool,
}

impl VolumeInfo {
    pub fn used_fraction(&self) -> f64 {
        if self.total_bytes <= 0 { 0.0 } else { (1.0 - self.free_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) }
    }

    pub fn free_percent(&self) -> f64 {
        if self.total_bytes <= 0 { 100.0 } else { 100.0 * self.free_bytes as f64 / self.total_bytes as f64 }
    }

    /// Only NTFS supports the online, read-only scan (chkdsk /scan).
    pub fn supports_online_scan(&self) -> bool {
        self.file_system.eq_ignore_ascii_case("NTFS") && !self.foreign_driver
    }

    /// ReFS repairs itself online and rejects CHKDSK, and a drive pool only looks like NTFS.
    pub fn supports_chkdsk(&self) -> bool {
        !self.file_system.eq_ignore_ascii_case("ReFS") && !self.file_system.is_empty() && !self.foreign_driver
    }

    pub fn display_name(&self) -> String {
        strings::volume_name(&self.letter, &self.label)
    }
}

/// A volume without a drive letter: a recovery or EFI partition, a member of a drive pool. Only event
/// messages mention these, by their device names.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct HiddenVolume {
    pub guid_path: String,
    pub nt_device: String,
    pub disk_numbers: Vec<i32>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct PhysicalDisk {
    pub number: i32,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub bus: BusType,
    /// True for card readers and flash drives, whose media can be pulled out of the device.
    pub removable_media: bool,
    /// Kernel name of the controller port it hangs on, for example \Device\RaidPort3; empty when unknown.
    pub port_device: String,
    pub size_bytes: i64,
    pub media: MediaKind,
    /// The drive was spun down, so health was not refreshed (reading it would wake the drive).
    pub asleep: bool,
    /// When the readings below were taken; MIN while the drive has been asleep since the start.
    pub health_read_utc: UtcTime,
    /// The drive answered at least one health query.
    pub health_supported: bool,
    pub predict_failure: Option<bool>,
    pub temperature_c: Option<f64>,
    pub life_remaining_percent: Option<i32>,
    pub power_on_hours: Option<i64>,
    pub power_cycles: Option<i64>,
    pub reallocated: Option<i64>,
    pub pending: Option<i64>,
    pub uncorrectable: Option<i64>,
    pub crc_errors: Option<i64>,
    pub media_errors: Option<i64>,
    pub unsafe_shutdowns: Option<i64>,
    pub bytes_written: Option<f64>,
    pub bytes_read: Option<f64>,
    pub nvme_critical_warning: Option<u8>,
    pub available_spare_percent: Option<i32>,
    pub spare_threshold_percent: Option<i32>,
    pub attributes: Vec<SmartAttribute>,
    pub health: HealthStatus,
    pub health_notes: Vec<String>,
    pub volumes: Vec<VolumeInfo>,
}

impl PhysicalDisk {
    /// Identity that survives re-numbering, used to track a drive's counters over time.
    pub fn key(&self) -> String {
        if self.serial.trim().is_empty() { format!("{}|{}", self.model, self.size_bytes) } else { format!("{}|{}", self.model, self.serial) }
    }

    pub fn display_name(&self) -> String {
        if self.model.trim().is_empty() { strings::disk_name(self.number) } else { self.model.clone() }
    }

    pub fn bus_label(&self) -> &'static str {
        strings::bus_name(self.bus)
    }

    pub fn media_label(&self) -> &'static str {
        strings::media_name(self.media, self.removable_media)
    }

    pub fn volume_letters(&self) -> String {
        self.volumes.iter().map(|v| v.letter.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// Everything known about the machine's drives at one moment.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct DriveSnapshot {
    pub taken_utc: UtcTime,
    pub disks: Vec<PhysicalDisk>,
    pub volumes: Vec<VolumeInfo>,
    pub hidden_volumes: Vec<HiddenVolume>,
}

impl DriveSnapshot {
    pub fn find_disk(&self, number: i32) -> Option<&PhysicalDisk> {
        self.disks.iter().find(|d| d.number == number)
    }

    pub fn find_volume(&self, letter: Option<&str>) -> Option<&VolumeInfo> {
        let letter = letter.filter(|l| !l.is_empty())?;
        self.volumes.iter().find(|v| v.letter.eq_ignore_ascii_case(letter))
    }

    pub fn find_volume_by_nt_device(&self, device: &str) -> Option<&VolumeInfo> {
        self.volumes.iter().find(|v| v.nt_device.eq_ignore_ascii_case(device))
    }

    pub fn find_volume_by_guid(&self, guid_path: &str) -> Option<&VolumeInfo> {
        let wanted = guid_path.trim_end_matches('\\');
        self.volumes.iter().find(|v| v.guid_path.trim_end_matches('\\').eq_ignore_ascii_case(wanted))
    }

    pub fn worst_health(&self) -> HealthStatus {
        self.disks.iter().map(|d| d.health).max().unwrap_or(HealthStatus::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_volumes_chkdsk_can_check_are_offered() {
        let volume = |file_system: &str, foreign_driver: bool| VolumeInfo { file_system: file_system.into(), foreign_driver, ..Default::default() };
        let supports = |v: VolumeInfo| (v.supports_chkdsk(), v.supports_online_scan());
        assert_eq!(supports(volume("NTFS", false)), (true, true));
        assert_eq!(supports(volume("exFAT", false)), (true, false));
        assert_eq!(supports(volume("ReFS", false)), (false, false));
        assert_eq!(supports(volume("NTFS", true)), (false, false), "a drive pool");
    }
}
