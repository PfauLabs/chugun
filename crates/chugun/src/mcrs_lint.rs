use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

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
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/mcrs"))
}

fn install(dir: &std::path::Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join("rustc-wrapper");
    let tmp = dir.join(".rustc-wrapper.new");
    fs::write(&tmp, SCRIPT)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}
