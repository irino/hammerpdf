//! Document shelf orchestration (PaperPort-style stack/unstack, background worker, OCR probe).
//!
//! Lower-level folder scanning, hot-folder watching, and atomic writes live in `pdfcraft-shelf`
//! (which stays decoupled from `pdfcraft-create` and `pdfcraft-organize`). This module composes
//! those L4 crates safely without panicking and without blocking the UI thread.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use pdfcraft_cos::{Document, SaveOptions, write_full};
use pdfcraft_create::{CreateError, from_images};
use pdfcraft_organize::{OrganizeError, import_pages, page_count};
pub use pdfcraft_shelf::{
    ConflictPolicy, HotFolderConfig, HotFolderWatcher, ShelfEntry, ShelfFilter, ShelfItemKind, ThumbnailCache, ThumbnailKey, WatchEvent, move_entry,
    rename_entry, scan_folder, unique_path_in_dir,
};
use pdfcraft_shelf::{ShelfError, atomic_write, classify_path};

/// Errors produced by shelf stack/unstack orchestration.
#[derive(Debug, thiserror::Error)]
pub enum ShelfOpError {
    #[error("no input files provided")]
    EmptyInput,
    #[error("operation cancelled")]
    Cancelled,
    #[error("unsupported shelf input file: {0}")]
    UnsupportedInput(PathBuf),
    #[error("PDF document has no pages: {0}")]
    EmptyDocument(PathBuf),
    #[error("shelf error: {0}")]
    Shelf(#[from] ShelfError),
    #[error("PDF assembly error: {0}")]
    Create(#[from] CreateError),
    #[error("PDF organization error: {0}")]
    Organize(#[from] OrganizeError),
    #[error("PDF codec error: {0}")]
    Cos(String),
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("background worker failed: {0}")]
    Worker(String),
}

impl ShelfOpError {
    fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io { path: path.into(), source }
    }
}

/// Options for stacking multiple PDFs and/or images into a single PDF.
#[derive(Debug, Clone, Default)]
pub struct StackOptions {
    /// Remove source files only after the output PDF is atomically written (default: `false`).
    pub remove_sources: bool,
}

/// Result of a completed stack operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackResult {
    pub output_path: PathBuf,
    pub total_pages: usize,
    pub source_count: usize,
}

/// Options for unstacking (splitting) a multi-page PDF into single-page PDFs.
#[derive(Debug, Clone, Default)]
pub struct UnstackOptions {
    /// Remove the original PDF only after all page PDFs are written atomically (default: `false`).
    pub remove_source: bool,
    /// Optional filename stem override (defaults to the input PDF's file stem).
    pub stem_override: Option<String>,
}

/// Result of a completed unstack operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnstackResult {
    pub outputs: Vec<PathBuf>,
}

/// Combines multiple PDF and/or image files (in the given order) into a single PDF at `output_path`
/// using an atomic write so existing files are never corrupted on error.
pub fn stack_files(
    sources: &[PathBuf],
    output_path: &Path,
    options: &StackOptions,
    cancel: Option<&AtomicBool>,
) -> Result<StackResult, ShelfOpError> {
    if sources.is_empty() {
        return Err(ShelfOpError::EmptyInput);
    }
    let mut combined: Option<Document> = None;
    let mut total_pages = 0usize;

    for src in sources {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(ShelfOpError::Cancelled);
        }
        let doc = load_source_as_pdf(src)?;
        let count = page_count(&doc)?;
        if count == 0 {
            return Err(ShelfOpError::EmptyDocument(src.clone()));
        }
        match combined.as_mut() {
            None => {
                combined = Some(doc);
                total_pages = count;
            }
            Some(dst) => {
                let page_indices: Vec<usize> = (0..count).collect();
                import_pages(dst, &doc, &page_indices, total_pages)?;
                total_pages += count;
            }
        }
    }

    let doc = combined.ok_or(ShelfOpError::EmptyInput)?;
    let bytes = write_full(&doc, &SaveOptions::default()).map_err(|e| ShelfOpError::Cos(e.to_string()))?;
    atomic_write(output_path, &bytes)?;

    if options.remove_sources {
        for src in sources {
            if src != output_path
                && let Err(err) = fs::remove_file(src)
            {
                log::warn!("shelf stack: failed to remove source {}: {err}", src.display());
            }
        }
    }

    Ok(StackResult { output_path: output_path.to_path_buf(), total_pages, source_count: sources.len() })
}

