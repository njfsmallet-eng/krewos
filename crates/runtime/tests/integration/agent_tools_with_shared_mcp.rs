//! Group-canal agent tools (`send_to_agent`, `send_dm_to_user`) keep working when the
//! process-wide MCP catalog (`mcp.json`) is loaded and owns the turn's tool gateway,
//! and each built-in agent tool is audited under its own token.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    Gateway, MCP_SHARED_AUDIT_TOKEN, McpClientSettings, McpServerEndpoint, McpTransportClient,
    ResolvedMcpServer, RuntimeApiState, RuntimeEventBus, SEND_DM_TO_USER_AUDIT_TOKEN,
    SEND_DM_TO_USER_TOOL_NAME, SEND_TO_AGENT_AUDIT_TOKEN, SEND_TO_AGENT_TOOL_NAME, ToolCallRequest,
    ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnRequest, OneTurnToolGateway, StubByokProvider,
        shared_mcp_tool_gateway,
    },
    compile_turn_messages,
    group_turn_post_helpers::post_group_turn_and_flush,
    run_one_turn, store_api_test_router,
};
use serde_json::json;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const PEER_BODY: &str = "CODE-ALPHA-774";
const DM_BODY: &str = "private note for the user";

fn open_migrated_store(label: &str) -> SqliteStore {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-agent-tools-mcp-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn shared_mcp_client() -> Arc<McpTransportClient> {
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_clock_stdio.py");
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            approved_tools: None,
            name: "clock".into(),
            endpoint: McpServerEndpoint::Stdio {
                command: if cfg!(windows) { "python" } else { "python3" }.into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: HashMap::new(),
            },
        }],
        McpClientSettings::default(),
    )
    .expect("stdio catalog connect");
    assert!(client.has_tool("clock"), "shared MCP catalog is loaded");
    Arc::new(client)
}

fn app_with_stub_and_mcp(
    store: SqliteStore,
    replies: Vec<String>,
    tool_calls: Vec<Option<ToolCallRequest>>,
) -> (axum::Router, RuntimeApiState, PathBuf) {
    let path = store.path().to_path_buf();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tool_calls)
    .with_mcp_transport_client(Some(shared_mcp_client()));
    (store_api_test_router(state.clone()), state, path)
}

#[tokio::test]
async fn send_to_agent_persists_peer_pm_with_shared_mcp_loaded() {
    let store = open_migrated_store("peer");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let call = ToolCallRequest {
        call_id: "call-peer-mcp".into(),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": jordan.id, "message": PEER_BODY, "priority": false }),
    };
    let (app, state, db_path) = app_with_stub_and_mcp(
        store,
        vec![String::new(), String::new()],
        vec![Some(call), None],
    );

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "message": "@Morgan send Jordan the code", "thread_id": canal_id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&canal_id, &jordan.id)
            .expect("count"),
        1,
        "send_to_agent must persist a held peer PM even when the MCP catalog is loaded"
    );
}

#[tokio::test]
async fn send_dm_to_user_persists_dm_with_shared_mcp_loaded() {
    let store = open_migrated_store("dm");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let call = ToolCallRequest {
        call_id: "call-dm-mcp".into(),
        tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
        arguments: json!({ "message": DM_BODY }),
    };
    let (app, state, db_path) = app_with_stub_and_mcp(
        store,
        vec![String::new(), String::new()],
        vec![Some(call), None],
    );

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "message": "@Morgan write to me privately", "thread_id": canal_id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&db_path).expect("reopen");
    let dm_thread = audit
        .agent_dm_thread(&morgan.id)
        .expect("dm lookup")
        .expect("send_dm_to_user must create Morgan's 1:1 thread");
    let dm_bodies: Vec<String> = audit
        .list_messages_for_thread(&dm_thread.id)
        .expect("dm messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect();
    assert!(
        dm_bodies.iter().any(|b| b == DM_BODY),
        "DM body must land on the 1:1 thread, got {dm_bodies:?}"
    );
    let dm_assistant = audit
        .list_messages_for_thread(&dm_thread.id)
        .expect("dm messages")
        .into_iter()
        .find(|m| m.role == MessageRole::Assistant && m.body == DM_BODY)
        .expect("assistant dm row");
    assert_eq!(
        dm_assistant.agent_id.as_deref(),
        Some(morgan.id.as_str()),
        "DM assistant row must attribute the sending agent"
    );
}

/// Runs one stub turn issuing `tool_call` once, then returns the last recorded audit token.
async fn audit_token_for_single_call(
    tool_gateway: Option<OneTurnToolGateway>,
    tool_call: ToolCallRequest,
) -> Option<String> {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let mcp_openai_tools = tool_gateway
        .as_ref()
        .and_then(|g| g.mcp_transport.as_ref())
        .and_then(|client| client.openai_tools_wire());
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "done".into()],
        vec![Some(tool_call), None],
    );
    let request = OneTurnRequest {
        conversation_id: "agent-audit".into(),
        parent_message_id: "msg-user-audit".into(),
        user_text: "call a tool".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "call a tool"),
        byok: Some(ByokCredentials::new("stub", "audit-secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway,
        offer_send_dm_to_user_tool: true,
        offer_send_to_agent_tool: true,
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
        mcp_openai_tools,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };
    let _ = run_one_turn(&bus, Some(&mut gateway), request).await;
    gateway.trace().last_audit_token.clone()
}

fn dm_call() -> ToolCallRequest {
    ToolCallRequest {
        call_id: "call-dm-audit".into(),
        tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
        arguments: json!({ "message": DM_BODY }),
    }
}

fn peer_call() -> ToolCallRequest {
    ToolCallRequest {
        call_id: "call-peer-audit".into(),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": "Jordan", "message": PEER_BODY, "priority": false }),
    }
}

#[tokio::test]
async fn send_to_agent_audits_own_token_with_shared_mcp_loaded() {
    let gateway = Some(shared_mcp_tool_gateway(shared_mcp_client()));
    assert_eq!(
        audit_token_for_single_call(gateway, peer_call())
            .await
            .as_deref(),
        Some(SEND_TO_AGENT_AUDIT_TOKEN)
    );
}

#[tokio::test]
async fn send_dm_to_user_audits_own_token_with_shared_mcp_loaded() {
    let gateway = Some(shared_mcp_tool_gateway(shared_mcp_client()));
    assert_eq!(
        audit_token_for_single_call(gateway, dm_call())
            .await
            .as_deref(),
        Some(SEND_DM_TO_USER_AUDIT_TOKEN)
    );
}

#[tokio::test]
async fn send_dm_to_user_audits_own_token_when_both_agent_tools_offered() {
    assert_eq!(
        audit_token_for_single_call(None, dm_call())
            .await
            .as_deref(),
        Some(SEND_DM_TO_USER_AUDIT_TOKEN)
    );
}

#[tokio::test]
async fn shared_mcp_tool_keeps_shared_audit_token() {
    let gateway = Some(shared_mcp_tool_gateway(shared_mcp_client()));
    let clock = ToolCallRequest {
        call_id: "call-clock-audit".into(),
        tool_name: "clock".into(),
        arguments: json!({ "timezone": "UTC" }),
    };
    assert_eq!(
        audit_token_for_single_call(gateway, clock).await.as_deref(),
        Some(MCP_SHARED_AUDIT_TOKEN)
    );
}
