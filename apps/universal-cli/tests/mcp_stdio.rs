use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn temporary_root() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-mcp-stdio-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

/// Waits for `expected` stdout lines BEFORE closing stdin, then shuts the server
/// down. Closing stdin immediately after writing requests races in-flight
/// handlers on a loaded machine; real clients keep the pipe open.
fn finish(mut child: std::process::Child, expected: usize) -> std::process::Output {
    use std::io::BufRead;
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            if sender.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut lines = Vec::new();
    while lines.len() < expected {
        match receiver.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => lines.push(line),
            Err(_) => break,
        }
    }
    drop(child.stdin.take());
    // Drain anything emitted during shutdown (an unexpected extra line fails the count assert).
    while let Ok(line) = receiver.recv_timeout(std::time::Duration::from_millis(500)) {
        lines.push(line);
    }
    let mut output = child.wait_with_output().unwrap();
    output.stdout = lines.join("\n").into_bytes();
    output
}

#[test]
fn stdio_protocol_initializes_and_serves_tools_and_resources() {
    let root = temporary_root();
    std::fs::create_dir_all(root.join("packages/api")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"workspaces":["packages/*"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("packages/api/package.json"), r#"{"name":"api"}"#).unwrap();
    std::fs::create_dir_all(root.join("service")).unwrap();
    std::fs::create_dir_all(root.join("common")).unwrap();
    std::fs::write(
        root.join("service/Cargo.toml"),
        "[package]\nname=\"service\"\n\n[dependencies]\ncommon = { path = \"../common\" }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("common/Cargo.toml"),
        "[package]\nname=\"common\"\n",
    )
    .unwrap();
    let report_root = root.join("output");
    std::fs::create_dir(&report_root).unwrap();
    std::fs::create_dir_all(report_root.join("backend")).unwrap();
    std::fs::create_dir_all(report_root.join("shared")).unwrap();
    std::fs::write(
        report_root.join("backend/models.py"),
        "class Model:\n    id: str\n",
    )
    .unwrap();
    std::fs::write(
        report_root.join("shared/models.rs"),
        "pub struct Model { pub id: String }\n",
    )
    .unwrap();
    std::fs::write(
        report_root.join("universal.manifest.json"),
        r#"{"schema_version":1}"#,
    )
    .unwrap();
    std::fs::write(report_root.join("diagnostics.json"), "[]").unwrap();
    std::fs::write(
        report_root.join("provenance.json"),
        r#"{"source_fingerprint":"abc"}"#,
    )
    .unwrap();
    std::fs::write(report_root.join("universal-report.md"), "# Report").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        let mut requests = vec![
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":1,
                "method":"initialize",
                "params":{
                    "protocolVersion":"unsupported-version",
                    "capabilities":{},
                    "clientInfo":{"name":"conformance-test","version":"0.1.0"}
                }
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "method":"notifications/initialized"
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/list",
                "params":{}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"resources/list",
                "params":{}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":4,
                "method":"resources/read",
                "params":{"uri":"universal://compatibility-matrix"}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":5,
                "method":"prompts/list",
                "params":{}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":6,
                "method":"prompts/get",
                "params":{"name":"universal_compare_conversion_targets"}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":7,
                "method":"tools/call",
                "params":{
                    "name":"universal_check_compatibility",
                    "arguments":{"source":"typescript","target":"rust-struct"}
                }
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":8,
                "method":"tools/call",
                "params":{
                    "name":"universal_get_conversion_report",
                    "arguments":{"path":"output"}
                }
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":9,
                "method":"tools/call",
                "params":{
                    "name":"universal_get_diagnostics",
                    "arguments":{"path":"output"}
                }
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":10,
                "method":"tools/call",
                "params":{
                    "name":"universal_get_ir_summary",
                    "arguments":{
                        "toml":"schema_version = 1\n[project]\nname = \"stdio-test\"\nmode = \"scaffold\"\n[targets.frontend]\nlanguage = \"typescript\"\nframework = \"react\"\nplatform = \"web\"\n[output]\nstrategy = \"new-directory\"\n"
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":11,
                "method":"resources/read",
                "params":{"uri":"universal://not-a-resource"}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":12,
                "method":"prompts/get",
                "params":{"name":"not-a-prompt"}
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":13,
                "method":"tools/call",
                "params":{
                    "name":"universal_get_sbom",
                    "arguments":{}
                }
            }),
            serde_json::json!({
                "jsonrpc":"1.0",
                "id":14,
                "method":"tools/list"
            }),
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":15,
                "method":"tools/list",
                "params":"invalid"
            }),
            serde_json::json!([
                {"jsonrpc":"2.0","id":16,"method":"tools/list"}
            ]),
        ];
        let resource_uris = [
            "universal://about/version",
            "universal://capabilities",
            "universal://languages",
            "universal://frameworks",
            "universal://targets",
            "universal://compatibility-matrix",
            "universal://plugins",
            "universal://toolchains",
            "universal://diagnostics/reference",
            "universal://configuration/schema",
            "universal://support-levels",
            "universal://spec",
            "universal://security/policy",
            "universal://security",
        ];
        requests.extend(resource_uris.iter().enumerate().map(|(index, uri)| {
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":100 + index,
                "method":"resources/read",
                "params":{"uri":uri}
            })
        }));
        requests.push(serde_json::json!({
            "jsonrpc":"2.0",
            "id":200,
            "method":"tools/call",
            "params":{
                "name":"universal_start_conversion",
                "arguments":{"toml":"invalid"}
            }
        }));
        requests.push(serde_json::json!({
            "jsonrpc":"2.0",
            "id":300,
            "method":"resources/templates/list"
        }));
        requests.push(serde_json::json!({
            "jsonrpc":"2.0",
            "id":301,
            "method":"tools/call",
            "params":{
                "name":"universal_list_projects",
                "arguments":{}
            }
        }));
        requests.push(serde_json::json!({
            "jsonrpc":"2.0",
            "id":302,
            "method":"tools/call",
            "params":{
                "name":"universal_validate_output",
                "arguments":{"path":"output"}
            }
        }));
        for request in requests {
            writeln!(stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        }
    }

    let output = finish(child, 34);
    assert!(
        output.status.success(),
        "MCP process failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected MCP stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut responses = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    responses.sort_by_key(|response| response["id"].as_u64().unwrap_or(16));
    assert_eq!(responses.len(), 34);
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "universal");
    assert_eq!(
        responses[0]["result"]["capabilities"]["resources"]["listChanged"],
        false
    );
    assert_eq!(
        responses[0]["result"]["capabilities"]["prompts"]["listChanged"],
        false
    );
    assert_eq!(responses[1]["id"], 2);
    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "universal_create_plan"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "universal_get_conversion_report"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "universal_get_diagnostics"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "universal_get_ir_summary"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "universal_get_sbom"));
    for required_tool in [
        "universal_get_capabilities",
        "universal_create_plan",
        "universal_get_plan",
        "universal_get_ir_summary",
        "universal_validate_output",
        "universal_get_diagnostics",
        "universal_get_validation_results",
        "universal_get_provenance",
        "universal_get_conversion_report",
        "universal_compare_projects",
        "universal_list_backups",
        "universal_history",
        "universal_preview_changes",
        "universal_retry_job",
        "universal_list_dependency_actions",
        "universal_start_conversion",
        "universal_list_jobs",
        "universal_get_job_status",
        "universal_get_job_result",
        "universal_cancel_job",
        "universal_get_plugin_info",
    ] {
        assert!(
            tools.iter().any(|tool| tool["name"] == required_tool),
            "required MCP tool {required_tool} is missing"
        );
    }
    let mut tool_names = std::collections::BTreeSet::new();
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(tool_names.insert(name), "duplicate MCP tool {name}");
        assert_eq!(
            tool["inputSchema"]["type"], "object",
            "MCP tool {name} must declare an object input schema"
        );
        assert_eq!(
            tool["inputSchema"]["additionalProperties"], false,
            "MCP tool {name} must reject unknown arguments"
        );
    }
    assert_eq!(responses[2]["id"], 3);
    let listed_resources = responses[2]["result"]["resources"].as_array().unwrap();
    assert!(listed_resources
        .iter()
        .any(|resource| { resource["uri"] == "universal://configuration/schema" }));
    assert!(listed_resources
        .iter()
        .any(|resource| resource["uri"] == "universal://security/policy"));
    assert_eq!(responses[3]["id"], 4);
    assert_eq!(
        responses[3]["result"]["contents"][0]["uri"],
        "universal://compatibility-matrix"
    );
    assert!(responses[3]["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("rust-struct"));
    assert_eq!(responses[4]["id"], 5);
    assert!(responses[4]["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|prompt| prompt["name"] == "universal_compare_conversion_targets"));
    let prompts = responses[4]["result"]["prompts"].as_array().unwrap();
    for required_prompt in [
        "universal_migrate_existing_project",
        "universal_create_project_from_spec",
        "universal_compare_conversion_targets",
        "universal_review_conversion_report",
        "universal_recover_failed_conversion",
    ] {
        assert!(
            prompts
                .iter()
                .any(|prompt| prompt["name"] == required_prompt),
            "required MCP prompt {required_prompt} is missing"
        );
    }
    assert_eq!(responses[5]["id"], 6);
    assert!(responses[5]["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("Both are partial structural conversions"));
    assert_eq!(responses[6]["id"], 7);
    assert_eq!(
        responses[6]["result"]["structuredContent"]["status"],
        "partial"
    );
    assert_eq!(responses[7]["id"], 8);
    assert_eq!(
        responses[7]["result"]["structuredContent"]["artifacts"]["universal-report.md"],
        "# Report"
    );
    assert_eq!(
        responses[7]["result"]["structuredContent"]["artifacts"]["universal.manifest.json"]
            ["schema_version"],
        1
    );
    assert_eq!(responses[8]["id"], 9);
    assert_eq!(
        responses[8]["result"]["structuredContent"]["diagnostics"],
        serde_json::json!([])
    );
    assert_eq!(responses[9]["id"], 10);
    assert_eq!(
        responses[9]["result"]["structuredContent"]["status"],
        "summarized"
    );
    assert_eq!(
        responses[9]["result"]["structuredContent"]["ir"]["nodes"][0]["kind"],
        "frontend-scaffold"
    );
    assert_eq!(responses[10]["id"], 11);
    assert_eq!(responses[10]["error"]["code"], -32002);
    assert_eq!(responses[11]["id"], 12);
    assert_eq!(responses[11]["error"]["code"], -32602);
    assert_eq!(responses[12]["id"], 13);
    assert_eq!(
        responses[12]["result"]["structuredContent"]["bomFormat"],
        "CycloneDX"
    );
    assert_eq!(
        responses[12]["result"]["structuredContent"]["specVersion"],
        "1.5"
    );
    for response in &responses[13..16] {
        assert_eq!(response["id"], serde_json::Value::Null);
        assert_eq!(response["error"]["code"], -32600);
    }
    assert_eq!(responses[31]["id"], 300);
    assert_eq!(responses[32]["id"], 301);
    assert_eq!(
        responses[32]["result"]["structuredContent"]["workspace_members"],
        serde_json::json!(["packages/api/package.json"])
    );
    assert_eq!(
        responses[32]["result"]["structuredContent"]["local_dependency_edges"],
        serde_json::json!([{
            "source_manifest": "service/Cargo.toml",
            "target_manifest": "common/Cargo.toml",
            "dependency": "common"
        }])
    );
    assert_eq!(responses[33]["id"], 302);
    assert_eq!(
        responses[33]["result"]["structuredContent"]["python_backend_present"],
        true
    );
    assert_eq!(
        responses[33]["result"]["structuredContent"]["rust_backend_present"],
        true
    );
    assert_eq!(
        responses[33]["result"]["structuredContent"]["toolchains"]["node"],
        "not-required"
    );
    assert_eq!(
        responses[33]["result"]["structuredContent"]["toolchains"]["npm"],
        "not-required"
    );
    assert_eq!(
        responses[31]["result"]["resourceTemplates"][0]["uriTemplate"],
        "universal://jobs/{job_id}"
    );
    let resource_uris = [
        "universal://about/version",
        "universal://capabilities",
        "universal://languages",
        "universal://frameworks",
        "universal://targets",
        "universal://compatibility-matrix",
        "universal://plugins",
        "universal://toolchains",
        "universal://diagnostics/reference",
        "universal://configuration/schema",
        "universal://support-levels",
        "universal://spec",
        "universal://security/policy",
        "universal://security",
    ];
    let listed_resource_uris = listed_resources
        .iter()
        .filter_map(|resource| resource["uri"].as_str())
        .collect::<Vec<_>>();
    for uri in resource_uris {
        assert!(
            listed_resource_uris.contains(&uri),
            "MCP resource {uri} was not advertised"
        );
    }
    for (index, (response, uri)) in responses[16..].iter().zip(resource_uris).enumerate() {
        assert_eq!(response["id"], 100 + index);
        assert_eq!(response["result"]["contents"][0]["uri"], uri);
        assert!(!response["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .is_empty());
    }
    let capabilities: serde_json::Value = serde_json::from_str(
        responses[17]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(capabilities["mcp_write_operations"], false);
    assert_eq!(capabilities["mcp_jobs"], true);
    let toolchain_report: serde_json::Value = serde_json::from_str(
        responses[23]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        toolchain_report["toolchains"]["dart_flutter"]["status"],
        "partially-probed"
    );
    assert_eq!(
        toolchain_report["toolchains"]["dart_flutter"]["commands"]["flutter"]["status"],
        "not-probed"
    );
    assert_eq!(
        toolchain_report["toolchains"]["rust"]["commands"]["rustc"]["status"],
        "detected"
    );
    let rustc_identity =
        &toolchain_report["toolchains"]["rust"]["commands"]["rustc"]["executable_identity"];
    assert_eq!(rustc_identity["status"], "fingerprinted");
    assert!(
        rustc_identity["path"]
            .as_str()
            .is_some_and(|path| !path.is_empty()),
        "detected rustc should report its resolved executable path"
    );
    assert_eq!(
        rustc_identity["sha256"].as_str().map(str::len),
        Some(64),
        "detected rustc should report a SHA-256 fingerprint"
    );
    assert_eq!(responses[30]["id"], 200);
    assert_eq!(
        responses[30]["result"]["structuredContent"]["code"],
        "write_disabled"
    );
    let plan_id = responses[9]["result"]["structuredContent"]["plan_id"]
        .as_str()
        .unwrap();
    let plan_cache = std::env::temp_dir()
        .join(".universal-cache")
        .join("v1")
        .join(plan_id);
    if plan_cache.exists() {
        std::fs::remove_dir_all(plan_cache).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mcp_doctor_probes_the_stdio_protocol() {
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--doctor", "--json"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "MCP doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["status"], "healthy");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["protocol_version"], "2025-11-25");
    assert_eq!(report["tools"], 36);
    assert_eq!(report["resources"], 14);
    assert_eq!(report["prompts"], 9);
    assert_eq!(report["resource_templates"], 1);
}

#[test]
fn mcp_history_tool_lists_reports_within_the_startup_root() {
    let root = temporary_root();
    let report_root = root.join("output");
    std::fs::create_dir(&report_root).unwrap();
    std::fs::write(
        report_root.join("universal.manifest.json"),
        r#"{"schema_version":1,"status":"generated","operation":"scaffold","project_name":"mcp-history","build_status":"not-run"}"#,
    )
    .unwrap();
    std::fs::write(report_root.join("universal-report.md"), "# Report").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":1,
                "method":"initialize",
                "params":{
                    "protocolVersion":"2025-11-25",
                    "capabilities":{},
                    "clientInfo":{"name":"history-test","version":"0.1.0"}
                }
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/call",
                "params":{"name":"universal_history","arguments":{}}
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"tools/call",
                "params":{
                    "name":"universal_history",
                    "arguments":{"path":".."}
                }
            })
        )
        .unwrap();
    }

    let output = finish(child, 3);
    assert!(output.status.success());
    let responses = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 3);
    assert_eq!(
        responses[1]["result"]["structuredContent"]["history"][0]["operation"],
        "scaffold"
    );
    assert_eq!(
        responses[1]["result"]["structuredContent"]["history"][0]["project_name"],
        "mcp-history"
    );
    assert_eq!(
        responses[1]["result"]["structuredContent"]["history"][0]["has_report"],
        true
    );
    assert_eq!(
        responses[2]["result"]["structuredContent"]["code"],
        "path_denied"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mcp_stdio_rejects_json_flag_to_keep_stdout_protocol_clean() {
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio", "--json"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stdout carries protocol messages"));
}

#[test]
fn stdio_server_bounds_request_lines_and_recovers_for_the_next_request() {
    let root = temporary_root();
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(&vec![b'x'; 1024 * 1024 + 1]).unwrap();
        writeln!(stdin).unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc":"2.0",
                "id":1,
                "method":"initialize",
                "params":{
                    "protocolVersion":"2025-11-25",
                    "capabilities":{},
                    "clientInfo":{"name":"size-limit-test","version":"0.1.0"}
                }
            })
        )
        .unwrap();
    }

    let output = finish(child, 1);
    assert!(output.status.success());
    let responses = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn stdio_server_requires_the_complete_initialization_handshake() {
    let root = temporary_root();
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let exchange = |request: serde_json::Value,
                    stdin: &mut std::process::ChildStdin,
                    stdout: &mut BufReader<std::process::ChildStdout>| {
        writeln!(stdin, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };

    let before_initialize = exchange(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        child.stdin.as_mut().unwrap(),
        &mut stdout,
    );
    assert_eq!(before_initialize["id"], 1);
    assert!(before_initialize["error"].is_object());

    let invalid_initialize = exchange(
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{}}
        }),
        child.stdin.as_mut().unwrap(),
        &mut stdout,
    );
    assert_eq!(invalid_initialize["id"], 2);
    assert_eq!(invalid_initialize["error"]["code"], -32602);

    let initialized = exchange(
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"lifecycle-test","version":"0.1.0"}
            }
        }),
        child.stdin.as_mut().unwrap(),
        &mut stdout,
    );
    assert_eq!(initialized["id"], 3);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");

    let before_notification = exchange(
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}),
        child.stdin.as_mut().unwrap(),
        &mut stdout,
    );
    assert_eq!(before_notification["id"], 4);
    assert!(before_notification["error"].is_object());

    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    child.stdin.as_mut().unwrap().flush().unwrap();
    let after_notification = exchange(
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/list","params":{}}),
        child.stdin.as_mut().unwrap(),
        &mut stdout,
    );
    assert_eq!(after_notification["id"], 5);
    assert!(after_notification["result"]["tools"].is_array());

    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success());
    std::fs::remove_dir_all(root).unwrap();
}
