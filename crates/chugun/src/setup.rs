//! `chugun init` makes Cargo use chugun, and `chugun doctor` tells whether that works.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use chugun_action::error::{Context, Error, Result};
use chugun_action::files::read_if_present;
use chugun_action::services::store_root;

use crate::cargo_config;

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

fn usage(help: &str) -> ExitCode {
    eprint!("{help}");
    ExitCode::from(2)
}

fn report(command: &str, done: Result<String>) -> ExitCode {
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
    let path = chugun
        .to_str()
        .ok_or_else(|| Error::new("the path of chugun is not UTF-8"))?;
    let file = cargo_config::of_user()?;
    match cargo_config::wrapper(&file)? {
        Some(now) if now == path => {
            return Ok(format!("{} already uses {path}", file.display()));
        }
        Some(other) if !is_chugun(&other) => {
            return Err(Error::new(format!(
                "{} already sets the wrapper {other}. Remove that line first",
                file.display()
            )));
        }
        _ => cargo_config::set_wrapper(&file, Some(path))?,
    }
    Ok(format!(
        "{} now uses {path}\nRun `chugun doctor` to test it, or `chugun init --remove` to undo it.",
        file.display()
    ))
}

fn remove() -> Result<String> {
    let file = cargo_config::of_user()?;
    match cargo_config::wrapper(&file)? {
        Some(now) if is_chugun(&now) => {
            cargo_config::set_wrapper(&file, None)?;
            Ok(format!("{} no longer uses {now}", file.display()))
        }
        _ => Ok(format!("{} does not use chugun", file.display())),
    }
}

fn is_chugun(wrapper: &str) -> bool {
    Path::new(wrapper)
        .file_name()
        .is_some_and(|name| name == "chugun")
}

fn examine() -> Result<String> {
    let cwd = std::env::current_dir().context("the current directory")?;
    let mut lines = vec![active(&cwd)?];
    let store = store_root()?;
    let device = |path: &Path| {
        let there = path.ancestors().find_map(|dir| fs::metadata(dir).ok());
        there.map(|meta| meta.dev())
    };
    lines.push(if device(&store) == device(&cwd) {
        format!("store: {}", store.display())
    } else {
        format!(
            "store: {} is on another volume than this directory, so files cannot share space",
            store.display()
        )
    });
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
        found = cargo_config::wrapper(&file)?.map(|path| (path, file.display().to_string()));
    }
    Ok(match found {
        Some((path, place)) if path.is_empty() => format!("wrapper: none, {place} is empty"),
        Some((path, place)) if is_chugun(&path) => format!("wrapper: {path}, from {place}"),
        Some((path, place)) => format!("wrapper: {path} is not chugun, from {place}"),
        None => "wrapper: none. `chugun init` makes Cargo use chugun".to_owned(),
    })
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
    let scratch = Scratch(fs::canonicalize(&dir).context(dir.display())?);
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

/// The library, and on macOS the program too: elsewhere chugun does not store what a linker makes.
const UNITS: usize = if cfg!(target_os = "macos") { 2 } else { 1 };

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
