//! `K1` as a pure function of an explicit input snapshot. This module reads no file and no
//! environment variable. The module `gather` fills the snapshot.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::args::Opt;
use crate::policy::RustcPolicy;
use chugun_action::digest::{ActionKind, Digest, EnvDigest, EnvName, K1, KeyHasher};

/// Hash of the adapter sources that define keys and records, computed by `build.rs`.
pub const PRODUCER: &str = env!("CHUGUN_PRODUCER");

/// The part of the producer identity that a name carries. The compiler checks both cuts.
pub const PRODUCER_ID: &str = PRODUCER.split_at(32).0;
pub const PRODUCER_TAG: &str = PRODUCER.split_at(16).0;

/// The action kind. It carries the producer identity, so a change of key code never reuses
/// an old key or record. The rustc identity is a separate part of the key.
#[must_use]
pub fn kind() -> ActionKind {
    ActionKind(format!("rustc-compile/{PRODUCER_ID}"))
}

/// How the wrapper proves which proc macros ran.
#[derive(Clone, Copy, Debug)]
pub enum ClosureProof {
    /// Stable, when the lineage of a library is not known: K1 holds every library file in the
    /// search directories.
    Argv,
    /// Stable: K1 holds the library files that rustc can load, by the lineage of each one.
    Lineage,
    /// Unstable: binary dep-info lists the files that rustc loaded. They become reads of the
    /// record.
    DepInfo,
}

impl ClosureProof {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Argv => "argv",
            Self::Lineage => "lineage",
            Self::DepInfo => "dep-info",
        }
    }
}

#[derive(Debug)]
pub enum TargetSpec {
    Unspecified,
    Builtin(String),
    /// A target name that `RUST_TARGET_PATH` could resolve to a JSON file.
    Ambiguous(String),
    Json(Digest),
}

#[derive(Debug)]
pub struct ExternInput {
    pub prefix: String,
    pub name: String,
    pub digest: Option<Digest>,
    /// Set for executables, whose debug map holds the path of each linked library.
    pub path: Option<String>,
}

/// What only an executable adds to the key.
#[derive(Debug)]
pub struct LinkKey {
    pub identity: Digest,
    /// The output directory with root tokens. The debug map holds the path of each object.
    pub out_dir: String,
}

#[derive(Debug)]
pub struct SearchFile {
    pub name: OsString,
    pub digest: Digest,
}

#[derive(Debug)]
pub struct LinkDirInput {
    pub kind: String,
    pub path: String,
}

#[derive(Debug)]
pub struct EnvInput {
    pub name: EnvName,
    pub digest: EnvDigest,
}

