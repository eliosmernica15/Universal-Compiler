use std::path::{Path, PathBuf};
use std::time::Duration;
use universal_plugin_runtime::{
    bundle_fingerprint, DynamicPluginManifest, PluginProcess, PluginRuntimeError, PluginStore,
    DEFAULT_PLUGIN_REQUEST_TIMEOUT,
};

fn temporary_root() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-plugin-runtime-test-{}-{nonce}",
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
    let bundle = root.join("bundle");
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
