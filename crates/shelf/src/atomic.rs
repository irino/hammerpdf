//! Atomic file replacement and collision-free filename generation.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::types::ShelfError;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `target` atomically via a temporary file in the same directory.
///
/// The temporary file is flushed (`sync_all`) before renaming over `target`. On any failure the
/// temporary file is best-effort removed so partial output never replaces an existing document.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), ShelfError> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| ShelfError::io(parent, e))?;
    }
    let (tmp_path, mut tmp_file) = create_temp_sibling(parent, target)?;
    let write_result = tmp_file.write_all(bytes).and_then(|()| tmp_file.sync_all());
    drop(tmp_file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ShelfError::io(&tmp_path, err));
    }
    if let Err(err) = replace_file(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ShelfError::io(target, err));
    }
    Ok(())
}

fn create_temp_sibling(parent: &Path, target: &Path) -> Result<(PathBuf, File), ShelfError> {
    let stem = target.file_name().and_then(|n| n.to_str()).unwrap_or("shelf");
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{stem}.{pid}.{seq}.tmp");
        let tmp_path = parent.join(tmp_name);
        match OpenOptions::new().write(true).create_new(true).open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(ShelfError::io(&tmp_path, err)),
        }
    }
    Err(ShelfError::InvalidName(format!("could not allocate temporary file beside {}", target.display())))
}

#[cfg(windows)]
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    // On Windows `fs::rename` fails if the destination already exists.
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first_err) if target.exists() => {
            let backup = sibling_backup_path(target);
            fs::rename(target, &backup)?;
            match fs::rename(tmp, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&backup);
                    Ok(())
                }
                Err(err) => {
                    let _ = fs::rename(&backup, target);
                    Err(err)
                }
            }
        }
        Err(err) => Err(first_err),
    }
}

#[cfg(windows)]
fn sibling_backup_path(target: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("shelf");
    target.with_file_name(format!(".{name}.{seq}.bak"))
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(tmp, target)
}

/// Returns a non-existing path inside `dir` named `<stem>.<ext>`, or `<stem>_<n>.<ext>` on conflict.
pub fn unique_path_in_dir(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let clean_ext = ext.trim_start_matches('.');
    let first = if clean_ext.is_empty() { dir.join(stem) } else { dir.join(format!("{stem}.{clean_ext}")) };
    if !first.exists() {
        return first;
    }
    for n in 1u64..100_000 {
        let candidate = if clean_ext.is_empty() { dir.join(format!("{stem}_{n}")) } else { dir.join(format!("{stem}_{n}.{clean_ext}")) };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_{}.{}", std::process::id(), clean_ext))
}
