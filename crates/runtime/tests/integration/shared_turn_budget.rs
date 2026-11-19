//! Integration tests for shared per-turn budgets (`SharedTurnBudget`, `TurnToolCallsMax`,
//! and cross-wake time/call accumulation).

use std::time::Duration;

use axum::http::StatusCode;
use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::group_turn_post_helpers::post_turn_json;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, RuntimeApiState, RuntimeEventBus, SEND_DM_TO_USER_TOOL_NAME,
    SEND_TO_AGENT_TOOL_NAME, TOOL_TIME_BUDGET_EXHAUSTED_TOOL_RESULT, ToolCallRequest, ToolLoopMax,
    TurnLimits, TurnToolCallsMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
        SharedTurnBudget, StubByokProvider, TOOL_CALL_BUDGET_EXHAUSTED_TOOL_RESULT,
        TOOL_LOOP_EXHAUSTED_SYSTEM_HINT,
    },
    compile_turn_messages, run_one_turn, store_api_test_router, tool_offer_allows_model_calls,
};
use serde_json::json;
use tempfile::TempDir;

fn send_to_agent_call(call_id: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.to_string(),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": "Jordan", "message": "ping", "priority": false }),
    }
}

fn base_request(stub: StubByokProvider, test_seams: OneTurnTestSeams) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "conv-shared-budget".into(),
        parent_message_id: "msg-user-shared-budget".into(),
        user_text: "run tools".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "run tools"),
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
        test_seams,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    }
}

async fn collect_bus_events(
    bus: &RuntimeEventBus,
    mut sub: std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
) -> Vec<RuntimeEvent> {
    let _ = bus;
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(50), sub.as_mut().next()).await
    {
        events.push(event);
    }
    events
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

