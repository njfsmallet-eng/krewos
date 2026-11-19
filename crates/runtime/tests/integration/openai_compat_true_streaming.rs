//! True token streaming: `message.delta` reaches the bus while the provider is still sending.
//!
//! The mock provider streams a scripted SSE body chunk by chunk (`Body::from_stream`) and can
//! pause mid-body until the test releases it, so "delta seen before the upstream finished" is
//! observable rather than inferred.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use futures::{Stream, StreamExt};
use http_body_util::BodyExt;
use krewos_events::{AgentState, MessageDelta, RuntimeEvent};
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    ByokCredentials, PROVIDER_UPSTREAM_FAILED_DETAIL, RuntimeApiState, RuntimeEventBus,
    SEND_DM_TO_USER_TOOL_NAME, group_turn_post_helpers::post_group_turn_and_flush,
    store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};
use tower::ServiceExt;

const TEST_BYOK_SECRET: &str = "krewos-true-streaming-byok-not-real";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const EVENT_WAIT: Duration = Duration::from_secs(3);

/// One step of a scripted provider response body.
#[derive(Clone)]
enum Step {
    Line(String),
    /// Pause the body until the test calls [`StreamingMock::release`].
    WaitForRelease,
    /// Abort the body mid-stream (connection reset from the client's point of view).
    Fail,
}

fn content(text: &str) -> Step {
    Step::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "content": text } }] })
    ))
}

fn done() -> Step {
    Step::Line("data: [DONE]\n\n".into())
}

fn send_dm_call(message: &str) -> Step {
    Step::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "tool_calls": [{
            "index": 0,
            "id": "call-stream-dm",
            "function": {
                "name": SEND_DM_TO_USER_TOOL_NAME,
                "arguments": json!({ "message": message }).to_string()
            }
        }] } }] })
    ))
}

#[derive(Clone)]
struct MockState {
    scripts: Arc<Mutex<VecDeque<Vec<Step>>>>,
    release: Arc<Notify>,
}

struct StreamingMock {
    base_url: String,
    release: Arc<Notify>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

impl StreamingMock {
    fn release(&self) {
        self.release.notify_one();
    }

    fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.server.join();
    }
}

/// One script per provider request, in call order; an exhausted queue answers an empty stream.
async fn scripted_chat_completions(
    State(state): State<MockState>,
    _body: axum::Json<Value>,
) -> impl IntoResponse {
    let steps: VecDeque<Step> = state
        .scripts
        .lock()
        .expect("scripts")
        .pop_front()
        .unwrap_or_else(|| vec![done()])
        .into();
    let body = futures::stream::unfold((steps, state.release), |(mut steps, release)| async move {
        loop {
            match steps.pop_front()? {
                Step::WaitForRelease => release.notified().await,
                Step::Line(line) => return Some((Ok::<_, std::io::Error>(line), (steps, release))),
                Step::Fail => {
                    return Some((
                        Err(std::io::Error::other("mock mid-stream reset")),
                        (steps, release),
                    ));
                }
            }
        }
    });
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(body),
    )
}

fn spawn_streaming_mock(scripts: Vec<Vec<Step>>) -> StreamingMock {
    let release = Arc::new(Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(scripted_chat_completions))
        .with_state(MockState {
            scripts: Arc::new(Mutex::new(scripts.into())),
            release: Arc::clone(&release),
        });
    let (shutdown, shutdown_rx) = oneshot::channel();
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
                eprintln!("streaming mock llm: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    StreamingMock {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        release,
        shutdown,
        server,
    }
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-true-streaming-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn openai_state(path: &PathBuf, mock: &StreamingMock) -> RuntimeApiState {
    let store = SqliteStore::open(path).expect("open store");
    store.migrate().expect("migrate");
    RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        &mock.base_url,
        TEST_LLM_MODEL,
        store,
    )
}

async fn post_dm(app: &Router, agent_id: &str, message: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "agent_id": agent_id, "message": message }).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, serde_json::from_slice(&bytes).expect("json body"))
}

async fn next_delta(events: &mut (impl Stream<Item = RuntimeEvent> + Unpin)) -> MessageDelta {
    tokio::time::timeout(EVENT_WAIT, async {
        while let Some(event) = events.next().await {
            if let RuntimeEvent::MessageDelta(delta) = event {
                return Some(delta);
            }
        }
        None
    })
    .await
    .expect("a message.delta within the wait budget")
    .expect("bus open")
}

