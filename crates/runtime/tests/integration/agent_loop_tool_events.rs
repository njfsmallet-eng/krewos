//! Agent-loop `tool.start` / `tool.end` contract on [`RuntimeEventBus`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::BoxStream;
use krewos_events::RuntimeEvent;
#[cfg(unix)]
use krewos_runtime::IsolationConfig;
use krewos_runtime::agent_loop::{
    ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
    OneTurnToolGateway, StubByokProvider, shared_mcp_tool_gateway,
};
use krewos_runtime::mcp_transport::McpCallTimeout;
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::shell_exec::{SHELL_EXEC_TOOL_NAME, SandboxIdentity, ShellExecConfig};
use krewos_runtime::test_seams::{ShellExecRecordSeams, ShellRecordEndGate};
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, McpServerEndpoint, McpTransportClient, ResolvedMcpServer,
    RuntimeEventBus, STAY_SILENT_TOOL_NAME, ToolCallRequest, ToolDecision, ToolLoopMax,
    compile_turn_messages, run_one_turn,
};
use serde_json::json;

const TEST_BYOK: &str = "krewos-tool-events-byok-not-on-bus";
const SLOW_MCP_TOOL: &str = "fixture_slow_sleep";
/// Once a turn has returned (or been aborted and joined), its events are already on the bus:
/// collectors stop after this much silence instead of waiting out their whole cap.
const BUS_QUIET: Duration = Duration::from_millis(250);

fn allowed_decision() -> ToolDecision {
    ToolDecision {
        allowed: true,
        audit_token: "audit-tool-events".into(),
    }
}

fn base_request(stub: StubByokProvider) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-tool-events".into(),
        parent_message_id: "msg-user".into(),
        user_text: "go".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
        byok: Some(ByokCredentials::new("stub", TEST_BYOK)),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: true,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: None,
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    }
}

fn python_bin() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}

fn slow_stdio_mcp_client() -> Arc<McpTransportClient> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mcp_stdio_slow_sleep_stdio.py");
    Arc::new(
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                approved_tools: None,
                name: "slow_sleep".into(),
                endpoint: McpServerEndpoint::Stdio {
                    command: python_bin(),
                    args: vec![script.to_string_lossy().into_owned()],
                    env: HashMap::new(),
                },
            }],
            krewos_runtime::McpClientSettings::default(),
        )
        .expect("slow stdio MCP fixture"),
    )
}

fn shell_workspace(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = crate::test_temp_dir().join(format!(
        "krewos-tool-events-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("workspace");
    dir
}

fn shell_config(ws: &PathBuf) -> Arc<ShellExecConfig> {
    Arc::new(
        ShellExecConfig::new(SandboxIdentity::Inherit, ws)
            .with_nproc_max(None)
            .with_timeout(Duration::from_secs(30)),
    )
}

fn shell_tool_gateway() -> OneTurnToolGateway {
    OneTurnToolGateway {
        decision: Some(allowed_decision()),
        isolation: None,
        mcp_target: None,
        mcp_grants: None,
        mcp_transport: None,
        transport_invoke_probe: None,
        dm_persist_store: None,
        group_canal_thread_id: None,
        stdio_wake_token: None,
    }
}

#[derive(Default)]
struct ToolEventTimings {
    starts: HashMap<String, Vec<Instant>>,
    ends: HashMap<String, Vec<Instant>>,
}

impl ToolEventTimings {
    fn record(&mut self, event: &RuntimeEvent) {
        match event {
            RuntimeEvent::ToolStart(s) => {
                self.starts
                    .entry(s.call_id.clone())
                    .or_default()
                    .push(Instant::now());
            }
            RuntimeEvent::ToolEnd(e) => {
                self.ends
                    .entry(e.call_id.clone())
                    .or_default()
                    .push(Instant::now());
            }
            _ => {}
        }
    }

    fn assert_unique_start_end(&self, call_id: &str) {
        assert_eq!(
            self.starts.get(call_id).map(|v| v.len()).unwrap_or(0),
            1,
            "expected one tool.start for {call_id}"
        );
        assert_eq!(
            self.ends.get(call_id).map(|v| v.len()).unwrap_or(0),
            1,
            "expected one tool.end for {call_id}"
        );
    }
}

fn assert_bus_events_each_end_has_prior_start(events: &[RuntimeEvent]) {
    let mut start_idx: HashMap<String, usize> = HashMap::new();
    let mut end_ids: HashMap<String, usize> = HashMap::new();
    for (idx, event) in events.iter().enumerate() {
        match event {
            RuntimeEvent::ToolStart(start) => {
                start_idx.insert(start.call_id.clone(), idx);
            }
            RuntimeEvent::ToolEnd(end) => {
                end_ids.insert(end.call_id.clone(), idx);
                let start = start_idx
                    .get(&end.call_id)
                    .expect("tool.end without matching tool.start on live bus");
                assert!(
                    *start < idx,
                    "tool.start must precede tool.end for {}",
                    end.call_id
                );
            }
            _ => {}
        }
    }
    for call_id in start_idx.keys() {
        assert!(
            end_ids.contains_key(call_id),
            "tool.start without matching tool.end for {call_id}"
        );
    }
}

fn count_tool_starts(events: &[RuntimeEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolStart(_)))
        .count()
}

fn count_tool_ends(events: &[RuntimeEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolEnd(_)))
        .count()
}

