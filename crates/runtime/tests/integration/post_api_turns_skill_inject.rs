//! Workspace skill discovery + `POST /api/turns` optional `skill_id` + `GET /api/skills`.
//!
//! Skills live on disk under `<workspace_root>/<agent_id>/.agents/skills/<SKILL>/SKILL.md`.
//! BYOK server-only; no new bus discriminants; stub LLM tests-only.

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
use http_body_util::BodyExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::store::{MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{
    AGENT_IDENTITY_SYSTEM_PREFIX, AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT,
    AVAILABLE_SKILLS_SYSTEM_PREFIX, ByokCredentials, INGRESS_PARENT_MESSAGE_ID, PostTurnBody,
    RuntimeApiState, RuntimeEventBus, SKILL_NOT_FOUND_DETAIL,
    agent_loop::{assistant_message_delta, missing_byok_agent_status, running_agent_status},
    events_test_router_state, skill_instructions_for_agent, skill_not_found_agent_status,
    store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SKILLS_PATH: &str = "/api/skills";
const SSE_PATH: &str = "/api/events";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const MOCK_ASSISTANT_REPLY: &str = "mock-skill-inject-assistant";

const SKILL_ENV_SETUP_ID: &str = "env-setup";
const SKILL_ENV_SETUP_BODY: &str =
    "Follow environment setup best practices: verify rustc, cargo test, and local env files.";
const SKILL_SECRET_PROBE_ID: &str = "red-secret-shaped";
const SKILL_EMPTY_BODY_ID: &str = "red-empty-body";
const SKILL_SECRET_SENTINEL: &str = "sk-red-skill-sentinel-not-a-real-key";

type OpenRouterMockHandle = (
    String,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Option<Value>>>,
    oneshot::Sender<()>,
    JoinHandle<()>,
);

#[derive(Clone)]
struct MockOpenAiState {
    request_count: Arc<AtomicUsize>,
    last_request_body: Arc<std::sync::Mutex<Option<Value>>>,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    *state.last_request_body.lock().expect("body lock") = Some(body.clone());

    assert_eq!(
        body.get("model").and_then(|v| v.as_str()),
        Some(TEST_LLM_MODEL),
        "skill inject path must use configured model"
    );

    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": MOCK_ASSISTANT_REPLY } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_openrouter_mock() -> OpenRouterMockHandle {
    let request_count = Arc::new(AtomicUsize::new(0));
    let last_request_body = Arc::new(std::sync::Mutex::new(None));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        request_count: Arc::clone(&request_count),
        last_request_body: Arc::clone(&last_request_body),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("mock runtime");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            );
            let graceful = server.with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = graceful.await {
                eprintln!("mock openrouter: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    (
        format!("http://127.0.0.1:{port}/v1"),
        request_count,
        last_request_body,
        shutdown_tx,
        server,
    )
}

fn app_with_mock_and_workspace(
    base_url: &str,
    store: Option<SqliteStore>,
    workspace_root: &Path,
) -> axum::Router {
    let bus = RuntimeEventBus::new();
    let mut state =
        RuntimeApiState::with_server_byok(bus, ByokCredentials::new("llm", TEST_BYOK_SECRET))
            .with_openai_compat_base_url(base_url, TEST_LLM_MODEL)
            .with_workspace_root(workspace_root);
    if let Some(store) = store {
        state = state.with_attached_sqlite_store(store);
    }
    store_api_test_router(state)
}

fn temp_test_dir(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = crate::test_temp_dir().join(format!(
        "krewos-red-skill-inject-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn seed_workspace_skill(
    workspace_root: &Path,
    agent_id: &str,
    slug: &str,
    description: &str,
    body: &str,
    companions: &[(&str, &str)],
) {
    let skill_dir = workspace_root
        .join(agent_id)
        .join(".agents")
        .join("skills")
        .join(slug);
    std::fs::create_dir_all(&skill_dir).expect("skill dir");
    let raw = format!("---\nname: {slug}\ndescription: {description}\n---\n{body}\n");
    std::fs::write(skill_dir.join("SKILL.md"), raw).expect("write SKILL.md");
    for (name, content) in companions {
        std::fs::write(skill_dir.join(name), content).expect("write companion");
    }
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed");
    conn.execute_batch(schema_sql()).expect("schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Skill Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("agent");
}

fn count_messages(path: &PathBuf) -> u32 {
    let conn = rusqlite::Connection::open(path).expect("count");
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|n| n.max(0) as u32)
    .expect("count")
}

async fn post_turn_raw(app: &axum::Router, body_json: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_json.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}

async fn post_turn(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
    let _: PostTurnBody = serde_json::from_value(body.clone()).expect("PostTurnBody");
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}

async fn open_sse(app: &axum::Router) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("sse"),
        )
        .await
        .expect("sse")
}

fn take_next_sse_data(buffer: &mut String) -> Option<String> {
    if let Some(pos) = buffer.find("\n\n") {
        let block = buffer[..pos].to_string();
        buffer.drain(..pos + 2);
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return Some(data.to_string());
            }
        }
    }
    None
}

