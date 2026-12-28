//! On macOS the temporary directory is on APFS. On Linux these tests need `TMPDIR` on btrfs. With
//! `CHUGUN_TEST_COMPRESSION=1`, a file system without compression is a failure.

mod app;

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::env::consts::EXE_EXTENSION;
use std::fs::{self, File};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use chugun_store::Footprint;
use chugun_store::os::{self, Stat};

const WORTH: u64 = 16 << 10;

struct Fixture {
    dir: tempfile::TempDir,
}

/// What Cargo and a program can see of a file.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    bytes: Vec<u8>,
    mode: u32,
    modified: SystemTime,
    /// Every name of the file in the directory.
    names: Vec<PathBuf>,
}

impl Fixture {
    /// `None` when the file system cannot compress.
    fn new() -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        if !chugun_compact::can_compress(dir.path()).unwrap() {
            let needed = std::env::var_os("CHUGUN_TEST_COMPRESSION").is_some();
            assert!(!needed && !cfg!(target_os = "macos"), "no compression");
            return None;
        }
        let fixture = Self { dir };
        for tree in ["one", "two", "three"] {
            app::write(&fixture.path(tree));
        }
        Some(fixture)
    }

    fn path(&self, name: &str) -> PathBuf {
        os::canonical(self.dir.path()).unwrap().join(name)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = app::command(program, &self.path(""));
        command.env("CARGO_INCREMENTAL", "1");
        command
    }

    /// The standard error of `cargo build -v`, which names each unit as fresh or not.
    fn build(&self, tree: &str) -> String {
        let mut cargo = self.command("cargo");
        let out = cargo.args(["build", "-v"]).current_dir(self.path(tree));
        let out = succeeded(out.output().unwrap());
        String::from_utf8(out.stderr).unwrap()
    }

    fn compact(&self) -> String {
        let out = self
            .command(env!("CARGO_BIN_EXE_chugun"))
            .arg("compact")
            .output();
        String::from_utf8(succeeded(out.unwrap()).stdout).unwrap()
    }

    fn answer(&self, tree: &str) -> String {
        let program = self.path(tree).join("target/debug/app");
        let program = program.with_extension(EXE_EXTENSION);
        let out = succeeded(Command::new(program).output().unwrap());
        String::from_utf8(out.stdout).unwrap()
    }

    fn library(&self, tree: &str) -> PathBuf {
        let mut found = files(&self.path(tree).join("target/debug/build"));
        found.retain(|p| p.extension().is_some_and(|e| e == "rlib"));
        found.pop().unwrap()
    }

    fn seen(&self, dir: &str) -> BTreeMap<PathBuf, Seen> {
        let files = files(&self.path(dir));
        let inode = |path: &PathBuf| Stat::of(path).unwrap().inode();
        let mut names: BTreeMap<(u64, u64), Vec<PathBuf>> = BTreeMap::new();
        for path in &files {
            names.entry(inode(path)).or_default().push(path.clone());
        }
        files
            .into_iter()
            .map(|path| {
                let meta = fs::metadata(&path).unwrap();
                let seen = Seen {
                    bytes: fs::read(&path).unwrap(),
                    mode: os::mode_bits(&meta),
                    modified: meta.modified().unwrap(),
                    names: names[&inode(&path)].clone(),
                };
                (path, seen)
            })
            .collect()
    }
}

