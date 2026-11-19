//! `POST` / `GET /api/agents` (agent roster CRUD).
//!
//! POST body `{ "name", "title"?, "description"?, "persona"? }` (`deny_unknown_fields`).
//! Response `{ "id", "name", "title", "description", "persona" }` — server slug id.
//! GET returns `[{ … }, …]`; empty store → `[]`. No secrets.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::agent_loop::ByokCredentials;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{PostAgentBody, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const AGENTS_PATH: &str = "/api/agents";
const TURNS_PATH: &str = "/api/turns";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-red-api-agents-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> (SqliteStore, PathBuf) {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    (store, path)
}

fn count_agents_at(path: &PathBuf) -> u32 {
    let conn = rusqlite::Connection::open(path).expect("count open");
    conn.query_row("SELECT COUNT(*) FROM agents", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|n| n.max(0) as u32)
    .expect("count agents")
}

fn app_with_store(store: SqliteStore) -> axum::Router {
    let bus = RuntimeEventBus::new();
    store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store))
}

fn app_with_store_and_turn_stub(path: &PathBuf) -> axum::Router {
    let store = SqliteStore::open(path).expect("open db");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    );
    store_api_test_router(state)
}

async fn post_agents_raw(app: &axum::Router, body_json: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(AGENTS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_json.to_string()))
                .expect("post request"),
        )
        .await
        .expect("post response")
}

async fn get_agents(app: &axum::Router) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(AGENTS_PATH)
                .body(Body::empty())
                .expect("get request"),
        )
        .await
        .expect("get response")
}

async fn post_agents_valid(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
    let _: PostAgentBody = serde_json::from_value(body.clone()).expect("valid PostAgentBody");
    post_agents_raw(app, &body.to_string()).await
}

async fn response_json(response: axum::http::Response<Body>) -> Value {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collect")
        .to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("API must return JSON (status {status}): {e}; body={text:?}"))
}

fn assert_agent_public_json_shape(obj: &Value) {
    let obj = obj.as_object().expect("agent row must be an object");
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["description", "id", "name", "persona", "title"],
        "public agent JSON is exactly the profile allowlist"
    );
    for key in ["id", "name", "title", "description"] {
        assert!(
            obj.get(key).and_then(|v| v.as_str()).is_some(),
            "agent JSON must include string `{key}`, got: {obj:?}"
        );
    }
    assert!(
        !obj.contains_key("created_at"),
        "created_at must not appear on agents API JSON"
    );
    for forbidden in [
        "api_key",
        "byok",
        "authorization",
        "secret",
        "stored_sentinel",
    ] {
        assert!(
            !obj.contains_key(forbidden),
            "agents API JSON must not include `{forbidden}`"
        );
    }
}

fn parse_agents_array(body: &Value) -> Vec<Value> {
    body.as_array()
        .cloned()
        .unwrap_or_else(|| panic!("GET /api/agents must return a JSON array, got: {body}"))
}

#[test]
fn post_agent_body_deny_unknown_fields_rejects_id_and_extra_keys() {
    let valid = json!({ "name": "Research Bot" });
    let _: PostAgentBody = serde_json::from_value(valid).expect("name only");

    let with_client_id = json!({
        "name": "Research Bot",
        "id": "client-supplied-slug",
    });
    assert!(
        serde_json::from_value::<PostAgentBody>(with_client_id).is_err(),
        "client must not supply id on PostAgentBody (deny_unknown_fields)"
    );

    for forbidden_key in [
        "byok",
        "api_key",
        "openrouter_api_key",
        "authorization",
        "extra",
    ] {
        let body = json!({
            "name": "Bot",
            forbidden_key: "must-not-accept",
        });
        assert!(
            serde_json::from_value::<PostAgentBody>(body).is_err(),
            "PostAgentBody must reject key `{forbidden_key}`"
        );
    }
}

#[tokio::test]
async fn post_agent_http_rejects_unknown_fields_with_exactly_400_no_store_writes() {
    let (store, path) = open_migrated_store("reject-body-keys");
    let app = app_with_store(store);

    for body_json in [
        r#"{"name":"Bot","id":"client-id"}"#,
        r#"{"name":"Bot","api_key":"sk-test"}"#,
        r#"{"name":"Bot","extra":1}"#,
    ] {
        let response = post_agents_raw(&app, body_json).await;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "deny_unknown_fields must be 422, got {} for {body_json}",
            response.status()
        );
        let body = response_json(response).await;
        assert_eq!(body["error"].as_str(), Some("unprocessable_entity"));
    }

    assert_eq!(count_agents_at(&path), 0);
}

