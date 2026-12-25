//! The system functions that a dylib can call, from its symbol table.

use std::fs;
use std::path::Path;

use crate::elf::{Elf, word};

/// The functions of a system that tell something about an import of a dylib.
pub(crate) struct Functions {
    /// Functions that the library for the system replaces.
    pub watched: &'static [&'static str],
    /// Functions whose answer depends only on their arguments, on memory, on a descriptor that a
    /// watched call opened, or on the machine. The random functions seed hash maps: each seed
    /// gives a valid result of the macro.
    harmless: &'static [&'static str],
    harmless_prefixes: &'static [&'static str],
}

const MACOS: Functions = Functions {
    watched: MACOS_WATCHED,
    harmless: MACOS_HARMLESS,
    harmless_prefixes: &["__Unwind_", "_pthread_"],
};
pub(crate) const LINUX: Functions = Functions {
    watched: LINUX_WATCHED,
    harmless: LINUX_HARMLESS,
    harmless_prefixes: &["_Unwind_", "pthread_", "_ITM_"],
};

/// The names in `macos.c`. Keep the two lists equal.
const MACOS_WATCHED: &[&str] = &[
    "__NSGetEnviron",
    "__dyld_get_image_name",
    "_access",
    "_clock_gettime",
    "_clock_gettime_nsec_np",
    "_connect",
    "_dlsym",
    "_fork",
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
    "_waitpid",
];

