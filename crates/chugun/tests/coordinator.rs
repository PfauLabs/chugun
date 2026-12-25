use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use chugun_action::coord::Coord;
use chugun_action::coord::stats::Stats;
use tempfile::TempDir;

const SHIM: &str = r#"#!/bin/bash
case " $* " in *" --crate-name "*) ;; *) exec "$SHIM_REAL" "$@";; esac
echo $$ >> "$SHIM_DIR/started"
mkdir "$SHIM_DIR/running.$$"
ls "$SHIM_DIR" | grep -c '^running\.' >> "$SHIM_DIR/concurrency"
echo "start $$" >> "$SHIM_DIR/events"
sleep "${SHIM_SLEEP:-0.3}" <&-
if [ -n "$SHIM_FAIL_ONCE" ] && mkdir "$SHIM_DIR/failed" 2>/dev/null; then
  rmdir "$SHIM_DIR/running.$$"
  echo "error: injected failure" >&2
  exit 1
fi
"$SHIM_REAL" "$@"
code=$?
echo "end $$" >> "$SHIM_DIR/events"
rmdir "$SHIM_DIR/running.$$"
exit $code
"#;

struct Env {
    dir: TempDir,
    real: PathBuf,
    outs: AtomicUsize,
    trace: PathBuf,
}

/// With `CHUGUN_TRACE_DIR` set, every wrapper of a test appends its coordinator steps to
/// `<dir>/<test name>.log`. `verification/tla/trace.sh` checks the logs against the model.
fn trace_log() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("CHUGUN_TRACE_DIR")?);
    let test = thread::current().name()?.rsplit("::").next()?.to_owned();
    fs::create_dir_all(&dir).unwrap();
    let log = dir.join(format!("{test}.log"));
    let _ = fs::remove_file(&log);
    Some(log)
}

