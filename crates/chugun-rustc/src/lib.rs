//! The rustc and Cargo adapter: argv parsing, dep-info, the key for a rustc unit,
//! the proc-macro allowlist and the `RUSTC_WRAPPER` entry point.

mod args;
mod call;
mod depinfo;
mod gather;
mod incremental;
mod key;
mod lineage;
mod link;
mod link_report;
mod loader;
mod macros;
mod path_mode;
mod policy;
#[cfg(test)]
mod proofs;
mod publish;
mod wrapper;

use call::{clippy, explain, fixed_paths, members, sandbox, session, spool, toolchain, workspace};
use macros::{allowlist, manifest, reach};

pub use explain::main as explain_main;
pub use link::msvc::{main as linker_main, stands_in as stands_in_for_linker};
pub use spool::main as spool_main;
pub use wrapper::{is_wrapper_invocation, main as wrapper_main};
