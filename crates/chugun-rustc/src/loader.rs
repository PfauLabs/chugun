//! Which dynamic libraries can make the loader read its fallback search path.

use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use chugun_watch::{elf, pe, word};

const MH_MAGIC_64: u32 = 0xfeed_facf;
const HEADER: usize = 32;
const LC_REQ_DYLD: u32 = 0x8000_0000;
const DEPENDENCY_COMMANDS: [u32; 5] = [
    0xc,
    0x18 | LC_REQ_DYLD,
    0x1f | LC_REQ_DYLD,
    0x20,
    0x23 | LC_REQ_DYLD,
];
const SHARED_CACHE: [&str; 2] = ["/usr/lib/", "/System/Library/"];
const MAX_COMMANDS: u32 = 1 << 20;

/// The variable whose directories the loader searches for a library that it does not find by
/// another way.
pub const SEARCH_PATH: &str = if cfg!(target_os = "macos") {
    "DYLD_FALLBACK_LIBRARY_PATH"
} else if cfg!(windows) {
    "PATH"
} else {
    "LD_LIBRARY_PATH"
};

/// Lists that name nothing when they are empty. Other variables of dyld act also with an empty
/// value: `DYLD_PRINT_LIBRARIES` prints into the diagnostics of rustc.
const LISTS: [&str; 4] = [
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
];

/// True when the variable can change which code the loader puts into rustc, or what the loader
/// prints. The key does not hold such a change.
#[must_use]
pub fn is_override(name: &OsStr, value: &OsStr) -> bool {
    let dyld = cfg!(target_os = "macos")
        && name != SEARCH_PATH
        && name.as_encoded_bytes().starts_with(b"DYLD_");
    (dyld || name == "LD_PRELOAD") && !(value.is_empty() && LISTS.iter().any(|list| name == *list))
}

/// True unless the loader finds each dependency of the file without `SEARCH_PATH`: a 64-bit
/// Mach-O whose dependencies all have a path in the dyld shared cache, or an ELF or PE file that
/// needs only libraries that the system has or that rustc itself has loaded. A file that chugun cannot read as one of these
/// can reach the search path.
#[must_use]
pub fn reaches_search_path(dylib: &Path) -> bool {
    if let Some((count, bytes)) = commands(dylib) {
        return reaches(count, &bytes);
    }
    if let Some(needed) = pe::needed(dylib) {
        return !needed.iter().all(|name| pe::is_base_library(name));
    }
    elf::needed(dylib).is_none_or(|needed| !needed.iter().all(|name| elf::is_base_library(name)))
}

fn commands(dylib: &Path) -> Option<(u32, Vec<u8>)> {
    let mut file = File::open(dylib).ok()?;
    let mut header = [0_u8; HEADER];
    file.read_exact(&mut header).ok()?;
    if word(&header, 0)? != MH_MAGIC_64 {
        return None;
    }
    let size = word(&header, 20)?;
    if size > MAX_COMMANDS {
        return None;
    }
    let mut bytes = vec![0_u8; usize::try_from(size).ok()?];
    file.read_exact(&mut bytes).ok()?;
    Some((word(&header, 16)?, bytes))
}

fn reaches(count: u32, bytes: &[u8]) -> bool {
    let mut at = 0_usize;
    for _ in 0..count {
        let (Some(cmd), Some(size)) = (word(bytes, at), word(bytes, at + 4)) else {
            return true;
        };
        let Ok(size) = usize::try_from(size) else {
            return true;
        };
        let Some(command) = bytes.get(at..at.saturating_add(size)).filter(|_| size >= 8) else {
            return true;
        };
        if DEPENDENCY_COMMANDS.contains(&cmd) && !in_shared_cache(command) {
            return true;
        }
        at += size;
    }
    false
}

