//! Go as a source language: the real Go toolchain runs the original `.go` (the oracle);
//! the generated Python, Rust and Go must print the same values. Constructs whose Go
//! meaning differs from the targets are refused without publishing output.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/go_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-go-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(source: &Path, target: &str, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(source)
        .arg("--spec")
        .arg(fixture().join(format!("specs/{target}.toml")))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap()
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

fn go_available() -> bool {
    Command::new("go").arg("version").output().is_ok()
}

/// (function, arguments as Go source). Arguments are all typed in the call site.
fn calls() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("Fib", vec!["int64(10)"]),
        ("Fib", vec!["int64(0)"]),
        ("Fib", vec!["int64(50)"]),
        ("Area", vec!["2.0", "3.5"]),
        ("Classify", vec!["int64(1)"]),
        ("Classify", vec!["int64(2)"]),
        ("Classify", vec!["int64(3)"]),
        ("Classify", vec!["int64(9)"]),
        ("SumTo", vec!["int64(10)"]),
        ("SumList", vec!["int64(10)"]),
        ("SumList", vec!["int64(3)"]),
        ("Run", vec!["int64(5)", "int64(3)"]),
        ("Mix", vec!["4.0", "true"]),
        ("Mix", vec!["4.0", "false"]),
        ("Mix", vec!["0.5", "true"]),
        ("Mod", vec!["int64(7)", "int64(3)"]),
        ("Mod", vec!["int64(-7)", "int64(3)"]),
        ("Mod", vec!["int64(7)", "int64(-3)"]),
        ("Mod", vec!["int64(-7)", "int64(-3)"]),
    ]
}

fn plain(argument: &str) -> String {
    argument
        .trim_start_matches("int64(")
        .trim_end_matches(')')
        .to_string()
}

fn call_text(name: &str, args: &[&str], plain_args: bool) -> String {
    let rendered = args
        .iter()
        .map(|a| if plain_args { plain(a) } else { a.to_string() })
        .collect::<Vec<_>>();
    format!("{name}({})", rendered.join(", "))
}

