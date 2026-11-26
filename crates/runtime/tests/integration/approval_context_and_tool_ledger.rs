//! Hermetic integration tests for:
//! - Multi-approval `shell_exec` loops (12 sequential approvals) with large `AGENTS.md` pressure:
//!   active human prompt (`ANCHOR-SPEC-7391` + 4 numbered rules) is NEVER evicted during the loop
//!   nor on the follow-up diagnostic turn, and historical `[Permissions: ...]` rows never pollute
//!   the transcript as fake human `user` messages.
//! - Cross-turn visibility of native workspace tool mutations (`write_file`, `edit_file`) and
//!   operator reverts via the compact, Vault-scrubbed verified tool execution ledger.
//! - Active thread compaction interacting with 12+ approval continuation rows (never advancing the
//!   compaction watermark to or past the active human request).
//! - Deterministic head+tail truncation with explicit omitted-volume metadata for approved tool
//!   outputs (preserving valid JSON and chained-command tails).
//! - Legacy SQLite v11 → v12 migration of `tool_audit_log` (`result_summary` + thread/agent index).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use krewos_runtime::agent_loop::StubByokProvider;
use krewos_runtime::clock::ManualClock;
use krewos_runtime::permissions::ToolApprovalStatus;
use krewos_runtime::shell_exec::{SHELL_EXEC_TOOL_NAME, SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::{
    Message, MessageRole, SqliteStore, ThreadCompactionState, ToolAuditDecision, ToolAuditOutcome,
};
use krewos_runtime::vault::VaultRedactor;
use krewos_runtime::{
    ByokCredentials, COMPILED_MESSAGES_MAX_CHARS, CompileTurnInput, CurrentTurnInput,
    EDIT_FILE_TOOL_NAME, RuntimeApiState, RuntimeEventBus, ToolCallRequest,
    VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX, WRITE_FILE_TOOL_NAME, compile_turn,
    format_bounded_approved_tool_result, plan_thread_compaction, store_api_test_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_workspace() -> (
    RuntimeApiState,
    std::path::PathBuf,
    std::path::PathBuf,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("krewos.sqlite");
    let ws_path = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_path).expect("create workspace root");

    let store = SqliteStore::open(&db_path).expect("open sqlite");
    store.migrate().expect("migrate");

    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let shell_cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws_path)
        .with_nproc_max(None)
        .with_timeout(Duration::from_secs(15));
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok_stub_llm(bus, ByokCredentials::new("llm", "sk-test"))
            .with_clock(clock)
            .with_shell_exec_config(Some(shell_cfg))
            .with_routine_tools(true)
            .with_vault_tools(true)
            .with_attached_sqlite_store(store);
    (state, db_path, ws_path, dir)
}

async fn create_agent(state: &RuntimeApiState, name: &str) -> String {
    let owned = name.to_string();
    state
        .call_store(move |store| Ok(store.create_agent(&owned)?.id))
        .await
        .expect("create agent")
}

