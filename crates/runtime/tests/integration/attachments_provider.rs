//! Image attachments reach the OpenAI-compatible provider (fake HTTP provider capturing bodies).

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine as _;
use http_body_util::BodyExt;
use krewos_runtime::group_turn_post_helpers::{post_group_turn_and_flush, post_turn_json};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

use crate::images::{GIF, PNG};

#[derive(Clone)]
struct MockState {
    status: StatusCode,
    error_body: &'static str,
    bodies: Arc<Mutex<Vec<Value>>>,
}

async fn mock_responses(
    State(state): State<MockState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.bodies.lock().unwrap().push(body);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "type": "response.output_text.delta", "output_index": 0, "delta": "seen" })
        ),
    )
        .into_response()
}

async fn mock_chat(State(state): State<MockState>, Json(body): Json<Value>) -> impl IntoResponse {
    state.bodies.lock().unwrap().push(body);
    if state.status != StatusCode::OK {
        return (
            state.status,
            [(header::CONTENT_TYPE, "application/json")],
            state.error_body.to_string(),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": "seen" } }] })
        ),
    )
        .into_response()
}

struct Mock {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    shutdown: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<()>>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

const IMAGE_ERROR: &str = r#"{"error":{"message":"image input not supported"}}"#;

fn spawn_mock(status: StatusCode) -> Mock {
    spawn_mock_with_body(status, IMAGE_ERROR)
}

fn spawn_mock_with_body(status: StatusCode, error_body: &'static str) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat))
        .route("/v1/responses", post(mock_responses))
        .with_state(MockState {
            status,
            error_body,
            bodies: bodies.clone(),
        });
    let (tx, rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let _ = axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
    });
    sleep(Duration::from_millis(50));
    Mock {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        bodies,
        shutdown: Some(tx),
        server: Some(server),
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-att-provider-{label}-{}-{}",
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
    let store = SqliteStore::open(dir.join("store.sqlite")).unwrap();
    store.migrate().unwrap();
    store
}

fn state_for(store: SqliteStore, mock: &Mock) -> RuntimeApiState {
    RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "attachments-provider-byok"),
        mock.base_url.as_str(),
        "fixture-model",
        store,
    )
}

async fn upload(app: &Router, bytes: &[u8]) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .body(Body::from(bytes.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn user_messages(body: &Value) -> Vec<Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .cloned()
        .collect()
}

#[tokio::test]
async fn dm_turn_sends_text_then_image_parts_and_later_turns_send_placeholders() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("dm");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let app = store_api_test_router(state_for(store, &mock));
    let png = upload(&app, PNG.as_slice()).await;
    let gif = upload(&app, GIF.as_slice()).await;

    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "describe", "attachment_ids": [png, gif] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread_id = body["completed"]["thread_id"].as_str().unwrap().to_string();

    // Second turn without images: earlier images are `[image]` text parts, no bytes resent.
    let (status, _) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread_id, "message": "and now?" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let bodies = mock.bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2);
    let first = user_messages(&bodies[0]);
    assert_eq!(
        first.last().unwrap()["content"],
        json!([
            { "type": "text", "text": "describe" },
            { "type": "image_url", "image_url": { "url": data_url("image/png", PNG.as_slice()) } },
            { "type": "image_url", "image_url": { "url": data_url("image/gif", GIF.as_slice()) } },
        ])
    );
    let second = user_messages(&bodies[1]);
    assert_eq!(second[0]["content"], "describe [image] [image]");
    assert_eq!(second.last().unwrap()["content"], "and now?");
    assert!(!bodies[1].to_string().contains("base64"));
}

#[tokio::test]
async fn image_only_turn_omits_the_text_part_and_missing_files_are_skipped() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("missing");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let app = store_api_test_router(state_for(store, &mock));
    let kept = upload(&app, PNG.as_slice()).await;
    let lost = upload(&app, GIF.as_slice()).await;
    std::fs::remove_file(dir.join("attachments").join(&lost)).unwrap();

    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "", "attachment_ids": [lost, kept] }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a missing file never fails the turn: {body}"
    );
    let bodies = mock.bodies.lock().unwrap().clone();
    assert_eq!(
        user_messages(&bodies[0]).last().unwrap()["content"],
        json!([{ "type": "image_url", "image_url": { "url": data_url("image/png", PNG.as_slice()) } }])
    );
}

