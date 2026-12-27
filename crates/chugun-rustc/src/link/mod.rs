//! Inputs of the link step of an executable. Every input that chugun cannot bound makes the
//! call a pass-through. A bounded input becomes part of one identity digest in the key.

pub mod gnu;
mod ld64;
pub mod msvc;
mod xcode;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::args::{LinkDir, Opt, Unit};
use crate::lineage::is_archive;
use crate::policy::{RustcPolicy, Unsupported};
use crate::toolchain::Toolchain;
use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::roots::absolute;
use chugun_action::services::Services;
use chugun_action::snapshot::DigestCache;
use chugun_store::os;
use xcode::Answers;

const UNBOUNDED_ENV: &[&str] = &["COMPILER_PATH", "GCC_EXEC_PREFIX"];

/// The linkers whose inputs chugun can bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linkers {
    /// The linker of macOS.
    Ld64,
    /// The linkers of a GNU system: ld, gold, lld and mold.
    Gnu,
    /// `link.exe` of Visual Studio.
    Msvc,
}

impl Linkers {
    #[must_use]
    pub fn of(host: &str) -> Option<Self> {
        if host.ends_with("-apple-darwin") {
            Some(Self::Ld64)
        } else if host.ends_with("-linux-gnu") {
            Some(Self::Gnu)
        } else if cfg!(windows) && host.ends_with("-windows-msvc") {
            Some(Self::Msvc)
        } else {
            None
        }
    }
}

pub struct LinkInput {
    pub identity: Digest,
    pub linkers: Linkers,
    /// The directories of a library search, for a linker whose report does not name the paths
    /// that it did not find.
    pub search: Vec<PathBuf>,
    /// The program that links when chugun takes its place for rustc.
    pub program: Option<PathBuf>,
}

fn unbounded(what: impl Into<String>) -> RustcPolicy {
    RustcPolicy::UnboundedLinkInput(what.into())
}

/// The linker, the SDK and the libraries that the arguments name, as one digest.
///
/// # Errors
/// Returns the policy that makes the link a pass-through.
pub fn identify(
    unit: &Unit,
    toolchain: &Toolchain,
    cwd: &Path,
    has_target_root: bool,
    services: &Services,
) -> Result<LinkInput, RustcPolicy> {
    let linkers = check_target(unit, toolchain)?;
    if !has_target_root {
        return Err(unbounded(
            "the output directory has no build or deps ancestor",
        ));
    }
    check_unset(UNBOUNDED_ENV)?;
    unit.opts.iter().try_for_each(check_flavor)?;
    let mut h = KeyHasher::new("link-identity/v1");
    library_path(&mut h)?;
    let find = Finder {
        cwd,
        cache: &services.digests,
        answers: match linkers {
            Linkers::Ld64 => Answers::open(services),
            Linkers::Gnu | Linkers::Msvc => Answers::default(),
        },
    };
    let (program, search) = match linkers {
        Linkers::Ld64 => {
            ld64::identify(&mut h, unit, toolchain, &find)?;
            (None, Vec::new())
        }
        Linkers::Gnu => {
            h.str("linkers", "gnu/v1");
            strip_identity(&mut h, unit, toolchain, &find)?;
            (None, gnu::identify(&mut h, unit, toolchain, &find)?)
        }
        Linkers::Msvc => {
            h.str("linkers", "msvc/v1");
            let (program, search) = msvc::identify(&mut h, unit, toolchain, &find)?;
            (Some(program), search)
        }
    };
    wrapper_environment(&mut h);
    Ok(LinkInput {
        identity: h.finish(),
        linkers,
        search,
        program,
    })
}

/// The compiler driver of Nix is a script that takes flags from these variables.
fn wrapper_environment(h: &mut KeyHasher) {
    let mut found: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| name.as_encoded_bytes().starts_with(b"NIX_"))
        .collect();
    found.sort();
    for (name, value) in found {
        h.os("wrapper-variable", &name);
        h.os("wrapper-value", &value);
    }
}

