//! Agent↔agent PM Soft bar Choice A 1–5: `send_to_agent` hors canal + wake vs held.

use axum::http::StatusCode;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, ToolCallRequest,
    agent_loop::ByokCredentials, group_turn_post_helpers::post_group_turn_and_flush,
    store_api_test_router,
};
use serde_json::{Value, json};
use std::path::PathBuf;
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const PEER_BODY: &str = "peer-secret-not-in-canal";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-agent-peer-pm-{label}-{}",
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

fn app_with_stub(
    store: SqliteStore,
    replies: Vec<String>,
    tool_calls: Vec<Option<ToolCallRequest>>,
) -> (axum::Router, RuntimeApiState, PathBuf) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tool_calls);
    (store_api_test_router(state.clone()), state, path)
}

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
}

fn peer_tool_call(target: &str, message: &str, priority: bool) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("call-peer-{priority}-{}", message.len()),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({
            "target": target,
            "message": message,
            "priority": priority
        }),
    }
}

fn canal_bodies(store: &SqliteStore, canal_id: &str) -> Vec<String> {
    store
        .list_messages_for_thread(canal_id)
        .expect("canal")
        .into_iter()
        .map(|m| m.body)
        .collect()
}

#[tokio::test]
async fn priority_wake_runs_target_turn_before_next_user_message() {
    let store = open_migrated_store("wake");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub(
        store,
        vec![String::new(), String::new()],
        vec![Some(peer_tool_call(&jordan.id, PEER_BODY, true)), None],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan wake Jordan now",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    assert!(
        !canal_bodies(&audit, &canal_id)
            .iter()
            .any(|b| b.contains(PEER_BODY)),
        "peer PM body must not appear in canal list_messages"
    );
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&canal_id, &jordan.id)
            .expect("count"),
        0,
        "priority wake must deliver peer PM on the async follow-up turn"
    );
}

#[tokio::test]
async fn priority_false_holds_until_targets_next_group_turn() {
    let store = open_migrated_store("held");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub(
        store,
        vec![String::new(), String::new()],
        vec![Some(peer_tool_call(&jordan.id, PEER_BODY, false)), None],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan hold for Jordan",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&canal_id, &jordan.id)
            .expect("held"),
        1,
        "held PM must stay undelivered until Jordan's next group turn"
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jordan next turn",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen2");
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&canal_id, &jordan.id)
            .expect("delivered"),
        0
    );
    assert!(
        !canal_bodies(&audit, &canal_id)
            .iter()
            .any(|b| b.contains(PEER_BODY))
    );
}

#[tokio::test]
async fn empty_send_refuses_and_writes_zero_peer_rows() {
    let store = open_migrated_store("silence");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub(
        store,
        vec![String::new()],
        vec![Some(ToolCallRequest {
            call_id: "call-empty-peer".into(),
            tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
            arguments: json!({
                "target": jordan.id,
                "message": "   ",
                "priority": false
            }),
        })],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan empty peer send",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    assert_eq!(
        audit
            .count_peer_inbox_for_group_thread(&canal_id)
            .expect("inbox"),
        0,
        "Silence Soft: empty peer send must persist zero inbox rows"
    );
    assert_eq!(
        audit
            .list_messages_for_thread(&canal_id)
            .expect("canal")
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0
    );
}

#[tokio::test]
async fn one_target_per_call_refuses_multi_target_shape() {
    let store = open_migrated_store("one-target");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub(
        store,
        vec![String::new()],
        vec![Some(ToolCallRequest {
            call_id: "call-multi".into(),
            tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
            arguments: json!({
                "targets": [jordan.id],
                "target": jordan.id,
                "message": PEER_BODY,
                "priority": true
            }),
        })],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan multi target",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    assert_eq!(
        audit
            .count_peer_inbox_for_group_thread(&canal_id)
            .expect("inbox"),
        0
    );
    assert!(
        !canal_bodies(&audit, &canal_id)
            .iter()
            .any(|b| b.contains(PEER_BODY))
    );
}
