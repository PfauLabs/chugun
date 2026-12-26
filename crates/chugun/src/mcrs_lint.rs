#[cfg(unix)]
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
use windows::install;
#[cfg(windows)]
pub use windows::wrapper;

#[cfg(unix)]
const SCRIPT: &str = include_str!("../templates/mcrs-rustc-wrapper.sh");

const USAGE: &str = "\
Usage: chugun mcrs-lint install [--dir <directory>]

Writes the stable-path workspace wrapper for the mcrs ECS lint driver. The default
directory is ~/.local/mcrs.
";

pub fn main(args: &[String]) -> ExitCode {
    let dir = match args {
        [cmd] if cmd == "install" => None,
        [cmd, flag, dir] if cmd == "install" && flag == "--dir" => Some(PathBuf::from(dir)),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(dir) = dir.or_else(default_dir) else {
        eprintln!("chugun: HOME is not set");
        return ExitCode::FAILURE;
    };
    match install(&dir) {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun: cannot write {}: {e}", dir.display());
            ExitCode::FAILURE
        }
    }
}

fn default_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".local/mcrs"))
}

#[cfg(unix)]
fn install(dir: &std::path::Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join("rustc-wrapper");
    let tmp = dir.join(".rustc-wrapper.new");
    fs::write(&tmp, SCRIPT)?;
    chugun_store::os::allow_execute(&tmp)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}
