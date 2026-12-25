//! The linkers of a GNU system: ld, gold, lld and mold, behind gcc or clang. Each of them writes
//! the files that it opened to `--dependency-file`. None of them names the paths that it looked
//! for and did not find, so chugun derives these from the directories that a search can visit.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::{Finder, unbounded};
use crate::args::{Opt, Unit};
use crate::policy::RustcPolicy;
use crate::toolchain::Toolchain;
use chugun_action::digest::KeyHasher;
use chugun_watch::elf;

/// Variables that change what the compiler driver or the linker does.
const UNBOUNDED_ENV: &[&str] = &["LD_RUN_PATH", "LDEMULATION", "CCC_OVERRIDE_OPTIONS"];

/// Arguments of the linker that are complete in themselves and read no file.
const LINKER_FLAGS: &[&str] = &[
    "--allow-multiple-definition",
    "--as-needed",
    "--build-id",
    "--eh-frame-hdr",
    "--export-dynamic",
    "--gc-sections",
    "--gdb-index",
    "--no-as-needed",
    "--no-gc-sections",
    "--no-gdb-index",
    "--no-rosegment",
    "--no-undefined",
    "--strip-all",
    "--strip-debug",
    "-E",
    "-O0",
    "-O1",
    "-O2",
    "-S",
    "-s",
];
const LINKER_SETTINGS: &[&str] = &[
    "--build-id=",
    "--compress-debug-sections=",
    "--hash-style=",
    "--icf=",
    "--thread-count=",
    "--threads=",
];
const DRIVER_FLAGS: &[&str] = &["-no-pie", "-pie", "-pthread", "-rdynamic", "-static-pie"];

/// Adds the compiler driver, each linker that it can start and their own libraries to the key.
/// Returns the directories where the driver and the linker look for a library.
pub(super) fn identify(
    h: &mut KeyHasher,
    unit: &Unit,
    toolchain: &Toolchain,
    find: &Finder<'_>,
) -> Result<Vec<PathBuf>, RustcPolicy> {
    super::check_unset(UNBOUNDED_ENV)?;
    for opt in &unit.opts {
        check_option(opt)?;
        if opt.flag == "-l" && super::static_library(opt.value_str()).is_none() {
            super::library_name(opt.value_str())?;
        }
    }
    let driver = find.driver(h, unit)?;
    let version = driver.text(&["--version"]).unwrap_or_default();
    // clang names the configuration files that it read.
    for file in version
        .lines()
        .filter_map(|l| l.strip_prefix("Configuration file: "))
    {
        find.digest(h, "configuration", Path::new(file))?;
    }
    for part in ["collect2", "liblto_plugin.so", "specs"] {
        let question = if part == "collect2" {
            "-print-prog-name="
        } else {
            "-print-file-name="
        };
        let answer = driver.text(&[&format!("{question}{part}")]);
        // The driver repeats a name that it does not find.
        if let Some(file) = answer.map(PathBuf::from).filter(|p| p.is_absolute()) {
            find.digest(h, part, &file)?;
        }
    }
    let mut dirs = search_dirs(&driver.text(&["-print-search-dirs"]).unwrap_or_default());
    for linker in linkers(unit, toolchain, &driver, find)? {
        find.digest(h, "ld", &linker)?;
        own_libraries(h, &linker, find)?;
        let ask = |arg: &str| super::run_text(&linker, &[arg]);
        if !ask("--help").is_some_and(|text| text.contains("--dependency-file")) {
            return Err(unbounded("the linker cannot report its input files"));
        }
        h.str("ld-version", &ask("--version").unwrap_or_default());
        dirs.extend(script_dirs(&ask("--verbose").unwrap_or_default()));
    }
    for dir in &dirs {
        h.os("search-directory", dir.as_os_str());
    }
    let given = std::env::var_os("LIBRARY_PATH").unwrap_or_default();
    dirs.extend(std::env::split_paths(&given));
    dirs.extend(
        unit.link_dirs
            .iter()
            .filter(|d| d.is_native_dir())
            .map(|d| d.path.clone()),
    );
    dirs.push(
        toolchain
            .sysroot
            .join("lib/rustlib")
            .join(&toolchain.host)
            .join("lib"),
    );
    Ok(dirs)
}

