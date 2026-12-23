//! Adversarial filesystem tests: symlinks, existing outputs and traversal.
//!
//! The second half of the file adds adversarial tests for the newest attack
//! surfaces reviewed in `docs/SECURITY-REVIEW-2026-12-23.md`: plugin signature
//! verification and trust-policy parsing, persistent output-cache entries, MCP
//! plugin dispatch, Java frontend bounds and SBOM determinism.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Output, Stdio};

fn root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let r = std::env::temp_dir().join(format!(
        ".universal-adv-{}-{nonce}-{unique}",
        std::process::id()
    ));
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

fn state_environment(root: &Path) -> (&'static str, PathBuf) {
    if cfg!(windows) {
        ("LOCALAPPDATA", root.join("state"))
    } else if cfg!(target_os = "macos") {
        // macOS does not consult XDG_STATE_HOME: the product uses
        // HOME/Library/Application Support.
        ("HOME", root.join("home"))
    } else {
        ("XDG_STATE_HOME", root.join("state"))
    }
}

fn plan(source: &Path, spec: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("plan")
        .arg(source)
        .arg("--spec")
        .arg(spec)
        .arg("--output")
        .arg(output)
        .arg("--json")
        .output()
        .unwrap()
}

#[test]
fn concurrent_conversions_to_the_same_output_never_publish_partial_results() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let spec = spec(&r);
    let out = r.join("out");
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_universal"))
            .arg("convert")
            .arg(&src)
            .arg("--spec")
            .arg(&spec)
            .arg("--output")
            .arg(&out)
            .arg("--json")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn();
    let second = spawn();
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    let successes = [&first, &second]
        .iter()
        .filter(|output| output.status.success())
        .count();
    assert_eq!(
        successes,
        1,
        "expected exactly one publisher; first: {} / {}, second: {} / {}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr),
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(out.join("universal.manifest.json").is_file());
    let leftovers = std::fs::read_dir(&r)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".universal-module-staging-")
        })
        .count();
    assert_eq!(leftovers, 0, "a losing conversion left staging behind");
    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn tampered_plan_cache_is_invalidated_and_repaired() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let spec = spec(&r);
    let out = r.join("out");

    let first = plan(&src, &spec, &out);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let plan_id = first["plan"]["plan_id"].as_str().unwrap().to_string();
    let cache_dir = std::env::temp_dir()
        .join(".universal-cache")
        .join("v1")
        .join(&plan_id);
    let cache_file = cache_dir.join("plan.json");
    assert!(cache_file.is_file(), "{}", cache_file.display());
    std::fs::write(&cache_file, b"{\"poisoned\":true}").unwrap();

    let second = plan(&src, &spec, &out);
    assert!(second.status.success());
    let second: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second["plan"]["plan_id"], plan_id.as_str());
    assert!(
        second["plan"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "cache-invalidated"),
        "poisoned cache was not reported: {}",
        second["plan"]["diagnostics"]
    );
    let repaired: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&cache_file).unwrap()).unwrap();
    assert_eq!(repaired["plan_id"], plan_id.as_str());

    // A changed source produces a different plan ID and never reuses the old entry.
    std::fs::write(
        src.join("m.py"),
        format!("{GOOD}\ndef g() -> int:\n    return 2\n"),
    )
    .unwrap();
    let third = plan(&src, &spec, &out);
    assert!(third.status.success());
    let third: serde_json::Value = serde_json::from_slice(&third.stdout).unwrap();
    assert_ne!(third["plan"]["plan_id"], plan_id.as_str());

    let _ = std::fs::remove_dir_all(cache_dir);
    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn plugin_commands_reject_ids_and_manifests_that_escape_the_store() {
    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let victim = r.join("victim");
    std::fs::create_dir(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), "precious").unwrap();

    let removed = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "plugins",
            "remove",
            "../victim",
            "--allow-destructive",
            "--confirm",
            "UNIVERSAL-PLUGIN-REMOVE-CONFIRMED",
            "--json",
        ])
        .current_dir(&r)
        .env(state_name, &state_root)
        .output()
        .unwrap();
    assert!(!removed.status.success());
    assert_eq!(
        std::fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "precious"
    );

    let bundle = r.join("bundle");
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "id": "escape-plugin",
            "version": "0.1.0",
            "api_version": 1,
            "kind": "target_backend",
            "license": "MIT",
            "target": "fixture-target",
            "entrypoint": "../escape",
            "permissions": {"filesystem": "none"}
        }))
        .unwrap(),
    )
    .unwrap();
    let installed = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["plugins", "install", bundle.to_str().unwrap(), "--json"])
        .current_dir(&r)
        .env(state_name, &state_root)
        .output()
        .unwrap();
    assert!(!installed.status.success());
    assert!(!state_root
        .join("universal")
        .join("plugins-v1")
        .join("escape-plugin")
        .exists());

    // An oversized manifest is refused before parsing.
    std::fs::write(bundle.join("plugin.json"), "x".repeat(65 * 1024)).unwrap();
    let oversized = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["plugins", "install", bundle.to_str().unwrap(), "--json"])
        .current_dir(&r)
        .env(state_name, &state_root)
        .output()
        .unwrap();
    assert!(!oversized.status.success());
    std::fs::remove_dir_all(r).unwrap();
}