#[tokio::test]
async fn post_agent_missing_empty_or_whitespace_name_is_400_with_zero_rows() {
    let (store, path) = open_migrated_store("empty-name");
    let app = app_with_store(store);

    for body_json in [r#"{"name":""}"#, r#"{"name":"   \t  "}"#] {
        let response = post_agents_raw(&app, body_json).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "empty/whitespace name must be 400, got {} for {body_json}",
            response.status()
        );
        let body = response_json(response).await;
        assert_eq!(body["error"].as_str(), Some("invalid_name"));
    }

    assert_eq!(count_agents_at(&path), 0);
}

#[tokio::test]
async fn post_agent_name_with_no_slug_characters_gets_generated_id() {
    let (store, path) = open_migrated_store("empty-slug");
    let app = app_with_store(store);

    for body_json in [r#"{"name":"!!!"}"#, r#"{"name":"---"}"#] {
        let response = post_agents_raw(&app, body_json).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "punctuation-only names are valid; slug is generated, got {} for {body_json}",
            response.status()
        );
        let body = response_json(response).await;
        let id = body["id"].as_str().expect("id");
        assert!(
            id.starts_with("agent-"),
            "expected generated agent id, got {id}"
        );
    }

    assert_eq!(count_agents_at(&path), 2);
}

#[tokio::test]
async fn post_agent_without_sqlite_store_is_503_fail_closed() {
    let app = store_api_test_router(RuntimeApiState::new(RuntimeEventBus::new()));
    let response = post_agents_raw(&app, r#"{"name":"No Store Bot"}"#).await;
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "POST without sqlite must fail-closed 503 (no silent stub)"
    );
}

#[tokio::test]
async fn get_agents_without_sqlite_store_is_503_fail_closed() {
    let app = store_api_test_router(RuntimeApiState::new(RuntimeEventBus::new()));
    let response = get_agents(&app).await;
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "GET without sqlite must fail-closed 503"
    );
}

#[tokio::test]
async fn get_agents_empty_store_returns_empty_array() {
    let (store, _path) = open_migrated_store("get-empty");
    let app = app_with_store(store);

    let response = get_agents(&app).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn post_agent_creates_slug_id_trims_name_and_lists_on_get() {
    let (store, path) = open_migrated_store("create-list");
    let app = app_with_store(store);

    let display_name = "  Research Bot  ";
    let expected_name = "Research Bot";
    let response = post_agents_valid(&app, json!({ "name": display_name })).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "successful create returns 200 OK"
    );

    let body = response_json(response).await;
    assert_agent_public_json_shape(&body);
    assert_eq!(
        body.get("name").and_then(|v| v.as_str()),
        Some(expected_name)
    );
    assert_eq!(
        body.get("id").and_then(|v| v.as_str()),
        Some("research-bot"),
        "slug must match UI fixture seam"
    );

    let list = response_json(get_agents(&app).await).await;
    let rows = parse_agents_array(&list);
    assert_eq!(rows.len(), 1);
    assert_agent_public_json_shape(&rows[0]);
    assert_eq!(
        rows[0].get("id").and_then(|v| v.as_str()),
        Some("research-bot")
    );

    assert_eq!(count_agents_at(&path), 1);
}

#[tokio::test]
async fn post_agent_slug_collision_appends_numeric_suffix_without_overwrite() {
    let (store, path) = open_migrated_store("slug-collision");
    let app = app_with_store(store);

    let first =
        response_json(post_agents_valid(&app, json!({ "name": "Research Bot" })).await).await;
    assert_eq!(
        first.get("id").and_then(|v| v.as_str()),
        Some("research-bot")
    );

    let duplicate = post_agents_valid(&app, json!({ "name": "Research Bot" })).await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    let dup_body = response_json(duplicate).await;
    assert_eq!(dup_body["error"], "agent_name_taken");

    let second =
        response_json(post_agents_valid(&app, json!({ "name": "Research-Bot" })).await).await;
    assert_eq!(
        second.get("id").and_then(|v| v.as_str()),
        Some("research-bot-2")
    );
    assert_eq!(
        second.get("name").and_then(|v| v.as_str()),
        Some("Research-Bot")
    );

    assert_eq!(count_agents_at(&path), 2);
    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.get_agent("research-bot").expect("first").name,
        "Research Bot"
    );
    assert_eq!(
        audit.get_agent("research-bot-2").expect("second").name,
        "Research-Bot"
    );

    assert_eq!(
        audit
            .get_agent("research-bot-2")
            .expect("second unchanged")
            .name,
        "Research-Bot"
    );
}

fn assert_no_byok_secret_in_http_material(material: &str, secret: &str, label: &str) {
    assert!(
        !material.contains(secret),
        "{label} must not contain server BYOK secret material"
    );
}

