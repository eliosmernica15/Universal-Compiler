//! Shared behavioral-equivalence harness for the conversion tests.
//!
//! Implements the reusable part of the master plan's semantic test harness:
//! load a source fixture, run the frontend through the real CLI, produce target
//! output, run the source program with its official runtime only as an oracle,
//! run/compile the generated target with the real target toolchain, compare
//! output lines, and prove that refusals publish nothing.
//!
//! Included with `#[path = "fixtures/behavior_harness/mod.rs"] mod harness;`
//! from several test crates; each crate uses a different subset, so unused
//! helpers are allowed.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A unique temporary directory, removed when the test finishes.
pub struct Scratch {
    root: PathBuf,
}

impl Scratch {
    pub fn new(prefix: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            ".universal-{prefix}-{}-{nonce}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    pub fn write(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, contents).unwrap();
        path
    }

    pub fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).unwrap()
    }

    pub fn exists(&self, relative: &str) -> bool {
        self.path(relative).exists()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn fixture(name: &str) -> PathBuf {
    fixtures().join(name)
}

pub fn command_available(name: &str) -> bool {
    Command::new(name).arg("--version").output().is_ok()
}

/// Runs the real CLI conversion. The source frontend, IR validation and target
/// generation all happen inside the product; nothing here emulates them.
pub fn convert(source: &Path, spec: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(source)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(output)
        .arg("--json")
        .output()
        .unwrap()
}

pub fn convert_ok(source: &Path, spec: &Path, output: &Path) -> Output {
    let result = convert(source, spec, output);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result
}

/// A refusal must fail the conversion, mention the expected reason and publish
/// no output directory at all.
pub fn convert_refused(source: &Path, spec: &Path, output: &Path, expected: &str) -> Output {
    let result = convert(source, spec, output);
    assert!(
        !result.status.success(),
        "hazardous conversion was accepted (expected refusal containing `{expected}`)"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains(expected),
        "refusal `{expected}` not found in: {stderr}"
    );
    assert!(
        !output.exists(),
        "refused conversion published output at {}",
        output.display()
    );
    result
}

/// stdout as logical lines: Windows Python prints CRLF while generated Rust
/// programs print LF, so raw byte comparison is not portable.
pub fn out_lines(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Asserts the process succeeded and returns its stdout lines.
pub fn lines(output: &Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    out_lines(output)
}

pub fn assert_lines_equal(expected: &[String], actual: &[String], context: &str) {
    assert_eq!(actual, expected, "{context}");
}

/// Runs a Python driver script against the original source in `workdir`.
pub fn run_python(workdir: &Path, script: &str) -> Output {
    let file = workdir.join("driver.py");
    std::fs::write(&file, script).unwrap();
    Command::new("python3")
        .arg("-B")
        .arg(&file)
        .env_remove("PYTHONPATH")
        .current_dir(workdir)
        .output()
        .unwrap()
}

/// Runs a Node script (TypeScript with type stripping) in `workdir`.
pub fn run_node(workdir: &Path, script: &str) -> Output {
    let file = workdir.join("oracle.ts");
    std::fs::write(&file, script).unwrap();
    Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .arg("oracle.ts")
        .current_dir(workdir)
        .output()
        .unwrap()
}

/// Compiles the generated Rust module tree as a library crate named `backend`.
pub fn compile_rust_library(root: &Path, library: &Path) {
    let output = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(root)
        .arg(library)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Compiles and runs a Rust driver linked against the `backend` library.
pub fn run_rust_driver(root: &Path, driver: &str) -> Output {
    let driver_path = root.join("driver.rs");
    std::fs::write(&driver_path, driver).unwrap();
    let binary = root.join("driver_bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(&driver_path)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "Rust driver did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    Command::new(&binary).output().unwrap()
}

/// Compiles and runs a Rust source file (used when no generated library is
/// involved, e.g. a checked-runtime probe).
pub fn run_rust_program(root: &Path, source: &str) -> Output {
    let source_path = root.join("program.rs");
    std::fs::write(&source_path, source).unwrap();
    let binary = root.join("program_bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg(&source_path)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "Rust program did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    Command::new(&binary).output().unwrap()
}
