//! Hardened LLM retry contract across OpenAI Chat Completions, Responses, and Gemini wires.
//!
//! Covers:
//! 1. Envoy AI Gateway HTTP 200 SSE `{"type":"error","error":{"type":"too_many_requests","code":"no_capacity",...}}`
//!    on `/v1/responses` (retries then succeeds; exhausts into `upstream_rate_limited`).
//! 2. HTTP 200 SSE & JSON transient errors across `chat_completions`, `responses` (`response.failed`),
//!    and `gemini` (`UNAVAILABLE` / `RESOURCE_EXHAUSTED`), while failing immediately on permanent
//!    request errors (`invalid_request_error` / `context_length_exceeded`).
//! 3. Broad HTTP retry basket (`408`, `409`, `429`, `500`, `502`, `503`, `504`, `529`),
//!    `retry-after-ms` header, and `x-should-retry: false` immediate stop.
//! 4. Streaming safety boundary: retries after reasoning/thought or partial tool-call fragments
//!    when zero visible text was emitted, but never retries once visible text has streamed.
//! 5. Interruptible backoff sleep when `is_cancelled` triggers mid-wait.
//! 6. `POST /api/agents/optimize-profile` bounded to 1 retry (`LLM_OPTIMIZE_PROFILE_MAX_RETRIES`)
//!    before deterministic fallback.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use http_body_util::BodyExt;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    ByokCredentials, ChatCompletionMessage, LLM_OPTIMIZE_PROFILE_MAX_RETRIES, OpenAiCompatConfig,
    OpenAiCompatProvider, RuntimeApiState, RuntimeEventBus, ToolOffer, UpstreamFailureKind,
    WireApi, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_SECRET: &str = "krewos-retry-test-secret-not-real";
const TEST_MODEL: &str = "gpt-6-luna";

#[derive(Clone)]
struct ScriptedReply {
    status: StatusCode,
    headers: Vec<(&'static str, String)>,
    content_type: &'static str,
    body: String,
}

impl ScriptedReply {
    fn http_json(status: StatusCode, headers: Vec<(&'static str, String)>, body: Value) -> Self {
        Self {
            status,
            headers,
            content_type: "application/json",
            body: body.to_string(),
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: StatusCode::OK,
            headers: Vec::new(),
            content_type: "text/event-stream",
            body: body.into(),
        }
    }
}

#[derive(Clone)]
struct ScriptedServerState {
    replies: Arc<Mutex<VecDeque<ScriptedReply>>>,
    fallback: ScriptedReply,
    hits: Arc<AtomicUsize>,
}

struct ScriptedMock {
    base_url: String,
    hits: Arc<AtomicUsize>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

impl ScriptedMock {
    fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.server.join();
    }
}

async fn scripted_handler(State(state): State<ScriptedServerState>) -> impl IntoResponse {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let reply = state
        .replies
        .lock()
        .expect("replies lock")
        .pop_front()
        .unwrap_or_else(|| state.fallback.clone());
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static(reply.content_type),
    );
    for (name, val) in reply.headers {
        let header_name = axum::http::HeaderName::from_static(name);
        headers.insert(header_name, HeaderValue::from_str(&val).expect("header"));
    }
    (reply.status, headers, Body::from(reply.body))
}

fn spawn_scripted_mock(replies: Vec<ScriptedReply>, fallback: ScriptedReply) -> ScriptedMock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let state = ScriptedServerState {
        replies: Arc::new(Mutex::new(replies.into())),
        fallback,
        hits: Arc::clone(&hits),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(scripted_handler))
        .route("/v1/responses", post(scripted_handler))
        .route("/v1beta/models/*model_action", post(scripted_handler))
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("tokio listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
        });
    });
    sleep(Duration::from_millis(30));
    ScriptedMock {
        base_url: format!("http://127.0.0.1:{port}"),
        hits,
        shutdown: shutdown_tx,
        server,
    }
}

fn temp_db_path(label: &str) -> PathBuf {
    crate::test_temp_dir().join(format!("{label}.sqlite"))
}