fn assert_zero_tool_events_live_and_batch(live: &[RuntimeEvent], gateway: &Gateway) {
    assert_eq!(
        count_tool_starts(live),
        0,
        "live bus must have zero tool.start"
    );
    assert_eq!(count_tool_ends(live), 0, "live bus must have zero tool.end");
    let batch = gateway.bus_events();
    assert_eq!(
        count_tool_starts(batch),
        0,
        "gateway batch must have zero tool.start"
    );
    assert_eq!(
        count_tool_ends(batch),
        0,
        "gateway batch must have zero tool.end"
    );
}

fn assert_no_duplicate_tool_events_per_call_id(events: &[RuntimeEvent]) {
    let mut starts: HashMap<String, usize> = HashMap::new();
    let mut ends: HashMap<String, usize> = HashMap::new();
    for event in events {
        match event {
            RuntimeEvent::ToolStart(s) => {
                *starts.entry(s.call_id.clone()).or_insert(0) += 1;
            }
            RuntimeEvent::ToolEnd(e) => {
                *ends.entry(e.call_id.clone()).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    for (call_id, count) in starts {
        assert_eq!(count, 1, "duplicate tool.start for {call_id}");
    }
    for (call_id, count) in ends {
        assert_eq!(count, 1, "duplicate tool.end for {call_id}");
    }
    assert_bus_events_each_end_has_prior_start(events);
}

fn assert_tool_end_error(events: &[RuntimeEvent], call_id: &str, error: &str) {
    let ends = events
        .iter()
        .filter_map(|ev| match ev {
            RuntimeEvent::ToolEnd(end) if end.call_id == call_id => Some(end),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ends.len(), 1, "expected exactly one tool.end for {call_id}");
    let end = &ends[0];
    assert!(!end.ok);
    assert_eq!(
        end.result.get("error").and_then(|v| v.as_str()),
        Some(error)
    );
}

async fn run_turn_collect(
    bus: &RuntimeEventBus,
    gateway: Option<&mut Gateway>,
    request: OneTurnRequest,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let mut sub = Box::pin(bus.subscribe());
    let outcome = run_one_turn(bus, gateway, request).await;
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match tokio::time::timeout(BUS_QUIET, sub.as_mut().next()).await {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) | Err(_) => break,
        }
    }
    (outcome, events)
}

fn record_timings_from_events(events: &[RuntimeEvent], timings: &mut ToolEventTimings) {
    for ev in events {
        timings.record(ev);
    }
}

async fn collect_timings_live(
    sub: BoxStream<'static, RuntimeEvent>,
    call_id: &str,
    max_wait: Duration,
) -> ToolEventTimings {
    let (timings, _) = collect_timings_and_events_live(sub, call_id, max_wait).await;
    timings
}

async fn collect_timings_and_events_live(
    sub: BoxStream<'static, RuntimeEvent>,
    call_id: &str,
    max_wait: Duration,
) -> (ToolEventTimings, Vec<RuntimeEvent>) {
    let mut sub = sub;
    let mut timings = ToolEventTimings::default();
    let mut events = Vec::new();
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if timings.ends.get(call_id).map(|v| v.len()).unwrap_or(0) >= 1 {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(50), sub.as_mut().next()).await {
            Ok(Some(ev)) => {
                if matches!(
                    &ev,
                    RuntimeEvent::ToolStart(s) if s.call_id == call_id
                ) || matches!(&ev, RuntimeEvent::ToolEnd(e) if e.call_id == call_id)
                {
                    events.push(ev.clone());
                }
                timings.record(&ev);
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    (timings, events)
}

#[tokio::test]
async fn slow_stdio_mcp_tool_start_at_least_900ms_before_end() {
    let client = slow_stdio_mcp_client();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "slow-mcp-1".into(),
            tool_name: SLOW_MCP_TOOL.into(),
            arguments: json!({}),
        }]],
    );
    let request = OneTurnRequest {
        tool_gateway: Some(shared_mcp_tool_gateway(client.clone())),
        offer_send_to_agent_tool: false,
        mcp_openai_tools: client.openai_tools_wire(),
        ..base_request(stub)
    };
    assert!(
        client.has_tool(SLOW_MCP_TOOL),
        "slow MCP fixture must advertise {}",
        SLOW_MCP_TOOL
    );
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let sub = Box::pin(bus.subscribe());
    let live = tokio::spawn(async move {
        collect_timings_live(sub, "slow-mcp-1", Duration::from_secs(30)).await
    });
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let timings = live.await.expect("live collector");
    assert!(
        matches!(outcome, OneTurnOutcome::Completed { .. }),
        "turn must complete: {outcome:?}"
    );
    timings.assert_unique_start_end("slow-mcp-1");
    let start = timings.starts["slow-mcp-1"][0];
    let end = timings.ends["slow-mcp-1"][0];
    assert!(
        end.duration_since(start) >= Duration::from_millis(900),
        "tool.start must precede tool.end by at least ~900ms (got {:?})",
        end.duration_since(start)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn slow_shell_exec_tool_start_at_least_900ms_before_end() {
    let ws = shell_workspace("slow-shell");
    let config = shell_config(&ws);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "slow-shell-1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 1" }),
        }]],
    );
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let sub = Box::pin(bus.subscribe());
    let live = tokio::spawn(async move {
        collect_timings_live(sub, "slow-shell-1", Duration::from_secs(30)).await
    });
    let _outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let timings = live.await.expect("live collector");
    timings.assert_unique_start_end("slow-shell-1");
    let delta = timings.ends["slow-shell-1"][0].duration_since(timings.starts["slow-shell-1"][0]);
    assert!(
        delta >= Duration::from_millis(900),
        "shell tool.start must be ~900ms before tool.end (got {delta:?})"
    );
}

