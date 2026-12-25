use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use chugun_action::bytes::replace_all;
use chugun_store::os;

use crate::key::{Class, classify};

pub type Env = Vec<(OsString, OsString)>;

/// Maps the roots of a run to fixed names, so two worktrees and two runs give equal keys.
pub struct Tokens(Vec<(PathBuf, &'static str)>);

impl Tokens {
    pub fn new(roots: Vec<(PathBuf, &'static str)>) -> Self {
        Self(roots)
    }

    /// A path under a root becomes `<token>/<rest>`. A proper ancestor of a root becomes
    /// `<token>` and one `..` for each level, so the ancestors of a worktree key equally.
    #[must_use]
    pub fn path(&self, path: &Path) -> Vec<u8> {
        for (root, token) in &self.0 {
            if let Ok(rest) = path.strip_prefix(root) {
                let mut out = token.as_bytes().to_vec();
                if !rest.as_os_str().is_empty() {
                    out.push(b'/');
                    out.extend_from_slice(rest.as_os_str().as_encoded_bytes());
                }
                return out;
            }
            if root.starts_with(path) {
                let depth = root.components().count() - path.components().count();
                let mut out = token.as_bytes().to_vec();
                for _ in 0..depth {
                    out.extend_from_slice(b"/..");
                }
                return out;
            }
        }
        path.as_os_str().as_encoded_bytes().to_vec()
    }

    #[must_use]
    pub fn bytes(&self, value: &[u8]) -> Vec<u8> {
        let mut out = value.to_vec();
        let mut roots: Vec<&(PathBuf, &str)> = self.0.iter().collect();
        roots.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        for (root, token) in roots {
            out = replace_all(&out, root.as_os_str().as_encoded_bytes(), token.as_bytes());
        }
        out
    }
}

const LOADER_PATH: &str = "LD_LIBRARY_PATH";

/// The environment of a fenced run: the agent environment without the removed class, and a
/// private `TMPDIR`. The loader of Linux looks for each library in every directory of
/// `LD_LIBRARY_PATH`, and Cargo adds some that hold none of `images`, the libraries of the test.
/// The fence would kill such a look, so these directories go.
pub fn fenced(process: &Env, temp: &Path, images: &[PathBuf]) -> Env {
    let mut env = with_temp(
        process
            .iter()
            .filter(|(k, _)| classify(k.as_encoded_bytes()) != Class::Removed),
        temp,
    );
    let holds_one = |dir: &PathBuf| {
        os::canonical(dir).is_ok_and(|dir| images.iter().any(|i| i.parent() == Some(&dir)))
    };
    env.retain_mut(|(name, value)| {
        if name != LOADER_PATH {
            return true;
        }
        let kept: Vec<OsString> = std::env::split_paths(value)
            .filter(holds_one)
            .map(PathBuf::into_os_string)
            .collect();
        *value = kept.join(OsStr::new(":"));
        !kept.is_empty()
    });
    env
}

/// The environment of a plain run: all of the agent environment, and a private `TMPDIR`.
pub fn plain(process: &Env, temp: &Path) -> Env {
    with_temp(process.iter(), temp)
}

fn with_temp<'a>(vars: impl Iterator<Item = &'a (OsString, OsString)>, temp: &Path) -> Env {
    let mut env: Env = vars.filter(|(k, _)| k != "TMPDIR").cloned().collect();
    env.push(("TMPDIR".into(), temp.as_os_str().to_owned()));
    env
}

/// The keyed variables of a fenced environment, with root paths in their values as tokens.
#[must_use]
pub fn keyed(env: &Env, tokens: &Tokens) -> Vec<(Vec<u8>, Vec<u8>)> {
    env.iter()
        .filter(|(k, _)| classify(k.as_encoded_bytes()) == Class::Keyed)
        .map(|(k, v)| {
            (
                k.as_encoded_bytes().to_vec(),
                tokens.bytes(v.as_encoded_bytes()),
            )
        })
        .collect()
}

/// Variables that the binary-level key leaves out: nextest and Cargo set them per test or
/// per package, and the test key holds them.
#[must_use]
pub fn is_per_test(name: &[u8]) -> bool {
    [
        &b"NEXTEST"[..],
        b"__NEXTEST",
        b"CARGO",
        b"OUT_DIR",
        b"DYLD_",
        LOADER_PATH.as_bytes(),
        b"RUSTUP",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}
