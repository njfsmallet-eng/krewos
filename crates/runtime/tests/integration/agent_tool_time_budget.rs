//! Per-wake cumulative tool wall-clock budget (KREWOS_AGENT_TOOL_TIME_BUDGET_SECS).

use std::time::Duration;

use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME,
    TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT, ToolCallRequest, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
        StubByokProvider,
    },
    compile_turn_messages, run_one_turn, tool_offer_allows_model_calls,
};
use serde_json::json;
use tokio::time;

fn send_to_agent_call(step: usize) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("call-{step}"),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": "Jordan", "message": "ping", "priority": false }),
    }
}

fn request_with(
    stub: StubByokProvider,
    budget_override: u64,
    test_delay: Duration,
) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-time-budget".into(),
        parent_message_id: "msg-user-budget".into(),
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
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(test_delay, Some(budget_override)),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    }
}

async fn run_collect_under_paused_clock(
    request: OneTurnRequest,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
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
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        events.push(event);
    }
    (outcome, events)
}

fn tool_attempts(events: &[RuntimeEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolRefused(_) | RuntimeEvent::ToolEnd(_)))
        .count()
}

fn bus_events_for_call(events: &[RuntimeEvent], call_id: &str) -> usize {
    events
        .iter()
        .filter(|e| match e {
            RuntimeEvent::ToolRefused(r) => r.call_id == call_id,
            RuntimeEvent::ToolStart(s) => s.call_id == call_id,
            RuntimeEvent::ToolEnd(end) => end.call_id == call_id,
            _ => false,
        })
        .count()
}

fn assistant_tool_call_ids(
    messages: &[krewos_runtime::openai_compat::ChatCompletionMessage],
) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == "assistant")
        .flat_map(|m| m.tool_calls.iter().map(|tc| tc.call_id.clone()))
        .collect()
}

fn tool_result_content_for_call(
    messages: &[krewos_runtime::openai_compat::ChatCompletionMessage],
    call_id: &str,
) -> Option<String> {
    messages
        .iter()
        .filter(|m| m.role == "tool")
        .find(|m| m.tool_call_id.as_deref() == Some(call_id))
        .map(|m| m.content.clone())
}

fn assert_tool_result_timed_out(content: &str, call_id: &str) {
    let value: serde_json::Value = serde_json::from_str(content).expect("tool result must be JSON");
    assert_eq!(
        value.get("timed_out"),
        Some(&json!(true)),
        "tool result for {call_id} must use timed_out code: {content}"
    );
}

fn tool_result_ids(
    messages: &[krewos_runtime::openai_compat::ChatCompletionMessage],
) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.tool_call_id.clone())
        .collect()
}

#[tokio::test]
async fn ten_second_budget_four_second_tools_at_most_three_executions() {
    time::pause();
    let delay = Duration::from_secs(4);
    let batch: Vec<ToolCallRequest> = (0..5).map(send_to_agent_call).collect();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["batch".into(), "final answer".into()],
        vec![batch],
    )
    .with_prompt_capture()
    .with_tool_offer_capture();
    let probe = stub.clone();

    let (outcome, events) = run_collect_under_paused_clock(request_with(stub, 10, delay)).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "final answer");
    // call-0 and call-1 run (refused: no group thread); call-2 times out inside the delay before
    // any handler, so it gets a model-only result; call-3 and call-4 are budget-skipped.
    for call_id in ["call-0", "call-1"] {
        assert_eq!(
            bus_events_for_call(&events, call_id),
            1,
            "{call_id} publishes exactly one tool.refused: {events:?}"
        );
    }
    for call_id in ["call-2", "call-3", "call-4"] {
        assert_eq!(
            bus_events_for_call(&events, call_id),
            0,
            "{call_id} never reached a handler, so nothing is published: {events:?}"
        );
    }
    assert_eq!(tool_attempts(&events), 2);

    let offers = probe.captured_tool_offers();
    let final_offer = offers.last().expect("final pass tool offer");
    assert!(
        !tool_offer_allows_model_calls(final_offer),
        "final pass must not offer callable tools to the model, got {final_offer:?}"
    );

    let prompts = probe.captured_prompts();
    let final_prompt = prompts.last().expect("final pass prompt");
    assert!(
        final_prompt
            .iter()
            .any(|m| m.role == "system" && m.content == TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT),
        "final pass includes exhaustion instruction"
    );
}