#[cfg(unix)]
fn shell_sleep_turn_request(call_id: &str) -> (OneTurnRequest, Arc<ShellExecConfig>) {
    let ws = shell_workspace("ext-timeout");
    let config = shell_config(&ws);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![ToolCallRequest {
            call_id: call_id.into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 30" }),
        }]],
    );
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config.clone()),
        ..base_request(stub)
    };
    (request, config)
}

#[cfg(unix)]
#[tokio::test]
async fn external_timeout_on_run_one_turn_emits_one_start_and_failed_end() {
    let (request, _) = shell_sleep_turn_request("ext-timeout-1");
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let sub = Box::pin(bus.subscribe());
    let live = tokio::spawn(async move {
        collect_timings_and_events_live(sub, "ext-timeout-1", Duration::from_secs(15)).await
    });
    let timed = tokio::time::timeout(
        Duration::from_millis(500),
        run_one_turn(&bus, Some(&mut gateway), request),
    )
    .await;
    assert!(timed.is_err(), "sleep 30 must not finish within 500ms");
    let (timings, events) = live.await.expect("live collector");
    timings.assert_unique_start_end("ext-timeout-1");
    assert_tool_end_error(&events, "ext-timeout-1", "tool_call_interrupted");
    assert_no_duplicate_tool_events_per_call_id(&events);
    let _ = gateway;
}

