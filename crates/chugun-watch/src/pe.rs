//! The part of a 64-bit PE file that names the libraries that it needs.

use std::fs;
use std::path::Path;

use crate::elf::{short, word};

const PE64: u16 = 0x20b;
const IMPORTS: usize = 1;
const SECTION: usize = 40;
const DESCRIPTOR: usize = 20;

/// Libraries of Windows and of the C runtime. The loader finds each one in the directory of the
/// system or beside rustc before it looks at `PATH`.
const BASE: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "combase.dll",
    "crypt32.dll",
    "dbghelp.dll",
    "gdi32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "kernelbase.dll",
    "msvcp140.dll",
    "msvcrt.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "psapi.dll",
    "rpcrt4.dll",
    "secur32.dll",
    "shell32.dll",
    "ucrtbase.dll",
    "user32.dll",
    "userenv.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "ws2_32.dll",
];

/// rustc has its standard library loaded already.
#[must_use]
pub fn is_base_library(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let of_rustc = name.starts_with("std-") || name.starts_with("rustc_driver-");
    BASE.contains(&name.as_str()) || name.starts_with("api-ms-win-") || of_rustc
}

/// The names of the libraries that the file loads. `None` for another kind of file.
#[must_use]
pub fn needed(file: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(file).ok()?;
    let pe = Pe::of(&bytes)?;
    let table = match pe.imports()? {
        0 => return Some(Vec::new()),
        address => pe.place(address)?,
    };
    let mut names = Vec::new();
    for entry in bytes.get(table..)?.as_chunks::<DESCRIPTOR>().0 {
        match word(entry, 12)? {
            0 => return Some(names),
            name => names.push(pe.text(name)?),
        }
    }
    None
}

struct Pe<'a> {
    bytes: &'a [u8],
    /// The optional header.
    header: usize,
    sections: Vec<Section>,
}

struct Section {
    address: u32,
    length: u32,
    offset: u32,
}

impl<'a> Pe<'a> {
    fn of(bytes: &'a [u8]) -> Option<Self> {
        let start = usize::try_from(word(bytes, 0x3c)?).ok()?;
        if !bytes.starts_with(b"MZ") || !bytes.get(start..)?.starts_with(b"PE\0\0") {
            return None;
        }
        let header = start.checked_add(24)?;
        if short(bytes, header)? != PE64 {
            return None;
        }
        let count = usize::from(short(bytes, start.checked_add(6)?)?);
        let table = header.checked_add(usize::from(short(bytes, start.checked_add(20)?)?))?;
        let entries = bytes
            .get(table..)?
            .as_chunks::<SECTION>()
            .0
            .iter()
            .take(count);
        let sections = entries
            .map(|entry| {
                Some(Section {
                    length: word(entry, 16)?,
                    address: word(entry, 12)?,
                    offset: word(entry, 20)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        (sections.len() == count).then_some(Self {
            bytes,
            header,
            sections,
        })
    }

    /// The address of the import table in memory, or 0 when the file has none.
    fn imports(&self) -> Option<u32> {
        word(self.bytes, self.header.checked_add(112 + IMPORTS * 8)?)
    }

    /// The place in the file of an address in memory.
    fn place(&self, address: u32) -> Option<usize> {
        self.sections.iter().find_map(|section| {
            let within = address.checked_sub(section.address)?;
            let place = section.offset.checked_add(within)?;
            (within < section.length).then(|| usize::try_from(place).ok())?
        })
    }

    fn text(&self, address: u32) -> Option<String> {
        let name = self.bytes.get(self.place(address)?..)?;
        let name = name.split(|b| *b == 0).next()?;
        String::from_utf8(name.to_vec()).ok()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn this_program_needs_only_base_libraries() {
        let needed = needed(&std::env::current_exe().unwrap()).unwrap();
        assert!(
            needed
                .iter()
                .any(|name| name.eq_ignore_ascii_case("kernel32.dll")),
            "{needed:?}"
        );
        assert!(
            needed.iter().all(|name| is_base_library(name)),
            "{needed:?}"
        );
    }
}
