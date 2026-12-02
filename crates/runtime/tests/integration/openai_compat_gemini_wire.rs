//! `KREWOS_LLM_WIRE_API=gemini`: the provider speaks native Google Gemini REST SSE
//! (`POST /v1beta/models/{model}:streamGenerateContent?alt=sse`) end to end.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::openai_compat::ToolOffer;
use krewos_runtime::{
    ByokCredentials, ChatCompletionMessage, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest,
    OpenAiCompatConfig, OpenAiCompatError, OpenAiCompatProvider, OpenAiCompatToolCall,
    ReasoningEffort, RuntimeApiState, RuntimeEventBus, WireApi, run_one_turn,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const TEST_KEY: &str = "krewos-gemini-wire-test-key";

#[derive(Clone, Debug)]
struct RecordedRequest {
    model_action: String,
    alt: Option<String>,
    goog_api_key: Option<String>,
    authorization: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct MockState {
    sse_queue: Arc<Mutex<VecDeque<String>>>,
    seen: Arc<Mutex<Vec<RecordedRequest>>>,
}

#[derive(serde::Deserialize, Default)]
struct StreamQuery {
    alt: Option<String>,
}

async fn mock_gemini_stream(
    State(state): State<MockState>,
    Path(model_action): Path<String>,
    Query(query): Query<StreamQuery>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let goog_api_key = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let authorization = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    state.seen.lock().expect("seen").push(RecordedRequest {
        model_action,
        alt: query.alt,
        goog_api_key,
        authorization,
        body,
    });
    let sse = state
        .sse_queue
        .lock()
        .expect("queue")
        .pop_front()
        .unwrap_or_default();
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse,
    )
        .into_response()
}

async fn wrong_endpoint() -> axum::response::Response {
    (StatusCode::NOT_FOUND, "wrong endpoint").into_response()
}

struct MockHandle {
    base_url: String,
    seen: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: oneshot::Sender<()>,
    server: std::thread::JoinHandle<()>,
}

fn spawn_mock(sse_responses: Vec<String>) -> MockHandle {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sse_queue = Arc::new(Mutex::new(VecDeque::from(sse_responses)));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gemini");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1beta/models/:model_action", post(mock_gemini_stream))
        .route("/v1beta/chat/completions", post(wrong_endpoint))
        .route("/v1beta/responses", post(wrong_endpoint))
        .with_state(MockState {
            sse_queue,
            seen: Arc::clone(&seen),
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
                eprintln!("mock gemini server error: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1beta"),
        seen,
        shutdown: shutdown_tx,
        server,
    }
}

impl MockHandle {
    fn stop(self) -> Vec<RecordedRequest> {
        let _ = self.shutdown.send(());
        let _ = self.server.join();
        self.seen.lock().expect("seen").clone()
    }
}

fn sse_chunk(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn memory_write_tool() -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": "memory_write",
            "description": "Save a fact",
            "parameters": {
                "type": "object",
                "properties": { "content": { "type": "string" } },
                "required": ["content"],
                "additionalProperties": false
            }
        }
    }])
}

#[test]
fn gemini_wire_streams_text_and_function_call_with_x_goog_api_key_and_thinking() {
    let sse = [
        sse_chunk(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Internal thought", "thought": true }]
                }
            }]
        })),
        sse_chunk(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Saving" }]
                }
            }]
        })),
        sse_chunk(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "id": "call_1",
                            "name": "memory_write",
                            "args": { "content": "x" }
                        },
                        "thoughtSignature": "sig_round_1"
                    }]
                },
                "finishReason": "STOP"
            }]
        })),
    ]
    .concat();
    let mock = spawn_mock(vec![sse]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "models/gemini-3-pro-preview")
            .with_reasoning_effort(ReasoningEffort::new("medium").expect("effort"))
            .with_wire_api(WireApi::Gemini),
    );
    let messages = vec![
        ChatCompletionMessage::system_user("system", "you are morgan"),
        ChatCompletionMessage::system_user("user", "hi"),
    ];
    let mut streamed = Vec::new();
    let result = provider.complete_turn_streaming(
        TEST_KEY,
        &messages,
        &ToolOffer::Auto(memory_write_tool()),
        |piece| streamed.push(piece.to_string()),
    );
    let seen = mock.stop();

    let result = result.expect("gemini turn");
    assert_eq!(
        streamed,
        vec!["Saving"],
        "thought parts must not be streamed to user output"
    );
    assert_eq!(
        result.tool_calls,
        vec![OpenAiCompatToolCall {
            call_id: "call_1".into(),
            tool_name: "memory_write".into(),
            arguments_json: "{\"content\":\"x\"}".into(),
        }]
    );
    assert_eq!(
        result
            .tool_thought_signatures
            .get("call_1")
            .map(String::as_str),
        Some("sig_round_1")
    );

    assert_eq!(seen.len(), 1);
    let req = &seen[0];
    assert_eq!(
        req.model_action,
        "gemini-3-pro-preview:streamGenerateContent"
    );
    assert_eq!(req.alt.as_deref(), Some("sse"));
    assert_eq!(req.goog_api_key.as_deref(), Some(TEST_KEY));
    assert!(
        req.authorization.is_none(),
        "Gemini wire uses x-goog-api-key, not Authorization Bearer"
    );
    assert_eq!(
        req.body["systemInstruction"],
        json!({ "parts": [{ "text": "you are morgan" }] })
    );
    assert_eq!(
        req.body["contents"],
        json!([{ "role": "user", "parts": [{ "text": "hi" }] }])
    );
    assert_eq!(
        req.body["generationConfig"]["thinkingConfig"],
        json!({ "thinkingLevel": "MEDIUM" })
    );
    assert_eq!(
        req.body["toolConfig"]["functionCallingConfig"],
        json!({ "mode": "AUTO" })
    );
    let decl = &req.body["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["name"], "memory_write");
    assert!(
        decl["parameters"].get("additionalProperties").is_none(),
        "additionalProperties must be stripped for Gemini FunctionDeclaration schema"
    );
}

