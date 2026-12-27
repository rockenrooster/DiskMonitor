//! Raw storage queries. Every device is opened with no access rights, which is all these control
//! codes need, so nothing here requires elevation.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW, FindNextVolumeW,
    FindVolumeClose, GetVolumeNameForVolumeMountPointW, OPEN_EXISTING, QueryDosDeviceW, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Power::GetDevicePowerState;

use super::BusType;
use crate::win::{Handle, bytes, from_wide_nul, to_wide};

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_STORAGE_PREDICT_FAILURE: u32 = 0x002D_1100;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const IOCTL_SCSI_GET_ADDRESS: u32 = 0x0004_1018;
const FSCTL_IS_VOLUME_DIRTY: u32 = 0x0009_0078;

const STORAGE_DEVICE_PROPERTY: i32 = 0;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: i32 = 7;
const STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY: i32 = 50;
const STORAGE_DEVICE_TEMPERATURE_PROPERTY: i32 = 52;

pub const PROTOCOL_TYPE_ATA: i32 = 2;
pub const PROTOCOL_TYPE_NVME: i32 = 3;
const PROTOCOL_DATA_TYPE_LOG_PAGE: i32 = 2; // NVMeDataTypeLogPage and AtaDataTypeLogPage share the value
pub const NVME_LOG_PAGE_HEALTH_INFO: i32 = 2;
pub const ATA_LOG_DEVICE_STATISTICS: i32 = 4;
pub const ATA_STATISTICS_PAGE_TEMPERATURE: i32 = 5;
pub const ATA_STATISTICS_PAGE_SOLID_STATE: i32 = 7;

const LOG_PAGE_LENGTH: usize = 512;
const PROPERTY_QUERY_HEADER_LENGTH: usize = 8; // STORAGE_PROPERTY_QUERY up to AdditionalParameters
const PROTOCOL_DATA_LENGTH: usize = 40; // STORAGE_PROTOCOL_SPECIFIC_DATA
const PROTOCOL_DESCRIPTOR_HEADER_LENGTH: usize = 8; // STORAGE_PROTOCOL_DATA_DESCRIPTOR up to the protocol data
const PREDICT_FAILURE_LENGTH: usize = 516; // STORAGE_PREDICT_FAILURE: flag + 512 vendor bytes

const FILE_FS_DRIVER_PATH_INFORMATION: i32 = 9; // FS_INFORMATION_CLASS
const NTFS_DRIVER: &str = r"\FileSystem\Ntfs";

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQueryVolumeInformationFile(file: HANDLE, status: *mut [usize; 2], information: *mut DriverPath, length: u32, class: i32) -> i32;
}

/// FILE_FS_DRIVER_PATH_INFORMATION with room for the name of a driver to ask about.
#[repr(C)]
struct DriverPath {
    in_path: u8,
    name_bytes: u32,
    name: [u16; 64],
}

/// Identity strings and bus type from STORAGE_DEVICE_DESCRIPTOR.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct DeviceIdentity {
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub bus: BusType,
    pub removable_media: bool,
}

pub struct PredictFailureResult {
    pub predicted: bool,
    pub vendor_data: Vec<u8>,
}

fn open(path: &str, access: u32) -> Handle {
    Handle::new(unsafe { CreateFileW(to_wide(path).as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) })
}

/// Opens a physical disk or volume for control queries only. The handle may be invalid.
pub fn open_device(path: &str) -> Handle {
    open(path, 0)
}

pub fn open_physical_disk(number: i32) -> Handle {
    open_device(&format!(r"\\.\PhysicalDrive{number}"))
}

/// Opens a volume by drive letter ("C:").
pub fn open_volume(letter: &str) -> Handle {
    open_device(&format!(r"\\.\{letter}"))
}

/// Opens a volume with read access, which file system controls such as the dirty-bit query
/// require. Windows grants this to administrators only, so the handle is invalid otherwise.
pub fn open_volume_for_read(letter: &str) -> Handle {
    open(&format!(r"\\.\{letter}"), GENERIC_READ)
}

fn ioctl(device: &Handle, code: u32, input: Option<&[u8]>, output: &mut [u8]) -> Option<usize> {
    if !device.is_valid() {
        return None;
    }
    let mut returned = 0u32;
    let (in_ptr, in_len) = input.map_or((null(), 0), |b| (b.as_ptr().cast(), b.len() as u32));
    let ok = unsafe { DeviceIoControl(device.raw(), code, in_ptr, in_len, output.as_mut_ptr().cast(), output.len() as u32, &mut returned, null_mut()) };
    (ok != 0).then_some(returned as usize)
}

