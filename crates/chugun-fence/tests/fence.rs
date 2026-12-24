//! The fence runs only under Seatbelt, so these tests run on macOS only.
#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_fence::ancestry::ancestor_scripts;
use chugun_fence::exec::{ExecClone, clone_binary};
use chugun_fence::{Grants, Options, Outcome, Spawn, run};
use tempfile::TempDir;

const SOURCE: &str = include_str!("probe-source/probe.rs");

struct Fixture {
    _dir: TempDir,
    state: PathBuf,
    binary: PathBuf,
    root: PathBuf,
    temp: PathBuf,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    fs::write(base.join("t.rs"), SOURCE).unwrap();
    let binary = base.join("t");
    let out = Command::new("rustc")
        .args(["--test", "-Cdebuginfo=0", "-o"])
        .arg(&binary)
        .arg(base.join("t.rs"))
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (state, root, temp) = (base.join("state"), base.join("root"), base.join("tmp"));
    for d in [&state, &root, &temp] {
        fs::create_dir(d).unwrap();
    }
    fs::write(root.join("data.txt"), "x").unwrap();
    Fixture {
        _dir: dir,
        state,
        binary,
        root,
        temp,
    }
}

impl Fixture {
    fn clone(&self) -> ExecClone {
        clone_binary(&self.state, &self.binary).unwrap()
    }

    fn run(&self, clone: &ExecClone, options: Options, args: &[&str]) -> Outcome {
        let grants = Grants {
            exec_dir: clone.dir.clone(),
            binary: clone.name.clone(),
            roots: vec![self.root.clone()],
            temp: Some(self.temp.clone()),
            lookups: ancestor_scripts().unwrap(),
            ..Grants::default()
        };
        let profile = grants.render(options).unwrap().text;
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let env = [
            ("ROOT".into(), self.root.clone().into_os_string()),
            ("TMPDIR".into(), self.temp.clone().into_os_string()),
        ];
        run(&Spawn {
            profile: Some(&profile),
            rules: None,
            program: &clone.path(),
            args: &args,
            env: &env,
            cwd: Path::new("/"),
        })
        .unwrap()
    }

    fn test(&self, clone: &ExecClone, name: &str) -> Outcome {
        self.run(clone, Options::default(), &["--exact", name, "--nocapture"])
    }
}

fn code(o: &Outcome) -> Option<i32> {
    match o {
        Outcome::Exited { code, .. } => Some(*code),
        _ => None,
    }
}

#[test]
fn the_first_exec_of_a_fresh_clone_runs_and_lists() {
    let f = fixture();
    let clone = f.clone();
    let list = f.run(&clone, Options::default(), &["--list", "--format", "terse"]);
    let Outcome::Exited {
        code: 0, stdout, ..
    } = list
    else {
        panic!("{list:?}")
    };
    assert!(String::from_utf8_lossy(&stdout).contains("plain: test"));
}

#[test]
fn what_a_test_needs_runs_and_each_other_denial_kills() {
    if chugun_fence::host::values().is_none() {
        return;
    }
    let f = fixture();
    let clone = f.clone();
    for ok in [
        "plain",
        "reads_root",
        "probes_absent_in_root",
        "temp_files",
        "thread_and_clock",
        "parallelism",
        "reads_ncpu_sysctl",
        "panics",
    ] {
        assert_eq!(code(&f.test(&clone, ok)), Some(0), "{ok}");
    }
    assert_eq!(code(&f.test(&clone, "fails")), Some(101));
    for killed in [
        "absent_outside",
        "forks",
        "lists_root",
        "canonicalizes_root",
        "reads_hostname_sysctl",
        "reads_boottime_sysctl",
        "reads_activecpu_sysctl",
    ] {
        assert_eq!(f.test(&clone, killed), Outcome::Killed, "{killed}");
    }
    let listing = Options {
        listing: true,
        ..Options::default()
    };
    for listed in ["lists_root", "canonicalizes_root", "temp_tree"] {
        let o = f.run(&clone, listing, &["--exact", listed, "--nocapture"]);
        assert_eq!(code(&o), Some(0), "{listed}");
    }
    let both = Options {
        deny_fork: false,
        deny_existence: false,
        listing: false,
    };
    for relaxed in ["absent_outside", "forks"] {
        let o = f.run(&clone, both, &["--exact", relaxed, "--nocapture"]);
        assert_ne!(o, Outcome::Killed, "{relaxed}");
    }
}

#[test]
fn a_broken_profile_is_unavailable_not_a_verdict() {
    let f = fixture();
    let out = run(&Spawn {
        profile: Some("(version 1)(bogus"),
        rules: None,
        program: &f.binary,
        args: &[],
        env: &[],
        cwd: Path::new("/"),
    })
    .unwrap();
    assert!(matches!(out, Outcome::Unavailable(_)), "{out:?}");
}
