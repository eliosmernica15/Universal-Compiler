//! Rust as a source language: rustc runs the original `.rs` (the oracle); the
//! generated Python, Rust and Go must print the same values. Constructs outside
//! the documented subset are refused without publishing output.
//!
//! Like `java_frontend.rs`, this drives the module-conversion API the CLI uses
//! with an explicit Rust frontend adapter rather than depending on CLI wiring.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct RustFrontend;

impl ExternalFrontend for RustFrontend {
    fn id(&self) -> &str {
        "builtin-rust"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".rs"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no Rust source files were found in the project".to_string());
        }
        universal_project::extract_rust_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rust_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-rust-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

/// Runs one module conversion through the same application API the CLI uses,
/// with the Rust frontend selected explicitly.
fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = RustFrontend;
    UniversalApplication
        .convert_typescript_module_for_spec_with_plugins(
            source,
            &spec,
            out,
            ModulePluginSet {
                frontend: Some(&frontend),
                ..Default::default()
            },
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn lines(output: std::process::Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            line.trim_end_matches(".0")
                .replace("True", "true")
                .replace("False", "false")
        })
        .collect()
}

fn go_available() -> bool {
    Command::new("go").arg("version").output().is_ok()
}

/// (name, oracle args, python args, rust args, go args). The generated Rust
/// backend takes owned `String` parameters, so the Rust driver converts.
fn calls() -> Vec<(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
)> {
    vec![
        ("fib", "10", "10", "10", "10"),
        ("fib", "0", "0", "0", "0"),
        ("fib", "15", "15", "15", "15"),
        ("area", "2.0, 3.5", "2.0, 3.5", "2.0, 3.5", "2.0, 3.5"),
        ("area", "0.5, 1.0", "0.5, 1.0", "0.5, 1.0", "0.5, 1.0"),
        ("classify", "1", "1", "1", "1"),
        ("classify", "2", "2", "2", "2"),
        ("classify", "3", "3", "3", "3"),
        ("classify", "9", "9", "9", "9"),
        ("sum_to", "10", "10", "10", "10"),
        ("sum_to", "0", "0", "0", "0"),
        (
            "sum_list",
            "vec![3, 4, 5], 10",
            "[3, 4, 5], 10",
            "vec![3, 4, 5], 10",
            "[]int64{3, 4, 5}, 10",
        ),
        (
            "sum_list",
            "vec![3, 4, 5], 3",
            "[3, 4, 5], 3",
            "vec![3, 4, 5], 3",
            "[]int64{3, 4, 5}, 3",
        ),
        ("run", "5, 3", "5, 3", "5, 3", "5, 3"),
        ("point_sum", "3, 4", "3, 4", "3, 4", "3, 4"),
        ("mix", "4.0, true", "4.0, True", "4.0, true", "4.0, true"),
        (
            "mix",
            "4.0, false",
            "4.0, False",
            "4.0, false",
            "4.0, false",
        ),
        ("mix", "0.5, true", "0.5, True", "0.5, true", "0.5, true"),
        ("rem", "7, 3", "7, 3", "7, 3", "7, 3"),
        ("rem", "-7, 3", "-7, 3", "-7, 3", "-7, 3"),
        ("rem", "7, -3", "7, -3", "7, -3", "7, -3"),
        ("rem", "-7, -3", "-7, -3", "-7, -3", "-7, -3"),
        (
            "greet",
            "\"java\"",
            "\"java\"",
            "\"java\".to_string()",
            "\"java\"",
        ),
        (
            "total_len",
            "vec![3, 4, 5]",
            "[3, 4, 5]",
            "vec![3, 4, 5]",
            "[]int64{3, 4, 5}",
        ),
        ("bump_score", "41", "41", "41", "41"),
        ("is_big", "101", "101", "101", "101"),
        ("is_big", "5", "5", "5", "5"),
        ("negate", "true", "True", "true", "true"),
        ("negate", "false", "False", "false", "false"),
    ]
}

