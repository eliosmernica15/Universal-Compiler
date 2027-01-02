//! Behavioral-equivalence tests for the Python -> Rust conversion.
//!
//! The original Python is run with the real interpreter and the generated Rust
//! is compiled and run with `rustc`; both print the same lines, which must be
//! identical. The interpreter and compiler are used only as test oracles.
//! Constructs without a semantics-preserving mapping must be refused without
//! publishing any output.

#[path = "fixtures/behavior_harness/mod.rs"]
mod harness;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temporary_root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-behavior-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

/// stdout as logical lines. The Windows Python oracle prints CRLF while
/// generated Rust programs print LF, so raw byte comparison is not portable.
fn out_lines(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn convert(source: &Path, spec: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["convert"])
        .arg(source)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(output)
        .arg("--json")
        .output()
        .unwrap()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python_behavior")
}

const CASES: &[&str] = &[
    "total_of(0)",
    "total_of(1)",
    "total_of(100)",
    "fib(0)",
    "fib(1)",
    "fib(15)",
    "power(2, 0)",
    "power(2, 10)",
    "power(-3, 3)",
    "power(7, 0)",
    "classify(5)",
    "classify(0)",
    "classify(-5)",
    "greet(\"world\")",
    "greet(\"\")",
];

/// Enum cases live in `color.py` / `color.rs` and are driven separately.
const COLOR_CASES: &[&str] = &["label(-4)", "label(0)", "label(9)"];

/// Python and Rust spell calls identically for these cases, except that Rust
/// needs `&str` string arguments to be owned and prints with `{}`.
fn python_driver() -> String {
    let mut script = String::from("from calc import *\n");
    for case in CASES {
        script.push_str(&format!("print({case})\n"));
    }
    script
}

fn rust_driver() -> String {
    let mut script = String::from("use backend::calc::*;\nfn main() {\n");
    for case in CASES {
        let call = case
            .replace("(\"", "(String::from(\"")
            .replace("\")", "\"))");
        script.push_str(&format!("    println!(\"{{}}\", {call});\n"));
    }
    script.push_str("}\n");
    script
}

