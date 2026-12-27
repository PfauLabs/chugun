use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::Deserialize;

use super::package::Package;
use super::{Refused, scan};
use crate::depinfo::DepInfo;
use crate::lineage::{Lineage, unit_stem};
use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::error::{Context, Result};
use chugun_action::roots::absolute;

const GLOBAL: &str = include_str!("../../allowlist/registry.toml");

#[derive(Deserialize)]
struct GlobalFile {
    #[serde(default, rename = "macro")]
    entries: Vec<Entry>,
    #[serde(default)]
    known: Vec<KnownEntry>,
    /// Packages of macros whose expansion can be code of another macro.
    #[serde(default)]
    emitters: BTreeSet<String>,
}

/// Expressions of a package that a review covers in each version of it.
#[derive(Deserialize)]
struct KnownEntry {
    name: String,
    uses: Vec<String>,
    /// The variables that the expressions read.
    #[serde(default)]
    env: Vec<String>,
}

#[derive(Deserialize, Clone)]
struct Entry {
    name: String,
    version: String,
    class: Class,
    reader: Option<String>,
    /// Byte strings that the dylib must not hold. A macro crate has a feature that adds impure
    /// code. That code holds a literal that the feature-off build lacks, so the literal
    /// shows the feature.
    #[serde(default)]
    forbid_literals: Vec<String>,
    /// Packages of the closure that the review covers, as `name-version`.
    #[serde(default)]
    with: Vec<String>,
    /// For the class `watched`: the watched calls whose answers reach the output only as the
    /// place of a file.
    #[serde(default)]
    effects: Vec<String>,
    /// For the class `watched`: the packages, as `name-version`, that ask Cargo for the manifest
    /// of the workspace. The macro links one of them. The versions differ in no code that counts.
    #[serde(default)]
    finds_workspace: Vec<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Class {
    Safe,
    Manifest,
    /// The macro reads `CARGO_MANIFEST_DIR` joined with its string literal argument, and
    /// nothing else.
    Package,
    /// The macro joins `CARGO_MANIFEST_DIR` with an argument, reads the file or the directory at
    /// that path, and names each file to rustc with `include_bytes!` or `include_str!`. Nothing
    /// else of the value reaches the output. Only a watch can attest a run of such a macro.
    Located,
    /// Like `located`. The macro can also call system functions that a watch does not know, such
    /// as those of a database client, but it gets no answer from outside without a watched call.
    Watched,
}

#[derive(Deserialize)]
struct ProjectFile {
    #[serde(default, rename = "workspace-macro")]
    macros: Vec<ProjectEntry>,
}

#[derive(Deserialize)]
struct ProjectEntry {
    name: String,
}

pub struct Allowlist {
    registry: Vec<Entry>,
    known: BTreeMap<String, scan::Known>,
    emitters: BTreeSet<String>,
    workspace: Vec<String>,
    project_root: Option<PathBuf>,
    cargo_home: Option<PathBuf>,
    identity: Digest,
}

/// A proc-macro dylib that a unit can load.
pub struct Macro<'a> {
    pub dylib: &'a Path,
    pub digest: Digest,
    pub cwd: &'a Path,
    pub lineage: &'a Lineage,
}

/// A macro that passed the allowlist. `reader` names the manifest projection spec, if any.
#[derive(Debug, PartialEq, Eq)]
pub struct Attested {
    pub reader: Option<String>,
    /// The variables that the source check found.
    pub env: BTreeSet<String>,
}

impl Attested {
    fn reviewed(reader: Option<String>) -> Self {
        Self {
            reader,
            env: BTreeSet::new(),
        }
    }
}

