//! Image attachments on `POST /api/turns` (DM + group), thread reads, and the bus.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::group_turn_post_helpers::{post_group_turn_and_flush, post_turn_json};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::images::{JPEG, PNG};

/// Every API error is `{"error": <code>, "detail": <words>}`, nothing more.
fn assert_api_error(body: &Value, code: &str) {
    let keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    assert_eq!(keys, ["detail", "error"], "{body}");
    assert_eq!(body["error"], code, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "{body}"
    );
}
fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-att-turns-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_store(dir: &Path) -> SqliteStore {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

fn stub_state(store: SqliteStore) -> RuntimeApiState {
    RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "attachments-test-byok"),
        store,
    )
}

struct Fixture {
    dir: PathBuf,
    state: RuntimeApiState,
    app: axum::Router,
    agent_id: String,
}

fn fixture(label: &str) -> Fixture {
    let dir = temp_dir(label);
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let state = stub_state(store);
    Fixture {
        app: store_api_test_router(state.clone()),
        dir,
        state,
        agent_id,
    }
}

async fn upload(app: &axum::Router, bytes: &[u8]) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from(bytes.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["id"].as_str().unwrap().to_string()
}

async fn upload_n(app: &axum::Router, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..n {
        ids.push(
            upload(
                app,
                if i % 2 == 0 {
                    PNG.as_slice()
                } else {
                    JPEG.as_slice()
                },
            )
            .await,
        );
    }
    ids
}

