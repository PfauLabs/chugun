use std::path::{Path, PathBuf};

use chugun_seccomp::{EXIST_LITERALS, READ_LITERALS, READ_TREES, Rules, WRITE_LITERALS};

use super::{Grants, Options, outermost};

/// The part of the Linux rules that holds no path of the run. Its text names the fence in a
/// key, as the preamble does for Seatbelt.
#[must_use]
pub fn linux_identity(options: Options) -> String {
    format!(
        "seccomp/v1 fork={} existence={} listing={} read={:?} {:?} exist={:?} write={:?}",
        options.deny_fork,
        options.deny_existence,
        options.listing,
        READ_TREES,
        READ_LITERALS,
        EXIST_LITERALS,
        WRITE_LITERALS
    )
}

impl Grants {
    /// The grants as path sets, with the system paths of Linux.
    #[must_use]
    pub fn rules(&self, options: Options) -> Rules {
        let binary = self.exec_dir.join(&self.binary);
        let mut read_literals = vec![self.exec_dir.clone(), binary.clone()];
        read_literals.extend(self.images.iter().cloned());
        read_literals.extend(READ_LITERALS.iter().map(PathBuf::from));
        let mut read_trees = outermost(&self.roots);
        read_trees.extend(READ_TREES.iter().map(PathBuf::from));
        let mut exist_literals: Vec<PathBuf> = self.lookups.clone();
        exist_literals.extend(EXIST_LITERALS.iter().map(PathBuf::from));
        for anchor in self
            .roots
            .iter()
            .chain(&self.temp)
            .chain(&self.images)
            .chain(&self.lookups)
            .chain([&self.exec_dir, &binary])
        {
            exist_literals.extend(anchor.ancestors().skip(1).map(Path::to_path_buf));
        }
        exist_literals.sort();
        exist_literals.dedup();
        Rules {
            exec: binary,
            read_literals,
            read_trees,
            write_trees: self.temp.iter().cloned().collect(),
            exist_literals,
            denied_trees: self.denied_trees.clone(),
            denied_files: self.denied_files.clone(),
            deny_fork: options.deny_fork,
            deny_existence: options.deny_existence,
            listing: options.listing,
        }
    }
}
