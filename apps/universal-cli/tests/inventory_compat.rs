//! CLI acceptance tests for `inventory`, the matrix form of `compatibility`,
//! and the `convert --target` fan-out shorthand.

use std::process::Command;

fn root(label: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        ".universal-inventory-compat-{label}-{}-{nonce}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    path
}

fn mixed_project(root: &std::path::Path) {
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
    std::fs::write(
        root.join("Legacy.cs"),
        "public class Legacy { public int Value; }\n",
    )
    .unwrap();
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn inventory_command_reports_mixed_language_groups() {
    let root = root("inventory");
    mixed_project(&root);
    let output = run(&["inventory", root.to_str().unwrap(), "--json"]);
    assert!(
        output.status.success(),
        "inventory failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["ok"], true);
    let data = &payload["data"];
    let groups: Vec<&str> = data["language_groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|group| group["language"].as_str())
        .collect();
    assert!(groups.contains(&"typescript"));
    assert!(groups.contains(&"python"));
    assert!(groups.contains(&"csharp"));
    assert_eq!(data["files"].as_array().unwrap().len(), 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn compatibility_matrix_allows_python_source_to_python_target() {
    let root = root("matrix-python-python");
    mixed_project(&root);
    // Python -> Python has behavior acceptance evidence
    // (`behavior.rs::python_to_python_preserves_behavior`), so the fail
    // policy allows it. The identified-only C# file is not convertible
    // and is excluded from the default selection (reported by `inventory`).
    let output = run(&[
        "compatibility",
        "--inventory",
        root.to_str().unwrap(),
        "--sources",
        "typescript,python",
        "--targets",
        "python",
        "--json",
    ]);
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["data"]["blocked_cells"], 0);
    let cells = payload["data"]["cells"].as_array().unwrap();
    assert!(cells.iter().any(|cell| cell["source_language"] == "python"
        && cell["target_id"] == "python-dataclasses-module"
        && cell["status"] == "PARTIAL"
        && cell["tested_pair"] == true));
    assert!(!cells.iter().any(|cell| cell["source_language"] == "csharp"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn compatibility_matrix_passes_for_tested_sources() {
    let root = root("matrix-ok");
    mixed_project(&root);
    let output = run(&[
        "compatibility",
        "--inventory",
        root.to_str().unwrap(),
        "--sources",
        "typescript,python",
        "--targets",
        "rust,go",
        "--json",
    ]);
    assert!(
        output.status.success(),
        "matrix failed: {} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["data"]["blocked_cells"], 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn convert_target_shorthand_fans_out_to_three_targets() {
    let root = root("shorthand");
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let output = run(&[
        "convert",
        source.to_str().unwrap(),
        "--target",
        "python",
        "--target",
        "rust",
        "--target",
        "go",
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        output.status.success(),
        "convert failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out.join("python/m.py").is_file());
    assert!(out.join("rust/lib.rs").is_file());
    assert!(out.join("go/m.go").is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn convert_target_shorthand_rejects_spec_conflict() {
    let root = root("conflict");
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let spec = root.join("spec.toml");
    std::fs::write(
        &spec,
        "schema_version = 1\n\n[project]\nname = \"x\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let output = run(&[
        "convert",
        source.to_str().unwrap(),
        "--spec",
        spec.to_str().unwrap(),
        "--target",
        "rust",
    ]);
    assert_eq!(output.status.code(), Some(2));
    std::fs::remove_dir_all(root).unwrap();
}
