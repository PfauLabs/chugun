mod cargo_cmd;
mod cargo_config;
mod mcrs_lint;
mod setup;

use std::ffi::OsString;
use std::process::ExitCode;

const HELP: &str = "\
kiln: build cache for Cargo workspaces

Usage: kiln <command>

Commands:
  init       Make each Cargo build of this user go through kiln
  doctor     Test that kiln works here
  status     Print hit and miss counts, slot use and waits
  check      Run cargo check with kiln as the rustc wrapper
  clippy     Run cargo clippy with kiln as the rustc wrapper
  explain    Tell why a crate was compiled: kiln explain <crate>
  spool      Print the entries of a KILN_SPOOL directory
  spec       Cancel speculative pre-runs: kiln spec cancel [--all]
  sweep      Remove superseded unit versions from target dirs
  test       Run tests with nextest and the test result cache
  test-runner  Target runner for nextest: <binary> <libtest args>
  gc         Delete unreferenced records and blobs of the store
  compact    Compress the store and the target directories in place
  q          Definitions, references, types and symbols from rustc facts
  mcrs-lint  Install the stable-path wrapper of the mcrs ECS lint driver
  help       Print this help
  --version  Print the version
";

fn main() -> ExitCode {
    let wrapper_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if kiln_rustc::is_wrapper_invocation(&wrapper_args) {
        return kiln_rustc::wrapper_main(&wrapper_args);
    }
    let os_args = wrapper_args;
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (Some(command.as_str()), rest),
        None => (None, args.as_slice()),
    };
    let os_rest = os_args.split_first().map_or(&[][..], |(_, rest)| rest);
    match command {
        None | Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Some("init") => setup::init(rest),
        Some("doctor") => setup::doctor(rest),
        Some("status") => kiln_action::coord::status::main(),
        Some(sub @ ("check" | "clippy")) => cargo_cmd::run(sub, rest),
        Some("explain") => kiln_rustc::explain_main(rest),
        Some("spool") => kiln_rustc::spool_main(rest),
        Some("spec") => kiln_spec::main(rest),
        Some("sweep") => kiln_sweep::main(rest),
        Some("test") => kiln_test::workspace::main(os_rest),
        Some("test-runner") => kiln_test::runner::main(os_rest),
        Some("gc") => kiln_gc::main(rest),
        Some("compact") => kiln_compact::main(rest),
        Some("q") => kiln_facts::cli::main(rest),
        Some("mcrs-lint") => mcrs_lint::main(rest),
        Some("--version" | "-V") => {
            println!("kiln {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("kiln: unknown command `{other}`\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}
