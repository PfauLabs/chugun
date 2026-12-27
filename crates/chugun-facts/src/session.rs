//! Facts of one workspace in the chugun store: ingest of the driver output, the unit table,
//! the check of the recorded reads, and the merged index file.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_action::coord::Coord;
use chugun_action::digest::{ActionKind, Digest, K1, K2, KeyHasher};
use chugun_action::files::write_atomic;
use chugun_action::record::{BlobKey, Exposure, FORMAT_VERSION, Form, Output, Read, Record, Role};
use chugun_action::roots::{RootName, Roots};
use chugun_action::services::Services;
use chugun_action::snapshot::Answer;
use chugun_store::os;
use serde::{Deserialize, Serialize};

use crate::codec::decode;
use crate::index;
use crate::model::Facts;

/// Services of the store at `root`, without reading `CHUGUN_STORE`.
///
/// # Errors
/// Returns an error when the store cannot be opened.
pub fn services_at(root: &Path) -> Result<Services> {
    Ok(Services::at(root.to_path_buf())?)
}

pub const KIND: &str = "chugun-rx-facts/1";

#[derive(Debug)]
pub struct SessionError(pub String);

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SessionError {}

impl From<io::Error> for SessionError {
    fn from(e: io::Error) -> Self {
        Self(e.to_string())
    }
}

impl From<chugun_action::error::Error> for SessionError {
    fn from(e: chugun_action::error::Error) -> Self {
        Self(e.to_string())
    }
}

impl From<index::IndexError> for SessionError {
    fn from(e: index::IndexError) -> Self {
        Self(e.to_string())
    }
}

type Result<T> = std::result::Result<T, SessionError>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnitRef {
    pub k1: K1,
    pub k2: K2,
}

pub struct Workspace {
    pub root: PathBuf,
    pub state: PathBuf,
    pub key: String,
}

impl Workspace {
    /// # Errors
    /// Returns an error when `cwd` is not inside a Cargo workspace.
    pub fn locate(cwd: &Path, services: &Services) -> Result<Self> {
        let out = Command::new("cargo")
            .args(["locate-project", "--workspace", "--message-format", "plain"])
            .current_dir(cwd)
            .env("RUSTC_WRAPPER", "")
            .output()?;
        if !out.status.success() {
            return Err(SessionError("not inside a Cargo workspace".into()));
        }
        let manifest = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let root = manifest
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        Ok(Self::at(root, services))
    }

    #[must_use]
    pub fn at(root: PathBuf, services: &Services) -> Self {
        // A directory that is gone keeps its name, and the first read reports it.
        let root = os::canonical(&root).unwrap_or(root);
        let key = Digest::of(root.as_os_str().as_encoded_bytes()).short::<8>();
        let state = services.root.join("rx").join(&key);
        Self { root, state, key }
    }

    #[must_use]
    pub fn out_dir(&self) -> PathBuf {
        self.state.join("out")
    }

    #[must_use]
    pub fn target_dir(&self) -> PathBuf {
        self.state.join("target")
    }

    fn units_file(&self) -> PathBuf {
        self.state.join("units.json")
    }

    fn roots(&self) -> Roots {
        Roots::new(&self.root, vec![(RootName::new("WS"), self.root.clone())])
    }

    #[must_use]
    pub fn units(&self) -> BTreeMap<String, UnitRef> {
        fs::read(self.units_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_units(&self, units: &BTreeMap<String, UnitRef>) -> Result<()> {
        write_atomic(
            &self.units_file(),
            &serde_json::to_vec_pretty(units).map_err(io::Error::other)?,
        )?;
        Ok(())
    }
}

/// The unit label: crate, unit kind and a digest of the configuration that changes what the
/// crate means.
#[must_use]
pub fn label(facts: &Facts) -> String {
    let mut h = KeyHasher::new("chugun-rx-unit");
    let mut args = facts.header.argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cfg" | "--crate-type" | "--edition" => {
                h.str("flag", arg);
                if let Some(v) = args.next() {
                    h.str("value", v);
                }
            }
            "--test" => h.str("flag", arg),
            other if other.starts_with("--cfg=") || other.starts_with("--edition=") => {
                h.str("flag", other);
            }
            _ => {}
        }
    }
    format!(
        "{}:{}:{}",
        facts.header.crate_name,
        facts.header.unit.text(),
        h.finish().short::<4>()
    )
}

