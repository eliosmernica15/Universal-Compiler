//! Adversarial filesystem tests: symlinks, existing outputs and traversal.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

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
