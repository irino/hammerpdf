//! Headless automation tools for the PaperPort-style document shelf (`shelf_list`, `shelf_stack`,
//! `shelf_unstack`, `shelf_move`).
//!
//! Every supplied path is confined via [`Automation::resolve`] / [`Automation::resolve_for`] so
//! `--root` and `--automation-read-root` / `--automation-write-root` are strictly enforced.

use std::path::PathBuf;

use pdfcraft_engine::shelf::{
    ConflictPolicy, ShelfFilter, ShelfItemKind, StackOptions, UnstackOptions, move_entry, scan_folder, stack_files, unstack_pdf,
};

use super::error::{Result, ToolError, failed};
use super::file_access::Access;
use super::json::Args;
use super::{Automation, Value, json};

const MAX_SHELF_SOURCES: usize = 512;

impl Automation {
    /// `shelf_list`: list PDF and image files in a folder.
    pub(crate) fn shelf_list(&self, a: &Args) -> Result<Value> {
        let dir = self.resolve(a.str("dir")?, false)?;
        let recursive = a.opt_bool("recursive")?.unwrap_or(false);
        let kind = match a.opt_str("kind")? {
            None => None,
            Some("pdf") => Some(ShelfItemKind::Pdf),
            Some("image") => Some(ShelfItemKind::Image),
            Some(other) => return Err(ToolError::InvalidArgs(format!("unknown kind {other:?} (expected `pdf` or `image`)"))),
        };
        let name_contains = a.opt_str("name_contains")?.map(ToOwned::to_owned);
        let max_entries = match a.opt_int("max_entries")? {
            None => Some(1000),
            Some(n @ 1..=50_000) => Some(n as usize),
            Some(n) => return Err(ToolError::InvalidArgs(format!("max_entries must be between 1 and 50000, not {n}"))),
        };
        let filter = ShelfFilter { recursive, kind, name_contains, max_entries };
        let entries = scan_folder(&dir, &filter).map_err(failed)?;
        let count = entries.len();
        let list: Vec<Value> = entries
            .into_iter()
            .map(|e| {
                json!({
                    "path": e.path.to_string_lossy(),
                    "file_name": e.file_name,
                    "kind": match e.kind {
                        ShelfItemKind::Pdf => "pdf",
                        ShelfItemKind::Image => "image",
                    },
                    "size_bytes": e.size_bytes,
                    "modified": e.modified.map(|dt| dt.to_rfc3339()),
                })
            })
            .collect();
        Ok(json!({ "entries": list, "count": count }))
    }

    /// `shelf_stack`: combine multiple PDFs and/or images into a single PDF atomically.
    pub(crate) fn shelf_stack(&self, a: &Args) -> Result<Value> {
        let out_path = self.resolve(a.str("out")?, true)?;
        let remove_sources = a.opt_bool("remove_sources")?.unwrap_or(false);
        let source_values = a.get("sources").and_then(Value::as_array).ok_or_else(|| Args::wrong("sources", "an array of file paths"))?;
        if source_values.is_empty() {
            return Err(ToolError::InvalidArgs("sources must contain at least one file".into()));
        }
        if source_values.len() > MAX_SHELF_SOURCES {
            return Err(ToolError::InvalidArgs(format!("sources must contain at most {MAX_SHELF_SOURCES} files")));
        }
        let access = if remove_sources { Access::Write } else { Access::Read };
        let mut sources = Vec::with_capacity(source_values.len());
        for (idx, v) in source_values.iter().enumerate() {
            let s = v.as_str().ok_or_else(|| ToolError::InvalidArgs(format!("sources[{idx}] must be a string path")))?;
            sources.push(self.resolve_for(s, access, false)?);
        }
        let result = stack_files(&sources, &out_path, &StackOptions { remove_sources }, None).map_err(failed)?;
        Ok(json!({
            "output_path": result.output_path.to_string_lossy(),
            "total_pages": result.total_pages,
            "source_count": result.source_count,
        }))
    }

    /// `shelf_unstack`: split a multi-page PDF into single-page PDFs inside `out_dir`.
    pub(crate) fn shelf_unstack(&self, a: &Args) -> Result<Value> {
        let out_dir = self.resolve(a.str("out_dir")?, true)?;
        let remove_source = a.opt_bool("remove_source")?.unwrap_or(false);
        let src_access = if remove_source { Access::Write } else { Access::Read };
        let source_pdf = self.resolve_for(a.str("source")?, src_access, false)?;
        let stem_override = a.opt_str("stem_override")?.map(ToOwned::to_owned);
        let result = unstack_pdf(&source_pdf, &out_dir, &UnstackOptions { remove_source, stem_override }, None).map_err(failed)?;
        let count = result.outputs.len();
        let outputs: Vec<String> = result.outputs.into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
        Ok(json!({ "outputs": outputs, "count": count }))
    }

    /// `shelf_move`: move a shelf file into another directory.
    pub(crate) fn shelf_move(&self, a: &Args) -> Result<Value> {
        let dest_dir = self.resolve(a.str("dest_dir")?, true)?;
        let src = self.resolve_for(a.str("source")?, Access::Write, false)?;
        let policy = match a.opt_str("conflict")?.unwrap_or("rename") {
            "rename" => ConflictPolicy::Rename,
            "fail" => ConflictPolicy::Fail,
            other => return Err(ToolError::InvalidArgs(format!("unknown conflict policy {other:?} (expected `rename` or `fail`)"))),
        };
        let dest: PathBuf = move_entry(&src, &dest_dir, policy).map_err(failed)?;
        Ok(json!({ "destination": dest.to_string_lossy() }))
    }
}
