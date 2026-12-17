//! One-line messages from a second launch (or a toast click) to the instance already running.
//! A named pipe works whether or not that instance has a window, and across elevation levels.

use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, SetEvent, WaitForMultipleObjects};

use crate::win::{Handle, last_error, to_wide};
use crate::{elevation, errlog, paths};

const MAX_MESSAGE_LENGTH: usize = 4096;

pub fn session_id() -> u32 {
    let mut session = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    session
}

fn pipe_name() -> String {
    format!(r"\\.\pipe\DiskMonitor.Ipc.{}.{}{}", elevation::current_user_sid(), session_id(), paths::instance_suffix())
}

/// A security descriptor giving the signed-in user (at any elevation), administrators and the
/// system full access, labelled so a standard-integrity client may write to an elevated server.
pub struct UserSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    pub attributes: SECURITY_ATTRIBUTES,
}

unsafe impl Send for UserSecurity {}
unsafe impl Sync for UserSecurity {}

impl UserSecurity {
    pub fn new() -> Option<Box<UserSecurity>> {
        let sid = elevation::current_user_sid();
        let dacl = format!("D:P(A;;GA;;;{sid})(A;;GA;;;BA)(A;;GA;;;SY)");
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let ok = [format!("{dacl}S:(ML;;NW;;;ME)"), dacl].iter().any(|sddl| unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(to_wide(sddl).as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut()) != 0
        });
        if !ok {
            return None;
        }
        let mut security = Box::new(UserSecurity {
            descriptor,
            attributes: SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 },
        });
        security.attributes.lpSecurityDescriptor = security.descriptor;
        Some(security)
    }
}

impl Drop for UserSecurity {
    fn drop(&mut self) {
        unsafe { LocalFree(self.descriptor) };
    }
}

/// Opens the client end of `name`, waiting up to `timeout` for a server instance to be free.
pub fn connect(name: &str, access: u32, timeout: Duration) -> Option<Handle> {
    let wide = to_wide(name);
    let deadline = Instant::now() + timeout;
    loop {
        let handle = unsafe { CreateFileW(wide.as_ptr(), access, 0, null(), OPEN_EXISTING, 0, null_mut()) };
        if handle != INVALID_HANDLE_VALUE {
            return Some(Handle::new(handle));
        }
        let error = last_error();
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = (deadline - now).as_millis().min(u32::MAX as u128) as u32;
        match error {
            ERROR_PIPE_BUSY => unsafe {
                WaitNamedPipeW(wide.as_ptr(), remaining.max(1));
            },
            // Not created yet (or between instances): retry until the deadline, as .NET's Connect.
            ERROR_FILE_NOT_FOUND => std::thread::sleep(Duration::from_millis(50).min(deadline - now)),
            _ => return None,
        }
    }
}

/// Sends a message to the running instance. False if none answered in time.
pub fn try_send(message: &str, timeout_ms: u64) -> bool {
    let Some(pipe) = connect(&pipe_name(), GENERIC_WRITE, Duration::from_millis(timeout_ms)) else {
        return false;
    };
    let line = format!("{}\n", message.replace("\r\n", " ").replace(['\r', '\n'], " "));
    write_all(&pipe, line.as_bytes()) && unsafe { FlushFileBuffers(pipe.raw()) } != 0
}

pub fn write_all(pipe: &Handle, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let mut written = 0u32;
        if unsafe { WriteFile(pipe.raw(), bytes.as_ptr(), bytes.len().min(u32::MAX as usize) as u32, &mut written, null_mut()) } == 0 || written == 0 {
            return false;
        }
        bytes = &bytes[written as usize..];
    }
    true
}

/// Event handle that wakes a listener's waits when it should stop.
struct StopSignal(HANDLE);
unsafe impl Send for StopSignal {}
unsafe impl Sync for StopSignal {}

impl Drop for StopSignal {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Listens until dropped, passing each received line to the callback on the listener thread.
pub struct Listener {
    stop: Arc<StopSignal>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { SetEvent(self.stop.0) };
    }
}

pub fn listen(on_message: impl Fn(String) + Send + 'static) -> Listener {
    let stop = Arc::new(StopSignal(unsafe { CreateEventW(null(), 1, 0, null()) }));
    let thread_stop = stop.clone();
    let name = pipe_name();
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            let security = UserSecurity::new();
            while let Some(message) = serve_one(&name, security.as_deref(), thread_stop.0, false) {
                if let Some(message) = message {
                    on_message(message);
                }
            }
        })
        .ok();
    Listener { stop }
}

/// Overlapped pipe operations that give up when `stop` is signalled or a deadline passes.
pub struct ServerPipe {
    pub pipe: Handle,
    event: Handle,
    stop: HANDLE,
}

pub enum Wait {
    Done(u32),
    Failed(u32),
    TimedOut,
    Stopped,
}

