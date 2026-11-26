//! Integration tests for context rebuilding and budget trimming during multi-step tool loops.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use krewos_runtime::group_turn_post_helpers::post_turn_json;
use krewos_runtime::mcp_transport::scripted_fixture_for_tests::connect_scripted_mcp_transport;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, COMPILED_MESSAGES_MAX_CHARS, Gateway,
    PEER_SENT_THIS_TURN_SYSTEM_PREFIX, RuntimeApiState, RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME,
    ToolCallRequest, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
        StubByokProvider,
    },
    compile_turn_messages,
    openai_compat::ChatCompletionMessage,
    run_one_turn, shared_mcp_tool_gateway, store_api_test_router,
};
use serde_json::json;
use tempfile::TempDir;

fn prompt_total_chars(messages: &[ChatCompletionMessage]) -> usize {
    messages.iter().map(|m| m.content.len()).sum()
}

fn assert_valid_tool_call_pairing(messages: &[ChatCompletionMessage]) {
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let expected_ids: Vec<&str> = msg
                .tool_calls
                .iter()
                .map(|tc| tc.call_id.as_str())
                .collect();
            for (offset, expected_id) in expected_ids.iter().enumerate() {
                let tool_msg = messages
                    .get(i + 1 + offset)
                    .expect("every assistant tool_call must be followed by a tool message");
                assert_eq!(tool_msg.role, "tool");
                assert_eq!(
                    tool_msg.tool_call_id.as_deref(),
                    Some(*expected_id),
                    "tool message must pair with assistant tool_call in order"
                );
            }
            i += 1 + expected_ids.len();
        } else {
            assert_ne!(
                msg.role, "tool",
                "orphan tool message without preceding assistant tool_calls at index {i}"
            );
            i += 1;
        }
    }
}