#[cfg(unix)]
#[tokio::test]
async fn select_timeout_on_run_one_turn_emits_one_start_and_failed_end() {
    tokio::time::pause();
    let (request, _) = shell_sleep_turn_request("select-timeout-1");
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let sub = Box::pin(bus.subscribe());
    let live = tokio::spawn(async move {
        collect_timings_and_events_live(sub, "select-timeout-1", Duration::from_secs(15)).await
    });
    let driver = tokio::spawn(async {
        for _ in 0..40 {
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
    });
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        _ = run_one_turn(&bus, Some(&mut gateway), request) => {}
    }
    driver.abort();
    tokio::time::resume();
    let (timings, events) = live.await.expect("live collector");
    timings.assert_unique_start_end("select-timeout-1");
    assert_tool_end_error(&events, "select-timeout-1", "tool_call_interrupted");
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn select_timeout_on_slow_mcp_emits_interrupted_end() {
    let client = slow_stdio_mcp_client();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![ToolCallRequest {
            call_id: "mcp-select-timeout-1".into(),
            tool_name: SLOW_MCP_TOOL.into(),
            arguments: json!({}),
        }]],
    );
    let request = OneTurnRequest {
        tool_gateway: Some(shared_mcp_tool_gateway(client.clone())),
        offer_send_to_agent_tool: false,
        mcp_openai_tools: client.openai_tools_wire(),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let sub = Box::pin(bus.subscribe());
    let live = tokio::spawn(async move {
        collect_timings_and_events_live(sub, "mcp-select-timeout-1", Duration::from_secs(15)).await
    });
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        _ = run_one_turn(&bus, Some(&mut gateway), request) => {}
    }
    let (timings, events) = live.await.expect("live collector");
    timings.assert_unique_start_end("mcp-select-timeout-1");
    assert_tool_end_error(&events, "mcp-select-timeout-1", "tool_call_interrupted");
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn wall_timeout_during_test_delay_shell_emits_zero_tool_events_live_and_batch() {
    let ws = shell_workspace("delay-timeout-shell");
    let config = Arc::new(
        ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
            .with_nproc_max(None)
            .with_timeout(Duration::from_millis(200)),
    );
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "delay-shell-1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 1" }),
        }]],
    );
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config),
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::from_secs(5), None),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    assert_zero_tool_events_live_and_batch(&events, &gateway);
    assert!(
        gateway.last_tool_end_result_json().get("timed_out") == Some(&json!(true)),
        "model still receives wall-timeout tool result"
    );
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[cfg(unix)]
#[tokio::test]
async fn turn_after_pre_execution_shell_wall_timeout_runs_next_tool_with_clean_start_end() {
    let ws = shell_workspace("after-wall-timeout");
    let config = Arc::new(
        ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
            .with_nproc_max(None)
            .with_timeout(Duration::from_millis(200)),
    );
    let thread_id = "thread-after-wall-timeout";
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();

    let stub_first = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "after timeout".into()],
        vec![vec![ToolCallRequest {
            call_id: "delay-shell-first".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 1" }),
        }]],
    );
    let request_first = OneTurnRequest {
        conversation_id: "ada".into(),
        thread_id: Some(thread_id.into()),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config.clone()),
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::from_secs(5), None),
        ..base_request(stub_first)
    };
    let (_, events_first) = run_turn_collect(&bus, Some(&mut gateway), request_first).await;
    assert_zero_tool_events_live_and_batch(&events_first, &gateway);
    assert!(
        gateway.last_tool_end_result_json().get("timed_out") == Some(&json!(true)),
        "first turn still returns wall-timeout tool result to the model"
    );

    let stub_second = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "after-wall-clean".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "true" }),
        }]],
    );
    let request_second = OneTurnRequest {
        conversation_id: "ada".into(),
        thread_id: Some(thread_id.into()),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config),
        ..base_request(stub_second)
    };
    let (_, events_second) = run_turn_collect(&bus, Some(&mut gateway), request_second).await;
    let starts = events_second
        .iter()
        .filter(|ev| {
            matches!(
                ev,
                RuntimeEvent::ToolStart(s) if s.call_id == "after-wall-clean"
            )
        })
        .count();
    let ends = events_second
        .iter()
        .filter(|ev| matches!(ev, RuntimeEvent::ToolEnd(e) if e.call_id == "after-wall-clean"))
        .count();
    assert_eq!(starts, 1, "second turn must emit one tool.start");
    assert_eq!(ends, 1, "second turn must emit one tool.end");
    let end = events_second
        .iter()
        .rev()
        .find_map(|ev| match ev {
            RuntimeEvent::ToolEnd(e) if e.call_id == "after-wall-clean" => Some(e),
            _ => None,
        })
        .expect("tool.end");
    assert!(end.ok, "second turn tool must succeed");
    assert!(
        events_second.iter().all(
            |ev| !matches!(ev, RuntimeEvent::ToolStart(s) if s.call_id == "delay-shell-first")
        ),
        "no leftover tool.start from the wall-timeout turn"
    );
    assert_no_duplicate_tool_events_per_call_id(&events_second);
}

