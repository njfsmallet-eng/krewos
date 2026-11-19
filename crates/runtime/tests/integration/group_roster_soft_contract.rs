//! Group member roster on group LLM compile path (rich profiles; absent on 1:1).

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, GROUP_BROADCAST_SOFT_SYSTEM_HINT, GROUP_CANAL_ALREADY_POSTED_PREFIX,
    GROUP_CIRCLE_LEAD_SYSTEM_HINT, GROUP_MEMBERS_ROSTER_PREFIX, GroupThreadMember, RuntimeApiState,
    RuntimeEventBus, format_group_members_roster, group_canal_already_posted_hint,
    group_turn_post_helpers::post_group_turn_and_flush, load_group_thread_members,
    store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const MOCK_REPLY: &str = "mock-group-roster-reply";

type OpenRouterMockHandle = (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<Value>>>,
    oneshot::Sender<()>,
    JoinHandle<()>,
);

#[derive(Clone)]
struct MockOpenAiState {
    request_count: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
    /// Nonempty stub replies for the first N LLM calls (then silence ends multi-round canal).
    max_nonempty_replies: usize,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let call_index = state.request_count.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().expect("lock").push(body);
    let content = if call_index < state.max_nonempty_replies {
        MOCK_REPLY
    } else {
        ""
    };

    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": content } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_openrouter_mock(max_nonempty_replies: usize) -> OpenRouterMockHandle {
    let request_count = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        request_count: Arc::clone(&request_count),
        bodies: Arc::clone(&bodies),
        max_nonempty_replies,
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
        bodies,
        shutdown_tx,
        server,
    )
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-roster-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn app_with_mock(base_url: &str, store: SqliteStore) -> (axum::Router, RuntimeApiState) {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_BYOK_SECRET),
        store,
    )
    .with_openai_compat_base_url(base_url, TEST_LLM_MODEL);
    (store_api_test_router(state.clone()), state)
}