#[tokio::test]
async fn gemini_wire_preserves_thought_signature_across_agent_tool_loop() {
    let pass_1 = sse_chunk(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": "send_dm_to_user",
                        "args": { "message": "heads up" }
                    },
                    "thoughtSignature": "sig_must_echo_back"
                }]
            },
            "finishReason": "STOP"
        }]
    }));
    let pass_2 = sse_chunk(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{ "text": "All done." }]
            },
            "finishReason": "STOP"
        }]
    }));
    let mock = spawn_mock(vec![pass_1, pass_2]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-2.5-pro")
            .with_reasoning_effort(ReasoningEffort::new("low").expect("effort"))
            .with_wire_api(WireApi::Gemini),
    );
    let bus = RuntimeEventBus::new();
    let mut gateway = krewos_runtime::Gateway::default();
    let request = OneTurnRequest {
        conversation_id: "agent-1".into(),
        parent_message_id: "msg-user-1".into(),
        user_text: "notify me".into(),
        skill_instructions: None,
        compiled_chat_messages: vec![
            ChatCompletionMessage::system_user("system", "system prompt"),
            ChatCompletionMessage::system_user("user", "notify me"),
        ],
        byok: Some(ByokCredentials::new("gemini", TEST_KEY)),
        llm: OneTurnLlmBackend::OpenAiCompatible(provider),
        tool_gateway: None,
        offer_send_dm_to_user_tool: true,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: Some("thread-1".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: Default::default(),
        tool_time_budget_secs: Default::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
        test_seams: Default::default(),
    };

    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let seen = mock.stop();

    match outcome {
        OneTurnOutcome::Completed { assistant_text, .. } => {
            assert_eq!(assistant_text, "All done.");
        }
        other => panic!("expected Completed, got {other:?}"),
    }

    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].body["generationConfig"]["thinkingConfig"],
        json!({ "thinkingBudget": 1024 })
    );
    let second_contents = seen[1].body["contents"].as_array().expect("contents");
    assert_eq!(second_contents.len(), 3);
    assert_eq!(second_contents[1]["role"], "model");
    assert_eq!(
        second_contents[1]["parts"][0]["functionCall"]["name"],
        "send_dm_to_user"
    );
    assert_eq!(
        second_contents[1]["parts"][0]["thoughtSignature"],
        "sig_must_echo_back"
    );
    assert_eq!(second_contents[2]["role"], "user");
    assert_eq!(
        second_contents[2]["parts"][0]["functionResponse"]["name"],
        "send_dm_to_user"
    );
    assert!(
        second_contents[2]["parts"][0]["functionResponse"]["response"].is_object(),
        "functionResponse.response must be a JSON object"
    );
}