#[tokio::test]
async fn provider_4xx_on_an_image_turn_is_upstream_rejected_images() {
    let mock = spawn_mock(StatusCode::BAD_REQUEST);
    let dir = temp_dir("rejected");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let app = store_api_test_router(state_for(store, &mock));
    let png = upload(&app, PNG.as_slice()).await;

    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "look", "attachment_ids": [png] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "upstream_rejected_images");
    assert_eq!(mock.bodies.lock().unwrap().len(), 1, "no text-only retry");

    let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
    let (thread_id, turn_status, user_id): (String, Option<String>, String) = conn
        .query_row(
            "SELECT thread_id, turn_status, id FROM messages WHERE role = 'user'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(turn_status.as_deref(), Some("upstream_rejected_images"));
    assert_eq!(
        body["user_message_id"], user_id,
        "502 with a persisted, marked user row carries the root user_message_id"
    );

    // The thread is unblocked: a text-only follow-up runs (and fails as a plain upstream error).
    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread_id, "message": "text" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "upstream_failed");
    let failed_id: String = conn
        .query_row(
            "SELECT id FROM messages WHERE role = 'user' AND body = 'text'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        body["user_message_id"], failed_id,
        "plain upstream_failed 502 too"
    );
}

#[tokio::test]
async fn group_turn_sends_the_images_to_every_woken_bot() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("group");
    let store = open_store(&dir);
    let a = store.create_agent("Alpha").unwrap();
    let b = store.create_agent("Beta").unwrap();
    let (canal, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .unwrap();
    let state = state_for(store, &mock);
    let app = store_api_test_router(state.clone());
    let png = upload(&app, PNG.as_slice()).await;

    let (status, body) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal.id, "message": "hello everyone", "attachment_ids": [png] }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let bodies = mock.bodies.lock().unwrap().clone();
    let expected_url = data_url("image/png", PNG.as_slice());
    let with_image = bodies
        .iter()
        .filter(|body| {
            user_messages(body).iter().any(|m| {
                m["content"].as_array().is_some_and(|parts| {
                    parts.iter().any(|p| p["image_url"]["url"] == expected_url)
                })
            })
        })
        .count();
    assert!(
        with_image >= 2,
        "both bots must see the image: {} payloads",
        bodies.len()
    );
}

#[tokio::test]
async fn context_length_4xx_on_an_image_turn_stays_the_generic_upstream_failure() {
    let mock = spawn_mock_with_body(
        StatusCode::BAD_REQUEST,
        r#"{"error":{"code":"context_length_exceeded","message":"This model's Maximum Context Length is 8192 tokens"}}"#,
    );
    let dir = temp_dir("context-length");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let app = store_api_test_router(state_for(store, &mock));
    let png = upload(&app, PNG.as_slice()).await;

    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "look", "attachment_ids": [png] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "upstream_failed", "{body}");
    let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
    let turn_status: Option<String> = conn
        .query_row(
            "SELECT turn_status FROM messages WHERE role = 'user'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(turn_status.as_deref(), Some("upstream_failed"));
}

#[tokio::test]
async fn image_only_first_turn_is_a_single_marker_in_the_next_turn() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("image-only-history");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let app = store_api_test_router(state_for(store, &mock));
    let png = upload(&app, PNG.as_slice()).await;
    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "", "attachment_ids": [png] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread_id = body["completed"]["thread_id"].as_str().unwrap().to_string();
    let (status, _) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread_id, "message": "what was it?" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bodies = mock.bodies.lock().unwrap().clone();
    let second = user_messages(&bodies[1]);
    assert_eq!(second[0]["content"], "[image]");
    assert_eq!(second.last().unwrap()["content"], "what was it?");
}

#[tokio::test]
async fn responses_wire_sends_input_image_then_markers() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("responses");
    let store = open_store(&dir);
    let agent_id = store.create_agent("Ada").unwrap().id;
    let config = krewos_runtime::OpenAiCompatConfig::new(mock.base_url.as_str(), "fixture-model")
        .with_wire_api(krewos_runtime::WireApi::Responses);
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "attachments-provider-byok"),
    )
    .with_openai_compat_config(config)
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);
    let png = upload(&app, PNG.as_slice()).await;
    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "look", "attachment_ids": [png] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread_id = body["completed"]["thread_id"].as_str().unwrap().to_string();
    let (status, _) = post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread_id, "message": "again" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bodies = mock.bodies.lock().unwrap().clone();
    let user_inputs = |body: &Value| -> Vec<Value> {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .cloned()
            .collect()
    };
    assert_eq!(
        user_inputs(&bodies[0]).last().unwrap()["content"],
        json!([
            { "type": "input_text", "text": "look" },
            { "type": "input_image", "image_url": data_url("image/png", PNG.as_slice()) },
        ])
    );
    assert_eq!(user_inputs(&bodies[1])[0]["content"], "look [image]");
}