const MACOS_HARMLESS: &[&str] = &[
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

/// The names in `linux.c`. Keep the two lists equal.
const LINUX_WATCHED: &[&str] = &[
    "access",
    "clock_gettime",
    "connect",
    "dl_iterate_phdr",
    "fork",
    "fstatat",
    "fstatat64",
    "getcwd",
    "getenv",
    "isatty",
    "lstat",
    "lstat64",
    "mkdir",
    "open",
    "open64",
    "openat",
    "openat64",
    "opendir",
    "posix_spawnp",
    "readlink",
    "realpath",
    "rename",
    "secure_getenv",
    "stat",
    "stat64",
    "statx",
    "syscall",
    "unlink",
    "waitid",
    "waitpid",
];

const LINUX_HARMLESS: &[&str] = &[
    "__cxa_finalize",
    "__cxa_thread_atexit_impl",
    "__errno_location",
    "__fxstat64",
    "__gmon_start__",
    "__stack_chk_fail",
    "__tls_get_addr",
    "__xpg_strerror_r",
    "_exit",
    "abort",
    "bcmp",
    "calloc",
    "close",
    "closedir",
    "dirfd",
    "exp",
    "fcntl",
    "fcntl64",
    "fmod",
    "free",
    "fstat",
    "fstat64",
    "getauxval",
    "getrandom",
    "gettid",
    "log",
    "log10",
    "log2",
    "lseek",
    "lseek64",
    "malloc",
    "memchr",
    "memcmp",
    "memcpy",
    "memmove",
    "memrchr",
    "memset",
    "mmap",
    "mmap64",
    "mprotect",
    "munmap",
    "poll",
    "posix_memalign",
    "pow",
    "pread",
    "pread64",
    "read",
    "readdir",
    "readdir64",
    "readdir64_r",
    "realloc",
    "sched_yield",
    "sigaltstack",
    "strlen",
    "sysconf",
    "write",
    "writev",
];

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SYMTAB: u32 = 0x2;
const HEADER: usize = 32;
const SYMBOL: usize = 16;
const N_STAB: u8 = 0xe0;
const N_TYPE: u8 = 0x0e;
/// `svc #0x80`, the instruction of a direct system call of macOS on arm64.
const SYSTEM_CALL: [u8; 4] = 0xd400_1001_u32.to_le_bytes();

/// The first import of `dylib` that is not known, or why the file cannot be judged. `None`
/// means that the lines of a watch hold each read of the dylib.
#[must_use]
pub fn unknown_import(dylib: &Path) -> Option<String> {
    let Ok(bytes) = fs::read(dylib) else {
        return Some("the file cannot be read".to_owned());
    };
    let judged = match Elf::of(&bytes) {
        Some(elf) => elf_imports(&elf).map(|imports| (LINUX, imports)),
        None => mach_o_imports(&bytes).map(|imports| (MACOS, imports)),
    };
    match judged {
        Ok((functions, imports)) => imports.into_iter().find(|name| !functions.know(name)),
        Err(why) => Some(why.to_owned()),
    }
}

impl Functions {
    fn know(&self, name: &str) -> bool {
        self.watched.contains(&name)
            || self.harmless.contains(&name)
            || self.harmless_prefixes.iter().any(|p| name.starts_with(p))
    }
}

fn elf_imports(elf: &Elf<'_>) -> Result<Vec<String>, &'static str> {
    if elf.code().any(calls_the_kernel) {
        return Err("a direct system call");
    }
    elf.imports().ok_or("no symbol table")
}

fn mach_o_imports(bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    if bytes.as_chunks::<4>().0.contains(&SYSTEM_CALL) {
        return Err("a direct system call");
    }
    let symbols = Symbols::of(bytes).ok_or("no symbol table")?;
    // `strip` can remove the names of imports only together with the local names.
    if !symbols.has_local {
        return Err("a stripped symbol table");
    }
    Ok(symbols.undefined)
}

/// True when the instructions make a system call without the C library.
#[cfg(not(target_arch = "x86_64"))]
fn calls_the_kernel(code: &[u8]) -> bool {
    /// `svc #0`.
    const CALL: [u8; 4] = 0xd400_0001_u32.to_le_bytes();
    code.as_chunks::<4>().0.contains(&CALL)
}

/// The two bytes of `syscall` are often a part of another instruction, so this decodes the code.
/// Bytes that are no instruction count as a call.
#[cfg(target_arch = "x86_64")]
fn calls_the_kernel(code: &[u8]) -> bool {
    use iced_x86::{Code, Decoder, DecoderOptions, Mnemonic};
    let calls = [Mnemonic::Syscall, Mnemonic::Sysenter, Mnemonic::Int];
    Decoder::new(64, code, DecoderOptions::NONE)
        .iter()
        .any(|i| i.code() == Code::INVALID || calls.contains(&i.mnemonic()))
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::{LINUX, MACOS, unknown_import};

    fn listed(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    /// A function on the list that the C file does not replace would leave no line.
    #[test]
    fn the_library_of_macos_replaces_each_watched_function() {
        let replaced: BTreeSet<String> = include_str!("macos.c")
            .lines()
            .filter_map(|l| l.strip_prefix("INTERPOSE(my_"))
            .filter_map(|l| l.split_once(", ")?.1.strip_suffix(");"))
            .map(|name| match name {
                "realpath" => "_realpath$DARWIN_EXTSN".to_owned(),
                name => format!("_{name}"),
            })
            .collect();
        assert_eq!(replaced, listed(MACOS.watched));
    }

    #[test]
    fn the_library_of_linux_replaces_each_watched_function() {
        let source = include_str!("linux.c");
        // A function that the library exports starts its line and passes the call on.
        let replaced: BTreeSet<String> = source
            .lines()
            .filter(|l| !l.starts_with(['#', ' ', '/', '_']) && !l.starts_with("static"))
            .filter_map(|l| l.split_once('(')?.0.rsplit([' ', '*']).next())
            .map(|name| match name {
                "extended" => "statx",
                "numbered" => "syscall",
                name => name,
            })
            .map(str::to_owned)
            .collect();
        for name in &replaced {
            let passes_on = [
                format!("return NEXT({name})("),
                format!("return NEXT_SINCE({name}, "),
            ];
            assert!(passes_on.iter().any(|call| source.contains(call)), "{name}");
        }
        assert_eq!(replaced, listed(LINUX.watched));
    }

    /// `ld -u` leaves a name that no code uses, as mold does for functions that it removed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_without_a_caller_is_no_import() {
        let dir = tempfile::tempdir().unwrap();
        let first = |source: &str| {
            let (c, so) = (dir.path().join("m.c"), dir.path().join("m.so"));
            std::fs::write(&c, format!("int socket(void);\n{source}\n")).unwrap();
            let mut cc = std::process::Command::new("cc");
            cc.args(["-shared", "-fPIC", "-fuse-ld=bfd", "-Wl,-u,socket", "-o"]);
            assert!(cc.arg(&so).arg(&c).status().unwrap().success());
            let bytes = std::fs::read(&so).unwrap();
            assert!(bytes.windows(7).any(|w| w == b"socket\0"));
            unknown_import(&so)
        };
        assert_eq!(first("int one(void) { return 1; }"), None);
        let socket = Some("socket".to_owned());
        assert_eq!(first("int call(void) { return socket(); }"), socket);
        assert_eq!(first("int (*pointer)(void) = socket;"), socket);
    }

    #[test]
    fn a_file_that_is_no_dylib_is_not_judged() {
        assert!(unknown_import(Path::new("/nonexistent")).is_some());
        assert!(unknown_import(Path::new(file!())).is_some());
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn only_a_whole_instruction_is_a_system_call() {
        use super::calls_the_kernel;
        assert!(calls_the_kernel(&[0x90, 0x0f, 0x05, 0xc3]));
        // mov eax, 0x050f
        assert!(!calls_the_kernel(&[0xb8, 0x0f, 0x05, 0, 0, 0xc3]));
        assert!(calls_the_kernel(&[0x06]), "no instruction of 64-bit code");
    }
}
