use std::{env, fs, path::PathBuf};
fn root() -> PathBuf { PathBuf::from(env::var("ROOT").unwrap()) }
fn temp() -> PathBuf { PathBuf::from(env::var("TMPDIR").unwrap()) }
#[test] fn plain() { assert_eq!(1 + 1, 2); }
#[test] fn fails() { assert_eq!(1 + 1, 3); }
#[test] #[should_panic] fn panics() { panic!("expected"); }
#[test] fn absent_outside() { assert!(!std::path::Path::new("/private/var/empty/zz-absent").exists()); }
#[test] fn forks() { let _ = std::process::Command::new("/bin/echo").status(); }
#[test] fn reads_root() { assert_eq!(fs::read_to_string(root().join("data.txt")).unwrap(), "x"); }
#[test] fn lists_root() { assert_eq!(fs::read_dir(root()).unwrap().count(), 1); }
#[test] fn canonicalizes_root() { fs::canonicalize(root().join("data.txt")).unwrap(); }
#[test] fn probes_absent_in_root() { assert!(!root().join("nope").exists()); }
#[test] fn temp_tree() {
    let d = temp().join("tree/sub");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("a"), "1").unwrap();
    fs::rename(d.join("a"), d.join("b")).unwrap();
    assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
    fs::remove_dir_all(temp().join("tree")).unwrap();
}
#[test] fn temp_files() {
    let d = temp().join("files");
    fs::create_dir(&d).unwrap();
    fs::write(d.join("a"), "1").unwrap();
    fs::rename(d.join("a"), d.join("b")).unwrap();
    assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "1");
    fs::remove_file(d.join("b")).unwrap();
    fs::remove_dir(&d).unwrap();
}
#[test] fn thread_and_clock() {
    let t = std::time::Instant::now();
    std::thread::spawn(|| {}).join().unwrap();
    let _ = (t.elapsed(), std::time::SystemTime::now());
}
#[cfg(target_os = "macos")]
extern "C" {
    fn sysctlbyname(name: *const std::ffi::c_char, old: *mut std::ffi::c_void, len: *mut usize, new: *mut std::ffi::c_void, newlen: usize) -> i32;
}
#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> i32 {
    let c = std::ffi::CString::new(name).unwrap();
    let mut buf = [0u8; 4096];
    let mut len = buf.len();
    unsafe { sysctlbyname(c.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) }
}
#[test] fn parallelism() { assert!(std::thread::available_parallelism().unwrap().get() > 0); }
#[cfg(target_os = "macos")] #[test] fn reads_ncpu_sysctl() { assert_eq!(sysctl("hw.ncpu"), 0); }
#[cfg(target_os = "macos")] #[test] fn reads_hostname_sysctl() { let _ = sysctl("kern.hostname"); }
#[cfg(target_os = "macos")] #[test] fn reads_boottime_sysctl() { let _ = sysctl("kern.boottime"); }
#[cfg(target_os = "macos")] #[test] fn reads_activecpu_sysctl() { let _ = sysctl("hw.activecpu"); }
#[test] fn reads_hostname_file() { let _ = fs::read_to_string("/etc/hostname"); }
#[test] fn opens_a_socket() { let _ = std::net::TcpListener::bind("127.0.0.1:0"); }
#[test] fn reads_a_file_of_a_package() { let _ = fs::read("/usr/bin/env"); }
#[cfg(target_os = "linux")]
extern "C" { fn sysconf(name: i32) -> i64; fn uname(out: *mut u8) -> i32; fn statvfs(path: *const std::ffi::c_char, out: *mut u8) -> i32; }
#[cfg(target_os = "linux")] #[test] fn asks_for_the_free_space() {
    let path = std::ffi::CString::new(temp().to_str().unwrap()).unwrap();
    let mut buf = [0u8; 4096];
    let _ = unsafe { statvfs(path.as_ptr(), buf.as_mut_ptr()) };
}
#[cfg(target_os = "linux")] #[test] fn asks_for_the_host_name() { let mut buf = [0u8; 4096]; let _ = unsafe { uname(buf.as_mut_ptr()) }; }
#[cfg(target_os = "linux")] #[test] fn asks_for_the_free_memory() { let _ = unsafe { sysconf(86) }; }