#[tokio::test]
async fn agents_api_with_server_byok_never_leaks_key_in_json_or_response_debug() {
    let (store, _path) = open_migrated_store("byok-leak-audit");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    );
    let app = store_api_test_router(state);

    let post_response = post_agents_valid(&app, json!({ "name": "BYOK Roster Bot" })).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    let post_bytes = post_response
        .into_body()
        .collect()
        .await
        .expect("post body")
        .to_bytes();
    let post_text = String::from_utf8_lossy(&post_bytes);
    assert_no_byok_secret_in_http_material(&post_text, TEST_SERVER_BYOK_SECRET, "POST body JSON");
    let post_json = serde_json::from_str::<Value>(&post_text).expect("post json");
    assert_no_byok_secret_in_http_material(
        &format!("{:?}", post_json),
        TEST_SERVER_BYOK_SECRET,
        "POST response Debug",
    );

    let get_response = get_agents(&app).await;
    assert_eq!(get_response.status(), StatusCode::OK);
    let get_bytes = get_response
        .into_body()
        .collect()
        .await
        .expect("get body")
        .to_bytes();
    let get_text = String::from_utf8_lossy(&get_bytes);
    assert_no_byok_secret_in_http_material(&get_text, TEST_SERVER_BYOK_SECRET, "GET body JSON");
    let get_json = serde_json::from_str::<Value>(&get_text).expect("get json");
    assert_no_byok_secret_in_http_material(
        &format!("{:?}", get_json),
        TEST_SERVER_BYOK_SECRET,
        "GET response Debug",
    );
}

#[tokio::test]
async fn post_agent_created_id_usable_in_post_turns() {
    let (store, path) = open_migrated_store("turn-ingress");
    drop(store);
    let app = app_with_store_and_turn_stub(&path);

    let created =
        response_json(post_agents_valid(&app, json!({ "name": "Turn Agent" })).await).await;
    let agent_id = created
        .get("id")
        .and_then(|v| v.as_str())
        .expect("id")
        .to_string();

    let turn_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent_id,
                        "message": "hello from new agent",
                    })
                    .to_string(),
                ))
                .expect("turn post"),
        )
        .await
        .expect("turn response");
    assert_eq!(
        turn_response.status(),
        StatusCode::OK,
        "POST /api/turns must accept agent id from POST /api/agents"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(&agent_id).expect("threads"),
        1
    );
}

#[tokio::test]
async fn api_agents_documents_frozen_paths() {
    assert_eq!(AGENTS_PATH, "/api/agents");
}

async fn patch_agent_raw(
    app: &axum::Router,
    agent_id: &str,
    body_json: &str,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("{AGENTS_PATH}/{agent_id}"))
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body_json.to_string()))
                .expect("patch"),
        )
        .await
        .expect("patch response")
}

async fn delete_agent(app: &axum::Router, agent_id: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("{AGENTS_PATH}/{agent_id}"))
                .body(Body::empty())
                .expect("delete"),
        )
        .await
        .expect("delete response")
}

#[tokio::test]
async fn patch_agent_refuses_renaming_and_keeps_the_name() {
    let (store, path) = open_migrated_store("patch-rename");
    let agent = store.create_agent("Original Name").expect("create");
    let app = app_with_store(store);

    let response = patch_agent_raw(&app, &agent.id, r#"{"name":"  New Label  "}"#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response_json(response).await;
    assert_eq!(body["error"], "agent_name_immutable");
    assert!(
        body["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "refusal must include a detail message"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.get_agent(&agent.id).expect("row").name,
        "Original Name"
    );
}

#[tokio::test]
async fn delete_agent_removes_agent_threads_and_succeeds_when_groups_stay_valid() {
    let (store, path) = open_migrated_store("delete-ok");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let c = store.create_agent("Gamma").expect("c");
    let solo_on_c = store.create_thread(&c.id).expect("solo on deleted agent");
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone(), c.id.clone()])
        .expect("group");
    let app = app_with_store(store);

    let response = delete_agent(&app, &c.id).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let audit = SqliteStore::open(&path).expect("audit");
    assert!(audit.get_agent(&c.id).is_err());
    assert!(
        audit.get_thread(&solo_on_c.id).is_err(),
        "agent-owned 1:1 threads must be deleted with the agent"
    );
    assert!(
        audit.get_thread(&group.id).is_ok(),
        "group thread survives when still >=2 members"
    );
    let remaining = audit.list_thread_members(&group.id).expect("members");
    assert_eq!(remaining.len(), 2);
    assert!(!remaining.contains(&c.id));
}

#[tokio::test]
async fn delete_agent_fails_closed_when_group_would_drop_below_two_members() {
    let (store, path) = open_migrated_store("delete-group-block");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (group, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("pair group");
    let app = app_with_store(store);

    let response = delete_agent(&app, &a.id).await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "pair group must block delete that would leave one member"
    );
    let body = response_json(response).await;
    assert_eq!(
        body["error"], "bad_request",
        "group-floor refusal is not a name error: {body}"
    );
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|d| d.contains("fewer than two members")),
        "detail must explain the refusal: {body}"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    assert!(audit.get_agent(&a.id).is_ok());
    assert_eq!(
        audit.list_thread_members(&group.id).expect("members").len(),
        2
    );
}

