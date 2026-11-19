//! Multi-agent **group threads** (broadcast + `@display_name` runtime gate).
//!
//! Store: `threads.kind` ∈ {`agent`, `group`}; group → `agent_id` NULL + `thread_members`.
//! API: `POST /api/threads` with `{ "kind": "group", "members": [...] }` (2..=6 members).
//! Group turns: `POST /api/turns` with `{ "thread_id", "message" }` only — `agent_id` ignored.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::store::{MessageRole, SqliteStore, StoreError};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tower::ServiceExt;

const THREADS_CREATE_PATH: &str = "/api/threads";
const TURNS_PATH: &str = "/api/turns";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const STUB_REPLY: &str = "assistant-red-reply";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-threads-{label}-{}",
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

fn app_with_store(store: SqliteStore) -> (axum::Router, PathBuf, RuntimeApiState) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    );
    (store_api_test_router(state.clone()), path, state)
}

fn app_with_sequential_replies(
    store: SqliteStore,
    replies: Vec<String>,
) -> (axum::Router, PathBuf, RuntimeApiState) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies);
    (store_api_test_router(state.clone()), path, state)
}

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
}

async fn collect_bus_events_during<F>(bus: &RuntimeEventBus, action: F) -> Vec<RuntimeEvent>
where
    F: std::future::Future<Output = ()>,
{
    let mut sub = Box::pin(bus.subscribe());
    action.await;
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) => break,
            Err(_) if events.is_empty() => continue,
            Err(_) => break,
        }
    }
    events
}

async fn post_json(app: &axum::Router, path: &str, body: Value) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}

async fn get_agent_threads(app: &axum::Router, agent_id: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{agent_id}/threads"))
                .body(Body::empty())
                .expect("get"),
        )
        .await
        .expect("get response")
}

async fn body_json(response: axum::http::Response<Body>) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "expected JSON: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