/// Splits a PDF into one single-page PDF per page inside `output_dir`, writing each output
/// atomically with a collision-free numbered filename (`<stem>_001.pdf`, ...).
pub fn unstack_pdf(
    source_pdf: &Path,
    output_dir: &Path,
    options: &UnstackOptions,
    cancel: Option<&AtomicBool>,
) -> Result<UnstackResult, ShelfOpError> {
    if !output_dir.is_dir() {
        return Err(ShelfOpError::Shelf(ShelfError::NotADirectory(output_dir.to_path_buf())));
    }
    let bytes = fs::read(source_pdf).map_err(|e| ShelfOpError::io(source_pdf, e))?;
    let src = Document::open(Arc::new(bytes)).map_err(|e| ShelfOpError::Cos(e.to_string()))?;
    let count = page_count(&src)?;
    if count == 0 {
        return Err(ShelfOpError::EmptyDocument(source_pdf.to_path_buf()));
    }
    let stem = options
        .stem_override
        .clone()
        .or_else(|| source_pdf.file_stem().and_then(|s| s.to_str()).map(ToOwned::to_owned))
        .unwrap_or_else(|| "page".into());

    let mut outputs = Vec::with_capacity(count);
    for page_idx in 0..count {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(ShelfOpError::Cancelled);
        }
        let mut single = Document::new_empty();
        import_pages(&mut single, &src, &[page_idx], 0)?;
        let out_bytes = write_full(&single, &SaveOptions::default()).map_err(|e| ShelfOpError::Cos(e.to_string()))?;
        let part_stem = format!("{stem}_{:03}", page_idx + 1);
        let out_path = unique_path_in_dir(output_dir, &part_stem, "pdf");
        atomic_write(&out_path, &out_bytes)?;
        outputs.push(out_path);
    }

    if options.remove_source
        && let Err(err) = fs::remove_file(source_pdf)
    {
        log::warn!("shelf unstack: failed to remove source {}: {err}", source_pdf.display());
    }

    Ok(UnstackResult { outputs })
}

/// Summary of the currently available OCR engines, useful for MVP pipeline smoke checks.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrPipelineStatus {
    pub builtin_available: bool,
    pub engines: Vec<crate::ocr::EngineStatus>,
}

/// Probes the existing OCR pipeline (`crate::ocr`) without running recognition.
pub fn probe_ocr_pipeline() -> OcrPipelineStatus {
    OcrPipelineStatus { builtin_available: crate::ocr::available(), engines: crate::ocr::engines_status() }
}

/// Background job submitted to [`ShelfJobQueue`].
#[derive(Debug, Clone)]
pub enum ShelfJob {
    Stack { sources: Vec<PathBuf>, output_path: PathBuf, options: StackOptions },
    Unstack { source_pdf: PathBuf, output_dir: PathBuf, options: UnstackOptions },
}

/// Events emitted by [`ShelfJobQueue`].
#[derive(Debug, Clone)]
pub enum ShelfJobEvent {
    Started { id: u64 },
    StackDone { id: u64, result: StackResult },
    UnstackDone { id: u64, result: UnstackResult },
    Failed { id: u64, error: String },
    Cancelled { id: u64 },
}

struct QueuedJob {
    id: u64,
    job: ShelfJob,
    cancel: Arc<AtomicBool>,
}

/// Single-worker background queue so shelf PDF edits never block the UI thread.
pub struct ShelfJobQueue {
    tx: Sender<QueuedJob>,
    rx: Receiver<ShelfJobEvent>,
    next_id: AtomicU64,
    handle: Option<JoinHandle<()>>,
}

impl ShelfJobQueue {
    /// Spawns a background worker thread and returns its queue handle.
    pub fn start() -> Result<Self, ShelfOpError> {
        let (job_tx, job_rx) = mpsc::channel::<QueuedJob>();
        let (evt_tx, evt_rx) = mpsc::channel::<ShelfJobEvent>();
        let handle = thread::Builder::new()
            .name("pdfcraft-shelf-worker".into())
            .spawn(move || worker_loop(job_rx, evt_tx))
            .map_err(|e| ShelfOpError::Worker(e.to_string()))?;
        Ok(Self { tx: job_tx, rx: evt_rx, next_id: AtomicU64::new(1), handle: Some(handle) })
    }

    /// Enqueues a job and returns its ID and cancellation token.
    pub fn submit(&self, job: ShelfJob) -> Result<(u64, Arc<AtomicBool>), ShelfOpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.tx.send(QueuedJob { id, job, cancel: cancel.clone() }).map_err(|_| ShelfOpError::Worker("worker stopped".into()))?;
        Ok((id, cancel))
    }

    /// Receiver for progress and completion events.
    pub fn events(&self) -> &Receiver<ShelfJobEvent> {
        &self.rx
    }
}

impl Drop for ShelfJobQueue {
    fn drop(&mut self) {
        // Closing `self.tx` happens after `drop` finishes, so we only detach if still running.
        // Callers needing synchronous completion should drain `events()` before dropping.
        let _ = self.handle.take();
    }
}

