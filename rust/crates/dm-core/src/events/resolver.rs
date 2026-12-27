//! Turns the kernel device names in event messages into disk numbers and drive letters.

use crate::drives::{DriveSnapshot, PhysicalDisk};
use crate::strings;

/// The disk and volume an event message refers to, as far as they can be worked out.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ResolvedDevice {
    pub disk_number: Option<i32>,
    pub volume: Option<String>,
    pub text: String,
    pub removable_media: bool,
    pub shadow_copy: bool,
}

pub fn resolve(message: &str, drives: &DriveSnapshot) -> ResolvedDevice {
    let text: Vec<char> = message.chars().collect();
    let mut disk_number = harddisk_number(&text).or_else(|| disk_word_number(&text));

    let guid = volume_guid(&text);
    let device = harddisk_volume(&text);
    let mut letter: Option<String> = None;
    if let Some(guid) = &guid {
        letter = drives.find_volume_by_guid(guid).map(|v| v.letter.clone());
    }
    if letter.is_none()
        && let Some(device) = &device
    {
        letter = drives.find_volume_by_nt_device(device).map(|v| v.letter.clone());
    }
    if letter.is_none() {
        letter = labelled_letter(&text).or_else(|| named_letter(&text)).map(|c| format!("{}:", c.to_ascii_uppercase()));
    }
    if letter.is_none() {
        // A bare "X:" only counts when it is a volume that exists right now.
        letter = bare_letters(&text)
            .into_iter()
            .map(|c| format!("{}:", c.to_ascii_uppercase()))
            .find(|value| drives.find_volume(Some(value)).is_some());
    }

    let volume = drives.find_volume(letter.as_deref());
    if disk_number.is_none()
        && let Some(volume) = volume
        && volume.disk_numbers.len() == 1
    {
        disk_number = Some(volume.disk_numbers[0]);
    }
    // Without a letter the message can still tell the disk: the volume may be one without a letter,
    // and a controller may have a single disk.
    let mut on_port = Vec::new();
    if disk_number.is_none() && letter.is_none() {
        disk_number = hidden_volume_disk(guid.as_deref(), device.as_deref(), drives);
        if disk_number.is_none()
            && let Some(port) = port_device(&text)
        {
            on_port.extend(drives.disks.iter().filter(|d| d.port_device.eq_ignore_ascii_case(&port)).map(|d| d.number));
            if let [only] = on_port[..] {
                disk_number = Some(only);
            }
        }
    }
    let disk = disk_number.and_then(|n| drives.find_disk(n));
    let shadow_copy = crate::win::contains_folded(message, &crate::win::fold_case("HarddiskVolumeShadowCopy"));
    ResolvedDevice {
        disk_number,
        text: if on_port.len() > 1 { strings::device_same_controller(&on_port) } else { describe(disk_number, disk, letter.as_deref()) },
        volume: letter,
        removable_media: disk.is_some_and(|d| d.removable_media),
        shadow_copy,
    }
}

/// The disk of a volume without a letter, when it lies on one disk only.
fn hidden_volume_disk(guid: Option<&str>, device: Option<&str>, drives: &DriveSnapshot) -> Option<i32> {
    let volume = drives.hidden_volumes.iter().find(|v| {
        guid.is_some_and(|guid| v.guid_path.trim_end_matches('\\').eq_ignore_ascii_case(guid)) || device.is_some_and(|device| v.nt_device.eq_ignore_ascii_case(device))
    })?;
    match volume.disk_numbers[..] {
        [only] => Some(only),
        _ => None,
    }
}