#[tokio::test]
async fn post_group_thread_requires_two_to_six_members_fail_closed() {
    let store = open_migrated_store("create-reject-bounds");
    let a = store.create_agent("Alpha").expect("agent a");
    let b = store.create_agent("Beta").expect("b");
    let c = store.create_agent("Gamma").expect("c");
    let d = store.create_agent("Delta").expect("d");
    let e = store.create_agent("Epsilon").expect("e");
    let f = store.create_agent("Zeta").expect("f");
    let g = store.create_agent("Eta").expect("g");
    let (app, _path, _bus) = app_with_store(store);

    let one_member = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({ "kind": "group", "members": [a.id] }),
    )
    .await;
    assert_eq!(one_member.status(), StatusCode::BAD_REQUEST);

    let none = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({ "kind": "group", "members": [] }),
    )
    .await;
    assert_eq!(none.status(), StatusCode::BAD_REQUEST);

    let seven = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({
            "kind": "group",
            "members": [a.id, b.id, c.id, d.id, e.id, f.id, g.id]
        }),
    )
    .await;
    assert_eq!(
        seven.status(),
        StatusCode::BAD_REQUEST,
        "group create with >6 members must fail-closed"
    );

    let six = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({
            "kind": "group",
            "members": [a.id, b.id, c.id, d.id, e.id, f.id]
        }),
    )
    .await;
    assert_eq!(six.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn post_group_thread_creates_thread_and_members_returns_201() {
    let store = open_migrated_store("create-ok");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (app, path, _bus) = app_with_store(store);

    let response = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({ "kind": "group", "members": [a.id, b.id] }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = body_json(response).await;
    let thread_id = body
        .get("id")
        .and_then(|v| v.as_str())
        .expect("201 body includes thread id");
    assert_eq!(body.get("kind").and_then(|v| v.as_str()), Some("group"));
    let members = body
        .get("members")
        .and_then(|v| v.as_array())
        .expect("members array");
    assert_eq!(members.len(), 2);

    let audit = SqliteStore::open(&path).expect("audit");
    let thread = audit.get_thread(thread_id).expect("thread row");
    assert!(thread.is_group());
    assert!(thread.agent_id.is_none());
    assert_eq!(thread.title, "");
    assert_eq!(body.get("title").and_then(|v| v.as_str()), Some(""));
}

#[tokio::test]
async fn post_group_thread_accepts_optional_title_and_rejects_invalid_titles() {
    let store = open_migrated_store("create-title");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (app, path, _bus) = app_with_store(store);

    let response = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({
            "kind": "group",
            "title": "  Core Orbit  ",
            "members": [a.id, b.id]
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = body_json(response).await;
    let thread_id = body
        .get("id")
        .and_then(|v| v.as_str())
        .expect("201 body includes thread id");
    assert_eq!(
        body.get("title").and_then(|v| v.as_str()),
        Some("Core Orbit")
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let thread = audit.get_thread(thread_id).expect("thread row");
    assert_eq!(thread.title, "Core Orbit");

    let too_long = "x".repeat(krewos_runtime::INGRESS_THREAD_TITLE_MAX_LEN + 1);
    let bad_len = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({
            "kind": "group",
            "title": too_long,
            "members": [a.id, b.id]
        }),
    )
    .await;
    assert_eq!(bad_len.status(), StatusCode::BAD_REQUEST);

    let bad_secret = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({
            "kind": "group",
            "title": "my sk-secret key",
            "members": [a.id, b.id]
        }),
    )
    .await;
    assert_eq!(bad_secret.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn get_agent_threads_includes_group_where_agent_is_member() {
    let store = open_migrated_store("list-member");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let c = store.create_agent("Gamma").expect("c");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let _solo = store.create_thread(&c.id).expect("solo on c");

    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let for_a = body_json(get_agent_threads(&app, &a.id).await).await;
    let ids_a: Vec<&str> = for_a["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .filter_map(|row| row.get("id").and_then(|v| v.as_str()))
        .collect();
    assert!(
        ids_a.contains(&thread.id.as_str()),
        "member agent must see group thread, got {ids_a:?}"
    );

    let for_c = body_json(get_agent_threads(&app, &c.id).await).await;
    let ids_c: Vec<&str> = for_c["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .filter_map(|row| row.get("id").and_then(|v| v.as_str()))
        .collect();
    assert!(
        ids_c.is_empty(),
        "agent with only a private DM must see an empty group thread list, got {ids_c:?}"
    );
}

#[tokio::test]
async fn post_turn_on_group_thread_without_agent_id_succeeds_broadcast_fan_out() {
    let store = open_migrated_store("turn-broadcast");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let c = store.create_agent("Gamma").expect("c");
    let (thread, _) = store
        .create_group_thread(&[c.id.clone(), a.id.clone(), b.id.clone()])
        .expect("group");
    let members = store
        .list_thread_members(&thread.id)
        .expect("sorted members");
    assert_eq!(members.len(), 3);

    let replies = vec!["reply-first".into(), String::new(), STUB_REPLY.into()];
    let (app, path, state) = app_with_sequential_replies(store, replies);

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
        1,
        "exactly one user row per group turn"
    );
    let assistants: Vec<_> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(
        assistants.len(),
        2,
        "silence must not create assistant rows; got {assistants:?}"
    );
    assert_eq!(assistants[0].agent_id.as_deref(), Some(members[0].as_str()));
    assert_eq!(assistants[0].body, "reply-first");
    assert_eq!(assistants[1].agent_id.as_deref(), Some(members[2].as_str()));
    assert_eq!(assistants[1].body, STUB_REPLY);
}

#[tokio::test]
async fn post_turn_on_group_thread_ignores_agent_id_and_still_broadcasts() {
    let store = open_migrated_store("turn-ignore-agent-id");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let outsider = store.create_agent("Outsider").expect("outsider");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            STUB_REPLY.into(),
            STUB_REPLY.into(),
            String::new(),
            String::new(),
        ],
    );

    let (status, turn_body) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "agent_id": outsider.id,
            "message": "ignored targeting",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "group turn must not 400 on non-member agent_id (ignored)"
    );
    assert!(
        turn_body.get("accepted").is_some(),
        "group fan-out must return accepted for async ingress, got {turn_body}"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_messages_for_thread(&thread.id).expect("count"),
        3,
        "one user + two assistant rows (both members reply via stub)"
    );
}

#[tokio::test]
async fn post_turn_on_agent_thread_still_requires_agent_id() {
    let store = open_migrated_store("agent-turn-unchanged");
    let a = store.create_agent("Alpha").expect("a");
    let thread = store.create_thread(&a.id).expect("thread");
    let (app, _path, state) = app_with_store(store);

    let events = collect_bus_events_during(state.event_bus(), async {
        let response = post_json(
            &app,
            TURNS_PATH,
            json!({
                "message": "solo",
                "thread_id": thread.id
            }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "1:1 thread turn still requires agent_id"
        );
    })
    .await;
    assert!(
        events.is_empty(),
        "agent turn precondition must not publish bus events, got {events:?}"
    );
}

#[tokio::test]
async fn post_turn_group_mention_morgan_only_fan_out_one_member() {
    let store = open_migrated_store("mention-one");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (app, path, state) = app_with_sequential_replies(store, vec![STUB_REPLY.into()]);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan please weigh in",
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
    assert_eq!(assistants.len(), 1, "only @mentioned member runs");
    assert_eq!(assistants[0].agent_id.as_deref(), Some(morgan.id.as_str()));
}

#[tokio::test]
async fn post_turn_group_unknown_mention_persists_user_zero_assistants() {
    let store = open_migrated_store("mention-unknown");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (app, path, state) = app_with_store(store);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@NotAMember",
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
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0
    );
}

#[tokio::test]
async fn post_turn_group_two_mentions_both_members_run() {
    let store = open_migrated_store("mention-both");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (app, path, state) =
        app_with_sequential_replies(store, vec![STUB_REPLY.into(), "jordan-reply".into()]);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan @Jordan",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit
            .list_messages_for_thread(&thread.id)
            .expect("messages")
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        2
    );
}

#[tokio::test]
async fn post_turn_group_email_at_is_broadcast_not_mention() {
    let store = open_migrated_store("mention-email");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            STUB_REPLY.into(),
            STUB_REPLY.into(),
            String::new(),
            String::new(),
        ],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "hello@example.com",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_messages_for_thread(&thread.id).expect("count"),
        3,
        "email @ must not gate; both members reply"
    );
}