fn keys(facts: &Facts, label: &str, reads: &[Read]) -> Result<(K1, K2)> {
    let kind = ActionKind(KIND.to_owned());
    let mut h = KeyHasher::for_action(&kind);
    h.str("phase", "k1");
    h.str("toolchain", &facts.header.toolchain);
    h.str("producer", &facts.header.producer);
    h.bytes("sections", &facts.header.sections.to_le_bytes());
    h.str("label", label);
    let k1 = K1(h.finish());
    let k2 = Record::k2(&kind, &k1, reads)?;
    Ok((k1, k2))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ingest {
    pub published: usize,
    pub raced: usize,
    pub unreadable: usize,
}

/// Publishes each fact file of `ws.out_dir()` as a record and updates the unit table. A
/// unit whose source changed after rustc read it is dropped: the next refresh runs it again.
///
/// # Errors
/// Returns an error when the store cannot be written.
pub fn ingest(services: &Services, ws: &Workspace) -> Result<Ingest> {
    let mut report = Ingest::default();
    let coord = Coord::open(&services.root)?;
    let mut units = ws.units();
    let roots = ws.roots();
    let Ok(listing) = fs::read_dir(ws.out_dir()) else {
        return Ok(report);
    };
    let mut paths: Vec<PathBuf> = listing
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "krx"))
        .collect();
    paths.sort();
    for path in paths {
        let bytes = fs::read(&path)?;
        // Best effort: a fact file that stays is read and merged again with the same result.
        let _ = fs::remove_file(&path);
        let Ok(facts) = decode::<Facts>(&bytes) else {
            report.unreadable += 1;
            continue;
        };
        let cwd = Path::new(&facts.header.cwd);
        let mut reads = Vec::new();
        let mut raced = false;
        for file in facts.files.iter().filter(|f| !f.external) {
            let abs = index::canonical(cwd, Path::new(&file.path));
            match services.digests.answer(&abs) {
                Answer::Have(d) if d.as_bytes() == &file.digest => {
                    reads.push(Read::File {
                        path: roots.tokenize_path(&abs),
                        digest: d,
                    });
                }
                _ => raced = true,
            }
        }
        if raced {
            report.raced += 1;
            continue;
        }
        for input in &facts.inputs {
            let abs = index::canonical(cwd, Path::new(&input.path));
            if let Some(d) = Digest::from_hex(&chugun_store::hex(&input.digest)) {
                reads.push(Read::File {
                    path: roots.tokenize_path(&abs),
                    digest: d,
                });
            }
        }
        let name = label(&facts);
        let (k1, k2) = keys(&facts, &name, &reads)?;
        // The collector waits for the sessions that hold a key before it deletes a blob that they can
        // have found in the store.
        let store_lock = coord.gc_shared()?;
        let mut lease = coord.lease()?;
        lease.hold(&k1)?;
        let _interest = coord.interest(&k1)?;
        let blob = services.publish_bytes(&bytes)?;
        let record = Record {
            v: FORMAT_VERSION,
            k1,
            k2,
            tool: facts.header.producer.clone(),
            kind: ActionKind(KIND.to_owned()),
            label: name.clone(),
            reads,
            outputs: vec![Output {
                role: Role::new("facts"),
                exposure: Exposure::Auxiliary,
                form: Form::File,
                name: format!("{name}.krx"),
                blob: BlobKey(blob),
                size: bytes.len() as u64,
                executable: false,
                keep: false,
            }],
            stdout_blob: None,
            stderr_blob: None,
            created_ns: now_ns(),
            group: Some(format!("rx:{}:{name}", ws.key)),
        };
        services.publish_record(&record)?;
        drop(store_lock);
        units.insert(name, UnitRef { k1, k2 });
        report.published += 1;
    }
    ws.save_units(&units)?;
    Ok(report)
}

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

pub struct LoadedUnit {
    pub label: String,
    pub unit: UnitRef,
    pub record: Record,
    /// Source files whose digest differs from the one that the facts recorded.
    pub changed: Vec<PathBuf>,
}

