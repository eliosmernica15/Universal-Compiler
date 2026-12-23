//! Java as a source language: the real Java toolchain runs the original `.java`
//! (the oracle); the generated Python, Rust and Go must print the same values.
//! Constructs whose Java meaning differs from the targets are refused without
//! publishing output.
//!
//! The CLI's `--source-language` selection does not expose Java yet, so this test
//! drives the same module-conversion API the CLI uses with a Java frontend adapter
//! instead of invoking the `universal` binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct JavaFrontend;

impl ExternalFrontend for JavaFrontend {
    fn id(&self) -> &str {
        "builtin-java"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".java"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no Java source files were found in the project".to_string());
        }
        universal_project::extract_java_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/java_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-java-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

/// Runs one module conversion through the same application API the CLI uses,
/// with the Java frontend selected explicitly.
fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = JavaFrontend;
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
        .map(|line| line.trim_end_matches(".0").to_string())
        .collect()
}

fn java_available() -> bool {
    Command::new("javac").arg("-version").output().is_ok()
        && Command::new("java").arg("-version").output().is_ok()
}

/// (method, arguments as source text shared by all four languages).
fn calls() -> Vec<(&'static str, &'static str)> {
    vec![
        ("fib", "10"),
        ("fib", "0"),
        ("fib", "15"),
        ("area", "2.0, 3.5"),
        ("area", "0.5, 1.0"),
        ("classify", "1"),
        ("classify", "2"),
        ("classify", "9"),
        ("sumTo", "10"),
        ("sumTo", "0"),
        ("remainder", "7, 3"),
        ("remainder", "-7, 3"),
        ("remainder", "7, -3"),
        ("remainder", "-7, -3"),
        ("colorCode", "1"),
        ("colorCode", "0"),
        ("colorCode", "-5"),
        ("counterBump", "1, 2"),
        ("counterTwice", "1, 2"),
        ("counterReset", "1, 2, 10"),
        ("nestedSums", "5"),
        ("shadow", "5"),
        ("greet", "\"java\""),
    ]
}

