use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_action::digest::Digest;
use chugun_action::files::read_if_present;

use crate::env::Env;

/// What the runner learns from the package of a test binary. Any gap gives no setup, and the
/// caller runs the binary plain.
pub struct Setup {
    pub manifest: PathBuf,
    pub binary_id: String,
    pub sysroot: PathBuf,
    pub toolchain: [u8; 32],
    pub roots: Vec<PathBuf>,
    pub images: Vec<PathBuf>,
    pub denied_trees: Vec<PathBuf>,
    pub denied_files: Vec<PathBuf>,
    pub out_dir: Option<PathBuf>,
}

fn var(env: &Env, name: &str) -> Option<OsString> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn canonical_dir(path: &OsString) -> Option<PathBuf> {
    let p = fs::canonicalize(path).ok()?;
    p.is_dir().then_some(p)
}

fn tool(env: &Env, program: &str, args: &[&str], cwd: &Path) -> Option<String> {
    let program = var(env, "RUSTC")
        .filter(|_| program == "rustc")
        .unwrap_or_else(|| program.into());
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The paths of the first dep-info rule. A relative path is relative to the compiler call,
/// which started in the workspace root or in the package, so each ancestor of the manifest
/// directory is tried.
fn dep_info_files(binary: &Path, manifest: &Path) -> Option<Vec<PathBuf>> {
    let text = fs::read_to_string(binary.with_extension("d")).ok()?;
    let rule = text.lines().find(|l| l.contains(": "))?;
    let (_, deps) = rule.split_once(": ")?;
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut chars = deps.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&' ') => {
                current.push(' ');
                chars.next();
            }
            ' ' => paths.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    paths.push(current);
    Some(
        paths
            .into_iter()
            .filter(|p| !p.is_empty())
            .filter_map(|p| {
                let p = PathBuf::from(p);
                manifest
                    .ancestors()
                    .map(|a| a.join(&p))
                    .find_map(|c| fs::canonicalize(c).ok())
            })
            .filter(|p| p.starts_with(manifest))
            .collect(),
    )
}

/// `None` when the file exists and cannot be read. The test then runs plain.
fn extra_roots(manifest: &Path) -> Option<Vec<PathBuf>> {
    let text = read_if_present(&manifest.join("chugun-test.toml")).ok()?;
    let list = text
        .as_deref()
        .and_then(|t| t.split_once("extra_roots"))
        .and_then(|(_, rest)| rest.split_once('['))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map_or("", |(inside, _)| inside);
    let quoted = list.split('"').skip(1).step_by(2);
    Some(
        quoted
            .filter_map(|rel| fs::canonicalize(manifest.join(rel)).ok())
            .collect(),
    )
}

/// The seccomp fence is a prototype. Without `CHUGUN_TEST_FENCE=seccomp` a Linux test has no
/// setup and runs plain. With it, the images are the shared libraries that the loader maps.
#[cfg(target_os = "linux")]
fn images(binary: &Path) -> Option<Vec<PathBuf>> {
    if std::env::var_os("CHUGUN_TEST_FENCE").is_none_or(|v| v != "seccomp") {
        return None;
    }
    let out = Command::new("ldd").arg(binary).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        let path = line.split_once("=> ").map_or(line, |(_, rest)| rest);
        let path = path.split(" (").next()?.trim();
        if path.starts_with('/') {
            found.push(fs::canonicalize(path).ok()?);
        } else if line.contains("=>") {
            return None;
        }
    }
    Some(found)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn images(_binary: &Path) -> Option<Vec<PathBuf>> {
    None
}

#[cfg(target_os = "macos")]
fn images(binary: &Path) -> Option<Vec<PathBuf>> {
    let out = Command::new("/usr/bin/otool")
        .arg("-L")
        .arg(binary)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
        let path = line.trim().split(" (").next()?;
        if path.starts_with("/usr/lib/") || path.starts_with("/System/") {
            continue;
        }
        if !path.starts_with('/') {
            return None;
        }
        found.push(fs::canonicalize(path).ok()?);
    }
    Some(found)
}

impl Setup {
    pub fn derive(binary: &Path, env: &Env) -> Option<Self> {
        let manifest = canonical_dir(&var(env, "CARGO_MANIFEST_DIR")?)?;
        let binary_id = var(env, "NEXTEST_BINARY_ID")
            .map(|v| v.to_string_lossy().into_owned())
            .or_else(|| binary.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
        let sysroot =
            fs::canonicalize(tool(env, "rustc", &["--print", "sysroot"], &manifest)?.trim())
                .ok()?;
        let version = tool(env, "rustc", &["-vV"], &manifest)?;
        let toolchain =
            *Digest::of(format!("{version}\0{}", sysroot.display()).as_bytes()).as_bytes();
        let out_dir = var(env, "OUT_DIR").and_then(|v| canonical_dir(&v));
        let mut denied_trees: Vec<PathBuf> = [manifest.join("target"), manifest.join(".git")]
            .into_iter()
            .filter(|p| p.exists())
            .collect();
        if let Some(target) = binary
            .ancestors()
            .skip(1)
            .find(|a| a.file_name().is_some_and(|n| n == "target"))
            .and_then(|a| fs::canonicalize(a).ok())
            .filter(|t| t.starts_with(&manifest))
        {
            denied_trees.push(target);
        }
        let mut roots = vec![manifest.clone(), sysroot.clone()];
        roots.extend(out_dir.clone());
        roots.extend(extra_roots(&manifest)?);
        Some(Self {
            denied_files: dep_info_files(binary, &manifest)?,
            images: images(binary)?,
            manifest,
            binary_id,
            sysroot,
            toolchain,
            roots,
            denied_trees,
            out_dir,
        })
    }
}
