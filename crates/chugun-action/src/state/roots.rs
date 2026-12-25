use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bytes::replace_all;
use crate::digest::{Digest, KeyHasher};

/// Name of a directory root, such as `CWD`. Records name paths relative to these roots,
/// so a consumer resolves them against its own roots.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct RootName(String);

impl RootName {
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self(name.to_owned())
    }

    fn marker(&self) -> Vec<u8> {
        [&[SEP], self.0.as_bytes(), &[SEP]].concat()
    }

    /// The marker for the spelling with doubled backslashes.
    fn escaped_marker(&self) -> Vec<u8> {
        [&[SEP, b'\\'], self.0.as_bytes(), &[SEP]].concat()
    }

    /// Each spelling of the root in a text, with its marker. A path of Windows has a second one in
    /// JSON and in a string of Rust.
    fn spellings(&self, root: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
        let plain = root.as_os_str().as_encoded_bytes();
        let escaped = replace_all(plain, b"\\", b"\\\\");
        let mut all = vec![(plain.to_vec(), self.marker())];
        if cfg!(windows) && escaped != plain {
            all.push((escaped, self.escaped_marker()));
        }
        all
    }
}

impl fmt::Display for RootName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

const SEP: u8 = 0x1f;

/// What happens to absolute text under the relative-only root.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RelativeOnly {
    Kept,
    Replaced,
}

#[derive(Clone)]
pub struct Roots {
    entries: Vec<(RootName, PathBuf)>,
    cwd: PathBuf,
    relative_only: Option<RootName>,
    env_paths: Vec<RootName>,
}

impl Roots {
    /// `entries` may name one root twice (for example two spellings of one directory).
    /// The first entry for a name is its canonical path.
    #[must_use]
    pub fn new(cwd: &Path, entries: Vec<(RootName, PathBuf)>) -> Self {
        let mut ordered: Vec<_> = entries
            .into_iter()
            .map(|(n, p)| (n, absolute(cwd, &p)))
            .filter(|(_, p)| p.as_os_str().len() > 1)
            .collect();
        ordered.sort_by_key(|(_, p)| std::cmp::Reverse(p.as_os_str().len()));
        Self {
            entries: ordered,
            cwd: cwd.to_path_buf(),
            relative_only: None,
            env_paths: Vec::new(),
        }
    }

    /// Makes the named root resolve and tokenize relative paths only. An absolute path or
    /// text under that root stays literal, because rustc read it as a literal.
    #[must_use]
    pub fn relative_only(mut self, name: RootName) -> Self {
        self.relative_only = Some(name);
        self
    }

    /// Lifts [`Roots::relative_only`]. For a call whose absolute paths under that root come from
    /// the environment, not from a literal.
    #[must_use]
    pub fn all_paths(mut self) -> Self {
        self.relative_only = None;
        self
    }

    /// Makes an environment value that is an absolute path under the named root hash as its
    /// token path. Such a value differs only by the directory of the build. A path that ends
    /// in an output is found by the leak check, which pins the root.
    #[must_use]
    pub fn env_paths(mut self, name: RootName) -> Self {
        self.env_paths.push(name);
        self
    }

