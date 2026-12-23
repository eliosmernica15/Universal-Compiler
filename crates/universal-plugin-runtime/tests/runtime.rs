use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use universal_plugin_runtime::{
    bundle_fingerprint, DynamicPluginManifest, PluginProcess, PluginRuntimeError, PluginStore,
    DEFAULT_PLUGIN_REQUEST_TIMEOUT, MAX_PLUGIN_MESSAGE_BYTES,
};

fn temporary_root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-plugin-runtime-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

fn fixture_executable() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_universal-plugin-fixture"))
}

fn manifest() -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "id": "fixture-plugin",
        "version": "0.1.0",
        "api_version": 1,
        "kind": "target_backend",
        "license": "MIT",
        "target": "fixture-target",
        "entrypoint": "bin/fixture",
        "capabilities": ["fixture.backend"],
        "permissions": {"filesystem": "none"}
    })
}

fn write_bundle(root: &Path, manifest: &serde_json::Value) -> PathBuf {
    write_named_bundle(root, "bundle", manifest)
}

fn write_named_bundle(root: &Path, name: &str, manifest: &serde_json::Value) -> PathBuf {
    let bundle = root.join(name);
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
    let executable = bundle.join("bin").join("fixture");
    std::fs::copy(fixture_executable(), &executable).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bundle
}

#[test]
fn exchanges_bounded_protocol_requests_with_a_subprocess() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();

    let manifest = process.request("manifest", None).unwrap();
    assert_eq!(manifest["id"], "fixture-plugin");
    assert_eq!(manifest["protocol_version"], 1);

    let generated = process
        .request(
            "backend.generate",
            Some(&serde_json::json!({"ir": {"modules": []}})),
        )
        .unwrap();
    assert_eq!(
        generated["files"][0]["relative_path"],
        "backend/fixture.txt"
    );

    let error = process.request("unknown-method", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Plugin { kind, message } if kind == "unsupported" && message.contains("unknown method")),
        "{error}"
    );

    process.shutdown().unwrap();
}

#[test]
fn enforces_request_timeout_and_terminates_the_plugin() {
    let started = std::time::Instant::now();
    let mut process =
        PluginProcess::spawn(&fixture_executable(), Duration::from_millis(300)).unwrap();
    let error = process.request("sleep", None).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn rejects_oversized_plugin_responses() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let error = process.request("oversized", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("message limit")),
        "{error}"
    );
}

#[test]
fn installs_discovers_replaces_and_removes_a_plugin_bundle() {
    let root = temporary_root();
    let bundle = write_bundle(&root, &manifest());
    let store = PluginStore::open(root.join("plugins")).unwrap();

    let installed = store.install(&bundle, false).unwrap();
    assert_eq!(installed.manifest.id, "fixture-plugin");
    assert!(installed.entrypoint().is_file());
    let discovered = store.discover().unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].manifest.id, "fixture-plugin");
    assert_eq!(bundle_fingerprint(&discovered[0]).unwrap().len(), 64);

    let duplicate = store.install(&bundle, false).unwrap_err();
    assert!(matches!(duplicate, PluginRuntimeError::AlreadyInstalled(_)));

    store.install(&bundle, true).unwrap();
    assert_eq!(store.discover().unwrap().len(), 1);

    store.remove("fixture-plugin").unwrap();
    assert!(store.discover().unwrap().is_empty());
    let missing = store.remove("fixture-plugin").unwrap_err();
    assert!(matches!(missing, PluginRuntimeError::NotFound(_)));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_unsafe_manifests_and_missing_entrypoints() {
    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();

    let mut escaping = manifest();
    escaping["entrypoint"] = serde_json::json!("../escape");
    let bundle = write_bundle(&root, &escaping);
    assert!(matches!(
        store.install(&bundle, false),
        Err(PluginRuntimeError::InvalidManifest(_))
    ));
    std::fs::remove_dir_all(&bundle).unwrap();

    let mut network = manifest();
    network["permissions"] = serde_json::json!({"filesystem": "none", "network": true});
    let bundle = write_bundle(&root, &network);
    assert!(matches!(
        store.install(&bundle, false),
        Err(PluginRuntimeError::Unsupported(_))
    ));
    std::fs::remove_dir_all(&bundle).unwrap();

    let bundle = write_bundle(&root, &manifest());
    std::fs::remove_file(bundle.join("bin").join("fixture")).unwrap();
    assert!(matches!(
        store.install(&bundle, false),
        Err(PluginRuntimeError::InvalidManifest(_))
    ));

    let manifest: DynamicPluginManifest = serde_json::from_value(manifest()).unwrap();
    assert!(manifest.validate().is_ok());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn clears_the_environment_and_uses_a_disposable_empty_sandbox() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let environment = process.request("env", None).unwrap();
    let names = environment["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variable| variable["key"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let allowed = ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR"];
    assert!(
        names.iter().all(|name| allowed.contains(&name.as_str())),
        "unexpected inherited environment: {names:?}"
    );
    assert!(!names.iter().any(|name| name == "PATH"), "{names:?}");

    let cwd = process.request("cwd", None).unwrap();
    let directory = PathBuf::from(cwd["directory"].as_str().unwrap());
    let canonical = directory.canonicalize().unwrap();
    assert!(
        canonical.starts_with(std::env::temp_dir().canonicalize().unwrap()),
        "sandbox is not under the temporary directory: {}",
        canonical.display()
    );
    assert_eq!(cwd["entries"], 0, "sandbox must start empty");

    process.shutdown().unwrap();
    assert!(!directory.exists(), "sandbox was not removed on shutdown");
}