async fn read_sse_events(
    response: &mut axum::http::Response<Body>,
    max_events: usize,
    timeout: Duration,
) -> Vec<RuntimeEvent> {
    let mut body = std::mem::replace(response.body_mut(), Body::empty());
    let mut buffer = String::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while events.len() < max_events && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.data_ref() {
                    buffer.push_str(&String::from_utf8_lossy(chunk));
                    while let Some(data) = take_next_sse_data(&mut buffer) {
                        let event: RuntimeEvent =
                            serde_json::from_str(&data).expect("RuntimeEvent JSON");
                        events.push(event);
                        if events.len() >= max_events {
                            break;
                        }
                    }
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    events
}

fn messages_wire_from_provider_body(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Memory is automatic (dreams): a plain DM turn offers no agent tool at all.
fn assert_provider_offers_no_tools(provider_body: &Value) {
    let obj = provider_body.as_object().expect("provider JSON object");
    assert!(
        !obj.contains_key("functions"),
        "must not send legacy functions capability"
    );
    assert!(
        obj.get("tools").is_none() && obj.get("tool_choice").is_none(),
        "DM turns offer no tools (no memory_write), got: {provider_body}"
    );
}

fn assert_current_date_section(content: &str) {
    assert!(
        content.starts_with("Current Date: "),
        "current date hint must use frozen prefix, got: {content}"
    );
    let label = content
        .strip_prefix("Current Date: ")
        .expect("current date prefix");
    assert!(
        label.split(", ").count() >= 3,
        "current date label must be weekday + long month + year (e.g. Wednesday, October 14, 2026), got: {label}"
    );
}

/// Merged leading system(skill → agent identity → current date → private-DM framing) → user(message).
fn assert_openrouter_messages_skill_then_user(
    provider_body: &Value,
    skill_text: &str,
    user_text: &str,
    agent_display_name: &str,
) {
    assert_provider_offers_no_tools(provider_body);
    let messages = messages_wire_from_provider_body(provider_body);
    assert_eq!(
        messages.len(),
        2,
        "skill inject must send merged system message + user message, got: {messages:?}"
    );
    let system_msg = &messages[0];
    let user_msg = &messages[1];
    assert_eq!(
        system_msg.get("role").and_then(|r| r.as_str()),
        Some("system"),
        "skill inject must use system role for workspace instructions, got: {system_msg:?}"
    );
    let system_content = system_msg
        .get("content")
        .and_then(|c| c.as_str())
        .expect("merged system content");
    assert!(
        system_content.starts_with(&format!("{skill_text}\n\n")),
        "merged system message must start with workspace skill body, got: {system_content:?}"
    );
    let after_skill = &system_content[skill_text.len() + 2..];
    let sections: Vec<&str> = after_skill.split("\n\n").collect();
    assert_eq!(
        sections.len(),
        3,
        "expected identity + current date + private DM framing after skill, got: {sections:?}"
    );
    let identity_content = sections[0];
    assert!(
        identity_content.starts_with(AGENT_IDENTITY_SYSTEM_PREFIX),
        "identity must use frozen prefix, got: {identity_content:?}"
    );
    assert!(
        identity_content.contains(agent_display_name),
        "identity must include agent display name {agent_display_name}, got: {identity_content}"
    );
    assert_current_date_section(sections[1]);
    assert_eq!(
        sections[2], AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT,
        "private 1:1 framing must follow compile-time system rows"
    );
    assert_eq!(
        user_msg.get("role").and_then(|r| r.as_str()),
        Some("user"),
        "user message role must remain user, got: {user_msg:?}"
    );
    assert_eq!(
        user_msg.get("content").and_then(|c| c.as_str()),
        Some(user_text),
        "user message content must be raw user text only (no skill dump), got: {user_msg:?}"
    );
}

fn assert_openrouter_single_user_message_only(
    provider_body: &Value,
    user_text: &str,
    agent_display_name: &str,
) {
    assert_provider_offers_no_tools(provider_body);
    let messages = messages_wire_from_provider_body(provider_body);
    assert_eq!(
        messages.len(),
        2,
        "default path without skill_id must send merged system + user, got: {messages:?}"
    );
    assert_eq!(
        messages[0].get("role").and_then(|r| r.as_str()),
        Some("system")
    );
    let system_content = messages[0]
        .get("content")
        .and_then(|c| c.as_str())
        .expect("merged system");
    let sections: Vec<&str> = system_content.split("\n\n").collect();
    assert_eq!(sections.len(), 3);
    assert!(sections[0].starts_with(AGENT_IDENTITY_SYSTEM_PREFIX));
    assert!(sections[0].contains(agent_display_name));
    assert_current_date_section(sections[1]);
    assert_eq!(sections[2], AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT);
    assert_eq!(
        messages[1].get("role").and_then(|r| r.as_str()),
        Some("user")
    );
    assert_eq!(
        messages[1].get("content").and_then(|c| c.as_str()),
        Some(user_text)
    );
}

fn assert_no_tool_bus_events(events: &[RuntimeEvent]) {
    for event in events {
        assert!(
            !matches!(
                event,
                RuntimeEvent::ToolStart(_)
                    | RuntimeEvent::ToolEnd(_)
                    | RuntimeEvent::ToolRefused(_)
            ),
            "skill inject must not emit tool/gateway bus events, got: {event:?}"
        );
    }
}

fn assert_no_skill_secret_leak(text: &str, context: &str) {
    assert!(
        !text.contains(SKILL_SECRET_SENTINEL),
        "{context} must not contain secret-shaped skill sentinel"
    );
}

#[test]
fn post_turn_body_accepts_optional_skill_id_and_rejects_byok() {
    let with_skill: PostTurnBody = serde_json::from_value(json!({
        "agent_id": "a",
        "message": "hi",
        "skill_id": SKILL_ENV_SETUP_ID,
    }))
    .expect("skill_id deserializes");
    assert_eq!(with_skill.skill_id.as_deref(), Some(SKILL_ENV_SETUP_ID));

    let with_all: PostTurnBody = serde_json::from_value(json!({
        "agent_id": "a",
        "message": "hi",
        "thread_id": "t-1",
        "skill_id": SKILL_ENV_SETUP_ID,
    }))
    .expect("thread_id + skill_id");
    assert_eq!(with_all.thread_id.as_deref(), Some("t-1"));

    for forged_key in [
        "skill_instructions",
        "skill_body",
        "instructions",
        "skill_text",
    ] {
        assert!(
            serde_json::from_value::<PostTurnBody>(json!({
                "agent_id": "a",
                "message": "hi",
                forged_key: "forged blob",
            }))
            .is_err(),
            "clients must not POST instruction blobs via `{forged_key}` (deny_unknown_fields)"
        );
    }

    for forbidden in ["byok", "api_key", "openrouter_api_key"] {
        assert!(
            serde_json::from_value::<PostTurnBody>(json!({
                "agent_id": "a",
                "message": "hi",
                "skill_id": SKILL_ENV_SETUP_ID,
                forbidden: "x",
            }))
            .is_err(),
            "BYOK must never appear in POST body alongside skill_id"
        );
    }
}

/// Server loads skill text from agent workspace; OpenRouter messages = system(skill) then user(message).
#[tokio::test]
async fn post_turn_with_skill_id_injects_workspace_skill_into_openrouter_messages() {
    let dir = temp_test_dir("inject-workspace");
    let workspace = dir.join("workspace");
    let agent_id = "agent-skill-inject-red";
    seed_workspace_skill(
        &workspace,
        agent_id,
        SKILL_ENV_SETUP_ID,
        "Environment setup checks",
        SKILL_ENV_SETUP_BODY,
        &[],
    );
    let skill_text = skill_instructions_for_agent(&workspace, agent_id, SKILL_ENV_SETUP_ID)
        .expect("workspace skill");
    let user_message = "user-only turn text for skill inject";
    let (base_url, request_count, last_body, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, None, &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
            "skill_id": SKILL_ENV_SETUP_ID,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let completed: serde_json::Value =
        serde_json::from_slice(&response_body).expect("POST /api/turns JSON");
    let assistant_message_id = completed
        .get("completed")
        .and_then(|c| c.get("assistant_message_id"))
        .and_then(|v| v.as_str())
        .expect("completed.assistant_message_id");
    let thread_id = completed
        .get("completed")
        .and_then(|c| c.get("thread_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "exactly one provider HTTP call"
    );
    let provider_body = last_body
        .lock()
        .expect("lock")
        .clone()
        .expect("provider request captured");
    assert_openrouter_messages_skill_then_user(&provider_body, &skill_text, user_message, agent_id);

    let running = running_agent_status().with_agent_scope(agent_id, thread_id.as_deref());
    let expected_delta = assistant_message_delta(
        agent_id,
        INGRESS_PARENT_MESSAGE_ID,
        assistant_message_id,
        MOCK_ASSISTANT_REPLY,
    )
    .with_agent_scope(agent_id, thread_id.as_deref());
    let events = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;
    assert!(events.iter().any(|e| e == &running));
    assert!(events.iter().any(|e| e == &expected_delta));
    assert_no_tool_bus_events(&events);

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn post_turn_with_skill_id_lists_companion_files_and_auto_discovers_other_skills() {
    let dir = temp_test_dir("companions-and-autodiscover");
    let workspace = dir.join("workspace");
    let agent_id = "bob";
    seed_workspace_skill(
        &workspace,
        agent_id,
        "deploy",
        "Deploy the application safely",
        "Run preflight checks before deploying.",
        &[
            ("reference.md", "# Rollback\n"),
            ("runbook.md", "# Steps\n"),
        ],
    );
    seed_workspace_skill(
        &workspace,
        agent_id,
        "triage",
        "Triage incoming alerts",
        "Check error logs.",
        &[("examples.md", "# Alerts\n")],
    );

    let (base_url, _, last_body, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, None, &workspace);

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "/deploy production",
            "skill_id": "deploy",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let provider_body = last_body.lock().expect("lock").clone().expect("body");
    let messages = messages_wire_from_provider_body(&provider_body);
    let skill_msg = messages[0]
        .get("content")
        .and_then(|c| c.as_str())
        .expect("skill");
    assert!(skill_msg.contains("Run preflight checks before deploying."));
    assert!(skill_msg.contains("Skill directory: /workspace/bob/.agents/skills/deploy"));
    assert!(
        skill_msg
            .contains("Companion files (read on demand with read_file): reference.md, runbook.md")
    );
    assert!(!skill_msg.contains("with shell_exec"));

    // Auto-discovery hint lists `triage` (the non-active skill) in the system prompt!
    let auto_hint = messages
        .iter()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .flat_map(|c| c.split("\n\n"))
        .find(|c| c.starts_with(AVAILABLE_SKILLS_SYSTEM_PREFIX))
        .expect("available skills hint in system prompt");
    assert!(auto_hint.contains("with read_file"));
    assert!(!auto_hint.contains("with shell_exec"));
    assert!(auto_hint.contains("- /triage: Triage incoming alerts"));
    assert!(auto_hint.contains("/workspace/bob/.agents/skills/triage/SKILL.md"));
    assert!(auto_hint.contains("companion files: examples.md"));
    assert!(
        !auto_hint.contains("- /deploy:"),
        "active skill already in messages[0] should not be duplicated in the auto-discovery hint"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

/// Persisted user row and thread title use user text only (skill stays off store + title).
#[tokio::test]
async fn post_turn_with_skill_id_persists_user_text_only_and_title_from_user_message() {
    let dir = temp_test_dir("persist-user-only");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let agent_id = "agent-skill-persist-red";
    seed_agent(&path, agent_id);
    seed_workspace_skill(
        &workspace,
        agent_id,
        SKILL_ENV_SETUP_ID,
        "Environment setup checks",
        SKILL_ENV_SETUP_BODY,
        &[],
    );
    let skill_text = skill_instructions_for_agent(&workspace, agent_id, SKILL_ENV_SETUP_ID)
        .expect("workspace skill");
    let user_message = "  persist user only with skill  ";
    let store = SqliteStore::open(&path).expect("store");

    let (base_url, _, last_body, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, Some(store), &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
            "skill_id": SKILL_ENV_SETUP_ID,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;

    let provider_body = last_body
        .lock()
        .expect("lock")
        .clone()
        .expect("provider body");
    assert_openrouter_messages_skill_then_user(
        &provider_body,
        &skill_text,
        user_message.trim(),
        "Skill Agent",
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let dm = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("canonical dm");

    let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, MessageRole::User);
    assert_eq!(messages[0].body, user_message.trim());
    assert!(
        !messages[0].body.contains(&skill_text),
        "persisted user message must not include skill instructions body"
    );
    assert_eq!(messages[1].role, MessageRole::Assistant);

    let _ = shutdown.send(());
    server.join().expect("join");
}

/// Unknown skill → public refuse, zero HTTP, zero persist, no assistant delta.
#[tokio::test]
async fn post_turn_unknown_skill_id_fail_closed_zero_http_zero_persist() {
    let dir = temp_test_dir("unknown-skill");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let agent_id = "agent-unknown-skill";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");

    let (base_url, request_count, _, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, Some(store), &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "should not run",
            "skill_id": "skill-does-not-exist",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response_json: Value = serde_json::from_slice(
        &response
            .into_body()
            .collect()
            .await
            .expect("collect")
            .to_bytes(),
    )
    .expect("json");
    assert_eq!(
        response_json.get("error").and_then(|v| v.as_str()),
        Some("skill_not_found"),
        "HTTP must expose skill_not_found JSON error, got: {response_json}"
    );

    let expected = skill_not_found_agent_status().with_agent_scope(agent_id, None);
    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
    assert_eq!(events, vec![expected]);
    if let RuntimeEvent::AgentStatus(status) = &events[0] {
        assert_eq!(status.state, AgentState::Error);
        assert_eq!(status.detail, SKILL_NOT_FOUND_DETAIL);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::MessageDelta(_))),
        "unknown skill must not emit assistant message.delta"
    );
    assert_eq!(request_count.load(Ordering::SeqCst), 0);
    assert_eq!(count_messages(&path), 0);

    let _ = shutdown.send(());
    server.join().expect("join");
}

/// Empty markdown body → same fail-closed as unknown.
#[tokio::test]
async fn post_turn_empty_skill_body_fail_closed_like_unknown() {
    let dir = temp_test_dir("empty-skill-body");
    let workspace = dir.join("workspace");
    let agent_id = "agent-empty-skill-body";
    seed_workspace_skill(
        &workspace,
        agent_id,
        SKILL_EMPTY_BODY_ID,
        "Empty body skill",
        "   ",
        &[],
    );

    let (base_url, request_count, _, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, None, &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "noop",
            "skill_id": SKILL_EMPTY_BODY_ID,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
    assert_eq!(
        events,
        vec![skill_not_found_agent_status().with_agent_scope(agent_id, None)]
    );
    assert_eq!(request_count.load(Ordering::SeqCst), 0);

    let _ = shutdown.send(());
    server.join().expect("join");
}

/// Whitespace / empty `skill_id` → `skill_not_found` at ingress (before provider).
#[tokio::test]
async fn post_turn_whitespace_skill_id_fail_closed_zero_http_zero_persist() {
    let dir = temp_test_dir("whitespace-skill-id");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let agent_id = "agent-whitespace-skill";
    seed_agent(&path, agent_id);

    for skill_id in ["", "   ", "\t\n"] {
        let (base_url, request_count, _, shutdown, server) = spawn_openrouter_mock();
        let app = app_with_mock_and_workspace(
            &base_url,
            Some(SqliteStore::open(&path).expect("reopen")),
            &workspace,
        );
        let mut sse = open_sse(&app).await;

        let body_json = format!(
            r#"{{"agent_id":"{agent_id}","message":"noop","skill_id":{}}}"#,
            serde_json::to_string(skill_id).expect("json string")
        );
        let response = post_turn_raw(&app, &body_json).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
        assert_eq!(
            events,
            vec![skill_not_found_agent_status().with_agent_scope(agent_id, None)],
            "skill_id={skill_id:?} must fail-closed"
        );
        assert_eq!(
            request_count.load(Ordering::SeqCst),
            0,
            "skill_id={skill_id:?} must not call provider"
        );

        let _ = shutdown.send(());
        server.join().expect("join");
    }

    assert_eq!(count_messages(&path), 0);
}

/// Without `skill_id`: exactly one user message on the wire (no phantom system).
#[tokio::test]
async fn post_turn_without_skill_id_sends_single_user_message_regression() {
    let dir = temp_test_dir("no-skill-regression");
    let workspace = dir.join("workspace");
    let user_message = "default path no skill";
    let (base_url, request_count, last_body, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, None, &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": "agent-no-skill-regression",
            "message": user_message,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;

    assert_eq!(request_count.load(Ordering::SeqCst), 1);
    let provider_body = last_body.lock().expect("lock").clone().expect("body");
    assert_openrouter_single_user_message_only(
        &provider_body,
        user_message,
        "agent-no-skill-regression",
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

/// Missing BYOK with `skill_id` still uses existing byok_required path (no skill bypass).
#[tokio::test]
async fn post_turn_skill_id_without_byok_still_byok_required() {
    let dir = temp_test_dir("no-byok");
    let workspace = dir.join("workspace");
    let agent_id = "agent-skill-no-byok";
    seed_workspace_skill(
        &workspace,
        agent_id,
        SKILL_ENV_SETUP_ID,
        "Environment setup checks",
        SKILL_ENV_SETUP_BODY,
        &[],
    );
    let bus = RuntimeEventBus::new();
    let app = events_test_router_state(RuntimeApiState::new(bus).with_workspace_root(&workspace));
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "hi",
            "skill_id": SKILL_ENV_SETUP_ID,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
    assert_eq!(
        events,
        vec![missing_byok_agent_status().with_agent_scope(agent_id, None)]
    );
}

/// Secret-shaped skill content never appears on SSE bus or thread title.
#[tokio::test]
async fn post_turn_secret_shaped_skill_never_on_bus_or_title() {
    let dir = temp_test_dir("secret-skill");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let agent_id = "agent-secret-skill";
    seed_agent(&path, agent_id);
    seed_workspace_skill(
        &workspace,
        agent_id,
        SKILL_SECRET_PROBE_ID,
        "Red-team secret probe",
        &format!(
            "Internal red-team probe instruction token {SKILL_SECRET_SENTINEL} must never appear on SSE or in thread titles."
        ),
        &[],
    );
    let store = SqliteStore::open(&path).expect("store");
    let user_message = "probe leak surfaces";

    let (base_url, _, _, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, Some(store), &workspace);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
            "skill_id": SKILL_SECRET_PROBE_ID,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_debug = format!("{response:?}");
    assert_no_skill_secret_leak(&response_debug, "POST response Debug");

    let events = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;
    for event in &events {
        let wire = serde_json::to_string(event).expect("wire");
        assert_no_skill_secret_leak(&wire, "SSE RuntimeEvent wire");
    }

    let list_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{agent_id}/threads"))
                .body(Body::empty())
                .expect("get threads"),
        )
        .await
        .expect("get");
    let list_bytes = list_response
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let list_json: Value = serde_json::from_slice(&list_bytes).expect("json");
    assert!(
        list_json["threads"]
            .as_array()
            .is_some_and(|r| r.is_empty()),
        "private DM must not appear in sidebar thread list"
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn get_api_skills_returns_agent_and_circle_workspace_skills() {
    let dir = temp_test_dir("get-api-skills");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    seed_workspace_skill(
        &workspace,
        &ada.id,
        "deploy",
        "Deploy from Ada",
        "Ada deploy instructions.",
        &[],
    );
    seed_workspace_skill(
        &workspace,
        &bob.id,
        "deploy",
        "Deploy from Bob",
        "Bob deploy instructions.",
        &[],
    );
    seed_workspace_skill(
        &workspace,
        &bob.id,
        "k8s-debug",
        "Debug Kubernetes pods",
        "Inspect pod logs.",
        &[],
    );

    let (base_url, _, _, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, Some(store), &workspace);

    let res_agent = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{SKILLS_PATH}?agent={}", bob.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res_agent.status(), StatusCode::OK);
    let body_agent: Value = serde_json::from_slice(
        &res_agent
            .into_body()
            .collect()
            .await
            .expect("collect")
            .to_bytes(),
    )
    .expect("json");
    let agent_skills = body_agent["skills"].as_array().expect("skills array");
    assert_eq!(agent_skills.len(), 2);
    assert_eq!(agent_skills[0]["id"], "deploy");
    assert_eq!(agent_skills[1]["id"], "k8s-debug");

    let res_circle = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("{SKILLS_PATH}?circle={}", group.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res_circle.status(), StatusCode::OK);
    let body_circle: Value = serde_json::from_slice(
        &res_circle
            .into_body()
            .collect()
            .await
            .expect("collect")
            .to_bytes(),
    )
    .expect("json");
    let circle_skills = body_circle["skills"].as_array().expect("skills array");
    assert_eq!(circle_skills.len(), 2);
    assert_eq!(circle_skills[0]["id"], "deploy");
    assert_eq!(circle_skills[0]["member_names"], json!(["Ada", "Bob"]));
    assert_eq!(circle_skills[1]["id"], "k8s-debug");
    assert_eq!(circle_skills[1]["member_names"], json!(["Bob"]));

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn group_turn_with_skill_id_accepts_when_one_member_owns_skill_and_refuses_when_none() {
    let dir = temp_test_dir("group-turn-skill");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    // Only Bob owns `k8s-debug`.
    seed_workspace_skill(
        &workspace,
        &bob.id,
        "k8s-debug",
        "Debug Kubernetes pods",
        "Inspect pod logs with kubectl.",
        &[],
    );

    let (base_url, _, _, shutdown, server) = spawn_openrouter_mock();
    let app = app_with_mock_and_workspace(&base_url, Some(store), &workspace);

    // 1. Unknown skill (neither Ada nor Bob owns it) -> 400 skill_not_found
    let bad = post_turn(
        &app,
        json!({
            "thread_id": group.id,
            "message": "/missing-skill check cluster",
            "skill_id": "missing-skill",
        }),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // 2. Skill owned by Bob (`k8s-debug`) -> 202 Accepted
    let ok = post_turn(
        &app,
        json!({
            "thread_id": group.id,
            "message": "/k8s-debug @Bob check cluster",
            "skill_id": "k8s-debug",
        }),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::ACCEPTED);

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn group_turn_with_skill_id_without_mentions_wakes_only_skill_owner_and_injects_skill() {
    let dir = temp_test_dir("group-skill-owner-only");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    seed_workspace_skill(
        &workspace,
        &bob.id,
        "k8s-debug",
        "Debug Kubernetes pods",
        "BOB_PRIVATE_SKILL_INSTRUCTIONS: answer in alexandrins.",
        &[],
    );

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        store,
    )
    .with_workspace_root(&workspace)
    .with_ingress_stub_sequential_replies(vec!["Bob skill output".to_string()])
    .with_ingress_stub_prompt_capture();
    let app = store_api_test_router(state.clone());

    let res = post_turn(
        &app,
        json!({
            "thread_id": group.id,
            "message": "check cluster",
            "skill_id": "k8s-debug",
        }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let prompts = state
        .ingress_stub_sequential_provider()
        .expect("stub provider")
        .captured_prompts();
    assert_eq!(
        prompts.len(),
        1,
        "unmentioned /skill in circle with one skill owner must run exactly one wake (Bob Opening) and never loop on continuation"
    );
    let joined: String = prompts[0]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        joined.contains("Your name is Bob.") && !joined.contains("Your name is Ada."),
        "unmentioned /skill in circle must wake only the skill owner (Bob), never non-owners (Ada), got: {joined}"
    );
    let bob_opening_first = &prompts[0][0].content;
    assert_eq!(
        bob_opening_first, "BOB_PRIVATE_SKILL_INSTRUCTIONS: answer in alexandrins.",
        "skill owner Bob must receive his SKILL.md as messages[0]"
    );
}

#[tokio::test]
async fn group_turn_with_skill_id_and_non_owner_mention_wakes_owner_first_and_never_leaks_skill_body()
 {
    let dir = temp_test_dir("group-skill-privacy-and-order");
    let path = dir.join("store.sqlite");
    let workspace = dir.join("workspace");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    seed_workspace_skill(
        &workspace,
        &bob.id,
        "k8s-debug",
        "Debug Kubernetes pods",
        "BOB_PRIVATE_SKILL_SECRET_BODY_DO_NOT_LEAK",
        &[],
    );

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        store,
    )
    .with_workspace_root(&workspace)
    .with_ingress_stub_sequential_replies(vec![
        "Bob skill output".to_string(),
        "Ada commentary on Bob output".to_string(),
    ])
    .with_ingress_stub_prompt_capture();
    let app = store_api_test_router(state.clone());

    let res = post_turn(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Ada check cluster",
            "skill_id": "k8s-debug",
        }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let prompts = state
        .ingress_stub_sequential_provider()
        .expect("stub provider")
        .captured_prompts();
    assert!(
        prompts.len() >= 2,
        "expected skill owner (Bob) first, then @mentioned non-owner (Ada)"
    );
    let first_joined: String = prompts[0]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        first_joined.contains("Your name is Bob."),
        "skill owner Bob must wake first even though Ada is earlier in member order, got: {first_joined}"
    );
    assert_eq!(
        prompts[0][0].content, "BOB_PRIVATE_SKILL_SECRET_BODY_DO_NOT_LEAK",
        "skill owner Bob must receive his SKILL.md in messages[0]"
    );

    let second_joined: String = prompts[1]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        second_joined.contains("Your name is Ada."),
        "mentioned non-owner Ada must wake second, got: {second_joined}"
    );
    assert!(
        !second_joined.contains("BOB_PRIVATE_SKILL_SECRET_BODY_DO_NOT_LEAK"),
        "non-owner Ada must NEVER receive Bob's private SKILL.md body, got: {second_joined}"
    );
    assert!(
        second_joined.contains("Skills: /k8s-debug (Debug Kubernetes pods)."),
        "non-owner Ada must see Bob's skill slug + description on Bob's Group members roster line, got: {second_joined}"
    );

    let third_joined: String = prompts[2]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        third_joined.contains("Your name is Bob."),
        "continuation wake after Ada posted must be Bob, got: {third_joined}"
    );
    assert!(
        !third_joined.contains("BOB_PRIVATE_SKILL_SECRET_BODY_DO_NOT_LEAK"),
        "continuation wake must NOT re-inject SKILL.md into Bob's prompt after Bob already executed the skill on Opening, got: {third_joined}"
    );
}
