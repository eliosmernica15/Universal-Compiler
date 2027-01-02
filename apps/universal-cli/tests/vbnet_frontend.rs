//! VB.NET as a source language: when a VB.NET SDK is available it runs the
//! original `.vbnet` (the oracle); the generated Python, Rust and Go must
//! print the same values. Constructs outside the bounded subset are
//! refused without publishing output.
//!
//! Like `kotlin_frontend.rs`, this drives the module-conversion API with
//! an explicit VB.NET frontend adapter instead of invoking the `universal`
//! binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct VbNetFrontend;

impl ExternalFrontend for VbNetFrontend {
    fn id(&self) -> &str {
        "builtin-vbnet"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".vb"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no VB.NET source files were found in the project".to_string());
        }
        universal_project::extract_vbnet_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vbnet_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-vbnet-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = VbNetFrontend;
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

/// (call text shared by the VB.NET/Python/Rust/Go drivers, expected line).
/// Rust needs owned strings for `greet`/`shout`.
const CALLS: &[(&str, &str)] = &[
    ("Add(2, 3)", "5"),
    ("Add(-4, 1)", "-3"),
    ("Fib(10)", "55"),
    ("Fib(0)", "0"),
    ("Fib(15)", "610"),
    ("Area(2.0, 3.5)", "17.5"),
    ("Area(0.5, 1.0)", "1.25"),
    ("Classify(5)", "1"),
    ("Classify(0)", "0"),
    ("Classify(-5)", "-1"),
    ("SumTo(10)", "55"),
    ("SumTo(0)", "0"),
    ("Total(10)", "55"),
    ("Remainder(7, 3)", "1"),
    ("Remainder(-7, 3)", "-1"),
    ("Run(5, 3)", "11"),
    ("IsBig(101)", "1"),
    ("IsBig(5)", "0"),
    ("Greet(\"world\")", "world"),
    ("Shout(\"world\")", "world!"),
];

fn dotnet_runtime_available() -> bool {
    // A bare SDK without a shared runtime of the SDK's own major version
    // cannot run the oracle binary even when `dotnet --version` succeeds
    // (some macOS runners ship exactly that). See csharp_frontend.rs.
    let sdk_version = Command::new("dotnet")
        .arg("--version")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let Some(major) = sdk_version
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
    else {
        return false;
    };
    let runtimes = Command::new("dotnet")
        .args(["--list-runtimes"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    runtimes.lines().any(|line| {
        let mut parts = line.split_whitespace();
        parts.next() == Some("Microsoft.NETCore.App")
            && parts
                .next()
                .and_then(|version| version.split('.').next())
                .and_then(|part| part.parse::<u32>().ok())
                == Some(major)
    })
}

#[test]
fn vbnet_source_matches_generated_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let expected: Vec<String> = CALLS.iter().map(|(_, line)| (*line).to_string()).collect();

    // Oracle: the real .NET SDK on the original source, when available.
    if dotnet_runtime_available() {
        let oracle_dir = root.join("oracle");
        std::fs::create_dir(&oracle_dir).unwrap();
        std::fs::copy(source.join("calc.vb"), oracle_dir.join("calc.vb")).unwrap();
        let mut program = String::from("Module Program\n    Sub Main()\n");
        for (call, _) in CALLS {
            program.push_str(&format!("        Console.WriteLine(Calc.{call})\n"));
        }
        program.push_str("    End Sub\nEnd Module\n");
        std::fs::write(oracle_dir.join("Program.vb"), program).unwrap();
        // Target the installed SDK's framework (see csharp_frontend.rs).
        let sdk_version = Command::new("dotnet")
            .arg("--version")
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default();
        let major: u32 = sdk_version
            .split('.')
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or(8);
        let framework = format!("net{major}.0");
        std::fs::write(
            oracle_dir.join("oracle.vbproj"),
            format!(
                "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>{framework}</TargetFramework><OptionStrict>On</OptionStrict></PropertyGroup></Project>\n"
            ),
        )
        .unwrap();
        let build = Command::new("dotnet")
            .args(["build", "oracle.vbproj", "-c", "Release", "-o", "bin"])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "dotnet oracle build failed: {} {}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new("dotnet")
            .args(["bin/oracle.dll"])
            .current_dir(&oracle_dir)
            .env("DOTNET_ROLL_FORWARD", "LatestMajor")
            .output()
            .unwrap();
        assert_eq!(expected, lines(run, "dotnet oracle"));
    }

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("VB.NET to Python conversion");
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
    convert(&source, "rust", &rs_out).expect("VB.NET to Rust conversion");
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
        let args = if call.starts_with("Greet(") || call.starts_with("Shout(") {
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
        convert(&source, "go", &go_out).expect("VB.NET to Go conversion");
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
fn vbnet_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases: &[(&str, &str)] = &[
        ("sub_procedure", "Module Calc\n    Sub DoIt()\n    End Sub\nEnd Module\n"),
        ("class_declaration", "Class Foo\nEnd Class\n"),
        ("lambda_local", "Module Calc\n    Function F() As Integer\n        Dim g = Function(x As Integer) x + 1\n        Return g(1)\n    End Function\nEnd Module\n"),
        ("integer_division", "Module Calc\n    Function F(a As Integer, b As Integer) As Integer\n        Return a \\ b\n    End Function\nEnd Module\n"),
        ("undefined_call", "Module Calc\n    Function F() As Integer\n        Return Missing()\n    End Function\nEnd Module\n"),
        ("string_comparison", "Module Calc\n    Function F(a As String, b As String) As Boolean\n        Return a = b\n    End Function\nEnd Module\n"),
        ("non_short_circuit_and", "Module Calc\n    Function F(a As Boolean, b As Boolean) As Boolean\n        Return a And b\n    End Function\nEnd Module\n"),
        ("nothing_literal", "Module Calc\n    Function F() As String\n        Return Nothing\n    End Function\nEnd Module\n"),
    ];
    for (label, text) in cases {
        let source = root.join(label);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("calc.vbnet"), text).unwrap();
        let out = root.join(format!("{label}-out"));
        let result = convert(&source, "python", &out);
        assert!(result.is_err(), "{label} must be refused, got: {result:?}");
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}
