//! CHKDSK: running it (elevated, through a helper), reading its progress, and proactive scans.

pub mod helper;
pub mod proactive;
pub mod progress;
pub mod runner;
pub mod service;
pub mod task;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type CancelCallback = Box<dyn FnOnce() + Send>;

/// A cancellation flag that also runs registered callbacks once (C#'s CancellationToken).
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Mutex<Vec<CancelCallback>>)>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if self.0.0.swap(true, Ordering::AcqRel) {
            return;
        }
        let callbacks = std::mem::take(&mut *self.0.1.lock().unwrap_or_else(|e| e.into_inner()));
        for callback in callbacks {
            callback();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.0.load(Ordering::Acquire)
    }

    /// Runs `callback` on cancellation, or now if already cancelled.
    pub fn register(&self, callback: impl FnOnce() + Send + 'static) {
        let mut callbacks = self.0.1.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            drop(callbacks);
            callback();
        } else {
            callbacks.push(Box::new(callback));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChkdskMode {
    /// Read-only check. On NTFS this is the online scan, which never takes the volume offline.
    #[default]
    Scan,
    /// Repairs only the problems a previous scan recorded. NTFS only.
    SpotFix,
    /// Full file system repair (chkdsk /f).
    Fix,
    /// Full repair plus a surface scan for bad sectors (chkdsk /r).
    FixAndRecover,
}

impl ChkdskMode {
    pub fn is_read_only(self) -> bool {
        self == ChkdskMode::Scan
    }

    pub const ALL: [ChkdskMode; 4] = [ChkdskMode::Scan, ChkdskMode::SpotFix, ChkdskMode::Fix, ChkdskMode::FixAndRecover];

    /// The C# enum name, as stored in state.json and sent over the helper pipe.
    pub fn name(self) -> &'static str {
        match self {
            ChkdskMode::Scan => "Scan",
            ChkdskMode::SpotFix => "SpotFix",
            ChkdskMode::Fix => "Fix",
            ChkdskMode::FixAndRecover => "FixAndRecover",
        }
    }

    pub fn from_name(text: &str) -> Option<ChkdskMode> {
        Self::ALL.into_iter().find(|mode| mode.name().eq_ignore_ascii_case(text.trim()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChkdskOutcome {
    /// No problems: a clean scan, or a repair that found nothing to fix.
    #[default]
    Clean,
    /// A read-only scan found problems that a repair can fix.
    Problems,
    /// A repair found errors and fixed them.
    Fixed,
    /// The volume was in use, so the work runs at the next restart.
    Scheduled,
    Cancelled,
    /// The administrator prompt was declined; nothing ran.
    Declined,
    /// CHKDSK could not run, or could not finish.
    Failed,
}

impl ChkdskOutcome {
    /// Nothing is left to do: no problems, or all of them fixed.
    pub fn is_good(self) -> bool {
        matches!(self, ChkdskOutcome::Clean | ChkdskOutcome::Fixed)
    }

    pub const ALL: [ChkdskOutcome; 7] = [
        ChkdskOutcome::Clean,
        ChkdskOutcome::Problems,
        ChkdskOutcome::Fixed,
        ChkdskOutcome::Scheduled,
        ChkdskOutcome::Cancelled,
        ChkdskOutcome::Declined,
        ChkdskOutcome::Failed,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ChkdskOutcome::Clean => "Clean",
            ChkdskOutcome::Problems => "Problems",
            ChkdskOutcome::Fixed => "Fixed",
            ChkdskOutcome::Scheduled => "Scheduled",
            ChkdskOutcome::Cancelled => "Cancelled",
            ChkdskOutcome::Declined => "Declined",
            ChkdskOutcome::Failed => "Failed",
        }
    }

    pub fn from_name(text: &str) -> Option<ChkdskOutcome> {
        Self::ALL.into_iter().find(|outcome| outcome.name().eq_ignore_ascii_case(text.trim()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ScanTrigger {
    #[default]
    User,
    FileSystemError,
    Routine,
}
