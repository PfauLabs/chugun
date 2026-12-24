use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chugun_action::files::present;
use serde_json::{Map, Value};

use crate::measure::Category;

const INCREMENTAL: &str = "incremental";

const KEY_FIELDS: [&str; 8] = [
    "rustc",
    "features",
    "target",
    "profile",
    "path",
    "rustflags",
    "config",
    "compile_kind",
];

#[derive(Debug)]
pub(crate) struct Identity {
    pub(crate) stem: String,
    pub(crate) key: String,
    pub(crate) fingerprint: u64,
    pub(crate) deps: Vec<u64>,
}

#[derive(Debug)]
pub(crate) struct Version {
    pub(crate) pkg: String,
    pub(crate) hash: String,
    /// The directory that holds the fingerprint. A unit that loses it first is never fresh for
    /// Cargo.
    pub(crate) main: PathBuf,
    /// The other files and directories of the unit, below `base` too.
    pub(crate) others: Vec<PathBuf>,
    pub(crate) base: PathBuf,
    pub(crate) identity: Option<Identity>,
    pub(crate) mtime: SystemTime,
}

impl Version {
    /// Every path of the unit, the one with the fingerprint first.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        iter::once(&self.main).chain(&self.others)
    }

    /// The category of the executables of the unit.
    pub(crate) fn executable(&self) -> Category {
        match &self.identity {
            Some(id) if id.stem.starts_with("test-") => Category::TestExe,
            _ => Category::BinExe,
        }
    }
}

/// The unit versions of a profile, in both layouts of Cargo. One profile can hold both, when
/// two toolchains build into it.
pub(crate) fn scan(profile: &Path) -> io::Result<Vec<Version>> {
    let mut states = by_hash(profile, &[INCREMENTAL])?;
    let mut outputs = by_hash(profile, &["deps", "examples", "build"])?;
    let mut versions = Vec::new();
    for pkg in subdirs(&profile.join("build"))? {
        let Some(pkg_name) = pkg.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if pkg_name.starts_with('.') {
            continue;
        }
        for dir in subdirs(&pkg)? {
            let Some(hash) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_unit_hash(hash) {
                continue;
            }
            let (identity, mtime) = read_unit(&dir, &dir.join("fingerprint"))?;
            let state = states.remove(hash).unwrap_or_default();
            versions.push(Version {
                pkg: pkg_name.to_owned(),
                hash: hash.to_owned(),
                main: dir.clone(),
                others: state,
                base: dir.clone(),
                identity,
                mtime,
            });
        }
    }
    for dir in shared_layout_units(profile)? {
        let Some((pkg, hash)) = split_hash(&dir) else {
            continue;
        };
        let (mut identity, mtime) = read_unit(&dir, &dir)?;
        if let Some(identity) = &mut identity {
            // A unit of the other layout does not make this one superseded: Cargo reads one
            // layout only.
            identity.key.insert_str(0, "shared ");
        }
        let own = [&mut outputs, &mut states].map(|by_hash| by_hash.remove(&hash));
        let files = own.into_iter().flatten().flatten();
        versions.push(Version {
            pkg,
            hash,
            main: dir,
            others: files.collect(),
            base: profile.to_path_buf(),
            identity,
            mtime,
        });
    }
    Ok(versions)
}

/// Cargo before 1.100 keeps the fingerprint of a unit in `.fingerprint/<package>-<hash>`.
fn shared_layout_units(profile: &Path) -> io::Result<Vec<PathBuf>> {
    let mut units = present(subdirs(&profile.join(".fingerprint")))?.unwrap_or_default();
    units.sort();
    Ok(units)
}

/// The entries of `dirs` that carry the hash of their unit in the name.
fn by_hash(profile: &Path, dirs: &[&str]) -> io::Result<HashMap<String, Vec<PathBuf>>> {
    let mut found: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for dir in dirs {
        for path in present(entries(&profile.join(dir)))?.unwrap_or_default() {
            if let Some((_, hash)) = split_hash(&path) {
                found.entry(hash).or_default().push(path);
            }
        }
    }
    for paths in found.values_mut() {
        paths.sort();
    }
    Ok(found)
}