#[test]
fn create_group_thread_store_rejects_fewer_than_two_members() {
    let store = open_migrated_store("store-two-members");
    let a = store.create_agent("Only").expect("a");
    let err = store
        .create_group_thread(std::slice::from_ref(&a.id))
        .expect_err("must reject <2 members");
    assert!(
        matches!(err, StoreError::BadRequest { .. }),
        "expected BadRequest, got {err:?}"
    );
}

#[test]
fn group_members_list_the_crew_sun_first() {
    let store = open_migrated_store("members-sun-first");
    let sun = store.create_agent("Zed").expect("sun");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[beta.id.clone(), sun.id.clone(), alpha.id.clone()])
        .expect("group");

    let members = store.list_thread_members(&thread.id).expect("members");

    assert_eq!(members, vec![sun.id, alpha.id, beta.id]);
}

#[tokio::test]
async fn group_thread_without_the_crew_sun_is_rejected_fail_closed() {
    let store = open_migrated_store("members-no-sun");
    let sun = store.create_agent("Zed").expect("sun");
    let gamma = store.create_agent("Gamma").expect("gamma");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let err = store
        .create_group_thread(&[gamma.id.clone(), alpha.id.clone()])
        .expect_err("group without sun must be rejected");
    assert!(
        matches!(err, StoreError::BadRequest { .. }),
        "expected BadRequest when crew chief is omitted, got {err:?}"
    );

    let (app, _path, _bus) = app_with_store(store);
    let without_sun = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({ "kind": "group", "members": [gamma.id, alpha.id] }),
    )
    .await;
    assert_eq!(without_sun.status(), StatusCode::BAD_REQUEST);

    let with_sun = post_json(
        &app,
        THREADS_CREATE_PATH,
        json!({ "kind": "group", "members": [gamma.id, sun.id, alpha.id] }),
    )
    .await;
    assert_eq!(with_sun.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn broadcast_group_turn_wakes_the_crew_sun_first() {
    let store = open_migrated_store("turn-sun-first");
    let sun = store.create_agent("Zed").expect("sun");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), sun.id.clone()])
        .expect("group");

    let replies = vec!["sun-speaks".into(), "alpha-speaks".into(), String::new()];
    let (app, path, state) = app_with_sequential_replies(store, replies);
    let status = post_group_turn(
        &app,
        &state,
        json!({ "message": "hello everyone", "thread_id": thread.id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let first_assistant = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .find(|m| m.role == MessageRole::Assistant)
        .expect("an assistant post");
    assert_eq!(first_assistant.agent_id.as_deref(), Some(sun.id.as_str()));
    assert_eq!(first_assistant.body, "sun-speaks");
}

#[tokio::test]
async fn get_thread_whispers_supports_cursor_pagination_and_headers() {
    let store = open_migrated_store("whispers-pagination");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");

    let mut ids = Vec::new();
    for i in 1..=5 {
        let w = store
            .insert_agent_peer_message(&thread.id, &a.id, &b.id, &format!("whisper-{i}"), false)
            .expect("whisper");
        ids.push(w);
    }

    let (app, _path, _state) = app_with_store(store);

    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/threads/{}/whispers?limit=2", thread.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(
        resp1
            .headers()
            .get("x-has-more")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        resp1
            .headers()
            .get("x-next-cursor")
            .and_then(|v| v.to_str().ok()),
        Some(ids[3].as_str())
    );
    let rows1 = body_json(resp1).await;
    let arr1 = rows1.as_array().expect("whispers array");
    assert_eq!(arr1.len(), 2);
    assert_eq!(arr1[0]["id"].as_str(), Some(ids[3].as_str()));
    assert_eq!(arr1[1]["id"].as_str(), Some(ids[4].as_str()));

    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/threads/{}/whispers?limit=5&before={}",
                    thread.id, ids[3]
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(
        resp2
            .headers()
            .get("x-has-more")
            .and_then(|v| v.to_str().ok()),
        Some("false")
    );
    assert!(resp2.headers().get("x-next-cursor").is_none());
    let rows2 = body_json(resp2).await;
    let arr2 = rows2.as_array().expect("older whispers array");
    assert_eq!(arr2.len(), 3);
    assert_eq!(arr2[0]["id"].as_str(), Some(ids[0].as_str()));
    assert_eq!(arr2[2]["id"].as_str(), Some(ids[2].as_str()));
}

#[test]
fn the_rename_field_limit_matches_the_server_title_limit() {
    assert_eq!(
        krewos_web::group_threads::CIRCLE_TITLE_MAX_CHARS,
        krewos_runtime::INGRESS_THREAD_TITLE_MAX_LEN
    );
}
