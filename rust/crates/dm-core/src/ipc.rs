//! Named pipes. One-line messages from a second launch (or a toast click) to the instance already
//! running, and the shared overlapped pipe used by the CHKDSK helper. A named pipe works whether or
//! not that instance has a window, and across elevation levels.

use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, SetEvent, WaitForMultipleObjects, WaitForSingleObject};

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
        Some(Box::new(UserSecurity {
            descriptor,
            attributes: SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 },
        }))
    }
}

impl Drop for UserSecurity {
    fn drop(&mut self) {
        unsafe { LocalFree(self.descriptor) };
    }
}

/// Opens the client end of `name`, waiting up to `timeout` for a server instance to be free. Whoever
/// owns the pipe may learn who connected but cannot act as them: the client can be the elevated helper.
pub fn connect(name: &str, access: u32, flags: u32, timeout: Duration) -> Option<Handle> {
    let wide = to_wide(name);
    let flags = flags | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    let deadline = Instant::now() + timeout;
    loop {
        let handle = unsafe { CreateFileW(wide.as_ptr(), access, 0, null(), OPEN_EXISTING, flags, null_mut()) };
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
    send(message, timeout_ms).is_some()
}

/// Sends a message to the running instance and returns that process's id (0 when Windows does
/// not say). `None` if no instance answered in time.
pub fn send(message: &str, timeout_ms: u64) -> Option<u32> {
    let pipe = connect(&pipe_name(), GENERIC_WRITE, FILE_FLAG_OVERLAPPED, Duration::from_millis(timeout_ms))?;
    let mut process_id = 0;
    unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(pipe.raw(), &mut process_id) };
    let pipe = OverlappedPipe::wrap(pipe, None);
    let line = format!("{}\n", message.replace("\r\n", " ").replace(['\r', '\n'], " "));
    pipe.write(line.as_bytes(), 4000).then_some(process_id)
}

/// A manual-reset event used to stop pipe waits from another thread.
pub struct StopSignal(HANDLE);
unsafe impl Send for StopSignal {}
unsafe impl Sync for StopSignal {}

impl StopSignal {
    pub fn new() -> Arc<StopSignal> {
        Arc::new(StopSignal(unsafe { CreateEventW(null(), 1, 0, null()) }))
    }

    pub fn set(&self) {
        unsafe { SetEvent(self.0) };
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    pub fn is_set(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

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
        self.stop.set();
    }
}

pub fn listen(on_message: impl Fn(String) + Send + 'static) -> Listener {
    let stop = StopSignal::new();
    let thread_stop = stop.clone();
    let name = pipe_name();
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            let security = UserSecurity::new();
            while let Some(message) = serve_one(&name, security.as_deref(), &thread_stop) {
                if let Some(message) = message {
                    on_message(message);
                }
            }
        })
        .ok();
    Listener { stop }
}

pub enum Wait {
    Done(u32),
    Failed(u32),
    TimedOut,
    Stopped,
}

/// A pipe handle opened for overlapped I/O, with separate events for reading and writing so one
/// thread can read while another writes. Waits give up when the optional stop signal is set.
pub struct OverlappedPipe {
    pipe: Handle,
    read_event: Handle,
    write_event: Handle,
    stop: Option<Arc<StopSignal>>,
    server: bool,
}

unsafe impl Send for OverlappedPipe {}
unsafe impl Sync for OverlappedPipe {}

impl OverlappedPipe {
    /// Wraps a client handle opened with FILE_FLAG_OVERLAPPED.
    pub fn wrap(pipe: Handle, stop: Option<Arc<StopSignal>>) -> OverlappedPipe {
        let event = || Handle::new(unsafe { CreateEventW(null(), 1, 0, null()) });
        OverlappedPipe { pipe, read_event: event(), write_event: event(), stop, server: false }
    }

    /// Opens the client end of `name` for reading and writing.
    pub fn open_client(name: &str, timeout: Duration, stop: Option<Arc<StopSignal>>) -> Option<OverlappedPipe> {
        connect(name, GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED, timeout).map(|pipe| Self::wrap(pipe, stop))
    }

