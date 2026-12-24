//! Inputs of the link step of an executable. Every input that chugun cannot bound makes the
//! call a pass-through. A bounded input becomes part of one identity digest in the key.

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::args::{LinkDir, Opt, Unit};
use crate::policy::{RustcPolicy, Unsupported};
use crate::toolchain::Toolchain;
use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::roots::absolute;
use chugun_action::snapshot::DigestCache;

const UNBOUNDED_ENV: &[&str] = &["COMPILER_PATH", "GCC_EXEC_PREFIX"];

pub struct LinkInput {
    pub identity: Digest,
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
    cache: &DigestCache,
) -> Result<LinkInput, RustcPolicy> {
    check_target(unit, toolchain)?;
    if !has_target_root {
        return Err(unbounded(
            "the output directory has no build or deps ancestor",
        ));
    }
    check_environment()?;
    unit.opts.iter().try_for_each(check_option)?;
    let mut h = KeyHasher::new("link-identity/v1");
    library_path(&mut h)?;
    linker_identity(&mut h, unit, cwd, cache)?;
    strip_identity(&mut h, unit, toolchain, cache)?;
    let sdk = sdk_root()?;
    sdk_identity(&mut h, &sdk, cache)?;
    named_libraries(&mut h, unit, cwd, &sdk, cache)?;
    Ok(LinkInput {
        identity: h.finish(),
    })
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
    } else {
        format!("lib{name}.a")
    })
}

fn static_file(dirs: &[LinkDir], cwd: &Path, file: &str) -> Option<PathBuf> {
    dirs.iter()
        .filter(|d| d.is_native_dir())
        .map(|d| absolute(cwd, &d.path).join(file))
        .find(|p| p.is_file() && p.extension().is_some_and(|e| e == "a"))
}

fn check_target(unit: &Unit, toolchain: &Toolchain) -> Result<(), RustcPolicy> {
    if !toolchain.host.ends_with("-apple-darwin") {
        return Err(unbounded(format!("host {}", toolchain.host)));
    }
    match unit.target.as_deref() {
        Some(target) if target != toolchain.host => Err(unbounded(format!("target {target}"))),
        _ => Ok(()),
    }
}

fn check_environment() -> Result<(), RustcPolicy> {
    match UNBOUNDED_ENV
        .iter()
        .find(|name| std::env::var_os(name).is_some())
    {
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

fn check_option(opt: &Opt) -> Result<(), RustcPolicy> {
    if opt.flag != "-C" {
        return Ok(());
    }
    let value = opt.value_str();
    let (name, setting) = value.split_once('=').unwrap_or((value, ""));
    match name {
        "split-debuginfo" if setting == "packed" => Err(unbounded("-C split-debuginfo=packed")),
        "linker-flavor" | "link-self-contained" => Err(unbounded(format!("-C {name}"))),
        "link-arg" => check_link_arg(setting),
        "link-args" => setting.split_whitespace().try_for_each(check_link_arg),
        _ => Ok(()),
    }
}

/// Only self-contained forms pass: each one is a string for the linker and reads no file.
fn check_link_arg(arg: &str) -> Result<(), RustcPolicy> {
    let number = |s: &str| {
        let digits = s.strip_prefix("0x").unwrap_or(s);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit())
    };
    let allowed = match arg {
        "-Wl,-dead_strip" | "-Wl,-export_dynamic" | "-Wl,-undefined,dynamic_lookup" => true,
        _ => {
            arg.strip_prefix("-Wl,-headerpad,").is_some_and(number)
                || arg.strip_prefix("-Wl,-stack_size,").is_some_and(number)
                || arg
                    .strip_prefix("-Wl,-rpath,")
                    .is_some_and(|p| !p.is_empty() && !p.contains(',') && !p.starts_with('-'))
        }
    };
    if allowed {
        Ok(())
    } else {
        Err(unbounded(format!("link argument {arg}")))
    }
}

fn linker_identity(
    h: &mut KeyHasher,
    unit: &Unit,
    cwd: &Path,
    cache: &DigestCache,
) -> Result<(), RustcPolicy> {
    let name = unit
        .opts
        .iter()
        .rev()
        .find_map(|o| {
            (o.flag == "-C")
                .then(|| o.value_str().strip_prefix("linker="))
                .flatten()
        })
        .map_or_else(|| OsString::from("cc"), OsString::from);
    let linker = find_program(&name, cwd).ok_or_else(|| unbounded("the linker is not found"))?;
    h.digest("linker", &file_digest(&linker, cache)?);
    let version = run_text(&linker, &["--version"])
        .ok_or_else(|| unbounded("the linker does not print its version"))?;
    h.str("linker-version", &version);
    let ld = run_text(&linker, &["-print-prog-name=ld"])
        .and_then(|p| find_program(OsStr::new(p.trim()), cwd))
        .ok_or_else(|| unbounded("the linker does not name its ld"))?;
    h.digest("ld", &file_digest(&ld, cache)?);
    if !reports_inputs(&ld) {
        return Err(unbounded("the linker cannot report its input files"));
    }
    if let Some(driver) = run_text(&linker, &["-print-prog-name=clang"])
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| p.is_absolute() && p.is_file())
    {
        h.digest("clang", &file_digest(&driver, cache)?);
    }
    Ok(())
}

