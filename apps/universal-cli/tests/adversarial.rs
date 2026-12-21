//! Adversarial filesystem tests: symlinks, existing outputs and traversal.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let r = std::env::temp_dir().join(format!(".universal-adv-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&r).unwrap();
    r
}

fn spec(root: &Path) -> PathBuf {
    let p = root.join("universal.toml");
    std::fs::write(
        &p,
        "schema_version = 1\n\n[project]\nname = \"adv\"\nmode = \"convert\"\n\n\
         [targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n\n\
         [output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    p
}

fn convert(source: &Path, spec: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(source)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(output)
        .arg("--json")
        .output()
        .unwrap()
}

const GOOD: &str = "def f(a: int) -> int:\n    return a + 1\n";

#[test]
fn existing_output_directory_is_never_overwritten() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let out = r.join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("keep.txt"), "precious").unwrap();
    let result = convert(&src, &spec(&r), &out);
    assert!(!result.status.success());
    assert_eq!(
        std::fs::read_to_string(out.join("keep.txt")).unwrap(),
        "precious"
    );
    assert!(!out.join("backend").exists());
    std::fs::remove_dir_all(r).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_source_outside_the_project_is_not_read_into_output() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let secret = r.join("secret.py");
    std::fs::write(
        &secret,
        "SECRET_MARKER = 'top-secret'\n\ndef leak() -> int:\n    return 1\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&secret, src.join("leak.py")).unwrap();
    let out = r.join("out");
    let result = convert(&src, &spec(&r), &out);
    // Either refusal or conversion without the linked file is acceptable;
    // the linked file's content must never reach the output.
    if out.exists() {
        for entry in walk(&out) {
            let text = std::fs::read_to_string(&entry).unwrap_or_default();
            assert!(!text.contains("SECRET_MARKER"), "leaked via {entry:?}");
            assert!(!text.contains("leak"), "linked module converted: {entry:?}");
        }
    } else {
        assert!(!result.status.success());
    }
    std::fs::remove_dir_all(r).unwrap();
}

#[cfg(unix)]
#[test]
fn output_destination_symlink_to_existing_directory_is_refused() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let target = r.join("victim");
    std::fs::create_dir(&target).unwrap();
    let link = r.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let result = convert(&src, &spec(&r), &link);
    assert!(!result.status.success());
    assert!(std::fs::read_dir(&target).unwrap().next().is_none());
    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn malformed_and_oversized_spec_is_rejected_without_output() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let bad = r.join("bad.toml");
    std::fs::write(&bad, "schema_version = 1\n[project\n").unwrap();
    let out = r.join("out");
    assert!(!convert(&src, &bad, &out).status.success());
    assert!(!out.exists());
    let huge = r.join("huge.toml");
    std::fs::write(&huge, "x = 1\n".repeat(5_000_000)).unwrap();
    assert!(!convert(&src, &huge, &out).status.success());
    assert!(!out.exists());
    std::fs::remove_dir_all(r).unwrap();
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}
