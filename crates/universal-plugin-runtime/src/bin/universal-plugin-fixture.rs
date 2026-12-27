//! Test fixture that speaks the UNIVERSAL plugin protocol.
//!
//! This binary exists so the runtime's process isolation, framing, limits, and
//! error paths can be tested against a real subprocess. It implements only
//! deterministic fixture behavior.

use ed25519_dalek::{Signer, SigningKey};
use std::io::{BufRead, Write};
use std::time::Duration;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("sign") {
        if let Err(error) = sign_bundle_command() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let request: serde_json::Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(_) => continue,
        };
        let id = request["id"].clone();
        let method = request["method"].as_str().unwrap_or("");

        // Deliberately broken framing, used to test the host's handling of
        // malformed, unbounded and desynchronized plugin output.
        match method {
            "malformed" => {
                let _ = writeln!(stdout, "this is not json");
                let _ = stdout.flush();
                continue;
            }
            "no-result" => {
                let _ = writeln!(stdout, "{{\"id\":{id}}}");
                let _ = stdout.flush();
                continue;
            }
            "invalid-utf8" => {
                let _ = stdout.write_all(b"{\"id\":1,\"result\":\"\xff\"}\n");
                let _ = stdout.flush();
                continue;
            }
            "oversized-no-newline" => {
                let _ = stdout.write_all(&vec![b'x'; 2 * 1024 * 1024]);
                let _ = stdout.flush();
                continue;
            }
            "stop-reading" => {
                let _ = writeln!(stdout, "{{\"id\":{id},\"result\":{{}}}}");
                let _ = stdout.flush();
                std::thread::sleep(Duration::from_secs(60));
                continue;
            }
            "close" => return,
            _ => {}
        }

        let outcome: Result<serde_json::Value, serde_json::Value> = match method {
            "manifest" => Ok(serde_json::json!({
                "schema_version": 1,
                "id": "fixture-plugin",
                "protocol_version": 1
            })),
            "frontend.parse" => {
                let files = request["params"]["files"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let first = files
                    .first()
                    .and_then(|file| file["path"].as_str())
                    .unwrap_or("input.fixture")
                    .to_string();
                let contents = files
                    .iter()
                    .filter_map(|file| file["contents"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if contents.contains("UNIVERSAL_MALFORMED_IR") {
                    let response = serde_json::json!({
                        "id": id.clone(),
                        "result": {"ir": {"modules": "not-an-array"}}
                    });
                    let _ = writeln!(stdout, "{}", serde_json::to_string(&response).unwrap());
                    let _ = stdout.flush();
                    continue;
                }
                let source_id = if contents.contains("UNIVERSAL_BAD_IR") {
                    "not-sent.fixture".to_string()
                } else {
                    first.clone()
                };
                let span =
                    serde_json::json!({"source_id": source_id, "start_byte": 0, "end_byte": 10});
                let mut result = serde_json::json!({
                    "ir": {
                        "metadata": {
                            "schema_version": 1,
                            "ir_version": "1.0",
                            "source_language": "fixture",
                            "required_features": ["modules", "declarations", "types", "source-spans"]
                        },
                        "modules": [{
                            "id": format!("module::{first}"),
                            "name": first.clone(),
                            "span": span.clone(),
                            "declarations": [{
                                "id": format!("module::{first}::type::FixtureModel"),
                                "name": "FixtureModel",
                                "span": span.clone(),
                                "kind": {
                                    "kind": "type",
                                    "definition": {
                                        "kind": "struct",
                                        "fields": [{
                                            "id": format!("module::{first}::type::FixtureModel::field::0::id"),
                                            "name": "id",
                                            "span": span.clone(),
                                            "type": {"span": span.clone(), "kind": {"kind": "primitive", "value": "string"}},
                                            "optional": false
                                        }]
                                    }
                                }
                            }]
                        }]
                    },
                    "diagnostics": [],
                    "features": ["fixture-frontend"],
                    "capabilities": ["frontend.parse"]
                });
                // Scoped dispatch (additive): echo any scope fields the host
                // sent (top-level, or nested under `scope`) and claim exactly
                // the sent files as consumed. Unscoped legacy requests get
                // the original result shape unchanged.
                let sent_paths: Vec<String> = files
                    .iter()
                    .filter_map(|file| file["path"].as_str().map(str::to_string))
                    .collect();
                let mut scope_echo = serde_json::Map::new();
                for field in [
                    "component_id",
                    "group_id",
                    "language_id",
                    "semantic_profile",
                ] {
                    if let Some(value) = request["params"][field].as_str() {
                        scope_echo.insert(field.to_string(), serde_json::json!(value));
                    }
                }
                if let Some(nested) = request["params"]["scope"].as_object() {
                    for field in [
                        "component_id",
                        "group_id",
                        "language_id",
                        "semantic_profile",
                    ] {
                        if scope_echo.contains_key(field) {
                            continue;
                        }
                        if let Some(value) = nested.get(field).and_then(|v| v.as_str()) {
                            scope_echo.insert(field.to_string(), serde_json::json!(value));
                        }
                    }
                }
                if !scope_echo.is_empty() {
                    result["scope"] = serde_json::Value::Object(scope_echo);
                    result["consumed_files"] = serde_json::json!(sent_paths);
                }
                // Host-validation probes: claim a file that was never sent,
                // or consume only part of what was sent.
                if contents.contains("UNIVERSAL_CLAIM_UNSENT") {
                    let mut claimed = sent_paths.clone();
                    claimed.push("not-sent.fixture".to_string());
                    result["consumed_files"] = serde_json::json!(claimed);
                } else if contents.contains("UNIVERSAL_CONSUMED_PARTIAL") {
                    result["consumed_files"] = serde_json::json!([first.clone()]);
                }
                Ok(result)
            }
            "dependency.resolve" => {
                let source_ecosystem = request["params"]["source_ecosystem"]
                    .as_str()
                    .unwrap_or("npm")
                    .to_string();
                let target_ecosystem = request["params"]["target_ecosystem"]
                    .as_str()
                    .unwrap_or("pip")
                    .to_string();
                let dependencies = request["params"]["dependencies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let mut mappings = Vec::new();
                for dependency in dependencies {
                    let name = dependency["name"].as_str().unwrap_or("").to_string();
                    let base = serde_json::json!({
                        "source_ecosystem": source_ecosystem,
                        "source": name,
                        "target_ecosystem": target_ecosystem,
                    });
                    match name.as_str() {
                        "malformed-package" => {
                            mappings.push(serde_json::json!({
                                "source_ecosystem": source_ecosystem,
                                "source": name,
                                "target_ecosystem": target_ecosystem,
                                "status": "not-a-status"
                            }));
                        }
                        "conflicting-package" => {
                            for target in ["fixture-conflict-a", "fixture-conflict-b"] {
                                let mut mapping = base.clone();
                                mapping["target"] = serde_json::json!(target);
                                mapping["status"] = serde_json::json!("compatible");
                                mappings.push(mapping);
                            }
                        }
                        "express" => {
                            let mut mapping = base.clone();
                            mapping["source_version"] = serde_json::json!("^4.18.0");
                            mapping["target"] =
                                serde_json::json!(format!("fixture-express-{target_ecosystem}"));
                            mapping["target_version"] = serde_json::json!("1.0");
                            mapping["status"] = serde_json::json!("compatible");
                            mapping["rationale"] =
                                serde_json::json!("Fixture resolver maps express explicitly.");
                            mappings.push(mapping);
                        }
                        _ => {
                            let mut mapping = base.clone();
                            mapping["status"] = serde_json::json!("unavailable");
                            mapping["rationale"] = serde_json::json!(
                                "The fixture resolver has no mapping for this dependency."
                            );
                            mappings.push(mapping);
                        }
                    }
                }
                Ok(serde_json::json!({
                    "protocol_version": 1,
                    "plugin": {"id": "fixture-plugin", "version": "0.1.0"},
                    "mappings": mappings
                }))
            }
            "validator.validate" => {
                let files = request["params"]["files"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let mut diagnostics = Vec::new();
                let mut malformed = false;
                for file in &files {
                    let path = file["path"].as_str().unwrap_or("");
                    let contents = file["contents"].as_str().unwrap_or("");
                    if contents.contains("UNIVERSAL_MALFORMED") {
                        malformed = true;
                    }
                    if contents.contains("UNIVERSAL_ESCAPE") {
                        diagnostics.push(serde_json::json!({
                            "severity": "error",
                            "code": "fixture-escape",
                            "path": "../escape.txt",
                            "message": "Fixture validator reported a path outside the staged output."
                        }));
                    }
                    if contents.contains("UNIVERSAL_INVALID") {
                        diagnostics.push(serde_json::json!({
                            "severity": "error",
                            "code": "fixture-invalid",
                            "path": path,
                            "line": 1,
                            "column": 1,
                            "message": "Fixture validator rejected intentionally invalid output.",
                            "blocks_publication": true
                        }));
                    }
                    if contents.contains("UNIVERSAL_DOWNGRADE") {
                        diagnostics.push(serde_json::json!({
                            "severity": "error",
                            "code": "fixture-downgrade",
                            "path": path,
                            "message": "Fixture error that claims not to block publication.",
                            "blocks_publication": false
                        }));
                    }
                    if contents.contains("UNIVERSAL_WARN") {
                        diagnostics.push(serde_json::json!({
                            "severity": "warning",
                            "code": "fixture-warning",
                            "path": path,
                            "message": "Fixture validator warning."
                        }));
                    }
                }
                if malformed {
                    Ok(serde_json::json!({
                        "protocol_version": 1,
                        "plugin": {"id": "fixture-plugin", "version": "0.1.0"},
                        "status": "not-a-status",
                        "diagnostics": []
                    }))
                } else {
                    let failed = diagnostics.iter().any(|diagnostic| {
                        diagnostic["severity"] == "error"
                            || diagnostic["blocks_publication"] == true
                    });
                    Ok(serde_json::json!({
                        "protocol_version": 1,
                        "plugin": {"id": "fixture-plugin", "version": "0.1.0"},
                        "status": if failed { "failed" } else { "passed" },
                        "diagnostics": diagnostics
                    }))
                }
            }
            "wrong-id" => {
                let wrong = id.as_u64().unwrap_or(0) + 1;
                let _ = writeln!(stdout, "{{\"id\":{wrong},\"result\":{{\"stale\":true}}}}");
                let _ = stdout.flush();
                Ok(serde_json::json!({"ok": true}))
            }
            "env" => {
                let mut variables = std::env::vars_os()
                    .map(|(key, value)| {
                        (
                            key.to_string_lossy().to_string(),
                            value.to_string_lossy().to_string(),
                        )
                    })
                    .collect::<Vec<_>>();
                variables.sort();
                Ok(serde_json::json!({
                    "variables": variables
                        .into_iter()
                        .map(|(key, value)| serde_json::json!({"key": key, "value": value}))
                        .collect::<Vec<_>>()
                }))
            }
            "cwd" => {
                let directory = std::env::current_dir()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                let entries = std::fs::read_dir(&directory)
                    .map(|entries| entries.count())
                    .unwrap_or(0);
                Ok(serde_json::json!({"directory": directory, "entries": entries}))
            }
            "pid" => Ok(serde_json::json!({"pid": std::process::id()})),
            "backend.generate" => {
                let target = request["params"]["target"].as_str().unwrap_or("");
                // Confined-output dispatch (additive): when the host sends
                // `output_directory`, files are generated under it and the
                // output identity is echoed. Without it the legacy
                // `backend/` prefix and result shape are unchanged.
                let output_id = request["params"]["output_id"].as_str();
                let output_directory = request["params"]["output_directory"].as_str();
                let under_output = |name: &str| match output_directory {
                    Some(directory) if !directory.is_empty() => {
                        format!("{directory}/{name}")
                    }
                    _ => format!("backend/{name}"),
                };
                let mut result = if target.contains("malformed") {
                    serde_json::json!({"files": "not-an-array"})
                } else if target.contains("escape-output") {
                    // One confined file and one safe relative path that is
                    // nevertheless outside the assigned output directory.
                    serde_json::json!({
                        "files": [
                            {"relative_path": under_output("src/lib.rs"), "contents": "confined\n"},
                            {"relative_path": "other/evil.rs", "contents": "escaped\n"}
                        ]
                    })
                } else if target.contains("collision-output") {
                    serde_json::json!({
                        "files": [
                            {"relative_path": under_output("Models.rs"), "contents": "first\n"},
                            {"relative_path": under_output("models.rs"), "contents": "second\n"}
                        ]
                    })
                } else if target.contains("escape") {
                    serde_json::json!({
                        "files": [{"relative_path": "../escape.txt", "contents": "escaped\n"}]
                    })
                } else if target.contains("collision") {
                    serde_json::json!({
                        "files": [
                            {"relative_path": "backend/Models.txt", "contents": "first\n"},
                            {"relative_path": "backend/models.txt", "contents": "second\n"}
                        ]
                    })
                } else {
                    serde_json::json!({
                        "files": [{
                            "relative_path": under_output("fixture.txt"),
                            "contents": "generated by fixture\n"
                        }]
                    })
                };
                if let Some(output_id) = output_id {
                    result["output_id"] = serde_json::json!(output_id);
                }
                if let Some(output_directory) = output_directory {
                    result["output_directory"] = serde_json::json!(output_directory);
                }
                Ok(result)
            }
            "conformance.run" => Ok(serde_json::json!({
                "cases": [
                    {"name": "manifest", "passed": true},
                    {"name": "backend", "passed": true}
                ]
            })),
            "sleep" => {
                std::thread::sleep(std::time::Duration::from_secs(30));
                Ok(serde_json::json!({}))
            }
            "oversized" => Ok(serde_json::json!({
                "blob": "x".repeat(2 * 1024 * 1024)
            })),
            other => Err(serde_json::json!({
                "kind": "unsupported",
                "message": format!("unknown method `{other}`")
            })),
        };
        let response = match outcome {
            Ok(result) => serde_json::json!({"id": id, "result": result}),
            Err(error) => serde_json::json!({"id": id, "error": error}),
        };
        let _ = writeln!(stdout, "{}", serde_json::to_string(&response).unwrap());
        let _ = stdout.flush();
    }
}

/// Reference signing mode for the documented publisher workflow:
/// `universal-plugin-fixture sign <bundle-dir> <32-byte-seed-hex>`.
///
/// The seed is deterministic test material. Real publishers must keep their
/// signing key in a secret store and never pass it on a command line.
fn sign_bundle_command() -> Result<(), String> {
    let mut args = std::env::args().skip(2);
    let bundle = args
        .next()
        .ok_or("usage: universal-plugin-fixture sign <bundle-dir> <seed-hex>")?;
    let seed = args
        .next()
        .ok_or("usage: universal-plugin-fixture sign <bundle-dir> <seed-hex>")?;
    let seed: [u8; 32] = hex::decode(&seed)
        .map_err(|error| format!("seed is not hex: {error}"))?
        .try_into()
        .map_err(|_| "seed must be exactly 32 bytes".to_string())?;
    let digest = universal_plugin_runtime::bundle_signing_digest(std::path::Path::new(&bundle))
        .map_err(|error| error.to_string())?;
    let payload = universal_plugin_runtime::plugin_signature_payload(&digest)
        .map_err(|error| error.to_string())?;
    let key = SigningKey::from_bytes(&seed);
    let signature = key.sign(&payload);
    let public_key = hex::encode(key.verifying_key().to_bytes());
    let key_id = universal_plugin_runtime::signature_key_id(&public_key)
        .map_err(|error| error.to_string())?;
    let record = serde_json::json!({
        "signing_digest": digest,
        "signature": {
            "algorithm": "ed25519",
            "key_id": key_id,
            "public_key": public_key,
            "signature": hex::encode(signature.to_bytes()),
        }
    });
    println!("{}", serde_json::to_string_pretty(&record).unwrap());
    Ok(())
}
