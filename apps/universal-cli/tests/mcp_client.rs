//! Independent MCP client acceptance tests.
//!
//! These drive the `universal` MCP server through the official rmcp client
//! API over child-process stdio, exercising discovery, analysis, planning,
//! SEP-2663 tasks, progress notifications, elicitation, cancellation,
//! failure handling, and restart recovery without relying on server
//! internals.

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, ClientCapabilities, ClientConfig,
    DetailedTask, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability,
    FormElicitationCapability, GetTaskParams, NumberOrString, ProgressNotificationParam,
    ProgressToken, RequestParamsMeta, TaskPayload, TaskStatus,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, MaybeSendFuture, NotificationContext, RequestContext,
    RoleClient, RunningService, ServiceExt,
};
use rmcp::transport::TokioChildProcess;
use rmcp::ClientHandler;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::process::Command;

const CONVERSION_SPEC: &str = "schema_version = 1\n[project]\nname = \"acceptance\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n";

const PYTHON_TO_RUST_SPEC: &str = "schema_version = 1\n[project]\nname = \"python-acceptance\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n";

fn fixture_directory(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn copy_fixture(name: &str, destination: &Path) {
    for entry in std::fs::read_dir(fixture_directory(name)).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

#[derive(Clone, Default)]
struct AcceptanceClient {
    declare_tasks: bool,
    without_elicitation: bool,
    progress: Arc<Mutex<Vec<ProgressNotificationParam>>>,
    elicitations: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for AcceptanceClient {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = if self.declare_tasks {
            ClientCapabilities::builder().enable_tasks().build()
        } else {
            ClientCapabilities::default()
        };
        if !self.without_elicitation {
            capabilities.elicitation =
                Some(ElicitationCapability::new().with_form(FormElicitationCapability::new()));
        }
        let mut info = ClientConfig::default()
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2026_07_28);
        info.capabilities = capabilities;
        info
    }

    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl std::future::Future<Output = ()> + MaybeSendFuture + '_ {
        self.progress.lock().unwrap().push(params);
        std::future::ready(())
    }

    fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl std::future::Future<Output = Result<ElicitResult, rmcp::model::ErrorData>>
           + MaybeSendFuture
           + '_ {
        let message = match &request {
            ElicitRequestParams::FormElicitationParams { message, .. } => message.clone(),
            _ => String::new(),
        };
        self.elicitations.lock().unwrap().push(message);
        let content = serde_json::json!({"target": "rust-struct", "output": "elicited-output"});
        std::future::ready(Ok(
            ElicitResult::new(ElicitationAction::Accept).with_content(content)
        ))
    }
}

type AcceptanceService = RunningService<RoleClient, AcceptanceClient>;

fn temporary_root() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-mcp-client-test-{}-{nonce}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    root.canonicalize().unwrap()
}

fn state_directory_name() -> &'static str {
    if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_STATE_HOME"
    }
}

async fn spawn_client(
    root: &Path,
    state_root: &Path,
    declare_tasks: bool,
) -> (AcceptanceService, AcceptanceClient) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_universal"));
    command
        .args(["mcp", "--stdio", "--allow-new-output"])
        .current_dir(root)
        .env(state_directory_name(), state_root);
    let transport = TokioChildProcess::new(command).unwrap();
    let handler = AcceptanceClient {
        declare_tasks,
        ..Default::default()
    };
    let service = handler.clone().serve(transport).await.unwrap();
    (service, handler)
}

async fn spawn_discover_client(
    root: &Path,
    state_root: &Path,
) -> (AcceptanceService, AcceptanceClient) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_universal"));
    command
        .args(["mcp", "--stdio", "--allow-new-output"])
        .current_dir(root)
        .env(state_directory_name(), state_root);
    let transport = TokioChildProcess::new(command).unwrap();
    let handler = AcceptanceClient::default();
    let service = handler
        .clone()
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    (service, handler)
}

async fn spawn_client_without_elicitation(
    root: &Path,
    state_root: &Path,
) -> (AcceptanceService, AcceptanceClient) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_universal"));
    command
        .args(["mcp", "--stdio", "--allow-new-output"])
        .current_dir(root)
        .env(state_directory_name(), state_root);
    let transport = TokioChildProcess::new(command).unwrap();
    let handler = AcceptanceClient {
        without_elicitation: true,
        ..Default::default()
    };
    let service = handler.clone().serve(transport).await.unwrap();
    (service, handler)
}