#[cfg(windows)]
fn make_junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "could not create junction {}",
        link.display()
    );
}

#[cfg(windows)]
#[test]
fn junctioned_output_destination_is_refused() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let victim = r.join("victim");
    std::fs::create_dir(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), "precious").unwrap();
    let link = r.join("link");
    make_junction(&link, &victim);
    let result = convert(&src, &spec(&r), &link);
    assert!(!result.status.success());
    assert_eq!(
        std::fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "precious"
    );
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1);
    let _ = std::fs::remove_dir(&link);
    std::fs::remove_dir_all(r).unwrap();
}

#[cfg(windows)]
#[test]
fn junctioned_source_outside_the_project_is_not_read_into_output() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let outside = r.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(
        outside.join("leak.py"),
        "SECRET_MARKER = 'top-secret'\n\ndef leak() -> int:\n    return 1\n",
    )
    .unwrap();
    make_junction(&src.join("linked"), &outside);
    let out = r.join("out");
    let result = convert(&src, &spec(&r), &out);
    if out.exists() {
        for entry in walk(&out) {
            let text = std::fs::read_to_string(&entry).unwrap_or_default();
            assert!(!text.contains("SECRET_MARKER"), "leaked via {entry:?}");
        }
    } else {
        assert!(!result.status.success());
    }
    let _ = std::fs::remove_dir(src.join("linked"));
    std::fs::remove_dir_all(r).unwrap();
}

#[cfg(windows)]
#[test]
fn case_folded_existing_output_is_never_overwritten() {
    let r = root();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let out = r.join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("keep.txt"), "precious").unwrap();

    // NTFS is case-insensitive: `OUT` names the same directory as `out`.
    let case_variant = r.join("OUT");
    let result = convert(&src, &spec(&r), &case_variant);
    assert!(!result.status.success());
    assert_eq!(
        std::fs::read_to_string(out.join("keep.txt")).unwrap(),
        "precious"
    );
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn approval_challenges_are_action_bound_expiring_and_consumed_once() {
    fn send(stdin: &mut std::process::ChildStdin, request: serde_json::Value) {
        writeln!(stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn receive(reader: &mut BufReader<std::process::ChildStdout>) -> serde_json::Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(
            !line.is_empty(),
            "MCP server closed stdout before responding"
        );
        serde_json::from_str(&line).unwrap()
    }

    fn call(
        stdin: &mut std::process::ChildStdin,
        reader: &mut BufReader<std::process::ChildStdout>,
        id: u64,
        name: &str,
        arguments: serde_json::Value,
    ) -> serde_json::Value {
        send(
            stdin,
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "method":"tools/call",
                "params":{"name":name,"arguments":arguments}
            }),
        );
        receive(reader)
    }

    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let destination = r.join("output");
    std::fs::create_dir(&destination).unwrap();
    std::fs::write(destination.join("old.txt"), "old").unwrap();
    let backup = r.join("backup");
    std::fs::create_dir(&backup).unwrap();
    std::fs::write(backup.join("restored.txt"), "restored").unwrap();
    let other = r.join("other");
    std::fs::create_dir(&other).unwrap();

    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap();
    let target = |backup: &Path, destination: &Path| {
        format!(
            "backup={}\ndestination={}",
            canonical(backup).to_string_lossy(),
            canonical(destination).to_string_lossy()
        )
    };
    let restore_arguments = |backup: &Path, destination: &Path, challenge_id: &str| {
        serde_json::json!({
            "backup_id": backup.to_str().unwrap(),
            "destination": destination.to_str().unwrap(),
            "challenge_id": challenge_id
        })
    };

    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&r)
        .env(state_name, &state_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"adversarial-approval","version":"0.1"}
            }
        }),
    );
    assert_eq!(receive(&mut reader)["id"], 1);
    send(
        &mut stdin,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );

    let response = call(
        &mut stdin,
        &mut reader,
        2,
        "universal_approve_plan",
        serde_json::json!({
            "action":"restore-backup",
            "exact_target": target(&backup, &destination)
        }),
    );
    let challenge_id = response["result"]["structuredContent"]["approval_challenge"]
        ["challenge_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Action/target binding: a different destination is rejected un-consumed.
    let mismatched = call(
        &mut stdin,
        &mut reader,
        3,
        "universal_restore_backup",
        restore_arguments(&backup, &other, &challenge_id),
    );
    assert!(
        serde_json::to_string(&mismatched)
            .unwrap()
            .contains("does not match the requested action and exact target"),
        "{mismatched}"
    );

    // Locate the workspace-scoped approval file.
    let identity = {
        let mut identity = canonical(&r).to_string_lossy().into_owned();
        if cfg!(windows) {
            identity = identity.to_lowercase();
        }
        identity
    };
    use sha2::{Digest, Sha256};
    let workspace_hash = Sha256::digest(identity.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let state_base = if cfg!(target_os = "macos") {
        state_root.join("Library").join("Application Support")
    } else {
        state_root.clone()
    };
    let approvals = state_base
        .join("universal")
        .join("approvals-v1")
        .join(&workspace_hash);
    let challenge_path = approvals.join(format!("{challenge_id}.json"));
    let original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&challenge_path).unwrap()).unwrap();

    // Expiry is enforced from the recorded timestamp.
    let mut expired_record = original.clone();
    expired_record["expires_at_unix_ms"] = serde_json::json!(1);
    std::fs::write(
        &challenge_path,
        serde_json::to_vec_pretty(&expired_record).unwrap(),
    )
    .unwrap();
    let expired = call(
        &mut stdin,
        &mut reader,
        4,
        "universal_restore_backup",
        restore_arguments(&backup, &destination, &challenge_id),
    );
    assert!(
        serde_json::to_string(&expired)
            .unwrap()
            .contains("has expired"),
        "{expired}"
    );

    // A challenge that the local CLI has not approved is refused.
    std::fs::write(
        &challenge_path,
        serde_json::to_vec_pretty(&original).unwrap(),
    )
    .unwrap();
    let ungranted = call(
        &mut stdin,
        &mut reader,
        5,
        "universal_restore_backup",
        restore_arguments(&backup, &destination, &challenge_id),
    );
    assert!(
        serde_json::to_string(&ungranted)
            .unwrap()
            .contains("has not been granted"),
        "{ungranted}"
    );

    // A granted challenge is consumed exactly once even when the restore
    // itself fails (the backup is not a UNIVERSAL backup).
    std::fs::write(
        approvals.join(format!("{challenge_id}.approved")),
        b"approved\n",
    )
    .unwrap();
    let first = call(
        &mut stdin,
        &mut reader,
        6,
        "universal_restore_backup",
        restore_arguments(&backup, &destination, &challenge_id),
    );
    assert!(
        serde_json::to_string(&first)
            .unwrap()
            .contains("not a UNIVERSAL backup"),
        "{first}"
    );
    let replay = call(
        &mut stdin,
        &mut reader,
        7,
        "universal_restore_backup",
        restore_arguments(&backup, &destination, &challenge_id),
    );
    assert!(
        serde_json::to_string(&replay)
            .unwrap()
            .contains("already been consumed"),
        "{replay}"
    );

    drop(stdin);
    drop(reader);
    let _ = child.wait();
    std::fs::remove_dir_all(r).unwrap();
}

