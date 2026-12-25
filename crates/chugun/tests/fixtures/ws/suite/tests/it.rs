use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use hidden::Source;

struct Counting;
static SEEN: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 777 {
            SEEN.store(777 + hidden::HIDDEN as usize, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn pass_simple() {
    assert_eq!(1 + 1, 2);
}

#[test]
fn fail_simple() {
    assert_eq!(1 + 1, 3);
}

#[test]
fn sleeps() {
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

#[test]
fn kind_vtable() {
    assert_eq!(hidden::boxed().value(), 1);
}

#[test]
fn kind_fn_pointer_in_static() {
    assert_eq!(hidden::REGISTRY.iter().map(|f| f()).sum::<u32>(), 1);
}

#[test]
fn kind_allocator_counter() {
    let block = std::hint::black_box(Box::new([0u8; 777]));
    assert_eq!(SEEN.load(Ordering::Relaxed), 778);
    drop(block);
}

#[test]
fn kind_build_script_constant() {
    assert_eq!(suite::NATIVE, 1);
}

#[test]
fn kind_fixture_file() {
    let text = fs::read_to_string(manifest().join("data/value.txt")).unwrap();
    assert_eq!(text.trim(), "1");
}

#[test]
fn kind_env_read() {
    assert_eq!(std::env::var("CHUGUN_FIXTURE_FLAG").unwrap_or_default(), "");
}

#[test]
fn kind_exec_sibling_binary() {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_helper")).status();
    assert!(status.map_or(true, |s| s.success()));
}

#[test]
fn o9_child_helper_skips_strict_part_when_it_fails() {
    let ok = std::process::Command::new(env!("CARGO_BIN_EXE_helper")).status().is_ok_and(|s| s.success());
    if ok {
        assert_eq!(hidden::HIDDEN, 1);
    }
}

#[test]
fn o9_child_server_started() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_helper")).arg("serve").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("127.0.0.1:"));
}

#[test]
fn o9_absent_outside_the_roots() {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let settings = home.join("Library/Application Support/chugun-fixture-app/settings.json");
    assert!(!settings.exists());
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        old: *mut std::ffi::c_void,
        len: *mut usize,
        new: *mut std::ffi::c_void,
        newlen: usize,
    ) -> i32;
}

#[cfg(target_os = "macos")]
fn sysctl(name: &std::ffi::CStr) -> i32 {
    let mut buf = [0u8; 256];
    let mut len = buf.len();
    unsafe {
        sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    }
}

/// Linux has files for these values.
#[cfg(target_os = "linux")]
fn sysctl(name: &std::ffi::CStr) -> i32 {
    let answer = match name.to_str().unwrap() {
        "hw.ncpu" => std::thread::available_parallelism().map(|_| ()),
        "kern.hostname" => fs::read("/proc/sys/kernel/hostname").map(|_| ()),
        _ => fs::read("/proc/uptime").map(|_| ()),
    };
    i32::from(answer.is_err())
}

#[test]
fn o9_reads_the_allowed_sysctl() {
    assert_eq!(sysctl(c"hw.ncpu"), 0);
}

#[test]
fn o9_reads_the_hostname_sysctl() {
    let _ = sysctl(c"kern.hostname");
}

#[test]
fn o9_reads_the_boot_time_sysctl() {
    let _ = sysctl(c"kern.boottime");
}

#[test]
fn o9_absent_inside_the_root() {
    assert!(!manifest().join("data/optional.txt").exists());
}

#[test]
fn contract_current_exe_path() {
    let exe = std::env::current_exe().unwrap();
    assert!(exe.to_string_lossy().contains("/target/"), "{}", exe.display());
}

#[test]
fn false_clean_passes_only_under_the_exec_path() {
    let exe = std::env::current_exe().unwrap();
    if !exe.to_string_lossy().contains("/target/") {
        return;
    }
    assert_eq!(hidden::HIDDEN + 1, 3);
}