#[test]
fn gemini_wire_error_event_is_upstream_failure_without_leaking_key() {
    let sse = sse_chunk(json!({
        "error": {
            "code": 503,
            "message": "The model is overloaded. Please try again later.",
            "status": "UNAVAILABLE"
        }
    }));
    let mock = spawn_mock(vec![sse]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-2.5-flash")
            .with_wire_api(WireApi::Gemini)
            .with_max_retries(0),
    );
    let result = provider.complete_one_turn(
        TEST_KEY,
        &[ChatCompletionMessage::system_user("user", "hi")],
    );
    mock.stop();
    match result {
        Err(OpenAiCompatError::UpstreamFailed { detail, .. }) => {
            assert!(detail.contains("model is overloaded"), "detail: {detail}");
            assert!(!detail.contains(TEST_KEY));
        }
        other => panic!("expected UpstreamFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn readiness_report_exposes_gemini_wire_api() {
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("gemini", TEST_KEY),
    )
    .with_openai_compat_config(
        OpenAiCompatConfig::new(
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-pro",
        )
        .with_wire_api(WireApi::Gemini),
    );
    let report = state.readiness_report().await;
    assert!(report.capabilities.llm.configured);
    assert_eq!(report.capabilities.llm.wire_api.as_deref(), Some("gemini"));
    assert_eq!(
        report.capabilities.llm.model.as_deref(),
        Some("gemini-2.5-pro")
    );
}

#[test]
fn gemini_wire_supports_dream_planner_forced_tool_call() {
    let sse = sse_chunk(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": "apply_memory_ops",
                        "args": {
                            "ops": [
                                { "op": "add", "text": "User prefers Gemini.", "source": "s1" }
                            ]
                        }
                    }
                }]
            },
            "finishReason": "STOP"
        }]
    }));
    let mock = spawn_mock(vec![sse]);
    let backend = OneTurnLlmBackend::OpenAiCompatible(OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-2.5-flash").with_wire_api(WireApi::Gemini),
    ));
    let byok = ByokCredentials::new("gemini", TEST_KEY);
    let snapshot = krewos_runtime::memory_ledger::MemorySnapshot::default();
    let pass = krewos_runtime::DreamPass {
        writable: krewos_runtime::memory_ledger::MemoryScope::Global,
        kind: krewos_runtime::DreamPassKind::Distill,
        sources: vec![krewos_runtime::DreamSource {
            kind: krewos_runtime::DreamSourceKind::Thread(
                krewos_runtime::ids::ThreadId::parse("thread-1").expect("thread id"),
            ),
            lines: vec![krewos_runtime::DreamLine {
                rowid: 1,
                text: "User: I prefer Gemini".into(),
            }],
        }],
    };
    let prompt = krewos_runtime::build_dream_prompt(&snapshot, &pass);
    let mut planner = krewos_runtime::llm_dream_planner(&backend, &byok);
    let reply = planner(&prompt).expect("dream reply");
    let seen = mock.stop();

    let ops = krewos_runtime::parse_dream_ops(reply.tool_arguments.as_deref(), &reply.text)
        .expect("parse dream ops");
    assert_eq!(ops.len(), 1);
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].body["toolConfig"]["functionCallingConfig"],
        json!({
            "mode": "ANY",
            "allowedFunctionNames": ["apply_memory_ops"]
        })
    );
}

#[test]
fn gemini_wire_keeps_system_instruction_prefix_intact_when_trailing_system_hints_appended() {
    let sse = sse_chunk(json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "Final synthesis" }] },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 1200,
            "cachedContentTokenCount": 1100,
            "candidatesTokenCount": 42,
            "thoughtsTokenCount": 18,
            "totalTokenCount": 1260
        }
    }));
    let mock = spawn_mock(vec![sse]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-2.5-pro").with_wire_api(WireApi::Gemini),
    );
    let messages = vec![
        ChatCompletionMessage::system_user("system", "static identity"),
        ChatCompletionMessage::system_user("system", "static tools hint"),
        ChatCompletionMessage::system_user("user", "User: hello"),
        ChatCompletionMessage::system_user("system", "Volatile wake addressing hint"),
        ChatCompletionMessage::assistant_with_tool_calls(
            "",
            vec![OpenAiCompatToolCall {
                call_id: "call_1".into(),
                tool_name: "memory_write".into(),
                arguments_json: "{\"content\":\"fact\"}".into(),
            }],
        ),
        ChatCompletionMessage::tool_result("call_1", "{\"ok\":true}"),
        ChatCompletionMessage::system_user("system", "Tool call budget reached for this turn."),
    ];
    let result = provider
        .complete_turn(
            TEST_KEY,
            &messages,
            &ToolOffer::Withheld(memory_write_tool()),
        )
        .expect("complete turn");
    let seen = mock.stop();

    assert_eq!(result.usage.prompt_tokens, Some(1200));
    assert_eq!(result.usage.cached_prompt_tokens, Some(1100));
    assert_eq!(result.usage.completion_tokens, Some(42));
    assert_eq!(result.usage.reasoning_tokens, Some(18));
    assert_eq!(result.usage.total_tokens, Some(1260));

    assert_eq!(seen.len(), 1);
    let body = &seen[0].body;
    assert_eq!(
        body["systemInstruction"],
        json!({
            "parts": [{ "text": "static identity\n\nstatic tools hint" }]
        }),
        "trailing system hints must never mutate systemInstruction prefix"
    );
    let contents = body["contents"].as_array().expect("contents array");
    assert_eq!(contents.len(), 3);
    assert_eq!(
        contents[0],
        json!({
            "role": "user",
            "parts": [
                { "text": "User: hello" },
                { "text": "Volatile wake addressing hint" }
            ]
        })
    );
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(
        contents[2],
        json!({
            "role": "user",
            "parts": [
                {
                    "functionResponse": {
                        "id": "call_1",
                        "name": "memory_write",
                        "response": { "ok": true }
                    }
                },
                { "text": "Tool call budget reached for this turn." }
            ]
        })
    );
}

