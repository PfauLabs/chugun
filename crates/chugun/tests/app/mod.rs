use std::fs;
use std::path::Path;
use std::process::Command;

/// A package with a library and a program.
pub fn write(root: &Path) {
    fs::create_dir_all(root.join("src")).unwrap();
    for (name, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        ("src/lib.rs", "pub fn n() -> u32 { 1 }\n"),
        (
            "src/main.rs",
            "fn main() { println!(\"answer {}\", app::n()); }\n",
        ),
    ] {
        fs::write(root.join(name), text).unwrap();
    }
}

/// A program that uses the store and the settings in `base`.
pub fn command(program: &str, base: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
        .env("CHUGUN_STORE", base.join("store"))
        .env("CHUGUN_CONFIG", base.join("config.toml"))
        .env("CHUGUN_STORE_FLOOR_GB", "0")
        .env("CHUGUN_SPECULATE", "off")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS");
    command
}
