use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

/// Sources, relative to `crates/`, whose content decides what a key or a record means.
pub const SOURCES: &[&str] = &[
    "chugun-action/src/state/digest.rs",
    "chugun-action/src/state/record.rs",
    "chugun-action/src/state/roots.rs",
    "chugun-action/src/state/snapshot.rs",
    "chugun-action/src/hit.rs",
    "chugun-rustc/build/identity.rs",
    "chugun-rustc/src/args.rs",
    "chugun-rustc/src/call/clippy.rs",
    "chugun-rustc/src/depinfo.rs",
    "chugun-rustc/src/gather.rs",
    "chugun-rustc/src/incremental/mod.rs",
    "chugun-rustc/src/incremental/seed.rs",
    "chugun-rustc/src/key.rs",
    "chugun-rustc/src/lineage.rs",
    "chugun-rustc/src/link/gnu.rs",
    "chugun-rustc/src/link/ld64.rs",
    "chugun-rustc/src/link/mod.rs",
    "chugun-rustc/src/link_report.rs",
    "chugun-rustc/src/loader.rs",
    "chugun-rustc/src/macros/allowlist.rs",
    "chugun-rustc/src/macros/manifest.rs",
    "chugun-rustc/src/macros/observe.rs",
    "chugun-rustc/src/macros/reach.rs",
    "chugun-rustc/src/macros/scan.rs",
    "chugun-rustc/src/path_mode.rs",
    "chugun-rustc/src/policy.rs",
    "chugun-rustc/src/publish.rs",
    "chugun-rustc/src/call/toolchain.rs",
    "chugun-watch/src/elf.rs",
    "chugun-watch/src/imports.rs",
    "chugun-watch/src/lib.rs",
    "chugun-watch/src/line.h",
    "chugun-watch/src/linux.c",
    "chugun-watch/src/macos.c",
];

fn hash_file(hasher: &mut Sha256, name: &str, path: &Path) -> io::Result<()> {
    let bytes =
        fs::read(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(&bytes);
    Ok(())
}

fn hex_digest(hasher: Sha256) -> String {
    hasher.finalize().iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

/// Hex SHA-256 over the name and the bytes of each file, length-prefixed.
pub fn digest(crates: &Path, files: &[&str]) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for name in files {
        hash_file(&mut hasher, name, &crates.join(name))?;
    }
    Ok(hex_digest(hasher))
}

/// Hex SHA-256 for a standalone packaged crate where sibling workspace crates are absent.
pub fn package_digest(manifest_dir: &Path, version: &str) -> io::Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"crate-version\0");
    hasher.update((version.len() as u64).to_le_bytes());
    hasher.update(version.as_bytes());
    for name in SOURCES {
        if let Some(rel) = name.strip_prefix("chugun-rustc/") {
            hash_file(&mut hasher, name, &manifest_dir.join(rel))?;
        }
    }
    Ok(hex_digest(hasher))
}
