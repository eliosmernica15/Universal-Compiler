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

#[derive(Clone, Default)]
struct AcceptanceClient {
    declare_tasks: bool,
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
        capabilities.elicitation =
            Some(ElicitationCapability::new().with_form(FormElicitationCapability::new()));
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
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        ".universal-mcp-client-test-{}-{nonce}",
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

fn tool(name: &str, arguments: serde_json::Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_string())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default())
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
            serde_json::json!({"plan_id":plan_id}),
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
