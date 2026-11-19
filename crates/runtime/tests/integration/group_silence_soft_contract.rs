//! Silence Soft bar 1–5: empty / whitespace-only assistant replies persist zero assistant rows (group).

use axum::http::StatusCode;
use krewos_runtime::store::{Message, MessageRole, SqliteStore};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const STUB_REPLY: &str = "assistant-red-reply";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-silence-{label}-{}",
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
) -> (axum::Router, RuntimeApiState, PathBuf) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies);
    (store_api_test_router(state.clone()), state, path)
}

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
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
async fn group_broadcast_silent_member_persists_zero_assistant_rows_for_that_member() {
    let store = open_migrated_store("broadcast-silence");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let c = store.create_agent("Gamma").expect("c");
    let (thread, _) = store
        .create_group_thread(&[c.id.clone(), a.id.clone(), b.id.clone()])
        .expect("group");
    let members = store
        .list_thread_members(&thread.id)
        .expect("sorted members");

    let replies = vec!["reply-first".into(), String::new(), STUB_REPLY.into()];
    let (app, state, path) = app_with_sequential_replies(store, replies);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "hello everyone",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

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
    let assistants: Vec<_> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(
        assistants.len(),
        2,
        "silent member must not get an assistant row; got {assistants:?}"
    );
    assert_eq!(assistants[0].agent_id.as_deref(), Some(members[0].as_str()));
    assert_eq!(assistants[0].body, "reply-first");
    assert_eq!(assistants[1].agent_id.as_deref(), Some(members[2].as_str()));
    assert_eq!(assistants[1].body, STUB_REPLY);
    assert_no_skip_markers(&messages);
}

#[tokio::test]
async fn group_mention_empty_reply_from_named_member_persists_no_assistant_row() {
    let store = open_migrated_store("mention-silence");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (app, state, path) = app_with_sequential_replies(store, vec![String::new()]);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan optional reply",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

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
        "@Morgan with empty LLM output must persist zero assistant rows"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.agent_id.as_deref() == Some(morgan.id.as_str())),
        "no attributed row for Morgan when silent"
    );
    assert_no_skip_markers(&messages);
}

#[tokio::test]
async fn group_broadcast_whitespace_only_assistant_counts_as_empty() {
    let store = open_migrated_store("broadcast-ws");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let (app, state, path) =
        app_with_sequential_replies(store, vec!["  \n\t  ".into(), STUB_REPLY.into()]);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "status check",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    let assistants: Vec<_> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(
        assistants.len(),
        1,
        "whitespace-only reply is silence; got {assistants:?}"
    );
    assert_eq!(assistants[0].body, STUB_REPLY);
    assert_no_skip_markers(&messages);
}
