//! Case-insensitive agent display names (create, resolve) and self-send guard.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::agent_loop::ByokCredentials;
use krewos_runtime::group_turn_post_helpers::post_group_turn_and_flush;
use krewos_runtime::store::{SqliteStore, normalize_agent_name, schema_sql};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, ToolCallRequest,
    store_api_test_router,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use tower::ServiceExt;

const AGENTS_PATH: &str = "/api/agents";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const PEER_BODY: &str = "peer-self-test";

fn temp_db_path(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = crate::test_temp_dir().join(format!(
        "krewos-agent-name-ci-{label}-{}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> (SqliteStore, PathBuf) {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    (store, path)
}

fn app_with_store(store: SqliteStore) -> axum::Router {
    let bus = RuntimeEventBus::new();
    store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store))
}

async fn response_json(response: axum::http::Response<Body>) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json")
}

async fn post_agent(app: &axum::Router, name: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(AGENTS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": name }).to_string()))
                .expect("post"),
        )
        .await
        .expect("response")
}

async fn patch_agent(
    app: &axum::Router,
    agent_id: &str,
    body: Value,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("{AGENTS_PATH}/{agent_id}"))
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("patch"),
        )
        .await
        .expect("response")
}

fn taken_detail(j: &Value) -> String {
    j.get("detail")
        .and_then(|v| v.as_str())
        .expect("detail")
        .to_string()
}

#[tokio::test]
async fn create_rejects_names_that_differ_only_by_case_or_whitespace() {
    let (store, _) = open_migrated_store("create-dup");
    let app = app_with_store(store);

    let first = post_agent(&app, "Jack").await;
    assert_eq!(first.status(), StatusCode::OK);

    for dup in ["jack", "JACK", "JAck", " jack "] {
        let response = post_agent(&app, dup).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = response_json(response).await;
        assert_eq!(body["error"], "agent_name_taken");
        assert_eq!(
            taken_detail(&body),
            "An agent named \"Jack\" already exists (names are case-insensitive)"
        );
    }
}

#[test]
fn resolve_agent_id_is_case_insensitive_for_display_names() {
    let (store, _) = open_migrated_store("resolve");
    let jack = store.create_agent("Jack").expect("jack");
    assert_eq!(jack.id, "jack");

    for variant in ["JACK", "jack", "Jack", " jack "] {
        assert_eq!(
            store.resolve_agent_id(variant).expect("resolve"),
            jack.id,
            "variant {variant}"
        );
    }
}

#[tokio::test]
async fn patch_with_name_is_refused_with_clear_error() {
    let (store, path) = open_migrated_store("patch-name-refused");
    let jack = store.create_agent("Jack").expect("jack");
    let app = app_with_store(store);

    let response = patch_agent(&app, &jack.id, json!({ "name": "JACK" })).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response_json(response).await;
    assert_eq!(body["error"], "agent_name_immutable");
    assert_eq!(
        body["detail"].as_str(),
        Some("Agent display name is fixed at creation and cannot be changed")
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(audit.get_agent(&jack.id).expect("row").name, "Jack");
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

#[tokio::test]
async fn send_to_agent_refuses_self_target_for_every_name_casing_without_wake() {
    for target in ["Jack", "JACK", "jack"] {
        let (store, path) = open_migrated_store(&format!("self-pm-{target}"));
        let jack = store.create_agent("jack").expect("jack");
        let jordan = store.create_agent("Jordan").expect("jordan");
        let (thread, _) = store
            .create_group_thread(&[jack.id.clone(), jordan.id.clone()])
            .expect("group");
        let canal_id = thread.id;

        let bus = RuntimeEventBus::new();
        let state = RuntimeApiState::with_server_byok_and_sqlite_store(
            bus,
            ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
            store,
        )
        .with_ingress_stub_sequential_replies_and_tools(
            vec![String::new()],
            vec![Some(ToolCallRequest {
                call_id: format!("call-self-{}", target),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": target,
                    "message": PEER_BODY,
                    "priority": true
                }),
            })],
        );
        let app = store_api_test_router(state.clone());

        let events = collect_bus_events_during(state.event_bus(), async {
            let (status, _) = post_group_turn_and_flush(
                &app,
                &state,
                json!({
                    "message": "@jack ping self",
                    "thread_id": canal_id
                }),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED);
        })
        .await;

        assert!(
            events.iter().any(|e| {
                matches!(
                    e,
                    RuntimeEvent::ToolRefused(r)
                        if r.reason == "send_to_agent target must not be self"
                )
            }),
            "target {target}: bus must emit tool.refused for self-send, got: {events:?}"
        );
        assert!(
            !events.iter().any(|e| {
                matches!(
                    e,
                    RuntimeEvent::ToolEnd(end)
                        if end.ok && end.call_id == format!("call-self-{}", target)
                )
            }),
            "target {target}: self-send must not succeed via tool.end"
        );

        let call_id = format!("call-self-{}", target);
        let starts = events
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::ToolStart(s) if s.call_id == call_id))
            .count();
        let refused_ends: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                RuntimeEvent::ToolEnd(end) if end.call_id == call_id => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(starts, 1, "target {target}: one live tool.start");
        assert_eq!(
            refused_ends.len(),
            1,
            "target {target}: a refusal after tool.start must close it with one tool.end: {events:?}"
        );
        assert!(!refused_ends[0].ok);
        assert_eq!(refused_ends[0].result["error"], "send_to_agent_refused");

        let audit = SqliteStore::open(&path).expect("reopen");
        assert_eq!(
            audit
                .count_peer_inbox_for_group_thread(&canal_id)
                .expect("inbox"),
            0,
            "target {target}: self-send must not persist a peer PM"
        );
        assert!(
            audit
                .list_pending_priority_peer_wakes(&canal_id)
                .expect("wakes")
                .is_empty(),
            "target {target}: no priority peer wake must be scheduled"
        );
        assert!(
            audit
                .list_priority_wake_targets_from_sender(&canal_id, &jack.id)
                .expect("sender wakes")
                .is_empty(),
            "target {target}: jack must not be queued as a wake target"
        );
        assert_eq!(
            audit
                .count_undelivered_peer_messages(&canal_id, &jack.id)
                .expect("held"),
            0,
            "target {target}: jack must not receive a held or priority PM"
        );
    }
}