/// Short device label shown beside an event, for example "C: · Samsung SSD 980 (Disk 0)".
pub fn describe(disk_number: Option<i32>, disk: Option<&PhysicalDisk>, letter: Option<&str>) -> String {
    match (letter, disk_number) {
        (Some(letter), Some(number)) => match disk {
            None => strings::device_volume_on_disk(letter, number),
            Some(disk) => strings::device_volume_on_named_disk(letter, &disk.display_name(), number),
        },
        (None, Some(number)) => match disk {
            None => strings::device_disk_missing(number),
            Some(disk) => {
                let letters = disk.volume_letters();
                if letters.is_empty() {
                    strings::device_disk(number, &disk.display_name())
                } else {
                    strings::device_disk_with_letters(number, &disk.display_name(), &letters)
                }
            }
        },
        (Some(letter), None) => strings::device_volume(letter),
        (None, None) => String::new(),
    }
}

// --- the C# regular expressions, as small hand-written matchers -------------------------------------

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True when `literal` occurs at `at`, comparing ASCII letters without case when `ignore_case`.
fn literal_at(text: &[char], at: usize, literal: &str, ignore_case: bool) -> bool {
    let mut index = at;
    for expected in literal.chars() {
        let Some(&actual) = text.get(index) else {
            return false;
        };
        let same = if ignore_case { actual.eq_ignore_ascii_case(&expected) } else { actual == expected };
        if !same {
            return false;
        }
        index += 1;
    }
    true
}

/// Digits starting at `at`: the value text and the index after them.
fn digits_at(text: &[char], at: usize) -> Option<(String, usize)> {
    let mut end = at;
    while end < text.len() && text[end].is_ascii_digit() {
        end += 1;
    }
    (end > at).then(|| (text[at..end].iter().collect(), end))
}

/// `\\Device\\Harddisk(\d+)\\DR\d+`, ignoring case.
fn harddisk_number(text: &[char]) -> Option<i32> {
    for at in 0..text.len() {
        if !literal_at(text, at, r"\Device\Harddisk", true) {
            continue;
        }
        let Some((number, end)) = digits_at(text, at + 16) else {
            continue;
        };
        if literal_at(text, end, r"\DR", true) && digits_at(text, end + 3).is_some() {
            return number.parse().ok();
        }
    }
    None
}

/// `\bDisk (\d+)\b`, matching case.
fn disk_word_number(text: &[char]) -> Option<i32> {
    for at in 0..text.len() {
        if (at > 0 && is_word(text[at - 1])) || !literal_at(text, at, "Disk ", false) {
            continue;
        }
        let Some((number, end)) = digits_at(text, at + 5) else {
            continue;
        };
        if text.get(end).is_none_or(|&c| !is_word(c)) {
            return number.parse().ok();
        }
    }
    None
}

/// `\\\\\?\\Volume\{[0-9a-fA-F-]{36}\}`: the GUID path text.
fn volume_guid(text: &[char]) -> Option<String> {
    for at in 0..text.len() {
        if !literal_at(text, at, r"\\?\Volume{", false) {
            continue;
        }
        let start = at + 11;
        let guid_ok = (start..start + 36).all(|i| text.get(i).is_some_and(|c| c.is_ascii_hexdigit() || *c == '-'));
        if guid_ok && text.get(start + 36) == Some(&'}') {
            return Some(text[at..start + 37].iter().collect());
        }
    }
    None
}

/// `\\Device\\HarddiskVolume\d+`, ignoring case: the device name.
fn harddisk_volume(text: &[char]) -> Option<String> {
    for at in 0..text.len() {
        if literal_at(text, at, r"\Device\HarddiskVolume", true)
            && let Some((_, end)) = digits_at(text, at + 22)
        {
            return Some(text[at..end].iter().collect());
        }
    }
    None
}

/// `\\Device\\(?:Raid|Scsi)Port\d+`, ignoring case: the device name.
fn port_device(text: &[char]) -> Option<String> {
    for at in 0..text.len() {
        for name in [r"\Device\RaidPort", r"\Device\ScsiPort"] {
            if literal_at(text, at, name, true)
                && let Some((_, end)) = digits_at(text, at + name.len())
            {
                return Some(text[at..end].iter().collect());
            }
        }
    }
    None
}

