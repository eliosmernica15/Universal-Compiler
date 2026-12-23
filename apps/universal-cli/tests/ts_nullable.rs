//! `T | null` parameters: Node is the oracle; Python and Rust must agree. The Rust output
//! unwraps an optional that is read after a null guard. Go maps optional primitive
//! parameters to `*T`.

use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCE: &str = "export function pick(a: number, b: number | null): number {\n  if (b === null) {\n    return a;\n  }\n  return a + b;\n}\n\nexport function has(b: number | null): boolean {\n  return b !== null;\n}\n";

fn spec(target: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ts_behavior/specs")
        .join(format!("{target}.toml"))
}

/// Node's ESM loader needs a file URL on Windows, where a bare `C:\...` path
/// is parsed as a URL scheme instead of a path.
fn import_url(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    format!("file:///{}", text.trim_start_matches('/'))
}

fn convert(src: &Path, target: &str, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(src)
        .arg("--spec")
        .arg(spec(target))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap()
}

fn text(output: std::process::Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim_end_matches(".0").to_lowercase())
        .collect()
}

#[test]
fn nullable_parameters_match_node_in_python_and_rust() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-null-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.ts"), SOURCE).unwrap();

    // Node oracle.
    std::fs::write(
        root.join("oracle.ts"),
        format!(
            "import {{ pick, has }} from \"{}\";\nconsole.log(pick(1, 2));\nconsole.log(pick(1, null));\nconsole.log(has(null));\nconsole.log(has(0));\n",
            import_url(&src.join("m.ts"))
        ),
    )
    .unwrap();
    let node = Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .current_dir(&root)
        .arg("oracle.ts")
        .output()
        .unwrap();
    let expected = text(node, "node");

    // Python.
    let py = root.join("py");
    let r = convert(&src, "python", &py);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    std::fs::write(
        py.join("backend/driver.py"),
        "from m import *\nprint(pick(1.0, 2.0))\nprint(pick(1.0, None))\nprint(has(None))\nprint(has(0.0))\n",
    )
    .unwrap();
    let out = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, text(out, "python"));

    // Rust.
    let rs = root.join("rs");
    let r = convert(&src, "rust", &rs);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let lib = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(rs.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        lib.status.success(),
        "{}",
        String::from_utf8_lossy(&lib.stderr)
    );
    std::fs::write(
        root.join("driver.rs"),
        "use backend::m::*;\nfn main() {\n println!(\"{}\", pick(1.0, Some(2.0)));\n println!(\"{}\", pick(1.0, None));\n println!(\"{}\", has(None));\n println!(\"{}\", has(Some(0.0)));\n}\n",
    )
    .unwrap();
    let c = Command::new("rustc")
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
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    let out = Command::new(root.join("driver_bin")).output().unwrap();
    assert_eq!(expected, text(out, "rust"));

    // Go: optional primitives are `*T` parameters; nil is null.
    if Command::new("go").arg("version").output().is_ok() {
        let go = root.join("go");
        let r = convert(&src, "go", &go);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let dir = root.join("gopkg");
        std::fs::create_dir(&dir).unwrap();
        for entry in std::fs::read_dir(go.join("backend")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let body = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                dir.join(name),
                body.replace("package backend", "package main"),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("driver.go"),
            "package main\n\nimport \"fmt\"\n\nfunc main() {\n\ttwo, zero := 2.0, 0.0\n\tfmt.Println(pick(1.0, &two))\n\tfmt.Println(pick(1.0, nil))\n\tfmt.Println(has(nil))\n\tfmt.Println(has(&zero))\n}\n",
        )
        .unwrap();
        let run = Command::new("go")
            .args(["run", "."])
            .current_dir(&dir)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert_eq!(expected, text(run, "go"));
    }
    std::fs::remove_dir_all(root).unwrap();
}

const PY_SOURCE: &str = "from typing import Optional\n\ndef pick(a: float, b: Optional[float]) -> float:\n    if b is None:\n        return a\n    return a + b\n\ndef has(b: float | None) -> bool:\n    return b is not None\n";

#[test]
fn python_is_none_matches_real_python_in_rust() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-pynull-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), PY_SOURCE).unwrap();
    let driver =
        "print(pick(1.0, 2.0))\nprint(pick(1.0, None))\nprint(has(None))\nprint(has(0.0))\n";
    std::fs::write(
        root.join("oracle.py"),
        format!(
            "import sys\nsys.path.insert(0, {:?})\nfrom m import *\n{driver}",
            src.display().to_string()
        ),
    )
    .unwrap();
    let py = Command::new("python3")
        .arg("-B")
        .arg(root.join("oracle.py"))
        .output()
        .unwrap();
    let expected = text(py, "python oracle");

    let rs = root.join("rs");
    let r = convert(&src, "rust", &rs);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let lib = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(rs.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        lib.status.success(),
        "{}",
        String::from_utf8_lossy(&lib.stderr)
    );
    std::fs::write(
        root.join("driver.rs"),
        "use backend::m::*;\nfn main() {\n println!(\"{}\", pick(1.0, Some(2.0)));\n println!(\"{}\", pick(1.0, None));\n println!(\"{}\", has(None));\n println!(\"{}\", has(Some(0.0)));\n}\n",
    )
    .unwrap();
    let c = Command::new("rustc")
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
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    let out = Command::new(root.join("driver_bin")).output().unwrap();
    assert_eq!(expected, text(out, "rust"));
    std::fs::remove_dir_all(root).unwrap();
}