#[test]
fn gemini_wire_attaches_trailing_thought_signature_chunk_to_preceding_tool_call() {
    let sse = [
        sse_chunk(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "id": "call_late_sig",
                            "name": "memory_write",
                            "args": { "content": "late" }
                        }
                    }]
                }
            }]
        })),
        sse_chunk(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "text": "",
                        "thought": true,
                        "thoughtSignature": "sig_arrived_in_final_chunk"
                    }]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 500,
                "cachedContentTokenCount": 400,
                "candidatesTokenCount": 20,
                "totalTokenCount": 520
            }
        })),
    ]
    .concat();
    let mock = spawn_mock(vec![sse]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-3-pro-preview")
            .with_wire_api(WireApi::Gemini),
    );
    let result = provider
        .complete_turn(
            TEST_KEY,
            &[ChatCompletionMessage::system_user("user", "save it")],
            &ToolOffer::Auto(memory_write_tool()),
        )
        .expect("complete turn");
    let _ = mock.stop();

    assert_eq!(
        result
            .tool_thought_signatures
            .get("call_late_sig")
            .map(String::as_str),
        Some("sig_arrived_in_final_chunk"),
        "thoughtSignature arriving in a chunk after functionCall must still be attached"
    );
    assert_eq!(result.usage.cached_prompt_tokens, Some(400));
}

#[tokio::test]
async fn gemini_wire_post_tool_malformed_function_call_recovers_on_retry_pass() {
    use krewos_runtime::mcp_transport::scripted_fixture_for_tests::connect_scripted_mcp_transport;
    use krewos_runtime::shared_mcp_tool_gateway;

    let client = Arc::new(connect_scripted_mcp_transport(
        30_000,
        Duration::from_secs(10),
    ));

    let pass_0 = sse_chunk(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "call_aws_1",
                        "name": "fixture_echo",
                        "args": { "message": "vpc-ad020ac6 inspected" }
                    },
                    "thoughtSignature": "sig_step_0"
                }]
            },
            "finishReason": "STOP"
        }]
    }));
    let pass_1_malformed = sse_chunk(json!({
        "candidates": [{
            "finishReason": "MALFORMED_FUNCTION_CALL"
        }]
    }));
    let pass_2_recovered = sse_chunk(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{ "text": "Recovered synthesis from VPC vpc-ad020ac6." }]
            },
            "finishReason": "STOP"
        }]
    }));

    let mock = spawn_mock(vec![pass_0, pass_1_malformed, pass_2_recovered]);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new(&mock.base_url, "gemini-2.5-pro").with_wire_api(WireApi::Gemini),
    );
    let bus = RuntimeEventBus::new();
    let mut gateway = krewos_runtime::Gateway::default();
    let request = OneTurnRequest {
        conversation_id: "jamie".into(),
        parent_message_id: "msg-user-1".into(),
        user_text: "inspect AWS".into(),
        skill_instructions: None,
        compiled_chat_messages: vec![
            ChatCompletionMessage::system_user("system", "system prompt"),
            ChatCompletionMessage::system_user("user", "inspect AWS"),
        ],
        byok: Some(ByokCredentials::new("gemini", TEST_KEY)),
        llm: OneTurnLlmBackend::OpenAiCompatible(provider),
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: true,
        dm_persist_store: None,
        group_canal_thread_id: Some("thread-53".into()),
        thread_id: Some("thread-53".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: Default::default(),
        tool_time_budget_secs: Default::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
        test_seams: Default::default(),
    };

    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let seen = mock.stop();

    match outcome {
        OneTurnOutcome::Completed { assistant_text, .. } => {
            assert_eq!(assistant_text, "Recovered synthesis from VPC vpc-ad020ac6.");
        }
        other => panic!("expected recovered Completed outcome, got {other:?}"),
    }
    assert_eq!(
        seen.len(),
        3,
        "step 0 tool call + step 1 MALFORMED_FUNCTION_CALL + 1 recovery pass"
    );
}
