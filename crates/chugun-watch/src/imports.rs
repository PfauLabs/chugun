//! The system functions that a dylib can call, from its symbol table.

use std::fs;
use std::path::Path;

use crate::elf::{Elf, word};
use crate::pe::Pe;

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
    harmless_prefixes: &[
        "__Unwind_",
        "_posix_spawn_file_actions_",
        "_posix_spawnattr_",
        "_pthread_",
    ],
};
pub(crate) const LINUX: Functions = Functions {
    watched: LINUX_WATCHED,
    harmless: LINUX_HARMLESS,
    harmless_prefixes: &[
        "_ITM_",
        "_Unwind_",
        "posix_spawn_file_actions_",
        "posix_spawnattr_",
        "pthread_",
    ],
};

pub(crate) const WINDOWS: Functions = Functions {
    watched: WINDOWS_WATCHED,
    harmless: WINDOWS_HARMLESS,
    harmless_prefixes: &["__CxxFrameHandler", "__std_"],
};

/// The names in `macos.c`. Keep the two lists equal.
const MACOS_WATCHED: &[&str] = &[
    "__NSGetEnviron",
    "__dyld_get_image_name",
    "_access",
    "_chdir",
    "_chroot",
    "_clock_gettime",
    "_clock_gettime_nsec_np",
    "_connect",
    "_dlsym",
    "_dup2",
    "_execvp",
    "_fork",
    "_fstatat",
    "_getcwd",
    "_getenv",
    "_gettimeofday",
    "_ioctl",
    "_isatty",
    "_kill",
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
    "_setgid",
    "_setgroups",
    "_setpgid",
    "_setsid",
    "_setuid",
    "_signal",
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
    "_pipe",
    "_poll",
    "_posix_memalign",
    "_pow",
    "_pread",
    "_read",
    "_readdir",
    "_readdir_r",
    "_realloc",
    "_sched_yield",
    "_sigaddset",
    "_sigaltstack",
    "_sigemptyset",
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
    "chdir",
    "chroot",
    "clock_gettime",
    "connect",
    "dl_iterate_phdr",
    "dup2",
    "execvp",
    "fork",
    "fstatat",
    "fstatat64",
    "getcwd",
    "getenv",
    "getpid",
    "ioctl",
    "isatty",
    "kill",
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
    "setgid",
    "setgroups",
    "setpgid",
    "setsid",
    "setuid",
    "signal",
    "stat",
    "stat64",
    "statx",
    "syscall",
    "unlink",
    "waitid",
    "waitpid",
];

/// The standard library calls `pidfd_spawnp` only after `pidfd_open`, which is an effect.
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
    "gnu_get_libc_version",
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
    "pidfd_getpid",
    "pidfd_spawnp",
    "pipe2",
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
    "recv",
    "recvmsg",
    "sched_yield",
    "sendmsg",
    "sigaddset",
    "sigaltstack",
    "sigemptyset",
    "socketpair",
    "strlen",
    "sysconf",
    "write",
    "writev",
];

/// `debugger.rs` says what a call means. Each one without a meaning there is an effect.
const WINDOWS_WATCHED: &[&str] = &[
    "CopyFileExW",
    "CreateDirectoryW",
    "CreateFileA",
    "CreateFileW",
    "CreateHardLinkW",
    "CreateProcessW",
    "CreateSymbolicLinkW",
    "DeleteFileW",
    "FindFirstFileExW",
    "GetAddrInfoW",
    "GetCommandLineW",
    "GetConsoleMode",
    "GetCurrentDirectoryW",
    "GetEnvironmentStringsW",
    "GetEnvironmentVariableA",
    "GetEnvironmentVariableW",
    "GetFileAttributesA",
    "GetFileAttributesExW",
    "GetFileAttributesW",
    "GetFinalPathNameByHandleW",
    "GetFullPathNameW",
    "GetLocalTime",
    "GetLogicalDrives",
    "GetModuleFileNameW",
    "GetProcAddress",
    "GetSystemTime",
    "GetSystemTimeAsFileTime",
    "GetSystemTimePreciseAsFileTime",
    "GetTempPathW",
    "GetTickCount",
    "GetTickCount64",
    "LoadLibraryA",
    "LoadLibraryExW",
    "LoadLibraryW",
    "MoveFileExW",
    "NtCreateFile",
    "NtOpenFile",
    "QueryDosDeviceW",
    "QueryPerformanceCounter",
    "RemoveDirectoryW",
    "SetCurrentDirectoryW",
    "SetEnvironmentVariableW",
    "SetFileAttributesW",
    "WSASocketW",
    "connect",
    "getaddrinfo",
    "getenv",
    "socket",
    // `connect` and `socket`, as the library for the linker names them.
    "ws2_32.dll#4",
    "ws2_32.dll#23",
];

