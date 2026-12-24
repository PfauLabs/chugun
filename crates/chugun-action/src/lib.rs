//! Compiler-agnostic parts of chugun: the two-phase action key, action records, stat gates,
//! hit delivery and fallback reasons. Nothing here knows about rustc or Cargo.

pub mod bytes;
pub mod coord;
pub mod error;
pub mod failopen;
pub mod fallback;
pub mod files;
pub mod hit;
#[cfg(any(test, kani))]
mod proofs;
pub mod run;
pub mod settle;
mod state;
pub mod swap;
pub mod worktree;

pub use state::{digest, log, record, retention, roots, services, snapshot};