#[tokio::test]
async fn wall_timeout_during_test_delay_mcp_emits_zero_tool_events_live_and_batch() {
    let client = slow_stdio_mcp_client();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "delay-mcp-1".into(),
            tool_name: SLOW_MCP_TOOL.into(),
            arguments: json!({}),
        }]],
    );
    let slow_client = Arc::new(
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                approved_tools: None,
                name: "slow_sleep".into(),
                endpoint: McpServerEndpoint::Stdio {
                    command: python_bin(),
                    args: vec![
                        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                            .join("tests/fixtures/mcp_stdio_slow_sleep_stdio.py")
                            .to_string_lossy()
                            .into_owned(),
                    ],
                    env: HashMap::new(),
                },
            }],
            krewos_runtime::McpClientSettings {
                call_timeout: McpCallTimeout::new(Duration::from_millis(200)),
                ..krewos_runtime::McpClientSettings::default()
            },
        )
        .expect("slow client"),
    );
    let request = OneTurnRequest {
        tool_gateway: Some(shared_mcp_tool_gateway(slow_client)),
        offer_send_to_agent_tool: false,
        mcp_openai_tools: client.openai_tools_wire(),
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::from_secs(5), None),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    assert_zero_tool_events_live_and_batch(&events, &gateway);
    let result = gateway.last_tool_end_result_json();
    assert_eq!(
        result.get("error").and_then(|v| v.as_str()),
        Some("mcp_transport_failed"),
        "model still receives MCP wall-timeout tool result: {result}"
    );
    assert_eq!(
        result.get("detail").and_then(|v| v.as_str()),
        Some("timeout")
    );
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn per_call_wall_timeout_emits_one_start_and_one_failed_end() {
    let client = slow_stdio_mcp_client();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "wall-timeout-1".into(),
            tool_name: SLOW_MCP_TOOL.into(),
            arguments: json!({}),
        }]],
    );
    let request = OneTurnRequest {
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::new(
            McpTransportClient::connect_catalog(
                vec![ResolvedMcpServer {
                    approved_tools: None,
                    name: "slow_sleep".into(),
                    endpoint: McpServerEndpoint::Stdio {
                        command: python_bin(),
                        args: vec![
                            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                                .join("tests/fixtures/mcp_stdio_slow_sleep_stdio.py")
                                .to_string_lossy()
                                .into_owned(),
                        ],
                        env: HashMap::new(),
                    },
                }],
                krewos_runtime::McpClientSettings {
                    call_timeout: McpCallTimeout::new(Duration::from_millis(200)),
                    ..krewos_runtime::McpClientSettings::default()
                },
            )
            .expect("slow client"),
        ))),
        offer_send_to_agent_tool: false,
        mcp_openai_tools: client.openai_tools_wire(),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    let mut timings = ToolEventTimings::default();
    record_timings_from_events(&events, &mut timings);
    timings.assert_unique_start_end("wall-timeout-1");
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn unknown_tool_is_refused_without_tool_events_via_run_one_turn() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "unknown-tool-1".into(),
            tool_name: "not_an_offered_builtin_or_mcp_tool".into(),
            arguments: json!({ "x": 1 }),
        }]],
    );
    let request = OneTurnRequest {
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: true,
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    assert_eq!(count_tool_starts(&events), 0, "a refused tool never starts");
    assert_eq!(count_tool_ends(&events), 0, "a refused tool never ends");
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            RuntimeEvent::ToolRefused(r) if r.call_id == "unknown-tool-1" && r.reason == "tool_not_offered"
        )),
        "unknown tool must be refused by the shared tool policy: {events:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn isolated_tool_panic_emits_one_start_and_one_failed_end() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "panic-1".into(),
            tool_name: "search_code".into(),
            arguments: json!({ "query": "x" }),
        }]],
    );
    let request = OneTurnRequest {
        tool_gateway: Some(OneTurnToolGateway {
            decision: Some(allowed_decision()),
            isolation: Some(IsolationConfig::child_panics()),
            mcp_target: None,
            mcp_grants: None,
            mcp_transport: None,
            transport_invoke_probe: None,
            dm_persist_store: None,
            group_canal_thread_id: None,
            stdio_wake_token: None,
        }),
        offer_send_to_agent_tool: true,
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    let mut timings = ToolEventTimings::default();
    record_timings_from_events(&events, &mut timings);
    timings.assert_unique_start_end("panic-1");
    assert_tool_end_error(&events, "panic-1", "worker_child_failed");
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[cfg(unix)]
#[tokio::test]
async fn tool_time_budget_exhausted_mid_call_emits_one_start_and_failed_end() {
    let ws = shell_workspace("budget-mid");
    let config = shell_config(&ws);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "budget-mid-1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 5" }),
        }]],
    );
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config),
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::ZERO, Some(1)),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    let mut timings = ToolEventTimings::default();
    record_timings_from_events(&events, &mut timings);
    timings.assert_unique_start_end("budget-mid-1");
    let end = events
        .iter()
        .find_map(|ev| match ev {
            RuntimeEvent::ToolEnd(e) if e.call_id == "budget-mid-1" => Some(e),
            _ => None,
        })
        .expect("tool.end");
    assert!(!end.ok);
    assert_eq!(end.result.get("timed_out"), Some(&json!(true)));
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn shell_exec_then_stay_silent_in_one_batch_runs_no_tools_and_emits_no_tool_events() {
    let ws = shell_workspace("stay-silent");
    let config = shell_config(&ws);
    let marker = ws.join("side_effect.txt");
    let _ = std::fs::remove_file(&marker);
    let shell = ToolCallRequest {
        call_id: "shell-1".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({ "command": format!("touch '{}'", marker.display()) }),
    };
    let silent = ToolCallRequest {
        call_id: "silent-1".into(),
        tool_name: STAY_SILENT_TOOL_NAME.into(),
        arguments: json!({ "reason": "hold" }),
    };
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![shell, silent]],
    );
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: true,
        shell_exec: Some(config),
        ..base_request(stub)
    };
    let (outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    let mut timings = ToolEventTimings::default();
    record_timings_from_events(&events, &mut timings);
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed {
            assistant_text, ..
        } if assistant_text.is_empty()
    ));
    assert!(!marker.exists());
    assert!(timings.starts.is_empty() && timings.ends.is_empty());
    assert_zero_tool_events_live_and_batch(&events, &gateway);
    assert_no_duplicate_tool_events_per_call_id(&events);
}

