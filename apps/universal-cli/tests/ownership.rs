//! The Rust backend must refuse a non-`Copy` value that is passed by value and then
//! reused (it would not compile), and must accept the legal shapes next to it, which
//! are compiled with `rustc` here.

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-own-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(root: &Path, source: &str) -> (std::process::Output, PathBuf) {
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("m.ts"), source).unwrap();
    let out = root.join("out");
    let spec =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_behavior/specs/rust.toml");
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(&src)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(&out)
        .output()
        .unwrap();
    (result, out)
}

const PRELUDE: &str = "export class C { constructor(public n: number) {} }\n\
export function take(c: C): number { return c.n; }\n";

#[test]
fn reuse_after_move_is_refused_without_publishing() {
    let root = root();
    let source = format!(
        "{PRELUDE}export function bad(c: C): number {{\n  const a: number = take(c);\n  return a + take(c);\n}}\n"
    );
    let (result, out) = convert(&root, &source);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("moved"));
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reuse_inside_a_loop_is_refused() {
    let root = root();
    let source = format!(
        "{PRELUDE}export function bad(n: number): number {{\n  const c: C = new C(n);\n  let i: number = 0;\n  while (i < n) {{\n    i = i + take(c);\n  }}\n  return i;\n}}\n"
    );
    let (result, out) = convert(&root, &source);
    assert!(!result.status.success());
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reassigning_a_const_binding_is_refused_but_let_stays_mutable() {
    let const_root = root();
    let source = "export function bad(n: number): number {\n  const x: number = n;\n  x = n + 1;\n  return x;\n}\n";
    let (result, out) = convert(&const_root, source);
    assert!(
        !result.status.success(),
        "reassigning a const must be refused, not compiled"
    );
    assert!(!out.exists());
    std::fs::remove_dir_all(&const_root).unwrap();

    let mutable_root = root();
    let source = "export function good(n: number): number {\n  let x: number = n;\n  x = n + 1;\n  return x;\n}\n";
    let (result, out) = convert(&mutable_root, source);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let compile = Command::new("rustc")
        .args(["--edition=2021", "--crate-type=lib", "-A", "warnings", "-o"])
        .arg(mutable_root.join("lib.rlib"))
        .arg(out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    std::fs::remove_dir_all(mutable_root).unwrap();
}

#[test]
fn reusing_an_iterated_non_copy_vec_is_refused() {
    let root = root();
    let source = format!(
        "{PRELUDE}export function bad(cs: C[]): number {{\n  let t: number = 0;\n  for (const c of cs) {{\n    t = t + take(c);\n  }}\n  return t + cs.length;\n}}\n"
    );
    let (result, out) = convert(&root, &source);
    assert!(
        !result.status.success(),
        "iterating a Vec by value and reusing it must be refused"
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("moved"));
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn iterating_without_reuse_converts_and_compiles() {
    let root = root();
    let source = format!(
        "{PRELUDE}export function sum_all(cs: C[]): number {{\n  let t: number = 0;\n  for (const c of cs) {{\n    t = t + take(c);\n  }}\n  return t;\n}}\n"
    );
    let (result, out) = convert(&root, &source);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let compile = Command::new("rustc")
        .args(["--edition=2021", "--crate-type=lib", "-A", "warnings", "-o"])
        .arg(root.join("lib.rlib"))
        .arg(out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn legal_move_shapes_convert_and_compile() {
    let root = root();
    let source = format!(
        "{PRELUDE}export function early(n: number): number {{\n  const c: C = new C(n);\n  if (n > 5) {{\n    return take(c);\n  }}\n  return take(c) + 1;\n}}\n\
export function fresh_each_iteration(n: number): number {{\n  let t: number = 0;\n  let i: number = 0;\n  while (i < n) {{\n    const c: C = new C(i);\n    t = t + take(c);\n    i = i + 1;\n  }}\n  return t;\n}}\n\
export function reassigned(n: number): number {{\n  let c: C = new C(n);\n  let t: number = take(c);\n  c = new C(t);\n  return t + take(c);\n}}\n"
    );
    let (result, out) = convert(&root, &source);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let compile = Command::new("rustc")
        .args(["--edition=2021", "--crate-type=lib", "-A", "warnings", "-o"])
        .arg(root.join("lib.rlib"))
        .arg(out.join("backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    std::fs::remove_dir_all(root).unwrap();
}
