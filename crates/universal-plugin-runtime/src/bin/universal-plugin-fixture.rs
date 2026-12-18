//! Test fixture that speaks the UNIVERSAL plugin protocol.
//!
//! This binary exists so the runtime's process isolation, framing, limits, and
//! error paths can be tested against a real subprocess. It implements only
//! deterministic fixture behavior.

use std::io::{BufRead, Write};

fn main() {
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
                let span = serde_json::json!({"source_id": first.clone(), "start_byte": 0, "end_byte": 10});
                Ok(serde_json::json!({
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
                }))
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
            "backend.generate" => Ok(serde_json::json!({
                "files": [{
                    "relative_path": "backend/fixture.txt",
                    "contents": "generated by fixture\n"
                }]
            })),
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