#[test]
fn migration_skips_unique_index_when_legacy_case_duplicates_exist() {
    let path = temp_db_path("legacy-dup-migrate");
    let _ = std::fs::remove_file(&path);

    let conn = rusqlite::Connection::open(&path).expect("open legacy");
    conn.execute_batch(schema_sql()).expect("schema");
    conn.execute(
        "ALTER TABLE agents ADD COLUMN name_normalized TEXT NOT NULL DEFAULT ''",
        [],
    )
    .expect("legacy column");
    let created_at = "0.0.0Z";
    conn.execute(
        "INSERT INTO agents (id, name, name_normalized, created_at, title, description, persona)
         VALUES (?1, ?2, 'jack', ?3, '', '', '')",
        rusqlite::params!["jack", "Jack", created_at],
    )
    .expect("jack");
    conn.execute(
        "INSERT INTO agents (id, name, name_normalized, created_at, title, description, persona)
         VALUES (?1, ?2, 'jack', ?3, '', '', '')",
        rusqlite::params!["jack-2", "jack", created_at],
    )
    .expect("jack-2");
    conn.close().expect("close");

    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate with duplicates");

    assert_eq!(store.get_agent("jack").expect("jack").name, "Jack");
    assert_eq!(store.get_agent("jack-2").expect("jack-2").name, "jack");

    let conn = rusqlite::Connection::open(&path).expect("audit");
    let index_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_agents_name_normalized'",
            [],
            |row| row.get(0),
        )
        .expect("index query");
    assert_eq!(
        index_count, 0,
        "case-insensitive duplicate legacy names must not create the unique index"
    );
}

#[test]
fn legacy_nfc_nfd_elodie_recompute_keeps_second_name_normalized_and_migrates() {
    let path = temp_db_path("legacy-elodie-nfc-nfd");
    let nfc = "Élodie";
    let nfd = "E\u{0301}lodie";
    let expected = normalize_agent_name(nfc);
    assert_eq!(expected, normalize_agent_name(nfd));

    let conn = rusqlite::Connection::open(&path).expect("open legacy");
    conn.execute_batch(schema_sql()).expect("schema");
    let created_at = "2026-01-01T00:00:00Z";
    conn.execute(
        "INSERT INTO agents (id, name, created_at, title, description, persona)
         VALUES (?1, ?2, ?3, '', '', '')",
        rusqlite::params!["agent-elodie-a", nfc, created_at],
    )
    .expect("nfc row");
    conn.execute(
        "INSERT INTO agents (id, name, created_at, title, description, persona)
         VALUES (?1, ?2, ?3, '', '', '')",
        rusqlite::params!["agent-elodie-b", nfd, created_at],
    )
    .expect("nfd row");
    conn.close().expect("close");

    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate with NFC/NFD legacy names");

    assert_eq!(store.get_agent("agent-elodie-a").expect("nfc").name, nfc);
    assert_eq!(store.get_agent("agent-elodie-b").expect("nfd").name, nfd);

    let conn = rusqlite::Connection::open(&path).expect("audit");
    let nfc_normalized: String = conn
        .query_row(
            "SELECT name_normalized FROM agents WHERE id = 'agent-elodie-a'",
            [],
            |row| row.get(0),
        )
        .expect("nfc normalized");
    let nfd_normalized: String = conn
        .query_row(
            "SELECT name_normalized FROM agents WHERE id = 'agent-elodie-b'",
            [],
            |row| row.get(0),
        )
        .expect("nfd normalized");
    assert_eq!(nfc_normalized, expected);
    assert_ne!(
        nfd_normalized, expected,
        "second row must keep its prior name_normalized when NFC forms collide"
    );
    assert!(
        nfd_normalized.is_empty(),
        "legacy default name_normalized stays empty on the skipped row"
    );

    let index_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_agents_name_normalized'",
            [],
            |row| row.get(0),
        )
        .expect("index query");
    assert_eq!(
        index_count, 1,
        "distinct name_normalized values allow the unique index"
    );
}

#[tokio::test]
async fn send_to_agent_accepts_another_member_by_display_name() {
    let (store, path) = open_migrated_store("peer-ok");
    let jack = store.create_agent("jack").expect("jack");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id;

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), String::new()],
        vec![Some(ToolCallRequest {
            call_id: "call-peer".into(),
            tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
            arguments: json!({
                "target": "Jordan",
                "message": PEER_BODY,
                "priority": true
            }),
        })],
    );
    let app = store_api_test_router(state.clone());

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "@jack ping jordan",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("reopen");
    assert!(
        audit
            .count_peer_inbox_for_group_thread(&canal_id)
            .expect("inbox")
            >= 1,
        "peer PM to another member must be stored"
    );
}
