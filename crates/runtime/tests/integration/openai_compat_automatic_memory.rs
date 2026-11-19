//! Automatic memory over the OpenAI-compatible wire: a DM turn offers no memory tool; the dream
//! (dedicated model, forced `apply_memory_ops`) turns the conversation into a pinned fact that
//! the next turn receives as `Agent memory`.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::group_turn_post_helpers::post_turn_json;
use krewos_runtime::ids::AgentId;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    AGENT_MEMORY_SYSTEM_PREFIX, ByokCredentials, DREAM_OPS_TOOL_NAME, OpenAiCompatConfig,
    RuntimeApiState, RuntimeEventBus, agent_memory_file_path, dream_worker_drain_once_blocking,
    scoped_data_dir_env_for_test, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const TEST_BYOK_SECRET: &str = "krewos-automatic-memory-byok-not-real";
const TURN_MODEL: &str = "krewos-fixture-turn-model";
const DREAM_MODEL: &str = "krewos-fixture-dream-model";
const FACT: &str = "The user's first name is Nicolas";

struct MockHandle {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn sse(chunks: &[Value]) -> String {
    let mut body: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    body
}

/// Dream requests (forced `apply_memory_ops`) get one ops call; turn requests get a text reply.
async fn mock_chat_completions(
    State(bodies): State<Arc<Mutex<Vec<Value>>>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let is_dream = body.get("tool_choice").and_then(Value::as_str) == Some("required")
        && body
            .pointer("/tools/0/function/name")
            .and_then(Value::as_str)
            == Some(DREAM_OPS_TOOL_NAME);
    bodies.lock().expect("bodies").push(body);
    let chunks = if is_dream {
        let ops = json!({ "ops": [{ "op": "add", "text": FACT, "source": "s1", "pinned": true }] });
        vec![json!({ "choices": [{ "delta": { "tool_calls": [{
            "index": 0,
            "id": "call-dream-1",
            "function": { "name": DREAM_OPS_TOOL_NAME, "arguments": ops.to_string() }
        }] } }] })]
    } else {
        vec![json!({ "choices": [{ "delta": { "content": "Nice to meet you!" } }] })]
    };
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse(&chunks),
    )
}

fn spawn_mock() -> MockHandle {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(Arc::clone(&bodies));
    let (shutdown, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                eprintln!("mock llm: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        bodies,
        shutdown,
        server,
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-automatic-memory-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn system_contents(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn a_dm_is_remembered_by_the_dream_and_recalled_on_the_next_turn() {
    let dir = temp_dir("e2e");
    let _guard = scoped_data_dir_env_for_test(&dir);
    let mock = spawn_mock();
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent_id = store.create_agent("Mem Agent").expect("agent").id;
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        &mock.base_url,
        TURN_MODEL,
        store,
    )
    .with_dream_openai_compat_config(OpenAiCompatConfig::new(&mock.base_url, DREAM_MODEL));
    let app = store_api_test_router(state.clone());
    let rt = tokio::runtime::Runtime::new().expect("rt");

    let (status, _) = rt.block_on(post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "Remember that my name is Nicolas" }),
    ));
    assert_eq!(status, StatusCode::OK);
    let turn = mock.bodies.lock().expect("bodies")[0].clone();
    assert_eq!(turn["model"], TURN_MODEL);
    assert!(turn.get("tools").is_none(), "no memory tool on the turn");

    dream_worker_drain_once_blocking(&state);
    let dream = mock.bodies.lock().expect("bodies")[1].clone();
    assert_eq!(
        dream["model"], DREAM_MODEL,
        "dreams use the dedicated model"
    );
    assert_eq!(dream["tool_choice"], "required");
    assert_eq!(dream["tools"][0]["function"]["name"], DREAM_OPS_TOOL_NAME);
    let dream_prompt = dream["messages"][1]["content"]
        .as_str()
        .expect("dream prompt");
    assert!(dream_prompt.contains("User: Remember that my name is Nicolas"));
    assert!(dream_prompt.contains("You: Nice to meet you!"));

    let agent = AgentId::parse(&agent_id).expect("id");
    let facts = state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .list_all_memory_facts(&agent)
        .expect("facts");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].text.as_str(), FACT);
    assert!(facts[0].pinned, "explicit request is pinned");
    let exported = std::fs::read_to_string(agent_memory_file_path(&agent_id)).expect("export");
    assert_eq!(exported, FACT);

    let (status, _) = rt.block_on(post_turn_json(
        &app,
        json!({ "agent_id": agent_id, "message": "What is my name?" }),
    ));
    assert_eq!(status, StatusCode::OK);
    let recall = mock.bodies.lock().expect("bodies")[2].clone();
    assert!(
        system_contents(&recall)
            .iter()
            .any(|c| c.contains(&format!("{AGENT_MEMORY_SYSTEM_PREFIX}{FACT}"))),
        "the next turn receives the fact as Agent memory"
    );

    let _ = mock.shutdown.send(());
    let _ = mock.server.join();
    let _ = std::fs::remove_dir_all(&dir);
}
