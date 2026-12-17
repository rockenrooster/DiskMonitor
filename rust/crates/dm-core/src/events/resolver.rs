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

    let mut letter: Option<String> = None;
    if let Some(guid) = volume_guid(&text) {
        letter = drives.find_volume_by_guid(&guid).map(|v| v.letter.clone());
    }
    if letter.is_none()
        && let Some(device) = harddisk_volume(&text)
    {
        letter = drives.find_volume_by_nt_device(&device).map(|v| v.letter.clone());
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
    let disk = disk_number.and_then(|n| drives.find_disk(n));
    let shadow_copy = crate::win::contains_folded(message, &crate::win::fold_case("HarddiskVolumeShadowCopy"));
    ResolvedDevice {
        disk_number,
        text: describe(disk_number, disk, letter.as_deref()),
        volume: letter,
        removable_media: disk.is_some_and(|d| d.removable_media),
        shadow_copy,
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
    use crate::drives::VolumeInfo;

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
}
