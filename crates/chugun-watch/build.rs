use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

/// The C file becomes a dynamic library that the crate embeds. For another system or without a C
/// compiler the library is empty, and chugun then falls back to the source check of macros.
fn main() {
    for file in ["src/line.h", "src/linux.c", "src/macos.c", "build.rs"] {
        println!("cargo:rerun-if-changed={file}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default()).join("watch");
    let var = |name: &str| env::var(name).unwrap_or_default();
    let arch = match var("CARGO_CFG_TARGET_ARCH").as_str() {
        "aarch64" => "arm64".to_owned(),
        other => other.to_owned(),
    };
    let mut cc = Command::new("cc");
    cc.args(["-O2", "-Wall", "-Wextra", "-Werror", "-o"])
        .arg(&out);
    let known = match (
        var("CARGO_CFG_TARGET_OS").as_str(),
        var("CARGO_CFG_TARGET_ENV").as_str(),
    ) {
        ("macos", _) => {
            cc.args(["-dynamiclib", "-mmacosx-version-min=11.0", "-arch", &arch])
                .args(["-install_name", "@rpath/libchugun_watch.dylib"])
                .arg("src/macos.c");
            true
        }
        ("linux", "gnu") if var("HOST") == var("TARGET") => {
            cc.args(["-shared", "-fPIC", "src/linux.c", "-ldl"]);
            true
        }
        _ => false,
    };
    let built = known && cc.status().is_ok_and(|s| s.success());
    if !built && let Err(e) = fs::write(&out, "") {
        println!("cargo:error=cannot write {}: {e}", out.display());
    }
}
