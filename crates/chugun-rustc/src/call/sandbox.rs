//! Runs a clippy-driver call under a Seatbelt profile that kills a process that forks.
//!
//! The lints of the `clippy::cargo` group run `cargo metadata` as a subprocess. Their answer
//! depends on manifests that no read covers. A record of such a run would be wrong, whatever
//! the spelling of the flag that enabled the lint, so the fork is the sound test.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use chugun_action::run::Env;
use chugun_fence::{SANDBOX_EXEC, fork_guard};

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

/// False when the platform has no `sandbox-exec`.
#[must_use]
pub fn is_available() -> bool {
    Path::new(SANDBOX_EXEC).exists()
}

/// The program and arguments that run `program` under the profile. The program gets the
/// variables of `env` in addition to ours.
#[must_use]
pub fn wrap(program: &OsString, args: &[OsString], env: &Env) -> (OsString, Vec<OsString>) {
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
    (SANDBOX_EXEC.into(), wrapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variable_of_the_call_goes_through_the_fence() {
        let env = [("DYLD_INSERT_LIBRARIES".into(), "/store/watch.dylib".into())];
        let (_, args) = wrap(&"driver".into(), &[], &env);
        let restored = "export DYLD_INSERT_LIBRARIES='/store/watch.dylib'; ";
        let has = |arg: &OsString| arg.to_str().is_some_and(|text| text.contains(restored));
        assert!(args.iter().any(has), "{args:?}");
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
