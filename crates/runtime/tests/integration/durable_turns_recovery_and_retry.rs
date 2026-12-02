//! Step 1 remediation tests: durable turn records, atomic acceptance, FIFO claims across restart,
//! running -> interrupted startup recovery, explicit retry, and request idempotency.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use http_body_util::BodyExt;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

use crate::images::PNG;

#[derive(Clone)]
struct ControlledProvider {
    hits: Arc<AtomicUsize>,
    arrived: Arc<Notify>,
    release: Arc<Notify>,
    hold_first: Arc<AtomicBool>,
    fail_mode: Arc<AtomicBool>,
}

struct ReleaseOnDrop(Arc<Notify>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.notify_waiters();
    }
}

impl ControlledProvider {
    fn new_holding_first() -> Self {
        Self {
            hits: Arc::default(),
            arrived: Arc::default(),
            release: Arc::default(),
            hold_first: Arc::new(AtomicBool::new(true)),
            fail_mode: Arc::new(AtomicBool::new(false)),
        }
    }

    fn release_guard(&self) -> ReleaseOnDrop {
        ReleaseOnDrop(Arc::clone(&self.release))
    }

    fn new_failing_then_ok() -> Self {
        Self {
            hits: Arc::default(),
            arrived: Arc::default(),
            release: Arc::default(),
            hold_first: Arc::new(AtomicBool::new(false)),
            fail_mode: Arc::new(AtomicBool::new(true)),
        }
    }
}

async fn controlled_chat(State(provider): State<ControlledProvider>) -> impl IntoResponse {
    let n = provider.hits.fetch_add(1, Ordering::SeqCst);
    provider.arrived.notify_waiters();
    if provider.hold_first.swap(false, Ordering::SeqCst) {
        provider.release.notified().await;
    }
    if provider.fail_mode.load(Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::RETRY_AFTER, "0"),
            ],
            json!({ "error": "upstream boom" }).to_string(),
        )
            .into_response();
    }
    let reply = format!("assistant-reply-{}", n + 1);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": reply } }] })
        ),
    )
        .into_response()
}

fn spawn_controlled_provider(provider: ControlledProvider) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(controlled_chat))
        .with_state(provider);
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().expect("rt").block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("tokio listener"),
                app,
            )
            .await;
        });
    });
    format!("http://127.0.0.1:{port}/v1")
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-durable-turns-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("response");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, json)
}

