//! Three-way behavioral comparison for TypeScript conversions: the TypeScript
//! source (run by Node, type stripping only) against the generated Python (real
//! interpreter) and the generated Rust (compiled with `rustc`). Output lines are
//! compared numerically when both sides are numbers, textually otherwise.

#[path = "fixtures/behavior_harness/mod.rs"]
mod harness;

use std::path::{Path, PathBuf};
use std::process::Command;

enum Arg {
    Num(f64),
    Str(&'static str),
}

struct Case {
    function: &'static str,
    args: Vec<Arg>,
}

fn cases() -> Vec<Case> {
    use Arg::*;
    let c = |function, args| Case { function, args };
    vec![
        c("total", vec![Num(0.0)]),
        c("total", vec![Num(10.0)]),
        c("total", vec![Num(100.0)]),
        c("fib", vec![Num(0.0)]),
        c("fib", vec![Num(1.0)]),
        c("fib", vec![Num(15.0)]),
        c("scale", vec![Num(3.0), Num(2.0)]),
        c("scale", vec![Num(-1.5), Num(4.0)]),
        c("scale", vec![Num(0.0), Num(0.0)]),
        c("classify", vec![Num(5.0)]),
        c("classify", vec![Num(0.0)]),
        c("classify", vec![Num(-2.0)]),
        c("label", vec![Num(-3.0)]),
        c("label", vec![Num(0.0)]),
        c("label", vec![Num(7.0)]),
        c("identity", vec![Num(4.5)]),
        c("identity", vec![Str("z")]),
        c("greet", vec![Str("world")]),
        c("greet", vec![Str("")]),
        c("run", vec![Num(3.0)]),
        c("run", vec![Num(0.0)]),
        c("run", vec![Num(2.5)]),
        c("boxed_num", vec![Num(4.0)]),
        c("boxed_num", vec![Num(-1.5)]),
        c("boxed_str", vec![Str("hi")]),
        c("boxed_str", vec![Str("")]),
        c("bounded", vec![Num(2.0)]),
        c("bounded", vec![Num(-3.0)]),
        c("pair_total", vec![Num(3.0), Num(4.0)]),
        c("pair_total", vec![Num(-2.0), Num(0.5)]),
        c("holder_twice", vec![Num(2.5)]),
        c("holder_twice", vec![Num(-1.0)]),
        c("sw", vec![Num(1.0)]),
        c("sw", vec![Num(2.0)]),
        c("sw", vec![Num(7.0)]),
        c("fresh_area", vec![Num(1.5)]),
        c("fresh_area", vec![Num(-2.0)]),
        c("via_factory", vec![Num(2.0)]),
        c("via_factory", vec![Num(-0.5)]),
        c("join2", vec![Str("a"), Str("b")]),
        c("join2", vec![Str(""), Str("z")]),
        c("rem", vec![Num(7.0), Num(3.0)]),
        c("rem", vec![Num(-7.0), Num(3.0)]),
        c("rem", vec![Num(7.0), Num(-3.0)]),
        c("rem", vec![Num(-7.0), Num(-3.0)]),
        c("rem", vec![Num(-7.5), Num(2.0)]),
        c("rem_mixed", vec![Num(-7.5), Num(2.0)]),
        c("rem_mixed", vec![Num(9.0), Num(4.0)]),
    ]
}

fn render(case: &Case, string: impl Fn(&str) -> String, number: impl Fn(f64) -> String) -> String {
    let args = case
        .args
        .iter()
        .map(|a| match a {
            Arg::Num(n) => number(*n),
            Arg::Str(s) => string(s),
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{}({args})", case.function)
}

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-tsb-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(fixture: &Path, target: &str, out: &Path) {
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(fixture.join("src"))
        .arg("--spec")
        .arg(fixture.join(format!("specs/{target}.toml")))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn lines(output: &std::process::Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[test]
fn typescript_python_and_rust_agree_on_behavior() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_behavior");
    let root = root();
    let cases = cases();

    // Oracle: TypeScript source executed by Node with type stripping.
    let mut ts = std::fs::read_to_string(fixture.join("src/calc.ts")).unwrap();
    for case in &cases {
        let call = render(case, |s| format!("{s:?}"), |n| format!("{n}"));
        ts.push_str(&format!("\nconsole.log({call});"));
    }
    std::fs::write(root.join("oracle.ts"), ts).unwrap();
    let node = Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .current_dir(&root)
        .arg("oracle.ts")
        .output()
        .unwrap();
    let expected = lines(&node, "node");
    assert_eq!(expected.len(), cases.len());

    // Generated Python.
    convert(&fixture, "python", &root.join("py"));
    let mut py = String::from("from calc import *\n");
    for case in &cases {
        py.push_str(&format!(
            "print({})\n",
            render(case, |s| format!("{s:?}"), |n| format!("{n}"))
        ));
    }
    std::fs::write(root.join("py/backend/driver.py"), py).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg(root.join("py/backend/driver.py"))
        .env_remove("PYTHONPATH")
        .current_dir(root.join("py/backend"))
        .output()
        .unwrap();
    let got_py = lines(&python, "python");

    // Generated Rust.
    convert(&fixture, "rust", &root.join("rs"));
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
        .arg(root.join("rs/backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    let mut rs = String::from("use backend::calc::*;\nfn main() {\n");
    for case in &cases {
        let call = render(
            case,
            |s| format!("String::from({s:?})"),
            |n| format!("{n:?}"),
        );
        rs.push_str(&format!("    println!(\"{{}}\", {call});\n"));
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
    let got_rs = lines(&rust, "rust");

    // Generated Go: the generated files become `package main` next to a driver.
    let got_go = if Command::new("go").arg("version").output().is_ok() {
        convert(&fixture, "go", &root.join("go"));
        let gopath = root.join("gopkg");
        std::fs::create_dir(&gopath).unwrap();
        for entry in std::fs::read_dir(root.join("go/backend")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let contents = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                gopath.join(&name),
                contents.replace("package backend", "package main"),
            )
            .unwrap();
        }
        let mut driver = String::from("package main\n\nimport \"fmt\"\n\nfunc main() {\n");
        for case in &cases {
            let call = render(case, |s| format!("{s:?}"), |n| format!("float64({n:?})"));
            driver.push_str(&format!("\tfmt.Println({call})\n"));
        }
        driver.push_str("}\n");
        std::fs::write(gopath.join("driver.go"), driver).unwrap();
        let build = Command::new("go")
            .args(["build", "-o", "driver_bin", "."])
            .current_dir(&gopath)
            .env("GOFLAGS", "-mod=mod")
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let go = Command::new(gopath.join("driver_bin")).output().unwrap();
        Some(lines(&go, "go"))
    } else {
        eprintln!("go not installed; skipping Go leg");
        None
    };

    for (index, case) in cases.iter().enumerate() {
        if let Some(got_go) = &got_go {
            assert!(
                same(&expected[index], &got_go[index]),
                "go differs for case {index} ({}): ts={} go={}",
                case.function,
                expected[index],
                got_go[index]
            );
        }
        assert!(
            same(&expected[index], &got_py[index]),
            "python differs for case {index} ({}): ts={} py={}",
            case.function,
            expected[index],
            got_py[index]
        );
        assert!(
            same(&expected[index], &got_rs[index]),
            "rust differs for case {index} ({}): ts={} rs={}",
            case.function,
            expected[index],
            got_rs[index]
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn inline_spec(target: &str) -> PathBuf {
    harness::fixture(&format!("ts_behavior/specs/{target}.toml"))
}

fn convert_inline(scratch: &harness::Scratch, source: &str, target: &str) -> PathBuf {
    let source_dir = scratch.path(&format!("{target}-src"));
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("m.ts"), source).unwrap();
    let output = scratch.path(&format!("{target}-out"));
    harness::convert_ok(&source_dir, &inline_spec(target), &output);
    output
}

fn refuse_inline(scratch: &harness::Scratch, source: &str, target: &str, expected: &str) {
    let source_dir = scratch.path(&format!("{target}-refused-src"));
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("m.ts"), source).unwrap();
    let output = scratch.path(&format!("{target}-refused-out"));
    harness::convert_refused(&source_dir, &inline_spec(target), &output, expected);
}

/// Every file below `root` as `(relative path, bytes)`, sorted.
fn read_tree(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &std::path::Path, current: &std::path::Path, files: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((relative, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    files
}

/// The persistent module-output cache must serve a second process and the
/// reused output must be byte-identical to the clean build.
#[test]
fn module_output_cache_is_reused_across_processes_byte_identically() {
    let scratch = harness::Scratch::new("ts-cross-process-cache");
    // A unique source keeps this run's cache key distinct from earlier runs, so
    // the first process is a real miss and the second a real hit.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let source =
        format!("export function cached_{nonce}(n: number): number {{\n  return n + 1;\n}}\n");
    let source_dir = scratch.path("cache-src");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("m.ts"), &source).unwrap();
    let spec = inline_spec("python");

    let first_output = scratch.path("cache-out-first");
    let first = harness::convert_ok(&source_dir, &spec, &first_output);
    let first: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let first_status = first["data"]["output_cache_status"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        first_status.contains("miss"),
        "the first process must populate the cache: {first_status}"
    );

    let second_output = scratch.path("cache-out-second");
    let second = harness::convert_ok(&source_dir, &spec, &second_output);
    let second: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    let second_status = second["data"]["output_cache_status"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        second_status.contains("hit"),
        "a second process must reuse the on-disk output: {second_status}"
    );
    assert_eq!(
        read_tree(&first_output),
        read_tree(&second_output),
        "a cross-process cache hit must publish the clean-build bytes"
    );
}

#[test]
fn typescript_loose_equality_keeps_same_primitive_types_and_refuses_mixed() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-loose-eq");
    let source = "export function same(a: number, b: number): boolean { return a == b; }\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(Number(same(1, 1)));\nconsole.log(Number(same(1, 2)));\n"),
    );
    let expected = harness::lines(&node, "node");

    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(int(same(1, 1)))\nprint(int(same(1, 2)))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);

    let rust_out = convert_inline(&scratch, source, "rust");
    harness::compile_rust_library(scratch.root(), &rust_out.join("backend/lib.rs"));
    let rust = harness::run_rust_driver(
        scratch.root(),
        "use backend::m::same;\nfn main() {\n    println!(\"{}\", same(1.0, 1.0) as i64);\n    println!(\"{}\", same(1.0, 2.0) as i64);\n}\n",
    );
    assert_eq!(harness::lines(&rust, "rust"), expected);

    // `1 == "1"` is true in JavaScript but false in Python and does not compile
    // in Rust: the coercion must not be silently dropped.
    refuse_inline(
        &scratch,
        "export function mixed(a: number): boolean { return a == \"1\"; }\n",
        "python",
        "loose equality",
    );
    refuse_inline(
        &scratch,
        "export function mixed(a: number): boolean { return a == \"1\"; }\n",
        "rust",
        "loose equality",
    );
}

#[test]
fn typescript_object_identity_equality_is_refused() {
    let scratch = harness::Scratch::new("ts-identity");
    let source = "export class C { constructor(public x: number) {} }\nexport function same(a: C, b: C): boolean { return a === b; }\n";
    refuse_inline(&scratch, source, "python", "identity equality");
    refuse_inline(&scratch, source, "rust", "identity equality");
}

#[test]
fn typescript_sparse_arrays_are_refused() {
    let scratch = harness::Scratch::new("ts-sparse");
    let source = "export function f(): number[] { return [1, , 3]; }\n";
    refuse_inline(&scratch, source, "python", "sparse arrays");
    refuse_inline(&scratch, source, "rust", "sparse arrays");
}

#[test]
fn typescript_default_parameters_are_refused() {
    let scratch = harness::Scratch::new("ts-default");
    let source = "export function f(n: number = 3): number { return n; }\n";
    refuse_inline(&scratch, source, "python", "default parameter");
    refuse_inline(&scratch, source, "rust", "default parameter");
}

#[test]
fn typescript_logical_not_is_preserved_only_where_truthiness_agrees() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-not");
    let source = "export function flip(n: number): boolean { return !n; }\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(Number(flip(0)));\nconsole.log(Number(flip(2)));\nconsole.log(Number(flip(-1)));\n"),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(int(flip(0)))\nprint(int(flip(2)))\nprint(int(flip(-1)))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);
    // Rust negates the numeric truthiness exactly (`!(n != 0.0)`).
    let rust_out = convert_inline(&scratch, source, "rust");
    std::fs::write(
        scratch.path("not_check.rs"),
        format!(
            "#[path = {:?}]\nmod m;\nfn main() {{\n    println!(\"{{}}\", m::flip(0.0) as i64);\n    println!(\"{{}}\", m::flip(2.0) as i64);\n    println!(\"{{}}\", m::flip(-1.0) as i64);\n}}\n",
            rust_out.join("backend/m.rs").to_string_lossy()
        ),
    )
    .unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(scratch.path("not_check.exe"))
        .arg(scratch.path("not_check.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(scratch.path("not_check.exe"))
        .output()
        .unwrap();
    assert_eq!(harness::lines(&rust, "rust"), expected);
}

#[test]
fn typescript_array_aliasing_and_mutation_match_node_in_python_and_are_refused_in_rust() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-alias");
    let source = "export function mutate(xs: number[]): number {\n  const ys: number[] = xs;\n  ys[0] = 42;\n  return xs[0];\n}\n\nexport function first(xs: number[]): number {\n  return xs[0];\n}\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(mutate([1, 2]));\nconsole.log(first([5, 6]));\n"),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(mutate([1, 2]))\nprint(first([5, 6]))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);
    // Rust moves arrays and refuses index assignment: no faithful mapping.
    refuse_inline(&scratch, source, "rust", "no Rust statement mapping");
}

#[test]
fn typescript_class_inheritance_matches_node_in_python_and_is_refused_in_rust() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-inherit");
    let source = "export class Animal {\n  constructor(public legs: number) {}\n  describe(): string {\n    return \"legs\";\n  }\n}\nexport class Dog extends Animal {\n  bark(): string {\n    return \"woof\";\n  }\n}\nexport function run(n: number): string {\n  const d: Dog = new Dog(n);\n  return d.describe() + d.bark();\n}\n";
    let node = harness::run_node(scratch.root(), &format!("{source}\nconsole.log(run(4));\n"));
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(run(4.0))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);
    refuse_inline(
        &scratch,
        source,
        "rust",
        "cannot preserve class inheritance",
    );
}

