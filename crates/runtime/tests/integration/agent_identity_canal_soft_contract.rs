//! Soft bar 1–5: agent identity on compile + canal speaker labels in group history.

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
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    AGENT_IDENTITY_SYSTEM_PREFIX, AgentIdentityProfile, ByokCredentials,
    GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX, RuntimeApiState, RuntimeEventBus,
    agent_identity_system_content, group_canal_speaking_member_identity_hint,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const JACK_CANAL_LINE: &str = "Jack canal line unique-7f3a";
const MOCK_JACK_REPLY: &str = JACK_CANAL_LINE;
const MOCK_PAUL_REPLY: &str = "paul-reads-jack";
const JACK_REPLY_ADDRESSING_PAUL: &str =
    "Jack: Paul: tu peux vérifier le déploiement ?\n\nJe suis Paul sur ce sujet si tu es absent.";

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
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().expect("lock").push(body);

    let call_index = state.request_count.load(Ordering::SeqCst) - 1;
    let content = match call_index {
        0 => MOCK_JACK_REPLY,
        2 => MOCK_PAUL_REPLY,
        _ => "",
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

fn spawn_openrouter_mock() -> OpenRouterMockHandle {
    let request_count = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        request_count: Arc::clone(&request_count),
        bodies: Arc::clone(&bodies),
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
        "krewos-agent-identity-{label}-{}",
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

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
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

fn non_system_contents(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) != Some("system"))
        .filter_map(|m| {
            m.get("content")
                .and_then(|c| c.as_str())
                .map(str::to_string)
        })
        .collect()
}

fn expected_jack_identity_block() -> String {
    agent_identity_system_content(&AgentIdentityProfile::from_agent_name("Jack"))
}

