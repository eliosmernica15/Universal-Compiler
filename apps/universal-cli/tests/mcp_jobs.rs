use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, Command, Stdio};

fn temporary_root() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-mcp-job-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

fn send(stdin: &mut ChildStdin, request: serde_json::Value) {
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

fn call_tool(
    stdin: &mut ChildStdin,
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

#[test]
fn opt_in_mcp_job_is_pollable_and_publishes_a_complete_output() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let state_name = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_STATE_HOME"
    };
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface McpProcessJob { id: string; }",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio", "--allow-new-output"])
        .current_dir(&root)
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
                "clientInfo":{"name":"job-test","version":"0.1"}
            }
        }),
    );
    assert_eq!(receive(&mut reader)["id"], 1);
    send(
        &mut stdin,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );

    let started = call_tool(
        &mut stdin,
        &mut reader,
        2,
        "universal_start_conversion",
        serde_json::json!({
            "source":"source",
            "output":"generated",
            "toml":"schema_version = 1\n[project]\nname = \"mcp-process-job\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n"
        }),
    );
    let started = &started["result"]["structuredContent"];
    assert_eq!(started["ok"], true);
    assert_eq!(started["status"], "started");
    let job_id = started["job_id"].as_str().unwrap().to_string();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let final_status = loop {
        let response = call_tool(
            &mut stdin,
            &mut reader,
            3,
            "universal_get_job_status",
            serde_json::json!({"job_id":job_id}),
        );
        let status = response["result"]["structuredContent"]["job"]["status"]
            .as_str()
            .unwrap();
        if matches!(status, "succeeded" | "failed" | "cancelled") {
            break response["result"]["structuredContent"].clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "conversion job did not finish: {response}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(final_status["job"]["status"], "succeeded");
    let plan_id = final_status["job"]["plan_id"].as_str().unwrap().to_string();
    let result = call_tool(
        &mut stdin,
        &mut reader,
        4,
        "universal_get_job_result",
        serde_json::json!({"job_id":job_id}),
    );
    assert_eq!(
        result["result"]["structuredContent"]["result"]["target"],
        "rust-struct"
    );
    let output = root.join("generated");
    assert!(output.join("backend/models.rs").is_file());
    assert!(output.join("universal.manifest.json").is_file());

    drop(stdin);
    drop(reader);
    let status = child.wait().unwrap();
    assert!(status.success());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.is_empty(), "unexpected MCP stderr: {stderr}");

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
fn approval_challenge_cannot_be_granted_through_mcp_or_piped_cli_confirmation() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let state_name = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_STATE_HOME"
    };
    let mut server = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["mcp", "--stdio"])
        .current_dir(&root)
        .env(state_name, &state_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut reader = BufReader::new(server.stdout.take().unwrap());
    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"approval-test","version":"0.1"}
            }
        }),
    );
    assert_eq!(receive(&mut reader)["id"], 1);
    send(
        &mut stdin,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    let response = call_tool(
        &mut stdin,
        &mut reader,
        2,
        "universal_approve_plan",
        serde_json::json!({
            "action":"restore-backup",
            "exact_target":"backup=/workspace/backup\ndestination=/workspace/output"
        }),
    );
    let challenge = &response["result"]["structuredContent"]["approval_challenge"];
    assert_eq!(challenge["status"], "pending");
    assert!(challenge.get("approval_token").is_none());
    assert!(challenge.get("required_phrase").is_none());
    let challenge_id = challenge["challenge_id"].as_str().unwrap();
    drop(stdin);
    drop(reader);
    assert!(server.wait().unwrap().success());

    let injected_confirmation = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args([
            "approve",
            challenge_id,
            "--confirm",
            &format!("UNIVERSAL-APPROVE-{challenge_id}"),
            "--json",
        ])
        .current_dir(&root)
        .env(state_name, &state_root)
        .output()
        .unwrap();
    assert!(!injected_confirmation.status.success());

    let cli = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(["approve", challenge_id, "--json"])
        .current_dir(&root)
        .env(state_name, &state_root)
        .stdin(Stdio::piped())
        .output()
        .unwrap();
    assert!(!cli.status.success());
    assert!(
        String::from_utf8_lossy(&cli.stderr).contains("requires an interactive local terminal"),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let approval_state = state_root.join("universal").join("approvals-v1").join({
        let mut identity = root.to_string_lossy().into_owned();
        if cfg!(windows) {
            identity = identity.to_lowercase();
        }
        universal_workspace_hash(&identity)
    });
    assert!(!approval_state
        .join(format!("{challenge_id}.approved"))
        .exists());
    std::fs::remove_dir_all(root).unwrap();
}

fn universal_workspace_hash(identity: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(identity.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct ServerHandle {
    child: std::process::Child,
    stdin: ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
}

fn state_name() -> &'static str {
    if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_STATE_HOME"
    }
}

fn spawn_server(
    root: &std::path::Path,
    state_root: &std::path::Path,
    allow_new_output: bool,
) -> ServerHandle {
    let mut args = vec!["mcp", "--stdio"];
    if allow_new_output {
        args.push("--allow-new-output");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .current_dir(root)
        .env(state_name(), state_root)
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
                "clientInfo":{"name":"job-lifecycle-test","version":"0.1"}
            }
        }),
    );
    assert_eq!(receive(&mut reader)["id"], 1);
    send(
        &mut stdin,
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    ServerHandle {
        child,
        stdin,
        reader,
    }
}

