#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

const COMPRESSED: u32 = 0x20;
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
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Self { dir };
        for tree in ["one", "two", "three"] {
            let root = fixture.path(tree);
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )
            .unwrap();
            fs::write(root.join("src/lib.rs"), "pub fn n() -> u32 { 1 }\n").unwrap();
            fs::write(
                root.join("src/main.rs"),
                "fn main() { println!(\"answer {}\", app::n()); }\n",
            )
            .unwrap();
        }
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", self.path("store"))
            .env("CHUGUN_CONFIG", self.path("config.toml"))
            .env("CHUGUN_STORE_FLOOR_GB", "0")
            .env("CHUGUN_SPECULATE", "off")
            .env("CARGO_INCREMENTAL", "1")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS");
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
        let inode = |path: &PathBuf| fs::metadata(path).unwrap().ino();
        let mut names: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
        for path in &files {
            names.entry(inode(path)).or_default().push(path.clone());
        }
        files
            .into_iter()
            .map(|path| {
                let meta = fs::metadata(&path).unwrap();
                let seen = Seen {
                    bytes: fs::read(&path).unwrap(),
                    mode: meta.mode(),
                    modified: meta.modified().unwrap(),
                    names: names[&meta.ino()].clone(),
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
    fs::metadata(path).unwrap().st_flags() & COMPRESSED != 0
}

fn large(dir: &Path) -> Vec<PathBuf> {
    let mut found = files(dir);
    found.retain(|path| fs::metadata(path).unwrap().len() >= WORTH);
    assert_ne!(found, Vec::<PathBuf>::new());
    found
}

#[test]
fn compression_changes_nothing_that_cargo_or_a_program_sees() {
    let f = Fixture::new();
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
    assert!(
        is_compressed(&hit),
        "a hit keeps the compression of the store"
    );
}

#[test]
fn a_directory_that_cargo_uses_stays_as_it_is() {
    let f = Fixture::new();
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
    let f = Fixture::new();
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
    let f = Fixture::new();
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
    let f = Fixture::new();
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

#[test]
fn what_cannot_be_read_or_replaced_stops_no_other_file() {
    let f = Fixture::new();
    f.build("one");
    f.build("two");
    // Other bytes, so that the store has no copy.
    let (closed, locked) = (f.library("one"), f.library("two"));
    for path in [&closed, &locked] {
        fs::write(path, vec![1u8; 1 << 20]).unwrap();
    }
    fs::set_permissions(&closed, Permissions::from_mode(0o200)).unwrap();
    let chflags = |flag: &str| {
        let status = Command::new("chflags").arg(flag).arg(&locked).status();
        assert!(status.unwrap().success());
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
    assert!(!is_compressed(&closed) && !is_compressed(&locked));
    chflags("nouchg");
    let staging = fs::read_dir(f.path("store/staging")).unwrap();
    assert_eq!(staging.count(), 0);
}

#[test]
fn a_target_directory_that_the_user_deletes_does_not_come_back() {
    let f = Fixture::new();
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

#[test]
fn a_file_waits_for_the_object_that_it_shares_its_space_with() {
    let f = Fixture::new();
    f.build("one");
    let objects = files(&f.path("store/objects"));
    let stored: Vec<Vec<u8>> = objects.iter().map(|o| fs::read(o).unwrap()).collect();
    let mut shared = large(&f.path("one/target/debug/build"));
    shared.retain(|path| stored.contains(&fs::read(path).unwrap()));
    assert_ne!(shared, Vec::<PathBuf>::new());
    let set_mode = |mode: u32| {
        for object in &objects {
            fs::set_permissions(object, Permissions::from_mode(mode)).unwrap();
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
    let f = Fixture::new();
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
