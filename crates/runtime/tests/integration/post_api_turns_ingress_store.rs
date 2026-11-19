//! `POST /api/turns` → store txn wiring.
//!
//! [`PostTurnBody`]: `agent_id` + `message` + optional `thread_id` + optional `skill_id`, `deny_unknown_fields` (no BYOK).
//! Deserialize/HTTP 4xx on unknown keys; create-thread-on-turn; 404 thread_id;
//! Title = trim + trunc 60 only (never secret-shaped).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::{
    MessageRole, SqliteStore, StoreError, UNAVAILABLE_FAIL_CLOSED_DETAIL, schema_sql,
};
use krewos_runtime::{
    INGRESS_THREAD_TITLE_MAX_LEN, PostTurnBody, RuntimeApiState, RuntimeEventBus,
    agent_loop::ByokCredentials, events_test_router_state, ingress_thread_title_from_user_message,
    ingress_thread_title_red_safe, store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const STUB_ASSISTANT_REPLY: &str = "assistant-red-reply";

/// Green maps this user message to `append_turn_messages` bodies that trigger the store rollback sentinel.
pub(crate) const INGRESS_MID_TURN_FAIL_MESSAGE: &str = "krewos-red-ingress-append-fail";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-red-turn-store-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed open");
    conn.execute_batch(schema_sql()).expect("seed schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Turn Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("seed agent");
}

fn seed_agent_and_thread(path: &PathBuf, agent_id: &str, thread_id: &str) {
    seed_agent(path, agent_id);
    let conn = rusqlite::Connection::open(path).expect("seed open thread");
    conn.execute(
        "INSERT INTO threads (id, agent_id, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![thread_id, agent_id, "2026-01-01T00:00:01Z"],
    )
    .expect("seed thread");
}

fn seed_two_agents_one_thread(path: &PathBuf, agent_a: &str, agent_b: &str, thread_on_a: &str) {
    seed_agent_and_thread(path, agent_a, thread_on_a);
    let conn = rusqlite::Connection::open(path).expect("seed agent b");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_b, "Other Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("seed agent b");
}

fn count_all_messages_at(path: &PathBuf) -> u32 {
    let conn = rusqlite::Connection::open(path).expect("count open");
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|n| n.max(0) as u32)
    .expect("count all messages")
}

async fn post_turn_raw(app: &axum::Router, body_json: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_json.to_string()))
                .expect("post request"),
        )
        .await
        .expect("post response")
}

async fn post_turn_valid(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
    let _: PostTurnBody = serde_json::from_value(body.clone()).expect("valid PostTurnBody fixture");
    post_turn_raw(app, &body.to_string()).await
}

fn app_with_store(path: &PathBuf) -> axum::Router {
    let store = SqliteStore::open(path).expect("open db");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    );
    store_api_test_router(state)
}

async fn fetch_agent_thread_list(app: &axum::Router, agent_id: &str) -> Vec<serde_json::Value> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{agent_id}/threads"))
                .body(Body::empty())
                .expect("get"),
        )
        .await
        .expect("get response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let parsed: Value = serde_json::from_str(&String::from_utf8_lossy(&bytes)).expect("json");
    parsed["threads"].as_array().cloned().unwrap_or_default()
}

#[test]
fn post_turn_body_deserializes_optional_thread_id_only() {
    let with_thread: PostTurnBody = serde_json::from_value(json!({
        "agent_id": "a",
        "message": "hi",
        "thread_id": "thread-1",
    }))
    .expect("deserialize with thread_id");
    assert_eq!(with_thread.thread_id.as_deref(), Some("thread-1"));

    let without: PostTurnBody = serde_json::from_value(json!({
        "agent_id": "a",
        "message": "hi",
    }))
    .expect("deserialize without thread_id");
    assert!(without.thread_id.is_none());

    let with_skill: PostTurnBody = serde_json::from_value(json!({
        "agent_id": "a",
        "message": "hi",
        "skill_id": "env-setup",
    }))
    .expect("deserialize with skill_id");
    assert_eq!(with_skill.skill_id.as_deref(), Some("env-setup"));
}

