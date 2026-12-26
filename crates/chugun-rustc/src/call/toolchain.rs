use std::collections::BTreeSet;
use std::env::consts::{DLL_PREFIX, EXE_SUFFIX};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::error::{Context, Error, Result};
use chugun_action::snapshot::{DigestCache, Fingerprint, Nanos};
use chugun_store::os;

#[derive(Clone, Debug)]
pub struct Toolchain {
    pub version_text: String,
    pub sysroot: PathBuf,
    pub host: String,
    pub channel: Channel,
}

/// Whether rustc accepts `-Z` flags for the crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Unstable,
}

impl Channel {
    /// rustc reads `RUSTC_BOOTSTRAP` in the same way: `1` is for each crate, `-1` makes a
    /// nightly toolchain stable, and any other value is a list of crate names.
    fn of(release: &str, bootstrap: Option<&str>, crate_name: &str) -> Self {
        let nightly = release.contains("nightly") || release.contains("-dev");
        match bootstrap {
            Some("1") => Self::Unstable,
            Some(names) if names.split(',').any(|name| name == crate_name) => Self::Unstable,
            Some("-1") => Self::Stable,
            _ if nightly => Self::Unstable,
            _ => Self::Stable,
        }
    }
}

impl Toolchain {
    /// Runs `rustc -vV` and `rustc --print sysroot`, or reads the result of an earlier run
    /// for the same binary. The cache entry is valid only for an unchanged binary. The channel
    /// depends on `crate_name`, because `RUSTC_BOOTSTRAP` can name crates.
    ///
    /// # Errors
    /// Returns an error when rustc cannot be run or prints unexpected text.
    pub fn probe(rustc: &OsStr, crate_name: &str, cache_dir: &Path) -> Result<Self> {
        let entry = cache_entry(rustc, cache_dir);
        let cached = entry.as_ref().and_then(|e| fs::read_to_string(e).ok());
        if let Some((sysroot, version)) = cached.as_deref().and_then(|t| t.split_once('\n')) {
            return Self::from_parts(version.to_owned(), PathBuf::from(sysroot), crate_name);
        }
        let version = run_text(rustc, &["-vV"])?;
        let sysroot = run_text(rustc, &["--print", "sysroot"])?;
        let sysroot = sysroot.trim_end().to_owned();
        if let Some(entry) = entry.filter(|_| is_the_compiler(rustc, Path::new(&sysroot))) {
            let tmp = entry.with_extension(format!("t{}", std::process::id()));
            let written = fs::create_dir_all(cache_dir)
                .and_then(|()| fs::write(&tmp, format!("{sysroot}\n{version}")))
                .and_then(|()| fs::rename(&tmp, &entry));
            if written.is_err() {
                // Best effort: the memo is optional, and a leftover temp file is harmless.
                let _ = fs::remove_file(&tmp);
            }
        }
        Self::from_parts(version, PathBuf::from(sysroot), crate_name)
    }

    fn from_parts(version_text: String, sysroot: PathBuf, crate_name: &str) -> Result<Self> {
        let field = |name: &str| {
            version_text
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .map(|v| v.trim().to_owned())
        };
        let host = field("host:").ok_or_else(|| Error::new("rustc -vV has no host"))?;
        let release = field("release:").ok_or_else(|| Error::new("rustc -vV has no release"))?;
        let bootstrap = std::env::var("RUSTC_BOOTSTRAP").ok();
        Ok(Self {
            channel: Channel::of(&release, bootstrap.as_deref(), crate_name),
            version_text,
            sysroot,
            host,
        })
    }

    /// True when rustc accepts incremental state from another working directory. From 1.98, it
    /// keeps the directory that `-Zremap-cwd-prefix` maps out of the hash of its options
    /// (rust-lang/rust#157348).
    #[must_use]
    pub fn shares_incremental_state(&self) -> bool {
        let release = self
            .version_text
            .lines()
            .find_map(|l| l.strip_prefix("release: 1."))
            .and_then(|minor| minor.split('.').next()?.parse::<u32>().ok());
        self.channel == Channel::Unstable && release.is_some_and(|minor| minor >= 98)
    }