#[tokio::test]
async fn stay_silent_in_middle_of_three_tool_batch_skips_all_without_tool_events() {
    let ws = shell_workspace("stay-silent-middle");
    let config = shell_config(&ws);
    let marker_a = ws.join("a.txt");
    let marker_b = ws.join("b.txt");
    let _ = std::fs::remove_file(&marker_a);
    let _ = std::fs::remove_file(&marker_b);
    let shell_a = ToolCallRequest {
        call_id: "shell-a".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({ "command": format!("touch '{}'", marker_a.display()) }),
    };
    let silent = ToolCallRequest {
        call_id: "silent-mid".into(),
        tool_name: STAY_SILENT_TOOL_NAME.into(),
        arguments: json!({ "reason": "hold" }),
    };
    let shell_b = ToolCallRequest {
        call_id: "shell-b".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({ "command": format!("touch '{}'", marker_b.display()) }),
    };
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![shell_a, silent, shell_b]],
    );
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: true,
        shell_exec: Some(config),
        ..base_request(stub)
    };
    let (outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed {
            assistant_text, ..
        } if assistant_text.is_empty()
    ));
    assert!(!marker_a.exists());
    assert!(!marker_b.exists());
    assert_zero_tool_events_live_and_batch(&events, &gateway);
    assert_no_duplicate_tool_events_per_call_id(&events);
}

fn shell_quick_turn_request(call_id: &str, command: &str) -> OneTurnRequest {
    let ws = shell_workspace(call_id);
    let config = shell_config(&ws);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into()],
        vec![vec![ToolCallRequest {
            call_id: call_id.into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": command }),
        }]],
    );
    OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        shell_exec: Some(config),
        ..base_request(stub)
    }
}

