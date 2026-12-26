mod cargo_cmd;
mod cargo_config;
mod mcrs_lint;
mod setup;
#[cfg(target_os = "linux")]
mod volume;

use std::ffi::OsString;
use std::process::ExitCode;

const HELP: &str = "\
chugun: build cache for Cargo workspaces

Usage: chugun <command>

Commands:
  init       Make each Cargo build of this user go through chugun
  doctor     Test that chugun works here
  volume     Put the store and the build directories on btrfs (Linux on ext4)
  status     Print hit and miss counts, slot use and waits
  check      Run cargo check with chugun as the rustc wrapper
  clippy     Run cargo clippy with chugun as the rustc wrapper
  explain    Tell why a crate was compiled: chugun explain <crate>
  spool      Print the entries of a CHUGUN_SPOOL directory
  spec       Cancel speculative pre-runs: chugun spec cancel [--all]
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
    if chugun_rustc::stands_in_for_linker(&wrapper_args) {
        return chugun_rustc::linker_main(&wrapper_args);
    }
    if chugun_rustc::is_wrapper_invocation(&wrapper_args) {
        return chugun_rustc::wrapper_main(&wrapper_args);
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
        #[cfg(target_os = "linux")]
        Some("volume") => volume::main(rest),
        Some("status") => chugun_action::coord::status::main(),
        Some(sub @ ("check" | "clippy")) => cargo_cmd::run(sub, rest),
        Some("explain") => chugun_rustc::explain_main(rest),
        Some("spool") => chugun_rustc::spool_main(rest),
        Some("spec") => chugun_spec::main(rest),
        Some("sweep") => chugun_sweep::main(rest),
        Some("test") => chugun_test::workspace::main(os_rest),
        Some("test-runner") => chugun_test::runner::main(os_rest),
        Some("gc") => chugun_gc::main(rest),
        Some("compact") => chugun_compact::main(rest),
        Some("q") => chugun_facts::cli::main(rest),
        #[cfg(windows)]
        Some("mcrs-lint") if rest.first().is_some_and(|arg| arg == "wrapper") => {
            mcrs_lint::wrapper(os_rest.get(1..).unwrap_or_default())
        }
        Some("mcrs-lint") => mcrs_lint::main(rest),
        Some("--version" | "-V") => {
            println!("chugun {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("chugun: unknown command `{other}`\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}
