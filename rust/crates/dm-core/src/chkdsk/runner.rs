//! Runs chkdsk.exe and reports its output line by line. Requires administrator rights.

use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_TERMINATE, TerminateProcess};

use super::{Cancel, ChkdskMode, progress};
use crate::strings;
use crate::win::registry::{Hive, RegKey, View};
use crate::win::{Handle, from_wide_nul, to_wide};

/// A request that could not run, with a message fit to show the user.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RunError {
    Cancelled,
    Failed { message: String, declined: bool },
}

impl RunError {
    pub fn failed(message: impl Into<String>) -> Self {
        RunError::Failed { message: message.into(), declined: false }
    }
}

/// Normalizes "c", "C:", or "C:\" to "C:"; `None` if the text is not a drive letter.
pub fn normalize_volume(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    let trimmed = text.trim_end_matches('\\').trim_end_matches(':');
    let mut chars = trimmed.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(format!("{}:", c.to_ascii_uppercase())),
        _ => None,
    }
}

/// The chkdsk arguments for a request, validated against the volume's file system.
pub fn build_arguments(volume: &str, mode: ChkdskMode, more_resources: bool, file_system: &str) -> Result<String, RunError> {
    let ntfs = file_system.eq_ignore_ascii_case("NTFS");
    if file_system.eq_ignore_ascii_case("ReFS") {
        return Err(RunError::failed(strings::ERROR_REFS));
    }
    Ok(match mode {
        ChkdskMode::Scan if ntfs => {
            if more_resources {
                format!("{volume} /scan /perf")
            } else {
                format!("{volume} /scan")
            }
        }
        ChkdskMode::Scan => volume.to_string(), // without switches chkdsk checks FAT and exFAT read-only
        ChkdskMode::SpotFix if ntfs => format!("{volume} /spotfix"),
        ChkdskMode::SpotFix => return Err(RunError::failed(strings::ERROR_SPOT_FIX_NTFS)),
        ChkdskMode::Fix => format!("{volume} /f"),
        ChkdskMode::FixAndRecover => format!("{volume} /r"),
    })
}

pub fn system_directory() -> String {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 { r"C:\Windows\System32".into() } else { from_wide_nul(&buffer) }
}

/// The file system of a fixed or removable volume that is ready; `None` otherwise.
fn ready_file_system(letter: &str) -> Option<String> {
    let root = to_wide(&format!("{letter}\\"));
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    if kind != 2 && kind != 3 {
        return None;
    }
    let mut file_system = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), file_system.as_mut_ptr(), file_system.len() as u32)
    } != 0;
    ok.then(|| from_wide_nul(&file_system))
}

/// Runs chkdsk to completion and returns its exit code. Permanent output lines go to `on_line`;
/// the self-overwriting progress line goes to `on_progress` (ChkdskProgress turns it into a
/// percentage).
pub fn run(
    volume: &str,
    mode: ChkdskMode,
    more_resources: bool,
    on_started: &dyn Fn(&str),
    on_line: &(dyn Fn(&str) + Sync),
    on_progress: &dyn Fn(&str),
    cancel: &Cancel,
) -> Result<i32, RunError> {
    let letter = normalize_volume(Some(volume)).ok_or_else(|| RunError::failed(strings::ERROR_NOT_DRIVE_LETTER))?;
    let file_system = ready_file_system(&letter).ok_or_else(|| RunError::failed(strings::error_volume_unavailable(&letter)))?;
    let arguments = build_arguments(&letter, mode, more_resources, &file_system)?;
    let mut child = Command::new(format!(r"{}\chkdsk.exe", system_directory()))
        .raw_arg(&arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| RunError::failed(strings::ERROR_CHKDSK_NO_START))?;

    let terminate = Handle::new(unsafe { OpenProcess(PROCESS_TERMINATE, 0, child.id()) });
    let terminate_raw = terminate.raw() as usize;
    cancel.register(move || unsafe {
        TerminateProcess(terminate_raw as _, 1);
    });

    on_started(&format!("chkdsk {arguments}"));

    // A repair on a volume in use asks one or two yes/no questions. Policy: never force a
    // dismount, always accept "check at the next restart". A volume that cannot be dismounted
    // (system or page file) is only asked the second question.
    if let Some(mut stdin) = child.stdin.take()
        && !matches!(mode, ChkdskMode::Scan)
    {
        let answers: &[u8] = if cannot_dismount(&letter) { b"Y\r\n" } else { b"N\r\nY\r\n" };
        let _ = stdin.write_all(answers); // chkdsk may exit before reading its input
    }

    let stderr = child.stderr.take();
    let stdout = child.stdout.take();
    std::thread::scope(|scope| {
        if let Some(mut stderr) = stderr {
            scope.spawn(move || {
                let mut text = Vec::new();
                let _ = stderr.read_to_end(&mut text);
                for line in decode_oem(&text).lines() {
                    if !line.trim().is_empty() {
                        on_line(line.trim_end());
                    }
                }
            });
        }
        if let Some(stdout) = stdout {
            pump_output(stdout, on_line, on_progress);
        }
    });
    let status = child.wait().map_err(|_| RunError::failed(strings::ERROR_CHKDSK_NO_START))?;
    drop(terminate);
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    Ok(status.code().unwrap_or(-1))
}