/// False only when Windows reports the device as powered down; unknown counts as on.
pub fn is_powered_on(device: &Handle) -> bool {
    let mut on = 0i32;
    let handle: HANDLE = device.raw();
    unsafe { GetDevicePowerState(handle, &mut on) == 0 || on != 0 }
}

/// The kernel name behind a DOS device name such as "C:", "Volume{...}" or "Scsi0:".
pub fn query_nt_device_name(name: &str) -> String {
    let mut buffer = [0u16; 512];
    let length = unsafe { QueryDosDeviceW(to_wide(name).as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 { String::new() } else { from_wide_nul(&buffer) }
}

/// Kernel name of the controller port a disk hangs on, for example \Device\RaidPort3. Empty when
/// the disk has none.
pub fn query_port_device(device: &Handle) -> String {
    let mut address = [0u8; 8]; // SCSI_ADDRESS: length, then the port, path, target and unit numbers
    match ioctl(device, IOCTL_SCSI_GET_ADDRESS, None, &mut address) {
        Some(8..) => query_nt_device_name(&format!("Scsi{}:", address[4])),
        _ => String::new(),
    }
}

/// GUID paths of all volumes, with and without a drive letter, for example \\?\Volume{...}\.
pub fn list_volume_guid_paths() -> Vec<String> {
    let mut paths = Vec::new();
    let mut buffer = [0u16; 64];
    let search = unsafe { FindFirstVolumeW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return paths;
    }
    loop {
        paths.push(from_wide_nul(&buffer));
        if unsafe { FindNextVolumeW(search, buffer.as_mut_ptr(), buffer.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(search) };
    paths
}

pub fn query_volume_guid_path(letter: &str) -> String {
    let mut buffer = [0u16; 64];
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(to_wide(&format!("{letter}\\")).as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if ok == 0 { String::new() } else { from_wide_nul(&buffer) }
}

/// True when a volume says NTFS but another driver runs it, as with the pool of a drive pooling
/// program or a virtual volume: CHKDSK cannot check it. When Windows does not say, it counts as NTFS.
pub fn is_foreign_ntfs(letter: &str, file_system: &str) -> bool {
    file_system.eq_ignore_ascii_case("NTFS") && is_driver_in_path(letter, NTFS_DRIVER) == Some(false)
}

/// Whether requests to a volume pass through a driver, by its object name.
fn is_driver_in_path(letter: &str, driver: &str) -> Option<bool> {
    let root = Handle::new(unsafe {
        CreateFileW(
            to_wide(&format!("{letter}\\")).as_ptr(),
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    });
    if !root.is_valid() {
        return None;
    }
    let mut query = DriverPath { in_path: 0, name_bytes: 0, name: [0; 64] };
    for (slot, unit) in query.name.iter_mut().zip(driver.encode_utf16()) {
        *slot = unit;
        query.name_bytes += 2;
    }
    let mut status = [0usize; 2];
    let result = unsafe { NtQueryVolumeInformationFile(root.raw(), &mut status, &mut query, size_of::<DriverPath>() as u32, FILE_FS_DRIVER_PATH_INFORMATION) };
    (result >= 0).then_some(query.in_path != 0)
}

/// Disk numbers a volume occupies; more than one for spanned or mirrored volumes.
pub fn query_volume_disk_numbers(volume: &Handle) -> Vec<i32> {
    const EXTENT_LENGTH: usize = 24; // DISK_EXTENT
    const HEADER_LENGTH: usize = 8; // NumberOfDiskExtents plus alignment padding
    let mut output = vec![0u8; HEADER_LENGTH + EXTENT_LENGTH * 32];
    let Some(returned) = ioctl(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut output).filter(|&r| r >= HEADER_LENGTH) else {
        return Vec::new();
    };
    let count = (bytes::i32_at(&output, 0).unwrap_or(0).max(0) as usize).min((returned - HEADER_LENGTH) / EXTENT_LENGTH);
    let mut numbers: Vec<i32> = Vec::new();
    for index in 0..count {
        if let Some(number) = bytes::i32_at(&output, HEADER_LENGTH + index * EXTENT_LENGTH)
            && !numbers.contains(&number)
        {
            numbers.push(number);
        }
    }
    numbers
}

/// Whether the volume's dirty bit is set. `None` when the file system does not say.
pub fn query_volume_dirty(volume: &Handle) -> Option<bool> {
    let mut output = [0u8; 4];
    let returned = ioctl(volume, FSCTL_IS_VOLUME_DIRTY, None, &mut output)?;
    (returned >= 4).then(|| u32::from_le_bytes(output) & 1 != 0)
}

fn query_property(device: &Handle, property_id: i32, output_length: usize) -> Option<(Vec<u8>, usize)> {
    let mut input = [0u8; PROPERTY_QUERY_HEADER_LENGTH + 4];
    input[..4].copy_from_slice(&property_id.to_le_bytes());
    let mut output = vec![0u8; output_length];
    let returned = ioctl(device, IOCTL_STORAGE_QUERY_PROPERTY, Some(&input), &mut output)?;
    (returned > 0).then_some((output, returned))
}

/// Identity strings and bus type from STORAGE_DEVICE_DESCRIPTOR.
pub fn query_identity(device: &Handle) -> Option<DeviceIdentity> {
    let (descriptor, returned) = query_property(device, STORAGE_DEVICE_PROPERTY, 1024)?;
    if returned < 36 {
        return None;
    }
    let field = |offset: usize| read_ansi(&descriptor, returned, bytes::i32_at(&descriptor, offset).unwrap_or(0));
    let (vendor, product, revision, serial) = (field(12), field(16), field(20), field(24));
    let bus = BusType::from_raw(bytes::i32_at(&descriptor, 28).unwrap_or(0));
    Some(DeviceIdentity {
        model: compose_model(&vendor, &product, bus),
        serial: serial.trim().trim_end_matches('.').to_string(), // NVMe serials arrive with a trailing period
        firmware: revision.trim().to_string(),
        bus,
        removable_media: descriptor[10] != 0,
    })
}

/// Capacity in bytes, or 0 when the device has no media.
pub fn query_size_bytes(device: &Handle) -> i64 {
    let mut output = [0u8; 64];
    match ioctl(device, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut output) {
        Some(returned) if returned >= 32 => bytes::i64_at(&output, 24).unwrap_or(0),
        _ => 0,
    }
}

/// True for spinning media, false for solid state, `None` when the driver does not answer.
pub fn query_incurs_seek_penalty(device: &Handle) -> Option<bool> {
    let (descriptor, returned) = query_property(device, STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, 12)?;
    (returned > 8).then(|| descriptor[8] != 0)
}

pub fn query_temperature_celsius(device: &Handle) -> Option<f64> {
    let (descriptor, returned) = query_property(device, STORAGE_DEVICE_TEMPERATURE_PROPERTY, 128)?;
    if returned < 28 || bytes::u16_at(&descriptor, 12).unwrap_or(0) == 0 {
        return None;
    }
    let celsius = i16::from_le_bytes([descriptor[26], descriptor[27]]);
    (celsius > -50 && celsius < 150).then_some(celsius as f64)
}

/// The drive's own failure prediction. For ATA drives the vendor bytes are the S.M.A.R.T.
/// attribute table. `None` when the drive or its bridge does not support the query.
pub fn query_predict_failure(device: &Handle) -> Option<PredictFailureResult> {
    let mut output = vec![0u8; PREDICT_FAILURE_LENGTH];
    let returned = ioctl(device, IOCTL_STORAGE_PREDICT_FAILURE, None, &mut output).filter(|&r| r >= 4)?;
    let predicted = u32::from_le_bytes([output[0], output[1], output[2], output[3]]) != 0;
    let vendor_data = if returned >= PREDICT_FAILURE_LENGTH { output[4..516].to_vec() } else { Vec::new() };
    Some(PredictFailureResult { predicted, vendor_data })
}

/// Reads one 512-byte protocol log page (NVMe log page or ATA log sub-page). The request is a
/// STORAGE_PROPERTY_QUERY whose additional parameters are a STORAGE_PROTOCOL_SPECIFIC_DATA; the
/// reply reuses the buffer as a data descriptor.
pub fn query_log_page(device: &Handle, protocol_type: i32, log_page: i32, sub_page: i32) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; PROPERTY_QUERY_HEADER_LENGTH + PROTOCOL_DATA_LENGTH + LOG_PAGE_LENGTH];
    let request = PROPERTY_QUERY_HEADER_LENGTH;
    let mut put = |offset: usize, value: i32| buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    put(0, STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY);
    put(request, protocol_type);
    put(request + 4, PROTOCOL_DATA_TYPE_LOG_PAGE);
    put(request + 8, log_page);
    put(request + 12, sub_page);
    put(request + 16, PROTOCOL_DATA_LENGTH as i32);
    put(request + 20, LOG_PAGE_LENGTH as i32);
    let input = buffer.clone();
    let returned = ioctl(device, IOCTL_STORAGE_QUERY_PROPERTY, Some(&input), &mut buffer)?;
    let data_offset = PROTOCOL_DESCRIPTOR_HEADER_LENGTH as i64 + bytes::i32_at(&buffer, PROTOCOL_DESCRIPTOR_HEADER_LENGTH + 16).unwrap_or(-1) as i64;
    let end = data_offset + LOG_PAGE_LENGTH as i64;
    (data_offset >= PROTOCOL_DESCRIPTOR_HEADER_LENGTH as i64 && end <= returned.min(buffer.len()) as i64)
        .then(|| buffer[data_offset as usize..end as usize].to_vec())
}

fn read_ansi(buffer: &[u8], valid: usize, offset: i32) -> String {
    if offset <= 0 || offset as usize >= valid {
        return String::new();
    }
    let start = offset as usize;
    let end = buffer[start..valid].iter().position(|&b| b == 0).map_or(valid, |p| start + p);
    // Padding is kept: for ATA drives it decides whether the vendor and product fields join with a space.
    buffer[start..end].iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect()
}

pub fn compose_model(vendor: &str, product: &str, bus: BusType) -> String {
    let vendor_name = vendor.trim();
    let product_name = product.trim().trim_end_matches('_');
    // SATA and NVMe drives report a placeholder vendor ("ATA", "NVMe") or none.
    if vendor_name.is_empty()
        || vendor_name.eq_ignore_ascii_case("ATA")
        || vendor_name.eq_ignore_ascii_case("NVMe")
        || product_name.to_ascii_lowercase().starts_with(&vendor_name.to_ascii_lowercase())
    {
        return collapse_spaces(product_name);
    }
    if product_name.is_empty() {
        return collapse_spaces(vendor_name);
    }
    // Some ATA paths split one model string across the two fields ("WDC WD80" + "EDAZ-11TA3A0"),
    // so the pieces are rejoined exactly as they were. Other buses carry two separate names.
    let joined = if matches!(bus, BusType::Sata | BusType::Ata) { format!("{}{product_name}", vendor.trim_start()) } else { format!("{vendor_name} {product_name}") };
    collapse_spaces(&joined)
}

fn collapse_spaces(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.trim().chars() {
        if c != ' ' || (!result.is_empty() && !result.ends_with(' ')) {
            result.push(c);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_volume_is_run_by_the_ntfs_driver() {
        let windows = crate::chkdsk::runner::system_directory();
        let letter = &windows[..2];
        assert_eq!(is_driver_in_path(letter, NTFS_DRIVER), Some(true));
        assert_eq!(is_driver_in_path(letter, r"\FileSystem\Npfs"), Some(false), "the named pipes' driver is loaded but runs no volume");
        assert_eq!(is_driver_in_path("?:", NTFS_DRIVER), None);
        assert!(!is_foreign_ntfs(letter, "NTFS"));
        assert!(!is_foreign_ntfs("?:", "NTFS"), "a failed query counts as ordinary NTFS");
        assert!(!is_foreign_ntfs(letter, "ReFS"), "only NTFS volumes are asked");
    }

    #[test]
    fn models_compose_like_csharp() {
        assert_eq!(compose_model("WDC WD80", "EDAZ-11TA3A0", BusType::Sata), "WDC WD80EDAZ-11TA3A0");
        assert_eq!(compose_model("ATA     ", "Samsung SSD 870 EVO 1TB", BusType::Sata), "Samsung SSD 870 EVO 1TB");
        assert_eq!(compose_model("NVMe", "Sabrent Rocket 4.0 1TB__", BusType::Nvme), "Sabrent Rocket 4.0 1TB");
        assert_eq!(compose_model("Generic", "STORAGE DEVICE", BusType::Usb), "Generic STORAGE DEVICE");
        assert_eq!(compose_model("Samsung", "Samsung  Flash", BusType::Usb), "Samsung Flash");
        assert_eq!(compose_model("", "", BusType::Usb), "");
    }
}