#[test]
fn python_to_rust_preserves_in_range_integer_loop_recursion_and_string_behavior() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // Oracle: the real Python interpreter on the original source.
    let python_file = root.join("driver.py");
    std::fs::write(&python_file, python_driver()).unwrap();
    std::fs::copy(fixture.join("app/calc.py"), root.join("calc.py")).unwrap();
    let python = Command::new("python3")
        .args(["-B"])
        .arg(&python_file)
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );

    // Generated Rust: compile as a library crate, then link the driver to it.
    let library = Command::new("rustc")
        .args(["--edition=2021", "--crate-type=lib", "--crate-name=backend"])
        .args(["-A", "warnings", "--out-dir"])
        .arg(&root)
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&library.stderr)
    );
    let driver = root.join("driver.rs");
    std::fs::write(&driver, rust_driver()).unwrap();
    let binary = root.join("driver_bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(&driver)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "driver did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(&binary).output().unwrap();
    assert!(rust.status.success());

    assert_eq!(
        out_lines(&rust),
        out_lines(&python),
        "generated Rust behaves differently from the Python source"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_to_python_preserves_behavior() {
    // Python sources lower through the shared IR into the Python dataclasses
    // backend. The generated module must print exactly what the original
    // Python prints for the same calls.
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("python");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/python.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // Oracle: the real Python interpreter on the original source.
    let oracle_driver = root.join("driver.py");
    std::fs::write(&oracle_driver, python_driver()).unwrap();
    std::fs::copy(fixture.join("app/calc.py"), root.join("calc.py")).unwrap();
    let oracle = Command::new("python3")
        .args(["-B"])
        .arg(&oracle_driver)
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "python oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );

    // Generated Python: run the same driver inside the published backend.
    let backend = output.join("backend");
    let generated_driver = backend.join("driver.py");
    std::fs::write(&generated_driver, python_driver()).unwrap();
    let generated = Command::new("python3")
        .args(["-B"])
        .arg("driver.py")
        .env_remove("PYTHONPATH")
        .current_dir(&backend)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "generated python failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );

    assert_eq!(
        out_lines(&generated),
        out_lines(&oracle),
        "generated Python behaves differently from the Python source"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_hazards_are_refused_and_publish_nothing() {
    let fixture = fixture_dir();
    // Each construct has Python semantics that Rust would silently change.
    let hazards: &[(&str, &str)] = &[
        (
            "operand_returning_and",
            "def f(a: int, b: int) -> int:\n    return a and b\n",
        ),
        (
            "builtin_method_call",
            "def f(s: str) -> str:\n    return s.upper()\n",
        ),
        (
            "collection_truthiness",
            "def f(xs: list[int]) -> str:\n    if xs:\n        return \"x\"\n    return \"y\"\n",
        ),
        (
            "string_slice",
            "def f(xs: list[int]) -> list[int]:\n    return xs[0:2]\n",
        ),
        (
            "negative_index",
            "def f(xs: list[int]) -> int:\n    return xs[-1]\n",
        ),
        (
            "alias_binding",
            "def f(xs: list[int]) -> int:\n    ys: list[int] = xs\n    return ys[0]\n",
        ),
        (
            "dict_assignment",
            "def f(d: dict[str, int], k: str, v: int) -> int:\n    d[k] = v\n    return d[k]\n",
        ),
        (
            "dict_length",
            "def f(d: dict[str, int]) -> int:\n    return len(d)\n",
        ),
        (
            "class_inheritance",
            "class Base:\n    x: int\n\n    def __init__(self, x: int) -> None:\n        self.x = x\n\n\nclass Child(Base):\n    def double(self) -> int:\n        return self.x * 2\n",
        ),
        (
            "membership",
            "def f(x: int, xs: list[int]) -> bool:\n    return x in xs\n",
        ),
        (
            "identity",
            "def f(a: int, b: int) -> bool:\n    return a is b\n",
        ),
        (
            "keyword_arguments",
            "def g(a: int, b: int) -> int:\n    return a - b\ndef f() -> int:\n    return g(b=1, a=2)\n",
        ),
        (
            "default_arguments",
            "def f(a: int = 5) -> int:\n    return a\n",
        ),
        (
            "exceptions",
            "def f(n: int) -> int:\n    try:\n        return n\n    finally:\n        n = n + 1\n",
        ),
        (
            "async_function",
            "async def f(n: int) -> int:\n    return n\n",
        ),
        (
            "tuple",
            "def f() -> tuple[int, int]:\n    return (1, 2)\n",
        ),
        (
            "union_parameter",
            "def f(x: int | str) -> int:\n    return 1\n",
        ),
        (
            "chained_comparison",
            "def f(a: int, b: int, c: int) -> bool:\n    return a < b < c\n",
        ),
        (
            "power_operator",
            "def f(a: int, b: int) -> int:\n    return a ** b\n",
        ),
        (
            "string_repetition",
            "def f(s: str) -> str:\n    return s * 2\n",
        ),
        (
            "mixed_string_concatenation",
            "def f(n: int) -> str:\n    return \"v\" + n\n",
        ),
        (
            "str_builtin",
            "def f(n: int) -> str:\n    return str(n)\n",
        ),
        (
            "dict_iteration",
            "def f(d: dict[str, int]) -> int:\n    t: int = 0\n    for k in d:\n        t = t + d[k]\n    return t\n",
        ),
        (
            "dict_literal",
            "def f() -> int:\n    d: dict[str, int] = {\"a\": 1}\n    return d[\"a\"]\n",
        ),
        (
            "set_literal",
            "def f() -> int:\n    s: set[int] = {1, 2}\n    return 1\n",
        ),
        (
            "not_on_collection",
            "def f(xs: list[int]) -> bool:\n    return not xs\n",
        ),
    ];
    for (name, source) in hazards {
        let root = temporary_root();
        let src = root.join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("m.py"), source).unwrap();
        let output = root.join("out");
        let result = convert(&src, &fixture.join("specs/rust.toml"), &output);
        assert!(
            !result.status.success(),
            "{name}: hazardous construct was converted"
        );
        assert!(!output.exists(), "{name}: output was published");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn python_string_indexing_matches_generated_rust_by_code_point() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def first(s: str) -> str:\n    return s[0]\n",
    )
    .unwrap();
    let output = root.join("out");
    let result = convert(&src, &fixture.join("specs/rust.toml"), &output);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(src.join("m.py"), root.join("m.py")).unwrap();
    std::fs::write(
        root.join("driver.py"),
        "exec(open('m.py').read())\nprint(ord(first('abc')))\nprint(ord(first('\\u00e9')))\n",
    )
    .unwrap();
    std::fs::write(
        root.join("driver.rs"),
        "#[path = \"out/backend/lib.rs\"]\nmod backend;\nfn main() {\n    println!(\"{}\", backend::m::first(\"abc\".to_string()).chars().next().unwrap() as u32);\n    println!(\"{}\", backend::m::first(\"\\u{00e9}\".to_string()).chars().next().unwrap() as u32);\n}\n",
    )
    .unwrap();
    let python = Command::new("python3")
        .args(["-B", "driver.py"])
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );
    let binary = root.join("bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg("driver.rs")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(&binary).output().unwrap();
    assert!(rust.status.success());
    assert_eq!(out_lines(&rust), out_lines(&python));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_floor_division_matches_generated_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    let source = "def floor_div(a: int, b: int) -> int:\n    return a // b\n\ndef floor_div_float(a: float, b: float) -> float:\n    return a // b\n";
    std::fs::write(src.join("m.py"), source).unwrap();
    let output = root.join("out");
    let result = convert(&src, &fixture.join("specs/rust.toml"), &output);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    let cases = [(-7, 2), (7, -2), (-7, -2), (7, 2), (0, 5), (-1, 8)];
    let mut py = String::from("exec(open('m.py').read())\n");
    let mut rs = String::from("#[path = \"out/backend/lib.rs\"]\nmod backend;\nfn main() {\n");
    for (a, b) in cases {
        py.push_str(&format!("print(floor_div({a}, {b}))\n"));
        rs.push_str(&format!(
            "    println!(\"{{}}\", backend::m::floor_div({a}, {b}));\n"
        ));
    }
    rs.push_str("    assert_eq!(backend::m::floor_div_float(-7.5, 2.0), -4.0);\n    assert_eq!(backend::m::floor_div_float(7.5, -2.0), -4.0);\n}\n");
    std::fs::copy(src.join("m.py"), root.join("m.py")).unwrap();
    std::fs::write(root.join("driver.py"), py).unwrap();
    let python = Command::new("python3")
        .args(["-B", "driver.py"])
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );

    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let binary = root.join("bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg("driver.rs")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(&binary).output().unwrap();
    assert!(rust.status.success());
    assert_eq!(out_lines(&rust), out_lines(&python));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_map_and_set_membership_matches_generated_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    let source = "def has_key(d: dict[str, int], k: str) -> bool:\n    return k in d\n\ndef missing_key(d: dict[str, int], k: str) -> bool:\n    return k not in d\n\ndef has_value(s: set[int], v: int) -> bool:\n    return v in s\n\ndef lookup(d: dict[str, int], k: str) -> int:\n    v: int | None = d.get(k)\n    if v is None:\n        return -1\n    return v\n";
    std::fs::write(src.join("m.py"), source).unwrap();
    let output = root.join("out");
    let result = convert(&src, &fixture.join("specs/rust.toml"), &output);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // Oracle: the real Python interpreter on the original source.
    let python_file = root.join("driver.py");
    std::fs::write(
        &python_file,
        "exec(open('m.py').read())\nd = {'a': 1}\ns = {2}\nprint(int(has_key(d, 'a')))\nprint(int(has_key(d, 'z')))\nprint(int(missing_key(d, 'z')))\nprint(int(missing_key(d, 'a')))\nprint(int(has_value(s, 2)))\nprint(int(has_value(s, 9)))\nprint(lookup(d, 'a'))\nprint(lookup(d, 'z'))\n",
    )
    .unwrap();
    std::fs::copy(src.join("m.py"), root.join("m.py")).unwrap();
    let python = Command::new("python3")
        .args(["-B"])
        .arg(&python_file)
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );

    let driver = root.join("driver.rs");
    std::fs::write(
        &driver,
        "#[path = \"out/backend/lib.rs\"]\nmod backend;\nuse std::collections::{HashMap, HashSet};\nfn main() {\n    let mut d: HashMap<String, i64> = HashMap::new();\n    d.insert(\"a\".to_string(), 1);\n    println!(\"{}\", backend::m::has_key(d.clone(), \"a\".to_string()) as i64);\n    println!(\"{}\", backend::m::has_key(d.clone(), \"z\".to_string()) as i64);\n    println!(\"{}\", backend::m::missing_key(d.clone(), \"z\".to_string()) as i64);\n    println!(\"{}\", backend::m::missing_key(d.clone(), \"a\".to_string()) as i64);\n    let mut s: HashSet<i64> = HashSet::new();\n    s.insert(2);\n    println!(\"{}\", backend::m::has_value(s.clone(), 2) as i64);\n    println!(\"{}\", backend::m::has_value(s, 9) as i64);\n    println!(\"{}\", backend::m::lookup(d.clone(), \"a\".to_string()));\n    println!(\"{}\", backend::m::lookup(d, \"z\".to_string()));\n}\n",
    )
    .unwrap();
    let binary = root.join("bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg(&driver)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(&binary).output().unwrap();
    assert!(rust.status.success());
    assert_eq!(out_lines(&rust), out_lines(&python));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_set_add_matches_generated_python() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    let source = "def has_value(s: set[int], v: int) -> bool:\n    return v in s\n\ndef make_set() -> int:\n    s: set[int] = {1}\n    s.add(2)\n    s.add(2)\n    if has_value(s, 2):\n        return 1\n    return 0\n\ndef grow(s: set[int]) -> int:\n    s.add(9)\n    if has_value(s, 9):\n        return 1\n    return 0\n\ndef clear_local() -> int:\n    s: set[int] = {1}\n    s.add(2)\n    s.clear()\n    if has_value(s, 2):\n        return 1\n    return 0\n";
    std::fs::write(src.join("m.py"), source).unwrap();

    // Oracle: the real Python interpreter on the original source.
    let oracle_file = root.join("oracle.py");
    std::fs::write(
        &oracle_file,
        "exec(open('m.py').read())\nprint(make_set())\nprint(grow({3}))\nprint(clear_local())\n",
    )
    .unwrap();
    std::fs::copy(src.join("m.py"), root.join("m.py")).unwrap();
    let python = Command::new("python3")
        .args(["-B"])
        .arg(&oracle_file)
        .env_remove("PYTHONPATH")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "python oracle failed: {}",
        String::from_utf8_lossy(&python.stderr)
    );

    // Generated Python (identity lowering through the IR).
    let output = root.join("out");
    let result = convert(&src, &fixture.join("specs/python.toml"), &output);
    assert!(
        result.status.success(),
        "conversion failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let driver = output.join("backend/driver.py");
    std::fs::write(
        &driver,
        "from m import *\nprint(make_set())\nprint(grow({3}))\nprint(clear_local())\n",
    )
    .unwrap();
    let generated = Command::new("python3")
        .args(["-B"])
        .arg("driver.py")
        .env_remove("PYTHONPATH")
        .current_dir(output.join("backend"))
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "generated python failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );
    assert_eq!(out_lines(&generated), out_lines(&python));

    // Rust refuses set mutation of parameters (by-value collections) and
    // non-empty set literals; the conversion must publish nothing.
    let rust_out = root.join("rust-out");
    let refused = convert(&src, &fixture.join("specs/rust.toml"), &rust_out);
    assert!(
        !refused.status.success(),
        "Python set mutation must be refused for Rust: {}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert!(!rust_out.exists());

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_integer_overflow_fails_loudly_instead_of_wrapping() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("big.py"),
        "def grow(a: int) -> int:\n    return a * a\n",
    )
    .unwrap();
    let output = root.join("out");
    let result = convert(&src, &fixture.join("specs/rust.toml"), &output);
    assert!(result.status.success());
    let driver = root.join("driver.rs");
    std::fs::write(
        &driver,
        "#[path = \"out/backend/lib.rs\"]\nmod backend;\nfn main() { println!(\"{}\", backend::big::grow(3_037_000_500)); }\n",
    )
    .unwrap();
    let binary = root.join("bin");
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(&binary)
        .arg(&driver)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&binary).output().unwrap();
    // Python would print 9223372037000250000; Rust must not print a wrapped value.
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("integer overflow"));
    assert!(run.stdout.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_class_state_mutation_matches_in_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    std::fs::copy(fixture.join("app/counter.py"), root.join("counter.py")).unwrap();
    std::fs::write(
        root.join("driver.py"),
        "from counter import Counter\nc = Counter(2)\nprint(c.increment(3))\nprint(c.increment(-10))\nprint(c.describe())\nprint(c.count)\nd = Counter(0)\nprint(d.describe())\nprint(d.increment(1))\nprint(d.describe())\nfrom counter import make_and_bump, describe_after\nprint(make_and_bump(1, 2))\nprint(make_and_bump(-5, 2))\nprint(describe_after(-5, 2))\nprint(describe_after(-5, 9))\n",
    )
    .unwrap();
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
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    std::fs::write(
        root.join("driver.rs"),
        "use backend::counter::{describe_after, make_and_bump, Counter};\nfn main() {\n let mut c = Counter::new(2);\n println!(\"{}\", c.increment(3));\n println!(\"{}\", c.increment(-10));\n println!(\"{}\", c.describe());\n println!(\"{}\", c.count);\n let mut d = Counter::new(0);\n println!(\"{}\", d.describe());\n println!(\"{}\", d.increment(1));\n println!(\"{}\", d.describe());\n println!(\"{}\", make_and_bump(1, 2));\n println!(\"{}\", make_and_bump(-5, 2));\n println!(\"{}\", describe_after(-5, 2));\n println!(\"{}\", describe_after(-5, 9));\n}\n",
    )
    .unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("bin"))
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
    let rust = Command::new(root.join("bin")).output().unwrap();
    assert_eq!(out_lines(&rust), out_lines(&python));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_enum_dispatch_matches_in_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(fixture.join("app/color.py"), root.join("color.py")).unwrap();
    let mut py = String::from("from color import label\n");
    let mut rs = String::from("use backend::color::label;\nfn main() {\n");
    for case in COLOR_CASES {
        py.push_str(&format!("print({case})\n"));
        rs.push_str(&format!("    println!(\"{{}}\", {case});\n"));
    }
    rs.push_str("}\n");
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
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("bin"))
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
    let rust = Command::new(root.join("bin")).output().unwrap();
    assert_eq!(out_lines(&rust), ["red", "green", "blue"]);
    assert_eq!(out_lines(&python), ["red", "green", "blue"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_list_iteration_matches_in_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(fixture.join("app/lists.py"), root.join("lists.py")).unwrap();
    // (python expression, rust expression); both print identically via Debug/str.
    let cases = [
        ("total([])", "total(vec![])"),
        ("total([1, 2, 3, 4])", "total(vec![1, 2, 3, 4])"),
        ("total([-5, 5])", "total(vec![-5, 5])"),
        ("count_pos([3, -1, 0, 7])", "count_pos(vec![3, -1, 0, 7])"),
        ("make()", "make()"),
        (
            "word_count(['a', 'b'])",
            "word_count(vec![String::from(\"a\"), String::from(\"b\")])",
        ),
    ];
    let mut py = String::from("from lists import *\n");
    let mut rs = String::from("use backend::lists::*;\nfn main() {\n");
    for (python_case, rust_case) in cases {
        py.push_str(&format!("print({python_case})\n"));
        rs.push_str(&format!("    println!(\"{{:?}}\", {rust_case});\n"));
    }
    rs.push_str("}\n");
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
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("bin"))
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
    let rust = Command::new(root.join("bin")).output().unwrap();
    assert_eq!(out_lines(&rust), out_lines(&python));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_protocol_dispatch_matches_in_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(fixture.join("app/shapes.py"), root.join("shapes.py")).unwrap();
    let inputs = [0, 3, -4, 10];
    let mut py = String::from("from shapes import run, bounded, pair_total, via_factory\n");
    let mut rs = String::from(
        "use backend::shapes::{bounded, pair_total, run, via_factory};\nfn main() {\n",
    );
    for input in inputs {
        py.push_str(&format!(
            "print(run({input}))\nprint(bounded({input}))\nprint(pair_total({input}, 3))\nprint(via_factory({input}))\n"
        ));
        rs.push_str(&format!(
            "    println!(\"{{}}\", run({input}));\n    println!(\"{{}}\", bounded({input}));\n    println!(\"{{}}\", pair_total({input}, 3));\n    println!(\"{{}}\", via_factory({input}));\n"
        ));
    }
    rs.push_str("}\n");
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
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("bin"))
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
    let rust = Command::new(root.join("bin")).output().unwrap();
    assert_eq!(out_lines(&python), out_lines(&rust));
    std::fs::remove_dir_all(root).unwrap();
}

