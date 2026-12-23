use std::process::Command;

#[test]
fn convert_command_generates_both_selected_dto_targets() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-convert-test-{}-{nonce}",
        std::process::id()
    ));
    let source = root.join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface User { id: string; }",
    )
    .unwrap();
    let spec = root.join("universal.toml");
    std::fs::write(
        &spec,
        r#"schema_version = 1

[project]
name = "multi-dto"
mode = "convert"

[targets.backend]
language = "python"
framework = "pydantic"
platform = "server"

[targets.shared]
language = "rust"
platform = "library"

[output]
strategy = "new-directory"
"#,
    )
    .unwrap();
    let output_path = root.join("generated");

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            output_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "convert command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["data"]["target"], "python-pydantic,rust-struct");
    assert_eq!(result["data"]["parse_cache_status"], "miss");
    assert_eq!(
        result["data"]["generation_cache_status"],
        "backend:miss,shared:miss"
    );
    assert!(output_path.join("backend/models.py").is_file());
    assert!(output_path.join("shared/models.rs").is_file());
    assert_eq!(
        result["data"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|file| file.as_str().unwrap().starts_with("shared/"))
            .count(),
        1
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn convert_command_runs_a_semantic_module_conversion() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-module-convert-test-{}-{nonce}",
        std::process::id()
    ));
    let source = root.join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface User { id: number; name: string; }\nexport function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let spec = root.join("universal.toml");
    std::fs::write(
        &spec,
        r#"schema_version = 1

[project]
name = "module-conversion"
mode = "convert"

[targets.backend]
language = "python"
framework = "dataclasses"
platform = "server"

[targets.shared]
language = "rust"
framework = "module"
platform = "library"

[output]
strategy = "new-directory"
"#,
    )
    .unwrap();
    let output_path = root.join("generated");

    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            output_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "module convert failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["data"]["target"], "python-dataclasses,rust-module");
    assert_eq!(result["data"]["declaration_count"], 2);
    assert!(
        result["data"]["output_cache_status"]
            .as_str()
            .is_some_and(|status| status.contains("miss")),
        "{result}"
    );
    assert!(output_path.join("backend/models.py").is_file());
    assert!(output_path.join("shared/models.rs").is_file());
    assert!(output_path.join("shared/Cargo.toml").is_file());
    assert!(result["data"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|file| file == "shared/models.rs"));

    let report_output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["report", output_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        report_output.status.success(),
        "report command failed: {}",
        String::from_utf8_lossy(&report_output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&report_output.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert!(
        report["artifacts"]["project-inventory.json"].is_object(),
        "the CLI report must surface the optional project inventory: {report}"
    );

    std::fs::remove_dir_all(root).unwrap();
}