/// The incremental states whose unit is gone, with the time of their last change. Only states
/// that chugun made carry the hash of a unit. The names of rustc do not tell the unit.
pub(crate) fn abandoned(
    profile: &Path,
    versions: &[Version],
) -> io::Result<Vec<(PathBuf, SystemTime)>> {
    let units: HashSet<&str> = versions.iter().map(|v| v.hash.as_str()).collect();
    let mut found = Vec::new();
    for state in present(subdirs(&profile.join(INCREMENTAL)))?.unwrap_or_default() {
        if split_hash(&state).is_some_and(|(_, hash)| !units.contains(hash.as_str())) {
            let mut newest = modified(&state)?;
            for part in subdirs(&state)? {
                newest = newest.max(modified(&part)?);
            }
            found.push((state, newest));
        }
    }
    Ok(found)
}

fn modified(path: &Path) -> io::Result<SystemTime> {
    fs::metadata(path)?.modified()
}

/// `<name>-<hash>` before the first dot of a file name.
fn split_hash(path: &Path) -> Option<(String, String)> {
    let stem = path.file_name()?.to_str()?.split('.').next()?;
    let (name, hash) = stem.rsplit_once('-')?;
    is_unit_hash(hash).then(|| (name.to_owned(), hash.to_owned()))
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(dir)?.map(|e| Ok(e?.path())).collect()
}

fn subdirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            out.push(entry.path());
        }
    }
    Ok(out)
}

fn is_unit_hash(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The time of a unit is the time of the newest file of its fingerprint.
fn read_unit(dir: &Path, fingerprint_dir: &Path) -> io::Result<(Option<Identity>, SystemTime)> {
    let Some(files) = present(entries(fingerprint_dir))? else {
        return Ok((None, modified(dir)?));
    };
    let mut mtime = modified(fingerprint_dir)?;
    let mut json_stems = Vec::new();
    for file in files {
        mtime = mtime.max(modified(&file)?);
        let name = file.file_name().and_then(OsStr::to_str);
        json_stems.extend(
            name.and_then(|n| n.strip_suffix(".json"))
                .map(str::to_owned),
        );
    }
    let identity = match json_stems.as_slice() {
        [stem] => read_identity(fingerprint_dir, stem),
        _ => None,
    };
    Ok((identity, mtime))
}

fn read_identity(fingerprint_dir: &Path, stem: &str) -> Option<Identity> {
    let json = fs::read_to_string(fingerprint_dir.join(format!("{stem}.json"))).ok()?;
    let value: Value = serde_json::from_str(&json).ok()?;
    let mut key = Map::new();
    for field in KEY_FIELDS {
        key.insert(field.to_owned(), value.get(field)?.clone());
    }
    let hash_text = fs::read_to_string(fingerprint_dir.join(stem)).ok()?;
    let fingerprint = decode_fingerprint(hash_text.trim())?;
    let deps = value
        .get("deps")?
        .as_array()?
        .iter()
        .map(|dep| dep.get(3)?.as_u64())
        .collect::<Option<Vec<u64>>>()?;
    Some(Identity {
        stem: stem.to_owned(),
        key: Value::Object(key).to_string(),
        fingerprint,
        deps,
    })
}

/// Cargo writes the fingerprint hash as the hex of its little-endian bytes.
pub(crate) fn decode_fingerprint(text: &str) -> Option<u64> {
    if text.len() != 16 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 8];
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::decode_fingerprint;

    #[test]
    fn fingerprint_file_decodes_to_the_value_dependents_record() {
        assert_eq!(
            decode_fingerprint("e354fb6b023316ad"),
            Some(12_472_212_303_543_751_907)
        );
        assert_eq!(decode_fingerprint("e354fb6b023316"), None);
    }
}
