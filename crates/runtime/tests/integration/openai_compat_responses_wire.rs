//! `KREWOS_LLM_WIRE_API=responses`: the provider speaks `POST /v1/responses` end to end.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::{
    ChatCompletionMessage, OpenAiCompatConfig, OpenAiCompatError, OpenAiCompatProvider,
    OpenAiCompatToolCall, ReasoningEffort, WireApi,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const TEST_KEY: &str = "krewos-responses-wire-test-key";

#[derive(Clone)]
struct MockState {
    sse_body: String,
    seen_bodies: Arc<Mutex<Vec<Value>>>,
}

async fn mock_responses(
    State(state): State<MockState>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    state.seen_bodies.lock().expect("bodies").push(body);
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        state.sse_body,
    )
        .into_response()
}

async fn chat_completions_must_not_be_called() -> axum::response::Response {
    (StatusCode::NOT_FOUND, "wrong endpoint").into_response()
}

struct MockHandle {
    base_url: String,
    seen_bodies: Arc<Mutex<Vec<Value>>>,
    shutdown: oneshot::Sender<()>,
    server: std::thread::JoinHandle<()>,
}

fn spawn_mock(sse_body: String) -> MockHandle {
    let seen_bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/responses", post(mock_responses))
        .route(
            "/v1/chat/completions",
            post(chat_completions_must_not_be_called),
        )
        .with_state(MockState {
            sse_body,
            seen_bodies: Arc::clone(&seen_bodies),
        });
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("mock runtime");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                eprintln!("mock responses server error: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        seen_bodies,
        shutdown: shutdown_tx,
        server,
    }
}

impl MockHandle {
    fn stop(self) -> Vec<Value> {
        let _ = self.shutdown.send(());
        let _ = self.server.join();

        self.seen_bodies.lock().expect("bodies").clone()
    }
}

fn event(value: Value) -> String {
    format!(
        "event: {}\ndata: {}\n\n",
        value["type"].as_str().unwrap_or(""),
        value
    )
}

fn provider(base_url: &str) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(base_url, "gpt-6.1-sol")
            .with_reasoning_effort(ReasoningEffort::new("medium").expect("effort"))
            .with_wire_api(WireApi::Responses),
    )
}

fn memory_write_tool() -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": "memory_write",
            "description": "Save a fact",
            "parameters": { "type": "object", "properties": { "content": { "type": "string" } } }
        }
    }])
}

#[test]
fn responses_wire_streams_text_and_function_call_with_reasoning_and_tools() {
    let sse = [
        event(json!({ "type": "response.created", "response": { "id": "resp_1" } })),
        event(
            json!({ "type": "response.output_item.added", "output_index": 0,
            "item": { "type": "reasoning", "id": "rs_1" } }),
        ),
        event(
            json!({ "type": "response.output_text.delta", "output_index": 1, "delta": "Saving" }),
        ),
        event(
            json!({ "type": "response.output_item.added", "output_index": 2,
            "item": { "type": "function_call", "id": "fc_1", "call_id": "call_1",
                      "name": "memory_write", "arguments": "" } }),
        ),
        event(
            json!({ "type": "response.function_call_arguments.delta", "output_index": 2,
            "item_id": "fc_1", "delta": "{\"content\":\"x\"}" }),
        ),
        event(json!({ "type": "response.completed", "response": { "id": "resp_1" } })),
    ]
    .concat();
    let mock = spawn_mock(sse);
    let messages = vec![
        ChatCompletionMessage::system_user("system", "you are morgan"),
        ChatCompletionMessage::system_user("user", "hi"),
    ];
    let mut streamed = Vec::new();
    let result = provider(&mock.base_url).complete_turn_streaming(
        TEST_KEY,
        &messages,
        &krewos_runtime::openai_compat::ToolOffer::Auto(memory_write_tool()),
        |piece| streamed.push(piece.to_string()),
    );
    let bodies = mock.stop();

    let result = result.expect("responses turn");
    assert_eq!(streamed, vec!["Saving"]);
    assert_eq!(
        result.tool_calls,
        vec![OpenAiCompatToolCall {
            call_id: "call_1".into(),
            tool_name: "memory_write".into(),
            arguments_json: "{\"content\":\"x\"}".into(),
        }]
    );

    assert_eq!(bodies.len(), 1);
    let body = &bodies[0];
    assert_eq!(body["model"], "gpt-6.1-sol");
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["tools"][0]["name"], "memory_write");
    assert_eq!(body["input"][1], json!({ "role": "user", "content": "hi" }));
    assert!(body.get("messages").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn responses_wire_failed_event_is_upstream_failure() {
    let sse = event(json!({ "type": "response.failed",
        "response": { "error": { "code": "server_error", "message": "model overloaded" } } }));
    let mock = spawn_mock(sse);
    let no_retry_provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gpt-6.1-sol")
            .with_wire_api(WireApi::Responses)
            .with_max_retries(0),
    );
    let result = no_retry_provider.complete_one_turn(
        TEST_KEY,
        &[ChatCompletionMessage::system_user("user", "hi")],
    );
    mock.stop();
    match result {
        Err(OpenAiCompatError::UpstreamFailed { detail, .. }) => {
            assert!(detail.contains("model overloaded"), "detail: {detail}");
            assert!(!detail.contains(TEST_KEY));
        }
        other => panic!("unexpected: {other:?}"),
    }
}
