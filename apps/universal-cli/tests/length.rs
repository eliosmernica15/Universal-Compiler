//! `len`/`.length` on arrays across frontends and backends, checked against real runtimes.

use std::path::{Path, PathBuf};
use std::process::Command;

fn spec(target: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ts_behavior/specs")
        .join(format!("{target}.toml"))
}

fn tmp(label: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-{label}-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

fn convert(src: &Path, target: &str, out: &Path) {
    let r = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(src)
        .arg("--spec")
        .arg(spec(target))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap();
    assert!(
        r.status.success(),
        "{target}: {}",
        String::from_utf8_lossy(&r.stderr)
    );
}

fn lines(o: std::process::Output, who: &str) -> Vec<String> {
    assert!(
        o.status.success(),
        "{who}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| l.trim_end_matches(".0").to_string())
        .collect()
}

fn rust_run(root: &Path, out: &Path, module: &str, driver_body: &str) -> Vec<String> {
    let lib = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(root)
        .arg(out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        lib.status.success(),
        "{}",
        String::from_utf8_lossy(&lib.stderr)
    );
    std::fs::write(
        root.join("driver.rs"),
        format!("use backend::{module}::*;\nfn main() {{\n{driver_body}}}\n"),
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
    lines(
        Command::new(root.join("driver_bin")).output().unwrap(),
        "rust",
    )
}

fn python_run(out: &Path, driver: &str) -> Vec<String> {
    std::fs::write(out.join("backend/driver.py"), driver).unwrap();
    lines(
        Command::new("python3")
            .arg("-B")
            .arg("driver.py")
            .current_dir(out.join("backend"))
            .output()
            .unwrap(),
        "python",
    )
}

fn go_run(root: &Path, out: &Path, driver_body: &str) -> Vec<String> {
    let dir = root.join("gopkg");
    std::fs::create_dir(&dir).unwrap();
    for entry in std::fs::read_dir(out.join("backend")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            dir.join(name),
            text.replace("package backend", "package main"),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("driver.go"),
        format!("package main\n\nimport \"fmt\"\n\nfunc main() {{\n{driver_body}}}\n"),
    )
    .unwrap();
    lines(
        Command::new("go")
            .args(["run", "."])
            .current_dir(&dir)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap(),
        "go",
    )
}

#[test]
fn typescript_array_length_matches_node_everywhere() {
    let root = tmp("len-ts");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.ts"),
        "export function count(xs: number[]): number {\n  return xs.length;\n}\nexport function lastIndex(xs: number[]): number {\n  return xs.length - 1;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.ts"),
        "import { count, lastIndex } from \"./src/m.ts\";\nconsole.log(count([4, 5, 6]));\nconsole.log(lastIndex([4, 5, 6]));\nconsole.log(count([]));\n",
    )
    .unwrap();
    let expected = lines(
        Command::new("node")
            .args(["--experimental-transform-types", "--no-warnings"])
            .current_dir(&root)
            .arg("oracle.ts")
            .output()
            .unwrap(),
        "node",
    );
    let py = root.join("py");
    convert(&src, "python", &py);
    assert_eq!(
        expected,
        python_run(&py, "from m import *\nprint(count([4.0, 5.0, 6.0]))\nprint(lastIndex([4.0, 5.0, 6.0]))\nprint(count([]))\n")
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(&root, &rs, "m", "println!(\"{}\", count(vec![4.0, 5.0, 6.0]));\nprintln!(\"{}\", lastIndex(vec![4.0, 5.0, 6.0]));\nprintln!(\"{}\", count(vec![]));\n")
    );
    if Command::new("go").arg("version").output().is_ok() {
        let go = root.join("go");
        convert(&src, "go", &go);
        assert_eq!(
            expected,
            go_run(&root, &go, "\tfmt.Println(count([]float64{4, 5, 6}))\n\tfmt.Println(lastIndex([]float64{4, 5, 6}))\n\tfmt.Println(count([]float64{}))\n")
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn python_len_matches_python_in_rust_and_go() {
    let root = tmp("len-py");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def count(xs: list[int]) -> int:\n    return len(xs)\n\ndef double_count(xs: list[int]) -> int:\n    return len(xs) * 2\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.py"),
        format!(
            "import sys\nsys.path.insert(0, {:?})\nfrom m import *\nprint(count([4, 5, 6]))\nprint(double_count([4, 5, 6]))\nprint(count([]))\n",
            src.display().to_string()
        ),
    )
    .unwrap();
    let expected = lines(
        Command::new("python3")
            .arg("-B")
            .arg(root.join("oracle.py"))
            .output()
            .unwrap(),
        "python oracle",
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(&root, &rs, "m", "println!(\"{}\", count(vec![4, 5, 6]));\nprintln!(\"{}\", double_count(vec![4, 5, 6]));\nprintln!(\"{}\", count(vec![]));\n")
    );
    if Command::new("go").arg("version").output().is_ok() {
        let go = root.join("go");
        convert(&src, "go", &go);
        assert_eq!(
            expected,
            go_run(&root, &go, "\tfmt.Println(count([]int64{4, 5, 6}))\n\tfmt.Println(double_count([]int64{4, 5, 6}))\n\tfmt.Println(count([]int64{}))\n")
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_len_matches_go_in_python_and_rust() {
    if Command::new("go").arg("version").output().is_err() {
        return;
    }
    let root = tmp("len-go");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    let original = "package calc\n\nfunc Count(xs []int64) int {\n\treturn len(xs)\n}\n\nfunc Twice(xs []int64) int {\n\treturn len(xs) * 2\n}\n";
    std::fs::write(src.join("m.go"), original).unwrap();
    let oracle = root.join("oracle");
    std::fs::create_dir(&oracle).unwrap();
    std::fs::write(
        oracle.join("m.go"),
        original.replace("package calc", "package main"),
    )
    .unwrap();
    std::fs::write(
        oracle.join("main.go"),
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(Count([]int64{4, 5, 6}))\n\tfmt.Println(Twice([]int64{4, 5, 6}))\n\tfmt.Println(Count([]int64{}))\n}\n",
    )
    .unwrap();
    std::fs::write(oracle.join("go.mod"), "module oracle\n\ngo 1.21\n").unwrap();
    let expected = lines(
        Command::new("go")
            .args(["run", "."])
            .current_dir(&oracle)
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap(),
        "go oracle",
    );
    let py = root.join("py");
    convert(&src, "python", &py);
    assert_eq!(
        expected,
        python_run(
            &py,
            "from m import *\nprint(Count([4, 5, 6]))\nprint(Twice([4, 5, 6]))\nprint(Count([]))\n"
        )
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(&root, &rs, "m", "println!(\"{}\", Count(vec![4, 5, 6]));\nprintln!(\"{}\", Twice(vec![4, 5, 6]));\nprintln!(\"{}\", Count(vec![]));\n")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn array_indexing_matches_python_in_rust_and_go() {
    let root = tmp("index-py");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def first(xs: list[int]) -> int:\n    return xs[0]\n\ndef pair(xs: list[int], i: int) -> int:\n    return xs[i] + xs[i + 1]\n\ndef total(xs: list[int]) -> int:\n    t: int = 0\n    i: int = 0\n    while i < len(xs):\n        t = t + xs[i]\n        i = i + 1\n    return t\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.py"),
        format!(
            "import sys\nsys.path.insert(0, {:?})\nfrom m import *\nprint(first([7, 8, 9]))\nprint(pair([7, 8, 9], 1))\nprint(total([7, 8, 9]))\nprint(total([]))\n",
            src.display().to_string()
        ),
    )
    .unwrap();
    let expected = lines(
        Command::new("python3")
            .arg("-B")
            .arg(root.join("oracle.py"))
            .output()
            .unwrap(),
        "python oracle",
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(&root, &rs, "m", "println!(\"{}\", first(vec![7, 8, 9]));\nprintln!(\"{}\", pair(vec![7, 8, 9], 1));\nprintln!(\"{}\", total(vec![7, 8, 9]));\nprintln!(\"{}\", total(vec![]));\n")
    );
    if Command::new("go").arg("version").output().is_ok() {
        let go = root.join("go");
        convert(&src, "go", &go);
        assert_eq!(
            expected,
            go_run(&root, &go, "\tfmt.Println(first([]int64{7, 8, 9}))\n\tfmt.Println(pair([]int64{7, 8, 9}, 1))\n\tfmt.Println(total([]int64{7, 8, 9}))\n\tfmt.Println(total([]int64{}))\n")
        );
    }
    // Out of range fails loudly in Rust (and Go), like Python's IndexError.
    std::fs::write(
        root.join("oob.rs"),
        "use backend::m::*;\nfn main() { println!(\"{}\", first(vec![])); }\n",
    )
    .unwrap();
    let c = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("oob_bin"))
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(root.join("oob.rs"))
        .output()
        .unwrap();
    assert!(c.status.success());
    assert!(!Command::new(root.join("oob_bin"))
        .output()
        .unwrap()
        .status
        .success());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn indexing_assignment_is_refused_in_rust() {
    let root = tmp("index-assign");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def put(xs: list[int], v: int) -> int:\n    xs[0] = v\n    return xs[0]\n",
    )
    .unwrap();
    let r = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(&src)
        .arg("--spec")
        .arg(spec("rust"))
        .arg("--output")
        .arg(root.join("rs"))
        .output()
        .unwrap();
    assert!(!r.status.success());
    assert!(!root.join("rs").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn go_index_assignment_aliases_the_callers_slice_like_python() {
    if Command::new("go").arg("version").output().is_err() {
        return;
    }
    let root = tmp("index-assign-go");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.py"),
        "def put(xs: list[int], v: int) -> int:\n    xs[0] = v\n    return xs[0]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.py"),
        format!(
            "import sys\nsys.path.insert(0, {:?})\nfrom m import *\nxs = [1, 2]\nprint(put(xs, 9))\nprint(xs[0])\nprint(xs[1])\n",
            src.display().to_string()
        ),
    )
    .unwrap();
    let expected = lines(
        Command::new("python3")
            .arg("-B")
            .arg(root.join("oracle.py"))
            .output()
            .unwrap(),
        "python oracle",
    );
    let go = root.join("go");
    convert(&src, "go", &go);
    assert_eq!(
        expected,
        go_run(&root, &go, "\txs := []int64{1, 2}\n\tfmt.Println(put(xs, 9))\n\tfmt.Println(xs[0])\n\tfmt.Println(xs[1])\n")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn typescript_for_loops_and_compound_assignment_match_node() {
    let root = tmp("for-ts");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("m.ts"),
        "export function loop(n: number): number {\n  let t: number = 0;\n  for (let i: number = 0; i < n; i++) {\n    t += i;\n  }\n  return t;\n}\nexport function down(n: number): number {\n  let t: number = 1;\n  for (let i: number = n; i > 0; i -= 2) {\n    t = t * 2;\n  }\n  return t;\n}\nexport function prod(n: number): number {\n  let t: number = 1;\n  let k: number = n;\n  while (k > 0) {\n    t *= k;\n    k--;\n  }\n  return t;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.ts"),
        "import { loop, down, prod } from \"./src/m.ts\";\nconsole.log(loop(10));\nconsole.log(loop(0));\nconsole.log(down(7));\nconsole.log(down(0));\nconsole.log(prod(5));\n",
    )
    .unwrap();
    let expected = lines(
        Command::new("node")
            .args(["--experimental-transform-types", "--no-warnings"])
            .current_dir(&root)
            .arg("oracle.ts")
            .output()
            .unwrap(),
        "node",
    );
    let py = root.join("py");
    convert(&src, "python", &py);
    assert_eq!(
        expected,
        python_run(&py, "from m import *\nprint(loop(10.0))\nprint(loop(0.0))\nprint(down(7.0))\nprint(down(0.0))\nprint(prod(5.0))\n")
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(&root, &rs, "m", "println!(\"{}\", r#loop(10.0));\nprintln!(\"{}\", r#loop(0.0));\nprintln!(\"{}\", down(7.0));\nprintln!(\"{}\", down(0.0));\nprintln!(\"{}\", prod(5.0));\n")
    );
    if Command::new("go").arg("version").output().is_ok() {
        let go = root.join("go");
        convert(&src, "go", &go);
        assert_eq!(
            expected,
            go_run(&root, &go, "\tfmt.Println(loop(10))\n\tfmt.Println(loop(0))\n\tfmt.Println(down(7))\n\tfmt.Println(down(0))\n\tfmt.Println(prod(5))\n")
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn identifiers_that_are_reserved_in_a_target_still_convert() {
    let root = tmp("keywords");
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    // Valid TypeScript names that are keywords in Python (`pass`, `lambda`) or Rust (`match`, `type`).
    std::fs::write(
        src.join("m.ts"),
        "export function pass(lambda: number): number {\n  let match: number = lambda + 1;\n  return match;\n}\nexport function type(fn: number): number {\n  return pass(fn) * 2;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("oracle.ts"),
        "import { pass, type } from \"./src/m.ts\";\nconsole.log(pass(4));\nconsole.log(type(4));\n",
    )
    .unwrap();
    let expected = lines(
        Command::new("node")
            .args(["--experimental-transform-types", "--no-warnings"])
            .current_dir(&root)
            .arg("oracle.ts")
            .output()
            .unwrap(),
        "node",
    );
    let py = root.join("py");
    convert(&src, "python", &py);
    assert_eq!(
        expected,
        python_run(&py, "import m\nprint(m.pass_(4.0))\nprint(m.type(4.0))\n")
    );
    let rs = root.join("rs");
    convert(&src, "rust", &rs);
    assert_eq!(
        expected,
        rust_run(
            &root,
            &rs,
            "m",
            "println!(\"{}\", pass(4.0));\nprintln!(\"{}\", r#type(4.0));\n"
        )
    );
    std::fs::remove_dir_all(root).unwrap();
}
