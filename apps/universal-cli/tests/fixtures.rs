//! Checked-in real-world fixture conversions.
//!
//! Each fixture is an original, self-contained project with a README, source
//! files, a conversion spec and expected behavior. Tests assert observable
//! output (executed Python, compiled Rust, or structured refusal), not merely
//! that a manifest exists.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temporary_root() -> PathBuf {
    // The wall clock can be coarse (notably on Windows/macOS CI), so two parallel
    // tests may read the same nanosecond. A process-wide counter keeps paths unique.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-fixture-test-{}-{nonce}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn copy_directory(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_directory(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn convert(source: &Path, spec: &Path, output: &Path) -> Output {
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

fn assert_convert_succeeded(output: &Output, destination: &Path) -> serde_json::Value {
    assert!(
        output.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert!(destination.is_dir(), "destination was not published");
    result
}

fn compile_rust(root: &Path, library: &Path, crate_name: &str) {
    let compile = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--emit=metadata",
            &format!("--crate-name={crate_name}"),
            "--out-dir",
        ])
        .arg(root)
        .arg(library)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
}

#[test]
fn typescript_multimodule_fixture_converts_to_executable_python_and_compilable_rust() {
    let root = temporary_root();
    let fixture = fixture("typescript_multimodule");
    let source = root.join("source");
    copy_directory(&fixture.join("src"), &source);

    let python_output = root.join("python");
    let result = convert(&source, &fixture.join("specs/python.toml"), &python_output);
    let result = assert_convert_succeeded(&result, &python_output);
    assert_eq!(result["data"]["target"], "python-dataclasses");
    let python = Command::new("python")
        .args([
            "-I",
            "-B",
            "-c",
            "import sys; sys.path.insert(0, '.'); \
             from backend.models.order import Order; \
             from backend.models.user import Role, User, displayName; \
             from backend.services.pricing import classify, totalOf; \
             assert displayName(User('u', 'n', [Order('o', 2.0)])) == 'n'; \
             assert totalOf([Order('o', 2.0), Order('p', 3.0)]) == 5; \
             assert classify(1) == 'positive'; \
             assert classify(-1) == 'other'; \
             assert Role.Admin != Role.Member",
        ])
        .current_dir(&python_output)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "generated Python failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );

    let rust_output = root.join("rust");
    let result = convert(&source, &fixture.join("specs/rust.toml"), &rust_output);
    let result = assert_convert_succeeded(&result, &rust_output);
    assert_eq!(result["data"]["target"], "rust-module");
    compile_rust(
        &root,
        &rust_output.join("backend/lib.rs"),
        "universal_typescript_multimodule",
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_multipackage_fixture_converts_to_compilable_rust() {
    let root = temporary_root();
    let fixture = fixture("python_multipackage");
    let source = root.join("source");
    copy_directory(&fixture.join("app"), &source);

    let rust_output = root.join("rust");
    let result = convert(&source, &fixture.join("specs/rust.toml"), &rust_output);
    let result = assert_convert_succeeded(&result, &rust_output);
    assert_eq!(result["data"]["target"], "rust-module");
    compile_rust(
        &root,
        &rust_output.join("backend/lib.rs"),
        "universal_python_multipackage",
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unsupported_semantics_fixture_refuses_without_publishing() {
    let root = temporary_root();
    let fixture = fixture("typescript_unsupported");
    let source = root.join("source");
    copy_directory(&fixture.join("src"), &source);
    let output_path = root.join("generated");

    let output = convert(&source, &fixture.join("specs/python.toml"), &output_path);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("truthiness"), "{stderr}");
    assert!(!output_path.exists());

    std::fs::remove_dir_all(root).unwrap();
}