impl ServerPipe {
    /// Creates one server instance of `name`. `duplex` opens it for both directions.
    pub fn create(name: &str, security: Option<&UserSecurity>, stop: HANDLE, duplex: bool, out_buffer: u32) -> Option<ServerPipe> {
        let access = if duplex { PIPE_ACCESS_DUPLEX } else { PIPE_ACCESS_INBOUND };
        let pipe = unsafe {
            CreateNamedPipeW(
                to_wide(name).as_ptr(),
                access | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                out_buffer,
                MAX_MESSAGE_LENGTH as u32,
                0,
                security.map_or(null(), |s| &s.attributes as *const SECURITY_ATTRIBUTES),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return None;
        }
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        Some(ServerPipe { pipe: Handle::new(pipe), event: Handle::new(event), stop })
    }

    fn overlapped(&self) -> OVERLAPPED {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.event.raw();
        ov
    }

    fn finish(&self, started: i32, ov: &mut OVERLAPPED, timeout_ms: u32) -> Wait {
        if started == 0 {
            let error = last_error();
            if error != ERROR_IO_PENDING {
                return Wait::Failed(error);
            }
        }
        let handles = [self.event.raw(), self.stop];
        let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
        if result != WAIT_OBJECT_0 {
            unsafe {
                CancelIo(self.pipe.raw());
                let mut ignored = 0u32;
                GetOverlappedResult(self.pipe.raw(), ov, &mut ignored, 1);
            }
            return if result == WAIT_OBJECT_0 + 1 { Wait::Stopped } else { Wait::TimedOut };
        }
        let mut transferred = 0u32;
        if unsafe { GetOverlappedResult(self.pipe.raw(), ov, &mut transferred, 0) } == 0 {
            return Wait::Failed(last_error());
        }
        Wait::Done(transferred)
    }

    /// Waits for a client. False when stopped or failed.
    pub fn accept(&self) -> Wait {
        let mut ov = self.overlapped();
        let started = unsafe { ConnectNamedPipe(self.pipe.raw(), &mut ov) };
        if started == 0 && last_error() == ERROR_PIPE_CONNECTED {
            return Wait::Done(0);
        }
        self.finish(started, &mut ov, u32::MAX)
    }

    pub fn read(&self, buffer: &mut [u8], timeout_ms: u32) -> Wait {
        let mut ov = self.overlapped();
        let started = unsafe { ReadFile(self.pipe.raw(), buffer.as_mut_ptr(), buffer.len() as u32, null_mut(), &mut ov) };
        self.finish(started, &mut ov, timeout_ms)
    }

    pub fn write(&self, mut bytes: &[u8], timeout_ms: u32) -> bool {
        while !bytes.is_empty() {
            let mut ov = self.overlapped();
            let started = unsafe { WriteFile(self.pipe.raw(), bytes.as_ptr(), bytes.len() as u32, null_mut(), &mut ov) };
            match self.finish(started, &mut ov, timeout_ms) {
                Wait::Done(written) if written > 0 => bytes = &bytes[written as usize..],
                _ => return false,
            }
        }
        true
    }

    /// Reads until a newline, end of stream, `limit` bytes or the deadline. `None` when stopped.
    pub fn read_line(&self, limit: usize, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        let mut data = Vec::new();
        let mut chunk = [0u8; 1024];
        while data.len() < limit && !data.contains(&b'\n') {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
            if remaining == 0 {
                break;
            }
            let room = (limit - data.len()).min(chunk.len());
            match self.read(&mut chunk[..room], remaining) {
                Wait::Done(0) => break,
                Wait::Done(read) => data.extend_from_slice(&chunk[..read as usize]),
                Wait::Stopped => return None,
                Wait::Failed(ERROR_BROKEN_PIPE) | Wait::Failed(_) | Wait::TimedOut => break,
            }
        }
        Some(String::from_utf8_lossy(&data).trim().to_string())
    }
}

impl Drop for ServerPipe {
    fn drop(&mut self) {
        unsafe { DisconnectNamedPipe(self.pipe.raw()) };
    }
}

/// Serves one client: `None` when stopped, `Some(None)` after a failure or empty message.
fn serve_one(name: &str, security: Option<&UserSecurity>, stop: HANDLE, duplex: bool) -> Option<Option<String>> {
    let Some(server) = ServerPipe::create(name, security, stop, duplex, 0) else {
        errlog::write("IPC", &crate::win::error_message(last_error()));
        return wait_or_stop(stop, 1000).then_some(None);
    };
    match server.accept() {
        Wait::Done(_) => {}
        Wait::Stopped => return None,
        _ => return wait_or_stop(stop, 100).then_some(None),
    }
    let message = server.read_line(MAX_MESSAGE_LENGTH, Duration::from_secs(5))?;
    Some((!message.is_empty()).then_some(message))
}

/// Sleeps `ms` unless `stop` is signalled first; false when stopped.
pub fn wait_or_stop(stop: HANDLE, ms: u32) -> bool {
    let handles = [stop];
    unsafe { WaitForMultipleObjects(1, handles.as_ptr(), 0, ms) != WAIT_OBJECT_0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn delivers_one_line() {
        // A unique dev suffix keeps the test off a running app's pipe.
        let (tx, rx) = mpsc::channel();
        let name = format!(r"\\.\pipe\DiskMonitor.Ipc.test.{}", std::process::id());
        let stop = Arc::new(StopSignal(unsafe { CreateEventW(null(), 1, 0, null()) }));
        let thread_stop = stop.clone();
        let server_name = name.clone();
        std::thread::spawn(move || {
            let security = UserSecurity::new();
            if let Some(Some(message)) = serve_one(&server_name, security.as_deref(), thread_stop.0, false) {
                tx.send(message).ok();
            }
        });
        let pipe = connect(&name, GENERIC_WRITE, Duration::from_secs(4)).expect("connects");
        assert!(write_all(&pipe, "show page Events\n".as_bytes()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "show page Events");
        unsafe { SetEvent(stop.0) };
    }
}
