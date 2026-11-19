//! End-to-end integration tests for native sandboxed workspace file tools
//! (`list_files`, `search_files`, `read_file`, `write_file`, `edit_file`).
//!
//! Verifies:
//! - Full multi-step turn execution over `POST /api/turns` (`write_file` → `list_files` →
//!   `search_files` → `read_file` → `edit_file` with Tier 3 indentation shifting).
//! - SSE `ToolStart` / `ToolEnd` publication (`mutated: true` on disk writes, zero secret leaks).
//! - Durable `tool_audit_log` rows recorded under `WORKSPACE_TOOLS_AUDIT_TOKEN` (`audit-workspace-tools`).
//! - Vault `secret_paths` read/write/search protection (`secret_file_protected`), `VaultRedactor`
//!   scrubbing across outputs, and `[REDACTED:<NAME>]` anti-clobber guard (`redacted_placeholder_forbidden`).
//! - Immediate `.agents/skills/<slug>/SKILL.md` frontmatter validation (`invalid_skill_markdown`)
//!   and `discover_agent_skills` live visibility.
//! - Fail-closed activation gate coupled to `KREWOS_SHELL_EXEC` (`shell_exec_config(None)` omits
//!   the 5 tools and refuses forced calls with `tool_not_offered`).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::agent_loop::{OneTurnLlmBackend, OneTurnRequest, StubByokProvider};
use krewos_runtime::clock::ManualClock;
use krewos_runtime::shell_exec::{SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::{SqliteStore, ToolAuditDecision, ToolAuditOutcome};
use krewos_runtime::tool_policy::ToolAuditSink;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, ByokCredentials, EDIT_FILE_TOOL_NAME, Gateway, LIST_FILES_TOOL_NAME,
    QueueCapacity, READ_FILE_TOOL_NAME, RuntimeApiState, RuntimeEventBus, SEARCH_FILES_TOOL_NAME,
    SqliteService, ToolCallRequest, ToolLoopMax, WORKSPACE_TOOL_NAMES, WORKSPACE_TOOLS_AUDIT_TOKEN,
    WORKSPACE_TOOLS_SYSTEM_HINT, WRITE_FILE_TOOL_NAME, compile_turn_messages,
    discover_agent_skills, run_one_turn, store_api_test_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_workspace(
    enable_shell_exec: bool,
) -> (RuntimeApiState, std::path::PathBuf, std::path::PathBuf) {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-ws-tools-{}-{}",
        std::process::id(),
        krewos_runtime::attachments::new_attachment_id().expect("id")
    ));
    let db_path = dir.join("krewos.sqlite");
    let ws_path = dir.join("workspace");
    std::fs::create_dir_all(&ws_path).expect("create workspace root");

    let store = SqliteStore::open(&db_path).expect("open sqlite");
    store.migrate().expect("migrate");

    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let shell_cfg = enable_shell_exec.then(|| {
        ShellExecConfig::new(SandboxIdentity::Inherit, &ws_path)
            .with_nproc_max(None)
            .with_timeout(Duration::from_secs(15))
    });
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok_stub_llm(bus, ByokCredentials::new("llm", "sk-test"))
            .with_clock(clock)
            .with_shell_exec_config(shell_cfg)
            .with_vault_tools(true)
            .with_attached_sqlite_store(store);
    (state, db_path, ws_path)
}

async fn create_agent_in_store(state: &RuntimeApiState, name: &str) -> String {
    let name_owned = name.to_string();
    state
        .call_store(move |store| {
            let agent = store.create_agent(&name_owned)?;
            Ok(agent.id)
        })
        .await
        .expect("create agent")
}

