//! The system functions that a dylib can call, from its symbol table.

use std::fs;
use std::path::Path;

/// Functions that `watch.c` watches. Keep the two lists equal.
pub(crate) const WATCHED: &[&str] = &[
    "__NSGetEnviron",
    "__dyld_get_image_name",
    "_access",
    "_clock_gettime",
    "_clock_gettime_nsec_np",
    "_dlsym",
    "_fstatat",
    "_getcwd",
    "_getenv",
    "_gettimeofday",
    "_isatty",
    "_lstat",
    "_mach_absolute_time",
    "_mkdir",
    "_open",
    "_openat",
    "_opendir",
    "_posix_spawnp",
    "_readlink",
    "_realpath$DARWIN_EXTSN",
    "_rename",
    "_stat",
    "_sysctlbyname",
    "_unlink",
];

/// Functions whose answer depends only on their arguments, on memory, on a descriptor that a
/// watched call opened, or on the machine. The random functions seed hash maps: each seed gives
/// a valid result of the macro.
const HARMLESS: &[&str] = &[
    "_CCRandomGenerateBytes",
    "___error",
    "__dyld_get_image_header",
    "__dyld_get_image_vmaddr_slide",
    "__dyld_image_count",
    "__exit",
    "__tlv_atexit",
    "__tlv_bootstrap",
    "_abort",
    "_bzero",
    "_calloc",
    "_close",
    "_closedir",
    "_dirfd",
    "_dispatch_release",
    "_dispatch_semaphore_create",
    "_dispatch_semaphore_signal",
    "_dispatch_semaphore_wait",
    "_exp",
    "_fcntl",
    "_fmod",
    "_free",
    "_fstat",
    "_getentropy",
    "_log",
    "_log10",
    "_log2",
    "_lseek",
    "_malloc",
    "_memchr",
    "_memcmp",
    "_memcpy",
    "_memmove",
    "_memset",
    "_mmap",
    "_mprotect",
    "_munmap",
    "_posix_memalign",
    "_pow",
    "_pread",
    "_read",
    "_readdir",
    "_readdir_r",
    "_realloc",
    "_sched_yield",
    "_sigaltstack",
    "_strerror_r",
    "_strlen",
    "_sysconf",
    "_write",
    "_writev",
    "dyld_stub_binder",
];

const HARMLESS_PREFIXES: &[&str] = &["__Unwind_", "_pthread_"];

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SYMTAB: u32 = 0x2;
const HEADER: usize = 32;
const SYMBOL: usize = 16;
const N_STAB: u8 = 0xe0;
const N_TYPE: u8 = 0x0e;
/// `svc #0x80`, the instruction of a direct system call on arm64.
const SYSTEM_CALL: [u8; 4] = 0xd400_1001_u32.to_le_bytes();

/// The first import of `dylib` that is not known, or why the file cannot be judged. `None`
/// means that the lines of a watch hold each read of the dylib.
#[must_use]
pub fn unknown_import(dylib: &Path) -> Option<String> {
    let Ok(bytes) = fs::read(dylib) else {
        return Some("the file cannot be read".to_owned());
    };
    if bytes.as_chunks::<4>().0.contains(&SYSTEM_CALL) {
        return Some("a direct system call".to_owned());
    }
    let Some(symbols) = Symbols::of(&bytes) else {
        return Some("no symbol table".to_owned());
    };
    // `strip` can remove the names of imports only together with the local names.
    if !symbols.has_local {
        return Some("a stripped symbol table".to_owned());
    }
    symbols.undefined.into_iter().find(|name| {
        !WATCHED.contains(&name.as_str())
            && !HARMLESS.contains(&name.as_str())
            && !HARMLESS_PREFIXES.iter().any(|p| name.starts_with(p))
    })
}

struct Symbols {
    undefined: Vec<String>,
    has_local: bool,
}

impl Symbols {
    fn of(bytes: &[u8]) -> Option<Self> {
        if word(bytes, 0)? != MH_MAGIC_64 {
            return None;
        }
        let (table, count, names) = symbol_table(bytes)?;
        let mut found = Self {
            undefined: Vec::new(),
            has_local: false,
        };
        for i in 0..count {
            let entry = bytes.get(table + i * SYMBOL..)?;
            let entry: &[u8; SYMBOL] = entry.first_chunk()?;
            let [_, _, _, _, kind, ..] = *entry;
            if kind & N_STAB != 0 {
                continue;
            }
            if kind & N_TYPE != 0 {
                found.has_local |= kind & 1 == 0;
                continue;
            }
            let name = bytes.get(names + size(entry, 0)?..)?;
            let name = name.split(|b| *b == 0).next()?;
            found.undefined.push(String::from_utf8(name.to_vec()).ok()?);
        }
        Some(found)
    }
}

/// The offset of the symbols, their count, and the offset of their names.
fn symbol_table(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    let mut at = HEADER;
    for _ in 0..word(bytes, 16)? {
        if word(bytes, at)? == LC_SYMTAB {
            return Some((
                size(bytes, at + 8)?,
                size(bytes, at + 12)?,
                size(bytes, at + 16)?,
            ));
        }
        at = at.checked_add(size(bytes, at + 4)?.max(8))?;
    }
    None
}

fn size(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(word(bytes, at)?).ok()
}

/// The little-endian word at a byte offset of a Mach-O file.
#[must_use]
pub fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::{WATCHED, unknown_import};

    /// A function on the list that the C file does not replace would leave no line.
    #[test]
    fn the_library_replaces_each_watched_function() {
        let source = include_str!("watch.c");
        let replaced: BTreeSet<String> = source
            .lines()
            .filter_map(|l| l.strip_prefix("INTERPOSE(my_"))
            .filter_map(|l| l.split_once(", ")?.1.strip_suffix(");"))
            .map(|name| match name {
                "realpath" => "_realpath$DARWIN_EXTSN".to_owned(),
                name => format!("_{name}"),
            })
            .collect();
        let listed: BTreeSet<String> = WATCHED.iter().map(|n| (*n).to_owned()).collect();
        assert_eq!(replaced, listed);
    }

    #[test]
    fn a_file_that_is_no_dylib_is_not_judged() {
        assert!(unknown_import(Path::new("/nonexistent")).is_some());
        assert!(unknown_import(Path::new(file!())).is_some());
    }
}
