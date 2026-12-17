//! Append-only diagnostic log, `logs\diskmonitor.log` in the data folder (the C# app's file and
//! line format). Never fails the caller: logging must not take the monitor down. Repeats of the
//! same entry within a minute are collapsed so a failure on every tick cannot flood the disk.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};

use crate::paths;

const MAX_BYTES: u64 = 512 * 1024;
const REPEAT_WINDOW_MS: u64 = 60_000;

static LAST_ENTRY: Mutex<(String, u64)> = Mutex::new((String::new(), 0));

pub fn file_path() -> PathBuf {
    paths::log_dir().join("diskmonitor.log")
}

pub fn write(context: &str, message: &str) {
    let Ok(mut last) = LAST_ENTRY.lock() else {
        return;
    };
    let key = format!("{context}|{message}");
    let now = unsafe { GetTickCount64() };
    if last.0 == key && now.wrapping_sub(last.1) < REPEAT_WINDOW_MS {
        return;
    }
    *last = (key, now);

    let path = file_path();
    let _ = fs::create_dir_all(paths::log_dir());
    if fs::metadata(&path).is_ok_and(|info| info.len() > MAX_BYTES) {
        let previous = path.with_file_name("diskmonitor.log.1");
        let _ = fs::remove_file(&previous);
        let _ = fs::rename(&path, previous);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = write!(file, "{} [{context}] {message}\r\n", timestamp());
    }
}

fn timestamp() -> String {
    let mut time = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    let t: windows_sys::Win32::Foundation::SYSTEMTIME = time;
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