#[tokio::test]
async fn post_agent_into_a_large_crew_is_created() {
    let (store, path) = open_migrated_store("crew-unbounded");
    for i in 0..40 {
        store
            .create_agent(&format!("Agent {i}"))
            .expect("the cosmos always has room");
    }
    let app = app_with_store(store);

    let response = post_agents_valid(&app, json!({ "name": "Stowaway" })).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(count_agents_at(&path), 41);
}

#[test]
fn delete_agent_removes_its_memory_directory() {
    let data_dir = crate::test_temp_dir().join(format!(
        "krewos-red-api-agents-memory-dir-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&data_dir);
    fs::create_dir_all(&data_dir).expect("data dir");
    let _guard = krewos_runtime::scoped_data_dir_env_for_test(&data_dir);

    let (store, _path) = open_migrated_store("delete-memory-dir");
    let agent = store.create_agent("Mnemosyne").expect("agent");
    let memory = krewos_runtime::agent_memory_file_path(&agent.id);
    fs::create_dir_all(memory.parent().expect("agent dir")).expect("mkdir");
    fs::write(&memory, "fixture-memory").expect("memory");
    let app = app_with_store(store);

    let response = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(delete_agent(&app, &agent.id));
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        !memory.parent().expect("agent dir").exists(),
        "a recreated agent with the same slug must not inherit this memory"
    );
    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn delete_agent_removes_its_workspace_directory() {
    let workspace_root = crate::test_temp_dir().join(format!(
        "krewos-red-api-agents-workspace-dir-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&workspace_root);
    fs::create_dir_all(&workspace_root).expect("workspace root");

    let (store, _path) = open_migrated_store("delete-workspace-dir");
    let jake = store.create_agent("Jake").expect("jake");
    let other = store.create_agent("Other").expect("other");

    let jake_ws = workspace_root.join(&jake.id);
    let aws_dir = jake_ws.join(".aws");
    let locked_dir = jake_ws.join("locked");
    fs::create_dir_all(&aws_dir).expect("aws dir");
    fs::create_dir_all(&locked_dir).expect("locked dir");
    fs::write(aws_dir.join("credentials"), "fixture-creds").expect("creds");
    fs::write(locked_dir.join("readonly.txt"), "fixture-locked").expect("locked file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&aws_dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o500)).expect("chmod 0500");
    }

    let other_ws = workspace_root.join(&other.id);
    let cache_dir = workspace_root.join(".homebrew-cache");
    fs::create_dir_all(&other_ws).expect("other ws");
    fs::create_dir_all(&cache_dir).expect("cache dir");
    fs::write(other_ws.join("keep.txt"), "keep").expect("keep");

    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(
        RuntimeApiState::with_sqlite_store(bus, store).with_workspace_root(&workspace_root),
    );

    let response = delete_agent(&app, &jake.id).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        !jake_ws.exists(),
        "a recreated agent with the same slug must not inherit /workspace/<agent_id>"
    );
    assert!(
        other_ws.join("keep.txt").exists(),
        "sibling agent workspace must remain untouched"
    );
    assert!(
        cache_dir.exists(),
        "shared homebrew cache must remain untouched"
    );

    let _ = fs::remove_dir_all(&workspace_root);
}

#[test]
fn agent_sandbox_uid_is_monotonic_and_never_reused_after_delete() {
    let (store, path) = open_migrated_store("agent-sandbox-uid-sequence");
    let helios = store.create_agent("Helios").expect("helios");
    let nova = store.create_agent("Nova").expect("nova");
    let orion = store.create_agent("Orion").expect("orion");
    assert_eq!(helios.sandbox_uid, 20_001);
    assert_eq!(nova.sandbox_uid, 20_002);
    assert_eq!(orion.sandbox_uid, 20_003);

    store.delete_agent(&nova.id).expect("delete nova");
    store.delete_agent(&orion.id).expect("delete orion");
    drop(store);

    let reopened = SqliteStore::open(&path).expect("reopen");
    let vega = reopened.create_agent("Vega").expect("vega");
    let nova_again = reopened.create_agent("Nova").expect("nova recreated");
    assert_eq!(vega.sandbox_uid, 20_004);
    assert_eq!(nova_again.sandbox_uid, 20_005);
    assert_eq!(
        reopened
            .list_agents()
            .expect("list")
            .into_iter()
            .map(|a| (a.id, a.sandbox_uid))
            .collect::<Vec<_>>(),
        vec![
            ("helios".to_string(), 20_001),
            ("vega".to_string(), 20_004),
            ("nova".to_string(), 20_005),
        ]
    );
    let _ = fs::remove_file(&path);
}
