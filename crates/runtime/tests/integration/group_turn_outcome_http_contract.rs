//! Group `POST /api/turns`: failure markers on the persisted user row; refusals before persist.

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use krewos_runtime::group_turn_post_helpers::post_group_turn_and_flush;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, STAY_SILENT_TOOL_NAME, store_api_test_router,
};
use serde_json::json;
use std::collections::VecDeque;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;
use tokio::sync::oneshot;

const TEST_BYOK: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_MODEL: &str = "krewos-fixture-llm-model";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-outcome-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

#[derive(Clone)]
enum MockMode {
    Upstream500,
}

#[derive(Clone)]
struct MockState {
    mode: MockMode,
    request_count: Arc<AtomicUsize>,
}

async fn mock_chat(State(state): State<MockState>) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    match state.mode {
        MockMode::Upstream500 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(axum::http::header::RETRY_AFTER, "0")],
            axum::Json(json!({ "error": "boom" })),
        )
            .into_response(),
    }
}

#[derive(Clone)]
enum StreamStep {
    Line(String),
}

#[derive(Clone)]
enum MockLlmScript {
    Upstream500,
    Stream(Vec<StreamStep>),
}

#[derive(Clone)]
struct MultiMockState {
    scripts: Arc<Mutex<VecDeque<MockLlmScript>>>,
}

fn stream_content(text: &str) -> StreamStep {
    StreamStep::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "content": text } }] })
    ))
}

fn stream_stay_silent_tool(call_id: &str) -> StreamStep {
    StreamStep::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "tool_calls": [{
            "index": 0,
            "id": call_id,
            "function": {
                "name": STAY_SILENT_TOOL_NAME,
                "arguments": "{}"
            }
        }] } }] })
    ))
}

fn stream_done() -> StreamStep {
    StreamStep::Line("data: [DONE]\n\n".into())
}

async fn multi_mock_chat(State(state): State<MultiMockState>) -> impl IntoResponse {
    let script = state
        .scripts
        .lock()
        .expect("scripts")
        .pop_front()
        .unwrap_or(MockLlmScript::Upstream500);
    match script {
        MockLlmScript::Upstream500 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [("x-should-retry", "false")],
            axum::Json(json!({ "error": "boom" })),
        )
            .into_response(),
        MockLlmScript::Stream(steps) => {
            let body = futures::stream::unfold(
                steps.into_iter().collect::<VecDeque<_>>(),
                |mut steps| async move {
                    let step = steps.pop_front()?;
                    match step {
                        StreamStep::Line(line) => Some((Ok::<_, std::io::Error>(line), steps)),
                    }
                },
            );
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(body),
            )
                .into_response()
        }
    }
}

struct MultiMockHandle {
    base_url: String,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_multi_mock(scripts: Vec<MockLlmScript>) -> MultiMockHandle {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", axum::routing::post(multi_mock_chat))
        .with_state(MultiMockState {
            scripts: Arc::new(Mutex::new(scripts.into())),
        });
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
        });
    });
    sleep(Duration::from_millis(50));
    MultiMockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        shutdown: shutdown_tx,
        server,
    }
}

struct MockHandle {
    base_url: String,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_mock(mode: MockMode) -> MockHandle {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", axum::routing::post(mock_chat))
        .with_state(MockState {
            mode,
            request_count: Arc::new(AtomicUsize::new(0)),
        });
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        shutdown: shutdown_tx,
        server,
    }
}

fn group_broadcast_app(
    path: &PathBuf,
    base_url: &str,
) -> (Router, RuntimeApiState, String, String, String) {
    let store = SqliteStore::open(path).expect("open");
    store.migrate().expect("migrate");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (canal, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("canal");
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
        base_url,
        TEST_MODEL,
        store,
    );
    (
        store_api_test_router(state.clone()),
        state,
        canal.id,
        alpha.id,
        beta.id,
    )
}

fn group_app(path: &PathBuf, base_url: &str) -> (Router, RuntimeApiState, String, String) {
    let (app, state, canal, alpha, _beta) = group_broadcast_app(path, base_url);
    (app, state, canal, alpha)
}

fn user_turn_status(store: &SqliteStore, thread_id: &str) -> Option<String> {
    store
        .list_messages_for_thread(thread_id)
        .expect("messages")
        .into_iter()
        .find(|m| m.role == MessageRole::User)
        .and_then(|m| m.turn_status)
}

#[tokio::test]
async fn group_upstream_failure_marks_user_row_after_flush() {
    let mock = spawn_mock(MockMode::Upstream500);
    let path = temp_db_path("group-500");
    let (app, state, canal_id, _jack_id) = group_app(&path, &mock.base_url);

    let messages_before = SqliteStore::open(&path)
        .expect("reopen")
        .count_all_messages()
        .expect("count");

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "thread_id": canal_id,
            "message": "@Alpha upstream boom"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        store.count_all_messages().expect("messages"),
        messages_before + 1,
        "group turn must persist exactly one user row"
    );
    assert_eq!(
        user_turn_status(&store, &canal_id).as_deref(),
        Some("upstream_failed")
    );
    assert!(
        store
            .list_messages_for_thread(&canal_id)
            .expect("rows")
            .iter()
            .all(|m| m.role != MessageRole::Assistant),
        "upstream failure must not add assistant rows"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn group_missing_byok_refusal_leaves_store_empty() {
    let path = temp_db_path("group-no-byok");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("A").expect("a");
    let b = store.create_agent("B").expect("b");
    let (canal, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("canal");
    let threads_before = store.count_all_threads().expect("threads");
    let messages_before = store.count_all_messages().expect("messages");
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let app = store_api_test_router(state.clone());

    let (status, wire) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal.id, "message": "hello crew" }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("missing_byok")
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(store.count_all_threads().expect("threads"), threads_before);
    assert_eq!(
        store.count_all_messages().expect("messages"),
        messages_before
    );
}

#[tokio::test]
async fn group_skill_not_found_refusal_leaves_store_empty() {
    let path = temp_db_path("group-skill");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("A").expect("a");
    let b = store.create_agent("B").expect("b");
    let (canal, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("canal");
    let threads_before = store.count_all_threads().expect("threads");
    let messages_before = store.count_all_messages().expect("messages");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_BYOK),
        store,
    );
    let app = store_api_test_router(state.clone());

    let (status, wire) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "thread_id": canal.id,
            "message": "hi",
            "skill_id": "ghost-skill"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("skill_not_found")
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(store.count_all_threads().expect("threads"), threads_before);
    assert_eq!(
        store.count_all_messages().expect("messages"),
        messages_before
    );
}

