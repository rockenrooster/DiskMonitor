//! Administrator rights: whether this process has them, and how to start a copy that does.

use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HANDLE, LocalFree, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::win::{Handle, from_wide_ptr, last_error, shell, to_wide};
use crate::{errlog, paths};

pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(shell::is_administrator)
}

/// SID of the user running this process, for example "S-1-5-21-...-1001".
pub fn current_user_sid() -> &'static str {
    static SID: OnceLock<String> = OnceLock::new();
    SID.get_or_init(|| token_user_sid().unwrap_or_default())
}

fn token_user_sid() -> Option<String> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = Handle::new(token);
        let mut needed = 0u32;
        GetTokenInformation(token.raw(), TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        if GetTokenInformation(token.raw(), TokenUser, buffer.as_mut_ptr().cast(), needed, &mut needed) == 0 {
            return None;
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text: *mut u16 = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return None;
        }
        let sid = from_wide_ptr(text);
        LocalFree(text.cast());
        Some(sid)
    }
}

/// `S-1-` followed by 2 to 15 numeric parts, as the C# app's pattern `^S-1-\d{1,3}(-\d{1,10}){1,14}$`.
pub fn is_valid_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    let digits = |part: &str, max: usize| !part.is_empty() && part.len() <= max && part.bytes().all(|b| b.is_ascii_digit());
    parts.len() >= 2 && parts.len() <= 15 && digits(parts[0], 3) && parts[1..].iter().all(|part| digits(part, 10))
}

/// A process started by this app, closed on drop.
pub struct Child(Handle);

impl Child {
    /// Waits up to `timeout_ms`; the exit code if it ended in time.
    pub fn wait(&self, timeout_ms: u32) -> Option<i32> {
        unsafe {
            if WaitForSingleObject(self.0.raw(), timeout_ms) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            (GetExitCodeProcess(self.0.raw(), &mut code) != 0).then_some(code as i32)
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0.raw()
    }
}

/// Starts this executable with administrator rights (a UAC prompt where Windows asks).
/// `None` if the user declined or it failed.
pub fn start_self_elevated(arguments: &str) -> Option<Child> {
    shell::ensure_com();
    let file = to_wide(&paths::exe_path_text());
    let parameters = to_wide(arguments);
    let verb = to_wide("runas");
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.lpDirectory = null();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let code = last_error();
        if code != ERROR_CANCELLED {
            errlog::write("Elevate", &crate::win::error_message(code));
        }
        return None;
    }
    (!info.hProcess.is_null()).then(|| Child(Handle::new(info.hProcess)))
}

/// Runs an elevated copy to completion. Its exit code, or `None` if declined or timed out.
pub fn run_self_elevated(arguments: &str, timeout_ms: u32) -> Option<i32> {
    start_self_elevated(arguments)?.wait(timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_pattern() {
        assert!(is_valid_sid("S-1-5-21-3623811015-3361044348-30300820-1013"));
        assert!(is_valid_sid("S-1-5-18"));
        assert!(!is_valid_sid("S-1-5"));
        assert!(!is_valid_sid("S-1-5-21-x"));
        assert!(!is_valid_sid("S-1-5-21-12345678901"));
        assert!(!is_valid_sid("s-1-5-18"));
        assert!(is_valid_sid(current_user_sid()));
    }
}
