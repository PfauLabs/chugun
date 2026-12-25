use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use chugun_action::files::present;
use chugun_store::Footprint;
use chugun_store::os::{self, Stat};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Size {
    pub(crate) apparent: u64,
    pub(crate) physical: u64,
}

impl Size {
    pub(crate) fn add(&mut self, other: Size) {
        self.apparent += other.apparent;
        self.physical += other.physical;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Category {
    TestExe,
    BinExe,
    Rlib,
    Rmeta,
    DebugInfo,
    Dylib,
    BuildScriptRun,
    Fingerprint,
    Incremental,
    Other,
}

impl Category {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Category::TestExe => "exe_test",
            Category::BinExe => "exe_bin",
            Category::Rlib => "rlib",
            Category::Rmeta => "rmeta",
            Category::DebugInfo => "debuginfo",
            Category::Dylib => "dylib",
            Category::BuildScriptRun => "build_script_run",
            Category::Fingerprint => "fingerprint",
            Category::Incremental => "incremental",
            Category::Other => "other",
        }
    }
}

pub(crate) type Breakdown = BTreeMap<Category, Size>;

/// The files in and below `paths`. Their place below `base` gives the category. Hardlinked files
/// count once per `seen` set. An executable counts as `executable`. APFS clones are not visible to `lstat`.
pub(crate) fn measure(
    base: &Path,
    paths: impl IntoIterator<Item = PathBuf>,
    executable: Category,
    seen: &mut HashSet<(u64, u64)>,
) -> io::Result<Breakdown> {
    let mut out = Breakdown::new();
    let mut stack: Vec<PathBuf> = paths.into_iter().collect();
    while let Some(path) = stack.pop() {
        // The entry is gone since the listing, so it uses no space.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            match fs::read_dir(&path) {
                Ok(entries) => stack.extend(entries.flatten().map(|e| e.path())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            continue;
        }
        let Some(stat) = present(Stat::with(&path, &meta))? else {
            continue;
        };
        if stat.links > 1 && !seen.insert(stat.inode()) {
            continue;
        }
        let rel = path.strip_prefix(base).unwrap_or(&path);
        let category = classify(rel, os::is_executable(&path, &meta), executable);
        out.entry(category).or_default().add(Size {
            apparent: meta.len(),
            physical: Footprint::of(&path, &meta).bytes,
        });
    }
    Ok(out)
}

fn classify(rel: &Path, can_run: bool, executable: Category) -> Category {
    let in_dsym = rel
        .components()
        .any(|c| c.as_os_str().to_string_lossy().ends_with(".dSYM"));
    let top = rel.components().next().map(Component::as_os_str);
    let ext = rel.extension().and_then(|e| e.to_str());
    let in_state = rel.components().any(|c| c.as_os_str() == "incremental");
    match (top.and_then(|t| t.to_str()), ext) {
        _ if in_state => Category::Incremental,
        _ if in_dsym => Category::DebugInfo,
        (Some("fingerprint" | ".fingerprint"), _) | (_, Some("d")) => Category::Fingerprint,
        (Some("run" | "build"), _) => Category::BuildScriptRun,
        (_, Some("o" | "dwo" | "dwp")) => Category::DebugInfo,
        (_, Some("rlib")) => Category::Rlib,
        (_, Some("rmeta")) => Category::Rmeta,
        (_, Some("dylib" | "so" | "dll")) => Category::Dylib,
        (_, None) if can_run => executable,
        _ => Category::Other,
    }
}