// ---------------------------------------------------------------------------
// Newest-surface adversarial tests (Phase M fresh-eyes review)
// ---------------------------------------------------------------------------

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_stdout(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hex_bytes(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
}

/// The compressed Ed25519 basepoint: always a valid public key, never a secret.
const BASE_POINT_PUBLIC_KEY: &str =
    "5866666666666666666666666666666666666666666666666666666666666666";

/// The dynamic plugin store for a test state root, matching `user_state_root`.
fn plugin_store_root(state_root: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        state_root
            .join("Library")
            .join("Application Support")
            .join("universal")
            .join("plugins-v1")
    } else {
        state_root.join("universal").join("plugins-v1")
    }
}

fn cli_with_state(root: &Path, state_name: &str, state_root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .current_dir(root)
        .env(state_name, state_root)
        .output()
        .unwrap()
}

/// Writes a minimal, well-formed plugin bundle. The entrypoint is a plain file:
/// these tests exercise manifest/trust handling, never plugin execution.
fn write_plugin_bundle(root: &Path, id: &str, kind: &str) -> PathBuf {
    let bundle = root.join(format!("bundle-{id}"));
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    let mut manifest = serde_json::json!({
        "schema_version": 1,
        "id": id,
        "version": "0.1.0",
        "api_version": 1,
        "kind": kind,
        "license": "MIT",
        "entrypoint": "bin/tool",
        "permissions": {"filesystem": "none"}
    });
    match kind {
        "language_frontend" => manifest["source"] = serde_json::json!("adversarial-source"),
        "target_backend" => manifest["target"] = serde_json::json!("adversarial-target"),
        "dependency_mapper" => {
            manifest["source"] = serde_json::json!("adversarial-source");
            manifest["target"] = serde_json::json!("adversarial-target");
        }
        _ => {}
    }
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(bundle.join("bin/tool"), "#!/bin/sh\nexit 0\n").unwrap();
    bundle
}

