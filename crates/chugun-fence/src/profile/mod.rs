use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

mod rules;

pub use chugun_seccomp::Rules;

const KILL: &str = "(with send-signal SIGKILL)";

/// The `sysctl` names that a Rust test binary reads at start and in a run. Each value is part of
/// the test key (`host::values`).
pub(crate) const SYSCTL_ALLOWED: &[&str] = &[
    "hw.ncpu",
    "hw.pagesize_compat",
    "kern.bootargs",
    "kern.iossupportversion",
    "kern.osproductversion",
    "kern.osvariant_status",
    "security.mac.lockdown_mode_state",
];

const SEALED_LITERAL: &[&str] = &["/"];
const SEALED_TREES: &[&str] = &["/System", "/usr"];
const LOADER_LITERALS: &[&str] = &["/dev/dtracehelper"];
const LOADER_TREES: &[&str] = &["/AppleInternal"];

#[derive(Debug, PartialEq, Eq)]
pub enum ProfileError {
    NotAbsolute(PathBuf),
    Unquotable(PathBuf),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(p) => write!(f, "fence path is not absolute: {}", p.display()),
            Self::Unquotable(p) => write!(f, "fence path cannot be quoted: {}", p.display()),
        }
    }
}

impl std::error::Error for ProfileError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub deny_fork: bool,
    pub deny_existence: bool,
    /// Allows `system-info` and metadata of each ancestor, so a test can list a directory and
    /// canonicalize a path. Both expose state that the key does not hold, so the default is off.
    pub listing: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            deny_fork: true,
            deny_existence: true,
            listing: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Grants {
    pub exec_dir: PathBuf,
    pub binary: String,
    pub roots: Vec<PathBuf>,
    pub temp: Option<PathBuf>,
    pub images: Vec<PathBuf>,
    pub denied_trees: Vec<PathBuf>,
    pub denied_files: Vec<PathBuf>,
    /// Paths that a process looks up outside the test's own reads, such as the script that
    /// started an ancestor. They are granted for existence and metadata only.
    pub lookups: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub text: String,
    pub literals: Vec<PathBuf>,
    pub trees: Vec<PathBuf>,
}

fn quote(path: &Path) -> Result<String, ProfileError> {
    if !path.is_absolute() {
        return Err(ProfileError::NotAbsolute(path.to_owned()));
    }
    let s = path
        .to_str()
        .filter(|s| !s.chars().any(|c| c.is_control() || c == '"' || c == '\\'))
        .ok_or_else(|| ProfileError::Unquotable(path.to_owned()))?;
    Ok(format!("\"{s}\""))
}

fn is_sealed(path: &Path) -> bool {
    SEALED_LITERAL.iter().any(|l| path == Path::new(l))
        || SEALED_TREES.iter().any(|t| path.starts_with(t))
}

fn deny_back_lines() -> String {
    format!(
        "(deny file-test-existence file-read-data file-read-metadata {KILL} (subpath \"/usr/local\") \
(require-all (subpath \"/System/Volumes\") (require-not (literal \"/System/Volumes\")) \
(require-not (literal \"/System/Volumes/Data\")) (require-not (literal \"/System/Volumes/Preboot\")) \
(require-not (subpath \"/System/Volumes/Preboot/Cryptexes\")) \
(require-not (subpath \"/System/Volumes/Preboot/staging\"))))\n"
    )
}

/// A profile that allows everything except `fork`, and kills the caller of a `fork`. A guard
/// for a process that must not start children, with no other limit.
#[must_use]
pub fn fork_guard() -> String {
    format!("(version 1)(allow default)(deny process-fork {KILL})")
}

