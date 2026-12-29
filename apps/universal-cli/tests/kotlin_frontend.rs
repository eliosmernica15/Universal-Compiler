//! Kotlin as a source language: when a Kotlin compiler is available it
//! runs the original `.kt` (the oracle); the generated Python, Rust and
//! Go must print the same values. Constructs outside the bounded subset
//! are refused without publishing output.
//!
//! Like `csharp_frontend.rs`, this drives the module-conversion API with an
//! explicit Kotlin frontend adapter instead of invoking the `universal`
//! binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct KotlinFrontend;

impl ExternalFrontend for KotlinFrontend {
    fn id(&self) -> &str {
        "builtin-kotlin"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".kt") || path.ends_with(".kts"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no Kotlin source files were found in the project".to_string());
        }
        universal_project::extract_kotlin_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kotlin_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-kotlin-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = KotlinFrontend;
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

/// (call text shared by the Kotlin/Python/Rust/Go drivers, unused format
/// slot kept for parity with the other frontend tests, expected line).
/// Rust needs owned strings for `greet`/`shout`.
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
    ("sumTo(10)", "%d", "55"),
    ("sumTo(0)", "%d", "0"),
    ("total(10)", "%d", "55"),
    ("rem(7, 3)", "%d", "1"),
    ("rem(-7, 3)", "%d", "-1"),
    ("run(5, 3)", "%d", "11"),
    ("isBig(101)", "%d", "1"),
    ("isBig(5)", "%d", "0"),
    ("choose(true, 7)", "%d", "7"),
    ("choose(false, 7)", "%d", "-7"),
    ("greet(\"world\")", "%s", "world"),
    ("shout(\"world\")", "%s", "world!"),
];

fn kotlinc_available() -> bool {
    Command::new("kotlinc").arg("-version").output().is_ok()
}

#[test]
fn kotlin_source_matches_generated_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let expected: Vec<String> = CALLS
        .iter()
        .map(|(_, _, line)| (*line).to_string())
        .collect();

    // Oracle: the real Kotlin compiler on the original source, when available.
    if kotlinc_available() {
        let oracle_dir = root.join("oracle");
        std::fs::create_dir(&oracle_dir).unwrap();
        std::fs::copy(source.join("calc.kt"), oracle_dir.join("calc.kt")).unwrap();
        let mut program = String::from("fun main() {\n");
        for (call, _, _) in CALLS {
            program.push_str(&format!("    println({call})\n"));
        }
        program.push_str("}\n");
        std::fs::write(oracle_dir.join("Main.kt"), program).unwrap();
        let build = Command::new("kotlinc")
            .args(["calc.kt", "Main.kt", "-include-runtime", "-d", "oracle.jar"])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "kotlinc oracle build failed: {} {}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new("java")
            .args(["-jar", "oracle.jar"])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert_eq!(expected, lines(run, "kotlin oracle"));
    }

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("Kotlin to Python conversion");
    let mut driver = String::from("from calc import *\n");
    for (call, _, _) in CALLS {
        let py_call = call.replace("true", "True").replace("false", "False");
        driver.push_str(&format!("print({py_call})\n"));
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
    convert(&source, "rust", &rs_out).expect("Kotlin to Rust conversion");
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
        convert(&source, "go", &go_out).expect("Kotlin to Go conversion");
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
fn kotlin_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases: &[(&str, &str)] = &[
        (
            "package_declaration",
            "package foo\nfun f(): Int { return 1 }\n",
        ),
        (
            "import_declaration",
            "import kotlin.math.PI\nfun f(): Double { return PI }\n",
        ),
        ("class_declaration", "class Foo\n"),
        (
            "lambda_local",
            "fun f(): Int { val g = { x: Int -> x + 1 }; return g(1) }\n",
        ),
        (
            "string_template",
            "fun f(x: Int): String { return \"v=$x\" }\n",
        ),
        (
            "integer_division",
            "fun f(a: Int, b: Int): Int { return a / b }\n",
        ),
        ("undefined_call", "fun f(): Int { return missing() }\n"),
        ("float_type", "fun f(): Float { return 1.5f }\n"),
        (
            "when_expression",
            "fun f(x: Int): Int { return when (x) { 1 -> 1 else -> 0 } }\n",
        ),
        (
            "mutable_top_level_var",
            "var X = 1\nfun f(): Int { return X }\n",
        ),
        ("generic_function", "fun <T> id(x: T): T { return x }\n"),
        ("null_literal", "fun f(): Int? { return null }\n"),
        (
            "string_comparison",
            "fun f(a: String, b: String): Boolean { return a == b }\n",
        ),
        ("println_call", "fun main() { println(1) }\n"),
    ];
    for (label, text) in cases {
        let source = root.join(label);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("calc.kt"), text).unwrap();
        let out = root.join(format!("{label}-out"));
        let result = convert(&source, "python", &out);
        assert!(result.is_err(), "{label} must be refused, got: {result:?}");
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}