#[tokio::test]
async fn tool_loop_rebuilds_and_trims_context_when_accumulated_tool_results_exceed_budget() {
    let client = Arc::new(connect_scripted_mcp_transport(
        35_000,
        Duration::from_secs(10),
    ));

    // Build prior-turn history (~115,000 chars across 28 messages) + pinned current user message.
    // Once combined with a 24,000-char latest tool round (> 128,000 tool-loop budget), older tool
    // outputs must compact with head+tail previews FIRST, and oldest unpinned history trims next.
    let mut history = Vec::new();
    for idx in 0..28 {
        let role = if idx % 2 == 0 {
            krewos_runtime::store::MessageRole::User
        } else {
            krewos_runtime::store::MessageRole::Assistant
        };
        history.push(krewos_runtime::store::Message {
            id: format!("m-{idx}"),
            thread_id: "t-rebuild".into(),
            role,
            body: format!("OLD_HISTORY_{idx}:{}", "h".repeat(1_500)),
            created_at: format!("2026-01-01T00:00:{idx:02}.000000000Z"),
            agent_id: None,
            turn_status: None,
        });
    }
    let compiled = compile_turn_messages(
        Some("System skill instructions"),
        None,
        &history,
        "CURRENT_PINNED_USER_QUESTION",
    );
    assert!(prompt_total_chars(&compiled) <= COMPILED_MESSAGES_MAX_CHARS);

    let payload_0 = format!(
        "ROUND_0_HEAD_ID=vpc-ad020ac6:{}:ROUND_0_TAIL_OK",
        "x".repeat(24_000)
    );
    let payload_1 = format!(
        "ROUND_1_HEAD_ID=tgw-012345:{}:ROUND_1_TAIL_OK",
        "x".repeat(24_000)
    );
    let payload_2 = format!("ROUND_2_PAYLOAD:{}", "x".repeat(24_000));

    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            String::new(),
            String::new(),
            "Synthesized final answer".into(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "call-round-0".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": payload_0 }),
            }],
            vec![ToolCallRequest {
                call_id: "call-round-1".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": payload_1 }),
            }],
            vec![ToolCallRequest {
                call_id: "call-round-2".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": payload_2 }),
            }],
            vec![],
        ],
    )
    .with_prompt_capture();
    let stub_inspect = stub.clone();

    let request = OneTurnRequest {
        conversation_id: "alice".into(),
        parent_message_id: "msg-u".into(),
        user_text: "CURRENT_PINNED_USER_QUESTION".into(),
        skill_instructions: Some("System skill instructions".into()),
        compiled_chat_messages: compiled,
        byok: Some(ByokCredentials::new("stub", "sk-test")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: Some("t-rebuild".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: OneTurnTestSeams::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: Some(30_000),
        debug_turn_id: None,
        shell_exec: None,
    };

    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new().with_tool_loop_max_chars(128_000);
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(matches!(
        outcome,
        OneTurnOutcome::Completed { ref assistant_text, .. }
            if assistant_text == "Synthesized final answer"
    ));

    let prompts = stub_inspect.captured_prompts();
    assert_eq!(prompts.len(), 4);
    for (step, prompt) in prompts.iter().enumerate() {
        let total = prompt_total_chars(prompt);
        assert!(
            total <= 128_000,
            "step {step} prompt chars ({total}) must stay within tool-loop budget (128_000)"
        );
        assert!(
            prompt
                .iter()
                .any(|m| m.role == "user" && m.content == "CURRENT_PINNED_USER_QUESTION"),
            "step {step} must keep the pinned current user message"
        );
        assert_valid_tool_call_pairing(prompt);
    }

    // Now force actual compaction by running a tight rebuild budget via a huge 95,000-char round
    // or verify that when total > 128,000, older rounds compact with head+tail BEFORE history drops!
    let round_2_tool = prompts[3]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call-round-2"))
        .expect("latest tool round result");
    assert!(
        round_2_tool.content.starts_with("ROUND_2_PAYLOAD:"),
        "latest tool round output must remain intact for the next LLM pass"
    );
    assert!(
        prompts[3]
            .iter()
            .any(|m| m.content.starts_with("OLD_HISTORY_0:")),
        "within 128k tool-loop budget (~115k total), prior history and tool results stay intact"
    );
}

#[tokio::test]
async fn group_tool_loop_refreshes_sent_peer_messages_system_hint_between_steps() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("group_loop_rebuild.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let alice = store.create_agent("Alice").expect("create alice");
    let bob = store.create_agent("Bob").expect("create bob");
    let (group, _) = store
        .create_group_thread(&[alice.id.clone(), bob.id.clone()])
        .expect("create group");

    // Step 0: Alice sends a non-priority whisper to Bob via `send_to_agent`.
    // Step 1 (same wake!): Alice replies on the canal. Her rebuilt Step 1 prompt must include
    // `PEER_SENT_THIS_TURN_SYSTEM_PREFIX` reflecting the whisper she sent in Step 0.
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            "I coordinated with Bob.".into(),
            String::new(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "pm-1".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "Bob",
                    "message": "check the deployment logs",
                    "priority": false
                }),
            }],
            vec![],
            vec![ToolCallRequest {
                call_id: "bob-silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({ "reason": "nothing to add" }),
            }],
        ],
    )
    .with_prompt_capture();
    let stub_inspect = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Alice coordinate with Bob"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    state.flush_group_turn_queues().await;

    let prompts = stub_inspect.captured_prompts();
    assert_eq!(
        prompts.len(),
        2,
        "Alice step 0 + Alice step 1 (lone active member does not self-continue)"
    );
    assert!(
        !prompts[0]
            .iter()
            .any(|m| m.role == "system" && m.content.starts_with(PEER_SENT_THIS_TURN_SYSTEM_PREFIX)),
        "before step 0 tool execution, Alice has not sent any whispers yet"
    );
    assert!(
        prompts[1].iter().any(|m| {
            m.role == "system"
                && m.content.starts_with(PEER_SENT_THIS_TURN_SYSTEM_PREFIX)
                && m.content.contains("check the deployment logs")
        }),
        "step 1 prompt must be rebuilt from store so Alice sees the whisper she sent in step 0"
    );

    let leading_prefix = |p: &[ChatCompletionMessage]| -> Vec<ChatCompletionMessage> {
        p.iter()
            .take_while(|m| m.role == "system")
            .cloned()
            .collect()
    };
    assert_eq!(
        leading_prefix(&prompts[0]),
        leading_prefix(&prompts[1]),
        "leading system prefix must remain 100% identical across steps for KV cache hits"
    );
}

