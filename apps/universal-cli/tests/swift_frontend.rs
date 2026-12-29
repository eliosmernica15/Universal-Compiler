//! Swift as a source language: when a Swift SDK is available it runs the
//! original `.swift` (the oracle); the generated Python, Rust and Go must
//! print the same values. Constructs outside the bounded subset are
//! refused without publishing output.
//!
//! Like `kotlin_frontend.rs`, this drives the module-conversion API with
//! an explicit Swift frontend adapter instead of invoking the `universal`
//! binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct SwiftFrontend;

impl ExternalFrontend for SwiftFrontend {
    fn id(&self) -> &str {
        "builtin-swift"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".swift"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no Swift source files were found in the project".to_string());
        }
        universal_project::extract_swift_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-swift-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = SwiftFrontend;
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

/// (call text shared by the Swift/Python/Rust/Go drivers, expected line).
/// Rust needs owned strings for `greet`/`shout`.
const CALLS: &[(&str, &str)] = &[
    ("add(2, 3)", "5"),
    ("add(-4, 1)", "-3"),
    ("fib(10)", "55"),
    ("fib(0)", "0"),
    ("fib(15)", "610"),
    ("area(2.0, 3.5)", "17.5"),
    ("area(0.5, 1.0)", "1.25"),
    ("classify(5)", "1"),
    ("classify(0)", "0"),
    ("classify(-5)", "-1"),
    ("sumTo(10)", "55"),
    // No sumTo(0): the inclusive ClosedRange `1...n` traps in Swift when
    // n == 0, so the oracle cannot produce an expected line for it.
    ("total(0)", "0"),
    ("total(10)", "55"),
    ("rem(7, 3)", "1"),
    ("rem(-7, 3)", "-1"),
    ("run(5, 3)", "11"),
    ("isBig(101)", "1"),
    ("isBig(5)", "0"),
    ("greet(\"world\")", "world"),
    ("shout(\"world\")", "world!"),
];

fn swiftc_available() -> bool {
    Command::new("swiftc").arg("--version").output().is_ok()
}

#[test]
fn swift_source_matches_generated_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let expected: Vec<String> = CALLS.iter().map(|(_, line)| (*line).to_string()).collect();

    // Oracle: the real Swift compiler on the original source, when available.
    if swiftc_available() {
        let oracle_dir = root.join("oracle");
        std::fs::create_dir(&oracle_dir).unwrap();
        std::fs::copy(source.join("calc.swift"), oracle_dir.join("calc.swift")).unwrap();
        let mut program = String::new();
        for (call, _) in CALLS {
            program.push_str(&format!("print({call})\n"));
        }
        std::fs::write(oracle_dir.join("main.swift"), program).unwrap();
        let build = Command::new("swiftc")
            .args(["calc.swift", "main.swift", "-o", "oracle"])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "swiftc oracle build failed: {} {}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(oracle_dir.join("oracle")).output().unwrap();
        assert_eq!(expected, lines(run, "swift oracle"));
    }

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("Swift to Python conversion");
    let mut driver = String::from("from calc import *\n");
    for (call, _) in CALLS {
        driver.push_str(&format!("print({call})\n"));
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
    convert(&source, "rust", &rs_out).expect("Swift to Rust conversion");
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
    for (call, _) in CALLS {
        let args = if call.starts_with("greet(") || call.starts_with("shout(") {
            call.replace("\")", "\".to_string())")
        } else {
            (*call).to_string()
        };
        rs.push_str(&format!("    println!(\"{{}}\", {args});\n"));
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

    // Go round trip through the IR (optional where Go is absent).
    if Command::new("go").arg("version").output().is_ok() {
        let go_out = root.join("go");
        convert(&source, "go", &go_out).expect("Swift to Go conversion");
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
        for (call, _) in CALLS {
            main.push_str(&format!("\tfmt.Println({call})\n"));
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
fn swift_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases: &[(&str, &str)] = &[
        (
            "import_declaration",
            "import Foundation\nfunc f() -> Int { return 1 }\n",
        ),
        ("struct_declaration", "struct Foo {}\n"),
        (
            "closure_local",
            "func f() -> Int { let g = { (x: Int) -> Int in return x + 1 }; return g(1) }\n",
        ),
        (
            "string_interpolation",
            "func f(_ x: Int) -> String { return \"v=\\(x)\" }\n",
        ),
        (
            "integer_division",
            "func f(_ a: Int, _ b: Int) -> Int { return a / b }\n",
        ),
        ("undefined_call", "func f() -> Int { return missing() }\n"),
        ("float_type", "func f() -> Float { return 1.5 }\n"),
        (
            "optional_binding",
            "func f(_ x: Int?) -> Int { if let y = x { return y }; return 0 }\n",
        ),
        (
            "string_comparison",
            "func f(_ a: String, _ b: String) -> Bool { return a == b }\n",
        ),
        ("print_call", "func main() { print(1) }\n"),
        ("nil_literal", "func f() -> Int? { return nil }\n"),
        (
            "switch_statement",
            "func f(_ x: Int) -> Int { switch x { case 1: return 1; default: return 0 } }\n",
        ),
    ];
    for (label, text) in cases {
        let source = root.join(label);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("calc.swift"), text).unwrap();
        let out = root.join(format!("{label}-out"));
        let result = convert(&source, "python", &out);
        assert!(result.is_err(), "{label} must be refused, got: {result:?}");
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}
