//! Fence for test processes: Seatbelt on macOS, a seccomp supervisor on Linux. Each fence
//! denies by default and kills the caller of each denied operation, so a fenced run that
//! meets a denial never yields a verdict.

pub mod ancestry;
pub mod exec;
pub mod host;
pub mod profile;
pub mod run;

pub use profile::{Grants, Options, Profile, ProfileError, Rules, fork_guard};
pub use run::{LIMITS, Outcome, SANDBOX_EXEC, Spawn, run};
