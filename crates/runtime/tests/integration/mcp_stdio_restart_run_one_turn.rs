//! Stdio MCP restart budgeting through [`run_one_turn`] (explicit per-turn wake tokens).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use krewos_runtime::{
    Gateway, McpServerEndpoint, McpTransportClient, ResolvedMcpServer, RuntimeEventBus,
    ToolCallRequest, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
        shared_mcp_tool_gateway,
    },
    compile_turn_messages, run_one_turn,
};
use serde_json::json;
use tokio::sync::Barrier;

const FIXTURE_ECHO: &str = "fixture_echo";

fn unique_paths(label: &str) -> (PathBuf, PathBuf) {
    let base = crate::test_temp_dir().join(format!(
        "krewos_mcp_run_turn_{label}_{}",
        std::process::id()
    ));
    (
        base.with_extension("counter"),
        base.with_extension("restart_log"),
    )
}

fn restart_spawn_count(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .map(|content| content.lines().filter(|line| !line.is_empty()).count())
        .unwrap_or(0)
}

fn python_bin() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}

fn generational_client(
    counter: &std::path::Path,
    restart_log: &std::path::Path,
) -> Arc<McpTransportClient> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mcp_stdio_generational_exit_stdio.py");
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            approved_tools: None,
            name: "generational".into(),
            endpoint: McpServerEndpoint::Stdio {
                command: python_bin(),
                args: vec![
                    script.to_string_lossy().into_owned(),
                    counter.to_string_lossy().into_owned(),
                    "1".into(),
                    restart_log.to_string_lossy().into_owned(),
                ],
                env: HashMap::new(),
            },
        }],
        krewos_runtime::McpClientSettings::default(),
    )
    .expect("connect generational stdio fixture");
    Arc::new(client)
}

fn echo_call(call_id: impl Into<String>) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: FIXTURE_ECHO.into(),
        arguments: json!({}),
    }
}

fn tool_results_contain_abandoned(tool_results: &[String]) -> bool {
    tool_results.iter().any(|body| {
        body.contains("\"error\":\"mcp_server_abandoned\"") || body.contains("mcp_server_abandoned")
    })
}

async fn run_turn_two_echo_calls(client: Arc<McpTransportClient>, turn_label: &str) -> Vec<String> {
    let batch = vec![
        echo_call(format!("{turn_label}-1")),
        echo_call(format!("{turn_label}-2")),
    ];
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![batch],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let request = OneTurnRequest {
        conversation_id: "conv-mcp-restart".into(),
        parent_message_id: "msg-user".into(),
        user_text: "call mcp".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "call mcp"),
        byok: Some(ByokCredentials::new("stub", "restart-secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(client.clone())),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: None,
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(
        matches!(outcome, OneTurnOutcome::Completed { .. }),
        "turn must complete: {outcome:?}"
    );
    probe
        .captured_prompts()
        .into_iter()
        .flatten()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.clone())
        .collect()
}

#[tokio::test]
async fn run_one_turn_stdio_dies_on_call_never_abandoned_one_spawn_per_turn() {
    let (counter, restart_log) = unique_paths("call_die_five_turns");
    let _ = std::fs::remove_file(&counter);
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mcp_stdio_generational_exit_stdio.py");
    let client = Arc::new(
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                approved_tools: None,
                name: "call_die".into(),
                endpoint: McpServerEndpoint::Stdio {
                    command: python_bin(),
                    args: vec![
                        script.to_string_lossy().into_owned(),
                        counter.to_string_lossy().into_owned(),
                        "10_000".into(),
                        restart_log.to_string_lossy().into_owned(),
                    ],
                    env: HashMap::new(),
                },
            }],
            krewos_runtime::McpClientSettings::default(),
        )
        .expect("connect call-die stdio fixture"),
    );

    for turn in 0..5u32 {
        let spawns_before = restart_spawn_count(&restart_log);
        let tool_results = run_turn_two_echo_calls(client.clone(), &format!("cd{turn}")).await;
        let spawns_after = restart_spawn_count(&restart_log);
        assert_eq!(
            spawns_after - spawns_before,
            1,
            "turn {turn} must respawn stdio once after tools/call death"
        );
        assert!(
            !tool_results_contain_abandoned(&tool_results),
            "call-time death must not count toward abandon: {tool_results:?}"
        );
    }
}