/// rustc copies a static library into the rlib or links it. The key holds each `.a` file in the
/// `-L native` directories, so the library must be one of them.
///
/// # Errors
/// Returns the policy that makes the call a pass-through.
pub fn check_static_libraries(unit: &Unit, cwd: &Path) -> Result<(), RustcPolicy> {
    let named = unit.opts.iter().filter(|o| o.flag == "-l");
    for name in named.filter_map(|o| static_library(o.value_str())) {
        if static_file(&unit.link_dirs, cwd, &name).is_none() {
            return Err(RustcPolicy::Unsupported(Unsupported::StaticNativeLibrary));
        }
    }
    Ok(())
}

/// The file name of the library in `static[:modifiers]=name[:rename]`.
fn static_library(spec: &str) -> Option<String> {
    let (kind, name) = spec.split_once('=')?;
    let (kind, modifiers) = kind.split_once(':').unwrap_or((kind, ""));
    let name = name.split(':').next().unwrap_or(name);
    if !kind.starts_with("static") {
        return None;
    }
    let verbatim = modifiers.split(',').any(|m| m == "+verbatim");
    Some(if verbatim {
        name.to_owned()
    } else if cfg!(windows) {
        format!("{name}.lib")
    } else {
        format!("lib{name}.a")
    })
}

fn static_file(dirs: &[LinkDir], cwd: &Path, file: &str) -> Option<PathBuf> {
    dirs.iter()
        .filter(|d| d.is_native_dir())
        .map(|d| absolute(cwd, &d.path).join(file))
        .find(|p| p.is_file() && is_archive(p))
}

fn check_target(unit: &Unit, toolchain: &Toolchain) -> Result<Linkers, RustcPolicy> {
    let host = &toolchain.host;
    let linkers = Linkers::of(host).ok_or_else(|| unbounded(format!("host {host}")))?;
    match unit.target.as_deref() {
        Some(target) if target != host => Err(unbounded(format!("target {target}"))),
        _ => Ok(linkers),
    }
}

fn check_unset(names: &[&str]) -> Result<(), RustcPolicy> {
    match names.iter().find(|name| std::env::var_os(name).is_some()) {
        Some(name) => Err(unbounded(format!("environment variable {name}"))),
        None => Ok(()),
    }
}

/// The value is a key input, and every file that a search finds or misses is a read of the
/// record. The reads alone would not bound the link: another directory order could find a
/// library that the record never looked for. A relative entry names a directory below the
/// working directory, which the key does not hold, so it passes through.
fn library_path(h: &mut KeyHasher) -> Result<(), RustcPolicy> {
    let Some(value) = std::env::var_os("LIBRARY_PATH") else {
        return Ok(());
    };
    if std::env::split_paths(&value).any(|dir| !dir.is_absolute()) {
        return Err(unbounded("LIBRARY_PATH with a relative or empty entry"));
    }
    h.os("library-path", &value);
    Ok(())
}

fn check_flavor(opt: &Opt) -> Result<(), RustcPolicy> {
    if opt.flag != "-C" {
        return Ok(());
    }
    let value = opt.value_str();
    match value.split_once('=').unwrap_or((value, "")) {
        (name @ ("linker-flavor" | "link-self-contained"), _) => {
            Err(unbounded(format!("-C {name}")))
        }
        _ => Ok(()),
    }
}

/// Finds and reads the programs of a link.
struct Finder<'a> {
    cwd: &'a Path,
    cache: &'a DigestCache,
    answers: Answers,
}

/// The program that rustc starts to link, such as `cc`.
struct Driver {
    program: PathBuf,
    /// The answer to `--version`.
    version: String,
}

impl Driver {
    fn text(&self, find: &Finder<'_>, args: &[&str]) -> Option<String> {
        let text = find.ask(&self.program, args)?;
        Some(text.trim_end().to_owned())
    }

    /// clang names the configuration files that it read.
    fn configuration(&self) -> impl Iterator<Item = &Path> {
        let lines = self.version.lines();
        lines
            .filter_map(|line| line.strip_prefix("Configuration file: "))
            .map(Path::new)
    }
}

