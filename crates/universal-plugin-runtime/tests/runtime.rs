use ed25519_dalek::{Signer, SigningKey};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use universal_plugin_api::SourceFile;
use universal_plugin_runtime::{
    backend_generate_params, backend_output_directory_from_params, backend_output_id_from_params,
    bundle_fingerprint, bundle_signing_digest, classify_entrypoint, frontend_parse_params,
    frontend_scope_from_params, frontend_scope_from_result, plugin_signature_payload,
    signature_key_id, validate_backend_result_confined, validate_frontend_result_consumed_files,
    verify_plugin_signature, DynamicPluginManifest, FrontendScope, PluginEntrypointKind,
    PluginProcess, PluginRunner, PluginRuntimeError, PluginSignature, PluginStore, PluginTrust,
    WasiPlugin, WasiSandboxLimits, DEFAULT_PLUGIN_REQUEST_TIMEOUT, DEFAULT_WASI_FUEL,
    DEFAULT_WASI_MEMORY_LIMIT, MAX_PLUGIN_MESSAGE_BYTES, WASM_MODULE_HEADER,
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
    // macOS injects __CF_USER_TEXT_ENCODING into every process at startup
    // regardless of env_clear; it is a system locale marker, not caller
    // configuration, so it is allowed alongside the spawn allowlist.
    let allowed = [
        "SYSTEMROOT",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "__CF_USER_TEXT_ENCODING",
    ];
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
fn reports_a_plugin_that_exits_without_answering() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let error = process.request("close", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("closed its output")),
        "{error}"
    );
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

#[test]
fn retains_replaced_bundles_and_rolls_back_and_forward() {
    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();

    let mut first = manifest();
    first["version"] = serde_json::json!("0.1.0");
    let bundle_v1 = write_named_bundle(&root, "v1", &first);
    let installed = store.install(&bundle_v1, false).unwrap();
    let v1_digest = installed.fingerprint().unwrap();

    let mut second = manifest();
    second["version"] = serde_json::json!("0.2.0");
    let bundle_v2 = write_named_bundle(&root, "v2", &second);
    let installed = store.install(&bundle_v2, true).unwrap();
    assert_eq!(installed.manifest.version, "0.2.0");
    let v2_digest = installed.fingerprint().unwrap();
    assert_ne!(v1_digest, v2_digest);

    let history = store.history("fixture-plugin").unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].fingerprint.as_deref(), Some(v1_digest.as_str()));

    let rolled = store.rollback("fixture-plugin").unwrap();
    assert_eq!(rolled.manifest.version, "0.1.0");
    assert_eq!(
        bundle_fingerprint(&store.discover().unwrap()[0]).unwrap(),
        v1_digest
    );

    // The replaced bundle was retained, so a second rollback returns to it.
    let forward = store.rollback("fixture-plugin").unwrap();
    assert_eq!(forward.manifest.version, "0.2.0");
    assert_eq!(
        bundle_fingerprint(&store.discover().unwrap()[0]).unwrap(),
        v2_digest
    );

    // History is bounded and hidden from discovery.
    for index in 0..5 {
        let mut version = manifest();
        version["version"] = serde_json::json!(format!("1.0.{index}"));
        let bundle = write_named_bundle(&root, &format!("extra-{index}"), &version);
        store.install(&bundle, true).unwrap();
    }
    assert!(store.history("fixture-plugin").unwrap().len() <= 3);
    assert_eq!(store.discover().unwrap().len(), 1);

    // Removing the plugin also removes its history.
    store.remove("fixture-plugin").unwrap();
    assert!(store.history("fixture-plugin").unwrap().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trust_policy_pins_bundle_digests_and_refuses_unknown_plugins() {
    let root = temporary_root();
    let bundle = write_bundle(&root, &manifest());
    let store = PluginStore::open(root.join("plugins")).unwrap();
    assert!(store.trust_policy().is_empty());
    let installed = store.install(&bundle, false).unwrap();
    let digest = installed.fingerprint().unwrap();
    store.remove("fixture-plugin").unwrap();

    let policy = root.join("plugins").join(".trust.json");
    std::fs::write(
        &policy,
        format!(
            r#"{{"schema_version":1,"plugins":{{"fixture-plugin":{{"pinned":["{}"]}}}}}}"#,
            "0".repeat(64)
        ),
    )
    .unwrap();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::Unsupported(_)),
        "{error}"
    );
    assert!(error
        .to_string()
        .contains("does not match any pinned digest"));

    // Unlisted ids are refused while a policy exists.
    let mut other = manifest();
    other["id"] = serde_json::json!("other-plugin");
    let other = write_named_bundle(&root, "other", &other);
    let error = store.install(&other, false).unwrap_err();
    assert!(error.to_string().contains("not listed in the trust policy"));

    // The pinned digest is accepted, and verify_installed re-checks it.
    std::fs::write(
        &policy,
        format!(
            r#"{{"schema_version":1,"plugins":{{"fixture-plugin":{{"pinned":["{digest}"]}}}}}}"#
        ),
    )
    .unwrap();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    store.install(&bundle, false).unwrap();
    assert_eq!(store.verify_installed("fixture-plugin").unwrap(), digest);

    // Tampering after installation is detected by verify_installed.
    std::fs::write(store.root().join("fixture-plugin/bin/fixture"), b"tampered").unwrap();
    assert!(store.verify_installed("fixture-plugin").is_err());

    // Malformed policies are refused when the store is opened.
    std::fs::write(&policy, r#"{"schema_version":2,"plugins":{}}"#).unwrap();
    assert!(PluginStore::open(root.join("plugins")).is_err());
    std::fs::write(
        &policy,
        r#"{"schema_version":1,"plugins":{"x":{"pinned":["zz"]}}}"#,
    )
    .unwrap();
    assert!(PluginStore::open(root.join("plugins")).is_err());

    // A policy path that is not a regular file is refused, not followed.
    std::fs::remove_file(&policy).unwrap();
    std::fs::create_dir(&policy).unwrap();
    assert!(PluginStore::open(root.join("plugins")).is_err());

    std::fs::remove_dir_all(root).unwrap();
}