#[tokio::test]
async fn agent_1_1_compile_injects_jack_identity_system_block() {
    let store = open_migrated_store("jack-1-1");
    let jack = store.create_agent("Jack").expect("jack");
    let thread = store.create_thread(&jack.id).expect("thread");
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, _state) = app_with_mock(&base_url, store);

    let response = post_json(
        &app,
        json!({
            "agent_id": jack.id,
            "message": "tu t'appelles comment ?",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(request_count.load(Ordering::SeqCst), 1);

    let body = bodies.lock().expect("lock").pop().expect("one body");
    let systems = system_contents(&body);
    let expected = expected_jack_identity_block();
    assert!(
        systems.iter().any(|line| line == &expected),
        "1:1 compile must include Jack identity block, got {systems:?}"
    );
    assert!(
        systems
            .iter()
            .any(|line| line.starts_with(AGENT_IDENTITY_SYSTEM_PREFIX)),
        "identity must use frozen prefix"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_mention_jack_compile_injects_jack_identity() {
    let store = open_migrated_store("jack-group");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, state) = app_with_mock(&base_url, store);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jack tu t'appelles comment ?",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(
        request_count.load(Ordering::SeqCst) >= 1,
        "group mention must run at least one LLM compile"
    );

    let expected = expected_jack_identity_block();
    let captured = bodies.lock().expect("lock");
    let jack_compile = captured
        .iter()
        .find(|body| system_contents(body).iter().any(|line| line == &expected));
    assert!(
        jack_compile.is_some(),
        "group member compile must include acting Jack identity, got {captured:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_canal_history_labels_jack_for_paul_turn() {
    let store = open_migrated_store("jack-paul-history");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");
    let (base_url, request_count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, state) = app_with_mock(&base_url, store);

    let first = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jack dis quelque chose",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(first, StatusCode::ACCEPTED);

    let second = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Paul Qu'a dit Jack?",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(second, StatusCode::ACCEPTED);
    assert!(
        request_count.load(Ordering::SeqCst) >= 2,
        "Jack then Paul compiles must hit the mock at least twice"
    );

    let captured = bodies.lock().expect("lock");
    let labeled_jack = format!("Jack: {}", JACK_CANAL_LINE);
    let expected_paul =
        agent_identity_system_content(&AgentIdentityProfile::from_agent_name("Paul"));
    let paul_compile = captured.iter().find(|body| {
        let systems = system_contents(body);
        let transcript = non_system_contents(body);
        systems.iter().any(|line| line == &expected_paul)
            && transcript.iter().any(|line| line == &labeled_jack)
    });
    assert!(
        paul_compile.is_some(),
        "Paul compile must inject Paul identity and label Jack's prior canal line, got {captured:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_jack_compile_injects_speaking_identity_hint_not_paul_block() {
    let store = open_migrated_store("jack-speaking-hint");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");
    let (base_url, _request_count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, state) = app_with_mock(&base_url, store);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jack présente-toi",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let expected_jack = expected_jack_identity_block();
    let expected_paul =
        agent_identity_system_content(&AgentIdentityProfile::from_agent_name("Paul"));
    let expected_hint = group_canal_speaking_member_identity_hint("Jack");
    let captured = bodies.lock().expect("lock");
    let jack_compile = captured.iter().find(|body| {
        let systems = system_contents(body);
        systems.iter().any(|line| line == &expected_jack)
            && systems.iter().any(|line| line == &expected_hint)
    });
    assert!(
        jack_compile.is_some(),
        "Jack group compile must include Jack identity + speaking-member hint, got {captured:?}"
    );
    let jack_systems = system_contents(jack_compile.expect("jack compile"));
    assert!(
        !jack_systems.iter().any(|line| line == &expected_paul),
        "Jack compile must not inject Paul's identity block, got {jack_systems:?}"
    );
    assert!(
        jack_systems
            .iter()
            .any(|line| line.starts_with(GROUP_CANAL_SPEAKING_MEMBER_IDENTITY_HINT_PREFIX)),
        "speaking-member hint must use frozen prefix"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn group_broadcast_presentez_vous_two_assistant_rows() {
    let store = open_migrated_store("presentez-vous-rows");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![
        "Je suis Jack, votre assistant IA.".into(),
        "Je suis Paul, votre assistant IA.".into(),
        String::new(),
        String::new(),
    ]);
    let app = store_api_test_router(state.clone());

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "Présentez-vous",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let assistants: Vec<_> = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(
        assistants.len(),
        2,
        "broadcast intro must persist one assistant row per member, got {assistants:?}"
    );
    let jack_row = assistants
        .iter()
        .find(|m| m.agent_id.as_deref() == Some(jack.id.as_str()))
        .expect("jack row");
    let paul_row = assistants
        .iter()
        .find(|m| m.agent_id.as_deref() == Some(paul.id.as_str()))
        .expect("paul row");
    assert_eq!(jack_row.body, "Je suis Jack, votre assistant IA.");
    assert_eq!(paul_row.body, "Je suis Paul, votre assistant IA.");
    assert_ne!(
        jack_row.id, paul_row.id,
        "each canal post needs its own message id"
    );
    assert!(
        jack_row.id != "msg-assistant-red" && paul_row.id != "msg-assistant-red",
        "group canal rows must not reuse the 1:1 SSE placeholder id"
    );
}

/// Only the posting member's own leading `Name:` label is stripped; addressing a peer by name
/// (even at line start) and mentioning a peer's identity are canal content and stay verbatim.
#[tokio::test]
async fn group_jack_persist_strips_only_own_speaker_prefix() {
    let store = open_migrated_store("jack-own-prefix-only");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");
    let path = store.path().to_path_buf();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![JACK_REPLY_ADDRESSING_PAUL.into(), String::new()]);
    let app = store_api_test_router(state.clone());

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jack demande à Paul",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let body = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .find(|m| {
            m.role == MessageRole::Assistant && m.agent_id.as_deref() == Some(jack.id.as_str())
        })
        .expect("jack post")
        .body;
    assert_eq!(
        body,
        "Paul: tu peux vérifier le déploiement ?\n\nJe suis Paul sur ce sujet si tu es absent."
    );
}

#[test]
fn agent_identity_content_builder_matches_profile() {
    let profile = AgentIdentityProfile {
        name: "Jack".into(),
        title: Some("Deck lead".into()),
        description: Some("Coordinates the crew.".into()),
    };
    let content = agent_identity_system_content(&profile);
    assert!(content.contains("Your name is Jack."));
    assert!(content.contains("Title: Deck lead."));
    assert!(content.contains("Description: Coordinates the crew."));
}