fn rust_spec() -> PathBuf {
    harness::fixture("python_behavior/specs/rust.toml")
}

/// Converts `files` (relative name, source) to Rust and returns the output dir.
fn convert_python(scratch: &harness::Scratch, files: &[(&str, &str)]) -> PathBuf {
    for (name, source) in files {
        scratch.write(&format!("src/{name}"), source);
    }
    let output = scratch.path("rust");
    harness::convert_ok(&scratch.path("src"), &rust_spec(), &output);
    output
}

/// Runs the same observations against the original Python (copied into the
/// scratch root) and the generated Rust, and requires identical output lines.
fn compare_python_and_rust(
    scratch: &harness::Scratch,
    copies: &[&str],
    python_driver: &str,
    rust_driver: &str,
) {
    for name in copies {
        std::fs::copy(scratch.path(&format!("src/{name}")), scratch.path(name)).unwrap();
    }
    let python = harness::run_python(scratch.root(), python_driver);
    harness::compile_rust_library(scratch.root(), &scratch.path("rust/backend/lib.rs"));
    let rust = harness::run_rust_driver(scratch.root(), rust_driver);
    assert_eq!(
        harness::lines(&rust, "rust"),
        harness::lines(&python, "python"),
        "generated Rust behaves differently from the Python source"
    );
}

