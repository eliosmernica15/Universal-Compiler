use std::process::Command;

#[test]
fn validate_detects_generated_dtos_and_compiles_shared_rust_after_confirmation() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-test-{}-{nonce}-{unique}",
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
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-missing-toolchain-{}-{nonce}-{unique}",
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
fn validate_compiles_generated_rust_module_crate() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-rust-crate-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let backend = root.join("backend");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::write(
        backend.join("Cargo.toml"),
        "[package]\nname = \"module-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib.rs\"\n\n[dependencies]\n",
    )
    .unwrap();
    std::fs::write(
        backend.join("lib.rs"),
        "mod types;\n\npub fn total(items: &[types::Item]) -> i64 {\n    items.iter().map(|item| item.amount).sum()\n}\n",
    )
    .unwrap();
    std::fs::write(
        backend.join("types.rs"),
        "pub struct Item {\n    pub amount: i64,\n}\n",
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
    assert_eq!(result["rust_backend_present"], true);
    assert_eq!(result["go_backend_present"], false);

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
        "confirmed crate validation failed: {}\nstdout: {}",
        String::from_utf8_lossy(&validated.stderr),
        String::from_utf8_lossy(&validated.stdout)
    );
    let result: serde_json::Value = serde_json::from_slice(&validated.stdout).unwrap();
    assert_eq!(result["build_status"], "passed");
    assert!(
        result["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| { command["name"] == "rustc" && command["target"] == "backend/lib.rs" }),
        "the Rust module crate was not compiled: {result}"
    );

    std::fs::write(backend.join("lib.rs"), "pub fn broken( {\n").unwrap();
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
    assert_eq!(result["build_status"], "failed");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn validate_builds_go_output_published_under_shared() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-go-shared-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("go.mod"), "module shared\n\ngo 1.21\n").unwrap();
    std::fs::write(
        shared.join("types.go"),
        "package shared\n\nfunc Add(left, right int) int {\n\treturn left + right\n}\n",
    )
    .unwrap();

    let inspected = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["validate", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(result["go_backend_present"], true);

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
    let result: serde_json::Value = serde_json::from_slice(&validated.stdout).unwrap();
    match result["build_status"].as_str() {
        Some("passed") => {
            assert!(validated.status.success());
            assert!(
                result["commands"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|command| {
                        command["name"] == "go"
                            && command["working_directory"]
                                .as_str()
                                .is_some_and(|directory| {
                                    directory.replace('\\', "/").ends_with("/shared")
                                })
                    }),
                "the shared Go module was not built: {result}"
            );
        }
        Some("toolchain-missing") => assert_eq!(validated.status.code(), Some(5)),
        status => panic!("unexpected Go validation status: {status:?}"),
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn convert_source_language_selects_one_frontend_in_a_mixed_project() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-source-language-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let source = root.join("source");
    let destination = root.join("generated");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("app.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    std::fs::write(
        source.join("helper.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    let spec = root.join("spec.toml");
    std::fs::write(
        &spec,
        "schema_version = 1\n\n[project]\nname = \"mixed-app\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();

    let without_selection = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!without_selection.status.success());
    assert!(
        String::from_utf8_lossy(&without_selection.stderr).contains("explicit source language"),
        "unexpected mixed-language error: {}",
        String::from_utf8_lossy(&without_selection.stderr)
    );
    assert!(!destination.exists());

    let invalid = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            destination.to_str().unwrap(),
            "--source-language",
            "ruby",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr)
        .contains("expected one of typescript, javascript, python, go"));

    // The option belongs to `convert`; other commands reject it instead of ignoring it.
    let misplaced = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["plan", "--source-language", "go"])
        .output()
        .unwrap();
    assert_eq!(misplaced.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&misplaced.stderr)
            .contains("--source-language is valid only for `convert`"),
        "unexpected rejection: {}",
        String::from_utf8_lossy(&misplaced.stderr)
    );

    for language in ["typescript", "python"] {
        let selected_destination = root.join(format!("generated-{language}"));
        let selected = Command::new(env!("CARGO_BIN_EXE_universal"))
            .args([
                "convert",
                source.to_str().unwrap(),
                "--spec",
                spec.to_str().unwrap(),
                "--output",
                selected_destination.to_str().unwrap(),
                "--source-language",
                language,
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            selected.status.success(),
            "--source-language {language} failed: {}",
            String::from_utf8_lossy(&selected.stderr)
        );
        assert!(selected_destination.join("backend/lib.rs").is_file());
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_validation_does_not_create_bytecode_in_generated_output() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-validate-python-{}-{nonce}-{unique}",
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
