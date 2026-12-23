use std::io::Write;
use std::process::Command;

#[test]
fn projects_command_lists_manifest_backed_candidates() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-projects-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("frontend")).unwrap();
    std::fs::create_dir_all(root.join("service")).unwrap();
    std::fs::create_dir_all(root.join("js-service")).unwrap();
    std::fs::create_dir_all(root.join("shared")).unwrap();
    std::fs::create_dir_all(root.join("common")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"workspaces":["frontend","js-service"]}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("frontend").join("package.json"),
        r#"{"name":"frontend","dependencies":{"js-service":"workspace:*","shared":"file:../shared"}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("service").join("Cargo.toml"),
        "[package]\nname=\"service\"\n\n[dependencies]\ncommon = { path = \"../common\" }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("js-service").join("package.json"),
        r#"{"name":"js-service"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("shared").join("package.json"),
        r#"{"name":"shared"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("common").join("Cargo.toml"),
        "[package]\nname=\"common\"\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["projects", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "projects command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let projects = result["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 6);
    assert!(projects.contains(&serde_json::json!("package.json")));
    assert!(projects.contains(&serde_json::json!("frontend/package.json")));
    assert!(projects.contains(&serde_json::json!("js-service/package.json")));
    assert!(projects.contains(&serde_json::json!("shared/package.json")));
    assert!(projects.contains(&serde_json::json!("service/Cargo.toml")));
    assert!(projects.contains(&serde_json::json!("common/Cargo.toml")));
    assert_eq!(
        result["workspace_members"],
        serde_json::json!(["frontend/package.json", "js-service/package.json"])
    );
    assert_eq!(
        result["local_dependency_edges"],
        serde_json::json!([
            {
                "source_manifest": "frontend/package.json",
                "target_manifest": "js-service/package.json",
                "dependency": "js-service"
            },
            {
                "source_manifest": "frontend/package.json",
                "target_manifest": "shared/package.json",
                "dependency": "shared"
            },
            {
                "source_manifest": "service/Cargo.toml",
                "target_manifest": "common/Cargo.toml",
                "dependency": "common"
            }
        ])
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wizard_can_select_a_nested_project_root() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-wizard-project-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let nested = root.join("nested project");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("package.json"), "{}").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"1\n1\n").unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&format!(
        "Root: {}",
        nested.canonicalize().unwrap().display()
    )));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wizard_accepts_a_quoted_path_with_spaces_when_no_manifest_is_found() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-wizard-path-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let selected = root.join("typed project");
    std::fs::create_dir_all(&selected).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"\"typed project\"\n1\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(&format!(
        "Root: {}",
        selected.canonicalize().unwrap().display()
    )));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wizard_converts_a_project_through_multi_select_targets() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-wizard-convert-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("models.ts"),
        "export interface WizardModel { id: number; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"wizard-project","dependencies":{"express":"^4"}}"#,
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Convert, select the TypeScript component, choose the Rust module target,
    // accept the suggested source language, decline dependency-resolver and
    // validator plugins, accept the default output directory, and confirm.
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"2\n2\n4\n\n\n\n\ny\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Detected source components:"), "{stdout}");
    assert!(stdout.contains("Compatible target languages"), "{stdout}");
    assert!(stdout.contains("Dependency mapping:"), "{stdout}");
    assert!(stdout.contains("express (npm -> cargo)"), "{stdout}");
    assert!(stdout.contains("Conversion plan preview:"), "{stdout}");
    assert!(stdout.contains("Conversion completed"), "{stdout}");
    let generated = root.parent().unwrap().join(format!(
        "{}-universal-output",
        root.file_name().unwrap().to_string_lossy()
    ));
    assert!(generated.join("backend/models.rs").is_file());

    std::fs::remove_dir_all(&generated).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wizard_accepts_quoted_path_for_different_project_action() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-wizard-alternate-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    let selected = root.join("alternate project");
    std::fs::create_dir_all(&selected).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"4\n\"alternate project\"\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(&format!(
        "Root: {}",
        selected.canonicalize().unwrap().display()
    )));

    std::fs::remove_dir_all(root).unwrap();
}
