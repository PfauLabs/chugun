use std::ffi::OsString;

use proptest::collection::vec;
use proptest::prelude::*;

use crate::load::parse_load;
use crate::plan::{Kind, cargo_args};

fn argument() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("--fix".to_owned()),
        Just("--locked".to_owned()),
        Just("--offline".to_owned()),
        Just("--target-dir".to_owned()),
        Just("--target-dir=/x".to_owned()),
        Just("--message-format".to_owned()),
        Just("json".to_owned()),
        Just("--config".to_owned()),
        Just("--config=build.rustflags=[]".to_owned()),
        Just("--artifact-dir=/x".to_owned()),
        Just("--out-dir".to_owned()),
        Just("-j".to_owned()),
        Just("-j16".to_owned()),
        Just("--".to_owned()),
        Just("-p".to_owned()),
        Just("--workspace".to_owned()),
        "[a-z-]{0,8}",
    ]
}

proptest! {
    /// Whatever the agent passed, a pre-run never rewrites sources or the lock file, never uses
    /// the network and never moves its output. The first argument names the Cargo command.
    #[test]
    fn a_pre_run_always_runs_locked_and_offline_and_never_fixes(
        user in vec(argument(), 0..8),
        test_build in any::<bool>(),
    ) {
        let kind = if test_build { Kind::TestBuild } else { Kind::Clippy };
        let user: Vec<OsString> = user.into_iter().map(OsString::from).collect();
        let args: Vec<String> = cargo_args(kind, &user)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let separator = args.iter().position(|a| a == "--").unwrap_or(args.len());
        let head = &args[..separator];
        prop_assert_eq!(head.iter().filter(|a| *a == "--locked").count(), 1);
        prop_assert_eq!(head.iter().filter(|a| *a == "--offline").count(), 1);
        prop_assert!(!head.iter().any(|a| a == "--fix" || a.starts_with("--target-dir") || a.starts_with("--message-format") || a.starts_with("--config") || a.starts_with("--artifact-dir") || a.starts_with("--out-dir")));
        prop_assert_eq!(head.iter().filter(|a| *a == "-j").count(), 1);
        if test_build {
            prop_assert!(!args.iter().any(|a| a == "--"));
        }
    }

    #[test]
    fn the_load_parser_never_panics(text in ".{0,40}") {
        let _ = parse_load(&text);
    }
}

#[test]
fn the_load_parser_reads_the_sysctl_and_proc_formats() {
    assert_eq!(parse_load("{ 2.50 1.00 0.75 }\n"), Some(2.5));
    assert_eq!(parse_load("2.50 1.00 0.75 2/345 6789\n"), Some(2.5));
    assert_eq!(parse_load("garbage"), None);
}