async fn drain(events: &mut (impl Stream<Item = RuntimeEvent> + Unpin)) -> Vec<RuntimeEvent> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), events.next()).await
    {
        seen.push(event);
    }
    seen
}

fn deltas(events: &[RuntimeEvent]) -> Vec<&MessageDelta> {
    events
        .iter()
        .filter_map(|event| match event {
            RuntimeEvent::MessageDelta(delta) => Some(delta),
            _ => None,
        })
        .collect()
}

fn dm_rows(path: &PathBuf, agent_id: &str) -> Vec<(MessageRole, String, String)> {
    let store = SqliteStore::open(path).expect("reopen");
    let thread = store
        .list_threads_for_agent(agent_id)
        .expect("threads")
        .into_iter()
        .next()
        .expect("dm thread");
    store
        .list_messages_for_thread(&thread.id)
        .expect("rows")
        .into_iter()
        .map(|m| (m.role, m.id, m.body))
        .collect()
}

#[tokio::test]
async fn dm_delta_reaches_the_bus_while_the_provider_is_still_streaming() {
    let mock = spawn_streaming_mock(vec![vec![
        content("Hel"),
        Step::WaitForRelease,
        content("lo"),
        done(),
    ]]);
    let path = temp_db_path("dm-live");
    let state = openai_state(&path, &mock);
    let agent = state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("store lock")
        .create_agent("Nova")
        .expect("agent");
    let app = store_api_test_router(state.clone());
    let mut events = Box::pin(state.event_bus().subscribe());

    let turn = tokio::spawn({
        let (app, agent_id) = (app.clone(), agent.id.clone());
        async move { post_dm(&app, &agent_id, "hi").await }
    });
    let first = next_delta(&mut events).await;
    assert_eq!(first.delta, "Hel");
    assert!(
        !turn.is_finished(),
        "the provider is paused mid-body, so the turn cannot have completed"
    );

    mock.release();
    let (status, _) = turn.await.expect("turn task");
    assert_eq!(status, StatusCode::OK);
    let second = next_delta(&mut events).await;
    assert_eq!(second.delta, "lo");
    assert_eq!(second.message_id, first.message_id);

    let rows = dm_rows(&path, &agent.id);
    let assistant = rows
        .iter()
        .find(|(role, _, _)| *role == MessageRole::Assistant)
        .expect("assistant row");
    assert_eq!(
        assistant.2, "Hello",
        "the persisted reply is the whole stream"
    );
    mock.stop();
}

#[tokio::test]
async fn group_reply_streams_without_the_speakers_own_name_label() {
    let mock = spawn_streaming_mock(vec![vec![
        content("Ja"),
        content("ck: Hel"),
        Step::WaitForRelease,
        content("lo"),
        done(),
    ]]);
    let path = temp_db_path("group-live");
    let state = openai_state(&path, &mock);
    let (jack, canal) = {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("store lock");
        let jack = store.create_agent("Jack").expect("jack");
        let beta = store.create_agent("Beta").expect("beta");
        let (canal, _) = store
            .create_group_thread(&[jack.id.clone(), beta.id.clone()])
            .expect("canal");
        (jack.id, canal.id)
    };
    let app = store_api_test_router(state.clone());
    let mut events = Box::pin(state.event_bus().subscribe());

    let turn = tokio::spawn({
        let (app, state, canal) = (app.clone(), state.clone(), canal.clone());
        async move {
            post_group_turn_and_flush(
                &app,
                &state,
                json!({ "thread_id": canal, "message": "@Jack say hello" }),
            )
            .await
        }
    });
    let first = next_delta(&mut events).await;
    assert_eq!(
        first.delta, "Hel",
        "the own `Jack:` label never reaches the wire"
    );
    assert_eq!(first.conversation_id, jack);
    assert_eq!(first.thread_id.as_deref(), Some(canal.as_str()));

    mock.release();
    let (status, _) = turn.await.expect("turn task");
    assert_eq!(status, StatusCode::ACCEPTED);
    let rest = drain(&mut events).await;
    let streamed: String = std::iter::once(&first)
        .chain(deltas(&rest))
        .filter(|d| d.message_id == first.message_id)
        .map(|d| d.delta.as_str())
        .collect();
    assert_eq!(streamed, "Hello");

    let rows = SqliteStore::open(&path)
        .expect("reopen")
        .list_messages_for_thread(&canal)
        .expect("canal rows");
    let posted: Vec<_> = rows
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(posted.len(), 1, "silent continuation wakes post nothing");
    assert_eq!(posted[0].body, "Hello");
    assert_eq!(
        posted[0].id, first.message_id,
        "the live draft and the persisted row share one message id"
    );
    mock.stop();
}