    /// Digest of the rustc driver, the standard library files and the code generation backends
    /// for the host and the target. A memo under `memo_dir` keeps the digest for the stat
    /// fingerprints of these files, when each file was older than the racy margin. An equal
    /// set of fingerprints then means equal content, as in the stat cache.
    ///
    /// # Errors
    /// Returns an error when a toolchain file cannot be read.
    pub fn identity(
        &self,
        target: Option<&str>,
        cache: &DigestCache,
        memo_dir: &Path,
    ) -> Result<Digest> {
        let files = self.identity_files(target)?;
        let (entry, settled) = self.memo_entry(&files, memo_dir)?;
        if let Some(digest) = fs::read_to_string(&entry)
            .ok()
            .and_then(|t| Digest::from_hex(t.trim()))
        {
            return Ok(digest);
        }
        let mut h = KeyHasher::new("toolchain/v1");
        h.str("version", &self.version_text);
        for file in files {
            h.os(
                "file",
                file.strip_prefix(&self.sysroot)
                    .unwrap_or(&file)
                    .as_os_str(),
            );
            h.digest("digest", &cache.answer(&file).have(&file)?);
        }
        let identity = h.finish();
        if settled {
            let tmp = entry.with_extension(format!("tmp{}", std::process::id()));
            let written = fs::create_dir_all(memo_dir)
                .and_then(|()| fs::write(&tmp, identity.to_hex()))
                .and_then(|()| fs::rename(&tmp, &entry));
            if written.is_err() {
                // Best effort: the memo is optional, and a leftover temp file is harmless.
                let _ = fs::remove_file(&tmp);
            }
        }
        Ok(identity)
    }

    /// A program of the toolchain, such as `clippy-driver`.
    #[must_use]
    pub fn tool(&self, name: &str) -> PathBuf {
        self.sysroot.join("bin").join(format!("{name}{EXE_SUFFIX}"))
    }

    /// The memo file for the stat fingerprints of `files`, and whether each file was older
    /// than the racy margin. Only a memo of settled files is written.
    fn memo_entry(&self, files: &BTreeSet<PathBuf>, memo_dir: &Path) -> Result<(PathBuf, bool)> {
        let now = Nanos::now();
        let mut key = KeyHasher::new("toolchain-memo/v2");
        key.str("version", &self.version_text);
        let mut settled = true;
        for file in files {
            let fp = Fingerprint::of(file).context(file.display())?;
            settled &= fp.settled_before(now);
            key.os("file", file.as_os_str());
            key.bytes("fingerprint", &fp.to_bytes());
        }
        Ok((memo_dir.join(key.finish().to_hex()), settled))
    }

    fn identity_files(&self, target: Option<&str>) -> Result<BTreeSet<PathBuf>> {
        let mut files = BTreeSet::new();
        files.insert(self.tool("rustc"));
        let lib = self.sysroot.join("lib");
        // Windows looks for the libraries of a program beside it.
        let drivers = if cfg!(windows) {
            self.sysroot.join("bin")
        } else {
            lib.clone()
        };
        let driver = format!("{DLL_PREFIX}rustc_driver");
        for entry in fs::read_dir(&drivers).context(drivers.display())?.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&driver) {
                files.insert(entry.path());
            }
        }
        let triples: BTreeSet<&str> = [Some(self.host.as_str()), target]
            .into_iter()
            .flatten()
            .map(|t| t.strip_suffix(".json").unwrap_or(t))
            .collect();
        for triple in triples {
            for sub in ["lib", "codegen-backends"] {
                let dir = lib.join("rustlib").join(triple).join(sub);
                let Ok(listing) = fs::read_dir(&dir) else {
                    continue;
                };
                files.extend(
                    listing
                        .flatten()
                        .filter(|e| {
                            e.file_type().is_ok_and(|t| {
                                t.is_file() || (t.is_symlink() && e.path().is_file())
                            })
                        })
                        .map(|e| e.path()),
                );
            }
        }
        Ok(files)
    }
}

fn cache_entry(rustc: &OsStr, cache_dir: &Path) -> Option<PathBuf> {
    let fp = Fingerprint::of(Path::new(rustc)).ok()?;
    let mut h = KeyHasher::new("probe/v2");
    h.os("rustc", rustc);
    h.str("fingerprint", &format!("{fp:?}"));
    for var in ["RUSTUP_TOOLCHAIN", "RUSTC_BOOTSTRAP"] {
        h.os(var, &std::env::var_os(var).unwrap_or_else(OsString::new));
    }
    Some(cache_dir.join(h.finish().to_hex()))
}