#[test]
fn typescript_undefined_nan_infinity_and_collections_are_refused() {
    let scratch = harness::Scratch::new("ts-refusals");
    for (source, target, expected) in [
        ("export function f(): number | undefined { return undefined; }\n", "python", "undefined"),
        ("export function f(): number { return NaN; }\n", "python", "NaN"),
        ("export function f(): number { return Infinity; }\n", "rust", "Infinity"),
        ("export function f(s: Set<number>, k: number): number { return s.get(k); }\n", "python", "get"),
        ("export function f(m: Map<string, number>): number { m.set(\"a\", 1); return m.size; }\n", "rust", "statement mapping"),
        ("export function f(s: Set<string>): number { s.add(\"x\"); return s.size; }\n", "rust", "statement mapping"),
        ("export function f(m: Map<string, number>): number { m.clear(); return m.size; }\n", "rust", "statement mapping"),
        ("export function f(): Set<number> { return new Set<number>(); }\n", "rust", "no Rust return type mapping"),
        ("export function f(s: string): number { return Number(s); }\n", "python", "Number"),
        ("export function f(n: number): string { return \"v\" + n; }\n", "python", "string concatenation"),
        ("export function f(s: string): number { return s % 2; }\n", "python", "`%` on strings"),
        ("export function f(b: boolean): string { return \"v\" + b; }\n", "rust", "string concatenation"),
        ("export class C { x: number = 0; }\nexport function f(): number { const c: C = new C(); return c.x; }\n", "python", "initializer"),
        ("export class Point { constructor(public x: number, public y: number) {} }\nexport function f(): number { const o: Point = { x: 1, y: 2 }; return o.x; }\n", "python", "object literals"),
        ("export async function f(): Promise<number> { const [a, b] = await Promise.all([Promise.resolve(1), Promise.resolve(2)]); return a + b; }\n", "python", "only simple identifier bindings"),
        ("export function f(n: number): number { let r: number = 0; switch (n) { case 1: r = 1; case 2: r = r + 2; break; default: r = 9; } return r; }\n", "python", "no Python statement mapping"),
    ] {
        refuse_inline(&scratch, source, target, expected);
    }
}

