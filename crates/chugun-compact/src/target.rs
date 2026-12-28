//! The files of a Cargo target directory that a compressed copy can replace.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::files::present;
use chugun_action::worktree::Manifest;
use chugun_store::os::{self, Stat};

use crate::disk;
use crate::place::Loose;

/// The directories of a profile where Cargo and rustc put what they make.
const OWN: [&str; 4] = ["build", "deps", "examples", "incremental"];

/// The names of what rustc makes. A test can write its own files beside its program.
const MADE: [&str; 7] = ["a", "d", "dylib", "o", "pdb", "rlib", "rmeta"];

/// The profile directories in which chugun served a unit.
#[must_use]
pub fn profiles(manifest: &Manifest) -> BTreeSet<PathBuf> {
    let profile = |unit: &String| {
        let above = Path::new(unit).ancestors();
        let layout = above
            .filter(|a| a.ends_with("build") || a.ends_with("deps"))
            .last()?;
        Some(manifest.target.join(layout.parent()?))
    };
    manifest.present.iter().filter_map(profile).collect()
}

/// One file as the listing saw it.
struct Found {
    path: PathBuf,
    meta: Metadata,
    stat: Stat,
}

/// What a profile holds.
pub struct Contents {
    /// The files that rustc made.
    own: Vec<Found>,
    /// The files beside their directories. Cargo puts a program there, as a link or as a copy.
    /// Any other file can belong to a program that writes to it now.
    top: Vec<Found>,
}

impl Contents {
    /// # Errors
    /// Returns an error when a directory cannot be listed.
    pub fn of(profile: &Path) -> io::Result<Self> {
        let (mut own, mut top) = (Vec::new(), Vec::new());
        let mut dirs: Vec<PathBuf> = OWN.iter().map(|dir| profile.join(dir)).collect();
        while let Some(dir) = dirs.pop() {
            if !is_out_dir(&dir) {
                list(&dir, &mut own, &mut dirs)?;
            }
        }
        let sessions = profile.join("incremental");
        own.retain(|f: &Found| f.path.starts_with(&sessions) || is_made(&f.path, &f.meta));
        list(profile, &mut top, &mut Vec::new())?;
        Ok(Self { own, top })
    }

    /// The files that are worth a compressed copy, with all their names. A file with a name
    /// outside the profile stays as it is, because two copies would take more space than one.
    pub fn loose(&self) -> Vec<Loose> {
        let mut inodes: BTreeMap<(u64, u64), (&Found, BTreeSet<&PathBuf>)> = BTreeMap::new();
        for file in &self.own {
            let (_, names) = inodes
                .entry(file.stat.inode())
                .or_insert((file, BTreeSet::new()));
            names.insert(&file.path);
        }
        for file in &self.top {
            if let Some((_, names)) = inodes.get_mut(&file.stat.inode()) {
                names.insert(&file.path);
            }
        }
        let mut found = Vec::new();
        for (file, mut names) in inodes.into_values() {
            let complete = u64::try_from(names.len()).is_ok_and(|n| n == file.stat.links);
            if complete
                && let Some(path) = names.pop_first()
                && disk::is_loose(path, &file.meta)
            {
                found.push(Loose {
                    path: path.clone(),
                    other_names: names.into_iter().cloned().collect(),
                });
            }
        }
        found
    }

    /// Each file that a compression can have worked on.
    pub fn worth(self) -> impl Iterator<Item = PathBuf> {
        let files = self.own.into_iter().chain(self.top);
        files.filter(|f| disk::is_worth(&f.meta)).map(|f| f.path)
    }

    /// The files at the top, each with the made files that it could be a copy of.
    pub fn copies(&self) -> Vec<(Loose, Vec<&Path>)> {
        let single = |f: &&Found| f.stat.links == 1 && disk::is_loose(&f.path, &f.meta);
        self.top
            .iter()
            .filter(single)
            .map(|found| {
                let length = found.meta.len();
                let same_length = self.own.iter().filter(|own| own.meta.len() == length);
                let file = Loose {
                    path: found.path.clone(),
                    other_names: Vec::new(),
                };
                (file, same_length.map(|own| own.path.as_path()).collect())
            })
            .collect()
    }
}

/// The `OUT_DIR` of a build script: `build/<unit>/out`, or `build/<package>/<hash>/out` beside a
/// directory `run`. A program can write to a file there while it runs, and Cargo looks at the
/// time of a directory there when a build script asks for it.
fn is_out_dir(dir: &Path) -> bool {
    let Some(unit) = dir.parent().filter(|_| dir.ends_with("out")) else {
        return false;
    };
    unit.parent().is_some_and(|above| above.ends_with("build")) || unit.join("run").is_dir()
}

fn is_made(path: &Path, meta: &Metadata) -> bool {
    let kind = path.extension().and_then(|kind| kind.to_str());
    os::is_executable(path, meta) || kind.is_some_and(|kind| MADE.contains(&kind))
}

fn list(dir: &Path, files: &mut Vec<Found>, dirs: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in present(fs::read_dir(dir))?.into_iter().flatten() {
        let path = entry?.path();
        match present(fs::symlink_metadata(&path))? {
            Some(meta) if meta.is_dir() => dirs.push(path),
            Some(meta) => {
                let stat = present(Stat::with(&path, &meta))?;
                files.extend(stat.map(|stat| Found { path, meta, stat }));
            }
            None => {}
        }
    }
    Ok(())
}