async fn upload_png(app: &Router) -> String {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .body(Body::from(PNG.to_vec()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let wire: Value = serde_json::from_slice(&bytes).expect("json");
    wire["id"].as_str().expect("attachment id").to_string()
}

fn query_turn_status_and_attempts(db_path: &Path, turn_id: &str) -> (String, i64) {
    rusqlite::Connection::open(db_path)
        .expect("open")
        .query_row(
            "SELECT status, attempt_count FROM turns WHERE id = ?1",
            [turn_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("turn row")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_dm_turn_is_marked_interrupted_on_restart_and_retried_explicitly() {
    let provider = ControlledProvider::new_holding_first();
    let _release_on_drop = provider.release_guard();
    let base_url = spawn_controlled_provider(provider.clone());
    let dir = temp_dir("dm-restart-retry");
    let db_path = dir.join("store.sqlite");

    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Nova").expect("agent");

    let state1 = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app1 = store_api_test_router(state1.clone());

    let in_flight = tokio::spawn({
        let app1 = app1.clone();
        let agent_id = agent.id.clone();
        async move {
            send_json(
                &app1,
                "POST",
                "/api/turns",
                &[],
                Some(json!({ "agent_id": agent_id, "message": "interrupt me" })),
            )
            .await
        }
    });

    tokio::time::timeout(Duration::from_secs(5), provider.arrived.notified())
        .await
        .expect("turn reached provider");

    // Verify turn is durable in SQLite with status = 'running'.
    let (turn_id, user_message_id, thread_id): (String, String, String) =
        rusqlite::Connection::open(&db_path)
            .expect("open")
            .query_row(
                "SELECT id, user_message_id, thread_id FROM turns WHERE status = 'running'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("running turn in sqlite");

    // Simulate process crash while the turn is running.
    in_flight.abort();
    drop(app1);
    drop(state1);

    // Restart on the same SQLite database: running turn must become interrupted, not auto-retried.
    let reopened = SqliteStore::open(&db_path).expect("reopen");
    reopened.migrate().expect("migrate on restart");
    let state2 = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        reopened,
    );
    let app2 = store_api_test_router(state2.clone());

    let (status_after_recovery, attempts) = query_turn_status_and_attempts(&db_path, &turn_id);
    assert_eq!(status_after_recovery, "interrupted");
    assert_eq!(attempts, 1);

    // Transcript endpoint exposes turn_status = "interrupted" and turn_id on the user message.
    let (msg_status, msg_wire) = send_json(
        &app2,
        "GET",
        &format!("/api/agents/{}/threads/{}/messages", agent.id, thread_id),
        &[],
        None,
    )
    .await;
    assert_eq!(msg_status, StatusCode::OK);
    let messages = msg_wire["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["id"], user_message_id);
    assert_eq!(messages[0]["turn_status"], "interrupted");
    assert_eq!(messages[0]["turn_id"], turn_id);

    // Explicit retry reuses the same user_message_id, clears turn_status, and completes.
    let (retry_status, retry_wire) = send_json(
        &app2,
        "POST",
        &format!("/api/turns/{turn_id}/retry"),
        &[],
        None,
    )
    .await;
    assert_eq!(retry_status, StatusCode::OK, "retry response: {retry_wire}");
    assert_eq!(retry_wire["user_message_id"], user_message_id);
    assert!(retry_wire["completed"]["assistant_message_id"].is_string());

    let (status_after_retry, attempts_after_retry) =
        query_turn_status_and_attempts(&db_path, &turn_id);
    assert_eq!(status_after_retry, "completed");
    assert_eq!(attempts_after_retry, 2);

    // Verify transcript has 1 user row (turn_status cleared) + 1 assistant row.
    let (_, msg_wire_after) = send_json(
        &app2,
        "GET",
        &format!("/api/agents/{}/threads/{}/messages", agent.id, thread_id),
        &[],
        None,
    )
    .await;
    let messages_after = msg_wire_after["messages"].as_array().expect("messages");
    assert_eq!(messages_after.len(), 2, "{messages_after:?}");
    assert_eq!(messages_after[0]["id"], user_message_id);
    assert!(messages_after[0].get("turn_status").is_none());
    assert_eq!(messages_after[1]["role"], "assistant");

    // Retrying an already-completed turn must be rejected with 409 Conflict.
    let (conflict_status, conflict_wire) = send_json(
        &app2,
        "POST",
        &format!("/api/turns/{turn_id}/retry"),
        &[],
        None,
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT, "{conflict_wire}");
    assert_eq!(conflict_wire["error"], "turn_not_retryable");

    provider.release.notify_waiters();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_group_turns_survive_restart_and_drain_in_fifo_order_while_running_is_interrupted() {
    let provider = ControlledProvider::new_holding_first();
    let _release_on_drop = provider.release_guard();
    let base_url = spawn_controlled_provider(provider.clone());
    let dir = temp_dir("group-restart-fifo");
    let db_path = dir.join("store.sqlite");

    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (group, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");

    let state1 = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app1 = store_api_test_router(state1.clone());

    // Enqueue 3 turns: turn 1 claims the thread and blocks inside the provider; turns 2 & 3 stay queued in SQLite.
    let (s1, w1) = send_json(
        &app1,
        "POST",
        "/api/turns",
        &[],
        Some(json!({ "thread_id": group.id, "message": "@Alpha first_running" })),
    )
    .await;
    assert_eq!(s1, StatusCode::ACCEPTED);
    let turn1_id = w1["accepted"]["turn_id"]
        .as_str()
        .expect("turn1")
        .to_string();

    tokio::time::timeout(Duration::from_secs(5), provider.arrived.notified())
        .await
        .expect("turn 1 reached provider");

    let (s2, w2) = send_json(
        &app1,
        "POST",
        "/api/turns",
        &[],
        Some(json!({ "thread_id": group.id, "message": "@Alpha second_queued" })),
    )
    .await;
    assert_eq!(s2, StatusCode::ACCEPTED);
    assert_eq!(w2["accepted"]["queue_position"], 0);
    let turn2_id = w2["accepted"]["turn_id"]
        .as_str()
        .expect("turn2")
        .to_string();

    let (s3, w3) = send_json(
        &app1,
        "POST",
        "/api/turns",
        &[],
        Some(json!({ "thread_id": group.id, "message": "@Alpha third_queued" })),
    )
    .await;
    assert_eq!(s3, StatusCode::ACCEPTED);
    assert_eq!(w3["accepted"]["queue_position"], 1);
    let turn3_id = w3["accepted"]["turn_id"]
        .as_str()
        .expect("turn3")
        .to_string();

    // Simulate restart: drop state1 and open state2 on the same SQLite database with sequential stub replies.
    drop(app1);
    drop(state1);

    let reopened = SqliteStore::open(&db_path).expect("reopen");
    reopened.migrate().expect("migrate on restart");
    let state2 = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        reopened,
    )
    .with_ingress_stub_sequential_replies(vec![
        "reply-to-second".into(),
        "reply-to-third".into(),
        "reply-to-retried-first".into(),
    ])
    .with_ingress_stub_prompt_capture();
    let app2 = store_api_test_router(state2.clone());

    // Flush recovered queued group turns.
    state2.flush_group_turn_queues().await;

    // Turn 1 was running at crash time -> must be marked interrupted, while turns 2 and 3 completed in FIFO order!
    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn1_id),
        ("interrupted".into(), 1)
    );
    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn2_id),
        ("completed".into(), 1)
    );
    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn3_id),
        ("completed".into(), 1)
    );

    let prompts = state2
        .ingress_stub_sequential_provider()
        .expect("provider")
        .captured_prompts();
    // Each single-member group turn runs 1 opening wake and stops without self-continuation (2 total for turns 2 & 3).
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[0]
            .iter()
            .any(|m| m.content.contains("second_queued")),
        "first recovered turn opening wake must include second_queued: {:?}",
        prompts[0]
    );
    assert!(
        prompts[1]
            .iter()
            .any(|m| m.content.contains("third_queued")),
        "second recovered turn opening wake must include third_queued: {:?}",
        prompts[1]
    );

    let pre_retry_audit = SqliteStore::open(&db_path).expect("pre_retry_audit");
    let pre_retry_assistants: Vec<String> = pre_retry_audit
        .list_messages_for_thread(&group.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect();
    assert_eq!(
        pre_retry_assistants,
        vec!["reply-to-second".to_string(), "reply-to-third".to_string()]
    );

    // Explicitly retry interrupted turn 1 -> 202 Accepted, then drains on the group worker.
    let (retry_status, retry_wire) = send_json(
        &app2,
        "POST",
        &format!("/api/turns/{turn1_id}/retry"),
        &[],
        None,
    )
    .await;
    assert_eq!(retry_status, StatusCode::ACCEPTED, "{retry_wire}");
    assert_eq!(retry_wire["accepted"]["turn_id"], turn1_id);
    state2.flush_group_turn_queues().await;

    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn1_id),
        ("completed".into(), 2)
    );

    let audit = SqliteStore::open(&db_path).expect("audit");
    let all_messages = audit.list_messages_for_thread(&group.id).expect("messages");
    let user_messages: Vec<_> = all_messages
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .collect();
    assert_eq!(
        user_messages.len(),
        3,
        "explicit retry must reuse the existing user message row"
    );
    assert!(user_messages.iter().all(|m| m.turn_status.is_none()));
    let assistant_bodies: Vec<&str> = all_messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body.as_str())
        .collect();
    assert_eq!(
        assistant_bodies,
        vec![
            "reply-to-retried-first",
            "reply-to-second",
            "reply-to-third"
        ]
    );

    provider.release.notify_waiters();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_turn_with_attachment_retries_explicitly_and_preserves_attachment() {
    let provider = ControlledProvider::new_failing_then_ok();
    let base_url = spawn_controlled_provider(provider.clone());
    let dir = temp_dir("failed-attachment-retry");
    let db_path = dir.join("store.sqlite");

    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Ada").expect("agent");

    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app = store_api_test_router(state.clone());

    let att_id = upload_png(&app).await;
    let (status, fail_wire) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[],
        Some(json!({
            "agent_id": agent.id,
            "message": "analyze this image",
            "attachment_ids": [att_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{fail_wire}");
    let user_message_id = fail_wire["user_message_id"]
        .as_str()
        .expect("user_message_id")
        .to_string();

    let turn_id: String = rusqlite::Connection::open(&db_path)
        .expect("open")
        .query_row(
            "SELECT id FROM turns WHERE user_message_id = ?1",
            [&user_message_id],
            |row| row.get(0),
        )
        .expect("turn id");
    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn_id),
        ("failed".into(), 1)
    );

    // Switch provider to succeed and retry the failed turn.
    provider.fail_mode.store(false, Ordering::SeqCst);
    let (retry_status, retry_wire) = send_json(
        &app,
        "POST",
        &format!("/api/turns/{turn_id}/retry"),
        &[],
        None,
    )
    .await;
    assert_eq!(retry_status, StatusCode::OK, "{retry_wire}");
    assert_eq!(retry_wire["user_message_id"], user_message_id);
    assert_eq!(
        query_turn_status_and_attempts(&db_path, &turn_id),
        ("completed".into(), 2)
    );

    let audit = SqliteStore::open(&db_path).expect("audit");
    let attached = audit
        .list_attachments_for_message(&user_message_id)
        .expect("attachments");
    assert_eq!(attached.len(), 1);
    assert_eq!(attached[0].id, att_id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_idempotency_deduplicates_identical_requests_and_rejects_mismatched_payload() {
    let provider = ControlledProvider::new_failing_then_ok();
    provider.fail_mode.store(false, Ordering::SeqCst);
    let base_url = spawn_controlled_provider(provider.clone());
    let dir = temp_dir("idempotency");
    let db_path = dir.join("store.sqlite");

    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Ada").expect("agent");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[agent.id.clone(), bob.id.clone()])
        .expect("group");

    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app = store_api_test_router(state.clone());

    let att_id = upload_png(&app).await;
    let dm_payload = json!({
        "agent_id": agent.id,
        "message": "idempotent hello",
        "attachment_ids": [att_id],
    });

    // First call with Idempotency-Key header.
    let (s1, w1) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "idem-dm-1")],
        Some(dm_payload.clone()),
    )
    .await;
    assert_eq!(s1, StatusCode::OK, "{w1}");
    assert_eq!(provider.hits.load(Ordering::SeqCst), 1);

    // Second call with same key (even when attachment was already claimed by the first call!).
    let (s2, w2) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "idem-dm-1")],
        Some(dm_payload.clone()),
    )
    .await;
    assert_eq!(s2, StatusCode::OK, "{w2}");
    assert_eq!(
        w1, w2,
        "idempotent replay must return the exact same response"
    );
    assert_eq!(
        provider.hits.load(Ordering::SeqCst),
        1,
        "idempotent replay must not invoke the LLM again"
    );

    // Third call with body `idempotency_key` matching the same key and payload.
    let mut dm_payload_with_body_key = dm_payload.clone();
    dm_payload_with_body_key["idempotency_key"] = json!("idem-dm-1");
    let (s3, w3) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[],
        Some(dm_payload_with_body_key),
    )
    .await;
    assert_eq!(s3, StatusCode::OK, "{w3}");
    assert_eq!(w1, w3);

    // Same Idempotency-Key with different message -> 409 idempotency_conflict.
    let (s_conflict, w_conflict) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "idem-dm-1")],
        Some(json!({
            "agent_id": agent.id,
            "message": "different message",
        })),
    )
    .await;
    assert_eq!(s_conflict, StatusCode::CONFLICT, "{w_conflict}");
    assert_eq!(w_conflict["error"], "idempotency_conflict");

    // Mismatched header and body idempotency_key -> 400 Bad Request.
    let (s_mismatch, w_mismatch) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "header-key")],
        Some(json!({
            "agent_id": agent.id,
            "message": "mismatch",
            "idempotency_key": "body-key",
        })),
    )
    .await;
    assert_eq!(s_mismatch, StatusCode::BAD_REQUEST, "{w_mismatch}");

    // Group turn idempotency: two POSTs with same key return the same turn_id and user_message_id.
    let group_payload = json!({
        "thread_id": group.id,
        "message": "@Ada group idempotent",
    });
    let (gs1, gw1) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "idem-grp-1")],
        Some(group_payload.clone()),
    )
    .await;
    assert_eq!(gs1, StatusCode::ACCEPTED, "{gw1}");
    let (gs2, gw2) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[("Idempotency-Key", "idem-grp-1")],
        Some(group_payload),
    )
    .await;
    assert_eq!(gs2, StatusCode::ACCEPTED, "{gw2}");
    assert_eq!(gw1["accepted"]["turn_id"], gw2["accepted"]["turn_id"]);
    assert_eq!(gw1["user_message_id"], gw2["user_message_id"]);

    state.flush_group_turn_queues().await;

    let audit = SqliteStore::open(&db_path).expect("audit");
    let group_users: Vec<_> = audit
        .list_messages_for_thread(&group.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::User)
        .collect();
    assert_eq!(
        group_users.len(),
        1,
        "group turn idempotency must persist only one user row"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopened_store_seeds_turn_id_counter_above_persisted_turns_so_new_turns_do_not_collide() {
    let provider = ControlledProvider::new_failing_then_ok();
    provider.fail_mode.store(false, Ordering::SeqCst);
    let base_url = spawn_controlled_provider(provider);
    let dir = temp_dir("turn-id-restart-seed");
    let db_path = dir.join("store.sqlite");

    // Seed a database with existing completed turns (`turn-1` .. `turn-200`) from a prior process run
    // where the in-memory `TURN_ID_COUNTER` of a fresh process starts at 1 (or any lower counter <= 200).
    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Jake").expect("agent");
    let dm = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("dm thread");
    drop(store);

    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw conn");
        for i in 1..=200 {
            let msg_id = format!("turn-msg-{i}-0");
            let turn_id = format!("turn-{i}");
            conn.execute(
                "INSERT INTO messages (id, thread_id, role, body, created_at) VALUES (?1, ?2, 'user', 'prior', '1000.000000000Z')",
                rusqlite::params![msg_id, dm.id],
            )
            .expect("insert prior msg");
            conn.execute(
                "INSERT INTO turns (id, thread_id, kind, agent_id, user_message_id, user_body, status, attempt_count, created_at, started_at, finished_at) \
                 VALUES (?1, ?2, 'agent', ?3, ?4, 'prior', 'completed', 1, '1000.000000000Z', '1000.000000000Z', '1000.000000001Z')",
                rusqlite::params![turn_id, dm.id, agent.id, msg_id],
            )
            .expect("insert prior turn");
        }
    }

    // Reopen and migrate as on container startup.
    let reopened = SqliteStore::open(&db_path).expect("reopen");
    reopened.migrate().expect("migrate on startup");
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        reopened,
    );
    let app = store_api_test_router(state);

    // First turn after restart must succeed on the first try without colliding with `turn-1`..`turn-200`.
    let (status1, wire1) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[],
        Some(json!({ "agent_id": agent.id, "message": "first turn after restart" })),
    )
    .await;
    assert_eq!(status1, StatusCode::OK, "first turn failed: {wire1}");

    let (status2, wire2) = send_json(
        &app,
        "POST",
        "/api/turns",
        &[],
        Some(json!({ "agent_id": agent.id, "message": "second turn after restart" })),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "second turn failed: {wire2}");

    let _ = std::fs::remove_dir_all(&dir);
}
