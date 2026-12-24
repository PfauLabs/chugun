use std::fs;
use std::process::Command;

use tempfile::TempDir;

#[test]
fn each_call_leaves_one_entry_that_the_spool_command_reads() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn a() -> u32 { 1 }\n").unwrap();
    let spool = dir.path().join("spool");
    for _ in 0..2 {
        let status = Command::new("cargo")
            .args(["check"])
            .current_dir(&root)
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", dir.path().join("store"))
            .env("CHUGUN_SPOOL", &spool)
            .env_remove("CARGO_TARGET_DIR")
            .status()
            .unwrap();
        assert!(status.success());
        fs::remove_dir_all(root.join("target")).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .arg("spool")
        .arg(&spool)
        .output()
        .unwrap();
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.split(" k1=").next().unwrap().to_owned())
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("a Miss exit=0 files=1"), "{lines:?}");
    assert!(lines[1].starts_with("a Hit exit=0 files=1"), "{lines:?}");
}