fn rewrite_manifest(bundle: &Path, update: impl FnOnce(&mut serde_json::Value)) {
    let path = bundle.join("plugin.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    update(&mut manifest);
    std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

fn write_trust_policy(store_root: &Path, policy: &serde_json::Value) {
    std::fs::create_dir_all(store_root).unwrap();
    std::fs::write(
        store_root.join(".trust.json"),
        serde_json::to_vec_pretty(policy).unwrap(),
    )
    .unwrap();
}

fn create_file_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}

#[test]
fn plugin_trust_policy_pins_digests_and_blocks_substituted_bundles() {
    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let store_root = plugin_store_root(&state_root);
    let bundle = write_plugin_bundle(&r, "adv-plugin", "target_backend");
    let bundle_arg = bundle.to_str().unwrap();
    let identity = universal_plugin_runtime::bundle_identity(&bundle).unwrap();

    // A pin for different bytes refuses the bundle before it is installed.
    write_trust_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "plugins": {"adv-plugin": {"pinned": ["0".repeat(64)]}}
        }),
    );
    let refused = cli_with_state(
        &r,
        state_name,
        &state_root,
        &["plugins", "install", bundle_arg, "--json"],
    );
    assert!(!refused.status.success());
    assert!(
        stderr_text(&refused).contains("does not match any pinned digest"),
        "{}",
        stderr_text(&refused)
    );
    assert!(!store_root.join("adv-plugin").exists());

    // The exact reviewed digest is accepted and the plugin is listed.
    write_trust_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "plugins": {"adv-plugin": {"pinned": [identity.fingerprint]}}
        }),
    );
    let installed = cli_with_state(
        &r,
        state_name,
        &state_root,
        &["plugins", "install", bundle_arg, "--json"],
    );
    assert!(installed.status.success(), "{}", stderr_text(&installed));
    let listed = cli_with_state(&r, state_name, &state_root, &["plugins", "--json"]);
    assert!(listed.status.success(), "{}", stderr_text(&listed));
    let listed = json_stdout(&listed);
    assert!(listed["dynamic_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|plugin| plugin["id"] == "adv-plugin"));

    // Substituting the installed executable changes the bundle digest, so the
    // next load refuses it instead of running it.
    std::fs::write(
        store_root.join("adv-plugin").join("bin/tool"),
        "substituted",
    )
    .unwrap();
    let tampered = cli_with_state(&r, state_name, &state_root, &["plugins", "--json"]);
    assert!(!tampered.status.success());
    // Without a signature the digest pin is the control that detects the
    // substitution, so the refusal names the pinned-digest mismatch.
    assert!(
        stderr_text(&tampered).contains("does not match any pinned digest"),
        "{}",
        stderr_text(&tampered)
    );

    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn forged_or_untrusted_signatures_are_never_accepted() {
    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let store_root = plugin_store_root(&state_root);
    let bundle = write_plugin_bundle(&r, "adv-signed", "target_backend");
    let bundle_arg = bundle.to_str().unwrap();
    let public_key = BASE_POINT_PUBLIC_KEY;
    let key_id = sha256_hex(&hex_bytes(public_key));
    let install = || {
        cli_with_state(
            &r,
            state_name,
            &state_root,
            &["plugins", "install", bundle_arg, "--json"],
        )
    };

    // With no trust policy at all (the permissive default), a present
    // signature is still verified: a forged one is refused, never ignored.
    rewrite_manifest(&bundle, |manifest| {
        manifest["signature"] = serde_json::json!({
            "algorithm": "ed25519",
            "key_id": key_id,
            "public_key": public_key,
            "signature": "0".repeat(128)
        });
    });
    let forged = install();
    assert!(!forged.status.success());
    assert!(
        stderr_text(&forged).contains("does not verify"),
        "{}",
        stderr_text(&forged)
    );

    // Key substitution: a key_id that is not the hash of the embedded key.
    rewrite_manifest(&bundle, |manifest| {
        manifest["signature"]["key_id"] = serde_json::json!("1".repeat(64));
    });
    let substituted = install();
    assert!(!substituted.status.success());
    assert!(
        stderr_text(&substituted).contains("key_id does not match"),
        "{}",
        stderr_text(&substituted)
    );

    // A strict policy refuses an unsigned bundle.
    rewrite_manifest(&bundle, |manifest| {
        manifest.as_object_mut().unwrap().remove("signature");
    });
    let mut trusted_keys = serde_json::Map::new();
    trusted_keys.insert(
        key_id,
        serde_json::json!({"public_key": public_key, "label": "reviewed release key"}),
    );
    write_trust_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": trusted_keys
        }),
    );
    let unsigned = install();
    assert!(!unsigned.status.success());
    assert!(
        stderr_text(&unsigned).contains("no signature"),
        "{}",
        stderr_text(&unsigned)
    );

    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn malformed_or_redirected_trust_policies_fail_closed() {
    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let store_root = plugin_store_root(&state_root);
    std::fs::create_dir_all(&store_root).unwrap();
    let policy_path = store_root.join(".trust.json");
    let list = || cli_with_state(&r, state_name, &state_root, &["plugins", "--json"]);

    // A directory where the policy file belongs is refused, not followed.
    std::fs::create_dir(&policy_path).unwrap();
    let as_directory = list();
    assert!(!as_directory.status.success());
    assert!(
        stderr_text(&as_directory).contains("must be a regular file"),
        "{}",
        stderr_text(&as_directory)
    );
    std::fs::remove_dir(&policy_path).unwrap();

    for invalid in [
        "not json",
        r#"{"schema_version":2}"#,
        r#"{"schema_version":1,"require_signatures":true}"#,
        r#"{"schema_version":1,"unknown_field":true}"#,
    ] {
        std::fs::write(&policy_path, invalid).unwrap();
        assert!(
            !list().status.success(),
            "policy must be refused: {invalid}"
        );
    }

    // A trusted key whose id does not hash its public key is refused.
    let mut policy = serde_json::json!({"schema_version": 1, "trusted_keys": {}});
    policy["trusted_keys"]["0".repeat(64).as_str()] =
        serde_json::json!({"public_key": "11".repeat(32)});
    std::fs::write(&policy_path, serde_json::to_vec(&policy).unwrap()).unwrap();
    assert!(!list().status.success());

    // A redirected policy file is refused: trust configuration is not read
    // through a symlink.
    std::fs::remove_file(&policy_path).unwrap();
    let target = r.join("attacker-policy.json");
    std::fs::write(&target, br#"{"schema_version":1}"#).unwrap();
    if create_file_symlink(&target, &policy_path) {
        let redirected = list();
        assert!(!redirected.status.success());
        assert!(
            stderr_text(&redirected).contains("must be a regular file"),
            "{}",
            stderr_text(&redirected)
        );
        std::fs::remove_file(&policy_path).unwrap();
    }

    std::fs::remove_dir_all(r).unwrap();
}

fn cli_with_private_temp(root: &Path, temp: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .current_dir(root)
        // Every cache level lives under the temporary directory, so a private
        // one keeps this test independent of the shared machine cache.
        .env("TMPDIR", temp)
        .env("TMP", temp)
        .env("TEMP", temp)
        .output()
        .unwrap()
}

fn output_cache_status(value: &serde_json::Value) -> String {
    value["data"]["output_cache_status"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn persistent_output_cache_is_verified_before_reuse() {
    let r = root();
    let temp = r.join("tmp");
    std::fs::create_dir(&temp).unwrap();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let spec = spec(&r);
    let spec_arg = spec.to_str().unwrap().to_string();
    let src_arg = src.to_str().unwrap().to_string();
    let convert = |output: PathBuf| {
        cli_with_private_temp(
            &r,
            &temp,
            &[
                "convert",
                &src_arg,
                "--spec",
                &spec_arg,
                "--output",
                output.to_str().unwrap(),
                "--json",
            ],
        )
    };

    let first = convert(r.join("out1"));
    assert!(first.status.success(), "{}", stderr_text(&first));
    let first_status = output_cache_status(&json_stdout(&first));
    assert!(first_status.contains("miss"), "{first_status}");

    let second = convert(r.join("out2"));
    assert!(second.status.success(), "{}", stderr_text(&second));
    let second_status = output_cache_status(&json_stdout(&second));
    assert!(second_status.contains("hit"), "{second_status}");
    let expected = std::fs::read_to_string(r.join("out1/backend/m.rs")).unwrap();
    assert_eq!(
        expected,
        std::fs::read_to_string(r.join("out2/backend/m.rs")).unwrap()
    );

    // Corrupt every persistent entry: none may be reused, and the repaired
    // cache still publishes exactly the freshly generated output.
    let cache = temp.join(".universal-cache").join("module-output");
    let mut corrupted = 0;
    for directory in [cache.join("v1"), cache.join("files").join("v1")] {
        if !directory.exists() {
            continue;
        }
        for entry in std::fs::read_dir(&directory).unwrap().flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
                std::fs::write(&path, b"{not a valid cache entry").unwrap();
                corrupted += 1;
            }
        }
    }
    assert!(corrupted > 0, "expected persistent cache entries");
    let third = convert(r.join("out3"));
    assert!(third.status.success(), "{}", stderr_text(&third));
    let third_status = output_cache_status(&json_stdout(&third));
    assert!(
        third_status.contains("miss") && !third_status.contains("hit"),
        "{third_status}"
    );
    assert_eq!(
        expected,
        std::fs::read_to_string(r.join("out3/backend/m.rs")).unwrap()
    );

    // The configuration participates in the key: a renamed project is a
    // different cache identity even though the source is unchanged.
    let changed_spec = r.join("changed.toml");
    std::fs::write(
        &changed_spec,
        std::fs::read_to_string(&spec)
            .unwrap()
            .replace("name = \"adv\"", "name = \"adv-changed\""),
    )
    .unwrap();
    let changed = cli_with_private_temp(
        &r,
        &temp,
        &[
            "convert",
            &src_arg,
            "--spec",
            changed_spec.to_str().unwrap(),
            "--output",
            r.join("out4").to_str().unwrap(),
            "--json",
        ],
    );
    assert!(changed.status.success(), "{}", stderr_text(&changed));
    let changed_status = output_cache_status(&json_stdout(&changed));
    assert!(!changed_status.contains("hit"), "{changed_status}");

    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn forged_cache_entries_with_traversal_paths_are_discarded() {
    let r = root();
    let temp = r.join("tmp");
    std::fs::create_dir(&temp).unwrap();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let spec = spec(&r);
    let spec_arg = spec.to_str().unwrap().to_string();
    let src_arg = src.to_str().unwrap().to_string();
    let convert = |output: PathBuf| {
        cli_with_private_temp(
            &r,
            &temp,
            &[
                "convert",
                &src_arg,
                "--spec",
                &spec_arg,
                "--output",
                output.to_str().unwrap(),
                "--json",
            ],
        )
    };

    let first = convert(r.join("out1"));
    assert!(first.status.success(), "{}", stderr_text(&first));

    // Rewrite every per-file entry so that it is internally consistent but
    // claims a traversal path: the digest matches the forged contents, so only
    // the path/identity checks can reject it.
    let files_root = temp
        .join(".universal-cache")
        .join("module-output")
        .join("files")
        .join("v1");
    let mut forged = 0;
    for entry in std::fs::read_dir(&files_root).unwrap().flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if value.get("relative_path").is_none() {
            continue;
        }
        value["relative_path"] = serde_json::json!("../../escaped.rs");
        value["contents"] = serde_json::json!("EVIL_MARKER");
        value["contents_digest"] = serde_json::json!(sha256_hex(b"EVIL_MARKER"));
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        forged += 1;
    }
    assert!(forged > 0, "expected per-file cache entries");

    let second = convert(r.join("out2"));
    assert!(second.status.success(), "{}", stderr_text(&second));
    let status = output_cache_status(&json_stdout(&second));
    assert!(!status.contains("hit"), "{status}");
    for file in walk(&r.join("out2")) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        assert!(
            !text.contains("EVIL_MARKER"),
            "forged cache contents were published via {file:?}"
        );
    }
    assert!(!r.join("escaped.rs").exists());

    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn pre_created_shared_cache_directory_is_never_trusted() {
    let r = root();
    let temp = r.join("tmp");
    std::fs::create_dir(&temp).unwrap();
    let attacker = r.join("attacker-cache");
    std::fs::create_dir(&attacker).unwrap();
    let cache_root = temp.join(".universal-cache");
    // A local attacker who wins the race for the shared cache path plants a
    // link to a directory they control.
    #[cfg(unix)]
    std::os::unix::fs::symlink(&attacker, &cache_root).unwrap();
    #[cfg(windows)]
    make_junction(&cache_root, &attacker);

    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("m.py"), GOOD).unwrap();
    let spec = spec(&r);
    let spec_arg = spec.to_str().unwrap().to_string();
    let src_arg = src.to_str().unwrap().to_string();
    let convert = |output: PathBuf| {
        cli_with_private_temp(
            &r,
            &temp,
            &[
                "convert",
                &src_arg,
                "--spec",
                &spec_arg,
                "--output",
                output.to_str().unwrap(),
                "--json",
            ],
        )
    };

    // Conversion still succeeds (the cache is an optimization), but nothing is
    // read or written through the planted link.
    let first = convert(r.join("out1"));
    assert!(first.status.success(), "{}", stderr_text(&first));
    assert!(r.join("out1/backend/m.rs").is_file());
    assert_eq!(
        std::fs::read_dir(&attacker).unwrap().count(),
        0,
        "the persistent cache wrote through a planted link"
    );

    // The plan command reports the cache as unavailable instead of trusting it.
    let planned = r.join("planned");
    let plan = cli_with_private_temp(
        &r,
        &temp,
        &[
            "plan",
            &src_arg,
            "--spec",
            &spec_arg,
            "--output",
            planned.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(plan.status.success(), "{}", stderr_text(&plan));
    let plan = json_stdout(&plan);
    assert_eq!(plan["plan"]["cache_status"], "unavailable", "{plan}");
    assert!(
        plan["plan"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "cache-untrusted"),
        "{plan}"
    );
    assert_eq!(std::fs::read_dir(&attacker).unwrap().count(), 0);

    // A plain file at the cache path is refused too, never replaced.
    #[cfg(unix)]
    std::fs::remove_file(&cache_root).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(&cache_root).unwrap();
    std::fs::write(&cache_root, b"occupied").unwrap();
    let blocked = convert(r.join("out2"));
    assert!(blocked.status.success(), "{}", stderr_text(&blocked));
    assert_eq!(std::fs::read(&cache_root).unwrap(), b"occupied");
    std::fs::remove_file(&cache_root).unwrap();

    // With the hostile path gone, normal cross-process reuse works again: two
    // separate CLI processes share the same persistent entries.
    let stored = convert(r.join("out3"));
    assert!(stored.status.success(), "{}", stderr_text(&stored));
    let reused = convert(r.join("out4"));
    assert!(reused.status.success(), "{}", stderr_text(&reused));
    let status = output_cache_status(&json_stdout(&reused));
    assert!(status.contains("hit"), "{status}");
    assert!(cache_root.join("module-output").is_dir());

    std::fs::remove_dir_all(r).unwrap();
}

use std::io::Read;

struct McpSession {
    child: std::process::Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
}

fn mcp_send(stdin: &mut ChildStdin, request: serde_json::Value) {
    writeln!(stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    stdin.flush().unwrap();
}

fn mcp_receive(reader: &mut BufReader<ChildStdout>) -> serde_json::Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(
        !line.is_empty(),
        "MCP server closed stdout before responding"
    );
    serde_json::from_str(&line).unwrap()
}

fn start_mcp(root: &Path, state_name: &str, state_root: &Path) -> McpSession {
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio", "--allow-new-output"])
        .current_dir(root)
        .env(state_name, state_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    mcp_send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"adversarial","version":"0.1"}
            }
        }),
    );
    assert_eq!(mcp_receive(&mut reader)["id"], 1);
    mcp_send(
        &mut stdin,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    McpSession {
        child,
        stdin,
        reader,
    }
}

