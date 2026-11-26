//! Shared MCP soft bar: Cursor `mcp.json`, catalog client, tool loop, truncation.

use crate::rmcp_http_fixture;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, routing::post};
use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::{
    Gateway, KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    McpCallTimeout, McpClientSettings, McpInvokeOutcome, McpServerEndpoint, McpTransportClient,
    ResolvedMcpServer, RuntimeEventBus, ToolCallRequest, ToolLoopMax, TurnLimits, TurnLimitsError,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
        TOOL_LOOP_EXHAUSTED_SYSTEM_HINT, shared_mcp_tool_gateway,
    },
    compile_turn_messages, parse_mcp_config, run_one_turn, truncate_mcp_tool_result_text,
};
use rmcp_http_fixture::spawn_rmcp_http_fixture;
use serde_json::json;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn stdio_script_endpoint(script: &str) -> McpServerEndpoint {
    McpServerEndpoint::Stdio {
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec![fixture_path(script).to_string_lossy().into_owned()],
        env: HashMap::new(),
    }
}

fn connect_stdio_catalog(servers: Vec<(&str, &str)>) -> Arc<McpTransportClient> {
    let resolved = servers
        .into_iter()
        .map(|(name, script)| ResolvedMcpServer {
            approved_tools: None,
            name: name.to_string(),
            endpoint: stdio_script_endpoint(script),
        })
        .collect();
    Arc::new(
        McpTransportClient::connect_catalog(resolved, McpClientSettings::default())
            .expect("stdio catalog connect"),
    )
}

fn clock_call(id: &str, timezone: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: id.into(),
        tool_name: "clock".into(),
        arguments: json!({ "timezone": timezone }),
    }
}

fn read_page_call(id: &str, url: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: id.into(),
        tool_name: "read_page".into(),
        arguments: json!({ "url": url }),
    }
}

async fn run_mcp_turn(
    client: Arc<McpTransportClient>,
    stub: StubByokProvider,
    tool_loop_max: ToolLoopMax,
    mcp_result_max: usize,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let mcp_openai = client.openai_tools_wire();
    let request = OneTurnRequest {
        conversation_id: "agent-mcp-soft".into(),
        parent_message_id: "msg-user".into(),
        user_text: "use mcp".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "use mcp"),
        byok: Some(ByokCredentials::new("stub", "secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(client)),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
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
        mcp_openai_tools: mcp_openai,
        mcp_tool_result_max_chars: Some(mcp_result_max),
        debug_turn_id: None,
        shell_exec: None,
    };
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), sub.as_mut().next()).await
    {
        events.push(event);
    }
    (outcome, events)
}

#[test]
fn catalog_stdio_clock_registers_tool() {
    let client = connect_stdio_catalog(vec![("clock", "mcp_clock_stdio.py")]);
    assert!(client.has_tool("clock"));
    assert!(client.openai_tools_wire().is_some());
}

#[test]
fn mcp_config_rejects_empty_server_name() {
    let json = r#"{"mcpServers":{"":{"command":"python3"}}}"#;
    let err = parse_mcp_config(json).expect_err("empty name");
    assert!(err.to_string().contains("empty"));
}

#[test]
fn mcp_config_rejects_unknown_top_level_key() {
    let json = r#"{"mcpServers":{},"proxy":"http://bad"}"#;
    let err = parse_mcp_config(json).expect_err("unknown key");
    assert!(err.to_string().contains("unknown key"));
}

#[test]
fn mcp_config_rejects_command_and_url_together() {
    let json = r#"{"mcpServers":{"x":{"command":"c","url":"http://x"}}}"#;
    assert!(parse_mcp_config(json).is_err());
}