impl Finder<'_> {
    /// The standard output of a program that succeeds.
    fn ask(&self, program: &Path, args: &[&str]) -> Option<String> {
        self.answers.keep(program, args, || run_text(program, args))
    }

    fn digest(&self, h: &mut KeyHasher, tag: &str, file: &Path) -> Result<(), RustcPolicy> {
        let digest = self.cache.answer(file).have(file);
        h.digest(tag, &digest.map_err(|e| unbounded(e.to_string()))?);
        Ok(())
    }

    /// The linker of `-C linker`, or `cc`, with its version in the key.
    fn driver(&self, h: &mut KeyHasher, unit: &Unit) -> Result<Driver, RustcPolicy> {
        let named = |o: &Opt| {
            let value = (o.flag == "-C").then(|| o.value_str())?;
            value.strip_prefix("linker=").map(OsString::from)
        };
        let name = unit.opts.iter().rev().find_map(named);
        let program = self
            .program(name.as_deref().unwrap_or(OsStr::new("cc")))
            .ok_or_else(|| unbounded("the linker is not found"))?;
        self.digest(h, "linker", &program)?;
        let version = self
            .ask(&program, &["--version"])
            .ok_or_else(|| unbounded("the linker does not print its version"))?;
        h.str("linker-version", &version);
        Ok(Driver { program, version })
    }

    fn program(&self, name: &OsStr) -> Option<PathBuf> {
        let executable = |p: &Path| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && os::is_executable(p, &m))
        };
        if Path::new(name).components().count() > 1 {
            let path = absolute(self.cwd, Path::new(name));
            return executable(&path).then_some(path);
        }
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| absolute(self.cwd, &dir).join(name))
            .find(|p| executable(p))
    }
}

/// With `-C strip`, rustc runs a tool on the linked file: the `rust-objcopy` of the toolchain,
/// or `/usr/bin/strip` in older versions. The key holds each one that exists. A run whose tool
/// fails gives a warning and a file that is not stripped, and the publish gate refuses it.
fn strip_identity(
    h: &mut KeyHasher,
    unit: &Unit,
    toolchain: &Toolchain,
    find: &Finder<'_>,
) -> Result<(), RustcPolicy> {
    let strips = |o: &Opt| {
        o.flag == "-C"
            && o.value_str()
                .strip_prefix("strip=")
                .is_some_and(|v| v != "none")
    };
    if !unit.opts.iter().any(strips) {
        return Ok(());
    }
    let objcopy = toolchain
        .sysroot
        .join("lib/rustlib")
        .join(&toolchain.host)
        .join("bin/rust-objcopy");
    let real_strip = find
        .program(OsStr::new("xcrun"))
        .and_then(|xcrun| find.ask(&xcrun, &["-f", "strip"]))
        .map(|p| PathBuf::from(p.trim()));
    let tools = [Some(objcopy), Some("/usr/bin/strip".into()), real_strip];
    for tool in tools.into_iter().flatten().filter(|p| p.is_file()) {
        find.digest(h, "strip-tool", &tool)?;
    }
    Ok(())
}

/// The directories where rustc makes each linker look: the ones of the options, and the library
/// directory of the toolchain.
fn rust_search(unit: &Unit, toolchain: &Toolchain) -> Vec<PathBuf> {
    let native = unit.link_dirs.iter().filter(|dir| dir.is_native_dir());
    let mut dirs: Vec<PathBuf> = native.map(|dir| dir.path.clone()).collect();
    let own = toolchain.sysroot.join("lib/rustlib").join(&toolchain.host);
    dirs.push(own.join("lib"));
    dirs
}

/// Applies the rules of one linker to each option, and names each library that a search has to find.
fn check_options(
    unit: &Unit,
    check: impl Fn(&Opt) -> Result<(), RustcPolicy>,
) -> Result<(), RustcPolicy> {
    for opt in &unit.opts {
        check(opt)?;
        if opt.flag == "-l" && static_library(opt.value_str()).is_none() {
            library_name(opt.value_str())?;
        }
    }
    Ok(())
}

/// The library of a `-l` option and whether it is a framework.
fn library_name(spec: &str) -> Result<(bool, &str), RustcPolicy> {
    let (kind, rest) = spec.split_once('=').unwrap_or(("", spec));
    let kind = kind.split(':').next().unwrap_or("");
    let name = rest.split(':').next().unwrap_or("");
    match kind {
        "" | "dylib" if !name.is_empty() => Ok((false, name)),
        "framework" if !name.is_empty() => Ok((true, name)),
        _ => Err(unbounded(format!("-l {spec}"))),
    }
}

fn run_text(program: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())?
}
