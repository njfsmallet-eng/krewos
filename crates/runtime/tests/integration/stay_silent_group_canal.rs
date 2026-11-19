//! Group canal `stay_silent` tool: orchestration, gateway, and safety-net behavior.

use axum::{Router, http::StatusCode};
use futures::StreamExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    Gateway, GatewayOutcome, RuntimeApiState, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME,
    STAY_SILENT_NOT_OFFERED_TOOL_RESULT, STAY_SILENT_TOOL_NAME, ToolCallRequest, ToolDecision,
    WakesPerMemberMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
        run_one_turn,
    },
    group_turn_post_helpers::post_group_turn_and_flush,
    ingress_agent_tools_openai_wire, store_api_test_router,
};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-stay-silent-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn stay_silent_tool(call_id: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: STAY_SILENT_TOOL_NAME.into(),
        arguments: json!({ "reason": "nothing new" }),
    }
}

fn stay_silent_option(call_id: &str) -> Option<ToolCallRequest> {
    Some(stay_silent_tool(call_id))
}

struct Fixture {
    app: axum::Router,
    state: RuntimeApiState,
    path: PathBuf,
    canal_id: String,
}

fn fixture(
    label: &str,
    names: &[&str],
    script: impl FnOnce(&[String]) -> Vec<(String, Option<ToolCallRequest>)>,
) -> Fixture {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    let ids: Vec<String> = names
        .iter()
        .map(|name| store.create_agent(name).expect("agent").id)
        .collect();
    let (thread, _) = store.create_group_thread(&ids).expect("group");
    let (replies, tools): (Vec<String>, Vec<Option<ToolCallRequest>>) =
        script(&ids).into_iter().unzip();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tools)
    .with_ingress_stub_prompt_capture();
    Fixture {
        app: store_api_test_router(state.clone()),
        state,
        path,
        canal_id: thread.id,
    }
}

