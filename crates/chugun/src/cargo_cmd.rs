use std::ffi::OsString;
use std::process::{Command, ExitCode, ExitStatus};

/// Runs `cargo <subcommand> <args>` with chugun as the rustc wrapper. Cargo gets the same
/// arguments that the caller gave, so every flag that Cargo knows works.
pub fn run(subcommand: &str, args: &[String]) -> ExitCode {
    let Ok(chugun) = std::env::current_exe() else {
        eprintln!("chugun {subcommand}: cannot find the chugun executable");
        return ExitCode::FAILURE;
    };
    if let Some(other) = other_wrapper(&chugun) {
        eprintln!(
            "chugun {subcommand}: RUSTC_WRAPPER is {}; chugun replaces it for this call",
            std::path::Path::new(&other).display()
        );
    }
    chugun_spec::cancel_here();
    let status = Command::new("cargo")
        .arg(subcommand)
        .args(args)
        .env("RUSTC_WRAPPER", &chugun)
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .status();
    if status.as_ref().is_ok_and(ExitStatus::success) {
        let user: Vec<OsString> = args.iter().map(OsString::from).collect();
        chugun_spec::launch(subcommand, &user);
    }
    match status {
        Ok(status) => ExitCode::from(
            status
                .code()
                .map_or(1, |c| u8::try_from(c & 0xff).unwrap_or(1)),
        ),
        Err(e) => {
            eprintln!("chugun {subcommand}: cannot run cargo: {e}");
            ExitCode::FAILURE
        }
    }
}

fn other_wrapper(chugun: &std::path::Path) -> Option<OsString> {
    std::env::var_os("RUSTC_WRAPPER").filter(|w| !w.is_empty() && std::path::Path::new(w) != chugun)
}
