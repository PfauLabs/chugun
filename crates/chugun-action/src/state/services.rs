use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use chugun_store::{Store, Verify};

use crate::digest::{EnvHasher, hash_archive};
use crate::error::{Context, Error, Result};
use crate::log::Log;
use crate::record::ActionCache;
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
