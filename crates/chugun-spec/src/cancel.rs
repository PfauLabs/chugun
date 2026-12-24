use std::fs;
use std::path::Path;

use chugun_action::log::{Event, Log};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

use crate::state::Dir;

pub fn kill_group(group: i32) {
    if let Some(pid) = Pid::from_raw(group) {
        // Harmless: the group has already ended.
        let _ = kill_process_group(pid, Signal::TERM);
    }
}

/// Stops the live pre-runs: the Cargo process group first, then the runner. A pre-run is live
/// only while its runner holds the run lock, and the pid file is valid only then. The runner
/// ends before it could start the next kind, and a process that dies publishes nothing.
///
/// Each signal follows a fresh check of the lock. A pid could name a new process only if the
/// runner ended and the system reused its pid between that check and the signal. The runner
/// leads its own process group and Cargo leads another, so a group id stays reserved while
/// any member lives.
/// Returns the number of runs that it stopped.
pub fn cancel(store: &Path, only: Option<&Dir>) -> usize {
    let log = Log::new(Some(store));
    let dirs: Vec<Dir> = match only {
        Some(dir) => vec![Dir {
            path: dir.path.clone(),
        }],
        None => fs::read_dir(store.join("spec")).map_or_else(
            |_| Vec::new(),
            |d| {
                d.flatten()
                    .filter(|e| e.path().join("lock").exists())
                    .map(|e| Dir { path: e.path() })
                    .collect()
            },
        ),
    };
    let mut stopped = 0;
    for dir in dirs.iter().filter(|d| d.live()) {
        let (runner, group) = match dir.pids() {
            Ok(pids) => pids,
            Err(e) => {
                log.event(Event::SpecCancel, "-", &format_args!("failed: {e}"));
                continue;
            }
        };
        if let Some(group) = group
            && dir.live()
        {
            kill_group(group);
        }
        if let Some(pid) = runner.and_then(Pid::from_raw)
            && dir.live()
        {
            // Harmless: the runner has already ended.
            let _ = kill_process(pid, Signal::TERM);
        }
        log.event(Event::SpecCancel, "-", &dir.path.display());
        stopped += 1;
    }
    stopped
}