#[tokio::test]
async fn dm_turn_executes_full_workspace_tool_suite_audits_scrubs_secrets_and_validates_skills() {
    let (base_state, db_path, ws_path) = test_state_with_workspace(true);
    let helios_id = create_agent_in_store(&base_state, "Helios").await;

    let raw_secret = "sk_live_WorkspaceSecret9988776655";

    // Materialize a Vault secret at `.secrets/stripe.key` via HTTP API so both `secret_paths`
    // protection and `VaultRedactor` output scrubbing are active during the turn.
    let setup_router = store_api_test_router(base_state.clone());
    let vault_resp = setup_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "name": "STRIPE_KEY",
                        "label": "Stripe Key",
                        "target_path": ".secrets/stripe.key",
                        "value": raw_secret,
                    })
                    .to_string(),
                ))
                .expect("vault req"),
        )
        .await
        .expect("vault resp");
    assert_eq!(vault_resp.status(), StatusCode::OK);

    // Build a 9-step tool sequence + final assistant answer in one DM turn.
    let tool_calls = vec![
        // 1. write_file: create `config/service.toml` (includes raw secret to verify scrubbing on read/search/edit)
        Some(ToolCallRequest {
            call_id: "ws-call-1-write-config".into(),
            tool_name: WRITE_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "config/service.toml",
                "content": format!(
                    "# Service configuration\napi_key = \"{raw_secret}\"\n    [worker]\n    timeout_secs = 15\n    retries = 2\n"
                )
            }),
        }),
        // 2. write_file: author `.agents/skills/log-analyzer/SKILL.md` using a `/workspace/<id>/...` self-prefix
        Some(ToolCallRequest {
            call_id: "ws-call-2-write-skill".into(),
            tool_name: WRITE_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": format!("/workspace/{helios_id}/.agents/skills/log-analyzer/SKILL.md"),
                "content": "---\nname: log-analyzer\ndescription: Inspect structured runtime logs.\n---\n\n# Log Analyzer\n\nRead logs with `read_file` and `search_files`.\n"
            }),
        }),
        // 3. list_files: recursive listing
        Some(ToolCallRequest {
            call_id: "ws-call-3-list".into(),
            tool_name: LIST_FILES_TOOL_NAME.into(),
            arguments: json!({
                "recursive": true,
                "max_depth": 4
            }),
        }),
        // 4. search_files: search for "sk_live" — `.secrets/stripe.key` must be skipped, and `config/service.toml` hit must be scrubbed
        Some(ToolCallRequest {
            call_id: "ws-call-4-search".into(),
            tool_name: SEARCH_FILES_TOOL_NAME.into(),
            arguments: json!({
                "query": "sk_live"
            }),
        }),
        // 5. read_file on Vault-protected `.secrets/stripe.key` -> refused (`secret_file_protected`)
        Some(ToolCallRequest {
            call_id: "ws-call-5-read-secret".into(),
            tool_name: READ_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": ".secrets/stripe.key"
            }),
        }),
        // 6. read_file on `config/service.toml` -> succeeds with numbered lines and `[REDACTED:STRIPE_KEY]`
        Some(ToolCallRequest {
            call_id: "ws-call-6-read-config".into(),
            tool_name: READ_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "config/service.toml",
                "start_line": 1,
                "end_line": 10
            }),
        }),
        // 7. edit_file attempting to clobber file with literal `[REDACTED:STRIPE_KEY]` -> refused
        Some(ToolCallRequest {
            call_id: "ws-call-7-edit-redacted".into(),
            tool_name: EDIT_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "config/service.toml",
                "old_text": "retries = 2",
                "new_text": "retries = 2\nbackup = \"[REDACTED:STRIPE_KEY]\""
            }),
        }),
        // 8. edit_file using Tier 3 (`reindented`): unindented `old_text` matches 4-space indented block and shifts `new_text` +4 spaces
        Some(ToolCallRequest {
            call_id: "ws-call-8-edit-tier3".into(),
            tool_name: EDIT_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "config/service.toml",
                "old_text": "[worker]\ntimeout_secs = 15\nretries = 2",
                "new_text": "[worker]\ntimeout_secs = 45\nretries = 4"
            }),
        }),
        // 9. write_file with invalid `SKILL.md` frontmatter (`name` mismatch) -> refused before touching disk
        Some(ToolCallRequest {
            call_id: "ws-call-9-bad-skill".into(),
            tool_name: WRITE_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": ".agents/skills/broken-skill/SKILL.md",
                "content": "---\nname: mismatched-slug\ndescription: Invalid skill.\n---\n\nBody.\n"
            }),
        }),
        // 10. Final assistant reply
        None,
    ];
    let replies = vec![
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        "Workspace and skill are ready.".into(),
    ];

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(replies, tool_calls);
    let mut sub = Box::pin(state.event_bus().subscribe());
    let router = store_api_test_router(state.clone());

    let turn_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": helios_id,
                        "message": "Set up config/service.toml and the log-analyzer skill."
                    })
                    .to_string(),
                ))
                .expect("turn req"),
        )
        .await
        .expect("turn resp");
    assert_eq!(turn_resp.status(), StatusCode::OK);
    let turn_bytes = turn_resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let turn_json: Value = serde_json::from_slice(&turn_bytes).expect("turn json");
    let turn_id = turn_json["turn_id"]
        .as_str()
        .or_else(|| turn_json["completed"]["turn_id"].as_str())
        .map(str::to_string);

    // Collect SSE events emitted during the turn and verify tool outcomes + zero secret leak.
    let mut bus_events = Vec::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        let serialized = serde_json::to_string(&ev).expect("serialize event");
        assert!(
            !serialized.contains(raw_secret),
            "SSE event leaked raw Vault secret: {serialized}"
        );
        bus_events.push(ev);
    }

    let find_end = |call_id: &str| {
        bus_events
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) if end.call_id == call_id => Some(end),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing ToolEnd for {call_id}: {bus_events:?}"))
    };

    let end_write_cfg = find_end("ws-call-1-write-config");
    assert!(end_write_cfg.ok, "{end_write_cfg:?}");
    assert_eq!(end_write_cfg.result["mutated"], json!(true));

    let end_write_skill = find_end("ws-call-2-write-skill");
    assert!(end_write_skill.ok, "{end_write_skill:?}");
    assert_eq!(
        end_write_skill.result["path"],
        json!(".agents/skills/log-analyzer/SKILL.md")
    );

    let end_list = find_end("ws-call-3-list");
    assert!(end_list.ok, "{end_list:?}");
    let list_wire = serde_json::to_string(&end_list.result).expect("list wire");
    assert!(
        list_wire.contains("config/service.toml")
            && list_wire.contains(".agents/skills/log-analyzer/SKILL.md"),
        "list_files result must include both created files: {list_wire}"
    );

    // `search_files` for "sk_live" must NOT match after redaction (since scrubbing happens before matching!)
    let end_search = find_end("ws-call-4-search");
    assert!(end_search.ok, "{end_search:?}");
    let search_wire = serde_json::to_string(&end_search.result).expect("search wire");
    assert!(
        !search_wire.contains("config/service.toml"),
        "raw secret substring must not be discoverable via search_files oracle: {search_wire}"
    );

    let end_read_secret = find_end("ws-call-5-read-secret");
    assert!(!end_read_secret.ok);
    assert_eq!(end_read_secret.result["error"], "secret_file_protected");

    let end_read_cfg = find_end("ws-call-6-read-config");
    assert!(end_read_cfg.ok, "{end_read_cfg:?}");
    let read_wire = serde_json::to_string(&end_read_cfg.result).expect("read wire");
    assert!(read_wire.contains("[REDACTED:STRIPE_KEY]"), "{read_wire}");
    assert!(
        read_wire.contains("1 | # Service configuration"),
        "{read_wire}"
    );

    let end_edit_redacted = find_end("ws-call-7-edit-redacted");
    assert!(!end_edit_redacted.ok);
    assert_eq!(
        end_edit_redacted.result["error"],
        "redacted_placeholder_forbidden"
    );

    let end_edit_tier3 = find_end("ws-call-8-edit-tier3");
    assert!(end_edit_tier3.ok, "{end_edit_tier3:?}");
    assert_eq!(end_edit_tier3.result["mutated"], json!(true));
    let edit_wire = serde_json::to_string(&end_edit_tier3.result).expect("edit wire");
    assert!(edit_wire.contains("reindented"), "{edit_wire}");

    let end_bad_skill = find_end("ws-call-9-bad-skill");
    assert!(!end_bad_skill.ok);
    assert_eq!(end_bad_skill.result["error"], "invalid_skill_markdown");
    assert!(
        !ws_path
            .join(&helios_id)
            .join(".agents/skills/broken-skill/SKILL.md")
            .exists(),
        "invalid SKILL.md must never be written to disk"
    );

    // Verify on-disk `config/service.toml` preserved the 4-space indentation AND the real unredacted secret!
    let final_disk =
        std::fs::read_to_string(ws_path.join(&helios_id).join("config/service.toml")).expect("cfg");
    assert!(
        final_disk.contains(&format!("api_key = \"{raw_secret}\"")),
        "real secret on disk must remain intact: {final_disk}"
    );
    assert!(
        final_disk.contains("    [worker]\n    timeout_secs = 45\n    retries = 4\n"),
        "Tier 3 reindented edit must preserve 4-space block indentation: {final_disk}"
    );

    // Verify the authored skill is immediately discoverable by `discover_agent_skills`.
    let skills = discover_agent_skills(&ws_path, &helios_id);
    assert!(
        skills.iter().any(|s| s.id == "log-analyzer"),
        "newly written SKILL.md must be valid and discoverable: {skills:?}"
    );

    // Verify durable `tool_audit_log` rows recorded `WORKSPACE_TOOLS_AUDIT_TOKEN`.
    let audit_store = SqliteStore::open(&db_path).expect("reopen sqlite");
    let rows = if let Some(tid) = turn_id.as_deref() {
        audit_store.list_tool_audit_for_turn(tid).expect("rows")
    } else {
        // Fallback: locate the turn_id from the agent's audit rows via SQLite query
        let conn = rusqlite::Connection::open(&db_path).expect("conn");
        let tid: String = conn
            .query_row(
                "SELECT turn_id FROM tool_audit_log WHERE agent_id = ?1 LIMIT 1",
                [&helios_id],
                |r| r.get(0),
            )
            .expect("turn_id from tool_audit_log");
        audit_store.list_tool_audit_for_turn(&tid).expect("rows")
    };
    assert_eq!(
        rows.len(),
        9,
        "expected 9 audited workspace tool calls: {rows:?}"
    );
    for row in &rows {
        assert_eq!(row.audit_token, WORKSPACE_TOOLS_AUDIT_TOKEN);
        assert_eq!(row.decision, ToolAuditDecision::Allowed);
        if row.ok == Some(true) {
            assert_eq!(row.outcome, ToolAuditOutcome::Executed);
        } else {
            assert_eq!(row.outcome, ToolAuditOutcome::Failed);
        }
    }
    let row5 = rows
        .iter()
        .find(|r| r.call_id == "ws-call-5-read-secret")
        .expect("row5");
    assert_eq!(row5.ok, Some(false));
    let row8 = rows
        .iter()
        .find(|r| r.call_id == "ws-call-8-edit-tier3")
        .expect("row8");
    assert_eq!(row8.ok, Some(true));
}

