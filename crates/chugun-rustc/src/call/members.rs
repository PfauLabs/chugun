//! Whether a unit belongs to a package that Cargo counts as a workspace member.
//!
//! Cargo wraps exactly these units with a workspace wrapper. Members are not only the entries
//! of `members`: a path dependency inside the workspace directory is a member too, unless
//! `exclude` names it. Only Cargo resolves this, so chugun asks `cargo metadata --no-deps`.

use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::os;
use serde::Deserialize;

#[derive(Debug, PartialEq, Eq)]
pub enum Membership {
    Member,
    NotMember,
    /// Cargo could not answer. The caller must not cache.
    Unknown,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    manifest_path: PathBuf,
}

/// Packages of a registry or a git checkout are never members, and need no question to Cargo.
fn is_foreign_source(manifest_dir: &Path, cargo_home: Option<&Path>) -> bool {
    cargo_home.is_some_and(|home| {
        manifest_dir.starts_with(home.join("registry").join("src"))
            || manifest_dir.starts_with(home.join("git").join("checkouts"))
    })
}

#[must_use]
pub fn of(manifest_dir: &Path, cwd: &Path, cargo_home: Option<&Path>) -> Membership {
    if is_foreign_source(manifest_dir, cargo_home) {
        return Membership::NotMember;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .arg("--manifest-path")
        .arg(cwd.join("Cargo.toml"))
        .current_dir(cwd)
        .env("RUSTC_WRAPPER", "")
        .env("CARGO_BUILD_RUSTC_WRAPPER", "")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")
        .output();
    let Ok(output) = output else {
        return Membership::Unknown;
    };
    let Ok(metadata) = serde_json::from_slice::<Metadata>(&output.stdout) else {
        return Membership::Unknown;
    };
    let Ok(wanted) = os::canonical(manifest_dir.join("Cargo.toml")) else {
        return Membership::Unknown;
    };
    let member = metadata
        .packages
        .iter()
        .any(|p| os::canonical(&p.manifest_path).is_ok_and(|m| m == wanted));
    if member {
        Membership::Member
    } else {
        Membership::NotMember
    }
}