fn build_turn_app(db_path: &PathBuf, config: OpenAiCompatConfig) -> (Router, String) {
    let store = SqliteStore::open(db_path).expect("open store");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Helios").expect("agent");
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_SECRET),
    )
    .with_openai_compat_config(config)
    .with_attached_sqlite_store(store);
    (store_api_test_router(state), agent.id)
}

async fn post_json(app: &Router, path: &str, payload: Value) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let wire = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, wire)
}

#[tokio::test]
async fn envoy_ai_gateway_sse_no_capacity_error_retries_and_completes_on_responses_wire() {
    let envoy_sse_err = format!(
        "data: {}\n\n",
        json!({
            "type": "error",
            "error": {
                "type": "too_many_requests",
                "code": "no_capacity",
                "headers": {
                    "skip-error-remapping": "true",
                    "retry-after-ms": "5"
                },
                "message": "Azure and Bedrock backends temporarily out of capacity"
            }
        })
    );
    let ok_sse = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({
            "type": "response.output_text.delta",
            "output_index": 0,
            "delta": "Recovered after Envoy capacity dip"
        }),
        json!({
            "type": "response.completed",
            "response": { "usage": { "input_tokens": 10, "output_tokens": 5, "total_tokens": 15 } }
        })
    );
    let mock = spawn_scripted_mock(
        vec![
            ScriptedReply::sse(&envoy_sse_err),
            ScriptedReply::sse(&envoy_sse_err),
            ScriptedReply::sse(&envoy_sse_err),
            ScriptedReply::sse(&ok_sse),
        ],
        ScriptedReply::sse(&ok_sse),
    );
    let db_path = temp_db_path("envoy-sse-recover");
    let config = OpenAiCompatConfig::new(format!("{}/v1", mock.base_url), TEST_MODEL)
        .with_wire_api(WireApi::Responses);
    let (app, agent_id) = build_turn_app(&db_path, config);

    let (status, wire) = post_json(
        &app,
        TURNS_PATH,
        json!({ "agent_id": agent_id, "message": "hello gateway" }),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "expected turn recovery, got: {wire}"
    );
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        4,
        "must retry 3 Envoy SSE no_capacity errors and succeed on attempt 4"
    );

    let store = SqliteStore::open(&db_path).expect("reopen");
    let thread = store
        .agent_dm_thread(&agent_id)
        .expect("dm lookup")
        .expect("dm thread");
    let rows = store.list_messages_for_thread(&thread.id).expect("rows");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].role, MessageRole::Assistant);
    assert_eq!(rows[1].body, "Recovered after Envoy capacity dip");

    mock.stop();
}

#[tokio::test]
async fn envoy_ai_gateway_sse_no_capacity_exhaustion_maps_to_upstream_rate_limited() {
    let envoy_sse_err = format!(
        "data: {}\n\n",
        json!({
            "type": "error",
            "error": {
                "type": "too_many_requests",
                "code": "no_capacity",
                "headers": {
                    "skip-error-remapping": "true",
                    "retry-after-ms": "1"
                },
                "message": "Still out of capacity"
            }
        })
    );
    let mock = spawn_scripted_mock(Vec::new(), ScriptedReply::sse(&envoy_sse_err));
    let db_path = temp_db_path("envoy-sse-exhaust");
    let config = OpenAiCompatConfig::new(format!("{}/v1", mock.base_url), TEST_MODEL)
        .with_wire_api(WireApi::Responses)
        .with_max_retries(2);
    let (app, agent_id) = build_turn_app(&db_path, config);

    let (status, wire) = post_json(
        &app,
        TURNS_PATH,
        json!({ "agent_id": agent_id, "message": "still saturated" }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        wire.get("error").and_then(Value::as_str),
        Some("upstream_rate_limited"),
        "exhausted SSE no_capacity must classify as upstream_rate_limited: {wire}"
    );
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        3,
        "1 initial attempt + 2 configured retries"
    );

    let store = SqliteStore::open(&db_path).expect("reopen");
    let thread = store
        .agent_dm_thread(&agent_id)
        .expect("dm lookup")
        .expect("dm thread");
    let rows = store.list_messages_for_thread(&thread.id).expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].turn_status.as_deref(),
        Some("upstream_rate_limited")
    );

    mock.stop();
}

