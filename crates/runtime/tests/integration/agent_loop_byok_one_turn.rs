//! Agent-loop BYOK one turn on [`RuntimeEventBus`] (contract tests).

use std::time::Duration;

use futures::StreamExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::ToolLoopMax;
use krewos_runtime::{
    RuntimeEventBus,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
        assistant_message_delta, idle_agent_status, missing_byok_agent_status,
        running_agent_status,
    },
    compile_turn_messages, run_one_turn,
};

/// Sentinel mimicking a user-supplied key — must never leak to bus JSON or debug output.
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const AGENT: &str = "conv-red-byok";
const THREAD: &str = "thread-red-byok";

fn sample_request(byok: Option<ByokCredentials>) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-red-byok".into(),
        parent_message_id: "msg-user-red".into(),
        user_text: "hello agent".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "hello agent"),
        byok,
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply("assistant-red-reply")),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: Some("thread-red-byok".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    }
}

async fn run_turn_and_collect_events(
    bus: &RuntimeEventBus,
    request: OneTurnRequest,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let mut sub = Box::pin(bus.subscribe());
    let outcome = run_one_turn(bus, None, request).await;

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

    (outcome, events)
}

fn assert_no_secret_material(events: &[RuntimeEvent], secret: &str) {
    for event in events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert!(
            !wire.contains(secret),
            "bus event must not contain BYOK secret material, got wire: {wire}"
        );
        let debug = format!("{event:?}");
        assert!(
            !debug.contains(secret),
            "Debug of bus event must not contain BYOK secret, got: {debug}"
        );
    }
}

#[tokio::test]
async fn missing_byok_fail_closed_publishes_agent_status_error_only() {
    let bus = RuntimeEventBus::new();
    let request = sample_request(None);
    let expected = missing_byok_agent_status().with_agent_scope(AGENT, Some(THREAD));

    let (outcome, events) = run_turn_and_collect_events(&bus, request).await;

    assert_eq!(outcome, OneTurnOutcome::RefusedMissingByok);
    assert_eq!(
        events,
        vec![expected],
        "missing BYOK must publish exactly one agent.status error (byok_required), no other bus events"
    );
    if let RuntimeEvent::AgentStatus(status) = &events[0] {
        assert_eq!(status.state, AgentState::Error);
        assert_eq!(status.detail, "byok_required");
    } else {
        panic!("fail-closed bus payload must be agent.status only, got: {events:?}");
    }
}

#[tokio::test]
async fn one_turn_with_byok_publishes_running_then_message_delta() {
    let bus = RuntimeEventBus::new();
    let byok = ByokCredentials::new("openrouter", TEST_BYOK_SECRET);
    let request = sample_request(Some(byok));

    let (outcome, events) = run_turn_and_collect_events(&bus, request).await;

    let OneTurnOutcome::Completed {
        assistant_message_id,
        assistant_text,
        assistant_message_created_at,
    } = outcome
    else {
        panic!("BYOK one turn must complete, got: {outcome:?}");
    };
    assert_eq!(assistant_text, "assistant-red-reply");
    assert_eq!(assistant_message_created_at, None);
    assert!(
        assistant_message_id.starts_with("msg-"),
        "assistant message id must be a generated id, got {assistant_message_id}"
    );
    assert_ne!(assistant_message_id, "msg-assistant-red");

    let running = running_agent_status().with_agent_scope(AGENT, Some(THREAD));
    let expected_delta = assistant_message_delta(
        "conv-red-byok",
        "msg-user-red",
        assistant_message_id.as_str(),
        "assistant-red-reply",
    )
    .with_agent_scope(AGENT, Some(THREAD));

    assert!(
        events.iter().any(|e| e == &running),
        "turn must publish agent.status running before deltas, got: {events:?}"
    );
    assert!(
        events.iter().any(|e| e == &expected_delta),
        "turn must publish assistant message.delta from stub provider, got: {events:?}"
    );

    let running_idx = events
        .iter()
        .position(|e| e == &running)
        .expect("running status");
    let delta_idx = events
        .iter()
        .position(|e| e == &expected_delta)
        .expect("message delta");
    assert!(
        running_idx < delta_idx,
        "agent.status running must precede message.delta, order: {events:?}"
    );

    assert_no_secret_material(&events, TEST_BYOK_SECRET);
}

#[tokio::test]
async fn one_turn_with_byok_completes_with_assistant_message_id() {
    let bus = RuntimeEventBus::new();
    let byok = ByokCredentials::new("openrouter", TEST_BYOK_SECRET);
    let request = sample_request(Some(byok));

    let outcome = run_one_turn(&bus, None, request).await;
    let OneTurnOutcome::Completed {
        assistant_message_id,
        assistant_text,
        assistant_message_created_at,
    } = outcome
    else {
        panic!("expected completed turn, got: {outcome:?}");
    };
    assert_eq!(assistant_text, "assistant-red-reply");
    assert_eq!(assistant_message_created_at, None);
    assert!(assistant_message_id.starts_with("msg-"));
    assert_ne!(assistant_message_id, "msg-assistant-red");
}

#[tokio::test]
async fn byok_api_key_never_appears_on_published_runtime_events() {
    let bus = RuntimeEventBus::new();
    let byok = ByokCredentials::new("openrouter", TEST_BYOK_SECRET);
    let request = sample_request(Some(byok));

    let (_outcome, events) = run_turn_and_collect_events(&bus, request).await;

    assert_no_secret_material(&events, TEST_BYOK_SECRET);

    for event in &events {
        if let RuntimeEvent::AgentStatus(status) = event {
            assert_ne!(
                status.state,
                AgentState::Error,
                "successful BYOK turn must not end in error status on the happy path"
            );
        }
    }
}

#[test]
fn byok_credentials_debug_never_surfaces_api_key() {
    let creds = ByokCredentials::new("openrouter", TEST_BYOK_SECRET);
    let debug = format!("{creds:?}");
    assert!(
        !debug.contains(TEST_BYOK_SECRET),
        "Debug must redact api_key, got: {debug}"
    );
    assert!(debug.contains("openrouter"));
    assert!(debug.contains("<redacted>"));
}

#[tokio::test]
async fn one_turn_lifecycle_is_running_delta_idle_all_scoped_to_the_agent_and_thread() {
    let bus = RuntimeEventBus::new();
    let byok = ByokCredentials::new("openrouter", TEST_BYOK_SECRET);
    let (outcome, events) = run_turn_and_collect_events(&bus, sample_request(Some(byok))).await;
    let OneTurnOutcome::Completed {
        assistant_message_id,
        ..
    } = outcome
    else {
        panic!("expected completed turn, got: {outcome:?}");
    };

    let expected = vec![
        running_agent_status().with_agent_scope(AGENT, Some(THREAD)),
        assistant_message_delta(
            "conv-red-byok",
            "msg-user-red",
            assistant_message_id.as_str(),
            "assistant-red-reply",
        )
        .with_agent_scope(AGENT, Some(THREAD)),
        idle_agent_status().with_agent_scope(AGENT, Some(THREAD)),
    ];
    assert_eq!(events, expected);
    for event in &events {
        assert_eq!(event.agent_scope(), Some((AGENT, Some(THREAD))));
    }
}
