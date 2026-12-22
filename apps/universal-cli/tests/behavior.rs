//! Behavioral-equivalence tests for the Python -> Rust conversion.
//!
//! The original Python is run with the real interpreter and the generated Rust
//! is compiled and run with `rustc`; both print the same lines, which must be
//! identical. The interpreter and compiler are used only as test oracles.
//! Constructs without a semantics-preserving mapping must be refused without
//! publishing any output.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn temporary_root() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-behavior-test-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root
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
        String::from_utf8_lossy(&rust.stdout),
        String::from_utf8_lossy(&python.stdout),
        "generated Rust behaves differently from the Python source"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_hazards_are_refused_and_publish_nothing() {
    let fixture = fixture_dir();
    // Each construct has Python semantics that Rust would silently change.
    let hazards: &[(&str, &str)] = &[
        (
            "modulo",
            "def f(a: int, b: int) -> int:\n    return a % b\n",
        ),
        (
            "floor_div",
            "def f(a: int, b: int) -> int:\n    return a // b\n",
        ),
        (
            "operand_returning_and",
            "def f(a: int, b: int) -> int:\n    return a and b\n",
        ),
        (
            "builtin_method_call",
            "def f(s: str) -> str:\n    return s.upper()\n",
        ),
        (
            "list_index",
            "def f(xs: list[int]) -> int:\n    return xs[0]\n",
        ),
        (
            "truthiness",
            "def f(a: int) -> str:\n    if a:\n        return \"x\"\n    return \"y\"\n",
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
    assert_eq!(
        String::from_utf8_lossy(&rust.stdout),
        String::from_utf8_lossy(&python.stdout)
    );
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
    assert_eq!(String::from_utf8_lossy(&rust.stdout), "red\ngreen\nblue\n");
    assert_eq!(
        String::from_utf8_lossy(&python.stdout),
        "red\ngreen\nblue\n"
    );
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
    assert_eq!(
        String::from_utf8_lossy(&rust.stdout),
        String::from_utf8_lossy(&python.stdout)
    );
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
    assert_eq!(
        String::from_utf8_lossy(&python.stdout),
        String::from_utf8_lossy(&rust.stdout)
    );
    std::fs::remove_dir_all(root).unwrap();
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
    assert_eq!(
        String::from_utf8_lossy(&python.stdout),
        String::from_utf8_lossy(&rust.stdout)
    );
    std::fs::remove_dir_all(root).unwrap();
}
