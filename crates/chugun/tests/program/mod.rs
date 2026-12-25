use std::env::consts::EXE_EXTENSION;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Compiles a program for a test and returns its path.
pub fn compile(rustc: &Path, path: &Path, source: &str) -> PathBuf {
    let from = path.with_extension("rs");
    let to = path.with_extension(EXE_EXTENSION);
    fs::write(&from, source).unwrap();
    let mut command = Command::new(rustc);
    command.args(["--edition=2024", "-o"]).args([&to, &from]);
    assert!(command.status().unwrap().success());
    to
}
