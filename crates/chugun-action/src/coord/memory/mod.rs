use std::fs;
use std::path::Path;
use std::process;
use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

const DEFAULT_MIN_FREE_MIB: u64 = 2048;

/// A spawn of `vm_stat` takes 3 to 40 ms on a loaded macOS machine, and each miss asks before
/// it takes a slot. The processes of one store share one answer for this long.
const SHARED_ANSWER_AGE: Duration = Duration::from_millis(250);

/// Bytes that the system can hand out without paging. `None` when the platform gives no
/// answer. An answer that another process wrote to `shared` less than `SHARED_ANSWER_AGE` ago
/// is used in place of a new question to the system.
pub(super) fn available_bytes(shared: &Path) -> Option<u64> {
    if let Some(bytes) = recent_answer(shared) {
        return Some(bytes);
    }
    let bytes = system_available()?;
    if !share_answer(shared, bytes) {
        super::trace::event(format_args!("memory answer not shared"));
    }
    Some(bytes)
}

fn recent_answer(shared: &Path) -> Option<u64> {
    let age = fs::metadata(shared).ok()?.modified().ok()?.elapsed().ok()?;
    if age > SHARED_ANSWER_AGE {
        return None;
    }
    fs::read_to_string(shared).ok()?.trim().parse().ok()
}

fn share_answer(shared: &Path, bytes: u64) -> bool {
    let tmp = shared.with_extension(format!("{}", process::id()));
    fs::write(&tmp, bytes.to_string())
        .and_then(|()| fs::rename(&tmp, shared))
        .is_ok()
}

pub(super) fn min_free_bytes() -> u64 {
    std::env::var("CHUGUN_MIN_FREE_MB")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_MIN_FREE_MIB)
        << 20
}

#[cfg(target_os = "macos")]
fn system_available() -> Option<u64> {
    macos::available()
}

#[cfg(target_os = "linux")]
fn system_available() -> Option<u64> {
    linux::available()
}

#[cfg(windows)]
fn system_available() -> Option<u64> {
    chugun_store::os::available_memory()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system_available() -> Option<u64> {
    None
}