async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn count(dir: &Path, sql: &str) -> i64 {
    let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn user_rows(dir: &Path) -> i64 {
    count(dir, "SELECT COUNT(*) FROM messages WHERE role = 'user'")
}

fn attached_message_ids(dir: &Path, ids: &[String]) -> Vec<Option<String>> {
    let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
    ids.iter()
        .map(|id| {
            conn.query_row(
                "SELECT message_id FROM message_attachments WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        })
        .collect()
}

fn expected_refs(ids: &[String]) -> Value {
    Value::Array(
        ids.iter()
            .enumerate()
            .map(|(i, id)| {
                json!({ "id": id, "mime": if i % 2 == 0 { "image/png" } else { "image/jpeg" } })
            })
            .collect(),
    )
}

#[tokio::test]
async fn dm_turn_with_six_images_persists_them_in_order_and_survives_reload() {
    let f = fixture("six");
    let ids = upload_n(&f.app, 6).await;
    let (status, body) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "what are these?", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread_id = body["completed"]["thread_id"].as_str().unwrap().to_string();

    // Reload: a brand-new store handle and router on the same data dir.
    let reloaded = store_api_test_router(stub_state(open_store(&f.dir)));
    for uri in [
        format!("/api/agents/{}/threads/{thread_id}/messages", f.agent_id),
        format!("/api/agents/{}/messages", f.agent_id),
    ] {
        let (status, list) = get_json(&reloaded, &uri).await;
        assert_eq!(status, StatusCode::OK);
        let messages = list["messages"].as_array().unwrap();
        let user = messages.iter().find(|m| m["role"] == "user").unwrap();
        assert_eq!(user["attachments"], expected_refs(&ids), "{uri}");
        let assistant = messages.iter().find(|m| m["role"] == "assistant").unwrap();
        assert!(
            assistant.get("attachments").is_none(),
            "rows without images omit the field: {assistant}"
        );
    }
}

#[tokio::test]
async fn seven_images_is_400_and_nothing_is_persisted() {
    let f = fixture("seven");
    let ids = upload_n(&f.app, 7).await;
    let (status, body) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "too many", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&body, "too_many_attachments");
    assert_eq!(user_rows(&f.dir), 0);
    assert!(
        attached_message_ids(&f.dir, &ids)
            .iter()
            .all(Option::is_none)
    );
}

#[tokio::test]
async fn unknown_duplicate_or_reused_ids_are_400_unknown_attachment() {
    let f = fixture("unknown");
    let ids = upload_n(&f.app, 2).await;
    for bad in [
        json!(["att_01ARZ3NDEKTSV4RRFFQ69G5FAV"]),
        json!([ids[0], ids[0]]),
        json!(["../../etc/passwd"]),
    ] {
        let (status, body) = post_turn_json(
            &f.app,
            json!({ "agent_id": f.agent_id, "message": "x", "attachment_ids": bad }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_api_error(&body, "unknown_attachment");
    }
    assert_eq!(user_rows(&f.dir), 0);

    let (status, _) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "first", "attachment_ids": [ids[0]] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows_before = user_rows(&f.dir);
    let (status, body) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "again", "attachment_ids": [ids[1], ids[0]] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&body, "unknown_attachment");
    assert_eq!(user_rows(&f.dir), rows_before);
    assert_eq!(attached_message_ids(&f.dir, &ids[1..])[0], None);
}

#[tokio::test]
async fn image_only_turn_with_empty_message_is_accepted() {
    let f = fixture("image-only");
    let ids = upload_n(&f.app, 1).await;
    let (status, body) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread_id = body["completed"]["thread_id"].as_str().unwrap();
    let (_, list) = get_json(
        &f.app,
        &format!("/api/agents/{}/threads/{thread_id}/messages", f.agent_id),
    )
    .await;
    let user = list["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()
        .clone();
    assert_eq!(user["body"], "");
    assert_eq!(user["attachments"], expected_refs(&ids));
}

async fn drain_user_events(
    sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), sub.next()).await
    {
        if matches!(
            event,
            RuntimeEvent::UserMessage(_) | RuntimeEvent::UserMessageRemoved(_)
        ) {
            out.push(serde_json::to_value(event).unwrap());
        }
    }
    out
}

#[tokio::test]
async fn dm_bus_emits_message_user_for_every_accepted_message() {
    let f = fixture("bus");
    let ids = upload_n(&f.app, 2).await;
    let mut sub = Box::pin(f.state.event_bus().subscribe());
    let (status, plain) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "plain" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, pics) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "pics", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = drain_user_events(&mut sub).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(plain["user_message_id"].is_string(), "{plain}");
    assert_eq!(plain["user_message_id"], events[0]["message_id"]);
    assert_eq!(pics["user_message_id"], events[1]["message_id"]);
    assert!(
        plain["completed"].is_object(),
        "outcome shape unchanged: {plain}"
    );
    assert_eq!(events[0]["type"], "message.user");
    assert_eq!(events[0]["body"], "plain");
    assert!(events[0].get("attachments").is_none(), "{}", events[0]);
    assert_eq!(events[1]["body"], "pics");
    assert_eq!(events[1]["attachments"], expected_refs(&ids));
    assert!(events[1]["message_id"].is_string() && events[1]["thread_id"].is_string());
}

#[tokio::test]
async fn group_bus_emits_message_user_with_and_without_images() {
    let dir = temp_dir("group-bus");
    let store = open_store(&dir);
    let a = store.create_agent("Ada").unwrap();
    let b = store.create_agent("Bob").unwrap();
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .unwrap();
    let state = stub_state(store);
    let app = store_api_test_router(state.clone());
    let ids = upload_n(&app, 2).await;
    let mut sub = Box::pin(state.event_bus().subscribe());
    let (status, hi) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": group.id, "message": "hi" }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, gpics) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": group.id, "message": "", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let events = drain_user_events(&mut sub).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["body"], "hi");
    assert_eq!(events[0]["thread_id"], group.id);
    assert!(events[0].get("attachments").is_none());
    assert_eq!(events[1]["attachments"], expected_refs(&ids));
    assert!(hi["user_message_id"].is_string(), "{hi}");
    assert_eq!(hi["user_message_id"], events[0]["message_id"]);
    assert_eq!(gpics["user_message_id"], events[1]["message_id"]);
    assert!(
        hi["accepted"]["turn_id"].is_string(),
        "outcome shape unchanged: {hi}"
    );
}

#[tokio::test]
async fn rejected_turns_emit_no_message_user() {
    let f = fixture("bus-reject");
    let ids = upload_n(&f.app, 7).await;
    let mut sub = Box::pin(f.state.event_bus().subscribe());
    for body in [
        json!({ "agent_id": f.agent_id, "message": "x", "attachment_ids": ids }),
        json!({ "agent_id": f.agent_id, "message": "x", "attachment_ids": ["att_01ARZ3NDEKTSV4RRFFQ69G5FAV"] }),
        json!({ "agent_id": f.agent_id, "message": "x", "skill_id": "no-such-skill" }),
    ] {
        let (status, resp) = post_turn_json(&f.app, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{resp} for {body}");
        assert!(
            resp.get("user_message_id").is_none(),
            "4xx precheck: {resp}"
        );
    }
    assert!(drain_user_events(&mut sub).await.is_empty());
}

#[tokio::test]
async fn group_turn_with_images_attaches_them_to_the_single_user_row() {
    let dir = temp_dir("group");
    let store = open_store(&dir);
    let a = store.create_agent("Ada").unwrap();
    let b = store.create_agent("Bob").unwrap();
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .unwrap();
    let state = stub_state(store);
    let app = store_api_test_router(state.clone());
    let ids = upload_n(&app, 2).await;
    let (status, body) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": group.id, "message": "", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (_, list) = get_json(
        &app,
        &format!("/api/agents/{}/threads/{}/messages", a.id, group.id),
    )
    .await;
    let users: Vec<&Value> = list["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .collect();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0]["attachments"], expected_refs(&ids));
}

#[tokio::test]
async fn concurrent_dm_turns_with_the_same_ids_attach_them_once() {
    let f = fixture("race-dm");
    let ids = upload_n(&f.app, 2).await;
    let body = json!({ "agent_id": f.agent_id, "message": "race", "attachment_ids": ids });
    let mut sub = Box::pin(f.state.event_bus().subscribe());
    let ((s1, b1), (s2, b2)) = tokio::join!(
        post_turn_json(&f.app, body.clone()),
        post_turn_json(&f.app, body.clone())
    );
    assert_eq!(
        drain_user_events(&mut sub).await.len(),
        1,
        "the 400/409 loser emits no message.user"
    );
    assert_race_invariants(&f.dir, &ids, [(s1, b1), (s2, b2)], StatusCode::OK);
}

#[tokio::test]
async fn concurrent_group_turns_with_the_same_ids_attach_them_once() {
    let dir = temp_dir("race-group");
    let store = open_store(&dir);
    let a = store.create_agent("Ada").unwrap();
    let b = store.create_agent("Bob").unwrap();
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .unwrap();
    let state = stub_state(store);
    let app = store_api_test_router(state.clone());
    let ids = upload_n(&app, 2).await;
    let body = json!({ "thread_id": group.id, "message": "race", "attachment_ids": ids });
    let mut sub = Box::pin(state.event_bus().subscribe());
    let ((s1, b1), (s2, b2)) = tokio::join!(
        post_turn_json(&app, body.clone()),
        post_turn_json(&app, body.clone())
    );
    state.flush_group_turn_queues().await;
    assert_eq!(drain_user_events(&mut sub).await.len(), 1);
    assert_race_invariants(&dir, &ids, [(s1, b1), (s2, b2)], StatusCode::ACCEPTED);
}

/// Exactly one success; the loser is 400 `unknown_attachment` or 409 `turn_in_progress`; the ids
/// end up on exactly one user message and the loser persisted no user row.
fn assert_race_invariants(
    dir: &Path,
    ids: &[String],
    outcomes: [(StatusCode, Value); 2],
    success: StatusCode,
) {
    let winners = outcomes.iter().filter(|(s, _)| *s == success).count();
    assert_eq!(winners, 1, "{outcomes:?}");
    let (loser_status, loser_body) = outcomes.iter().find(|(s, _)| *s != success).unwrap();
    match *loser_status {
        StatusCode::BAD_REQUEST => assert_eq!(loser_body["error"], "unknown_attachment"),
        StatusCode::CONFLICT => assert_eq!(loser_body["error"], "turn_in_progress"),
        other => panic!("unexpected loser status {other}: {loser_body}"),
    }
    assert_eq!(user_rows(dir), 1, "the loser must not persist a user row");
    let owners = attached_message_ids(dir, ids);
    let first = owners[0].clone().expect("attached to the winner");
    assert!(owners.iter().all(|o| o.as_deref() == Some(first.as_str())));
}

#[tokio::test]
async fn attachment_ids_without_a_store_are_503_like_the_upload_route() {
    let app = store_api_test_router(RuntimeApiState::new(RuntimeEventBus::new()));
    let (status, body) = post_turn_json(
        &app,
        json!({
            "agent_id": "ada",
            "message": "x",
            "attachment_ids": ["att_01ARZ3NDEKTSV4RRFFQ69G5FAV"],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_api_error(&body, "service_unavailable");
}

#[tokio::test]
async fn images_over_the_per_message_total_are_400_and_nothing_is_persisted() {
    use krewos_runtime::attachments::{ATTACHMENT_MAX_BYTES, MAX_ATTACHMENT_BYTES_PER_TURN};
    let f = fixture("total-size");
    let mut big = PNG.to_vec();
    big.resize(ATTACHMENT_MAX_BYTES, 0x42);
    let count = (MAX_ATTACHMENT_BYTES_PER_TURN / ATTACHMENT_MAX_BYTES as u64 + 1) as usize;
    assert!(count <= 6, "the total cap must bite before the count cap");
    let mut ids = Vec::new();
    for _ in 0..count {
        ids.push(upload(&f.app, &big).await);
    }
    let (status, body) = post_turn_json(
        &f.app,
        json!({ "agent_id": f.agent_id, "message": "heavy", "attachment_ids": ids }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_api_error(&body, "attachments_too_large");
    assert_eq!(user_rows(&f.dir), 0);
    assert!(
        attached_message_ids(&f.dir, &ids)
            .iter()
            .all(Option::is_none)
    );
}
