//! The seccomp fence of Linux against the probe tests of the Seatbelt fence.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    fn run(&self, clone: &ExecClone, options: Options, args: &[&str]) -> Outcome {
        let grants = Grants {
            exec_dir: clone.dir.clone(),
            binary: clone.name.clone(),
            roots: vec![self.root.clone()],
            temp: Some(self.temp.clone()),
            ..Grants::default()
        };
        let rules = grants.rules(options);
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let env = [
            ("ROOT".into(), self.root.clone().into_os_string()),
            ("TMPDIR".into(), self.temp.clone().into_os_string()),
        ];
        run(&Spawn {
            profile: Some(""),
            rules: Some(&rules),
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
fn what_a_test_needs_runs_and_each_other_access_kills() {
    let f = fixture();
    let clone = clone_binary(&f.state, &f.binary).unwrap();
    let list = f.run(&clone, Options::default(), &["--list", "--format", "terse"]);
    assert_eq!(code(&list), Some(0), "{list:?}");
    for ok in [
        "plain",
        "reads_root",
        "probes_absent_in_root",
        "temp_files",
        "temp_tree",
        "thread_and_clock",
        "parallelism",
        "panics",
    ] {
        assert_eq!(code(&f.test(&clone, ok)), Some(0), "{ok}");
    }
    assert_eq!(code(&f.test(&clone, "fails")), Some(101));
    for killed in [
        "absent_outside",
        "forks",
        "lists_root",
        "reads_hostname_file",
    ] {
        assert_eq!(f.test(&clone, killed), Outcome::Killed, "{killed}");
    }
    let listing = Options {
        listing: true,
        ..Options::default()
    };
    let listed = f.run(&clone, listing, &["--exact", "lists_root", "--nocapture"]);
    assert_eq!(code(&listed), Some(0));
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
