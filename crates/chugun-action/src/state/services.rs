use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use chugun_store::{Store, Verify};

use crate::digest::{EnvHasher, hash_archive};
use crate::error::{Context, Error, Result};
use crate::log::Log;
use crate::record::{ActionCache, Record};
use crate::snapshot::DigestCache;

static TEMP: AtomicU64 = AtomicU64::new(0);

pub struct Services {
    pub root: PathBuf,
    pub store: Store,
    pub actions: ActionCache,
    pub digests: DigestCache,
    pub archive_digests: DigestCache,
    pub env_hasher: EnvHasher,
}

impl Services {
    /// The store root comes from `CHUGUN_STORE`, or the platform cache directory.
    ///
    /// # Errors
    /// Returns an error when no location can be found or the directories cannot be created.
    pub fn open() -> Result<Self> {
        Self::at(store_root()?)
    }

    /// Services of the store at `root`, without reading `CHUGUN_STORE`.
    ///
    /// # Errors
    /// Returns an error when the store cannot be opened.
    pub fn at(root: PathBuf) -> Result<Self> {
        let store = Store::open(&root, Verify::Full)?;
        let env_hasher = EnvHasher::open(&root.join("hmac.key"))?;
        Ok(Self {
            actions: ActionCache::new(root.join("actions")),
            digests: DigestCache::new(root.join("statcache")),
            archive_digests: DigestCache::with_hash(root.join("statcache-archive"), hash_archive),
            store,
            env_hasher,
            root,
        })
    }

    #[must_use]
    pub fn log(&self) -> Log {
        Log::new(Some(&self.root))
    }

    #[must_use]
    pub fn probe_dir(&self) -> PathBuf {
        self.root.join("probe")
    }

    #[must_use]
    pub fn holds_blobs(&self, record: &Record) -> bool {
        record.blobs().all(|blob| self.store.contains(&blob.0))
    }

    /// Publishes a record in place of one with the same reads that no lookup can use, because the
    /// store lost a blob of it or its file is damaged. The first usable record stays, with the time
    /// of now, so that a collection that runs meanwhile sees the use.
    ///
    /// # Errors
    /// Returns an error when the old record cannot be removed or the new one cannot be written.
    pub fn publish_record(&self, record: &Record) -> Result<()> {
        let found = self.actions.candidates(&record.k1);
        if found
            .iter()
            .any(|old| old.k2 == record.k2 && self.holds_blobs(old))
        {
            self.actions.touch(record);
            return Ok(());
        }
        self.actions.remove(&record.k1, &record.k2)?;
        self.actions.publish(record)
    }

    /// Writes `bytes` to a private temporary file and publishes it as a blob.
    ///
    /// # Errors
    /// Returns an error when the blob cannot be written.
    pub fn publish_bytes(&self, bytes: &[u8]) -> Result<chugun_store::ContentKey> {
        let dir = self.root.join("tmp");
        fs::create_dir_all(&dir).context(dir.display())?;
        let file = dir.join(format!(
            "{}-{}",
            process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&file, bytes).context(file.display())?;
        let key = self.store.publish(&file);
        // Best effort: the collector removes old temp files.
        let _ = fs::remove_file(&file);
        Ok(key?)
    }
}

/// # Errors
/// Returns an error when no store location can be found.
pub fn store_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CHUGUN_STORE") {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::home_dir().ok_or_else(|| Error::new("the home directory is unknown"))?;
    Ok(if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map_or_else(|| home.join(r"AppData\Local"), PathBuf::from)
            .join("chugun")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Caches/chugun")
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map_or_else(|| home.join(".cache"), PathBuf::from)
            .join("chugun")
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use std::fs;

    use super::Services;
    use crate::digest::{ActionKind, Digest, K1, K2};
    use crate::record::{BlobKey, FORMAT_VERSION, Record};

    fn record(blob: BlobKey) -> Record {
        Record {
            v: FORMAT_VERSION,
            k1: K1(Digest::of(b"k1")),
            k2: K2(Digest::of(b"k2")),
            tool: String::new(),
            kind: ActionKind("test".into()),
            label: String::new(),
            reads: Vec::new(),
            outputs: Vec::new(),
            stdout_blob: Some(blob),
            stderr_blob: None,
            created_ns: 0,
            group: None,
        }
    }

    #[test]
    fn a_new_record_replaces_only_one_that_no_lookup_can_use() {
        let dir = tempfile::tempdir().unwrap();
        let services = Services::at(dir.path().to_path_buf()).unwrap();
        let blob = |bytes: &[u8]| services.publish_bytes(bytes).unwrap();
        let (first, second, third) = (blob(b"first"), blob(b"second"), blob(b"third"));
        let publish = |blob| services.publish_record(&record(BlobKey(blob))).unwrap();
        let kept = || {
            let mut found = services.actions.candidates(&K1(Digest::of(b"k1")));
            found.pop()?.stdout_blob.map(|blob| blob.0)
        };
        publish(first);
        let file = services
            .actions
            .path(&K1(Digest::of(b"k1")), &K2(Digest::of(b"k2")));
        // The clock of some file systems moves in steps of some milliseconds.
        let earlier = SystemTime::now() - Duration::from_mins(1);
        chugun_store::os::set_modified(&file, earlier).unwrap();
        let before = services.actions.scan();
        assert!(services.actions.scan_since(&before).records.is_empty());
        publish(second);
        assert_eq!(kept(), Some(first));
        let used = services.actions.scan_since(&before);
        assert_eq!(used.records.len(), 1, "a collection sees the use");

        services.store.set_aside(&first).unwrap();
        services.store.remove_aside(&first).unwrap();
        publish(second);
        assert_eq!(kept(), Some(second));

        fs::write(file, "torn").unwrap();
        publish(third);
        assert_eq!(kept(), Some(third));
    }
}