impl Allowlist {
    /// Loads the global list and the nearest project `chugun.toml` above `cwd`.
    /// The project file lists workspace macros only. Registry macros come from the global list.
    ///
    /// # Errors
    /// Returns an error when a list file cannot be read or parsed.
    pub fn load(cwd: &Path, cargo_home: Option<PathBuf>) -> Result<Self> {
        let global = match std::env::var_os("CHUGUN_ALLOWLIST") {
            Some(path) => fs::read_to_string(&path).context("read CHUGUN_ALLOWLIST")?,
            None => GLOBAL.to_owned(),
        };
        let parsed = toml::from_str::<GlobalFile>(&global).context("parse global allowlist")?;
        let registry = parsed.entries;
        let known = parsed
            .known
            .into_iter()
            .map(|k| Ok((k.name, scan::Known::new(&k.uses, k.env)?)))
            .collect::<std::result::Result<_, Refused>>()
            .map_err(io::Error::other)
            .context("parse the reviewed expressions")?;
        let project = cwd
            .ancestors()
            .map(|d| d.join("chugun.toml"))
            .find(|p| p.is_file());
        let mut identity = KeyHasher::new("allowlist/v1");
        identity.str("global", &global);
        let (workspace, project_root) = match project {
            Some(file) => {
                let text = fs::read_to_string(&file).context(file.display())?;
                identity.str("project", &text);
                let parsed: ProjectFile = toml::from_str(&text).context(file.display())?;
                let names = parsed
                    .macros
                    .into_iter()
                    .map(|m| normalize(&m.name))
                    .collect();
                (names, file.parent().map(Path::to_path_buf))
            }
            None => (Vec::new(), None),
        };
        Ok(Self {
            registry,
            known,
            emitters: parsed.emitters,
            workspace,
            project_root,
            cargo_home,
            identity: identity.finish(),
        })
    }

    /// Digest of the list texts. A change of a list changes every key that relies on it.
    #[must_use]
    pub fn identity(&self) -> Digest {
        self.identity
    }

    /// Resolves the identity of a proc-macro dylib and checks it against the lists. Identity
    /// comes from the dep-info file that Cargo leaves next to the dylib. A macro whose identity cannot be resolved is not attested.
    ///
    /// # Errors
    /// Returns the reason when the macro is not attested.
    pub fn attest(&self, m: &Macro<'_>) -> std::result::Result<Attested, Refused> {
        let stem = unit_stem(m.dylib).ok_or_else(|| Refused::new("macro dylib name"))?;
        let (name, _hash) = stem
            .rsplit_once('-')
            .ok_or_else(|| Refused::new("macro dylib name has no hash"))?;
        let root = fs::read(m.dylib.with_file_name(format!("{stem}.d")))
            .ok()
            .and_then(|text| DepInfo::parse(&text))
            .and_then(|info| root_source(info.files()).cloned())
            .ok_or_else(|| Refused::new(format!("no dep-info for macro {name}")))?;
        let root = absolute(m.cwd, &root);
        if let Some(pkg) = Package::of_root(&root, self.cargo_home.as_deref()) {
            return self.attest_registry(&pkg, name, m);
        }
        let in_project = self
            .project_root
            .as_ref()
            .is_some_and(|p| root.starts_with(p));
        if in_project && self.workspace.contains(&normalize(name)) {
            return Ok(Attested::reviewed(None));
        }
        self.scan(m)
            .map_err(|why| Refused::new(format!("macro {name} is not on the allowlist, and {why}")))
    }

    /// True for a macro of class `located` or `watched` whose reviewed packages are the ones it
    /// links.
    #[must_use]
    pub fn locates(&self, m: &Macro<'_>) -> bool {
        self.reviewed(m, &[Class::Located, Class::Watched])
            .is_some()
    }

    /// The effects that the review of a macro of class `watched` covers. `None` for another macro.
    #[must_use]
    pub fn covered_effects(&self, m: &Macro<'_>) -> Option<&[String]> {
        let entry = self.reviewed(m, &[Class::Watched])?;
        Some(&entry.effects)
    }

    /// True when the review of a macro says that it asks Cargo for the manifest of the workspace.
    #[must_use]
    pub fn finds_workspace(&self, m: &Macro<'_>) -> bool {
        self.reviewed(m, &[Class::Watched])
            .is_some_and(|entry| !entry.finds_workspace.is_empty())
    }

