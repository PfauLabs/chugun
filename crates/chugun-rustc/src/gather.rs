//! The impure half of key derivation: reads the environment and the file system.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::allowlist::Allowlist;
use crate::args::{self, Unit};
use crate::clippy;
use crate::key::{
    ClosureProof, DriverKey, DriverKind, EnvInput, ExternInput, KeyInput, LinkDirInput, LinkKey,
    SearchFile, TargetSpec,
};
use crate::lineage::{self, Dependency, Libraries, Listed, is_archive, is_dylib};
use crate::link::LinkInput;
use crate::loader;
use crate::path_mode::{CwdRemap, PathMode};
use crate::session;
use crate::toolchain::{Channel, Toolchain};
use chugun_action::digest::{Digest, EnvName, hash_file};
use chugun_action::error::{Context, Result};
use chugun_action::roots::{RootName, Roots, absolute};
use chugun_action::services::Services;
use chugun_action::snapshot::{Batch, Stamps};
use chugun_store::os;

const KEY_ENV: &[&str] = &[
    "MACOSX_DEPLOYMENT_TARGET",
    "IPHONEOS_DEPLOYMENT_TARGET",
    "TVOS_DEPLOYMENT_TARGET",
    "XROS_DEPLOYMENT_TARGET",
    "SDKROOT",
    "RUSTC_BOOTSTRAP",
    "RUST_TARGET_PATH",
    "RUSTC_FORCE_RUSTC_VERSION",
    "RUSTC_OVERRIDE_VERSION_STRING",
];

/// The variables that Cargo sets for rustc. rustc reads some of them without a line in the
/// dep-info. Any other `CARGO_*` variable comes from the user, and a unit that reads one has an
/// `env` read of it.
const CARGO_SETS: &[&str] = &[
    "CARGO_BIN_NAME",
    "CARGO_CRATE_NAME",
    "CARGO_MANIFEST_DIR",
    "CARGO_MANIFEST_PATH",
    "CARGO_PRIMARY_PACKAGE",
    "CARGO_RUSTC_CURRENT_DIR",
    "CARGO_TARGET_TMPDIR",
];

const CARGO_SETS_PREFIX: &[&str] = &["CARGO_BIN_EXE_", "CARGO_PKG_"];

pub struct Gather<'a> {
    pub unit: &'a Unit,
    pub toolchain: &'a Toolchain,
    pub roots: &'a Roots,
    pub services: &'a Services,
    pub allowlist: &'a Allowlist,
    pub cwd: &'a Path,
    pub path_mode: PathMode,
    pub cwd_remap: Option<&'a CwdRemap>,
    pub link: Option<&'a LinkInput>,
    pub driver: Option<DriverKey>,
}

pub struct Gathered {
    pub input: KeyInput,
    pub known_files: Vec<(PathBuf, Digest)>,
    pub stamps: Stamps,
    /// The `--extern` files.
    pub dependencies: Vec<Dependency>,
    /// The dynamic libraries that rustc can load, from the arguments and the search directories.
    pub dylibs: BTreeSet<PathBuf>,
}

