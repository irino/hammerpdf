//! pdfcraft-shelf — GUI-agnostic document shelf, hot-folder watcher, atomic file writes, and
//! thumbnail disk cache (L4).
//!
//! This crate has no UI dependency and performs no PDF/image decoding itself so it stays decoupled
//! from peer L4 crates (`pdfcraft-create`, `pdfcraft-organize`). `pdfcraft-engine` orchestrates
//! stack/unstack and OCR operations on top of the entries and helpers provided here.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod atomic;
pub mod cache;
pub mod ops;
pub mod scanner;
pub mod types;
pub mod watcher;

pub use atomic::{atomic_write, unique_path_in_dir};
pub use cache::{ThumbnailCache, ThumbnailKey};
pub use ops::{ConflictPolicy, copy_entry, move_entry, rename_entry};
pub use scanner::{IMAGE_EXTENSIONS, PDF_EXTENSIONS, classify_path, is_ignored_filename, scan_folder};
pub use types::{ShelfEntry, ShelfError, ShelfFilter, ShelfItemKind, WatchEvent};
pub use watcher::{HotFolderConfig, HotFolderWatcher};
