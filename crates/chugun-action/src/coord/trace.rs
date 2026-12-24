//! An optional event log of the coordinator steps. `verification/tla/trace.sh` checks a log
//! against the model `verification/tla/Coordinator.tla`. Without `CHUGUN_TRACE` no step writes.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::process;
use std::sync::OnceLock;

static TRACE: OnceLock<Option<File>> = OnceLock::new();

/// Appends `<pid> <event>` to the file that `CHUGUN_TRACE` names, with one write call. A step
/// reports itself after it took effect, so the line of another process can come between
/// the two. Without `CHUGUN_TRACE` the event is never formatted.
pub fn event(event: fmt::Arguments<'_>) {
    let Some(mut file) = TRACE.get_or_init(open).as_ref() else {
        return;
    };
    let line = format!("{} {event}\n", process::id());
    // Best effort: the trace is a test aid, and a lost line only fails the trace check.
    let _ = file.write_all(line.as_bytes());
}

fn open() -> Option<File> {
    let path = std::env::var_os("CHUGUN_TRACE")?;
    OpenOptions::new().create(true).append(true).open(path).ok()
}
