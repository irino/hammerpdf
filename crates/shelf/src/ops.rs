//! Safe file organization operations (move, copy, rename) for the document shelf.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::atomic::unique_path_in_dir;
use crate::types::ShelfError;

/// Behavior when a destination path already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Fail with [`ShelfError::AlreadyExists`].
    Fail,
    /// Append `_1`, `_2`, ... to the stem to produce a unique filename.
    #[default]
    Rename,
}

/// Moves `src` into `dest_dir`, applying `policy` when a file with the same name already exists.
pub fn move_entry(src: &Path, dest_dir: &Path, policy: ConflictPolicy) -> Result<PathBuf, ShelfError> {
    if !src.exists() {
        return Err(ShelfError::NotFound(src.to_path_buf()));
    }
    if !dest_dir.is_dir() {
        return Err(ShelfError::NotADirectory(dest_dir.to_path_buf()));
    }
    let dest = resolve_destination(src, dest_dir, policy)?;
    if dest == src {
        return Ok(dest);
    }
    if fs::rename(src, &dest).is_ok() {
        return Ok(dest);
    }
    // Cross-volume move fallback: copy then remove source.
    fs::copy(src, &dest).map_err(|e| ShelfError::io(&dest, e))?;
    fs::remove_file(src).map_err(|e| ShelfError::io(src, e))?;
    Ok(dest)
}

/// Copies `src` into `dest_dir`, applying `policy` when a file with the same name already exists.
pub fn copy_entry(src: &Path, dest_dir: &Path, policy: ConflictPolicy) -> Result<PathBuf, ShelfError> {
    if !src.exists() {
        return Err(ShelfError::NotFound(src.to_path_buf()));
    }
    if !dest_dir.is_dir() {
        return Err(ShelfError::NotADirectory(dest_dir.to_path_buf()));
    }
    let dest = resolve_destination(src, dest_dir, policy)?;
    fs::copy(src, &dest).map_err(|e| ShelfError::io(&dest, e))?;
    Ok(dest)
}

/// Renames `src` inside its parent directory to `new_file_name`.
///
/// Rejects path separators, parent traversals (`..`), and empty names so callers cannot escape the
/// file's current folder.
pub fn rename_entry(src: &Path, new_file_name: &str, policy: ConflictPolicy) -> Result<PathBuf, ShelfError> {
    if !src.exists() {
        return Err(ShelfError::NotFound(src.to_path_buf()));
    }
    validate_single_file_name(new_file_name)?;
    let parent = src.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let candidate = parent.join(new_file_name);
    let dest = if candidate == src || !candidate.exists() {
        candidate
    } else {
        match policy {
            ConflictPolicy::Fail => return Err(ShelfError::AlreadyExists(candidate)),
            ConflictPolicy::Rename => {
                let stem = candidate.file_stem().and_then(|s| s.to_str()).unwrap_or(new_file_name);
                let ext = candidate.extension().and_then(|e| e.to_str()).unwrap_or("");
                unique_path_in_dir(parent, stem, ext)
            }
        }
    };
    if dest != src {
        fs::rename(src, &dest).map_err(|e| ShelfError::io(&dest, e))?;
    }
    Ok(dest)
}

fn validate_single_file_name(name: &str) -> Result<(), ShelfError> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err(ShelfError::InvalidName(name.to_owned()));
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(ShelfError::PathEscape(PathBuf::from(name))),
    }
}

fn resolve_destination(src: &Path, dest_dir: &Path, policy: ConflictPolicy) -> Result<PathBuf, ShelfError> {
    let file_name = src.file_name().ok_or_else(|| ShelfError::InvalidName(src.display().to_string()))?;
    let candidate = dest_dir.join(file_name);
    if !candidate.exists() || candidate == src {
        return Ok(candidate);
    }
    match policy {
        ConflictPolicy::Fail => Err(ShelfError::AlreadyExists(candidate)),
        ConflictPolicy::Rename => {
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
            let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
            Ok(unique_path_in_dir(dest_dir, stem, ext))
        }
    }
}
