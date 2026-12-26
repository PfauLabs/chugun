#![cfg(windows)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use chugun_store::os;
use tempfile::TempDir;

const TOOLCHAIN: &str = include_str!("../../../rust-toolchain.toml");

const DRIVER: &str = r#"fn main() {
    let mut args = std::env::args_os().skip(1);
    let rustc = args.next().unwrap();
    let rest: Vec<_> = args.collect();
    if rest.iter().any(|arg| arg == "--crate-name") {
        eprintln!("warning: fake-lint ran");
    }
    let status = std::process::Command::new(rustc).args(&rest).status().unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
"#;

struct Lab {
    _dir: TempDir,
    base: PathBuf,
    wrapper: PathBuf,
}

fn install(bin: &Path) -> PathBuf {
    let installed = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .args(["mcrs-lint", "install", "--dir"])
        .arg(bin)
        .output()
        .unwrap();
    assert!(installed.status.success(), "{}", stderr(&installed));
    PathBuf::from(String::from_utf8(installed.stdout).unwrap().trim())
}

fn lab() -> Lab {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let bin = base.join("bin");
    let wrapper = install(&bin);
    assert_eq!(wrapper, bin.join("rustc-wrapper.exe"));
    assert_eq!(fs::read_dir(&bin).unwrap().count(), 1);
    Lab {
        _dir: dir,
        base,
        wrapper,
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn worktree(lab: &Lab, name: &str) -> PathBuf {
    let root = lab.base.join(name);
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\nresolver = \"3\"\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&root.join("a/src/lib.rs"), "pub fn a() -> u32 { 1 }\n");
    write(
        &root.join("lints/Cargo.toml"),
        "[workspace]\n[package]\nname = \"mcrs_lint\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"mcrs-lint-driver\"\npath = \"src/main.rs\"\n",
    );
    write(
        &root.join("lints/Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"mcrs_lint\"\nversion = \"0.1.0\"\n",
    );
    write(&root.join("lints/rust-toolchain.toml"), TOOLCHAIN);
    write(&root.join("lints/src/main.rs"), DRIVER);
    root
}

fn isolated(lab: &Lab, program: impl AsRef<OsStr>, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env("MCRS_LINT_CACHE", lab.base.join("lint-cache"))
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_INCREMENTAL", "0")
        .env("RUSTC_WRAPPER", "")
        .env("CARGO_BUILD_RUSTC_WRAPPER", "")
        .env_remove("CARGO_MANIFEST_DIR")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTC_WORKSPACE_WRAPPER");
    command
}

fn print_driver(lab: &Lab, cwd: &Path) -> Output {
    isolated(lab, &lab.wrapper, cwd)
        .arg("--print-driver")
        .output()
        .unwrap()
}

fn printed_driver(lab: &Lab, cwd: &Path) -> PathBuf {
    let out = print_driver(lab, cwd);
    assert!(out.status.success(), "{}", stderr(&out));
    let driver = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    assert!(driver.is_file(), "{}", driver.display());
    driver
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn hit_a(store: &Path) -> bool {
    let log = fs::read_to_string(store.join("chugun.log")).unwrap();
    log.lines().any(|line| {
        let mut words = line.split(' ').skip(2);
        words.next() == Some("hit") && words.next() == Some("label=a")
    })
}

#[test]
fn a_driver_is_built_once_for_each_content_of_the_lint_sources() {
    let lab = lab();
    let (one, two) = (worktree(&lab, "one"), worktree(&lab, "two"));
    let first = printed_driver(&lab, &one.join("a/src"));
    assert!(first.starts_with(lab.base.join("lint-cache")));
    assert_eq!(printed_driver(&lab, &one), first);
    assert_eq!(printed_driver(&lab, &two), first);

    let main = one.join("lints/src/main.rs");
    write(&main, &format!("{DRIVER}fn unused() {{}}\n"));
    assert_ne!(printed_driver(&lab, &one), first);
    write(&main, DRIVER);
    assert_eq!(printed_driver(&lab, &one), first);
}

#[test]
fn parallel_first_calls_build_the_driver_once() {
    let lab = lab();
    let one = worktree(&lab, "one");
    let calls: Vec<_> = (0..8)
        .map(|_| {
            isolated(&lab, &lab.wrapper, &one)
                .arg("--print-driver")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let outs: Vec<Output> = calls
        .into_iter()
        .map(|call| call.wait_with_output().unwrap())
        .collect();
    let said: String = outs.iter().map(stderr).collect();
    assert!(outs.iter().all(|out| out.status.success()), "{said}");
    assert_eq!(said.matches("building the ECS lint driver").count(), 1);
}

#[test]
fn a_source_whose_write_time_is_put_back_is_hashed_again() {
    let lab = lab();
    let one = worktree(&lab, "one");
    let first = printed_driver(&lab, &one);
    let main = one.join("lints/src/main.rs");
    let written = fs::metadata(&main).unwrap().modified().unwrap();
    write(&main, &format!("{DRIVER}fn unused() {{}}\n"));
    os::set_modified(&main, written).unwrap();
    assert_ne!(printed_driver(&lab, &one), first);
}

#[test]
fn a_toolchain_without_a_version_is_an_error() {
    let lab = lab();
    let one = worktree(&lab, "one");
    write(
        &one.join("lints/rust-toolchain.toml"),
        "[toolchain]\nchannel = \"chugun-no-such-toolchain\"\n",
    );
    let out = print_driver(&lab, &one);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("the version of the toolchain chugun-no-such-toolchain is unknown"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn outside_a_tree_with_lints_the_wrapper_fails() {
    let lab = lab();
    let out = print_driver(&lab, &lab.base);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no mcrs lints/"), "{}", stderr(&out));
}

fn assert_replay_in_another_worktree(lab: &Lab, mode: &str, cargo_wrapper: &OsStr) {
    let (one, two) = (worktree(lab, "one"), worktree(lab, "two"));
    let store = lab.base.join("store");
    let declaration = format!(
        "[[workspace-wrapper]]\nscript = '{}'\nbinary-from-script = true\n{mode}",
        lab.wrapper.with_extension("").display()
    );
    let check = |root: &Path| {
        write(&root.join("chugun.toml"), &declaration);
        let out = isolated(lab, "cargo", root)
            .args(["check", "--message-format", "short"])
            .env("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", cargo_wrapper)
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", &store)
            .env("CHUGUN_STRICT", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stderr(&out)
    };
    let first = check(&one);
    assert!(first.contains("warning: fake-lint ran"), "{first}");
    assert!(!hit_a(&store));
    let replayed = check(&two);
    assert!(replayed.contains("warning: fake-lint ran"), "{replayed}");
    assert!(hit_a(&store));
}

#[test]
fn cargo_runs_the_installed_wrapper_and_chugun_replays_it_in_another_worktree() {
    let lab = lab();
    assert_replay_in_another_worktree(&lab, "", lab.wrapper.as_os_str());
}

#[test]
fn chugun_runs_the_installed_wrapper_and_replays_it_in_another_worktree() {
    let lab = lab();
    let mode = "mode = \"chugun-runs-driver\"\n";
    assert_replay_in_another_worktree(&lab, mode, OsStr::new(""));
}

#[test]
fn a_second_install_writes_the_same_wrapper() {
    let lab = lab();
    let first = fs::read(&lab.wrapper).unwrap();
    assert_eq!(install(lab.wrapper.parent().unwrap()), lab.wrapper);
    assert!(fs::read(&lab.wrapper).unwrap() == first);
}