#[test]
fn post_turn_body_deny_unknown_fields_rejects_extra_and_byok_keys() {
    let base = json!({
        "agent_id": "agent-red",
        "message": "hello",
    });

    let unknown = json!({
        "agent_id": "agent-red",
        "message": "hello",
        "unexpected_field": true,
    });
    assert!(
        serde_json::from_value::<PostTurnBody>(unknown).is_err(),
        "deny_unknown_fields must reject unexpected keys"
    );

    for forbidden_key in ["byok", "api_key", "openrouter_api_key", "authorization"] {
        let mut body = base.clone();
        body.as_object_mut()
            .expect("object")
            .insert(forbidden_key.to_string(), json!("must-not-accept"));
        assert!(
            serde_json::from_value::<PostTurnBody>(body).is_err(),
            "PostTurnBody must not accept BYOK/credential key `{forbidden_key}`"
        );
    }
}

#[tokio::test]
async fn post_turn_http_rejects_byok_and_unknown_fields_with_4xx_no_store_writes() {
    let path = temp_db_path("reject-body-keys");
    let agent_id = "agent-reject-keys-red";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path);

    for body_json in [
        r#"{"agent_id":"agent-reject-keys-red","message":"hi","byok":{"api_key":"x"}}"#,
        r#"{"agent_id":"agent-reject-keys-red","message":"hi","api_key":"sk-test"}"#,
        r#"{"agent_id":"agent-reject-keys-red","message":"hi","extra":1}"#,
    ] {
        let response = post_turn_raw(&app, body_json).await;
        assert!(
            response.status().is_client_error(),
            "invalid POST body must fail with 4xx (deserialize deny_unknown_fields), got {} for {body_json}",
            response.status()
        );
    }

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(audit.count_threads_for_agent(agent_id).expect("threads"), 0);
    assert_eq!(count_all_messages_at(&path), 0);
}

#[tokio::test]
async fn post_turn_without_thread_id_creates_thread_with_title_and_persists_messages() {
    let path = temp_db_path("create-thread-on-turn");
    let agent_id = "agent-create-thread-red";
    seed_agent(&path, agent_id);

    let user_message = "  Summarize the quarterly report for the team  ";
    let expected_title = ingress_thread_title_from_user_message(user_message);
    assert!(expected_title.len() <= INGRESS_THREAD_TITLE_MAX_LEN);
    assert!(ingress_thread_title_red_safe(&expected_title, user_message));

    let app = app_with_store(&path);
    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body_text = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    let completed: serde_json::Value =
        serde_json::from_slice(&body_text).expect("POST /api/turns JSON");
    let thread_id_from_response = completed
        .get("completed")
        .and_then(|c| c.get("thread_id"))
        .and_then(|v| v.as_str())
        .expect("completed.thread_id when store creates thread on turn");

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(agent_id).expect("threads"),
        1,
        "missing thread_id must create exactly one new thread for the agent"
    );
    let threads = audit
        .list_threads_for_agent(agent_id)
        .expect("list threads");
    let thread_id = threads[0].id.clone();
    assert_eq!(
        thread_id_from_response,
        thread_id.as_str(),
        "POST completed must return persisted thread id for new-thread turns"
    );
    assert_eq!(
        audit.count_messages_for_thread(&thread_id).expect("count"),
        2,
        "create-thread + append_turn_messages must persist user + assistant in one txn"
    );
    let messages = audit
        .list_messages_for_thread(&thread_id)
        .expect("list messages");
    assert_eq!(messages[0].role, MessageRole::User);
    assert_eq!(messages[0].body.trim(), user_message.trim());
    assert_eq!(messages[1].role, MessageRole::Assistant);
    assert_eq!(messages[1].body, STUB_ASSISTANT_REPLY);

    let list_rows = fetch_agent_thread_list(&app, agent_id).await;
    assert!(
        list_rows.is_empty(),
        "private DM must not appear in GET /api/agents/{{id}}/threads"
    );
    assert!(ingress_thread_title_red_safe(&expected_title, user_message));
    assert!(!user_message.contains(TEST_SERVER_BYOK_SECRET));
    assert_ne!(user_message.trim(), INGRESS_MID_TURN_FAIL_MESSAGE);
}