async fn post_json(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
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

fn system_contents(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .flat_map(|c| c.split("\n\n").map(str::to_string))
        .collect()
}

fn all_message_contents(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .flat_map(|c| c.split("\n\n").map(str::to_string))
        .collect()
}

fn roster_lines(systems: &[String]) -> Vec<&String> {
    systems
        .iter()
        .filter(|line| line.starts_with(GROUP_MEMBERS_ROSTER_PREFIX))
        .collect()
}

fn assert_one_roster(systems: &[String], expected: &str) {
    let rosters = roster_lines(systems);
    assert_eq!(
        rosters.len(),
        1,
        "expected exactly one roster system line, got {systems:?}"
    );
    assert_eq!(rosters[0].as_str(), expected);
    assert!(
        !expected.contains("Speak only"),
        "roster must not include speak-only hint"
    );
}

fn thread_members_for_roster(store: &SqliteStore, thread_id: &str) -> Vec<GroupThreadMember> {
    let member_ids = store.list_thread_members(thread_id).expect("members");
    load_group_thread_members(store, &member_ids).expect("member profiles")
}

#[tokio::test]
async fn group_broadcast_lead_and_members_get_circle_lead_hints() {
    let store = open_migrated_store("circle-lead-hints");
    let morgan = store.create_agent("Morgan").expect("morgan (sun)");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[jordan.id.clone(), morgan.id.clone()])
        .expect("group");
    let (base_url, _request_count, bodies, shutdown, server) = spawn_openrouter_mock(2);
    let (app, api_state) = app_with_mock(&base_url, store);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &api_state,
        json!({ "message": "hello everyone", "thread_id": thread.id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let captured = bodies.lock().expect("lock").clone();
    let lead_systems = system_contents(&captured[0]);
    assert!(
        lead_systems
            .iter()
            .any(|line| line == GROUP_CIRCLE_LEAD_SYSTEM_HINT),
        "the sun wakes first and is told it leads: {lead_systems:?}"
    );
    assert!(
        lead_systems
            .iter()
            .any(|line| line.contains("- Morgan (you, circle lead)"))
    );
    let member_systems = system_contents(&captured[1]);
    assert!(
        member_systems
            .iter()
            .any(|line| line.starts_with("Morgan leads this circle")),
        "members are told who leads: {member_systems:?}"
    );
    assert!(
        !member_systems
            .iter()
            .any(|line| line == GROUP_CIRCLE_LEAD_SYSTEM_HINT)
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

fn expected_roster_for_thread(
    store: &SqliteStore,
    thread_id: &str,
    acting_agent_id: &str,
) -> String {
    let members = thread_members_for_roster(store, thread_id);
    format_group_members_roster(&members, acting_agent_id).expect("roster")
}

#[tokio::test]
async fn group_broadcast_each_member_compile_includes_roster_line() {
    let store = open_migrated_store("broadcast-roster");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let member_ids = store.list_thread_members(&thread.id).expect("members");
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock(2);
    let (app, api_state) = app_with_mock(&base_url, store);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &api_state,
        json!({
            "message": "hello everyone",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        3,
        "opening fan-out (2) plus one silent peer-wake for last poster only (no duplicate fan-out wakes)"
    );

    let captured = bodies.lock().expect("lock").clone();
    assert_eq!(captured.len(), 3);
    let audit = api_state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock");
    for (i, body) in captured.iter().take(2).enumerate() {
        let systems = system_contents(body);
        let all_lines = all_message_contents(body);
        assert!(
            all_lines
                .iter()
                .any(|line| line == GROUP_BROADCAST_SOFT_SYSTEM_HINT),
            "broadcast compile must include broadcast soft hint"
        );
        let acting_id = &member_ids[i];
        let expected = expected_roster_for_thread(&audit, &thread.id, acting_id);
        assert_one_roster(&systems, &expected);
    }

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_mention_morgan_only_roster_on_running_member() {
    let store = open_migrated_store("mention-roster");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let expected_roster = expected_roster_for_thread(&store, &thread.id, &morgan.id);
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock(1);
    let (app, api_state) = app_with_mock(&base_url, store);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &api_state,
        json!({
            "message": "@Morgan ping",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "mentioned lone active member posts once without self-continuation"
    );

    let body = bodies
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("one body");
    let systems = system_contents(&body);
    assert_one_roster(&systems, &expected_roster);

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn agent_thread_turn_has_no_group_roster_line() {
    let store = open_migrated_store("agent-no-roster");
    let agent = store.create_agent("Solo").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock(1);
    let (app, _api_state) = app_with_mock(&base_url, store);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "solo turn",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(request_count.load(Ordering::SeqCst), 1);

    let body = bodies
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("one body");
    let systems = system_contents(&body);
    assert!(
        roster_lines(&systems).is_empty(),
        "1:1 turn must not inject Group members line, got {systems:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_broadcast_later_opening_wake_names_members_who_already_posted() {
    let store = open_migrated_store("broadcast-already-posted");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let member_ids = store.list_thread_members(&thread.id).expect("members");
    let first_name = store.get_agent(&member_ids[0]).expect("first").name;
    let (base_url, _request_count, bodies, shutdown, server) = spawn_openrouter_mock(2);
    let (app, api_state) = app_with_mock(&base_url, store);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &api_state,
        json!({
            "message": "what is the difference between linuxbrew and homebrew?",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let captured = bodies.lock().expect("lock").clone();
    assert!(captured.len() >= 2, "two opening wakes expected");
    let already_posted = |systems: &[String]| -> Vec<String> {
        systems
            .iter()
            .filter(|line| line.starts_with(GROUP_CANAL_ALREADY_POSTED_PREFIX))
            .cloned()
            .collect()
    };

    let first_lines = all_message_contents(&captured[0]);
    assert!(
        already_posted(&first_lines).is_empty(),
        "first opening wake has nobody before it, got {first_lines:?}"
    );

    let second_lines = all_message_contents(&captured[1]);
    let expected = group_canal_already_posted_hint(&[first_name]).expect("hint");
    assert_eq!(already_posted(&second_lines), vec![expected.clone()]);
    assert_eq!(
        second_lines.last(),
        Some(&expected),
        "already-posted hint is the last wake-tail line after the transcript"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}
