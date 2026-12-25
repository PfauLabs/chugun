//! What a linker writes about the files that it opened.
//!
//! `ld -dependency_info` of macOS writes a version record, one record per input file, one per
//! file that it looked for and did not find, and the output file. Each record is one opcode byte
//! and a NUL-terminated string. `--dependency-file` of a GNU linker is a rule for make, with an
//! empty rule for each input file, and names no file that was not found.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::bytes::split_once;
use chugun_action::error::{Context, Error, Result};
use chugun_action::snapshot::Nanos;
use chugun_store::os;

use crate::link::Linkers;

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

    /// The argument that makes the linker write the report.
    ///
    /// # Errors
    /// Returns an error when this program does not know its own path.
    pub fn flag(&self, linkers: Linkers) -> Result<OsString> {
        let (flag, value) = match linkers {
            Linkers::Ld64 => ("-Clink-arg=-Wl,-dependency_info,", self.0.clone()),
            Linkers::Gnu => ("-Clink-arg=-Wl,--dependency-file=", self.0.clone()),
            Linkers::Msvc => ("-Clinker=", std::env::current_exe()?),
        };
        let mut flag = OsString::from(flag);
        flag.push(value);
        Ok(flag)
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
    #[must_use]
    pub fn parse(bytes: &[u8], linkers: Linkers) -> Option<Self> {
        match linkers {
            Linkers::Ld64 => Self::records(bytes),
            Linkers::Gnu => Self::rules(bytes),
            Linkers::Msvc => serde_json::from_slice(bytes).ok().map(|inputs| Self {
                inputs,
                not_found: Vec::new(),
            }),
        }
    }

    /// `None` when the first rule and the empty rules name other files. A cut file and a path
    /// with a blank or another character that make reads give such a difference.
    fn rules(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?.replace("\\\n", " ");
        let mut rules = text.strip_suffix('\n')?.lines().filter(|l| !l.is_empty());
        let (_, listed) = rules.next()?.split_once(": ")?;
        let listed: BTreeSet<&str> = listed.split_whitespace().collect();
        let alone = rules
            .map(|rule| rule.strip_suffix(':'))
            .collect::<Option<BTreeSet<&str>>>()?;
        let special = |c: char| matches!(c, '\\' | '$' | '#') || c.is_whitespace();
        (listed == alone && !alone.iter().any(|p| p.contains(special))).then(|| Self {
            inputs: listed.into_iter().map(PathBuf::from).collect(),
            not_found: Vec::new(),
        })
    }

    /// `None` when the bytes are not a complete report: no version record, no output record,
    /// an unknown opcode, or a record without its terminator.
    fn records(bytes: &[u8]) -> Option<Self> {
        let mut report = Self {
            inputs: Vec::new(),
            not_found: Vec::new(),
        };
        let (mut versions, mut outputs) = (0, 0);
        let mut rest = bytes;
        while let Some((&opcode, tail)) = rest.split_first() {
            let (text, after) = split_once(tail, b"\0")?;
            rest = after;
            let path = os::bytes_to_os(text.to_vec()).map(PathBuf::from);
            match opcode {
                VERSION => versions += 1,
                OUTPUT => outputs += 1,
                INPUT if !text.is_empty() => report.inputs.push(path?),
                NOT_FOUND if !text.is_empty() => report.not_found.push(path?),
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
        let report = LinkReport::records(&bytes).unwrap();
        assert_eq!(report.inputs, [PathBuf::from("/sdk/a.tbd")]);
        assert_eq!(report.not_found, [PathBuf::from("/sdk/b.dylib")]);
        assert!(LinkReport::records(&bytes[..bytes.len() - 1]).is_none());
        assert!(LinkReport::records(&bytes[..bytes.len() - 5]).is_none());
        let mut unknown = bytes.clone();
        unknown.extend(record(0x20, "x"));
        assert!(LinkReport::records(&unknown).is_none());
    }

    #[test]
    fn a_rule_file_names_each_input_twice() {
        let gnu =
            b"o/main: \\\n  /usr/lib/Scrt1.o \\\n  o/main.o\n\n/usr/lib/Scrt1.o:\n\no/main.o:\n";
        let mold = b"o/main: /usr/lib/Scrt1.o o/main.o\n\n/usr/lib/Scrt1.o:\n\no/main.o:\n";
        for text in [&gnu[..], &mold[..]] {
            let report = LinkReport::rules(text).unwrap();
            let expected = ["/usr/lib/Scrt1.o", "o/main.o"].map(PathBuf::from);
            assert_eq!(report.inputs, expected);
            for end in 0..text.len() {
                assert!(LinkReport::rules(&text[..end]).is_none(), "{end}");
            }
        }
        for path in ["a b.o", "a\\ b.o", "a$$b.o", "a\\#b.o"] {
            let text = format!("out: {path}\n\n{path}:\n");
            assert!(LinkReport::rules(text.as_bytes()).is_none(), "{path}");
        }
    }
}
