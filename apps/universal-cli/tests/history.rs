use std::process::Command;

#[test]
fn history_command_lists_persistent_report_manifests() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-history-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let report = root.join("nested").join("output");
    std::fs::create_dir_all(&report).unwrap();
    std::fs::write(
        report.join("universal.manifest.json"),
        r#"{"schema_version":1,"status":"converted","operation":"typescript-interface-to-rust-struct","target":"rust-struct","source_fingerprint":"source","config_fingerprint":"config","build_status":"not-run","test_status":"not-run"}"#,
    )
    .unwrap();
    std::fs::write(report.join("universal-report.md"), "# Report").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["history", root.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "history command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["history"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["history"][0]["operation"],
        "typescript-interface-to-rust-struct"
    );
    assert_eq!(result["history"][0]["target"], "rust-struct");
    assert_eq!(result["history"][0]["has_report"], true);

    let invalid_options = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["history", root.to_str().unwrap(), "--allow-destructive"])
        .output()
        .unwrap();
    assert!(!invalid_options.status.success());
    assert!(String::from_utf8_lossy(&invalid_options.stderr)
        .contains("history accepts only an optional directory path and --json"));

    std::fs::remove_dir_all(root).unwrap();
}
