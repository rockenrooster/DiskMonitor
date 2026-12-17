//! Per-user registration that lets an unpackaged app show toasts under its own name and receive
//! toast clicks: an AppUserModelID entry and a URL protocol, both under HKCU (the C# app's keys).
//! A development instance registers its own toast identity only, never the shared link protocol.

use std::path::Path;

use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

use crate::win::registry::{Hive, RegKey, View};
use crate::win::to_wide;
use crate::{errlog, paths, strings};

/// The toast identity of this process: the C# app's, or a separate one for a development instance.
pub fn app_user_model_id() -> String {
    match paths::dev_instance() {
        Some(name) => format!("{}.Dev.{name}", paths::APP_USER_MODEL_ID),
        None => paths::APP_USER_MODEL_ID.to_string(),
    }
}

fn display_name() -> String {
    match paths::dev_instance() {
        Some(name) => format!("{} ({name})", strings::APP_NAME),
        None => strings::APP_NAME.to_string(),
    }
}

fn set_if_different(key: &RegKey, name: &str, value: &str) -> crate::Result<()> {
    if key.get_string(name).as_deref() != Some(value) {
        key.set_string(name, value)?;
    }
    Ok(())
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Writes the registration if it is missing or points at another copy of the app.
/// `write_icon_png` draws the toast icon into the given file.
pub fn ensure(write_icon_png: &dyn Fn(&Path) -> bool) {
    let app_id = app_user_model_id();
    unsafe { SetCurrentProcessExplicitAppUserModelID(to_wide(&app_id).as_ptr()) };
    let result = (|| -> crate::Result<()> {
        let icon = paths::toast_icon_file();
        let exe = paths::exe_path();
        let stale = match (modified(&icon), modified(exe)) {
            (Some(icon_time), Some(exe_time)) => icon_time < exe_time,
            (None, _) => true,
            _ => false,
        };
        if stale {
            std::fs::create_dir_all(paths::data_dir())?;
            write_icon_png(&icon);
        }
        let app_key = RegKey::create(Hive::CurrentUser, &format!(r"Software\Classes\AppUserModelId\{app_id}"), View::Default)?;
        set_if_different(&app_key, "DisplayName", &display_name())?;
        set_if_different(&app_key, "IconUri", &icon.to_string_lossy())?;
        if !paths::may_register() {
            return Ok(());
        }
        let protocol = RegKey::create(Hive::CurrentUser, &format!(r"Software\Classes\{}", paths::PROTOCOL_SCHEME), View::Default)?;
        set_if_different(&protocol, "", &format!("URL:{}", strings::APP_NAME))?;
        set_if_different(&protocol, "URL Protocol", "")?;
        let command = RegKey::create(Hive::CurrentUser, &format!(r"Software\Classes\{}\shell\open\command", paths::PROTOCOL_SCHEME), View::Default)?;
        set_if_different(&command, "", &format!("\"{}\" \"%1\"", paths::exe_path_text()))?;
        Ok(())
    })();
    if let Err(error) = result {
        errlog::write("Shell registration", &error.message);
    }
}

/// Removes the toast entry and the link protocol (the uninstaller's `--unregister-shell`), so no
/// link or toast click is left pointing at a deleted executable. A portable copy writes them again
/// the next time it starts.
pub fn remove() {
    let mut keys = vec![format!(r"Software\Classes\AppUserModelId\{}", app_user_model_id())];
    if paths::may_register() {
        keys.push(format!(r"Software\Classes\{}", paths::PROTOCOL_SCHEME));
    }
    for key in keys {
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, to_wide(&key).as_ptr()) };
        if status != 0 && status != 2 {
            errlog::write("Shell unregistration", &crate::win::error_message(status));
        }
    }
}