fn tool(name: &str, arguments: serde_json::Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_string())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default())
}

async fn call_tool_json(
    client: &AcceptanceService,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    client
        .call_tool(tool(name, arguments))
        .await
        .unwrap()
        .structured_content
        .unwrap_or_else(|| panic!("{name} returned no structured content"))
}

async fn wait_for_task(client: &AcceptanceService, task_id: &str) -> DetailedTask {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let result = client
            .get_task(GetTaskParams::new(task_id))
            .await
            .unwrap_or_else(|error| panic!("tasks/get failed for {task_id}: {error}"));
        if result.task.status().is_terminal() {
            return result.task;
        }
        assert!(
            Instant::now() < deadline,
            "task {task_id} did not reach a terminal state: {:?}",
            result.task
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn task_id_from(response: CallToolResponse) -> String {
    match response {
        CallToolResponse::Task(task) => task.task.task_id,
        other => panic!("expected a task response, got {other:?}"),
    }
}

#[tokio::test]
async fn external_client_runs_a_task_with_progress_and_recovers_it_after_restart() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.rs"),
        "pub struct Example { pub id: String }\n",
    )
    .unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface AcceptanceModel { id: string; }",
    )
    .unwrap();
    let (client, handler) = spawn_client(&root, &state_root, true).await;

    let server_info = client.peer_info().unwrap();
    assert!(
        server_info.capabilities.supports_tasks(),
        "server must advertise the tasks extension"
    );
    assert!(server_info.capabilities.tools.is_some());
    let tools = client.list_all_tools().await.unwrap();
    for required in [
        "universal_analyze_project",
        "universal_create_plan",
        "universal_get_plan",
        "universal_start_conversion",
        "universal_get_conversion_report",
    ] {
        assert!(
            tools.iter().any(|tool| tool.name == required),
            "missing tool {required}"
        );
    }

    let analyzed = client
        .call_tool(tool(
            "universal_analyze_project",
            serde_json::json!({"path":"source"}),
        ))
        .await
        .unwrap();
    assert_eq!(analyzed.structured_content.unwrap()["ok"], true);

    let planned = client
        .call_tool(tool(
            "universal_create_plan",
            serde_json::json!({"path":"source","toml":CONVERSION_SPEC}),
        ))
        .await
        .unwrap();
    let planned = planned.structured_content.unwrap();
    assert_eq!(planned["ok"], true);
    let plan_id = planned["data"]["plan_id"].as_str().unwrap().to_string();
    let retrieved = client
        .call_tool(tool(
            "universal_get_plan",
            serde_json::json!({"plan_id":plan_id,"path":"source"}),
        ))
        .await
        .unwrap();
    assert_eq!(
        retrieved.structured_content.unwrap()["data"]["plan_id"],
        plan_id.as_str()
    );

    let mut start = tool(
        "universal_start_conversion",
        serde_json::json!({
            "source":"source",
            "output":"generated",
            "toml":CONVERSION_SPEC
        }),
    );
    let token = ProgressToken(NumberOrString::Number(7));
    start.set_progress_token(token.clone());
    let task_id = task_id_from(client.call_tool_once(start).await.unwrap());
    let completed = wait_for_task(&client, &task_id).await;
    assert_eq!(completed.status(), TaskStatus::Completed, "{completed:?}");
    match &completed.payload {
        TaskPayload::Completed { result } => {
            assert_eq!(result["structuredContent"]["target"], "rust-struct");
        }
        other => panic!("expected a completed payload, got {other:?}"),
    }
    assert!(root.join("generated/backend/models.rs").is_file());

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let received = handler.progress.lock().unwrap().clone();
        if received.iter().any(|update| update.progress >= 100.0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no progress notification arrived"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.cancel().await.unwrap();
    let (restarted, _) = spawn_client(&root, &state_root, true).await;
    let recovered = restarted
        .get_task(GetTaskParams::new(&task_id))
        .await
        .unwrap();
    assert_eq!(
        recovered.task.status(),
        TaskStatus::Completed,
        "{recovered:?}"
    );
    restarted.cancel().await.unwrap();

    let plan_cache = std::env::temp_dir()
        .join(".universal-cache")
        .join("v1")
        .join(plan_id);
    if plan_cache.exists() {
        std::fs::remove_dir_all(plan_cache).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_client_elicits_missing_conversion_parameters() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface ElicitedModel { id: string; }",
    )
    .unwrap();
    let (client, handler) = spawn_discover_client(&root, &state_root).await;

    let started = client
        .call_tool(tool(
            "universal_start_conversion",
            serde_json::json!({"source":"source"}),
        ))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert!(
        !handler.elicitations.lock().unwrap().is_empty(),
        "the server should have elicited the missing conversion parameters"
    );
    assert_eq!(started["ok"], true, "{started}");
    let job_id = started["job_id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = client
            .call_tool(tool(
                "universal_get_job_status",
                serde_json::json!({"job_id":job_id}),
            ))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        match status["job"]["status"].as_str() {
            Some("succeeded") => break,
            Some("failed" | "cancelled") => panic!("elicited conversion failed: {status}"),
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "elicited conversion did not finish: {status}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        root.join("elicited-output/backend/models.rs").is_file(),
        "the elicited output path should contain generated Rust"
    );

    client.cancel().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_client_observes_failures_and_safe_cancellation() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface CancelModel { id: string; }",
    )
    .unwrap();
    let (client, _handler) = spawn_client(&root, &state_root, true).await;

    let failed_task = task_id_from(
        client
            .call_tool_once(tool(
                "universal_start_conversion",
                serde_json::json!({"output":"failed-output","toml":"invalid"}),
            ))
            .await
            .unwrap(),
    );
    let failed = wait_for_task(&client, &failed_task).await;
    assert_eq!(failed.status(), TaskStatus::Failed, "{failed:?}");
    assert!(!root.join("failed-output").exists());

    let cancelled_task = task_id_from(
        client
            .call_tool_once(tool(
                "universal_start_conversion",
                serde_json::json!({
                    "source":"source",
                    "output":"cancel-output",
                    "toml":CONVERSION_SPEC
                }),
            ))
            .await
            .unwrap(),
    );
    let _ = client
        .cancel_task(CancelTaskParams::new(&cancelled_task))
        .await;
    let terminal = wait_for_task(&client, &cancelled_task).await;
    match terminal.status() {
        TaskStatus::Cancelled => assert!(!root.join("cancel-output").exists()),
        TaskStatus::Completed => assert!(root.join("cancel-output/backend/models.rs").is_file()),
        other => panic!("unexpected terminal task state {other:?}: {terminal:?}"),
    }

    let denied = client
        .call_tool(tool(
            "universal_analyze_project",
            serde_json::json!({"path":".."}),
        ))
        .await
        .unwrap();
    assert_eq!(
        denied.structured_content.unwrap()["code"],
        "path_denied",
        "paths outside the startup root must be denied"
    );

    client.cancel().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_client_runs_the_python_to_rust_acceptance_workflow() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    copy_fixture("python_module", &source);
    let unsupported_source = root.join("unsupported");
    std::fs::create_dir(&unsupported_source).unwrap();
    copy_fixture("python_unsupported", &unsupported_source);
    let (client, handler) = spawn_client(&root, &state_root, true).await;

    // 1-3: negotiated session, capabilities and discovery.
    let server_info = client.peer_info().unwrap();
    assert!(server_info.capabilities.supports_tasks());
    assert!(server_info.capabilities.tools.is_some());
    assert!(server_info.capabilities.resources.is_some());
    assert!(server_info.capabilities.prompts.is_some());
    let resources = client.list_all_resources().await.unwrap();
    assert!(resources
        .iter()
        .any(|resource| resource.uri.contains("capabilities")));
    let templates = client.list_all_resource_templates().await.unwrap();
    assert!(templates
        .iter()
        .any(|template| template.uri_template.contains("jobs")));
    let prompts = client.list_all_prompts().await.unwrap();
    assert!(prompts
        .iter()
        .any(|prompt| prompt.name == "universal_migrate_existing_project"));
    let tools = client.list_all_tools().await.unwrap();
    for required in [
        "universal_analyze_project",
        "universal_check_compatibility",
        "universal_create_plan",
        "universal_get_plan",
        "universal_start_conversion",
        "universal_get_job_status",
        "universal_cancel_job",
        "universal_get_conversion_report",
        "universal_get_diagnostics",
        "universal_approve_plan",
        "universal_restore_backup",
    ] {
        assert!(
            tools.iter().any(|tool| tool.name == required),
            "missing tool {required}"
        );
    }
    let targets = call_tool_json(&client, "universal_list_targets", serde_json::json!({})).await;
    assert!(targets["partial_structural_conversion_pairs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|pair| pair["source"] == "python-modules" && pair["target"] == "rust-module"));
    let capabilities =
        call_tool_json(&client, "universal_get_capabilities", serde_json::json!({})).await;
    assert_eq!(capabilities["mcp_write_operations"], true);

    // 4-5: analyze the checked-in-shape Python fixture and retrieve structure.
    let analyzed = call_tool_json(
        &client,
        "universal_analyze_project",
        serde_json::json!({"path":"source"}),
    )
    .await;
    assert_eq!(analyzed["ok"], true);
    assert_eq!(analyzed["data"]["root"], source.to_string_lossy().as_ref());
    assert!(analyzed["data"]["languages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|language| language["name"] == "Python"));
    assert!(analyzed["data"]["files_scanned"].as_u64().unwrap() >= 1);

    // 6: Python-to-Rust compatibility is advertised as the documented subset.
    let compatibility = call_tool_json(
        &client,
        "universal_check_compatibility",
        serde_json::json!({"source":"python","target":"rust-module"}),
    )
    .await;
    assert_eq!(compatibility["status"], "partial", "{compatibility}");

    // 7: generate and retrieve the conversion plan.
    let planned = call_tool_json(
        &client,
        "universal_create_plan",
        serde_json::json!({"path":"source","toml":PYTHON_TO_RUST_SPEC}),
    )
    .await;
    assert_eq!(planned["ok"], true, "{planned}");
    let plan_id = planned["data"]["plan_id"].as_str().unwrap().to_string();
    let retrieved = call_tool_json(
        &client,
        "universal_get_plan",
        serde_json::json!({"plan_id":plan_id,"path":"source"}),
    )
    .await;
    assert_eq!(retrieved["data"]["plan_id"], plan_id.as_str());

    // 8-10: run a conversion task with a progress token and poll it to completion.
    let mut start = tool(
        "universal_start_conversion",
        serde_json::json!({
            "source":"source",
            "output":"python-generated",
            "toml":PYTHON_TO_RUST_SPEC
        }),
    );
    start.set_progress_token(ProgressToken(NumberOrString::Number(21)));
    let task_id = task_id_from(client.call_tool_once(start).await.unwrap());
    let completed = wait_for_task(&client, &task_id).await;
    assert_eq!(completed.status(), TaskStatus::Completed, "{completed:?}");
    match &completed.payload {
        TaskPayload::Completed { result } => {
            assert_eq!(result["structuredContent"]["target"], "rust-module");
        }
        other => panic!("expected a completed payload, got {other:?}"),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let received = handler.progress.lock().unwrap().clone();
        if received.iter().any(|update| update.progress >= 100.0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no progress notification arrived"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // A plan ID cannot be used to read a plan from an unrelated source tree.
    let mismatched = call_tool_json(
        &client,
        "universal_get_plan",
        serde_json::json!({"plan_id":plan_id,"path":"python-generated"}),
    )
    .await;
    assert_eq!(mismatched["code"], "plan_source_mismatch", "{mismatched}");

    // 11: retrieve manifest, diagnostics, provenance and report artifacts.
    let report = call_tool_json(
        &client,
        "universal_get_conversion_report",
        serde_json::json!({"path":"python-generated"}),
    )
    .await;
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(
        report["artifacts"]["universal.manifest.json"]["status"],
        "converted"
    );
    assert!(report["artifacts"]["diagnostics.json"].is_array());
    assert!(report["artifacts"]["provenance.json"].is_object());
    assert!(report["artifacts"]["universal-report.md"].is_string());
    let diagnostics = call_tool_json(
        &client,
        "universal_get_diagnostics",
        serde_json::json!({"path":"python-generated"}),
    )
    .await;
    assert_eq!(diagnostics["ok"], true, "{diagnostics}");
    let validated = call_tool_json(
        &client,
        "universal_validate_output",
        serde_json::json!({"path":"python-generated"}),
    )
    .await;
    assert_eq!(validated["rust_backend_present"], true, "{validated}");
    let recorded = call_tool_json(
        &client,
        "universal_get_validation_results",
        serde_json::json!({"path":"python-generated"}),
    )
    .await;
    assert_eq!(recorded["ok"], true, "{recorded}");
    assert_eq!(recorded["build_status"], "not-run");

    // 12: the generated Rust is real and compiles with the local toolchain.
    let generated = root.join("python-generated/backend/models.rs");
    assert!(generated.is_file(), "missing generated Rust");
    let compile = std::process::Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--emit=metadata",
            "--crate-name=universal_python_acceptance",
            "--out-dir",
        ])
        .arg(&root)
        .arg(&generated)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "generated Rust did not compile: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    // 13: unsupported Python is refused with a failed task and no output.
    let unsupported_task = task_id_from(
        client
            .call_tool_once(tool(
                "universal_start_conversion",
                serde_json::json!({
                    "source":"unsupported",
                    "output":"unsupported-output",
                    "toml":PYTHON_TO_RUST_SPEC
                }),
            ))
            .await
            .unwrap(),
    );
    let unsupported = wait_for_task(&client, &unsupported_task).await;
    assert_eq!(unsupported.status(), TaskStatus::Failed, "{unsupported:?}");
    assert!(!root.join("unsupported-output").exists());

    // 14: cancellation is honored at a safe boundary.
    let cancelled_task = task_id_from(
        client
            .call_tool_once(tool(
                "universal_start_conversion",
                serde_json::json!({
                    "source":"source",
                    "output":"cancel-output",
                    "toml":PYTHON_TO_RUST_SPEC
                }),
            ))
            .await
            .unwrap(),
    );
    let _ = client
        .cancel_task(CancelTaskParams::new(&cancelled_task))
        .await;
    let terminal = wait_for_task(&client, &cancelled_task).await;
    match terminal.status() {
        TaskStatus::Cancelled => assert!(!root.join("cancel-output").exists()),
        TaskStatus::Completed => assert!(root.join("cancel-output").is_dir()),
        other => panic!("unexpected terminal task state {other:?}: {terminal:?}"),
    }

    // 16: workspace and output-root confinement.
    let outside_output = task_id_from(
        client
            .call_tool_once(tool(
                "universal_start_conversion",
                serde_json::json!({
                    "source":"source",
                    "output":"../escape",
                    "toml":PYTHON_TO_RUST_SPEC
                }),
            ))
            .await
            .unwrap(),
    );
    let outside_output = wait_for_task(&client, &outside_output).await;
    assert_eq!(outside_output.status(), TaskStatus::Failed);
    match &outside_output.payload {
        TaskPayload::Failed { error } => {
            assert!(format!("{error:?}").contains("path_denied"), "{error:?}");
        }
        other => panic!("expected a failed payload, got {other:?}"),
    }
    assert!(!root.parent().unwrap().join("escape").exists());
    let denied_source = call_tool_json(
        &client,
        "universal_analyze_project",
        serde_json::json!({"path":".."}),
    )
    .await;
    assert_eq!(denied_source["code"], "path_denied");

    // 17: an MCP client cannot approve its own destructive action.
    std::fs::create_dir(root.join("backup")).unwrap();
    std::fs::create_dir(root.join("restored")).unwrap();
    let challenge = call_tool_json(
        &client,
        "universal_approve_plan",
        serde_json::json!({
            "action":"restore-backup",
            "exact_target":"backup=backup\ndestination=restored"
        }),
    )
    .await;
    assert_eq!(challenge["status"], "approval-required", "{challenge}");
    let challenge_id = challenge["approval_challenge"]["challenge_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pending = call_tool_json(
        &client,
        "universal_approve_plan",
        serde_json::json!({"challenge_id":challenge_id}),
    )
    .await;
    assert_eq!(pending["status"], "pending", "{pending}");
    let rejected = call_tool_json(
        &client,
        "universal_restore_backup",
        serde_json::json!({
            "backup_id":"backup",
            "destination":"restored",
            "challenge_id":challenge_id
        }),
    )
    .await;
    assert_eq!(rejected["code"], "approval_rejected", "{rejected}");

    // 18: malformed requests fail safely.
    let malformed = call_tool_json(
        &client,
        "universal_check_compatibility",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(malformed["code"], "invalid_arguments");
    let invalid_plan = call_tool_json(
        &client,
        "universal_get_plan",
        serde_json::json!({"plan_id":"../escape"}),
    )
    .await;
    assert_eq!(invalid_plan["code"], "invalid_arguments");

    // 15: a restarted server recovers the completed task from persisted state.
    client.cancel().await.unwrap();
    let (restarted, _) = spawn_client(&root, &state_root, true).await;
    let recovered = restarted
        .get_task(GetTaskParams::new(&task_id))
        .await
        .unwrap();
    assert_eq!(
        recovered.task.status(),
        TaskStatus::Completed,
        "{recovered:?}"
    );
    restarted.cancel().await.unwrap();

    let plan_cache = std::env::temp_dir()
        .join(".universal-cache")
        .join("v1")
        .join(plan_id);
    if plan_cache.exists() {
        std::fs::remove_dir_all(plan_cache).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_client_without_elicitation_capability_gets_an_explicit_argument_error() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface NoElicit { id: string; }",
    )
    .unwrap();
    let (client, handler) = spawn_client_without_elicitation(&root, &state_root).await;

    let response = call_tool_json(
        &client,
        "universal_start_conversion",
        serde_json::json!({"source":"source"}),
    )
    .await;
    assert_eq!(response["code"], "invalid_arguments", "{response}");
    assert!(
        response["error"]
            .as_str()
            .unwrap_or_default()
            .contains("does not support form elicitation"),
        "{response}"
    );
    assert!(
        handler.elicitations.lock().unwrap().is_empty(),
        "the server must not elicit from a client that did not advertise form elicitation"
    );
    assert!(!root.join("elicited-output").exists());

    client.cancel().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_client_previews_plans_and_reads_validation_evidence_without_writing() {
    let root = temporary_root();
    let state_root = root.join("state");
    let source = root.join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("models.ts"),
        "export interface PreviewModel { id: string; }",
    )
    .unwrap();
    let output = root.join("output");
    std::fs::create_dir(&output).unwrap();
    std::fs::write(
        output.join("universal.manifest.json"),
        r#"{"schema_version":1,"status":"converted","operation":"typescript-interface-to-rust-struct","target":"rust-struct","build_status":"passed","test_status":"not-run"}"#,
    )
    .unwrap();
    std::fs::write(output.join("diagnostics.json"), "[]").unwrap();
    std::fs::write(
        output.join("provenance.json"),
        r#"{"schema_version":1,"operation":"typescript-interface-to-rust-struct"}"#,
    )
    .unwrap();
    std::fs::write(output.join("universal-report.md"), "# Report").unwrap();
    let (client, _handler) = spawn_client(&root, &state_root, false).await;

    let preview = call_tool_json(
        &client,
        "universal_preview_changes",
        serde_json::json!({"path":"source","toml":CONVERSION_SPEC}),
    )
    .await;
    assert_eq!(preview["status"], "previewed", "{preview}");
    assert_eq!(preview["compatibility"], "partial");
    assert!(preview["operations"]
        .as_array()
        .is_some_and(|items| !items.is_empty()));
    assert!(preview["diagnostics"].is_array());
    assert!(preview["dependency_mappings"].is_array());

    let dependencies = call_tool_json(
        &client,
        "universal_list_dependency_actions",
        serde_json::json!({"path":"source","toml":CONVERSION_SPEC}),
    )
    .await;
    assert_eq!(
        dependencies["dependency_actions"],
        serde_json::json!([]),
        "no dependency installation action exists"
    );
    assert!(dependencies["dependency_mappings"].is_array());

    let validation = call_tool_json(
        &client,
        "universal_get_validation_results",
        serde_json::json!({"path":"output"}),
    )
    .await;
    assert_eq!(validation["ok"], true, "{validation}");
    assert_eq!(validation["build_status"], "passed");
    assert_eq!(validation["test_status"], "not-run");
    assert_eq!(validation["target"], "rust-struct");

    let provenance = call_tool_json(
        &client,
        "universal_get_provenance",
        serde_json::json!({"path":"output"}),
    )
    .await;
    assert_eq!(provenance["ok"], true, "{provenance}");
    assert_eq!(
        provenance["provenance"]["operation"],
        "typescript-interface-to-rust-struct"
    );

    client.cancel().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