/// `\b(?:Volume name|VolumeId):\s*([A-Za-z]):`, ignoring case.
fn labelled_letter(text: &[char]) -> Option<char> {
    for at in 0..text.len() {
        if at > 0 && is_word(text[at - 1]) {
            continue;
        }
        for label in ["Volume name:", "VolumeId:"] {
            if !literal_at(text, at, label, true) {
                continue;
            }
            let mut index = at + label.len();
            while text.get(index).is_some_and(|c| c.is_whitespace()) {
                index += 1;
            }
            if let Some(&c) = text.get(index)
                && c.is_ascii_alphabetic()
                && text.get(index + 1) == Some(&':')
            {
                return Some(c);
            }
        }
    }
    None
}

/// `\b(?:volume|drive|on)\s+([A-Za-z]):(?![A-Za-z0-9])`, ignoring case.
fn named_letter(text: &[char]) -> Option<char> {
    for at in 0..text.len() {
        if at > 0 && is_word(text[at - 1]) {
            continue;
        }
        for word in ["volume", "drive", "on"] {
            if !literal_at(text, at, word, true) {
                continue;
            }
            let mut index = at + word.len();
            let spaces_start = index;
            while text.get(index).is_some_and(|c| c.is_whitespace()) {
                index += 1;
            }
            if index == spaces_start {
                continue;
            }
            if let Some(&c) = text.get(index)
                && c.is_ascii_alphabetic()
                && text.get(index + 1) == Some(&':')
                && text.get(index + 2).is_none_or(|n| !n.is_ascii_alphanumeric())
            {
                return Some(c);
            }
        }
    }
    None
}