/// False for a proxy, such as the one of rustup, and for a script. The compiler behind it can change
/// while its own file stays the same, so its answer is good for one call only. A file in the store of
/// Nix never changes, and what it starts is in the store too.
fn is_the_compiler(rustc: &OsStr, sysroot: &Path) -> bool {
    let (Ok(rustc), Ok(sysroot)) = (os::canonical(rustc), os::canonical(sysroot)) else {
        return false;
    };
    rustc.parent() == Some(&sysroot.join("bin")) || rustc.starts_with("/nix/store")
}

fn run_text(rustc: &OsStr, args: &[&str]) -> Result<String> {
    let out = Command::new(rustc)
        .args(args)
        .output()
        .context("run rustc probe")?;
    if !out.status.success() {
        return Err(Error::new(format!("rustc {args:?} failed")));
    }
    String::from_utf8(out.stdout).context("rustc probe output")
}

#[cfg(test)]
mod tests {
    use std::env::consts::DLL_PREFIX;
    use std::fs::{self, File};

    use chugun_action::digest::Digest;
    use chugun_action::snapshot::{DigestCache, Fingerprint};

    use super::{Channel, Toolchain};

    #[test]
    fn a_crate_takes_unstable_flags_when_rustc_does() {
        use Channel::{Stable, Unstable};
        for (value, on_stable, on_nightly) in [
            (None, Stable, Unstable),
            (Some("1"), Unstable, Unstable),
            (Some("-1"), Stable, Stable),
            (Some("0"), Stable, Unstable),
            (Some("other"), Stable, Unstable),
            (Some("other,app"), Unstable, Unstable),
        ] {
            assert_eq!(Channel::of("1.100.1", value, "app"), on_stable, "{value:?}");
            let nightly = Channel::of("1.102.0-nightly", value, "app");
            assert_eq!(nightly, on_nightly, "{value:?}");
        }
    }

    /// The memo of the toolchain identity answers only while the fingerprint of every file
    /// holds. The memo is forged with a wrong digest, so the real identity after a write
    /// shows that the write moved the key, even with the old mtime put back.
    #[test]
    fn a_toolchain_memo_never_hides_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let sysroot = dir.path().join("sysroot");
        let std_lib = sysroot.join("lib/rustlib/host/lib/libstd.rlib");
        fs::create_dir_all(std_lib.parent().unwrap()).unwrap();
        fs::create_dir_all(sysroot.join("bin")).unwrap();
        let driver = if cfg!(windows) { "bin" } else { "lib" };
        let driver = sysroot
            .join(driver)
            .join(format!("{DLL_PREFIX}rustc_driver-1"));
        fs::write(driver, b"driver").unwrap();
        fs::write(&std_lib, b"std one").unwrap();
        let toolchain = Toolchain {
            version_text: "rustc 1.0.0".to_owned(),
            sysroot,
            host: "host".to_owned(),
            channel: Channel::Stable,
        };
        fs::write(toolchain.tool("rustc"), b"rustc").unwrap();
        let cache = DigestCache::new(dir.path().join("statcache"));
        let memo = dir.path().join("memo");
        let real = toolchain.identity(None, &cache, &memo).unwrap();

        let files = toolchain.identity_files(None).unwrap();
        let (entry, _) = toolchain.memo_entry(&files, &memo).unwrap();
        fs::create_dir_all(&memo).unwrap();
        let wrong = Digest::of(b"forged");
        fs::write(&entry, wrong.to_hex()).unwrap();
        assert_eq!(toolchain.identity(None, &cache, &memo).unwrap(), wrong);

        let mtime = fs::metadata(&std_lib).unwrap().modified().unwrap();
        let before = Fingerprint::of(&std_lib).unwrap();
        // Two writes in one step of the file clock have equal times. chugun writes no memo for
        // files this new, but this test forged one.
        while Fingerprint::of(&std_lib).unwrap() == before {
            fs::write(&std_lib, b"std two").unwrap();
            let file = File::options().write(true).open(&std_lib).unwrap();
            file.set_modified(mtime).unwrap();
        }
        let after = toolchain.identity(None, &cache, &memo).unwrap();
        assert_ne!(after, wrong);
        assert_ne!(after, real);
    }
}