#[derive(Debug)]
pub struct KeyInput {
    pub toolchain: Digest,
    pub sysroot: PathBuf,
    pub target_spec: TargetSpec,
    pub roots: Digest,
    /// The tokens that stand for the paths of the worktree in the outputs.
    pub path_marker: String,
    pub proof: ClosureProof,
    /// The lists that judged the macros.
    pub allowlist: Digest,
    pub opts: Vec<Opt>,
    pub input_path: OsString,
    pub externs: Vec<ExternInput>,
    pub link_dirs: Vec<LinkDirInput>,
    pub search_files: Vec<SearchFile>,
    pub env: Vec<EnvInput>,
    pub root_source: Digest,
    pub loader_override: Option<String>,
    pub link: Option<LinkKey>,
    /// The driver that runs the call between Cargo and rustc.
    pub driver: Option<DriverKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverKind {
    Clippy,
    Workspace,
}

#[derive(Clone, Copy, Debug)]
pub struct DriverKey {
    pub kind: DriverKind,
    pub identity: Digest,
}

/// Policy checks that decide whether the unit may enter the cache at all.
///
/// # Errors
/// Returns the policy that disables caching for this unit.
pub fn check_policy(input: &KeyInput) -> Result<(), RustcPolicy> {
    if let Some(name) = &input.loader_override {
        return Err(RustcPolicy::LoaderEnvironment(name.clone()));
    }
    if let TargetSpec::Ambiguous(_) = input.target_spec {
        return Err(RustcPolicy::TargetNameViaSearchPath);
    }
    Ok(())
}

#[must_use]
pub fn derive(input: &KeyInput) -> K1 {
    let mut h = KeyHasher::for_action(&kind());
    fields(input, &mut |tag, value| h.bytes(tag, value));
    K1(h.finish())
}

/// The preimage of `K1` after the action kind: tagged fields in a fixed order.
pub fn fields(input: &KeyInput, field: &mut dyn FnMut(&str, &[u8])) {
    field("phase", b"k1");
    field("toolchain", input.toolchain.as_bytes());
    field("roots", input.roots.as_bytes());
    field("sysroot", input.sysroot.as_os_str().as_encoded_bytes());
    field("path-mode", input.path_marker.as_bytes());
    field("closure-proof", input.proof.name().as_bytes());
    field("allowlist", input.allowlist.as_bytes());
    match &input.target_spec {
        TargetSpec::Unspecified => field("target", b""),
        TargetSpec::Builtin(t) | TargetSpec::Ambiguous(t) => field("target-builtin", t.as_bytes()),
        TargetSpec::Json(d) => field("target-json", d.as_bytes()),
    }
    if let Some(link) = &input.link {
        field("unit-kind", b"executable");
        field("link-identity", link.identity.as_bytes());
        field("link-out-dir", link.out_dir.as_bytes());
        field("link-flags", b"oso-prefix/target-root/v2");
    }
    match &input.driver {
        Some(DriverKey {
            kind: DriverKind::Clippy,
            identity,
        }) => {
            field("driver", b"clippy");
            field("clippy-identity", identity.as_bytes());
        }
        Some(DriverKey {
            kind: DriverKind::Workspace,
            identity,
        }) => {
            field("driver", b"workspace");
            field("workspace-identity", identity.as_bytes());
        }
        None => {}
    }
    opt_fields(&input.opts, field);
    field("input", input.input_path.as_encoded_bytes());
    for e in &input.externs {
        field("extern-prefix", e.prefix.as_bytes());
        field("extern", e.name.as_bytes());
        if let Some(d) = &e.digest {
            field("extern-digest", d.as_bytes());
        }
        if let Some(path) = &e.path {
            field("extern-path", path.as_bytes());
        }
    }
    for dir in &input.link_dirs {
        field("link-dir-kind", dir.kind.as_bytes());
        field("link-dir", dir.path.as_bytes());
    }
    for f in &input.search_files {
        field("search-file", f.name.as_encoded_bytes());
        field("search-digest", f.digest.as_bytes());
    }
    for e in &input.env {
        field("env-name", e.name.0.as_bytes());
        field("env-digest", e.digest.to_text().as_bytes());
    }
    field("root-source", input.root_source.as_bytes());
}

/// `--out-dir`, `-L` and `--extern` are left out: other fields hold what they select.
/// `--cfg` and `--check-cfg` are sorted, because their order has no effect.
fn opt_fields(opts: &[Opt], field: &mut dyn FnMut(&str, &[u8])) {
    let mut cfgs = Vec::new();
    for Opt { flag, value } in opts {
        let value = value.as_deref().unwrap_or_default();
        match flag.as_str() {
            "--out-dir" | "-L" | "--extern" => {}
            "--cfg" | "--check-cfg" => cfgs.push((flag.as_str(), value)),
            _ => {
                field("flag", flag.as_bytes());
                field("value", value.as_encoded_bytes());
            }
        }
    }
    cfgs.sort();
    for (flag, value) in cfgs {
        field("cfg-flag", flag.as_bytes());
        field("cfg", value.as_encoded_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(text: &str) -> Digest {
        Digest::of(text.as_bytes())
    }

    fn input(out_dir: &str, extern_path: &str) -> KeyInput {
        KeyInput {
            toolchain: digest("toolchain"),
            sysroot: PathBuf::from("/sysroot"),
            target_spec: TargetSpec::Unspecified,
            roots: digest("roots"),
            path_marker: String::new(),
            proof: ClosureProof::Argv,
            allowlist: digest("allowlist"),
            opts: Vec::new(),
            input_path: OsString::from("app/src/main.rs"),
            externs: vec![ExternInput {
                prefix: String::new(),
                name: "a".into(),
                digest: Some(digest("rlib")),
                path: Some(extern_path.into()),
            }],
            link_dirs: Vec::new(),
            search_files: Vec::new(),
            env: Vec::new(),
            root_source: digest("source"),
            loader_override: None,
            link: Some(LinkKey {
                identity: digest("linker"),
                out_dir: out_dir.into(),
            }),
            driver: None,
        }
    }

    #[test]
    fn an_executable_key_follows_the_paths_that_reach_its_debug_map() {
        let base = derive(&input(
            "$TARGET/build/app/h/out",
            "$TARGET/build/a/h/out/liba.rlib",
        ));
        let again = derive(&input(
            "$TARGET/build/app/h/out",
            "$TARGET/build/a/h/out/liba.rlib",
        ));
        let other_out = derive(&input(
            "$TARGET/build/app/g/out",
            "$TARGET/build/a/h/out/liba.rlib",
        ));
        let other_extern = derive(&input(
            "$TARGET/build/app/h/out",
            "$TARGET/build/a/g/out/liba.rlib",
        ));
        assert_eq!(base, again);
        assert_ne!(base, other_out);
        assert_ne!(base, other_extern);
    }

    #[test]
    fn a_new_linker_identity_gives_a_new_key() {
        let mut changed = input("$TARGET/o", "$TARGET/e");
        changed.link.as_mut().unwrap().identity = digest("another linker");
        assert_ne!(derive(&input("$TARGET/o", "$TARGET/e")), derive(&changed));
    }
}
