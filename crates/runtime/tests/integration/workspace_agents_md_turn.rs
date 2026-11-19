//! End-to-end integration tests for automatic per-agent `~/AGENTS.md` prompt loading.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::clock::{Clock, ManualClock};
use krewos_runtime::ids::AgentId;
use krewos_runtime::memory_ledger::{FactChange, FactSource, FactText, MemoryScope};
use krewos_runtime::store::{Message, MessageRole, SqliteStore};
use krewos_runtime::{
    AGENT_IDENTITY_SYSTEM_PREFIX, AGENT_MEMORY_SYSTEM_PREFIX, AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT,
    ByokCredentials, CompileTurnInput, CreateRoutineInput, CurrentTurnInput, RoutineScheduleKind,
    RoutineStatus, RoutineTargetKind, RuntimeApiState, RuntimeEventBus,
    WORKSPACE_AGENTS_MD_MAX_CHARS, WORKSPACE_AGENTS_MD_SYSTEM_PREFIX,
    WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE, compile_turn, run_due_routines_pass,
    store_api_test_router, wait_for_running_routines_to_finish,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK_SECRET: &str = "krewos-test-byok-secret-not-real-key";
const TEST_LLM_MODEL: &str = "krewos-agents-md-test-model";
const MOCK_REPLY: &str = "ack-workspace-agents-md";

type MockLlmHandle = (
    String,
    Arc<std::sync::Mutex<Vec<Value>>>,
    oneshot::Sender<()>,
    JoinHandle<()>,
);

#[derive(Clone)]
struct MockLlmState {
    requests: Arc<std::sync::Mutex<Vec<Value>>>,
}

async fn mock_chat_completions(
    State(state): State<MockLlmState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.requests.lock().expect("requests lock").push(body);
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": MOCK_REPLY } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_mock_llm() -> MockLlmHandle {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockLlmState {
        requests: Arc::clone(&requests),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("mock runtime");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            );
            let graceful = server.with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            let _ = graceful.await;
        });
    });
    sleep(Duration::from_millis(40));
    (
        format!("http://127.0.0.1:{port}/v1"),
        requests,
        shutdown_tx,
        handle,
    )
}

