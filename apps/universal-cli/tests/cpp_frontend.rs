//! C++ as a source language: when a C++ compiler is available it runs the
//! original `.cpp` (the oracle); the generated Python, Rust and Go must print
//! the same values. Constructs outside the bounded subset are refused
//! without publishing output.
//!
//! Like `java_frontend.rs`, this drives the module-conversion API with an
//! explicit C++ frontend adapter instead of invoking the `universal` binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct CppFrontend;

impl ExternalFrontend for CppFrontend {
    fn id(&self) -> &str {
        "builtin-cpp"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| {
                path.ends_with(".cpp") || path.ends_with(".cc") || path.ends_with(".cxx")
            })
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no C++ source files were found in the project".to_string());
        }
        universal_project::extract_cpp_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cpp_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-cpp-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = CppFrontend;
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

/// (call text shared by C/Python/Go, printf format for the C oracle,
/// expected printed line). Rust needs owned strings for `greet`.
const CALLS: &[(&str, &str, &str)] = &[
    ("add(2, 3)", "%d", "5"),
    ("add(-4, 1)", "%d", "-3"),
    ("fib(10)", "%d", "55"),
    ("fib(0)", "%d", "0"),
    ("fib(15)", "%d", "610"),
    ("area(2.0, 3.5)", "%g", "17.5"),
    ("area(0.5, 1.0)", "%g", "1.25"),
    ("classify(5)", "%d", "1"),
    ("classify(0)", "%d", "0"),
    ("classify(-5)", "%d", "-1"),
    ("sum_to(10)", "%d", "55"),
    ("sum_to(0)", "%d", "0"),
    ("total(10)", "%d", "55"),
    ("rem(7, 3)", "%d", "1"),
    ("rem(-7, 3)", "%d", "-1"),
    ("run(5, 3)", "%d", "11"),
    ("is_big(101)", "%d", "1"),
    ("is_big(5)", "%d", "0"),
    ("greet(\"world\")", "%s", "world"),
    ("shout(\"world\")", "%s", "world!"),
];

fn cc_available() -> bool {
    Command::new("g++").arg("--version").output().is_ok()
}

#[test]
fn cpp_source_matches_generated_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let expected: Vec<String> = CALLS
        .iter()
        .map(|(_, _, line)| (*line).to_string())
        .collect();

    // Oracle: the real C++ compiler on the original source, when available.
    if cc_available() {
        let oracle_dir = root.join("oracle");
        std::fs::create_dir(&oracle_dir).unwrap();
        std::fs::copy(source.join("calc.cpp"), oracle_dir.join("calc.cpp")).unwrap();
        let mut main = String::from("#include <iostream>\n#include \"calc.h\"\nint main() {\n");
        for (call, _, _) in CALLS {
            main.push_str(&format!("    std::cout << {call} << '\\n';\n"));
        }
        main.push_str("    return 0;\n}\n");
        std::fs::write(oracle_dir.join("main.cpp"), &main).unwrap();
        let prototypes = [
            "#include <string>",
            "int add(int a, int b);",
            "int fib(int n);",
            "double area(double w, double h);",
            "int classify(int x);",
            "int sum_to(int n);",
            "int total(int n);",
            "int rem(int a, int b);",
            "int run(int start, int step);",
            "int is_big(int n);",
            "std::string greet(const std::string& name);",
            "std::string shout(const std::string& name);",
        ]
        .join("\n");
        std::fs::write(oracle_dir.join("calc.h"), format!("{prototypes}\n")).unwrap();
        let oracle_name = if cfg!(windows) {
            "oracle.exe"
        } else {
            "oracle"
        };
        let compile = Command::new("g++")
            .args([
                "-std=c++17",
                "-O2",
                "-o",
                oracle_name,
                "calc.cpp",
                "main.cpp",
            ])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "g++ oracle failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(oracle_dir.join(oracle_name)).output().unwrap();
        assert_eq!(expected, lines(run, "g++ oracle"));
    }

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("C++ to Python conversion");
    let mut driver = String::from("from calc import *\n");
    for (call, _, _) in CALLS {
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
    convert(&source, "rust", &rs_out).expect("C++ to Rust conversion");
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
    for (call, _, _) in CALLS {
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
        convert(&source, "go", &go_out).expect("C++ to Go conversion");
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
        for (call, _, _) in CALLS {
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
fn cpp_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases: &[(&str, &str)] = &[
        ("pointer_parameter", "int f(int *p) { return *p; }\n"),
        ("array_parameter", "int f(int xs[]) { return xs[0]; }\n"),
        ("cast_expression", "double f(int x) { return (double)x; }\n"),
        (
            "integer_division",
            "int f(int a, int b) { return a / b; }\n",
        ),
        (
            "class_declaration",
            "class P { public: int x; };\nint f() { return 1; }\n",
        ),
        ("nonconst_reference", "int f(int& p) { p = 2; return p; }\n"),
        (
            "template_function",
            "template <typename T> T f(T x) { return x; }\n",
        ),
        ("undefined_call", "int f(void) { return g(1); }\n"),
        ("plain_char", "int f(char c) { return c; }\n"),
        (
            "macro_definition",
            "#define K 1\nint f(void) { return K; }\n",
        ),
    ];
    for (label, text) in cases {
        let source = root.join(label);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("calc.cpp"), text).unwrap();
        let out = root.join(format!("{label}-out"));
        let result = convert(&source, "python", &out);
        assert!(result.is_err(), "{label} must be refused, got: {result:?}");
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}