impl ServerHandle {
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
        assert!(stderr.is_empty(), "unexpected MCP stderr: {stderr}");
    }
}

fn wait_for_terminal_job(
    server: &mut ServerHandle,
    id: &mut u64,
    job_id: &str,
) -> serde_json::Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        *id += 1;
        let response = call_tool(
            &mut server.stdin,
            &mut server.reader,
            *id,
            "universal_get_job_status",
            serde_json::json!({"job_id":job_id}),
        );
        let status = response["result"]["structuredContent"]["job"]["status"]
            .as_str()
            .unwrap();
        if matches!(status, "succeeded" | "failed" | "cancelled" | "recovered") {
            return response["result"]["structuredContent"].clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "conversion job did not finish: {response}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

const DTO_SPEC: &str = "schema_version = 1\n[project]\nname = \"job-lifecycle\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n";

#[test]
fn persisted_jobs_do_not_leak_across_workspaces() {
    let root_a = temporary_root();
    let root_b = temporary_root();
    let state_root = root_a.join(".shared-state");
    let source = root_a.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface IsolatedJob { id: string; }",
    )
    .unwrap();

    let mut server_a = spawn_server(&root_a, &state_root, true);
    let started = call_tool(
        &mut server_a.stdin,
        &mut server_a.reader,
        2,
        "universal_start_conversion",
        serde_json::json!({"source":"source","output":"generated","toml":DTO_SPEC}),
    );
    let job_id = started["result"]["structuredContent"]["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut id = 2;
    let terminal = wait_for_terminal_job(&mut server_a, &mut id, &job_id);
    assert_eq!(terminal["job"]["status"], "succeeded");
    server_a.shutdown();

    let mut server_b = spawn_server(&root_b, &state_root, false);
    let status = call_tool(
        &mut server_b.stdin,
        &mut server_b.reader,
        2,
        "universal_get_job_status",
        serde_json::json!({"job_id":job_id}),
    );
    assert_eq!(
        status["result"]["structuredContent"]["code"], "job_not_found",
        "workspace B must not see workspace A's job: {status}"
    );
    let listed = call_tool(
        &mut server_b.stdin,
        &mut server_b.reader,
        3,
        "universal_list_jobs",
        serde_json::json!({}),
    );
    assert_eq!(
        listed["result"]["structuredContent"]["jobs"],
        serde_json::json!([])
    );
    send(
        &mut server_b.stdin,
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":4,
            "method":"resources/read",
            "params":{"uri":format!("universal://jobs/{job_id}")}
        }),
    );
    let resource = receive(&mut server_b.reader);
    assert_eq!(
        resource["error"]["code"], -32002,
        "the job resource must not resolve in another workspace: {resource}"
    );
    server_b.shutdown();
    std::fs::remove_dir_all(root_a).unwrap();
    std::fs::remove_dir_all(root_b).unwrap();
}

