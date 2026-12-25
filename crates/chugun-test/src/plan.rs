use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, frame};
use chugun_fence::{Grants, LIMITS, Options};

use crate::env::{self, Env, Tokens};
use crate::key::{Class, Literal, TestKey, classify, key};
use crate::setup::Setup;
use crate::tree;

/// `chugun test` exports the digest of its own environment, so a runner that nextest starts
/// answers with the same binary key.
pub const ENV_DIGEST: &str = "CHUGUN_TEST_ENV_DIGEST";

fn env_value(env: &Env, name: &str) -> Option<String> {
    env.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.to_string_lossy().into_owned())
}

/// Digest of the keyed variables of the agent environment, in hex. The variables that nextest
/// and Cargo set per test or per package are left out.
#[must_use]
pub fn agent_env_digest(env: &Env) -> String {
    let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = env
        .iter()
        .filter(|(k, _)| {
            classify(k.as_encoded_bytes()) == Class::Keyed
                && !env::is_per_test(k.as_encoded_bytes())
        })
        .map(|(k, v)| (k.as_encoded_bytes().to_vec(), v.as_encoded_bytes().to_vec()))
        .collect();
    pairs.sort();
    let mut bytes = Vec::new();
    for (k, v) in pairs {
        frame(&k, &v, |c| bytes.extend_from_slice(c));
    }
    Digest::of(&bytes).to_hex()
}

pub struct Inputs<'a> {
    pub setup: &'a Setup,
    pub env: &'a Env,
    pub binary_digest: [u8; 32],
    pub exec_dir: &'a Path,
    pub binary_name: &'a str,
    pub cwd: &'a Path,
    pub args: &'a [OsString],
    pub test: &'a str,
    pub store: &'a Path,
    pub temp: &'a Path,
    pub lookups: &'a [PathBuf],
}

pub struct Plan {
    pub key: Digest,
    pub binary_key: Digest,
    pub fenced_env: Env,
    pub roots: Vec<(PathBuf, [u8; 32])>,
    pub grants: Grants,
}

fn absent() -> [u8; 32] {
    *Digest::of(b"absent").as_bytes()
}

/// Digest of each granted tree, as the key holds it. The toolchain stands for its sysroot.
/// `None` when a tree exists and cannot be read: its content is not known, so no key holds it.
pub fn root_digests(
    setup: &Setup,
    trees: &[PathBuf],
    skip: &[&Path],
) -> Option<Vec<(PathBuf, [u8; 32])>> {
    let mut excluded = setup.denied_trees.clone();
    excluded.extend(setup.denied_files.iter().cloned());
    excluded.extend(skip.iter().map(|p| p.to_path_buf()));
    trees
        .iter()
        .filter(|t| !skip.contains(&t.as_path()))
        .map(|t| {
            let digest = if *t == setup.sysroot {
                setup.toolchain
            } else {
                match tree::digest(t, &excluded) {
                    Ok(digest) => digest,
                    Err(_)
                        if fs::symlink_metadata(t)
                            .is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
                    {
                        absent()
                    }
                    Err(_) => return None,
                }
            };
            Some((t.clone(), digest))
        })
        .collect()
}

pub fn build(i: &Inputs<'_>) -> Option<Plan> {
    let binary_path = i.exec_dir.join(i.binary_name);
    let grants = Grants {
        exec_dir: i.exec_dir.to_path_buf(),
        binary: i.binary_name.to_owned(),
        roots: i.setup.roots.clone(),
        temp: Some(i.temp.to_path_buf()),
        images: i.setup.images.clone(),
        denied_trees: i.setup.denied_trees.clone(),
        denied_files: i.setup.denied_files.clone(),
        lookups: i.lookups.to_vec(),
    };
    let profile = grants.render(Options::default()).ok()?;
    let tokens = Tokens::new(vec![
        (i.setup.manifest.clone(), "$PKG"),
        (i.temp.to_path_buf(), "$TMP"),
        (i.store.to_path_buf(), "$STORE"),
    ]);
    let roots = root_digests(i.setup, &profile.trees, &[i.temp])?;
    let roots_keyed: Vec<(Vec<u8>, [u8; 32])> =
        roots.iter().map(|(p, d)| (tokens.path(p), *d)).collect();
    let literals: Vec<(Vec<u8>, Literal)> = profile
        .keyed_literals()
        .map(|p| {
            let lit = if p == binary_path {
                Literal::File(i.binary_digest)
            } else {
                tree::literal(p)
            };
            (tokens.path(p), lit)
        })
        .collect();
    let images: Vec<[u8; 32]> = i
        .setup
        .images
        .iter()
        .map(|p| tree::file_digest(p).map(|d| *d.as_bytes()))
        .collect::<Option<_>>()?;
    let fenced_env = env::fenced(i.env, i.temp, &i.setup.images);
    let keyed = env::keyed(&fenced_env, &tokens);
    let argv: Vec<Vec<u8>> = i
        .args
        .iter()
        .map(|a| a.as_encoded_bytes().to_vec())
        .collect();
    let toolchain = i.setup.toolchain;
    let profile_digest =
        *Digest::of(chugun_fence::profile::identity(Options::default()).as_bytes()).as_bytes();
    let cwd = tokens.path(i.cwd);
    let host: Vec<(Vec<u8>, Vec<u8>)> = chugun_fence::host::values()?
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect();
    let base = TestKey {
        binary: i.binary_digest,
        test: i.test.as_bytes(),
        argv: &argv,
        cwd: &cwd,
        toolchain,
        profile: profile_digest,
        limits: LIMITS.as_bytes(),
        roots: &roots_keyed,
        env: &keyed,
        images: &images,
        literals: &literals,
        host: &host,
    };
    let agent = env_value(i.env, ENV_DIGEST).map_or_else(
        || agent_env_digest(i.env).into_bytes(),
        |v| v.as_bytes().to_vec(),
    );
    let binary_key = key(&TestKey {
        test: b"",
        argv: &[],
        env: &[(b"agent-env".to_vec(), agent)],
        ..base
    });
    Some(Plan {
        key: key(&base),
        binary_key,
        fenced_env,
        roots,
        grants,
    })
}