async fn wait_for_pending_approval_id(
    state: &RuntimeApiState,
    thread_id: &str,
    seen: &std::collections::HashSet<String>,
) -> String {
    for _ in 0..200 {
        let tid = thread_id.to_string();
        let pending = state
            .call_store(move |store| {
                store.list_tool_approval_requests(Some(&tid), Some(ToolApprovalStatus::Pending), 10)
            })
            .await
            .expect("list approvals");
        if let Some(row) = pending.into_iter().find(|r| !seen.contains(&r.id)) {
            return row.id;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for pending approval on thread {thread_id}");
}

async fn wait_for_assistant_reply_and_idle(
    state: &RuntimeApiState,
    thread_id: &str,
    expected_substring: &str,
) {
    for _ in 0..250 {
        let tid = thread_id.to_string();
        let needle = expected_substring.to_string();
        let ready = state
            .call_store(move |store| {
                let active_turn = store.has_active_turn_on_thread(&tid)?;
                let parked = !store
                    .parked_interactive_agent_ids_on_thread(&tid)?
                    .is_empty();
                let has_reply = store
                    .list_messages_for_thread(&tid)?
                    .iter()
                    .any(|m| m.role == MessageRole::Assistant && m.body.contains(&needle));
                Ok(!active_turn && !parked && has_reply)
            })
            .await
            .expect("check idle");
        if ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for reply `{expected_substring}` on thread {thread_id}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_file_mutations_and_reverts_remain_visible_across_turns_and_scrub_secrets() {
    let (base_state, _db_path, _ws_path, _dir) = test_state_with_workspace();
    let agent_id = create_agent(&base_state, "LedgerAgent").await;

    let secret_val = "sk_live_CrossTurnSecret998877";
    let setup_app = store_api_test_router(base_state.clone());
    let vault_resp = setup_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{agent_id}"),
                        "name": "API_TOKEN",
                        "label": "API Token",
                        "value": secret_val,
                    })
                    .to_string(),
                ))
                .expect("vault req"),
        )
        .await
        .expect("vault resp");
    assert_eq!(vault_resp.status(), StatusCode::OK);

    // Turn 1: write_file NOTES.md -> edit_file NOTES.md -> final prose reply.
    // Turn 2: no-tool diagnostic turn -> must see verified write_file + edit_file trace in context.
    // Turn 3 (after operator revert): no-tool turn -> must see `[REVERTED by operator]`.
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            "Updated NOTES.md with anchor details.".into(),
            "Diagnostic turn 2 reply.".into(),
            "Diagnostic turn 3 reply.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call-write-notes".into(),
                tool_name: WRITE_FILE_TOOL_NAME.into(),
                arguments: json!({
                    "path": "NOTES.md",
                    "content": "# Audit ANCHOR-SPEC-7391\nline 1\n",
                    "overwrite": true
                }),
            }),
            Some(ToolCallRequest {
                call_id: "call-edit-notes".into(),
                tool_name: EDIT_FILE_TOOL_NAME.into(),
                arguments: json!({
                    "path": "NOTES.md",
                    "old_text": "line 1",
                    "new_text": format!("line 1 updated ({secret_val})")
                }),
            }),
            None,
            None,
            None,
        ],
    )
    .with_prompt_capture();

    let state = base_state.with_ingress_stub_sequential_provider(stub.clone());
    let app = store_api_test_router(state.clone());

    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent_id,
                        "message": "Create and update NOTES.md for ANCHOR-SPEC-7391."
                    })
                    .to_string(),
                ))
                .expect("req1"),
        )
        .await
        .expect("resp1");
    assert_eq!(r1.status(), StatusCode::OK);

    // Turn 2: diagnostic prompt with no tools.
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent_id,
                        "message": "Diagnostic: do you see tool proof for NOTES.md?"
                    })
                    .to_string(),
                ))
                .expect("req2"),
        )
        .await
        .expect("resp2");
    assert_eq!(r2.status(), StatusCode::OK);

    let prompts_after_t2 = stub.captured_prompts();
    // Pass 0: write_file, Pass 1: edit_file, Pass 2: final reply, Pass 3: Turn 2 diagnostic!
    assert_eq!(prompts_after_t2.len(), 4);
    let diag_prompt = &prompts_after_t2[3];
    let ledger_msg = diag_prompt
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX))
        .expect("Turn 2 prompt must include verified tool execution ledger in leading system");
    assert!(
        ledger_msg.content.contains("[write_file] ok") && ledger_msg.content.contains("NOTES.md"),
        "ledger must prove write_file NOTES.md: {}",
        ledger_msg.content
    );
    assert!(
        ledger_msg.content.contains("[edit_file] ok") && ledger_msg.content.contains("edited"),
        "ledger must prove edit_file NOTES.md: {}",
        ledger_msg.content
    );
    assert!(
        !ledger_msg.content.contains(secret_val),
        "ledger must never leak Vault secrets: {}",
        ledger_msg.content
    );

    // Verify Turn 2 transcript has ONLY the real human & assistant messages (2 user + 1 assistant).
    let non_system: Vec<&str> = diag_prompt
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| m.role.as_str())
        .collect();
    assert_eq!(non_system, vec!["user", "assistant", "user"]);

    // Revert the latest edit via HTTP API, then run Turn 3 and verify `[REVERTED by operator]`.
    let aid_lookup = agent_id.clone();
    let latest_entry_id = state
        .call_store(move |store| {
            let rows = store.list_workspace_edit_journal(Some(&aid_lookup), None, 10)?;
            Ok(rows[0].id.clone())
        })
        .await
        .expect("journal");

    let rev_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{agent_id}/workspace/revert/{latest_entry_id}"
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .expect("revert req"),
        )
        .await
        .expect("revert resp");
    assert_eq!(rev_resp.status(), StatusCode::OK);

    let r3 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent_id,
                        "message": "Check status of NOTES.md edit."
                    })
                    .to_string(),
                ))
                .expect("req3"),
        )
        .await
        .expect("resp3");
    assert_eq!(r3.status(), StatusCode::OK);

    let prompts_after_t3 = stub.captured_prompts();
    let t3_ledger = prompts_after_t3
        .last()
        .expect("t3 prompt")
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX))
        .expect("t3 ledger");
    assert!(
        t3_ledger.content.contains("[REVERTED by operator]"),
        "reverted workspace mutation must be flagged in ledger: {}",
        t3_ledger.content
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twelve_sequential_shell_approvals_never_evict_human_prompt_or_pollute_followup() {
    const APPROVAL_STEPS: usize = 12;

    let (base_state, _db_path, ws_path, _dir) = test_state_with_workspace();
    let agent_id = create_agent(&base_state, "ApprovalLoopAgent").await;

    // Seed a realistic 15.5 KB `AGENTS.md` to create the same char-budget pressure as production.
    let agent_ws = ws_path.join(&agent_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let big_agents_md = "Workspace guidance line for context pressure testing.\n".repeat(290);
    std::fs::write(agent_ws.join("AGENTS.md"), &big_agents_md).expect("write AGENTS.md");

    // Step 0: write_file NOTES.md -> step 1..12: 12 sequential shell_exec calls (Ask) -> final reply
    // -> diagnostic turn with no tools.
    let mut replies = Vec::new();
    let mut tools = Vec::new();
    // Pass 0 (initial turn, step 0): write_file NOTES.md
    replies.push(String::new());
    tools.push(Some(ToolCallRequest {
        call_id: "call-write-notes-0".into(),
        tool_name: WRITE_FILE_TOOL_NAME.into(),
        arguments: json!({
            "path": "NOTES.md",
            "content": "# Audit ANCHOR-SPEC-7391\nCreated before 12 shell approvals.\n",
            "overwrite": true
        }),
    }));
    // Pass 1 (initial turn, step 1): shell_exec #1 -> parks!
    // Passes 2..=12 (resumes 1..11): shell_exec #2..#12 -> each parks!
    for i in 1..=APPROVAL_STEPS {
        replies.push(String::new());
        tools.push(Some(ToolCallRequest {
            call_id: format!("call-shell-{i}"),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({
                "command": format!("printf 'STEP-{i}-HEAD %04000d STEP-{i}-TAIL\\n' 0"),
                "description": format!("Sequential check {i} of {APPROVAL_STEPS}")
            }),
        }));
    }
    // Pass 13 (resume #12): final assistant reply for the task.
    replies.push("All 12 checks complete. STATUT-VALIDATION: CONFORME-7391".into());
    tools.push(None);
    // Pass 14 (follow-up diagnostic turn): no tools.
    replies.push("Diagnostic verified.".into());
    tools.push(None);

    let stub =
        StubByokProvider::with_sequential_replies_and_tools(replies, tools).with_prompt_capture();
    let state = base_state.with_ingress_stub_sequential_provider(stub.clone());
    let app = store_api_test_router(state.clone());

    let anchor_prompt = "ANCHOR-SPEC-7391\n1. Rule DELTA-904\n2. Never overwrite outside scope\n3. End with STATUT-VALIDATION: CONFORME-7391\n4. Run 12 sequential shell_exec checks after writing NOTES.md.";

    let init_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent_id,
                        "message": anchor_prompt
                    })
                    .to_string(),
                ))
                .expect("init req"),
        )
        .await
        .expect("init resp");
    assert_eq!(init_resp.status(), StatusCode::OK);

    let aid_for_tid = agent_id.clone();
    let thread_id = state
        .call_store(move |store| Ok(store.agent_dm_thread(&aid_for_tid)?.expect("dm").id))
        .await
        .expect("thread id");

    let mut approved_ids = std::collections::HashSet::new();
    for step in 1..=APPROVAL_STEPS {
        let appr_id = wait_for_pending_approval_id(&state, &thread_id, &approved_ids).await;
        approved_ids.insert(appr_id.clone());
        let appr_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("approve req"),
            )
            .await
            .expect("approve resp");
        assert_eq!(
            appr_resp.status(),
            StatusCode::OK,
            "approval step {step} failed"
        );
    }

    wait_for_assistant_reply_and_idle(&state, &thread_id, "CONFORME-7391").await;

    // Immediately send the follow-up diagnostic prompt (no tools), retrying briefly if the
    // finishing continuation task is still dropping its in-memory DM thread guard.
    let mut diag_status = StatusCode::CONFLICT;
    for _ in 0..50 {
        let diag_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/turns")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": agent_id,
                            "thread_id": thread_id,
                            "message": "Diagnostic: list user/assistant messages, quote ANCHOR-SPEC-7391, confirm NOTES.md write."
                        })
                        .to_string(),
                    ))
                    .expect("diag req"),
            )
            .await
            .expect("diag resp");
        diag_status = diag_resp.status();
        if diag_status != StatusCode::CONFLICT {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(diag_status, StatusCode::OK);

    let captured = stub.captured_prompts();
    // 2 passes in initial turn (write_file + shell#1) + 12 resume passes (shell#2..#12 + final) + 1 diagnostic = 15
    assert_eq!(captured.len(), APPROVAL_STEPS + 3);

    // 1. On EVERY single resume pass (indices 2..=13), verify:
    //    - `ANCHOR-SPEC-7391` is STILL present in a `user` message (never evicted!).
    //    - At most ONE coalesced continuation message is present (never N separate fake `user` rows!).
    //    - Verified tool execution ledger ALREADY proves `write_file` on `NOTES.md` from resume #1 onwards!
    for (pass_idx, prompt) in captured.iter().enumerate().take(APPROVAL_STEPS + 2).skip(2) {
        let user_msgs: Vec<&str> = prompt
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            user_msgs.len(),
            2,
            "resume pass {pass_idx} must have exactly [initial human prompt, 1 coalesced continuation], got {} user msgs",
            user_msgs.len()
        );
        assert!(
            user_msgs[0].contains("ANCHOR-SPEC-7391") && user_msgs[0].contains("Rule DELTA-904"),
            "resume pass {pass_idx} evicted the active human prompt!"
        );
        let ledger = prompt
            .iter()
            .find(|m| {
                m.role == "system" && m.content.starts_with(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX)
            })
            .expect("resume pass must carry verified tool ledger");
        assert!(
            ledger.content.contains("[write_file] ok") && ledger.content.contains("NOTES.md"),
            "resume pass {pass_idx} lost proof of Step 0 write_file NOTES.md: {}",
            ledger.content
        );
    }

    // 2. On the follow-up diagnostic pass (last captured prompt), verify:
    //    - ZERO `[Permissions: operator approved` messages in the transcript!
    //    - Exact transcript roles: ["user", "assistant", "user"]!
    //    - `user[0]` is verbatim `ANCHOR-SPEC-7391` + 4 rules!
    //    - Leading system verified tool ledger proves `write_file NOTES.md` AND approved `shell_exec` calls!
    let diag_prompt = captured.last().expect("diagnostic prompt");
    let non_system: Vec<(&str, &str)> = diag_prompt
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| (m.role.as_str(), m.content.as_str()))
        .collect();
    assert_eq!(
        non_system.len(),
        3,
        "diagnostic turn must contain ONLY [initial human prompt, final assistant, diagnostic prompt], got: {non_system:?}"
    );
    assert_eq!(non_system[0].0, "user");
    assert!(non_system[0].1.contains("ANCHOR-SPEC-7391"));
    assert!(non_system[0].1.contains("Rule DELTA-904"));
    assert_eq!(non_system[1].0, "assistant");
    assert!(non_system[1].1.contains("CONFORME-7391"));
    assert_eq!(non_system[2].0, "user");
    assert!(non_system[2].1.contains("Diagnostic:"));
    assert!(
        !non_system
            .iter()
            .any(|(_, body)| body.contains("[Permissions: operator approved")),
        "historical `[Permissions: operator approved` continuations must NEVER appear as transcript messages"
    );

    let diag_ledger = diag_prompt
        .iter()
        .find(|m| m.role == "system" && m.content.starts_with(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX))
        .expect("diagnostic turn must carry verified tool execution ledger");
    assert!(
        diag_ledger.content.contains("[write_file] ok") && diag_ledger.content.contains("NOTES.md"),
        "diagnostic ledger must prove write_file NOTES.md: {}",
        diag_ledger.content
    );
    assert!(
        diag_ledger.content.contains("[shell_exec]"),
        "diagnostic ledger must record executed shell_exec calls: {}",
        diag_ledger.content
    );
}

