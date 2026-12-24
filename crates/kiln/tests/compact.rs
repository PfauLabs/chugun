#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_kiln"))
            .env("KILN_STORE", self.path("store"))
            .env("KILN_CONFIG", self.path("config.toml"))
            .env("KILN_STORE_FLOOR_GB", "0")
            .env("KILN_SPECULATE", "off")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_INCREMENTAL")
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
            .command(env!("CARGO_BIN_EXE_kiln"))
            .arg("compact")
            .output();
        String::from_utf8(succeeded(out.unwrap()).stdout).unwrap()
    }

    fn answer(&self, tree: &str) -> String {
        let program = self.path(tree).join("target/debug/app");
        let out = succeeded(Command::new(program).output().unwrap());
        String::from_utf8(out.stdout).unwrap()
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
    let log = fs::read_to_string(f.path("store/kiln.log")).unwrap();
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
    let library = |f: &Fixture| {
        let mut found = files(&f.path("one/target/debug/build"));
        found.retain(|p| p.extension().is_some_and(|e| e == "rlib"));
        found.pop().unwrap()
    };
    let rlib = library(&f);
    fs::write(&rlib, vec![1u8; 1 << 20]).unwrap();
    fs::hard_link(&rlib, f.path("elsewhere")).unwrap();
    let dead = f.path("one/target/debug/.kiln-compact-999999999-0");
    fs::create_dir_all(&dead).unwrap();
    f.compact();
    for path in [&rlib, &own, &foreign] {
        assert!(!is_compressed(path), "{}", path.display());
    }
    assert!(!dead.exists(), "the stage of a dead run is gone");
}

#[test]
fn the_background_run_compresses_unless_the_user_stops_it() {
    let f = Fixture::new();
    f.build("one");
    let run = || {
        let kiln = env!("CARGO_BIN_EXE_kiln");
        succeeded(f.command(kiln).args(["gc", "--auto"]).output().unwrap());
        let log = fs::read_to_string(f.path("store/kiln.log")).unwrap();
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
