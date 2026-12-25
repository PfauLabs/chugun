//! The reads that stand for the answer of `cargo locate-project --workspace`.
//!
//! The library `proc-macro-crate` asks Cargo for the manifest of the workspace, to find the name
//! that a dependency has in the package. The watch sees which manifests the macro opened, but not
//! what Cargo looked at to find them.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::record::Read;
use chugun_watch::{Access, Event};

use super::observe::{ABOVE, Fault, Scene, content, derived_read, is_input_of_child};

const MANIFEST: &str = "Cargo.toml";

/// The reads for the macro of `image`. Without them, a new manifest between the package and the
/// workspace, or above both, could change the answer of Cargo and leave the record valid.
///
/// # Errors
/// Returns an error when no read describes how Cargo found the workspace.
pub fn reads(image: &Path, events: &[Event], scene: &Scene<'_>) -> Result<Vec<Read>, Fault> {
    let Some(package) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    let own = package.join(MANIFEST);
    let opened: BTreeSet<&Path> = events
        .iter()
        .filter(|event| event.image == image)
        .filter_map(|event| match &event.access {
            Access::Open(path) if !is_input_of_child(image, path, scene) => Some(path.as_path()),
            _ => None,
        })
        .collect();
    if !opened.contains(own.as_path()) {
        return Ok(Vec::new());
    }
    let others: Vec<&Path> = opened.into_iter().filter(|path| *path != own).collect();
    if others.is_empty() {
        return alone(image, &own, scene);
    }
    let is_root = |path: &&Path| *path == scene.cwd.join(MANIFEST);
    if !others.iter().all(is_root) || !package.starts_with(scene.cwd) {
        return Err(refused(image, "names a workspace elsewhere"));
    }
    // Cargo builds the package from this workspace, so it is a member. Cargo takes the first
    // workspace above the package that has it.
    package
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != scene.cwd)
        .map(|dir| content(&dir.join(MANIFEST), scene))
        .collect()
}

/// The macro read only the manifest of the package: it is the workspace, or Cargo found none.
fn alone(image: &Path, own: &Path, scene: &Scene<'_>) -> Result<Vec<Read>, Fault> {
    let text = fs::read_to_string(own).map_err(|_| Fault::Unreadable(own.to_path_buf()))?;
    let manifest: toml::Table = text
        .parse()
        .map_err(|why| refused(image, &format!("fails: {why}")))?;
    // The macro takes the manifest of the package also when Cargo fails.
    if manifest.contains_key("workspace") {
        return Ok(Vec::new());
    }
    let points_away = manifest
        .get("package")
        .is_some_and(|package| package.get("workspace").is_some());
    if points_away || own.parent() != Some(scene.cwd) {
        return Err(refused(image, "finds no workspace"));
    }
    let above = scene.cwd.ancestors().skip(1);
    let mut above = above.map(|dir| dir.join(MANIFEST).try_exists());
    if !above.all(|answer| matches!(answer, Ok(false))) {
        return Err(refused(image, "passes over a manifest"));
    }
    Ok(vec![derived_read(ABOVE, own, scene)?])
}

/// No read describes how Cargo came to its answer.
fn refused(image: &Path, answer: &str) -> Fault {
    Fault::Effect {
        image: image.to_path_buf(),
        what: format!("`cargo locate-project`, which {answer}"),
    }
}
