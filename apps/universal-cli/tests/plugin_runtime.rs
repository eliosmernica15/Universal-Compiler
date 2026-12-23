use std::path::{Path, PathBuf};
use std::process::Command;

fn temporary_root() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-plugin-cli-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

fn fixture_executable() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let profile = current.parent()?.parent()?;
    for name in ["universal-plugin-fixture.exe", "universal-plugin-fixture"] {
        let candidate = profile.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn state_environment(root: &Path) -> (&'static str, PathBuf) {
    if cfg!(windows) {
        ("LOCALAPPDATA", root.join("state"))
    } else {
        ("XDG_STATE_HOME", root.join("state"))
    }
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn copy_fixture(source: &str, destination: &Path) {
    std::fs::copy(fixture_path(source), destination).unwrap();
}

fn write_bundle(root: &Path, fixture: &Path, id: &str, kind: &str) -> PathBuf {
    let bundle = root.join(format!("bundle-{id}"));
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    let mut manifest = serde_json::json!({
        "schema_version": 1,
        "id": id,
        "version": "0.1.0",
        "api_version": 1,
        "kind": kind,
        "license": "MIT",
        "entrypoint": "bin/fixture",
        "capabilities": ["fixture"],
        "permissions": {"filesystem": "none"}
    });
    if kind == "language_frontend" {
        manifest["source"] = serde_json::json!("fixture-source");
    } else if kind == "dependency_mapper" {
        manifest["source"] = serde_json::json!("npm");
        manifest["target"] = serde_json::json!("pip");
    } else if kind == "validator" {
        // Validators have no source/target dimension.
    } else {
        manifest["target"] = serde_json::json!("fixture-target");
    }
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let executable = bundle.join("bin").join("fixture");
    std::fs::copy(fixture, &executable).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bundle
}

fn run(root: &Path, state_name: &str, state_root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .current_dir(root)
        .env(state_name, state_root)
        .output()
        .unwrap()
}

#[test]
fn installs_lists_runs_and_removes_a_dynamic_plugin() {
    let Some(fixture) = fixture_executable() else {
        eprintln!("skipping: the plugin fixture binary has not been built in this profile");
        return;
    };
    let root = temporary_root();
    let (state_name, state_root) = state_environment(&root);
    let bundle = write_bundle(&root, &fixture, "fixture-plugin", "target_backend");
    let bundle = bundle.to_str().unwrap();

    let installed = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "install", bundle, "--json"],
    );
    assert!(
        installed.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let installed: serde_json::Value = serde_json::from_slice(&installed.stdout).unwrap();
    assert_eq!(installed["plugin"]["id"], "fixture-plugin");

    let listed = run(&root, state_name, &state_root, &["plugins", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(listed["dynamic_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|plugin| plugin["id"] == "fixture-plugin"));

    let info = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "info", "fixture-plugin", "--json"],
    );
    assert!(info.status.success());
    let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info["plugin"]["status"], "installed-dynamic");

    let conformance = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "conformance", "fixture-plugin", "--json"],
    );
    assert!(
        conformance.status.success(),
        "conformance failed: {}",
        String::from_utf8_lossy(&conformance.stderr)
    );
    let conformance: serde_json::Value = serde_json::from_slice(&conformance.stdout).unwrap();
    assert_eq!(conformance["status"], "conformance-passed");

    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface PluginInput { id: string; }\n",
    )
    .unwrap();
    let spec = root.join("plugin.toml");
    std::fs::write(
        &spec,
        "schema_version = 1\n\n[project]\nname = \"plugin-conversion\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"python\"\nframework = \"plugin:fixture-plugin\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let plugin_output = root.join("plugin-output");
    let converted = run(
        &root,
        state_name,
        &state_root,
        &[
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            plugin_output.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        converted.status.success(),
        "plugin conversion failed: {}",
        String::from_utf8_lossy(&converted.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(plugin_output.join("backend/fixture.txt")).unwrap(),
        "generated by fixture\n"
    );

    let frontend_bundle = write_bundle(&root, &fixture, "fixture-frontend", "language_frontend");
    let installed_frontend = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "install",
            frontend_bundle.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        installed_frontend.status.success(),
        "frontend install failed: {}",
        String::from_utf8_lossy(&installed_frontend.stderr)
    );
    let fixture_source = root.join("fixture-source");
    std::fs::create_dir(&fixture_source).unwrap();
    copy_fixture(
        "plugin_frontend/input.fixture",
        &fixture_source.join("input.fixture"),
    );
    let module_spec = root.join("module.toml");
    std::fs::write(
        &module_spec,
        "schema_version = 1\n\n[project]\nname = \"frontend-plugin\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let frontend_output = root.join("frontend-output");
    let converted = run(
        &root,
        state_name,
        &state_root,
        &[
            "convert",
            fixture_source.to_str().unwrap(),
            "--spec",
            module_spec.to_str().unwrap(),
            "--output",
            frontend_output.to_str().unwrap(),
            "--frontend-plugin",
            "fixture-frontend",
            "--json",
        ],
    );
    assert!(
        converted.status.success(),
        "frontend plugin conversion failed: {}",
        String::from_utf8_lossy(&converted.stderr)
    );
    let generated = std::fs::read_to_string(frontend_output.join("backend/input.rs")).unwrap();
    assert!(generated.contains("pub struct FixtureModel"), "{generated}");

    let resolver_bundle = write_bundle(&root, &fixture, "fixture-resolver", "dependency_mapper");
    let installed_resolver = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "install",
            resolver_bundle.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        installed_resolver.status.success(),
        "resolver install failed: {}",
        String::from_utf8_lossy(&installed_resolver.stderr)
    );
    let resolver_source = root.join("resolver-source");
    std::fs::create_dir(&resolver_source).unwrap();
    copy_fixture(
        "plugin_resolver/valid/models.ts",
        &resolver_source.join("models.ts"),
    );
    copy_fixture(
        "plugin_resolver/valid/package.json",
        &resolver_source.join("package.json"),
    );
    let resolver_spec = root.join("resolver.toml");
    std::fs::write(
        &resolver_spec,
        "schema_version = 1\n\n[project]\nname = \"resolver-conversion\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"python\"\nframework = \"dataclasses\"\nplatform = \"server\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let planned = run(
        &root,
        state_name,
        &state_root,
        &[
            "plan",
            resolver_source.to_str().unwrap(),
            "--spec",
            resolver_spec.to_str().unwrap(),
            "--output",
            root.join("planned-output").to_str().unwrap(),
            "--dependency-plugin",
            "fixture-resolver",
            "--json",
        ],
    );
    assert!(
        planned.status.success(),
        "resolver plan failed: {}",
        String::from_utf8_lossy(&planned.stderr)
    );
    let planned: serde_json::Value = serde_json::from_slice(&planned.stdout).unwrap();
    let planned_express = planned["plan"]["dependency_mappings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mapping| mapping["source"] == "express")
        .unwrap();
    assert_eq!(planned_express["target"], "fixture-express-pip");
    assert!(planned["plan"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == "dependency-mapping-conflict"));

    let resolver_output = root.join("resolver-output");
    let resolved = run(
        &root,
        state_name,
        &state_root,
        &[
            "convert",
            resolver_source.to_str().unwrap(),
            "--spec",
            resolver_spec.to_str().unwrap(),
            "--output",
            resolver_output.to_str().unwrap(),
            "--dependency-plugin",
            "fixture-resolver",
            "--json",
        ],
    );
    assert!(
        resolved.status.success(),
        "resolver conversion failed: {}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    let resolved: serde_json::Value = serde_json::from_slice(&resolved.stdout).unwrap();
    assert_eq!(
        resolved["data"]["dependency_resolver"],
        "fixture-resolver@0.1.0"
    );
    let mappings = resolved["data"]["dependency_mappings"].as_array().unwrap();
    let express = mappings
        .iter()
        .find(|mapping| mapping["source"] == "express")
        .unwrap();
    assert_eq!(express["target"], "fixture-express-pip");
    assert_eq!(express["status"], "compatible");
    let report = std::fs::read_to_string(resolver_output.join("universal-report.md")).unwrap();
    assert!(report.contains("## Dependency mapping"), "{report}");
    assert!(report.contains("fixture-express-pip"), "{report}");

    copy_fixture(
        "plugin_resolver/malformed/package.json",
        &resolver_source.join("package.json"),
    );
    let rejected_output = root.join("resolver-rejected");
    let rejected = run(
        &root,
        state_name,
        &state_root,
        &[
            "convert",
            resolver_source.to_str().unwrap(),
            "--spec",
            resolver_spec.to_str().unwrap(),
            "--output",
            rejected_output.to_str().unwrap(),
            "--dependency-plugin",
            "fixture-resolver",
            "--json",
        ],
    );
    assert_eq!(rejected.status.code(), Some(3));
    assert!(!rejected_output.exists());

    let validator_bundle = write_bundle(&root, &fixture, "fixture-validator", "validator");
    let installed_validator = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "install",
            validator_bundle.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        installed_validator.status.success(),
        "validator install failed: {}",
        String::from_utf8_lossy(&installed_validator.stderr)
    );
    let validator_source = root.join("validator-source");
    std::fs::create_dir(&validator_source).unwrap();
    let validator_spec = root.join("validator.toml");
    std::fs::write(
        &validator_spec,
        "schema_version = 1\n\n[project]\nname = \"validator-conversion\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"python\"\nframework = \"dataclasses\"\nplatform = \"server\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let convert_with_validator = |output: &Path, fixture: &str| {
        copy_fixture(
            &format!("plugin_validator/{fixture}.ts"),
            &validator_source.join("models.ts"),
        );
        run(
            &root,
            state_name,
            &state_root,
            &[
                "convert",
                validator_source.to_str().unwrap(),
                "--spec",
                validator_spec.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
                "--validator-plugin",
                "fixture-validator",
                "--json",
            ],
        )
    };

    let valid_output = root.join("validator-valid");
    let valid = convert_with_validator(&valid_output, "plain");
    assert!(
        valid.status.success(),
        "validator conversion failed: {}",
        String::from_utf8_lossy(&valid.stderr)
    );
    let valid: serde_json::Value = serde_json::from_slice(&valid.stdout).unwrap();
    assert_eq!(valid["data"]["validator"], "fixture-validator@0.1.0");
    assert_eq!(valid["data"]["validation_status"], "passed");

    let warned_output = root.join("validator-warned");
    let warned = convert_with_validator(&warned_output, "warn");
    assert!(
        warned.status.success(),
        "warning validator conversion failed: {}",
        String::from_utf8_lossy(&warned.stderr)
    );
    let warned: serde_json::Value = serde_json::from_slice(&warned.stdout).unwrap();
    assert!(warned["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == "fixture-warning"));

    let invalid_output = root.join("validator-invalid");
    let invalid = convert_with_validator(&invalid_output, "invalid");
    assert_eq!(invalid.status.code(), Some(3));
    assert!(!invalid_output.exists());

    let malformed_output = root.join("validator-malformed");
    let malformed = convert_with_validator(&malformed_output, "malformed");
    assert_eq!(malformed.status.code(), Some(3));
    assert!(!malformed_output.exists());

    let downgraded_output = root.join("validator-downgraded");
    let downgraded = convert_with_validator(&downgraded_output, "downgrade");
    assert_eq!(downgraded.status.code(), Some(3));
    assert!(!downgraded_output.exists());

    let escaped_output = root.join("validator-escaped");
    let escaped = convert_with_validator(&escaped_output, "escape");
    assert_eq!(escaped.status.code(), Some(7));
    assert!(!escaped_output.exists());

    let duplicate = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "install", bundle, "--json"],
    );
    assert_eq!(duplicate.status.code(), Some(7));

    let unconfirmed = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "remove", "fixture-plugin", "--json"],
    );
    assert_eq!(unconfirmed.status.code(), Some(2));

    let removed = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "remove",
            "fixture-plugin",
            "--allow-destructive",
            "--confirm",
            "UNIVERSAL-PLUGIN-REMOVE-CONFIRMED",
            "--json",
        ],
    );
    assert!(
        removed.status.success(),
        "remove failed: {}",
        String::from_utf8_lossy(&removed.stderr)
    );

    let listed = run(&root, state_name, &state_root, &["plugins", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(listed["dynamic_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|plugin| plugin["id"] == "fixture-frontend"));
    assert!(!listed["dynamic_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|plugin| plugin["id"] == "fixture-plugin"));

    std::fs::remove_dir_all(root).unwrap();
}

fn install(root: &Path, state_name: &str, state_root: &Path, fixture: &Path, id: &str, kind: &str) {
    let bundle = write_bundle(root, fixture, id, kind);
    let installed = run(
        root,
        state_name,
        state_root,
        &["plugins", "install", bundle.to_str().unwrap(), "--json"],
    );
    assert!(
        installed.status.success(),
        "install {id} failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
}

#[test]
fn replacing_a_plugin_retains_the_previous_bundle_for_rollback() {
    let Some(fixture) = fixture_executable() else {
        eprintln!("skipping: the plugin fixture binary has not been built in this profile");
        return;
    };
    let root = temporary_root();
    let (state_name, state_root) = state_environment(&root);

    let bundle = write_bundle(&root, &fixture, "fixture-plugin", "target_backend");
    let installed = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "install", bundle.to_str().unwrap(), "--json"],
    );
    assert!(
        installed.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );

    let bundle_v2 = write_bundle(&root, &fixture, "fixture-plugin", "target_backend");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(bundle_v2.join("plugin.json")).unwrap()).unwrap();
    manifest["version"] = serde_json::json!("0.2.0");
    std::fs::write(
        bundle_v2.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let replaced = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "install",
            bundle_v2.to_str().unwrap(),
            "--allow-destructive",
            "--confirm",
            "UNIVERSAL-PLUGIN-REPLACE-CONFIRMED",
            "--json",
        ],
    );
    assert!(
        replaced.status.success(),
        "replace failed: {}",
        String::from_utf8_lossy(&replaced.stderr)
    );

    let info = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "info", "fixture-plugin", "--json"],
    );
    assert!(info.status.success());
    let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info["plugin"]["version"], "0.2.0");

    // The previous bundle is retained in the hidden version history.
    let history = state_root
        .join("universal")
        .join("plugins-v1")
        .join(".versions")
        .join("fixture-plugin");
    assert!(history.is_dir(), "{}", history.display());
    assert_eq!(std::fs::read_dir(&history).unwrap().count(), 1);

    // Rollback is destructive and needs the exact typed confirmation.
    let unconfirmed = run(
        &root,
        state_name,
        &state_root,
        &["plugins", "rollback", "fixture-plugin", "--json"],
    );
    assert_eq!(unconfirmed.status.code(), Some(2));

    let rolled = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "rollback",
            "fixture-plugin",
            "--allow-destructive",
            "--confirm",
            "UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED",
            "--json",
        ],
    );
    assert!(
        rolled.status.success(),
        "rollback failed: {}",
        String::from_utf8_lossy(&rolled.stderr)
    );
    let rolled: serde_json::Value = serde_json::from_slice(&rolled.stdout).unwrap();
    assert_eq!(rolled["status"], "rolled-back");
    assert_eq!(rolled["plugin"]["version"], "0.1.0");

    // The bundle we rolled back from was retained too: a second rollback is an undo.
    let forward = run(
        &root,
        state_name,
        &state_root,
        &[
            "plugins",
            "rollback",
            "fixture-plugin",
            "--allow-destructive",
            "--confirm",
            "UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED",
            "--json",
        ],
    );
    assert!(
        forward.status.success(),
        "second rollback failed: {}",
        String::from_utf8_lossy(&forward.stderr)
    );
    let forward: serde_json::Value = serde_json::from_slice(&forward.stdout).unwrap();
    assert_eq!(forward["plugin"]["version"], "0.2.0");

    std::fs::remove_dir_all(root).unwrap();
}

