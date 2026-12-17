//! "Start with Windows" through the per-user Run key. The registry is the source of truth, so the
//! toggle stays honest when the user changes it in Task Manager or the installer sets it.

use crate::win::registry::{Hive, RegKey, View};
use crate::{errlog, paths};

pub const TRAY_SWITCH: &str = "--tray";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "DiskMonitor";

fn contains_exe(command: &str) -> bool {
    let exe = crate::win::fold_case(&paths::exe_path_text());
    crate::win::fold_case(command).contains(&exe)
}

pub fn is_enabled() -> bool {
    let Some(run) = RegKey::open(Hive::CurrentUser, RUN_KEY, View::Default, false) else {
        return false;
    };
    let Some(command) = run.get_string(VALUE_NAME) else {
        return false;
    };
    if !contains_exe(&command) {
        return false;
    }
    // Task Manager records "disabled" as an odd first byte here without touching the Run value.
    match RegKey::open(Hive::CurrentUser, APPROVED_KEY, View::Default, false).and_then(|key| key.get_raw(VALUE_NAME)) {
        Some((_, data)) if !data.is_empty() => data[0] & 1 == 0,
        _ => true,
    }
}

pub fn set_enabled(enabled: bool, start_minimized: bool) -> bool {
    if !paths::may_register() {
        return false;
    }
    let result = (|| -> crate::Result<()> {
        let run = RegKey::create(Hive::CurrentUser, RUN_KEY, View::Default)?;
        if enabled {
            run.set_string(VALUE_NAME, &build_command(start_minimized))?;
            if let Some(approved) = RegKey::open(Hive::CurrentUser, APPROVED_KEY, View::Default, true) {
                let _ = approved.delete_value(VALUE_NAME);
            }
        } else {
            let _ = run.delete_value(VALUE_NAME);
        }
        Ok(())
    })();
    match result {
        Ok(()) => true,
        Err(error) => {
            errlog::write("Startup change", &error.message);
            false
        }
    }
}

/// Rewrites the command if startup is on, after the app moved or "start minimized" changed.
pub fn refresh(start_minimized: bool) {
    if !paths::may_register() {
        return;
    }
    let Some(run) = RegKey::open(Hive::CurrentUser, RUN_KEY, View::Default, true) else {
        return;
    };
    let Some(command) = run.get_string(VALUE_NAME) else {
        return;
    };
    // Only adopt an entry that already points here: a second, portable copy must not hijack it.
    let wanted = build_command(start_minimized);
    if command != wanted
        && contains_exe(&command)
        && let Err(error) = run.set_string(VALUE_NAME, &wanted)
    {
        errlog::write("Startup refresh", &error.message);
    }
}

fn build_command(start_minimized: bool) -> String {
    let exe = paths::exe_path_text();
    if start_minimized { format!("\"{exe}\" {TRAY_SWITCH}") } else { format!("\"{exe}\"") }
}
