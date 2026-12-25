//! The parts of a 64-bit little-endian ELF file that say what it needs from other files.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const MAGIC: &[u8] = b"\x7fELF\x02\x01";
const SECTION: usize = 64;
const SHT_RELA: u32 = 4;
const SHT_DYNAMIC: u32 = 6;
const SHT_REL: u32 = 9;
const SHT_DYNSYM: u32 = 11;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const DT_NEEDED: u64 = 1;
const DYNAMIC_ENTRY: usize = 16;
const SYMBOL: usize = 24;
const RELOCATION: usize = 24;

/// Libraries of the C library and of the compiler. Each process of rustc has them already, so
/// the loader searches no directory for them.
const BASE: &[&str] = &[
    "libc.so.6",
    "libdl.so.2",
    "libgcc_s.so.1",
    "libm.so.6",
    "libpthread.so.0",
    "librt.so.1",
];

#[must_use]
pub fn is_base_library(name: &str) -> bool {
    BASE.contains(&name) || name.starts_with("ld-linux")
}

/// The names of the libraries that the file loads. `None` for another kind of file.
#[must_use]
pub fn needed(file: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(file).ok()?;
    let elf = Elf::of(&bytes)?;
    let Some(dynamic) = elf.section(SHT_DYNAMIC) else {
        return Some(Vec::new());
    };
    let entries = elf.data(dynamic)?.as_chunks::<DYNAMIC_ENTRY>().0;
    entries
        .iter()
        .filter(|entry| long(*entry, 0) == Some(DT_NEEDED))
        .map(|entry| elf.name(dynamic, long(entry, 8)?))
        .collect()
}

pub(crate) struct Elf<'a> {
    bytes: &'a [u8],
    sections: Vec<Section>,
}

struct Section {
    kind: u32,
    flags: u64,
    offset: usize,
    size: usize,
    /// The index of the section that holds the names.
    link: usize,
}

impl<'a> Elf<'a> {
    pub(crate) fn of(bytes: &'a [u8]) -> Option<Self> {
        if !bytes.starts_with(MAGIC) {
            return None;
        }
        let table = size(long(bytes, 0x28)?)?;
        let count = usize::from(short(bytes, 0x3c)?);
        if table == 0 || usize::from(short(bytes, 0x3a)?) != SECTION {
            return None;
        }
        let sections = (0..count)
            .map(|i| Section::of(bytes.get(table.checked_add(i * SECTION)?..)?))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { bytes, sections })
    }

    /// The names that the code of the file can reach in other files. `None` without a table of them.
    ///
    /// The mold linker also leaves the names of functions whose callers it removed. The loader
    /// writes an address only where a relocation says so, so a name without one has no caller.
    pub(crate) fn imports(&self) -> Option<Vec<String>> {
        let table = self.section(SHT_DYNSYM)?;
        let bound = self.bound()?;
        let entries = self.data(table)?.as_chunks::<SYMBOL>().0;
        entries
            .iter()
            .zip(0u32..)
            .filter(|(entry, at)| short(*entry, 6) == Some(0) && bound.contains(at))
            .map(|(entry, _)| self.name(table, u64::from(word(entry, 0)?)))
            .collect()
    }

    /// The symbols that the loader binds. Symbol 0 stands for none. `None` when the loader reads no
    /// relocations, or some of a kind that a 64-bit system does not use.
    fn bound(&self) -> Option<BTreeSet<u32>> {
        let is_loaded = |s: &&Section| s.flags & SHF_ALLOC != 0;
        let mut tables = Vec::new();
        for section in self.sections.iter().filter(is_loaded) {
            match section.kind {
                SHT_REL => return None,
                SHT_RELA => tables.push(self.data(section)?.as_chunks::<RELOCATION>().0),
                _ => {}
            }
        }
        if tables.is_empty() {
            return None;
        }
        let entries = tables.into_iter().flatten();
        let mut bound: BTreeSet<u32> = entries
            .map(|entry| word(entry, 12))
            .collect::<Option<_>>()?;
        bound.remove(&0);
        Some(bound)
    }

    /// The bytes of each section with instructions.
    pub(crate) fn code(&self) -> impl Iterator<Item = &'a [u8]> {
        self.sections
            .iter()
            .filter(|s| s.flags & SHF_EXECINSTR != 0)
            .filter_map(|s| self.data(s))
    }

    fn section(&self, kind: u32) -> Option<&Section> {
        self.sections.iter().find(|s| s.kind == kind)
    }

    fn data(&self, section: &Section) -> Option<&'a [u8]> {
        self.bytes
            .get(section.offset..section.offset.checked_add(section.size)?)
    }

    fn name(&self, section: &Section, at: u64) -> Option<String> {
        let names = self.data(self.sections.get(section.link)?)?;
        let name = names.get(size(at)?..)?.split(|b| *b == 0).next()?;
        String::from_utf8(name.to_vec()).ok()
    }
}

impl Section {
    fn of(header: &[u8]) -> Option<Self> {
        Some(Self {
            kind: word(header, 4)?,
            flags: long(header, 8)?,
            offset: size(long(header, 24)?)?,
            size: size(long(header, 32)?)?,
            link: usize::try_from(word(header, 40)?).ok()?,
        })
    }
}

fn size(value: u64) -> Option<usize> {
    usize::try_from(value).ok()
}

fn long(bytes: &[u8], at: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(slice.try_into().ok()?))
}

pub(crate) fn short(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(slice.try_into().ok()?))
}

/// The little-endian word at a byte offset.
#[must_use]
pub fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_kind_of_file_has_no_answer() {
        assert!(needed(Path::new("/nonexistent")).is_none());
        assert!(needed(Path::new(file!())).is_none());
        assert!(Elf::of(MAGIC).is_none(), "a cut header");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_test_needs_the_c_library() {
        let names = needed(&std::env::current_exe().unwrap()).unwrap();
        assert!(names.iter().any(|n| n == "libc.so.6"), "{names:?}");
        assert!(names.iter().all(|n| is_base_library(n)), "{names:?}");
    }
}
