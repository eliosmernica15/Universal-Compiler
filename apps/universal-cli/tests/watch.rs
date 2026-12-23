use std::process::Command;

#[test]
fn watch_once_reports_a_plan_for_the_current_fingerprint() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-watch-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("models.ts"),
        "export interface WatchModel { id: string; }\n",
    )
    .unwrap();
    let spec = root.join("universal.toml");
    std::fs::write(
        &spec,
        "schema_version = 1\n\n[project]\nname = \"watch\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "watch",
            root.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--once",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "watch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "planned");
    assert_eq!(report["plan"]["mode"], "convert");
    let plan_id = report["plan"]["plan_id"].as_str().unwrap();
    assert_eq!(plan_id.len(), 64);

    let invalid = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["analyze", root.to_str().unwrap(), "--once"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("--once is valid only for `watch`"));

    let cache = std::env::temp_dir()
        .join(".universal-cache")
        .join("v1")
        .join(plan_id);
    if cache.exists() {
        std::fs::remove_dir_all(cache).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}
