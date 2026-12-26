use std::fs;
use std::io;
use std::path::Path;

use chugun_action::log::{Event, Log};
use chugun_store::os;

use crate::state::Dir;

/// Stops the live pre-runs: on Unix the Cargo process group first, then the runner, and on Windows
/// the job that holds both. A pre-run is live only while its runner holds the run lock, and the
/// pid file is valid only then. The runner ends before it could start the next kind, and a process
/// that dies publishes nothing.
///
/// Each signal follows a fresh check of the lock. On Unix, a pid could name a new process only if
/// the runner ended and the system reused its pid between that check and the signal. The runner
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
        if let Err(e) = end(dir) {
            log.event(Event::SpecCancel, "-", &format_args!("failed: {e}"));
            continue;
        }
        log.event(Event::SpecCancel, "-", &dir.path.display());
        stopped += 1;
    }
    stopped
}

#[cfg(unix)]
fn end(dir: &Dir) -> io::Result<()> {
    let (runner, group) = dir.pids()?;
    if let Some(group) = group
        && dir.live()
    {
        os::end_group(group);
    }
    if let Some(pid) = runner
        && dir.live()
    {
        os::end_process(pid);
    }
    Ok(())
}

#[cfg(windows)]
fn end(dir: &Dir) -> io::Result<()> {
    let job = os::Job::open(&dir.job_name()?)?;
    if dir.live() {
        job.terminate()?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::os::windows::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use chugun_store::os;

    use super::cancel;
    use crate::state::Dir;

    const RUNNER_STORE: &str = "CHUGUN_TEST_RUNNER_STORE";
    const ORPHANED: &str = "orphaned";

    fn run_until_cancelled(store: &Path) {
        let dir = Dir::open(store, store).unwrap();
        let _job = os::Job::enter(&dir.job_name().unwrap()).unwrap();
        let _lock = dir.claim().unwrap().unwrap();
        let parent = Command::new("cmd")
            .raw_arg("/c start /b ping -n 60 127.0.0.1")
            .status()
            .unwrap();
        assert!(parent.success());
        println!("{ORPHANED}");
        thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn cancel_kills_a_grandchild_whose_parent_has_exited() {
        if let Some(store) = std::env::var_os(RUNNER_STORE) {
            run_until_cancelled(Path::new(&store));
            return;
        }
        let store = tempfile::tempdir().unwrap();
        let name = thread::current().name().unwrap().to_owned();
        let mut runner = Command::new(std::env::current_exe().unwrap())
            .args([&name, "--exact", "--nocapture"])
            .env(RUNNER_STORE, store.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(runner.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains(ORPHANED) {
            line.clear();
            assert!(output.read_line(&mut line).unwrap() > 0, "no orphan");
        }
        let dir = Dir::open(store.path(), store.path()).unwrap();

        let start = Instant::now();
        assert_eq!(cancel(store.path(), Some(&dir)), 1);
        output.read_to_end(&mut Vec::new()).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "a process still holds the pipe"
        );
        assert!(!runner.wait().unwrap().success());
        assert_eq!(cancel(store.path(), Some(&dir)), 0);
    }

    #[test]
    fn a_live_run_without_a_job_is_logged_and_not_counted() {
        let store = tempfile::tempdir().unwrap();
        let dir = Dir::open(store.path(), store.path()).unwrap();
        let _lock = dir.claim().unwrap().unwrap();

        assert_eq!(cancel(store.path(), None), 0);
        let log = std::fs::read_to_string(store.path().join("chugun.log")).unwrap();
        assert!(log.contains("failed: "), "{log}");
    }

    #[test]
    fn each_spelling_of_a_directory_gives_one_job_name() {
        let store = tempfile::tempdir().unwrap();
        let dir = Dir::open(store.path(), store.path()).unwrap();
        let shouted = Dir {
            path: dir.path.to_str().unwrap().to_uppercase().into(),
        };
        let other = Dir::open(store.path(), &dir.path).unwrap();
        assert_eq!(dir.job_name().unwrap(), shouted.job_name().unwrap());
        assert_ne!(dir.job_name().unwrap(), other.job_name().unwrap());
    }
}