#[tokio::test]
async fn post_turn_two_agent_turns_without_thread_id_reuse_single_dm() {
    let path = temp_db_path("reuse-dm");
    let agent_id = "agent-reuse-dm";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path);

    let first = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "first",
        }),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let second = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "second",
        }),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(agent_id).expect("dm count"),
        1
    );
    let dm = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("dm row");
    assert_eq!(
        audit.count_messages_for_thread(&dm.id).expect("msgs"),
        4,
        "two turns → four messages on canonical DM"
    );
}

#[tokio::test]
async fn post_turn_with_thread_id_appends_to_existing_thread_only() {
    let path = temp_db_path("explicit-thread");
    let agent_id = "agent-explicit-thread-red";
    let thread_id = "thread-explicit-red";
    seed_agent_and_thread(&path, agent_id, thread_id);

    let app = app_with_store(&path);
    let user_message = "append on existing thread";
    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
            "thread_id": thread_id,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(agent_id).expect("threads"),
        1,
        "explicit thread_id must not create another thread"
    );
    assert_eq!(
        audit.count_messages_for_thread(thread_id).expect("count"),
        2
    );
    assert_eq!(count_all_messages_at(&path), 2);
}

#[tokio::test]
async fn post_turn_unknown_thread_id_returns_404_without_new_threads_or_messages() {
    let path = temp_db_path("unknown-thread");
    let agent_id = "agent-unknown-thread-red";
    seed_agent(&path, agent_id);

    let app = app_with_store(&path);
    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "should not persist",
            "thread_id": "thread-does-not-exist",
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "unknown thread_id must fail-closed with 404"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(audit.count_threads_for_agent(agent_id).expect("threads"), 0);
    assert_eq!(audit.count_all_threads().expect("all threads"), 0);
    assert_eq!(count_all_messages_at(&path), 0);
}

#[tokio::test]
async fn post_turn_foreign_thread_id_returns_404_without_side_effects() {
    let path = temp_db_path("foreign-thread");
    let agent_a = "agent-owner-red";
    let agent_b = "agent-foreign-red";
    let thread_on_a = "thread-owned-by-a";
    seed_two_agents_one_thread(&path, agent_a, agent_b, thread_on_a);

    let app = app_with_store(&path);
    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_b,
            "message": "wrong agent for thread",
            "thread_id": thread_on_a,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "thread_id owned by another agent must return 404"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(agent_b).expect("threads b"),
        0,
        "no orphan thread for posting agent"
    );
    assert_eq!(
        audit
            .count_messages_for_thread(thread_on_a)
            .expect("msgs a"),
        0,
        "foreign-agent POST must not append messages to the other agent's thread"
    );
    assert_eq!(count_all_messages_at(&path), 0);
}

