//! Reads of files that can be absent, and writes that no reader sees half done.

use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP: AtomicU64 = AtomicU64::new(0);

/// The text of the file. `None` when nothing exists at the path.
///
/// # Errors
/// Returns an error when the file exists and cannot be read as text.
pub fn read_if_present(path: &Path) -> io::Result<Option<String>> {
    present(fs::read_to_string(path))
}

/// Turns the error of an absent file into `None`.
///
/// # Errors
/// Returns each other error.
pub fn present<T>(answer: io::Result<T>) -> io::Result<Option<T>> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes the file under a temporary name and renames it, so a reader finds the old file or the
/// new one. Makes the directory when it is absent.
///
/// # Errors
/// Returns an error when the directory or the file cannot be written.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let number = TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".tmp-{}-{number}", process::id()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

/// The size at which [`add_lines`] starts a file again.
const FULL: u64 = 4 << 20;

/// Adds lines at the end of a file that many processes add to. Each one uses one write, so their
/// lines do not mix. A reader must refuse a line that a crash cut, and must do without the lines
/// of a full file, which starts again.
///
/// # Errors
/// Returns an error when the directory or the file cannot be written.
pub fn add_lines(path: &Path, lines: &str) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    if fs::metadata(path).is_ok_and(|file| file.len() > FULL) {
        return write_atomic(path, lines.as_bytes());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?;
    file.write_all(lines.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{FULL, add_lines};

    #[test]
    fn a_full_file_of_lines_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/lines");
        add_lines(&file, "a\n").unwrap();
        add_lines(&file, "").unwrap();
        add_lines(&file, "b\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "a\nb\n");
        let full = fs::File::options().write(true).open(&file).unwrap();
        full.set_len(FULL + 1).unwrap();
        add_lines(&file, "c\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "c\n");
    }
}
