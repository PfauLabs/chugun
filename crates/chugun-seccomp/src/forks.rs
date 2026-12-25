//! Stops a program that starts another one.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::filter;

/// The kernel kills the program of `command` with `SIGSYS` when it starts a process.
pub fn deny_forks(command: &mut Command) {
    let mut program = filter::start();
    // The flags of `clone3` are in memory, where a filter cannot look. The C library then uses
    // `clone`.
    filter::answer(&mut program, libc::SYS_clone3, filter::NOT_SUPPORTED);
    filter::kill_forks(&mut program);
    filter::allow_the_rest(&mut program);
    // SAFETY: the closure runs in the forked child before exec. It calls only setrlimit, prctl and
    // seccomp, which are async-signal-safe system calls, and it does not allocate: `program` was
    // built before the fork.
    unsafe {
        command.pre_exec(move || {
            no_core_file()?;
            filter::install(&program, 0).map(|_| ())
        });
    }
}

/// True when the kernel can stop a fork.
#[must_use]
pub fn can_deny_forks() -> bool {
    filter::is_supported()
}

/// The kernel writes a core file for a process that a filter kills.
fn no_core_file() -> io::Result<()> {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit reads the local above.
    match unsafe { libc::setrlimit(libc::RLIMIT_CORE, &raw const none) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    use super::{can_deny_forks, deny_forks};

    #[test]
    fn a_program_that_starts_another_one_dies() {
        assert!(can_deny_forks());
        let run = |script: &str| {
            let mut command = Command::new("/bin/sh");
            deny_forks(command.args(["-c", script]));
            command.status().unwrap()
        };
        assert_eq!(run("exit 3").code(), Some(3));
        assert_eq!(run("exec /bin/true").code(), Some(0));
        assert_eq!(run("/bin/true; exit 0").signal(), Some(libc::SIGSYS));
    }

    #[test]
    fn a_program_with_threads_runs() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        deny_forks(command.args(["--test-threads=4", "--exact", "none"]));
        assert!(command.status().unwrap().success());
    }
}
