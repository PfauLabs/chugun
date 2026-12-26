use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use chugun_action::digest::{KeyHasher, hash_file};
use chugun_action::files::present;
use chugun_store::os;

const DRIVER: &str = "mcrs-lint-driver.exe";
const SYSROOT: &str = "sysroot";
const LOCK_WAIT: Duration = Duration::from_mins(30);
const SOURCES: [&str; 5] = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "build.rs",
    "src",
];
const BUILD_ENVIRONMENT: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "COMSPEC",
    "PATHEXT",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOME",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "RUSTUP_HOME",
    "CARGO_HOME",
];
const LAUNCHER: &str = r#"const CHUGUN: &str = "@CHUGUN@";

fn main() {
    let status = std::process::Command::new(CHUGUN)
        .args(["mcrs-lint", "wrapper"])
        .args(std::env::args_os().skip(1))
        .status();
    match status {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("error: cannot run {CHUGUN}: {error}");
            std::process::exit(1);
        }
    }
}
"#;

pub(super) fn install(dir: &Path) -> io::Result<PathBuf> {
    let chugun = env::current_exe()?;
    let chugun = chugun.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the path of chugun is not UTF-8",
        )
    })?;
    let scratch = dir.join(format!(".rustc-wrapper.{}", std::process::id()));
    fs::create_dir_all(&scratch)?;
    let path = dir.join("rustc-wrapper.exe");
    let installed =
        compile_launcher(&scratch, chugun).and_then(|launcher| os::replace(&launcher, &path));
    discard(&scratch);
    installed.map(|()| path)
}

fn discard(scratch: &Path) {
    if let Err(e) = present(fs::remove_dir_all(scratch)) {
        eprintln!("warning: cannot remove {}: {e}", scratch.display());
    }
}

fn compile_launcher(scratch: &Path, chugun: &str) -> io::Result<PathBuf> {
    let source = LAUNCHER.replace("\"@CHUGUN@\"", &format!("{chugun:?}"));
    fs::write(scratch.join("launcher.rs"), source)?;
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let cfg = stdout_of(
        Command::new(&rustc)
            .args(["--print", "cfg"])
            .current_dir(scratch),
    )?;
    let msvc = String::from_utf8_lossy(&cfg)
        .lines()
        .any(|line| line == r#"target_env="msvc""#);
    let status = Command::new(rustc)
        .args(["--edition=2021", "--crate-name=mcrs_rustc_wrapper"])
        .args(["-Copt-level=3", "-Cstrip=symbols"])
        .args(msvc.then_some("-Clink-arg=/Brepro"))
        .args(["-o", "launcher.exe", "launcher.rs"])
        .current_dir(scratch)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "rustc cannot build the wrapper: {status}"
        )));
    }
    Ok(scratch.join("launcher.exe"))
}

pub fn wrapper(args: &[OsString]) -> ExitCode {
    run(args).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        ExitCode::FAILURE
    })
}

fn run(args: &[OsString]) -> io::Result<ExitCode> {
    let cwd = env::current_dir()?;
    let manifest = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let starts = [Some(cwd.as_path()), manifest.as_deref()];
    let lints = find_lints(starts.into_iter().flatten()).ok_or_else(|| {
        io::Error::other(format!("no mcrs lints/ directory above {}", cwd.display()))
    })?;
    let cache = std::path::absolute(cache_dir()?)?;
    let hash = content_hash(&cache, &lints)?;
    let driver = ensure_driver(&cache, &lints, &hash)?;
    if args.first().is_some_and(|arg| arg == "--print-driver") {
        println!("{}", driver.display());
        return Ok(ExitCode::SUCCESS);
    }
    let sysroot = fs::read_to_string(driver.with_file_name(SYSROOT))?;
    let libraries = path_behind(Path::new(sysroot.trim()).join("bin"))?;
    let code = os::replace_process(Command::new(&driver).args(args).env("PATH", libraries))?;
    Ok(u8::try_from(code).map_or(ExitCode::FAILURE, ExitCode::from))
}

fn find_lints<'a>(starts: impl IntoIterator<Item = &'a Path>) -> Option<PathBuf> {
    starts
        .into_iter()
        .flat_map(Path::ancestors)
        .filter(|dir| dir.parent().is_some())
        .map(|dir| dir.join("lints"))
        .find(|lints| {
            lints.join("Cargo.toml").is_file() && lints.join("rust-toolchain.toml").is_file()
        })
}