// Deterministic test key material: seeds are fixed bytes, never real secrets.
fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn key_id(key: &SigningKey) -> String {
    signature_key_id(&hex::encode(key.verifying_key().to_bytes())).unwrap()
}

fn signature_json(key: &SigningKey, bundle: &Path) -> serde_json::Value {
    let digest = bundle_signing_digest(bundle).unwrap();
    let payload = plugin_signature_payload(&digest).unwrap();
    let signature = key.sign(&payload);
    serde_json::json!({
        "algorithm": "ed25519",
        "key_id": key_id(key),
        "public_key": hex::encode(key.verifying_key().to_bytes()),
        "signature": hex::encode(signature.to_bytes()),
    })
}

/// Add a signature to the bundle manifest. The signing digest excludes the
/// signature field, so writing it back does not invalidate the signature.
fn sign_bundle(bundle: &Path, manifest: &mut serde_json::Value, key: &SigningKey) {
    manifest["signature"] = signature_json(key, bundle);
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
}

fn trusted_key_json(key: &SigningKey) -> serde_json::Value {
    serde_json::json!({
        "public_key": hex::encode(key.verifying_key().to_bytes()),
        "label": "deterministic test key",
    })
}

fn write_policy(store_root: &Path, policy: &serde_json::Value) {
    std::fs::write(
        store_root.join(".trust.json"),
        serde_json::to_vec_pretty(policy).unwrap(),
    )
    .unwrap();
}