#[tokio::test]
async fn workspace_tools_not_offered_and_refused_when_shell_exec_disabled() {
    let (base_state, db_path, ws_path) = test_state_with_workspace(false);
    let helios_id = create_agent_in_store(&base_state, "Helios").await;

    // 1. Verify turn compilation omits `WORKSPACE_TOOLS_SYSTEM_HINT` when `shell_exec` is disabled,
    //    and `run_one_turn` with `shell_exec: None` neither offers nor executes `write_file`.
    let store = SqliteStore::open(&db_path).expect("open");
    let service = SqliteService::start(
        Arc::new(std::sync::Mutex::new(store)),
        QueueCapacity::default(),
    )
    .expect("service");

    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "cannot write".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "forced-write".into(),
                tool_name: WRITE_FILE_TOOL_NAME.into(),
                arguments: json!({
                    "path": "escape.txt",
                    "content": "nope"
                }),
            }),
            None,
        ],
    )
    .with_tool_offer_capture();

    let req = OneTurnRequest {
        conversation_id: helios_id.clone(),
        parent_message_id: "msg-u1".into(),
        user_text: "write file".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "write file"),
        byok: Some(ByokCredentials::new("stub", "sk-test")),
        llm: OneTurnLlmBackend::Stub(stub.clone()),
        tool_gateway: None,
        offer_send_dm_to_user_tool: true,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: Some(service.clone()),
        group_canal_thread_id: None,
        thread_id: Some("thr-disabled".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: Some("turn-ws-disabled".into()),
        shell_exec: None,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
    };

    let mut gateway = Gateway::new()
        .with_workspace_tools()
        .with_tool_audit(ToolAuditSink::new(
            service.clone(),
            Some("turn-ws-disabled".into()),
            Some("thr-disabled".into()),
        ));
    let bus = RuntimeEventBus::new();
    let _ = run_one_turn(&bus, Some(&mut gateway), req).await;

    let offers = stub.captured_tool_offers();
    let offer_debug = format!("{offers:?}");
    for tool_name in WORKSPACE_TOOL_NAMES {
        assert!(
            !offer_debug.contains(tool_name),
            "workspace tool `{tool_name}` must not be offered when shell_exec is None: {offer_debug}"
        );
    }

    let rows = service
        .submit(|s| s.list_tool_audit_for_turn("turn-ws-disabled"))
        .expect("submit")
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].call_id, "forced-write");
    assert_eq!(rows[0].decision, ToolAuditDecision::Refused);
    assert_eq!(rows[0].outcome, ToolAuditOutcome::Refused);
    assert_eq!(rows[0].refuse_reason.as_deref(), Some("tool_not_offered"));
    assert!(!ws_path.join(&helios_id).join("escape.txt").exists());

    // Also verify `WORKSPACE_TOOLS_SYSTEM_HINT` constant mentions all 5 tool names.
    for tool_name in WORKSPACE_TOOL_NAMES {
        assert!(WORKSPACE_TOOLS_SYSTEM_HINT.contains(tool_name));
    }
}

