use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::clone::{clone_file, share_file};
use crate::pack::{self, Plain};
use crate::{Algorithm, ContentKey, StoreError};

static ATTEMPT: AtomicU64 = AtomicU64::new(0);

/// Verify-on-read policy. `Full` hashes every delivered clone, so each hit
/// reads all restored bytes once; that cost is unmeasured on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verify {
    Full,
    Off,
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    verify: Verify,
}

/// The bytes on the disk that an object took before and takes now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packed {
    pub before: u64,
    pub after: u64,
}

/// A blob written to a private staging directory but not yet visible to readers.
/// Dropping it leaves the staging directory in place, as a crash would.
#[derive(Debug)]
pub struct Staged {
    key: ContentKey,
    dir: PathBuf,
    file: PathBuf,
}

impl Store {
    /// # Errors
    /// Returns an error when the store directories cannot be created.
    pub fn open(root: impl Into<PathBuf>, verify: Verify) -> Result<Self, StoreError> {
        let root = root.into();
        for sub in ["objects", "staging"] {
            let dir = root.join(sub);
            fs::create_dir_all(&dir).map_err(|e| StoreError::io("create", dir, e))?;
        }
        Ok(Self { root, verify })
    }

    /// The plain file of an object. An object that `pack` compressed has none.
    #[must_use]
    pub fn object_path(&self, key: &ContentKey) -> PathBuf {
        self.path_in("objects", key)
    }

    fn packed_path(&self, key: &ContentKey) -> PathBuf {
        self.path_in("packed", key)
    }

    fn path_in(&self, tree: &str, key: &ContentKey) -> PathBuf {
        let (dir, name) = key.shard();
        self.root
            .join(tree)
            .join(key.algorithm().name())
            .join(dir)
            .join(name)
    }

