//! Runs a clippy-driver call under a Seatbelt profile that kills a process that forks.
//!
//! The lints of the `clippy::cargo` group run `cargo metadata` as a subprocess. Their answer
//! depends on manifests that no read covers. A record of such a run would be wrong, whatever
//! the spelling of the flag that enabled the lint, so the fork is the sound test.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use chugun_fence::{SANDBOX_EXEC, fork_guard};

/// `sandbox-exec` is a restricted binary, so the system removes the `DYLD_` variables from
/// the environment that it passes on. The script puts the values back before the exec.
const RESTORED: [&str; 4] = [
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

/// The program and arguments that run `program` under the profile. `None` when the platform
/// has no `sandbox-exec`.
#[must_use]
pub fn wrap(program: &OsString, args: &[OsString]) -> Option<(OsString, Vec<OsString>)> {
    if !Path::new(SANDBOX_EXEC).exists() {
        return None;
    }
    let mut wrapped: Vec<OsString> = vec![
        "-p".into(),
        fork_guard().into(),
        "/bin/sh".into(),
        "-c".into(),
        script(|n| std::env::var_os(n)).into(),
        "sh".into(),
        program.clone(),
    ];
    wrapped.extend_from_slice(args);
    Some((SANDBOX_EXEC.into(), wrapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_restores_the_library_paths_with_quoting() {
        let text = script(|n| (n == "DYLD_FALLBACK_LIBRARY_PATH").then(|| "/a b/it's".into()));
        assert_eq!(
            text,
            "export DYLD_FALLBACK_LIBRARY_PATH='/a b/it'\\''s'; exec \"$@\""
        );
    }
}