#[tokio::test]
async fn turn_executes_search_files_with_glob_and_regex_and_offers_updated_schema() {
    let (base_state, db_path, ws_path) = test_state_with_workspace(true);
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = ws_path.join(&helios_id);
    std::fs::create_dir_all(agent_ws.join("src/handlers")).expect("mkdir src/handlers");
    std::fs::create_dir_all(agent_ws.join("docs")).expect("mkdir docs");
    std::fs::write(
        agent_ws.join("src/handlers/orders.rs"),
        "pub fn compute_total(items: usize) -> usize { items * 10 }\n",
    )
    .expect("seed orders.rs");
    std::fs::write(
        agent_ws.join("docs/spec.md"),
        "pub fn compute_total_doc() {}\n",
    )
    .expect("seed spec.md");

    let store = SqliteStore::open(&db_path).expect("open");
    let service = SqliteService::start(
        Arc::new(std::sync::Mutex::new(store)),
        QueueCapacity::default(),
    )
    .expect("service");

    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "Found compute_total in orders.rs".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "ws-glob-regex-1".into(),
                tool_name: SEARCH_FILES_TOOL_NAME.into(),
                arguments: json!({
                    "query": r"pub\s+fn\s+compute_\w+\(",
                    "glob": "src/**/*.rs",
                    "regex": true
                }),
            }),
            None,
        ],
    )
    .with_tool_offer_capture();

    let shell_cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws_path)
        .with_nproc_max(None)
        .with_timeout(Duration::from_secs(15));

    let req = OneTurnRequest {
        conversation_id: helios_id.clone(),
        parent_message_id: "msg-glob-regex".into(),
        user_text: "find compute functions in rust".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(
            None,
            None,
            &[],
            "find compute functions in rust",
        ),
        byok: Some(ByokCredentials::new("stub", "sk-test")),
        llm: OneTurnLlmBackend::Stub(stub.clone()),
        tool_gateway: None,
        offer_send_dm_to_user_tool: true,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: Some(service.clone()),
        group_canal_thread_id: None,
        thread_id: Some("thr-glob-regex".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: Some("turn-glob-regex".into()),
        shell_exec: Some(Arc::new(shell_cfg)),
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
    };

    let mut gateway = Gateway::new()
        .with_workspace_tools()
        .with_tool_audit(ToolAuditSink::new(
            service.clone(),
            Some("turn-glob-regex".into()),
            Some("thr-glob-regex".into()),
        ));
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let outcome = run_one_turn(&bus, Some(&mut gateway), req).await;
    assert!(
        matches!(
            outcome,
            krewos_runtime::agent_loop::OneTurnOutcome::Completed { .. }
        ),
        "turn failed: {outcome:?}"
    );

    // 1. Offered tool schema must expose `glob` and `regex` on `search_files`.
    let offers = stub.captured_tool_offers();
    let krewos_runtime::openai_compat::ToolOffer::Auto(tools_val) =
        offers.first().expect("first tool offer")
    else {
        panic!("expected ToolOffer::Auto, got {offers:?}");
    };
    let search_offer = tools_val
        .as_array()
        .expect("tools array")
        .iter()
        .find(|v| v["function"]["name"] == json!(SEARCH_FILES_TOOL_NAME))
        .expect("search_files offered");
    assert_eq!(
        search_offer["function"]["parameters"]["properties"]["glob"]["type"],
        json!("string")
    );
    assert_eq!(
        search_offer["function"]["parameters"]["properties"]["regex"]["type"],
        json!("boolean")
    );

    // 2. Verify uncapped `ToolEnd` on `gateway.bus_events()` returned only `src/handlers/orders.rs` line 1
    //    (excluding `docs/spec.md`), SSE `ToolEnd` succeeded without `docs/spec.md`, and audit row recorded.
    let gw_end = gateway
        .bus_events()
        .iter()
        .find_map(|ev| match ev {
            RuntimeEvent::ToolEnd(te) if te.call_id == "ws-glob-regex-1" => Some(te),
            _ => None,
        })
        .expect("uncapped ToolEnd in gateway.bus_events()");
    assert!(gw_end.ok, "{gw_end:?}");
    let matches = gw_end.result["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["path"], json!("src/handlers/orders.rs"));
    assert_eq!(matches[0]["line"], json!(1));

    let mut sse_end_wire: Option<String> = None;
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        if let RuntimeEvent::ToolEnd(te) = ev
            && te.call_id == "ws-glob-regex-1"
        {
            assert!(te.ok);
            sse_end_wire = Some(serde_json::to_string(&te.result).expect("sse wire"));
        }
    }
    let sse_wire = sse_end_wire.expect("SSE ToolEnd for ws-glob-regex-1");
    assert!(sse_wire.contains("src/handlers/orders.rs"), "{sse_wire}");
    assert!(!sse_wire.contains("docs/spec.md"), "{sse_wire}");

    let audit_rows = service
        .submit(|s| s.list_tool_audit_for_turn("turn-glob-regex"))
        .expect("submit")
        .await
        .expect("audit rows");
    assert_eq!(audit_rows.len(), 1);
    assert_eq!(audit_rows[0].audit_token, WORKSPACE_TOOLS_AUDIT_TOKEN);
    assert_eq!(audit_rows[0].outcome, ToolAuditOutcome::Executed);
}

