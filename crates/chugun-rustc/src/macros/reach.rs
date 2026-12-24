use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::files::read_if_present;
use chugun_action::roots::absolute;
use chugun_action::services::Services;

use crate::depinfo::DepInfo;
use crate::lineage::is_library;

/// Proves that the code of a unit cannot invoke the proc macro `dylib`, which rustc only
/// loaded as a dependency of a dependency.
///
/// A unit invokes a macro by a path that starts at a crate name. With no `--extern` for the
/// macro, the name comes from `extern crate` through a `-L dependency` directory, or from a
/// re-export in a crate that the unit loaded. A re-export names the macro crate under its
/// library name or under a rename in a manifest. Another loaded proc macro can also emit
/// such a path, and an allowlisted macro holds each crate name that it emits as text in its
/// sources. So each source of the unit and of each loaded library may name the macro
/// crate only as `name::macro!`, which invokes a macro and exports nothing. The path in
/// such an invocation resolves where the code expands, so it fails in a unit without the
/// crate.
///
/// A library whose sources passed keeps a marker under the store, keyed by the digest of
/// the library and the name of the macro crate. A marker skips every read of that library.
/// The metadata of a library holds a hash of each source, and no source was newer than the
/// dep-info at the check, so the same digest means the same sources. A rename or a
/// re-export of the macro crate makes it a dependency in that metadata, so it changes the
/// digest too.
///
/// # Errors
/// Returns the file that names the macro crate in another form, or whose check cannot be
/// made: a library with no dep-info, a source newer than its dep-info, an unreadable file
/// or manifest.
pub fn unreachable(
    cwd: &Path,
    sysroot: &Path,
    listed: &BTreeSet<PathBuf>,
    dylib: &Path,
    services: &Services,
    digest: impl Fn(&Path) -> Option<Digest>,
) -> Result<(), PathBuf> {
    let lib = library_name(dylib).ok_or_else(|| dylib.to_path_buf())?;
    let own = BTreeSet::from([lib.clone()]);
    for file in listed.iter().filter(|p| !is_library(p)) {
        scan(file, &own)?;
    }
    let libraries: Vec<&PathBuf> = listed
        .iter()
        .filter(|p| is_library(p) && *p != dylib && !p.starts_with(sysroot))
        .collect();
    let closure = closure_marker(services, &libraries, &digest, &lib);
    if closure.as_ref().is_some_and(|m| m.exists()) {
        return Ok(());
    }
    for library in libraries {
        let marker = digest(library).map(|d| marker(services, d, &lib));
        if marker.as_ref().is_some_and(|m| m.exists()) {
            continue;
        }
        let (sources, dep_file) = library_sources(cwd, library).ok_or_else(|| library.clone())?;
        let stamp = modified(&dep_file).ok_or_else(|| dep_file.clone())?;
        let mut aliases = own.clone();
        if let Some(root) = sources.first() {
            aliases.extend(renames(root, &lib).ok_or_else(|| root.clone())?);
        }
        if let Some(source) = sources
            .iter()
            .find(|s| modified(s).is_none_or(|m| m > stamp))
        {
            return Err(source.clone());
        }
        for source in &sources {
            scan(source, &aliases)?;
        }
        if let Some(marker) = marker {
            remember(&marker)?;
        }
    }
    if let Some(closure) = closure {
        remember(&closure)?;
    }
    Ok(())
}

/// Writes a marker. A store that takes no marker takes no record of the unit either.
fn remember(marker: &Path) -> Result<(), PathBuf> {
    let dir = marker.parent().unwrap_or(marker);
    fs::create_dir_all(dir)
        .and_then(|()| fs::File::create(marker))
        .map_err(|_| marker.to_path_buf())?;
    Ok(())
}

/// One marker for the whole set of loaded libraries, so a unit whose libraries all passed
/// before reads no file of them.
fn closure_marker(
    services: &Services,
    libraries: &[&PathBuf],
    digest: impl Fn(&Path) -> Option<Digest>,
    lib: &str,
) -> Option<PathBuf> {
    let mut digests = libraries
        .iter()
        .map(|l| digest(l))
        .collect::<Option<Vec<Digest>>>()?;
    digests.sort();
    let mut h = KeyHasher::new("reach-closure/v1");
    h.str("lib", lib);
    for d in &digests {
        h.digest("library", d);
    }
    Some(services.root.join("reach").join(h.finish().to_hex()))
}

fn marker(services: &Services, digest: Digest, lib: &str) -> PathBuf {
    let mut h = KeyHasher::new("reach/v2");
    h.str("lib", lib);
    h.digest("library", &digest);
    services.root.join("reach").join(h.finish().to_hex())
}

