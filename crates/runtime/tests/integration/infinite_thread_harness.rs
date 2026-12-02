//! Hermetic integration tests for KrewOS's infinite 1:1 coding-agent context harness (P0 + P1 + P2):
//! - P0: configurable context/tool-loop budgets, zero silent compaction blind hole under <16 msgs,
//!   KV-cache-stable static leading prefix across tool calls / plan updates, SQLite LIMIT 256
//!   immunity against historical `[Permissions: ...]` floods.
//! - P1: structured engineering compaction fed with Vault-scrubbed tool audit & edit journal +
//!   summary size cap + persistent `update_plan` working plan surviving compactions.
//! - P2: infinite-thread episodic recall (`search_thread_history`) over FTS5 archive + tool audit,
//!   diacritic-insensitive search, `around_message_id` context window, strict cross-thread
//!   isolation, Vault scrubbing, and SQLite v12 -> v13 migration backfill.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use krewos_runtime::agent_loop::{ByokCredentials, StubByokProvider};
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::shell_exec::{SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::{
    LATEST_SCHEMA_VERSION, MAX_LLM_CONTEXT_MESSAGES, MessageRole, NewToolAudit, SqliteStore,
    ToolAuditDecision, ToolAuditOutcome,
};
use krewos_runtime::{
    ContextMaxChars, RuntimeApiState, RuntimeEventBus, SEARCH_THREAD_HISTORY_TOOL_NAME,
    THREAD_SUMMARY_MAX_CHARS, ToolCallRequest, TurnLimits, UPDATE_PLAN_TOOL_NAME,
    VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX, WORKING_PLAN_SYSTEM_PREFIX, WRITE_FILE_TOOL_NAME,
    plan_thread_compaction_with_budget, store_api_test_router,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tower::ServiceExt;

async fn post_json(router: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("oneshot");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

async fn seed_vault_secret(app: &Router, agent_id: &str, name: &str, value: &str) {
    let (st, body) = post_json(
        app,
        "/api/vault",
        json!({
            "scope": format!("agent:{agent_id}"),
            "name": name,
            "label": name,
            "value": value,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "seed vault secret failed: {body}");
}

fn leading_system_prefix(prompt: &[ChatCompletionMessage]) -> Vec<ChatCompletionMessage> {
    prompt
        .iter()
        .take_while(|m| m.role == "system")
        .cloned()
        .collect()
}

#[test]
fn p0_budget_aware_compaction_eliminates_blind_hole_under_sixteen_messages() {
    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("blind_hole.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Architect").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");

    // Only 8 real messages (4 pairs — well below THREAD_COMPACTION_TAIL_MESSAGES = 16!),
    // each 4,000 chars = 32,000 chars total. With 16,000 chars overhead and max_chars = 36,000,
    // old count-only compaction returned None and soft_trim silently evicted early messages!
    for i in 0..4 {
        store
            .append_turn_messages(
                &thread.id,
                &format!("SPEC-TURN-{i}: {}", "u".repeat(4_000)),
                &format!("IMPL-TURN-{i}: {}", "a".repeat(4_000)),
            )
            .expect("append");
    }
    let history = store.list_messages_for_thread(&thread.id).expect("history");
    assert_eq!(history.len(), 8);

    let plan = plan_thread_compaction_with_budget(&history, &Default::default(), 16_000, 36_000)
        .expect(
            "budget-aware compaction MUST trigger even with only 8 messages when chars overflow",
        );

    let active_human_id = &history[6].id;
    assert_eq!(history[6].role, MessageRole::User);
    assert!(
        !plan
            .messages_to_summarize
            .iter()
            .any(|m| m.id == *active_human_id),
        "compaction must never consume the most recent human prompt"
    );
    assert!(
        plan.messages_to_summarize
            .iter()
            .any(|m| m.body.contains("SPEC-TURN-0")),
        "oldest overflowing messages must be summarized instead of silently dropped"
    );
}

#[test]
fn p0_sqlite_watermark_query_ignores_historical_system_approval_flood() {
    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("limit_flood.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Runner").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");

    // Interleave 6 real human/assistant turns with 300 historical `[Permissions: ...]` rows
    // (> MAX_LLM_CONTEXT_MESSAGES = 256), plus 3 active-task continuations after the latest user.
    for turn in 0..6 {
        store
            .append_message(&thread.id, MessageRole::User, &format!("HUMAN-TURN-{turn}"))
            .expect("user");
        for step in 0..50 {
            store
                .append_message(
                    &thread.id,
                    MessageRole::System,
                    &format!(
                        "[Permissions: operator approved `shell_exec` with arguments {{\"command\":\"cmd-{turn}-{step}\"}}. Execution succeeded: {{\"exit_code\":0}}.]"
                    ),
                )
                .expect("sys");
        }
        store
            .append_assistant_turn_message_for_agent(
                &agent.id,
                &thread.id,
                &format!("asst-{turn}"),
                &format!("REPLY-TURN-{turn}"),
            )
            .expect("assistant");
    }
    store
        .append_message(&thread.id, MessageRole::User, "ACTIVE-HUMAN-LATEST")
        .expect("latest user");
    for k in 0..3 {
        store
            .append_message(
                &thread.id,
                MessageRole::System,
                &format!(
                    "[Permissions: operator approved `shell_exec` with arguments {{\"command\":\"active-{k}\"}}. Execution succeeded: {{\"exit_code\":0}}.]"
                ),
            )
            .expect("active sys");
    }

    let loaded = store
        .list_messages_for_thread_from_watermark(&thread.id, None, MAX_LLM_CONTEXT_MESSAGES)
        .expect("loaded");

    // ALL 6 historical user/assistant turns + latest user + 3 active continuations must be present!
    for turn in 0..6 {
        assert!(
            loaded
                .iter()
                .any(|m| m.role == MessageRole::User && m.body == format!("HUMAN-TURN-{turn}")),
            "HUMAN-TURN-{turn} must never be evicted by 300 historical system rows"
        );
        assert!(
            loaded
                .iter()
                .any(|m| m.role == MessageRole::Assistant && m.body == format!("REPLY-TURN-{turn}")),
            "REPLY-TURN-{turn} must never be evicted by 300 historical system rows"
        );
    }
    assert!(
        loaded
            .iter()
            .any(|m| m.role == MessageRole::User && m.body == "ACTIVE-HUMAN-LATEST")
    );
    let active_sys_count = loaded
        .iter()
        .filter(|m| m.role == MessageRole::System && m.body.contains("active-"))
        .count();
    assert_eq!(active_sys_count, 3);
    assert!(
        !loaded
            .iter()
            .any(|m| m.role == MessageRole::System && m.body.contains("cmd-0-0")),
        "historical system continuations before latest user must not consume SQLite context rows"
    );
}

#[tokio::test]
async fn p0_p1_working_plan_and_tool_ledger_preserve_static_kv_cache_prefix_and_survive_compaction()
{
    let dir = TempDir::new().expect("tempdir");
    let ws_root = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_root).expect("ws");
    let store = SqliteStore::open(dir.path().join("kv_plan.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Coder").expect("agent");

    let secret_val = "krewos-vault-secret-plan-xyz987654";

    // Turn 1: agent calls `update_plan(set)` + `write_file(NOTES.md)` -> completes.
    // Turn 2: agent calls `update_plan(update_step)` -> completes.
    // Turn 3 (after compaction): agent answers without tools, seeing BOTH the persisted working
    // plan AND the verified tool ledger in `tail_system` while `leading_system` stays static.
    // Turn 4: agent calls `update_plan(clear)` -> clears plan.
    // Turn 5: plan block disappears cleanly.
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            "Turn 1 complete.".into(),
            String::new(),
            "Turn 2 complete.".into(),
            "Turn 3 verified.".into(),
            String::new(),
            "Plan cleared.".into(),
            "Turn 5 clean.".into(),
        ],
        vec![
            vec![
                ToolCallRequest {
                    call_id: "c-plan-set".into(),
                    tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                    arguments: json!({
                        "action": "set",
                        "objective": format!("Ship auth refactor with {secret_val}"),
                        "constraints": ["ANCHOR-PLAN-5512", "Zero unwrap in production"],
                        "steps": [
                            { "id": "s1", "title": "Write NOTES.md", "status": "in_progress" },
                            { "id": "s2", "title": "Run full test suite", "status": "pending" }
                        ],
                        "notes": "Touching NOTES.md first"
                    }),
                },
                ToolCallRequest {
                    call_id: "c-write-notes".into(),
                    tool_name: WRITE_FILE_TOOL_NAME.into(),
                    arguments: json!({
                        "path": "NOTES.md",
                        "content": "# Refactor Plan\n",
                        "overwrite": true
                    }),
                },
            ],
            vec![],
            vec![ToolCallRequest {
                call_id: "c-plan-step".into(),
                tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                arguments: json!({
                    "action": "update_step",
                    "step_id": "s1",
                    "status": "done",
                    "note": "NOTES.md created"
                }),
            }],
            vec![],
            vec![],
            vec![ToolCallRequest {
                call_id: "c-plan-clear".into(),
                tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                arguments: json!({ "action": "clear" }),
            }],
            vec![],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_shell_exec_config(Some(ShellExecConfig::new(
        SandboxIdentity::Inherit,
        ws_root,
    )))
    .with_context_tools(true)
    .with_ingress_stub_sequential_provider(stub);
    let app = store_api_test_router(state.clone());
    seed_vault_secret(&app, &agent.id, "DEPLOY_KEY", secret_val).await;

    let (st1, r1) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "message": "Start the refactor plan." }),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    let thread_id = r1["completed"]["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();

    let (st2, _) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "Mark step 1 done." }),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);

    // Manually advance compaction watermark past Turn 1 to prove the working plan survives
    // compaction completely intact!
    let tid_for_compact = thread_id.clone();
    state
        .call_store(move |store| {
            let msgs = store.list_messages_for_thread(&tid_for_compact)?;
            store.update_thread_compaction(
                &tid_for_compact,
                "## Active Objective & Constraints\n- Auth refactor underway.",
                &msgs[1].id,
            )
        })
        .await
        .expect("compact");

    let (st3, _) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "Report current plan state." }),
    )
    .await;
    assert_eq!(st3, StatusCode::OK);

    let (st4, _) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "All done, clear the plan." }),
    )
    .await;
    assert_eq!(st4, StatusCode::OK);

    let (st5, _) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "Next topic." }),
    )
    .await;
    assert_eq!(st5, StatusCode::OK);

    let prompts = probe.captured_prompts();
    // Prompt 0 = Turn 1 step 0 (before plan/write); Prompt 2 = Turn 2 step 0 (after plan+write!).
    // `leading_system` MUST stay 100% byte-for-byte identical between Turn 1 and Turn 2 despite
    // `update_plan` and `write_file` mutating dynamic runtime state!
    assert_eq!(
        leading_system_prefix(&prompts[0]),
        leading_system_prefix(&prompts[2]),
        "leading_system prefix must remain 100% static for KV cache hits when plan & tool ledger mutate"
    );

    // Prompt 2 (Turn 2) must carry active_plan + verified tool ledger in `tail_system` (after transcript).
    let tail_turn2: Vec<&ChatCompletionMessage> = prompts[2]
        .iter()
        .skip_while(|m| m.role == "system")
        .filter(|m| m.role == "system")
        .collect();
    let plan_block_t2 = tail_turn2
        .iter()
        .find(|m| m.content.starts_with(WORKING_PLAN_SYSTEM_PREFIX))
        .expect("Turn 2 must include active working plan in tail_system");
    assert!(plan_block_t2.content.contains("ANCHOR-PLAN-5512"));
    assert!(!plan_block_t2.content.contains(secret_val));

    let ledger_block_t2 = tail_turn2
        .iter()
        .find(|m| m.content.starts_with(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX))
        .expect("Turn 2 must include verified tool ledger in tail_system");
    assert!(ledger_block_t2.content.contains("NOTES.md"));
    assert!(
        !ledger_block_t2.content.contains("[update_plan]"),
        "update_plan must not duplicate itself in tool_execution_ledger"
    );

    // Prompt 4 (Turn 3, AFTER compaction!) must still carry updated step s1=[x] in tail_system!
    let plan_block_t3 = prompts[4]
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(WORKING_PLAN_SYSTEM_PREFIX))
        .expect("Working plan must survive thread compaction");
    assert!(
        plan_block_t3
            .content
            .contains("[x] s1: Write NOTES.md — NOTES.md created")
    );
    assert!(
        plan_block_t3
            .content
            .contains("[ ] s2: Run full test suite")
    );

    // Prompt 7 (Turn 5, after `clear`) must no longer inject an active working plan block.
    assert!(
        !prompts[7]
            .iter()
            .any(|m| m.role == "system" && m.content.starts_with(WORKING_PLAN_SYSTEM_PREFIX)),
        "cleared working plan must disappear from subsequent turns"
    );
}

