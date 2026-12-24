//! The seccomp supervisor of the Linux test fence and the path rules that it applies. This
//! crate holds the `unsafe` code of the fence: the filter, the listener calls and the
//! descriptor passing need raw system calls. Each `unsafe` block has a `// SAFETY:` comment.

mod rules;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod supervisor;

pub use rules::{EXIST_LITERALS, READ_LITERALS, READ_TREES, Rules, WRITE_LITERALS};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use supervisor::{FenceError, run};