/// Every `(?<![A-Za-z0-9])([A-Za-z]):(?![A-Za-z0-9/])`, in order.
fn bare_letters(text: &[char]) -> Vec<char> {
    let mut letters = Vec::new();
    for at in 0..text.len() {
        let c = text[at];
        if c.is_ascii_alphabetic()
            && text.get(at + 1) == Some(&':')
            && (at == 0 || !text[at - 1].is_ascii_alphanumeric())
            && text.get(at + 2).is_none_or(|n| !n.is_ascii_alphanumeric() && *n != '/')
        {
            letters.push(c);
        }
    }
    letters
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drives::{HiddenVolume, VolumeInfo};

    fn drives() -> DriveSnapshot {
        let c = VolumeInfo {
            letter: "C:".into(),
            nt_device: r"\Device\HarddiskVolume3".into(),
            guid_path: r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\".into(),
            disk_numbers: vec![0],
            ..Default::default()
        };
        let disk = PhysicalDisk { number: 0, model: "Samsung SSD 980".into(), volumes: vec![c.clone()], ..Default::default() };
        DriveSnapshot { disks: vec![disk], volumes: vec![c], ..Default::default() }
    }

    #[test]
    fn resolves_device_names() {
        let d = drives();
        let r = resolve(r"The device, \Device\Harddisk0\DR0, has a bad block.", &d);
        assert_eq!((r.disk_number, r.volume.as_deref()), (Some(0), None));
        assert_eq!(r.text, "Disk 0 · Samsung SSD 980 (C:)");
        let v = resolve(r"A corruption was discovered in the file system structure on volume \Device\HarddiskVolume3.", &d);
        assert_eq!((v.disk_number, v.volume.as_deref()), (Some(0), Some("C:")));
        assert_eq!(v.text, "C: · Samsung SSD 980 (Disk 0)");
        let g = resolve(r"Volume \\?\Volume{12345678-1234-1234-1234-123456789abc} needs a scan", &d);
        assert_eq!(g.volume.as_deref(), Some("C:"));
        let named = resolve("The file system structure on volume E: cannot be corrected.", &d);
        assert_eq!((named.volume.as_deref(), named.text.as_str()), (Some("E:"), "Volume E:"));
        let labelled = resolve("Volume name: d: something", &d);
        assert_eq!(labelled.volume.as_deref(), Some("D:"));
        let bare = resolve("Chkdsk was executed on c: and x:", &d);
        assert_eq!(bare.volume.as_deref(), Some("C:"));
        assert!(resolve("http://example and z: nothing", &d).volume.is_none());
        let word = resolve("Disk 3 has been surprise removed.", &d);
        assert_eq!((word.disk_number, word.text.as_str()), (Some(3), "Disk 3 (not connected)"));
        assert!(resolve(r"\Device\HarddiskVolumeShadowCopy12", &d).shadow_copy);
    }

    #[test]
    fn volumes_without_a_letter_name_their_disk() {
        let mut d = drives();
        let hidden = |guid: &str, volume: i32, disks: &[i32]| HiddenVolume {
            guid_path: format!(r"\\?\Volume{{{guid}}}\"),
            nt_device: format!(r"\Device\HarddiskVolume{volume}"),
            disk_numbers: disks.to_vec(),
        };
        d.disks.push(PhysicalDisk { number: 5, model: "WDC WD80EDAZ".into(), ..Default::default() });
        d.hidden_volumes = vec![hidden("aaaaaaaa-1234-1234-1234-123456789abc", 11, &[5]), hidden("bbbbbbbb-1234-1234-1234-123456789abc", 12, &[5, 6])];
        let resolved = |message: &str| {
            let r = resolve(message, &d);
            (r.disk_number, r.volume, r.text)
        };
        let expected = (Some(5), None, "Disk 5 · WDC WD80EDAZ".to_string());
        assert_eq!(resolved(r"Volume \\?\Volume{AAAAAAAA-1234-1234-1234-123456789abc} needs a scan"), expected);
        assert_eq!(resolved(r"The file system structure on volume \device\harddiskvolume11 is corrupt."), expected);
        // A mirrored or spanned volume does not tell which of its disks it was.
        assert_eq!(resolved(r"The file system structure on volume \Device\HarddiskVolume12 is corrupt."), (None, None, String::new()));
        assert_eq!(resolved(r"The file system structure on volume \Device\HarddiskVolume1 is corrupt."), (None, None, String::new()));
        // A letter or a disk in the message says more.
        assert_eq!(resolved(r"The file system structure on volume C: (\Device\HarddiskVolume11) is corrupt.").1.as_deref(), Some("C:"));
        assert_eq!(resolved(r"\Device\Harddisk0\DR0 with \Device\HarddiskVolume11").0, Some(0));
    }

    #[test]
    fn a_controller_names_its_disks() {
        let disk = |number: i32, port: &str| PhysicalDisk { number, model: format!("Model {number}"), port_device: port.into(), ..Default::default() };
        let on = |ports: &[&str]| DriveSnapshot { disks: ports.iter().enumerate().map(|(i, port)| disk(i as i32, port)).collect(), ..Default::default() };
        let reset = |d: &DriveSnapshot| {
            let r = resolve(r"Reset to device, \Device\RaidPort3, was issued.", d);
            (r.disk_number, r.text)
        };
        let (own, other) = (r"\Device\RaidPort3", r"\Device\RaidPort30");
        assert_eq!(reset(&on(&[other, own])), (Some(1), "Disk 1 · Model 1".to_string()));
        assert_eq!(reset(&on(&[own, own, other])), (None, "Disk 0 or 1 (same controller)".to_string()));
        assert_eq!(reset(&on(&[own, own, own])), (None, "Disk 0, 1 or 2 (same controller)".to_string()));
        assert_eq!(reset(&on(&[other, ""])), (None, String::new()));
        let older = resolve(r"The device, \device\scsiport7, did not respond.", &on(&["", r"\Device\ScsiPort7"]));
        assert_eq!(older.disk_number, Some(1));
        // The disk in the message wins over the controller's.
        assert_eq!(resolve(r"Disk 1 on \Device\RaidPort3 was removed", &on(&[own, own])).disk_number, Some(1));
    }
}