#[test]
fn typescript_number_truthiness_and_division_agree_where_documented() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-truthy");
    let source = "export function nonzero(n: number): number {\n  if (n) {\n    return 1;\n  }\n  return 0;\n}\n\nexport function ratio(a: number, b: number): number {\n  return a / b;\n}\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(nonzero(0));\nconsole.log(nonzero(2));\nconsole.log(nonzero(-1));\nconsole.log(ratio(7, 2));\nconsole.log(ratio(-1, 4));\n"),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(nonzero(0))\nprint(nonzero(2))\nprint(nonzero(-1))\nprint(ratio(7, 2))\nprint(ratio(-1, 4))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);

    // JavaScript division by zero yields Infinity/-Infinity/NaN. The Python
    // target now reproduces that with a generated IEEE helper for TypeScript
    // sources, while Python sources keep native ZeroDivisionError behavior.
    let node_zero = harness::run_node(
        scratch.root(),
        &format!(
            "{source}\nconsole.log(ratio(1, 0));\nconsole.log(ratio(-1, 0));\nconsole.log(ratio(0, 0));\n"
        ),
    );
    assert_eq!(
        harness::lines(&node_zero, "node"),
        ["Infinity", "-Infinity", "NaN"]
    );
    let python_zero = harness::run_python(
        &python_out.join("backend"),
        "import math\nfrom m import *\n\ndef show(v):\n    if v != v:\n        return \"NaN\"\n    if v == float(\"inf\"):\n        return \"Infinity\"\n    if v == float(\"-inf\"):\n        return \"-Infinity\"\n    return v\n\nprint(show(ratio(1, 0)))\nprint(show(ratio(-1, 0)))\nprint(show(ratio(0, 0)))\n",
    );
    assert_eq!(
        harness::lines(&python_zero, "python"),
        ["Infinity", "-Infinity", "NaN"]
    );

    // Rust reproduces number truthiness (`!= 0`) exactly, for the same calls.
    let rust_out = convert_inline(&scratch, source, "rust");
    std::fs::write(
        scratch.path("truthy_check.rs"),
        format!(
            "#[path = {:?}]\nmod m;\nfn main() {{\n    println!(\"{{}}\", m::nonzero(0.0));\n    println!(\"{{}}\", m::nonzero(2.0));\n    println!(\"{{}}\", m::nonzero(-1.0));\n    println!(\"{{}}\", m::ratio(7.0, 2.0));\n    println!(\"{{}}\", m::ratio(-1.0, 4.0));\n}}\n",
            rust_out.join("backend/m.rs").to_string_lossy()
        ),
    )
    .unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(scratch.path("truthy_check.exe"))
        .arg(scratch.path("truthy_check.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(scratch.path("truthy_check.exe"))
        .output()
        .unwrap();
    assert_eq!(harness::lines(&rust, "rust"), expected);
}

#[test]
fn typescript_generic_interface_converts_to_a_generic_python_protocol_and_rust_trait() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-generic-interface");
    let source = "export interface Sized<T> {\n  identity(value: T): T;\n}\n\nexport class SizedText implements Sized {\n  identity(value: string): string {\n    return value;\n  }\n}\n\nexport function sized_text(s: string): string {\n  const sized: SizedText = new SizedText();\n  return sized.identity(s);\n}\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(sized_text(\"hello\"));\nconsole.log(sized_text(\"\"));\n"),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(sized_text(\"hello\"))\nprint(sized_text(\"\"))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);
    // Rust renders a generic trait and solves the implemented instantiation
    // from the implementing methods; the generated module must compile.
    let rust_out = convert_inline(&scratch, source, "rust");
    let compile = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--emit=metadata",
            "--crate-name=generic_interface_check",
            "--out-dir",
        ])
        .arg(scratch.root())
        .arg(rust_out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    // Go forbids type parameters on interfaces: refusal instead of bad code.
    refuse_inline(&scratch, source, "go", "generic interface");
}

