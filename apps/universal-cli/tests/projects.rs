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
    // Convert, accept all inventory components and language groups, choose
    // the Rust module target, accept the suggested source language, decline
    // dependency-resolver and validator plugins, accept the default output
    // directory, and confirm. (Prompt sequence changed deliberately for the
    // inventory-driven wizard: components then languages are prompted before
    // targets; assertion intent is unchanged.)
    // Lines: convert, all components, all languages, Rust module target,
    // suggested source language, no resolver, no validator, default output,
    // confirm.
    let input = ["2", "", "", "4", "", "", "", "", "y"].join("\n") + "\n";
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Detected source components:"), "{stdout}");
    assert!(stdout.contains("Language groups:"), "{stdout}");
    assert!(stdout.contains("Selected 1 source file(s)"), "{stdout}");
    assert!(stdout.contains("Compatible target languages"), "{stdout}");
    assert!(stdout.contains("Compatibility matrix:"), "{stdout}");
    assert!(stdout.contains("Preflight:"), "{stdout}");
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
fn wizard_converts_a_mixed_project_through_the_v2_route() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-wizard-mixed-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("app.ts"),
        "export function answer(): number {\n  return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("service.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    // A manifest makes the working directory itself the project root, so the
    // wizard goes straight to the operation menu instead of prompting for a
    // project path (which would consume the first scripted answer).
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"wizard-mixed","private":true}"#,
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Convert; accept all components and languages; choose the Rust module
    // target; the mixed selection takes the version-2 route, so no
    // source-language/plugin prompts follow; accept the default output and
    // confirm.
    let input = ["2", "", "", "4", "", "y"].join("\n") + "\n";
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "wizard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Detected source components:"), "{stdout}");
    assert!(stdout.contains("Language groups:"), "{stdout}");
    assert!(stdout.contains("typescript"), "{stdout}");
    assert!(stdout.contains("python"), "{stdout}");
    assert!(stdout.contains("Compatibility matrix:"), "{stdout}");
    assert!(stdout.contains("Preflight:"), "{stdout}");
    assert!(stdout.contains("Conversion completed"), "{stdout}");
    let generated = root.parent().unwrap().join(format!(
        "{}-universal-output",
        root.file_name().unwrap().to_string_lossy()
    ));
    // Each language group is its own subproject under the selected target
    // directory (the legacy `backend` role names the version-2 output).
    assert!(
        generated
            .join("backend/typescript/backend/lib.rs")
            .is_file(),
        "missing TypeScript group output: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        generated.join("backend/python/backend/lib.rs").is_file(),
        "missing Python group output"
    );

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