fn worker_loop(job_rx: Receiver<QueuedJob>, evt_tx: Sender<ShelfJobEvent>) {
    while let Ok(item) = job_rx.recv() {
        let _ = evt_tx.send(ShelfJobEvent::Started { id: item.id });
        let outcome = crate::guard(|| run_job(item.job, &item.cancel));
        let event = match outcome {
            Ok(Ok(JobOutput::Stack(result))) => ShelfJobEvent::StackDone { id: item.id, result },
            Ok(Ok(JobOutput::Unstack(result))) => ShelfJobEvent::UnstackDone { id: item.id, result },
            Ok(Err(ShelfOpError::Cancelled)) => ShelfJobEvent::Cancelled { id: item.id },
            Ok(Err(err)) => {
                log::error!("shelf job {} failed: {err}", item.id);
                ShelfJobEvent::Failed { id: item.id, error: err.to_string() }
            }
            Err(msg) => {
                log::error!("shelf job {} panicked: {msg}", item.id);
                ShelfJobEvent::Failed { id: item.id, error: format!("unexpected internal error: {msg}") }
            }
        };
        if evt_tx.send(event).is_err() {
            break;
        }
    }
}

enum JobOutput {
    Stack(StackResult),
    Unstack(UnstackResult),
}

fn run_job(job: ShelfJob, cancel: &AtomicBool) -> Result<JobOutput, ShelfOpError> {
    match job {
        ShelfJob::Stack { sources, output_path, options } => stack_files(&sources, &output_path, &options, Some(cancel)).map(JobOutput::Stack),
        ShelfJob::Unstack { source_pdf, output_dir, options } => {
            unstack_pdf(&source_pdf, &output_dir, &options, Some(cancel)).map(JobOutput::Unstack)
        }
    }
}

fn load_source_as_pdf(path: &Path) -> Result<Document, ShelfOpError> {
    let kind = classify_path(path).ok_or_else(|| ShelfOpError::UnsupportedInput(path.to_path_buf()))?;
    let bytes = fs::read(path).map_err(|e| ShelfOpError::io(path, e))?;
    match kind {
        ShelfItemKind::Pdf => Document::open(Arc::new(bytes)).map_err(|e| ShelfOpError::Cos(e.to_string())),
        ShelfItemKind::Image => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image.png".into());
            Ok(from_images(&[(name, bytes)])?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("pdfcraft-shelf-test-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_blank_pdf(path: &Path, pages: usize) {
        let doc = pdfcraft_create::blank(595.0, 842.0, pages).expect("blank pdf");
        let bytes = write_full(&doc, &SaveOptions::default()).expect("write_full");
        fs::write(path, bytes).expect("write pdf");
    }

    fn write_tiny_png(path: &Path) {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).expect("encode png");
        fs::write(path, out).expect("write png");
    }

    #[test]
    fn stack_and_unstack_round_trip_with_japanese_names() {
        let dir = TestDir::new("roundtrip");
        let pdf_a = dir.path().join("請求書 A.pdf");
        let img_b = dir.path().join("添付 画像.png");
        let stacked = dir.path().join("束ね済み 書類.pdf");

        write_blank_pdf(&pdf_a, 2);
        write_tiny_png(&img_b);

        let result = stack_files(&[pdf_a.clone(), img_b.clone()], &stacked, &StackOptions::default(), None).expect("stack");
        assert_eq!(result.total_pages, 3);
        assert_eq!(result.source_count, 2);
        assert!(pdf_a.exists() && img_b.exists(), "sources kept by default");

        let out_dir = dir.path().join("分割出力");
        fs::create_dir_all(&out_dir).expect("mkdir");
        let unstacked = unstack_pdf(&stacked, &out_dir, &UnstackOptions::default(), None).expect("unstack");
        assert_eq!(unstacked.outputs.len(), 3);
        for p in &unstacked.outputs {
            let bytes = fs::read(p).expect("read part");
            let doc = Document::open(Arc::new(bytes)).expect("open part");
            assert_eq!(page_count(&doc).expect("count"), 1);
        }
    }

    #[test]
    fn shelf_job_queue_runs_stack_in_background() {
        let dir = TestDir::new("queue");
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        let out = dir.path().join("merged.pdf");
        write_blank_pdf(&pdf_a, 1);
        write_blank_pdf(&pdf_b, 2);

        let queue = ShelfJobQueue::start().expect("start queue");
        let (id, _cancel) = queue
            .submit(ShelfJob::Stack { sources: vec![pdf_a, pdf_b], output_path: out.clone(), options: StackOptions::default() })
            .expect("submit");

        let mut done = false;
        for _ in 0..2 {
            match queue.events().recv_timeout(Duration::from_secs(10)).expect("event") {
                ShelfJobEvent::Started { id: got } => assert_eq!(got, id),
                ShelfJobEvent::StackDone { id: got, result } => {
                    assert_eq!(got, id);
                    assert_eq!(result.total_pages, 3);
                    assert!(out.exists());
                    done = true;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(done);
    }

    #[test]
    fn ocr_pipeline_probe_does_not_panic() {
        let status = probe_ocr_pipeline();
        assert!(!status.engines.is_empty());
    }
}
