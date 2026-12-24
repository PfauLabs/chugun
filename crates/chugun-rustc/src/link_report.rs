//! The binary file that `ld -dependency_info` writes: a version record, one record per input
//! file that the linker opened, one per file that it looked for and did not find, and the
//! output file. Each record is one opcode byte and a NUL-terminated string.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use chugun_action::bytes::split_once;
use chugun_action::error::{Context, Error, Result};
use chugun_action::snapshot::Nanos;

pub(crate) const VERSION: u8 = 0x00;
pub(crate) const INPUT: u8 = 0x10;
pub(crate) const NOT_FOUND: u8 = 0x11;
pub(crate) const OUTPUT: u8 = 0x40;

/// A private file that the linker writes its report to. It goes away with the value.
pub struct Scratch(PathBuf);

impl Scratch {
    /// # Errors
    /// Returns an error when the directory cannot be created, or when the path holds a comma,
    /// which would split the `-Wl,` argument.
    pub fn create(store: &Path) -> Result<Self> {
        let dir = store.join("tmp");
        fs::create_dir_all(&dir).context(dir.display())?;
        let path = dir.join(format!(
            "link-{}-{}.dep",
            std::process::id(),
            Nanos::now().0
        ));
        if path.to_string_lossy().contains(',') {
            return Err(Error::new("the store path holds a comma"));
        }
        Ok(Self(path))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    #[must_use]
    pub fn flag(&self) -> OsString {
        let mut flag = OsString::from("-Clink-arg=-Wl,-dependency_info,");
        flag.push(&self.0);
        flag
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub struct LinkReport {
    pub inputs: Vec<PathBuf>,
    pub not_found: Vec<PathBuf>,
}

impl LinkReport {
    /// `None` when the bytes are not a complete report: no version record, no output record,
    /// an unknown opcode, or a record without its terminator.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut report = Self {
            inputs: Vec::new(),
            not_found: Vec::new(),
        };
        let (mut versions, mut outputs) = (0, 0);
        let mut rest = bytes;
        while let Some((&opcode, tail)) = rest.split_first() {
            let (text, after) = split_once(tail, b"\0")?;
            rest = after;
            let path = || PathBuf::from(OsString::from_vec(text.to_vec()));
            match opcode {
                VERSION => versions += 1,
                OUTPUT => outputs += 1,
                INPUT if !text.is_empty() => report.inputs.push(path()),
                NOT_FOUND if !text.is_empty() => report.not_found.push(path()),
                _ => return None,
            }
        }
        (versions == 1 && outputs == 1).then_some(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(opcode: u8, text: &str) -> Vec<u8> {
        let mut r = vec![opcode];
        r.extend_from_slice(text.as_bytes());
        r.push(0);
        r
    }

    #[test]
    fn parses_inputs_and_misses_and_rejects_truncation() {
        let mut bytes = record(0x00, "@(#)PROGRAM:ld\n");
        bytes.extend(record(0x10, "/sdk/a.tbd"));
        bytes.extend(record(0x11, "/sdk/b.dylib"));
        bytes.extend(record(0x40, "out"));
        let report = LinkReport::parse(&bytes).unwrap();
        assert_eq!(report.inputs, [PathBuf::from("/sdk/a.tbd")]);
        assert_eq!(report.not_found, [PathBuf::from("/sdk/b.dylib")]);
        assert!(LinkReport::parse(&bytes[..bytes.len() - 1]).is_none());
        assert!(LinkReport::parse(&bytes[..bytes.len() - 5]).is_none());
        let mut unknown = bytes.clone();
        unknown.extend(record(0x20, "x"));
        assert!(LinkReport::parse(&unknown).is_none());
    }
}
