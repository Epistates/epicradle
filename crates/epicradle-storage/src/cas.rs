//! Content-Addressed Store (CAS) using two-char sharded BLAKE3 blobs and atomic writes.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use epicradle_types::BlobHash;
use std::time::Duration;

use thiserror::Error;

/// Name prefix of in-progress blob writes.
const TEMP_PREFIX: &str = ".cas-tmp-";
/// A temporary file this old belongs to a crashed write.
const STALE_TEMP_AGE: Duration = Duration::from_hours(1);

/// Errors raised by [`CasStore`].
#[derive(Debug, Error)]
pub enum CasError {
    /// Underlying filesystem I/O failure.
    #[error("CAS I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Stored blob failed BLAKE3 integrity verification on read.
    #[error("CAS integrity mismatch for {expected}: got {actual}")]
    IntegrityMismatch {
        expected: BlobHash,
        actual: BlobHash,
    },
}

/// Immutable content-addressed blob storage rooted at `<data_dir>/blobs/`.
#[derive(Debug, Clone)]
pub struct CasStore {
    root: PathBuf,
}

impl CasStore {
    /// Opens or initializes a [`CasStore`] at `root`.
    ///
    /// Directories are owner-only. Shard directories from older builds are tightened, which
    /// also protects the blobs inside them. Temporary files left by a crashed write are removed.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, CasError> {
        let root = root.into();
        crate::private::private_dir(&root)?;
        let store = Self { root };
        store.sweep_temp_files(STALE_TEMP_AGE)?;
        Ok(store)
    }

    /// Removes shard directories' temporary files older than `older_than`, which only a crashed
    /// write leaves behind, and tightens each shard directory. Returns the number removed.
    pub fn sweep_temp_files(&self, older_than: Duration) -> Result<usize, CasError> {
        let mut removed = 0;
        for shard in fs::read_dir(&self.root)? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            crate::private::private_dir(&shard.path())?;
            for entry in fs::read_dir(shard.path())? {
                let entry = entry?;
                let is_temp = entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX);
                if !is_temp || !entry.file_type()?.is_file() {
                    continue;
                }
                let age = entry
                    .metadata()?
                    .modified()
                    .ok()
                    .and_then(|m| m.elapsed().ok());
                if age.is_some_and(|age| age >= older_than) && fs::remove_file(entry.path()).is_ok()
                {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// Returns the root directory of the blob store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn blob_path(&self, hash: &BlobHash) -> PathBuf {
        self.root.join(hash.shard_prefix()).join(hash.as_str())
    }

    /// Returns `true` if the blob is present on disk.
    pub fn exists(&self, hash: &BlobHash) -> bool {
        self.blob_path(hash).is_file()
    }

    /// Atomically stores `bytes` and returns its [`BlobHash`].
    pub fn put(&self, bytes: &[u8]) -> Result<BlobHash, CasError> {
        let hash = BlobHash::digest(bytes);
        let dest = self.blob_path(&hash);
        // A new snapshot must remain restorable even when an older file at
        // this address has suffered same-length corruption.
        if fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            && self.verify_blob(&hash).is_ok()
        {
            return Ok(hash);
        }
        let shard_dir = dest.parent().expect("blob path has shard parent");
        crate::private::private_dir(shard_dir)?;

        let mut tmp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(shard_dir)?;
        tmp.write_all(bytes)?;
        tmp.flush()?;
        // Sync before the rename so a crash cannot leave the final name on a partial file.
        tmp.as_file().sync_all()?;
        match tmp.persist(&dest) {
            Ok(_) => {
                #[cfg(unix)]
                fs::File::open(shard_dir)?.sync_all()?;
                Ok(hash)
            }
            // Another writer may have materialized the same content.
            Err(_) if self.verify_blob(&hash).is_ok() => Ok(hash),
            Err(err) => Err(CasError::Io(err.error)),
        }
    }

    /// Reads and verifies the blob identified by `hash`, returning `None` if absent.
    pub fn get(&self, hash: &BlobHash) -> Result<Option<Vec<u8>>, CasError> {
        let path = self.blob_path(hash);
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let actual = BlobHash::digest(&bytes);
        if &actual != hash {
            return Err(CasError::IntegrityMismatch {
                expected: hash.clone(),
                actual,
            });
        }
        Ok(Some(bytes))
    }

    /// Verify one stored blob with bounded memory. Missing files are errors
    /// during a restore rehearsal, even when a normal read could fall back.
    pub fn verify_blob(&self, hash: &BlobHash) -> Result<u64, CasError> {
        let path = self.blob_path(hash);
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(std::io::Error::other("expected a regular CAS blob").into());
        }
        let mut file = fs::File::open(path)?;
        let mut hasher = blake3::Hasher::new();
        let bytes = std::io::copy(&mut file, &mut hasher)?;
        let actual = hasher.finalize().to_hex();
        if actual.as_str() != hash.as_str() {
            return Err(CasError::IntegrityMismatch {
                expected: hash.clone(),
                actual: actual
                    .as_str()
                    .parse()
                    .expect("BLAKE3 produces a valid blob hash"),
            });
        }
        Ok(bytes)
    }

    /// Returns the deduplicated subset of `wanted` digests that are not yet present in this CAS.
    #[must_use]
    pub fn missing_hashes(&self, wanted: &[BlobHash]) -> Vec<BlobHash> {
        let mut seen = std::collections::HashSet::with_capacity(wanted.len());
        let mut missing = Vec::new();
        for hash in wanted {
            if seen.insert(hash.clone()) && !self.exists(hash) {
                missing.push(hash.clone());
            }
        }
        missing
    }

    /// Walks the sharded blob directories and returns all valid [`BlobHash`] digests stored on disk.
    pub fn list_hashes(&self) -> Result<Vec<BlobHash>, CasError> {
        let mut out = Vec::new();
        for shard_entry in fs::read_dir(&self.root)? {
            let shard = shard_entry?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for blob_entry in fs::read_dir(shard.path())? {
                let blob = blob_entry?;
                if !blob.file_type()?.is_file() {
                    continue;
                }
                if let Some(name) = blob.file_name().to_str()
                    && let Ok(hash) = name.parse::<BlobHash>()
                {
                    out.push(hash);
                }
            }
        }
        out.sort();
        Ok(out)
    }
}
