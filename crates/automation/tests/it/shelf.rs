use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pdfcraft_automation::file_access::AutomationRoots;
use pdfcraft_automation::{Automation, Content, tools};
use serde_json::{Value, json};

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pdfcraft-auto-shelf-{label}-{}-{n}", std::process::id()));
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

fn call_json(auto: &mut Automation, name: &str, args: Value) -> Value {
    let out = auto.call(name, &args).unwrap_or_else(|e| panic!("{name} failed: {e}"));
    match out.into_iter().next() {
        Some(Content::Json(v)) => v,
        other => panic!("{name}: expected JSON content, got {other:?}"),
    }
}

fn write_blank_pdf(path: &Path, pages: usize) {
    let mut doc = pdfcraft_cos::Document::new_empty();
    for i in 0..pages {
        pdfcraft_organize::insert_blank_page(&mut doc, i, 595.0, 842.0).expect("insert blank page");
    }
    let bytes = pdfcraft_cos::write_full(&doc, &pdfcraft_cos::SaveOptions::default()).expect("write_full");
    fs::write(path, bytes).expect("write pdf");
}

#[test]
fn shelf_tools_list_stack_unstack_and_move_within_roots() {
    let root = TestDir::new("e2e");
    let in_dir = root.path().join("取り込み");
    let out_dir = root.path().join("出力");
    let done_dir = root.path().join("完了");
    fs::create_dir_all(&in_dir).expect("mkdir in");
    fs::create_dir_all(&out_dir).expect("mkdir out");
    fs::create_dir_all(&done_dir).expect("mkdir done");

    let pdf_a = in_dir.join("請求書 A.pdf");
    let pdf_b = in_dir.join("請求書 B.pdf");
    write_blank_pdf(&pdf_a, 2);
    write_blank_pdf(&pdf_b, 1);

    let roots = AutomationRoots::new(Some(root.path()), Some(root.path())).expect("roots").expect("some");
    let mut auto = Automation::new().with_root(root.path()).expect("with_root").with_automation_roots(Some(roots));

    let listed = call_json(&mut auto, "shelf_list", json!({ "dir": in_dir.to_string_lossy() }));
    assert_eq!(listed["count"], 2);

    let stacked_path = out_dir.join("束ね済み.pdf");
    let stacked = call_json(
        &mut auto,
        "shelf_stack",
        json!({
            "sources": [pdf_a.to_string_lossy(), pdf_b.to_string_lossy()],
            "out": stacked_path.to_string_lossy(),
        }),
    );
    assert_eq!(stacked["total_pages"], 3);
    assert!(pdf_a.exists() && pdf_b.exists(), "sources kept by default");

    let split_dir = out_dir.join("分割");
    fs::create_dir_all(&split_dir).expect("mkdir split");
    let unstacked = call_json(
        &mut auto,
        "shelf_unstack",
        json!({
            "source": stacked_path.to_string_lossy(),
            "out_dir": split_dir.to_string_lossy(),
        }),
    );
    assert_eq!(unstacked["count"], 3);

    let moved = call_json(
        &mut auto,
        "shelf_move",
        json!({
            "source": stacked_path.to_string_lossy(),
            "dest_dir": done_dir.to_string_lossy(),
        }),
    );
    assert!(!stacked_path.exists());
    assert!(Path::new(moved["destination"].as_str().expect("dest str")).exists());
}

#[test]
fn shelf_tools_refuse_escape_and_write_from_read_only_root() {
    let read_dir = TestDir::new("ro");
    let write_dir = TestDir::new("rw");
    let pdf = read_dir.path().join("readonly.pdf");
    write_blank_pdf(&pdf, 1);

    let roots = AutomationRoots::new(Some(read_dir.path()), Some(write_dir.path())).expect("roots").expect("some");
    let mut auto = Automation::new().with_automation_roots(Some(roots));

    assert!(auto.call("shelf_list", &json!({ "dir": write_dir.path().to_string_lossy() })).is_err());
    assert!(
        auto.call("shelf_move", &json!({ "source": pdf.to_string_lossy(), "dest_dir": write_dir.path().to_string_lossy() })).is_err(),
        "moving out of read-only root must be rejected"
    );
    assert!(
        auto.call(
            "shelf_unstack",
            &json!({
                "source": pdf.to_string_lossy(),
                "out_dir": write_dir.path().to_string_lossy(),
                "remove_source": true,
            })
        )
        .is_err(),
        "removing source inside read-only root must be rejected"
    );
    assert!(tools().iter().any(|t| t.name == "shelf_list"));
}