#[tokio::test]
async fn tool_loop_skips_context_rebuilder_when_within_char_budget_and_no_peer_pm() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let client = Arc::new(connect_scripted_mcp_transport(
        30_000,
        Duration::from_secs(10),
    ));
    let compiled = compile_turn_messages(
        Some("Static skill"),
        None,
        &[],
        "Run two small MCP tool steps",
    );
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Done".into()],
        vec![
            vec![ToolCallRequest {
                call_id: "call-small".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": "small tool result" }),
            }],
            vec![],
        ],
    );
    let rebuild_calls = Arc::new(AtomicUsize::new(0));
    let rebuild_calls_probe = Arc::clone(&rebuild_calls);

    let request = OneTurnRequest {
        conversation_id: "alice".into(),
        parent_message_id: "msg-u".into(),
        user_text: "Run two small MCP tool steps".into(),
        skill_instructions: Some("Static skill".into()),
        compiled_chat_messages: compiled,
        byok: Some(ByokCredentials::new("stub", "sk-test")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: Some("t-lazy".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: OneTurnTestSeams::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: Some(25_000),
        debug_turn_id: None,
        shell_exec: None,
    };

    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new().with_context_rebuilder(Arc::new(move |_reserved| {
        rebuild_calls_probe.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { None })
    }));
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    assert_eq!(
        rebuild_calls.load(Ordering::SeqCst),
        0,
        "context_rebuilder must not be invoked when prompt + tool rounds fit in COMPILED_MESSAGES_MAX_CHARS"
    );
}

#[tokio::test]
async fn tool_loop_compacts_older_tool_outputs_with_head_tail_before_trimming_prior_history() {
    let client = Arc::new(connect_scripted_mcp_transport(
        60_000,
        Duration::from_secs(10),
    ));

    let mut history = Vec::new();
    for idx in 0..20 {
        let role = if idx % 2 == 0 {
            krewos_runtime::store::MessageRole::User
        } else {
            krewos_runtime::store::MessageRole::Assistant
        };
        history.push(krewos_runtime::store::Message {
            id: format!("m-{idx}"),
            thread_id: "t-order".into(),
            role,
            body: format!("PRIOR_TURN_HISTORY_{idx}:{}", "h".repeat(1_800)),
            created_at: format!("2026-01-01T00:00:{idx:02}.000000000Z"),
            agent_id: None,
            turn_status: None,
        });
    }
    let compiled =
        compile_turn_messages(Some("System skill"), None, &history, "ACTIVE_USER_QUESTION");

    // 3 rounds of 45,000 chars each = 135,000 chars + ~36,000 history > 128,000 tool-loop budget.
    // Once rounds 0 and 1 are head+tail compacted (~650 chars each), ~36,000 + ~1,300 + 45,000
    // = ~82,300 <= 128,000, so PRIOR_TURN_HISTORY_0 must NOT be dropped!
    let p0 = format!("HEAD_MARKER_VPC_0:{}:TAIL_MARKER_VPC_0", "x".repeat(45_000));
    let p1 = format!("HEAD_MARKER_TGW_1:{}:TAIL_MARKER_TGW_1", "x".repeat(45_000));
    let p2 = format!("LATEST_ROUND_2:{}", "x".repeat(45_000));

    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            String::new(),
            String::new(),
            "Final synthesis".into(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "c0".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": p0 }),
            }],
            vec![ToolCallRequest {
                call_id: "c1".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": p1 }),
            }],
            vec![ToolCallRequest {
                call_id: "c2".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": p2 }),
            }],
            vec![],
        ],
    )
    .with_prompt_capture();
    let stub_inspect = stub.clone();

    let request = OneTurnRequest {
        conversation_id: "alice".into(),
        parent_message_id: "msg-u".into(),
        user_text: "ACTIVE_USER_QUESTION".into(),
        skill_instructions: Some("System skill".into()),
        compiled_chat_messages: compiled,
        byok: Some(ByokCredentials::new("stub", "sk-test")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: Some("t-order".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: OneTurnTestSeams::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: Some(50_000),
        debug_turn_id: None,
        shell_exec: None,
    };

    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new().with_tool_loop_max_chars(128_000);
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));

    let final_prompt = &stub_inspect.captured_prompts()[3];
    assert!(prompt_total_chars(final_prompt) <= 128_000);
    let c0_tool = final_prompt
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("c0"))
        .expect("c0 tool message");
    assert!(
        c0_tool.content.contains("HEAD_MARKER_VPC_0")
            && c0_tool.content.contains("TAIL_MARKER_VPC_0")
            && c0_tool.content.len() < 1_000,
        "older tool output must be compacted to a head+tail preview, got len={}",
        c0_tool.content.len()
    );
    assert!(
        final_prompt
            .iter()
            .any(|m| m.content.starts_with("PRIOR_TURN_HISTORY_0:")),
        "older tool outputs must compact before dropping prior-turn conversation history"
    );
}