#[test]
fn typescript_map_and_set_size_and_has_match_node_in_python_and_compile_in_rust() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-map-set");
    let source = "export function map_size(m: Map<string, number>): number {\n  return m.size;\n}\n\nexport function map_has(m: Map<string, number>, k: string): boolean {\n  return m.has(k);\n}\n\nexport function set_size(s: Set<string>): number {\n  return s.size;\n}\n\nexport function set_has(s: Set<string>, v: string): boolean {\n  return s.has(v);\n}\n\nexport function empty_map_size(): number {\n  const m: Map<string, number> = new Map();\n  return m.size;\n}\n\nexport function map_get(m: Map<string, number>, k: string): number | undefined {\n  return m.get(k);\n}\n\nexport function map_local_set_get(): number | undefined {\n  const m: Map<string, number> = new Map();\n  m.set(\"a\", 1);\n  m.set(\"b\", 2);\n  m.set(\"a\", 5);\n  return m.get(\"a\");\n}\n\nexport function map_local_set_size(): number {\n  const m: Map<string, number> = new Map();\n  m.set(\"a\", 1);\n  m.set(\"b\", 2);\n  m.set(\"a\", 5);\n  return m.size;\n}\n\nexport function set_local_add_size(): number {\n  const s: Set<string> = new Set();\n  s.add(\"x\");\n  s.add(\"y\");\n  s.add(\"x\");\n  return s.size;\n}\n\nexport function set_local_delete(): number {\n  const s: Set<string> = new Set();\n  s.add(\"x\");\n  const had: boolean = s.delete(\"x\");\n  const again: boolean = s.delete(\"x\");\n  if (had && !again) {\n    return s.size;\n  }\n  return -1;\n}\n\nexport function map_local_delete(): number {\n  const m: Map<string, number> = new Map();\n  m.set(\"a\", 1);\n  const had: boolean = m.delete(\"a\");\n  if (had) {\n    return m.size;\n  }\n  return -1;\n}\n\nexport function map_local_clear(): number {\n  const m: Map<string, number> = new Map();\n  m.set(\"a\", 1);\n  m.clear();\n  return m.size;\n}\n\nexport function set_local_clear(): number {\n  const s: Set<string> = new Set();\n  s.add(\"x\");\n  s.clear();\n  return s.size;\n}\n";
    let node = harness::run_node(
        scratch.root(),
        &format!(
            "{source}\nconst m = new Map();\nm.set(\"a\", 1);\nm.set(\"b\", 2);\nconsole.log(map_size(m));\nconsole.log(Number(map_has(m, \"a\")));\nconsole.log(Number(map_has(m, \"z\")));\nconst s = new Set();\ns.add(\"x\");\ns.add(\"y\");\nconsole.log(set_size(s));\nconsole.log(Number(set_has(s, \"x\")));\nconsole.log(Number(set_has(s, \"q\")));\nconsole.log(empty_map_size());\nconsole.log(map_get(m, \"a\"));\nconsole.log(map_get(m, \"z\"));\nconsole.log(map_local_set_get());\nconsole.log(map_local_set_size());\nconsole.log(set_local_add_size());\nconsole.log(set_local_delete());\nconsole.log(map_local_delete());\nconsole.log(map_local_clear());\nconsole.log(set_local_clear());\n"
        ),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nm = {\"a\": 1.0, \"b\": 2.0}\nprint(int(map_size(m)))\nprint(int(map_has(m, \"a\")))\nprint(int(map_has(m, \"z\")))\ns = {\"x\", \"y\"}\nprint(int(set_size(s)))\nprint(int(set_has(s, \"x\")))\nprint(int(set_has(s, \"q\")))\nprint(int(empty_map_size()))\nprint(int(map_get(m, \"a\")) if map_get(m, \"a\") is not None else \"undefined\")\nprint(map_get(m, \"z\") if map_get(m, \"z\") is not None else \"undefined\")\nprint(int(map_local_set_get()) if map_local_set_get() is not None else \"undefined\")\nprint(int(map_local_set_size()))\nprint(int(set_local_add_size()))\nprint(int(set_local_delete()))\nprint(int(map_local_delete()))\nprint(int(map_local_clear()))\nprint(int(set_local_clear()))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);

    // Rust: the same operations compile and run over HashMap/HashSet.
    let rust_out = convert_inline(&scratch, source, "rust");
    std::fs::write(
        scratch.path("map_check.rs"),
        format!(
            "#[path = {:?}]\nmod m;\nuse std::collections::{{HashMap, HashSet}};\nfn main() {{\n    let mut map: HashMap<String, f64> = HashMap::new();\n    map.insert(\"a\".to_string(), 1.0);\n    map.insert(\"b\".to_string(), 2.0);\n    assert_eq!(m::map_size(map.clone()), 2.0);\n    assert!(m::map_has(map.clone(), \"a\".to_string()));\n    assert!(!m::map_has(map.clone(), \"z\".to_string()));\n    let mut set: HashSet<String> = HashSet::new();\n    set.insert(\"x\".to_string());\n    set.insert(\"y\".to_string());\n    assert_eq!(m::set_size(set.clone()), 2.0);\n    assert!(m::set_has(set.clone(), \"x\".to_string()));\n    assert!(!m::set_has(set, \"q\".to_string()));\n    assert_eq!(m::empty_map_size(), 0.0);\n    assert_eq!(m::map_get(map.clone(), \"a\".to_string()), Some(1.0));\n    assert_eq!(m::map_get(map, \"z\".to_string()), None);\n    assert_eq!(m::map_local_set_get(), Some(5.0));\n    assert_eq!(m::map_local_set_size(), 2.0);\n    assert_eq!(m::set_local_add_size(), 2.0);\n    assert_eq!(m::set_local_delete(), 0.0);\n    assert_eq!(m::map_local_delete(), 0.0);\n    assert_eq!(m::map_local_clear(), 0.0);\n    assert_eq!(m::set_local_clear(), 0.0);\n}}\n",
            rust_out.join("backend/m.rs").to_string_lossy()
        ),
    )
    .unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(scratch.path("map_check.exe"))
        .arg(scratch.path("map_check.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(scratch.path("map_check.exe"))
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "generated Rust failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    // Go represents neither map nor set types: explicit refusal.
    refuse_inline(&scratch, source, "go", "Go type mapping");
}

#[test]
fn typescript_string_indexing_matches_node_for_bmp_in_python_and_rust_and_is_refused_in_go() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-string-index");
    let source = "export function first(s: string): string {\n  return s[0];\n}\n";
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(first(\"abc\").charCodeAt(0));\nconsole.log(first(\"\\u00e9\").charCodeAt(0));\n"),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(ord(first(\"abc\")))\nprint(ord(first(\"\\u00e9\")))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);
    // Restriction: Python indexes code points, JavaScript indexes UTF-16 code
    // units. For non-BMP text (an emoji) the results differ; the matrix records
    // this rather than claiming full preservation. Rust `chars().nth` indexes
    // code points like Python, so the BMP cases agree.
    let rust_out = convert_inline(&scratch, source, "rust");
    std::fs::write(
        scratch.path("index_check.rs"),
        format!(
            "#[path = {:?}]\nmod m;\nfn main() {{\n    println!(\"{{}}\", m::first(\"abc\".to_string()).chars().next().unwrap() as u32);\n    println!(\"{{}}\", m::first(\"\\u{{00e9}}\".to_string()).chars().next().unwrap() as u32);\n}}\n",
            rust_out.join("backend/m.rs").to_string_lossy()
        ),
    )
    .unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(scratch.path("index_check.exe"))
        .arg(scratch.path("index_check.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(scratch.path("index_check.exe"))
        .output()
        .unwrap();
    assert_eq!(harness::lines(&rust, "rust"), expected);
    // Go indexes strings by byte, which is not the source's character index.
    refuse_inline(&scratch, source, "go", "string indexing");
}

#[test]
fn typescript_operand_returning_logical_expressions_match_node_in_python() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-logical");
    let source = "export function pickText(a: string, b: string): string { return a || b; }\nexport function bothText(a: string, b: string): string { return a && b; }\nexport function pickNum(a: number, b: number): number { return a || b; }\nexport function bothNum(a: number, b: number): number { return a && b; }\n";
    let node = harness::run_node(
        scratch.root(),
        &format!(
            "{source}\nconsole.log(pickText(\"\", \"x\"));\nconsole.log(pickText(\"a\", \"x\"));\nconsole.log(bothText(\"\", \"x\"));\nconsole.log(bothText(\"a\", \"x\"));\nconsole.log(Number(pickNum(0, 5)));\nconsole.log(Number(pickNum(2, 5)));\nconsole.log(Number(bothNum(0, 5)));\nconsole.log(Number(bothNum(2, 5)));\n"
        ),
    );
    let expected = harness::lines(&node, "node");
    let python_out = convert_inline(&scratch, source, "python");
    let python = harness::run_python(
        &python_out.join("backend"),
        "from m import *\nprint(pickText(\"\", \"x\"))\nprint(pickText(\"a\", \"x\"))\nprint(bothText(\"\", \"x\"))\nprint(bothText(\"a\", \"x\"))\nprint(int(pickNum(0.0, 5.0)))\nprint(int(pickNum(2.0, 5.0)))\nprint(int(bothNum(0.0, 5.0)))\nprint(int(bothNum(2.0, 5.0)))\n",
    );
    assert_eq!(harness::lines(&python, "python"), expected);

    // Empty arrays are truthy in JavaScript but falsy in Python, which changes
    // which operand `||` returns: refused instead.
    refuse_inline(
        &scratch,
        "export function pick(xs: number[], ys: number[]): number[] { return xs || ys; }\n",
        "python",
        "truthiness",
    );
}

#[test]
fn typescript_for_of_leaves_the_array_usable_in_python_and_rust() {
    if !harness::command_available("node") {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let scratch = harness::Scratch::new("ts-for-of-reuse");
    let source = "export function sum_then_length(xs: number[]): number {\n  let t: number = 0;\n  for (const x of xs) {\n    t = t + x;\n  }\n  return t + xs.length;\n}\n";
    scratch.write("src/m.ts", source);
    let node = harness::run_node(
        scratch.root(),
        &format!("{source}\nconsole.log(Number(sum_then_length([1, 2, 3])));\nconsole.log(Number(sum_then_length([])));\n"),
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
        "from m import *\nprint(int(sum_then_length([1, 2, 3])))\nprint(int(sum_then_length([])))\n",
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
        "use backend::m::sum_then_length;\nfn main() {\n    println!(\"{}\", sum_then_length(vec![1.0, 2.0, 3.0]));\n    println!(\"{}\", sum_then_length(vec![]));\n}\n",
    );
    assert_eq!(harness::lines(&rust, "rust"), expected);
}