fn in_shared_cache(command: &[u8]) -> bool {
    let Some(offset) = word(command, 8).and_then(|o| usize::try_from(o).ok()) else {
        return false;
    };
    let Some(name) = command.get(offset..) else {
        return false;
    };
    let name = name.split(|b| *b == 0).next().unwrap_or_default();
    std::str::from_utf8(name)
        .is_ok_and(|n| !n.contains("/../") && SHARED_CACHE.iter().any(|p| n.starts_with(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency(cmd: u32, name: &str) -> Vec<u8> {
        let mut c = Vec::new();
        let size = (24 + name.len() + 1).next_multiple_of(8);
        c.extend_from_slice(&cmd.to_le_bytes());
        c.extend_from_slice(&u32::try_from(size).unwrap_or(0).to_le_bytes());
        c.extend_from_slice(&24_u32.to_le_bytes());
        c.extend_from_slice(&[0; 12]);
        c.extend_from_slice(name.as_bytes());
        c.resize(size, 0);
        c
    }

    fn reaches_with(list: &[Vec<u8>]) -> bool {
        reaches(u32::try_from(list.len()).unwrap_or(0), &list.concat())
    }

    #[test]
    fn only_dependencies_in_the_shared_cache_keep_the_loader_off_the_fallback_path() {
        let system = dependency(0xc, "/usr/lib/libSystem.B.dylib");
        let rpath = dependency(0xc, "@rpath/libstd.dylib");
        let brew = dependency(0x18 | LC_REQ_DYLD, "/opt/homebrew/lib/libz.dylib");
        let escape = dependency(0xc, "/usr/lib/../../tmp/x.dylib");
        let rpath_entry = dependency(0x1c | LC_REQ_DYLD, "@loader_path");
        for (list, reach) in [
            (vec![system.clone()], false),
            (vec![system.clone(), rpath_entry], false),
            (vec![system.clone(), rpath], true),
            (vec![brew, system.clone()], true),
            (vec![escape], true),
        ] {
            assert_eq!(reaches_with(&list), reach);
        }
        let mut cut = system;
        cut.truncate(cut.len() - 9);
        assert!(reaches_with(&[cut]));
    }

    #[test]
    fn a_file_that_is_not_a_mach_o_reaches_the_fallback_path() {
        assert!(reaches_search_path(Path::new("/nonexistent/lib.dylib")));
        assert!(reaches_search_path(Path::new(file!())));
    }

    #[test]
    fn an_empty_list_of_the_loader_overrides_nothing() {
        let on_macos = cfg!(target_os = "macos");
        for (name, value, expected) in [
            ("LD_PRELOAD", "", false),
            ("LD_PRELOAD", "/x.so", true),
            ("DYLD_INSERT_LIBRARIES", "", false),
            ("DYLD_INSERT_LIBRARIES", "/x.dylib", on_macos),
            ("DYLD_LIBRARY_PATH", "", false),
            ("DYLD_LIBRARY_PATH", "/x", on_macos),
            ("DYLD_PRINT_LIBRARIES", "", on_macos),
            (SEARCH_PATH, "/x", false),
            ("HOME", "/x", false),
        ] {
            let overrides = is_override(OsStr::new(name), OsStr::new(value));
            assert_eq!(overrides, expected, "{name}={value}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_the_base_libraries_keep_the_loader_of_linux_off_the_search_path() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).display().to_string();
        std::fs::write(at("ping.c"), "int ping(void) { return 1; }\n").unwrap();
        std::fs::write(
            at("pong.c"),
            "int ping(void); int pong(void) { return ping(); }\n",
        )
        .unwrap();
        let shared = |out: &str, from: &[String]| {
            let mut cc = std::process::Command::new("cc");
            cc.args(["-shared", "-fPIC", "-o", &at(out)]).args(from);
            assert!(cc.status().unwrap().success());
        };
        shared("libping.so", &[at("ping.c")]);
        shared("libpong.so", &[at("pong.c"), at("libping.so")]);
        assert!(!reaches_search_path(&dir.path().join("libping.so")));
        assert!(reaches_search_path(&dir.path().join("libpong.so")));
    }
}
