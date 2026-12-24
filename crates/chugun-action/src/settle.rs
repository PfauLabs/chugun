use std::path::{Path, PathBuf};

use crate::digest::Digest;
use crate::snapshot::{Answer, Refusal, Stamps, reread};

/// Why a result stays out of the store although the run itself is fine.
#[derive(Debug, PartialEq, Eq)]
pub enum Unsettled {
    /// An input moved while the tool ran, so the run may have seen another input than the key names.
    Raced(PathBuf),
    Refused(PathBuf, Refusal),
}

/// Checks every declared input again. A digest that moved means the run saw another input
/// than the key names, so nothing is published and nothing is retried. An input whose stamp
/// shows no change is not read again; any other input is read and hashed.
///
/// # Errors
/// Returns the first input that moved or cannot be read.
pub fn settle<'a>(
    declared: impl IntoIterator<Item = &'a (PathBuf, Digest)>,
    stamps: &Stamps,
) -> Result<(), Unsettled> {
    for (path, before) in declared {
        if !stamps.unchanged(path) {
            check(path, before)?;
        }
    }
    Ok(())
}

/// # Errors
/// Returns `Raced` when the file moved or vanished, `Refused` when it cannot be read.
pub(crate) fn check(path: &Path, before: &Digest) -> Result<(), Unsettled> {
    match reread(path) {
        Answer::Have(now) if now == *before => Ok(()),
        Answer::Have(_) | Answer::Absent => Err(Unsettled::Raced(path.to_path_buf())),
        Answer::Refused(why) => Err(Unsettled::Refused(path.to_path_buf(), why)),
    }
}
