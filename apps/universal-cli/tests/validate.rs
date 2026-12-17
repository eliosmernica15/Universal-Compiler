use std::process::Command;

#[test]
fn validate_detects_generated_dtos_and_compiles_shared_rust_after_confirmation() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-test-{}-{nonce}",
        std::process::id()
    ));
    let backend = root.join("backend");
    let shared = root.join("shared");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(backend.join("models.py"), "class Model:\n    id: str\n").unwrap();
    std::fs::write(
        shared.join("models.rs"),
        "pub struct Model { pub id: String }\n",
    )
    .unwrap();

    let inspected = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["validate", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        inspected.status.success(),
        "output inspection failed: {}",
        String::from_utf8_lossy(&inspected.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(result["python_backend_present"], true);
    assert_eq!(result["rust_backend_present"], true);
    assert_eq!(result["backend_present"], true);
    assert_eq!(result["build_status"], "not-run");

    std::fs::remove_file(backend.join("models.py")).unwrap();
    let unconfirmed = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "validate",
            root.to_str().unwrap(),
            "--run",
            "--allow-execution",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!unconfirmed.status.success());
    assert!(String::from_utf8_lossy(&unconfirmed.stderr)
        .contains("--confirm UNIVERSAL-VALIDATE-CONFIRMED is required"));

    let validated = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "validate",
            root.to_str().unwrap(),
            "--run",
            "--allow-execution",
            "--confirm",
            "UNIVERSAL-VALIDATE-CONFIRMED",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        validated.status.success(),
        "confirmed output validation failed: {}",
        String::from_utf8_lossy(&validated.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&validated.stdout).unwrap();
    assert_eq!(result["build_status"], "passed");
    assert_eq!(result["test_status"], "not-run");
    assert_eq!(result["commands"][0]["name"], "rustc");
    assert_eq!(result["commands"][0]["target"], "shared/models.rs");
    assert_eq!(result["toolchains"]["node"], "not-required");
    assert_eq!(result["toolchains"]["python"], "not-required");

    std::fs::write(shared.join("models.rs"), "pub struct Model { pub id: }\n").unwrap();
    let failed = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "validate",
            root.to_str().unwrap(),
            "--run",
            "--allow-execution",
            "--confirm",
            "UNIVERSAL-VALIDATE-CONFIRMED",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(6));
    let result: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["status"], "validation-failed");
    assert_eq!(result["build_status"], "failed");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn validate_reports_missing_rust_toolchain_with_a_distinct_exit_code() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-missing-toolchain-{}-{nonce}",
        std::process::id()
    ));
    let shared = root.join("shared");
    let empty_path = root.join("empty-path");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir(&empty_path).unwrap();
    std::fs::write(
        shared.join("models.rs"),
        "pub struct Model { pub id: String }\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "validate",
            root.to_str().unwrap(),
            "--run",
            "--allow-execution",
            "--confirm",
            "UNIVERSAL-VALIDATE-CONFIRMED",
            "--json",
        ])
        .env("PATH", empty_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["status"], "validation-failed");
    assert_eq!(result["build_status"], "toolchain-missing");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_validation_does_not_create_bytecode_in_generated_output() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-python-{}-{nonce}",
        std::process::id()
    ));
    let backend = root.join("backend");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::write(backend.join("models.py"), "class Model:\n    id: str\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "validate",
            root.to_str().unwrap(),
            "--run",
            "--allow-execution",
            "--confirm",
            "UNIVERSAL-VALIDATE-CONFIRMED",
            "--json",
        ])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    match result["build_status"].as_str() {
        Some("passed") => assert!(output.status.success()),
        Some("toolchain-missing") => assert_eq!(output.status.code(), Some(5)),
        status => panic!("unexpected Python validation status: {status:?}"),
    }
    assert!(!backend.join("__pycache__").exists());
    assert_eq!(
        result["commands"][0]["args"][0], "-I",
        "Python validation must isolate the interpreter from project imports"
    );

    std::fs::remove_dir_all(root).unwrap();
}