#[test]
fn java_source_matches_real_java_in_python_rust_and_go() {
    if !java_available() {
        eprintln!("skipping: no Java toolchain");
        return;
    }
    let root = root();
    let source = fixture().join("src");
    let calls = calls();

    // Oracle: the original Java source plus a driver that prints each call.
    let oracle_dir = root.join("oracle");
    std::fs::create_dir(&oracle_dir).unwrap();
    std::fs::copy(source.join("calc.java"), oracle_dir.join("calc.java")).unwrap();
    let mut main =
        String::from("public class Main {\n    public static void main(String[] args) {\n");
    for (name, args) in &calls {
        main.push_str(&format!(
            "        System.out.println(Calc.{name}({args}));\n"
        ));
    }
    main.push_str("    }\n}\n");
    std::fs::write(oracle_dir.join("Main.java"), main).unwrap();
    let compile = Command::new("javac")
        .args(["-d", "classes", "calc.java", "Main.java"])
        .current_dir(&oracle_dir)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "javac oracle failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new("java")
        .args(["-cp", "classes", "Main"])
        .current_dir(&oracle_dir)
        .output()
        .unwrap();
    let expected = lines(run, "java oracle");
    assert_eq!(expected.len(), calls.len());

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("Java to Python conversion");
    let mut driver = String::from("from calc import *\n");
    for (name, args) in &calls {
        driver.push_str(&format!("print({name}({args}))\n"));
    }
    std::fs::write(py_out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py_out.join("backend"))
        .output()
        .unwrap();
    let python = lines(python, "python");
    assert_eq!(expected, python);

    // Rust.
    let rs_out = root.join("rs");
    convert(&source, "rust", &rs_out).expect("Java to Rust conversion");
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
    for (name, args) in &calls {
        // Generated Rust takes owned `String` parameters; a string literal in
        // the driver needs the same conversion a Rust caller would write.
        let args = if args.starts_with('"') {
            format!("{args}.to_string()")
        } else {
            args.to_string()
        };
        rs.push_str(&format!("    println!(\"{{}}\", {name}({args}));\n"));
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

    // Go round trip through the IR. Go is not installed on every CI runner
    // (notably macOS), so this oracle is optional like in the other suites.
    if Command::new("go").arg("version").output().is_ok() {
        let go_out = root.join("go");
        convert(&source, "go", &go_out).expect("Java to Go conversion");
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
        for (name, args) in &calls {
            main.push_str(&format!("\tfmt.Println({name}({args}))\n"));
        }
        main.push_str("}\n");
        std::fs::write(dir.join("driver.go"), main).unwrap();
        let go = Command::new("go")
            .args(["run", "."])
            .current_dir(&dir)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert_eq!(expected, lines(go, "go"));
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn java_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases = [
        (
            "generic-class",
            "class Box<T> { T value; }\n",
            "generic classes are unsupported",
        ),
        (
            "inheritance",
            "class A {}\nclass B extends A {}\n",
            "class inheritance is unsupported",
        ),
        (
            "interface",
            "interface Shape { int area(); }\n",
            "interfaces are unsupported",
        ),
        (
            "lambda",
            "class A { static int f() { Runnable r = () -> {}; return 1; } }\n",
            "not declared in this project",
        ),
        (
            "lambda-expression",
            "class A { static int f() { int x = (y) -> y; return x; } }\n",
            "lambdas are unsupported",
        ),
        (
            "try-catch",
            "class A { static int f(int x) { try { return x; } catch (Exception e) { return 0; } } }\n",
            "`try`/`catch` is unsupported",
        ),
        (
            "import",
            "import java.util.List;\nclass A {}\n",
            "imports are unsupported",
        ),
        (
            "array",
            "class A { static int f(int[] xs) { return xs[0]; } }\n",
            "array types are unsupported",
        ),
        (
            "switch",
            "class A { static int f(int n) { switch (n) { case 1: return 10; default: return 0; } } }\n",
            "`switch` is unsupported",
        ),
        (
            "string-equality",
            "class A { static boolean f(String a, String b) { return a == b; } }\n",
            "compares references in Java",
        ),
        (
            "integer-division",
            "class A { static int f(int a, int b) { return a / b; } }\n",
            "integer division truncates",
        ),
        (
            "static-field",
            "class A { static int count = 0; }\n",
            "static fields are unsupported",
        ),
        (
            "field-initializer",
            "class A { int x = 1; }\n",
            "field initializers are unsupported",
        ),
        (
            "constructor-missing-field",
            "class A { int x; int y; A(int x) { this.x = x; } }\n",
            "constructor parameters must include every field",
        ),
        (
            "constructor-type-mismatch",
            "class A { double x; A(int x) { this.x = x; } }\n",
            "must have the field's type",
        ),
        (
            "overload",
            "class A { static int f(int x) { return x; } static int f(String s) { return 1; } }\n",
            "overloads are unsupported",
        ),
        (
            "package",
            "package p;\nclass A {}\n",
            "`package` declarations are unsupported",
        ),
        (
            "null",
            "class A { static String f() { return null; } }\n",
            "`null` is unsupported",
        ),
        (
            "cast",
            "class A { static double f(int x) { return (double) x; } }\n",
            "casts are unsupported",
        ),
        (
            "annotation",
            "@Deprecated\nclass A {}\n",
            "annotations are unsupported",
        ),
        (
            "infinite-for",
            "class A { static int f() { int n = 0; for (;;) { n++; } } }\n",
            "without a condition is unsupported",
        ),
        (
            "continue-with-update",
            "class A { static int f(int n) { int t = 0; for (int i = 0; i < n; i++) { if (i == 2) { continue; } t += i; } return t; } }\n",
            "would skip the update",
        ),
        (
            "void-value",
            "class A { static void g() {} static int f() { return g(); } }\n",
            "returns unit",
        ),
    ];
    for (label, source, expected) in cases {
        let src = root.join(format!("src-{label}"));
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("calc.java"), source).unwrap();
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
        src.join("calc.java"),
        "class A {\n    static int f(int n) {\n        switch (n) { default: return 0; }\n    }\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let error = convert(&src, "python", &out).expect_err("switch must be refused");
    assert!(
        error.contains("calc.java:3:9"),
        "the refusal must name file:line:column, got `{error}`"
    );
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}
