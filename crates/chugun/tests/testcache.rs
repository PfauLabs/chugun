#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chugun_store::os;
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    ws: PathBuf,
    store: PathBuf,
    target: PathBuf,
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn fixture() -> Fx {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let ws = base.join("ws");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ws"),
        &ws,
    );
    let store = base.join("store");
    fs::create_dir(&store).unwrap();
    let target = base.join("target");
    Fx {
        _dir: dir,
        ws,
        store,
        target,
    }
}

impl Fx {
    fn cargo(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("cargo");
        cmd.args(args)
            .current_dir(&self.ws)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_BUILD_RUSTC_WRAPPER", "")
            .env("CARGO_INCREMENTAL", "0")
            .env_remove("RUSTFLAGS");
        cmd
    }

    fn build(&self) -> BTreeMap<String, PathBuf> {
        let out = self
            .cargo(&["test", "--workspace", "--no-run", "--message-format=json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut found = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let (Some(exe), Some(name)) = (v["executable"].as_str(), v["target"]["name"].as_str())
            else {
                continue;
            };
            if v["profile"]["test"].as_bool() == Some(true) {
                let manifest = Path::new(v["manifest_path"].as_str().unwrap());
                let package = manifest
                    .parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy();
                found.insert(format!("{package}::{name}"), PathBuf::from(exe));
            }
        }
        found
    }

    fn runner(&self, package: &str, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chugun"));
        cmd.arg("test-runner")
            .arg(exe)
            .args(args)
            .current_dir(self.ws.join(package))
            .env("CHUGUN_STORE", &self.store)
            .env("CHUGUN_TEST_PUBLISH", "1")
            .env("CARGO_MANIFEST_DIR", self.ws.join(package))
            .env("NEXTEST_BINARY_ID", format!("{package}::it"))
            .env("NEXTEST_RUN_ID", "run")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("CHUGUN_AUDIT");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn test(&self, package: &str, exe: &Path, name: &str, env: &[(&str, &str)]) -> Output {
        self.runner(package, exe, &["--exact", name, "--nocapture"], env)
    }

    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.store.join("tests/events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn count(&self, event: &str) -> usize {
        self.events().iter().filter(|e| e.as_str() == event).count()
    }

    fn records(&self, kind: &str) -> usize {
        fn walk(dir: &Path) -> usize {
            fs::read_dir(dir).map_or(0, |d| {
                d.flatten()
                    .map(|e| {
                        if e.path().is_dir() {
                            walk(&e.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
        }
        walk(&self.store.join("tests").join(kind))
    }
}

/// The cache keeps nothing on a macOS release whose fence is open (`chugun_fence::host`).
fn fence_is_closed() -> bool {
    if cfg!(target_os = "linux") {
        return true;
    }
    let mut sysctl = Command::new("/usr/sbin/sysctl");
    let out = sysctl.args(["-n", "kern.osproductversion"]).output();
    let release = text(&out.unwrap().stdout);
    let major = release.split('.').next().unwrap();
    major.trim().parse::<u32>().unwrap() >= 27
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn a_kept_result_replays_without_running_and_a_failure_carries_a_banner() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    let slow = fx.test("suite", &exe, "sleeps", &[]);
    // Without the execute bit and without the clone that the first run made, nothing can run
    // the test.
    let mode = |bits| fs::set_permissions(&exe, fs::Permissions::from_mode(bits)).unwrap();
    mode(0o444);
    fs::remove_dir_all(fx.store.join("exec")).unwrap();
    let unknown = fx.test("suite", &exe, "pass_simple", &[]);
    assert_ne!(code(&unknown), 0, "a test without a kept result has to run");
    let replay = fx.test("suite", &exe, "sleeps", &[]);
    mode(0o755);
    fs::remove_dir_all(fx.store.join("exec")).unwrap();
    assert_eq!((code(&slow), text(&slow.stdout)), (0, text(&replay.stdout)));
    assert_eq!(fx.count("publish"), 1);

    let failed = fx.test("suite", &exe, "fail_simple", &[]);
    assert_eq!(code(&failed), 101);
    let cached = fx.test("suite", &exe, "fail_simple", &[]);
    assert_eq!(code(&cached), 101);
    assert_eq!(text(&failed.stdout), text(&cached.stdout));
    assert!(text(&cached.stderr).contains("chugun: cached failure"));
    assert!(!text(&failed.stderr).contains("chugun: cached failure"));

    let audited = fx.test("suite", &exe, "sleeps", &[("CHUGUN_AUDIT", "1")]);
    assert_eq!(code(&audited), 0);
    assert_eq!(
        fx.count("audit-mismatch"),
        0,
        "the time field is not part of the normal form"
    );
}

#[test]
fn publication_is_off_unless_the_switch_is_set() {
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    let out = fx.test(
        "suite",
        &exe,
        "pass_simple",
        &[("CHUGUN_TEST_PUBLISH", "0")],
    );
    assert_eq!(code(&out), 0);
    assert!(text(&out.stdout).contains("test result: ok"));
    assert_eq!(fx.records("result"), 0);
    assert_eq!(fx.events(), Vec::<String>::new());
}

#[test]
fn a_hidden_part_that_changes_never_replays_the_old_result() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let kinds = [
        "kind_vtable",
        "kind_fn_pointer_in_static",
        "kind_allocator_counter",
        "kind_build_script_constant",
        "kind_fixture_file",
    ];
    let exe = fx.build()["suite::it"].clone();
    for kind in kinds.iter().chain(&["kind_env_read"]) {
        let out = fx.test("suite", &exe, kind, &[]);
        assert_eq!(
            code(&out),
            0,
            "{kind}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
    }
    assert_eq!(fx.records("result"), 6);
    let env_change = fx.test(
        "suite",
        &exe,
        "kind_env_read",
        &[("CHUGUN_FIXTURE_FLAG", "on")],
    );
    assert_eq!(code(&env_change), 101);

    fs::write(
        fx.ws.join("hidden/src/lib.rs"),
        fs::read_to_string(fx.ws.join("hidden/src/lib.rs"))
            .unwrap()
            .replace("HIDDEN: u32 = 1", "HIDDEN: u32 = 2"),
    )
    .unwrap();
    fs::write(fx.ws.join("suite/native.txt"), "2\n").unwrap();
    let exe = fx.build()["suite::it"].clone();
    for kind in kinds.iter().filter(|k| **k != "kind_fixture_file") {
        let out = fx.test("suite", &exe, kind, &[]);
        assert_eq!(code(&out), 101, "{kind} replayed a stale pass");
        assert!(!text(&out.stderr).contains("cached"), "{kind}");
    }
    let file = fx.test("suite", &exe, "kind_fixture_file", &[]);
    assert_eq!(code(&file), 0);
    fs::write(fx.ws.join("suite/data/value.txt"), "2\n").unwrap();
    let file = fx.test("suite", &exe, "kind_fixture_file", &[]);
    assert_eq!(code(&file), 101, "the root digest did not move");
}

#[test]
fn a_killed_test_runs_plain_and_keeps_no_record() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    // On Linux these values are in files, and a run that may start another program reads each file.
    let value = if cfg!(target_os = "macos") {
        "other"
    } else {
        "fork"
    };
    let killed = [
        ("kind_exec_sibling_binary", "fork"),
        ("o9_child_helper_skips_strict_part_when_it_fails", "fork"),
        ("o9_child_server_started", "fork"),
        ("o9_absent_outside_the_roots", "file-test-existence"),
        ("o9_reads_the_hostname_sysctl", value),
        ("o9_reads_the_boot_time_sysctl", value),
    ];
    for (name, class) in killed {
        let out = fx.test("suite", &exe, name, &[]);
        assert_eq!(code(&out), 0, "{name}: {}", text(&out.stderr));
        assert!(
            text(&out.stderr).contains(&format!("({class})")),
            "{name}: {}",
            text(&out.stderr)
        );
        assert!(fx.count(&format!("fence-killed:{class}")) > 0);
    }
    assert_eq!(fx.records("result"), 0);
    for class in ["fork", "file-test-existence", "other"] {
        let expected = killed.iter().filter(|(_, c)| *c == class).count();
        assert_eq!(fx.count(&format!("fence-killed:{class}")), expected);
    }

    let before = fx.events();
    let again = fx.test("suite", &exe, "o9_child_server_started", &[]);
    assert_eq!(code(&again), 0);
    assert_eq!(fx.events(), before, "a marked test runs plain at once");
    assert_eq!(fx.records("result"), 0);

    let allowed = fx.test("suite", &exe, "o9_reads_the_allowed_sysctl", &[]);
    assert_eq!(code(&allowed), 0, "{}", text(&allowed.stderr));
    assert_eq!(fx.records("result"), 1);
}

#[test]
fn an_absent_path_inside_a_root_is_kept_and_its_appearance_moves_the_key() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    let first = fx.test("suite", &exe, "o9_absent_inside_the_root", &[]);
    assert_eq!(code(&first), 0, "{}", text(&first.stderr));
    assert_eq!(
        fx.records("result"),
        1,
        "{:?} {}",
        fx.events(),
        text(&first.stderr)
    );
    fs::write(fx.ws.join("suite/data/optional.txt"), "x").unwrap();
    let out = fx.test("suite", &exe, "o9_absent_inside_the_root", &[]);
    assert_eq!(code(&out), 101, "the old record answered");
}

#[test]
fn a_failure_that_needs_the_original_path_is_confirmed_and_a_false_clean_is_audited() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    let contract = fx.test("suite", &exe, "contract_current_exe_path", &[]);
    assert_eq!(
        code(&contract),
        0,
        "the plain run decides: {}",
        text(&contract.stderr)
    );
    assert_eq!(fx.count("contract-mismatch"), 1);
    assert_eq!(fx.records("result"), 0);

    let clean = fx.test(
        "suite",
        &exe,
        "false_clean_passes_only_under_the_exec_path",
        &[],
    );
    assert_eq!(code(&clean), 0);
    assert_eq!(fx.records("result"), 1);
    let audited = fx.test(
        "suite",
        &exe,
        "false_clean_passes_only_under_the_exec_path",
        &[("CHUGUN_AUDIT", "1")],
    );
    assert_eq!(code(&audited), 101);
    assert_eq!(fx.count("audit-mismatch"), 1);
    assert_eq!(fx.records("result"), 0);
}

#[test]
fn the_list_is_answered_from_a_record_that_holds_the_full_key() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["other::it"].clone();
    let args = ["--list", "--format", "terse"];
    let first = fx.runner("other", &exe, &args, &[]);
    assert_eq!(text(&first.stdout), "one: test\ntwo: test\n");
    let second = fx.runner("other", &exe, &args, &[]);
    assert_eq!(text(&second.stdout), text(&first.stdout));
    assert_eq!(fx.count("publish"), 1);
    assert_eq!(fx.records("list"), 1);
    let ignored = fx.runner(
        "other",
        &exe,
        &["--list", "--format", "terse", "--ignored"],
        &[],
    );
    assert_eq!(text(&ignored.stdout), "");
    assert_eq!(fx.records("list"), 2);
}

#[test]
fn a_workspace_run_skips_a_binary_that_the_cache_answers_and_runs_one_that_moved() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let chugun = env!("CARGO_BIN_EXE_chugun");
    let run = |fx: &Fx| {
        let out = Command::new(chugun)
            .args(["test", "-p", "other", "--no-fail-fast"])
            .current_dir(&fx.ws)
            .env("CHUGUN_STORE", &fx.store)
            .env("CHUGUN_TEST_PUBLISH", "1")
            .env("CARGO_TARGET_DIR", &fx.target)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_BUILD_RUSTC_WRAPPER", "")
            .output()
            .unwrap();
        (code(&out), text(&out.stderr))
    };
    let (status, first) = run(&fx);
    assert_eq!(status, 0, "{first}");
    assert!(!first.contains("answered from the cache"), "{first}");
    let (status, second) = run(&fx);
    assert_eq!(status, 0, "{second}");
    assert!(
        second.contains("other::it: every test answered from the cache"),
        "{second}"
    );
    let source = fx.ws.join("other/tests/it.rs");
    fs::write(
        &source,
        fs::read_to_string(&source)
            .unwrap()
            .replace("2 * 2, 4", "2 * 2 + 0, 4"),
    )
    .unwrap();
    let (status, third) = run(&fx);
    assert_eq!(status, 0, "{third}");
    assert!(!third.contains("answered from the cache"), "{third}");
}

#[test]
fn a_touched_granted_file_with_equal_content_still_hits() {
    if !fence_is_closed() {
        return;
    }
    let fx = fixture();
    let exe = fx.build()["suite::it"].clone();
    let first = fx.test("suite", &exe, "kind_fixture_file", &[]);
    assert_eq!(code(&first), 0, "{}", text(&first.stderr));
    assert_eq!(fx.count("publish"), 1);
    let file = fs::File::options()
        .write(true)
        .open(fx.ws.join("suite/data/value.txt"))
        .unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
        .unwrap();
    let again = fx.test("suite", &exe, "kind_fixture_file", &[]);
    assert_eq!(code(&again), 0);
    assert_eq!(fx.count("publish"), 1, "the touched file moved the key");
}
