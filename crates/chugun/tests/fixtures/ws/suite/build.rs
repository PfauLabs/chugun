use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=native.txt");
    let value = fs::read_to_string("native.txt").unwrap();
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("native.rs");
    fs::write(out, format!("pub const NATIVE: u32 = {};", value.trim())).unwrap();
}
