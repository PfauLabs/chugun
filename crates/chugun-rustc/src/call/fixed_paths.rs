//! Finds the reads in the directories of a build that name the same file for each worktree.
//!
//! Cargo gives each worktree its own copy of these directories, so a record names a file there by
//! a token. A path that comes from a literal, or from a variable such as `LIBRARY_PATH`, does not
//! move with the worktree.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use chugun_action::bytes::replace_all;
use chugun_action::digest::Digest;
use chugun_action::record::Read;
use chugun_action::roots::{RootName, TokenPath, absolute};

use crate::depinfo::DepInfo;
use crate::lineage::{is_dylib, is_library};
use crate::session::{self, Session};
use crate::toolchain::Channel;

/// The variables with directories that a linker searches after the ones of its arguments.
const SEARCH_VARIABLES: [&str; 2] = ["LIBRARY_PATH", "LIB"];

/// The libraries that rustc loads through its arguments.
pub struct AddedLibraries<'a> {
    cwd: &'a Path,
    sysroot: &'a Path,
    externs: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
}

impl<'a> AddedLibraries<'a> {
    #[must_use]
    pub fn of(s: &Session<'a>) -> Self {
        let externs = s.unit.externs.iter().filter_map(|e| e.path.as_deref());
        let dirs = s.unit.link_dirs.iter();
        Self {
            cwd: s.cwd,
            sysroot: &s.toolchain.sysroot,
            externs: externs.map(|e| absolute(s.cwd, e)).collect(),
            dirs: dirs
                .filter(|d| d.kind.as_deref() == Some("dependency"))
                .map(|d| absolute(s.cwd, &d.path))
                .collect(),
        }
    }

    #[must_use]
    pub fn holds(&self, file: &Path) -> bool {
        if !is_library(file) {
            return false;
        }
        let path = absolute(self.cwd, file);
        path.starts_with(self.sysroot)
            || self.externs.contains(&path)
            || path.parent().is_some_and(|dir| self.dirs.contains(dir))
    }
}

/// What a run read, by the way that the path came to it.
pub struct Reads<'a> {
    pub dep_info: &'a DepInfo,
    /// The inputs that the key covers.
    pub declared: &'a [(PathBuf, Digest)],
    pub linked: &'a [Read],
    pub by_macros: &'a [Read],
}

/// The read that keeps a record in its build directory, when a path there cannot move.
#[must_use]
pub fn pin(s: &Session<'_>, reads: &Reads<'_>) -> Option<Read> {
    let sources = Sources::of(s, reads);
    let names: Vec<RootName> = [
        session::OUT,
        session::TARGET,
        session::HOST_TARGET,
        session::TEST_TMP,
    ]
    .into_iter()
    .filter(|name| sources.has_fixed_path(name))
    .map(RootName::new)
    .collect();
    (!names.is_empty()).then(|| Read::Roots {
        digest: s.roots.digest_of(&names),
        names,
    })
}

struct Sources<'a> {
    s: &'a Session<'a>,
    reads: &'a Reads<'a>,
    libraries: AddedLibraries<'a>,
    /// The paths in the variables that the macros read.
    macro_values: Vec<PathBuf>,
    /// The paths in all variables that the unit read.
    values: Vec<PathBuf>,
    /// The directories of the variables that the linker reads.
    searched: BTreeSet<PathBuf>,
}

fn path_in(name: &str) -> Option<PathBuf> {
    let value = PathBuf::from(std::env::var_os(name)?);
    value.is_absolute().then_some(value)
}

impl<'a> Sources<'a> {
    fn of(s: &'a Session<'a>, reads: &'a Reads<'a>) -> Self {
        let by_macros = reads.by_macros.iter().filter_map(|read| match read {
            Read::Env { name, .. } => path_in(&name.0),
            _ => None,
        });
        let macro_values: Vec<PathBuf> = by_macros.collect();
        let in_source = reads.dep_info.env_names().filter_map(path_in);
        let searched = SEARCH_VARIABLES.into_iter().filter_map(std::env::var_os);
        Self {
            s,
            reads,
            libraries: AddedLibraries::of(s),
            values: in_source.chain(macro_values.iter().cloned()).collect(),
            macro_values,
            searched: searched
                .flat_map(|dirs| std::env::split_paths(&dirs).collect::<Vec<_>>())
                .collect(),
        }
    }

