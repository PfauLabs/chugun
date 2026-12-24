//! Garbage collector for the chugun store: it deletes superseded and expired records, then the
//! blobs that no record names.

mod cli;
mod collect;
mod config;
mod plan;
mod report;
mod size;

#[cfg(test)]
mod proofs;

pub use cli::main;
