use std::path::{Path, PathBuf};

use crate::program;

/// A `RUSTC_WRAPPER` that puts `flags` before the arguments of Cargo.
pub fn wrapper(path: &Path, flags: &[String]) -> PathBuf {
    let source = format!(
        "fn main() {{\n\
         let mut args = std::env::args_os().skip(1);\n\
         let mut rustc = std::process::Command::new(args.next().unwrap());\n\
         let status = rustc.args({flags:?}).args(args).status().unwrap();\n\
         std::process::exit(status.code().unwrap_or(1));\n}}\n"
    );
    program::compile(Path::new("rustc"), path, &source)
}
