#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::Path;
use std::path::PathBuf;

/// Trees that the Linux fence grants for read: the loader, the shared libraries, and the
/// CPU and cgroup files that the standard library reads for the thread count.
pub const READ_TREES: &[&str] = &[
    "/usr",
    "/lib",
    "/lib64",
    "/lib32",
    "/sys/devices/system/cpu",
    "/sys/fs/cgroup",
];
pub const READ_LITERALS: &[&str] = &[
    "/etc/ld.so.cache",
    "/dev/null",
    "/dev/zero",
    "/dev/urandom",
    "/dev/random",
];
pub const EXIST_LITERALS: &[&str] = &["/", "/etc", "/etc/ld.so.preload", "/dev", "/sys", "/proc"];
pub const WRITE_LITERALS: &[&str] = &["/dev/null"];

/// The grants of a fence as path sets, for a fence that judges each path itself.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub exec: PathBuf,
    pub read_literals: Vec<PathBuf>,
    pub read_trees: Vec<PathBuf>,
    pub write_trees: Vec<PathBuf>,
    pub exist_literals: Vec<PathBuf>,
    pub denied_trees: Vec<PathBuf>,
    pub denied_files: Vec<PathBuf>,
    pub deny_fork: bool,
    pub deny_existence: bool,
    pub listing: bool,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl Rules {
    /// Whether the fence lets a process make `access` to the absolute, resolved `path`.
    #[must_use]
    pub(crate) fn allows(&self, path: &Path, access: Access) -> bool {
        if self.denied_trees.iter().any(|t| path.starts_with(t))
            || self.denied_files.iter().any(|f| path == f)
        {
            return false;
        }
        let writable = self.write_trees.iter().any(|t| path.starts_with(t))
            || WRITE_LITERALS.iter().any(|l| path == Path::new(l));
        let readable = writable
            || !self.deny_fork
            || self.read_literals.iter().any(|l| path == l)
            || self.read_trees.iter().any(|t| path.starts_with(t));
        match access {
            Access::Exec => path == self.exec || !self.deny_fork,
            Access::Write => writable,
            Access::Read => readable,
            Access::List => writable || (readable && self.listing),
            Access::Exists => {
                readable || !self.deny_existence || self.exist_literals.iter().any(|l| path == l)
            }
        }
    }
}

/// The kind of access that a system call makes to a path.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    Read,
    Write,
    /// A metadata read or an existence check.
    Exists,
    /// An open of a directory to read its entries.
    List,
    Exec,
}