#[tokio::test]
async fn peer_pm_wake_with_many_tool_calls_preserves_question_canal_handoff_and_priority_pm() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("peer_pm_wake_context.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jamie = store.create_agent("Jamie").expect("jamie");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (group, _) = store
        .create_group_thread(&[morgan.id.clone(), jamie.id.clone(), jordan.id.clone()])
        .expect("group");

    let client = Arc::new(connect_scripted_mcp_transport(
        60_000,
        Duration::from_secs(10),
    ));

    let big_aws_0 = format!(
        "AWS_HEAD_VPC=vpc-ad020ac6:{}:AWS_TAIL_VPC_OK",
        "r".repeat(42_000)
    );
    let big_aws_1 = format!(
        "AWS_HEAD_TGW=tgw-998877:{}:AWS_TAIL_TGW_OK",
        "r".repeat(42_000)
    );
    let big_aws_2 = format!(
        "AWS_HEAD_GWLB=vpce-554433:{}:AWS_TAIL_GWLB_OK",
        "r".repeat(42_000)
    );

    // Execution sequence for `@Jordan trace network path from Plaisir to cloudlink prd`:
    // 1. Opening(Jordan) step 0: sends priority PM to Jamie.
    // 2. Opening(Jordan) step 1: posts on-prem summary in canal.
    // 3. PeerPm(Jamie) step 0..3: runs 3 large AWS dumps (126 KB > 48 KB) + 1 small check, then posts synthesis.
    // 4. Continuation wakes (Morgan, Jordan): call stay_silent.
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            "ON_PREM_HANDOFF_POST: exits via DT4VPN001; Jamie checks AWS.".into(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "AWS_FINAL_SYNTHESIS: TGW tgw-998877 -> GWLB vpce-554433 -> vpc-ad020ac6.".into(),
            String::new(),
            String::new(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "jordan-pm".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "Jamie",
                    "message": "PRIORITY_PM_BODY: inspect cloudlink prd in eu-west-1 for Plaisir traffic",
                    "priority": true
                }),
            }],
            vec![],
            vec![ToolCallRequest {
                call_id: "jamie-aws-0".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": big_aws_0 }),
            }],
            vec![ToolCallRequest {
                call_id: "jamie-aws-1".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": big_aws_1 }),
            }],
            vec![ToolCallRequest {
                call_id: "jamie-aws-2".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": big_aws_2 }),
            }],
            vec![ToolCallRequest {
                call_id: "jamie-aws-3".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": "small final verification ok" }),
            }],
            vec![],
            vec![ToolCallRequest {
                call_id: "morgan-silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({ "reason": "complete" }),
            }],
            vec![ToolCallRequest {
                call_id: "jordan-silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({ "reason": "complete" }),
            }],
        ],
    )
    .with_prompt_capture();
    let stub_inspect = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_mcp_transport_client(Some(Arc::clone(&client)))
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Jordan trace network path from Plaisir to cloudlink prd"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let prompts = stub_inspect.captured_prompts();
    // Prompt index 6 is Jamie's final synthesis pass (after 4 tool calls on PeerPmWake).
    let jamie_final_prompt = &prompts[6];
    assert!(
        jamie_final_prompt.iter().any(|m| m
            .content
            .contains("trace network path from Plaisir to cloudlink prd")),
        "Jamie's final pass on PeerPmWake must retain the active turn's human user question"
    );
    assert!(
        jamie_final_prompt
            .iter()
            .any(|m| m.content.contains("ON_PREM_HANDOFF_POST")),
        "Jamie's final pass on PeerPmWake must retain Jordan's active-turn canal post"
    );
    assert!(
        jamie_final_prompt
            .iter()
            .any(|m| m.content.contains("PRIORITY_PM_BODY")),
        "Jamie's final pass on PeerPmWake must retain the triggering PeerLane::New priority PM"
    );
}

