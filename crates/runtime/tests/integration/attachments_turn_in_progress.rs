//! Deterministic 409: a DM turn held open by a gated fake provider never consumes the
//! attachment ids of a concurrent second turn. Also `message.user_removed` on a refused DM turn.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::group_turn_post_helpers::post_turn_json;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

use crate::images::PNG;

#[derive(Clone)]
struct Gate {
    /// Requests seen by the provider.
    hits: Arc<AtomicUsize>,
    /// Signalled on every request arrival.
    arrived: Arc<Notify>,
    /// The first request waits here until the test releases it.
    release: Arc<Notify>,
}

async fn gated_chat(State(gate): State<Gate>) -> impl IntoResponse {
    let n = gate.hits.fetch_add(1, Ordering::SeqCst);
    gate.arrived.notify_one();
    if n == 0 {
        gate.release.notified().await;
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": "done" } }] })
        ),
    )
}

fn spawn_gated_provider(gate: Gate) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route("/v1/chat/completions", post(gated_chat))
        .with_state(gate);
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let _ = axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app).await;
        });
    });
    format!("http://127.0.0.1:{port}/v1")
}

fn temp_dir() -> PathBuf {
    static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);
    let dir = crate::test_temp_dir().join(format!(
        "krewos-att-gate-{}-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn query<T: rusqlite::types::FromSql>(dir: &Path, sql: &str, id: &str) -> T {
    rusqlite::Connection::open(dir.join("store.sqlite"))
        .unwrap()
        .query_row(sql, [id], |row| row.get(0))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_in_progress_409_leaves_attachment_unconsumed_then_retry_attaches() {
    let gate = Gate {
        hits: Arc::default(),
        arrived: Arc::default(),
        release: Arc::default(),
    };
    let base_url = spawn_gated_provider(gate.clone());
    let dir = temp_dir();
    let store = SqliteStore::open(dir.join("store.sqlite")).unwrap();
    store.migrate().unwrap();
    let agent_id = store.create_agent("Ada").unwrap().id;
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "gate-test-byok"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app = store_api_test_router(state.clone());

    // Turn 1: held open inside the provider call.
    let first = tokio::spawn({
        let app = app.clone();
        let agent_id = agent_id.clone();
        async move { post_turn_json(&app, json!({ "agent_id": agent_id, "message": "slow" })).await }
    });
    tokio::time::timeout(Duration::from_secs(10), gate.arrived.notified())
        .await
        .expect("first turn reached the provider");
    assert_eq!(gate.hits.load(Ordering::SeqCst), 1);
    let thread_id: String = query(
        &dir,
        "SELECT thread_id FROM messages WHERE role = 'user' AND body = ?1",
        "slow",
    );

    // Upload, then a second turn on the same DM thread while turn 1 is in flight.
    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .body(Body::from(PNG.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    let upload: Value =
        serde_json::from_slice(&upload.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let att = upload["id"].as_str().unwrap().to_string();

    let mut sub = Box::pin(state.event_bus().subscribe());
    let second_body = json!({
        "agent_id": agent_id,
        "thread_id": thread_id,
        "message": "with image",
        "attachment_ids": [att],
    });
    let (status, body) = post_turn_json(&app, second_body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "turn_in_progress");
    assert!(body.get("user_message_id").is_none(), "{body}");

    let user_rows: i64 = query(
        &dir,
        "SELECT COUNT(*) FROM messages WHERE role = 'user' AND thread_id = ?1",
        &thread_id,
    );
    assert_eq!(user_rows, 1, "the 409 persisted no user row");
    let owner: Option<String> = query(
        &dir,
        "SELECT message_id FROM message_attachments WHERE id = ?1",
        &att,
    );
    assert_eq!(owner, None, "a 409 never consumes the ids");
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(200), sub.next()).await {
        assert!(
            !matches!(
                event,
                RuntimeEvent::UserMessage(_) | RuntimeEvent::UserMessageRemoved(_)
            ),
            "the 409 emits neither message.user nor message.user_removed: {event:?}"
        );
    }
    assert_eq!(
        gate.hits.load(Ordering::SeqCst),
        1,
        "the 409 never reached the provider"
    );

    // Release turn 1 and let it finish.
    gate.release.notify_one();
    let (status, body) = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("first turn finishes")
        .unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");

    // Retry with the same id: accepted and attached to the new user row.
    let mut sub = Box::pin(state.event_bus().subscribe());
    let (status, body) = post_turn_json(&app, second_body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let user_message_id = body["user_message_id"].as_str().unwrap().to_string();
    let kinds = user_event_kinds(&mut sub).await;
    assert_eq!(
        kinds,
        vec![("message.user".to_string(), user_message_id.clone())],
        "a successful turn emits message.user and never message.user_removed"
    );
    let owner: Option<String> = query(
        &dir,
        "SELECT message_id FROM message_attachments WHERE id = ?1",
        &att,
    );
    assert_eq!(owner.as_deref(), Some(user_message_id.as_str()));
    let body_of_owner: String = query(
        &dir,
        "SELECT body FROM messages WHERE id = ?1",
        &user_message_id,
    );
    assert_eq!(body_of_owner, "with image");

    let _ = std::fs::remove_dir_all(&dir);
}

async fn user_event_kinds(
    sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(200), sub.next()).await {
        match event {
            RuntimeEvent::UserMessage(m) => out.push(("message.user".into(), m.message_id)),
            RuntimeEvent::UserMessageRemoved(m) => {
                out.push(("message.user_removed".into(), m.message_id))
            }
            _ => {}
        }
    }
    out
}

#[tokio::test]
async fn refused_dm_turn_emits_message_user_then_removed_and_releases_the_ids() {
    let dir = temp_dir();
    let store = SqliteStore::open(dir.join("store.sqlite")).unwrap();
    store.migrate().unwrap();
    let agent_id = store.create_agent("Ada").unwrap().id;
    // BYOK set but no LLM backend configured: the early-persisted user row is refused and deleted.
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "refused-test-byok"),
    )
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state.clone());
    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .body(Body::from(PNG.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    let upload: Value =
        serde_json::from_slice(&upload.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let att = upload["id"].as_str().unwrap().to_string();

    let mut sub = Box::pin(state.event_bus().subscribe());
    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "refused", "attachment_ids": [att] }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "missing_byok");
    assert!(
        body.get("user_message_id").is_none(),
        "a refused turn deletes its row: never a user_message_id: {body}"
    );

    let kinds = user_event_kinds(&mut sub).await;
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    assert_eq!(kinds[0].0, "message.user");
    assert_eq!(kinds[1].0, "message.user_removed");
    assert_eq!(
        kinds[0].1, kinds[1].1,
        "same message_id, removed after message.user"
    );

    let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE id = ?1",
            [&kinds[0].1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0, "the refused row is gone");
    let owner: Option<String> = conn
        .query_row(
            "SELECT message_id FROM message_attachments WHERE id = ?1",
            [&att],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owner, None, "the refused row released its attachment");
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Refused-turn state (BYOK, no LLM backend): the early-saved DM row is deleted on refusal.
fn refused_turn_app(dir: &Path) -> (Router, RuntimeApiState, String) {
    let store = SqliteStore::open(dir.join("store.sqlite")).unwrap();
    store.migrate().unwrap();
    let agent_id = store.create_agent("Ada").unwrap().id;
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "refused-test-byok"),
    )
    .with_attached_sqlite_store(store);
    (store_api_test_router(state.clone()), state, agent_id)
}

fn user_row_count(dir: &Path) -> i64 {
    rusqlite::Connection::open(dir.join("store.sqlite"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE role = 'user'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn failed_delete_of_a_refused_dm_row_emits_no_removed_and_keeps_the_row() {
    let dir = temp_dir();
    let (app, state, agent_id) = refused_turn_app(&dir);
    // Store fault: every delete of a user row aborts inside the store transaction.
    rusqlite::Connection::open(dir.join("store.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fault_user_delete BEFORE DELETE ON messages WHEN OLD.role = 'user' \
             BEGIN SELECT RAISE(ABORT, 'injected delete fault'); END;",
        )
        .unwrap();

    let mut sub = Box::pin(state.event_bus().subscribe());
    let (status, body) =
        post_turn_json(&app, json!({ "agent_id": agent_id, "message": "refused" })).await;
    assert!(status.is_server_error(), "{status} {body}");

    let kinds = user_event_kinds(&mut sub).await;
    assert_eq!(kinds.len(), 1, "message.user only, no removed: {kinds:?}");
    assert_eq!(kinds[0].0, "message.user");
    assert_eq!(
        user_row_count(&dir),
        1,
        "the failed delete left the row in place"
    );
    let still_there: i64 = query(
        &dir,
        "SELECT COUNT(*) FROM messages WHERE id = ?1",
        &kinds[0].1,
    );
    assert_eq!(still_there, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn removed_is_emitted_only_once_the_row_is_gone() {
    let dir = temp_dir();
    let (app, state, agent_id) = refused_turn_app(&dir);
    // Synchronous observer: queries the database at the exact moment each event is published.
    let seen: Arc<std::sync::Mutex<Vec<(&'static str, i64)>>> = Arc::default();
    {
        let seen = seen.clone();
        let db = dir.join("store.sqlite");
        state.event_bus().observe_publish(move |event| {
            let (kind, id) = match event {
                RuntimeEvent::UserMessage(m) => ("message.user", m.message_id.clone()),
                RuntimeEvent::UserMessageRemoved(m) => {
                    ("message.user_removed", m.message_id.clone())
                }
                _ => return,
            };
            let rows: i64 = rusqlite::Connection::open(&db)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM messages WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .unwrap();
            seen.lock().unwrap().push((kind, rows));
        });
    }
    let (status, body) =
        post_turn_json(&app, json!({ "agent_id": agent_id, "message": "refused" })).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![("message.user", 1), ("message.user_removed", 0)],
        "message.user after the insert commit; removed only after the delete commit"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