#[test]
fn active_compaction_and_soft_trim_never_evict_active_human_prompt_under_fifteen_approvals() {
    let mut history = Vec::new();
    // 20 prior real exchanges (40 rows) so compaction is definitely eligible.
    for i in 0..20 {
        history.push(Message {
            id: format!("old-u-{i}"),
            thread_id: "t1".into(),
            role: MessageRole::User,
            body: format!("Old user turn {i} {}", "a".repeat(200)),
            created_at: format!("2026-01-01T00:00:{i:02}.000000000Z"),
            agent_id: None,
            turn_status: None,
        });
        history.push(Message {
            id: format!("old-a-{i}"),
            thread_id: "t1".into(),
            role: MessageRole::Assistant,
            body: format!("Old assistant turn {i} {}", "b".repeat(200)),
            created_at: format!("2026-01-01T00:00:{i:02}.500000000Z"),
            agent_id: Some("helios".into()),
            turn_status: None,
        });
    }
    // Active human prompt.
    let active_human_id = "active-u-anchor";
    history.push(Message {
        id: active_human_id.into(),
        thread_id: "t1".into(),
        role: MessageRole::User,
        body: "ANCHOR-SPEC-7391: 4 rules here — never evict me.".into(),
        created_at: "2026-01-01T00:01:00.000000000Z".into(),
        agent_id: None,
        turn_status: None,
    });
    // 15 heavy `[Permissions: operator approved ...]` continuation rows (~3 KB each = 45 KB).
    for step in 1..=15 {
        history.push(Message {
            id: format!("sys-cont-{step}"),
            thread_id: "t1".into(),
            role: MessageRole::System,
            body: format!(
                "[Permissions: operator approved `shell_exec` with arguments {{\"command\":\"check-{step}\"}}. Execution succeeded: {{\"exit_code\":0,\"stdout\":\"{}\"}}. Continue the task from this result without repeating the executed command; if another command is needed next, invoke `shell_exec` via a real tool call (never write pause text in your reply).]",
                "z".repeat(2_600)
            ),
            created_at: format!("2026-01-01T00:02:{step:02}.000000000Z"),
            agent_id: None,
            turn_status: None,
        });
    }

    // 1. Compaction must NEVER summarize or advance watermark past `active-u-anchor`.
    let plan = plan_thread_compaction(&history, &ThreadCompactionState::default())
        .expect("compaction plan for older prefix");
    assert!(
        !plan
            .messages_to_summarize
            .iter()
            .any(|m| m.id == active_human_id),
        "active human prompt must never be summarized away by compaction"
    );
    assert_ne!(plan.new_summary_through_id, active_human_id);

    // 2. Compile on resume #15 WITH active compaction AND large AGENTS.md -> active human prompt
    //    MUST survive and all 15 approvals MUST coalesce into 1 bounded message!
    let compaction = ThreadCompactionState {
        summary: "Earlier conversation summary.".into(),
        summary_through_id: Some(plan.new_summary_through_id),
    };
    let big_agents_md = "G".repeat(16_000);
    let latest_cont_body = history.last().expect("latest cont").body.clone();
    let compiled = compile_turn(&CompileTurnInput {
        workspace_agents_md: Some(&big_agents_md),
        compaction: Some(&compaction),
        max_chars: COMPILED_MESSAGES_MAX_CHARS,
        ..CompileTurnInput::new(&history, CurrentTurnInput::AppendNew(&latest_cont_body))
    });

    assert!(
        compiled
            .iter()
            .any(|m| m.role == "user" && m.content.contains("ANCHOR-SPEC-7391")),
        "active human prompt must NEVER be evicted under 15 approvals + compaction + 16KB AGENTS.md"
    );
    let continuation_msgs = compiled
        .iter()
        .filter(|m| m.role == "user" && m.content.contains("[Permissions: operator approved"))
        .count();
    assert_eq!(
        continuation_msgs, 1,
        "15 active approval continuations must coalesce into exactly 1 message"
    );
}

