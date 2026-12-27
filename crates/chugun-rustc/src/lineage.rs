//! What each library was compiled from. An entry is keyed by the digest of the library, so it
//! holds in every worktree and never goes stale. An entry can be missing, and each user then
//! takes a more conservative path.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::hit;
use chugun_action::roots::absolute;
use chugun_action::services::Services;
use chugun_action::snapshot::Answer;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::args::Unit;
use crate::key::{PRODUCER, PRODUCER_TAG};

/// A library that Cargo passed to a compile with `--extern`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// The file name, which holds the crate name and the hash of Cargo.
    pub file: String,
    pub digest: Digest,
}

impl Dependency {
    /// A proc macro. A crate that loads it does not load its dependencies.
    #[must_use]
    pub fn is_macro(&self) -> bool {
        is_dylib(Path::new(&self.file))
    }
}

/// The files that rustc read for a crate, from its dep-info. The crate root is the first Rust
/// file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources(pub Vec<(PathBuf, Digest)>);

impl Sources {
    /// The crate root.
    #[must_use]
    pub fn root(&self) -> Option<&Path> {
        let mut paths = self.0.iter().map(|(path, _)| path.as_path());
        paths.find(|path| path.extension().is_some_and(|e| e == "rs"))
    }
}

pub struct Lineage {
    dir: PathBuf,
}

impl Lineage {
    #[must_use]
    pub fn new(services: &Services) -> Self {
        Self {
            dir: services.root.join("lineage"),
        }
    }

    #[must_use]
    pub fn dependencies(&self, library: &Digest) -> Option<Vec<Dependency>> {
        read(&self.file(library, "externs"))
    }

    #[must_use]
    pub fn sources(&self, library: &Digest) -> Option<Sources> {
        read(&self.file(library, "sources"))
    }

    /// # Errors
    /// Returns an error when the entry cannot be written.
    pub fn record_dependencies(&self, library: &Digest, found: &[Dependency]) -> io::Result<()> {
        self.write(&self.file(library, "externs"), &found)
    }

    /// # Errors
    /// Returns an error when the entry cannot be written.
    pub fn record_sources(&self, library: &Digest, found: &Sources) -> io::Result<()> {
        self.write(&self.file(library, "sources"), found)
    }

    /// The answer of an earlier source check of a macro: the variables that it reads, or why it is
    /// refused. `lists` names the lists that the answer rests on.
    #[must_use]
    pub fn verdict(
        &self,
        dylib: &Digest,
        lists: &Digest,
    ) -> Option<Result<BTreeSet<String>, String>> {
        read(&self.file(dylib, &verdict_part(lists)))
    }

    /// # Errors
    /// Returns an error when the entry cannot be written.
    pub fn keep_verdict(
        &self,
        dylib: &Digest,
        lists: &Digest,
        verdict: &Result<BTreeSet<String>, String>,
    ) -> io::Result<()> {
        self.write(&self.file(dylib, &verdict_part(lists)), verdict)
    }

    /// A property of a library that depends only on its bytes and on this build of chugun.
    pub fn remember(&self, library: &Digest, name: &str, find: impl FnOnce() -> bool) -> bool {
        let file = self.file(library, &format!("{name}-{PRODUCER_TAG}"));
        read(&file).unwrap_or_else(|| {
            let found = find();
            // Best effort: without the entry the next unit asks again.
            let _ = self.write(&file, &found);
            found
        })
    }

    fn file(&self, library: &Digest, part: &str) -> PathBuf {
        self.dir.join(format!("{}.{part}", library.to_hex()))
    }

    fn write(&self, file: &Path, value: &impl Serialize) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        hit::replace_file(file, &serde_json::to_vec(value)?).map_err(io::Error::other)
    }
}

fn verdict_part(lists: &Digest) -> String {
    let mut h = KeyHasher::new("macro-verdict/v1");
    h.str("producer", PRODUCER);
    h.digest("lists", lists);
    format!("macro-{}", h.finish().short::<8>())
}