#[tokio::test]
async fn mid_stream_failure_is_failed_upstream_and_persists_no_reply() {
    let mock = spawn_streaming_mock(vec![vec![
        content("partial"),
        Step::WaitForRelease,
        Step::Fail,
    ]]);
    let path = temp_db_path("mid-stream-failure");
    let state = openai_state(&path, &mock);
    let agent = state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("store lock")
        .create_agent("Rook")
        .expect("agent");
    let app = store_api_test_router(state.clone());
    let mut events = Box::pin(state.event_bus().subscribe());

    let turn = tokio::spawn({
        let (app, agent_id) = (app.clone(), agent.id.clone());
        async move { post_dm(&app, &agent_id, "talk").await }
    });
    let first = next_delta(&mut events).await;
    assert_eq!(
        first.delta, "partial",
        "streamed text is optimistic: it is on the wire before the failure"
    );
    mock.release();
    let (status, body) = turn.await.expect("turn task");
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("upstream_failed")
    );

    let seen = drain(&mut events).await;
    assert!(
        deltas(&seen).is_empty(),
        "nothing streams after the failure: {seen:?}"
    );
    assert!(
        seen.iter().any(|e| matches!(
            e,
            RuntimeEvent::AgentStatus(status)
                if status.state == AgentState::Error
                    && status.detail == PROVIDER_UPSTREAM_FAILED_DETAIL
                    && status.agent_id.as_deref() == Some(agent.id.as_str())
        )),
        "the failure is published scoped to the agent: {seen:?}"
    );
    let rows = dm_rows(&path, &agent.id);
    assert_eq!(rows.len(), 1, "only the user row survives: {rows:?}");
    assert_eq!(rows[0].0, MessageRole::User);
    mock.stop();
}

/// The final pass streams after the tool ran; only that pass is persisted. A preamble the model
/// streams alongside a tool call stays optimistic and is reconciled by the stored transcript.
#[test]
fn tool_loop_final_pass_streams_after_tool_end_and_alone_is_persisted() {
    let path = temp_db_path("tool-loop");
    let data_dir = path.with_file_name("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");
    let guard = krewos_runtime::scoped_data_dir_env_for_test(&data_dir);

    let mock = spawn_streaming_mock(vec![
        vec![content("Noting. "), send_dm_call("I will DM you"), done()],
        vec![content("Noted"), content("!"), done()],
    ]);
    let state = openai_state(&path, &mock);
    let (iris, canal) = {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("store lock");
        let iris = store.create_agent("Iris").expect("iris");
        let beta = store.create_agent("Beta").expect("beta");
        let (canal, _) = store
            .create_group_thread(&[iris.id.clone(), beta.id.clone()])
            .expect("canal");
        (iris.id, canal.id)
    };
    let app = store_api_test_router(state.clone());

    let rt = tokio::runtime::Runtime::new().expect("rt");
    let seen = rt.block_on(async {
        let mut events = Box::pin(state.event_bus().subscribe());
        let (status, _) = post_group_turn_and_flush(
            &app,
            &state,
            json!({ "thread_id": canal, "message": "@Iris ping me privately" }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        drain(&mut events).await
    });

    let tool_end = seen
        .iter()
        .position(|e| matches!(e, RuntimeEvent::ToolEnd(_)))
        .expect("send_dm_to_user tool.end");
    let final_pass: String = seen[tool_end..]
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::MessageDelta(d) if d.conversation_id == iris => Some(d.delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(final_pass, "Noted!");
    let rows = SqliteStore::open(&path)
        .expect("reopen")
        .list_messages_for_thread(&canal)
        .expect("canal rows");
    let posted: Vec<_> = rows
        .iter()
        .filter(|m| m.role == MessageRole::Assistant && m.agent_id.as_deref() == Some(&iris))
        .collect();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].body, "Noted!", "only the final pass is persisted");

    mock.stop();
    drop(guard);
    let _ = std::fs::remove_dir_all(&data_dir);
}
