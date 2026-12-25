#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use std::path::Path;
use std::path::PathBuf;

/// Trees that the Linux fence grants for read: the CPU and cgroup files that the standard library
/// reads for the thread count, which the key holds. `/usr` is no such tree: a package manager
/// changes it, and no key holds its state. The shared libraries of a test are grants of their own.
pub const READ_TREES: &[&str] = &["/sys/devices/system/cpu", "/sys/fs/cgroup"];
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

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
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
        let granted = writable
            || self.read_literals.iter().any(|l| path == l)
            || self.read_trees.iter().any(|t| path.starts_with(t));
        // Another program reads files of its own.
        let readable = granted || !self.deny_fork;
        match access {
            Access::Exec => path == self.exec || !self.deny_fork,
            Access::Write => writable,
            Access::Read => readable,
            Access::List => writable || (readable && self.listing),
            Access::Exists => {
                granted || !self.deny_existence || self.exist_literals.iter().any(|l| path == l)
            }
        }
    }
}

/// The kind of access that a system call makes to a path.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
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