/// chkdsk writes in the console's OEM code page when its output is redirected.
pub fn decode_oem(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let length = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0) };
    if length <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; length as usize];
    unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), length) };
    String::from_utf16_lossy(&wide)
}

/// Splits chkdsk's console stream. It rewrites its progress line by returning to the start of the
/// line with a bare carriage return, and clears it with a run of spaces. A line that ends in a line
/// feed stays on screen, including one written as text, carriage return, then carriage return and
/// line feed (how an online scan prints "3647232 file records processed."). Bytes are decoded at
/// the control characters, which no OEM code page uses inside a character.
pub fn pump_output(mut reader: impl Read, on_line: &dyn Fn(&str), on_progress: &dyn Fn(&str)) {
    let mut buffer = [0u8; 2048];
    let mut segment: Vec<u8> = Vec::new();
    let mut current = String::new();
    let mut pending_return = false;
    let flush = |segment: &mut Vec<u8>, current: &mut String| {
        if !segment.is_empty() {
            current.push_str(&decode_oem(segment));
            segment.clear();
        }
    };
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for &byte in &buffer[..read] {
            if byte == b'\r' {
                flush(&mut segment, &mut current);
                // A second return before anything else changes nothing on screen: wait for what follows.
                pending_return = true;
                continue;
            }
            if pending_return {
                pending_return = false;
                if byte == b'\n' {
                    emit_line(&mut current, on_line, on_progress);
                    continue;
                }
                emit_progress(&mut current, on_progress);
            }
            if byte == b'\n' {
                flush(&mut segment, &mut current);
                emit_line(&mut current, on_line, on_progress);
            } else {
                segment.push(byte);
            }
        }
    }
    flush(&mut segment, &mut current);
    if !current.is_empty() {
        emit_line(&mut current, on_line, on_progress);
    }
}

fn emit_line(current: &mut String, on_line: &dyn Fn(&str), on_progress: &dyn Fn(&str)) {
    let text = current.trim_end().to_string();
    current.clear();
    if is_progress(&text) {
        on_progress(text.trim());
    } else {
        on_line(&text);
    }
}

fn emit_progress(current: &mut String, on_progress: &dyn Fn(&str)) {
    let text = current.trim().to_string();
    current.clear();
    if !text.is_empty() {
        on_progress(&text);
    }
}

fn is_progress(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.get(..9).is_some_and(|start| start.eq_ignore_ascii_case("Progress:")) || progress::is_percent_complete(trimmed)
}

fn cannot_dismount(letter: &str) -> bool {
    let system = system_directory();
    if system.get(..2).is_some_and(|root| root.eq_ignore_ascii_case(letter)) {
        return true;
    }
    let Some((_, data)) = RegKey::open(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management", View::Default, false)
        .and_then(|key| key.get_raw("ExistingPageFiles"))
    else {
        return false;
    };
    let units: Vec<u16> = data.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    let needle = crate::win::fold_case(&format!("{letter}\\"));
    units.split(|&unit| unit == 0).any(|file| crate::win::fold_case(&String::from_utf16_lossy(file)).contains(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn normalizes_and_builds_arguments() {
        assert_eq!(normalize_volume(Some("c")), Some("C:".into()));
        assert_eq!(normalize_volume(Some(" d:\\ ")), Some("D:".into()));
        assert_eq!(normalize_volume(Some("CD:")), None);
        assert_eq!(normalize_volume(None), None);
        assert_eq!(build_arguments("C:", ChkdskMode::Scan, true, "NTFS").unwrap(), "C: /scan /perf");
        assert_eq!(build_arguments("E:", ChkdskMode::Scan, false, "exFAT").unwrap(), "E:");
        assert_eq!(build_arguments("C:", ChkdskMode::FixAndRecover, false, "NTFS").unwrap(), "C: /r");
        assert!(build_arguments("C:", ChkdskMode::Scan, false, "ReFS").is_err());
        assert!(build_arguments("E:", ChkdskMode::SpotFix, false, "FAT32").is_err());
    }

    #[test]
    fn splits_lines_and_progress_like_csharp() {
        let lines = RefCell::new(Vec::new());
        let progress = RefCell::new(Vec::new());
        let stream: &[u8] = b"Stage 1: Examining basic file system structure ...\r\n\
            Progress: 0 of 100 done; Stage:  0%\rProgress: 50 of 100 done; Stage: 50%\r                    \r\
            3647232 file records processed.\r\r\n\r\nWindows has scanned the file system and found no problems.\r\n10 percent complete.\r";
        pump_output(stream, &|l| lines.borrow_mut().push(l.to_string()), &|p| progress.borrow_mut().push(p.to_string()));
        assert_eq!(
            *lines.borrow(),
            ["Stage 1: Examining basic file system structure ...", "3647232 file records processed.", "", "Windows has scanned the file system and found no problems."]
        );
        assert_eq!(*progress.borrow(), ["Progress: 0 of 100 done; Stage:  0%", "Progress: 50 of 100 done; Stage: 50%", "10 percent complete."]);
    }
}
