#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::has_clones;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    base: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        for tree in ["one", "two"] {
            let root = base.join(tree);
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
        Self { _dir: dir, base }
    }

    fn run(&self, program: &str, args: &[&str], dir: &Path) -> String {
        let out = Command::new(program)
            .args(args)
            .current_dir(dir)
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", self.base.join("store"))
            .env("CHUGUN_CONFIG", self.base.join("config.toml"))
            .env("CHUGUN_STRICT", "1")
            .env("CHUGUN_STORE_FLOOR_GB", "0")
            .env("CHUGUN_SPECULATE", "off")
            .env("CARGO_INCREMENTAL", "0")
            .env_remove("CARGO_TARGET_DIR")
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{errors}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn build(&self, tree: &str) -> String {
        let root = self.base.join(tree);
        self.run("cargo", &["build"], &root);
        self.run("target/debug/app", &[], &root)
    }

    fn hits(&self) -> usize {
        let log = fs::read_to_string(self.base.join("store/chugun.log")).unwrap();
        assert!(!log.contains(" degraded "), "{log}");
        log.lines()
            .filter(|l| l.contains(" hit label=app "))
            .count()
    }
}

/// The background run does the same work as `chugun compact`.
#[test]
fn a_hit_from_a_packed_store_gives_a_working_program() {
    for command in [&["compact"][..], &["gc", "--auto"][..]] {
        let f = Fixture::new();
        assert_eq!(f.build("one"), "answer 1\n");
        let store = f.base.join("store");
        let size = |tree: &str| {
            let out = Command::new("du")
                .args(["-sk", "--apparent-size"])
                .arg(store.join(tree))
                .output();
            let text = String::from_utf8(out.unwrap().stdout).unwrap();
            let number = text.split_whitespace().next();
            number.map_or(0, |n| n.parse::<u64>().unwrap())
        };
        let before = size("objects");
        f.run(env!("CARGO_BIN_EXE_chugun"), command, &f.base);
        let after = size("objects") + size("packed");
        if has_clones(&store).unwrap() {
            assert_eq!(after, before);
        } else {
            assert!(
                after * 3 < before * 2,
                "{command:?}: {before} KB, then {after} KB"
            );
        }
        assert_eq!(f.build("two"), "answer 1\n");
        assert_eq!(f.hits(), 2, "the library and the program");
        let same = |name: &str| {
            let read = |tree: &str| fs::read(f.base.join(tree).join("target/debug").join(name));
            assert_eq!(read("one").unwrap(), read("two").unwrap(), "{name}");
        };
        same("app");
        same("libapp.rlib");
    }
}
