//! The owned format of the `chugun-rx` facts: row types, canonical encoding, the merged
//! index and its queries, and the store records. Nothing here names a rustc type. The
//! driver that fills the tables is the `chugun-rx` crate.

pub mod cli;
pub mod codec;
pub mod index;
pub mod model;
pub mod query;
pub mod session;
pub mod source;

#[cfg(any(test, kani))]
mod proofs;

#[cfg(test)]
mod index_tests;