    /// The text of an environment value that an `env` read hashes.
    #[must_use]
    pub fn env_text<'a>(&self, value: &'a OsStr) -> Cow<'a, OsStr> {
        let path = Path::new(value);
        if !path.is_absolute() {
            return Cow::Borrowed(value);
        }
        let under = self
            .entries
            .iter()
            .filter(|(name, _)| self.env_paths.contains(name))
            .find_map(|(name, root)| Some((name, path.strip_prefix(root).ok()?)));
        match under {
            Some((name, rest)) if rest.as_os_str().is_empty() => {
                Cow::Owned(format!("${name}").into())
            }
            Some((name, rest)) => Cow::Owned(format!("${name}/{}", rest.display()).into()),
            None => Cow::Borrowed(value),
        }
    }

    fn skipped(&self, name: &RootName, relative_only: RelativeOnly) -> bool {
        relative_only == RelativeOnly::Kept && self.relative_only.as_ref() == Some(name)
    }

    #[must_use]
    pub fn root(&self, name: &RootName) -> Option<&Path> {
        self.entries
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.as_path())
    }

    #[must_use]
    pub fn tokenize_path(&self, path: &Path) -> TokenPath {
        let relative_only = if path.is_relative() {
            RelativeOnly::Replaced
        } else {
            RelativeOnly::Kept
        };
        self.token_of(path, relative_only)
    }

    /// The token path of the place that `path` names, also under the relative-only root. For a
    /// value that is only compared.
    #[must_use]
    pub fn locate(&self, path: &Path) -> TokenPath {
        self.token_of(path, RelativeOnly::Replaced)
    }

    fn token_of(&self, path: &Path, relative_only: RelativeOnly) -> TokenPath {
        let abs = absolute(&self.cwd, path);
        for (name, root) in &self.entries {
            if self.skipped(name, relative_only) {
                continue;
            }
            if let Ok(rest) = abs.strip_prefix(root) {
                return TokenPath(if rest.as_os_str().is_empty() {
                    format!("${name}")
                } else {
                    format!("${name}/{}", rest.display())
                });
            }
        }
        TokenPath(abs.display().to_string())
    }

    #[must_use]
    pub fn resolve(&self, tokenized: &TokenPath) -> Option<PathBuf> {
        let Some(rest) = tokenized.0.strip_prefix('$') else {
            return Some(PathBuf::from(&tokenized.0));
        };
        let (name, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let root = self.root(&RootName::new(name))?;
        Some(if tail.is_empty() {
            root.to_path_buf()
        } else {
            root.join(tail)
        })
    }

    /// Replaces root strings in captured output by tokens. Returns `None` when the text
    /// already holds a token separator, because the expansion would then be ambiguous.
    #[must_use]
    pub fn tokenize_bytes(&self, text: &[u8]) -> Option<Vec<u8>> {
        self.tokenize_text(text, RelativeOnly::Kept)
    }

    /// Like `tokenize_bytes`, but also replaces text under the relative-only root.
    /// For values that only a key reads, never for text that a consumer expands.
    #[must_use]
    pub fn tokenize_everywhere(&self, text: &[u8]) -> Option<Vec<u8>> {
        self.tokenize_text(text, RelativeOnly::Replaced)
    }

    fn tokenize_text(&self, text: &[u8], relative_only: RelativeOnly) -> Option<Vec<u8>> {
        if text.contains(&SEP) {
            return None;
        }
        let mut out = text.to_vec();
        for (name, root) in &self.entries {
            if self.skipped(name, relative_only) {
                continue;
            }
            for (text, marker) in name.spellings(root) {
                out = replace_all(&out, &text, &marker);
            }
        }
        Some(out)
    }

    #[must_use]
    pub fn expand_bytes(&self, text: &[u8]) -> Option<Vec<u8>> {
        let mut out = text.to_vec();
        let mut names: Vec<&RootName> = self.entries.iter().map(|(n, _)| n).collect();
        names.dedup();
        for name in names {
            let holds = |marker: &[u8]| memchr::memmem::find(&out, marker).is_some();
            if !holds(&name.marker()) && !holds(&name.escaped_marker()) {
                continue;
            }
            for (text, marker) in name.spellings(self.root(name)?) {
                out = replace_all(&out, &marker, &text);
            }
        }
        if out.contains(&SEP) {
            return None;
        }
        Some(out)
    }

    #[must_use]
    pub fn contains_root_text(&self, haystack: &[u8], names: &[RootName]) -> bool {
        self.entries
            .iter()
            .filter(|(n, _)| names.contains(n))
            .flat_map(|(name, path)| name.spellings(path))
            .any(|(text, _)| memchr::memmem::find(haystack, &text).is_some())
    }

    /// Digest of the named roots. An absent root counts as the empty path.
    #[must_use]
    pub fn digest_of(&self, names: &[RootName]) -> Digest {
        let mut h = KeyHasher::new("roots/v1");
        for name in names {
            h.str("name", &name.0);
            h.os(
                "path",
                self.root(name).map_or(OsStr::new(""), Path::as_os_str),
            );
        }
        h.finish()
    }
}

/// A path in record form: `$ROOT/relative`, or absolute when no root holds it.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TokenPath(String);

impl TokenPath {
    /// Reads back the text of a token path.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl fmt::Display for TokenPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[must_use]
pub fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_json_keeps_its_doubled_backslashes() {
        let roots = |dir: &str| {
            let dir = Path::new(dir);
            Roots::new(dir, vec![(RootName::new("CWD"), dir.to_owned())])
        };
        let text = |dir: &str| format!("{dir}\\a.d: {{\"{}\\\\a.d\"}}", dir.replace('\\', "\\\\"));
        let (one, two) = (r"C:\w\one", r"C:\w\two");
        let tokens = roots(one).tokenize_bytes(text(one).as_bytes()).unwrap();
        assert!(!String::from_utf8_lossy(&tokens).contains("one"));
        let there = roots(two).expand_bytes(&tokens).unwrap();
        assert_eq!(String::from_utf8(there).unwrap(), text(two));
        let names = [RootName::new("CWD")];
        assert!(roots(one).contains_root_text(br#""C:\\w\\one\\x""#, &names));
    }
}