fn read<T: DeserializeOwned>(file: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

/// The `--extern` files with the digests that the key holds.
#[must_use]
pub fn dependencies(unit: &Unit, cwd: &Path, known: &[(PathBuf, Digest)]) -> Vec<Dependency> {
    let known: HashMap<&Path, Digest> = known.iter().map(|(p, d)| (p.as_path(), *d)).collect();
    unit.externs
        .iter()
        .filter_map(|e| e.path.as_deref())
        .filter_map(|path| {
            Some(Dependency {
                file: path.file_name()?.to_str()?.to_owned(),
                digest: *known.get(absolute(cwd, path).as_path())?,
            })
        })
        .collect()
}

/// The stems of the libraries that rustc can load for `unit` from its `-L dependency`
/// directories: each `--extern` file, and each crate that the metadata of a loaded crate
/// names. That metadata names only crates that its own compile got with `--extern`.
///
/// `None` when a library has no entry, or when a `-L crate` directory lets a source name a
/// crate that no `--extern` names. Any file in a search directory can then be loaded.
#[must_use]
pub fn closure(unit: &Unit, cwd: &Path, services: &Services) -> Option<BTreeSet<String>> {
    if unit
        .link_dirs
        .iter()
        .any(|d| d.kind.as_deref() == Some("crate"))
    {
        return None;
    }
    let lineage = Lineage::new(services);
    let on_disk = libraries(unit, cwd);
    let mut pending: Vec<String> = unit
        .externs
        .iter()
        .filter_map(|e| e.path.as_deref())
        .map(stem)
        .collect::<Option<_>>()?;
    let mut seen = BTreeSet::new();
    while let Some(stem) = pending.pop() {
        if !seen.insert(stem.clone()) {
            continue;
        }
        for file in on_disk.get(&stem)? {
            if is_dylib(file) {
                continue;
            }
            let Answer::Have(digest) = services.digests.answer(file) else {
                return None;
            };
            for dependency in lineage.dependencies(&digest)? {
                pending.push(self::stem(Path::new(&dependency.file))?);
            }
        }
    }
    Some(seen)
}

/// `direct`, and each library that one of them was compiled with, as far as the entries tell.
/// Each digest is the content that the library had when a compile before this one read it.
#[must_use]
pub fn compiled_with(direct: &[Dependency], lineage: &Lineage) -> HashMap<String, Vec<Digest>> {
    let mut found: HashMap<String, Vec<Digest>> = HashMap::new();
    let mut pending = direct.to_vec();
    while let Some(library) = pending.pop() {
        let digests = found.entry(library.file.clone()).or_default();
        if digests.contains(&library.digest) {
            continue;
        }
        digests.push(library.digest);
        if !library.is_macro() {
            pending.extend(lineage.dependencies(&library.digest).unwrap_or_default());
        }
    }
    found
}

/// The library files in the `-L dependency` directories by stem. An `.rmeta` stands for its
/// `.rlib`, which another process may still write.
fn libraries(unit: &Unit, cwd: &Path) -> BTreeMap<String, Vec<PathBuf>> {
    let mut found: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for dir in unit.link_dirs.iter().filter(|d| d.is_rust_search_dir()) {
        let mut here: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for entry in fs::read_dir(absolute(cwd, &dir.path))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if let (true, Some(stem)) = (is_library(&path), stem(&path)) {
                here.entry(stem).or_default().push(path);
            }
        }
        for (stem, mut files) in here {
            let is_meta = |p: &PathBuf| p.extension() == Some(OsStr::new("rmeta"));
            if files.iter().any(is_meta) {
                files.retain(is_meta);
            }
            found.entry(stem).or_default().extend(files);
        }
    }
    found
}

/// A file that rustc can load as a crate.
#[must_use]
pub fn is_library(path: &Path) -> bool {
    let kind = path.extension().and_then(OsStr::to_str);
    matches!(kind, Some("rlib" | "rmeta")) || is_dylib(path)
}

/// A static library. MSVC also gives the name `.lib` to the import library of a DLL.
#[must_use]
pub fn is_archive(path: &Path) -> bool {
    let kind = path.extension().and_then(OsStr::to_str);
    kind == Some("a") || cfg!(windows) && kind == Some("lib")
}

#[must_use]
pub fn is_dylib(path: &Path) -> bool {
    matches!(
        path.extension().and_then(OsStr::to_str),
        Some("dylib" | "so" | "dll")
    )
}

/// The crate name and the hash of Cargo in the name of a library. A DLL has no `lib` before them.
#[must_use]
pub fn unit_stem(library: &Path) -> Option<&str> {
    let stem = library.file_stem()?.to_str()?;
    if library.extension().is_some_and(|kind| kind == "dll") {
        return Some(stem);
    }
    stem.strip_prefix("lib")
}

/// The file name without its extension, which holds the crate name and the hash of Cargo.
#[must_use]
pub fn stem(path: &Path) -> Option<String> {
    Some(path.file_stem()?.to_str()?.to_owned())
}