#[test]
fn python_division_matches_and_zero_division_fails_loudly() {
    let scratch = harness::Scratch::new("py-division");
    convert_python(
        &scratch,
        &[(
            "dmath.py",
            "def mean(total: int, count: int) -> float:\n    return total / count\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["dmath.py"],
        "from dmath import mean\nprint(mean(7, 2))\nprint(mean(-7, 2))\nprint(mean(1, 4))\n",
        "use backend::dmath::mean;\nfn main() {\n    println!(\"{}\", mean(7, 2));\n    println!(\"{}\", mean(-7, 2));\n    println!(\"{}\", mean(1, 4));\n}\n",
    );
    // A zero divisor is a Python exception; the Rust adapter must fail too
    // instead of silently returning infinity.
    let python = harness::run_python(
        scratch.root(),
        "from dmath import mean\nprint(mean(1, 0))\n",
    );
    assert!(
        !python.status.success(),
        "Python must raise on zero division"
    );
    let rust = harness::run_rust_driver(
        scratch.root(),
        "use backend::dmath::mean;\nfn main() { println!(\"{}\", mean(1, 0)); }\n",
    );
    assert!(
        !rust.status.success(),
        "generated Rust must fail on zero division"
    );
    assert!(rust.stdout.is_empty(), "no partial value may be printed");
    assert!(String::from_utf8_lossy(&rust.stderr).contains("integer division"));
}

#[test]
fn python_modulo_matches_in_rust_for_both_operand_signs() {
    let scratch = harness::Scratch::new("py-modulo");
    convert_python(
        &scratch,
        &[(
            "mmath.py",
            "def imod(a: int, b: int) -> int:\n    return a % b\n\ndef fmod(a: float, b: float) -> float:\n    return a % b\n",
        )],
    );
    let calls = [
        ("imod(7, 3)", "imod(7, 3)"),
        ("imod(-7, 3)", "imod(-7, 3)"),
        ("imod(7, -3)", "imod(7, -3)"),
        ("imod(-7, -3)", "imod(-7, -3)"),
        ("imod(6, 3)", "imod(6, 3)"),
        ("fmod(7.5, 2.0)", "fmod(7.5, 2.0)"),
        ("fmod(-7.5, 2.0)", "fmod(-7.5, 2.0)"),
        ("fmod(7.5, -2.0)", "fmod(7.5, -2.0)"),
        ("fmod(-7.5, -2.0)", "fmod(-7.5, -2.0)"),
    ];
    let mut python = String::from("from mmath import imod, fmod\n");
    let mut rust = String::from("use backend::mmath::{imod, fmod};\nfn main() {\n");
    for (python_call, rust_call) in calls {
        python.push_str(&format!("print({python_call})\n"));
        rust.push_str(&format!("    println!(\"{{}}\", {rust_call});\n"));
    }
    rust.push_str("}\n");
    compare_python_and_rust(&scratch, &["mmath.py"], &python, &rust);

    // A zero divisor is a Python exception; the Rust adapter must fail too.
    let python = harness::run_python(
        scratch.root(),
        "from mmath import imod\nprint(imod(1, 0))\n",
    );
    assert!(
        !python.status.success(),
        "Python must raise on modulo by zero"
    );
    let rust = harness::run_rust_driver(
        scratch.root(),
        "use backend::mmath::imod;\nfn main() { println!(\"{}\", imod(1, 0)); }\n",
    );
    assert!(
        !rust.status.success(),
        "generated Rust must fail on modulo by zero"
    );
    assert!(rust.stdout.is_empty(), "no partial value may be printed");
}

#[test]
fn python_boolean_logic_and_not_match_in_rust() {
    let scratch = harness::Scratch::new("py-bool");
    convert_python(
        &scratch,
        &[(
            "logic.py",
            "def both(a: bool, b: bool) -> bool:\n    return a and b\n\ndef either(a: bool, b: bool) -> bool:\n    return a or b\n\ndef negate(a: bool) -> bool:\n    return not a\n",
        )],
    );
    let mut python = String::from("from logic import both, either, negate\n");
    let mut rust = String::from("use backend::logic::{both, either, negate};\nfn main() {\n");
    for a in [false, true] {
        for b in [false, true] {
            let py = |value: bool| if value { "True" } else { "False" };
            python.push_str(&format!(
                "print(int(both({}, {})), int(either({}, {})))\n",
                py(a),
                py(b),
                py(a),
                py(b)
            ));
            rust.push_str(&format!(
                "    println!(\"{{}} {{}}\", both({a}, {b}) as i64, either({a}, {b}) as i64);\n"
            ));
        }
    }
    python.push_str("print(int(negate(False)), int(negate(True)))\n");
    rust.push_str("    println!(\"{} {}\", negate(false) as i64, negate(true) as i64);\n}\n");
    compare_python_and_rust(&scratch, &["logic.py"], &python, &rust);
}

#[test]
fn python_none_equality_and_identity_checks_match_in_rust() {
    let scratch = harness::Scratch::new("py-none");
    convert_python(
        &scratch,
        &[(
            "noneq.py",
            "def is_missing(value: int | None) -> bool:\n    return value == None\n\ndef is_present(value: int | None) -> bool:\n    return value is not None\n",
        )],
    );
    let calls = [
        ("is_missing(None)", "is_missing(None)"),
        ("is_missing(3)", "is_missing(Some(3))"),
        ("is_present(None)", "is_present(None)"),
        ("is_present(3)", "is_present(Some(3))"),
    ];
    let mut python = String::from("from noneq import is_missing, is_present\n");
    let mut rust = String::from("use backend::noneq::{is_missing, is_present};\nfn main() {\n");
    for (python_call, rust_call) in calls {
        python.push_str(&format!("print(int({python_call}))\n"));
        rust.push_str(&format!("    println!(\"{{}}\", {rust_call} as i64);\n"));
    }
    rust.push_str("}\n");
    compare_python_and_rust(&scratch, &["noneq.py"], &python, &rust);
}

#[test]
fn python_dict_reads_match_and_missing_keys_fail_in_rust() {
    let scratch = harness::Scratch::new("py-dict-read");
    convert_python(
        &scratch,
        &[(
            "mapread.py",
            "def value_of(d: dict[str, int], key: str) -> int:\n    return d[key]\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["mapread.py"],
        "from mapread import value_of\nprint(value_of({\"a\": 3, \"b\": 4}, \"a\"))\n",
        "use std::collections::HashMap;\nuse backend::mapread::value_of;\nfn main() {\n    let mut d: HashMap<String, i64> = HashMap::new();\n    d.insert(String::from(\"a\"), 3);\n    d.insert(String::from(\"b\"), 4);\n    println!(\"{}\", value_of(d, String::from(\"a\")));\n}\n",
    );
    // Missing key: KeyError in Python, a panic in Rust, never a default value.
    let python = harness::run_python(
        scratch.root(),
        "from mapread import value_of\nprint(value_of({\"a\": 3}, \"b\"))\n",
    );
    assert!(!python.status.success());
    let rust = harness::run_rust_driver(
        scratch.root(),
        "use std::collections::HashMap;\nuse backend::mapread::value_of;\nfn main() {\n    let mut d: HashMap<String, i64> = HashMap::new();\n    d.insert(String::from(\"a\"), 3);\n    println!(\"{}\", value_of(d, String::from(\"b\")));\n}\n",
    );
    assert!(!rust.status.success());
    assert!(String::from_utf8_lossy(&rust.stderr).contains("missing key"));
}

#[test]
fn python_list_iteration_leaves_the_list_usable_in_rust() {
    let scratch = harness::Scratch::new("py-list-reuse");
    convert_python(
        &scratch,
        &[(
            "reuse.py",
            "def total_then_size(xs: list[int]) -> int:\n    t: int = 0\n    for x in xs:\n        t = t + x\n    return t + len(xs)\n\n\ndef joined_size(words: list[str]) -> int:\n    n: int = 0\n    for w in words:\n        n = n + 1\n    return n + len(words)\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["reuse.py"],
        "from reuse import total_then_size, joined_size\nprint(total_then_size([1, 2, 3]))\nprint(total_then_size([]))\nprint(joined_size([\"a\", \"b\"]))\n",
        "use backend::reuse::{joined_size, total_then_size};\nfn main() {\n    println!(\"{}\", total_then_size(vec![1, 2, 3]));\n    println!(\"{}\", total_then_size(vec![]));\n    println!(\"{}\", joined_size(vec![String::from(\"a\"), String::from(\"b\")]));\n}\n",
    );
}

#[test]
fn python_generics_match_in_rust() {
    let root = temporary_root();
    let fixture = fixture_dir();
    let output = root.join("rust");
    let result = convert(
        &fixture.join("app"),
        &fixture.join("specs/rust.toml"),
        &output,
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(fixture.join("app/boxes.py"), root.join("boxes.py")).unwrap();
    let inputs = [0, 3, -4, 10];
    let mut py = String::from("from boxes import boxed_num, boxed_str\n");
    let mut rs = String::from("use backend::boxes::{boxed_num, boxed_str};\nfn main() {\n");
    for input in inputs {
        py.push_str(&format!("print(boxed_num({input}))\n"));
        rs.push_str(&format!("    println!(\"{{}}\", boxed_num({input}));\n"));
    }
    for text in ["hi", ""] {
        py.push_str(&format!("print(boxed_str({text:?}))\n"));
        rs.push_str(&format!(
            "    println!(\"{{}}\", boxed_str(String::from({text:?})));\n"
        ));
    }
    rs.push_str("}\n");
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
        .arg(output.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("bin"))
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
    let rust = Command::new(root.join("bin")).output().unwrap();
    assert_eq!(out_lines(&python), out_lines(&rust));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_try_except_without_escaping_control_flow_matches_for_non_throwing_bodies() {
    // Restriction: the Rust target only catches source-level throws. A body that
    // cannot throw behaves identically; a runtime error would abort instead of
    // being caught (recorded in SEMANTIC-COMPATIBILITY.md, not claimed here).
    let scratch = harness::Scratch::new("py-try");
    convert_python(
        &scratch,
        &[(
            "safe.py",
            "def safe(n: int) -> int:\n    r: int = 0\n    try:\n        r = n\n    except Exception:\n        r = 0\n    return r\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["safe.py"],
        "from safe import safe\nprint(safe(3))\nprint(safe(-2))\n",
        "use backend::safe::safe;\nfn main() {\n    println!(\"{}\", safe(3));\n    println!(\"{}\", safe(-2));\n}\n",
    );
}

#[test]
fn python_match_loops_break_and_continue_match_in_rust() {
    let scratch = harness::Scratch::new("py-flow");
    convert_python(
        &scratch,
        &[(
            "flow.py",
            "def classify(n: int) -> str:\n    match n:\n        case 0:\n            return \"zero\"\n        case 1:\n            return \"one\"\n    return \"many\"\n\n\ndef first_positive(xs: list[int]) -> int:\n    for x in xs:\n        if x > 0:\n            return x\n    return 0\n\n\ndef skip_negative(xs: list[int]) -> int:\n    t: int = 0\n    for x in xs:\n        if x < 0:\n            continue\n        t = t + x\n    return t\n\n\ndef countdown(n: int) -> int:\n    t: int = 0\n    while n > 0:\n        n = n - 1\n        if n == 2:\n            break\n        t = t + n\n    return t\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["flow.py"],
        "from flow import *\nprint(classify(0))\nprint(classify(1))\nprint(classify(5))\nprint(first_positive([-1, 0, 3, 4]))\nprint(first_positive([-2]))\nprint(skip_negative([1, -2, 3, -4]))\nprint(countdown(5))\nprint(countdown(0))\nprint(countdown(10))\n",
        "use backend::flow::{classify, countdown, first_positive, skip_negative};\nfn main() {\n    println!(\"{}\", classify(0));\n    println!(\"{}\", classify(1));\n    println!(\"{}\", classify(5));\n    println!(\"{}\", first_positive(vec![-1, 0, 3, 4]));\n    println!(\"{}\", first_positive(vec![-2]));\n    println!(\"{}\", skip_negative(vec![1, -2, 3, -4]));\n    println!(\"{}\", countdown(5));\n    println!(\"{}\", countdown(0));\n    println!(\"{}\", countdown(10));\n}\n",
    );
}

#[test]
fn python_short_circuit_side_effect_order_matches_in_rust() {
    let scratch = harness::Scratch::new("py-short-circuit");
    convert_python(
        &scratch,
        &[(
            "shortcircuit.py",
            "class C:\n    n: int\n\n    def __init__(self, n: int) -> None:\n        self.n = n\n\n    def bump(self) -> int:\n        self.n = self.n + 1\n        return self.n\n\n\ndef run(c: C, a: int) -> int:\n    if a > 0 and c.bump() > 1:\n        return c.n\n    return -c.n\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["shortcircuit.py"],
        "from shortcircuit import C, run\nprint(run(C(0), 1))\nprint(run(C(0), -1))\nprint(run(C(5), 1))\n",
        "use backend::shortcircuit::{run, C};\nfn main() {\n    println!(\"{}\", run(C::new(0), 1));\n    println!(\"{}\", run(C::new(0), -1));\n    println!(\"{}\", run(C::new(5), 1));\n}\n",
    );
}

#[test]
fn python_dataclass_construction_and_method_mutation_match_in_rust() {
    let scratch = harness::Scratch::new("py-dataclass");
    convert_python(
        &scratch,
        &[(
            "point.py",
            "from dataclasses import dataclass\n\n\n@dataclass\nclass Point:\n    x: int\n    y: int\n\n    def swap(self) -> int:\n        a: int = self.x\n        self.x = self.y\n        self.y = a\n        return self.x - self.y\n\n\ndef combine(a: int, b: int) -> int:\n    p: Point = Point(a, b)\n    first: int = p.swap()\n    second: int = p.swap()\n    return first * 10 + second\n",
        )],
    );
    compare_python_and_rust(
        &scratch,
        &["point.py"],
        "from point import combine\nprint(combine(3, 5))\nprint(combine(-2, 7))\n",
        "use backend::point::combine;\nfn main() {\n    println!(\"{}\", combine(3, 5));\n    println!(\"{}\", combine(-2, 7));\n}\n",
    );
}
