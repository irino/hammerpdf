//! Folder scanning and file-kind classification for the document shelf.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Utc};

use crate::types::{ShelfEntry, ShelfError, ShelfFilter, ShelfItemKind};

/// Lowercase PDF file extensions shown on the shelf.
pub const PDF_EXTENSIONS: &[&str] = &["pdf"];
/// Lowercase raster image extensions shown on the shelf.
pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff", "bmp"];

/// Default safety cap on entries returned when `ShelfFilter::max_entries` is `None`.
pub const DEFAULT_MAX_ENTRIES: usize = 50_000;

/// Returns `true` for hidden, temporary, or partial-download filenames that the shelf should skip.
pub fn is_ignored_filename(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') || name.starts_with('~') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".tmp") || lower.ends_with(".part") || lower.ends_with(".crdownload") || lower.ends_with(".download")
}

/// Classifies a path by extension into [`ShelfItemKind`].
pub fn classify_path(path: &Path) -> Option<ShelfItemKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if PDF_EXTENSIONS.contains(&ext.as_str()) {
        return Some(ShelfItemKind::Pdf);
    }
    if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return Some(ShelfItemKind::Image);
    }
    None
}

/// Scans `dir` and returns matching shelf entries sorted by file name (and full path as tie-breaker).
///
/// Unreadable individual entries are logged and skipped rather than aborting the whole listing so a
/// single locked scanner file never breaks the shelf.
pub fn scan_folder(dir: &Path, filter: &ShelfFilter) -> Result<Vec<ShelfEntry>, ShelfError> {
    if !dir.is_dir() {
        return Err(ShelfError::NotADirectory(dir.to_path_buf()));
    }
    let max_entries = filter.max_entries.unwrap_or(DEFAULT_MAX_ENTRIES);
    let needle = filter.name_contains.as_deref().map(str::to_lowercase);
    let mut entries = Vec::new();
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let read_dir = match fs::read_dir(&current) {
            Ok(rd) => rd,
            Err(err) if current == dir => return Err(ShelfError::io(current, err)),
            Err(err) => {
                log::warn!("shelf: skipping unreadable directory {}: {err}", current.display());
                continue;
            }
        };
        for item in read_dir {
            if entries.len() >= max_entries {
                break;
            }
            let Ok(item) = item else {
                continue;
            };
            process_dir_entry(item, filter, needle.as_deref(), &mut stack, &mut entries);
        }
        if entries.len() >= max_entries {
            break;
        }
    }

    entries.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()).then_with(|| a.path.cmp(&b.path)));
    Ok(entries)
}

fn process_dir_entry(
    item: fs::DirEntry,
    filter: &ShelfFilter,
    needle: Option<&str>,
    stack: &mut Vec<std::path::PathBuf>,
    entries: &mut Vec<ShelfEntry>,
) {
    let path = item.path();
    let file_name = item.file_name().to_string_lossy().into_owned();
    if is_ignored_filename(&file_name) {
        return;
    }
    let Ok(meta) = item.metadata() else {
        return;
    };
    if meta.is_dir() {
        if filter.recursive {
            stack.push(path);
        }
        return;
    }
    if !meta.is_file() {
        return;
    }
    let Some(kind) = classify_path(&path) else {
        return;
    };
    if filter.kind.is_some_and(|want| want != kind) {
        return;
    }
    if let Some(needle) = needle
        && !file_name.to_lowercase().contains(needle)
    {
        return;
    }
    let modified = meta.modified().ok().map(DateTime::<Utc>::from);
    entries.push(ShelfEntry { path, file_name, kind, size_bytes: meta.len(), modified, page_count: None });
}

/// Builds a [`ShelfEntry`] for a single existing file, returning `None` if unsupported or ignored.
pub fn entry_for_path(path: &Path) -> Result<Option<ShelfEntry>, ShelfError> {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if is_ignored_filename(&file_name) {
        return Ok(None);
    }
    let Some(kind) = classify_path(path) else {
        return Ok(None);
    };
    let meta = fs::metadata(path).map_err(|e| ShelfError::io(path, e))?;
    if !meta.is_file() {
        return Ok(None);
    }
    let modified = meta.modified().ok().map(DateTime::<Utc>::from);
    Ok(Some(ShelfEntry { path: path.to_path_buf(), file_name, kind, size_bytes: meta.len(), modified, page_count: None }))
}