/// # Errors
/// Returns an error when an input file cannot be read.
pub fn gather<'a>(g: &Gather<'a>) -> Result<(Gathered, Batch<'a>)> {
    let root_path = absolute(g.cwd, &g.unit.input);
    let mut stamps = Stamps::default();
    stamps.take(&root_path);
    let root_source = hash_file(&root_path).context("root source")?;
    let mut known_files = vec![(root_path, root_source)];
    let out_dir = absolute(g.cwd, &g.unit.out_dir);
    let target = session::target_root(&out_dir).unwrap_or_else(|| out_dir.clone());
    let mut libraries = Libraries::open(g.services, &target, &g.toolchain.sysroot)?;
    let externs = externs(g, &mut libraries, &mut known_files, &mut stamps)?;
    let listed = list_dirs(g);
    let closure = match g.toolchain.channel {
        Channel::Stable => lineage::closure(g.unit, &listed, &mut libraries),
        Channel::Unstable => None,
    };
    let proof = match g.toolchain.channel {
        Channel::Unstable => ClosureProof::DepInfo,
        Channel::Stable if closure.is_some() => ClosureProof::Lineage,
        Channel::Stable => ClosureProof::Argv,
    };
    let (search_files, mut dylibs) = search_files(
        g,
        (&listed, closure.as_ref()),
        &mut libraries,
        &mut known_files,
        &mut stamps,
    )?;
    dylibs.extend(
        g.unit
            .externs
            .iter()
            .filter_map(|e| e.path.as_ref())
            .filter(|p| is_dylib(p))
            .map(|p| absolute(g.cwd, p)),
    );
    let roots_pinned: &[RootName] = match g.path_mode {
        PathMode::Pinned => &[
            RootName::new(session::CWD),
            RootName::new(session::CARGO_HOME),
        ],
        PathMode::Remapped => &[RootName::new(session::CARGO_HOME)],
    };
    let input = KeyInput {
        toolchain: g
            .toolchain
            .identity(
                g.unit.target.as_deref(),
                &g.services.digests,
                &g.services.root.join("toolchain-identity"),
            )
            .context("toolchain identity")?,
        sysroot: g.toolchain.sysroot.clone(),
        target_spec: target_spec(g)?,
        roots: g.roots.digest_of(roots_pinned),
        path_marker: g
            .cwd_remap
            .map_or_else(|| g.path_mode.key_marker(), |r| r.key_marker().to_owned()),
        proof,
        allowlist: g.allowlist.identity(),
        opts: args::split_rendering(&g.unit.opts).keyed,
        input_path: g.unit.input.clone().into_os_string(),
        externs,
        link_dirs: link_dirs(g),
        search_files,
        env: environment(g, dylibs.iter().any(|d| loader::reaches_search_path(d))),
        root_source,
        loader_override: loader_override(),
        driver: g.driver,
        link: g.link.map(|link| LinkKey {
            identity: link.identity,
            out_dir: g.roots.tokenize_path(&out_dir).to_string(),
        }),
    };
    let gathered = Gathered {
        input,
        dependencies: lineage::dependencies(g.unit, g.cwd, &known_files),
        known_files,
        stamps,
        dylibs,
    };
    Ok((gathered, libraries.into_batch()))
}

fn link_dirs(g: &Gather<'_>) -> Vec<LinkDirInput> {
    g.unit
        .link_dirs
        .iter()
        .map(|d| LinkDirInput {
            kind: d.kind.clone().unwrap_or_default(),
            path: g.roots.tokenize_path(&d.path).to_string(),
        })
        .collect()
}

fn loader_override() -> Option<String> {
    std::env::vars_os()
        .find(|(name, value)| loader::is_override(name, value))
        .map(|(name, _)| name.to_string_lossy().into_owned())
}

fn target_spec(g: &Gather<'_>) -> Result<TargetSpec> {
    let Some(target) = g.unit.target.as_deref() else {
        return Ok(TargetSpec::Unspecified);
    };
    if Path::new(target).extension().is_some_and(|e| e == "json") {
        let path = absolute(g.cwd, Path::new(target));
        return Ok(TargetSpec::Json(hash_file(&path).context("target spec")?));
    }
    let search_path = std::env::var_os("RUST_TARGET_PATH").is_some_and(|v| !v.is_empty());
    Ok(if search_path {
        TargetSpec::Ambiguous(target.to_owned())
    } else {
        TargetSpec::Builtin(target.to_owned())
    })
}

fn externs(
    g: &Gather<'_>,
    libraries: &mut Libraries<'_>,
    known: &mut Vec<(PathBuf, Digest)>,
    stamps: &mut Stamps,
) -> Result<Vec<ExternInput>> {
    g.unit
        .externs
        .iter()
        .map(|e| {
            let digest = match &e.path {
                Some(path) => {
                    let path = absolute(g.cwd, path);
                    stamps.take(&path);
                    let d = libraries.answer(&path).have(&path)?;
                    known.push((path, d));
                    Some(d)
                }
                None => None,
            };
            Ok(ExternInput {
                prefix: e.prefix.clone(),
                name: e.name.clone(),
                digest,
                path: g
                    .link
                    .and(e.path.as_ref())
                    .map(|p| g.roots.tokenize_path(&absolute(g.cwd, p)).to_string()),
            })
        })
        .collect()
}

/// The search directories whose files can be key inputs. A directory that cannot be read has none.
fn list_dirs<'a>(g: &Gather<'a>) -> Vec<Listed<'a>> {
    let dirs = g.unit.link_dirs.iter().filter(|d| {
        d.is_native_dir() || (d.is_rust_search_dir() && g.toolchain.channel == Channel::Stable)
    });
    dirs.filter_map(|dir| {
        let listing = fs::read_dir(absolute(g.cwd, &dir.path)).ok()?;
        let mut files: Vec<PathBuf> = listing.flatten().map(|e| e.path()).collect();
        files.sort();
        Some(Listed { dir, files })
    })
    .collect()
}

