use std::io;
use std::path::{Path, PathBuf};

use chugun_action::coord::Coord;

/// The paths that live chugun sessions hold. Without a readable store the answer is an error, so
/// a delete never runs when it cannot see the leases.
pub(crate) fn leased_paths(store: &Path) -> io::Result<Vec<PathBuf>> {
    let other = |e: chugun_action::error::Error| io::Error::other(e.to_string());
    let coord = Coord::open(store).map_err(other)?;
    Ok(coord
        .scan_leases()
        .map_err(other)?
        .paths
        .into_iter()
        .collect())
}

pub(crate) fn holds(leased: &[PathBuf], dir: &Path) -> bool {
    leased
        .iter()
        .any(|path| path.starts_with(dir) || dir.starts_with(path))
}
