//! Disk Monitor without its user interface: Windows event log and drive health monitoring,
//! CHKDSK, settings and state, notifications and the updater. Everything here can be unit-tested.
//! Expected failures (access denied, missing devices) are values, never panics.

pub mod chkdsk;
pub mod cli;
pub mod demo;
pub mod drives;
pub mod elevation;
pub mod errlog;
pub mod events;
pub mod format;
pub mod ipc;
pub mod json;
pub mod notify;
pub mod paths;
pub mod priority;
pub mod selfcheck;
pub mod services;
pub mod settings;
pub mod startup;
pub mod state;
pub mod strings;
pub mod time;
pub mod update;
pub mod win;

use std::fmt;

/// The app's name where people see it: window title, tray, installer, Start menu, toasts.
/// The Rust build replaces the C# app in place, so every name below is the C# app's.
pub const PRODUCT_NAME: &str = "Disk Monitor";

/// The same name without spaces: executable, data folder, pipes, mutex, task folder, Run value.
pub const PRODUCT_ID: &str = "DiskMonitor";

/// Four-part version of this build, from rust/VERSION.
pub const VERSION: &str = env!("DM_VERSION");

/// An operation failure carrying the text shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Win32 error code, or 0 when the failure is not a system error.
    pub code: u32,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(message: impl Into<String>) -> Self {
        Self { code: 0, message: message.into() }
    }

    pub fn win32(code: u32) -> Self {
        Self { code, message: win::error_message(code) }
    }

    /// The calling thread's last Win32 error.
    pub fn last() -> Self {
        Self::win32(win::last_error())
    }

    pub fn is_access_denied(&self) -> bool {
        self.code == 5
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self { code: error.raw_os_error().unwrap_or(0) as u32, message: error.to_string() }
    }
}
