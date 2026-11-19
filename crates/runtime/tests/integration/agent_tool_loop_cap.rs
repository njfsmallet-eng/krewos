//! Tool loop ceiling: once [`ToolLoopMax`] round-trips are spent, one final tool-less pass
//! produces the reply instead of dropping the tool results on the floor.

use std::time::Duration;

use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::{
    Gateway, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, TOOL_LOOP_EXHAUSTED_SYSTEM_HINT,
    ToolCallRequest, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
    },
    compile_turn_messages, run_one_turn,
};
use serde_json::json;

fn send_to_agent_call(step: usize) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("call-{step}"),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": "Jordan", "message": "ping", "priority": false }),
    }
}

fn request_with(stub: StubByokProvider, tool_loop_max: ToolLoopMax) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-loop-cap".into(),
        parent_message_id: "msg-user-loop-cap".into(),
        user_text: "keep calling tools".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "keep calling tools"),
        byok: Some(ByokCredentials::new("stub", "loop-cap-secret")),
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
        tool_loop_max,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    }
}

async fn run_collect(request: OneTurnRequest) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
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

#[tokio::test]
async fn exhausted_tool_budget_runs_one_final_tool_less_pass() {
    let replies = vec!["r1".into(), "r2".into(), "r3".into(), "final answer".into()];
    let tools = (0..4).map(|i| Some(send_to_agent_call(i))).collect();
    let stub =
        StubByokProvider::with_sequential_replies_and_tools(replies, tools).with_prompt_capture();
    let probe = stub.clone();
    let three = ToolLoopMax::new(3).expect("in range");

    let (outcome, events) = run_collect(request_with(stub, three)).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(
        assistant_text, "final answer",
        "the reply comes from the final pass"
    );
    assert_eq!(
        tool_attempts(&events),
        3,
        "tools run on the 3 budgeted passes only"
    );

    let prompts = probe.captured_prompts();
    assert_eq!(prompts.len(), 4, "3 tool passes + 1 final pass");
    let final_prompt = prompts.last().expect("final prompt");
    let last = final_prompt.last().expect("non-empty prompt");
    assert_eq!(last.role, "system");
    assert_eq!(last.content, TOOL_LOOP_EXHAUSTED_SYSTEM_HINT);
    assert!(
        final_prompt.iter().filter(|m| m.role == "tool").count() == 3,
        "the final pass sees every tool result"
    );
}

#[tokio::test]
async fn reply_without_tool_calls_ends_the_loop_without_final_pass() {
    let replies = vec!["r1".into(), "done".into()];
    let tools = vec![Some(send_to_agent_call(0)), None];
    let stub =
        StubByokProvider::with_sequential_replies_and_tools(replies, tools).with_prompt_capture();
    let probe = stub.clone();

    let (outcome, events) = run_collect(request_with(stub, ToolLoopMax::DEFAULT)).await;

    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("turn must complete, got {outcome:?}");
    };
    assert_eq!(assistant_text, "done");
    assert_eq!(tool_attempts(&events), 1);
    let prompts = probe.captured_prompts();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts
            .iter()
            .flatten()
            .all(|m| m.content != TOOL_LOOP_EXHAUSTED_SYSTEM_HINT),
        "no exhaustion hint when the model stops on its own"
    );
}
