//! Removes superseded unit versions from Cargo `build-dir` trees.
//!
//! A unit version is a `build/<pkg>/<hash>/` directory. Cargo before 1.100 spreads it over
//! `.fingerprint`, `deps`, `examples` and `build`, and each name carries the hash. Versions that
//! differ only in dependency state form one group. The newest version of each group stays.
//! Anything that cannot be classified stays.

mod cli;
mod delete;
mod leases;
mod lock;
mod measure;
mod plan;
mod profile;
#[cfg(test)]
mod proofs;
mod report;
mod scan;

pub use cli::{main, run_in};
pub use lock::{ProfileLock, lock_profile};
