//! Disk Monitor is a background program: it runs at the lowest CPU, I/O and memory priority
//! (Windows background mode), so it never competes with a game or whatever else is in front.
//! Programs it starts inherit that (CHKDSK, its own helpers, a silent update: fine); anything the
//! user sees (Explorer, a browser, Event Viewer) starts through [`normal`] so it runs normally.

use std::sync::Mutex;

use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_MODE_BACKGROUND_END, SetPriorityClass,
};

static LOWERED: Mutex<bool> = Mutex::new(false);

/// Lowest CPU, I/O and memory priority for the rest of this process and what it starts.
pub fn lower() {
    let mut lowered = LOWERED.lock().unwrap_or_else(|e| e.into_inner());
    set(true);
    *lowered = true;
}

/// Runs `start`, which starts a program the user sees, at normal priority so that program
/// doesn't inherit ours; back to lowest after.
pub fn normal<T>(start: impl FnOnce() -> T) -> T {
    let lowered = LOWERED.lock().unwrap_or_else(|e| e.into_inner());
    if !*lowered {
        return start();
    }
    set(false);
    let result = start();
    set(true);
    drop(lowered);
    result
}

fn set(low: bool) {
    // A failed call leaves the priority as it was.
    unsafe {
        let me = GetCurrentProcess();
        if low {
            SetPriorityClass(me, PROCESS_MODE_BACKGROUND_BEGIN); // I/O and memory: very low
            SetPriorityClass(me, IDLE_PRIORITY_CLASS);
        } else {
            SetPriorityClass(me, PROCESS_MODE_BACKGROUND_END);
            SetPriorityClass(me, NORMAL_PRIORITY_CLASS);
        }
    }
}