#[test]
fn truncate_marker_rules() {
    let short = "x".repeat(8000);
    assert!(!truncate_mcp_tool_result_text(&short, 8000).contains("[truncated]"));
    let long = format!("HEAD-{}TAIL", "y".repeat(8001));
    let cut = truncate_mcp_tool_result_text(&long, 8000);
    assert!(cut.ends_with("\n[truncated]"));
    assert!(cut.starts_with("HEAD-"));
    assert!(cut.contains("TAIL\n[truncated]"));
    assert!(cut.contains("truncated"));
    assert!(cut.chars().count() <= 8000 + "\n[truncated]".chars().count());
}

#[test]
fn truncate_counts_unicode_scalars_not_bytes() {
    let exact = "é".repeat(8000);
    assert_eq!(truncate_mcp_tool_result_text(&exact, 8000), exact);
    assert!(!truncate_mcp_tool_result_text(&exact, 8000).contains("[truncated]"));

    let one_over = "é".repeat(8001);
    let cut = truncate_mcp_tool_result_text(&one_over, 8000);
    assert!(cut.ends_with("\n[truncated]"));
    assert!(cut.contains("8001 chars"));
    assert!(cut.chars().count() <= 8000 + "\n[truncated]".chars().count());
}

fn mcp_result_max_lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let owned: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| {
        owned
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }
}

#[test]
fn mcp_tool_result_max_env_bounds() {
    let err_255 = TurnLimits::from_lookup(mcp_result_max_lookup(&[(
        KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
        "255",
    )]));
    assert!(matches!(err_255, Err(TurnLimitsError::OutOfRange { .. })));

    let err_100001 = TurnLimits::from_lookup(mcp_result_max_lookup(&[(
        KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
        "100001",
    )]));
    assert!(matches!(
        err_100001,
        Err(TurnLimitsError::OutOfRange { .. })
    ));

    let at_256 = TurnLimits::from_lookup(mcp_result_max_lookup(&[(
        KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
        "256",
    )]))
    .expect("256 accepted");
    assert_eq!(at_256.mcp_tool_result_max_chars, 256);

    let at_100000 = TurnLimits::from_lookup(mcp_result_max_lookup(&[(
        KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
        "100000",
    )]))
    .expect("100000 accepted");
    assert_eq!(at_100000.mcp_tool_result_max_chars, 100_000);

    let absent = TurnLimits::from_lookup(mcp_result_max_lookup(&[])).expect("absent");
    assert_eq!(
        absent.mcp_tool_result_max_chars,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT
    );

    let blank = TurnLimits::from_lookup(mcp_result_max_lookup(&[(
        KREWOS_MCP_TOOL_RESULT_MAX_CHARS_ENV,
        "  ",
    )]))
    .expect("blank");
    assert_eq!(
        blank.mcp_tool_result_max_chars,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT
    );
}

#[tokio::test]
async fn case1_two_clock_calls_one_pass_no_mid_canal() {
    let client = connect_stdio_catalog(vec![("clock", "mcp_clock_stdio.py")]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "Paris and Tokyo noted".into()],
        vec![
            vec![
                clock_call("c1", "Europe/Paris"),
                clock_call("c2", "Asia/Tokyo"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let (outcome, events) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("expected completed, got {outcome:?}");
    };
    assert_eq!(assistant_text, "Paris and Tokyo noted");
    let deltas = events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::MessageDelta(_)))
        .count();
    assert_eq!(deltas, 1, "only the final canal line is published");
    let prompts = probe.captured_prompts();
    assert_eq!(prompts.len(), 2);
    let tool_msgs = prompts[1].iter().filter(|m| m.role == "tool").count();
    assert_eq!(
        tool_msgs, 2,
        "both clock results land before the second model pass"
    );
}