#[derive(Clone)]
struct CompactionCaptureState {
    compaction_requests: Arc<Mutex<Vec<Value>>>,
}

async fn mock_compaction_llm(
    State(state): State<CompactionCaptureState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let is_compaction = body["messages"].as_array().is_some_and(|msgs| {
        msgs.iter().any(|m| {
            m["role"] == "system"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("compress chat transcripts"))
        })
    });
    let reply = if is_compaction {
        state.compaction_requests.lock().expect("lock").push(body);
        // Deliberately return an oversized (> 6,000 chars) summary to verify hard capping!
        format!(
            "## Active Objective & Constraints\n- Preserve AUTH-INVARIANT-42\n{}",
            "summary-line ".repeat(700)
        )
    } else {
        "Acknowledged after compaction.".to_string()
    };
    let sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": reply } }] })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse,
    )
        .into_response()
}

#[tokio::test]
async fn p1_structured_compaction_includes_tool_audit_scrubs_secrets_and_caps_summary_size() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("structured_compact.sqlite");
    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Engineer").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");

    let secret_val = "krewos-compact-secret-token-774411";

    // Seed 6 rich exchanges (12 messages < 16!) + a finalized tool audit row in the early window,
    // with a tight configured `context_max_chars = 24_000` to trigger budget-aware compaction!
    for i in 0..6 {
        store
            .append_turn_messages(
                &thread.id,
                &format!("User spec {i}: {}", "s".repeat(2_000)),
                &format!("Assistant impl {i}: {}", "a".repeat(2_000)),
            )
            .expect("append");
        if i == 1 {
            let seq = store
                .record_tool_audit(NewToolAudit {
                    turn_id: Some("turn-audit-1".into()),
                    thread_id: Some(thread.id.clone()),
                    agent_id: agent.id.clone(),
                    call_id: "call-edit-auth".into(),
                    tool_name: WRITE_FILE_TOOL_NAME.into(),
                    audit_token: "audit-workspace-tools".into(),
                    decision: ToolAuditDecision::Allowed,
                    refuse_reason: None,
                    rule_id: None,
                    arguments: json!({ "path": "src/auth_v2.rs" }),
                })
                .expect("audit");
            store
                .finish_tool_audit_with_details(
                    seq,
                    ToolAuditOutcome::Executed,
                    Some(true),
                    None,
                    None,
                    Some(&format!(
                        "created \"src/auth_v2.rs\" (+42/-0 lines) using {secret_val}"
                    )),
                    None,
                )
                .expect("finish audit");
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nb");
    let port = listener.local_addr().expect("addr").port();
    let mock_app = Router::new()
        .route("/v1/chat/completions", post(mock_compaction_llm))
        .with_state(CompactionCaptureState {
            compaction_requests: Arc::clone(&captured),
        });
    let (tx, rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("tokio listener"),
                mock_app,
            )
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
        });
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let limits = TurnLimits {
        context_max_chars: ContextMaxChars::new(24_000).expect("24k"),
        ..Default::default()
    };

    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        format!("http://127.0.0.1:{port}/v1"),
        "test-model",
        store,
    )
    .with_turn_limits(limits);
    let app = store_api_test_router(state.clone());
    seed_vault_secret(&app, &agent.id, "DB_PASSWORD", secret_val).await;

    let (st, _) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread.id, "message": "Continue implementation." }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let reqs = captured.lock().expect("lock").clone();
    assert_eq!(
        reqs.len(),
        1,
        "expected exactly 1 structured compaction call"
    );
    let user_prompt = reqs[0]["messages"][1]["content"]
        .as_str()
        .expect("compaction user prompt");
    assert!(user_prompt.contains("## Active Objective & Constraints"));
    assert!(user_prompt.contains("## Verified Workspace & Tool State"));
    assert!(
        user_prompt.contains("Verified tool executions during this excerpt:"),
        "compaction prompt must include tool executions from the summarized window"
    );
    assert!(user_prompt.contains("src/auth_v2.rs"));
    assert!(
        !user_prompt.contains(secret_val),
        "compaction tool excerpt must scrub Vault secrets"
    );

    let compaction = state
        .call_store(move |s| s.get_thread_compaction(&thread.id))
        .await
        .expect("get compaction");
    assert!(compaction.summary.contains("AUTH-INVARIANT-42"));
    assert!(
        compaction.summary.chars().count() <= THREAD_SUMMARY_MAX_CHARS,
        "persisted summary must be capped at THREAD_SUMMARY_MAX_CHARS ({}), got {}",
        THREAD_SUMMARY_MAX_CHARS,
        compaction.summary.chars().count()
    );

    let _ = tx.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn p2_search_thread_history_recalls_archived_messages_tools_diacritics_and_enforces_isolation()
 {
    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("episodic_recall.sqlite")).expect("open");
    store.migrate().expect("migrate");

    let agent_a = store.create_agent("Alpha").expect("agent a");
    let agent_b = store.create_agent("Beta").expect("agent b");
    let thread_a = store.create_thread(&agent_a.id).expect("thread a");
    let thread_b = store.create_thread(&agent_b.id).expect("thread b");

    let secret_val = "krewos-archive-secret-991122";

    // Seed archived messages in thread_a (behind compaction watermark) + a private message in thread_b.
    let (m_spec, _) = store
        .append_turn_messages(
            &thread_a.id,
            &format!("SPEC-ALPHA-9941: définir les règles d'authentification avec {secret_val}"),
            "Validé pour SPEC-ALPHA-9941.",
        )
        .expect("spec msg");
    let (m_other, _) = store
        .append_turn_messages(
            &thread_b.id,
            "OTHER-THREAD-SECRET-8888: SPEC-ALPHA-9941 top secret",
            "Private beta reply.",
        )
        .expect("other thread msg");

    // Add 20 newer exchanges in thread_a and advance compaction watermark past m_spec!
    for i in 0..20 {
        store
            .append_turn_messages(
                &thread_a.id,
                &format!("Later chat message {i}"),
                &format!("Later reply {i}"),
            )
            .expect("later");
    }
    let all_a = store.list_messages_for_thread(&thread_a.id).expect("all");
    store
        .update_thread_compaction(&thread_a.id, "Compacted older work.", &all_a[10].id)
        .expect("watermark");

    // Seed a historical tool audit row in thread_a.
    let seq = store
        .record_tool_audit(NewToolAudit {
            turn_id: Some("turn-old-tool".into()),
            thread_id: Some(thread_a.id.clone()),
            agent_id: agent_a.id.clone(),
            call_id: "call-cargo-edit".into(),
            tool_name: WRITE_FILE_TOOL_NAME.into(),
            audit_token: "audit-workspace-tools".into(),
            decision: ToolAuditDecision::Allowed,
            refuse_reason: None,
            rule_id: None,
            arguments: json!({ "path": "Cargo.toml" }),
        })
        .expect("audit");
    store
        .finish_tool_audit_with_details(
            seq,
            ToolAuditOutcome::Executed,
            Some(true),
            None,
            None,
            Some("edited \"Cargo.toml\" (+3/-1 lines)"),
            None,
        )
        .expect("finish");

    // Agent Alpha runs 4 search_thread_history calls in one turn:
    // 1. Query `SPEC-ALPHA-9941` (punctuation-safe FTS5 + archived_before_watermark=true + secret scrubbed)
    // 2. Query `regles authentification` (diacritic-insensitive French FTS5!)
    // 3. Query `Cargo.toml` with scope=`tools`
    // 4. `around_message_id` on `m_spec.id` + cross-thread `around_message_id` on `m_other.id` (must be rejected!)
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "Recovered archived spec.".into()],
        vec![
            vec![
                ToolCallRequest {
                    call_id: "h-spec".into(),
                    tool_name: SEARCH_THREAD_HISTORY_TOOL_NAME.into(),
                    arguments: json!({ "query": "SPEC-ALPHA-9941" }),
                },
                ToolCallRequest {
                    call_id: "h-diacritic".into(),
                    tool_name: SEARCH_THREAD_HISTORY_TOOL_NAME.into(),
                    arguments: json!({ "query": "regles authentification", "scope": "messages" }),
                },
                ToolCallRequest {
                    call_id: "h-tool".into(),
                    tool_name: SEARCH_THREAD_HISTORY_TOOL_NAME.into(),
                    arguments: json!({ "query": "Cargo.toml", "scope": "tools" }),
                },
                ToolCallRequest {
                    call_id: "h-around-ok".into(),
                    tool_name: SEARCH_THREAD_HISTORY_TOOL_NAME.into(),
                    arguments: json!({ "around_message_id": m_spec.id, "window": 1 }),
                },
                ToolCallRequest {
                    call_id: "h-around-cross".into(),
                    tool_name: SEARCH_THREAD_HISTORY_TOOL_NAME.into(),
                    arguments: json!({ "around_message_id": m_other.id, "window": 1 }),
                },
            ],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_context_tools(true)
    .with_ingress_stub_sequential_provider(stub);
    let app = store_api_test_router(state);
    seed_vault_secret(&app, &agent_a.id, "ARCHIVE_TOKEN", secret_val).await;

    let (st, _) = post_json(
        &app,
        "/api/turns",
        json!({
            "agent_id": agent_a.id,
            "thread_id": thread_a.id,
            "message": "Look up SPEC-ALPHA-9941 in our archived history."
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let prompts = probe.captured_prompts();
    let step1 = &prompts[1];
    let find_tool = |call_id: &str| -> Value {
        let raw = step1
            .iter()
            .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(call_id))
            .expect("tool output")
            .content
            .as_str();
        serde_json::from_str(raw).expect("valid tool json")
    };

    let spec_res = find_tool("h-spec");
    assert_eq!(spec_res["ok"], json!(true));
    assert!(spec_res["message_hits_count"].as_u64().unwrap_or(0) >= 1);
    let spec_str = spec_res.to_string();
    assert!(spec_str.contains("SPEC-ALPHA-9941"));
    assert!(
        !spec_str.contains("OTHER-THREAD-SECRET-8888"),
        "search_thread_history must NEVER leak messages from another thread"
    );
    assert!(
        !spec_str.contains(secret_val),
        "search_thread_history must scrub Vault secrets"
    );
    assert!(
        spec_res["message_hits"]
            .as_array()
            .expect("hits array")
            .iter()
            .any(|h| {
                h["message_id"].as_str() == Some(m_spec.id.as_str())
                    && h["archived_before_watermark"] == json!(true)
            }),
        "archived spec message must be returned with archived_before_watermark=true: {spec_res}"
    );

    let diacritic_res = find_tool("h-diacritic");
    assert_eq!(diacritic_res["ok"], json!(true));
    assert!(
        diacritic_res["message_hits_count"].as_u64().unwrap_or(0) >= 1,
        "FTS5 unicode61 remove_diacritics must match `règles` from query `regles`: {diacritic_res}"
    );

    let tool_res = find_tool("h-tool");
    assert_eq!(tool_res["ok"], json!(true));
    assert_eq!(tool_res["tool_hits_count"], json!(1));
    assert!(tool_res.to_string().contains("Cargo.toml"));

    let around_ok = find_tool("h-around-ok");
    assert_eq!(around_ok["ok"], json!(true));
    assert!(around_ok["messages"].as_array().expect("msgs").len() >= 2);
    assert!(!around_ok.to_string().contains(secret_val));

    let around_cross = find_tool("h-around-cross");
    assert!(
        around_cross.get("error").is_some(),
        "reading a message_id belonging to another thread must fail closed: {around_cross}"
    );
}

#[test]
fn p2_migration_v12_to_v13_backfills_messages_fts_and_creates_working_plans() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("v12_to_v13.sqlite");
    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Legacy").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    store
        .append_turn_messages(
            &thread.id,
            "PRE-V13-MARKER-8821: ancienne décision d'architecture",
            "Noté.",
        )
        .expect("seed msg");
    drop(store);

    // Rewind DB cleanly to schema v12 (simulating an existing production/local DB before v13).
    let conn = rusqlite::Connection::open(&db_path).expect("raw conn");
    conn.execute_batch(
        "
        DROP TRIGGER IF EXISTS trg_messages_fts_insert;
        DROP TRIGGER IF EXISTS trg_messages_fts_delete;
        DROP TRIGGER IF EXISTS trg_messages_fts_update;
        DROP TABLE IF EXISTS messages_fts;
        DROP TABLE IF EXISTS agent_working_plans;
        DELETE FROM schema_migrations WHERE version >= 13;
        PRAGMA user_version = 12;
        ",
    )
    .expect("rewind to v12");
    drop(conn);

    // Re-open and upgrade v12 -> v13.
    let upgraded = SqliteStore::open(&db_path).expect("reopen");
    upgraded.migrate().expect("upgrade v12 -> v13");
    assert_eq!(
        upgraded.schema_version().expect("version"),
        LATEST_SCHEMA_VERSION
    );

    // Pre-existing message must be immediately searchable via FTS5 backfill!
    let hits = upgraded
        .search_thread_messages_archive(&thread.id, "PRE-V13-MARKER-8821", None, 5)
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert!(hits[0].body.contains("ancienne décision"));
}

#[tokio::test]
async fn p3_verified_facts_tool_archives_pruning_and_duplicate_probe_guard() {
    use krewos_runtime::permissions::impact::canonical_readonly_probe_digest;
    use krewos_runtime::shell_exec::SHELL_EXEC_TOOL_NAME;
    use krewos_runtime::store::NewToolArchive;
    use krewos_runtime::{READ_FILE_TOOL_NAME, READ_TOOL_ARCHIVE_TOOL_NAME};

    let dir = TempDir::new().expect("tempdir");
    let ws_root = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_root).expect("ws");
    let store = SqliteStore::open(dir.path().join("p3_verified_state.sqlite")).expect("open");
    store.migrate().expect("migrate");
    assert_eq!(store.schema_version().expect("version"), 14);

    let agent = store.create_agent("Ash").expect("agent");
    let thread = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("dm thread");

    let agent_ws = ws_root.join(&agent.id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let secret_val = "vault-aws-session-secret-554433";
    let mut dump_lines = Vec::new();
    dump_lines.push("{".to_string());
    for i in 1..=260 {
        if i == 130 {
            dump_lines.push(format!(
                "  \"PrivateSubnetId\": \"subnet-0middle777\", \"SessionSecret\": \"{secret_val}\","
            ));
        } else if i == 131 {
            dump_lines.push("  \"AmiId\": \"ami-04060762724eee84a\",".to_string());
        } else {
            dump_lines.push(format!(
                "  \"RoutePadding_{i:03}\": \"rtb-0000000000000{i:03}\","
            ));
        }
    }
    dump_lines.push("  \"Status\": \"available\"\n}".to_string());
    std::fs::write(agent_ws.join("infra_dump.json"), dump_lines.join("\n")).expect("write dump");

    // Seed a prior succeeded ReadOnly `shell_exec` probe in `tool_archives` for `(thread, Ash)`.
    // Note: Ash has NO `Allow` rules, so `shell_exec` defaults to `* -> Ask`.
    store
        .record_tool_archive(&NewToolArchive {
            call_id: "call-aws-prior".into(),
            thread_id: thread.id.clone(),
            agent_id: agent.id.clone(),
            turn_id: Some("turn-seed".into()),
            audit_seq: Some(3),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            cmd_digest: canonical_readonly_probe_digest(
                "aws ec2 describe-subnets --vpc-id vpc-123",
            ),
            is_mutating: false,
            ok: true,
            exit_code: Some(0),
            timed_out: false,
            raw_output: "{\"Subnets\":[{\"SubnetId\":\"subnet-0middle777\"}]}\n".into(),
            truncated: false,
        })
        .expect("seed prior shell archive");

    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            // Turn 1 (5 steps: read_file -> update_plan(facts) -> read_tool_archive + dup shell_exec -> write_file -> reply)
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "Discovery locked in and main.tf written.".into(),
            // Turn 2 (1 step: re-run same shell_exec AFTER write_file mutation -> must NOT short-circuit, parks on Ask!)
            String::new(),
        ],
        vec![
            // Step 0: read verbose 12 KiB infra_dump.json
            vec![ToolCallRequest {
                call_id: "c-read-dump".into(),
                tool_name: READ_FILE_TOOL_NAME.into(),
                arguments: json!({ "path": "infra_dump.json", "limit": 300 }),
            }],
            // Step 1: mark s1 done and pin verified facts anchored to `c-read-dump`
            vec![ToolCallRequest {
                call_id: "c-plan-pin".into(),
                tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                arguments: json!({
                    "action": "set",
                    "objective": "Provision VPC route in Terraform",
                    "steps": [
                        { "id": "s1", "title": "Inspect VPC & AMI", "status": "done" },
                        { "id": "s2", "title": "Write Terraform route", "status": "in_progress" }
                    ],
                    "facts": [
                        {
                            "key": "vpc.private_subnet",
                            "value": format!("subnet-0middle777 {secret_val}"),
                            "source_call_id": "c-read-dump",
                            "step_id": "s1"
                        },
                        {
                            "key": "ami.al2023",
                            "value": "ami-04060762724eee84a",
                            "source_call_id": "c-read-dump",
                            "step_id": "s1"
                        }
                    ]
                }),
            }],
            // Step 2: query `read_tool_archive` for middle line AND attempt duplicate ReadOnly `shell_exec`
            vec![
                ToolCallRequest {
                    call_id: "c-read-arch".into(),
                    tool_name: READ_TOOL_ARCHIVE_TOOL_NAME.into(),
                    arguments: json!({
                        "call_id": "c-read-dump",
                        "query": "subnet-0middle777",
                        "context_lines": 1
                    }),
                },
                ToolCallRequest {
                    call_id: "c-dup-probe".into(),
                    tool_name: SHELL_EXEC_TOOL_NAME.into(),
                    arguments: json!({
                        "command": "  aws   ec2   describe-subnets   --vpc-id vpc-123 ",
                        "description": "Re-verify subnets"
                    }),
                },
            ],
            // Step 3: mutate workspace (`write_file` advances mutation watermark!)
            vec![ToolCallRequest {
                call_id: "c-write-tf".into(),
                tool_name: WRITE_FILE_TOOL_NAME.into(),
                arguments: json!({
                    "path": "main.tf",
                    "content": "resource \"aws_route\" \"private\" {}\n",
                    "overwrite": true
                }),
            }],
            // Step 4: final reply for Turn 1
            vec![],
            // Turn 2, Step 0: run same probe AFTER `write_file` mutation -> cache invalidated, parks on Ask!
            vec![ToolCallRequest {
                call_id: "c-post-mutate-probe".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": "aws ec2 describe-subnets --vpc-id vpc-123",
                    "description": "Re-check subnets after writing main.tf"
                }),
            }],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_shell_exec_config(Some(ShellExecConfig::new(
        SandboxIdentity::Inherit,
        ws_root,
    )))
    .with_context_tools(true)
    .with_ingress_stub_sequential_provider(stub);
    let app = store_api_test_router(state.clone());
    seed_vault_secret(&app, &agent.id, "AWS_SESSION_SECRET", secret_val).await;

    let (st1, r1) = post_json(
        &app,
        "/api/turns",
        json!({
            "agent_id": agent.id,
            "thread_id": thread.id,
            "message": "Discover VPC state and write main.tf."
        }),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "Turn 1 failed: {r1}");

    let prompts = probe.captured_prompts();
    assert_eq!(
        prompts.len(),
        5,
        "Turn 1 must complete in 5 LLM passes without parking on duplicate probe"
    );

    // At Step 2 (immediately after `update_plan`), `tail_system` MUST already project `Verified facts`
    // AND Round 0's bulky `c-read-dump` tool output MUST be asymmetrically pruned!
    let step2_prompt = &prompts[2];
    let step2_plan_block = step2_prompt
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(WORKING_PLAN_SYSTEM_PREFIX))
        .expect("Step 2 must immediately refresh active plan + verified facts in tail_system");
    assert!(step2_plan_block.content.contains("Verified facts"));
    assert!(
        step2_plan_block
            .content
            .contains("[s1] vpc.private_subnet =")
    );
    assert!(step2_plan_block.content.contains("ami-04060762724eee84a"));
    assert!(
        step2_plan_block.content.contains("[verified: read_file #"),
        "harness must stamp true tool provenance: {}",
        step2_plan_block.content
    );
    assert!(step2_plan_block.content.contains("Phase guardrail:"));
    assert!(
        !step2_plan_block.content.contains(secret_val),
        "Vault secret must never leak into projected Verified facts"
    );

    let pruned_dump_msg = step2_prompt
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("c-read-dump"))
        .expect("c-read-dump tool_result");
    assert!(
        pruned_dump_msg
            .content
            .contains(r#"Output archived in SQLite as call_id="c-read-dump""#),
        "Round 0 output must be pruned after update_plan checkpoint: {}",
        pruned_dump_msg.content
    );
    assert!(pruned_dump_msg.content.len() < 900);

    // At Step 3, verify `read_tool_archive` returned line 131 cleanly (scrubbed) AND `c-dup-probe`
    // was short-circuited BEFORE `Ask`!
    let step3_prompt = &prompts[3];
    let arch_res_raw = step3_prompt
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("c-read-arch"))
        .expect("c-read-arch result");
    let arch_res: Value = serde_json::from_str(&arch_res_raw.content).expect("arch json");
    assert_eq!(arch_res["ok"], json!(true));
    assert_eq!(arch_res["matching_lines_count"], json!(1));
    assert!(
        arch_res["matches"]
            .as_str()
            .unwrap_or("")
            .contains("subnet-0middle777")
    );
    assert!(!arch_res_raw.content.contains(secret_val));

    let dup_res_raw = step3_prompt
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("c-dup-probe"))
        .expect("c-dup-probe result");
    let dup_res: Value = serde_json::from_str(&dup_res_raw.content).expect("dup json");
    assert_eq!(dup_res["deduplicated"], json!(true));
    assert_eq!(dup_res["prior_call_id"], json!("call-aws-prior"));

    // Confirm 0 pending approvals were created during Turn 1!
    let tid_check1 = thread.id.clone();
    let pending_after_t1 = state
        .call_store(move |s| {
            s.list_tool_approval_requests(
                Some(&tid_check1),
                Some(krewos_runtime::permissions::ToolApprovalStatus::Pending),
                200,
            )
        })
        .await
        .expect("pending t1");
    assert!(
        pending_after_t1.is_empty(),
        "duplicate ReadOnly probe must short-circuit BEFORE Ask without creating an approval card"
    );

    // Turn 2: `write_file` (`main.tf`) mutated workspace in Step 3 of Turn 1, so re-running the
    // exact same `aws ec2 describe-subnets` command now bypasses dedup and properly parks on `Ask`!
    let (st2, r2) = post_json(
        &app,
        "/api/turns",
        json!({
            "agent_id": agent.id,
            "thread_id": thread.id,
            "message": "Now re-check subnets after writing main.tf."
        }),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "Turn 2 failed: {r2}");

    let tid_check2 = thread.id.clone();
    let pending_after_t2 = state
        .call_store(move |s| {
            s.list_tool_approval_requests(
                Some(&tid_check2),
                Some(krewos_runtime::permissions::ToolApprovalStatus::Pending),
                200,
            )
        })
        .await
        .expect("pending t2");
    assert_eq!(
        pending_after_t2.len(),
        1,
        "after a mutating tool (`write_file`), re-probing must NOT be suppressed and must park on Ask"
    );
    assert_eq!(pending_after_t2[0].call_id, "c-post-mutate-probe");
}

