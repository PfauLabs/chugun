//! The part of a 64-bit PE file that names the libraries that it needs.

use std::fs;
use std::path::Path;

use crate::elf::{short, word};

const PE64: u16 = 0x20b;
const EXPORTS: usize = 0;
const IMPORTS: usize = 1;
const LATE_IMPORTS: usize = 13;
const EXECUTABLE: u32 = 0x2000_0000;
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
    let libraries = Pe::of(&bytes)?.libraries()?;
    Some(libraries.into_iter().map(|library| library.name).collect())
}

/// The start of the name that rustc gives to the list of the macros in a library.
const MACROS: &[u8] = b"__rustc_proc_macro_decls_";

/// False for a library that rustc loads for another reason, such as the one of Visual Studio that
/// finds the linker. A file that cannot be read counts as a macro.
#[must_use]
pub fn can_hold_macros(file: &Path) -> bool {
    let exports = |bytes: &[u8]| Pe::of(bytes)?.exports(MACROS);
    let answer = fs::read(file).ok().and_then(|bytes| exports(&bytes));
    answer.unwrap_or(true)
}

/// True when each library that a library of Windows needs is a part of Windows, so that nothing
/// calls the system for it out of sight. True also for a file of another system.
#[must_use]
pub fn stands_alone(file: &Path) -> bool {
    let answer = |bytes: &[u8]| {
        let Some(pe) = Pe::of(bytes) else {
            return Some(true);
        };
        let needed = pe.libraries()?;
        let is_base = needed.iter().all(|library| is_base_library(&library.name));
        Some(is_base && pe.table(LATE_IMPORTS)? == 0)
    };
    fs::read(file).ok().and_then(|bytes| answer(&bytes)) == Some(true)
}

/// A function that a library takes from another one.
pub(crate) struct Function {
    pub library: String,
    /// `None` for an import by number.
    pub name: Option<String>,
}

struct Library {
    name: String,
    /// The address in memory of the table of its functions.
    functions: u32,
}

pub(crate) struct Pe<'a> {
    bytes: &'a [u8],
    /// The optional header.
    header: usize,
    sections: Vec<Section>,
}

struct Section {
    address: u32,
    length: u32,
    offset: u32,
    /// The length in memory. The rest of the section in the file is empty.
    used: u32,
    holds_code: bool,
}

impl<'a> Pe<'a> {
    pub(crate) fn of(bytes: &'a [u8]) -> Option<Self> {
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
                    used: word(entry, 8)?,
                    holds_code: word(entry, 36)? & EXECUTABLE != 0,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        (sections.len() == count).then_some(Self {
            bytes,
            header,
            sections,
        })
    }

    /// The address in memory of a table, or 0 when the file has none.
    fn table(&self, number: usize) -> Option<u32> {
        word(self.bytes, self.header.checked_add(112 + number * 8)?)
    }

    /// True when the file gives a name with this start to others.
    fn exports(&self, start: &[u8]) -> Option<bool> {
        let table = match self.table(EXPORTS)? {
            0 => return Some(false),
            address => self.place(address)?,
        };
        let field = |at: usize| word(self.bytes, table.checked_add(at)?);
        let count = usize::try_from(field(24)?).ok()?;
        if count == 0 {
            return Some(false);
        }
        let names = self.bytes.get(self.place(field(32)?)?..)?;
        for name in names.as_chunks::<4>().0.iter().take(count) {
            let name = self.place(u32::from_le_bytes(*name))?;
            if self.bytes.get(name..)?.starts_with(start) {
                return Some(true);
            }
        }
        Some(false)
    }

    fn libraries(&self) -> Option<Vec<Library>> {
        let table = match self.table(IMPORTS)? {
            0 => return Some(Vec::new()),
            address => self.place(address)?,
        };
        let mut found = Vec::new();
        for entry in self.bytes.get(table..)?.as_chunks::<DESCRIPTOR>().0 {
            match word(entry, 12)? {
                0 => return Some(found),
                name => found.push(Library {
                    name: self.text(name)?,
                    functions: word(entry, 0)?,
                }),
            }
        }
        None
    }

    /// Each function of another library that the code can call. `None` when a table cannot be read,
    /// or when the loader binds some functions later.
    pub(crate) fn functions(&self) -> Option<Vec<Function>> {
        if self.table(LATE_IMPORTS)? != 0 {
            return None;
        }
        let mut found = Vec::new();
        for library in self.libraries()? {
            let names = self.bytes.get(self.place(library.functions)?..)?;
            for name in names.as_chunks::<8>().0 {
                let name = u64::from_le_bytes(*name);
                if name == 0 {
                    break;
                }
                let is_number = name >> 63 != 0;
                let name =
                    (!is_number).then(|| self.text(u32::try_from(name).ok()?.checked_add(2)?));
                found.push(Function {
                    library: library.name.clone(),
                    name: name.map_or(Some(None), |name| name.map(Some))?,
                });
            }
        }
        Some(found)
    }

    /// The bytes of each section that holds code.
    pub(crate) fn code(&self) -> Option<impl Iterator<Item = &'a [u8]>> {
        let parts = self.sections.iter().filter(|s| s.holds_code).map(|s| {
            let bytes = self.bytes.get(usize::try_from(s.offset).ok()?..)?;
            bytes.get(..usize::try_from(s.length.min(s.used)).ok()?)
        });
        Some(parts.collect::<Option<Vec<_>>>()?.into_iter())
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
