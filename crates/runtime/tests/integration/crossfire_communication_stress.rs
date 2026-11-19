//! Crossfire communication stress (deterministic stub ingress).
//!
//! Tool loop allows multiple `send_to_agent` calls per wake.

use axum::http::StatusCode;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, SEND_DM_TO_USER_TOOL_NAME, SEND_TO_AGENT_TOOL_NAME,
    ToolCallRequest, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::json;
use std::path::PathBuf;
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

const CODE_ALPHA: &str = "CODE-ALPHA-774";
const HELD_42: &str = "HELD-42";
const URGENT_99: &str = "URGENT-99";
const RELAY_GO: &str = "GO";

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-crossfire-{label}-{}", std::process::id()));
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
) -> (axum::Router, PathBuf, RuntimeApiState) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tool_calls);
    (store_api_test_router(state.clone()), path, state)
}

async fn post_turn(
    app: &axum::Router,
    state: &RuntimeApiState,
    thread_id: &str,
    message: &str,
) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(
        app,
        state,
        json!({
            "thread_id": thread_id,
            "message": message
        }),
    )
    .await;
    status
}

fn peer_tool(target: &str, message: &str, priority: bool) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("peer-{}-{}", priority, message.len()),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({
            "target": target,
            "message": message,
            "priority": priority
        }),
    }
}

fn dm_tool(message: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("dm-{}", message.len()),
        tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
        arguments: json!({ "message": message }),
    }
}

fn canal_assistant_bodies(store: &SqliteStore, canal_id: &str) -> Vec<String> {
    store
        .list_messages_for_thread(canal_id)
        .expect("canal")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect()
}

fn assistant_bodies_on_agent_dm(store: &SqliteStore, agent_id: &str) -> Vec<String> {
    let Some(dm) = store.agent_dm_thread(agent_id).expect("dm lookup") else {
        return Vec::new();
    };
    store
        .list_messages_for_thread(&dm.id)
        .expect("dm messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect()
}

struct CrossfireRoster {
    canal_id: String,
    jordan: String,
    riley: String,
    quinn: String,
}

fn crossfire_roster(store: &SqliteStore) -> CrossfireRoster {
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let riley = store.create_agent("Riley").expect("riley");
    let quinn = store.create_agent("Quinn").expect("quinn");
    let (thread, _) = store
        .create_group_thread(&[
            morgan.id.clone(),
            jordan.id.clone(),
            riley.id.clone(),
            quinn.id.clone(),
        ])
        .expect("group");
    CrossfireRoster {
        canal_id: thread.id,
        jordan: jordan.id,
        riley: riley.id,
        quinn: quinn.id,
    }
}

fn peer_bodies_to_recipient(store: &SqliteStore, canal_id: &str, to_agent_id: &str) -> Vec<String> {
    store
        .list_peer_inbox_for_recipient(canal_id, to_agent_id)
        .expect("peer inbox")
        .into_iter()
        .map(|r| r.body)
        .collect()
}

#[tokio::test]
async fn crossfire_four_agent_broadcast_posts_then_quiescence() {
    let store = open_migrated_store("broadcast");
    let roster = crossfire_roster(&store);
    let bus = RuntimeEventBus::new();
    let path = store.path().to_path_buf();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![
        "Jordan line".into(),
        "Morgan line".into(),
        "Quinn line".into(),
        "Riley line".into(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ]);
    let app = store_api_test_router(state.clone());

    let status = post_turn(
        &app,
        &state,
        &roster.canal_id,
        "Crossfire warmup: one line each if you have something to add.",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("reopen");
    let assistants = canal_assistant_bodies(&audit, &roster.canal_id);
    assert_eq!(
        assistants.len(),
        4,
        "opening fan-out must post four assistant rows before silent continuation"
    );
    assert!(
        !assistants.iter().any(|b| b.contains(CODE_ALPHA)),
        "warmup must not leak crossfire secrets"
    );
}

#[tokio::test]
async fn crossfire_priority_peer_hidden_from_canal_inbox_retained_after_delivered() {
    let store = open_migrated_store("alpha");
    let roster = crossfire_roster(&store);
    let (app, path, state) = app_with_stub(
        store,
        vec![String::new(), String::new()],
        vec![Some(peer_tool(&roster.jordan, CODE_ALPHA, true)), None],
    );

    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Morgan send priority peer").await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("reopen");
    assert!(
        !canal_assistant_bodies(&audit, &roster.canal_id)
            .iter()
            .any(|b| b.contains(CODE_ALPHA)),
        "peer secret must not appear on the group canal"
    );
    assert_eq!(
        audit
            .count_peer_inbox_for_group_thread(&roster.canal_id)
            .expect("count"),
        1
    );
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&roster.canal_id, &roster.jordan)
            .expect("undelivered"),
        0,
        "priority orchestration marks delivered after nested wake"
    );
    let inbox = peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.jordan);
    assert!(
        inbox.iter().any(|b| b == CODE_ALPHA),
        "delivered=1 must not remove peer rows from inbox store (compile lane)"
    );
}