#[tokio::test]
async fn skipped_tool_calls_still_get_tool_result_messages_in_history() {
    time::pause();
    let delay = Duration::from_secs(4);
    let batch: Vec<ToolCallRequest> = (0..5).map(send_to_agent_call).collect();
    let expected_ids: Vec<String> = batch.iter().map(|c| c.call_id.clone()).collect();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["batch".into(), "final answer".into()],
        vec![batch],
    )
    .with_prompt_capture();
    let probe = stub.clone();

    let (outcome, _) = run_collect_under_paused_clock(request_with(stub, 10, delay)).await;
    let OneTurnOutcome::Completed { .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };

    let prompts = probe.captured_prompts();
    let final_prompt = prompts.last().expect("final pass prompt");
    let assistant_ids = assistant_tool_call_ids(final_prompt);
    assert_eq!(
        assistant_ids, expected_ids,
        "final pass sees every tool call from the assistant turn"
    );
    let result_ids = tool_result_ids(final_prompt);
    assert_eq!(
        result_ids.len(),
        expected_ids.len(),
        "one tool result per tool call id"
    );
    for id in &expected_ids {
        assert!(
            result_ids.contains(id),
            "missing tool result for call id {id}"
        );
    }
    for skipped_id in ["call-3", "call-4"] {
        let content = tool_result_content_for_call(final_prompt, skipped_id)
            .expect("skipped call tool result in final prompt");
        assert_tool_result_timed_out(&content, skipped_id);
    }
}

#[tokio::test]
async fn exhausted_tool_time_budget_runs_final_pass_without_more_tools() {
    time::pause();
    let delay = Duration::from_secs(10);
    let replies = vec!["r1".into(), "r2".into(), "r3".into(), "final answer".into()];
    let tools = (0..3)
        .map(|i| Some(send_to_agent_call(i)))
        .chain([None])
        .collect();
    let stub = StubByokProvider::with_sequential_replies_and_tools(replies, tools)
        .with_prompt_capture()
        .with_tool_offer_capture();
    let probe = stub.clone();

    let (outcome, events) = run_collect_under_paused_clock(request_with(stub, 30, delay)).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "final answer");
    assert_eq!(
        tool_attempts(&events),
        3,
        "only three tool calls fit in a 30 s budget with 10 s simulated work each"
    );

    let offers = probe.captured_tool_offers();
    let final_offer = offers.last().expect("final offer");
    assert!(!tool_offer_allows_model_calls(final_offer));

    let prompts = probe.captured_prompts();
    let final_prompt = prompts.last().expect("final prompt");
    let last = final_prompt.last().expect("non-empty prompt");
    assert_eq!(last.role, "system");
    assert_eq!(last.content, TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT);
}

#[tokio::test]
async fn tool_time_budget_not_reached_behaves_like_before() {
    time::pause();
    let delay = Duration::from_secs(1);
    let budget = AgentToolTimeBudgetSecs::new(300).expect("default range");
    let replies = vec!["r1".into(), "done".into()];
    let tools = vec![Some(send_to_agent_call(0)), None];
    let stub =
        StubByokProvider::with_sequential_replies_and_tools(replies, tools).with_prompt_capture();
    let probe = stub.clone();

    let request = OneTurnRequest {
        conversation_id: "conv-time-budget-ok".into(),
        parent_message_id: "msg-user-budget-ok".into(),
        user_text: "one tool".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "one tool"),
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
        tool_time_budget_secs: budget,
        test_seams: OneTurnTestSeams::with_simulated_tool_delay(delay, None),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };

    let (outcome, events) = run_collect_under_paused_clock(request).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "done");
    assert_eq!(tool_attempts(&events), 1);
    assert!(
        prompts_no_hint(&probe.captured_prompts()),
        "no time-budget hint when budget is not exhausted"
    );
}

fn prompts_no_hint(prompts: &[Vec<krewos_runtime::openai_compat::ChatCompletionMessage>]) -> bool {
    prompts
        .iter()
        .flatten()
        .all(|m| m.content != TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT)
}

fn tool_starts_for_call(events: &[RuntimeEvent], call_id: &str) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                RuntimeEvent::ToolStart(start) if start.call_id == call_id
            )
        })
        .count()
}

fn tool_ends_for_call<'a>(
    events: &'a [RuntimeEvent],
    call_id: &str,
) -> Option<&'a krewos_events::ToolEnd> {
    events.iter().find_map(|e| match e {
        RuntimeEvent::ToolEnd(end) if end.call_id == call_id => Some(end),
        _ => None,
    })
}

#[tokio::test]
async fn skipped_budget_exhausted_tools_emit_no_tool_bus_events() {
    time::pause();
    let delay = Duration::from_secs(4);
    let batch: Vec<ToolCallRequest> = (0..5).map(send_to_agent_call).collect();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["batch".into(), "final answer".into()],
        vec![batch],
    );

    let (outcome, events) = run_collect_under_paused_clock(request_with(stub, 10, delay)).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "final answer");

    for skipped_id in ["call-3", "call-4"] {
        assert_eq!(
            tool_starts_for_call(&events, skipped_id),
            0,
            "skipped {skipped_id} must not publish tool.start"
        );
        assert!(
            tool_ends_for_call(&events, skipped_id).is_none(),
            "skipped {skipped_id} must not publish tool.end"
        );
    }
}
