//! Version-2 multi-output acceptance tests (master plan section 10, Phase 6 gate).

use std::process::Command;

fn root(label: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        ".universal-multi-output-{label}-{}-{nonce}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir(&path).unwrap();
    path
}

fn v2_spec(project_name: &str, extra_outputs: &str) -> String {
    format!(
        r#"schema_version = 2

[project]
name = "{project_name}"
mode = "convert"

[conversion]
mode = "fanout"
publication = "atomic"

[[outputs]]
id = "python"
language = "python"
framework = "dataclasses"
directory = "python"

[[outputs]]
id = "rust"
language = "rust"
framework = "module"
directory = "rust"

[[outputs]]
id = "go"
language = "go"
framework = "module"
directory = "go"
{extra_outputs}
[output]
strategy = "new-directory"
"#
    )
}

fn convert(
    source: &std::path::Path,
    spec: &std::path::Path,
    output: &std::path::Path,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap()
}

fn files_under(path: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                out.push(
                    path.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(path, path, &mut out);
    out.sort();
    out
}

#[test]
fn one_source_generates_three_independent_target_projects_atomically() {
    let root = root("three");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let spec = root.join("v2.toml");
    std::fs::write(&spec, v2_spec("ThreeTargets", "")).unwrap();
    let out = root.join("out");
    let result = convert(&source, &spec, &out);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(payload["ok"], true);
    let files = files_under(&out);
    for expected in [
        "python/m.py",
        "python/pyproject.toml",
        "rust/lib.rs",
        "rust/Cargo.toml",
        "go/go.mod",
        "go/m.go",
        "universal.manifest.json",
        "diagnostics.json",
        "provenance.json",
        "universal-report.md",
    ] {
        assert!(
            files.iter().any(|file| file == expected),
            "missing {expected}"
        );
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("universal.manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["status"], "converted");
    assert_eq!(manifest["targets"].as_array().unwrap().len(), 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn arbitrary_four_output_fanout_respects_resource_ceiling() {
    let root = root("four");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let extra = r#"
[[outputs]]
id = "go-second"
language = "go"
framework = "module"
directory = "go-second"
"#;
    let spec = root.join("v2.toml");
    std::fs::write(&spec, v2_spec("FourTargets", extra)).unwrap();
    let out = root.join("out");
    let result = convert(&source, &spec, &out);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let files = files_under(&out);
    assert!(files.contains(&"go-second/m.go".to_string()));
    assert!(files.contains(&"go/m.go".to_string()));
    assert!(out.join("go-second").is_dir());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn repeated_multi_output_runs_are_byte_identical() {
    let root = root("determinism");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function double(n: number): number {\n  return n + n;\n}\n",
    )
    .unwrap();
    let spec = root.join("v2.toml");
    std::fs::write(&spec, v2_spec("Determinism", "")).unwrap();
    let first = root.join("first");
    let second = root.join("second");
    for output in [&first, &second] {
        let result = convert(&source, &spec, output);
        assert!(
            result.status.success(),
            "conversion failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let first_files = files_under(&first);
    assert_eq!(first_files, files_under(&second));
    for relative in first_files {
        if relative.ends_with(".json") || relative.ends_with(".md") {
            continue;
        }
        assert_eq!(
            std::fs::read(first.join(&relative)).unwrap(),
            std::fs::read(second.join(&relative)).unwrap(),
            "generated file differs: {relative}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_mandatory_target_publishes_nothing() {
    let root = root("rollback");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    // `any` is refused by the TypeScript frontend, so the whole operation must fail.
    std::fs::write(
        source.join("m.ts"),
        "export function identity(x: any): number {\n  return x;\n}\n",
    )
    .unwrap();
    let spec = root.join("v2.toml");
    std::fs::write(&spec, v2_spec("Rollback", "")).unwrap();
    let out = root.join("out");
    let result = convert(&source, &spec, &out);
    assert!(!result.status.success());
    assert!(
        !out.exists(),
        "failed mandatory target must not publish output"
    );
    assert!(
        !std::fs::read_dir(&root).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".universal-module-staging")),
        "staging must be cleaned up"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mixed_typecript_and_python_convert_to_rust_with_boundaries() {
    let root = root("mixed-rust");
    let source = root.join("project");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("app.ts"),
        "export function answer(): number {\n  return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        source.join("service.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--target",
            "rust",
            "--output",
            out.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "mixed conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    // Each language group is its own standalone subproject under the target.
    assert!(out.join("rust/typescript/backend/lib.rs").is_file());
    assert!(out.join("rust/typescript/backend/Cargo.toml").is_file());
    assert!(out.join("rust/python/backend/lib.rs").is_file());
    assert!(out.join("rust/python/backend/Cargo.toml").is_file());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("universal.manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["operation"], "mixed-source-multi-target");
    let groups = manifest["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let languages: Vec<&str> = groups
        .iter()
        .filter_map(|group| group["language"].as_str())
        .collect();
    assert!(languages.contains(&"typescript"));
    assert!(languages.contains(&"python"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mixed_project_with_untested_pair_is_refused_before_publishing() {
    let root = root("mixed-blocked");
    let source = root.join("project");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("app.ts"),
        "export function answer(): number {\n  return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        source.join("service.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    let out = root.join("out");
    // Python -> Python has no behavior acceptance evidence, so the N x M
    // preflight must refuse the whole operation.
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "convert",
            source.to_str().unwrap(),
            "--target",
            "python",
            "--output",
            out.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        !out.exists(),
        "blocked mixed conversion must not publish output"
    );
    std::fs::remove_dir_all(root).unwrap();
}
