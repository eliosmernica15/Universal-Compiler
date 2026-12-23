//! Go backend: the generated Go for the Python fixtures is compiled with the real Go
//! toolchain and compared with real Python; hazards the backend cannot preserve are
//! refused without publishing anything.

use std::path::{Path, PathBuf};
use std::process::Command;

fn go_available() -> bool {
    Command::new("go").arg("version").output().is_ok()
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

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python_behavior")
}

fn convert(source: &Path, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(source)
        .arg("--spec")
        .arg(fixture().join("specs/go.toml"))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap()
}

/// Copies the generated files as `package main` and adds `main` that prints `body`.
fn build_driver(root: &Path, generated: &Path, body: &str) -> PathBuf {
    let dir = root.join("gopkg");
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(generated.join("backend")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let contents = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            dir.join(&name),
            contents.replace("package backend", "package main"),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("driver.go"),
        format!("package main\n\nimport \"fmt\"\n\nfunc main() {{\n{body}}}\n"),
    )
    .unwrap();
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
    dir.join("driver_bin")
}

#[test]
fn python_app_converted_to_go_matches_python() {
    if !go_available() {
        eprintln!("go not installed; skipping");
        return;
    }
    let root = root();
    let out = root.join("go");
    let result = convert(&fixture().join("app"), &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    // (python expression, go expression)
    let cases = [
        ("fib(15)", "fib(int64(15))"),
        ("total_of(10)", "total_of(int64(10))"),
        ("power(2, 10)", "power(int64(2), int64(10))"),
        ("classify(7)", "classify(int64(7))"),
        ("greet('world')", "greet(\"world\")"),
        ("make_and_bump(1, 2)", "make_and_bump(int64(1), int64(2))"),
        (
            "describe_after(-5, 2)",
            "describe_after(int64(-5), int64(2))",
        ),
        ("label(-3)", "label(int64(-3))"),
        ("label(7)", "label(int64(7))"),
        ("run(3)", "run(int64(3))"),
        ("bounded(-4)", "bounded(int64(-4))"),
        ("pair_total(3, -4)", "pair_total(int64(3), int64(-4))"),
        ("via_factory(5)", "via_factory(int64(5))"),
        ("boxed_num(4)", "boxed_num(int64(4))"),
        ("boxed_str('hi')", "boxed_str(\"hi\")"),
        ("total([1, 2, 3, 4])", "total([]int64{1, 2, 3, 4})"),
        (
            "count_pos([3, -1, 0, 7])",
            "count_pos([]int64{3, -1, 0, 7})",
        ),
    ];
    let mut py = String::from(
        "from calc import *\nfrom counter import *\nfrom color import label\nfrom shapes import run, bounded, pair_total, via_factory\nfrom boxes import boxed_num, boxed_str\nfrom lists import total, count_pos\n",
    );
    let mut go = String::new();
    for (python_case, go_case) in cases {
        py.push_str(&format!("print({python_case})\n"));
        go.push_str(&format!("\tfmt.Println({go_case})\n"));
    }
    for name in ["calc", "counter", "color", "shapes", "boxes", "lists"] {
        std::fs::copy(
            fixture().join(format!("app/{name}.py")),
            root.join(format!("{name}.py")),
        )
        .unwrap();
    }
    std::fs::write(root.join("driver.py"), py).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg(root.join("driver.py"))
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "{}",
        String::from_utf8_lossy(&python.stderr)
    );
    let binary = build_driver(&root, &out, &go);
    let golang = Command::new(binary).output().unwrap();
    assert!(
        golang.status.success(),
        "{}",
        String::from_utf8_lossy(&golang.stderr)
    );
    // Compare logical lines: the Windows Python oracle prints CRLF while the
    // generated Go program prints LF.
    let python_text = String::from_utf8_lossy(&python.stdout);
    let go_text = String::from_utf8_lossy(&golang.stdout);
    let python_lines: Vec<&str> = python_text.lines().collect();
    let go_lines: Vec<&str> = go_text.lines().collect();
    assert_eq!(python_lines, go_lines);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_floor_division_matches_go() {
    if !go_available() {
        return;
    }
    let root = root();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def floor_div(a: int, b: int) -> int:\n    return a // b\n\ndef floor_div_float(a: float, b: float) -> float:\n    return a // b\n",
    )
    .unwrap();
    let out = root.join("go");
    let result = convert(&src, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let cases = [(-7, 2), (7, -2), (-7, -2), (7, 2), (0, 5), (-1, 8)];
    let mut body = String::new();
    let mut py = String::from("exec(open('m.py').read())\n");
    for (a, b) in cases {
        body.push_str(&format!(
            "\tfmt.Println(floor_div(int64({a}), int64({b})))\n"
        ));
        py.push_str(&format!("print(floor_div({a}, {b}))\n"));
    }
    body.push_str("\tif floor_div_float(-7.5, 2.0) != -4.0 { panic(\"float floor division\") }\n\tif floor_div_float(7.5, -2.0) != -4.0 { panic(\"float floor division\") }\n");
    std::fs::copy(src.join("m.py"), root.join("m.py")).unwrap();
    std::fs::write(root.join("driver.py"), py).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "{}",
        String::from_utf8_lossy(&python.stderr)
    );
    let binary = build_driver(&root, &out, &body);
    let golang = Command::new(binary).output().unwrap();
    assert!(
        golang.status.success(),
        "{}",
        String::from_utf8_lossy(&golang.stderr)
    );
    let python_lines = String::from_utf8_lossy(&python.stdout)
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let go_lines = String::from_utf8_lossy(&golang.stdout)
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(python_lines, go_lines);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_integer_overflow_panics_instead_of_wrapping() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.py"),
        "def sq(a: int) -> int:\n    return a * a\n\ndef inc(a: int) -> int:\n    return a + 1\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let binary = build_driver(&root, &out, "\tfmt.Println(sq(int64(3037000500)))\n");
    let run = Command::new(binary).output().unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("integer overflow"));
    let binary = build_driver(
        &root,
        &out,
        "\tfmt.Println(sq(int64(3037000499)))\n\tfmt.Println(inc(int64(9223372036854775806)))\n",
    );
    let ok = Command::new(binary).output().unwrap();
    assert!(ok.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ok.stdout),
        "9223372030926249001\n9223372036854775807\n"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_floor_modulo_matches_python_for_both_operand_signs() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.py"),
        "def imod(a: int, b: int) -> int:\n    return a % b\n\ndef fmod(a: float, b: float) -> float:\n    return a % b\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let binary = build_driver(
        &root,
        &out,
        "\tfmt.Println(imod(int64(7), int64(3)), imod(int64(-7), int64(3)), imod(int64(7), int64(-3)), imod(int64(-7), int64(-3)))\n\tfmt.Println(fmod(float64(7.5), float64(2.0)), fmod(float64(-7.5), float64(2.0)))\n",
    );
    let run = Command::new(binary).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    // Python: 7%3=1, -7%3=2, 7%-3=-2, -7%-3=-1, 7.5%2=1.5, -7.5%2=0.5.
    assert_eq!(String::from_utf8_lossy(&run.stdout), "1 2 -2 -1\n1.5 0.5\n");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_backend_refuses_unpreservable_code_without_publishing() {
    let root = root();
    for (label, source) in [
        (
            "truthiness",
            "def f(n: int) -> int:\n    if n:\n        return 1\n    return 0\n",
        ),
        (
            "operand-returning and",
            "def f(a: int, b: int) -> int:\n    return a and b\n",
        ),
    ] {
        let src = root.join(format!("src-{label}"));
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("m.py"), source).unwrap();
        let out = root.join(format!("out-{label}"));
        let result = convert(&src, &out);
        assert!(!result.status.success(), "{label} should be refused");
        assert!(!out.exists(), "{label} must not publish");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_switch_groups_empty_cases_and_refuses_fallthrough() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function sw(n: number): number {\n  let r: number = 0;\n  switch (n) {\n    case 1:\n    case 2:\n      r = 20;\n      break;\n    default:\n      r = 30;\n      break;\n  }\n  return r;\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    // Python/Rust cannot express grouped cases, Go can: only the Go target is used here.
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let binary = build_driver(
        &root,
        &out,
        "\tfmt.Println(sw(float64(1)), sw(float64(2)), sw(float64(3)))\n",
    );
    let run = Command::new(binary).output().unwrap();
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "20 20 30\n");

    let src2 = root.join("src2");
    std::fs::create_dir(&src2).unwrap();
    std::fs::write(
        src2.join("m.ts"),
        "export function sw(n: number): number {\n  let r: number = 0;\n  switch (n) {\n    case 1:\n      r = 1;\n    case 2:\n      r = 2;\n      break;\n  }\n  return r;\n}\n",
    )
    .unwrap();
    let out2 = root.join("out2");
    let refused = convert(&src2, &out2);
    assert!(!refused.status.success());
    assert!(!out2.exists());
    std::fs::remove_dir_all(root).unwrap();
}

