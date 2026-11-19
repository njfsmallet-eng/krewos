//! `PATCH` / `DELETE /api/threads/{thread_id}`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::MessageRole;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    INGRESS_THREAD_TITLE_MAX_LEN, RuntimeApiState, RuntimeEventBus,
    ingress_thread_title_from_user_message, store_api_test_router,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const THREAD_ITEM_TEMPLATE: &str = "/api/threads/{thread_id}";

fn thread_path(thread_id: &str) -> String {
    THREAD_ITEM_TEMPLATE.replace("{thread_id}", thread_id)
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-threads-mutate-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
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
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "invalid json: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

async fn patch_thread_raw(
    app: &axum::Router,
    thread_id: &str,
    body_json: &str,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(thread_path(thread_id))
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_json.to_string()))
                .expect("patch"),
        )
        .await
        .expect("patch response")
}

async fn delete_thread(app: &axum::Router, thread_id: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(thread_path(thread_id))
                .body(Body::empty())
                .expect("delete"),
        )
        .await
        .expect("delete response")
}

#[tokio::test]
async fn patch_thread_stores_title_override_and_list_uses_it() {
    let (store, path) = open_migrated_store("patch-override");
    let agent = store.create_agent("Agent").expect("agent");
    let peer = store.create_agent("Peer").expect("peer");
    let (thread, _) = store
        .create_group_thread(&[agent.id.clone(), peer.id.clone()])
        .expect("group");
    store
        .append_message(&thread.id, MessageRole::User, "First user line for derive")
        .expect("user msg");
    let app = app_with_store(store);

    let response = patch_thread_raw(&app, &thread.id, r#"{"title":"  Custom Title  "}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(
        body.get("id").and_then(|v| v.as_str()),
        Some(thread.id.as_str())
    );
    assert_eq!(body.get("kind").and_then(|v| v.as_str()), Some("group"));
    assert_eq!(
        body.get("title").and_then(|v| v.as_str()),
        Some("Custom Title")
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.get_thread(&thread.id).expect("row").title,
        "Custom Title"
    );

    let list_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{}/threads", agent.id))
                .body(Body::empty())
                .expect("list"),
        )
        .await
        .expect("list response");
    let list = response_json(list_response).await;
    let rows = list
        .get("threads")
        .and_then(|v| v.as_array())
        .expect("threads");
    assert_eq!(
        rows[0].get("title").and_then(|v| v.as_str()),
        Some("Custom Title")
    );
}