#[tokio::test]
async fn completed_working_plan_auto_clears_at_turn_end_while_recent_facts_stay_internal() {
    let dir = TempDir::new().expect("tempdir");
    let ws_root = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_root).expect("ws");
    std::fs::write(ws_root.join("values.yaml"), "namespace: kubecost\n").expect("write values");

    let store = SqliteStore::open(dir.path().join("auto_clear_plan.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Ash").expect("agent");

    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            // Turn 1: read_file -> set plan (1/2 done) + fact -> reply (incomplete plan stays)
            String::new(),
            String::new(),
            "Step 1 done, step 2 awaiting confirmation.".into(),
            // Turn 2: update_step s2 -> done (2/2 all terminal), NO explicit `clear` call!
            String::new(),
            "Deployment complete.".into(),
            // Turn 3: follow-up turn sees internal verified facts without stale checklist
            "Follow-up answered.".into(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "c-read-vals".into(),
                tool_name: krewos_runtime::READ_FILE_TOOL_NAME.into(),
                arguments: json!({ "path": "values.yaml" }),
            }],
            vec![ToolCallRequest {
                call_id: "c-plan-set".into(),
                tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                arguments: json!({
                    "action": "set",
                    "objective": "Deploy Kubecost",
                    "steps": [
                        { "id": "s1", "title": "Inspect values.yaml", "status": "done" },
                        { "id": "s2", "title": "Apply Helm release", "status": "in_progress" }
                    ],
                    "facts": [
                        {
                            "key": "kubecost.namespace",
                            "value": "kubecost",
                            "source_call_id": "c-read-vals",
                            "step_id": "s1"
                        }
                    ]
                }),
            }],
            vec![],
            vec![ToolCallRequest {
                call_id: "c-plan-finish".into(),
                tool_name: UPDATE_PLAN_TOOL_NAME.into(),
                arguments: json!({
                    "action": "update_step",
                    "step_id": "s2",
                    "status": "done"
                }),
            }],
            vec![],
            vec![],
        ],
    )
    .with_prompt_capture();
    let probe = stub.clone();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("env-default", "sk-test"),
        store,
    )
    .with_shell_exec_config(Some(ShellExecConfig::new(
        SandboxIdentity::Inherit,
        ws_root,
    )))
    .with_context_tools(true)
    .with_ingress_stub_sequential_provider(stub);
    let app = store_api_test_router(state.clone());

    // Turn 1 leaves plan at 1/2 (s2 in_progress): plan MUST remain active in SQLite.
    let (st1, r1) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "message": "Prepare Kubecost deployment." }),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "Turn 1 failed: {r1}");
    let thread_id = r1["completed"]["thread_id"]
        .as_str()
        .expect("thread_id")
        .to_string();

    let tid_after_t1 = thread_id.clone();
    let aid_after_t1 = agent.id.clone();
    let plan_after_t1 = state
        .call_store(move |s| s.get_working_plan(&tid_after_t1, &aid_after_t1))
        .await
        .expect("query plan t1");
    assert!(
        plan_after_t1.is_some(),
        "in-progress 1/2 working plan must survive across turns"
    );

    // Turn 2 marks s2 = done (2/2) without calling `action: "clear"`: plan MUST auto-clear at turn end!
    let (st2, r2) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "Finish deployment." }),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "Turn 2 failed: {r2}");

    let tid_after_t2 = thread_id.clone();
    let aid_after_t2 = agent.id.clone();
    let (plan_after_t2, facts_after_t2) = state
        .call_store(move |s| {
            Ok((
                s.get_working_plan(&tid_after_t2, &aid_after_t2)?,
                s.list_verified_facts(&tid_after_t2, &aid_after_t2)?,
            ))
        })
        .await
        .expect("query plan & facts t2");
    assert!(
        plan_after_t2.is_none(),
        "working plan whose steps are all done/skipped must auto-clear when turn finishes"
    );
    assert_eq!(
        facts_after_t2.len(),
        1,
        "recent (<24h) verified facts must stay available internally for follow-up turns"
    );

    // Turn 3 follow-up sees the recent verified fact in `tail_system`, without the finished checklist.
    let (st3, r3) = post_json(
        &app,
        "/api/turns",
        json!({ "agent_id": agent.id, "thread_id": thread_id, "message": "Which namespace was used?" }),
    )
    .await;
    assert_eq!(st3, StatusCode::OK, "Turn 3 failed: {r3}");

    let prompts = probe.captured_prompts();
    let turn3_prompt = prompts.last().expect("Turn 3 prompt");
    let turn3_plan_block = turn3_prompt
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(WORKING_PLAN_SYSTEM_PREFIX))
        .expect("Turn 3 must still inject recent verified facts in tail_system");
    assert!(turn3_plan_block.content.contains("kubecost.namespace"));
    assert!(
        !turn3_plan_block.content.contains("Deploy Kubecost"),
        "auto-cleared checklist objective/steps must no longer appear in Turn 3: {}",
        turn3_plan_block.content
    );
}