fn succeeded(out: Output) -> Output {
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{errors}");
    out
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

fn is_compressed(path: &Path) -> bool {
    let meta = fs::metadata(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    Footprint::of(path, &meta).compressed
}

fn large(dir: &Path) -> Vec<PathBuf> {
    let mut found = files(dir);
    found.retain(|path| fs::metadata(path).unwrap().len() >= WORTH);
    assert_ne!(found, Vec::<PathBuf>::new());
    found
}

#[test]
fn compression_changes_nothing_that_cargo_or_a_program_sees() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    f.build("two");
    let objects = f.path("store").join("objects");
    let before = (
        f.seen("one/target"),
        f.seen("two/target"),
        f.seen("store/objects"),
    );
    let report = f.compact();
    assert!(!report.contains(" 0 files"), "{report}");
    let after = (
        f.seen("one/target"),
        f.seen("two/target"),
        f.seen("store/objects"),
    );
    assert!(before == after, "a file changed");
    for dir in [
        &objects,
        &f.path("one/target/debug"),
        &f.path("two/target/debug"),
    ] {
        for path in large(dir) {
            assert!(is_compressed(&path), "{}", path.display());
        }
    }
    let shared = before.0.values().any(|file| file.names.len() > 1);
    assert!(shared, "rustc or Cargo links some file");

    for tree in ["one", "two"] {
        let log = f.build(tree);
        assert!(
            !log.contains("Compiling") && log.contains("Fresh app"),
            "{log}"
        );
        assert_eq!(f.answer(tree), "answer 1\n");
    }
    assert!(
        f.compact().contains("store: 0 files"),
        "a second run has no work"
    );

    fs::write(f.path("one/src/lib.rs"), "pub fn n() -> u32 { 2 }\n").unwrap();
    assert!(f.build("one").contains("Compiling app"));
    assert_eq!(
        (f.answer("one"), f.answer("two")),
        ("answer 2\n".into(), "answer 1\n".into())
    );

    f.build("three");
    assert_eq!(f.answer("three"), "answer 1\n");
    let log = fs::read_to_string(f.path("store/chugun.log")).unwrap();
    assert!(
        !log.contains("degraded") && !log.contains("fallback"),
        "{log}"
    );
    let hit = f.path("three/target/debug/app");
    let hit = hit.with_extension(EXE_EXTENSION);
    // NTFS has no clones, so a hit there is a plain copy until the next run.
    assert!(
        is_compressed(&hit) || cfg!(windows),
        "a hit keeps the compression of the store"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_version_before_an_edit_and_the_one_after_it_share_their_equal_parts() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    f.build("two");
    f.compact();
    fs::write(f.path("two/src/lib.rs"), "pub fn n() -> u32 { 2 }\n").unwrap();
    f.build("two");
    let before = (f.seen("one/target"), f.seen("two/target"));
    let report = f.compact();
    assert!(report.contains("equal parts: "), "{report}");
    let after = (f.seen("one/target"), f.seen("two/target"));
    assert!(before == after, "a file changed");
    let places = |tree: &str| {
        let program = File::open(f.path(tree).join("target/debug/app")).unwrap();
        let found = chugun_store::extents(&program).unwrap();
        found.iter().map(|e| e.place).collect::<BTreeSet<_>>()
    };
    assert!(!places("one").is_disjoint(&places("two")));
    assert!(
        !f.compact().contains("equal parts"),
        "a second run has no work"
    );
    for (tree, answer) in [("one", "answer 1\n"), ("two", "answer 2\n")] {
        let log = f.build(tree);
        assert!(!log.contains("Compiling"), "{log}");
        assert_eq!(f.answer(tree), answer);
    }
}

#[test]
fn a_directory_that_cargo_uses_stays_as_it_is() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    let debug = f.path("one/target/debug");
    let lock = File::open(debug.join(".cargo-build-lock")).unwrap();
    lock.lock().unwrap();
    let report = f.compact();
    assert!(report.contains("1 profiles are in use"), "{report}");
    assert!(large(&debug).iter().all(|path| !is_compressed(path)));
    drop(lock);
    f.compact();
    assert!(large(&debug).iter().all(|path| is_compressed(path)));
}

#[test]
fn a_file_with_a_name_elsewhere_and_a_foreign_file_stay_as_they_are() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    let foreign = f.path("one/target/debug/live.sqlite");
    let own = f.path("one/target/my-data.bin");
    for path in [&foreign, &own] {
        fs::write(path, vec![0u8; 1 << 20]).unwrap();
    }
    let rlib = f.library("one");
    fs::write(&rlib, vec![1u8; 1 << 20]).unwrap();
    fs::hard_link(&rlib, f.path("elsewhere")).unwrap();
    let beside = rlib.with_file_name("written-by-a-test.db");
    fs::write(&beside, vec![0u8; 1 << 20]).unwrap();
    f.compact();
    for path in [&rlib, &own, &foreign, &beside] {
        assert!(!is_compressed(path), "{}", path.display());
    }
}