#[tokio::test]
async fn dm_turn_executes_strict_responses_schema_edit_file_on_bashrc_d_and_records_journal() {
    let (base_state, db_path, ws_path) = test_state_with_workspace(true);
    let ash_id = create_agent_in_store(&base_state, "Ash").await;
    let ash_ws = ws_path.join(&ash_id);
    std::fs::create_dir_all(ash_ws.join(".bashrc.d")).expect("mkdir .bashrc.d");
    std::fs::write(
        ash_ws.join(".bashrc.d/kubernetes.sh"),
        concat!(
            "alias kalert='python3.12 /home/ec2-user/eks/scripts/prometheus-alerts.py'\n",
            "alias kluster='python3.12 /home/ec2-user/eks/scripts/cluster-info.py'\n",
        ),
    )
    .expect("seed kubernetes.sh");

    // Simulate OpenAI Responses API strict structured tool calls where every optional schema
    // property is emitted with `""`, `[]`, `0`, or `false`.
    let tool_calls = vec![
        Some(ToolCallRequest {
            call_id: "strict-read-1".into(),
            tool_name: READ_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "~/.bashrc.d/kubernetes.sh",
                "start_line": 0,
                "end_line": 0
            }),
        }),
        Some(ToolCallRequest {
            call_id: "strict-edit-2".into(),
            tool_name: EDIT_FILE_TOOL_NAME.into(),
            arguments: json!({
                "path": "~/.bashrc.d/kubernetes.sh",
                "expected_rev": "",
                "old_text": "",
                "new_text": "",
                "replace_all": false,
                "files": [],
                "edits": [
                    {
                        "old_text": "alias kalert='python3.12 /home/ec2-user/eks/scripts/prometheus-alerts.py'",
                        "new_text": "alias kalert='\"$HOME/eks/.venv/bin/python\" \"$HOME/eks/scripts/prometheus-alerts.py\"'",
                        "replace_all": false
                    },
                    {
                        "old_text": "alias kluster='python3.12 /home/ec2-user/eks/scripts/cluster-info.py'",
                        "new_text": "alias kluster='\"$HOME/eks/.venv/bin/python\" \"$HOME/eks/scripts/cluster-info.py\"'",
                        "replace_all": false
                    }
                ]
            }),
        }),
        None,
    ];
    let replies = vec![
        String::new(),
        String::new(),
        "Updated ~/.bashrc.d/kubernetes.sh aliases.".into(),
    ];

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(replies, tool_calls);
    let mut sub = Box::pin(state.event_bus().subscribe());
    let router = store_api_test_router(state);

    let turn_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": ash_id,
                        "message": "Update aliases in ~/.bashrc.d/kubernetes.sh"
                    })
                    .to_string(),
                ))
                .expect("turn req"),
        )
        .await
        .expect("turn resp");
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let mut edit_end: Option<krewos_events::ToolEnd> = None;
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        if let RuntimeEvent::ToolEnd(te) = ev
            && te.call_id == "strict-edit-2"
        {
            edit_end = Some(te);
        }
    }
    let edit_end = edit_end.expect("ToolEnd for strict-edit-2");
    assert!(edit_end.ok, "strict-edit-2 failed: {edit_end:?}");
    assert_eq!(edit_end.result["edits_applied"], json!(2));

    let updated_disk =
        std::fs::read_to_string(ash_ws.join(".bashrc.d/kubernetes.sh")).expect("read updated");
    assert!(updated_disk.contains("$HOME/eks/.venv/bin/python"));
    assert!(!updated_disk.contains("/home/ec2-user/"));

    let conn = rusqlite::Connection::open(&db_path).expect("conn");
    let ok_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tool_audit_log WHERE agent_id = ?1 AND ok = 1",
            [&ash_id],
            |r| r.get(0),
        )
        .expect("ok_count");
    assert_eq!(ok_count, 2);
}