#[test]
fn a_failed_job_can_be_retried_in_the_same_server_session() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("models.ts"), "export const notAnInterface = 1;").unwrap();

    let mut server = spawn_server(&root, &state_root, true);
    let started = call_tool(
        &mut server.stdin,
        &mut server.reader,
        2,
        "universal_start_conversion",
        serde_json::json!({"source":"source","output":"generated","toml":DTO_SPEC}),
    );
    let job_id = started["result"]["structuredContent"]["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut id = 2;
    let terminal = wait_for_terminal_job(&mut server, &mut id, &job_id);
    assert_eq!(terminal["job"]["status"], "failed", "{terminal}");

    id += 1;
    let retried = call_tool(
        &mut server.stdin,
        &mut server.reader,
        id,
        "universal_retry_job",
        serde_json::json!({"job_id":job_id}),
    );
    let retried = &retried["result"]["structuredContent"];
    assert_eq!(retried["ok"], true, "{retried}");
    assert_eq!(retried["status"], "started");
    let retried_id = retried["job_id"].as_str().unwrap().to_string();
    assert_ne!(retried_id, job_id);
    let retried_terminal = wait_for_terminal_job(&mut server, &mut id, &retried_id);
    assert_eq!(retried_terminal["job"]["status"], "failed");

    id += 1;
    let unknown = call_tool(
        &mut server.stdin,
        &mut server.reader,
        id,
        "universal_retry_job",
        serde_json::json!({"job_id":"mcp-does-not-exist"}),
    );
    assert_eq!(
        unknown["result"]["structuredContent"]["code"],
        "job_not_found"
    );
    server.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

const MODULE_SPEC: &str = "schema_version = 1\n[project]\nname = \"mcp-module-dispatch\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n";

#[test]
fn module_job_dispatches_an_explicit_source_language() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("calc.py"),
        "def double(value: int) -> int:\n    return value * 2\n",
    )
    .unwrap();

    let mut server = spawn_server(&root, &state_root, true);
    let started = call_tool(
        &mut server.stdin,
        &mut server.reader,
        2,
        "universal_start_conversion",
        serde_json::json!({
            "source":"source",
            "output":"generated",
            "toml":MODULE_SPEC,
            "source_language":"python"
        }),
    );
    let started = &started["result"]["structuredContent"];
    assert_eq!(started["ok"], true, "{started}");
    let job_id = started["job_id"].as_str().unwrap().to_string();
    let mut id = 2;
    let terminal = wait_for_terminal_job(&mut server, &mut id, &job_id);
    assert_eq!(terminal["job"]["status"], "succeeded", "{terminal}");

    id += 1;
    let result = call_tool(
        &mut server.stdin,
        &mut server.reader,
        id,
        "universal_get_job_result",
        serde_json::json!({"job_id":job_id}),
    );
    let result = &result["result"]["structuredContent"]["result"];
    assert_eq!(result["target"], "rust-module", "{result}");
    assert!(
        result["output_cache_status"].is_string(),
        "per-file cache status must be reported: {result}"
    );
    assert!(
        result["output_cache_files"]
            .as_array()
            .is_some_and(|files| !files.is_empty()),
        "per-file cache decisions must be reported: {result}"
    );
    let output = root.join("generated");
    assert!(output.join("backend/calc.rs").is_file());
    assert!(output.join("backend/lib.rs").is_file());
    server.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn module_job_rejects_undispatchable_plugin_arguments_with_structured_errors() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface Model { id: string; }\n",
    )
    .unwrap();
    let mut server = spawn_server(&root, &state_root, true);
    let mut id = 1;
    let start = |server: &mut ServerHandle, id: &mut u64, arguments: serde_json::Value| {
        *id += 1;
        let response = call_tool(
            &mut server.stdin,
            &mut server.reader,
            *id,
            "universal_start_conversion",
            arguments,
        );
        response["result"]["structuredContent"].clone()
    };

    // DTO conversion has no plugin stage.
    let dto = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"dto-generated","toml":DTO_SPEC,
            "validator_plugin":"missing-validator"
        }),
    );
    assert_eq!(dto["code"], "unsupported_job", "{dto}");

    // Unknown installed-plugin IDs are rejected before a job exists.
    let unknown = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"module-generated","toml":MODULE_SPEC,
            "frontend_plugin":"missing-frontend"
        }),
    );
    assert_eq!(unknown["code"], "plugin_not_found", "{unknown}");

    // Two arguments cannot both select the source frontend.
    let conflicting = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"module-generated","toml":MODULE_SPEC,
            "source_language":"python","frontend_plugin":"missing-frontend"
        }),
    );
    assert_eq!(conflicting["code"], "invalid_arguments", "{conflicting}");

    // A dynamic target without a matching backend_plugin cannot be dispatched.
    let plugin_spec = MODULE_SPEC.replace(
        "language = \"rust\"\nframework = \"module\"",
        "language = \"python\"\nframework = \"plugin:missing-backend\"",
    );
    let unavailable = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"module-generated","toml":plugin_spec
        }),
    );
    assert_eq!(
        unavailable["code"], "plugin_dispatch_unavailable",
        "{unavailable}"
    );

    // An unknown backend ID for that target is rejected as not installed.
    let unknown_backend = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"module-generated","toml":plugin_spec,
            "backend_plugin":"missing-backend"
        }),
    );
    assert_eq!(
        unknown_backend["code"], "plugin_not_found",
        "{unknown_backend}"
    );

    // A backend ID that does not match the spec target is rejected.
    let mismatched = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"module-generated","toml":plugin_spec,
            "backend_plugin":"other-backend"
        }),
    );
    assert_eq!(mismatched["code"], "invalid_arguments", "{mismatched}");

    server.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn v2_multi_output_job_publishes_all_outputs_atomically() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let mut server = spawn_server(&root, &state_root, true);
    let started = call_tool(
        &mut server.stdin,
        &mut server.reader,
        2,
        "universal_start_conversion",
        serde_json::json!({
            "source":"source",
            "output":"generated",
            "outputs":[
                {"id":"python","language":"python","framework":"dataclasses","directory":"python"},
                {"id":"rust","language":"rust","framework":"module","directory":"rust"}
            ],
            "sources":["typescript"]
        }),
    );
    let started = &started["result"]["structuredContent"];
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(started["status"], "started", "{started}");
    let job_id = started["job_id"].as_str().unwrap().to_string();
    let mut id = 2;
    let terminal = wait_for_terminal_job(&mut server, &mut id, &job_id);
    assert_eq!(terminal["job"]["status"], "succeeded", "{terminal}");

    id += 1;
    let result = call_tool(
        &mut server.stdin,
        &mut server.reader,
        id,
        "universal_get_job_result",
        serde_json::json!({"job_id":job_id}),
    );
    let result = &result["result"]["structuredContent"]["result"];
    assert_eq!(result["conversion"], "v2-multi-output", "{result}");
    assert_eq!(result["outputs"].as_array().unwrap().len(), 2, "{result}");
    let output = root.join("generated");
    assert!(
        output.join("python/m.py").is_file(),
        "python output missing"
    );
    assert!(output.join("rust/lib.rs").is_file(), "rust output missing");
    assert!(output.join("rust/Cargo.toml").is_file());
    server.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn v2_multi_output_job_rejects_invalid_outputs_before_queueing() {
    let root = temporary_root();
    let state_root = root.join(".test-user-state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("m.ts"),
        "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
    )
    .unwrap();
    let mut server = spawn_server(&root, &state_root, true);
    let mut id = 1;
    let start = |server: &mut ServerHandle, id: &mut u64, arguments: serde_json::Value| {
        *id += 1;
        let response = call_tool(
            &mut server.stdin,
            &mut server.reader,
            *id,
            "universal_start_conversion",
            arguments,
        );
        response["result"]["structuredContent"].clone()
    };

    // Duplicate directories are rejected case-insensitively.
    let duplicate_dir = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[
                {"id":"a","language":"rust","directory":"Out"},
                {"id":"b","language":"go","directory":"out"}
            ]
        }),
    );
    assert_eq!(
        duplicate_dir["code"], "invalid_arguments",
        "{duplicate_dir}"
    );
    assert_ne!(duplicate_dir["ok"], true, "{duplicate_dir}");

    // Traversal directories are rejected.
    let traversal = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[{"id":"a","language":"rust","directory":"../escape"}]
        }),
    );
    assert_eq!(traversal["code"], "invalid_arguments", "{traversal}");

    // Backslash directories are rejected.
    let backslash = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[{"id":"a","language":"rust","directory":"a\\b"}]
        }),
    );
    assert_eq!(backslash["code"], "invalid_arguments", "{backslash}");

    // Duplicate ids are rejected.
    let duplicate_id = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[
                {"id":"same","language":"rust","directory":"rust"},
                {"id":"same","language":"go","directory":"go"}
            ]
        }),
    );
    assert_eq!(duplicate_id["code"], "invalid_arguments", "{duplicate_id}");

    // Version-1 plugin hooks are not accepted on version-2 jobs.
    let hooked = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[{"id":"a","language":"rust","directory":"rust"}],
            "validator_plugin":"some-validator"
        }),
    );
    assert_eq!(hooked["code"], "unsupported_job", "{hooked}");

    // source_language is likewise a version-1 hook on version-2 jobs.
    let hooked_language = start(
        &mut server,
        &mut id,
        serde_json::json!({
            "source":"source","output":"generated",
            "outputs":[{"id":"a","language":"rust","directory":"rust"}],
            "source_language":"typescript"
        }),
    );
    assert_eq!(
        hooked_language["code"], "unsupported_job",
        "{hooked_language}"
    );

    assert!(
        !root.join("generated").exists(),
        "rejected v2 jobs must not publish output"
    );
    server.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}
