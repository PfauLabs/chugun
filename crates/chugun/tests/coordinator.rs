use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use chugun_action::coord::Coord;
use chugun_action::coord::stats::Stats;
use chugun_store::os;
use tempfile::TempDir;

/// A program in the place of rustc. It notes when it starts and ends, and it keeps its standard
/// input, as a slow rustc does.
const SHIM: &str = r#"
use std::{env, fs, io::Write, process, thread, time::Duration};
fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let var = |name: &str| env::var(name).unwrap_or_default();
    let real = || process::Command::new(var("SHIM_REAL")).args(&args).status().unwrap();
    if !args.iter().any(|arg| arg == "--crate-name") {
        process::exit(real().code().unwrap_or(1));
    }
    let dir = std::path::PathBuf::from(var("SHIM_DIR"));
    let id = process::id();
    let note = |file: &str, line: String| {
        let mut to = fs::OpenOptions::new().append(true).create(true).open(dir.join(file)).unwrap();
        to.write_all(format!("{line}\n").as_bytes()).unwrap();
    };
    let running = dir.join(format!("running.{id}"));
    note("started", id.to_string());
    fs::create_dir(&running).unwrap();
    let names = fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name());
    let count = names.filter(|name| name.to_string_lossy().starts_with("running.")).count();
    note("concurrency", count.to_string());
    note("events", format!("start {id}"));
    thread::sleep(Duration::from_secs_f64(var("SHIM_SLEEP").parse().unwrap_or(0.3)));
    if !var("SHIM_FAIL_ONCE").is_empty() && fs::create_dir(dir.join("failed")).is_ok() {
        fs::remove_dir(&running).unwrap();
        eprintln!("error: injected failure");
        process::exit(1);
    }
    let code = real().code().unwrap_or(1);
    note("events", format!("end {id}"));
    fs::remove_dir(&running).unwrap();
    process::exit(code);
}
"#;

/// The compiled shim, which each test copies.
fn shim(rustc: &Path) -> &'static [u8] {
    static SHIM_PROGRAM: OnceLock<Vec<u8>> = OnceLock::new();
    SHIM_PROGRAM.get_or_init(|| {
        let dir = TempDir::new().unwrap();
        let (source, program) = (dir.path().join("shim.rs"), dir.path().join("shim"));
        fs::write(&source, SHIM).unwrap();
        let mut command = Command::new(rustc);
        command
            .args(["--edition=2024", "-o"])
            .args([&program, &source]);
        assert!(command.status().unwrap().success());
        fs::read(program).unwrap()
    })
}

const RUSTC: &str = if cfg!(windows) { "rustc.exe" } else { "rustc" };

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
        let program = dir.path().join("shim").join(RUSTC);
        fs::write(&program, shim(&real)).unwrap();
        os::allow_execute(&program).unwrap();
        Self {
            trace: trace_log().unwrap_or_else(|| dir.path().join("trace.log")),
            dir,
            real,
            outs: AtomicUsize::new(0),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        os::canonical(self.dir.path()).unwrap().join(rel)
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
        cmd.arg(self.path("shim").join(RUSTC))
            .current_dir(self.path("work"))
            .env_clear()
            // Without it, a program of Windows cannot use some libraries of the system.
            .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
            .env("HOME", self.path("work"))
            .env("USERPROFILE", self.path("work"))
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
    let (program, args) = if cfg!(windows) {
        ("taskkill", ["/F", "/PID"].as_slice())
    } else {
        ("kill", ["-9"].as_slice())
    };
    Command::new(program).args(args).arg(pid).status().unwrap();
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