fn tool_end_count(events: &[RuntimeEvent], call_id: &str) -> usize {
    events
        .iter()
        .filter(|ev| matches!(ev, RuntimeEvent::ToolEnd(e) if e.call_id == call_id))
        .count()
}

#[cfg(unix)]
async fn drain_live_events(
    mut sub: BoxStream<'static, RuntimeEvent>,
    max_wait: Duration,
) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        match tokio::time::timeout(BUS_QUIET, sub.as_mut().next()).await {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) | Err(_) => break,
        }
    }
    events
}

async fn wait_shell_record_end_at_gate(gate: &ShellRecordEndGate) {
    let call_id = gate.debug_call_id();
    if tokio::time::timeout(Duration::from_secs(5), async {
        while !gate.at_gate() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_err()
    {
        panic!(
            "shell record-end seam: timed out after 5s waiting for shell to reach \
             ShellRecordEndGate (call_id={call_id}, side=test_harness_wait_at_gate)"
        );
    }
}

fn request_with_shell_record_gate(
    call_id: &str,
    command: &str,
    gate: ShellRecordEndGate,
) -> OneTurnRequest {
    let mut request = shell_quick_turn_request(call_id, command);
    request.test_seams = OneTurnTestSeams {
        shell_exec_record_seams: Some(ShellExecRecordSeams {
            record_end_gate: Some(gate),
            force_interrupt_before_record: false,
        }),
        ..Default::default()
    };
    request
}

#[tokio::test]
async fn shell_record_end_gate_is_reachable_before_record() {
    let gate = ShellRecordEndGate::with_call_id("gate-only");
    let bus = RuntimeEventBus::new();
    let request = request_with_shell_record_gate("gate-only", "true", gate.clone());
    let turn = tokio::spawn(async move {
        let mut gateway = Gateway::new();
        run_one_turn(&bus, Some(&mut gateway), request).await
    });
    wait_shell_record_end_at_gate(&gate).await;
    gate.release();
    let _ = turn.await.expect("turn join");
}

/// Forces interrupt-before-normal vs normal-before-interrupt orderings at the shell record-end seam.
#[cfg(unix)]
#[tokio::test]
async fn shell_select_timeout_single_end_claim_race_100x() {
    for round in 0..100usize {
        let call_id = format!("end-claim-{round}");
        let gate = ShellRecordEndGate::with_call_id(call_id.clone());
        let bus = RuntimeEventBus::new();
        let request = request_with_shell_record_gate(&call_id, "true", gate.clone());
        let turn_bus = bus.clone();
        let sub = Box::pin(bus.subscribe());
        let turn = tokio::spawn(async move {
            let mut gateway = Gateway::new();
            run_one_turn(&turn_bus, Some(&mut gateway), request).await
        });
        tokio::task::yield_now().await;
        if round % 2 == 0 {
            wait_shell_record_end_at_gate(&gate).await;
            turn.abort();
            let _ = turn.await;
            let events = drain_live_events(sub, Duration::from_secs(2)).await;
            assert_eq!(
                tool_end_count(&events, &call_id),
                1,
                "round {round}: interrupt-first must publish exactly one tool.end"
            );
            assert_tool_end_error(&events, &call_id, "tool_call_interrupted");
        } else {
            wait_shell_record_end_at_gate(&gate).await;
            gate.release();
            let _ = tokio::time::timeout(Duration::from_secs(5), turn)
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "shell record-end seam: timed out after 5s waiting for turn to finish \
                         after gate release (call_id={call_id}, side=test_harness_wait_turn_join)"
                    );
                })
                .expect("turn join");
            let events = drain_live_events(sub, Duration::from_secs(2)).await;
            assert_eq!(
                tool_end_count(&events, &call_id),
                1,
                "round {round}: normal-first must publish exactly one tool.end"
            );
            let ends = events
                .iter()
                .filter_map(|ev| match ev {
                    RuntimeEvent::ToolEnd(e) if e.call_id == call_id => Some(e),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(
                ends[0].ok,
                "normal-first must publish the sandbox ok:true end"
            );
        }
    }
}

fn tool_result_content_for_call(
    messages: &[ChatCompletionMessage],
    call_id: &str,
) -> Option<String> {
    messages
        .iter()
        .filter(|m| m.role == "tool")
        .find(|m| m.tool_call_id.as_deref() == Some(call_id))
        .map(|m| m.content.clone())
}

fn turn_tool_lines_for_call(log: &str, call_id: &str) -> Vec<String> {
    let needle = format!("call_id=\"{call_id}\"");
    log.lines()
        .filter(|line| line.contains("turn.tool") && line.contains(&needle))
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn guard_win_interrupt_losing_shell_record_writes_only_interrupted_model_trace_and_bus() {
    let capture = crate::trace_capture::subscribe();
    let log_buf = capture.buf();

    let call_id = "interrupt-wins-record";
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: call_id.into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "true" }),
        }]],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        offer_send_to_agent_tool: false,
        debug_turn_id: Some("turn-interrupt-record".into()),
        shell_exec: Some(shell_config(&shell_workspace("interrupt-wins-record"))),
        test_seams: OneTurnTestSeams {
            shell_exec_record_seams: Some(ShellExecRecordSeams {
                record_end_gate: None,
                force_interrupt_before_record: true,
            }),
            ..Default::default()
        },
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (outcome, live_events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    assert_eq!(
        gateway.bus_tool_end_count_for_call(call_id),
        0,
        "losing normal shell record must not add batch tool.end"
    );
    assert_eq!(
        tool_end_count(&live_events, call_id),
        1,
        "live bus must have exactly one tool.end"
    );
    assert_tool_end_error(&live_events, call_id, "tool_call_interrupted");

    let prompts = probe.captured_prompts();
    let final_prompt = prompts.last().expect("final LLM prompt");
    let tool_body = tool_result_content_for_call(final_prompt, call_id).expect("tool result row");
    assert!(
        tool_body.contains("tool_call_interrupted"),
        "model history must carry tool_call_interrupted, got: {tool_body}"
    );
    assert!(
        !tool_body.contains("\"exit_code\""),
        "losing sandbox end must not appear in model history: {tool_body}"
    );

    let log_bytes = log_buf.lock().expect("log lock").clone();
    let log_text = String::from_utf8_lossy(&log_bytes);
    let trace_lines = turn_tool_lines_for_call(&log_text, call_id);
    assert_eq!(
        trace_lines.len(),
        1,
        "expected one turn.tool trace for {call_id}, log:\n{log_text}"
    );
    let line = &trace_lines[0];
    assert!(
        line.contains("status=\"interrupted\"") && line.contains("ok=false"),
        "turn.tool must be interrupted ok=false, got: {line}"
    );
    for trace_line in log_text.lines() {
        if trace_line.contains("turn.tool")
            && trace_line.contains(&format!("call_id=\"{call_id}\""))
            && trace_line.contains("status=\"executed\"")
        {
            panic!(
                "losing normal end must not emit executed turn.tool for {call_id}: {trace_line}"
            );
        }
    }
}