const WINDOWS_HARMLESS: &[&str] = &[
    "AcquireSRWLockExclusive",
    "AcquireSRWLockShared",
    "AddVectoredExceptionHandler",
    "CancelIo",
    "CloseHandle",
    "CompareStringOrdinal",
    "CreateEventW",
    "CreateMutexA",
    "CreateThread",
    "DeleteCriticalSection",
    "DisableThreadLibraryCalls",
    "DuplicateHandle",
    "EnterCriticalSection",
    "ExitProcess",
    "FindClose",
    "FindNextFileW",
    "FlsAlloc",
    "FlsFree",
    "FlsGetValue",
    "FlsSetValue",
    "FlushFileBuffers",
    "FormatMessageW",
    "FreeEnvironmentStringsW",
    "GetConsoleOutputCP",
    "GetCurrentProcess",
    "GetCurrentProcessId",
    "GetCurrentThread",
    "GetCurrentThreadId",
    "GetExitCodeProcess",
    "GetFileInformationByHandle",
    "GetFileInformationByHandleEx",
    "GetFileSizeEx",
    "GetFileType",
    "GetLastError",
    "GetModuleHandleA",
    "GetModuleHandleExW",
    "GetModuleHandleW",
    "GetOverlappedResult",
    "GetProcessHeap",
    "GetStdHandle",
    "GetSystemDirectoryW",
    "GetSystemInfo",
    "GetWindowsDirectoryW",
    "HeapAlloc",
    "HeapFree",
    "HeapReAlloc",
    "HeapSize",
    "InitializeCriticalSection",
    "InitializeSListHead",
    "IsProcessorFeaturePresent",
    "IsThreadAFiber",
    "LeaveCriticalSection",
    "LocalFree",
    "MultiByteToWideChar",
    "NtCreateNamedPipeFile",
    "NtQueryVolumeInformationFile",
    "NtReadFile",
    "NtWriteFile",
    "ProcessPrng",
    "QueryPerformanceFrequency",
    "RaiseException",
    "ReadFile",
    "ReadFileEx",
    "ReleaseMutex",
    "ReleaseSRWLockExclusive",
    "ReleaseSRWLockShared",
    "RtlCaptureContext",
    "RtlLookupFunctionEntry",
    "RtlNtStatusToDosError",
    "RtlPcToFileHeader",
    "RtlUnwind",
    "RtlUnwindEx",
    "RtlVirtualUnwind",
    "SetFileInformationByHandle",
    "SetFilePointerEx",
    "SetFileTime",
    "SetLastError",
    "SetThreadStackGuarantee",
    "Sleep",
    "SleepConditionVariableSRW",
    "SleepEx",
    "SwitchToThread",
    "TlsAlloc",
    "TlsFree",
    "TlsGetValue",
    "TlsSetValue",
    "TryAcquireSRWLockExclusive",
    "TryAcquireSRWLockShared",
    "WaitForMultipleObjects",
    "WaitForSingleObject",
    "WaitForSingleObjectEx",
    "WaitOnAddress",
    "WakeAllConditionVariable",
    "WakeByAddressAll",
    "WakeByAddressSingle",
    "WakeConditionVariable",
    "WideCharToMultiByte",
    "WriteConsoleW",
    "WriteFile",
    "WriteFileEx",
    "_CxxThrowException",
    "__C_specific_handler",
    "_cexit",
    "_configure_narrow_argv",
    "_crt_atexit",
    "_dclass",
    "_execute_onexit_table",
    "_fdclass",
    "_initialize_narrow_environment",
    "_initialize_onexit_table",
    "_initterm",
    "_initterm_e",
    "_register_onexit_function",
    "_seh_filter_dll",
    "calloc",
    "exp",
    "exp2",
    "fabs",
    "floor",
    "fmod",
    "free",
    "log",
    "log10",
    "log2",
    "lstrlenW",
    "malloc",
    "memchr",
    "memcmp",
    "memcpy",
    "memmove",
    "memset",
    "pow",
    "powf",
    "realloc",
    "strlen",
    "trunc",
    "wcslen",
];

/// The list of all variables on Linux. A macro reads it without a call, and a macro that starts a
/// program passes it on.
const VARIABLES: &[&str] = &["__environ", "_environ", "environ"];

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SYMTAB: u32 = 0x2;
const HEADER: usize = 32;
const SYMBOL: usize = 16;
const N_STAB: u8 = 0xe0;
const N_TYPE: u8 = 0x0e;
/// `svc #0x80`, the instruction of a direct system call of macOS on arm64.
const SYSTEM_CALL: [u8; 4] = 0xd400_1001_u32.to_le_bytes();