impl Env {
    fn new() -> Self {
        let out = Command::new("rustup")
            .args(["which", "rustc"])
            .output()
            .expect("rustup");
        let real = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let dir = TempDir::new().unwrap();
        for sub in ["work", "shim", "state"] {
            fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let shim = dir.path().join("shim/rustc");
        fs::write(&shim, SHIM).unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            trace: trace_log().unwrap_or_else(|| dir.path().join("trace.log")),
            dir,
            real,
            outs: AtomicUsize::new(0),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(rel)
    }

    fn store(&self) -> PathBuf {
        self.path("store")
    }

    fn state_lines(&self, file: &str) -> Vec<String> {
        fs::read_to_string(self.path("state").join(file))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn wait_for_compile_start(&self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.state_lines("started").len() < count {
            assert!(Instant::now() < deadline, "compile did not start");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until `count` wrappers have asked for their key.
    fn wait_for_interest(&self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let asked = || {
            let log = fs::read_to_string(&self.trace).unwrap_or_default();
            log.lines().filter(|l| l.ends_with(" interest")).count()
        };
        while asked() < count {
            assert!(Instant::now() < deadline, "the wrappers did not start");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn next_out(&self) -> usize {
        self.outs.fetch_add(1, Ordering::Relaxed)
    }

    fn spawn(&self, crate_name: &str, vars: &[(&str, &str)]) -> Child {
        let source = self.path("work").join(format!("{crate_name}.rs"));
        // A write while another process compiles the file would stop the publish of that process.
        if !source.exists() {
            fs::write(&source, "pub fn f() -> u32 { 1 }\n").unwrap();
        }
        let out = self
            .path("work/out")
            .join(format!("{crate_name}-{}", self.next_out()));
        fs::create_dir_all(&out).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chugun"));
        cmd.arg(self.path("shim/rustc"))
            .current_dir(self.path("work"))
            .env_clear()
            .env("HOME", self.path("work"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("CHUGUN_STORE", self.store())
            .env("CHUGUN_STRICT", "1")
            .env("CHUGUN_LOG", "off")
            .env("CHUGUN_MIN_FREE_MB", "0")
            .env("SHIM_REAL", &self.real)
            .env("SHIM_DIR", self.path("state"))
            .args(["--crate-name", crate_name, "--edition=2021"])
            .arg(&source)
            .args(["--error-format=json", "--crate-type", "lib"])
            .args(["--emit=dep-info,metadata,link", "-C"])
            .arg(format!("metadata={crate_name}"))
            .arg("-C")
            .arg(format!("extra-filename=-{crate_name}"))
            .arg("--out-dir")
            .arg(&out)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.envs(vars.iter().copied());
        cmd.env("CHUGUN_TRACE", &self.trace);
        cmd.spawn().unwrap()
    }
}

fn exit_code(mut child: Child) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("wrapper did not finish");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn kill_pid(pid: &str) {
    Command::new("kill").args(["-9", pid]).status().unwrap();
}

fn totals(store: &Path) -> chugun_action::coord::stats::Totals {
    Stats::new(store).totals().unwrap()
}

#[test]
fn sixteen_processes_on_one_key_compile_once() {
    let env = Env::new();
    let children: Vec<_> = (0..16)
        .map(|_| env.spawn("one", &[("CHUGUN_SLOTS", "4"), ("SHIM_SLEEP", "0.5")]))
        .collect();
    for child in children {
        assert_eq!(exit_code(child), Some(0));
    }
    assert_eq!(env.state_lines("started").len(), 1);
    let totals = totals(&env.store());
    assert_eq!(totals.counts["miss"], 1);
    assert_eq!(totals.counts["hit"], 15);
    assert!(totals.counts["flight-wait"] >= 1);
}

#[test]
fn killed_holder_does_not_block_the_waiter() {
    let env = Env::new();
    let holder = env.spawn("one", &[("SHIM_SLEEP", "30")]);
    env.wait_for_compile_start(1);
    let waiter = env.spawn("one", &[("SHIM_SLEEP", "0.1")]);
    env.wait_for_interest(2);
    let mut holder = holder;
    holder.kill().unwrap();
    holder.wait().unwrap();
    kill_pid(&env.state_lines("started")[0]);
    assert_eq!(exit_code(waiter), Some(0));
    assert_eq!(env.state_lines("started").len(), 2);
    let leases = Coord::open(&env.store()).unwrap().scan_leases().unwrap();
    assert_eq!((leases.live, leases.reaped), (0, 1));
}

#[test]
fn failure_of_the_owner_is_not_replayed_to_the_waiter() {
    let env = Env::new();
    let vars = [("SHIM_SLEEP", "1"), ("SHIM_FAIL_ONCE", "1")];
    let owner = env.spawn("one", &vars);
    env.wait_for_compile_start(1);
    let waiter = env.spawn("one", &vars);
    assert_eq!(exit_code(owner), Some(1));
    assert_eq!(exit_code(waiter), Some(0));
    assert_eq!(env.state_lines("started").len(), 2);
    assert!(env.path("work/out/one-1/libone-one.rlib").exists());
}

#[test]
fn slots_cap_concurrent_compiles() {
    let env = Env::new();
    let children: Vec<_> = (0..6)
        .map(|i| {
            env.spawn(
                &format!("unit{i}"),
                &[("CHUGUN_SLOTS", "2"), ("SHIM_SLEEP", "0.6")],
            )
        })
        .collect();
    for child in children {
        assert_eq!(exit_code(child), Some(0));
    }
    let peak = env
        .state_lines("concurrency")
        .iter()
        .map(|l| l.trim().parse::<usize>().unwrap())
        .max();
    assert_eq!(peak, Some(2));
    assert!(totals(&env.store()).counts["slot-wait"] >= 1);
}

#[test]
fn status_prints_counters() {
    let env = Env::new();
    assert_eq!(
        exit_code(env.spawn("one", &[("CHUGUN_SLOTS", "3")])),
        Some(0)
    );
    assert_eq!(exit_code(env.spawn("one", &[])), Some(0));
    let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .arg("status")
        .env("CHUGUN_STORE", env.store())
        .env("CHUGUN_SLOTS", "3")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("hits 1\n"), "{text}");
    assert!(text.contains("misses 1\n"), "{text}");
    assert!(text.contains("slots busy 0 of 3\n"), "{text}");
}

#[test]
fn compile_waits_for_the_orphan_of_a_killed_owner() {
    let env = Env::new();
    let mut owner = env.spawn("one", &[("SHIM_SLEEP", "2")]);
    env.wait_for_compile_start(1);
    owner.kill().unwrap();
    owner.wait().unwrap();
    let successor = env.spawn("one", &[("SHIM_SLEEP", "0.1")]);
    assert_eq!(exit_code(successor), Some(0));
    let events: Vec<String> = env
        .state_lines("events")
        .iter()
        .map(|l| l.split(' ').next().unwrap().to_owned())
        .collect();
    assert_eq!(events, ["start", "end", "start", "end"]);
    assert_eq!(exit_code(env.spawn("one", &[])), Some(0));
    let built = fs::read(env.path("work/out/one-1/libone-one.rlib")).unwrap();
    let delivered = fs::read(env.path("work/out/one-2/libone-one.rlib")).unwrap();
    assert_eq!(built, delivered);
    assert_eq!(totals(&env.store()).counts["orphan-wait"], 1);
}

#[test]
fn orphan_of_a_killed_wrapper_keeps_its_slot() {
    let env = Env::new();
    let mut owner = env.spawn("one", &[("CHUGUN_SLOTS", "1"), ("SHIM_SLEEP", "1.5")]);
    env.wait_for_compile_start(1);
    owner.kill().unwrap();
    owner.wait().unwrap();
    let successor = env.spawn("two", &[("CHUGUN_SLOTS", "1"), ("SHIM_SLEEP", "0.1")]);
    assert_eq!(exit_code(successor), Some(0));
    let events: Vec<String> = env
        .state_lines("events")
        .iter()
        .map(|l| l.split(' ').next().unwrap().to_owned())
        .collect();
    assert_eq!(events, ["start", "end", "start", "end"]);
}
