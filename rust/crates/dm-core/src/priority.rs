//! Disk Monitor is a background program: it runs at the lowest CPU, I/O and memory priority, so it
//! never competes with a game or whatever else is in front. Programs it starts inherit that (CHKDSK,
//! its own helpers, a silent update: fine); anything the user sees (Explorer, a browser, Event
//! Viewer) starts through [`normal`] so it runs normally.

use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW, NORMAL_PRIORITY_CLASS,
    PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_MODE_BACKGROUND_END, ProcessMemoryPriority, SetPriorityClass, SetProcessInformation,
};

const PROCESS_IO_PRIORITY: i32 = 33; // PROCESSINFOCLASS
const IO_PRIORITY_VERY_LOW: u32 = 0; // IO_PRIORITY_HINT
const IO_PRIORITY_NORMAL: u32 = 2;

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSetInformationProcess(process: HANDLE, class: i32, information: *const u32, length: u32) -> i32;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// As every program starts.
    Normal,
    /// Windows background mode: the lowest priorities, and never more than 32 MB of memory in use.
    Background,
    /// The same priorities without that limit. A window does not fit in it: Windows would take away
    /// pages and bring them back at every paint, 50,000 times a second while a scan's ring turns.
    Window,
}

/// What the process should be; [`normal`] leaves it for a moment.
static MODE: Mutex<Mode> = Mutex::new(Mode::Normal);

fn mode() -> MutexGuard<'static, Mode> {
    MODE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lowest CPU, I/O and memory priority for the rest of this process and what it starts.
pub fn lower() {
    *mode() = Mode::Background;
    set(Mode::Background);
}

/// Tells that the app's window opens or has closed. The priorities stay the lowest either way.
pub fn window_open(open: bool) {
    let next = if open { Mode::Window } else { Mode::Background };
    let mut mode = mode();
    if *mode != Mode::Normal && *mode != next {
        *mode = next;
        set(next);
    }
}

/// Runs `start`, which starts a program the user sees, at normal priority so that program
/// doesn't inherit ours; back to lowest after.
pub fn normal<T>(start: impl FnOnce() -> T) -> T {
    if *mode() == Mode::Normal {
        return start();
    }
    set(Mode::Normal);
    // Not under the lock: starting a program can let the window handle messages, its closing included.
    let result = start();
    set(*mode());
    result
}

fn set(mode: Mode) {
    // A failed call leaves the priority as it was.
    unsafe {
        let me = GetCurrentProcess();
        if mode == Mode::Background {
            SetPriorityClass(me, PROCESS_MODE_BACKGROUND_BEGIN); // I/O and memory: very low
            SetPriorityClass(me, IDLE_PRIORITY_CLASS);
            return;
        }
        let low = mode == Mode::Window;
        SetPriorityClass(me, PROCESS_MODE_BACKGROUND_END);
        SetPriorityClass(me, if low { IDLE_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS });
        let io = if low { IO_PRIORITY_VERY_LOW } else { IO_PRIORITY_NORMAL };
        NtSetInformationProcess(me, PROCESS_IO_PRIORITY, &io, size_of::<u32>() as u32);
        let memory = MEMORY_PRIORITY_INFORMATION { MemoryPriority: if low { MEMORY_PRIORITY_VERY_LOW } else { MEMORY_PRIORITY_NORMAL } };
        SetProcessInformation(me, ProcessMemoryPriority, (&raw const memory).cast(), size_of_val(&memory) as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetPriorityClass, GetProcessInformation};

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(process: HANDLE, class: i32, information: *mut u32, length: u32, returned: *mut u32) -> i32;
    }

    const LOWEST: (u32, u32, u32) = (IDLE_PRIORITY_CLASS, IO_PRIORITY_VERY_LOW, MEMORY_PRIORITY_VERY_LOW);

    /// The CPU, I/O and memory priority of this process.
    fn priorities() -> (u32, u32, u32) {
        let mut io = u32::MAX;
        let mut memory = MEMORY_PRIORITY_INFORMATION { MemoryPriority: u32::MAX };
        unsafe {
            let me = GetCurrentProcess();
            NtQueryInformationProcess(me, PROCESS_IO_PRIORITY, &mut io, 4, std::ptr::null_mut());
            GetProcessInformation(me, ProcessMemoryPriority, (&raw mut memory).cast(), size_of_val(&memory) as u32);
            (GetPriorityClass(me), io, memory.MemoryPriority)
        }
    }

    /// Whether the process gets to keep 64 MB in use.
    fn has_room() -> bool {
        let mut block = vec![0u8; 64 << 20];
        for page in block.chunks_mut(4096) {
            page[0] = 1;
        }
        let mut counters = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        std::hint::black_box(&block);
        counters.WorkingSetSize > 60 << 20
    }

    #[test]
    fn the_priority_is_the_lowest_with_and_without_a_window() {
        window_open(true);
        assert_eq!(*mode(), Mode::Normal, "nothing changes before lower()");
        lower();
        assert_eq!((priorities(), has_room()), (LOWEST, false));
        window_open(true);
        assert_eq!((priorities(), has_room()), (LOWEST, true), "room for the window at the same priorities");
        let started = normal(|| {
            window_open(false); // the window closes while a program starts
            window_open(true);
            set(Mode::Normal);
            priorities()
        });
        assert_eq!(started, (NORMAL_PRIORITY_CLASS, IO_PRIORITY_NORMAL, MEMORY_PRIORITY_NORMAL));
        assert_eq!((priorities(), has_room()), (LOWEST, true));
        window_open(false);
        assert_eq!((priorities(), has_room()), (LOWEST, false));
        assert_eq!((normal(priorities), priorities()), (started, LOWEST));
        // The other tests go on as they began.
        *mode() = Mode::Normal;
        set(Mode::Normal);
    }
}