/// The current record of each unit, with the files that moved since it was written. A unit
/// whose record or blob is gone is left out.
#[must_use]
pub fn load(services: &Services, ws: &Workspace) -> Vec<LoadedUnit> {
    let roots = ws.roots();
    let mut out = Vec::new();
    for (label, unit) in ws.units() {
        let Some(record) = services
            .actions
            .candidates(&unit.k1)
            .into_iter()
            .find(|r| r.k2 == unit.k2)
        else {
            continue;
        };
        let mut changed = Vec::new();
        for read in &record.reads {
            let Read::File { path, digest } = read else {
                continue;
            };
            let Some(abs) = roots.resolve(path) else {
                continue;
            };
            if abs.starts_with(&ws.state) {
                continue;
            }
            if services.digests.answer(&abs) != Answer::Have(*digest) {
                changed.push(abs);
            }
        }
        out.push(LoadedUnit {
            label,
            unit,
            record,
            changed,
        });
    }
    out
}

/// The facts of a unit.
///
/// # Errors
/// Returns an error when the blob is missing or does not decode.
pub fn facts_of(services: &Services, unit: &LoadedUnit) -> Result<Facts> {
    let output = unit
        .record
        .outputs
        .first()
        .ok_or_else(|| SessionError("record has no output".into()))?;
    let bytes = services
        .store
        .read(&output.blob.0)
        .map_err(|e| SessionError(e.to_string()))?;
    decode(&bytes).map_err(|e| SessionError(e.to_string()))
}

/// Path of the merged index of `units`, built when it does not exist. Older index files of
/// the workspace are removed.
///
/// # Errors
/// Returns an error when a unit cannot be read or the index cannot be written.
pub fn ensure_index(services: &Services, ws: &Workspace, units: &[LoadedUnit]) -> Result<PathBuf> {
    let mut h = KeyHasher::new("chugun-rx-index");
    h.bytes("format", &index::VERSION.to_le_bytes());
    for unit in units {
        h.str("label", &unit.label);
        h.digest("k2", &unit.unit.k2.0);
    }
    let name = format!("index-{}.bin", h.finish().to_hex());
    let path = ws.state.join(&name);
    if path.exists() {
        return Ok(path);
    }
    let facts: Vec<Facts> = units
        .iter()
        .map(|u| facts_of(services, u))
        .collect::<Result<_>>()?;
    write_atomic(&path, &index::build(&facts)?)?;
    if let Ok(listing) = fs::read_dir(&ws.state) {
        for entry in listing.flatten() {
            let file = entry.file_name();
            let text = file.to_string_lossy();
            if text.starts_with("index-") && text != name {
                // Best effort: an old index costs only disk space.
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(path)
}

#[derive(Debug, Default)]
pub struct Refresh {
    pub cargo_ok: bool,
    pub stderr: String,
    pub ingest: Ingest,
}

/// Runs `cargo check` over the workspace with the driver as the workspace wrapper, in a
/// target directory that belongs to the facts, then ingests what the driver wrote. The extra
/// variables reach the driver, for the probe of the oracle.
///
/// # Errors
/// Returns an error when Cargo cannot start or the store cannot be written.
pub fn refresh(
    services: &Services,
    ws: &Workspace,
    driver: &Path,
    extra_env: &[(&str, &Path)],
) -> Result<Refresh> {
    fs::create_dir_all(ws.out_dir())?;
    let mut command = Command::new("cargo");
    command
        .args(["check", "--workspace", "--all-targets", "--color", "never"])
        .current_dir(&ws.root)
        .env("RUSTC_WRAPPER", "")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env("RUSTC_WORKSPACE_WRAPPER", driver)
        .env("CARGO_TARGET_DIR", ws.target_dir())
        .env("CARGO_INCREMENTAL", "0")
        .env("CHUGUN_RX_OUT", ws.out_dir());
    for (name, value) in extra_env {
        command.env(name, value);
    }
    let output = command.output()?;
    Ok(Refresh {
        cargo_ok: output.status.success(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        ingest: ingest(services, ws)?,
    })
}

/// The driver binary: `CHUGUN_RX`, else `chugun-rx` beside the running executable.
#[must_use]
pub fn find_driver() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CHUGUN_RX") {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let beside = exe.parent()?.join("chugun-rx");
    beside.is_file().then_some(beside)
}
