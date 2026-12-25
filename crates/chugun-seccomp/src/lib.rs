//! The seccomp filters of chugun on Linux: the supervisor of the test fence with its path rules,
//! and a guard that stops a fork. This crate holds the `unsafe` code of both: the filter, the
//! listener calls and the descriptor passing need raw system calls. Each `unsafe` block has a
//! `// SAFETY:` comment.

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod filter;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod forks;
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
#[path = "no_forks.rs"]
mod forks;
mod rules;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod supervisor;

pub use forks::{can_deny_forks, deny_forks};
pub use rules::{EXIST_LITERALS, READ_LITERALS, READ_TREES, Rules, WRITE_LITERALS};
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use supervisor::{FenceError, run};