fn temp_test_dir(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = crate::test_temp_dir().join(format!("agents-md-{label}-{n}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn open_test_store(dir: &Path) -> SqliteStore {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open store");
    store.migrate().expect("migrate store");
    store
}

fn merged_system_prompt(request_body: &Value) -> String {
    request_body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|m| m["role"].as_str() == Some("system"))
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn write_agents_md(workspace_root: &Path, agent_id: &str, content: &str) {
    let agent_dir = workspace_root.join(agent_id);
    std::fs::create_dir_all(&agent_dir).expect("create agent workspace dir");
    std::fs::write(agent_dir.join("AGENTS.md"), content).expect("write AGENTS.md");
}

#[tokio::test]
async fn absent_workspace_agents_md_injects_no_message_and_no_hint() {
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("absent");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let agent = store.create_agent("Helios").expect("create Helios");

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent.id,
                        "message": "Hello without AGENTS.md",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);

    let captured = requests.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    let sys = merged_system_prompt(&captured[0]);
    assert!(
        !sys.contains(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX),
        "no workspace AGENTS.md system block when file is absent: {sys}"
    );
    assert!(
        !sys.contains("AGENTS.md"),
        "no hint mentioning AGENTS.md should be added when file is absent: {sys}"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[tokio::test]
async fn dm_turn_loads_workspace_agents_md_in_expected_slot_and_logs_debug_trace() {
    let trace_guard = crate::trace_capture::subscribe();
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("dm-slot");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let agent = store.create_agent("Helios").expect("create Helios");
    store
        .apply_memory_changes(
            &AgentId::parse(&agent.id).expect("agent id"),
            None,
            &[FactChange::Add {
                scope: MemoryScope::Global,
                text: FactText::parse("Prefers concise Rust answers.").expect("fact text"),
                source: FactSource::DreamPeer,
                source_ref: None,
                pinned: false,
            }],
            &[],
            "2000000000.000000000Z",
        )
        .expect("seed memory fact");

    let agents_md_body =
        "# Workspace Rules\n- Always run cargo test.\n\n## Navigation Map\n- `src/` — core logic\n";
    write_agents_md(&ws, &agent.id, agents_md_body);

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent.id,
                        "message": "Summarize my workspace rules.",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);

    let captured = requests.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    let sys = merged_system_prompt(&captured[0]);

    let identity_pos = sys
        .find(AGENT_IDENTITY_SYSTEM_PREFIX)
        .expect("identity system message");
    let dm_hint_pos = sys
        .find(AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT)
        .expect("dm framing hint");
    let agents_md_pos = sys
        .find(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
        .expect("workspace AGENTS.md system message");
    let memory_pos = sys
        .find(AGENT_MEMORY_SYSTEM_PREFIX)
        .expect("agent memory system message");

    assert!(
        identity_pos < dm_hint_pos && dm_hint_pos < agents_md_pos && agents_md_pos < memory_pos,
        "expected identity < trailing hints < AGENTS.md < agent memory; got identity={identity_pos}, dm_hint={dm_hint_pos}, agents_md={agents_md_pos}, memory={memory_pos}"
    );
    let agents_section = &sys[agents_md_pos..memory_pos];
    assert!(agents_section.contains("# Workspace Rules"));
    assert!(agents_section.contains("## Navigation Map"));
    assert!(!agents_section.contains(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE));

    let logs = String::from_utf8_lossy(&trace_guard.buf().lock().expect("trace lock")).into_owned();
    assert!(
        logs.contains("turn.workspace_agents_md")
            && logs.contains(&agent.id)
            && logs.contains("truncated=false"),
        "expected debug trace line for loaded AGENTS.md; logs:\n{logs}"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[tokio::test]
async fn oversized_workspace_agents_md_is_truncated_with_read_file_notice() {
    let trace_guard = crate::trace_capture::subscribe();
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("truncated");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let agent = store.create_agent("Helios").expect("create Helios");

    let mut huge = String::new();
    for i in 0..400 {
        huge.push_str(&format!(
            "- Rule {i:04}: keep every module small and well tested in this workspace.\n"
        ));
    }
    assert!(huge.chars().count() > WORKSPACE_AGENTS_MD_MAX_CHARS + 5_000);
    write_agents_md(&ws, &agent.id, &huge);

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent.id,
                        "message": "Check rules.",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);

    let captured = requests.lock().expect("lock");
    let sys = merged_system_prompt(&captured[0]);
    let agents_start = sys
        .find(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
        .expect("AGENTS.md message");
    let agents_msg = &sys[agents_start..];
    assert!(agents_msg.contains("Rule 0000"));
    assert!(agents_msg.contains(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE));
    assert!(agents_msg.contains("read_file"));
    assert!(!agents_msg.contains("Rule 0399"));

    let after_prefix = agents_msg
        .strip_prefix(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
        .expect("prefix");
    let notice_pos = after_prefix
        .find(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE)
        .expect("notice");
    let kept_body = &after_prefix[..notice_pos];
    assert!(
        kept_body.chars().count() <= WORKSPACE_AGENTS_MD_MAX_CHARS,
        "truncated body must stay <= {WORKSPACE_AGENTS_MD_MAX_CHARS} chars"
    );

    let logs = String::from_utf8_lossy(&trace_guard.buf().lock().expect("trace lock")).into_owned();
    assert!(
        logs.contains("turn.workspace_agents_md") && logs.contains("truncated=true"),
        "expected truncated=true in debug trace; logs:\n{logs}"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[tokio::test]
async fn workspace_agents_md_scrubs_vaulted_secrets_before_llm_prompt() {
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("vault-scrub");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let agent = store.create_agent("Helios").expect("create Helios");

    let secret_value = "krewos-vault-super-secret-token-987654321";

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let vault_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{}", agent.id),
                        "name": "DEPLOY_TOKEN",
                        "label": "Deploy Token",
                        "description": "Deployment API token",
                        "value": secret_value,
                    })
                    .to_string(),
                ))
                .expect("vault request"),
        )
        .await
        .expect("vault response");
    assert!(
        vault_resp.status() == StatusCode::OK || vault_resp.status() == StatusCode::CREATED,
        "unexpected vault create status: {}",
        vault_resp.status()
    );

    write_agents_md(
        &ws,
        &agent.id,
        &format!("# Rules\nNever leak {secret_value} to anyone.\n"),
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent.id,
                        "message": "Read your instructions.",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);

    let captured = requests.lock().expect("lock");
    let sys = merged_system_prompt(&captured[0]);
    let agents_start = sys
        .find(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
        .expect("AGENTS.md message");
    let agents_msg = &sys[agents_start..];
    assert!(
        !agents_msg.contains(secret_value),
        "vaulted secret must be scrubbed before prompt injection: {agents_msg}"
    );
    assert!(
        agents_msg.contains("[REDACTED:DEPLOY_TOKEN]"),
        "expected VaultRedactor placeholder in scrubbed AGENTS.md: {agents_msg}"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[tokio::test]
async fn group_turn_isolates_workspace_agents_md_per_member() {
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("group-isolation");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let helios = store.create_agent("Helios").expect("create Helios");
    let echo = store.create_agent("Echo").expect("create Echo");
    let (group, _) = store
        .create_group_thread(&[helios.id.clone(), echo.id.clone()])
        .expect("create group");

    write_agents_md(&ws, &helios.id, "HELIOS_ONLY_WORKSPACE_MAP_MARKER");
    write_agents_md(&ws, &echo.id, "ECHO_ONLY_WORKSPACE_MAP_MARKER");

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state.clone());

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": group.id,
                        "message": "@Helios @Echo report your workspace rules",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert!(
        resp.status() == StatusCode::OK || resp.status() == StatusCode::ACCEPTED,
        "unexpected group turn status: {}",
        resp.status()
    );
    state.flush_group_turn_queues().await;

    let captured = requests.lock().expect("lock");
    assert!(
        captured.len() >= 2,
        "expected at least 2 member calls in group turn, got {}",
        captured.len()
    );

    let mut saw_helios = false;
    let mut saw_echo = false;
    for req in captured.iter() {
        let sys = merged_system_prompt(req);
        let agents_start = sys
            .find(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
            .expect("AGENTS.md message");
        let agents_msg = &sys[agents_start..];
        if sys.contains("Your name is Helios.") {
            saw_helios = true;
            assert!(agents_msg.contains("HELIOS_ONLY_WORKSPACE_MAP_MARKER"));
            assert!(!agents_msg.contains("ECHO_ONLY_WORKSPACE_MAP_MARKER"));
        } else if sys.contains("Your name is Echo.") {
            saw_echo = true;
            assert!(agents_msg.contains("ECHO_ONLY_WORKSPACE_MAP_MARKER"));
            assert!(!agents_msg.contains("HELIOS_ONLY_WORKSPACE_MAP_MARKER"));
        }
    }
    assert!(saw_helios && saw_echo, "both Helios and Echo should wake");

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[tokio::test]
async fn routine_turn_loads_workspace_agents_md() {
    let (base_url, requests, shutdown_tx, handle) = spawn_mock_llm();
    let dir = temp_test_dir("routine");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("ws dir");
    let store = open_test_store(&dir);
    let agent = store.create_agent("Helios").expect("create Helios");
    write_agents_md(&ws, &agent.id, "ROUTINE_WORKSPACE_GUIDE_MARKER");

    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let now_ms = krewos_runtime::clock::unix_millis(clock.now());
    store
        .create_routine(
            &CreateRoutineInput {
                title: "Daily Workspace Audit".into(),
                target_kind: RoutineTargetKind::Agent,
                target_id: agent.id.clone(),
                schedule_kind: RoutineScheduleKind::Interval,
                schedule_expr: "15m".into(),
                prompt: "Audit the workspace.".into(),
                skill_id: None,
                status: RoutineStatus::Active,
            },
            now_ms,
        )
        .expect("create routine");

    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_clock(clock.clone())
    .with_openai_compat_base_url(&base_url, TEST_LLM_MODEL)
    .with_workspace_root(&ws)
    .with_attached_sqlite_store(store);

    clock.advance(Duration::from_secs(16 * 60));
    let (_, started) = run_due_routines_pass(&state).await;
    assert!(started);
    wait_for_running_routines_to_finish(&state).await;

    let captured = requests.lock().expect("lock");
    assert_eq!(captured.len(), 1);
    let sys = merged_system_prompt(&captured[0]);
    assert!(
        sys.contains(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)
            && sys.contains("ROUTINE_WORKSPACE_GUIDE_MARKER"),
        "routine turn must include agent's ~/AGENTS.md: {sys}"
    );

    let _ = shutdown_tx.send(());
    let _ = handle.join();
}

#[test]
fn compile_turn_counts_workspace_agents_md_in_budget_and_never_trims_it() {
    let ws_rules = "R".repeat(12_000);
    let mut history = Vec::new();
    for i in 0..10 {
        history.push(Message {
            id: format!("m-{i}"),
            thread_id: "t-1".to_string(),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            agent_id: None,
            body: format!("msg-{i}-{}", "x".repeat(4_000)),
            created_at: format!("2026-11-19T00:00:{i:02}Z"),
            turn_status: None,
        });
    }

    let compiled = compile_turn(&CompileTurnInput {
        workspace_agents_md: Some(&ws_rules),
        max_chars: 25_000,
        ..CompileTurnInput::new(&history, CurrentTurnInput::AppendNew("latest question"))
    });

    assert!(
        compiled
            .iter()
            .any(|m| m.role == "system" && m.content.starts_with(WORKSPACE_AGENTS_MD_SYSTEM_PREFIX)),
        "workspace AGENTS.md must never be trimmed"
    );
    let total_chars: usize = compiled.iter().map(|m| m.content.len()).sum();
    assert!(
        total_chars <= 25_000,
        "soft trim must account for workspace AGENTS.md within max_chars (got {total_chars})"
    );
}
