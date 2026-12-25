//! A platform without seccomp cannot stop a fork this way.

use std::process::Command;

pub fn deny_forks(_command: &mut Command) {}

#[must_use]
pub fn can_deny_forks() -> bool {
    false
}