#[test]
fn approved_shell_truncation_preserves_valid_json_tail_and_omission_metadata() {
    let chained_stdout = format!(
        "PART_1_HEADER\n{}\nPART_2_FOOTER_CHECKSUM=99182",
        "middle-diagnostic-line\n".repeat(300)
    );
    let payload = json!({
        "exit_code": 0,
        "signal": null,
        "stdout": chained_stdout,
        "stderr": "",
        "timed_out": false,
        "truncated": false
    });
    let bounded = format_bounded_approved_tool_result(&payload, &VaultRedactor::new(&[]));
    assert!(
        !bounded.ends_with("…[truncated]"),
        "must not emit legacy silent raw-JSON tail chop: {bounded}"
    );
    let parsed: Value =
        serde_json::from_str(&bounded).expect("bounded approved tool output must stay valid JSON");
    assert_eq!(parsed["exit_code"], json!(0));
    assert_eq!(parsed["truncated"], json!(true));
    let stdout = parsed["stdout"].as_str().expect("stdout");
    assert!(stdout.contains("PART_1_HEADER"));
    assert!(stdout.contains("PART_2_FOOTER_CHECKSUM=99182"));
    assert!(stdout.contains("truncated "));
    assert!(parsed["stdout_total_chars"].as_u64().unwrap_or(0) > 6_000);
    assert!(parsed["stdout_omitted_chars"].as_u64().unwrap_or(0) > 2_500);
}

