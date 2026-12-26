use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use chugun_store::os;
use tempfile::TempDir;

const NEEDLESS_RETURN: &str = "pub fn a() -> u32 {\n    return 1;\n}\n";

struct Ws {
    _dir: TempDir,
    root: PathBuf,
    store: PathBuf,
    incremental: &'static str,
}

fn workspace(build_script: Option<&str>) -> Ws {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let root = base.join("ws");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), NEEDLESS_RETURN).unwrap();
    if let Some(script) = build_script {
        fs::write(root.join("build.rs"), script).unwrap();
    }
    let lock = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(lock.success());
    Ws {
        store: base.join("store"),
        root,
        incremental: "1",
        _dir: dir,
    }
}

fn chugun(ws: &Ws, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chugun"));
    cmd.args(args)
        .current_dir(&ws.root)
        .env("CHUGUN_STORE", &ws.store)
        .env("CHUGUN_STRICT", "1")
        .env("CHUGUN_SLOTS", "4")
        .env("CHUGUN_SPEC_LOAD_LIMIT", "100000")
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_INCREMENTAL", ws.incremental)
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_TARGET_DIR");
    cmd
}

fn log(ws: &Ws) -> Vec<String> {
    fs::read_to_string(ws.store.join("chugun.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let mut words = l.splitn(5, ' ').skip(2);
            let event = words.next().unwrap_or("");
            let label = words.next().unwrap_or("").trim_start_matches("label=");
            let detail = words.next().unwrap_or("");
            format!("{event} {label} {detail}")
        })
        .collect()
}

fn count(ws: &Ws, prefix: &str) -> usize {
    log(ws).iter().filter(|l| l.starts_with(prefix)).count()
}

/// A pre-run has a low priority, so on a busy machine it can take minutes.
const PATIENCE: Duration = Duration::from_secs(300);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "timeout: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pids_file(ws: &Ws) -> Option<String> {
    let spec = fs::read_dir(ws.store.join("spec")).ok()?;
    spec.flatten()
        .find_map(|e| fs::read_to_string(e.path().join("pids")).ok())
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap()
        .status
        .success()
}

#[cfg(windows)]
fn alive(pid: i32) -> bool {
    let out = Command::new("tasklist")
        .args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).contains(&format!(",\"{pid}\","))
}

fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_pre_run_builds_in_a_private_directory_and_the_next_call_replays_it() {
    let ws = workspace(None);
    let lock_before = fs::read(ws.root.join("Cargo.lock")).unwrap();
    let out = chugun(&ws, &["spec", "run", "--kinds", "clippy,test-build", "--"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(count(&ws, "spec-run clippy"), 1, "{:?}", log(&ws));
    assert_eq!(count(&ws, "spec-run test-build"), 1, "{:?}", log(&ws));
    assert!(
        log(&ws)
            .iter()
            .any(|l| l.starts_with("spec-run") && l.contains("exit=0"))
    );
    assert!(
        !ws.root.join("target").exists(),
        "the worktree target directory stays unused"
    );
    assert_eq!(fs::read(ws.root.join("Cargo.lock")).unwrap(), lock_before);

    let real = chugun(&ws, &["clippy"])
        .env("CHUGUN_SPECULATE", "off")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&real.stderr);
    assert!(real.status.success(), "{stderr}");
    assert!(stderr.contains("needless_return"), "{stderr}");
    assert!(count(&ws, "hit a") >= 1, "{:?}", log(&ws));
}

/// The next call has to hit, with the same settings as the build of the user.
#[test]
fn a_pre_run_after_an_edit_serves_the_next_call() {
    for incremental in ["0", "1"] {
        let ws = Ws {
            incremental,
            ..workspace(None)
        };
        for value in 1..=3 {
            let source = format!("pub fn a() -> u32 {{\n    return {value};\n}}\n");
            fs::write(ws.root.join("src/lib.rs"), source).unwrap();
            let run = ["spec", "run", "--kinds", "clippy", "--"];
            assert!(chugun(&ws, &run).status().unwrap().success());
            let seen = log(&ws).len();
            let clippy = chugun(&ws, &["clippy"])
                .env("CHUGUN_SPECULATE", "off")
                .status();
            assert!(clippy.unwrap().success());
            let new = log(&ws).split_off(seen);
            let hit = new.iter().any(|line| line.starts_with("hit a"));
            assert!(hit, "incremental {incremental}, edit {value}: {new:?}");
        }
    }
}

#[test]
fn a_check_starts_the_pre_runs_that_follow_it() {
    let ws = workspace(None);
    let out = chugun(&ws, &["check"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_until("both pre-runs ended", || {
        count(&ws, "spec-run test-build") == 1
    });
    assert_eq!(count(&ws, "spec-run clippy"), 1);
    let real = chugun(&ws, &["clippy"])
        .env("CHUGUN_SPECULATE", "off")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&real.stderr).contains("needless_return"));
    assert!(count(&ws, "hit a") >= 1, "{:?}", log(&ws));
}

#[test]
fn cancel_stops_a_running_pre_run_and_it_publishes_nothing() {
    let ws = workspace(Some(
        "fn main() { std::thread::sleep(std::time::Duration::from_secs(1200)); }\n",
    ));
    let mut runner = chugun(&ws, &["spec", "run", "--kinds", "clippy", "--"])
        .spawn()
        .unwrap();
    wait_until("the Cargo child started", || {
        pids_file(&ws).is_some_and(|p| p.lines().count() == 2)
    });
    let group: i32 = pids_file(&ws)
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let cancelled = chugun(&ws, &["spec", "cancel"]).output().unwrap();
    assert!(String::from_utf8_lossy(&cancelled.stdout).contains("stopped 1"));
    wait_until("the runner exited", || runner.try_wait().unwrap().is_some());
    wait_until("the Cargo group ended", || !alive(group));
    reap(&mut runner);
    let again = chugun(&ws, &["spec", "cancel"]).output().unwrap();
    assert!(String::from_utf8_lossy(&again.stdout).contains("stopped 0"));
    assert_eq!(count(&ws, "miss-published a"), 0, "{:?}", log(&ws));
    assert_eq!(count(&ws, "spec-cancel"), 1);
}

#[test]
fn a_busy_machine_skips_the_pre_run() {
    let ws = workspace(None);
    let out = chugun(&ws, &["spec", "run", "--kinds", "clippy", "--"])
        .env("CHUGUN_SPEC_LOAD_LIMIT", "0")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(count(&ws, "spec-skip"), 1, "{:?}", log(&ws));
    assert_eq!(count(&ws, "spec-run"), 0);
    assert!(!ws.store.join("actions").exists());
}