#[tokio::test]
async fn run_one_turn_generational_stdio_one_spawn_per_turn_then_abandon() {
    let (counter, restart_log) = unique_paths("four_turn_abandon");
    let _ = std::fs::remove_file(&counter);
    let client = generational_client(&counter, &restart_log);
    assert_eq!(
        restart_spawn_count(&restart_log),
        1,
        "initial connect spawns once"
    );

    for turn in 0..4u32 {
        let spawns_before = restart_spawn_count(&restart_log);
        let tool_results = run_turn_two_echo_calls(client.clone(), &format!("t{turn}")).await;
        let spawns_after = restart_spawn_count(&restart_log);
        let delta = spawns_after - spawns_before;
        if turn < 3 {
            assert_eq!(
                delta, 1,
                "turn {turn} should spawn exactly one stdio restart"
            );
        } else {
            assert_eq!(delta, 0, "abandoned server must not spawn on turn {turn}");
            assert!(
                tool_results_contain_abandoned(&tool_results),
                "model must see abandonment on turn 4: {tool_results:?}"
            );
        }
    }
}

/// After priming a dead generational stdio server, three barrier-synchronized
/// `run_one_turn` calls add exactly two restart spawns (not three). Wake-token
/// isolation across concurrent turns is covered by
/// `stdio_interleaved_wake_tokens_a_b_a_spawn_twice` in `mcp_transport` unit tests.
#[tokio::test]
async fn barrier_synced_run_one_turns_after_prime_add_two_restart_spawns() {
    let (counter, restart_log) = unique_paths("concurrent_turns");
    let _ = std::fs::remove_file(&counter);
    let client = generational_client(&counter, &restart_log);
    let _ = run_turn_two_echo_calls(client.clone(), "prime").await;
    let spawns_after_prime = restart_spawn_count(&restart_log);

    let barrier = Arc::new(Barrier::new(3));
    let client_a = client.clone();
    let client_b = client.clone();
    let client_c = client.clone();
    let gate = barrier.clone();

    let task_a_first = tokio::spawn(async move {
        gate.wait().await;
        run_turn_two_echo_calls(client_a, "overlap-a1").await
    });
    let gate_b = barrier.clone();
    let task_b = tokio::spawn(async move {
        gate_b.wait().await;
        run_turn_two_echo_calls(client_b, "overlap-b").await
    });
    let gate_c = barrier.clone();
    let task_a_second = tokio::spawn(async move {
        gate_c.wait().await;
        run_turn_two_echo_calls(client_c, "overlap-a2").await
    });

    let (results_a1, results_b, results_a2) = tokio::join!(task_a_first, task_b, task_a_second);
    let _ = (results_a1.unwrap(), results_b.unwrap(), results_a2.unwrap());

    let delta = restart_spawn_count(&restart_log) - spawns_after_prime;
    assert_eq!(
        delta, 2,
        "three synchronized turns after prime must add exactly two stdio restart spawns"
    );
}

#[tokio::test]
async fn run_one_turn_fail_then_success_resets_stdio_failure_counter() {
    let (counter, restart_log) = unique_paths("fail_fail_ok_fail_fail");
    let _ = std::fs::remove_file(&counter);
    let client = generational_client(&counter, &restart_log);
    let connect_spawns = restart_spawn_count(&restart_log);
    assert_eq!(connect_spawns, 1);

    let mut all_tool_results: Vec<String> = Vec::new();
    let turn_labels = ["fail-1", "fail-2", "success", "fail-3", "fail-4"];

    for (idx, label) in turn_labels.iter().enumerate() {
        if *label == "success" {
            let _ = std::fs::remove_file(&counter);
        }
        let spawns_before = restart_spawn_count(&restart_log);
        let tool_results = run_turn_two_echo_calls(client.clone(), label).await;
        all_tool_results.extend(tool_results);
        let spawns_after = restart_spawn_count(&restart_log);
        if *label == "success" {
            assert_eq!(
                spawns_after - spawns_before,
                1,
                "success turn should spawn one working stdio process"
            );
        } else {
            assert_eq!(
                spawns_after - spawns_before,
                1,
                "failed restart turn {idx} should spawn exactly once"
            );
        }
    }

    assert!(
        !tool_results_contain_abandoned(&all_tool_results),
        "five-turn fail/fail/success/fail/fail must never abandon: {all_tool_results:?}"
    );
    assert_eq!(
        restart_spawn_count(&restart_log),
        connect_spawns + 5,
        "connect plus one restart spawn per turn"
    );
}
