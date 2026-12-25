use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitStatus};

use crate::profile::Rules;

const SIGKILL: i32 = 9;
/// The fenced process starts with a fixed umask and file limit, no core file, and no
/// descriptor above 2. The key holds these values (`LIMITS`).
const PRELUDE: &str = "umask 022; ulimit -n 256; ulimit -c 0; i=3; \
while [ $i -lt 64 ]; do eval \"exec $i>&-\"; i=$((i+1)); done; exec \"$@\"";

pub const LIMITS: &str = "umask=022;nofile=256;core=0;fds=3;stdin=null";

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SANDBOX_EXEC_FAILED: [i32; 2] = [65, 71];

pub struct Spawn<'a> {
    /// The Seatbelt profile on macOS.
    pub profile: Option<&'a str>,
    /// The rules of the seccomp fence on Linux.
    pub rules: Option<&'a Rules>,
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Exited {
        code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The process died of SIGKILL. A fenced run reads this as a denial.
    Killed,
    /// The fence itself failed, so the program never ran.
    Unavailable(String),
}

/// Runs the program with a cleared environment, fenced when a profile is given.
///
/// # Errors
/// Returns an error when `sandbox-exec` or the program cannot be started.
pub fn run(spawn: &Spawn<'_>) -> std::io::Result<Outcome> {
    if cfg!(target_os = "linux") && spawn.profile.is_some() {
        return Ok(linux_fenced(spawn));
    }
    let mut cmd = match spawn.profile {
        Some(profile) => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", PRELUDE, "sh", SANDBOX_EXEC, "-p"])
                .arg(profile)
                .arg(spawn.program);
            c
        }
        None => Command::new(spawn.program),
    };
    let out = cmd
        .args(spawn.args)
        .env_clear()
        .envs(spawn.env.iter().map(|(k, v)| (k, v)))
        .current_dir(spawn.cwd)
        .stdin(std::process::Stdio::null())
        .output()?;
    if let Some(signal) = signal(out.status) {
        return Ok(if signal == SIGKILL {
            Outcome::Killed
        } else {
            Outcome::Exited {
                code: 128 + signal,
                stdout: out.stdout,
                stderr: out.stderr,
            }
        });
    }
    let code = out.status.code().unwrap_or(1);
    if spawn.profile.is_some()
        && SANDBOX_EXEC_FAILED.contains(&code)
        && out.stderr.starts_with(b"sandbox-exec:")
    {
        return Ok(Outcome::Unavailable(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(Outcome::Exited {
        code,
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

#[cfg(unix)]
fn signal(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

/// Windows has no signals.
#[cfg(not(unix))]
fn signal(_status: ExitStatus) -> Option<i32> {
    None
}

/// The seccomp fence kills a denied path with `SIGKILL` and a denied fork with `SIGSYS`.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn linux_fenced(spawn: &Spawn<'_>) -> Outcome {
    const SIGSYS: i32 = 31;
    let Some(rules) = spawn.rules else {
        return Outcome::Unavailable("the seccomp fence has no rules".into());
    };
    let mut cmd = Command::new(spawn.program);
    cmd.args(spawn.args)
        .env_clear()
        .envs(spawn.env.iter().map(|(k, v)| (k, v)))
        .current_dir(spawn.cwd)
        .stdin(std::process::Stdio::null());
    let out = match chugun_seccomp::run(&mut cmd, rules.clone()) {
        Ok(out) => out,
        Err(why) => return Outcome::Unavailable(why.to_string()),
    };
    match signal(out.status) {
        Some(SIGKILL | SIGSYS) => Outcome::Killed,
        Some(signal) => Outcome::Exited {
            code: 128 + signal,
            stdout: out.stdout,
            stderr: out.stderr,
        },
        None => Outcome::Exited {
            code: out.status.code().unwrap_or(1),
            stdout: out.stdout,
            stderr: out.stderr,
        },
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn linux_fenced(_spawn: &Spawn<'_>) -> Outcome {
    Outcome::Unavailable("the seccomp fence supports only x86_64 and aarch64 Linux".into())
}