#[tokio::test]
async fn shared_turn_budget_caps_tool_calls_within_a_single_batch_and_withholds_tools_on_next_pass()
{
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Final answer after call cap".into()],
        vec![
            vec![
                send_to_agent_call("call-1"),
                send_to_agent_call("call-2"),
                send_to_agent_call("call-3"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture()
    .with_tool_offer_capture();
    let stub_inspect = stub.clone();

    let budget = SharedTurnBudget::new(
        Duration::from_secs(60),
        TurnToolCallsMax::new(2).expect("valid TurnToolCallsMax"),
    );
    let bus = RuntimeEventBus::new();
    let sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new().with_shared_turn_budget(budget.clone());

    let outcome = run_one_turn(
        &bus,
        Some(&mut gateway),
        base_request(stub, OneTurnTestSeams::default()),
    )
    .await;
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed { ref assistant_text, .. }
            if assistant_text == "Final answer after call cap"
    ));

    let events = collect_bus_events(&bus, sub).await;
    assert!(
        bus_events_for_call(&events, "call-1") > 0,
        "call-1 should execute within the 2-call budget"
    );
    assert!(
        bus_events_for_call(&events, "call-2") > 0,
        "call-2 should execute within the 2-call budget"
    );
    assert_eq!(
        bus_events_for_call(&events, "call-3"),
        0,
        "call-3 exceeds TurnToolCallsMax(2) and must be skipped without bus events"
    );
    assert_eq!(budget.used_tool_calls(), 2);
    assert!(budget.is_calls_exhausted());

    let offers = stub_inspect.captured_tool_offers();
    assert_eq!(offers.len(), 2, "step 0 + final tool-less pass");
    assert!(tool_offer_allows_model_calls(&offers[0]));
    assert!(
        !tool_offer_allows_model_calls(&offers[1]),
        "step 1 must withhold tools once TurnToolCallsMax is exhausted"
    );

    let prompts = stub_inspect.captured_prompts();
    let final_prompt = &prompts[1];
    let call_3_result = final_prompt
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call-3"))
        .map(|m| m.content.as_str());
    assert_eq!(
        call_3_result,
        Some(TOOL_CALL_BUDGET_EXHAUSTED_TOOL_RESULT),
        "skipped call-3 must still receive a paired tool result for wire validity"
    );
    assert!(
        final_prompt
            .iter()
            .any(|m| m.role == "system" && m.content == TOOL_LOOP_EXHAUSTED_SYSTEM_HINT),
        "final pass must include TOOL_LOOP_EXHAUSTED_SYSTEM_HINT"
    );
}

#[tokio::test(start_paused = true)]
async fn shared_turn_budget_accumulates_time_across_wakes() {
    let budget = SharedTurnBudget::new(
        Duration::from_secs(2),
        TurnToolCallsMax::new(10).expect("valid TurnToolCallsMax"),
    );

    // Wake 1 spends 1.6s across two 800ms tool calls.
    let stub_wake_1 = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Wake 1 done".into()],
        vec![
            vec![
                send_to_agent_call("w1-call-1"),
                send_to_agent_call("w1-call-2"),
            ],
            vec![],
        ],
    );
    let bus = RuntimeEventBus::new();
    let mut gw_1 = Gateway::new().with_shared_turn_budget(budget.clone());
    let outcome_1 = run_one_turn(
        &bus,
        Some(&mut gw_1),
        base_request(
            stub_wake_1,
            OneTurnTestSeams::with_simulated_tool_delay(Duration::from_millis(800), None),
        ),
    )
    .await;
    assert!(matches!(outcome_1, OneTurnOutcome::Completed { .. }));
    assert_eq!(
        budget.remaining_time(),
        Duration::from_millis(400),
        "wake 1 should leave only 400ms in the shared 2s turn budget"
    );

    // Wake 2 attempts two 800ms tool calls: the first times out at 400ms, the second is skipped.
    let stub_wake_2 = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Wake 2 done".into()],
        vec![
            vec![
                send_to_agent_call("w2-call-1"),
                send_to_agent_call("w2-call-2"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let stub_wake_2_inspect = stub_wake_2.clone();
    let sub = Box::pin(bus.subscribe());
    let mut gw_2 = Gateway::new().with_shared_turn_budget(budget.clone());
    let outcome_2 = run_one_turn(
        &bus,
        Some(&mut gw_2),
        base_request(
            stub_wake_2,
            OneTurnTestSeams::with_simulated_tool_delay(Duration::from_millis(800), None),
        ),
    )
    .await;
    assert!(matches!(outcome_2, OneTurnOutcome::Completed { .. }));
    assert!(budget.is_time_exhausted());

    let events = collect_bus_events(&bus, sub).await;
    assert_eq!(
        bus_events_for_call(&events, "w2-call-2"),
        0,
        "w2-call-2 must be skipped once w2-call-1 exhausts the remaining 400ms"
    );
    let prompts = stub_wake_2_inspect.captured_prompts();
    let w2_call_1_result = prompts[1]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("w2-call-1"))
        .map(|m| m.content.as_str())
        .expect("w2-call-1 tool result");
    assert!(
        w2_call_1_result.contains("timeout"),
        "w2-call-1 should time out after the remaining 400ms, got: {w2_call_1_result}"
    );
    let w2_call_2_result = prompts[1]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("w2-call-2"))
        .map(|m| m.content.as_str());
    assert_eq!(
        w2_call_2_result,
        Some(TOOL_TIME_BUDGET_EXHAUSTED_TOOL_RESULT)
    );
}

#[tokio::test]
async fn group_ingress_turn_enforces_turn_tool_calls_max_across_member_wakes() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("group_shared_budget.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let alice = store.create_agent("Alice").expect("create alice");
    let bob = store.create_agent("Bob").expect("create bob");
    let (group, _) = store
        .create_group_thread(&[alice.id.clone(), bob.id.clone()])
        .expect("create group");

    let limits = TurnLimits {
        turn_tool_calls_max: TurnToolCallsMax::new(2).expect("valid TurnToolCallsMax"),
        ..TurnLimits::default()
    };

    // Wake 1 (Alice): calls `send_dm_to_user` twice in one batch (consuming all 2 calls of the turn), then replies "Alice done".
    // Wake 2 (Bob): receives ToolOffer::Withheld on step 0 because the shared turn call budget is already exhausted,
    // so Bob's single pass replies "Bob done" without executing a 3rd `send_dm_to_user` call.
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Alice done".into(), "Bob done".into()],
        vec![
            vec![
                ToolCallRequest {
                    call_id: "alice-dm-1".into(),
                    tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
                    arguments: json!({ "message": "dm one" }),
                },
                ToolCallRequest {
                    call_id: "alice-dm-2".into(),
                    tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
                    arguments: json!({ "message": "dm two" }),
                },
            ],
            vec![],
            vec![ToolCallRequest {
                call_id: "bob-dm-1".into(),
                tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
                arguments: json!({ "message": "dm three" }),
            }],
        ],
    )
    .with_tool_offer_capture();
    let stub_inspect = stub.clone();

    let bus = RuntimeEventBus::new();
    let sub = Box::pin(bus.subscribe());
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus.clone(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_turn_limits(limits)
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Alice @Bob check tools"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    state.flush_group_turn_queues().await;

    let events = collect_bus_events(&bus, sub).await;
    assert!(bus_events_for_call(&events, "alice-dm-1") > 0);
    assert!(bus_events_for_call(&events, "alice-dm-2") > 0);
    assert_eq!(
        bus_events_for_call(&events, "bob-dm-1"),
        0,
        "Bob's wake must not execute a 3rd tool call once Alice spent TurnToolCallsMax(2)"
    );
    let offers = stub_inspect.captured_tool_offers();
    assert!(offers.len() >= 3, "Alice pass 0, Alice pass 1, Bob pass 0+");
    assert!(tool_offer_allows_model_calls(&offers[0]));
    for (idx, offer) in offers.iter().enumerate().skip(1) {
        assert!(
            !tool_offer_allows_model_calls(offer),
            "pass {idx} must withhold tools once TurnToolCallsMax(2) is spent across the turn"
        );
    }
}
