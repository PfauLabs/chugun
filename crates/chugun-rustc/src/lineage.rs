//! What each library was compiled from. An entry is keyed by the digest of the library, so it
//! holds in every worktree and never goes stale. An entry can be missing, and each user then
//! takes a more conservative path.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::error::{Context, Result};
use chugun_action::files::{self, present};
use chugun_action::hit;
use chugun_action::roots::absolute;
use chugun_action::services::Services;
use chugun_action::snapshot::{Answer, Batch};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::args::{LinkDir, Unit};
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

/// A library by its digest, with both entries of it.
type Attached = (Digest, (Vec<Dependency>, Sources));

fn attachment(dylib: &Path) -> PathBuf {
    dylib.with_extension("lineage")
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
    ) -> Option<std::result::Result<BTreeSet<String>, String>> {
        read(&self.file(dylib, &verdict_part(lists)))
    }

    /// # Errors
    /// Returns an error when the entry cannot be written.
    pub fn keep_verdict(
        &self,
        dylib: &Digest,
        lists: &Digest,
        verdict: &std::result::Result<BTreeSet<String>, String>,
    ) -> io::Result<()> {
        self.write(&self.file(dylib, &verdict_part(lists)), verdict)
    }

    /// The entries of a library and of each library that it was compiled with. `None` when one of
    /// them has no entry.
    fn whole(&self, library: &Digest) -> Option<BTreeMap<Digest, (Vec<Dependency>, Sources)>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![*library];
        while let Some(library) = pending.pop() {
            if found.contains_key(&library) {
                continue;
            }
            let dependencies = self.dependencies(&library)?;
            pending.extend(dependencies.iter().map(|d| d.digest));
            found.insert(library, (dependencies, self.sources(&library)?));
        }
        Some(found)
    }

    /// Keeps the entries of a macro, and of each library that it was compiled with, in a file beside
    /// the dylib. Cargo does not compile the macro again when the store loses its entries.
    /// A macro with a library that has no entry gets no file.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written.
    pub fn attach(&self, dylib: &Path, digest: &Digest) -> io::Result<()> {
        let Some(found) = self.whole(digest) else {
            return Ok(());
        };
        let found: Vec<Attached> = found.into_iter().collect();
        hit::replace_file(&attachment(dylib), &serde_json::to_vec(&found)?)
            .map_err(io::Error::other)
    }

    /// Takes the entries of a macro and of its libraries from the file beside the dylib when
    /// the store lacks one of them, also when an earlier call ended before it wrote all.
    ///
    /// # Errors
    /// Returns an error when the file exists and cannot be read, or an entry cannot be written.
    pub fn recover(&self, dylib: &Path, digest: &Digest) -> io::Result<()> {
        if self.whole(digest).is_some() {
            return Ok(());
        }
        let Some(text) = present(fs::read(attachment(dylib)))? else {
            return Ok(());
        };
        let found: Vec<Attached> = serde_json::from_slice(&text)?;
        // The file of an earlier dylib says nothing about this one.
        if !found.iter().any(|(library, _)| library == digest) {
            return Ok(());
        }
        for (library, (dependencies, sources)) in &found {
            self.record_dependencies(library, dependencies)?;
            self.record_sources(library, sources)?;
        }
        Ok(())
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

/// A directory of `-L` and the paths in it, sorted.
pub struct Listed<'a> {
    pub dir: &'a LinkDir,
    pub files: Vec<PathBuf>,
}

/// What the units of one target directory ask about the libraries in it. All of them ask for the
/// same libraries, so the answers are in two files that each call reads once and appends to.
pub struct Libraries<'a> {
    digests: Batch<'a>,
    lineage: Lineage,
    file: PathBuf,
    /// The stems of the `--extern` libraries by the digest of the library. Like the entries of
    /// [`Lineage`], they never go stale.
    stems: HashMap<Digest, Vec<String>>,
    /// The lines of the stems that the file does not hold yet.
    new: String,
}

impl<'a> Libraries<'a> {
    /// # Errors
    /// Returns an error when a file of earlier answers exists and cannot be read.
    pub fn open(services: &'a Services, target: &Path, sysroot: &Path) -> Result<Self> {
        let name = target.to_string_lossy();
        let lineage = Lineage::new(services);
        let mut h = KeyHasher::new("library-stems/v1");
        h.str("target", &name);
        let file = lineage.dir.join(format!("{}.stems", h.finish().to_hex()));
        let bytes = present(fs::read(&file))
            .context(file.display())?
            .unwrap_or_default();
        Ok(Self {
            digests: services
                .digests
                .batch(&name)?
                .only_below(&[target, sysroot]),
            lineage,
            file,
            // A line that a crash cut is no JSON, also when the next line follows the cut directly.
            stems: bytes
                .split(|b| *b == b'\n')
                .filter_map(|line| serde_json::from_slice(line).ok())
                .collect(),
            new: String::new(),
        })
    }