/// With `-C strip`, rustc runs a tool on the linked file: the `rust-objcopy` of the toolchain,
/// or `/usr/bin/strip` in older versions. The key holds each one that exists. A run whose tool
/// fails gives a warning and a file that is not stripped, and the publish gate refuses it.
fn strip_identity(
    h: &mut KeyHasher,
    unit: &Unit,
    toolchain: &Toolchain,
    cache: &DigestCache,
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
    let real_strip =
        run_text(Path::new("xcrun"), &["-f", "strip"]).map(|p| PathBuf::from(p.trim()));
    let tools = [Some(objcopy), Some("/usr/bin/strip".into()), real_strip];
    for tool in tools.into_iter().flatten().filter(|p| p.is_file()) {
        h.digest("strip-tool", &file_digest(&tool, cache)?);
    }
    Ok(())
}

fn sdk_root() -> Result<PathBuf, RustcPolicy> {
    let from_env = std::env::var_os("SDKROOT")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir());
    if let Some(sdk) = from_env {
        return Ok(sdk);
    }
    run_text(Path::new("xcrun"), &["--show-sdk-path", "--sdk", "macosx"])
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| p.is_dir())
        .ok_or_else(|| unbounded("the SDK is not found"))
}

fn sdk_identity(h: &mut KeyHasher, sdk: &Path, cache: &DigestCache) -> Result<(), RustcPolicy> {
    let real = sdk
        .canonicalize()
        .map_err(|_| unbounded("the SDK path cannot be resolved"))?;
    h.os("sdk", real.as_os_str());
    for file in ["SDKSettings.json", "usr/lib/libSystem.tbd"] {
        h.digest(file, &file_digest(&sdk.join(file), cache)?);
    }
    Ok(())
}

/// `check_static_libraries` covers a static library. Another `-l` library comes from a `-L native` directory, whose files the key covers, or from
/// the SDK, whose file joins the identity. Any other name could resolve to an unknown file.
fn named_libraries(
    h: &mut KeyHasher,
    unit: &Unit,
    cwd: &Path,
    sdk: &Path,
    cache: &DigestCache,
) -> Result<(), RustcPolicy> {
    let dynamic = |o: &&Opt| o.flag == "-l" && static_library(o.value_str()).is_none();
    for opt in unit.opts.iter().filter(dynamic) {
        let (framework, name) = library_name(opt.value_str())?;
        let found = if framework {
            framework_file(sdk, name)
        } else {
            native_file(&unit.link_dirs, cwd, name).or_else(|| sdk_library(sdk, name))
        };
        let file = found.ok_or_else(|| unbounded(format!("library {name} is not found")))?;
        if file.starts_with(sdk) {
            h.digest(name, &file_digest(&file, cache)?);
        }
    }
    Ok(())
}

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

fn native_file(dirs: &[LinkDir], cwd: &Path, name: &str) -> Option<PathBuf> {
    dirs.iter()
        .filter(|d| d.is_native_dir())
        .flat_map(|d| {
            ["dylib", "tbd", "a"].map(|ext| absolute(cwd, &d.path).join(format!("lib{name}.{ext}")))
        })
        .find(|p| p.is_file())
}

fn sdk_library(sdk: &Path, name: &str) -> Option<PathBuf> {
    ["tbd", "dylib"]
        .map(|ext| sdk.join("usr/lib").join(format!("lib{name}.{ext}")))
        .into_iter()
        .find(|p| p.is_file())
}

fn framework_file(sdk: &Path, name: &str) -> Option<PathBuf> {
    let base = sdk
        .join("System/Library/Frameworks")
        .join(format!("{name}.framework"));
    [
        base.join(format!("{name}.tbd")),
        base.join("Versions/A").join(format!("{name}.tbd")),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn file_digest(path: &Path, cache: &DigestCache) -> Result<Digest, RustcPolicy> {
    cache
        .answer(path)
        .have(path)
        .map_err(|e| unbounded(e.to_string()))
}

/// ld64 prints its banner on standard error. Only it writes `-dependency_info`.
fn reports_inputs(ld: &Path) -> bool {
    Command::new(ld)
        .arg("-v")
        .output()
        .is_ok_and(|o| o.stderr.starts_with(b"@(#)PROGRAM:ld"))
}

fn run_text(program: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())?
}

fn find_program(name: &OsStr, cwd: &Path) -> Option<PathBuf> {
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if Path::new(name).components().count() > 1 {
        let path = absolute(cwd, Path::new(name));
        return executable(&path).then_some(path);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| absolute(cwd, &dir).join(name))
        .find(|p| executable(p))
}
