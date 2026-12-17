//! Disk Monitor: real-time disk error monitoring for Windows. The Rust build of the app, replacing
//! the C# one in place: same executable name, data, command line and update channel.

#![windows_subsystem = "windows"]

fn main() {
    dm_core::priority::lower();
    std::process::exit(0);
}