#[tokio::test]
async fn post_turn_mid_turn_store_failure_leaves_zero_threads_and_messages() {
    let path = temp_db_path("turn-rollback");
    let agent_id = "agent-turn-rollback-red";
    seed_agent(&path, agent_id);

    let store = SqliteStore::open(&path).expect("open store");
    store.test_seam_fail_turn_transaction();
    let app = store_api_test_router(RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    ));
    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": INGRESS_MID_TURN_FAIL_MESSAGE,
        }),
    )
    .await;
    assert!(
        response.status().is_server_error(),
        "mid-turn append_turn_messages failure must fail-closed on HTTP (5xx), got {}",
        response.status()
    );

    let audit = SqliteStore::open(&path).expect("reopen for audit");
    assert_eq!(
        audit
            .count_messages_for_thread(
                &audit
                    .agent_dm_thread(agent_id)
                    .expect("dm lookup")
                    .expect("dm created before LLM")
                    .id,
            )
            .expect("msg count"),
        0,
        "failed append must not leave partial messages on canonical DM"
    );
    assert_eq!(count_all_messages_at(&path), 0);

    let other_agent = "agent-turn-rollback-sentinel";
    seed_agent(&path, other_agent);
    let audit = SqliteStore::open(&path).expect("reopen for sentinel");
    let thread_id = audit
        .create_thread(other_agent)
        .expect("reference thread for store sentinel");
    audit.test_seam_fail_turn_transaction();
    let direct_err = audit
        .append_turn_messages(&thread_id.id, "user turn body", "assistant turn body")
        .expect_err("store sentinel reference");
    assert_eq!(
        direct_err,
        StoreError::FailClosed {
            detail: UNAVAILABLE_FAIL_CLOSED_DETAIL.into(),
        }
    );
}

#[tokio::test]
async fn post_turn_without_store_still_runs_sse_path_without_persistence() {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_stub_llm(
        bus.clone(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(state);

    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": "agent-no-store",
            "message": "no sqlite attached",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn post_turn_without_store_and_without_agent_id_is_bad_request() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(state);

    for body in [
        json!({ "message": "no agent" }),
        json!({ "agent_id": "  ", "message": "blank" }),
    ] {
        let response = post_turn_valid(&app, body.clone()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let json: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(json["error"], "bad_request", "{json}");
    }
}

#[tokio::test]
async fn dm_turn_continues_when_ingress_future_is_aborted() {
    use futures::StreamExt;
    use krewos_events::{AGENT_DETAIL_TURN_DONE, AgentState, RuntimeEvent};
    use krewos_runtime::run_turn_ingress;
    use std::time::Duration;

    let path = temp_db_path("abort-dm");
    let agent_id = "agent-abort-dm";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("open");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_stub_llm(
        bus.clone(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store);

    let events = bus.subscribe();
    tokio::pin!(events);

    let body = PostTurnBody {
        agent_id: Some(agent_id.into()),
        message: "survive abort".into(),
        thread_id: None,
        skill_id: None,
        attachment_ids: Vec::new(),
    };
    let state = state.clone();
    let handle = tokio::spawn(async move { run_turn_ingress(&state, body).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.abort();

    let (turn_completed, idle_turn_done) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut turn_completed = None;
        let mut idle_turn_done = false;
        while let Some(event) = events.next().await {
            match event {
                RuntimeEvent::TurnCompleted(done) => turn_completed = Some(done),
                RuntimeEvent::AgentStatus(status)
                    if status.state == AgentState::Idle
                        && status.detail == AGENT_DETAIL_TURN_DONE =>
                {
                    idle_turn_done = true;
                }
                _ => {}
            }
            if turn_completed.is_some() && idle_turn_done {
                break;
            }
        }
        (turn_completed, idle_turn_done)
    })
    .await
    .expect("turn must finish on the bus after ingress abort");

    let done = turn_completed.expect("turn.completed must be published for the detached turn");
    assert_eq!(
        done.http_outcome, "completed",
        "detached DM turn must complete successfully"
    );
    assert!(
        idle_turn_done,
        "agent must return to Idle with turn_done after the detached turn completes"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let dm = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("dm thread");
    assert_eq!(done.thread_id, dm.id);
    let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
    assert!(
        messages.iter().any(|m| m.role == MessageRole::User),
        "user line must be stored before the model runs"
    );
    assert!(
        messages.iter().any(|m| m.role == MessageRole::Assistant),
        "assistant reply must still be stored when ingress is aborted"
    );
}
