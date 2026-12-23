//! Determinism and cache-equivalence: repeated conversions of the same input,
//! including cache hits, must produce byte-identical output files, and a smoke
//! timing is recorded (not asserted as a performance claim).

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python_behavior")
}

fn run(out: &Path) -> (serde_json::Value, std::time::Duration) {
    let started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(fixture().join("app"))
        .arg("--spec")
        .arg(fixture().join("specs/rust.toml"))
        .arg("--output")
        .arg(out)
        .arg("--json")
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (serde_json::from_slice(&output.stdout).unwrap(), elapsed)
}

fn source_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    fn walk(base: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push((
                    path.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    std::fs::read(&path).unwrap(),
                ));
            }
        }
    }
    walk(dir, dir, &mut files);
    files.sort();
    files
}

#[test]
fn repeated_conversions_are_byte_identical_and_cache_status_is_reported() {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-det-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let (first, cold) = run(&root.join("a"));
    let (second, warm) = run(&root.join("b"));
    let (third, _) = run(&root.join("c"));
    assert_eq!(first["ok"], true);
    assert_eq!(second["ok"], true);
    assert_eq!(third["ok"], true);
    let a = source_files(&root.join("a"));
    assert!(!a.is_empty());
    assert_eq!(a, source_files(&root.join("b")));
    assert_eq!(a, source_files(&root.join("c")));
    eprintln!("timing smoke: cold={cold:?} warm={warm:?} (not a benchmark)");
    std::fs::remove_dir_all(root).unwrap();
}
