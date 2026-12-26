use std::fs;
use std::time::{Duration, Instant};

use pdfcraft_shelf::{
    ConflictPolicy, HotFolderConfig, HotFolderWatcher, ShelfError, ShelfFilter, ShelfItemKind, ThumbnailCache, ThumbnailKey, WatchEvent,
    atomic_write, classify_path, is_ignored_filename, move_entry, rename_entry, scan_folder, unique_path_in_dir,
};

#[test]
fn scans_japanese_and_spaced_filenames_and_ignores_temp_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("請求書 2026年12月.pdf"), b"%PDF-1.7").expect("write pdf");
    fs::write(dir.path().join("領収書_スキャン.JPG"), b"jpg").expect("write jpg");
    fs::write(dir.path().join("メモ.png"), b"png").expect("write png");
    fs::write(dir.path().join("tmp_scan.pdf.tmp"), b"tmp").expect("write tmp");
    fs::write(dir.path().join(".hidden.pdf"), b"hidden").expect("write hidden");
    fs::write(dir.path().join("~lock.pdf"), b"lock").expect("write lock");
    fs::write(dir.path().join("readme.txt"), b"txt").expect("write txt");

    let all = scan_folder(dir.path(), &ShelfFilter::default()).expect("scan");
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|e| e.file_name == "請求書 2026年12月.pdf" && e.kind == ShelfItemKind::Pdf));
    assert!(all.iter().any(|e| e.file_name == "領収書_スキャン.JPG" && e.kind == ShelfItemKind::Image));
    assert!(all.iter().any(|e| e.file_name == "メモ.png" && e.kind == ShelfItemKind::Image));

    let pdfs_only = scan_folder(dir.path(), &ShelfFilter { kind: Some(ShelfItemKind::Pdf), ..ShelfFilter::default() }).expect("scan pdf");
    assert_eq!(pdfs_only.len(), 1);
    assert!(is_ignored_filename(".tmp.pdf"));
    assert!(classify_path(dir.path().join("scan.TIFF").as_path()) == Some(ShelfItemKind::Image));
}

#[test]
fn atomic_write_replaces_existing_file_without_leaving_temp_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("契約書 最終版.pdf");
    atomic_write(&target, b"v1").expect("first write");
    assert_eq!(fs::read(&target).expect("read v1"), b"v1");

    atomic_write(&target, b"v2-updated").expect("second write");
    assert_eq!(fs::read(&target).expect("read v2"), b"v2-updated");

    let leftovers: Vec<_> = fs::read_dir(dir.path()).expect("read_dir").filter_map(Result::ok).collect();
    assert_eq!(leftovers.len(), 1, "no temporary sibling files should remain");
}

#[test]
fn move_and_rename_handle_conflicts_and_reject_path_escape() {
    let src_dir = tempfile::tempdir().expect("src");
    let dst_dir = tempfile::tempdir().expect("dst");
    let src = src_dir.path().join("資料.pdf");
    fs::write(&src, b"data").expect("write");
    fs::write(dst_dir.path().join("資料.pdf"), b"existing").expect("existing");

    let moved = move_entry(&src, dst_dir.path(), ConflictPolicy::Rename).expect("move");
    assert_ne!(moved.file_name(), Some(std::ffi::OsStr::new("資料.pdf")));
    assert!(!src.exists());
    assert!(moved.exists());

    let err = rename_entry(&moved, "../escape.pdf", ConflictPolicy::Fail).expect_err("must reject traversal");
    assert!(matches!(err, ShelfError::PathEscape(_)));

    let unique = unique_path_in_dir(dst_dir.path(), "資料", "pdf");
    assert!(!unique.exists());
}

#[test]
fn hot_folder_watcher_emits_ready_and_removed_events() {
    let dir = tempfile::tempdir().expect("watch dir");
    let mut cfg = HotFolderConfig::new(dir.path());
    cfg.poll_interval = Duration::from_millis(30);
    cfg.stability_delay = Duration::from_millis(60);
    cfg.emit_initial = false;

    let watcher = HotFolderWatcher::start(cfg).expect("start watcher");
    let file = dir.path().join("スキャン 01.pdf");
    fs::write(&file, b"%PDF-1.4").expect("write");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_ready = false;
    while Instant::now() < deadline {
        if let Ok(WatchEvent::Ready(entry)) = watcher.receiver().recv_timeout(Duration::from_millis(100))
            && entry.file_name == "スキャン 01.pdf"
        {
            got_ready = true;
            break;
        }
    }
    assert!(got_ready, "watcher should emit Ready once the file stabilizes");

    fs::remove_file(&file).expect("remove");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_removed = false;
    while Instant::now() < deadline {
        if let Ok(WatchEvent::Removed(path)) = watcher.receiver().recv_timeout(Duration::from_millis(100))
            && path == file
        {
            got_removed = true;
            break;
        }
    }
    assert!(got_removed, "watcher should emit Removed after deletion");
    watcher.stop();
}

#[test]
fn thumbnail_cache_stores_and_prunes_by_capacity() {
    let dir = tempfile::tempdir().expect("cache dir");
    let cache = ThumbnailCache::open(dir.path(), 10).expect("open cache");
    let k1 = ThumbnailKey::for_entry(dir.path().join("a.pdf").as_path(), 100, None, 256);
    let k2 = ThumbnailKey::for_entry(dir.path().join("b.pdf").as_path(), 200, None, 256);

    cache.put(&k1, b"123456").expect("put k1");
    assert_eq!(cache.get(&k1).as_deref(), Some(b"123456".as_slice()));
    std::thread::sleep(Duration::from_millis(20));
    cache.put(&k2, b"abcdef").expect("put k2");
    assert!(cache.get(&k2).is_some());
    assert!(cache.get(&k1).is_none(), "older entry should be pruned once over capacity");
}
