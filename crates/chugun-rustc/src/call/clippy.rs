//! What a clippy-driver call adds to a rustc call: the driver identity, the lookup of the
//! configuration files, and the lints that depend on state outside the dep-info.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::error::{Context, Result};
use chugun_action::roots::absolute;
use chugun_action::snapshot::{Answer, DigestCache};

use crate::args::Opt;
use crate::toolchain::Toolchain;

pub const CONF_SPEC: &str = "clippy-conf/v2";

pub const ENV: &[&str] = &[
    "CLIPPY_ARGS",
    "CLIPPY_CONF_DIR",
    "CLIPPY_TERMINAL_WIDTH",
    "SYSROOT",
];

/// The separator that `cargo clippy` puts between the words of `CLIPPY_ARGS`.
const HACKERY: &str = "__CLIPPY_HACKERY__";

const CONF_NAMES: [&str; 2] = [".clippy.toml", "clippy.toml"];

/// The members of `clippy::cargo`. That group runs `cargo metadata`, whose answer depends on
/// every manifest and on `Cargo.lock`, so a crate that enables one of them gets no record.
const CARGO_LINTS: &[&str] = &[
    "cargo",
    "cargo_common_metadata",
    "lint_groups_priority",
    "multiple_crate_versions",
    "negative_feature_names",
    "redundant_feature_names",
    "wildcard_dependencies",
];

/// The driver is the one in the `bin` directory of the probed sysroot. Any other program,
/// a rustup proxy included, runs without a cache.
#[must_use]
pub fn is_sysroot_driver(driver: &Path, toolchain: &Toolchain) -> bool {
    let canonical = |p: &Path| fs::canonicalize(p).ok();
    let expected = canonical(&toolchain.sysroot.join("bin").join("clippy-driver"));
    expected.is_some() && canonical(driver) == expected
}

/// # Errors
/// Returns an error when the driver cannot be read.
pub fn identity(driver: &Path, cache: &DigestCache) -> Result<Digest> {
    let file = fs::canonicalize(driver).context(driver.display())?;
    let mut h = KeyHasher::new("clippy-identity/v1");
    h.digest("driver", &cache.answer(&file).have(&file)?);
    Ok(h.finish())
}

/// Drops the blanks around `::`, so that `clippy :: cargo` reads as `clippy::cargo`.
fn joined(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            pending.push(c);
            continue;
        }
        if !(c == ':' || out.ends_with(':')) {
            out.push_str(&pending);
        }
        pending.clear();
        out.push(c);
    }
    out.push_str(&pending);
    out
}

fn token_names_cargo_lint(token: &str) -> bool {
    let flag = ["-W", "-A", "-D", "-F"]
        .iter()
        .find_map(|f| token.strip_prefix(f))
        .unwrap_or(token);
    let name = flag.replace('-', "_");
    let name = name.strip_prefix("clippy::").unwrap_or(&name);
    CARGO_LINTS.contains(&name) && (name != "cargo" || flag.starts_with("clippy::"))
}

fn names_cargo_lint(text: &str) -> bool {
    joined(&text.replace(HACKERY, " "))
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | ':')))
        .any(token_names_cargo_lint)
}

/// True when the flags or `CLIPPY_ARGS` enable a lint of the `cargo` group.
#[must_use]
pub fn enables_cargo_group(opts: &[Opt], clippy_args: Option<&OsStr>) -> bool {
    opts.iter()
        .filter(|o| {
            matches!(
                o.flag.as_str(),
                "-A" | "-W"
                    | "-D"
                    | "-F"
                    | "--allow"
                    | "--warn"
                    | "--deny"
                    | "--forbid"
                    | "--force-warn"
            )
        })
        .any(|o| names_cargo_lint(o.value_str()))
        || clippy_args.is_some_and(|a| names_cargo_lint(&a.to_string_lossy()))
}

/// True when a source file names a lint of the `cargo` group, in an attribute or elsewhere.
#[must_use]
pub fn source_names_cargo_lint(text: &str) -> bool {
    names_cargo_lint(text)
}

/// True for a file that clippy can read its configuration from.
#[must_use]
pub fn is_conf(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| CONF_NAMES.iter().any(|conf| name == *conf))
}

/// Where clippy starts to look for a configuration file.
pub fn start_dir(cwd: &Path) -> PathBuf {
    let from_env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    from_env("CLIPPY_CONF_DIR")
        .or_else(|| from_env("CARGO_MANIFEST_DIR"))
        .map_or_else(|| cwd.to_path_buf(), |dir| absolute(cwd, Path::new(&dir)))
}