impl Fixture {
    async fn post(&self, message: &str) {
        let (status, _) = post_group_turn_and_flush(
            &self.app,
            &self.state,
            json!({ "thread_id": self.canal_id, "message": message }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    fn audit(&self) -> SqliteStore {
        SqliteStore::open(&self.path).expect("reopen")
    }

    fn assistant_bodies(&self) -> Vec<String> {
        self.audit()
            .list_messages_for_thread(&self.canal_id)
            .expect("messages")
            .into_iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .map(|m| m.body)
            .collect()
    }

    fn stub_calls(&self) -> usize {
        self.state
            .ingress_stub_sequential_provider()
            .expect("stub")
            .captured_prompts()
            .len()
    }
}

#[tokio::test]
async fn four_members_intro_then_stay_silent_ends_turn_under_wake_cap() {
    let fx = fixture("four-intro", &["A", "B", "C", "D"], |ids| {
        let mut script = Vec::new();
        for id in ids {
            script.push((format!("Hello from {id}"), None));
        }
        for _ in 0..24 {
            script.push((String::new(), stay_silent_option("silent-cont")));
        }
        script
    });
    fx.post("Introduce yourselves").await;
    let bodies = fx.assistant_bodies();
    assert_eq!(
        bodies.len(),
        4,
        "one intro per member, no parasite rows: {bodies:?}"
    );
    let cap = 4 * WakesPerMemberMax::DEFAULT.get();
    assert!(
        fx.stub_calls() < cap,
        "turn must finish before wake cap ({cap}), got {}",
        fx.stub_calls()
    );
}

#[tokio::test]
async fn text_plus_stay_silent_in_same_stub_response_posts_nothing() {
    let fx = fixture("text-plus-silent", &["A", "B"], |_ids| {
        vec![(
            "would-have-been-posted".into(),
            stay_silent_option("silent-1"),
        )]
    });
    fx.post("Say something").await;
    assert!(
        fx.assistant_bodies().is_empty(),
        "stay_silent must discard assistant text in the same completion"
    );
}

#[tokio::test]
async fn exact_duplicate_assistant_line_in_same_turn_is_not_stored() {
    let fx = fixture("dup-line", &["A", "B", "C"], |_ids| {
        vec![
            ("Same line".into(), None),
            ("other".into(), None),
            (String::new(), None),
            ("Same line".into(), None),
            (String::new(), stay_silent_option("s1")),
            (String::new(), stay_silent_option("s2")),
            (String::new(), stay_silent_option("s3")),
        ]
    });
    fx.post("Go").await;
    let bodies = fx.assistant_bodies();
    assert_eq!(
        bodies,
        vec!["Same line".to_string(), "other".to_string()],
        "second identical post from same agent must count as silence"
    );
}

#[tokio::test]
async fn dm_turn_does_not_offer_stay_silent_tool() {
    let tools = ingress_agent_tools_openai_wire(false, false, false, false);
    assert!(tools.is_none());
    let with_group_tools =
        ingress_agent_tools_openai_wire(false, true, true, false).expect("tools");
    let names: Vec<String> = with_group_tools
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&STAY_SILENT_TOOL_NAME.to_string()));
    assert!(!names.contains(&"send_dm_to_user".to_string()));
}

#[tokio::test]
async fn stay_silent_and_send_to_agent_same_response_skips_all_tools_and_stays_silent() {
    let path = temp_db_path("silent-after-pm");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("A").expect("a");
    let b = store.create_agent("B").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let store_arc = std::sync::Arc::new(std::sync::Mutex::new(store));
    let sqlite_service = krewos_runtime::SqliteService::start(
        store_arc.clone(),
        krewos_runtime::QueueCapacity::default(),
    )
    .expect("sqlite service");
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![
            stay_silent_tool("s1"),
            ToolCallRequest {
                call_id: "pm-1".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "B",
                    "message": "secret",
                    "priority": true
                }),
            },
        ]],
    );
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let request = OneTurnRequest {
        conversation_id: a.id.clone(),
        parent_message_id: "parent".into(),
        user_text: "x".into(),
        skill_instructions: None,
        compiled_chat_messages: vec![ChatCompletionMessage::system_user("user", "x")],
        byok: Some(ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: true,
        offer_stay_silent_tool: true,
        dm_persist_store: Some(sqlite_service),
        group_canal_thread_id: Some(thread.id.clone()),
        thread_id: Some(thread.id.clone()),
        group_canal_reply_sanitize: Some("A".into()),
        assistant_message_id: Some("msg-1".into()),
        assistant_message_created_at: None,
        tool_loop_max: krewos_runtime::TurnLimits::default().tool_loop_max,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
    };
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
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
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed { assistant_text, .. } if assistant_text.is_empty()
    ));
    let inbox = store_arc
        .lock()
        .expect("lock")
        .list_peer_inbox_for_recipient(&thread.id, &b.id)
        .expect("inbox");
    assert_eq!(
        inbox.len(),
        0,
        "stay_silent in the batch must skip send_to_agent (and every other tool)"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStart(_))),
        "stay_silent batch must not emit tool.start"
    );
    assert!(
        !events.iter().any(|e| matches!(e, RuntimeEvent::ToolEnd(_))),
        "stay_silent batch must not emit tool.end"
    );
    let bodies = SqliteStore::open(&path)
        .expect("reopen")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .count();
    assert_eq!(bodies, 0, "stay_silent wake must not persist canal text");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::AgentStatus(s) if s.state == AgentState::Idle)),
        "wake must end idle"
    );
}

#[tokio::test]
async fn dm_stay_silent_call_when_not_offered_returns_error_and_keeps_reply() {
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec!["".into(), "Here is the real answer.".into()],
        vec![stay_silent_option("s1"), None],
    )
    .with_prompt_capture();
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request = OneTurnRequest {
        conversation_id: "agent-dm".into(),
        parent_message_id: "parent".into(),
        user_text: "x".into(),
        skill_instructions: None,
        compiled_chat_messages: vec![ChatCompletionMessage::system_user("user", "x")],
        byok: Some(ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(stub.clone()),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: true,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: None,
        group_canal_reply_sanitize: None,
        assistant_message_id: Some("msg-dm".into()),
        assistant_message_created_at: None,
        tool_loop_max: krewos_runtime::TurnLimits::default().tool_loop_max,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
    };
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(
        matches!(
            &outcome,
            OneTurnOutcome::Completed { assistant_text, .. } if assistant_text == "Here is the real answer."
        ),
        "a stay_silent call that was not offered must not empty the DM reply: {outcome:?}"
    );
    let prompts = stub.captured_prompts();
    let second = prompts.get(1).expect("model must get a second pass");
    assert!(
        second.iter().any(|m| m.role == "tool"
            && m.tool_call_id.as_deref() == Some("s1")
            && m.content == STAY_SILENT_NOT_OFFERED_TOOL_RESULT),
        "model must see a tool_not_offered error for stay_silent"
    );
}

