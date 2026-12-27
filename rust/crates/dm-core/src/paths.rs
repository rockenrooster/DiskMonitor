//! Where Disk Monitor keeps its files, and the names Windows knows it by. All of them are the
//! C# app's, so the Rust build takes over an existing install with its data.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Identity Windows uses to group this app's toasts and taskbar button.
pub const APP_USER_MODEL_ID: &str = "Rockenrooster.DiskMonitor";

/// URL scheme that toast buttons use to call back into the running app.
pub const PROTOCOL_SCHEME: &str = "diskmonitor";

/// Environment variable that redirects settings and state, so previews and tests never touch real data.
pub const DATA_DIR_VARIABLE: &str = "DISKMONITOR_DATA_DIR";

/// Environment variable naming a development instance: own data folder, mutex, pipes and title,
/// no update checks and no machine-wide registrations, so a build under test runs beside the
/// installed copy without touching it.
pub const DEV_VARIABLE: &str = "DISKMONITOR_DEV";

/// The development instance name, if this process is one (letters, digits, '-' and '_' only).
pub fn dev_instance() -> Option<&'static str> {
    static DEV: OnceLock<Option<String>> = OnceLock::new();
    DEV.get_or_init(|| {
        std::env::var(DEV_VARIABLE).ok().map(|name| name.trim().to_string()).filter(|name| {
            !name.is_empty() && name.len() <= 32 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
    })
    .as_deref()
}

/// Appended to the mutex and pipe names of a development instance; empty otherwise.
pub fn instance_suffix() -> String {
    dev_instance().map(|name| format!(".dev-{name}")).unwrap_or_default()
}

/// True when this process may register itself machine-wide (Run value, toast identity, links,
/// scheduled task). Development instances never do.
pub fn may_register() -> bool {
    dev_instance().is_none()
}

pub fn data_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(resolve_data_dir)
}

pub fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn state_file() -> PathBuf {
    data_dir().join("state.json")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn update_dir() -> PathBuf {
    data_dir().join("Updates")
}

pub fn toast_icon_file() -> PathBuf {
    data_dir().join("app-icon.png")
}

pub fn exe_path() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().unwrap_or_else(|_| PathBuf::from("DiskMonitor.exe")))
}

pub fn exe_path_text() -> String {
    exe_path().to_string_lossy().into_owned()
}

/// True when the executable sits under Program Files, where a standard user cannot replace it.
/// Only such a copy may be registered to run elevated without a prompt.
pub fn is_installed_build() -> bool {
    let exe = exe_path_text();
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .any(|root| is_under(&exe, &root))
}

fn is_under(path: &str, root: &str) -> bool {
    let root = root.trim();
    if root.is_empty() {
        return false;
    }
    let prefix = format!("{}\\", root.trim_end_matches('\\'));
    path.len() > prefix.len() && path.get(..prefix.len()).is_some_and(|start| crate::win::eq_ignore_case(start, &prefix))
}

fn resolve_data_dir() -> PathBuf {
    if cfg!(test) {
        // Tests provoke failures, and those are logged: beside the test program, not in the log of
        // the copy that is installed on this PC.
        return exe_path().with_file_name("test-data");
    }
    if let Ok(path) = std::env::var(DATA_DIR_VARIABLE)
        && !path.trim().is_empty()
    {
        return std::path::absolute(path.trim()).unwrap_or_else(|_| PathBuf::from(path.trim()));
    }
    let local = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|path| !path.is_empty())
        .or_else(|| crate::win::shell::known_folder(crate::win::shell::KnownFolder::LocalAppData))
        .unwrap_or_else(|| ".".to_string());
    let folder = match dev_instance() {
        Some(name) => format!("{}.{name}", crate::PRODUCT_ID),
        None => crate::PRODUCT_ID.to_string(),
    };
    PathBuf::from(local).join(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_stay_out_of_the_users_data() {
        assert_eq!(data_dir().parent(), exe_path().parent());
    }

    #[test]
    fn under_program_files_is_case_insensitive() {
        assert!(is_under(r"C:\Program Files\DiskMonitor\DiskMonitor.exe", r"C:\program files"));
        assert!(is_under(r"C:\Program Files\DiskMonitor\DiskMonitor.exe", r"C:\Program Files\"));
        assert!(!is_under(r"C:\Program FilesX\DiskMonitor.exe", r"C:\Program Files"));
        assert!(!is_under(r"C:\Tools\DiskMonitor.exe", ""));
    }

    #[test]
    fn a_folder_name_in_any_script_is_compared_safely() {
        // The length of "C:\Program Files\" ends inside a character of these paths.
        for path in [r"C:\Users\山田太郎\Downloads\DiskMonitor.exe", r"C:\Users\Иван\DiskMonitor.exe", r"C:\Users\Zoë Müller\DiskMonitor.exe"] {
            for root in [r"C:\Program Files", r"C:\Program Files (x86)", r"C:\Programme"] {
                assert!(!is_under(path, root), "{path} is not under {root}");
            }
        }
        assert!(is_under(r"C:\Users\山田太郎\DiskMonitor.exe", r"c:\users\山田太郎"));
    }
}
