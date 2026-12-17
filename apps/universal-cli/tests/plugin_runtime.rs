use std::path::{Path, PathBuf};
use std::process::Command;

fn temporary_root() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-plugin-cli-test-{}-{nonce}",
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

fn write_bundle(root: &Path, fixture: &Path) -> PathBuf {
    let bundle = root.join("bundle");
    std::fs::create_dir_all(bundle.join("bin")).unwrap();
    std::fs::write(
        bundle.join("plugin.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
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
        }))
        .unwrap(),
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
    let bundle = write_bundle(&root, &fixture);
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
    assert!(listed["dynamic_plugins"].as_array().unwrap().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}
