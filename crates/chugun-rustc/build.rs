use std::path::PathBuf;

#[path = "build/identity.rs"]
mod identity;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = manifest.join("..");
    for source in identity::SOURCES {
        println!("cargo:rerun-if-changed=../{source}");
    }
    match identity::digest(&crates, identity::SOURCES) {
        Ok(producer) => println!("cargo:rustc-env=CHUGUN_PRODUCER={producer}"),
        Err(e) => {
            eprintln!("cannot hash producer sources: {e}");
            std::process::exit(1);
        }
    }
}
