use std::path::PathBuf;

#[path = "build/identity.rs"]
mod identity;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = manifest.join("..");
    let result = if crates.join("chugun-action").is_dir() {
        for source in identity::SOURCES {
            println!("cargo:rerun-if-changed=../{source}");
        }
        identity::digest(&crates, identity::SOURCES)
    } else {
        for source in identity::SOURCES {
            if let Some(rel) = source.strip_prefix("chugun-rustc/") {
                println!("cargo:rerun-if-changed={rel}");
            }
        }
        identity::package_digest(&manifest, env!("CARGO_PKG_VERSION"))
    };
    match result {
        Ok(producer) => println!("cargo:rustc-env=CHUGUN_PRODUCER={producer}"),
        Err(e) => {
            eprintln!("cannot hash producer sources: {e}");
            std::process::exit(1);
        }
    }
}