#[tokio::test]
async fn case2_clock_then_read_page_one_canal_line() {
    let client = connect_stdio_catalog(vec![
        ("clock", "mcp_clock_stdio.py"),
        ("reader", "mcp_read_page_stdio.py"),
    ]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "done".into()],
        vec![
            vec![
                clock_call("c1", "Europe/Paris"),
                read_page_call("p1", "https://example.test/page"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let (outcome, events) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("expected completed");
    };
    assert_eq!(assistant_text, "done");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::MessageDelta(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn case3_three_read_page_calls_one_pass() {
    let client = connect_stdio_catalog(vec![("reader", "mcp_read_page_stdio.py")]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "three titles".into()],
        vec![
            vec![
                read_page_call("p1", "https://a.test/1"),
                read_page_call("p2", "https://a.test/2"),
                read_page_call("p3", "https://a.test/3"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let (outcome, _) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    let prompts = probe.captured_prompts();
    assert_eq!(prompts[1].iter().filter(|m| m.role == "tool").count(), 3);
}

#[tokio::test]
async fn case4_long_page_truncated_short_canal_reply() {
    let client = connect_stdio_catalog(vec![("reader", "mcp_read_page_stdio.py")]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "short reply".into()],
        vec![
            vec![read_page_call("p1", "https://example.test/long")],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let (outcome, _) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("expected completed");
    };
    assert_eq!(assistant_text, "short reply");
    let tool_body = probe.captured_prompts()[1]
        .iter()
        .find(|m| m.role == "tool")
        .expect("tool result")
        .content
        .clone();
    assert!(tool_body.ends_with("\n[truncated]"));
    assert!(tool_body.contains("truncated"));
    assert!(
        tool_body.chars().count()
            <= MCP_TOOL_RESULT_MAX_CHARS_DEFAULT + "\n[truncated]".chars().count()
    );
}

#[tokio::test]
async fn case5_two_long_pages_two_separate_cuts() {
    let client = connect_stdio_catalog(vec![("reader", "mcp_read_page_stdio.py")]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "ok".into()],
        vec![
            vec![
                read_page_call("p1", "https://example.test/long"),
                read_page_call("p2", "https://example.test/long"),
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let (_, _) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let tool_bodies: Vec<_> = probe.captured_prompts()[1]
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(tool_bodies.len(), 2);
    for body in tool_bodies {
        assert!(body.ends_with("\n[truncated]"));
        assert!(!body.contains("L".repeat(60_000).as_str()));
    }
}

#[tokio::test]
async fn case6_short_page_no_truncation_marker() {
    let client = connect_stdio_catalog(vec![("reader", "mcp_read_page_stdio.py")]);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["".into(), "ok".into()],
        vec![
            vec![read_page_call("p1", "https://example.test/short")],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let (_, _) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::DEFAULT,
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let tool_body = probe.captured_prompts()[1]
        .iter()
        .find(|m| m.role == "tool")
        .expect("tool")
        .content
        .clone();
    assert!(!tool_body.contains("[truncated]"));
    assert_eq!(tool_body.chars().count(), 4000);
}

#[tokio::test]
async fn tool_loop_cap_final_pass_without_canal_error() {
    let client = connect_stdio_catalog(vec![("clock", "mcp_clock_stdio.py")]);
    let mut batches = (0..3)
        .map(|i| vec![clock_call(&format!("c{i}"), "UTC")])
        .collect::<Vec<_>>();
    batches.push(vec![]);
    let replies = (0..4).map(|i| format!("r{i}")).collect::<Vec<_>>();
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(replies, batches)
        .with_prompt_capture();
    let probe = stub.clone();
    let (outcome, events) = run_mcp_turn(
        client,
        stub,
        ToolLoopMax::new(3).expect("cap"),
        MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
    )
    .await;
    let OneTurnOutcome::Completed { assistant_text, .. } = outcome else {
        panic!("cap must still complete");
    };
    assert_eq!(assistant_text, "r3");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            RuntimeEvent::AgentStatus(s) if s.detail.contains("error")
        )),
        "no canal error at cap"
    );
    let prompts = probe.captured_prompts();
    let final_prompt = prompts.last().expect("final pass");
    assert!(
        final_prompt
            .iter()
            .any(|m| m.content == TOOL_LOOP_EXHAUSTED_SYSTEM_HINT)
    );
}

fn remote_server(name: &str, url: &str) -> ResolvedMcpServer {
    ResolvedMcpServer {
        approved_tools: None,
        name: name.into(),
        endpoint: McpServerEndpoint::Remote {
            url: url.into(),
            headers: HashMap::new(),
        },
    }
}

fn assert_tool_end_ok_with_text(outcome: &McpInvokeOutcome, expected_text: &str) {
    let end = outcome
        .bus_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("tool.end");
    assert!(end.ok, "tool.end must be ok, got {:?}", end.result);
    assert_eq!(
        end.result.get("text").and_then(|v| v.as_str()),
        Some(expected_text)
    );
}

#[tokio::test]
async fn remote_url_connection_refused_skips_server_inside_tokio_runtime() {
    let client = McpTransportClient::connect_catalog(
        vec![remote_server("dead", "http://127.0.0.1:1/mcp")],
        McpClientSettings::default(),
    )
    .expect("connect_catalog must not panic on refused remote");
    assert!(client.is_empty());
    drop(client);
}

/// rmcp server: `Mcp-Session-Id` + SSE-framed POST responses (spec streamable HTTP).
#[tokio::test(flavor = "multi_thread")]
async fn remote_streamable_http_clock_lists_and_calls_inside_tokio_runtime() {
    let fixture = spawn_rmcp_http_fixture("streamable", &[], &[]);
    let client = Arc::new(
        McpTransportClient::connect_catalog(
            vec![remote_server("clock", &fixture.url)],
            McpClientSettings::default(),
        )
        .expect("connect streamable"),
    );
    assert!(client.has_tool("clock"));
    let outcome = client
        .invoke_tool(&clock_call("remote-tokio-1", "Europe/Paris"), None, None)
        .await
        .expect("invoke");
    assert_tool_end_ok_with_text(&outcome, "streamable-Europe/Paris");
}

#[tokio::test(flavor = "current_thread")]
async fn remote_streamable_http_works_on_current_thread_runtime() {
    let fixture = spawn_rmcp_http_fixture("single", &[], &[]);
    let client = McpTransportClient::connect_catalog(
        vec![remote_server("clock", &fixture.url)],
        McpClientSettings::default(),
    )
    .expect("connect streamable");
    let outcome = client
        .invoke_tool(&clock_call("remote-ct-1", "UTC"), None, None)
        .await
        .expect("invoke");
    assert_tool_end_ok_with_text(&outcome, "single-UTC");
    drop(client);
}

#[test]
fn remote_streamable_http_clock_connects_outside_tokio_runtime() {
    let fixture = spawn_rmcp_http_fixture("sync", &[], &[]);
    let client = McpTransportClient::connect_catalog(
        vec![remote_server("clock", &fixture.url)],
        McpClientSettings::default(),
    )
    .expect("connect streamable");
    assert!(client.has_tool("clock"));
    assert!(client.has_tool("fixture_echo"));
}

async fn post_405() -> axum::http::StatusCode {
    axum::http::StatusCode::METHOD_NOT_ALLOWED
}

/// Legacy SSE-only servers reject the streamable `initialize` POST: skipped, not fatal.
#[tokio::test(flavor = "multi_thread")]
async fn remote_url_rejecting_post_is_skipped() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new().route("/sse", post(post_405));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let good = spawn_rmcp_http_fixture("good", &[], &[]);
    let client = McpTransportClient::connect_catalog(
        vec![
            remote_server("legacy-sse", &format!("http://127.0.0.1:{port}/sse")),
            remote_server("good", &good.url),
        ],
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    assert!(client.has_tool("clock"), "healthy server stays in catalog");
    assert_eq!(
        client
            .list_tools()
            .iter()
            .filter(|t| t.server_name == "legacy-sse")
            .count(),
        0
    );
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicate_tool_names_keep_first_server_by_name() {
    let alpha = spawn_rmcp_http_fixture("alpha", &[], &[]);
    let beta = spawn_rmcp_http_fixture("beta", &[], &[]);
    // Declared out of order: routing must not depend on declaration or HashMap order.
    let client = McpTransportClient::connect_catalog(
        vec![
            remote_server("beta", &beta.url),
            remote_server("alpha", &alpha.url),
        ],
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    let wire = client.openai_tools_wire().expect("tools wire");
    let clock_offers = wire
        .as_array()
        .expect("array")
        .iter()
        .filter(|t| t.pointer("/function/name") == Some(&json!("clock")))
        .count();
    assert_eq!(clock_offers, 1, "duplicate tool names must be offered once");
    let outcome = client
        .invoke_tool(&clock_call("dup-1", "UTC"), None, None)
        .await
        .expect("invoke");
    assert_tool_end_ok_with_text(&outcome, "alpha-UTC");
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_names_invalid_for_llm_wire_are_skipped() {
    let fixture = spawn_rmcp_http_fixture("names", &["bad.name", "ok_name-2"], &[]);
    let client = McpTransportClient::connect_catalog(
        vec![remote_server("names", &fixture.url)],
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    assert!(client.has_tool("ok_name-2"));
    assert!(!client.has_tool("bad.name"));
    let wire = client.openai_tools_wire().expect("tools wire").to_string();
    assert!(!wire.contains("bad.name"));
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_call_timeout_emits_failed_tool_end() {
    let fixture = spawn_rmcp_http_fixture("slow", &[], &[]);
    let settings = McpClientSettings {
        call_timeout: McpCallTimeout::new(Duration::from_millis(300)),
        ..McpClientSettings::default()
    };
    let client =
        McpTransportClient::connect_catalog(vec![remote_server("slow", &fixture.url)], settings)
            .expect("connect_catalog");
    let request = ToolCallRequest {
        call_id: "slow-1".into(),
        tool_name: "slow".into(),
        arguments: json!({}),
    };
    let started = std::time::Instant::now();
    let outcome = client
        .invoke_tool(&request, None, None)
        .await
        .expect("invoke");
    assert!(started.elapsed() < Duration::from_secs(5), "call timeout");
    let end = outcome
        .bus_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("tool.end");
    assert!(!end.ok);
    assert_eq!(end.result.get("detail"), Some(&json!("timeout")));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn dropping_client_kills_stdio_process_group() {
    let dir = crate::test_temp_dir().join(format!("krewos-mcp-pgid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    let pid_file = dir.join("grandchild.pid");
    let script = fixture_path("mcp_clock_stdio.py");
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            approved_tools: None,
            name: "clock".into(),
            endpoint: McpServerEndpoint::Stdio {
                command: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!(
                        "sleep 300 & echo $! > '{}'; exec python3 '{}'",
                        pid_file.display(),
                        script.display()
                    ),
                ],
                env: HashMap::new(),
            },
        }],
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    assert!(client.has_tool("clock"));
    let pid = std::fs::read_to_string(&pid_file)
        .expect("grandchild pid")
        .trim()
        .to_string();
    let is_alive = |pid: &str| -> bool {
        let proc_path = std::path::PathBuf::from(format!("/proc/{pid}"));
        if std::path::Path::new("/proc").exists() {
            let status = std::fs::read_to_string(proc_path.join("stat")).unwrap_or_default();
            !status.is_empty() && status.split_whitespace().nth(2) != Some("Z")
        } else {
            std::process::Command::new("ps")
                .args(["-o", "state=", "-p", pid])
                .output()
                .map(|out| {
                    let s = String::from_utf8_lossy(&out.stdout);
                    let trimmed = s.trim();
                    out.status.success() && !trimmed.is_empty() && !trimmed.starts_with('Z')
                })
                .unwrap_or(false)
        }
    };
    assert!(is_alive(&pid), "grandchild running before drop");
    drop(client);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    while std::time::Instant::now() < deadline {
        if !is_alive(&pid) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        gone,
        "dropping the client must kill the whole stdio process group"
    );
}