#[test]
fn migration_v12_upgrades_legacy_tool_audit_log_preserving_existing_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v11.sqlite");

    // Seed a real v11 schema (using current migrate, then downgrading tool_audit_log + user_version to v11).
    let store = SqliteStore::open(&db_path).expect("open");
    store.migrate().expect("initial migrate");
    let agent = store.create_agent("Legacy").expect("agent");
    let thread = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("dm");
    drop(store);

    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw open");
        conn.execute_batch(
            "
            DROP INDEX IF EXISTS idx_tool_audit_thread_agent;
            CREATE TABLE tool_audit_log_v11 (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                turn_id TEXT,
                thread_id TEXT,
                agent_id TEXT NOT NULL,
                call_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                audit_token TEXT NOT NULL,
                decision TEXT NOT NULL CHECK (decision IN ('allowed', 'refused', 'asked')),
                rule_id TEXT,
                refuse_reason TEXT,
                outcome_status TEXT NOT NULL CHECK (outcome_status IN
                    ('pending', 'awaiting_approval', 'refused', 'rejected_by_user', 'executed', 'failed', 'timed_out', 'interrupted')),
                ok INTEGER,
                arguments_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                finished_at TEXT
            );
            INSERT INTO tool_audit_log_v11 (
                turn_id, thread_id, agent_id, call_id, tool_name, audit_token,
                decision, outcome_status, ok, arguments_json, created_at, finished_at
            ) VALUES (
                'turn-old', 'thr-old', 'agent-old', 'call-old', 'write_file', 'audit-workspace-tools',
                'allowed', 'executed', 1, '{\"path\":\"OLD.md\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:01Z'
            );
            DROP TABLE tool_audit_log;
            ALTER TABLE tool_audit_log_v11 RENAME TO tool_audit_log;
            DELETE FROM schema_migrations WHERE version >= 12;
            PRAGMA user_version = 11;
            ",
        )
        .expect("downgrade to v11");
    }

    let upgraded = SqliteStore::open(&db_path).expect("reopen");
    upgraded.migrate().expect("migrate v11 -> latest");
    assert_eq!(
        upgraded.schema_version().expect("version"),
        krewos_runtime::store::LATEST_SCHEMA_VERSION
    );

    let old_rows = upgraded
        .list_tool_audit_for_thread_agent("thr-old", "agent-old", 10)
        .expect("list old");
    assert_eq!(old_rows.len(), 1);
    assert_eq!(old_rows[0].tool_name, "write_file");
    assert_eq!(old_rows[0].result_summary, None);

    let seq = upgraded
        .record_tool_audit(krewos_runtime::store::NewToolAudit {
            turn_id: Some("turn-new".into()),
            thread_id: Some(thread.id.clone()),
            agent_id: agent.id.clone(),
            call_id: "call-new".into(),
            tool_name: "write_file".into(),
            audit_token: "audit-workspace-tools".into(),
            decision: ToolAuditDecision::Allowed,
            rule_id: None,
            refuse_reason: None,
            arguments: json!({ "path": "NOTES.md" }),
        })
        .expect("record new");
    upgraded
        .finish_tool_audit_with_details(
            seq,
            ToolAuditOutcome::Executed,
            Some(true),
            None,
            None,
            Some("created \"NOTES.md\" (+2/-0, rev=abcd1234)"),
            None,
        )
        .expect("finish new");
    let new_rows = upgraded
        .list_tool_audit_for_thread_agent(&thread.id, &agent.id, 10)
        .expect("list new");
    assert_eq!(new_rows.len(), 1);
    assert_eq!(
        new_rows[0].result_summary.as_deref(),
        Some("created \"NOTES.md\" (+2/-0, rev=abcd1234)")
    );
}
