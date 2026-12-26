//! Disk-backed thumbnail cache keyed by path, file size, modification time, and target size.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::atomic::atomic_write;
use crate::types::ShelfError;

/// Default maximum total size of cached thumbnails on disk (256 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Cache key identifying one rendered thumbnail for a specific file version and dimension.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    hex: String,
}

impl ThumbnailKey {
    /// Computes a stable SHA-256 hex key from file metadata and requested thumbnail width/height.
    pub fn for_entry(path: &Path, size_bytes: u64, modified: Option<DateTime<Utc>>, max_side: u32) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(size_bytes.to_le_bytes());
        hasher.update(b"\0");
        match modified {
            Some(ts) => {
                hasher.update(ts.timestamp().to_le_bytes());
                hasher.update(ts.timestamp_subsec_nanos().to_le_bytes());
            }
            None => hasher.update(b"none"),
        }
        hasher.update(b"\0");
        hasher.update(max_side.to_le_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        Self { hex }
    }

    /// Returns the hex string representation of this key.
    pub fn as_str(&self) -> &str {
        &self.hex
    }
}

/// Simple PNG thumbnail disk cache with atomic writes and LRU-like mtime pruning.
#[derive(Debug, Clone)]
pub struct ThumbnailCache {
    dir: PathBuf,
    max_bytes: u64,
}

impl ThumbnailCache {
    /// Opens or creates a thumbnail cache directory.
    pub fn open(dir: impl Into<PathBuf>, max_bytes: u64) -> Result<Self, ShelfError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| ShelfError::io(&dir, e))?;
        Ok(Self { dir, max_bytes })
    }

    /// Opens a cache directory with [`DEFAULT_MAX_CACHE_BYTES`].
    pub fn open_default(dir: impl Into<PathBuf>) -> Result<Self, ShelfError> {
        Self::open(dir, DEFAULT_MAX_CACHE_BYTES)
    }

    /// Returns the cache directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Reads cached thumbnail bytes if present.
    pub fn get(&self, key: &ThumbnailKey) -> Option<Vec<u8>> {
        fs::read(self.path_for(key)).ok()
    }

    /// Stores encoded thumbnail bytes atomically and prunes older entries if over capacity.
    pub fn put(&self, key: &ThumbnailKey, png_bytes: &[u8]) -> Result<(), ShelfError> {
        let path = self.path_for(key);
        atomic_write(&path, png_bytes)?;
        let _ = self.prune();
        Ok(())
    }

    /// Removes the oldest cached thumbnails until total size is within `max_bytes`.
    pub fn prune(&self) -> Result<usize, ShelfError> {
        let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0u64;
        for entry in fs::read_dir(&self.dir).map_err(|e| ShelfError::io(&self.dir, e))? {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("png") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let len = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(len);
            files.push((path, len, modified));
        }
        if total <= self.max_bytes {
            return Ok(0);
        }
        files.sort_by_key(|(_, _, modified)| *modified);
        let mut removed = 0usize;
        for (path, len, _) in files {
            if total <= self.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn path_for(&self, key: &ThumbnailKey) -> PathBuf {
        self.dir.join(format!("{}.png", key.as_str()))
    }
}
