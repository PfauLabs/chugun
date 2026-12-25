use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(rx_attr_ir)");
    println!("cargo::rustc-check-cfg=cfg(rx_entrypoint)");
    println!("cargo::rustc-check-cfg=cfg(rx_use_tree)");
    println!("cargo::rustc-check-cfg=cfg(rx_const_struct)");
    let rustc = std::env::var("RUSTC").expect("cargo sets RUSTC");
    let out = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .expect("rustc runs");
    let sysroot = PathBuf::from(String::from_utf8(out.stdout).expect("utf-8").trim());
    let lib = sysroot.join("lib");
    println!("cargo::rustc-link-search=native={}", lib.display());
    println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{}", lib.display());
    println!(
        "cargo::rustc-env=CHUGUN_RX_RUSTC={}",
        sysroot.join("bin/rustc").display()
    );
    let compiler = sysroot.join("lib/rustlib/rustc-src/rust/compiler");
    let hir = compiler.join("rustc_hir/src");
    if compiler.join("rustc_attr_ir").is_dir() {
        println!("cargo::rustc-cfg=rx_attr_ir");
    }
    if source(&compiler.join("rustc_driver_impl/src/lib.rs")).contains("pub fn compiler_entrypoint")
    {
        println!("cargo::rustc-cfg=rx_entrypoint");
    }
    if source(&hir.join("def.rs")).contains("\n    Const {") {
        println!("cargo::rustc-cfg=rx_const_struct");
    }
    if source(&hir.join("hir.rs")).contains("pub struct UseTree<'hir>") {
        println!("cargo::rustc-cfg=rx_use_tree");
    }
    println!("cargo::rerun-if-changed=build.rs");
}

/// Without the text, the build goes on for the older form of the compiler.
fn source(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| {
        println!("cargo::warning=cannot read {}: {e}", path.display());
        String::new()
    })
}