#[tokio::test]
async fn crossfire_held_pm_stays_undelivered_until_recipient_group_turn() {
    let store = open_migrated_store("held");
    let roster = crossfire_roster(&store);
    let (app, path, state) = app_with_stub(
        store,
        vec![String::new()],
        vec![Some(peer_tool(&roster.quinn, HELD_42, false))],
    );

    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Riley held peer to Quinn").await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("reopen");
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&roster.canal_id, &roster.quinn)
            .expect("held"),
        1
    );
    assert!(
        !canal_assistant_bodies(&audit, &roster.canal_id)
            .iter()
            .any(|b| b.contains(HELD_42))
    );

    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Quinn next group turn").await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("reopen2");
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&roster.canal_id, &roster.quinn)
            .expect("delivered"),
        0
    );
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.quinn)
            .iter()
            .any(|b| b == HELD_42)
    );
}

#[tokio::test]
async fn crossfire_tool_loop_sends_held_and_priority_in_one_sender_wake() {
    let store = open_migrated_store("two-pm");
    let roster = crossfire_roster(&store);
    let (app, path, state) = app_with_stub(
        store,
        vec![
            String::new(),
            String::new(),
            "PM envoyés selon consignes".into(),
        ],
        vec![
            Some(peer_tool(&roster.quinn, HELD_42, false)),
            Some(peer_tool(&roster.jordan, URGENT_99, true)),
            None,
        ],
    );

    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Riley held and urgent").await,
        StatusCode::ACCEPTED
    );
    let audit = SqliteStore::open(&path).expect("after both");
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.quinn)
            .iter()
            .any(|b| b == HELD_42)
    );
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.jordan)
            .iter()
            .any(|b| b == URGENT_99),
        "tool loop must persist both peer PMs in one @Riley turn"
    );
    assert!(
        canal_assistant_bodies(&audit, &roster.canal_id)
            .iter()
            .any(|b| b.contains("PM envoyés")),
        "final canal line after tool loop"
    );
}

#[tokio::test]
async fn crossfire_nested_priority_chain_drains_in_one_user_ingress() {
    let store = open_migrated_store("nested");
    let roster = crossfire_roster(&store);
    let (app, path, state) = app_with_stub(
        store,
        vec![
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            RELAY_GO.into(),
        ],
        vec![
            Some(peer_tool(&roster.riley, "relay-to-riley", true)),
            None,
            Some(peer_tool(&roster.jordan, RELAY_GO, true)),
            None,
            None,
        ],
    );

    assert_eq!(
        post_turn(
            &app,
            &state,
            &roster.canal_id,
            "@Morgan chain relay via Riley to Jordan",
        )
        .await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("after chain");
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.jordan)
            .iter()
            .any(|b| b == RELAY_GO)
    );
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&roster.canal_id, &roster.jordan)
            .expect("jordan undelivered"),
        0,
        "priority drain must chain nested riley→jordan in same user ingress"
    );
    assert!(
        canal_assistant_bodies(&audit, &roster.canal_id)
            .iter()
            .any(|b| b == RELAY_GO),
        "Jordan peer wake should post GO on canal"
    );
}

#[tokio::test]
async fn crossfire_send_dm_to_user_from_group_leaves_canal_silent() {
    let store = open_migrated_store("dm-user");
    let roster = crossfire_roster(&store);
    let (app, path, state) =
        app_with_stub(store, vec![String::new()], vec![Some(dm_tool(CODE_ALPHA))]);

    assert_eq!(
        post_turn(
            &app,
            &state,
            &roster.canal_id,
            "@Jordan send_dm_to_user with code",
        )
        .await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("reopen");
    assert!(
        canal_assistant_bodies(&audit, &roster.canal_id).is_empty(),
        "group canal must stay silent when only send_dm_to_user runs"
    );
    let jordan_dm = assistant_bodies_on_agent_dm(&audit, &roster.jordan);
    assert!(
        jordan_dm.iter().any(|b| b == CODE_ALPHA),
        "DM must land on Jordan 1:1 thread, got {jordan_dm:?}"
    );
}

#[tokio::test]
async fn crossfire_stub_sequence_priority_held_and_dm_invariants() {
    let store = open_migrated_store("sequence");
    let roster = crossfire_roster(&store);
    let (app, path, state) = app_with_stub(
        store,
        vec![
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
        vec![
            Some(peer_tool(&roster.jordan, CODE_ALPHA, true)),
            None,
            Some(peer_tool(&roster.quinn, HELD_42, false)),
            None,
            Some(peer_tool(&roster.jordan, URGENT_99, true)),
            None,
            Some(dm_tool(URGENT_99)),
            None,
        ],
    );

    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Morgan alpha").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Riley held").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Riley urgent").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_turn(&app, &state, &roster.canal_id, "@Jordan dm urgent").await,
        StatusCode::ACCEPTED
    );

    let audit = SqliteStore::open(&path).expect("final");
    let canal = canal_assistant_bodies(&audit, &roster.canal_id);
    assert!(
        !canal
            .iter()
            .any(|b| b.contains(CODE_ALPHA) || b.contains(URGENT_99)),
        "secrets must not be on canal via DM path, canal={canal:?}"
    );
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.jordan)
            .iter()
            .any(|b| b == CODE_ALPHA)
    );
    assert!(
        peer_bodies_to_recipient(&audit, &roster.canal_id, &roster.jordan)
            .iter()
            .any(|b| b == URGENT_99)
    );
    assert!(
        assistant_bodies_on_agent_dm(&audit, &roster.jordan)
            .iter()
            .any(|b| b == URGENT_99)
    );
}