/// The linkers that this call can start. Without `-fuse-ld`, the driver takes its `ld`, or rustc
/// asks for the lld of the toolchain. Which one depends on the toolchain, so the key holds both.
fn linkers(
    unit: &Unit,
    toolchain: &Toolchain,
    driver: &super::Driver,
    find: &Finder<'_>,
) -> Result<BTreeSet<PathBuf>, RustcPolicy> {
    let named = link_args(&unit.opts)
        .filter_map(|arg| arg.strip_prefix("-fuse-ld="))
        .next_back();
    let program = match named {
        Some(path) if path.starts_with('/') => path.to_owned(),
        Some(name) => format!("ld.{name}"),
        None => "ld".to_owned(),
    };
    let path = driver.text(&[&format!("-print-prog-name={program}")]);
    let linker = path
        .and_then(|p| find.program(OsStr::new(&p)))
        .ok_or_else(|| unbounded(format!("the linker {program} is not found")))?;
    let mut found = BTreeSet::from([linker]);
    let own = toolchain
        .sysroot
        .join("lib/rustlib")
        .join(&toolchain.host)
        .join("bin");
    if named.is_none_or(|name| name == "lld") {
        // `gcc-ld/ld.lld` only starts `rust-lld`, which prints a help text of its own name.
        found.extend(
            [own.join("gcc-ld/ld.lld")]
                .into_iter()
                .filter(|p| p.is_file()),
        );
    }
    Ok(found)
}

/// A distribution builds GNU ld as a small program over shared libraries, such as `libbfd`.
fn own_libraries(h: &mut KeyHasher, linker: &Path, find: &Finder<'_>) -> Result<(), RustcPolicy> {
    let needed = elf::needed(linker).unwrap_or_default();
    let multiarch = format!("{}-linux-gnu", std::env::consts::ARCH);
    for name in needed.iter().filter(|name| !elf::is_base_library(name)) {
        let dirs = ["/usr/lib", "/lib", "/usr/lib64", "/lib64"].map(PathBuf::from);
        let file = dirs
            .iter()
            .flat_map(|dir| [dir.join(&multiarch).join(name), dir.join(name)])
            .find(|p| p.is_file());
        match file {
            Some(file) => find.digest(h, "ld-library", &file)?,
            None => h.str("ld-library-elsewhere", name),
        }
    }
    // The real program of `gcc-ld/ld.lld`.
    let real = linker.parent().and_then(Path::parent);
    if let Some(real) = real.map(|dir| dir.join("rust-lld")).filter(|p| p.is_file()) {
        find.digest(h, "rust-lld", &real)?;
    }
    Ok(())
}

/// The `libraries` line of `-print-search-dirs`.
fn search_dirs(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| line.strip_prefix("libraries: ="))
        .flat_map(std::env::split_paths)
        .collect()
}

/// The `SEARCH_DIR("=/usr/lib");` parts of the built-in script of GNU ld. The `=` stands for the
/// system root, which no accepted argument moves.
fn script_dirs(script: &str) -> Vec<PathBuf> {
    script
        .split("SEARCH_DIR(\"")
        .skip(1)
        .filter_map(|rest| rest.split_once('"'))
        .map(|(dir, _)| PathBuf::from(dir.trim_start_matches('=')))
        .collect()
}

fn link_args(opts: &[Opt]) -> impl DoubleEndedIterator<Item = &str> {
    opts.iter()
        .filter(|o| o.flag == "-C")
        .filter_map(|o| o.value_str().split_once('='))
        .filter(|(name, _)| matches!(*name, "link-arg" | "link-args"))
        .flat_map(|(_, value)| value.split_whitespace())
}

fn check_option(opt: &Opt) -> Result<(), RustcPolicy> {
    if opt.flag != "-C" {
        return Ok(());
    }
    let value = opt.value_str();
    match value.split_once('=').unwrap_or((value, "")) {
        // The compile then leaves its debug information in files of its own.
        ("split-debuginfo", setting) if setting != "off" => {
            Err(unbounded(format!("-C split-debuginfo={setting}")))
        }
        ("linker-plugin-lto", setting) if setting.contains('/') => {
            Err(unbounded("a linker plugin"))
        }
        ("link-arg", arg) => check_link_arg(arg),
        ("link-args", args) => args.split_whitespace().try_for_each(check_link_arg),
        _ => Ok(()),
    }
}

/// Only arguments that read no file and add no search directory pass.
fn check_link_arg(arg: &str) -> Result<(), RustcPolicy> {
    let plain = |s: &str| !s.is_empty() && !s.starts_with('-') && !s.starts_with('@');
    let allowed = if let Some(name) = arg.strip_prefix("-fuse-ld=") {
        plain(name)
    } else if let Some(parts) = arg.strip_prefix("-Wl,") {
        let mut parts = parts.split(',');
        let mut fine = true;
        while let Some(part) = parts.next() {
            fine &= match part {
                "-z" | "-rpath" => parts.next().is_some_and(plain),
                _ => {
                    LINKER_FLAGS.contains(&part)
                        || LINKER_SETTINGS.iter().any(|s| part.starts_with(s))
                        || part.strip_prefix("-rpath=").is_some_and(plain)
                }
            };
        }
        fine
    } else {
        DRIVER_FLAGS.contains(&arg)
            || arg
                .strip_prefix("-l")
                .is_some_and(|name| plain(name) && !name.starts_with(':'))
    };
    if allowed {
        Ok(())
    } else {
        Err(unbounded(format!("link argument {arg}")))
    }
}