#[test]
fn chat_completions_and_gemini_sse_transient_errors_retry_while_invalid_request_fails_fast() {
    // 1. ChatCompletions: transient SSE error chunk on HTTP 200 -> retries and succeeds.
    let chat_transient = format!(
        "data: {}\n\n",
        json!({
            "error": {
                "type": "server_error",
                "code": "service_unavailable",
                "headers": { "retry-after-ms": "1" },
                "message": "Bedrock ConverseStream temporarily unavailable"
            }
        })
    );
    let chat_ok = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": "chat-ok" } }] })
    );
    let chat_mock = spawn_scripted_mock(
        vec![
            ScriptedReply::sse(&chat_transient),
            ScriptedReply::sse(&chat_ok),
        ],
        ScriptedReply::sse(&chat_ok),
    );
    let chat_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1", chat_mock.base_url), TEST_MODEL)
            .with_max_retries(3),
    );
    let msgs = vec![ChatCompletionMessage::system_user("user", "ping")];
    let chunks = chat_provider
        .complete_one_turn(TEST_SECRET, &msgs)
        .expect("chat SSE error should retry and succeed");
    assert_eq!(chunks.concat(), "chat-ok");
    assert_eq!(chat_mock.hits.load(Ordering::SeqCst), 2);
    chat_mock.stop();

    // 2. ChatCompletions: permanent invalid_request_error SSE chunk -> zero retry!
    let chat_invalid = format!(
        "data: {}\n\n",
        json!({
            "error": {
                "type": "invalid_request_error",
                "code": "context_length_exceeded",
                "message": "Prompt exceeds context window"
            }
        })
    );
    let invalid_mock = spawn_scripted_mock(Vec::new(), ScriptedReply::sse(&chat_invalid));
    let invalid_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1", invalid_mock.base_url), TEST_MODEL)
            .with_max_retries(5),
    );
    let err = invalid_provider
        .complete_one_turn(TEST_SECRET, &msgs)
        .expect_err("invalid_request_error must fail without retrying");
    assert_eq!(err.kind(), UpstreamFailureKind::Other);
    assert_eq!(
        invalid_mock.hits.load(Ordering::SeqCst),
        1,
        "permanent request errors must not retry"
    );
    invalid_mock.stop();

    // 3. Gemini: HTTP 200 SSE UNAVAILABLE + RESOURCE_EXHAUSTED -> retries and succeeds.
    let gemini_unavail = format!(
        "data: {}\n\n",
        json!({
            "error": {
                "code": 503,
                "status": "UNAVAILABLE",
                "message": "Model overloaded",
                "headers": { "retry-after-ms": "1" }
            }
        })
    );
    let gemini_quota = format!(
        "data: {}\n\n",
        json!({
            "error": {
                "code": 429,
                "status": "RESOURCE_EXHAUSTED",
                "message": "Quota temporarily exhausted",
                "headers": { "retry-after-ms": "1" }
            }
        })
    );
    let gemini_ok = format!(
        "data: {}\n\n",
        json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "gemini-ok" }] },
                "finishReason": "STOP"
            }]
        })
    );
    let gemini_mock = spawn_scripted_mock(
        vec![
            ScriptedReply::sse(&gemini_unavail),
            ScriptedReply::sse(&gemini_quota),
            ScriptedReply::sse(&gemini_ok),
        ],
        ScriptedReply::sse(&gemini_ok),
    );
    let gemini_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1beta", gemini_mock.base_url), "gemini-2.5-pro")
            .with_wire_api(WireApi::Gemini)
            .with_max_retries(4),
    );
    let gem_chunks = gemini_provider
        .complete_one_turn(TEST_SECRET, &msgs)
        .expect("gemini transient SSE errors should retry");
    assert_eq!(gem_chunks.concat(), "gemini-ok");
    assert_eq!(gemini_mock.hits.load(Ordering::SeqCst), 3);
    gemini_mock.stop();
}

