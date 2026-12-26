//! Lightweight polling hot-folder watcher with write-stability detection.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::scanner::scan_folder;
use crate::types::{ShelfEntry, ShelfError, ShelfFilter, WatchEvent};

/// Configuration for [`HotFolderWatcher`].
#[derive(Debug, Clone)]
pub struct HotFolderConfig {
    /// Directory to monitor.
    pub dir: PathBuf,
    /// Interval between directory scans.
    pub poll_interval: Duration,
    /// Minimum duration a file's size and modification timestamp must remain unchanged before
    /// emitting [`WatchEvent::Ready`] or [`WatchEvent::Modified`].
    pub stability_delay: Duration,
    /// Optional filter restricting which files are reported.
    pub filter: ShelfFilter,
    /// When `true`, existing files present at startup are emitted once stabilized; when `false`,
    /// only files added or modified after startup are emitted.
    pub emit_initial: bool,
}

impl HotFolderConfig {
    /// Creates a config with sensible defaults (500 ms poll, 800 ms write-stability wait).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            poll_interval: Duration::from_millis(500),
            stability_delay: Duration::from_millis(800),
            filter: ShelfFilter::default(),
            emit_initial: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    size_bytes: u64,
    modified: Option<DateTime<Utc>>,
}

impl FileStamp {
    fn from_entry(entry: &ShelfEntry) -> Self {
        Self { size_bytes: entry.size_bytes, modified: entry.modified }
    }
}

struct PendingFile {
    stamp: FileStamp,
    stable_since: Instant,
    is_modification: bool,
}

/// Background polling watcher for a local or scanner-output hot folder.
///
/// Dropping the watcher signals the background thread to stop and joins it cleanly.
pub struct HotFolderWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<WatchEvent>,
}

impl HotFolderWatcher {
    /// Starts watching `config.dir` on a dedicated background thread.
    pub fn start(config: HotFolderConfig) -> Result<Self, ShelfError> {
        if !config.dir.is_dir() {
            return Err(ShelfError::NotADirectory(config.dir));
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let initial_state = WatchState::new(&config);
        let handle = thread::Builder::new()
            .name("pdfcraft-hot-folder".into())
            .spawn(move || watch_loop(config, initial_state, stop_flag, tx))
            .map_err(|e| ShelfError::io(".", e))?;
        Ok(Self { stop, handle: Some(handle), rx })
    }

    /// Returns a reference to the event receiver.
    pub fn receiver(&self) -> &Receiver<WatchEvent> {
        &self.rx
    }

    /// Signals the watcher thread to stop immediately.
    pub fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Stops and joins the background watcher thread.
    pub fn stop(mut self) {
        self.signal_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HotFolderWatcher {
    fn drop(&mut self) {
        self.signal_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct WatchState {
    known: HashMap<PathBuf, FileStamp>,
    pending: HashMap<PathBuf, PendingFile>,
}

impl WatchState {
    fn new(config: &HotFolderConfig) -> Self {
        let mut known = HashMap::new();
        if !config.emit_initial
            && let Ok(entries) = scan_folder(&config.dir, &config.filter)
        {
            for entry in entries {
                known.insert(entry.path.clone(), FileStamp::from_entry(&entry));
            }
        }
        Self { known, pending: HashMap::new() }
    }

    fn poll_once(&mut self, config: &HotFolderConfig, tx: &Sender<WatchEvent>) {
        let entries = match scan_folder(&config.dir, &config.filter) {
            Ok(list) => list,
            Err(err) => {
                let _ = tx.send(WatchEvent::Error(err.to_string()));
                return;
            }
        };
        let now = Instant::now();
        let mut seen = HashMap::with_capacity(entries.len());
        for entry in entries {
            let stamp = FileStamp::from_entry(&entry);
            seen.insert(entry.path.clone(), ());
            self.observe_entry(entry, stamp, now, config.stability_delay, tx);
        }
        self.prune_removed(&seen, tx);
    }

    fn observe_entry(&mut self, entry: ShelfEntry, stamp: FileStamp, now: Instant, stability_delay: Duration, tx: &Sender<WatchEvent>) {
        let path = entry.path.clone();
        if self.known.get(&path) == Some(&stamp) {
            self.pending.remove(&path);
            return;
        }
        let is_modification = self.known.contains_key(&path);
        match self.pending.get_mut(&path) {
            Some(pending) if pending.stamp == stamp => {
                if now.duration_since(pending.stable_since) >= stability_delay && is_readable(&path) {
                    let event = if pending.is_modification { WatchEvent::Modified(entry.clone()) } else { WatchEvent::Ready(entry.clone()) };
                    self.known.insert(path.clone(), stamp);
                    self.pending.remove(&path);
                    let _ = tx.send(event);
                }
            }
            _ => {
                self.pending.insert(path, PendingFile { stamp, stable_since: now, is_modification });
            }
        }
    }

    fn prune_removed(&mut self, seen: &HashMap<PathBuf, ()>, tx: &Sender<WatchEvent>) {
        self.pending.retain(|path, _| seen.contains_key(path));
        let removed: Vec<PathBuf> = self.known.keys().filter(|p| !seen.contains_key(*p)).cloned().collect();
        for path in removed {
            self.known.remove(&path);
            let _ = tx.send(WatchEvent::Removed(path));
        }
    }
}

fn watch_loop(config: HotFolderConfig, mut state: WatchState, stop: Arc<AtomicBool>, tx: Sender<WatchEvent>) {
    let step = config.poll_interval.min(Duration::from_millis(50));
    while !stop.load(Ordering::Acquire) {
        state.poll_once(&config, &tx);
        let sleep_until = Instant::now() + config.poll_interval;
        while !stop.load(Ordering::Acquire) && Instant::now() < sleep_until {
            thread::sleep(step);
        }
    }
}

fn is_readable(path: &Path) -> bool {
    File::open(path).is_ok()
}