#[test]
fn go_source_matches_real_go_in_python_rust_and_go() {
    if !go_available() {
        eprintln!("skipping: no Go toolchain");
        return;
    }
    let root = root();
    let source = fixture().join("src");
    let calls = calls();

    // Oracle: the original Go source, only the package clause changed so it can run.
    let oracle_dir = root.join("oracle");
    std::fs::create_dir(&oracle_dir).unwrap();
    let original = std::fs::read_to_string(source.join("calc.go")).unwrap();
    std::fs::write(
        oracle_dir.join("calc.go"),
        original.replace("package calc", "package main"),
    )
    .unwrap();
    let mut main = String::from("package main\n\nimport \"fmt\"\n\nfunc main() {\n");
    for (name, args) in &calls {
        main.push_str(&format!(
            "\tfmt.Println({})\n",
            call_text(name, args, false)
        ));
    }
    main.push_str("}\n");
    std::fs::write(oracle_dir.join("main.go"), main).unwrap();
    std::fs::write(oracle_dir.join("go.mod"), "module oracle\n\ngo 1.21\n").unwrap();
    let run = Command::new("go")
        .args(["run", "."])
        .current_dir(&oracle_dir)
        .env("GOCACHE", root.join("gocache"))
        .output()
        .unwrap();
    let expected = lines(run, "go oracle");
    assert_eq!(expected.len(), calls.len());

    // Python.
    let py_out = root.join("py");
    let result = convert(&source, "python", &py_out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut driver = String::from("from calc import *\n");
    for (name, args) in &calls {
        let text = call_text(name, args, true)
            .replace("true", "True")
            .replace("false", "False");
        driver.push_str(&format!("print({text})\n"));
    }
    std::fs::write(py_out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py_out.join("backend"))
        .output()
        .unwrap();
    let python = lines(python, "python");
    // Python prints booleans/floats in its own style; compare numerically.
    assert_eq!(expected, python);

    // Rust.
    let rs_out = root.join("rs");
    let result = convert(&source, "rust", &rs_out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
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
        rs.push_str(&format!(
            "    println!(\"{{}}\", {});\n",
            call_text(name, args, true)
        ));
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

    // Go -> Go round trip through the IR.
    let go_out = root.join("go");
    let result = convert(&source, "go", &go_out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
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
        main.push_str(&format!(
            "\tfmt.Println({})\n",
            call_text(name, args, false)
        ));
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
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_tagless_switch_matches_real_go_in_python() {
    if !go_available() {
        eprintln!("skipping: no Go toolchain");
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.go"),
        "package p\n\nfunc Classify(n int64) string {\n\tswitch {\n\tcase n > 10:\n\t\treturn \"big\"\n\tcase n > 0:\n\t\treturn \"small\"\n\tdefault:\n\t\treturn \"none\"\n\t}\n}\n\nfunc Bump(n int64) int64 {\n\ttotal := int64(0)\n\tswitch {\n\tcase n < 0:\n\t\ttotal = -n\n\tdefault:\n\t\ttotal = n\n\t}\n\treturn total\n}\n",
    )
    .unwrap();
    let calls = [
        ("Classify", "11"),
        ("Classify", "5"),
        ("Classify", "0"),
        ("Classify", "-3"),
        ("Bump", "-4"),
        ("Bump", "7"),
    ];

    // Oracle: the original Go source.
    let oracle_dir = root.join("oracle");
    std::fs::create_dir(&oracle_dir).unwrap();
    let original = std::fs::read_to_string(source.join("m.go")).unwrap();
    std::fs::write(
        oracle_dir.join("m.go"),
        original.replace("package p", "package main"),
    )
    .unwrap();
    let mut main = String::from("package main\n\nimport \"fmt\"\n\nfunc main() {\n");
    for (name, argument) in &calls {
        main.push_str(&format!("\tfmt.Println({name}(int64({argument})))\n"));
    }
    main.push_str("}\n");
    std::fs::write(oracle_dir.join("main.go"), main).unwrap();
    std::fs::write(oracle_dir.join("go.mod"), "module oracle\n\ngo 1.21\n").unwrap();
    let run = Command::new("go")
        .args(["run", "."])
        .current_dir(&oracle_dir)
        .env("GOCACHE", root.join("gocache"))
        .output()
        .unwrap();
    let expected = lines(run, "go oracle");
    assert_eq!(expected.len(), calls.len());

    // Python target.
    let out = root.join("py");
    let result = convert(&source, "python", &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let module = std::fs::read_dir(out.join("backend"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "py"))
        .filter(|path| path.file_name().is_some_and(|name| name != "__init__.py"))
        .min()
        .expect("generated Python module");
    let module_name = module.file_stem().unwrap().to_string_lossy().to_string();
    let mut driver = format!("from {module_name} import *\n");
    for (name, argument) in &calls {
        driver.push_str(&format!("print({name}({argument}))\n"));
    }
    std::fs::write(out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(out.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, lines(python, "python"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_constructs_with_different_meaning_are_refused_without_output() {
    let root = root();
    let cases = [
        (
            "int-division",
            "package p\n\nfunc F(a int64, b int64) int64 {\n\treturn a / b\n}\n",
        ),
        (
            "struct-by-value",
            "package p\n\ntype S struct {\n\tn int64\n}\n\nfunc F(s S) int64 {\n\treturn s.n\n}\n",
        ),
        (
            "mixed-types",
            "package p\n\nfunc F(a int64, b float64) float64 {\n\treturn float64(a) + b\n}\n",
        ),
        (
            "goroutine",
            "package p\n\nfunc G() {}\n\nfunc F() {\n\tgo G()\n}\n",
        ),
        (
            "multiple-results",
            "package p\n\nfunc F() (int64, int64) {\n\treturn 1, 2\n}\n",
        ),
        (
            "import",
            "package p\n\nimport \"fmt\"\n\nfunc F() {\n\tfmt.Println(1)\n}\n",
        ),
        (
            "continue-skips-update",
            "package p\n\nfunc F(n int64) int64 {\n\tt := int64(0)\n\tfor i := int64(0); i < n; i++ {\n\t\tif i == 2 {\n\t\t\tcontinue\n\t\t}\n\t\tt += i\n\t}\n\treturn t\n}\n",
        ),
        (
            "map",
            "package p\n\nfunc F(m map[string]int64) int64 {\n\treturn 1\n}\n",
        ),
        (
            "tagless-multi-condition",
            "package p\n\nfunc F(n int64) int64 {\n\tswitch {\n\tcase n > 0, n < -10:\n\t\treturn 1\n\t}\n\treturn 0\n}\n",
        ),
        (
            "tagless-break",
            "package p\n\nfunc F(n int64) int64 {\n\tswitch {\n\tcase n > 0:\n\t\tn = 1\n\t\tbreak\n\t}\n\treturn n\n}\n",
        ),
        (
            "tagless-default-not-last",
            "package p\n\nfunc F(n int64) int64 {\n\tswitch {\n\tdefault:\n\t\treturn 0\n\tcase n > 0:\n\t\treturn 1\n\t}\n}\n",
        ),
    ];
    for (label, source) in cases {
        let src = root.join(format!("src-{label}"));
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("m.go"), source).unwrap();
        let out = root.join(format!("out-{label}"));
        let result = convert(&src, "python", &out);
        assert!(!result.status.success(), "{label} must be refused");
        assert!(!out.exists(), "{label} must not publish");
    }
    std::fs::remove_dir_all(root).unwrap();
}
