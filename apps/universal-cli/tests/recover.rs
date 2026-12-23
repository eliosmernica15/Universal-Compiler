use std::process::Command;

#[test]
fn recover_inspects_then_rolls_back_an_interrupted_transaction() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-recover-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let destination = root.join("output");
    let staging = root.join(".staging");
    std::fs::create_dir(&destination).unwrap();
    std::fs::write(destination.join("keep.txt"), "original").unwrap();
    std::fs::create_dir(&staging).unwrap();
    std::fs::write(staging.join("partial.txt"), "partial").unwrap();
    std::fs::write(
        root.join(".universal-transaction-tx-cli.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema_version":1,
            "transaction_id":"tx-cli",
            "operation":"replace-scaffold",
            "destination":destination,
            "staging":staging,
            "backup":null,
            "phase":"staged",
            "process_id":1,
            "created_at_unix_ms":1
        }))
        .unwrap(),
    )
    .unwrap();

    let inspected = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["recover", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        inspected.status.success(),
        "recover inspection failed: {}",
        String::from_utf8_lossy(&inspected.stderr)
    );
    let inspected: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(inspected["data"]["dry_run"], true);
    assert_eq!(
        inspected["data"]["recovered"][0]["action"],
        "discarded-staging"
    );
    assert!(staging.exists());
    assert!(root.join(".universal-transaction-tx-cli.json").exists());

    let unconfirmed = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["recover", root.to_str().unwrap(), "--run", "--json"])
        .output()
        .unwrap();
    assert_eq!(unconfirmed.status.code(), Some(7));

    let recovered = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "recover",
            root.to_str().unwrap(),
            "--run",
            "--confirm",
            "UNIVERSAL-RECOVER-CONFIRMED",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        recovered.status.success(),
        "recover run failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert!(!staging.exists());
    assert!(!root.join(".universal-transaction-tx-cli.json").exists());
    assert_eq!(
        std::fs::read_to_string(destination.join("keep.txt")).unwrap(),
        "original"
    );

    std::fs::remove_dir_all(root).unwrap();
}
