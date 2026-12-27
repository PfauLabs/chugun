//! The linker of macOS, which writes the files that it opened and the paths that it did not find
//! to `-dependency_info`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Finder, library_name, static_library, strip_identity, unbounded};
use crate::args::{LinkDir, Opt, Unit};
use crate::policy::RustcPolicy;
use crate::toolchain::Toolchain;
use chugun_action::digest::KeyHasher;
use chugun_action::roots::absolute;
use chugun_store::os;

/// Adds the linker, the SDK and the libraries that the arguments name to the key.
pub(super) fn identify(
    h: &mut KeyHasher,
    unit: &Unit,
    toolchain: &Toolchain,
    find: &Finder<'_>,
) -> Result<(), RustcPolicy> {
    unit.opts.iter().try_for_each(check_option)?;
    let driver = find.driver(h, unit)?;
    let ld = driver
        .text(find, &["-print-prog-name=ld"])
        .and_then(|p| find.program(p.as_ref()))
        .ok_or_else(|| unbounded("the linker does not name its ld"))?;
    find.digest(h, "ld", &ld)?;
    if !reports_inputs(&ld, find) {
        return Err(unbounded("the linker cannot report its input files"));
    }
    if let Some(clang) = driver
        .text(find, &["-print-prog-name=clang"])
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
    {
        find.digest(h, "clang", &clang)?;
    }
    strip_identity(h, unit, toolchain, find)?;
    let sdk = sdk_root(find)?;
    sdk_identity(h, &sdk, find)?;
    named_libraries(h, unit, &sdk, find)
}

fn check_option(opt: &Opt) -> Result<(), RustcPolicy> {
    if opt.flag != "-C" {
        return Ok(());
    }
    let value = opt.value_str();
    match value.split_once('=').unwrap_or((value, "")) {
        ("split-debuginfo", "packed") => Err(unbounded("-C split-debuginfo=packed")),
        ("link-arg", arg) => check_link_arg(arg),
        ("link-args", args) => args.split_whitespace().try_for_each(check_link_arg),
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

fn sdk_root(find: &Finder<'_>) -> Result<PathBuf, RustcPolicy> {
    let from_env = std::env::var_os("SDKROOT")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir());
    if let Some(sdk) = from_env {
        return Ok(sdk);
    }
    find.program(OsStr::new("xcrun"))
        .and_then(|xcrun| find.ask(&xcrun, &["--show-sdk-path", "--sdk", "macosx"]))
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| p.is_dir())
        .ok_or_else(|| unbounded("the SDK is not found"))
}

fn sdk_identity(h: &mut KeyHasher, sdk: &Path, find: &Finder<'_>) -> Result<(), RustcPolicy> {
    let real = os::canonical(sdk).map_err(|_| unbounded("the SDK path cannot be resolved"))?;
    h.os("sdk", real.as_os_str());
    for file in ["SDKSettings.json", "usr/lib/libSystem.tbd"] {
        find.digest(h, file, &sdk.join(file))?;
    }
    Ok(())
}

/// `check_static_libraries` covers a static library. Another `-l` library comes from a
/// `-L native` directory, whose files the key covers, or from the SDK, whose file joins the
/// identity. Any other name could resolve to an unknown file.
fn named_libraries(
    h: &mut KeyHasher,
    unit: &Unit,
    sdk: &Path,
    find: &Finder<'_>,
) -> Result<(), RustcPolicy> {
    let dynamic = |o: &&Opt| o.flag == "-l" && static_library(o.value_str()).is_none();
    for opt in unit.opts.iter().filter(dynamic) {
        let (framework, name) = library_name(opt.value_str())?;
        let found = if framework {
            framework_file(sdk, name)
        } else {
            native_file(&unit.link_dirs, find.cwd, name).or_else(|| sdk_library(sdk, name))
        };
        let file = found.ok_or_else(|| unbounded(format!("library {name} is not found")))?;
        if file.starts_with(sdk) {
            find.digest(h, name, &file)?;
        }
    }
    Ok(())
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

/// ld64 prints its banner on standard error. Only it writes `-dependency_info`.
fn reports_inputs(ld: &Path, find: &Finder<'_>) -> bool {
    let banner = || {
        let out = Command::new(ld).arg("-v").output().ok()?;
        String::from_utf8(out.stderr).ok()
    };
    let banner = find.answers.keep(ld, &["-v"], banner);
    banner.is_some_and(|text| text.starts_with("@(#)PROGRAM:ld"))
}