#[tokio::test]
async fn patch_thread_clear_override_falls_back_to_derived_title_on_list() {
    let (store, _path) = open_migrated_store("patch-clear");
    let agent = store.create_agent("Agent").expect("agent");
    let peer = store.create_agent("Peer").expect("peer");
    let (thread, _) = store
        .create_group_thread(&[agent.id.clone(), peer.id.clone()])
        .expect("group");
    let user = store
        .append_message(&thread.id, MessageRole::User, "Hello derive")
        .expect("user");
    store
        .append_message(&thread.id, MessageRole::Assistant, "hi")
        .expect("assistant");
    let app = app_with_store(store);

    let response = patch_thread_raw(&app, &thread.id, r#"{"title":"Pinned"}"#).await;
    assert_eq!(response.status(), StatusCode::OK);

    let clear = patch_thread_raw(&app, &thread.id, r#"{"title":"   "}"#).await;
    assert_eq!(clear.status(), StatusCode::OK);
    let body = response_json(clear).await;
    assert_eq!(body.get("title").and_then(|v| v.as_str()), Some(""));

    let list_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{}/threads", agent.id))
                .body(Body::empty())
                .expect("list"),
        )
        .await
        .expect("list response");
    let list = response_json(list_response).await;
    let rows = list
        .get("threads")
        .and_then(|v| v.as_array())
        .expect("threads");
    let expected = ingress_thread_title_from_user_message("Hello derive");
    assert_eq!(
        rows[0].get("title").and_then(|v| v.as_str()),
        Some(expected.as_str())
    );
    let _ = user;
}

#[tokio::test]
async fn patch_thread_rejects_forbidden_and_unknown_fields() {
    let (store, _path) = open_migrated_store("patch-reject");
    let agent = store.create_agent("Agent").expect("agent");
    let peer = store.create_agent("Peer").expect("peer");
    let (thread, _) = store
        .create_group_thread(&[agent.id.clone(), peer.id.clone()])
        .expect("group");
    let app = app_with_store(store);

    let bad_secret = patch_thread_raw(&app, &thread.id, r#"{"title":"my sk-secret key"}"#).await;
    assert_eq!(bad_secret.status(), StatusCode::BAD_REQUEST);

    let too_long = "x".repeat(INGRESS_THREAD_TITLE_MAX_LEN + 1);
    let bad_len = patch_thread_raw(&app, &thread.id, &format!(r#"{{"title":"{too_long}"}}"#)).await;
    assert_eq!(bad_len.status(), StatusCode::BAD_REQUEST);

    let bad_control = patch_thread_raw(&app, &thread.id, r#"{"title":"bad\u0007title"}"#).await;
    assert_eq!(bad_control.status(), StatusCode::BAD_REQUEST);

    let unknown = patch_thread_raw(&app, &thread.id, r#"{"title":"ok","extra":1}"#).await;
    assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let missing = patch_thread_raw(&app, &thread.id, r#"{}"#).await;
    assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn patch_and_delete_thread_404_unknown() {
    let (store, _path) = open_migrated_store("not-found");
    let app = app_with_store(store);

    let patch = patch_thread_raw(&app, "thread-missing", r#"{"title":"x"}"#).await;
    assert_eq!(patch.status(), StatusCode::NOT_FOUND);

    let del = delete_thread(&app, "thread-missing").await;
    assert_eq!(del.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_thread_hard_deletes_messages_and_row() {
    let (store, path) = open_migrated_store("delete-hard");
    let agent = store.create_agent("Agent").expect("agent");
    let peer = store.create_agent("Peer").expect("peer");
    let (thread, _) = store
        .create_group_thread(&[agent.id.clone(), peer.id.clone()])
        .expect("group");
    let user = store
        .append_message(&thread.id, MessageRole::User, "bye")
        .expect("user");
    let assistant = store
        .append_message(&thread.id, MessageRole::Assistant, "ok")
        .expect("assistant");
    let app = app_with_store(store);

    let response = delete_thread(&app, &thread.id).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let audit = SqliteStore::open(&path).expect("audit");
    assert!(audit.get_thread(&thread.id).is_err());
    let conn = rusqlite::Connection::open(&path).expect("conn");
    let msg_count = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE id IN (?1, ?2)",
            rusqlite::params![user.id, assistant.id],
            |row| row.get::<_, i64>(0),
        )
        .expect("count");
    assert_eq!(msg_count, 0);
}

#[tokio::test]
async fn delete_group_thread_removes_shared_canal() {
    let (store, path) = open_migrated_store("delete-group");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let app = app_with_store(store);

    let response = delete_thread(&app, &group.id).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let audit = SqliteStore::open(&path).expect("audit");
    assert!(audit.get_thread(&group.id).is_err());
    assert!(
        audit
            .list_group_threads_for_agent(&a.id)
            .expect("list")
            .is_empty()
    );
    assert!(
        audit
            .list_group_threads_for_agent(&b.id)
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn patch_and_delete_agent_dm_thread_returns_404() {
    let (store, _path) = open_migrated_store("dm-immutable");
    let agent = store.create_agent("Agent").expect("agent");
    let dm = store.create_thread(&agent.id).expect("dm");
    let app = app_with_store(store);

    let patch = patch_thread_raw(&app, &dm.id, r#"{"title":"nope"}"#).await;
    assert_eq!(patch.status(), StatusCode::NOT_FOUND);

    let del = delete_thread(&app, &dm.id).await;
    assert_eq!(del.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn patch_thread_updates_members_and_preserves_messages_whispers_and_memories() {
    use krewos_runtime::ids::{AgentId, ThreadId};
    use krewos_runtime::memory_ledger::{
        FactChange, FactSource, FactText, MemoryContext, MemoryScope, apply_dream_changes_in_store,
        load_memory_snapshot_in_store,
    };
    use std::time::SystemTime;

    let (store, path) = open_migrated_store("patch-members-preserve");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let gamma = store.create_agent("Gamma").expect("gamma");
    let (thread, initial_members) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");
    assert_eq!(initial_members, vec![alpha.id.clone(), beta.id.clone()]);

    store
        .append_user_message(&thread.id, "Kickoff")
        .expect("user msg");
    let beta_msg = store
        .append_group_assistant_message(&thread.id, &beta.id, "Beta canal note")
        .expect("beta msg");
    let peer_id = store
        .insert_agent_peer_message(&thread.id, &beta.id, &alpha.id, "Beta whisper", false)
        .expect("whisper");
    store
        .update_peer_inbox_compaction(&thread.id, &beta.id, "Compacted whisper summary", &peer_id)
        .expect("compaction");
    let beta_agent_id = AgentId::parse(&beta.id).expect("beta agent id");
    let group_thread_id = ThreadId::parse(&thread.id).expect("thread id");
    let group_context = MemoryContext::Group(group_thread_id.clone());
    let snap0 =
        load_memory_snapshot_in_store(&store, &beta_agent_id, &group_context, SystemTime::now())
            .expect("initial snapshot");
    apply_dream_changes_in_store(
        &store,
        &beta_agent_id,
        snap0.revision,
        &[FactChange::Add {
            scope: MemoryScope::Group(group_thread_id),
            text: FactText::parse("Beta remembers the circle deploy key rotation").expect("fact"),
            source: FactSource::DreamPeer,
            source_ref: Some(thread.id.clone()),
            pinned: false,
        }],
        &[],
        SystemTime::now(),
    )
    .expect("record group fact");

    let app = app_with_store(store);

    let patch_body = serde_json::json!({
        "members": [alpha.id, gamma.id]
    })
    .to_string();
    let response = patch_thread_raw(&app, &thread.id, &patch_body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(
        body.get("id").and_then(|v| v.as_str()),
        Some(thread.id.as_str())
    );
    assert_eq!(body.get("kind").and_then(|v| v.as_str()), Some("group"));
    assert_eq!(body.get("title").and_then(|v| v.as_str()), Some(""));
    let resp_members: Vec<&str> = body
        .get("members")
        .and_then(|v| v.as_array())
        .expect("members array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(resp_members, vec![alpha.id.as_str(), gamma.id.as_str()]);

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.list_thread_members(&thread.id).expect("members"),
        vec![alpha.id.clone(), gamma.id.clone()]
    );
    assert!(
        audit
            .list_group_threads_for_agent(&beta.id)
            .expect("beta groups")
            .is_empty()
    );
    assert_eq!(
        audit
            .list_group_threads_for_agent(&gamma.id)
            .expect("gamma groups")
            .len(),
        1
    );

    // Canal messages, whispers, compaction, and group-scoped memory facts remain intact.
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    assert!(
        messages
            .iter()
            .any(|m| m.id == beta_msg.id && m.agent_id.as_deref() == Some(beta.id.as_str()))
    );
    let whispers = audit
        .list_whispers_for_group_thread(&thread.id)
        .expect("whispers");
    assert_eq!(whispers.len(), 1);
    assert_eq!(whispers[0].id, peer_id);
    let compaction = audit
        .get_peer_inbox_compaction(&thread.id, &beta.id)
        .expect("compaction");
    assert_eq!(compaction.summary, "Compacted whisper summary");
    let snap_after =
        load_memory_snapshot_in_store(&audit, &beta_agent_id, &group_context, SystemTime::now())
            .expect("snapshot after removal");
    assert_eq!(snap_after.group.len(), 1);
    assert_eq!(
        snap_after.group[0].text.as_str(),
        "Beta remembers the circle deploy key rotation"
    );

    // Re-adding Beta together with a title update restores membership with full context.
    let readd_body = serde_json::json!({
        "title": "  Full Trio  ",
        "members": [gamma.id, beta.id, alpha.id]
    })
    .to_string();
    let readd_resp = patch_thread_raw(&app, &thread.id, &readd_body).await;
    assert_eq!(readd_resp.status(), StatusCode::OK);
    let readd_json = response_json(readd_resp).await;
    assert_eq!(
        readd_json.get("title").and_then(|v| v.as_str()),
        Some("Full Trio")
    );
    let readd_members: Vec<&str> = readd_json
        .get("members")
        .and_then(|v| v.as_array())
        .expect("members array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        readd_members,
        vec![alpha.id.as_str(), beta.id.as_str(), gamma.id.as_str()]
    );
}

#[tokio::test]
async fn patch_thread_members_validation_rejects_invalid_rosters() {
    let (store, _path) = open_migrated_store("patch-members-invalid");
    let a1 = store.create_agent("One").expect("a1");
    let a2 = store.create_agent("Two").expect("a2");
    let a3 = store.create_agent("Three").expect("a3");
    let a4 = store.create_agent("Four").expect("a4");
    let a5 = store.create_agent("Five").expect("a5");
    let a6 = store.create_agent("Six").expect("a6");
    let a7 = store.create_agent("Seven").expect("a7");
    let (thread, _) = store
        .create_group_thread(&[a1.id.clone(), a2.id.clone()])
        .expect("group");
    let app = app_with_store(store);

    // Fewer than 2 members
    let one_member = patch_thread_raw(
        &app,
        &thread.id,
        &serde_json::json!({ "members": [a1.id] }).to_string(),
    )
    .await;
    assert_eq!(one_member.status(), StatusCode::BAD_REQUEST);

    // Duplicate members collapsing to fewer than 2 distinct
    let dup_member = patch_thread_raw(
        &app,
        &thread.id,
        &serde_json::json!({ "members": [a1.id, a1.id] }).to_string(),
    )
    .await;
    assert_eq!(dup_member.status(), StatusCode::BAD_REQUEST);

    // Empty member string
    let blank_member = patch_thread_raw(
        &app,
        &thread.id,
        &serde_json::json!({ "members": [a1.id, "   "] }).to_string(),
    )
    .await;
    assert_eq!(blank_member.status(), StatusCode::BAD_REQUEST);

    // More than 6 members
    let seven_members = patch_thread_raw(
        &app,
        &thread.id,
        &serde_json::json!({
            "members": [a1.id, a2.id, a3.id, a4.id, a5.id, a6.id, a7.id]
        })
        .to_string(),
    )
    .await;
    assert_eq!(seven_members.status(), StatusCode::BAD_REQUEST);

    // Unknown member agent
    let unknown_member = patch_thread_raw(
        &app,
        &thread.id,
        &serde_json::json!({ "members": [a1.id, "ghost-agent"] }).to_string(),
    )
    .await;
    assert_eq!(unknown_member.status(), StatusCode::NOT_FOUND);
}