/// The part of the profile that holds no path of the run. Its digest names the fence in a key.
#[must_use]
pub(crate) fn preamble(options: Options) -> String {
    let mut out = String::from("(version 1)\n");
    let _ = writeln!(out, "(deny default {KILL})");
    if options.deny_existence {
        let _ = writeln!(out, "(deny file-test-existence {KILL})");
    } else {
        out.push_str("(allow file-test-existence file-read-metadata)\n");
    }
    out.push_str(
        "(allow file-test-existence file-read-data file-read-metadata (literal \"/\") \
(subpath \"/System\") (subpath \"/usr\") (subpath \"/AppleInternal\") (literal \"/dev/dtracehelper\"))\n",
    );
    out.push_str(&deny_back_lines());
    out.push_str("(allow file-write* file-ioctl (literal \"/dev/dtracehelper\"))\n");
    if options.listing {
        out.push_str("(allow system-info)\n");
    }
    let _ = writeln!(
        out,
        "(allow process-codesigning* mach-priv-host-port)\n(allow sysctl-read {})",
        SYSCTL_ALLOWED
            .iter()
            .map(|n| format!("(sysctl-name \"{n}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    if options.deny_fork {
        let _ = writeln!(out, "(deny process-fork {KILL})");
    } else {
        out.push_str("(allow process-fork)\n(allow process-exec*)\n(allow file-read-data)\n");
    }
    out
}

/// The text that names the fence of this platform in a key: the Seatbelt preamble on macOS,
/// and the system rules of the seccomp fence elsewhere.
#[must_use]
pub fn identity(options: Options) -> String {
    if cfg!(target_os = "macos") {
        preamble(options)
    } else {
        rules::linux_identity(options)
    }
}

impl Grants {
    fn render_denies(&self, text: &mut String) -> Result<(), ProfileError> {
        for (kind, paths) in [
            ("subpath", &self.denied_trees),
            ("literal", &self.denied_files),
        ] {
            for p in outermost(paths) {
                let _ = writeln!(
                    text,
                    "(deny file-test-existence file-read-data file-read-metadata {KILL} ({kind} {}))",
                    quote(&p)?
                );
            }
        }
        Ok(())
    }

    /// # Errors
    /// Returns an error when a path is relative or cannot be quoted.
    pub fn render(&self, options: Options) -> Result<Profile, ProfileError> {
        let binary_path = self.exec_dir.join(&self.binary);
        let roots = outermost(&self.roots);
        let temp: Vec<PathBuf> = self.temp.iter().cloned().collect();
        let granted_trees: Vec<PathBuf> = roots.iter().chain(&temp).cloned().collect();

        let mut read_literals: BTreeSet<PathBuf> = BTreeSet::new();
        read_literals.insert(self.exec_dir.clone());
        read_literals.insert(binary_path.clone());
        read_literals.extend(self.images.iter().cloned());
        read_literals.remove(Path::new("/"));

        let info_plist = self.exec_dir.join("Info.plist");
        let mut anchors: BTreeSet<PathBuf> = granted_trees.iter().cloned().collect();
        anchors.extend(self.images.iter().cloned());
        anchors.insert(self.exec_dir.clone());
        anchors.insert(info_plist.clone());
        let mut lookups: BTreeSet<PathBuf> = BTreeSet::new();
        for p in std::iter::once(&binary_path).chain(&self.lookups) {
            lookups.insert(p.clone());
            if let Some((alias, link)) = alias_spelling(p) {
                lookups.insert(alias);
                lookups.insert(link);
            }
        }
        let mut ancestors: BTreeSet<PathBuf> = BTreeSet::new();
        for anchor in anchors.iter().chain(&lookups) {
            ancestors.extend(anchor.ancestors().skip(1).map(Path::to_path_buf));
        }
        let skip = |p: &PathBuf| {
            p == Path::new("/")
                || is_sealed(p)
                || *p == info_plist
                || read_literals.contains(p)
                || granted_trees.iter().any(|t| p.starts_with(t))
        };
        lookups.retain(|p| !skip(p));
        ancestors.retain(|p| !skip(p) && !lookups.contains(p));

        let mut text = preamble(options);
        let ancestor_operations = if options.listing {
            "file-test-existence file-read-metadata"
        } else {
            "file-test-existence"
        };
        for (operations, set) in [
            (ancestor_operations, &ancestors),
            ("file-test-existence file-read-metadata", &lookups),
        ] {
            if set.is_empty() {
                continue;
            }
            let _ = write!(text, "(allow {operations}");
            for l in set {
                let _ = write!(text, " (literal {})", quote(l)?);
            }
            text.push_str(")\n");
        }
        text.push_str("(allow file-test-existence file-read-data file-read-metadata");
        for l in &read_literals {
            let _ = write!(text, " (literal {})", quote(l)?);
        }
        for r in &roots {
            let _ = write!(text, " (subpath {})", quote(r)?);
        }
        text.push_str(")\n");
        let _ = writeln!(
            text,
            "(allow file-test-existence (literal {}))",
            quote(&info_plist)?
        );
        for t in &temp {
            let _ = writeln!(
                text,
                "(allow file-test-existence file-read* file-write* (subpath {}))",
                quote(t)?
            );
        }
        self.render_denies(&mut text)?;
        let _ = writeln!(
            text,
            "(allow process-exec (literal {}))",
            quote(&binary_path)?
        );

        let mut literals: BTreeSet<PathBuf> = lookups;
        literals.extend(ancestors);
        literals.extend(read_literals);
        literals.insert(info_plist);
        literals.extend(LOADER_LITERALS.iter().map(PathBuf::from));
        let mut trees: BTreeSet<PathBuf> = granted_trees.into_iter().collect();
        trees.extend(LOADER_TREES.iter().map(PathBuf::from));
        Ok(Profile {
            text,
            literals: literals.into_iter().collect(),
            trees: trees.into_iter().collect(),
        })
    }
}

/// The system spells some paths twice: `/private/tmp/x` is also `/tmp/x`. The policy check of
/// the first exec of a new file looks up the short spelling and the link itself.
fn alias_spelling(path: &Path) -> Option<(PathBuf, PathBuf)> {
    ["tmp", "var", "etc"].iter().find_map(|link| {
        let alias = path
            .strip_prefix("/private")
            .ok()
            .filter(|rest| rest.starts_with(link))
            .map(|rest| Path::new("/").join(rest))?;
        Some((alias, Path::new("/").join(link)))
    })
}

fn outermost(paths: &[PathBuf]) -> Vec<PathBuf> {
    let set: BTreeSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    set.iter()
        .filter(|p| !p.ancestors().skip(1).any(|a| set.contains(a)))
        .map(|p| p.to_path_buf())
        .collect()
}

impl Profile {
    /// Rows of the key that each literal outside the sealed volume needs.
    pub fn keyed_literals(&self) -> impl Iterator<Item = &Path> {
        self.literals
            .iter()
            .map(PathBuf::as_path)
            .filter(|p| !is_sealed(p))
    }
}

#[cfg(all(test, unix))]
mod proofs;