fn variable(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn variable_or_home(name: &str, under_home: &str) -> io::Result<PathBuf> {
    variable(name)
        .or_else(|| env::home_dir().map(|home| home.join(under_home)))
        .ok_or_else(|| io::Error::other("the home directory is unknown"))
}

fn cache_dir() -> io::Result<PathBuf> {
    match variable("MCRS_LINT_CACHE") {
        Some(dir) => Ok(dir),
        None => Ok(variable_or_home("XDG_CACHE_HOME", ".cache")?.join("mcrs-lints")),
    }
}

fn path_behind(first: PathBuf) -> io::Result<OsString> {
    let path = env::var_os("PATH").unwrap_or_default();
    env::join_paths(std::iter::once(first).chain(env::split_paths(&path)))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn content_hash(cache: &Path, lints: &Path) -> io::Result<String> {
    let mut key = KeyHasher::new("mcrs-lint-memo/v1");
    key.os("lints", lints.as_os_str());
    let memos = cache.join("memo");
    let memo = memos.join(key.finish().short::<8>());
    if let Some(hash) = memoized(&memo, lints)? {
        return Ok(hash);
    }
    fs::create_dir_all(&memos)?;
    let fresh = memo.with_extension(std::process::id().to_string());
    let started = file_system_time(&fresh)?;
    let hash = hash_sources(lints)?;
    if let Err(e) = remember(&fresh, &memo, &hash, started) {
        eprintln!("warning: the memo of the lint sources is not written: {e}");
    }
    Ok(hash)
}

fn file_system_time(probe: &Path) -> io::Result<SystemTime> {
    fs::write(probe, "")?;
    let now = fs::metadata(probe)?.modified()?;
    os::remove(probe)?;
    Ok(now)
}

fn remember(fresh: &Path, memo: &Path, hash: &str, started: SystemTime) -> io::Result<()> {
    fs::write(fresh, hash)?;
    os::set_modified(fresh, started)?;
    os::replace(fresh, memo)
}

fn memoized(memo: &Path, lints: &Path) -> io::Result<Option<String>> {
    let Some(stamp) = present(os::Stat::of(memo))? else {
        return Ok(None);
    };
    if changed_since(lints, stamp.modified_ns)? {
        return Ok(None);
    }
    Ok(Some(fs::read_to_string(memo)?.trim().to_owned()))
}

fn changed_since(lints: &Path, since: i128) -> io::Result<bool> {
    for relative in std::iter::once(PathBuf::new()).chain(sources(lints)?) {
        let Some(stat) = present(os::Stat::of(&lints.join(relative)))? else {
            return Ok(true);
        };
        let keeps_no_change_time = stat.changed_ns < 0;
        if keeps_no_change_time || stat.modified_ns.max(stat.changed_ns) >= since {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sources(lints: &Path) -> io::Result<Vec<PathBuf>> {
    let mut stack: Vec<PathBuf> = SOURCES.iter().map(PathBuf::from).collect();
    let mut found = Vec::new();
    while let Some(relative) = stack.pop() {
        let path = lints.join(&relative);
        let Some(meta) = present(fs::symlink_metadata(&path))? else {
            continue;
        };
        if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                stack.push(relative.join(entry?.file_name()));
            }
        }
        found.push(relative);
    }
    found.sort();
    Ok(found)
}

fn channel(lints: &Path) -> io::Result<String> {
    let path = lints.join("rust-toolchain.toml");
    let file: toml_edit::DocumentMut = fs::read_to_string(&path)?
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    file.get("toolchain")
        .and_then(|toolchain| toolchain.get("channel"))
        .and_then(toml_edit::Item::as_str)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other(format!("{} names no channel", path.display())))
}

fn stdout_of(command: &mut Command) -> io::Result<Vec<u8>> {
    let out = command.output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

fn version_of(channel: &str) -> io::Result<Vec<u8>> {
    let mut rustup = Command::new("rustup");
    rustup
        .args(["run", channel, "rustc", "-vV"])
        .env_remove("RUSTUP_TOOLCHAIN");
    stdout_of(&mut rustup).map_err(|e| {
        io::Error::other(format!(
            "the version of the toolchain {channel} is unknown: {e}"
        ))
    })
}

fn hash_sources(lints: &Path) -> io::Result<String> {
    let channel = channel(lints)?;
    let mut key = KeyHasher::new("mcrs-lint-driver/v1");
    key.str("channel", &channel);
    key.bytes("rustc", &version_of(&channel)?);
    for relative in sources(lints)? {
        let path = lints.join(&relative);
        if present(fs::metadata(&path))?.is_some_and(|meta| !meta.is_dir()) {
            key.os("file", relative.as_os_str());
            key.digest("content", &hash_file(&path)?);
        }
    }
    Ok(key.finish().short::<12>())
}

fn ensure_driver(cache: &Path, lints: &Path, hash: &str) -> io::Result<PathBuf> {
    let home = cache.join(hash);
    let driver = home.join(DRIVER);
    if driver.is_file() {
        return Ok(driver);
    }
    fs::create_dir_all(cache)?;
    let _lock = lock(&cache.join(format!("{hash}.lock")))?;
    if !driver.is_file() {
        eprintln!("building the ECS lint driver {hash}");
        let scratch = cache.join(format!("{hash}.tmp.{}", std::process::id()));
        let built = build(&scratch, lints, &home);
        discard(&scratch);
        built?;
    }
    Ok(driver)
}

fn lock(path: &Path) -> io::Result<File> {
    let end = Instant::now() + LOCK_WAIT;
    loop {
        if let Some(file) = os::try_exclusive(path)? {
            return Ok(file);
        }
        if Instant::now() >= end {
            return Err(io::Error::other(
                "timed out waiting for the lint driver build",
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn proxy(name: &str, lints: &Path) -> io::Result<Command> {
    let bin = variable_or_home("CARGO_HOME", ".cargo")?.join("bin");
    let installed = bin.join(format!("{name}.exe"));
    let mut command = Command::new(if installed.is_file() {
        installed
    } else {
        PathBuf::from(name)
    });
    command
        .current_dir(lints)
        .env_clear()
        .envs(
            BUILD_ENVIRONMENT
                .iter()
                .filter_map(|name| env::var_os(name).map(|value| (name, value))),
        )
        .env("PATH", path_behind(bin)?);
    Ok(command)
}

fn build(scratch: &Path, lints: &Path, home: &Path) -> io::Result<()> {
    let out = scratch.join("out");
    fs::create_dir_all(&out)?;
    let target = scratch.join("target");
    let status = proxy("cargo", lints)?
        .args(["build", "--release", "--locked", "--target-dir"])
        .arg(&target)
        .stdout(io::stderr())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "the ECS lint driver does not build: {status}"
        )));
    }
    fs::copy(target.join("release").join(DRIVER), out.join(DRIVER))?;
    let sysroot = stdout_of(proxy("rustc", lints)?.args(["--print", "sysroot"]))?;
    fs::write(out.join(SYSROOT), sysroot)?;
    present(fs::remove_dir_all(home))?;
    os::replace(&out, home)
}