#[test]
fn rust_source_matches_real_rustc_in_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let calls = calls();

    // Oracle: the original Rust source plus a main that prints each call.
    let original = std::fs::read_to_string(source.join("calc.rs")).unwrap();
    let mut oracle = original.clone();
    oracle.push_str("\nfn main() {\n");
    for (name, oracle_args, _, _, _) in &calls {
        oracle.push_str(&format!("    println!(\"{{}}\", {name}({oracle_args}));\n"));
    }
    oracle.push_str("}\n");
    std::fs::write(root.join("oracle.rs"), &oracle).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("oracle_bin"))
        .arg(root.join("oracle.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "rustc oracle failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(root.join("oracle_bin")).output().unwrap();
    let expected = lines(run, "rustc oracle");
    assert_eq!(expected.len(), calls.len());

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("Rust to Python conversion");
    let mut driver = String::from("from calc import *\n");
    for (name, _, py_args, _, _) in &calls {
        driver.push_str(&format!("print({name}({py_args}))\n"));
    }
    std::fs::write(py_out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py_out.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, lines(python, "python"));

    // Rust.
    let rs_out = root.join("rs");
    convert(&source, "rust", &rs_out).expect("Rust to Rust conversion");
    let library = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(rs_out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    let mut rs = String::from("use backend::calc::*;\nfn main() {\n");
    for (name, _, _, rs_args, _) in &calls {
        rs.push_str(&format!("    println!(\"{{}}\", {name}({rs_args}));\n"));
    }
    rs.push_str("}\n");
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("driver_bin"))
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(root.join("driver.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(root.join("driver_bin")).output().unwrap();
    assert_eq!(expected, lines(rust, "rust"));

    // Go round trip through the IR (optional where no Go toolchain exists).
    if go_available() {
        let go_out = root.join("go");
        convert(&source, "go", &go_out).expect("Rust to Go conversion");
        let dir = root.join("gopkg");
        std::fs::create_dir(&dir).unwrap();
        for entry in std::fs::read_dir(go_out.join("backend")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                dir.join(name),
                text.replace("package backend", "package main"),
            )
            .unwrap();
        }
        let mut main = String::from("package main\n\nimport \"fmt\"\n\nfunc main() {\n");
        for (name, _, _, _, go_args) in &calls {
            main.push_str(&format!("\tfmt.Println({name}({go_args}))\n"));
        }
        main.push_str("}\n");
        std::fs::write(dir.join("driver.go"), main).unwrap();
        let go = Command::new("go")
            .args(["run", "."])
            .current_dir(&dir)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert_eq!(expected, lines(go, "go round trip"));
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rust_option_values_convert_to_python_and_rust() {
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("opts.rs"),
        "pub fn wrap(x: i64) -> Option<i64> {\n    Some(x)\n}\n\n\
         pub fn nothing() -> Option<i64> {\n    None\n}\n\n\
         pub fn passthrough(o: Option<i64>) -> Option<i64> {\n    o\n}\n",
    )
    .unwrap();

    // (python expression, rust expression) pairs with agreed printed results.
    let expressions: Vec<(&str, &str, &str)> = vec![
        ("wrap(3) is not None", "wrap(3).is_some()", "true"),
        ("nothing() is not None", "nothing().is_some()", "false"),
        (
            "passthrough(wrap(4)) is not None",
            "passthrough(wrap(4)).is_some()",
            "true",
        ),
        ("wrap(5)", "wrap(5).unwrap()", "5"),
        ("passthrough(wrap(6))", "passthrough(wrap(6)).unwrap()", "6"),
    ];
    let expected: Vec<String> = expressions
        .iter()
        .map(|(_, _, line)| line.to_string())
        .collect();

    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("Option Rust to Python");
    let mut driver = String::from("from opts import *\n");
    for (py, _, _) in &expressions {
        driver.push_str(&format!("print({py})\n"));
    }
    std::fs::write(py_out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py_out.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, lines(python, "python options"));

    let rs_out = root.join("rs");
    convert(&source, "rust", &rs_out).expect("Option Rust to Rust");
    let library = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(rs_out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    let mut rs = String::from("use backend::opts::*;\nfn main() {\n");
    for (_, rust, _) in &expressions {
        rs.push_str(&format!("    println!(\"{{}}\", {rust});\n"));
    }
    rs.push_str("}\n");
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("driver_bin"))
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(root.join("driver.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(root.join("driver_bin")).output().unwrap();
    assert_eq!(expected, lines(rust, "rust options"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rust_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases = [
        (
            "macro",
            "pub fn f() -> i64 {\n    let xs = vec![1, 2];\n    0\n}\n",
            "macros are unsupported",
        ),
        (
            "generics",
            "pub fn f<T>(x: T) -> T {\n    x\n}\n",
            "generic functions are unsupported",
        ),
        (
            "generic-type",
            "pub struct Box<T> {\n    value: T,\n}\n",
            "generic structs are unsupported",
        ),
        (
            "impl",
            "pub struct P {\n    x: i64,\n}\n\nimpl P {\n    pub fn get(&self) -> i64 {\n        self.x\n    }\n}\n",
            "impl blocks are unsupported",
        ),
        (
            "match",
            "pub fn f(n: i64) -> i64 {\n    match n {\n        _ => 1,\n    }\n}\n",
            "match_expression",
        ),
        (
            "indexing",
            "pub fn f(xs: Vec<i64>) -> i64 {\n    xs[0]\n}\n",
            "indexing and slicing are unsupported",
        ),
        (
            "attribute",
            "#[derive(Debug)]\npub struct P {\n    x: i64,\n}\n",
            "attributes are unsupported",
        ),
        (
            "closure",
            "pub fn f() -> i64 {\n    let g = |x: i64| x;\n    g(1)\n}\n",
            "closures are unsupported",
        ),
        (
            "integer-division",
            "pub fn f(a: i64, b: i64) -> i64 {\n    a / b\n}\n",
            "integer division truncates",
        ),
        (
            "reference-param",
            "pub fn f(x: &i64) -> i64 {\n    *x\n}\n",
            "only a plain `&str` function parameter",
        ),
        (
            "method-call",
            "pub struct P {\n    x: i64,\n}\n\npub fn f(p: P) -> i64 {\n    p.to_string().len()\n}\n",
            "`.to_string()` is only supported on strings",
        ),
    ];
    for (label, source, expected) in cases {
        let src = root.join(format!("src-{label}"));
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("calc.rs"), source).unwrap();
        let out = root.join(format!("out-{label}"));
        let error = convert(&src, "python", &out).expect_err(label);
        assert!(
            error.contains(expected),
            "{label}: expected `{expected}` in `{error}`"
        );
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn refusals_report_file_line_and_column() {
    let root = root();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("calc.rs"),
        "pub fn f(xs: Vec<i64>) -> i64 {\n    xs[0]\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let error = convert(&src, "python", &out).expect_err("indexing must be refused");
    assert!(
        error.contains("calc.rs:2:5"),
        "the refusal must name file:line:column, got `{error}`"
    );
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}