#[test]
fn the_background_run_compresses_unless_the_user_stops_it() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    let run = || {
        let chugun = env!("CARGO_BIN_EXE_chugun");
        succeeded(f.command(chugun).args(["gc", "--auto"]).output().unwrap());
        let log = fs::read_to_string(f.path("store/chugun.log")).unwrap();
        log.contains("compacted")
    };
    let build = f.path("one/target/debug/build");
    for setting in ["compress = false\n", "auto = false\n"] {
        fs::write(f.path("config.toml"), setting).unwrap();
        assert!(!run(), "{setting}");
    }
    assert!(large(&build).iter().all(|path| !is_compressed(path)));
    fs::remove_file(f.path("config.toml")).unwrap();
    assert!(run());
    assert!(large(&build).iter().all(|path| is_compressed(path)));
}

#[test]
fn an_out_dir_stays_as_it_is_and_cargo_builds_nothing_again() {
    let Some(f) = Fixture::new() else { return };
    let write = |name: &str, text: &str| {
        let path = f.path("one").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "maker/Cargo.toml",
        "[package]\nname = \"maker\"\nversion = \"0.1.0\"\nedition = \"2024\"\nlinks = \"maker\"\n",
    );
    write("maker/src/lib.rs", "");
    write(
        "maker/build.rs",
        r#"fn main() {
            let include = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("include");
            std::fs::create_dir_all(&include).unwrap();
            std::fs::write(include.join("large.a"), vec![7u8; 1 << 20]).unwrap();
            println!("cargo::metadata=include={}", include.display());
            println!("cargo::rerun-if-changed=build.rs");
        }"#,
    );
    write(
        "build.rs",
        r#"fn main() {
            println!("cargo::rerun-if-changed={}", std::env::var("DEP_MAKER_INCLUDE").unwrap());
        }"#,
    );
    let manifest = fs::read_to_string(f.path("one/Cargo.toml")).unwrap();
    write(
        "Cargo.toml",
        &format!("{manifest}[dependencies]\nmaker = {{ path = \"maker\" }}\n"),
    );
    // The directory of the headers is newer than the first run of the script that looks at it.
    f.build("one");
    f.build("one");
    let mut made = files(&f.path("one/target"));
    made.retain(|path| path.ends_with("large.a"));
    assert_eq!(made.len(), 1);
    f.compact();
    assert!(!is_compressed(&made[0]));
    let log = f.build("one");
    assert!(!log.contains("Dirty") && log.contains("Fresh app"), "{log}");
}

#[cfg(unix)]
#[test]
fn what_cannot_be_read_or_replaced_stops_no_other_file() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    f.build("two");
    // Other bytes, so that the store has no copy.
    let (closed, locked) = (f.library("one"), f.library("two"));
    for path in [&closed, &locked] {
        fs::write(path, vec![1u8; 1 << 20]).unwrap();
    }
    fs::set_permissions(&closed, PermissionsExt::from_mode(0o200)).unwrap();
    // Only root can lock a file on Linux.
    let can_lock = cfg!(target_os = "macos");
    let chflags = |flag: &str| {
        let status = || Command::new("chflags").arg(flag).arg(&locked).status();
        assert!(!can_lock || status().unwrap().success());
    };
    chflags("uchg");
    let mut chugun = f.command(env!("CARGO_BIN_EXE_chugun"));
    let out = succeeded(chugun.arg("compact").output().unwrap());
    let problems = String::from_utf8(out.stderr).unwrap();
    assert!(
        problems.contains(closed.to_str().unwrap()) && problems.lines().count() == 1,
        "{problems}"
    );
    for tree in ["one", "two"] {
        let others = large(&f.path(tree).join("target/debug/build"));
        for path in others
            .iter()
            .filter(|path| ![&closed, &locked].contains(path))
        {
            assert!(is_compressed(path), "{}", path.display());
        }
    }
    assert!(!is_compressed(&closed) && is_compressed(&locked) != can_lock);
    chflags("nouchg");
    let staging = fs::read_dir(f.path("store/staging")).unwrap();
    assert_eq!(staging.count(), 0);
}