const THROW_SOURCE: &str = r#"export function safe_div(a: number, b: number): number {
  let r: number = 0;
  try {
    if (b == 0) {
      throw "div0";
    }
    r = a / b;
  } catch (e) {
    r = -1;
  }
  return r;
}

export function cleanup(n: number): number {
  let log: number = 0;
  try {
    if (n > 5) {
      throw "big";
    }
    log = log + 1;
  } catch (e) {
    log = log + 10;
  } finally {
    log = log + 100;
  }
  return log;
}

export function nested(n: number): number {
  let r: number = 0;
  try {
    try {
      if (n == 1) {
        throw "inner";
      }
      r = r + 1;
    } finally {
      r = r + 100;
    }
  } catch (e) {
    r = r + 1000;
  }
  return r;
}
"#;

#[test]
fn go_try_catch_finally_matches_node() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("m.ts"), THROW_SOURCE).unwrap();
    let calls = [
        ("safe_div", 6.0, Some(3.0)),
        ("safe_div", 6.0, Some(0.0)),
        ("cleanup", 1.0, None),
        ("cleanup", 9.0, None),
        ("nested", 0.0, None),
        ("nested", 1.0, None),
    ];
    let render = |name: &str, a: f64, b: Option<f64>| match b {
        Some(b) => format!("{name}({a:?}, {b:?})"),
        None => format!("{name}({a:?})"),
    };
    let mut ts = THROW_SOURCE.to_string();
    let mut go = String::new();
    for (name, a, b) in calls {
        ts.push_str(&format!("\nconsole.log({});", render(name, a, b)));
        let go_args = match b {
            Some(b) => format!("float64({a:?}), float64({b:?})"),
            None => format!("float64({a:?})"),
        };
        go.push_str(&format!("\tfmt.Println({name}({go_args}))\n"));
    }
    std::fs::write(root.join("oracle.ts"), ts).unwrap();
    let node = Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .current_dir(&root)
        .arg("oracle.ts")
        .output()
        .unwrap();
    assert!(
        node.status.success(),
        "{}",
        String::from_utf8_lossy(&node.stderr)
    );
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let binary = build_driver(&root, &out, &go);
    let run = Command::new(binary).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&run.stdout)
    );

    // The Python target must agree too (it raises a wrapper for non-exception values).
    let py_out = root.join("py");
    let spec =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_behavior/specs/python.toml");
    let py_convert = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(&source)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(&py_out)
        .output()
        .unwrap();
    assert!(
        py_convert.status.success(),
        "{}",
        String::from_utf8_lossy(&py_convert.stderr)
    );
    let mut driver = String::from("from backend.m import *\n");
    for (name, a, b) in calls {
        driver.push_str(&format!("print({})\n", render(name, a, b)));
    }
    std::fs::write(py_out.join("driver.py"), driver).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg("driver.py")
        .current_dir(&py_out)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "{}",
        String::from_utf8_lossy(&python.stderr)
    );
    let normalize = |text: &str| {
        text.lines()
            .map(|line| line.trim_end_matches(".0").to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        normalize(&String::from_utf8_lossy(&node.stdout)),
        normalize(&String::from_utf8_lossy(&python.stdout))
    );

    // Rust target: throw unwinds with a marker payload, try uses catch_unwind.
    let rs_out = root.join("rs");
    let rs_spec =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_behavior/specs/rust.toml");
    let rs_convert = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(&source)
        .arg("--spec")
        .arg(rs_spec)
        .arg("--output")
        .arg(&rs_out)
        .output()
        .unwrap();
    assert!(
        rs_convert.status.success(),
        "{}",
        String::from_utf8_lossy(&rs_convert.stderr)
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
    let mut rs = String::from("use backend::m::*;\nfn main() {\n");
    for (name, a, b) in calls {
        rs.push_str(&format!(
            "    println!(\"{{}}\", {});\n",
            render(name, a, b)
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
    assert!(
        rust.status.success(),
        "{}",
        String::from_utf8_lossy(&rust.stderr)
    );
    assert_eq!(
        normalize(&String::from_utf8_lossy(&node.stdout)),
        normalize(&String::from_utf8_lossy(&rust.stdout))
    );
    assert!(
        rust.stderr.is_empty(),
        "caught throws must not print panic messages: {}",
        String::from_utf8_lossy(&rust.stderr)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_refuses_return_inside_try_body() {
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function f(n: number): number {\n  try {\n    return n;\n  } catch (e) {\n    return 0;\n  }\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(!result.status.success());
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rust_refuses_return_inside_try_body() {
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function f(n: number): number {\n  try {\n    return n;\n  } catch (e) {\n    return 0;\n  }\n}\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(&source)
        .arg("--spec")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/ts_behavior/specs/rust.toml"),
        )
        .arg("--output")
        .arg(&out)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_ternary_matches_node_and_refuses_mixed_branch_types() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    let typescript = "export function sign(n: number): number {\n  return n > 0 ? n : -n;\n}\n\nexport function label(n: number): string {\n  return n > 0 ? \"positive\" : \"other\";\n}\n";
    std::fs::write(source.join("m.ts"), typescript).unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let binary = build_driver(
        &root,
        &out,
        "\tfmt.Println(sign(float64(3)), sign(float64(-4)), label(float64(1)), label(float64(0)))\n",
    );
    let run = Command::new(binary).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "3 4 positive other\n");

    std::fs::write(
        root.join("oracle.ts"),
        format!("{typescript}\nconsole.log(sign(3), sign(-4), label(1), label(0));"),
    )
    .unwrap();
    let node = Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .arg(root.join("oracle.ts"))
        .output()
        .unwrap();
    assert!(
        node.status.success(),
        "{}",
        String::from_utf8_lossy(&node.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&node.stdout),
        "3 4 positive other\n"
    );

    // Branches without a common Go type are refused, not approximated.
    let source2 = root.join("src2");
    std::fs::create_dir(&source2).unwrap();
    std::fs::write(
        source2.join("m.ts"),
        "export function f(n: number): number {\n  return n > 0 ? n : \"x\";\n}\n",
    )
    .unwrap();
    let out2 = root.join("out2");
    let refused = convert(&source2, &out2);
    assert!(!refused.status.success());
    assert!(!out2.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_renames_reserved_and_predeclared_identifiers() {
    if !go_available() {
        return;
    }
    let root = root();
    let source = root.join("src");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function real(n: number): number { return n + 1; }\nexport function init(n: number): number { return n * 2; }\nexport function len(n: number): number { return n - 1; }\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = convert(&source, &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let generated = std::fs::read_to_string(out.join("backend/m.go")).unwrap();
    for original in ["func real(", "func init(", "func len("] {
        assert!(!generated.contains(original), "{original} in {generated}");
    }
    let binary = build_driver(
        &root,
        &out,
        "\tfmt.Println(real_(float64(4)), init_(float64(5)), len_(float64(9)))\n",
    );
    let run = Command::new(binary).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "5 10 8\n");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_inventory_fixture_reports_conversion_boundaries() {
    let root = root();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project_inventory");
    let out = root.join("out");
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(fixture.join("source"))
        .arg("--spec")
        .arg(fixture.join("specs/go.toml"))
        .arg("--output")
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let inventory: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("project-inventory.json")).unwrap())
            .unwrap();
    let files = inventory["files"].as_array().unwrap();
    let find = |path: &str| {
        files
            .iter()
            .find(|file| file["path"] == path)
            .unwrap_or_else(|| panic!("missing classified file {path}"))
    };
    assert_eq!(find("models.ts")["disposition"], "convertible-source");
    assert_eq!(find("models.ts")["handled"], true);
    assert_eq!(find("main.ts")["handled"], true);
    assert_eq!(find("assets/logo.svg")["disposition"], "copyable-resource");
    assert_eq!(find("assets/logo.svg")["handled"], false);
    assert_eq!(find(".env.local")["disposition"], "manual-migration");
    assert_eq!(find(".env.local")["handled"], false);
    assert_eq!(
        find("package.json")["disposition"],
        "mappable-configuration"
    );
    assert_eq!(find("README.md")["disposition"], "manual-migration");

    let graph = inventory["module_graph"].as_array().unwrap();
    assert!(graph.iter().any(|node| {
        node["module"] == "main.ts"
            && node["imports"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("models.ts"))
    }));
    assert_eq!(inventory["project_kind"], "package");
    assert!(inventory["application_roles"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("web-frontend")));

    // The report must state what was not done and never claim it was.
    let not_handled = inventory["not_handled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    for claim in [
        "secret files were not read",
        "asset/resource files were not copied",
        "configuration files were not rewritten",
        "runtime configuration and environment values",
        "dependencies were not installed",
        "source lockfiles were not reused",
    ] {
        assert!(not_handled.contains(claim), "missing `{claim}`");
    }
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out.join("universal.manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["project_inventory"]["artifact"],
        "project-inventory.json"
    );
    let report = std::fs::read_to_string(out.join("universal-report.md")).unwrap();
    assert!(report.contains("Not handled by this conversion"));
    std::fs::remove_dir_all(root).unwrap();
}