#[test]
fn ignores_unrelated_response_ids_before_the_matching_response() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let result = process.request("wrong-id", None).unwrap();
    assert_eq!(result["ok"], true);
    process.shutdown().unwrap();
}

#[test]
fn rejects_malformed_json_and_missing_results_and_terminates_the_plugin() {
    for (method, expected) in [("malformed", "malformed JSON"), ("no-result", "no result")] {
        let mut process =
            PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
        let error = process.request(method, None).unwrap_err();
        assert!(
            matches!(&error, PluginRuntimeError::Protocol(message) if message.contains(expected)),
            "{method}: {error}"
        );
        // The process was terminated, so it cannot answer again.
        assert!(process.request("manifest", None).is_err(), "{method}");
    }
}

#[test]
fn rejects_invalid_utf8_output() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let error = process.request("invalid-utf8", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("UTF-8")),
        "{error}"
    );
}

#[test]
fn rejects_unbounded_output_without_buffering_it_all() {
    let started = Instant::now();
    let mut process = PluginProcess::spawn(&fixture_executable(), Duration::from_secs(5)).unwrap();
    let error = process.request("oversized-no-newline", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("message limit")),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn rejects_oversized_requests_before_writing_them() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let params = serde_json::json!({"ir": {"padding": "x".repeat(MAX_PLUGIN_MESSAGE_BYTES)}});
    let error = process
        .request("backend.generate", Some(&params))
        .unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::Unsupported(_)),
        "{error}"
    );
    // Nothing was written, so the plugin still answers normally.
    assert_eq!(
        process.request("manifest", None).unwrap()["id"],
        "fixture-plugin"
    );
    process.shutdown().unwrap();
}