#[test]
fn a_target_directory_that_the_user_deletes_does_not_come_back() {
    let Some(f) = Fixture::new() else { return };
    let (target, debug) = (f.path("one/target"), f.path("one/target/debug"));
    let names = || -> Vec<PathBuf> {
        let entries = fs::read_dir(&debug).unwrap();
        entries.map(|entry| entry.unwrap().path()).collect()
    };
    for round in 0..6 {
        f.build("one");
        let before = names();
        let mut chugun = f.command(env!("CARGO_BIN_EXE_chugun"));
        let compact = chugun.arg("compact").stdout(Stdio::null()).spawn();
        for _ in 0..round * 1000 {
            assert_eq!(names().len(), before.len(), "a directory of chugun");
        }
        // A replacement in the directory that is listed now can hide a name from the list.
        while target.exists() {
            let _ = fs::remove_dir_all(&target);
        }
        assert!(compact.unwrap().wait().unwrap().success());
        assert!(!target.exists(), "round {round}");
    }
}

#[cfg(unix)]
#[test]
fn a_file_waits_for_the_object_that_it_shares_its_space_with() {
    let Some(f) = Fixture::new() else { return };
    f.build("one");
    let objects = files(&f.path("store/objects"));
    let stored: Vec<Vec<u8>> = objects.iter().map(|o| fs::read(o).unwrap()).collect();
    let mut shared = large(&f.path("one/target/debug/build"));
    shared.retain(|path| stored.contains(&fs::read(path).unwrap()));
    assert_ne!(shared, Vec::<PathBuf>::new());
    let set_mode = |mode: u32| {
        for object in &objects {
            fs::set_permissions(object, PermissionsExt::from_mode(mode)).unwrap();
        }
    };
    set_mode(0o000);
    f.compact();
    for path in &shared {
        assert!(!is_compressed(path), "{} is a second copy", path.display());
    }
    set_mode(0o444);
    f.compact();
    assert!(shared.iter().all(|path| is_compressed(path)));
}

#[test]
fn a_compressed_worktree_gives_its_incremental_state_to_another_one() {
    let Some(f) = Fixture::new() else { return };
    // rustc takes the state of another worktree only with an unstable flag.
    let build = |tree: &str| {
        let mut cargo = f.command("cargo");
        cargo.arg("build").current_dir(f.path(tree));
        succeeded(cargo.env("RUSTC_BOOTSTRAP", "1").output().unwrap());
    };
    build("one");
    build("two");
    f.compact();
    let state = f.path("one/target/debug/incremental");
    assert!(large(&state).iter().all(|path| is_compressed(path)));
    let before = f.seen("one/target");
    fs::write(f.path("two/src/lib.rs"), "pub fn n() -> u32 { 3 }\n").unwrap();
    build("two");
    assert_eq!(f.answer("two"), "answer 3\n");
    let log = fs::read_to_string(f.path("store/chugun.log")).unwrap();
    assert!(log.contains(" seeded label=app "), "{log}");
    assert!(!log.contains("degraded"), "{log}");
    assert!(before == f.seen("one/target"), "the donor changed");
}
