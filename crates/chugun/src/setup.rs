//! `chugun init` makes Cargo use chugun, and `chugun doctor` tells whether that works.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use chugun_action::error::{Context, Error, Result};
use chugun_action::files::read_if_present;
use chugun_action::services::store_root;
use chugun_store::os;
use chugun_store::os::Stat;
use chugun_store::volume::{Volume, is_on_ext4};

use crate::cargo_config::{self, BUILD_DIR, WRAPPER};

const INIT_HELP: &str = "\
Usage: chugun init [--remove]

Sets this chugun as `build.rustc-wrapper` in the Cargo configuration of the user, so that each
Cargo build uses it. --remove takes the setting out again.
";

const DOCTOR_HELP: &str = "\
Usage: chugun doctor

Tells which wrapper a build in this directory uses, and builds a small package twice with a
store of its own to see that the second build comes from the store.
";

pub fn init(args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        [] => add(),
        ["--remove"] => remove(),
        _ => return usage(INIT_HELP),
    };
    report("init", done)
}

pub fn doctor(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        return usage(DOCTOR_HELP);
    }
    report("doctor", examine())
}

pub fn usage(help: &str) -> ExitCode {
    eprint!("{help}");
    ExitCode::from(2)
}

pub fn report(command: &str, done: Result<String>) -> ExitCode {
    match done {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun {command}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn this_chugun() -> Result<PathBuf> {
    std::env::current_exe().context("the path of chugun")
}

/// On Linux `current_exe` resolves symlinks into versioned directories such as `/nix/store` or
/// Linuxbrew's Cellar, which vanish after an upgrade and GC. Prefer a stable link on `PATH` or in
/// `argv[0]` that points to the same binary, and fall back to `"chugun"` for a bare `/nix/store`
/// path (such as inside a Nix devShell).
fn wrapper_path(exe: &Path) -> Result<String> {
    let exe_canon = os::canonical(exe).context(exe.display())?;
    let invoked = std::env::args_os().next().map(PathBuf::from);
    let path_env = std::env::var_os("PATH");
    resolve_wrapper_path(exe, &exe_canon, invoked.as_deref(), path_env.as_deref())
}

fn resolve_wrapper_path(
    exe: &Path,
    exe_canon: &Path,
    invoked: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Result<String> {
    let same_exe = |candidate: &Path| {
        !is_nix_store(candidate) && os::canonical(candidate).is_ok_and(|target| target == exe_canon)
    };
    if let (Some(name), Some(paths)) = (exe.file_name(), path_env) {
        for dir in std::env::split_paths(paths) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if same_exe(&candidate) {
                return utf8_path(&candidate);
            }
        }
    }
    if let Some(arg0) = invoked
        && arg0.is_absolute()
        && same_exe(arg0)
    {
        return utf8_path(arg0);
    }
    if is_nix_store(exe) || is_nix_store(exe_canon) {
        return Ok("chugun".to_owned());
    }
    utf8_path(exe)
}

fn is_nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
}

fn utf8_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("the path of chugun is not UTF-8"))
}

fn add() -> Result<String> {
    let chugun = this_chugun()?;
    // Cargo keeps this file in each profile of a target directory. After a `cargo clean`, a wrapper from
    // there would be gone, and every build of the user would fail.
    if let Some(target) = chugun
        .ancestors()
        .find(|dir| dir.join(".cargo-lock").exists())
    {
        return Err(Error::new(format!(
            "{} is in the build directory {}. Install chugun first: cargo install --path crates/chugun",
            chugun.display(),
            target.display()
        )));
    }
    let path = wrapper_path(&chugun)?;
    let file = cargo_config::of_user()?;
    match cargo_config::setting(&file, WRAPPER)? {
        Some(now) if now == path => {
            return with_advice(format!("{} already uses {path}", file.display()));
        }
        Some(other) if !is_chugun(&other) => {
            return Err(Error::new(format!(
                "{} already sets the wrapper {other}. Remove that line first",
                file.display()
            )));
        }
        _ => cargo_config::set(&file, WRAPPER, Some(&path))?,
    }
    with_advice(format!(
        "{} now uses {path}\nRun `chugun doctor` to test it, or `chugun init --remove` to undo it.",
        file.display()
    ))
}

fn with_advice(text: String) -> Result<String> {
    Ok(match advice(&store_root()?) {
        Some(advice) => format!("{text}\n{advice}"),
        None => text,
    })
}

/// What a user on ext4 can do to save space.
fn advice(store: &Path) -> Option<String> {
    if !is_on_ext4(store) {
        return None;
    }
    Some(match Volume::of_store(store) {
        Some(volume) => format!(
            "disk: the volume of chugun is not mounted. Run `sudo mount {}`",
            volume.mount_point().display()
        ),
        None => "disk: ext4 cannot share or compress files, so each worktree takes its full space. \
                 `chugun volume` puts the store and the build directories of Cargo on btrfs in a file"
            .to_owned(),
    })
}

fn remove() -> Result<String> {
    let file = cargo_config::of_user()?;
    match cargo_config::setting(&file, WRAPPER)? {
        Some(now) if is_chugun(&now) => {
            cargo_config::set(&file, WRAPPER, None)?;
            Ok(format!("{} no longer uses {now}", file.display()))
        }
        _ => Ok(format!("{} does not use chugun", file.display())),
    }
}

fn is_chugun(wrapper: &str) -> bool {
    Path::new(wrapper)
        .file_stem()
        .is_some_and(|name| name == "chugun")
}