impl McpSession {
    fn call(&mut self, id: u64, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        mcp_send(
            &mut self.stdin,
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "method":"tools/call",
                "params":{"name":name,"arguments":arguments}
            }),
        );
        mcp_receive(&mut self.reader)
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        drop(self.reader);
        let status = self.child.wait().unwrap();
        assert!(status.success());
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            !stderr.contains("panicked"),
            "unexpected MCP stderr: {stderr}"
        );
    }
}

#[test]
fn mcp_plugin_dispatch_rejects_wrong_kinds_and_path_like_ids() {
    let r = root();
    let (state_name, state_root) = state_environment(&r);
    let bundle = write_plugin_bundle(&r, "adv-validator", "validator");
    let installed = cli_with_state(
        &r,
        state_name,
        &state_root,
        &["plugins", "install", bundle.to_str().unwrap(), "--json"],
    );
    assert!(installed.status.success(), "{}", stderr_text(&installed));

    let source = r.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("calc.py"),
        "def double(value: int) -> int:\n    return value * 2\n",
    )
    .unwrap();
    let spec = std::fs::read_to_string(spec(&r)).unwrap();

    let mut session = start_mcp(&r, state_name, &state_root);
    let arguments = |extra: serde_json::Value| {
        let mut value = serde_json::json!({
            "source": "source",
            "output": "generated",
            "toml": spec,
        });
        for (key, item) in extra.as_object().unwrap() {
            value[key.as_str()] = item.clone();
        }
        value
    };

    // An installed plugin of the wrong kind is refused by name and kind.
    let wrong_kind = session.call(
        2,
        "universal_start_conversion",
        arguments(serde_json::json!({"frontend_plugin":"adv-validator"})),
    );
    let wrong_kind = wrong_kind["result"]["structuredContent"].clone();
    assert_eq!(wrong_kind["code"], "plugin_kind_mismatch", "{wrong_kind}");

    // Path-like ids are ordinary unknown ids: they never reach the filesystem.
    let mut id = 2;
    for smuggled in [
        "../adv-validator",
        "..\\adv-validator",
        "adv-validator/../../escape",
    ] {
        id += 1;
        let response = session.call(
            id,
            "universal_start_conversion",
            arguments(serde_json::json!({"frontend_plugin":smuggled})),
        );
        let response = response["result"]["structuredContent"].clone();
        assert_eq!(
            response["code"], "plugin_not_found",
            "{smuggled}: {response}"
        );
    }
    assert!(!r.join("generated").exists());

    // A strict trust policy makes plugin discovery fail closed inside the MCP
    // dispatch too, instead of falling back to an unverified plugin.
    let public_key = BASE_POINT_PUBLIC_KEY;
    let key_id = sha256_hex(&hex_bytes(public_key));
    let mut policy = serde_json::json!({
        "schema_version": 1,
        "require_signatures": true,
        "trusted_keys": {}
    });
    policy["trusted_keys"][key_id.as_str()] = serde_json::json!({"public_key": public_key});
    write_trust_policy(&plugin_store_root(&state_root), &policy);
    id += 1;
    let untrusted = session.call(
        id,
        "universal_start_conversion",
        arguments(serde_json::json!({"frontend_plugin":"adv-validator"})),
    );
    let untrusted = untrusted["result"]["structuredContent"].clone();
    assert_eq!(untrusted["code"], "plugin_store_failed", "{untrusted}");

    session.shutdown();
    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn deeply_nested_and_oversized_java_sources_are_refused_without_output() {
    let r = root();
    let spec = spec(&r);
    let spec_arg = spec.to_str().unwrap().to_string();
    let convert = |source: &Path, output: &Path| {
        Command::new(env!("CARGO_BIN_EXE_universal"))
            .args([
                "convert",
                source.to_str().unwrap(),
                "--spec",
                &spec_arg,
                "--output",
                output.to_str().unwrap(),
                "--source-language",
                "java",
                "--json",
            ])
            .output()
            .unwrap()
    };

    // Deep nesting is stopped by the syntax-depth guard, not a stack overflow.
    let deep_source = r.join("deep");
    std::fs::create_dir(&deep_source).unwrap();
    let depth = 3000;
    std::fs::write(
        deep_source.join("Deep.java"),
        format!(
            "public class Deep {{\n    static int f() {{\n        return {}1{};\n    }}\n}}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        ),
    )
    .unwrap();
    let deep_out = r.join("deep-out");
    let deep = convert(&deep_source, &deep_out);
    assert!(!deep.status.success());
    assert_eq!(deep.status.code(), Some(3), "{}", stderr_text(&deep));
    assert!(
        stderr_text(&deep).contains("nesting deeper than"),
        "{}",
        stderr_text(&deep)
    );
    assert!(!deep_out.exists());

    // Invalid UTF-8 is refused or ignored, never a panic, and no invalid bytes
    // are ever copied into the published output.
    let invalid_source = r.join("invalid");
    std::fs::create_dir(&invalid_source).unwrap();
    let mut bytes = b"public class A { static int f() { return 1; } } // ".to_vec();
    bytes.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
    std::fs::write(invalid_source.join("A.java"), &bytes).unwrap();
    let invalid_out = r.join("invalid-out");
    let invalid = convert(&invalid_source, &invalid_out);
    match invalid.status.code() {
        Some(code) => assert!(code <= 10, "unexpected exit code {code}"),
        None => assert!(
            invalid.status.success(),
            "the Java frontend died from a signal"
        ),
    }
    assert!(!stderr_text(&invalid).contains("panicked"));
    if invalid.status.success() {
        for file in walk(&invalid_out) {
            assert!(
                std::fs::read_to_string(&file).is_ok(),
                "{file:?} is not valid UTF-8"
            );
        }
    } else {
        assert!(!invalid_out.exists());
    }

    // Invalid bytes where an identifier is required are a syntax refusal.
    let identifier_source = r.join("identifier");
    std::fs::create_dir(&identifier_source).unwrap();
    let mut identifier_bytes = b"public class ".to_vec();
    identifier_bytes.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
    identifier_bytes.extend_from_slice(b" { static int f() { return 1; } }\n");
    std::fs::write(identifier_source.join("A.java"), &identifier_bytes).unwrap();
    let identifier_out = r.join("identifier-out");
    let identifier = convert(&identifier_source, &identifier_out);
    assert!(
        !identifier.status.success(),
        "invalid identifier bytes were accepted: {} (output exists: {})",
        stderr_text(&identifier),
        identifier_out.exists()
    );
    assert!(!identifier_out.exists());

    // A file above the 2 MiB source cap is refused before parsing.
    let huge_source = r.join("huge");
    std::fs::create_dir(&huge_source).unwrap();
    let filler = format!("/* {} */\n", "x".repeat(1000)).repeat(2200);
    std::fs::write(
        huge_source.join("Huge.java"),
        format!("{filler}public class Huge {{ static int f() {{ return 1; }} }}\n"),
    )
    .unwrap();
    let huge_out = r.join("huge-out");
    let huge = convert(&huge_source, &huge_out);
    assert!(!huge.status.success());
    assert_eq!(
        huge.status.code(),
        Some(4),
        "an oversized source is a preflight refusal, not an internal error: {}",
        stderr_text(&huge)
    );
    assert!(
        stderr_text(&huge).contains("source file exceeds"),
        "{}",
        stderr_text(&huge)
    );
    assert!(!huge_out.exists());

    std::fs::remove_dir_all(r).unwrap();
}

#[test]
fn sbom_output_is_deterministic_with_a_stable_serial_number() {
    let first = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("sbom")
        .output()
        .unwrap();
    let second = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("sbom")
        .output()
        .unwrap();
    assert!(first.status.success());
    assert_eq!(first.stdout, second.stdout);
    let bom: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let serial = bom["serialNumber"].as_str().unwrap();
    let uuid = serial
        .strip_prefix("urn:uuid:")
        .expect("serial number must be a URN UUID");
    assert_eq!(uuid.len(), 36);
    assert_eq!(&uuid[14..15], "5", "deterministic UUID must be version 5");
    assert!(
        matches!(&uuid[19..20], "8" | "9" | "a" | "b"),
        "UUID variant bits"
    );
}

#[test]
fn per_file_cache_invalidates_dependents_only() {
    let r = root();
    let temp = r.join("tmp");
    std::fs::create_dir(&temp).unwrap();
    let src = r.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("a.py"),
        "def helper(x: int) -> int:\n    return x + 1\n",
    )
    .unwrap();
    std::fs::write(
        src.join("b.py"),
        "from a import helper\n\ndef use(x: int) -> int:\n    return helper(x)\n",
    )
    .unwrap();
    let spec = spec(&r);
    let spec_arg = spec.to_str().unwrap().to_string();
    let src_arg = src.to_str().unwrap().to_string();
    let convert = |output: PathBuf| {
        cli_with_private_temp(
            &r,
            &temp,
            &[
                "convert",
                &src_arg,
                "--spec",
                &spec_arg,
                "--output",
                output.to_str().unwrap(),
                "--json",
            ],
        )
    };
    let files = |output: &Output| {
        json_stdout(output)["data"]["output_cache_files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let first = convert(r.join("out1"));
    assert!(first.status.success(), "{}", stderr_text(&first));

    // A change in `a` invalidates `a` and its dependent `b`.
    std::fs::write(
        src.join("a.py"),
        "def helper(x: int) -> int:\n    return x + 2\n",
    )
    .unwrap();
    let second = convert(r.join("out2"));
    assert!(second.status.success(), "{}", stderr_text(&second));
    let second_files = files(&second);
    assert!(second_files.contains("backend/a.rs:miss"), "{second_files}");
    assert!(second_files.contains("backend/b.rs:miss"), "{second_files}");

    // A change in `b` alone leaves the independent `a` reused.
    std::fs::write(
        src.join("b.py"),
        "from a import helper\n\ndef use(x: int) -> int:\n    return helper(x) + 1\n",
    )
    .unwrap();
    let third = convert(r.join("out3"));
    assert!(third.status.success(), "{}", stderr_text(&third));
    let third_files = files(&third);
    assert!(third_files.contains("backend/a.rs:hit"), "{third_files}");
    assert!(third_files.contains("backend/b.rs:miss"), "{third_files}");

    std::fs::remove_dir_all(r).unwrap();
}