    /// What a library or another input of a compile holds.
    pub fn answer(&mut self, file: &Path) -> Answer {
        self.digests.answer(file)
    }

    fn dependencies(&mut self, library: &Digest) -> Option<&[String]> {
        if !self.stems.contains_key(library) {
            let found = self.lineage.dependencies(library)?;
            let stems = found
                .iter()
                .map(|d| stem(Path::new(&d.file)))
                .collect::<Option<Vec<String>>>()?;
            self.new += &serde_json::to_string(&(library, &stems)).ok()?;
            self.new.push('\n');
            self.stems.insert(*library, stems);
        }
        self.stems.get(library).map(Vec::as_slice)
    }

    /// Writes the new stems. The digests are for the lookup of a record, which asks for more files.
    #[must_use]
    pub fn into_batch(self) -> Batch<'a> {
        // Best effort: the entries of the lineage stay.
        let _ = files::add_lines(&self.file, &self.new);
        self.digests
    }
}

/// The stems of the libraries that rustc can load for `unit` from its `-L dependency`
/// directories: each `--extern` file, and each crate that the metadata of a loaded crate
/// names. That metadata names only crates that its own compile got with `--extern`.
///
/// `None` when a library has no entry, or when a `-L crate` directory lets a source name a
/// crate that no `--extern` names. Any file in a search directory can then be loaded.
#[must_use]
pub fn closure(
    unit: &Unit,
    listed: &[Listed<'_>],
    libraries: &mut Libraries<'_>,
) -> Option<BTreeSet<String>> {
    if unit
        .link_dirs
        .iter()
        .any(|d| d.kind.as_deref() == Some("crate"))
    {
        return None;
    }
    let on_disk = by_stem(listed);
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
            let Answer::Have(digest) = libraries.answer(file) else {
                return None;
            };
            pending.extend_from_slice(libraries.dependencies(&digest)?);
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
fn by_stem<'a>(listed: &'a [Listed<'_>]) -> BTreeMap<String, Vec<&'a Path>> {
    let mut found: BTreeMap<String, Vec<&Path>> = BTreeMap::new();
    for Listed { files, .. } in listed.iter().filter(|l| l.dir.is_rust_search_dir()) {
        let mut here: BTreeMap<String, Vec<&Path>> = BTreeMap::new();
        for path in files.iter().filter(|p| is_library(p)) {
            if let Some(stem) = stem(path) {
                here.entry(stem).or_default().push(path);
            }
        }
        for (stem, mut files) in here {
            let is_meta = |p: &&Path| p.extension() == Some(OsStr::new("rmeta"));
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

#[cfg(test)]
mod tests {
    use std::fs;

    use chugun_action::digest::Digest;
    use chugun_action::services::Services;

    use super::{Dependency, Lineage, Sources};

    /// A kill in a recovery, or the age of an entry, can leave any part of the entries.
    #[test]
    fn a_recovery_completes_what_an_earlier_one_left() {
        let dir = tempfile::tempdir().unwrap();
        let services = Services::at(dir.path().join("store")).unwrap();
        let lineage = Lineage::new(&services);
        let dylib = dir.path().join("libpm-1.dylib");
        let [root, linked] = [b"root", b"link"].map(|bytes| Digest::of(bytes));
        let externs = vec![Dependency {
            file: "liblinked-1.rlib".to_owned(),
            digest: linked,
        }];
        let sources = |name: &str| Sources(vec![(name.into(), Digest::of(name.as_bytes()))]);
        lineage.record_dependencies(&root, &externs).unwrap();
        lineage.record_sources(&root, &sources("root.rs")).unwrap();
        lineage.record_dependencies(&linked, &[]).unwrap();
        lineage
            .record_sources(&linked, &sources("link.rs"))
            .unwrap();
        lineage.attach(&dylib, &root).unwrap();
        for (library, part) in [
            (&root, "externs"),
            (&root, "sources"),
            (&linked, "externs"),
            (&linked, "sources"),
        ] {
            fs::remove_file(lineage.file(library, part)).unwrap();
            lineage.recover(&dylib, &root).unwrap();
            assert_eq!(lineage.dependencies(&root), Some(externs.clone()));
            assert_eq!(lineage.sources(&root), Some(sources("root.rs")));
            assert_eq!(lineage.dependencies(&linked), Some(Vec::new()));
            assert_eq!(lineage.sources(&linked), Some(sources("link.rs")));
        }
    }
}
