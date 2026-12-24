//! Test result cache. The runner starts a test binary under the fence and keeps the result
//! under a key that holds each input of the run.

pub mod cache;
mod env;
pub mod key;
pub mod normal;
mod plan;
pub mod policy;
pub mod runner;
mod setup;
pub mod tree;
pub mod workspace;
