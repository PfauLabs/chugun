//! Speculative pre-runs of the Cargo command that an agent is likely to run next. A pre-run is
//! an ordinary Cargo call under the chugun wrapper, with a private target directory, at background
//! priority, in the compile slots that the wrapper already counts.

mod cancel;
mod load;
mod plan;
#[cfg(test)]
mod proofs;
mod run;
mod state;

use std::ffi::OsString;
use std::process::{Command, ExitCode, Stdio};

use chugun_action::services::store_root;
use chugun_store::os;

pub(crate) use plan::Kind;

/// Starts the pre-runs that follow `command`, detached from the caller. A failure to start
/// one is not an error: the pre-run is only an optimization.
pub fn launch(command: &str, user: &[OsString]) {
    let kinds = Kind::after(command);
    if kinds.is_empty() || !run::enabled() {
        return;
    }
    let names: Vec<&str> = kinds.iter().map(|k| k.name()).collect();
    let started = std::env::current_exe().and_then(|chugun| {
        let mut command = Command::new(chugun);
        command
            .args(["spec", "run", "--kinds", &names.join(","), "--"])
            .args(user)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        os::detach(&mut command).spawn()
    });
    if let Err(e) = started {
        eprintln!("chugun: no pre-run started: {e}");
    }
}

/// Stops the live pre-runs of the current worktree. A real command calls it before it runs, so
/// a pre-run never holds a flight lock or a slot that the real command needs.
pub fn cancel_here() {
    let here = store_root()
        .ok()
        .zip(std::env::current_dir().and_then(|c| c.canonicalize()).ok());
    if let Some((store, cwd)) = here
        && let Ok(dir) = state::Dir::open(&store, &cwd)
    {
        cancel::cancel(&store, Some(&dir));
    }
}

/// `chugun spec run|cancel`.
pub fn main(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("run") => run_command(&args[1..]),
        Some("cancel") => cancel_command(&args[1..]),
        _ => {
            eprintln!("usage: chugun spec cancel [--all]");
            ExitCode::from(2)
        }
    }
}

fn run_command(args: &[String]) -> ExitCode {
    let (Some("--kinds"), Some(list)) = (
        args.first().map(String::as_str),
        args.get(1).map(String::as_str),
    ) else {
        return ExitCode::from(2);
    };
    let kinds: Option<Vec<Kind>> = list.split(',').map(Kind::parse).collect();
    let Some(kinds) = kinds else {
        return ExitCode::from(2);
    };
    let user: Vec<OsString> = args.iter().skip(3).map(OsString::from).collect();
    run::run(&kinds, &user)
}

fn cancel_command(args: &[String]) -> ExitCode {
    let Ok(store) = store_root() else {
        return ExitCode::FAILURE;
    };
    let all = args.iter().any(|a| a == "--all");
    let here = std::env::current_dir()
        .and_then(|c| c.canonicalize())
        .ok()
        .and_then(|cwd| state::Dir::open(&store, &cwd).ok());
    let only = if all { None } else { here.as_ref() };
    if !all && only.is_none() {
        return ExitCode::FAILURE;
    }
    let stopped = cancel::cancel(&store, only);
    println!("stopped {stopped} pre-run(s)");
    ExitCode::SUCCESS
}