    fn has_fixed_path(&self, name: &str) -> bool {
        let root_name = [RootName::new(name)];
        let Some(root) = root_name.first().and_then(|n| self.s.roots.root(n)) else {
            return false;
        };
        let below = |path: &PathBuf| path.starts_with(root);
        // The record holds such a value by its place below the root.
        let moved: Vec<&PathBuf> = self.values.iter().filter(|value| below(value)).collect();
        let in_source = self.reads.dep_info.files().iter().any(|file| {
            let path = absolute(self.s.cwd, file);
            let text = path.as_os_str().as_encoded_bytes();
            // The dep-info template replaces text, also in a path that only starts the same.
            let is_replaced = || self.s.roots.contains_root_text(text, &root_name);
            (below(&path) || is_replaced())
                && !self.is_loaded(name, &path)
                && !moved.iter().any(|value| path.starts_with(value))
        });
        in_source
            || self
                .paths(self.reads.linked)
                .any(|path| below(&path) && !self.is_argument_of_link(&path))
            || (!self.macro_values.iter().any(below)
                && self.paths(self.reads.by_macros).any(|path| below(&path)))
    }

    /// On nightly, dep-info also lists the libraries that rustc loaded. On stable, a library there
    /// is a file that a source includes. A unit of the target loads only proc macros of the host.
    fn is_loaded(&self, root: &str, path: &Path) -> bool {
        self.s.toolchain.channel != Channel::Stable
            && (root != session::HOST_TARGET || is_dylib(path))
            && self.libraries.holds(path)
    }

    /// Cargo gives each worktree its own paths in the arguments.
    fn is_argument_of_link(&self, path: &Path) -> bool {
        let Some(dir) = path.parent().filter(|dir| !self.searched.contains(*dir)) else {
            return false;
        };
        let unit = self.s.unit;
        let native = unit.link_dirs.iter().filter(|d| d.is_native_dir());
        let mut values = unit.opts.iter().filter_map(|opt| opt.value.as_deref());
        self.libraries.holds(path)
            || self.reads.declared.iter().any(|(known, _)| known == path)
            || native
                .map(|d| absolute(self.s.cwd, &d.path))
                .any(|d| path.starts_with(d))
            || values.any(|value| names(value, path, dir))
    }

    fn paths<'r>(&'r self, reads: &'r [Read]) -> impl Iterator<Item = PathBuf> + 'r {
        reads.iter().filter_map(|read| {
            let token = match read {
                Read::File { path, .. } | Read::Absent { path } => path.clone(),
                Read::Derived { spec, .. } => TokenPath::parse(spec.0.split_once(':')?.1),
                Read::Env { .. } | Read::Roots { .. } | Read::Unique { .. } => return None,
            };
            self.s.roots.resolve(&token)
        })
    }
}

/// True when an argument holds the path of the file, or ends with its directory, as `-L<dir>` does.
fn names(argument: &OsStr, path: &Path, dir: &Path) -> bool {
    let [argument, path, dir] = [argument, path.as_os_str(), dir.as_os_str()].map(one_separator);
    memchr::memmem::find(&argument, &path).is_some() || argument.ends_with(&dir)
}

/// A path of Windows can hold both separators, and Cargo and rustc do not write the same ones.
fn one_separator(text: &OsStr) -> Cow<'_, [u8]> {
    let text = text.as_encoded_bytes();
    if cfg!(windows) {
        Cow::Owned(replace_all(text, b"/", b"\\"))
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::names;

    #[test]
    fn an_argument_names_a_file_or_its_directory() {
        let dir = Path::new("/t/debug/build/a/out");
        let holds = |argument: &str| names(OsStr::new(argument), &dir.join("a.o"), dir);
        assert!(holds("link-arg=/t/debug/build/a/out/a.o"));
        assert!(holds("link-arg=-L/t/debug/build/a/out"));
        assert!(!holds("link-arg=/t/debug/build/a/out/b.o"));
        assert!(!holds("link-arg=/t/debug/build/b/out/a.o"));
    }

    #[cfg(windows)]
    #[test]
    fn an_argument_names_a_file_with_other_separators() {
        let argument = OsStr::new(r"link-arg=C:\t\debug\build\a/0f/out/a.res");
        let dir = Path::new(r"C:\t\debug\build\a\0f\out");
        assert!(names(argument, &dir.join("a.res"), dir));
    }
}