fn examine() -> Result<String> {
    let cwd = std::env::current_dir().context("the current directory")?;
    let mut lines = vec![active(&cwd)?];
    let store = store_root()?;
    let device = |path: &Path| {
        let there = path.ancestors().find_map(|dir| Stat::of(dir).ok());
        there.map(|stat| stat.dev)
    };
    let builds = build_dir(&cwd)?;
    lines.push(if device(&store) == device(&builds) {
        format!("store: {}", store.display())
    } else {
        format!(
            "store: {} is on another volume than {}, so files cannot share space",
            store.display(),
            builds.display()
        )
    });
    lines.extend(advice(&store));
    lines.push(probe(&this_chugun()?)?);
    Ok(lines.join("\n"))
}

/// The wrapper that Cargo takes for a build in `cwd`. A variable is stronger than a file.
fn active(cwd: &Path) -> Result<String> {
    let mut found = None;
    for name in ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"] {
        let set = std::env::var_os(name).map(|path| path.to_string_lossy().into_owned());
        found = found.or(set.map(|path| (path, name.to_owned())));
    }
    for file in cargo_config::for_build_in(cwd)? {
        if found.is_some() {
            break;
        }
        found =
            cargo_config::setting(&file, WRAPPER)?.map(|path| (path, file.display().to_string()));
    }
    Ok(match found {
        Some((path, place)) if path.is_empty() => format!("wrapper: none, {place} is empty"),
        Some((path, place)) if is_chugun(&path) => format!("wrapper: {path}, from {place}"),
        Some((path, place)) => format!("wrapper: {path} is not chugun, from {place}"),
        None => "wrapper: none. `chugun init` makes Cargo use chugun".to_owned(),
    })
}

/// Where Cargo puts what a build in `cwd` makes, as far as the setting names a directory.
fn build_dir(cwd: &Path) -> Result<PathBuf> {
    for file in cargo_config::for_build_in(cwd)? {
        if let Some(dir) = cargo_config::setting(&file, BUILD_DIR)? {
            let fixed = dir.split('{').next().unwrap_or_default();
            return Ok(cwd.join(fixed));
        }
    }
    Ok(cwd.to_path_buf())
}

/// A directory that goes away with the value.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        // Best effort: the system empties its temporary directory.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Builds one package in two directories. The second build has to come from the store.
fn probe(chugun: &Path) -> Result<String> {
    let dir = std::env::temp_dir().join(format!("chugun-doctor-{}", std::process::id()));
    fs::create_dir(&dir).context(dir.display())?;
    let scratch = Scratch(os::canonical(&dir).context(dir.display())?);
    let store = scratch.0.join("store");
    let log = store.join("chugun.log");
    let mut seen = String::new();
    for name in ["first", "second"] {
        let package = scratch.0.join(name);
        write_package(&package).context(package.display())?;
        let out = Command::new("cargo")
            .args(["build", "--offline"])
            .current_dir(&package)
            .env("RUSTC_WRAPPER", chugun)
            .env("CHUGUN_STORE", &store)
            .env("CHUGUN_SPECULATE", "off")
            .env("CHUGUN_LOG_FILE", &log)
            .env_remove("CHUGUN_LOG")
            .env("CARGO_TARGET_DIR", package.join("target"))
            .env("CARGO_BUILD_BUILD_DIR", package.join("target"))
            .output()
            .context("run cargo")?;
        if !out.status.success() {
            let errors = String::from_utf8_lossy(&out.stderr);
            return Err(Error::new(format!("the test build failed:\n{errors}")));
        }
        let text = read_if_present(&log).context(log.display())?;
        let text = text.unwrap_or_default();
        seen = text.strip_prefix(&seen).unwrap_or(&text).to_owned();
    }
    let hits = seen.lines().filter(|line| is_hit(line)).count();
    if hits == UNITS {
        return Ok("test build: the second directory got every unit that chugun stores".to_owned());
    }
    Err(Error::new(format!(
        "the second test build got {hits} of {UNITS} units from the store. Its log:\n{seen}"
    )))
}

/// The library and the program.
const UNITS: usize = 2;

fn is_hit(line: &str) -> bool {
    line.split_whitespace().any(|word| word == "hit")
}

fn write_package(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join("src"))?;
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"chugun-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )?;
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn answer() -> u32 {\n    42\n}\n",
    )?;
    fs::write(
        dir.join("src/main.rs"),
        "fn main() {\n    println!(\"{}\", chugun_probe::answer());\n}\n",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    #[test]
    fn resolve_prefers_stable_path_link_and_falls_back_for_nix_store() {
        let dir = tempfile::tempdir().unwrap();
        let root = os::canonical(dir.path()).unwrap();
        let cellar = root.join("cellar/0.4.5/bin");
        let profile = root.join("profile/bin");
        let other = root.join("other/bin");
        fs::create_dir_all(&cellar).unwrap();
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&other).unwrap();

        let exe = cellar.join("chugun");
        fs::write(&exe, b"exe").unwrap();
        let other_exe = other.join("chugun");
        fs::write(&other_exe, b"other").unwrap();
        let link = profile.join("chugun");
        symlink(&exe, &link).unwrap();

        let joined = std::env::join_paths([Path::new("relative"), &other, &profile]).unwrap();
        let picked =
            resolve_wrapper_path(&exe, &exe, Some(Path::new("chugun")), Some(&joined)).unwrap();
        assert_eq!(picked, link.to_str().unwrap());

        let via_arg0 = resolve_wrapper_path(&exe, &exe, Some(&link), None).unwrap();
        assert_eq!(via_arg0, link.to_str().unwrap());

        let nix_exe = Path::new("/nix/store/00000000000000000000000000000000-chugun/bin/chugun");
        let bare = resolve_wrapper_path(nix_exe, nix_exe, Some(nix_exe), None).unwrap();
        assert_eq!(bare, "chugun");
    }
}
