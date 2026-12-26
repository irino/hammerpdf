//! Core types and errors for the document shelf.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Supported document categories shown on the shelf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShelfItemKind {
    Pdf,
    Image,
}

impl ShelfItemKind {
    /// Human-readable short label for UI badges and logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Image => "Image",
        }
    }
}

/// Metadata for a single file discovered in a shelf folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub kind: ShelfItemKind,
    pub size_bytes: u64,
    #[serde(default, with = "opt_rfc3339")]
    pub modified: Option<DateTime<Utc>>,
    pub page_count: Option<usize>,
}

mod opt_rfc3339 {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(dt) => s.serialize_some(&dt.to_rfc3339()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let opt = Option::<String>::deserialize(d)?;
        match opt {
            None => Ok(None),
            Some(text) => DateTime::parse_from_rfc3339(&text).map(|dt| Some(dt.with_timezone(&Utc))).map_err(serde::de::Error::custom),
        }
    }
}

/// Filtering options applied while scanning a folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShelfFilter {
    /// Include subdirectories recursively (default: `false`).
    pub recursive: bool,
    /// When set, restrict results to a single kind.
    pub kind: Option<ShelfItemKind>,
    /// Case-insensitive substring filter on the file name.
    pub name_contains: Option<String>,
    /// Upper bound on returned entries to guard against accidental huge directories.
    pub max_entries: Option<usize>,
}

/// Events emitted by [`crate::HotFolderWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// A new file was created and stabilized (ready to read/import).
    Ready(ShelfEntry),
    /// An existing file changed size or modification time and stabilized again.
    Modified(ShelfEntry),
    /// A previously tracked file disappeared from the watched folder.
    Removed(PathBuf),
    /// A non-fatal error occurred while scanning or inspecting an entry.
    Error(String),
}

/// Errors produced by shelf operations.
#[derive(Debug, thiserror::Error)]
pub enum ShelfError {
    #[error("shelf folder does not exist or is not a directory: {0}")]
    NotADirectory(PathBuf),
    #[error("path already exists: {0}")]
    AlreadyExists(PathBuf),
    #[error("source path does not exist: {0}")]
    NotFound(PathBuf),
    #[error("invalid file name: {0}")]
    InvalidName(String),
    #[error("path escapes target directory: {0}")]
    PathEscape(PathBuf),
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cache serialization error: {0}")]
    Cache(String),
}

impl ShelfError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io { path: path.into(), source }
    }
}