#[tokio::test]
async fn group_partial_upstream_failure_leaves_turn_status_null_when_one_bot_replies() {
    let mock = spawn_multi_mock(vec![
        MockLlmScript::Upstream500,
        MockLlmScript::Stream(vec![stream_content("beta-reply"), stream_done()]),
    ]);
    let path = temp_db_path("group-partial-ok");
    let (app, state, canal_id, _alpha, beta_id) = group_broadcast_app(&path, &mock.base_url);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal_id, "message": "hello everyone" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(user_turn_status(&store, &canal_id), None);
    let assistants = store
        .list_messages_for_thread(&canal_id)
        .expect("rows")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect::<Vec<_>>();
    assert_eq!(assistants.len(), 1);
    assert_eq!(assistants[0].body, "beta-reply");
    assert_eq!(assistants[0].agent_id.as_deref(), Some(beta_id.as_str()));

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn group_all_upstream_failures_mark_user_row() {
    let mock = spawn_multi_mock(vec![MockLlmScript::Upstream500, MockLlmScript::Upstream500]);
    let path = temp_db_path("group-all-fail");
    let (app, state, canal_id, _, _) = group_broadcast_app(&path, &mock.base_url);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal_id, "message": "hello everyone" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        user_turn_status(&store, &canal_id).as_deref(),
        Some("upstream_failed")
    );
    assert!(
        store
            .list_messages_for_thread(&canal_id)
            .expect("rows")
            .iter()
            .all(|m| m.role != MessageRole::Assistant)
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn group_upstream_failure_plus_stay_silent_leaves_turn_status_null() {
    let mock = spawn_multi_mock(vec![
        MockLlmScript::Upstream500,
        MockLlmScript::Stream(vec![
            stream_content("draft"),
            stream_stay_silent_tool("call-stay-silent-partial"),
            stream_done(),
        ]),
    ]);
    let path = temp_db_path("group-fail-silent");
    let (app, state, canal_id, _, _) = group_broadcast_app(&path, &mock.base_url);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal_id, "message": "hello everyone" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(user_turn_status(&store, &canal_id), None);
    assert_eq!(
        store
            .list_messages_for_thread(&canal_id)
            .expect("rows")
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

/// Drain `agent.status` events already on the bus (stops after `idle` without a new one).
async fn drain_agent_statuses(
    events: &mut (impl futures::Stream<Item = krewos_events::RuntimeEvent> + Unpin),
) -> Vec<krewos_events::AgentStatus> {
    use futures::StreamExt;
    let mut statuses = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), events.next()).await
    {
        if let krewos_events::RuntimeEvent::AgentStatus(status) = event {
            statuses.push(status);
        }
    }
    statuses
}

/// A refused group turn attributes its error to every member of the circle, never unscoped.
async fn assert_group_refusal_scoped_to_members(
    label: &str,
    with_byok: bool,
    body_extra: serde_json::Value,
    expected_detail: &str,
) {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("A").expect("a");
    let b = store.create_agent("B").expect("b");
    let (canal, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("canal");
    let state = if with_byok {
        RuntimeApiState::with_server_byok_and_sqlite_store(
            RuntimeEventBus::new(),
            ByokCredentials::new("openrouter", TEST_BYOK),
            store,
        )
    } else {
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
    };
    let app = store_api_test_router(state.clone());
    let mut events = Box::pin(state.event_bus().subscribe());

    let mut body = json!({ "thread_id": canal.id, "message": "hi" });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), body_extra.as_object()) {
        body.extend(extra.clone());
    }
    let _ = post_group_turn_and_flush(&app, &state, body).await;

    let errors: Vec<_> = drain_agent_statuses(&mut events)
        .await
        .into_iter()
        .filter(|s| s.detail == expected_detail)
        .collect();
    assert!(
        !errors.is_empty(),
        "expected a {expected_detail} agent.status"
    );
    for status in &errors {
        assert_eq!(status.thread_id.as_deref(), Some(canal.id.as_str()));
    }
    let mut scoped: Vec<_> = errors.iter().map(|s| s.agent_id.clone()).collect();
    scoped.sort();
    let mut members = vec![Some(a.id.clone()), Some(b.id.clone())];
    members.sort();
    assert_eq!(scoped, members, "one scoped error per circle member");
}

#[tokio::test]
async fn group_skill_not_found_status_is_scoped_to_each_member() {
    assert_group_refusal_scoped_to_members(
        "group-skill-scope",
        true,
        json!({ "skill_id": "ghost-skill" }),
        "skill_not_found",
    )
    .await;
}

#[tokio::test]
async fn group_missing_byok_status_is_scoped_to_each_member() {
    assert_group_refusal_scoped_to_members("group-byok-scope", false, json!({}), "byok_required")
        .await;
}
