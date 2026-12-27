//! Disk Monitor: real-time disk error monitoring for Windows. The Rust build of the app, replacing
//! the C# one in place: same executable name, data, command line and update channel.

#![windows_subsystem = "windows"]

mod app;
mod diag;
mod kit;
mod pages;
mod shell;
mod ui;

use dm_core::chkdsk::{helper, task};
use dm_core::notify::shell as shell_registration;
use dm_core::settings::AppSettings;
use dm_core::{cli, errlog, priority, startup};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

fn main() {
    // A background program, helpers included: lowest CPU, I/O and memory priority.
    priority::lower();
    let args: Vec<String> = std::env::args().skip(1).collect();
    install_panic_hook();
    let code = run(&args);
    let _ = std::io::Write::flush(&mut std::io::stdout());
    // Everything worth keeping is saved. A normal exit would run the UI thread's thread-local
    // destructors while Windows unloads the process, after COM and GDI+ have shut down: releasing the
    // toast notifier, pens, paths and fonts then can crash (seen in combase.dll).
    unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    std::process::exit(code); // not reached: a process can always end itself
}

/// A panic is a bug: record it and exit (the build aborts on panic).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        errlog::write("Panic", &info.to_string());
    }));
}

fn run(args: &[String]) -> i32 {
    // 1. Helper modes.
    if cli::has(args, "--self-check") {
        return dm_core::selfcheck::run(args);
    }
    if cli::has(args, helper::HELPER_SWITCH) {
        return helper::run(args);
    }
    if cli::has(args, task::OPERATION_SWITCH) {
        return task::run_elevated_operation(args);
    }

    // 2. Tool modes.
    if let Some(path) = cli::value(args, "--make-icon") {
        ui::gdip::startup();
        let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
        return if ui::icon_art::save_ico(&path).is_ok() { 0 } else { 1 };
    }
    if cli::has(args, diag::SWITCH) {
        return diag::run(args);
    }
    if cli::has(args, "--register-startup") {
        return if startup::set_enabled(true, AppSettings::load().start_minimized) { 0 } else { 1 };
    }
    if cli::has(args, "--unregister-startup") {
        startup::set_enabled(false, false);
        return 0;
    }
    if cli::has(args, "--unregister-shell") {
        shell_registration::remove();
        return 0;
    }
    // 3. Normal mode.
    app::run(args)
}
