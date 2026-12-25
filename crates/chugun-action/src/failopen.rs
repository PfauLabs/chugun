use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::{Command, ExitCode};

use chugun_store::os;

use crate::error::Error;
use crate::fallback::Fallback;
use crate::hit::Difference;
use crate::log::{Event, Log};
use crate::services::store_root;

/// Exit status of the wrapped tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(pub u8);

impl Status {
    #[must_use]
    pub fn from_code(code: i32) -> Self {
        Self(u8::try_from(code & 0xff).unwrap_or(1))
    }
}

pub enum Outcome {
    Done(Status),
    /// The tool ran and exited, then a chugun step failed.
    DoneWithError(Status, Error),
    /// `CHUGUN_AUDIT=1`: a fresh run differs from a cached record.
    AuditFailed(Status, Difference),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    FailOpen,
    Strict,
}

impl Mode {
    #[must_use]
    pub fn from_env() -> Self {
        if std::env::var_os("CHUGUN_STRICT").is_some_and(|v| v == "1") {
            Self::Strict
        } else {
            Self::FailOpen
        }
    }
}

const STRICT_FAILURE: u8 = 70;

/// Runs `attempt`. A fallback to the plain tool always has a typed reason, which is logged
/// and counted. With `CHUGUN_STRICT=1` an internal error fails the call instead.
pub fn drive(
    label: &str,
    program: &OsString,
    args: &[OsString],
    attempt: impl FnOnce() -> Result<Outcome, Fallback>,
) -> ExitCode {
    let mode = Mode::from_env();
    let log = Log::new(store_root().ok().as_deref());
    let fallback = match panic::catch_unwind(AssertUnwindSafe(attempt)) {
        Ok(Ok(Outcome::Done(status))) => return ExitCode::from(status.0),
        Ok(Ok(Outcome::AuditFailed(status, difference))) => {
            log.event(Event::AuditFailure, label, &difference);
            log.count("audit-failure");
            if mode == Mode::Strict {
                eprintln!("chugun: audit failure with CHUGUN_STRICT=1: {difference}");
                return ExitCode::from(STRICT_FAILURE);
            }
            return ExitCode::from(status.0);
        }
        Ok(Ok(Outcome::DoneWithError(status, e))) => {
            log.event(Event::MissError, label, &e);
            if mode == Mode::Strict {
                return strict_failure(&Fallback::Internal(e));
            }
            return ExitCode::from(status.0);
        }
        Ok(Err(f)) => f,
        Err(_) => Fallback::Internal(Error::new("panic")),
    };
    log.fallback(label, &fallback);
    if mode == Mode::Strict && fallback.is_internal() {
        return strict_failure(&fallback);
    }
    exec_plain(program, args)
}

fn strict_failure(why: &Fallback) -> ExitCode {
    eprintln!("chugun: internal error with CHUGUN_STRICT=1: {why}");
    ExitCode::from(STRICT_FAILURE)
}

fn exec_plain(program: &OsString, args: &[OsString]) -> ExitCode {
    match os::replace_process(Command::new(program).args(args)) {
        Ok(code) => ExitCode::from(Status::from_code(code).0),
        Err(e) => {
            eprintln!("chugun: cannot run {}: {e}", Path::new(program).display());
            ExitCode::from(1)
        }
    }
}