    /// Creates one server instance of `name`. `duplex` opens it for both directions.
    pub fn create_server(name: &str, security: Option<&UserSecurity>, stop: Option<Arc<StopSignal>>, duplex: bool, max_instances: u32) -> Option<OverlappedPipe> {
        let access = if duplex { PIPE_ACCESS_DUPLEX } else { PIPE_ACCESS_INBOUND };
        let pipe = unsafe {
            CreateNamedPipeW(
                to_wide(name).as_ptr(),
                access | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                max_instances,
                if duplex { MAX_MESSAGE_LENGTH as u32 } else { 0 },
                MAX_MESSAGE_LENGTH as u32,
                0,
                security.map_or(null(), |s| &s.attributes as *const SECURITY_ATTRIBUTES),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut wrapped = Self::wrap(Handle::new(pipe), stop);
        wrapped.server = true;
        Some(wrapped)
    }

    fn finish(&self, started: i32, ov: &mut OVERLAPPED, event: HANDLE, timeout_ms: u32) -> Wait {
        if started == 0 {
            let error = last_error();
            if error != ERROR_IO_PENDING {
                return Wait::Failed(error);
            }
        }
        let result = match &self.stop {
            Some(stop) => {
                let handles = [event, stop.raw()];
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) }
            }
            None => unsafe { WaitForSingleObject(event, timeout_ms) },
        };
        if result != WAIT_OBJECT_0 {
            unsafe {
                CancelIoEx(self.pipe.raw(), ov);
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

    fn overlapped(event: HANDLE) -> OVERLAPPED {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;
        ov
    }

    /// Waits up to `timeout_ms` for a client (server pipes only).
    pub fn accept(&self, timeout_ms: u32) -> Wait {
        let mut ov = Self::overlapped(self.read_event.raw());
        let started = unsafe { ConnectNamedPipe(self.pipe.raw(), &mut ov) };
        if started == 0 && last_error() == ERROR_PIPE_CONNECTED {
            return Wait::Done(0);
        }
        self.finish(started, &mut ov, self.read_event.raw(), timeout_ms)
    }

    pub fn read(&self, buffer: &mut [u8], timeout_ms: u32) -> Wait {
        let mut ov = Self::overlapped(self.read_event.raw());
        let started = unsafe { ReadFile(self.pipe.raw(), buffer.as_mut_ptr(), buffer.len() as u32, null_mut(), &mut ov) };
        self.finish(started, &mut ov, self.read_event.raw(), timeout_ms)
    }

    /// Writes everything; false on failure or timeout. One writer at a time.
    pub fn write(&self, mut bytes: &[u8], timeout_ms: u32) -> bool {
        while !bytes.is_empty() {
            let mut ov = Self::overlapped(self.write_event.raw());
            let started = unsafe { WriteFile(self.pipe.raw(), bytes.as_ptr(), bytes.len() as u32, null_mut(), &mut ov) };
            match self.finish(started, &mut ov, self.write_event.raw(), timeout_ms) {
                Wait::Done(written) if written > 0 => bytes = &bytes[written as usize..],
                _ => return false,
            }
        }
        true
    }

    /// Reads until a newline, end of stream, `limit` bytes or the deadline: the one message of the
    /// single-instance pipe. `None` when stopped.
    pub fn read_message(&self, limit: usize, timeout: Duration) -> Option<String> {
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
                Wait::Failed(_) | Wait::TimedOut => break,
            }
        }
        Some(String::from_utf8_lossy(&data).trim().to_string())
    }
}

impl Drop for OverlappedPipe {
    fn drop(&mut self) {
        if self.server {
            unsafe { DisconnectNamedPipe(self.pipe.raw()) };
        }
    }
}

/// Reads UTF-8 lines from an overlapped pipe, keeping what follows a line for the next call.
pub struct LineReader<'a> {
    pipe: &'a OverlappedPipe,
    pending: Vec<u8>,
}

impl<'a> LineReader<'a> {
    pub fn new(pipe: &'a OverlappedPipe) -> Self {
        LineReader { pipe, pending: Vec::new() }
    }

    /// The next line without its line ending; `None` at end of stream, on failure, after the
    /// timeout or when stopped.
    pub fn next_line(&mut self, timeout_ms: u32) -> Option<String> {
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=end).collect();
                let text = String::from_utf8_lossy(&line[..end]);
                return Some(text.trim_end_matches('\r').to_string());
            }
            match self.pipe.read(&mut chunk, timeout_ms) {
                Wait::Done(0) | Wait::Failed(_) | Wait::TimedOut | Wait::Stopped => {
                    if self.pending.is_empty() {
                        return None;
                    }
                    let text = String::from_utf8_lossy(&self.pending).trim_end_matches('\r').to_string();
                    self.pending.clear();
                    return Some(text);
                }
                Wait::Done(read) => self.pending.extend_from_slice(&chunk[..read as usize]),
            }
        }
    }
}