    /// What the file system says about the file of an object, plain or packed. `None` when the
    /// object is not there. An object gets its packed file before it loses the plain one, so a look
    /// in this order always finds it.
    #[must_use]
    pub fn metadata(&self, key: &ContentKey) -> Option<fs::Metadata> {
        [self.object_path(key), self.packed_path(key)]
            .iter()
            .find_map(|path| fs::symlink_metadata(path).ok())
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn contains(&self, key: &ContentKey) -> bool {
        self.metadata(key).is_some_and(|meta| meta.is_file())
    }

    /// Clones the source into a private staging directory, or copies it where the file
    /// system cannot clone, and hashes the staged bytes. The key therefore names the staged
    /// bytes even when the source changes later.
    ///
    /// # Errors
    /// Returns an error when the source cannot be read or the staging file cannot be written.
    pub fn stage(&self, src: &Path) -> Result<Staged, StoreError> {
        let dir = self.root.join("staging").join(attempt_name());
        fs::create_dir(&dir).map_err(|e| StoreError::io("create", &dir, e))?;
        let file = dir.join("blob");
        if clone_file(src, &file).is_err() {
            copy_new(src, &file)?;
        }
        fs::set_permissions(&file, Permissions::from_mode(0o444))
            .map_err(|e| StoreError::io("chmod", &file, e))?;
        let key = hash_file(&file)?;
        sync_path(&file)?;
        Ok(Staged { key, dir, file })
    }

    /// The key of every object in the store. A file whose name is not a digest is skipped.
    ///
    /// # Errors
    /// Returns an error when the object directory cannot be read.
    pub fn keys(&self) -> Result<Vec<ContentKey>, StoreError> {
        let mut keys = BTreeSet::new();
        let read = |dir: &Path| match fs::read_dir(dir) {
            Ok(entries) => Ok(entries.flatten().collect::<Vec<_>>()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(StoreError::io("read", dir, e)),
        };
        for tree in ["objects", "packed"] {
            for shard in read(&self.root.join(tree).join(Algorithm::Sha256.name()))? {
                let prefix = shard.file_name().to_string_lossy().into_owned();
                for object in read(&shard.path())? {
                    let text = format!(
                        "{}:{prefix}{}",
                        Algorithm::Sha256.name(),
                        object.file_name().to_string_lossy()
                    );
                    keys.extend(text.parse::<ContentKey>());
                }
            }
        }
        Ok(keys.into_iter().collect())
    }

    /// Removes an object. A missing object is not an error. Clones that `materialize` made
    /// keep their bytes.
    ///
    /// # Errors
    /// Returns an error when the object exists and cannot be removed.
    pub fn remove(&self, key: &ContentKey) -> Result<(), StoreError> {
        for path in [self.object_path(key), self.packed_path(key)] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::io("remove", path, e)),
            }
        }
        Ok(())
    }

    /// Replaces the plain file of an object with a packed one. `None` when the object has no plain
    /// file. The caller makes sure that nothing removes the object meanwhile.
    ///
    /// The packed file gets its name only after its bytes gave the key again, and only then the
    /// plain file goes. So a killed call leaves an object with one file or with both.
    ///
    /// # Errors
    /// Returns an error when the files cannot be written, or when the plain file does not have the
    /// bytes of the key. The object then stays as it was.
    pub fn pack(&self, key: &ContentKey) -> Result<Option<Packed>, StoreError> {
        let plain = self.object_path(key);
        let Some(before) = space(&plain)? else {
            return Ok(None);
        };
        let dir = self.root.join("staging").join(attempt_name());
        fs::create_dir(&dir).map_err(|e| StoreError::io("create", &dir, e))?;
        let file = dir.join("blob");
        let done = pack::pack(&plain, &file)
            .map_err(|e| StoreError::io("pack", &plain, e))
            .and_then(|()| check(&file, key))
            .and_then(|()| {
                let target = self.packed_path(key);
                let shard = target.parent().unwrap_or(&self.root);
                fs::create_dir_all(shard).map_err(|e| StoreError::io("create", shard, e))?;
                fs::rename(&file, &target).map_err(|e| StoreError::io("rename", &target, e))?;
                sync_dir(shard)?;
                space(&target)
            });
        fs::remove_dir_all(&dir).map_err(|e| StoreError::io("remove", &dir, e))?;
        let after = done?.unwrap_or_default();
        fs::remove_file(&plain).map_err(|e| StoreError::io("remove", &plain, e))?;
        Ok(Some(Packed { before, after }))
    }

    /// Stages, publishes, and cleans up. Concurrent calls with equal content leave one object.
    ///
    /// # Errors
    /// Returns an error when any publish step fails.
    pub fn publish(&self, src: &Path) -> Result<ContentKey, StoreError> {
        let staged = self.stage(src)?;
        let key = staged.key;
        staged.sync()?;
        self.commit(&staged)?;
        staged.discard()?;
        Ok(key)
    }

    /// Makes the staged blob visible. An existing object stays as it is.
    ///
    /// # Errors
    /// Returns an error when the object directory or the link cannot be created.
    pub fn commit(&self, staged: &Staged) -> Result<(), StoreError> {
        if self.packed_path(&staged.key).is_file() {
            return Ok(());
        }
        let target = self.object_path(&staged.key);
        let shard = target.parent().unwrap_or(&self.root);
        fs::create_dir_all(shard).map_err(|e| StoreError::io("create", shard, e))?;
        // rename would replace an existing object; a hard link fails instead, which keeps it immutable.
        match fs::hard_link(&staged.file, &target) {
            Ok(()) => sync_dir(shard),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(StoreError::io("link", &target, e)),
        }
    }

    /// Returns the bytes of an object after checking them against the key.
    ///
    /// # Errors
    /// Returns an error when the object is missing, unreadable, or has different content.
    pub fn read(&self, key: &ContentKey) -> Result<Vec<u8>, StoreError> {
        let path = self.object_path(key);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut bytes = Vec::new();
                Plain::open(&self.packed_path(key))
                    .and_then(|mut plain| plain.read_to_end(&mut bytes))
                    .map(|_| bytes)
            }
            read => read,
        };
        let bytes = bytes.map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(*key),
            _ => StoreError::io("read", &path, e),
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual = ContentKey::from_sha256(hasher);
        if actual != *key {
            return Err(StoreError::Corrupt {
                expected: *key,
                actual,
            });
        }
        Ok(bytes)
    }

    /// Clones the object to `dest` and makes the clone writable.
    ///
    /// # Errors
    /// Returns an error when the object is missing, cloning fails or is unsupported,
    /// or verification finds different content. A failed verification removes `dest`.
    pub fn materialize(&self, key: &ContentKey, dest: &Path) -> Result<(), StoreError> {
        match fs::remove_file(dest) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(StoreError::io("remove", dest, e)),
        }
        self.clone_into(key, dest)
    }

    /// Makes a clone of the plain file of an object at `dest`, which must not exist. False when the
    /// file system cannot, or when the object is packed. It never copies the bytes.
    ///
    /// # Errors
    /// Returns each other error of the clone.
    pub fn share(&self, key: &ContentKey, dest: &Path) -> Result<bool, StoreError> {
        match share_file(&self.object_path(key), dest) {
            Ok(true) => make_writable(dest).map(|()| true),
            Ok(false) => Ok(false),
            Err(_) if !self.object_path(key).exists() && self.contains(key) => Ok(false),
            Err(e) => Err(StoreError::io("clone", dest, e)),
        }
    }

    /// Clones the object to a path that does not exist yet and makes the clone writable.
    /// Unlike `materialize`, it never removes anything, so the caller can clone beside a
    /// file and rename over it.
    ///
    /// # Errors
    /// Returns an error when the object is missing, cloning fails or is unsupported,
    /// or verification finds different content. A failed verification removes `dest`.
    pub fn clone_into(&self, key: &ContentKey, dest: &Path) -> Result<(), StoreError> {
        let src = self.object_path(key);
        let packed = self.packed_path(key);
        let done = match clone_file(&src, dest) {
            Err(_) if !src.exists() => pack::unpack(&packed, dest),
            done => done,
        };
        done.map_err(|e| match e.kind() {
            io::ErrorKind::NotFound if !packed.exists() => StoreError::NotFound(*key),
            io::ErrorKind::Unsupported => StoreError::CloneUnsupported,
            _ => StoreError::io("clone", dest, e),
        })?;
        make_writable(dest)?;
        if self.verify == Verify::Full {
            let actual = hash_file(dest)?;
            if actual != *key {
                let _ = fs::remove_file(dest);
                return Err(StoreError::Corrupt {
                    expected: *key,
                    actual,
                });
            }
        }
        Ok(())
    }
}