/// On stable, a library file in a Rust search directory that rustc can load is a key input.
/// `closure` names the stems of these files. Without it, each file there is one. With the
/// dep-info proof, only the files that rustc loaded
/// matter, and the record reads them. Static archives in native search directories stay key
/// inputs in both cases, because rustc bundles them into an rlib. The key holds the digest of a
/// static archive without the dates of its members, and the declared inputs hold its bytes. A
/// `.rmeta` stands for its
/// `.rlib`, because an rlib may still be in progress while a pipelined dependent starts. An
/// executable links the rlib bytes, and Cargo finishes every rlib before the link starts, so
/// there the rlib stays.
fn search_files(
    g: &Gather<'_>,
    (listed, closure): (&[Listed<'_>], Option<&BTreeSet<String>>),
    libraries: &mut Libraries<'_>,
    known: &mut Vec<(PathBuf, Digest)>,
    stamps: &mut Stamps,
) -> Result<(Vec<SearchFile>, BTreeSet<PathBuf>)> {
    let mut found = Vec::new();
    let mut dylibs = BTreeSet::new();
    for Listed { dir, files } in listed {
        let metas: BTreeSet<OsString> = files
            .iter()
            .filter(|p| p.extension() == Some(OsStr::new("rmeta")))
            .filter_map(|p| p.file_stem().map(OsStr::to_os_string))
            .collect();
        for file in files {
            let ext = file.extension().and_then(OsStr::to_str).unwrap_or("");
            let shadowed = g.link.is_none()
                && ext == "rlib"
                && file.file_stem().is_some_and(|s| metas.contains(s));
            let wanted = if dir.is_native_dir() {
                is_archive(file) || (g.link.is_some() && matches!(ext, "dylib" | "tbd" | "so"))
            } else {
                lineage::is_library(file)
                    && closure.is_none_or(|c| lineage::stem(file).is_some_and(|s| c.contains(&s)))
            };
            if !wanted || shadowed || !file.is_file() {
                continue;
            }
            if is_dylib(file) {
                dylibs.insert(file.clone());
            }
            stamps.take(file);
            let digest: Digest = libraries.answer(file).have(file)?;
            let key_digest = if is_archive(file) {
                g.services.archive_digests.answer(file).have(file)?
            } else {
                digest
            };
            found.push(SearchFile {
                name: file.file_name().unwrap_or_default().to_owned(),
                digest: key_digest,
            });
            known.push((file.clone(), digest));
        }
    }
    Ok((found, dylibs))
}

/// A `CARGO_*` value with a path in it may only differ by the working directory. The key
/// then holds the tokenized value. A unit that reads the variable with `env!` gets an `env`
/// read of the real value, because the crate hash holds the value of each `env!` literal.
///
/// rustc finds its own libraries through the run paths of the toolchain, so the search path of
/// the loader can only change a dylib that the unit loads. The key holds the path when such a
/// dylib names a dependency that the loader can look up there.
fn environment(g: &Gather<'_>, searches: bool) -> Vec<EnvInput> {
    let mut names: BTreeSet<EnvName> = KEY_ENV.iter().map(|n| EnvName((*n).to_owned())).collect();
    if searches {
        names.insert(EnvName(loader::SEARCH_PATH.to_owned()));
    }
    if g.driver.is_some_and(|d| d.kind == DriverKind::Clippy) {
        names.extend(clippy::ENV.iter().map(|n| EnvName((*n).to_owned())));
        names.extend(
            std::env::vars_os()
                .filter_map(|(k, _)| k.into_string().ok())
                .filter(|k| k.starts_with("CLIPPY_"))
                .map(EnvName),
        );
    }
    names.extend(
        std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|k| is_cargo_key_var(k))
            .map(EnvName),
    );
    names
        .into_iter()
        .map(|name| {
            let value = std::env::var_os(&name.0);
            let tokenized = (g.path_mode == PathMode::Remapped
                && (name.0.starts_with("CARGO_") || name.0 == "CLIPPY_CONF_DIR"))
                .then(|| {
                    let text = g
                        .roots
                        .tokenize_everywhere(value.as_deref()?.as_encoded_bytes())?;
                    os::bytes_to_os(text)
                })
                .flatten();
            EnvInput {
                digest: g
                    .services
                    .env_hasher
                    .digest(&name, tokenized.as_deref().or(value.as_deref())),
                name,
            }
        })
        .collect()
}

fn is_cargo_key_var(name: &str) -> bool {
    CARGO_SETS.contains(&name) || CARGO_SETS_PREFIX.iter().any(|p| name.starts_with(p))
}