const JS_SOURCE: &str = "/**\n * @param {number} a\n * @param {number|null} b\n * @returns {number}\n */\nexport function pick(a, b) {\n  if (b === null) {\n    return a;\n  }\n  return a + b;\n}\n\n/**\n * @param {?number} b\n * @returns {boolean}\n */\nexport function has(b) {\n  return b !== null;\n}\n";

#[test]
fn jsdoc_nullable_types_match_node_in_python_and_rust() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-jsnull-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.js"), JS_SOURCE).unwrap();
    std::fs::write(
        root.join("oracle.mjs"),
        format!(
            "import {{ pick, has }} from \"{}\";\nconsole.log(pick(1, 2));\nconsole.log(pick(1, null));\nconsole.log(has(null));\nconsole.log(has(0));\n",
            import_url(&src.join("m.js"))
        ),
    )
    .unwrap();
    let node = Command::new("node")
        .current_dir(&root)
        .arg("oracle.mjs")
        .output()
        .unwrap();
    let expected = text(node, "node");

    let py = root.join("py");
    let r = convert(&src, "python", &py);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    std::fs::write(
        py.join("backend/driver.py"),
        "from m import *\nprint(pick(1.0, 2.0))\nprint(pick(1.0, None))\nprint(has(None))\nprint(has(0.0))\n",
    )
    .unwrap();
    let out = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(py.join("backend"))
        .output()
        .unwrap();
    assert_eq!(expected, text(out, "python"));

    let rs = root.join("rs");
    let r = convert(&src, "rust", &rs);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let lib = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(rs.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        lib.status.success(),
        "{}",
        String::from_utf8_lossy(&lib.stderr)
    );
    std::fs::write(
        root.join("driver.rs"),
        "use backend::m::*;\nfn main() {\n println!(\"{}\", pick(1.0, Some(2.0)));\n println!(\"{}\", pick(1.0, None));\n println!(\"{}\", has(None));\n println!(\"{}\", has(Some(0.0)));\n}\n",
    )
    .unwrap();
    let c = Command::new("rustc")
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
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    let out = Command::new(root.join("driver_bin")).output().unwrap();
    assert_eq!(expected, text(out, "rust"));
    std::fs::remove_dir_all(root).unwrap();
}

#[path = "fixtures/behavior_harness/mod.rs"]
mod harness;

#[test]
fn undefined_is_distinct_from_null_and_is_refused() {
    // `null` is representable (tests above); `undefined` is a different
    // JavaScript value with no IR representation, so it must be refused.
    let scratch = harness::Scratch::new("ts-undefined");
    scratch.write(
        "src/m.ts",
        "export function f(): number | undefined { return undefined; }\n",
    );
    harness::convert_refused(
        &scratch.path("src"),
        &harness::fixture("ts_behavior/specs/python.toml"),
        &scratch.path("out"),
        "undefined",
    );
}

#[test]
fn loose_null_equality_matches_node_in_python_and_rust() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-loose-null");
    let source = "export function isNull(x: number | null): boolean {\n  return x == null;\n}\n";
    scratch.write("src/m.ts", source);
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(isNull(null));\nconsole.log(isNull(5));\n"),
    );
    let expected = harness::lines(&node, "node");

    let py = scratch.path("py");
    harness::convert_ok(
        &scratch.path("src"),
        &harness::fixture("ts_behavior/specs/python.toml"),
        &py,
    );
    let python = harness::run_python(
        &py.join("backend"),
        "from m import *\nprint(str(isNull(None)).lower())\nprint(str(isNull(5.0)).lower())\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);

    let rs = scratch.path("rs");
    harness::convert_ok(
        &scratch.path("src"),
        &harness::fixture("ts_behavior/specs/rust.toml"),
        &rs,
    );
    harness::compile_rust_library(scratch.root(), &rs.join("backend/lib.rs"));
    let rust = harness::run_rust_driver(
        scratch.root(),
        "use backend::m::isNull;\nfn main() {\n    println!(\"{}\", isNull(None));\n    println!(\"{}\", isNull(Some(5.0)));\n}\n",
    );
    assert_eq!(harness::lines(&rust, "rust"), expected);
}