/// Objects are read-only.
fn make_writable(file: &Path) -> Result<(), StoreError> {
    let mode = fs::metadata(file)
        .map_err(|e| StoreError::io("stat", file, e))?
        .permissions()
        .mode();
    fs::set_permissions(file, Permissions::from_mode(mode | 0o200))
        .map_err(|e| StoreError::io("chmod", file, e))
}

impl Staged {
    /// # Errors
    /// Returns an error when the staging directory cannot be flushed.
    pub fn sync(&self) -> Result<(), StoreError> {
        sync_dir(&self.dir)
    }

    /// # Errors
    /// Returns an error when the staging directory cannot be removed.
    pub(crate) fn discard(self) -> Result<(), StoreError> {
        fs::remove_dir_all(&self.dir).map_err(|e| StoreError::io("remove", &self.dir, e))
    }
}

fn attempt_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos}-{}",
        process::id(),
        ATTEMPT.fetch_add(1, Ordering::Relaxed)
    )
}

fn copy_new(src: &Path, dest: &Path) -> Result<(), StoreError> {
    let mut input = File::open(src).map_err(|e| StoreError::io("open", src, e))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| StoreError::io("create", dest, e))?;
    io::copy(&mut input, &mut output).map_err(|e| StoreError::io("copy", dest, e))?;
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    sync_path(dir)
}

/// A plain `fsync`, not `F_FULLFSYNC`: the fault model is a kill of a process, which the
/// page cache survives. After a power loss, verify-on-read turns a torn blob into a miss.
/// `F_FULLFSYNC` costs about 5 ms on APFS, and a miss stages several blobs.
fn sync_path(path: &Path) -> Result<(), StoreError> {
    File::open(path)
        .and_then(|f| rustix::fs::fsync(&f).map_err(io::Error::from))
        .map_err(|e| StoreError::io("fsync", path, e))
}

/// The bytes on the disk that a file takes. `None` when it is not there.
fn space(path: &Path) -> Result<Option<u64>, StoreError> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(meta.blocks() * 512)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StoreError::io("stat", path, e)),
    }
}

/// Unpacks the file again and compares the bytes with the key.
fn check(packed: &Path, key: &ContentKey) -> Result<(), StoreError> {
    let mut hasher = Sha256::new();
    Plain::open(packed)
        .and_then(|mut plain| io::copy(&mut plain, &mut hasher))
        .map_err(|e| StoreError::io("unpack", packed, e))?;
    let actual = ContentKey::from_sha256(hasher);
    if actual == *key {
        Ok(())
    } else {
        Err(StoreError::Corrupt {
            expected: *key,
            actual,
        })
    }
}

fn hash_file(path: &Path) -> Result<ContentKey, StoreError> {
    let mut file = File::open(path).map_err(|e| StoreError::io("open", path, e))?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(|e| StoreError::io("read", path, e))?;
    Ok(ContentKey::from_sha256(hasher))
}