#[tokio::test]
async fn prior_send_to_agent_in_tool_loop_keeps_effect_when_later_step_stays_silent() {
    let path = temp_db_path("pm-then-silent");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("A").expect("a");
    let b = store.create_agent("B").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let store_arc = std::sync::Arc::new(std::sync::Mutex::new(store));
    let sqlite_service = krewos_runtime::SqliteService::start(
        store_arc.clone(),
        krewos_runtime::QueueCapacity::default(),
    )
    .expect("sqlite service");
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec!["handoff".into(), "done".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "pm-1".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "B",
                    "message": "check this",
                    "priority": false
                }),
            }),
            stay_silent_option("silent-2"),
        ],
    );
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let request = OneTurnRequest {
        conversation_id: a.id.clone(),
        parent_message_id: "parent".into(),
        user_text: "x".into(),
        skill_instructions: None,
        compiled_chat_messages: vec![ChatCompletionMessage::system_user("user", "x")],
        byok: Some(ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: true,
        offer_stay_silent_tool: true,
        dm_persist_store: Some(sqlite_service),
        group_canal_thread_id: Some(thread.id.clone()),
        thread_id: Some(thread.id.clone()),
        group_canal_reply_sanitize: Some("A".into()),
        assistant_message_id: Some("msg-wake".into()),
        assistant_message_created_at: None,
        tool_loop_max: krewos_runtime::TurnLimits::default().tool_loop_max,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
    };
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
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
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed { assistant_text, .. } if assistant_text.is_empty()
    ));
    let inbox = store_arc
        .lock()
        .expect("lock")
        .list_peer_inbox_for_recipient(&thread.id, &b.id)
        .expect("inbox");
    assert_eq!(inbox.len(), 1, "first-step send_to_agent must persist");
    assert!(
        events.iter().any(
            |e| matches!(e, RuntimeEvent::ToolStart(s) if s.tool_name == SEND_TO_AGENT_TOOL_NAME)
        ),
        "send_to_agent must emit tool.start"
    );
    assert!(
        !events.iter().any(
            |e| matches!(e, RuntimeEvent::ToolStart(s) if s.tool_name == STAY_SILENT_TOOL_NAME)
        ),
        "stay_silent must not emit tool.start"
    );
    let bodies = SqliteStore::open(&path)
        .expect("reopen")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect::<Vec<_>>();
    assert!(
        bodies.is_empty(),
        "stay_silent wake must not persist canal text"
    );
}

#[test]
fn gateway_stay_silent_returns_outcome_without_bus_events() {
    let mut gateway = Gateway::new();
    let outcome = gateway.handle_tool_call_for_agent(
        stay_silent_tool("call-1"),
        "agent-a",
        Some(ToolDecision {
            allowed: true,
            audit_token: "audit".into(),
        }),
        None,
        None,
        Some("group-thread"),
    );
    assert_eq!(outcome, GatewayOutcome::StaySilent);
    assert!(gateway.bus_events().is_empty());
}

const STREAMING_BYOK_SECRET: &str = "krewos-stay-silent-stream-byok-not-real";
const STREAMING_LLM_MODEL: &str = "krewos-fixture-llm-model";
const STREAM_EVENT_WAIT: Duration = Duration::from_secs(8);
const STAY_SILENT_STREAM_CALL_ID: &str = "call-stay-silent-stream";

#[derive(Clone)]
enum StreamStep {
    Line(String),
}

fn stream_content(text: &str) -> StreamStep {
    StreamStep::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "content": text } }] })
    ))
}

fn stream_stay_silent_tool() -> StreamStep {
    StreamStep::Line(format!(
        "data: {}\n\n",
        json!({ "choices": [{ "delta": { "tool_calls": [{
            "index": 0,
            "id": STAY_SILENT_STREAM_CALL_ID,
            "function": {
                "name": STAY_SILENT_TOOL_NAME,
                "arguments": "{}"
            }
        }] } }] })
    ))
}

fn stream_done() -> StreamStep {
    StreamStep::Line("data: [DONE]\n\n".into())
}

#[derive(Clone)]
struct StreamMockState {
    scripts: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Vec<StreamStep>>>>,
}

struct StreamMock {
    base_url: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
    server: std::thread::JoinHandle<()>,
}