#[tokio::test]
async fn group_history_shows_an_older_image_only_message_as_user_markers() {
    let mock = spawn_mock(StatusCode::OK);
    let dir = temp_dir("group-history");
    let store = open_store(&dir);
    let a = store.create_agent("Alpha").unwrap();
    let b = store.create_agent("Beta").unwrap();
    let (canal, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .unwrap();
    let state = state_for(store, &mock);
    let app = store_api_test_router(state.clone());
    let png = upload(&app, PNG.as_slice()).await;
    let gif = upload(&app, GIF.as_slice()).await;

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "thread_id": canal.id, "message": "", "attachment_ids": [png, gif] }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let after_first = mock.bodies.lock().unwrap().len();
    for message in ["hello everyone", "and again everyone"] {
        let (status, _) = post_group_turn_and_flush(
            &app,
            &state,
            json!({ "thread_id": canal.id, "message": message }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let bodies = mock.bodies.lock().unwrap().clone();
    let later = &bodies[after_first..];
    assert!(
        later.len() >= 4,
        "two bots woken on each later turn: {}",
        later.len()
    );
    for body in later {
        assert_eq!(
            user_messages(body)[0]["content"],
            "User: [image] [image]",
            "older image-only canal row"
        );
        assert!(
            !body.to_string().contains("base64"),
            "no image bytes in history"
        );
    }
}

/// Mutant guard: every upstream failure kind (unauthorized 401/403, rate-limited 429,
/// unreachable) on a DM turn is a 502 that carries the root `user_message_id`, equal to the
/// `message.user` event id and to the persisted user row id. Never the no-id refusal arm.
#[tokio::test]
async fn dm_502_carries_user_message_id_for_401_403_429_and_unreachable() {
    use futures::StreamExt as _;
    use krewos_events::RuntimeEvent;

    const UPSTREAM_ERROR: &str = r#"{"error":{"message":"upstream says no"}}"#;
    for case in ["401", "403", "429", "unreachable"] {
        let (mock, base_url) = match case {
            "unreachable" => {
                let port = {
                    let l = TcpListener::bind("127.0.0.1:0").unwrap();
                    l.local_addr().unwrap().port()
                };
                (None, format!("http://127.0.0.1:{port}/v1"))
            }
            code => {
                let status = StatusCode::from_bytes(code.as_bytes()).unwrap();
                let mock = spawn_mock_with_body(status, UPSTREAM_ERROR);
                let url = mock.base_url.clone();
                (Some(mock), url)
            }
        };
        let dir = temp_dir(&format!("dm502-{case}"));
        let store = open_store(&dir);
        let agent_id = store.create_agent("Ada").unwrap().id;
        let state = RuntimeApiState::with_server_byok(
            RuntimeEventBus::new(),
            ByokCredentials::new("llm", "attachments-provider-byok"),
        )
        .with_openai_compat_config(
            krewos_runtime::OpenAiCompatConfig::new(base_url.as_str(), "fixture-model")
                .with_max_retries(0),
        )
        .with_attached_sqlite_store(store);
        let mut sub = Box::pin(state.event_bus().subscribe());
        let app = store_api_test_router(state);

        let (status, body) =
            post_turn_json(&app, json!({ "agent_id": agent_id, "message": "hello" })).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{case}: {body}");
        let root_id = body["user_message_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{case}: 502 must carry user_message_id: {body}"))
            .to_string();

        let mut event_ids = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(200), sub.next()).await
        {
            if let RuntimeEvent::UserMessage(m) = event {
                event_ids.push(m.message_id);
            }
        }
        assert_eq!(event_ids, vec![root_id.clone()], "{case}: message.user id");

        let conn = rusqlite::Connection::open(dir.join("store.sqlite")).unwrap();
        let row_id: String = conn
            .query_row("SELECT id FROM messages WHERE role = 'user'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(row_id, root_id, "{case}: persisted user row id");
        drop(mock);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn a_4xx_that_is_not_about_images_stays_the_generic_upstream_failure() {
    for (status, error_body) in [
        (
            StatusCode::NOT_FOUND,
            r#"{"error":{"message":"model gpt-nope does not exist"}}"#,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"Invalid schema for function 'shell_exec'"}}"#,
        ),
    ] {
        let mock = spawn_mock_with_body(status, error_body);
        let dir = temp_dir("not-images");
        let store = open_store(&dir);
        let agent_id = store.create_agent("Ada").unwrap().id;
        let app = store_api_test_router(state_for(store, &mock));
        let png = upload(&app, PNG.as_slice()).await;

        let (code, body) = post_turn_json(
            &app,
            json!({ "agent_id": agent_id, "message": "look", "attachment_ids": [png] }),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_GATEWAY);
        assert_eq!(
            body["error"], "upstream_failed",
            "{status}: the images are not to blame: {body}"
        );
    }
}