#[test]
fn broad_http_status_basket_retries_up_to_ten_and_respects_x_should_retry_false() {
    let ok_sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": "survived-storm" } }] })
    );
    let transient_statuses = [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
        StatusCode::from_u16(529).expect("529"),
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::CONFLICT,
        StatusCode::TOO_MANY_REQUESTS,
    ];
    let mut script: Vec<ScriptedReply> = transient_statuses
        .into_iter()
        .map(|st| {
            ScriptedReply::http_json(
                st,
                vec![("retry-after-ms", "1".into())],
                json!({ "error": "transient upstream storm" }),
            )
        })
        .collect();
    script.push(ScriptedReply::sse(&ok_sse));

    let storm_mock = spawn_scripted_mock(script, ScriptedReply::sse(&ok_sse));
    let provider = OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        format!("{}/v1", storm_mock.base_url),
        TEST_MODEL,
    ));
    let msgs = vec![ChatCompletionMessage::system_user("user", "storm")];
    let chunks = provider
        .complete_one_turn(TEST_SECRET, &msgs)
        .expect("default 10 retries must survive 8 transient HTTP failures");
    assert_eq!(chunks.concat(), "survived-storm");
    assert_eq!(storm_mock.hits.load(Ordering::SeqCst), 9);
    storm_mock.stop();

    // `x-should-retry: false` on HTTP 503 stops immediately on attempt 1.
    let no_retry_mock = spawn_scripted_mock(
        Vec::new(),
        ScriptedReply::http_json(
            StatusCode::SERVICE_UNAVAILABLE,
            vec![("x-should-retry", "false".into())],
            json!({ "error": "explicitly non-retryable" }),
        ),
    );
    let no_retry_provider = OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        format!("{}/v1", no_retry_mock.base_url),
        TEST_MODEL,
    ));
    let _ = no_retry_provider
        .complete_one_turn(TEST_SECRET, &msgs)
        .expect_err("x-should-retry: false must fail immediately");
    assert_eq!(
        no_retry_mock.hits.load(Ordering::SeqCst),
        1,
        "x-should-retry: false must forbid retries"
    );
    no_retry_mock.stop();
}

#[test]
fn streaming_boundary_retries_after_thoughts_or_partial_tool_calls_but_never_after_visible_text() {
    let msgs = vec![ChatCompletionMessage::system_user("user", "boundary")];

    // 1. Partial tool-call arguments followed by SSE error (zero visible text) -> RETRIES safely!
    let partial_tool_then_error = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": { "name": "shell_exec", "arguments": "{\"command\":\"ls" }
                    }]
                }
            }]
        }),
        json!({
            "error": {
                "type": "server_error",
                "code": "internal_error",
                "headers": { "retry-after-ms": "1" },
                "message": "mid-tool-stream reset"
            }
        })
    );
    let clean_reply = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": "clean-final-text" } }] })
    );
    let tool_mock = spawn_scripted_mock(
        vec![
            ScriptedReply::sse(&partial_tool_then_error),
            ScriptedReply::sse(&clean_reply),
        ],
        ScriptedReply::sse(&clean_reply),
    );
    let tool_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1", tool_mock.base_url), TEST_MODEL)
            .with_max_retries(2),
    );
    let mut streamed_pieces = Vec::new();
    let res = tool_provider
        .complete_turn_streaming(TEST_SECRET, &msgs, &ToolOffer::None, |piece| {
            streamed_pieces.push(piece.to_string());
        })
        .expect("partial tool-call stream with zero visible text must retry");
    assert_eq!(streamed_pieces.concat(), "clean-final-text");
    assert!(
        res.tool_calls.is_empty(),
        "discarded partial tool_calls from failed attempt 1 must not leak into attempt 2"
    );
    assert_eq!(tool_mock.hits.load(Ordering::SeqCst), 2);
    tool_mock.stop();

    // 2. Visible text chunk followed by SSE error -> MUST NOT RETRY (no duplicate text)!
    let visible_then_error = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({ "choices": [{ "delta": { "content": "Hello world " } }] }),
        json!({
            "error": {
                "type": "server_error",
                "code": "internal_error",
                "headers": { "retry-after-ms": "1" },
                "message": "dropped mid-sentence"
            }
        })
    );
    let mid_text_mock = spawn_scripted_mock(
        vec![
            ScriptedReply::sse(&visible_then_error),
            ScriptedReply::sse(&clean_reply),
        ],
        ScriptedReply::sse(&clean_reply),
    );
    let mid_text_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1", mid_text_mock.base_url), TEST_MODEL)
            .with_max_retries(5),
    );
    let mut visible_pieces = Vec::new();
    let _ = mid_text_provider
        .complete_turn_streaming(TEST_SECRET, &msgs, &ToolOffer::None, |piece| {
            visible_pieces.push(piece.to_string());
        })
        .expect_err("stream failure after visible text must fail without retrying");
    assert_eq!(visible_pieces.concat(), "Hello world ");
    assert_eq!(
        mid_text_mock.hits.load(Ordering::SeqCst),
        1,
        "must not retry once visible text has been emitted"
    );
    mid_text_mock.stop();
}

