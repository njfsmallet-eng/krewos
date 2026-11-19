//! Silence Soft bar 1–5: empty / whitespace-only assistant replies persist zero assistant rows (1:1).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use krewos_runtime::store::{Message, MessageRole, SqliteStore};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials, store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-agent-silence-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn app_with_sequential_replies(
    store: SqliteStore,
    replies: Vec<String>,
) -> (axum::Router, PathBuf) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies);
    (store_api_test_router(state), path)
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

fn assert_no_skip_markers(messages: &[Message]) {
    const FORBIDDEN: &[&str] = &[
        "skipped",
        "[skip",
        "skip marker",
        "(skipped)",
        "pending bubble",
    ];
    for msg in messages {
        let lower = msg.body.to_ascii_lowercase();
        for needle in FORBIDDEN {
            assert!(
                !lower.contains(needle),
                "forbidden skip-marker substring `{needle}` in {msg:?}"
            );
        }
        if msg.role == MessageRole::Assistant {
            assert!(
                !msg.body.trim().is_empty(),
                "assistant row must not be a blank placeholder: {msg:?}"
            );
        }
    }
}

#[tokio::test]
async fn agent_thread_empty_assistant_persists_user_only() {
    let store = open_migrated_store("agent-silent-existing");
    let agent = store.create_agent("Solo").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    let (app, path) = app_with_sequential_replies(store, vec![String::new()]);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "nothing needed",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0,
        "silent 1:1 turn must persist zero assistant rows"
    );
    assert_no_skip_markers(&messages);
}

#[tokio::test]
async fn agent_thread_new_thread_empty_assistant_persists_user_only() {
    let store = open_migrated_store("agent-silent-new-thread");
    let agent = store.create_agent("Solo").expect("agent");
    let (app, path) = app_with_sequential_replies(store, vec![String::new()]);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "first message silent reply"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    let dm = audit
        .agent_dm_thread(&agent.id)
        .expect("dm")
        .expect("canonical dm");
    let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0
    );
    assert_no_skip_markers(&messages);
}

#[tokio::test]
async fn agent_thread_whitespace_only_assistant_counts_as_empty() {
    let store = open_migrated_store("agent-ws");
    let agent = store.create_agent("Solo").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    let (app, path) = app_with_sequential_replies(store, vec!["   \t\n  ".into()]);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "ping",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0,
        "whitespace-only assistant text must not persist a row"
    );
    assert_no_skip_markers(&messages);
}