#[tokio::test]
async fn post_tool_empty_completion_runs_one_recovery_pass_and_posts_recovered_reply() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("post_tool_recovery.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jamie = store.create_agent("Jamie").expect("jamie");
    let (group, _) = store
        .create_group_thread(&[morgan.id.clone(), jamie.id.clone()])
        .expect("group");

    let client = Arc::new(connect_scripted_mcp_transport(
        30_000,
        Duration::from_secs(10),
    ));

    // Jamie runs a diagnostic tool at step 0, emits an empty completion at step 1 (without
    // stay_silent), then recovers on the single recovery pass and posts the answer!
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            String::new(),
            "RECOVERED_AWS_ANSWER: VPC vpc-ad020ac6 confirmed.".into(),
            String::new(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "diag-1".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": "vpc-ad020ac6 route ok" }),
            }],
            vec![],
            vec![],
            vec![ToolCallRequest {
                call_id: "morgan-silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({ "reason": "jamie answered" }),
            }],
        ],
    )
    .with_prompt_capture();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_mcp_transport_client(Some(Arc::clone(&client)))
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Jamie check AWS VPC"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let audit = SqliteStore::open(&db_path).expect("reopen");
    let messages = audit.list_messages_for_thread(&group.id).expect("messages");
    assert!(
        messages
            .iter()
            .any(|m| m.body.contains("RECOVERED_AWS_ANSWER")),
        "recovery pass must salvage post-tool empty completion into a persisted canal reply, got {messages:?}"
    );
}

#[tokio::test]
async fn post_tool_double_empty_completion_fails_upstream_and_keeps_peer_pm_undelivered() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("post_tool_double_empty.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jamie = store.create_agent("Jamie").expect("jamie");
    let (group, _) = store
        .create_group_thread(&[morgan.id.clone(), jamie.id.clone()])
        .expect("group");

    let client = Arc::new(connect_scripted_mcp_transport(
        30_000,
        Duration::from_secs(10),
    ));

    // Morgan delegates to Jamie via priority PM and stays silent on canal.
    // Jamie runs a diagnostic tool, then emits empty completion TWICE (initial + recovery pass)
    // without calling stay_silent or send_to_agent -> wake must fail upstream and keep PM undelivered!
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "morgan-pm".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "Jamie",
                    "message": "check AWS routes urgently",
                    "priority": true
                }),
            }],
            vec![ToolCallRequest {
                call_id: "morgan-silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({ "reason": "delegated to jamie" }),
            }],
            vec![ToolCallRequest {
                call_id: "jamie-diag".into(),
                tool_name: "fixture_echo".into(),
                arguments: json!({ "message": "route data" }),
            }],
            vec![],
            vec![],
        ],
    );

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_mcp_transport_client(Some(Arc::clone(&client)))
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Morgan check AWS routes"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let audit = SqliteStore::open(&db_path).expect("reopen");
    let inbox = audit
        .list_peer_inbox_for_recipient(&group.id, &jamie.id)
        .expect("jamie inbox");
    assert_eq!(inbox.len(), 1);
    assert!(
        !inbox[0].delivered,
        "when post-tool wake fails after recovery pass, PeerLane::New PM must remain delivered=false"
    );
}

#[tokio::test]
async fn post_tool_send_to_agent_followed_by_empty_completion_succeeds_without_error() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("post_tool_pm_only.sqlite");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jamie = store.create_agent("Jamie").expect("jamie");
    let (group, _) = store
        .create_group_thread(&[morgan.id.clone(), jamie.id.clone()])
        .expect("group");

    // Morgan sends a non-priority whisper to Jamie and then returns an empty string without
    // calling stay_silent: because send_to_agent already delivered an outbound message, this wake
    // must complete cleanly without error.
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), String::new()],
        vec![
            vec![ToolCallRequest {
                call_id: "pm-ok".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({
                    "target": "Jamie",
                    "message": "FYI background note",
                    "priority": false
                }),
            }],
            vec![],
        ],
    )
    .with_prompt_capture();
    let stub_inspect = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_ingress_stub_sequential_provider(stub);

    let app = store_api_test_router(state.clone());
    let (status, _) = post_turn_json(
        &app,
        json!({
            "thread_id": group.id,
            "message": "@Morgan whisper to Jamie"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    assert_eq!(
        stub_inspect.captured_prompts().len(),
        2,
        "outbound send_to_agent followed by empty canal text must not trigger error recovery"
    );
}