/// The first import of `dylib` that is not known, or why the file cannot be judged. `None`
/// means that the lines of a watch hold each read of the dylib. `lists_variables` tells whether the
/// macro itself can read the list of all variables.
#[must_use]
pub fn unknown_import(dylib: &Path, lists_variables: impl FnOnce() -> bool) -> Option<String> {
    let Ok(bytes) = fs::read(dylib) else {
        return Some("the file cannot be read".to_owned());
    };
    let judged = if let Some(elf) = Elf::of(&bytes) {
        elf_imports(&elf).map(|imports| (LINUX, imports))
    } else if let Some(pe) = Pe::of(&bytes) {
        pe_imports(&pe).map(|imports| (WINDOWS, imports))
    } else {
        mach_o_imports(&bytes).map(|imports| (MACOS, imports))
    };
    match judged {
        Ok((functions, imports)) => {
            let (variables, others): (Vec<_>, Vec<_>) = imports
                .into_iter()
                .partition(|name| VARIABLES.contains(&name.as_str()));
            let unknown = others.into_iter().find(|name| !functions.know(name));
            unknown.or_else(|| variables.into_iter().next().filter(|_| lists_variables()))
        }
        Err(why) => Some(why.to_owned()),
    }
}

impl Functions {
    fn know(&self, name: &str) -> bool {
        self.watched.contains(&name) || self.is_harmless(name)
    }

    pub(crate) fn is_harmless(&self, name: &str) -> bool {
        self.harmless.contains(&name) || self.harmless_prefixes.iter().any(|p| name.starts_with(p))
    }
}

fn elf_imports(elf: &Elf<'_>) -> Result<Vec<String>, &'static str> {
    if elf.code().any(calls_the_kernel) {
        return Err("a direct system call");
    }
    elf.imports().ok_or("no symbol table")
}

fn pe_imports(pe: &Pe<'_>) -> Result<Vec<String>, &'static str> {
    if pe.code().ok_or("no sections")?.any(leaves_the_libraries) {
        return Err("a direct system call");
    }
    let functions = pe.functions().ok_or("no import table")?;
    let named = functions.into_iter().map(|function| {
        let name = function.name.ok_or("an import by number")?;
        if crate::pe::is_base_library(&function.library) {
            Ok(name)
        } else {
            Err("a function of another library")
        }
    });
    named.collect()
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

/// True when code of Windows makes a system call itself, or reads the block of the process that
/// holds its variables. `int 0x29` ends the process.
#[cfg(not(target_arch = "x86_64"))]
fn leaves_the_libraries(_code: &[u8]) -> bool {
    true
}

#[cfg(target_arch = "x86_64")]
fn leaves_the_libraries(code: &[u8]) -> bool {
    use iced_x86::{Code, Decoder, DecoderOptions, Mnemonic, Register};
    const FAIL_FAST: u8 = 0x29;
    const PROCESS_BLOCK: u64 = 0x60;
    Decoder::new(64, code, DecoderOptions::NONE)
        .iter()
        .any(|i| match i.mnemonic() {
            _ if i.code() == Code::INVALID => true,
            Mnemonic::Syscall | Mnemonic::Sysenter => true,
            Mnemonic::Int => i.immediate8() != FAIL_FAST,
            _ => {
                i.segment_prefix() == Register::GS
                    && i.memory_base() == Register::None
                    && i.memory_displacement64() == PROCESS_BLOCK
            }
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
            unknown_import(&so, || true)
        };
        assert_eq!(first("int one(void) { return 1; }"), None);
        let socket = Some("socket".to_owned());
        assert_eq!(first("int call(void) { return socket(); }"), socket);
        assert_eq!(first("int (*pointer)(void) = socket;"), socket);
    }

    #[test]
    fn a_file_that_is_no_dylib_is_not_judged() {
        assert!(unknown_import(Path::new("/nonexistent"), || false).is_some());
        assert!(unknown_import(Path::new(file!()), || false).is_some());
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn code_of_windows_that_reads_the_block_of_the_process_is_found() {
        use super::leaves_the_libraries as leaves;
        // mov rax, gs:[0x60]
        assert!(leaves(&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x60, 0, 0, 0]));
        // mov rax, gs:[0x58], the local values of a thread
        assert!(!leaves(&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0, 0, 0]));
        assert!(leaves(&[0x0f, 0x05]), "syscall");
        assert!(leaves(&[0xcd, 0x2e]), "int 0x2e");
        assert!(!leaves(&[0xcd, 0x29, 0xcc]), "int 0x29 and int3");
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
