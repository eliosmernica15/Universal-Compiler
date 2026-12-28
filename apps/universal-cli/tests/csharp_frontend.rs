//! C# as a source language: when a .NET SDK is available it runs the
//! original `.cs` (the oracle); the generated Python, Rust and Go must print
//! the same values. Constructs outside the bounded subset are refused
//! without publishing output.
//!
//! Like `java_frontend.rs`, this drives the module-conversion API with an
//! explicit C# frontend adapter instead of invoking the `universal` binary.

use std::path::{Path, PathBuf};
use std::process::Command;
use universal_application::{ExternalFrontend, ModulePluginSet, UniversalApplication};
use universal_core::SemanticIr;

struct CSharpFrontend;

impl ExternalFrontend for CSharpFrontend {
    fn id(&self) -> &str {
        "builtin-csharp"
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| path.ends_with(".cs"))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("no C# source files were found in the project".to_string());
        }
        universal_project::extract_csharp_semantic_ir(&selected).map_err(|error| error.to_string())
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/csharp_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-csharp-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(fixture().join(format!("specs/{target}.toml")))
        .expect("fixture spec");
    let spec = universal_config::validate_and_parse(&text).map_err(|error| error.to_string())?;
    let frontend = CSharpFrontend;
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
    ("Add(2, 3)", "%d", "5"),
    ("Add(-4, 1)", "%d", "-3"),
    ("Fib(10)", "%d", "55"),
    ("Fib(0)", "%d", "0"),
    ("Fib(15)", "%d", "610"),
    ("Area(2.0, 3.5)", "%g", "17.5"),
    ("Area(0.5, 1.0)", "%g", "1.25"),
    ("Classify(5)", "%d", "1"),
    ("Classify(0)", "%d", "0"),
    ("Classify(-5)", "%d", "-1"),
    ("SumTo(10)", "%d", "55"),
    ("SumTo(0)", "%d", "0"),
    ("Total(10)", "%d", "55"),
    ("Rem(7, 3)", "%d", "1"),
    ("Rem(-7, 3)", "%d", "-1"),
    ("Run(5, 3)", "%d", "11"),
    ("IsBig(101)", "%d", "1"),
    ("IsBig(5)", "%d", "0"),
    ("Greet(\"world\")", "%s", "world"),
    ("Shout(\"world\")", "%s", "world!"),
];

fn cc_available() -> bool {
    // A bare SDK without a shared runtime of the SDK's own major version
    // cannot run the oracle binary even when `dotnet --version`
    // succeeds (some macOS runners ship exactly that). The generated
    // Python/Rust/Go outputs are still asserted unconditionally.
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
fn csharp_source_matches_generated_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let expected: Vec<String> = CALLS
        .iter()
        .map(|(_, _, line)| (*line).to_string())
        .collect();

    // Oracle: the real .NET SDK on the original source, when available.
    if cc_available() {
        let oracle_dir = root.join("oracle");
        std::fs::create_dir(&oracle_dir).unwrap();
        std::fs::copy(source.join("calc.cs"), oracle_dir.join("calc.cs")).unwrap();
        let mut program = String::from("using System;\nclass Program { static void Main() {\n");
        for (call, _, _) in CALLS {
            program.push_str(&format!("    Console.WriteLine(Calc.{call});\n"));
        }
        program.push_str("} }\n");
        std::fs::write(oracle_dir.join("Program.cs"), program).unwrap();
        // Target the installed SDK's framework: building for an older
        // framework succeeds everywhere, but running it fails where only
        // the newer runtime is installed (notably macOS runners).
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
            oracle_dir.join("oracle.csproj"),
            format!(
                "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>{framework}</TargetFramework><ImplicitUsings>disable</ImplicitUsings><Nullable>disable</Nullable></PropertyGroup></Project>\n"
            ),
        )
        .unwrap();
        let build = Command::new("dotnet")
            .args(["build", "oracle.csproj", "-c", "Release", "-o", "bin"])
            .current_dir(&oracle_dir)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "dotnet oracle build failed: {} {}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let exe_name = if cfg!(windows) {
            "oracle.exe"
        } else {
            "oracle"
        };
        // Some runners ship an SDK whose matching runtime is not the
        // default roll-forward target (notably macOS); allow the apphost
        // to roll forward to the installed runtime.
        let run = Command::new(oracle_dir.join("bin").join(exe_name))
            .env("DOTNET_ROLL_FORWARD", "LatestMajor")
            .output()
            .unwrap();
        assert_eq!(expected, lines(run, "dotnet oracle"));
    }

    // Python.
    let py_out = root.join("py");
    convert(&source, "python", &py_out).expect("C# to Python conversion");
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
    convert(&source, "rust", &rs_out).expect("C# to Rust conversion");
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
        convert(&source, "go", &go_out).expect("C# to Go conversion");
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
fn csharp_constructs_outside_the_subset_are_refused_without_output() {
    let root = root();
    let cases: &[(&str, &str)] = &[
        (
            "instance_method",
            "public class Calc { public int Add(int a, int b) { return a + b; } }\n",
        ),
        (
            "property_declaration",
            "public static class Calc { public static int Value { get; } }\n",
        ),
        (
            "namespace_wrap",
            "namespace N { public static class Calc { public static int Add(int a, int b) { return a + b; } } }\n",
        ),
        (
            "generic_method",
            "public static class Calc { public static T Id<T>(T x) { return x; } }\n",
        ),
        (
            "integer_division",
            "public static class Calc { public static int Div(int a, int b) { return a / b; } }\n",
        ),
        (
            "float_local",
            "public static class Calc { public static double F() { float x = 1.5f; return x; } }\n",
        ),
        (
            "cast_expression",
            "public static class Calc { public static double F(int a) { return (double)a; } }\n",
        ),
        (
            "undefined_call",
            "public static class Calc { public static int F(int a) { return Missing(a); } }\n",
        ),
        (
            "nonconst_field",
            "public static class Calc { public static int X = 1; }\n",
        ),
        (
            "array_parameter",
            "public static class Calc { public static int F(int[] xs) { return xs[0]; } }\n",
        ),
    ];
    for (label, text) in cases {
        let source = root.join(label);
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("calc.cs"), text).unwrap();
        let out = root.join(format!("{label}-out"));
        let result = convert(&source, "python", &out);
        assert!(result.is_err(), "{label} must be refused, got: {result:?}");
        assert!(!out.exists(), "{label} must not publish output");
    }
    std::fs::remove_dir_all(root).unwrap();
}
