//! Runs a clippy-driver call under a guard that kills a process that forks: a Seatbelt profile
//! on macOS, and a seccomp filter on Linux.
//!
//! The lints of the `clippy::cargo` group run `cargo metadata` as a subprocess. Their answer
//! depends on manifests that no read covers. A record of such a run would be wrong, whatever
//! the spelling of the flag that enabled the lint, so the fork is the sound test.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use chugun_action::coord::SlotHandover;
use chugun_action::run::{self, Env, Run};
use chugun_fence::{SANDBOX_EXEC, fork_guard};
use chugun_seccomp::{can_deny_forks, deny_forks};

/// `sandbox-exec` is a restricted binary, so the system removes the `DYLD_` variables from
/// the environment that it passes on. The script puts the values back before the exec.
const RESTORED: [&str; 5] = [
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_FALLBACK_FRAMEWORK_PATH",
];

fn quoted(value: &OsString) -> String {
    format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"))
}

fn script(env: impl Fn(&str) -> Option<OsString>) -> String {
    let mut text = String::new();
    for name in RESTORED {
        if let Some(value) = env(name) {
            let _ = write!(text, "export {name}={}; ", quoted(&value));
        }
    }
    text.push_str("exec \"$@\"");
    text
}

/// False when the platform has no guard.
#[must_use]
pub fn is_available() -> bool {
    can_deny_forks() || Path::new(SANDBOX_EXEC).exists()
}

/// How to run a program under the guard.
pub struct Fenced {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// The variables that the program gets in addition to ours.
    pub env: Vec<(OsString, OsString)>,
    prepare: fn(&mut Command),
}

impl Fenced {
    /// Runs the program and holds its output back.
    ///
    /// # Errors
    /// Returns an error when the program cannot be started.
    pub fn run(&self, stdin: Stdio, slot: SlotHandover) -> io::Result<Run> {
        let Self {
            program, args, env, ..
        } = self;
        run::capture(program, args, env, stdin, slot, self.prepare)
    }
}

/// The program gets the variables of `env` in addition to ours.
#[must_use]
pub fn wrap(program: &OsString, args: &[OsString], env: &Env) -> Fenced {
    if can_deny_forks() {
        return Fenced {
            program: program.clone(),
            args: args.to_vec(),
            env: env.to_vec(),
            prepare: deny_forks,
        };
    }
    in_seatbelt(program, args, env)
}

/// The variables of the loader go only through the script: with System Integrity Protection off,
/// `sandbox-exec` keeps them, and it stops when it cannot load a library that is made for the
/// program.
fn in_seatbelt(program: &OsString, args: &[OsString], env: &Env) -> Fenced {
    let value = |name: &str| {
        let added = env.iter().rev().find(|(n, _)| n == name);
        added
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var_os(name))
    };
    let mut wrapped: Vec<OsString> = vec![
        "-p".into(),
        fork_guard().into(),
        "/bin/sh".into(),
        "-c".into(),
        script(value).into(),
        "sh".into(),
        program.clone(),
    ];
    wrapped.extend_from_slice(args);
    let for_the_script = |name: &OsString| RESTORED.iter().any(|r| name == r);
    Fenced {
        program: SANDBOX_EXEC.into(),
        args: wrapped,
        env: env
            .iter()
            .filter(|(name, _)| !for_the_script(name))
            .cloned()
            .collect(),
        prepare: |_| {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loader_variable_reaches_the_program_and_not_the_fence() {
        let log = ("CHUGUN_WATCH_LOG".into(), "/store/log".into());
        let insert = ("DYLD_INSERT_LIBRARIES".into(), "/store/watch.dylib".into());
        let fenced = in_seatbelt(&"driver".into(), &[], &[insert, log.clone()]);
        let restored = "export DYLD_INSERT_LIBRARIES='/store/watch.dylib'; ";
        let has = |arg: &OsString| arg.to_str().is_some_and(|text| text.contains(restored));
        assert!(fenced.args.iter().any(has), "{:?}", fenced.args);
        assert_eq!(fenced.env, [log]);
    }

    #[test]
    fn the_script_restores_the_library_paths_with_quoting() {
        let text = script(|n| (n == "DYLD_FALLBACK_LIBRARY_PATH").then(|| "/a b/it's".into()));
        assert_eq!(
            text,
            "export DYLD_FALLBACK_LIBRARY_PATH='/a b/it'\\''s'; exec \"$@\""
        );
    }
}
