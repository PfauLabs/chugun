use std::ffi::OsString;
use std::io;
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;
use std::time::Duration;

use chugun_action::coord::slot_count;
use chugun_action::log::{Event, Log};
use chugun_action::run::in_background;
use chugun_action::services::store_root;
use chugun_store::os;

use crate::load;
use crate::plan::{Kind, cargo_args};
use crate::state::{Dir, claim_runner_slot, disk_cap_bytes, evict};

const POLL: Duration = Duration::from_millis(200);
const WATCH_EVERY: u32 = 10;

pub fn enabled() -> bool {
    std::env::var("CHUGUN_SPECULATE").map_or(true, |v| v != "off")
}

/// Runs the kinds one after another in a private target directory, at background priority.
/// A skip is not an error: the agent's own call does the work then.
pub fn run(kinds: &[Kind], user: &[OsString]) -> ExitCode {
    let Ok(store) = store_root() else {
        return ExitCode::SUCCESS;
    };
    let log = Log::new(Some(&store));
    let skip = |why: &str| {
        log.event(Event::SpecSkip, "-", &why);
        ExitCode::SUCCESS
    };
    if !enabled() {
        return skip("off");
    }
    let Ok(cwd) = std::env::current_dir().and_then(os::canonical) else {
        return skip("no-cwd");
    };
    let Ok(dir) = Dir::open(&store, &cwd) else {
        return skip("no-state");
    };
    #[cfg(windows)]
    let job = match dir.job_name().and_then(|name| os::Job::enter(&name)) {
        Ok(job) => job,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return skip("run-live"),
        Err(e) => return skip(&format!("job: {e}")),
    };
    let Ok(Some(lock)) = dir.claim() else {
        return skip("run-live");
    };
    if slot_count() < 2 {
        return skip("one-slot");
    }
    let Ok(Some(_runner)) = claim_runner_slot(&store, 2) else {
        return skip("runners-busy");
    };
    let limit = load::limit();
    if !load::may_start(limit) {
        return skip("load");
    }
    // Best effort: the time only orders the eviction of private directories.
    let _ = lock.set_modified(std::time::SystemTime::now());
    evict(&store, &dir.path, disk_cap_bytes());
    if let Err(e) = in_background() {
        return skip(&format!("priority: {e}"));
    }
    for kind in kinds {
        let verdict = run_kind(&dir, *kind, user, limit).unwrap_or_else(|e| format!("error: {e}"));
        log.event(Event::SpecRun, kind.name(), &format_args!("{verdict}"));
        if verdict != "exit=0" {
            #[cfg(windows)]
            if verdict == "overloaded"
                && let Err(e) = job.terminate()
            {
                log.event(
                    Event::Degraded,
                    "-",
                    &format_args!("cannot end the job: {e}"),
                );
            }
            break;
        }
    }
    if let Err(e) = dir.forget_pids() {
        return skip(&format!("pids: {e}"));
    }
    ExitCode::SUCCESS
}

/// On Unix a cancel finds the processes by the pid file, so no Cargo starts before the file names
/// the runner.
fn run_kind(dir: &Dir, kind: Kind, user: &[OsString], limit: f64) -> io::Result<String> {
    dir.write_pids(std::process::id(), None)?;
    let chugun = std::env::current_exe()?;
    let mut cmd = Command::new("cargo");
    cmd.args(cargo_args(kind, user))
        .env("RUSTC_WRAPPER", chugun)
        .env("CARGO_TARGET_DIR", dir.target(kind.name()))
        .env("CARGO_INCREMENTAL", "0")
        .env("CHUGUN_SPECULATIVE", "1")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = os::detach(&mut cmd).spawn()?;
    if let Err(e) = dir.write_pids(std::process::id(), Some(child.id())) {
        stop(&mut child);
        return Err(e);
    }
    let verdict = wait(&mut child, limit);
    dir.write_pids(std::process::id(), None)?;
    Ok(verdict)
}

fn stop(child: &mut Child) {
    os::end_group(i32::try_from(child.id()).unwrap_or(0));
    // Harmless: the child has ended, and the call only reaps it.
    let _ = child.wait();
}

fn wait(child: &mut Child, limit: f64) -> String {
    let mut ticks = 0u32;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |c| format!("exit={c}"));
            }
            Ok(None) => {}
            Err(_) => return "wait-error".to_owned(),
        }
        ticks += 1;
        if ticks.is_multiple_of(WATCH_EVERY) && load::overloaded(limit) {
            stop(child);
            return "overloaded".to_owned();
        }
        thread::sleep(POLL);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::os::windows::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use chugun_store::os;

    use crate::state::Dir;

    const MODE: &str = "CHUGUN_TEST_JOB_MODE";
    const STORE: &str = "CHUGUN_TEST_JOB_STORE";
    const LEFT: &str = "left";
    const ENTERED: &str = "entered";

    fn leave_an_orphan(store: &Path) {
        let dir = Dir::open(store, store).unwrap();
        let _job = os::Job::enter(&dir.job_name().unwrap()).unwrap();
        let parent = Command::new("cmd")
            .raw_arg("/c start /b ping -n 5 127.0.0.1")
            .status()
            .unwrap();
        assert!(parent.success());
        println!("{LEFT}");
    }

    fn enter_after_the_orphan(store: &Path) {
        let dir = Dir::open(store, store).unwrap();
        os::Job::enter(&dir.job_name().unwrap()).unwrap();
        println!("{ENTERED}");
    }

    fn helper(mode: &str, store: &Path) -> Command {
        let name = std::thread::current().name().unwrap().to_owned();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([&name, "--exact", "--nocapture"])
            .env(MODE, mode)
            .env(STORE, store)
            .stdout(Stdio::piped());
        command
    }

    #[test]
    fn the_leftovers_of_an_ended_run_do_not_block_a_new_run() {
        if let (Some(mode), Some(store)) = (std::env::var_os(MODE), std::env::var_os(STORE)) {
            if mode == LEFT {
                leave_an_orphan(Path::new(&store));
            } else {
                enter_after_the_orphan(Path::new(&store));
            }
            return;
        }
        let store = tempfile::tempdir().unwrap();
        let mut first = helper(LEFT, store.path()).spawn().unwrap();
        let mut output = BufReader::new(first.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains(LEFT) {
            line.clear();
            assert!(output.read_line(&mut line).unwrap() > 0, "no orphan");
        }
        assert!(first.wait().unwrap().success());

        let second = helper(ENTERED, store.path()).output().unwrap();
        assert!(
            String::from_utf8_lossy(&second.stdout).contains(ENTERED),
            "{}",
            String::from_utf8_lossy(&second.stdout)
        );
    }
}