fn spawn_stream_mock(scripts: Vec<Vec<StreamStep>>) -> StreamMock {
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use std::collections::VecDeque;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread::{JoinHandle, sleep};

    async fn handler(
        State(state): State<StreamMockState>,
        _body: axum::Json<serde_json::Value>,
    ) -> impl IntoResponse {
        let steps: VecDeque<StreamStep> = state
            .scripts
            .lock()
            .expect("scripts")
            .pop_front()
            .unwrap_or_else(|| vec![stream_done()])
            .into();
        let body = futures::stream::unfold(steps, |mut steps| async move {
            let step = steps.pop_front()?;
            match step {
                StreamStep::Line(line) => Some((Ok::<_, std::io::Error>(line), steps)),
            }
        });
        (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(body),
        )
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(handler))
        .with_state(StreamMockState {
            scripts: Arc::new(Mutex::new(scripts.into())),
        });
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let server: JoinHandle<()> = std::thread::spawn(move || {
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
                eprintln!("stream mock llm: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    StreamMock {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        shutdown,
        server,
    }
}

impl StreamMock {
    fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.server.join();
    }
}

fn bus_event_is_stay_silent_tool(ev: &RuntimeEvent) -> bool {
    match ev {
        RuntimeEvent::ToolStart(s) => s.tool_name == STAY_SILENT_TOOL_NAME,
        RuntimeEvent::ToolRefused(r) => r.tool_name == STAY_SILENT_TOOL_NAME,
        RuntimeEvent::ToolEnd(e) => e.call_id == STAY_SILENT_STREAM_CALL_ID,
        _ => false,
    }
}

const PRESENCE_REGISTRY_WAIT: Duration = Duration::from_secs(5);

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

async fn wait_presence_drafts_cleared(state: &RuntimeApiState) -> bool {
    wait_until(PRESENCE_REGISTRY_WAIT, || {
        state.presence_registry().snapshot().drafts.is_empty()
    })
    .await
}

fn openai_streaming_state(path: &PathBuf, mock: &StreamMock) -> RuntimeApiState {
    let store = SqliteStore::open(path).expect("open store");
    store.migrate().expect("migrate");
    RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", STREAMING_BYOK_SECRET),
        &mock.base_url,
        STREAMING_LLM_MODEL,
        store,
    )
}

#[tokio::test]
async fn streamed_text_then_stay_silent_clears_draft_without_row_or_tool_events() {
    use krewos_runtime::spawn_presence_registry;

    let mock = spawn_stream_mock(vec![vec![
        stream_content("Live "),
        stream_content("draft"),
        stream_stay_silent_tool(),
        stream_done(),
    ]]);
    let path = temp_db_path("stream-then-silent");
    let state = openai_streaming_state(&path, &mock);
    let _presence_task = spawn_presence_registry(&state);
    let (jack_id, canal_id) = {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("lock");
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
        let (app, state, canal_id) = (app.clone(), state.clone(), canal_id.clone());
        async move {
            post_group_turn_and_flush(
                &app,
                &state,
                json!({ "thread_id": canal_id, "message": "@Jack stream then stay silent" }),
            )
            .await
        }
    });

    let mut bus_events = Vec::new();
    let mut saw_stream_text = false;
    let mut saw_idle = false;
    let deadline = tokio::time::Instant::now() + STREAM_EVENT_WAIT;
    while tokio::time::Instant::now() < deadline && !(turn.is_finished() && saw_idle) {
        match tokio::time::timeout(Duration::from_millis(100), events.next()).await {
            Ok(Some(ev)) => {
                bus_events.push(ev.clone());
                match &ev {
                    RuntimeEvent::MessageDelta(d)
                        if d.conversation_id == jack_id
                            && (d.delta.contains("Live") || d.delta.contains("draft")) =>
                    {
                        saw_stream_text = true;
                    }
                    RuntimeEvent::AgentStatus(s)
                        if s.state == AgentState::Idle
                            && s.agent_id.as_deref() == Some(jack_id.as_str()) =>
                    {
                        saw_idle = true;
                        assert!(
                            wait_presence_drafts_cleared(&state).await,
                            "idle must clear drafts for jack on this canal thread"
                        );
                    }
                    _ => {}
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    let (status, _) = turn.await.expect("turn task");
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(
        saw_stream_text,
        "message.delta must stream text before stay_silent (before idle)"
    );
    assert!(saw_idle, "wake must publish idle for the acting agent");

    let drain_until = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < drain_until {
        match tokio::time::timeout(Duration::from_millis(50), events.next()).await {
            Ok(Some(ev)) => bus_events.push(ev),
            _ => break,
        }
    }

    mock.stop();

    let assistants = SqliteStore::open(&path)
        .expect("reopen")
        .list_messages_for_thread(&canal_id)
        .expect("rows")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .count();
    assert_eq!(assistants, 0, "stay_silent must not persist a canal row");

    assert!(
        state.presence_registry().snapshot().drafts.is_empty(),
        "idle after stay_silent must clear in-flight drafts"
    );
    assert!(
        !bus_events.iter().any(bus_event_is_stay_silent_tool),
        "stay_silent must not emit tool.start, tool.end, or tool.refused on the bus"
    );
}