/// Serves one client: `None` when stopped, `Some(None)` after a failure or empty message.
fn serve_one(name: &str, security: Option<&UserSecurity>, stop: &Arc<StopSignal>) -> Option<Option<String>> {
    let Some(server) = OverlappedPipe::create_server(name, security, Some(stop.clone()), false, PIPE_UNLIMITED_INSTANCES) else {
        errlog::write("IPC", &crate::win::error_message(last_error()));
        return wait_or_stop(stop, 1000).then_some(None);
    };
    match server.accept(u32::MAX) {
        Wait::Done(_) => {}
        Wait::Stopped => return None,
        _ => return wait_or_stop(stop, 100).then_some(None),
    }
    let message = server.read_message(MAX_MESSAGE_LENGTH, Duration::from_secs(5))?;
    Some((!message.is_empty()).then_some(message))
}

/// Sleeps `ms` unless `stop` is set first; false when stopped.
pub fn wait_or_stop(stop: &StopSignal, ms: u32) -> bool {
    unsafe { WaitForSingleObject(stop.raw(), ms) != WAIT_OBJECT_0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn delivers_one_line() {
        let (tx, rx) = mpsc::channel();
        let name = format!(r"\\.\pipe\DiskMonitor.Ipc.test.{}", std::process::id());
        let stop = StopSignal::new();
        let thread_stop = stop.clone();
        let server_name = name.clone();
        std::thread::spawn(move || {
            let security = UserSecurity::new();
            if let Some(Some(message)) = serve_one(&server_name, security.as_deref(), &thread_stop) {
                tx.send(message).ok();
            }
        });
        let pipe = connect(&name, GENERIC_WRITE, FILE_FLAG_OVERLAPPED, Duration::from_secs(4)).expect("connects");
        let pipe = OverlappedPipe::wrap(pipe, None);
        assert!(pipe.write("show page Events\n".as_bytes(), 2000));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "show page Events");
        stop.set();
    }

    #[test]
    fn a_pipe_server_cannot_act_as_its_client() {
        use windows_sys::Win32::Security::{GetTokenInformation, RevertToSelf, SecurityIdentification, TOKEN_QUERY, TokenImpersonationLevel};
        use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
        let name = format!(r"\\.\pipe\DiskMonitor.Ipc.level.{}", std::process::id());
        let server = OverlappedPipe::create_server(&name, UserSecurity::new().as_deref(), None, true, 1).expect("server");
        let client = OverlappedPipe::open_client(&name, Duration::from_secs(4), None).expect("client");
        assert!(matches!(server.accept(5000), Wait::Done(_)));
        assert!(client.write(b"x\n", 2000));
        let mut byte = [0u8; 2];
        assert!(matches!(server.read(&mut byte, 2000), Wait::Done(2)));
        let mut level = -1i32;
        unsafe {
            assert_ne!(ImpersonateNamedPipeClient(server.pipe.raw()), 0);
            let mut token = null_mut();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) != 0;
            RevertToSelf();
            assert!(opened);
            let token = Handle::new(token);
            let mut returned = 0u32;
            assert_ne!(GetTokenInformation(token.raw(), TokenImpersonationLevel, (&mut level as *mut i32).cast(), 4, &mut returned), 0);
        }
        assert_eq!(level, SecurityIdentification);
    }

    #[test]
    fn duplex_lines_flow_both_ways_at_once() {
        let name = format!(r"\\.\pipe\DiskMonitor.Chkdsk.test.{}", std::process::id());
        let server = OverlappedPipe::create_server(&name, UserSecurity::new().as_deref(), None, true, 1).expect("server");
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            let pipe = OverlappedPipe::open_client(&client_name, Duration::from_secs(4), None).expect("client");
            // Read on one thread while writing on another: each direction has its own event.
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut reader = LineReader::new(&pipe);
                    assert_eq!(reader.next_line(5000).as_deref(), Some("JOB|C:|0"));
                });
                assert!(pipe.write(b"S|chkdsk C: /scan\r\nX|0\r\n", 5000));
            });
        });
        assert!(matches!(server.accept(5000), Wait::Done(_)));
        assert!(server.write(b"JOB|C:|0\r\n", 5000));
        let mut reader = LineReader::new(&server);
        assert_eq!(reader.next_line(5000).as_deref(), Some("S|chkdsk C: /scan"));
        assert_eq!(reader.next_line(5000).as_deref(), Some("X|0"));
        client.join().unwrap();
    }
}
