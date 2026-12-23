//! Async TypeScript: Node (oracle) vs the generated Python run under `asyncio`.
//! Rust has no runtime-free async mapping, so that target must refuse and publish nothing.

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
        ".universal-async-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&r).unwrap();
    r
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_async")
}

fn convert(target: &str, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(fixture().join("src"))
        .arg("--spec")
        .arg(fixture().join(format!("specs/{target}.toml")))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap()
}

#[test]
fn async_typescript_matches_python_asyncio() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node not installed; skipping");
        return;
    }
    let root = root();
    let calls = [
        ("double", 3),
        ("double", 0),
        ("chain", 5),
        ("label", 2),
        ("label", 9),
    ];

    let mut ts = std::fs::read_to_string(fixture().join("src/work.ts")).unwrap();
    ts.push_str("\n(async () => {\n");
    for (f, n) in calls {
        ts.push_str(&format!("  console.log(await {f}({n}));\n"));
    }
    ts.push_str("})();\n");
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

    let out = root.join("py");
    let result = convert("python", &out);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut py = String::from("import asyncio\nfrom work import *\n\nasync def main():\n");
    for (f, n) in calls {
        py.push_str(&format!("    print(await {f}({n}))\n"));
    }
    py.push_str("\nasyncio.run(main())\n");
    std::fs::write(out.join("backend/driver.py"), py).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg(out.join("backend/driver.py"))
        .env_remove("PYTHONPATH")
        .current_dir(out.join("backend"))
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "{}",
        String::from_utf8_lossy(&python.stderr)
    );

    let norm = |bytes: &[u8]| -> Vec<Line> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(Line::parse)
            .collect()
    };
    assert_eq!(norm(&node.stdout), norm(&python.stdout));
    std::fs::remove_dir_all(root).unwrap();
}

#[derive(PartialEq, Debug)]
#[allow(non_camel_case_types)]
enum Line {
    Number(f64),
    Text(String),
}

impl Line {
    fn parse(line: &str) -> Self {
        line.parse()
            .map_or_else(|_| Self::Text(line.to_string()), Self::Number)
    }
}

#[test]
fn async_typescript_is_refused_for_rust_without_publishing() {
    let root = root();
    let out = root.join("rs");
    let result = convert("rust", &out);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("async"));
    assert!(!out.exists());
    std::fs::remove_dir_all(root).unwrap();
}