fn library_name(dylib: &Path) -> Option<String> {
    let stem = dylib.file_stem()?.to_str()?.strip_prefix("lib")?;
    Some(stem.rsplit_once('-')?.0.to_owned())
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// The sources of a library from the dep-info file that cargo keeps beside it, crate root
/// first, and the path of that dep-info file.
fn library_sources(cwd: &Path, library: &Path) -> Option<(Vec<PathBuf>, PathBuf)> {
    let stem = library.file_stem()?.to_str()?.strip_prefix("lib")?;
    let dep_file = library.with_file_name(format!("{stem}.d"));
    let info = DepInfo::parse(&fs::read(&dep_file).ok()?)?;
    let sources = info
        .files()
        .iter()
        .filter(|p| !is_library(p))
        .map(|p| absolute(cwd, p))
        .collect();
    Some((sources, dep_file))
}

/// The names under which the manifests above `root` rename the package of `lib`. `None`
/// means that a manifest cannot be read, or that one that mentions the package cannot be parsed.
fn renames(root: &Path, lib: &str) -> Option<BTreeSet<String>> {
    let dashed = lib.replace('_', "-");
    let mut found = BTreeSet::new();
    for dir in root.ancestors().skip(1) {
        let manifest = dir.join("Cargo.toml");
        let Some(text) = read_if_present(&manifest).ok()? else {
            continue;
        };
        if !text.contains(lib) && !text.contains(&dashed) {
            continue;
        }
        let table: toml::Table = toml::from_str(&text).ok()?;
        collect_renames(&table, lib, &mut found);
    }
    Some(found)
}

fn collect_renames(table: &toml::Table, lib: &str, found: &mut BTreeSet<String>) {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut tables: Vec<&toml::Table> = KINDS
        .iter()
        .filter_map(|k| table.get(*k)?.as_table())
        .collect();
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for target in targets.values().filter_map(toml::Value::as_table) {
            tables.extend(KINDS.iter().filter_map(|k| target.get(*k)?.as_table()));
        }
    }
    if let Some(deps) = table
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        tables.push(deps);
    }
    for deps in tables {
        for (key, value) in deps {
            let package = value
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key);
            if package.replace('-', "_") == lib {
                found.insert(key.replace('-', "_"));
            }
        }
    }
}

fn scan(file: &Path, aliases: &BTreeSet<String>) -> Result<(), PathBuf> {
    let bytes = fs::read(file).map_err(|_| file.to_path_buf())?;
    for alias in aliases {
        for at in memchr::memmem::find_iter(&bytes, alias.as_bytes()) {
            if !names_only_an_invocation(&bytes, at, alias.len()) {
                return Err(file.to_path_buf());
            }
        }
    }
    Ok(())
}

/// Whether the occurrence at `at` is part of a longer identifier, in a line comment, or
/// `name::macro!`.
fn names_only_an_invocation(bytes: &[u8], at: usize, len: usize) -> bool {
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    if at > 0 && bytes.get(at - 1).copied().is_some_and(ident) {
        return true;
    }
    let rest = bytes.get(at + len..).unwrap_or_default();
    if rest.first().copied().is_some_and(ident) {
        return true;
    }
    let line_start = bytes
        .get(..at)
        .and_then(|b| memchr::memrchr(b'\n', b))
        .map_or(0, |n| n + 1);
    let line = bytes.get(line_start..at).unwrap_or_default();
    if line.trim_ascii_start().starts_with(b"//") {
        return true;
    }
    let Some(path) = rest.strip_prefix(b"::") else {
        return false;
    };
    let name = path.iter().take_while(|b| ident(**b)).count();
    name > 0 && path.first().is_some_and(|b| !b.is_ascii_digit()) && path.get(name) == Some(&b'!')
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::scan;

    /// The macro crate may appear only as an invocation, inside a longer identifier, or in a
    /// line comment. Each form that can name the crate for a re-export stops the scan.
    #[test]
    fn only_an_invocation_of_the_macro_crate_passes() {
        let cases: &[(&str, bool)] = &[
            ("wayland_scanner::generate_client_code!(\"a.xml\");", true),
            ("my_wayland_scanner::x(); wayland_scanner_extra::y();", true),
            ("    // see wayland_scanner::common::gen", true),
            ("pub use wayland_scanner::generate_client_code;", false),
            ("pub use wayland_scanner::*;", false),
            ("extern crate wayland_scanner;", false),
            ("pub use wayland_scanner as w;", false),
            ("use wayland_scanner::{generate_interfaces};", false),
            ("/* wayland_scanner */", false),
            (
                "wayland_scanner::generate_client_code ! (\"a.xml\");",
                false,
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        let aliases = BTreeSet::from(["wayland_scanner".to_owned()]);
        for (text, passes) in cases {
            let file = dir.path().join("lib.rs");
            std::fs::write(&file, text).unwrap();
            assert_eq!(scan(&file, &aliases).is_ok(), *passes, "{text}");
        }
    }
}
