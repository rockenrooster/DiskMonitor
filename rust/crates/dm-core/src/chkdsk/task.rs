//! An on-demand scheduled task that starts the scan helper with administrator rights. Once it is
//! registered (one UAC prompt), read-only scans can run without prompting again. The task only ever
//! performs the read-only scan; repairs always go through a fresh UAC prompt. The task name, folder
//! and command line are the C# app's, so tasks registered by it keep working after the update.

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, WaitForSingleObject};

use super::helper;
use super::runner::{decode_oem, system_directory};
use crate::win::strip_prefix_ignore_case;
use crate::{cli, elevation, errlog, paths};

pub const OPERATION_SWITCH: &str = "--elevated-op";
const REGISTER_OPERATION: &str = "register-scan-task";
const UNREGISTER_OPERATION: &str = "unregister-scan-task";
const UNREGISTER_ALL_OPERATION: &str = "unregister-all-tasks";
const FOLDER: &str = r"\DiskMonitor";
const CACHE_LIFETIME: Duration = Duration::from_secs(120);
const ACCESS_DENIED: i32 = 5;
const INVALID_PARAMETER: i32 = 87;

static CACHE: Mutex<Option<(bool, Instant)>> = Mutex::new(None);

fn task_name(sid: &str) -> String {
    format!(r"{FOLDER}\ScanHelper-{sid}")
}

/// XML escaping as .NET's SecurityElement.Escape.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Whether the task exists for this user and points at this executable.
pub fn is_registered(refresh: bool) -> bool {
    if !paths::may_register() {
        return false;
    }
    if !refresh
        && let Some((registered, checked)) = *CACHE.lock().unwrap_or_else(|e| e.into_inner())
        && checked.elapsed() < CACHE_LIFETIME
    {
        return registered;
    }
    let (exit_code, output) = run_schtasks(&format!("/Query /TN \"{}\" /XML", task_name(elevation::current_user_sid())));
    let exe = escape(&paths::exe_path_text());
    let registered = exit_code == 0 && crate::win::fold_case(&output).contains(&crate::win::fold_case(&exe));
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((registered, Instant::now()));
    registered
}

/// Starts the task. The helper it launches connects back over the scan pipe.
pub fn start() -> bool {
    run_schtasks(&format!("/Run /TN \"{}\"", task_name(elevation::current_user_sid()))).0 == 0
}

/// Registers the task through an elevated copy of the app. Shows one UAC prompt.
pub fn request_register() -> bool {
    run_operation(REGISTER_OPERATION)
}

pub fn request_unregister() -> bool {
    run_operation(UNREGISTER_OPERATION)
}

fn run_operation(operation: &str) -> bool {
    let exit_code = elevation::run_self_elevated(&format!("{OPERATION_SWITCH} {operation} --sid {}", elevation::current_user_sid()), 60_000);
    let registered = is_registered(true);
    exit_code == Some(0) && registered == (operation == REGISTER_OPERATION)
}

/// Entry point of the elevated copy started by `request_register` and the uninstaller.
pub fn run_elevated_operation(args: &[String]) -> i32 {
    if !elevation::is_elevated() {
        return ACCESS_DENIED;
    }
    let operation = cli::value(args, OPERATION_SWITCH).unwrap_or("");
    let sid = cli::value(args, "--sid").filter(|sid| elevation::is_valid_sid(sid));
    match operation {
        REGISTER_OPERATION => {
            let Some(sid) = sid else {
                return INVALID_PARAMETER;
            };
            // A task that runs elevated must not point at a file a standard user can replace.
            if !paths::is_installed_build() {
                return ACCESS_DENIED;
            }
            register(sid)
        }
        UNREGISTER_OPERATION => match sid {
            Some(sid) => run_schtasks(&format!("/Delete /TN \"{}\" /F", task_name(sid))).0,
            None => INVALID_PARAMETER,
        },
        UNREGISTER_ALL_OPERATION => unregister_all(),
        _ => INVALID_PARAMETER,
    }
}

