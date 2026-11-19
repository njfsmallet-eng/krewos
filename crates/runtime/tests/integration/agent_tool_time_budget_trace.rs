//! Budget-skipped `turn.tool` trace lines (isolated test binary for parallel-safe tracing).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, ToolCallRequest,
    ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
        StubByokProvider,
    },
    compile_turn_messages, run_one_turn,
};
use serde_json::json;
use tokio::time;

fn install_trace_capture() -> (Arc<Mutex<Vec<u8>>>, crate::trace_capture::TraceCaptureGuard) {
    let guard = crate::trace_capture::subscribe();
    (guard.buf(), guard)
}

fn send_to_agent_call(step: usize) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("call-{step}"),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": "Jordan", "message": "ping", "priority": false }),
    }
}

fn budget_trace_request(stub: StubByokProvider, delay: Duration) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-time-budget-trace".into(),
        parent_message_id: "msg-user-budget-trace".into(),
        user_text: "keep calling tools".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "keep calling tools"),
        byok: Some(ByokCredentials::new("stub", "budget-secret")),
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
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(delay, Some(10)),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: Some("turn-budget-skipped-trace".into()),
        shell_exec: None,
    }
}

async fn run_under_paused_clock(request: OneTurnRequest) -> OneTurnOutcome {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let driver = tokio::spawn(async {
        for _ in 0..40 {
            time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
    });
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    driver.abort();
    time::resume();
    outcome
}

fn assert_turn_tool_timed_out_on_line(log: &str, call_id: &str) {
    let needle_call = format!("call_id=\"{call_id}\"");
    for line in log.lines() {
        if line.contains("turn.tool")
            && line.contains(&needle_call)
            && line.contains("status=\"timed_out\"")
            && line.contains("ok=false")
        {
            return;
        }
    }
    panic!(
        "expected one turn.tool line with {needle_call} status=\"timed_out\" ok=false, log:\n{log}"
    );
}

#[tokio::test]
async fn skipped_budget_exhausted_tools_emit_turn_tool_timed_out_trace_lines() {
    time::pause();
    let (log_buf, _guard) = install_trace_capture();

    let delay = Duration::from_secs(4);
    let batch: Vec<ToolCallRequest> = (0..5).map(send_to_agent_call).collect();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["batch".into(), "final answer".into()],
        vec![batch],
    );

    let outcome = run_under_paused_clock(budget_trace_request(stub, delay)).await;
    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "final answer");

    let log_bytes = log_buf.lock().expect("log lock").clone();
    let log_text = String::from_utf8_lossy(&log_bytes);
    for skipped_id in ["call-3", "call-4"] {
        assert_turn_tool_timed_out_on_line(&log_text, skipped_id);
    }
}