#[test]
fn cancellation_aborts_long_retry_backoff_promptly() {
    let mock = spawn_scripted_mock(
        Vec::new(),
        ScriptedReply::http_json(
            StatusCode::TOO_MANY_REQUESTS,
            vec![("retry-after", "30".into())],
            json!({ "error": "sleep 30s unless cancelled" }),
        ),
    );
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(format!("{}/v1", mock.base_url), TEST_MODEL).with_max_retries(5),
    );
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancelled);
    std::thread::spawn(move || {
        sleep(Duration::from_millis(120));
        cancel_trigger.store(true, Ordering::SeqCst);
    });

    let started = Instant::now();
    let msgs = vec![ChatCompletionMessage::system_user("user", "cancel me")];
    let res = provider
        .complete_turn_streaming_with_cancel(
            TEST_SECRET,
            &msgs,
            &ToolOffer::None,
            || cancelled.load(Ordering::SeqCst),
            |_| {},
        )
        .expect("cancelled turn returns empty default completion");
    let elapsed = started.elapsed();

    assert!(res.content_chunks.is_empty());
    assert!(
        elapsed < Duration::from_secs(2),
        "cancellation must interrupt 30s Retry-After sleep promptly, took {elapsed:?}"
    );
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);
    mock.stop();
}

#[tokio::test]
async fn optimize_agent_profile_caps_retries_at_one_before_deterministic_fallback() {
    let mock = spawn_scripted_mock(
        Vec::new(),
        ScriptedReply::http_json(
            StatusCode::SERVICE_UNAVAILABLE,
            vec![("retry-after-ms", "1".into())],
            json!({ "error": "gateway overloaded" }),
        ),
    );
    let db_path = temp_db_path("optimize-profile-cap");
    let config =
        OpenAiCompatConfig::new(format!("{}/v1", mock.base_url), TEST_MODEL).with_max_retries(10);
    let (app, _agent_id) = build_turn_app(&db_path, config);

    let (status, wire) = post_json(
        &app,
        "/api/agents/optimize-profile",
        json!({
            "name": "Nova",
            "rank": "orbiter",
            "title": "",
            "description": "Distributed systems specialist"
        }),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "fallback must return 200 OK: {wire}"
    );
    assert!(
        wire.get("title")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        (1 + LLM_OPTIMIZE_PROFILE_MAX_RETRIES) as usize,
        "optimize-profile must cap retries at 1 (2 attempts total) even when turn max_retries is 10"
    );

    mock.stop();
}