fn register(sid: &str) -> i32 {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>Disk Monitor</Author>
    <Description>Lets Disk Monitor run read-only file system scans (chkdsk /scan) without an administrator prompt. Remove it from Disk Monitor's Check Disk page.</Description>
  </RegistrationInfo>
  <Triggers />
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT24H</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{switch} --task --sid {sid}</Arguments>
    </Exec>
  </Actions>
</Task>"#,
        command = escape(&paths::exe_path_text()),
        switch = helper::HELPER_SWITCH,
    );
    let path = task_file();
    // UTF-16 with a byte order mark, as .NET's Encoding.Unicode wrote it.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|unit| unit.to_le_bytes()));
    let exit_code = match std::fs::write(&path, bytes) {
        Ok(()) => run_schtasks(&format!("/Create /TN \"{}\" /XML \"{}\" /F", task_name(sid), path.display())).0,
        Err(error) => {
            errlog::write("Register scan task", &error.to_string());
            1
        }
    };
    let _ = std::fs::remove_file(&path);
    exit_code
}

/// Where the task's description waits for schtasks to read it: beside the executable, in a folder only
/// administrators can write to (`register` runs in an installed build only). In the user's temporary
/// folder any of their programs could swap it for another task before the elevated schtasks reads it.
fn task_file() -> PathBuf {
    paths::exe_path().with_file_name(format!("scan-task-{:x}-{:x}.xml", std::process::id(), crate::time::UtcTime::now().ticks()))
}

/// Used by the uninstaller: removes the task of every user who enabled it.
fn unregister_all() -> i32 {
    let (exit_code, output) = run_schtasks("/Query /FO CSV /NH");
    if exit_code != 0 {
        return exit_code;
    }
    let mut result = 0;
    for name in scan_task_names(&output) {
        let deleted = run_schtasks(&format!("/Delete /TN \"{name}\" /F")).0;
        if deleted != 0 {
            result = deleted;
        }
    }
    result
}

/// This app's scan tasks in schtasks' CSV list of every task on the PC, whose names can be in any
/// language.
fn scan_task_names(output: &str) -> Vec<&str> {
    let prefix = format!(r"{FOLDER}\ScanHelper-");
    output
        .lines()
        .map(|line| line.trim().split(',').next().unwrap_or("").trim_matches('"'))
        .filter(|name| strip_prefix_ignore_case(name, &prefix).is_some_and(elevation::is_valid_sid))
        .collect()
}

fn run_schtasks(arguments: &str) -> (i32, String) {
    let child = Command::new(format!(r"{}\schtasks.exe", system_directory()))
        .raw_arg(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            errlog::write("schtasks", &error.to_string());
            return (-1, String::new());
        }
    };
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_end(&mut output);
    }
    let output = decode_oem(&output);
    if unsafe { WaitForSingleObject(child.as_raw_handle() as _, 20_000) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        return (-1, output);
    }
    (child.wait().ok().and_then(|status| status.code()).unwrap_or(-1), output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_security_element() {
        assert_eq!(escape(r#"C:\A&B <x> "q" 'a'"#), r#"C:\A&amp;B &lt;x&gt; &quot;q&quot; &apos;a&apos;"#);
        assert_eq!(task_name("S-1-5-21-1"), r"\DiskMonitor\ScanHelper-S-1-5-21-1");
    }

    #[test]
    fn the_task_file_waits_beside_the_executable() {
        let file = task_file();
        assert_eq!(file.parent(), paths::exe_path().parent());
        assert_ne!(file.parent(), Some(std::env::temp_dir().as_path()));
    }

    #[test]
    fn finds_its_own_tasks_among_names_in_any_language() {
        let list = "\"\\バックアップ 毎日の作業\",\"N/A\",\"Ready\"\r\n\r\n\"\\DiskMonitor\\ScanHelper-S-1-5-21-1-2\",\"N/A\",\"Ready\"\r\n\
            \"\\diskmonitor\\scanhelper-S-1-5-21-1-3\",\"N/A\",\"Ready\"\r\n\"\\DiskMonitor\\ScanHelper-other\",\"N/A\",\"Ready\"\r\n\"\\Обновление системы\",\"N/A\",\"Ready\"\r\n";
        assert_eq!(scan_task_names(list), [r"\DiskMonitor\ScanHelper-S-1-5-21-1-2", r"\diskmonitor\scanhelper-S-1-5-21-1-3"]);
    }
}
