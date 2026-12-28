//! Compresses the files that builds leave behind. APFS and btrfs store a compressed file in a third
//! of the space, and each program still reads the plain bytes. A clone of a compressed file shares
//! its space, so a worktree and the store still hold one copy.
//!
//! The content of a file never changes. A compressed copy takes the place of the file only after
//! a comparison of all bytes, with the same mode and the same time, while no Cargo uses the
//! directory.

mod disk;
mod parts;
mod place;
mod press;
mod run;
mod target;

pub use parts::Sizes;
pub use run::{Report, Saved, can_compress, main, run, run_again};