fn target_spec(
    root: &Path,
    name: &str,
    language: &str,
    framework: &str,
    platform: Option<&str>,
) -> PathBuf {
    let spec = root.join(format!("{name}.toml"));
    let platform = platform
        .map(|platform| format!("platform = \"{platform}\"\n"))
        .unwrap_or_default();
    std::fs::write(
        &spec,
        format!(
            "schema_version = 1\n\n[project]\nname = \"{name}\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"{language}\"\nframework = \"{framework}\"\n{platform}\n[output]\nstrategy = \"new-directory\"\n"
        ),
    )
    .unwrap();
    spec
}

fn source_with(root: &Path, name: &str, file: &str, contents: &str) -> PathBuf {
    let source = root.join(name);
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join(file), contents).unwrap();
    source
}

#[test]
fn backend_plugin_output_is_validated_before_publication() {
    let Some(fixture) = fixture_executable() else {
        eprintln!("skipping: the plugin fixture binary has not been built in this profile");
        return;
    };
    let root = temporary_root();
    let (state_name, state_root) = state_environment(&root);
    for id in [
        "fixture-escape-backend",
        "fixture-collision-backend",
        "fixture-malformed-backend",
    ] {
        install(
            &root,
            state_name,
            &state_root,
            &fixture,
            id,
            "target_backend",
        );
        let source = source_with(
            &root,
            &format!("source-{id}"),
            "models.ts",
            "export interface Model { id: string; }\n",
        );
        let spec = target_spec(&root, id, "python", &format!("plugin:{id}"), None);
        let output = root.join(format!("output-{id}"));
        let converted = run(
            &root,
            state_name,
            &state_root,
            &[
                "convert",
                source.to_str().unwrap(),
                "--spec",
                spec.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
                "--json",
            ],
        );
        assert!(
            !converted.status.success(),
            "{id} published output despite an invalid backend response: {}",
            String::from_utf8_lossy(&converted.stdout)
        );
        assert!(!output.exists(), "{id} left output behind");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn frontend_plugin_ir_is_validated_before_backend_generation() {
    let Some(fixture) = fixture_executable() else {
        eprintln!("skipping: the plugin fixture binary has not been built in this profile");
        return;
    };
    let root = temporary_root();
    let (state_name, state_root) = state_environment(&root);
    install(
        &root,
        state_name,
        &state_root,
        &fixture,
        "fixture-frontend",
        "language_frontend",
    );
    let source = root.join("frontend-source");
    std::fs::create_dir(&source).unwrap();
    let spec = target_spec(&root, "frontend", "rust", "module", Some("library"));

    for marker in ["UNIVERSAL_BAD_IR", "UNIVERSAL_MALFORMED_IR"] {
        std::fs::write(source.join("input.fixture"), marker).unwrap();
        let output = root.join(format!("output-{marker}"));
        let converted = run(
            &root,
            state_name,
            &state_root,
            &[
                "convert",
                source.to_str().unwrap(),
                "--spec",
                spec.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
                "--frontend-plugin",
                "fixture-frontend",
                "--json",
            ],
        );
        assert!(
            !converted.status.success(),
            "{marker} was accepted: {}",
            String::from_utf8_lossy(&converted.stdout)
        );
        assert!(!output.exists(), "{marker} left output behind");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolver_identity_participates_in_plan_and_config_fingerprints() {
    let Some(fixture) = fixture_executable() else {
        eprintln!("skipping: the plugin fixture binary has not been built in this profile");
        return;
    };
    let root = temporary_root();
    let (state_name, state_root) = state_environment(&root);
    install(
        &root,
        state_name,
        &state_root,
        &fixture,
        "fixture-resolver",
        "dependency_mapper",
    );
    install(
        &root,
        state_name,
        &state_root,
        &fixture,
        "fixture-resolver-two",
        "dependency_mapper",
    );
    let source = root.join("resolver-source");
    std::fs::create_dir(&source).unwrap();
    copy_fixture("plugin_resolver/valid/models.ts", &source.join("models.ts"));
    copy_fixture(
        "plugin_resolver/valid/package.json",
        &source.join("package.json"),
    );
    let spec = root.join("resolver.toml");
    std::fs::write(
        &spec,
        "schema_version = 1\n\n[project]\nname = \"resolver-fingerprints\"\nmode = \"convert\"\n\n[targets.backend]\nlanguage = \"python\"\nframework = \"dataclasses\"\nplatform = \"server\"\n\n[output]\nstrategy = \"new-directory\"\n",
    )
    .unwrap();
    let plan = |plugin: Option<&str>, name: &str| -> serde_json::Value {
        let output = root.join(format!("plan-{name}"));
        let mut args = vec![
            "plan",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--json",
        ];
        if let Some(plugin) = plugin {
            args.extend(["--dependency-plugin", plugin]);
        }
        let planned = run(&root, state_name, &state_root, &args);
        assert!(
            planned.status.success(),
            "plan {name} failed: {}",
            String::from_utf8_lossy(&planned.stderr)
        );
        serde_json::from_slice(&planned.stdout).unwrap()
    };

    let first = plan(Some("fixture-resolver"), "first");
    let repeated = plan(Some("fixture-resolver"), "repeated");
    assert_eq!(first["plan"]["plan_id"], repeated["plan"]["plan_id"]);
    let other = plan(Some("fixture-resolver-two"), "other");
    assert_ne!(first["plan"]["plan_id"], other["plan"]["plan_id"]);
    let without = plan(None, "without");
    assert_ne!(first["plan"]["plan_id"], without["plan"]["plan_id"]);
    assert!(without["plan"]["dependency_mappings"]
        .as_array()
        .unwrap()
        .is_empty());

    let convert = |plugin: Option<&str>, name: &str| -> (PathBuf, serde_json::Value) {
        let output = root.join(format!("convert-{name}"));
        let mut args = vec![
            "convert",
            source.to_str().unwrap(),
            "--spec",
            spec.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--json",
        ];
        if let Some(plugin) = plugin {
            args.extend(["--dependency-plugin", plugin]);
        }
        let converted = run(&root, state_name, &state_root, &args);
        assert!(
            converted.status.success(),
            "convert {name} failed: {}",
            String::from_utf8_lossy(&converted.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&converted.stdout).unwrap();
        (output, value)
    };

    let (output, with_resolver) = convert(Some("fixture-resolver"), "with");
    let (other_output, other_resolver) = convert(Some("fixture-resolver-two"), "other");
    let (_, without_resolver) = convert(None, "without");
    let config = |value: &serde_json::Value| {
        value["data"]["config_fingerprint"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(config(&with_resolver).len(), 64);
    assert_ne!(config(&with_resolver), config(&without_resolver));
    assert_ne!(config(&with_resolver), config(&other_resolver));
    assert_eq!(
        with_resolver["data"]["dependency_resolver"],
        "fixture-resolver@0.1.0"
    );
    let provenance: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("provenance.json")).unwrap()).unwrap();
    assert_eq!(provenance["dependency_resolver"], "fixture-resolver@0.1.0");
    let other_provenance: serde_json::Value =
        serde_json::from_slice(&std::fs::read(other_output.join("provenance.json")).unwrap())
            .unwrap();
    assert_eq!(
        other_provenance["dependency_resolver"],
        "fixture-resolver-two@0.1.0"
    );
    std::fs::remove_dir_all(root).unwrap();
}