#[test]
fn valid_signature_is_accepted_at_install_and_at_load() {
    let root = temporary_root();
    let key = signing_key(7);
    let mut manifest = manifest();
    let bundle = write_named_bundle(&root, "signed", &manifest);
    let unsigned_digest = bundle_signing_digest(&bundle).unwrap();
    sign_bundle(&bundle, &mut manifest, &key);
    assert_eq!(
        unsigned_digest,
        bundle_signing_digest(&bundle).unwrap(),
        "adding a signature must not change the digest it signs"
    );

    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) },
            "plugins": {}
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    assert!(store.trust_policy().require_signatures());
    assert!(store.trust_policy().trusted_key(&key_id(&key)).is_some());

    let installed = store.install(&bundle, false).unwrap();
    assert_eq!(installed.signing_digest().unwrap(), unsigned_digest);
    assert_eq!(store.discover().unwrap().len(), 1);
    assert_eq!(
        store.verify_installed("fixture-plugin").unwrap(),
        installed.fingerprint().unwrap()
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fixture_signing_mode_produces_an_installable_signature() {
    let root = temporary_root();
    let key = signing_key(7);
    let mut manifest = manifest();
    let bundle = write_bundle(&root, &manifest);
    let output = std::process::Command::new(fixture_executable())
        .args(["sign", bundle.to_str().unwrap(), &hex::encode([7u8; 32])])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let signed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        signed["signing_digest"].as_str().unwrap(),
        bundle_signing_digest(&bundle).unwrap()
    );
    manifest["signature"] = signed["signature"].clone();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    store.install(&bundle, false).unwrap();
    assert_eq!(store.discover().unwrap().len(), 1);

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn tampered_signed_bundle_is_rejected_at_install_and_at_load() {
    let root = temporary_root();
    let key = signing_key(7);
    let mut manifest = manifest();
    let bundle = write_named_bundle(&root, "signed", &manifest);
    sign_bundle(&bundle, &mut manifest, &key);

    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();

    // Tampering with any bundle byte changes the signing digest, so the
    // otherwise valid signature no longer verifies.
    let entrypoint = bundle.join("bin").join("fixture");
    let original = std::fs::read(&entrypoint).unwrap();
    std::fs::write(&entrypoint, b"tampered source").unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");
    std::fs::write(&entrypoint, &original).unwrap();

    store.install(&bundle, false).unwrap();
    std::fs::write(
        store.root().join("fixture-plugin/bin/fixture"),
        b"tampered install",
    )
    .unwrap();
    let error = store.discover().unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");

    // The manifest itself is covered by the signature too.
    store.install(&bundle, true).unwrap();
    let manifest_path = store.root().join("fixture-plugin/plugin.json");
    let mut installed_manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    installed_manifest["version"] = serde_json::json!("9.9.9");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&installed_manifest).unwrap(),
    )
    .unwrap();
    let error = store.discover().unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn signature_from_an_untrusted_key_is_rejected_even_when_the_digest_is_pinned() {
    let root = temporary_root();
    let trusted = signing_key(7);
    let attacker = signing_key(9);
    let mut manifest = manifest();
    let bundle = write_named_bundle(&root, "signed", &manifest);
    sign_bundle(&bundle, &mut manifest, &attacker);
    let digest = {
        let store = PluginStore::open(root.join("plugins")).unwrap();
        let installed = store.install(&bundle, false).unwrap();
        let digest = installed.fingerprint().unwrap();
        store.remove("fixture-plugin").unwrap();
        digest
    };

    let store_root = root.join("plugins");
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "trusted_keys": { key_id(&trusted): trusted_key_json(&trusted) },
            "plugins": { "fixture-plugin": { "pinned": [digest] } }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    // The digest matches exactly, but a digest is not a signature: the key is
    // not trusted, so installation is refused.
    let error = store.install(&bundle, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");
    assert!(error.to_string().contains("not listed in trusted_keys"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_signature_is_rejected_under_a_strict_policy_and_accepted_by_default() {
    let root = temporary_root();
    let key = signing_key(7);
    let bundle = write_bundle(&root, &manifest());

    // The documented permissive default still accepts unsigned bundles.
    let store = PluginStore::open(root.join("plugins")).unwrap();
    assert!(store.trust_policy().is_empty());
    store.install(&bundle, false).unwrap();
    store.remove("fixture-plugin").unwrap();

    let store_root = root.join("plugins");
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");
    assert!(error.to_string().contains("no signature"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trusted_keys_without_require_signatures_still_require_a_signature() {
    let root = temporary_root();
    let key = signing_key(7);
    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    assert!(!store.trust_policy().require_signatures());
    assert!(store.trust_policy().trusted_key(&key_id(&key)).is_some());

    // Listing a trusted key is a signature requirement on its own: an
    // operator who names trusted publishers does not silently accept unsigned
    // bundles.
    let unsigned = write_bundle(&root, &manifest());
    let error = store.install(&unsigned, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");
    assert!(error.to_string().contains("no signature"), "{error}");

    // A valid signature by the trusted key is accepted.
    let mut manifest = manifest();
    let signed = write_named_bundle(&root, "signed", &manifest);
    sign_bundle(&signed, &mut manifest, &key);
    store.install(&signed, false).unwrap();
    assert_eq!(store.discover().unwrap().len(), 1);

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn per_plugin_key_restriction_requires_a_signature_without_a_global_strict_policy() {
    let root = temporary_root();
    let key = signing_key(7);
    let bundle = write_bundle(&root, &manifest());
    let store_root = root.join("plugins");
    let store = PluginStore::open(store_root.clone()).unwrap();
    let digest = store
        .install(&bundle, false)
        .unwrap()
        .fingerprint()
        .unwrap();
    store.remove("fixture-plugin").unwrap();

    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) },
            "plugins": {
                "fixture-plugin": { "pinned": [digest], "keys": [key_id(&key)] }
            }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");
    assert!(error.to_string().contains("no signature"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_signatures_and_keys_are_rejected() {
    let root = temporary_root();
    let key = signing_key(7);
    type SignatureMutation = (&'static str, Box<dyn Fn(&mut serde_json::Value)>);
    let mutations: Vec<SignatureMutation> = vec![
        (
            "unsupported-algorithm",
            Box::new(|value| value["algorithm"] = serde_json::json!("rsa")),
        ),
        (
            "uppercase-key-id",
            Box::new(|value| value["key_id"] = serde_json::json!("A".repeat(64))),
        ),
        (
            "wrong-key-id",
            Box::new(|value| value["key_id"] = serde_json::json!("a".repeat(64))),
        ),
        (
            "short-public-key",
            Box::new(|value| value["public_key"] = serde_json::json!("ab".repeat(16))),
        ),
        (
            "non-hex-signature",
            Box::new(|value| value["signature"] = serde_json::json!("z".repeat(128))),
        ),
        (
            "unknown-field",
            Box::new(|value| value["extra"] = serde_json::json!(true)),
        ),
        (
            "zero-signature",
            Box::new(|value| value["signature"] = serde_json::json!("0".repeat(128))),
        ),
    ];
    for (name, mutate) in mutations {
        let mut manifest = manifest();
        let bundle = write_named_bundle(&root, name, &manifest);
        let mut signature = signature_json(&key, &bundle);
        mutate(&mut signature);
        manifest["signature"] = signature;
        std::fs::write(
            bundle.join("plugin.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let store = PluginStore::open(root.join("plugins")).unwrap();
        assert!(
            store.install(&bundle, false).is_err(),
            "signature mutation `{name}` was accepted"
        );
    }

    // A structurally valid signature by the wrong key does not verify.
    let mut manifest = manifest();
    let bundle = write_named_bundle(&root, "wrong-key", &manifest);
    let mut signature = signature_json(&signing_key(9), &bundle);
    signature["signature"] = signature_json(&key, &bundle)["signature"].clone();
    manifest["signature"] = signature;
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn signature_verification_is_independent_of_digest_equality() {
    let key = signing_key(7);
    let digest = "0".repeat(64);
    let other = "1".repeat(64);
    let payload = plugin_signature_payload(&digest).unwrap();
    let signature = key.sign(&payload);
    let record = PluginSignature {
        algorithm: "ed25519".to_string(),
        key_id: key_id(&key),
        public_key: hex::encode(key.verifying_key().to_bytes()),
        signature: hex::encode(signature.to_bytes()),
    };
    verify_plugin_signature(&record, &digest).unwrap();
    assert!(verify_plugin_signature(&record, &other).is_err());

    let other_key = signing_key(9);
    let foreign = PluginSignature {
        public_key: hex::encode(other_key.verifying_key().to_bytes()),
        key_id: key_id(&other_key),
        ..record
    };
    assert!(verify_plugin_signature(&foreign, &digest).is_err());
}

#[test]
fn discover_enforces_a_policy_added_after_installation() {
    let root = temporary_root();
    let key = signing_key(7);
    let bundle = write_bundle(&root, &manifest());
    let store_root = root.join("plugins");
    let store = PluginStore::open(store_root.clone()).unwrap();
    store.install(&bundle, false).unwrap();
    assert_eq!(store.discover().unwrap().len(), 1);

    write_policy(
        &store_root,
        &serde_json::json!({
            "schema_version": 1,
            "require_signatures": true,
            "trusted_keys": { key_id(&key): trusted_key_json(&key) }
        }),
    );
    let store = PluginStore::open(store_root).unwrap();
    // Loading is refused: the installed bundle is unsigned.
    let error = store.discover().unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Untrusted(_)), "{error}");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trust_policy_rejects_malformed_key_material() {
    let root = temporary_root();
    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    let key = signing_key(7);
    let public_key = hex::encode(key.verifying_key().to_bytes());
    let id = key_id(&key);

    fn policy_with_key(key_id: String, key: serde_json::Value) -> serde_json::Value {
        let mut trusted_keys = serde_json::Map::new();
        trusted_keys.insert(key_id, key);
        serde_json::json!({"schema_version": 1, "trusted_keys": trusted_keys})
    }

    let invalid_policies = vec![
        // require_signatures cannot be satisfied without keys.
        serde_json::json!({"schema_version": 1, "require_signatures": true}),
        // Key id must be the SHA-256 of the public key.
        policy_with_key(
            "a".repeat(64),
            serde_json::json!({"public_key": public_key}),
        ),
        // Non-hex public key.
        policy_with_key(
            id.clone(),
            serde_json::json!({"public_key": "z".repeat(64)}),
        ),
        // Unknown field inside a trusted key.
        policy_with_key(
            id.clone(),
            serde_json::json!({"public_key": public_key, "extra": true}),
        ),
        // Per-plugin key restriction must reference a trusted key.
        serde_json::json!({
            "schema_version": 1,
            "plugins": { "fixture-plugin": { "pinned": ["0".repeat(64)], "keys": ["b".repeat(64)] } }
        }),
        // require_signatures must be a boolean.
        serde_json::json!({"schema_version": 1, "require_signatures": "yes"}),
    ];
    for policy in invalid_policies {
        write_policy(&store_root, &policy);
        assert!(
            PluginStore::open(store_root.clone()).is_err(),
            "invalid policy was accepted: {policy}"
        );
    }

    // A valid key and plugin entry are accepted.
    let mut policy = policy_with_key(id.clone(), serde_json::json!({"public_key": public_key}));
    policy["plugins"] = serde_json::json!({
        "fixture-plugin": { "pinned": ["0".repeat(64)], "keys": [id] }
    });
    write_policy(&store_root, &policy);
    let store = PluginStore::open(store_root).unwrap();
    assert!(!store.trust_policy().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn trust_policy_symlinks_are_refused() {
    let root = temporary_root();
    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    let outside = root.join("outside.json");
    std::fs::write(&outside, r#"{"schema_version":1}"#).unwrap();
    std::os::unix::fs::symlink(&outside, store_root.join(".trust.json")).unwrap();
    assert!(PluginStore::open(store_root).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn trust_policy_junctions_are_refused() {
    use std::process::Command;

    let root = temporary_root();
    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("policy.json"), r#"{"schema_version":1}"#).unwrap();
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(store_root.join(".trust.json"))
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "could not create junction");
    assert!(PluginStore::open(store_root).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn dangling_trust_policy_link_fails_closed() {
    let root = temporary_root();
    let store_root = root.join("plugins");
    let _store = PluginStore::open(store_root.clone()).unwrap();
    let policy = store_root.join(".trust.json");

    #[cfg(unix)]
    let created = {
        let moved_away = root.join("moved-away.json");
        std::os::unix::fs::symlink(&moved_away, &policy).is_ok()
    };
    #[cfg(windows)]
    let created = {
        // A junction can be made without privileges; removing its target
        // leaves the policy path dangling, like a moved configuration file.
        let target = root.join("policy-target");
        std::fs::create_dir(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&policy)
            .arg(&target)
            .status()
            .unwrap();
        status.success() && std::fs::remove_dir(&target).is_ok()
    };

    if created {
        // A policy that exists but cannot be read is an error, never the
        // permissive default.
        let error = PluginStore::open(store_root.clone()).unwrap_err();
        assert!(
            matches!(error, PluginRuntimeError::InvalidManifest(_)),
            "{error}"
        );
        assert!(
            error.to_string().contains("must be a regular file"),
            "{error}"
        );

        // Removing the dangling entry restores the documented default.
        if cfg!(windows) {
            std::fs::remove_dir(&policy).unwrap();
        } else {
            std::fs::remove_file(&policy).unwrap();
        }
        assert!(PluginStore::open(store_root)
            .unwrap()
            .trust_policy()
            .is_empty());
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn version_history_junctions_are_refused_and_never_redirect_retention() {
    use std::process::Command;

    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let bundle = write_bundle(&root, &manifest());
    store.install(&bundle, false).unwrap();

    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let history_parent = store.root().join(".versions");
    std::fs::create_dir(&history_parent).unwrap();
    let junction = history_parent.join("fixture-plugin");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "could not create junction");

    let mut second = manifest();
    second["version"] = serde_json::json!("0.2.0");
    let bundle_v2 = write_named_bundle(&root, "v2", &second);
    let error = store.install(&bundle_v2, true).unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::InvalidManifest(_)),
        "{error}"
    );
    // The installed bundle is untouched and nothing was written outside.
    assert_eq!(store.discover().unwrap()[0].manifest.version, "0.1.0");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    let _ = std::fs::remove_dir(&junction);
    store.install(&bundle_v2, true).unwrap();
    assert_eq!(store.discover().unwrap()[0].manifest.version, "0.2.0");
    assert_eq!(store.history("fixture-plugin").unwrap().len(), 1);

    std::fs::remove_dir_all(root).unwrap();
}

fn source_file(path: &str, contents: &str) -> SourceFile {
    SourceFile {
        path: path.to_string(),
        contents: contents.to_string(),
    }
}

#[test]
fn scoped_frontend_echo_and_consumed_files_validate_against_sent_paths() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let scope = FrontendScope {
        component_id: Some("payments".to_string()),
        group_id: Some("payments-python".to_string()),
        language_id: Some("python".to_string()),
        semantic_profile: Some("python-3.11".to_string()),
    };
    let files = vec![
        source_file("src/a.py", "a = 1\n"),
        source_file("src/b.py", "b = 2\n"),
    ];
    let sent: Vec<String> = files.iter().map(|file| file.path.clone()).collect();

    // Without a scope the request keeps its exact legacy shape.
    assert_eq!(
        frontend_parse_params(&files, &FrontendScope::default()).unwrap(),
        serde_json::json!({"files": [
            {"path": "src/a.py", "contents": "a = 1\n"},
            {"path": "src/b.py", "contents": "b = 2\n"}
        ]})
    );

    let params = frontend_parse_params(&files, &scope).unwrap();
    assert_eq!(frontend_scope_from_params(Some(&params)).unwrap(), scope);
    let result = process.request("frontend.parse", Some(&params)).unwrap();
    assert_eq!(frontend_scope_from_result(&result).unwrap(), Some(scope));
    let report = validate_frontend_result_consumed_files(&sent, &result)
        .unwrap()
        .expect("a scoped fixture claims the files it consumed");
    assert!(report.is_complete());
    assert_eq!(report.consumed, sent);

    // A legacy unscoped plugin result carries no scope and no claim.
    let legacy = process
        .request(
            "frontend.parse",
            Some(&serde_json::json!({"files": [{"path": "src/a.py", "contents": "a = 1\n"}]})),
        )
        .unwrap();
    assert_eq!(frontend_scope_from_result(&legacy).unwrap(), None);
    assert!(
        validate_frontend_result_consumed_files(&["src/a.py".to_string()], &legacy)
            .unwrap()
            .is_none()
    );

    process.shutdown().unwrap();
}

#[test]
fn frontend_consumed_claim_on_an_unsent_file_is_rejected() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let files = vec![source_file("src/a.py", "UNIVERSAL_CLAIM_UNSENT\n")];
    let scope = FrontendScope {
        language_id: Some("python".to_string()),
        ..FrontendScope::default()
    };
    let params = frontend_parse_params(&files, &scope).unwrap();
    let result = process.request("frontend.parse", Some(&params)).unwrap();
    let error =
        validate_frontend_result_consumed_files(&["src/a.py".to_string()], &result).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("was not sent")),
        "{error}"
    );
    process.shutdown().unwrap();
}

#[test]
fn frontend_partial_consumption_is_reported_not_silently_complete() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    let files = vec![
        source_file("src/a.py", "UNIVERSAL_CONSUMED_PARTIAL\n"),
        source_file("src/b.py", "b = 2\n"),
    ];
    let params = frontend_parse_params(&files, &FrontendScope::default()).unwrap();
    let result = process.request("frontend.parse", Some(&params)).unwrap();
    let sent = vec!["src/a.py".to_string(), "src/b.py".to_string()];
    let report = validate_frontend_result_consumed_files(&sent, &result)
        .unwrap()
        .expect("the fixture claims consumed files");
    assert_eq!(report.consumed, vec!["src/a.py".to_string()]);
    assert_eq!(report.unconsumed, vec!["src/b.py".to_string()]);
    assert!(!report.is_complete());
    assert!(report.ensure_complete().is_err());
    process.shutdown().unwrap();
}

#[test]
fn confined_backend_output_is_validated_against_its_output_directory() {
    let mut process =
        PluginProcess::spawn(&fixture_executable(), DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();

    // Legacy dispatch: no output fields, files under the legacy `backend/`.
    let legacy_params = serde_json::json!({"ir": {"modules": []}, "target": "fixture-target"});
    assert!(backend_output_directory_from_params(Some(&legacy_params))
        .unwrap()
        .is_none());
    assert!(backend_output_id_from_params(Some(&legacy_params))
        .unwrap()
        .is_none());
    let legacy = process
        .request("backend.generate", Some(&legacy_params))
        .unwrap();
    let files = validate_backend_result_confined("backend", &legacy).unwrap();
    assert_eq!(files[0].relative_path, "fixture.txt");

    // Scoped dispatch: the file is generated under `out/rust` and re-rooted.
    let params = backend_generate_params(
        &serde_json::json!({"modules": []}),
        "fixture-target",
        Some("rust"),
        Some("out/rust"),
    )
    .unwrap();
    assert_eq!(
        backend_output_id_from_params(Some(&params))
            .unwrap()
            .as_deref(),
        Some("rust")
    );
    assert_eq!(
        backend_output_directory_from_params(Some(&params))
            .unwrap()
            .as_deref(),
        Some("out/rust")
    );
    let result = process.request("backend.generate", Some(&params)).unwrap();
    assert_eq!(result["output_id"], "rust");
    assert_eq!(result["output_directory"], "out/rust");
    let files = validate_backend_result_confined("out/rust", &result).unwrap();
    assert_eq!(files[0].relative_path, "fixture.txt");

    // A safe relative path outside the assigned output directory is rejected
    // by confinement even though plain path validation accepts it.
    let params = backend_generate_params(
        &serde_json::json!({}),
        "escape-output",
        Some("rust"),
        Some("out/rust"),
    )
    .unwrap();
    let result = process.request("backend.generate", Some(&params)).unwrap();
    let error = validate_backend_result_confined("out/rust", &result).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("outside its output directory")),
        "{error}"
    );

    // Case-colliding outputs inside the directory are rejected after
    // re-rooting.
    let params = backend_generate_params(
        &serde_json::json!({}),
        "collision-output",
        Some("rust"),
        Some("out/rust"),
    )
    .unwrap();
    let result = process.request("backend.generate", Some(&params)).unwrap();
    let error = validate_backend_result_confined("out/rust", &result).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Protocol(message) if message.contains("collide")),
        "{error}"
    );

    process.shutdown().unwrap();
}

#[test]
fn scoped_protocol_params_reject_malformed_fields() {
    assert_eq!(
        frontend_scope_from_params(None).unwrap(),
        FrontendScope::default()
    );
    assert!(frontend_scope_from_params(Some(&serde_json::json!({"component_id": 3}))).is_err());
    assert!(
        frontend_scope_from_params(Some(&serde_json::json!({"language_id": "has space"}))).is_err()
    );
    assert!(
        frontend_scope_from_params(Some(&serde_json::json!({"scope": {"unknown": "x"}}))).is_err()
    );
    assert!(backend_output_directory_from_params(Some(
        &serde_json::json!({"output_directory": "../outside"})
    ))
    .is_err());
    assert!(backend_output_id_from_params(Some(&serde_json::json!({"output_id": ""}))).is_err());
    assert!(validate_backend_result_confined(
        "backend",
        &serde_json::json!({"files": "not-an-array"})
    )
    .is_err());
    assert!(frontend_parse_params(
        &[source_file("src/a.py", "x")],
        &FrontendScope {
            component_id: Some("a/b".to_string()),
            ..FrontendScope::default()
        }
    )
    .is_err());
}

// ---- WASI sandbox ----

/// Source of a minimal WASI plugin. The test harness compiles it with plain
/// `rustc --target wasm32-wasip1`, so it may only use the standard library.
const WASI_FIXTURE_SOURCE: &str = r####"
use std::io::{BufRead, Write};

fn escape(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                escaped.push_str(&format!("\\u{:04x}", control as u32))
            }
            other => escaped.push(other),
        }
    }
    escaped
}

fn field(line: &str, name: &str) -> String {
    let marker = format!("\"{name}\":");
    let Some(start) = line.find(&marker) else {
        return String::new();
    };
    let rest = &line[start + marker.len()..];
    if let Some(rest) = rest.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("").to_string();
    }
    rest.chars()
        .take_while(|character| character.is_ascii_digit())
        .collect()
}

fn string_array(values: impl Iterator<Item = String>) -> String {
    values
        .map(|value| format!("\"{}\"", escape(&value)))
        .collect::<Vec<_>>()
        .join(",")
}

fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let id = field(&line, "id");
        let method = field(&line, "method");
        let response = match method.as_str() {
            "manifest" => format!(
                r#"{{"id":{id},"result":{{"schema_version":1,"id":"wasi-fixture-plugin","protocol_version":1}}}}"#
            ),
            "probe" => {
                let inside = std::fs::read_to_string("inside.txt").unwrap_or_default();
                let outside_relative = std::fs::read_to_string("../outside.txt").is_err();
                let outside_dotdot = std::fs::read_to_string("../../../../outside.txt").is_err();
                let write_denied = std::fs::write("written.txt", b"x").is_err();
                let listing = std::fs::read_dir("/")
                    .map(|entries| {
                        entries
                            .filter_map(|entry| entry.ok())
                            .map(|entry| entry.file_name().to_string_lossy().to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let spawn_error = match std::process::Command::new("cmd").spawn() {
                    Ok(_) => "spawned".to_string(),
                    Err(error) => error.to_string(),
                };
                let environment = std::env::vars().map(|(key, _)| key).collect::<Vec<_>>();
                let arguments = std::env::args().collect::<Vec<_>>();
                format!(
                    r#"{{"id":{id},"result":{{"inside":"{}","outside_relative":{},"outside_dotdot":{},"write_denied":{},"listing":[{}],"spawn_error":"{}","environment":[{}],"arguments":[{}]}}}}"#,
                    escape(&inside),
                    outside_relative,
                    outside_dotdot,
                    write_denied,
                    string_array(listing.into_iter()),
                    escape(&spawn_error),
                    string_array(environment.into_iter()),
                    string_array(arguments.into_iter()),
                )
            }
            "stress-memory" => {
                let mut blocks: Vec<Vec<u8>> = Vec::new();
                loop {
                    blocks.push(vec![0u8; 1024 * 1024]);
                }
            }
            "stress-cpu" => {
                let mut counter: u64 = 0;
                loop {
                    counter = counter.wrapping_add(1);
                    std::hint::black_box(counter);
                }
            }
            other => format!(
                r#"{{"id":{id},"error":{{"kind":"unsupported","message":"unknown method `{}`"}}}}"#,
                escape(other)
            ),
        };
        let _ = writeln!(stdout, "{response}");
        let _ = stdout.flush();
    }
}
"####;

/// True when the optional `wasm32-wasip1` standard library is installed.
fn wasi_target_installed() -> bool {
    let Ok(output) = std::process::Command::new("rustc")
        .args(["--print", "target-libdir", "--target", "wasm32-wasip1"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let libdir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Path::new(&libdir).is_dir()
}

/// Compile the embedded WASI fixture with plain rustc. Returns `None` when the
/// optional target is not installed, keeping the suite green on hosts without
/// it; install it with `rustup target add wasm32-wasip1`.
fn compile_wasi_fixture(root: &Path) -> Option<PathBuf> {
    if !wasi_target_installed() {
        return None;
    }
    let source = root.join("wasi_fixture.rs");
    std::fs::write(&source, WASI_FIXTURE_SOURCE).unwrap();
    let wasm = root.join("wasi_fixture.wasm");
    let status = std::process::Command::new("rustc")
        .args([
            "--target",
            "wasm32-wasip1",
            "--edition",
            "2021",
            "-O",
            "-C",
            "panic=abort",
        ])
        .arg(&source)
        .arg("-o")
        .arg(&wasm)
        .status()
        .unwrap();
    assert!(status.success(), "could not compile the WASI fixture");
    Some(wasm)
}

fn write_wasi_bundle(root: &Path, wasm: &Path) -> PathBuf {
    let bundle = root.join("wasi-bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    let mut manifest = manifest();
    manifest["id"] = serde_json::json!("wasi-fixture-plugin");
    manifest["entrypoint"] = serde_json::json!("plugin.wasm");
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::copy(wasm, bundle.join("plugin.wasm")).unwrap();
    std::fs::write(bundle.join("inside.txt"), "bundle-visible").unwrap();
    bundle
}

#[test]
fn classifies_bundle_shapes_and_validates_sandbox_limits() {
    assert_eq!(
        classify_entrypoint("bin/fixture"),
        PluginEntrypointKind::Native
    );
    assert_eq!(
        classify_entrypoint("plugin.wasm"),
        PluginEntrypointKind::Wasi
    );
    assert_eq!(
        classify_entrypoint("bin/PLUGIN.WASM"),
        PluginEntrypointKind::Wasi
    );
    assert_eq!(
        classify_entrypoint("plugin.wasm.txt"),
        PluginEntrypointKind::Native
    );
    assert!(!PluginEntrypointKind::Native.is_wasi());
    assert!(PluginEntrypointKind::Wasi.is_wasi());

    let limits = WasiSandboxLimits::default();
    assert_eq!(limits.timeout, DEFAULT_PLUGIN_REQUEST_TIMEOUT);
    assert_eq!(limits.memory_bytes, DEFAULT_WASI_MEMORY_LIMIT);
    assert_eq!(limits.fuel, DEFAULT_WASI_FUEL);
    limits.validate().unwrap();
    // Zero limits would silently disable enforcement.
    assert!(WasiSandboxLimits {
        memory_bytes: 0,
        ..limits.clone()
    }
    .validate()
    .is_err());
    assert!(WasiSandboxLimits {
        fuel: 0,
        ..limits.clone()
    }
    .validate()
    .is_err());
    assert!(WasiSandboxLimits {
        timeout: Duration::ZERO,
        ..limits
    }
    .validate()
    .is_err());

    assert!(!PluginTrust::TrustedUnsandboxed.is_sandboxed());
    assert_eq!(
        PluginTrust::TrustedUnsandboxed.label(),
        "TRUSTED/UNSANDBOXED"
    );
    assert!(PluginTrust::Sandboxed.is_sandboxed());
    assert_eq!(PluginTrust::Sandboxed.label(), "SANDBOXED (WASI)");
}

#[test]
fn install_and_discovery_recognize_both_bundle_shapes() {
    let root = temporary_root();
    let store = PluginStore::open(root.join("plugins")).unwrap();

    // A `.wasm` entrypoint is the WASI shape. The empty module is enough for
    // install/discovery, which validate the module header only.
    let mut wasi = manifest();
    wasi["id"] = serde_json::json!("wasi-shape");
    wasi["entrypoint"] = serde_json::json!("plugin.wasm");
    let bundle = root.join("wasi-shape");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&wasi).unwrap(),
    )
    .unwrap();
    std::fs::write(bundle.join("plugin.wasm"), WASM_MODULE_HEADER).unwrap();
    let installed = store.install(&bundle, false).unwrap();
    assert_eq!(installed.entrypoint_kind(), PluginEntrypointKind::Wasi);

    // A native executable merely named `.wasm` is refused at install.
    let mut mislabeled = manifest();
    mislabeled["id"] = serde_json::json!("mislabeled");
    mislabeled["entrypoint"] = serde_json::json!("plugin.wasm");
    let bundle = root.join("mislabeled");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&mislabeled).unwrap(),
    )
    .unwrap();
    std::fs::copy(fixture_executable(), bundle.join("plugin.wasm")).unwrap();
    let error = store.install(&bundle, false).unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::InvalidManifest(_)),
        "{error}"
    );

    // The native shape still installs and is never reported as sandboxed.
    let bundle = write_named_bundle(&root, "native-shape", &manifest());
    let installed = store.install(&bundle, false).unwrap();
    assert_eq!(installed.entrypoint_kind(), PluginEntrypointKind::Native);
    let mut runner = PluginRunner::open(&installed, DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    assert_eq!(runner.trust(), PluginTrust::TrustedUnsandboxed);
    assert_eq!(
        runner.request("manifest", None).unwrap()["id"],
        "fixture-plugin"
    );
    runner.shutdown().unwrap();

    let discovered = store.discover().unwrap();
    assert_eq!(discovered.len(), 2);
    assert_eq!(
        discovered
            .iter()
            .find(|plugin| plugin.manifest.id == "wasi-shape")
            .unwrap()
            .entrypoint_kind(),
        PluginEntrypointKind::Wasi
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_loader_validates_bundle_membership_exports_and_limits() {
    let root = temporary_root();
    let bundle = root.join("bundle");
    std::fs::create_dir_all(&bundle).unwrap();

    // The module must live inside the bundle it will be hosted with.
    let outside = root.join("outside.wasm");
    std::fs::write(&outside, WASM_MODULE_HEADER).unwrap();
    let error = WasiPlugin::load(&outside, &bundle, WasiSandboxLimits::default()).unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::InvalidManifest(_)),
        "{error}"
    );

    // A valid module without a `_start` command export is not a plugin.
    let empty = bundle.join("empty.wasm");
    std::fs::write(&empty, WASM_MODULE_HEADER).unwrap();
    let error = WasiPlugin::load(&empty, &bundle, WasiSandboxLimits::default()).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Sandbox(message) if message.contains("_start")),
        "{error}"
    );

    // Zero limits are refused instead of disabling enforcement.
    let spin = bundle.join("spin.wat");
    std::fs::write(&spin, r#"(module (func (export "_start")))"#).unwrap();
    let error = WasiPlugin::load(
        &spin,
        &bundle,
        WasiSandboxLimits {
            fuel: 0,
            ..WasiSandboxLimits::default()
        },
    )
    .unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Sandbox(_)), "{error}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_sandbox_enforces_fuel_memory_and_wall_clock_limits() {
    let root = temporary_root();
    let bundle = root.join("limits");
    std::fs::create_dir_all(&bundle).unwrap();
    let spin = bundle.join("spin.wat");
    std::fs::write(
        &spin,
        r#"(module (func (export "_start") (local $i i64)
             (loop $spin
               (local.set $i (i64.add (local.get $i) (i64.const 1)))
               (br $spin))))"#,
    )
    .unwrap();

    // Wall-clock timeout interrupts the guest through the epoch watchdog.
    let mut plugin = WasiPlugin::load(
        &spin,
        &bundle,
        WasiSandboxLimits {
            timeout: Duration::from_millis(250),
            ..WasiSandboxLimits::default()
        },
    )
    .unwrap();
    let started = Instant::now();
    let error = plugin.request("probe", None).unwrap_err();
    assert!(matches!(error, PluginRuntimeError::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));

    // Fuel bounds CPU deterministically even with a generous timeout.
    let mut plugin = WasiPlugin::load(
        &spin,
        &bundle,
        WasiSandboxLimits {
            fuel: 100_000,
            timeout: Duration::from_secs(30),
            ..WasiSandboxLimits::default()
        },
    )
    .unwrap();
    let error = plugin.request("probe", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Sandbox(message) if message.contains("fuel")),
        "{error}"
    );

    // Memory growth is capped by the store limiter.
    let grow = bundle.join("grow.wat");
    std::fs::write(
        &grow,
        r#"(module (memory 1) (func (export "_start")
             (loop $spin (drop (memory.grow (i32.const 16))) (br $spin))))"#,
    )
    .unwrap();
    let mut plugin = WasiPlugin::load(
        &grow,
        &bundle,
        WasiSandboxLimits {
            memory_bytes: 2 * 1024 * 1024,
            ..WasiSandboxLimits::default()
        },
    )
    .unwrap();
    let error = plugin.request("probe", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Sandbox(message) if message.contains("memory limit")),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_sandbox_exposes_no_process_spawning_or_foreign_host_functions() {
    let root = temporary_root();
    let bundle = root.join("imports");
    std::fs::create_dir_all(&bundle).unwrap();
    // WASI p1 has no process-spawning function; a module that imports one
    // cannot even be instantiated.
    let spawn = bundle.join("spawn.wat");
    std::fs::write(
        &spawn,
        r#"(module
             (import "wasi_snapshot_preview1" "proc_spawn" (func (param i32) (result i32)))
             (func (export "_start")))"#,
    )
    .unwrap();
    let mut plugin = WasiPlugin::load(&spawn, &bundle, WasiSandboxLimits::default()).unwrap();
    let error = plugin.request("probe", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Sandbox(message)
            if message.contains("could not instantiate") && message.contains("proc_spawn")),
        "{error}"
    );

    // Only WASI is linked: an arbitrary host import is not available either.
    let foreign = bundle.join("foreign.wat");
    std::fs::write(
        &foreign,
        r#"(module
             (import "env" "run_command" (func (param i32) (result i32)))
             (func (export "_start")))"#,
    )
    .unwrap();
    let mut plugin = WasiPlugin::load(&foreign, &bundle, WasiSandboxLimits::default()).unwrap();
    let error = plugin.request("probe", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Sandbox(message)
            if message.contains("could not instantiate") && message.contains("run_command")),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_plugin_runs_under_wasmtime_and_speaks_the_bounded_protocol() {
    let root = temporary_root();
    let Some(wasm) = compile_wasi_fixture(&root) else {
        eprintln!(
            "skipping: run `rustup target add wasm32-wasip1` to run the WASI execution tests"
        );
        return;
    };
    let bundle = write_wasi_bundle(&root, &wasm);
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let installed = store.install(&bundle, false).unwrap();
    assert_eq!(installed.entrypoint_kind(), PluginEntrypointKind::Wasi);

    let mut runner = PluginRunner::open(&installed, DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();
    assert_eq!(runner.trust(), PluginTrust::Sandboxed);
    assert!(runner.trust().is_sandboxed());

    let manifest = runner.request("manifest", None).unwrap();
    assert_eq!(manifest["id"], "wasi-fixture-plugin");
    assert_eq!(manifest["protocol_version"], 1);

    // Unknown methods produce the same plugin-reported error shape as native.
    let error = runner.request("unknown-method", None).unwrap_err();
    assert!(
        matches!(&error, PluginRuntimeError::Plugin { kind, .. } if kind == "unsupported"),
        "{error}"
    );
    // A plugin-reported error does not poison the sandbox.
    assert_eq!(
        runner.request("manifest", None).unwrap()["id"],
        "wasi-fixture-plugin"
    );

    // Oversized requests are refused before entering the sandbox.
    let params = serde_json::json!({"padding": "x".repeat(MAX_PLUGIN_MESSAGE_BYTES)});
    let error = runner.request("manifest", Some(&params)).unwrap_err();
    assert!(
        matches!(error, PluginRuntimeError::Unsupported(_)),
        "{error}"
    );

    runner.shutdown().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_plugin_is_confined_to_its_bundle_cannot_spawn_and_has_no_environment() {
    let root = temporary_root();
    let Some(wasm) = compile_wasi_fixture(&root) else {
        eprintln!(
            "skipping: run `rustup target add wasm32-wasip1` to run the WASI execution tests"
        );
        return;
    };
    let bundle = write_wasi_bundle(&root, &wasm);
    // A secret next to the bundle: only reachable if the preopen could escape.
    std::fs::write(root.join("outside.txt"), "host-secret").unwrap();
    let store = PluginStore::open(root.join("plugins")).unwrap();
    let installed = store.install(&bundle, false).unwrap();
    let mut runner = PluginRunner::open(&installed, DEFAULT_PLUGIN_REQUEST_TIMEOUT).unwrap();

    let probe = runner.request("probe", None).unwrap();
    assert_eq!(probe["inside"], "bundle-visible");
    assert_eq!(probe["outside_relative"], true, "{probe}");
    assert_eq!(probe["outside_dotdot"], true, "{probe}");
    assert_eq!(probe["write_denied"], true, "{probe}");

    let listing = probe["listing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert!(listing.contains(&"inside.txt".to_string()), "{listing:?}");
    assert!(!listing.contains(&"outside.txt".to_string()), "{listing:?}");

    assert_ne!(probe["spawn_error"], "spawned", "{probe}");
    assert!(
        probe["environment"].as_array().unwrap().is_empty(),
        "{probe}"
    );
    assert!(probe["arguments"].as_array().unwrap().is_empty(), "{probe}");

    runner.shutdown().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