    fn reviewed(&self, m: &Macro<'_>, classes: &[Class]) -> Option<&Entry> {
        let stem = unit_stem(m.dylib)?;
        let (name, _hash) = stem.rsplit_once('-')?;
        let mut entries = self
            .registry
            .iter()
            .filter(|e| classes.contains(&e.class) && normalize(&e.name) == name)
            .peekable();
        entries.peek()?;
        let linked = scan::packages(&m.digest, m.lineage, self.cargo_home.as_deref())?;
        entries.find(|e| {
            linked.contains(&format!("{}-{}", e.name, e.version))
                && e.with.iter().all(|package| linked.contains(package))
                && (e.finds_workspace.is_empty()
                    || e.finds_workspace.iter().any(|p| linked.contains(p)))
        })
    }

    /// The source check: a macro whose closure names no construct that reads the world needs
    /// no list entry. The answer depends only on the dylib, the check and the lists, so it holds
    /// in each worktree, also when the sources of the first one are gone.
    fn scan(&self, m: &Macro<'_>) -> std::result::Result<Attested, Refused> {
        let answer = match m.lineage.verdict(&m.digest, &self.identity) {
            Some(kept) => kept.map_err(Refused::new),
            None => self.scan_sources(m),
        };
        answer.map(|env| Attested { reader: None, env })
    }

    fn scan_sources(&self, m: &Macro<'_>) -> std::result::Result<BTreeSet<String>, Refused> {
        let inputs = scan::Inputs {
            lineage: m.lineage,
            cargo_home: self.cargo_home.as_deref(),
            known: &self.known,
            emitters: &self.emitters,
        };
        let answer = scan::pure(&m.digest, &inputs);
        if answer.as_ref().err().is_none_or(Refused::is_final) {
            let verdict = answer.clone().map_err(|why| why.to_string());
            // Best effort: without the entry the next unit runs the check again.
            let _ = m.lineage.keep_verdict(&m.digest, &self.identity, &verdict);
        }
        answer
    }

    fn attest_registry(
        &self,
        package: &Package,
        name: &str,
        m: &Macro<'_>,
    ) -> std::result::Result<Attested, Refused> {
        let pkg = package.id();
        if normalize(&package.name) != normalize(name) {
            return Err(Refused::new(format!(
                "macro {name} sources belong to {}",
                package.name
            )));
        }
        let Some(entry) = self.registry.iter().find(|e| {
            normalize(&e.name) == normalize(&package.name) && e.version == package.version
        }) else {
            return self.scan(m).map_err(|why| {
                Refused::new(format!("macro {pkg} is not on the allowlist, and {why}"))
            });
        };
        if !entry.forbid_literals.is_empty() {
            let bytes = fs::read(m.dylib)
                .map_err(|e| Refused::new(format!("read macro dylib {name}: {e}")))?;
            if let Some(found) = entry
                .forbid_literals
                .iter()
                .find(|l| holds(&bytes, l.as_bytes()))
            {
                return Err(Refused::new(format!(
                    "macro {pkg} holds the literal {found:?} of a feature that chugun does not support"
                )));
            }
        }
        if matches!(entry.class, Class::Located | Class::Watched) {
            return Err(Refused::new(format!(
                "macro {pkg} reads files, and no watch ran, or it links packages without a review"
            )));
        }
        if entry.class == Class::Package {
            let reader = super::manifest::PACKAGE.to_owned();
            return Ok(Attested::reviewed(Some(reader)));
        }
        let reader = (entry.class == Class::Manifest)
            .then(|| entry.reader.clone())
            .flatten();
        if entry.class == Class::Manifest && reader.is_none() {
            return Err(Refused::new(format!(
                "macro {pkg} has no manifest reader spec"
            )));
        }
        Ok(Attested::reviewed(reader))
    }
}

fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && memchr::memmem::find(haystack, needle).is_some()
}

fn normalize(name: &str) -> String {
    name.replace('-', "_")
}

/// The crate root among the dep-info files. rustc lists the source files from the crate root
/// on. A driver puts its own inputs first: clippy names `clippy.toml`, and a lint driver names
/// its binary. None of them is Rust source.
fn root_source(files: &[PathBuf]) -> Option<&PathBuf> {
    files
        .iter()
        .find(|f| f.extension().is_some_and(|e| e == "rs"))
}
