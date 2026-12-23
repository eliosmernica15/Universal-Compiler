use std::process::Command;

fn temporary_root() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-compare-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

#[test]
fn compare_command_reports_added_removed_modified_and_unchanged_files() {
    let root = temporary_root();
    let first = root.join("first");
    let second = root.join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(first.join("same.txt"), "same").unwrap();
    std::fs::write(second.join("same.txt"), "same").unwrap();
    std::fs::write(first.join("changed.txt"), "old").unwrap();
    std::fs::write(second.join("changed.txt"), "new").unwrap();
    std::fs::write(first.join("removed.txt"), "removed").unwrap();
    std::fs::write(second.join("added.txt"), "added").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "compare",
            first.to_str().unwrap(),
            second.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "compare failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["file_changes"]["added_count"], 1);
    assert_eq!(report["file_changes"]["removed_count"], 1);
    assert_eq!(report["file_changes"]["modified_count"], 1);
    assert_eq!(report["file_changes"]["unchanged_count"], 1);
    assert_eq!(report["file_changes"]["added_paths"][0], "added.txt");
    std::fs::remove_dir_all(root).unwrap();
}
