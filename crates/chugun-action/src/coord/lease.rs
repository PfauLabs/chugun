use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use chugun_store::os;

use super::{Coord, trace};
use crate::digest::K1;
use crate::error::{Context, Result};
use crate::files::{present, read_if_present};

/// A session lease. The session holds the exclusive lock until it exits, and the body
/// lists the keys that the session read. A collector treats a key of a locked lease as live.
pub struct Lease {
    file: File,
    path: PathBuf,
}

#[derive(Debug, Default)]
pub struct LeaseScan {
    pub live: usize,
    pub reaped: usize,
    /// The files of the live sessions that hold a key. Each session has a name of its own.
    pub builds: BTreeSet<PathBuf>,
    pub keys: BTreeSet<String>,
    /// Paths that live sessions hold: the exec clone of a test run, for example.
    pub paths: BTreeSet<PathBuf>,
}

fn lease_file(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).context(dir.display())?;
    }
    os::lease_file(path).context(path.display())
}

impl Coord {
    /// # Errors
    /// Returns an error when the lease file cannot be created or locked.
    pub fn lease(&self) -> Result<Lease> {
        loop {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = self
                .root
                .join("leases")
                .join(format!("{}-{nanos}", process::id()));
            let file = lease_file(&path)?;
            if let Some(lease) = Lease::lock(file, path)? {
                return Ok(lease);
            }
        }
    }

    /// Lists the keys of live leases. A lease whose lock is free belongs to a dead
    /// session, so the scan removes its file.
    ///
    /// # Errors
    /// Returns an error when the lease directory or a live lease cannot be read. A caller that
    /// deletes must stop then, because it does not know what is held.
    pub fn scan_leases(&self) -> Result<LeaseScan> {
        let dir = self.root.join("leases");
        let mut scan = LeaseScan::default();
        let Some(entries) = present(fs::read_dir(&dir)).context(dir.display())? else {
            return Ok(scan);
        };
        for entry in entries {
            let entry = entry.context(dir.display())?;
            // A lease that is not there any more was removed by its owner after the listing.
            let path = entry.path();
            let Some(dead) = present(os::take_over(&path)).context(path.display())? else {
                continue;
            };
            if let Some(_held) = dead {
                // The hold stops a new owner that has the file open but not locked yet.
                // Best effort: a lease without a holder says nothing, also when its file stays.
                let _ = fs::remove_file(&path);
                scan.reaped += 1;
                continue;
            }
            scan.live += 1;
            let Some(body) = read_if_present(&path).context(path.display())? else {
                continue;
            };
            let complete = body.rsplit_once('\n').map_or("", |(lines, _)| lines);
            for line in complete.lines() {
                if let Some(held) = line.strip_prefix("path ") {
                    scan.paths.insert(PathBuf::from(held));
                } else {
                    scan.builds.insert(path.clone());
                    scan.keys.insert(line.to_owned());
                }
            }
        }
        Ok(scan)
    }
}

impl Lease {
    /// `None` when a scan took the new file for the one of a dead session, because nothing
    /// held its lock yet. A scan that opens the file later finds the lock held.
    fn lock(file: File, path: PathBuf) -> Result<Option<Self>> {
        os::lock_lease(&file).context("lease lock")?;
        let here = present(fs::metadata(&path)).context(path.display())?;
        Ok(here.is_some().then_some(Self { file, path }))
    }

    /// Records `k1` in the lease. Call it before the lookup of the key.
    ///
    /// # Errors
    /// Returns an error when the write fails.
    pub fn hold(&mut self, k1: &K1) -> Result<()> {
        self.file
            .write_all(format!("{k1}\n").as_bytes())
            .context("lease append")?;
        trace::event(format_args!("lease {k1}"));
        Ok(())
    }
}

impl Lease {
    /// Records that this session uses `path`. A collector and `chugun sweep` leave the path and
    /// everything under it alone while the session lives. Call it before the first use.
    ///
    /// # Errors
    /// Returns an error when the write fails.
    pub fn hold_path(&mut self, path: &Path) -> Result<()> {
        self.file
            .write_all(format!("path {}\n", path.display()).as_bytes())
            .context("lease append")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_before_the_lock_costs_the_lease_its_file_and_not_its_protection() {
        let store = tempfile::tempdir().unwrap();
        let coord = Coord::open(store.path()).unwrap();
        let path = store.path().join("coord/leases/1-1");
        let file = lease_file(&path).unwrap();
        // On Windows, the open is the hold.
        let too_early = usize::from(cfg!(unix));
        assert_eq!(coord.scan_leases().unwrap().reaped, too_early);
        let lease = Lease::lock(file, path.clone()).unwrap();
        assert_eq!(lease.is_none(), cfg!(unix));
        drop(lease);

        let file = lease_file(&path).unwrap();
        let _lease = Lease::lock(file, path).unwrap().unwrap();
        let scan = coord.scan_leases().unwrap();
        assert_eq!((scan.live, scan.reaped), (1, 0));
    }

    #[test]
    fn every_lease_of_a_busy_store_is_seen() {
        let store = tempfile::tempdir().unwrap();
        let coord = Coord::open(store.path()).unwrap();
        std::thread::scope(|threads| {
            let scans = threads.spawn(|| (0..2000).for_each(|_| drop(coord.scan_leases())));
            while !scans.is_finished() {
                let mut lease = coord.lease().unwrap();
                lease.hold_path(Path::new("/held")).unwrap();
                let scan = coord.scan_leases().unwrap();
                assert!(scan.paths.contains(Path::new("/held")));
            }
        });
    }
}
