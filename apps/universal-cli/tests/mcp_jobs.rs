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