/// The answers for `.clippy.toml` and `clippy.toml` in the start directory and in each
/// ancestor, by the lexical path and by the resolved path. The digest holds each file and the
/// number of directories below it, so a record serves another worktree whose directories answer
/// the same way. Directories above the last file do not count: a worktree at another depth looks
/// into more of them and finds as little. `None` when a candidate exists but cannot be read.
#[must_use]
pub fn conf_digest(start: &Path, cache: &DigestCache) -> Option<Digest> {
    let start = start.to_path_buf();
    let mut h = KeyHasher::new(CONF_SPEC);
    let mut walks = vec![("lexical", start.clone())];
    if let Ok(resolved) = fs::canonicalize(&start)
        && resolved != start
    {
        walks.push(("resolved", resolved));
    }
    for (label, from) in walks {
        h.str("walk", label);
        for (depth, dir) in (0_u64..).zip(from.ancestors()) {
            for name in CONF_NAMES {
                match cache.answer(&dir.join(name)) {
                    Answer::Have(d) => {
                        h.bytes("depth", &depth.to_le_bytes());
                        h.digest(name, &d);
                    }
                    Answer::Absent => {}
                    Answer::Refused(_) => return None,
                }
            }
        }
    }
    Some(h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn group_members_are_recognized_in_any_spelling() {
        for text in [
            "clippy::cargo",
            "clippy::cargo-common-metadata",
            "#![warn(clippy::multiple_crate_versions)]",
            "-W clippy::wildcard-dependencies",
            "-W__CLIPPY_HACKERY__clippy::cargo__CLIPPY_HACKERY__",
            "__CLIPPY_HACKERY__--no-deps__CLIPPY_HACKERY__-Dclippy::cargo",
            "-Aclippy::multiple_crate_versions",
            "-Fcargo_common_metadata",
            "--warn=clippy::cargo",
            "--force-warn=clippy::cargo",
            "#![warn(clippy :: cargo)]",
            "#![warn(\n    clippy\n    ::\n    wildcard_dependencies,\n)]",
        ] {
            assert!(names_cargo_lint(text), "{text}");
        }
        for text in [
            "clippy::pedantic",
            "cargo_metadata_is_a_word",
            "unused_cargo",
            "cargo",
            "-Wclippy::pedantic",
            "__CLIPPY_HACKERY__--no-deps__CLIPPY_HACKERY__",
            "clippy :: pedantic",
        ] {
            assert!(!names_cargo_lint(text), "{text}");
        }
    }

    fn digest_at(dir: &Path) -> Option<Digest> {
        let cache = DigestCache::new(dir.join("..").join("statcache"));
        conf_digest(dir, &cache)
    }

    #[test]
    fn the_configuration_digest_follows_the_answers_and_not_the_paths() {
        let base = tempfile::tempdir().unwrap();
        let (one, two) = (base.path().join("x/ws"), base.path().join("y/ws"));
        let deep = base.path().join("x/more/dirs/ws");
        for dir in [&one, &two, &deep] {
            fs::create_dir_all(dir).unwrap();
        }
        let plain = digest_at(&one).unwrap();
        assert_eq!(Some(plain), digest_at(&two));
        assert_eq!(Some(plain), digest_at(&deep), "another depth");
        fs::write(base.path().join("x/clippy.toml"), "msrv = \"1.70\"\n").unwrap();
        let above = digest_at(&one).unwrap();
        assert_ne!(plain, above);
        assert_eq!(Some(plain), digest_at(&two));
        assert_ne!(Some(plain), digest_at(&deep));
        fs::remove_file(base.path().join("x/clippy.toml")).unwrap();
        fs::write(one.join("clippy.toml"), "msrv = \"1.70\"\n").unwrap();
        assert_ne!(
            Some(above),
            digest_at(&one),
            "the same file at another place"
        );
        fs::remove_file(one.join("clippy.toml")).unwrap();
        fs::write(one.join(".clippy.toml"), "").unwrap();
        assert_ne!(Some(plain), digest_at(&one));
        fs::remove_file(one.join(".clippy.toml")).unwrap();
        fs::create_dir(one.join("clippy.toml")).unwrap();
        assert_eq!(digest_at(&one), None);
    }

    #[test]
    fn the_list_covers_the_cargo_group_of_the_installed_driver() {
        let Ok(out) = std::process::Command::new("clippy-driver")
            .args(["-W", "help"])
            .output()
        else {
            return;
        };
        let help = String::from_utf8_lossy(&out.stdout);
        let Some(line) = help
            .lines()
            .find(|l| l.trim_start().starts_with("clippy::cargo "))
        else {
            return;
        };
        for member in line.split_whitespace().skip(1) {
            let name = member.trim_end_matches(',').replace('-', "_");
            let name = name.strip_prefix("clippy::").unwrap_or(&name);
            assert!(
                CARGO_LINTS.contains(&name),
                "{name} is missing from CARGO_LINTS"
            );
        }
    }
}
