//! JSDoc-typed JavaScript: Node runs the original `.js` directly (the oracle); the
//! generated Python, Rust and Go must print the same values. Untyped JavaScript is refused.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js_behavior")
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-js-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

/// Node's ESM loader needs a file URL on Windows, where a bare `C:\...` path
/// is parsed as a URL scheme instead of a path.
fn import_url(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    format!("file:///{}", text.trim_start_matches('/'))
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

fn stdout(output: std::process::Output, who: &str) -> Vec<String> {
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

#[test]
fn jsdoc_typed_javascript_matches_node_in_python_rust_and_go() {
    let root = root();
    let source = fixture().join("src");
    let calls = [
        ("fib", vec![10.0]),
        ("fib", vec![0.0]),
        ("add", vec![2.0, 3.5]),
        ("add", vec![-4.0, 1.0]),
        ("run", vec![1.0, 2.0]),
        ("run", vec![-3.0, 5.0]),
        ("double", vec![21.0]),
        ("triple", vec![-2.5]),
        ("sumTo", vec![10.0]),
    ];
    let render = |name: &str, args: &[f64]| {
        format!(
            "{name}({})",
            args.iter()
                .map(|a| format!("{a:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };

    // Oracle: Node executes the original JavaScript.
    let mut oracle = format!(
        "import {{ fib, add, run, double, triple, sumTo }} from \"{}\";\n",
        import_url(&source.join("calc.js"))
    );
    for (name, args) in &calls {
        oracle.push_str(&format!("console.log({});\n", render(name, args)));
    }
    std::fs::write(root.join("oracle.mjs"), oracle).unwrap();
    let node = Command::new("node")
        .current_dir(&root)
        .arg("oracle.mjs")
        .output()
        .unwrap();
    let expected = stdout(node, "node");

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
        driver.push_str(&format!("print({})\n", render(name, args)));
    }
    std::fs::write(py_out.join("backend/driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py_out.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, stdout(python, "python"));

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
            render(name, args)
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
    assert_eq!(expected, stdout(rust, "rust"));

    // Go.
    if Command::new("go").arg("version").output().is_ok() {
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
            let go_args = args
                .iter()
                .map(|a| format!("float64({a:?})"))
                .collect::<Vec<_>>()
                .join(", ");
            main.push_str(&format!("\tfmt.Println({name}({go_args}))\n"));
        }
        main.push_str("}\n");
        std::fs::write(dir.join("driver.go"), main).unwrap();
        let build = Command::new("go")
            .args(["build", "-o", "driver_bin", "."])
            .current_dir(&dir)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let go = Command::new(dir.join("driver_bin")).output().unwrap();
        assert_eq!(expected, stdout(go, "go"));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn untyped_or_partially_typed_javascript_is_refused_without_output() {
    let root = root();
    for (label, source) in [
        ("untyped", "export function f(a, b) { return a + b; }\n"),
        ("untyped-arrow", "export const f = (a, b) => a + b;\n"),
        (
            "missing-return",
            "/**\n * @param {number} a\n */\nexport function f(a) { return a; }\n",
        ),
        (
            "untyped-local",
            "/**\n * @param {number} a\n * @returns {number}\n */\nexport function f(a) { const t = a; return t; }\n",
        ),
    ] {
        let src = root.join(format!("src-{label}"));
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("m.js"), source).unwrap();
        let out = root.join(format!("out-{label}"));
        let result = convert(&src, "python", &out);
        assert!(!result.status.success(), "{label} must be refused");
        assert!(!out.exists(), "{label} must not publish");
    }
    std::fs::remove_dir_all(root).unwrap();
}
