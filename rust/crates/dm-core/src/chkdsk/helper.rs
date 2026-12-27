//! The elevated side of a CHKDSK run. The unelevated app starts this process (through UAC or the
//! scan task), and it streams chkdsk's output back over a named pipe the app is listening on.
//!
//! Wire format, one message per line (the C# app's):
//!   app to helper   JOB|volume|perf    (task launches only)   CANCEL
//!   helper to app   S|command line     O|output line     P|percent|progress text
//!                   X|exit code        E|error message

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::runner::{self, RunError};
use super::{Cancel, ChkdskMode};
use crate::ipc::{LineReader, OverlappedPipe};
use crate::{cli, elevation, errlog, strings};

pub const HELPER_SWITCH: &str = "--chkdsk-helper";
/// Names a development instance's pipe (never used by the installed app or its scan task).
pub const INSTANCE_SWITCH: &str = "--instance";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ACCESS_DENIED: i32 = 5;
const INVALID_PARAMETER: i32 = 87;

pub fn pipe_name(sid: &str, instance: Option<&str>) -> String {
    match instance {
        Some(name) => format!(r"\\.\pipe\DiskMonitor.Chkdsk.{sid}.dev-{name}"),
        None => format!(r"\\.\pipe\DiskMonitor.Chkdsk.{sid}"),
    }
}

fn parse_mode(text: Option<&str>) -> Option<ChkdskMode> {
    let text = text?.trim();
    ChkdskMode::from_name(text).or_else(|| text.parse::<usize>().ok().and_then(|i| ChkdskMode::ALL.get(i).copied()))
}

/// Process entry point. Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    if !elevation::is_elevated() {
        return ACCESS_DENIED;
    }
    let Some(sid) = cli::value(args, "--sid").filter(|sid| elevation::is_valid_sid(sid)) else {
        return INVALID_PARAMETER;
    };
    let instance = cli::value(args, INSTANCE_SWITCH).filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    let from_task = cli::has(args, "--task");
    let Some(pipe) = OverlappedPipe::open_client(&pipe_name(sid, instance), CONNECT_TIMEOUT, None) else {
        errlog::write("Scan helper", "could not connect to the app");
        return 1;
    };
    let pipe = Arc::new(pipe);
    // False once a message could not be delivered: the app is gone, or it hangs. A repair goes on
    // without it and must not wait half a minute with every further line.
    let listening = Mutex::new(true);
    let send = |line: &str| -> bool {
        let mut listening = listening.lock().unwrap_or_else(|e| e.into_inner());
        let text = format!("{}\r\n", line.replace("\r\n", " ").replace(['\r', '\n'], " "));
        *listening = *listening && pipe.write(text.as_bytes(), 30_000);
        *listening
    };

    let (volume, mode, more_resources, reader) = if from_task {
        // The task's command line is fixed, so the request arrives over the pipe. Whoever owns the
        // pipe is unverified: accept the read-only scan and nothing else.
        let mut reader = LineReader::new(&pipe);
        let job = reader.next_line(CONNECT_TIMEOUT.as_millis() as u32).unwrap_or_default();
        let parts: Vec<&str> = job.split('|').collect();
        if parts.len() < 3 || parts[0] != "JOB" {
            send(&format!("E|{}", strings::ERROR_REQUEST_NOT_UNDERSTOOD));
            return INVALID_PARAMETER;
        }
        (runner::normalize_volume(Some(parts[1])), ChkdskMode::Scan, parts[2] == "1", Some(reader))
    } else {
        // Launched through UAC: the request is the command line the user approved.
        let Some(mode) = parse_mode(cli::value(args, "--mode")) else {
            send(&format!("E|{}", strings::ERROR_CHECK_NOT_SUPPORTED));
            return INVALID_PARAMETER;
        };
        (runner::normalize_volume(cli::value(args, "--volume")), mode, cli::has(args, "--perf"), None)
    };
    let Some(volume) = volume else {
        send(&format!("E|{}", strings::ERROR_NOT_DRIVE_LETTER));
        return INVALID_PARAMETER;
    };
    drop(reader);

    // The app asks to stop by sending CANCEL, or by going away (end of stream). Only a read-only scan
    // stops then (runner::run_child).
    let cancel = Cancel::new();
    {
        let pipe = pipe.clone();
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let mut reader = LineReader::new(&pipe);
            while let Some(line) = reader.next_line(u32::MAX) {
                if line == "CANCEL" {
                    break;
                }
            }
            cancel.cancel();
        });
    }

    let result = runner::run(
        &volume,
        mode,
        more_resources,
        &|command_line| {
            send(&format!("S|{command_line}"));
        },
        &|line| {
            send(&format!("O|{line}"));
        },
        &|text| {
            send(&format!("P||{text}"));
        },
        &cancel,
    );
    match result {
        Ok(exit_code) => {
            send(&format!("X|{exit_code}"));
            0
        }
        Err(RunError::Cancelled) => {
            send(&format!("E|{}", strings::ERROR_CANCELLED));
            1
        }
        Err(RunError::Failed(message) | RunError::NoHelper(message)) => {
            send(&format!("E|{message}"));
            1
        }
        Err(RunError::Declined) => 1, // the prompt is the app's side of the run
    }
}