#[test]
fn times_out_when_a_plugin_stops_reading_requests() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), Duration::from_millis(500)).unwrap();
    process.request("stop-reading", None).unwrap();
    let started = Instant::now();
    let params = serde_json::json!({"ir": {"padding": "x".repeat(512 * 1024)}});
    let error = process
        .request("backend.generate", Some(&params))
        .unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn concurrent_plugin_processes_are_independent() {
    let executable = fixture_executable();
    let handles = (0..4)
        .map(|_| {
            let executable = executable.clone();
            std::thread::spawn(move || {
                let mut process =
                    PluginProcess::spawn(&executable, DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
                let manifest = process.request("manifest", None).unwrap();
                assert_eq!(manifest["id"], "fixture-plugin");
                assert_eq!(
                    process
                        .request("backend.generate", Some(&serde_json::json!({"ir": {}})))
                        .unwrap()["files"][0]["relative_path"],
                    "backend/fixture.txt"
                );
                process.shutdown().unwrap();
            })
        })
        .collect::<Vec<_>>();
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn installed_bundle_digest_detects_substitution_and_staging_is_not_discovered() {
    let root = temporary_root();
    let bundle = write_bundle(&root, &manifest());
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let installed = store.install(&bundle, false).unwrap();
    let original = installed.fingerprint().unwrap();

    let staging = store.root().join(".staging-fixture-plugin-1");
    std::fs::create_dir_all(staging.join("bin")).unwrap();
    std::fs::write(
        staging.join("plugin.json"),
        serde_json::to_vec(&manifest()).unwrap(),
    )
    .unwrap();
    std::fs::copy(fixture_executable(), staging.join("bin/fixture")).unwrap();
    assert_eq!(store.discover().unwrap().len(), 1);

    std::fs::write(installed.directory.join("bin/fixture"), b"substituted").unwrap();
    let tampered = store.discover().unwrap()[0].fingerprint().unwrap();
    assert_ne!(original, tampered);

    store.install(&bundle, true).unwrap();
    assert_eq!(
        store.discover().unwrap()[0].fingerprint().unwrap(),
        original
    );

    // Two directories claiming the same plugin ID are ambiguous and refused.
    let duplicate = store.root().join("duplicate");
    std::fs::create_dir_all(duplicate.join("bin")).unwrap();
    std::fs::copy(
        store.root().join("fixture-plugin/plugin.json"),
        duplicate.join("plugin.json"),
    )
    .unwrap();
    std::fs::copy(
        store.root().join("fixture-plugin/bin/fixture"),
        duplicate.join("bin/fixture"),
    )
    .unwrap();
    assert!(matches!(
        store.discover(),
        Err(PluginRuntimeError::InvalidManifest(_))
    ));
    std::fs::remove_dir_all(duplicate).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_tampered_manifests() {
    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    type ManifestMutation = (&'static str, Box<dyn Fn(&mut serde_json::Value)>);
    let mutations: Vec<ManifestMutation> = vec![
        (
            "bad-id",
            Box::new(|value| value["id"] = serde_json::json!("Bad_ID")),
        ),
        (
            "empty-version",
            Box::new(|value| value["version"] = serde_json::json!("")),
        ),
        (
            "api-version",
            Box::new(|value| value["api_version"] = serde_json::json!(2)),
        ),
        (
            "unknown-kind",
            Box::new(|value| value["kind"] = serde_json::json!("mystery")),
        ),
        (
            "unknown-field",
            Box::new(|value| value["extra"] = serde_json::json!(true)),
        ),
        (
            "absolute-entrypoint",
            Box::new(|value| value["entrypoint"] = serde_json::json!("C:\\plugin.exe")),
        ),
        (
            "traversal-entrypoint",
            Box::new(|value| value["entrypoint"] = serde_json::json!("bin/../fixture")),
        ),
        (
            "process-permission",
            Box::new(|value| {
                value["permissions"] = serde_json::json!({"filesystem": "none", "process": true})
            }),
        ),
        (
            "empty-source",
            Box::new(|value| value["source"] = serde_json::json!(" ")),
        ),
    ];
    for (name, mutate) in mutations {
        let mut manifest = manifest();
        mutate(&mut manifest);
        let bundle = write_named_bundle(&root, name, &manifest);
        assert!(
            store.install(&bundle, false).is_err(),
            "manifest mutation `{name}` was accepted"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_bundle_contents_and_entrypoints() {
    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("payload"), b"outside").unwrap();

    let bundle = write_named_bundle(&root, "linked-content", &manifest());
    std::os::unix::fs::symlink(outside.join("payload"), bundle.join("linked")).unwrap();
    assert!(matches!(
        store.install(&bundle, false),
        Err(PluginRuntimeError::InvalidManifest(_))
    ));

    let bundle = write_named_bundle(&root, "linked-entrypoint", &manifest());
    std::fs::remove_file(bundle.join("bin/fixture")).unwrap();
    std::os::unix::fs::symlink(fixture_executable(), bundle.join("bin/fixture")).unwrap();
    assert!(matches!(
        store.install(&bundle, false),
        Err(PluginRuntimeError::InvalidManifest(_))
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn rejects_junctions_in_bundles_and_refuses_to_remove_outside_directories() {
    use std::process::Command;

    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("payload.txt"), "victim").unwrap();

    let bundle = write_bundle(&root, &manifest());
    let junction = bundle.join("linked");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "could not create junction");
    assert!(
        matches!(
            store.install(&bundle, false),
            Err(PluginRuntimeError::InvalidManifest(_))
        ),
        "a junction inside the bundle was accepted"
    );

    let store_junction = store.root().join("evil");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&store_junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "could not create store junction");
    let error = store.remove("evil").unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::InvalidManifest(_)),
        "{error}"
    );
    assert!(outside.join("payload.txt").is_file());
    let _ = std::fs::remove_dir(&store_junction);
    let _ = std::fs::remove_dir_all(root);
}
