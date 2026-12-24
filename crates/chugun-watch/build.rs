use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

/// The C file becomes a dynamic library that the crate embeds. Without a macOS target or a C
/// compiler the library is empty, and chugun then falls back to the source check of macros.
fn main() {
    println!("cargo:rerun-if-changed=src/watch.c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default()).join("watch.dylib");
    let var = |name: &str| env::var(name).unwrap_or_default();
    let arch = match var("CARGO_CFG_TARGET_ARCH").as_str() {
        "aarch64" => "arm64".to_owned(),
        other => other.to_owned(),
    };
    let built = var("CARGO_CFG_TARGET_OS") == "macos"
        && Command::new("cc")
            .args(["-O2", "-Wall", "-Wextra", "-Werror", "-dynamiclib"])
            .args(["-mmacosx-version-min=11.0", "-arch", &arch])
            .args(["-install_name", "@rpath/libchugun_watch.dylib", "-o"])
            .arg(&out)
            .arg("src/watch.c")
            .status()
            .is_ok_and(|s| s.success());
    if !built && let Err(e) = fs::write(&out, "") {
        println!("cargo:error=cannot write {}: {e}", out.display());
    }
}
