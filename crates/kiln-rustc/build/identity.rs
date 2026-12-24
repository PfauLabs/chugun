use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

/// Sources, relative to `crates/`, whose content decides what a key or a record means.
pub const SOURCES: &[&str] = &[
    "kiln-action/src/state/digest.rs",
    "kiln-action/src/state/record.rs",
    "kiln-action/src/state/roots.rs",
    "kiln-action/src/state/snapshot.rs",
    "kiln-action/src/hit.rs",
    "kiln-rustc/build/identity.rs",
    "kiln-rustc/src/args.rs",
    "kiln-rustc/src/call/clippy.rs",
    "kiln-rustc/src/depinfo.rs",
    "kiln-rustc/src/gather.rs",
    "kiln-rustc/src/incremental/mod.rs",
    "kiln-rustc/src/incremental/seed.rs",
    "kiln-rustc/src/key.rs",
    "kiln-rustc/src/lineage.rs",
    "kiln-rustc/src/link.rs",
    "kiln-rustc/src/link_report.rs",
    "kiln-rustc/src/loader.rs",
    "kiln-rustc/src/macros/allowlist.rs",
    "kiln-rustc/src/macros/manifest.rs",
    "kiln-rustc/src/macros/observe.rs",
    "kiln-rustc/src/macros/reach.rs",
    "kiln-rustc/src/macros/scan.rs",
    "kiln-rustc/src/path_mode.rs",
    "kiln-rustc/src/policy.rs",
    "kiln-rustc/src/publish.rs",
    "kiln-rustc/src/call/toolchain.rs",
    "kiln-watch/src/imports.rs",
    "kiln-watch/src/lib.rs",
    "kiln-watch/src/watch.c",
];

/// Hex SHA-256 over the name and the bytes of each file, length-prefixed.
pub fn digest(crates: &Path, files: &[&str]) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for name in files {
        let path = crates.join(name);
        let bytes = fs::read(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hasher.finalize().iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    }))
}