/// The paths that decide a search beside the files that it found: every other place of each
/// file, for a library also under the other extension. A directory that does not exist stands
/// for all paths in it.
#[must_use]
pub fn probes(inputs: &BTreeSet<PathBuf>, search: &[PathBuf]) -> BTreeSet<PathBuf> {
    let real = |p: &Path| p.canonicalize().ok();
    let (mut dirs, mut probed) = (BTreeSet::new(), BTreeSet::new());
    for dir in search {
        match real(dir) {
            Some(dir) => dirs.insert(dir),
            None => probed.insert(dir.clone()),
        };
    }
    let mut names = BTreeSet::new();
    for input in inputs {
        let Some(name) = input.file_name() else {
            continue;
        };
        if !input
            .parent()
            .and_then(real)
            .is_some_and(|dir| dirs.contains(&dir))
        {
            continue;
        }
        names.insert(name.to_owned());
        names.extend(other_kind(name));
    }
    let known: BTreeSet<PathBuf> = inputs
        .iter()
        .filter_map(|p| Some(real(p.parent()?)?.join(p.file_name()?)))
        .collect();
    probed.extend(
        dirs.iter()
            .flat_map(|dir| names.iter().map(|name| dir.join(name)))
            .filter(|p| !known.contains(p)),
    );
    probed
}

/// `libm.so` for `libm.a`, and the reverse.
fn other_kind(name: &OsStr) -> Option<OsString> {
    let name = name.to_str()?;
    let stem = name.strip_prefix("lib").map(|_| name)?;
    let other = match stem.rsplit_once('.')? {
        (stem, "so") => format!("{stem}.a"),
        (stem, "a") => format!("{stem}.so"),
        _ => return None,
    };
    Some(other.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_arguments_that_read_no_file_pass() {
        for arg in [
            "-fuse-ld=mold",
            "-fuse-ld=/usr/bin/ld.lld",
            "-Wl,-z,relro,-z,now",
            "-Wl,--as-needed,--build-id=sha1",
            "-Wl,-rpath,$ORIGIN/../lib",
            "-Wl,-rpath=/opt/lib",
            "-Wl,-O1",
            "-lstdc++",
            "-pthread",
        ] {
            assert!(check_link_arg(arg).is_ok(), "{arg}");
        }
        for arg in [
            "-Wl,--version-script=x.map",
            "-Wl,-T,script.ld",
            "-Wl,-z",
            "-Wl,-rpath,-T",
            "-T",
            "@args",
            "-L/opt/lib",
            "-B/opt",
            "-l:libx.a",
            "-fuse-ld=",
            "-Wl,--as-needed,-T,x",
            "-specs=x",
            "main.o",
        ] {
            assert!(check_link_arg(arg).is_err(), "{arg}");
        }
    }

    #[test]
    fn the_search_directories_of_a_driver_and_of_a_script_are_read() {
        let text = "install: /x/\nprograms: =/p\nlibraries: =/a/:/a/../b\n";
        assert_eq!(search_dirs(text), ["/a/", "/a/../b"].map(PathBuf::from));
        let script = "SEARCH_DIR(\"=/usr/local/lib\"); SEARCH_DIR(\"/lib\");\nSECTIONS";
        assert_eq!(
            script_dirs(script),
            ["/usr/local/lib", "/lib"].map(PathBuf::from)
        );
    }

    #[test]
    fn a_probe_names_each_other_place_of_a_library_that_was_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for sub in ["a", "b", "elsewhere"] {
            std::fs::create_dir(root.join(sub)).unwrap();
        }
        let found = root.join("a/../b/libm.a");
        let inputs = BTreeSet::from([found, root.join("b/crt1.o"), root.join("elsewhere/libz.so")]);
        let search = [root.join("a"), root.join("a/../b"), root.join("gone")];
        let expected = ["a/crt1.o", "a/libm.a", "a/libm.so", "b/libm.so", "gone"];
        assert_eq!(
            probes(&inputs, &search),
            expected.iter().map(|p| root.join(p)).collect()
        );
    }
}