#[tokio::test]
async fn pre_execution_wall_timeout_does_not_republish_previous_call_refusal() {
    let ws = shell_workspace("timeout-after-refusal");
    let config = Arc::new(
        ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
            .with_nproc_max(None)
            .with_timeout(Duration::from_millis(200)),
    );
    let refused = ToolCallRequest {
        call_id: "refused-before-timeout".into(),
        tool_name: "send_to_agent".into(),
        arguments: json!({ "target": "x" }),
    };
    let timed_out = ToolCallRequest {
        call_id: "shell-times-out-in-delay".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({ "command": "true" }),
    };
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![vec![refused.clone(), timed_out.clone()]],
    );
    let request = OneTurnRequest {
        conversation_id: "ada".into(),
        tool_gateway: Some(shell_tool_gateway()),
        shell_exec: Some(config),
        // Longer than the shell timeout, shorter than the send_to_agent wall limit.
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::from_millis(400), None),
        ..base_request(stub)
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let (_, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    let refusals = events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolRefused(r) if r.call_id == refused.call_id))
        .count();
    assert_eq!(
        refusals, 1,
        "the earlier refusal must be published once: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            RuntimeEvent::ToolStart(s) if s.call_id == timed_out.call_id
        )),
        "timed-out call never started"
    );
    assert!(
        gateway.bus_events().is_empty(),
        "timeout batch must not keep the previous call's events: {:?}",
        gateway.bus_events()
    );
    assert_eq!(
        gateway.last_tool_end_result_json().get("timed_out"),
        Some(&json!(true))
    );
}
