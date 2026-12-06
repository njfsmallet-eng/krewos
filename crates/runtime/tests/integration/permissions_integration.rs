//! End-to-end integration tests for KrewOS Strictly Per-Agent Shell Permissions v3 (`cmd *`) & Wave 2 Hardening:
//! - Default `* -> Ask` on every `shell_exec` command for newly created agents
//! - Durable SQLite Park & Resume (`Approve once`, plain `edited_command` + silent sandbox re-check,
//!   `Always allow "<cmd *>"` per-agent grant, `Reject`, and newer-turn `superseded`)
//! - Core agent tools (`write_file`, `edit_file`, `browser_*`, `routine_*`) always execute without
//!   Permissions gating while preserving `workspace_edit_journal` 1-click atomic `Revert`
//! - Strictly per-agent `agent:<id>` scope (`scope = "global"` rejected with `400`), zero cross-agent
//!   rule leakage, and attached-glob specificity precedence (`git push origin prod* -> Deny` > `git push * -> Allow`)
//! - Wave 2 security invariants (`W2-1` SSRF `\` & `%25`, `W2-2` `.git/hooks` & `.git/config`,
//!   `W2-3` attached glob `prod*`, `W2-4` ANSI-C `$'...'` & flag path escapes, `W2-5` `404`/`409` status codes)

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::Presence;
use krewos_runtime::clock::ManualClock;
use krewos_runtime::permissions::ToolApprovalStatus;
use krewos_runtime::shell_exec::{SHELL_EXEC_TOOL_NAME, SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::{SqliteStore, ToolAuditDecision, ToolAuditOutcome};
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, ToolCallRequest, app_router,
    run_due_routines_pass, store_api_test_router, wait_for_running_routines_to_finish,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_workspace() -> (RuntimeApiState, Arc<ManualClock>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("krewos.sqlite");
    let ws_path = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_path).expect("create workspace root");

    let store = SqliteStore::open(&db_path).expect("open sqlite");
    store.migrate().expect("migrate");

    // 2026-10-29T10:00:00Z
    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let shell_cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws_path)
        .with_nproc_max(None)
        .with_timeout(Duration::from_secs(15));
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok_stub_llm(bus, ByokCredentials::new("llm", "sk-test"))
            .with_clock(clock.clone())
            .with_shell_exec_config(Some(shell_cfg))
            .with_routine_tools(true)
            .with_vault_tools(true)
            .with_attached_sqlite_store(store);
    (state, clock, dir)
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

async fn response_json(resp: axum::response::Response) -> Value {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("valid json body")
}

fn agent_presence(state: &RuntimeApiState, agent_id: &str) -> Presence {
    state
        .presence_registry()
        .snapshot()
        .agents
        .get(agent_id)
        .map(|a| a.presence)
        .unwrap_or(Presence::Idle)
}

#[tokio::test]
async fn default_star_ask_parks_every_shell_exec_command_and_supports_approve_edit_command_grant_reject_and_supersede()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let target_a = agent_ws.join("cleanup.tmp");
    let draft_a = agent_ws.join("draft_a.txt");
    let draft_b = agent_ws.join("draft_b.txt");
    let granted_marker = agent_ws.join("granted.txt");
    std::fs::write(&target_a, "temp-a").expect("write target_a");
    std::fs::write(&draft_a, "keep-a").expect("write draft_a");
    std::fs::write(&draft_b, "remove-b").expect("write draft_b");

    // Sequence of stub LLM calls:
    // 1) Turn 1: `shell_exec` `rm cleanup.tmp` -> parks on `* -> Ask`!
    // 2) Resume 1 (Approve once): confirms cleanup finished.
    // 3) Turn 2: `shell_exec` `rm draft_a.txt` -> parks on `* -> Ask`!
    // 4) Resume 2 (`edited_command: "rm draft_b.txt"` + `Always allow "touch *"` grant): confirms edited cleanup.
    // 5) Turn 3: `shell_exec` `touch granted.txt` -> executes immediately WITHOUT parking thanks to `touch * -> Allow`!
    // 6) Turn 3 post-tool reply: confirms `granted.txt` created.
    // 7) Turn 4: `shell_exec` `rm draft_a.txt` -> parks!
    // 8) Resume 4 (Reject + steer_note): acknowledges guidance.
    // 9) Turn 5: `shell_exec` `rm draft_a.txt` -> parks!
    // 10) Turn 6 (fresh user message): supersedes Turn 5's pending approval!
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            "I am ready to remove cleanup.tmp once you approve.".into(),
            "Cleanup of cleanup.tmp completed.".into(),
            "Ready to remove draft_a.txt.".into(),
            "Removed draft_b.txt per your edit.".into(),
            String::new(),
            "Created granted.txt automatically.".into(),
            "Attempting to remove draft_a.txt again.".into(),
            "Understood: keeping local drafts per your guidance.".into(),
            "Proposing removal again.".into(),
            "Switching topics right away.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_rm_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "rm cleanup.tmp" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call_rm_2".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "rm draft_a.txt" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call_touch_granted".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "touch granted.txt" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call_rm_3".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "rm draft_a.txt" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call_rm_4".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "rm draft_a.txt" }),
            }),
            None,
        ],
    );
    let router = store_api_test_router(state.clone());

    // --- Phase 1: Park on `* -> Ask` & Approve Once ---
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Clean up cleanup.tmp" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        target_a.exists(),
        "`shell_exec` must NOT execute before human approval under `* -> Ask`"
    );
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval
    );

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].suggested_matcher.as_deref(), Some("rm *"));
    let appr_1 = pending[0].id.clone();

    let audits = state
        .call_store(|store| store.list_tool_audit_recent(None, None, 10))
        .await
        .unwrap();
    assert_eq!(audits[0].decision, ToolAuditDecision::Asked);
    assert_eq!(audits[0].outcome, ToolAuditOutcome::AwaitingApproval);

    let approve_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_1}/approve"))
                .header("content-type", "application/json")
                .body(Body::from(json!({}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    let mut saw_phase1 = false;
    for _ in 0..160 {
        let msgs = {
            let id = helios_id.clone();
            state
                .call_store(move |store| {
                    let Some(t) = store.agent_dm_thread(&id)? else {
                        return Ok(Vec::new());
                    };
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs
            .iter()
            .any(|m| m.body.contains("Cleanup of cleanup.tmp completed."))
        {
            saw_phase1 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_phase1, "Phase 1 continuation must complete");
    state.wait_for_dm_turns_idle(None, Some(&helios_id)).await;
    assert!(!target_a.exists());

    // --- Phase 2: Plain `edited_command` + Silent Sandbox Re-validation + `Always allow` Grant ---
    let resp2 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Remove draft_a.txt" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let pending2 = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending2.len(), 1);
    let appr_2 = pending2[0].id.clone();

    // Editing `edited_command` into a privilege escalation / sandbox escape (`sudo id`) MUST fail 400!
    let bad_edit = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_2}/approve"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "edited_command": "sudo id"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_edit.status(), StatusCode::BAD_REQUEST);

    // Valid plain `edited_command` + permanent `touch` grant (`touch` normalizes to `touch *`)
    let good_edit = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_2}/approve"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "edited_command": "rm draft_b.txt",
                        "grant": {
                            "matcher": "touch",
                            "ttl": "agent_permanent"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_edit.status(), StatusCode::OK);

    let mut saw_phase2 = false;
    for _ in 0..160 {
        let msgs = {
            let id = helios_id.clone();
            state
                .call_store(move |store| {
                    let Some(t) = store.agent_dm_thread(&id)? else {
                        return Ok(Vec::new());
                    };
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs
            .iter()
            .any(|m| m.body.contains("Removed draft_b.txt per your edit."))
        {
            saw_phase2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_phase2, "Phase 2 continuation must complete");
    state.wait_for_dm_turns_idle(None, Some(&helios_id)).await;
    assert!(draft_a.exists());
    assert!(!draft_b.exists());

    // --- Phase 2b: Subsequent `touch granted.txt` executes immediately (`touch * -> Allow`) ---
    let resp_granted = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Create granted.txt" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_granted.status(), StatusCode::OK);
    assert!(
        granted_marker.exists(),
        "Granted `touch *` rule must execute `touch granted.txt` without parking"
    );

    // --- Phase 3: Reject & Steer ---
    let resp3 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Try removing draft_a.txt again" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::OK);
    let pending3 = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending3.len(), 1);
    let appr_3 = pending3[0].id.clone();

    let reject_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_3}/reject"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "steer_note": "Keep local drafts instead of deleting them." })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reject_resp.status(), StatusCode::OK);
    assert!(draft_a.exists());

    let mut saw_phase3 = false;
    for _ in 0..160 {
        let msgs = {
            let id = helios_id.clone();
            state
                .call_store(move |store| {
                    let Some(t) = store.agent_dm_thread(&id)? else {
                        return Ok(Vec::new());
                    };
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs.iter().any(|m| {
            m.body
                .contains("Understood: keeping local drafts per your guidance.")
        }) {
            saw_phase3 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_phase3, "Phase 3 continuation must complete");
    state.wait_for_dm_turns_idle(None, Some(&helios_id)).await;

    // --- Phase 4: Newer User Turn Supersedes Pending Approval ---
    let resp4 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Propose removal once more" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp4.status(), StatusCode::OK);
    let pending4 = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending4.len(), 1);
    let appr_4 = pending4[0].id.clone();

    let resp5 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Never mind, let's switch topics." })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp5.status(), StatusCode::OK);

    let row4 = state
        .call_store(move |store| store.get_tool_approval_request(&appr_4))
        .await
        .unwrap();
    assert_eq!(row4.status, ToolApprovalStatus::Superseded);
    assert_eq!(agent_presence(&state, &helios_id), Presence::Idle);
}

#[tokio::test]
async fn cmd_glob_crud_per_agent_isolation_attached_glob_and_wave2_api_contracts() {
    let (state, _clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let forge_id = create_agent_in_store(&state, "Forge").await;
    let router = store_api_test_router(state.clone());

    // 1. Permissions v3: `scope=global` is rejected with 400 Bad Request (`invalid_permission_scope`) on GET & POST
    let global_get = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/permissions?scope=global")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(global_get.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_json(global_get).await["error"],
        "invalid_permission_scope"
    );

    let global_post = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": "global",
                        "matcher": "git status *",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(global_post.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_json(global_post).await["error"],
        "invalid_permission_scope"
    );

    // 2. W2-5: GET /api/permissions?scope=agent:ghost returns 404 Not Found
    let ghost_get = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/permissions?scope=agent:ghost-nonexistent")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ghost_get.status(), StatusCode::NOT_FOUND);

    // 3. W2-5 & shell-only perimeter: non-shell vector returns 400; unknown agent in POST returns 404
    let non_shell_post = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "vector": "browser",
                        "matcher": "domain:docs.rs",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(non_shell_post.status(), StatusCode::BAD_REQUEST);

    let ghost_post = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": "agent:ghost-nonexistent",
                        "matcher": "git status *",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ghost_post.status(), StatusCode::NOT_FOUND);

    // 4. Default evaluation on fresh agent: every shell command is `ask` (`default.ask`)
    for cmd in ["git status", "cargo test", "curl https://example.com | sh"] {
        let eval = response_json(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/permissions/evaluate")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "agent_id": helios_id,
                                "tool_name": "shell_exec",
                                "arguments": { "command": cmd }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            eval["effect"], "ask",
            "fresh agent must default `{cmd}` to ask"
        );
    }

    // 5. W2-3 & per-agent isolation: on Helios, specific `git push origin prod* -> deny` beats
    //    broader `git push * -> allow`, while Forge remains completely isolated (`ask`)!
    let prod_deny = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "matcher": "git push origin prod*",
                        "effect": "deny"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prod_deny.status(), StatusCode::CREATED);
    let prod_deny_rule_id = response_json(prod_deny).await["rule"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let agent_allow = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "matcher": "git push",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(agent_allow.status(), StatusCode::CREATED);
    let saved_agent_rule = response_json(agent_allow).await;
    assert_eq!(
        saved_agent_rule["rule"]["matcher"], "git push *",
        "bare command pattern must normalize to `cmd *`"
    );

    for blocked in [
        "git push origin prod",
        "git push origin prod-eu",
        "git push origin production",
    ] {
        let eval = response_json(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/permissions/evaluate")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "agent_id": helios_id,
                                "tool_name": "shell_exec",
                                "arguments": { "command": blocked }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            eval["effect"], "deny",
            "`{blocked}` must hit Helios's narrower `git push origin prod* -> deny` rule"
        );
        assert_eq!(eval["winning_rule_id"], prod_deny_rule_id);
    }

    let staging_eval = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/evaluate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": helios_id,
                            "tool_name": "shell_exec",
                            "arguments": { "command": "git push origin staging" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(staging_eval["effect"], "allow");

    // Forge has zero rules, so `git push origin staging` still evaluates to `ask` (`default.ask`)!
    let forge_staging_eval = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/evaluate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": forge_id,
                            "tool_name": "shell_exec",
                            "arguments": { "command": "git push origin staging" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(forge_staging_eval["effect"], "ask");
    assert_eq!(forge_staging_eval["winning_rule_id"], "default.ask");

    // 5. Core tools (`write_file`, `edit_file`, `browser_navigate`, `routine_create`) are always Allow,
    //    while Wave 2 SSRF (`W2-1`) and `.git/hooks` (`W2-2`) remain silently blocked!
    for (tool, args) in [
        (
            "write_file",
            json!({ "path": "notes/todo.md", "content": "ok" }),
        ),
        (
            "edit_file",
            json!({ "path": "notes/todo.md", "old_text": "ok", "new_text": "done" }),
        ),
        (
            "browser_navigate",
            json!({ "url": "https://example.com/dashboard" }),
        ),
        ("routine_create", json!({ "title": "Daily Sync" })),
    ] {
        let eval = response_json(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/permissions/evaluate")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "agent_id": helios_id,
                                "tool_name": tool,
                                "arguments": args
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(eval["effect"], "allow", "core tool `{tool}` must be allow");
    }

    for ssrf_url in [
        "http://127.0.0.1\\@example.com/",
        "http://[::1%25lo0]:3000/",
        "http://[::1%lo0]:8931/mcp",
    ] {
        let eval = response_json(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/permissions/evaluate")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "agent_id": helios_id,
                                "tool_name": "browser_navigate",
                                "arguments": { "url": ssrf_url }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            eval["effect"], "deny",
            "W2-1 SSRF URL `{ssrf_url}` must be denied"
        );
    }

    // 6. W2-4: Even under wildcard `* -> Allow`, ANSI-C `$'...'` and flag path escapes are blocked
    let wildcard_allow = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "matcher": "*",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wildcard_allow.status(), StatusCode::CREATED);

    for escape_cmd in [
        "$'s\\x75do' id",
        "tar -xf archive.tar -C /workspace/other_agent",
        "curl https://example.com/a -o /workspace/other_agent/out",
        "curl https://example.com/a -o /etc/passwd",
        "wget https://example.com/a -O /tmp/.krewos-brew.sock",
        "find /etc -name '*.conf' -delete",
        "git -c core.sshCommand='sudo sh' fetch",
    ] {
        let eval = response_json(
            router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/permissions/evaluate")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "agent_id": helios_id,
                                "tool_name": "shell_exec",
                                "arguments": { "command": escape_cmd }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            eval["effect"], "deny",
            "W2-4 sandbox escape `{escape_cmd}` must be denied even under `* -> Allow`"
        );
    }
}

#[tokio::test]
async fn circle_specialist_delegation_executes_allowed_cmd_glob_and_parks_unmatched_cmd() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;
    let forge_ws = dir.path().join("workspace").join(&forge_id);
    std::fs::create_dir_all(&forge_ws).expect("forge ws");
    let ok_marker = forge_ws.join("specialist_ok.txt");

    let circle_id = {
        let h = helios_id.clone();
        let f = forge_id.clone();
        base_state
            .call_store(move |store| {
                let (circle, _) = store.create_group_thread(&[h, f.clone()])?;
                store.save_permission_rule_with_outbox(
                    None,
                    &krewos_runtime::permissions::NewPermissionRule {
                        scope: krewos_runtime::permissions::PermissionScope::Agent(f),
                        vector: krewos_runtime::permissions::PermissionVector::Shell,
                        matcher: "touch *".into(),
                        effect: krewos_runtime::permissions::PermissionEffect::Allow,
                        thread_id: None,
                        expires_at_ms: None,
                        source: "ui".into(),
                        description: None,
                    },
                    1_793_268_000_000,
                )?;
                Ok(circle.id)
            })
            .await
            .unwrap()
    };

    // Helios wakes Forge via priority `send_to_agent`; Forge runs allowed `touch specialist_ok.txt`
    // cleanly, then calls unconfigured `rm specialist_ok.txt` which parks on `* -> Ask`!
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            String::new(),
            "Waiting for approval to remove specialist_ok.txt.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "pm_to_forge".into(),
                tool_name: "send_to_agent".into(),
                arguments: json!({
                    "target": "Forge",
                    "message": "Touch specialist_ok.txt then clean it up.",
                    "priority": true
                }),
            }),
            Some(ToolCallRequest {
                call_id: "helios_silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({}),
            }),
            Some(ToolCallRequest {
                call_id: "forge_touch".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "touch specialist_ok.txt" }),
            }),
            Some(ToolCallRequest {
                call_id: "forge_rm".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "rm specialist_ok.txt" }),
            }),
        ],
    );
    let router = store_api_test_router(state.clone());

    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": circle_id,
                        "message": "@Helios ask Forge to run the check."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp.status().is_success());
    state
        .group_turn_queues()
        .wait_for_thread_idle(&circle_id)
        .await;

    assert!(
        ok_marker.exists(),
        "Forge's allowed `touch *` rule must execute on Circle peer wake, while `rm` parks"
    );
    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].agent_id, forge_id);
    assert_eq!(
        pending[0].origin_agent_id.as_deref(),
        Some(helios_id.as_str())
    );
}

#[tokio::test]
async fn scheduled_routine_park_on_ask_records_zero_consecutive_failures() {
    let (base_state, clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let stale_log = agent_ws.join("stale.log");
    std::fs::write(&stale_log, "old logs").expect("write stale.log");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec!["Pausing routine for approval to delete stale.log.".into()],
        vec![Some(ToolCallRequest {
            call_id: "routine_rm_1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "rm stale.log" }),
        })],
    );
    let router = store_api_test_router(state.clone());

    let create_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/routines")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "title": "Nightly Log Purge",
                        "target_kind": "agent",
                        "target_id": helios_id,
                        "schedule_kind": "interval",
                        "schedule_expr": "1h",
                        "prompt": "Delete stale.log"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let routine_id = response_json(create_resp).await["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    clock.advance(Duration::from_secs(3601));
    run_due_routines_pass(&state).await;
    wait_for_running_routines_to_finish(&state).await;

    assert!(stale_log.exists());
    let routine_row = {
        let rid = routine_id.clone();
        state
            .call_store(move |store| store.get_routine(&rid))
            .await
            .unwrap()
    };
    assert_eq!(routine_row.consecutive_failures, 0);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].routine_id.as_deref(), Some(routine_id.as_str()));
    assert_eq!(
        pending[0].routine_title.as_deref(),
        Some("Nightly Log Purge")
    );
}

#[tokio::test]
async fn workspace_write_and_edit_record_scrubbed_journal_forbid_git_hooks_and_atomic_revert_guards_expected_rev()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(agent_ws.join(".git/hooks")).expect("agent .git/hooks");

    let secret_val = "sk_live_TopSecretVaultToken999";
    let config_file = agent_ws.join("config.env");
    std::fs::write(
        &config_file,
        format!("APP_MODE=dev\nAPI_TOKEN={secret_val}\n"),
    )
    .expect("seed config.env");
    let conflict_file = agent_ws.join("conflict.md");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "All workspace edits completed.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "ws_create_plan".into(),
                tool_name: "write_file".into(),
                arguments: json!({
                    "path": "notes/plan.md",
                    "content": "# Plan\nStep 1: Draft\n"
                }),
            }),
            Some(ToolCallRequest {
                call_id: "ws_edit_plan".into(),
                tool_name: "edit_file".into(),
                arguments: json!({
                    "path": "notes/plan.md",
                    "old_text": "Step 1: Draft",
                    "new_text": "Step 1: Shipped"
                }),
            }),
            Some(ToolCallRequest {
                call_id: "ws_edit_secret_cfg".into(),
                tool_name: "edit_file".into(),
                arguments: json!({
                    "path": "config.env",
                    "old_text": "APP_MODE=dev",
                    "new_text": "APP_MODE=prod"
                }),
            }),
            Some(ToolCallRequest {
                call_id: "ws_create_conflict".into(),
                tool_name: "write_file".into(),
                arguments: json!({
                    "path": "conflict.md",
                    "content": "v1\n"
                }),
            }),
            Some(ToolCallRequest {
                call_id: "ws_git_hook_attempt".into(),
                tool_name: "write_file".into(),
                arguments: json!({
                    "path": ".git/hooks/pre-commit",
                    "content": "#!/bin/sh\nid\n"
                }),
            }),
            None,
        ],
    );
    let router = store_api_test_router(state.clone());

    let vault_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "name": "API_TOKEN",
                        "value": secret_val,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vault_resp.status(), StatusCode::OK);

    let turn_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": helios_id,
                        "message": "Create and update workspace files."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);
    assert!(
        !agent_ws.join(".git/hooks/pre-commit").exists(),
        "W2-2: `.git/hooks/pre-commit` write must be silently refused"
    );

    let aid_for_store = helios_id.clone();
    let raw_rows = state
        .call_store(move |store| store.list_workspace_edit_journal(Some(&aid_for_store), None, 20))
        .await
        .unwrap();
    assert_eq!(raw_rows.len(), 4);

    let cfg_entry = raw_rows
        .iter()
        .find(|r| r.path == "config.env")
        .expect("config.env journal row");
    assert!(
        !cfg_entry
            .before_content
            .as_deref()
            .unwrap_or("")
            .contains(secret_val)
    );
    assert!(!cfg_entry.reversible);

    let conflict_entry = raw_rows
        .iter()
        .find(|r| r.path == "conflict.md")
        .expect("conflict.md journal row");
    std::fs::write(&conflict_file, "manual user edit v2\n").expect("external edit");
    let conflict_revert = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/revert/{}",
                    conflict_entry.id
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict_revert.status(), StatusCode::CONFLICT);

    let plan_entries: Vec<_> = raw_rows
        .iter()
        .filter(|r| r.path == "notes/plan.md")
        .collect();
    let edit_plan_entry = plan_entries
        .iter()
        .find(|r| r.tool_name == "edit_file")
        .expect("edit_file entry");
    let create_plan_entry = plan_entries
        .iter()
        .find(|r| r.tool_name == "write_file")
        .expect("write_file entry");

    let rev_edit_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/revert/{}",
                    edit_plan_entry.id
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rev_edit_resp.status(), StatusCode::OK);

    // W2-5: Double revert returns 409 Conflict
    let double_rev_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/revert/{}",
                    edit_plan_entry.id
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(double_rev_resp.status(), StatusCode::CONFLICT);

    let rev_create_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/revert/{}",
                    create_plan_entry.id
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rev_create_resp.status(), StatusCode::OK);
    assert!(!agent_ws.join("notes/plan.md").exists());
}

#[tokio::test]
async fn ui_permissions_console_renders_meridian_order_fullscreen_tabless_per_agent_cmd_list_and_simulator()
 {
    let (state, _clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let forge_id = create_agent_in_store(&state, "Forge").await;

    let api_router = store_api_test_router(state.clone());
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    // Add `cargo * -> allow` ONLY on Helios (not Forge)
    let add_agent_rule = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "matcher": "cargo",
                        "effect": "allow"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(add_agent_rule.status(), StatusCode::CREATED);

    // 1. On Helios's pill, `cargo test` simulates as `allow`, with zero Global pill and zero sub-tabs
    let agent_sim_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/ui/permissions?scope=agent:{helios_id}&sim_input=cargo%20test"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(agent_sim_resp.status(), StatusCode::OK);
    let agent_html = String::from_utf8(
        agent_sim_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(agent_html.contains("data-permissions-console"));
    assert!(!agent_html.contains("data-permissions-scope=\"global\""));
    assert!(!agent_html.contains("data-permissions-tab"));
    assert!(agent_html.contains("cargo *"));
    assert!(agent_html.contains("data-decision=\"allow\""));

    // 2. On Forge's pill, `cargo test` simulates as `ask` (`default.ask`) because Forge has no `cargo *` rule!
    let forge_sim_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/ui/permissions?scope=agent:{forge_id}&sim_input=cargo%20test"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let forge_html = String::from_utf8(
        forge_sim_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!forge_html.contains(">cargo *<"));
    assert!(forge_html.contains("data-decision=\"ask\""));
    assert!(forge_html.contains("default.ask"));

    // 3. GET /?agent=<id> renders Permissions between Explorer and Routines, quiet at rest, in Frameless Split
    let shell_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(shell_resp.status(), StatusCode::OK);
    let shell_html = String::from_utf8(
        shell_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let explorer_pos = shell_html.find("data-circles-workspace").unwrap();
    let permissions_pos = shell_html.find("data-circles-permissions").unwrap();
    let routines_pos = shell_html.find("data-circles-routines").unwrap();
    assert!(explorer_pos < permissions_pos && permissions_pos < routines_pos);
    assert!(shell_html.contains("data-permissions-dialog"));
    assert!(!shell_html.contains("data-permissions-fullscreen"));
    assert!(!shell_html.contains("data-composer-autonomy"));
}

#[tokio::test]
async fn redteam_concurrent_double_approve_toctou_is_atomic() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let race_log = agent_ws.join("race_counter.log");
    let target_rm = agent_ws.join("target.tmp");
    std::fs::write(&target_rm, "x").expect("seed target.tmp");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            "Waiting for operator approval.".into(),
            "Approved action finished once.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_race_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": "sleep 0.25 && echo HIT >> race_counter.log && rm target.tmp"
                }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run slow cleanup" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_id = pending[0].id.clone();

    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());
    let chat_ui_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_ui_resp.status(), StatusCode::OK);
    let chat_ui_html = String::from_utf8(
        chat_ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(chat_ui_html.contains(&appr_id));
    assert!(
        !chat_ui_html.contains("{\"command\":"),
        "Inline chat approval card textarea must render plain shell command without JSON wrapper"
    );
    assert!(!chat_ui_html.contains("data-permission-grant-scope"));
    assert!(!chat_ui_html.contains("data-permission-approval-note"));

    let approve_uri = format!("/api/permissions/approvals/{appr_id}/approve");
    let req_a = Request::builder()
        .method("POST")
        .uri(&approve_uri)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let req_b = Request::builder()
        .method("POST")
        .uri(&approve_uri)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();

    let (resp_a, resp_b) = tokio::join!(
        api_router.clone().oneshot(req_a),
        api_router.clone().oneshot(req_b),
    );
    let mut statuses = [resp_a.unwrap().status(), resp_b.unwrap().status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);

    for _ in 0..40 {
        if race_log.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let log_contents = std::fs::read_to_string(&race_log).expect("race_counter.log written");
    assert_eq!(log_contents.lines().count(), 1);
}

#[tokio::test]
async fn consecutive_silent_preamble_shell_approvals_do_not_persist_paused_placeholder_or_expose_resume_plumbing_in_ui()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let installed_marker = agent_ws.join("installed_marker.txt");

    // 3-step chain reproducing consecutive silent-preamble tool calls:
    // 1) LLM emits NO text preamble (`String::new()`) and calls `shell_exec` `echo info_step` -> parks
    // 2) After operator approves `appr_1`, LLM again emits NO text preamble (`String::new()`)
    //    and calls `shell_exec` `touch installed_marker.txt` -> parks
    // 3) After operator approves `appr_2`, LLM replies with final summary `"inetutils 2.8 installed."`
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            "inetutils 2.8 installed.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_info_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "echo info_step" }),
            }),
            Some(ToolCallRequest {
                call_id: "call_install_2".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "touch installed_marker.txt" }),
            }),
            None,
        ],
    );
    let mut rx = Box::pin(state.event_bus().subscribe());
    let api_router = store_api_test_router(state.clone());
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    // Step 1: User asks to install inetutils -> parks on `echo info_step` with zero preamble
    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Install inetutils" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let msgs_after_park_1 = {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let t = store.agent_dm_thread(&id)?.expect("dm thread");
                store.list_messages_for_thread(&t.id)
            })
            .await
            .unwrap()
    };
    assert!(
        msgs_after_park_1
            .iter()
            .all(|m| !m.body.contains("Paused awaiting your approval")),
        "Silent-preamble park must NOT persist a fake `Paused awaiting your approval...` assistant row: {msgs_after_park_1:?}"
    );

    let pending_1 = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending_1.len(), 1);
    let appr_1 = pending_1[0].id.clone();

    // Step 2: Operator clicks Approve once on `appr_1` -> resumes and parks on `touch installed_marker.txt`
    let approve_1 = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_1}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_1.status(), StatusCode::OK);

    let mut appr_2 = String::new();
    for _ in 0..50 {
        let pending = state
            .call_store(|store| {
                store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
            })
            .await
            .unwrap();
        if let Some(next_req) = pending.iter().find(|r| r.id != appr_1) {
            appr_2 = next_req.id.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !appr_2.is_empty(),
        "Second tool call must park cleanly for approval"
    );

    // Step 3: Operator approves `appr_2` -> `installed_marker.txt` created & final summary stored
    let approve_2 = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_2}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_2.status(), StatusCode::OK);

    for _ in 0..50 {
        let msgs = {
            let id = helios_id.clone();
            state
                .call_store(move |store| {
                    let t = store.agent_dm_thread(&id)?.expect("dm thread");
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs
            .iter()
            .any(|m| m.body.contains("inetutils 2.8 installed."))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(installed_marker.exists());

    // Verify no SSE `message.user` event ever leaked internal `[Permissions:` plumbing to the browser
    while let Some(Some(ev)) = futures::FutureExt::now_or_never(futures::StreamExt::next(&mut rx)) {
        if let krewos_events::RuntimeEvent::UserMessage(um) = ev {
            assert!(
                !um.body.contains("[Permissions:"),
                "SSE bus must never emit UserMessage for internal `[Permissions:` continuation: {um:?}"
            );
        }
    }

    // Verify the LLM continuation prompt included the exact executed command arguments (not just anonymous output)
    let all_db_msgs = {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let t = store.agent_dm_thread(&id)?.expect("dm thread");
                store.list_messages_for_thread(&t.id)
            })
            .await
            .unwrap()
    };
    assert!(
        all_db_msgs
            .iter()
            .any(|m| m.body.contains("[Permissions:") && m.body.contains("echo info_step")),
        "Internal continuation context must name the exact executed command (`echo info_step`) for the LLM: {all_db_msgs:?}"
    );

    // Also seed legacy poisoned rows in SQLite to verify existing databases render cleanly too!
    {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let t = store.agent_dm_thread(&id)?.expect("dm thread");
                store.append_assistant_turn_message_for_agent(
                    &id,
                    &t.id,
                    "legacy-paused-only",
                    "Paused awaiting your approval for `shell_exec` in Permissions.",
                )?;
                store.append_assistant_turn_message_for_agent(
                    &id,
                    &t.id,
                    "legacy-paused-mimicked",
                    "Paused awaiting your approval for `shell_exec` in Permissions.\n\nLegacy clean tail.",
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    // Verify the rendered UI stream shows ONLY human words & real agent answers — zero `[Permissions:` or `Paused awaiting...`!
    let ui_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(ui_html.contains("Install inetutils"));
    assert!(ui_html.contains("inetutils 2.8 installed."));
    assert!(ui_html.contains("Legacy clean tail."));
    assert!(
        !ui_html.contains("Paused awaiting your approval"),
        "UI stream must never render `Paused awaiting your approval...`: {ui_html}"
    );
    assert!(
        !ui_html.contains("[Permissions:") && !ui_html.contains("operator approved"),
        "UI stream must never render internal `[Permissions:` continuation prompts under YOU: {ui_html}"
    );
}

#[tokio::test]
async fn approve_returns_immediately_with_live_tool_presence_and_hides_card_before_slow_command_finishes()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let slow_marker = agent_ws.join("slow_approved_done.txt");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), "Slow brew command completed.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_slow_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": "sleep 0.6 && printf 'done\\n' > slow_approved_done.txt"
                }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run slow command" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_id = pending[0].id.clone();

    // Before approval, `/ui/stream` renders the pending approval card.
    let stream_before = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/stream?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_before.status(), StatusCode::OK);
    let stream_before_html = String::from_utf8(
        stream_before
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(stream_before_html.contains("data-permission-approval-card"));
    assert!(stream_before_html.contains(&appr_id));

    // Clicking `Approve once` MUST return 200 OK immediately (< 350ms) BEFORE the 600ms sleep finishes,
    // immediately transitioning Presence to `Presence::Tool("shell_exec")` and removing the card in `/ui/stream`.
    let t0 = std::time::Instant::now();
    let approve_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let approve_elapsed = t0.elapsed();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    assert!(
        approve_elapsed < Duration::from_millis(350),
        "POST /approve blocked on slow command execution ({approve_elapsed:?} >= 350ms)"
    );
    assert!(
        !slow_marker.exists(),
        "POST /approve must return while slow shell command is still executing in the background"
    );

    let snap_mid = state.event_bus().presence_registry().snapshot();
    let helios_mid = snap_mid
        .agents
        .get(&helios_id)
        .expect("helios presence while approved command runs");
    assert_eq!(helios_mid.presence, Presence::Tool);
    assert_eq!(helios_mid.tool_name.as_deref(), Some("shell_exec"));

    let stream_mid = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/stream?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_mid.status(), StatusCode::OK);
    let stream_mid_html = String::from_utf8(
        stream_mid
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !stream_mid_html.contains("data-permission-approval-card"),
        "Approval card must disappear immediately from `/ui/stream` as soon as POST /approve returns: {stream_mid_html}"
    );
    assert!(
        stream_mid_html.contains("shell_exec"),
        "Live `shell_exec` activity indicator must replace the vanished approval card while command runs: {stream_mid_html}"
    );

    // Wait for background command + LLM resume turn to finish cleanly.
    for _ in 0..80 {
        let msgs = {
            let id = helios_id.clone();
            state
                .call_store(move |store| {
                    let t = store.agent_dm_thread(&id)?.expect("dm thread");
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs
            .iter()
            .any(|m| m.body.contains("Slow brew command completed."))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        slow_marker.exists(),
        "Approved slow command must complete in the background"
    );
    let snap_done = state.event_bus().presence_registry().snapshot();
    assert_eq!(
        snap_done
            .agents
            .get(&helios_id)
            .map(|p| p.presence)
            .unwrap_or(Presence::Idle),
        Presence::Idle
    );
}

#[tokio::test]
async fn stop_cancels_in_flight_approved_shell_command_and_skips_resume_turn() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");
    let aborted_marker = agent_ws.join("should_never_be_written.txt");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), "Never reached after operator Stop.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_hang_stop".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": "sleep 5 && printf 'nope\\n' > should_never_be_written.txt"
                }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run 5s job" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_id = pending[0].id.clone();

    let approve_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    // Wait briefly until `TerminalManager` has recorded the spawned `running` exec run.
    for _ in 0..40 {
        let term_snap = state.terminal_manager().snapshot_for_agent(
            &helios_id,
            true,
            &krewos_runtime::vault::VaultRedactor::default(),
        );
        if term_snap.exec_runs.iter().any(|r| r.status == "running") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Operator clicks Composer `Stop` (`POST /api/turns/stop`).
    let stop_t0 = std::time::Instant::now();
    let stop_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns/stop")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "agent_id": helios_id }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let stop_elapsed = stop_t0.elapsed();
    assert_eq!(stop_resp.status(), StatusCode::OK);
    assert!(
        stop_elapsed < Duration::from_secs(1),
        "POST /api/turns/stop must terminate in-flight approved shell_exec immediately ({stop_elapsed:?})"
    );
    let stop_json: Value =
        serde_json::from_slice(&stop_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(stop_json["stopped"], true);

    assert!(!aborted_marker.exists());
    let snap_after_stop = state.event_bus().presence_registry().snapshot();
    assert_eq!(
        snap_after_stop
            .agents
            .get(&helios_id)
            .map(|p| p.presence)
            .unwrap_or(Presence::Idle),
        Presence::Idle
    );

    let audits = state
        .call_store({
            let id = helios_id.clone();
            move |store| store.list_tool_audit_recent(Some(&id), None, 10)
        })
        .await
        .unwrap();
    assert_eq!(audits[0].outcome, ToolAuditOutcome::Interrupted);

    let term_after = state.terminal_manager().snapshot_for_agent(
        &helios_id,
        true,
        &krewos_runtime::vault::VaultRedactor::default(),
    );
    assert!(
        term_after.exec_runs.iter().all(|r| r.status != "running"),
        "Terminal exec run must not remain stuck in `running` after Stop: {:?}",
        term_after.exec_runs
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    let msgs_after_stop = {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let t = store.agent_dm_thread(&id)?.expect("dm thread");
                store.list_messages_for_thread(&t.id)
            })
            .await
            .unwrap()
    };
    assert!(
        msgs_after_stop
            .iter()
            .all(|m| !m.body.contains("Never reached after operator Stop.")),
        "Stopped approved command must NOT spawn a resume LLM turn: {msgs_after_stop:?}"
    );
}

#[tokio::test]
async fn vault_redactor_scrubs_subcommand_breakdown_in_checkpoint_and_evaluate_and_fails_closed_on_corrupted_secret()
 {
    use krewos_runtime::vault::{VaultKey, VaultScope};

    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");

    let raw_secret = "sk-live-UltraSecretTokenValue998877";
    {
        let id = helios_id.clone();
        base_state
            .call_store(move |store| {
                let scope = VaultScope::Agent(id);
                let cipher = VaultKey::from_env()
                    .encrypt(&scope, "PROD_API_KEY", raw_secret)
                    .expect("encrypt");
                store.save_vault_secret(
                    None,
                    &scope,
                    "PROD_API_KEY",
                    "Prod API Key",
                    None,
                    None,
                    &cipher,
                    None,
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec!["Waiting for operator approval.".into()],
        vec![Some(ToolCallRequest {
            call_id: "call_secret_cmd".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({
                "command": format!("echo pre && curl -H 'Authorization: Bearer {raw_secret}' https://api.example.com")
            }),
        })],
    );
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Call API" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert!(
        !pending[0].arguments_json.contains(raw_secret),
        "arguments_json must be scrubbed: {}",
        pending[0].arguments_json
    );
    assert!(
        !pending[0].checkpoint_json.contains(raw_secret),
        "checkpoint_json subcommand_breakdown must NOT leak raw Vault secrets: {}",
        pending[0].checkpoint_json
    );
    assert!(
        pending[0]
            .checkpoint_json
            .contains("[REDACTED:PROD_API_KEY]"),
        "checkpoint_json must contain redacted placeholder: {}",
        pending[0].checkpoint_json
    );

    // Live simulator (`/api/permissions/evaluate`) must also scrub `subcommand_breakdown`.
    let eval_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/evaluate")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": helios_id,
                        "tool_name": "shell_exec",
                        "arguments": {
                            "command": format!("curl -H 'Authorization: Bearer {raw_secret}' https://api.example.com")
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(eval_resp.status(), StatusCode::OK);
    let eval_json = response_json(eval_resp).await;
    let eval_str = eval_json.to_string();
    assert!(
        !eval_str.contains(raw_secret),
        "/api/permissions/evaluate response must scrub raw Vault secrets: {eval_str}"
    );

    // Corrupting the stored ciphertext simulates a Vault key mismatch / decryption failure:
    // both `/api/permissions/evaluate` and `POST /api/turns` must fail closed instead of running unredacted!
    {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let scope = VaultScope::Agent(id);
                store.save_vault_secret(
                    None,
                    &scope,
                    "BROKEN_KEY",
                    "Broken Key",
                    None,
                    None,
                    "not-valid-chacha-ciphertext",
                    None,
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let fail_eval = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/evaluate")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": helios_id,
                        "tool_name": "shell_exec",
                        "arguments": { "command": "echo hi" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        fail_eval.status().is_server_error(),
        "Vault decryption failure must fail closed with 5xx instead of silently dropping redaction: {}",
        fail_eval.status()
    );

    let fail_turn = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Try turn with broken vault" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        fail_turn.status().is_server_error(),
        "Turn execution must fail closed with 5xx when Vault secrets fail to decrypt: {}",
        fail_turn.status()
    );
}

#[tokio::test]
async fn multi_word_circle_agent_approval_resumes_cleanly_without_ui_leak_and_human_spoof_stays_visible()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let bot_id = create_agent_in_store(&base_state, "Research Bot").await;
    let bot_ws = dir.path().join("workspace").join(&bot_id);
    std::fs::create_dir_all(&bot_ws).expect("bot ws");
    let marker = bot_ws.join("multi_word_ok.txt");

    let circle_id = {
        let h = helios_id.clone();
        let b = bot_id.clone();
        base_state
            .call_store(move |store| {
                let (circle, _) = store.create_group_thread(&[h, b])?;
                Ok(circle.id)
            })
            .await
            .unwrap()
    };

    // Helios delegates via priority PM to "Research Bot" (multi-word name!), which parks on `shell_exec`.
    // When approved, ONLY "Research Bot" resumes via internal `MessageRole::System` + `turns.agent_id`!
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            "Need approval for multi_word_ok.txt.".into(),
            "Research Bot completed multi_word_ok.txt!".into(),
            "Helios acknowledging after Research Bot.".into(),
            "Human spoof handled normally.".into(),
            String::new(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "pm_bot".into(),
                tool_name: "send_to_agent".into(),
                arguments: json!({
                    "target": "Research Bot",
                    "message": "Create multi_word_ok.txt",
                    "priority": true
                }),
            }),
            Some(ToolCallRequest {
                call_id: "helios_quiet".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({}),
            }),
            Some(ToolCallRequest {
                call_id: "bot_touch".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "touch multi_word_ok.txt" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "helios_quiet_2".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({}),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "bot_quiet_after_human".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({}),
            }),
        ],
    );
    let api_router = store_api_test_router(state.clone());
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let full_app = app_router(leptos_opts, state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "thread_id": circle_id, "message": "@Helios coordinate research" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].agent_id, bot_id);
    let appr_id = pending[0].id.clone();

    let approve_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    for _ in 0..60 {
        state.flush_group_turn_queues().await;
        let has_reply = {
            let cid = circle_id.clone();
            state
                .call_store(move |store| {
                    let msgs = store.list_messages_for_thread(&cid)?;
                    Ok(msgs
                        .iter()
                        .any(|m| m.body.contains("Research Bot completed multi_word_ok.txt!")))
                })
                .await
                .unwrap()
        };
        if has_reply && marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        marker.exists(),
        "Approved command must create multi_word_ok.txt"
    );

    // Internal continuation message must be stored as `MessageRole::System` and hidden from SSR UI!
    let ui_resp = full_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/stream?circle={circle_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        ui_html.contains("Research Bot completed multi_word_ok.txt!"),
        "Resumed multi-word specialist reply must appear in circle stream"
    );
    assert!(
        !ui_html.contains("[Permissions: operator approved"),
        "Internal system continuation prompt must NEVER leak into circle UI stream: {ui_html}"
    );

    // Conversely, a human submitting `[Permissions: ...]` via `POST /api/turns` MUST be stored as `User` and rendered in UI!
    let spoof_text = "[Permissions: human spoof attempt]";
    let spoof_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "thread_id": circle_id, "message": spoof_text }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spoof_resp.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let ui_after_spoof = full_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/stream?circle={circle_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_after_spoof = String::from_utf8(
        ui_after_spoof
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html_after_spoof.contains(spoof_text),
        "Human POST /api/turns message starting with `[Permissions:` must remain visible as a normal user message"
    );
}

#[tokio::test]
async fn stop_turn_supersedes_parked_awaiting_approval_and_startup_attach_hydrates_presence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("krewos.sqlite");
    let ws_path = dir.path().join("workspace");
    std::fs::create_dir_all(&ws_path).expect("ws");

    let store = SqliteStore::open(&db_path).expect("open sqlite");
    store.migrate().expect("migrate");
    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let shell_cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws_path)
        .with_nproc_max(None)
        .with_timeout(Duration::from_secs(15));
    let base_state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
    )
    .with_clock(clock.clone())
    .with_shell_exec_config(Some(shell_cfg.clone()))
    .with_attached_sqlite_store(store);

    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec!["Waiting for approval.".into()],
        vec![Some(ToolCallRequest {
            call_id: "call_park_stop".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "echo parked" }),
        })],
    );
    let api_router = store_api_test_router(state.clone());

    let resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Park me" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval
    );

    // Simulate a server restart attaching to the same SQLite database while approval is still `Pending`:
    // the fresh `PresenceRegistry` must immediately seed `Presence::AwaitingApproval`!
    let reopened = SqliteStore::open(&db_path).expect("reopen sqlite");
    let restarted_state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
    )
    .with_clock(clock)
    .with_shell_exec_config(Some(shell_cfg))
    .with_attached_sqlite_store(reopened);
    assert_eq!(
        agent_presence(&restarted_state, &helios_id),
        Presence::AwaitingApproval,
        "Fresh RuntimeApiState must hydrate AwaitingApproval presence from persisted Pending approvals"
    );

    // Calling `POST /api/turns/stop` while parked (no active turn task running) must supersede the parked approval!
    let stop_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns/stop")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "agent_id": helios_id }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stop_resp.status(), StatusCode::OK);
    let stop_json = response_json(stop_resp).await;
    assert_eq!(
        stop_json["stopped"], true,
        "POST /api/turns/stop must return stopped=true when superseding a parked approval"
    );
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::Idle,
        "Superseding parked approval via Stop must return Presence to Idle"
    );
}

#[tokio::test]
async fn workspace_revert_emits_outbox_event_and_write_file_blocks_bashrc_persistence() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            "Blocked from .bashrc, wrote notes.md instead.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_bashrc".into(),
                tool_name: "write_file".into(),
                arguments: json!({ "path": ".bashrc", "content": "evil\n" }),
            }),
            Some(ToolCallRequest {
                call_id: "call_notes".into(),
                tool_name: "write_file".into(),
                arguments: json!({ "path": "notes.md", "content": "hello world\n" }),
            }),
        ],
    );
    // Give stub a final text completion after `call_notes`.
    let state = state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            String::new(),
            "Blocked from .bashrc, wrote notes.md instead.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_bashrc".into(),
                tool_name: "write_file".into(),
                arguments: json!({ "path": ".bashrc", "content": "evil\n" }),
            }),
            Some(ToolCallRequest {
                call_id: "call_notes".into(),
                tool_name: "write_file".into(),
                arguments: json!({ "path": "notes.md", "content": "hello world\n" }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Write files" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);
    assert!(
        !agent_ws.join(".bashrc").exists(),
        ".bashrc must never be writable via write_file"
    );
    assert!(agent_ws.join("notes.md").exists());

    let journal_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{helios_id}/workspace/journal"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(journal_resp.status(), StatusCode::OK);
    let journal_json = response_json(journal_resp).await;
    let entry_id = journal_json["entries"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let after_rev = journal_json["entries"][0]["after_rev"]
        .as_str()
        .unwrap()
        .to_string();

    let revert_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/revert/{entry_id}"
                ))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "expected_rev": after_rev }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revert_resp.status(), StatusCode::OK);
    assert!(!agent_ws.join("notes.md").exists());

    let outbox_events = state
        .call_store(|store| store.list_outbox_events_after(0))
        .await
        .unwrap();
    let saw_reverted_sse = outbox_events.iter().any(|env| {
        matches!(
            &env.event,
            krewos_events::RuntimeEvent::PermissionsUpdated(ev)
                if ev.status == krewos_events::PermissionsEventStatus::WorkspaceEditReverted
        )
    });
    assert!(
        saw_reverted_sse,
        "Workspace revert must persist and publish PermissionsUpdated(WorkspaceEditReverted) over SSE"
    );
}

#[tokio::test]
async fn multi_tool_batch_checkpoint_records_prior_completed_tools_and_skipped_tail_for_resume() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");

    let provider = krewos_runtime::StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["Parking mid-batch.".into(), "Resumed cleanly.".into()],
        vec![
            vec![
                ToolCallRequest {
                    call_id: "batch_1_write".into(),
                    tool_name: "write_file".into(),
                    arguments: json!({ "path": "step1.txt", "content": "step1\n" }),
                },
                ToolCallRequest {
                    call_id: "batch_2_shell".into(),
                    tool_name: SHELL_EXEC_TOOL_NAME.into(),
                    arguments: json!({ "command": "printf 'step2\\n' > step2.txt" }),
                },
                ToolCallRequest {
                    call_id: "batch_3_list".into(),
                    tool_name: "list_files".into(),
                    arguments: json!({ "path": "." }),
                },
            ],
            Vec::new(),
        ],
    )
    .with_prompt_capture();
    let state = base_state.with_ingress_stub_sequential_provider(provider);
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run 3-step batch" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);
    assert!(agent_ws.join("step1.txt").exists());
    assert!(!agent_ws.join("step2.txt").exists());

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let ckpt: Value = serde_json::from_str(&pending[0].checkpoint_json).unwrap();
    assert_eq!(ckpt["prior_batch_tools"][0]["tool_name"], "write_file");
    assert_eq!(ckpt["prior_batch_tools"][0]["ok"], true);
    assert_eq!(ckpt["skipped_batch_tools"][0], "list_files");

    let appr_id = pending[0].id.clone();
    let approve_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    for _ in 0..40 {
        if agent_ws.join("step2.txt").exists() {
            let captured = state
                .ingress_stub_sequential_provider()
                .unwrap()
                .captured_prompts();
            if captured.len() >= 2 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let captured = state
        .ingress_stub_sequential_provider()
        .unwrap()
        .captured_prompts();
    assert!(
        captured.len() >= 2,
        "Expected resume turn prompt capture, got {}",
        captured.len()
    );
    let resume_prompt_blob = format!("{:?}", captured.last().unwrap());
    assert!(
        resume_prompt_blob.contains("write_file") && resume_prompt_blob.contains("list_files"),
        "Resume prompt must report prior completed `write_file` and skipped trailing `list_files`: {resume_prompt_blob}"
    );
}

#[tokio::test]
async fn circle_parked_agent_never_wakes_in_background_when_peers_post_or_whisper_and_reads_held_whispers_on_resume()
 {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;
    let atlas_id = create_agent_in_store(&base_state, "Atlas").await;
    let helios_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&helios_ws).expect("helios ws");
    let tag_marker = helios_ws.join("release_tag.txt");

    let circle_id = {
        let h = helios_id.clone();
        let f = forge_id.clone();
        let a = atlas_id.clone();
        base_state
            .call_store(move |store| {
                let (circle, _) = store.create_group_thread(&[h, f, a])?;
                Ok(circle.id)
            })
            .await
            .unwrap()
    };

    // Scripted Circle broadcast turn:
    // 1. Helios (Opening): proposes `shell_exec` (`printf 'v1.0\n' > release_tag.txt`) -> parks on Card #1!
    // 2. Forge (Opening): calls `send_to_agent(target: "Helios", priority: true)` ("Don't forget changelog")
    //    AND posts on the canal ("Forge ready; waiting on Helios's tag.").
    // 3. Atlas (Opening): posts on the canal ("Atlas standing by.").
    // 4. Forge (Continuation after Atlas's post): calls `stay_silent`.
    // -> Helios MUST NOT be woken by Forge's priority PM OR by Forge/Atlas's canal posts!
    // -> Only when the operator approves Card #1 does Helios wake once (Resume) and read Forge's held whisper!
    let provider = krewos_runtime::StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            "Preparing release tag.".into(),
            String::new(),
            "Forge ready; waiting on Helios's tag.".into(),
            "Atlas standing by.".into(),
            String::new(),
            "Release tag created and changelog noted!".into(),
        ],
        vec![
            // Step 0: Helios Opening -> parks on shell_exec
            vec![ToolCallRequest {
                call_id: "helios_tag_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "printf 'v1.0\\n' > release_tag.txt" }),
            }],
            // Step 1: Forge Opening (pass 1) -> priority PM to frozen Helios
            vec![ToolCallRequest {
                call_id: "forge_pm_helios".into(),
                tool_name: "send_to_agent".into(),
                arguments: json!({
                    "target": "Helios",
                    "message": "Don't forget changelog",
                    "priority": true
                }),
            }],
            // Step 2: Forge Opening (pass 2) -> posts text on canal
            Vec::new(),
            // Step 3: Atlas Opening -> posts text on canal
            Vec::new(),
            // Step 4: Forge Continuation (after Atlas posted) -> stay_silent
            vec![ToolCallRequest {
                call_id: "forge_silent".into(),
                tool_name: "stay_silent".into(),
                arguments: json!({}),
            }],
            // Step 5: Helios Resume turn (ONLY after operator approves!)
            Vec::new(),
        ],
    )
    .with_prompt_capture();
    let state = base_state.with_ingress_stub_sequential_provider(provider);
    let api_router = store_api_test_router(state.clone());

    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": circle_id,
                        "message": "Cut release v1.0 together"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    // Strictly ONE pending approval card must exist (Helios never woke in the background to emit Card #2 or #3).
    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 20)
        })
        .await
        .unwrap();
    assert_eq!(
        pending.len(),
        1,
        "Frozen agent must never emit duplicate background approval cards when peers post or whisper: {pending:?}"
    );
    let appr_id = pending[0].id.clone();
    assert_eq!(pending[0].agent_id, helios_id);
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval
    );

    let captured_before_approve = state
        .ingress_stub_sequential_provider()
        .unwrap()
        .captured_prompts();
    assert_eq!(
        captured_before_approve.len(),
        5,
        "Expected exactly 5 LLM calls before approval (Helios x1, Forge x3, Atlas x1 — zero extra Helios wakes), got {}",
        captured_before_approve.len()
    );

    // `GET /api/permissions?scope=agent:<helios_id>` must return Helios's pending card!
    let scoped_get = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/permissions?scope=agent:{helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scoped_get.status(), StatusCode::OK);
    let scoped_json = response_json(scoped_get).await;
    assert_eq!(
        scoped_json["pending_approvals"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
        1,
        "GET /api/permissions?scope=agent:<id> must filter pending_approvals by agent_id, not thread_id: {scoped_json}"
    );

    // Operator approves Card #1 -> Helios executes command and reads Forge's held whisper on resume!
    let approve_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    for _ in 0..60 {
        state.flush_group_turn_queues().await;
        if tag_marker.exists() {
            let prompts = state
                .ingress_stub_sequential_provider()
                .unwrap()
                .captured_prompts();
            if prompts.len() >= 6 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(tag_marker.exists());
    let prompts_after = state
        .ingress_stub_sequential_provider()
        .unwrap()
        .captured_prompts();
    let resume_prompt = format!("{:?}", prompts_after.last().unwrap());
    assert!(
        resume_prompt.contains("Don't forget changelog"),
        "Held priority whisper sent while Helios was parked must be delivered on Helios's resume wake: {resume_prompt}"
    );
}

#[tokio::test]
async fn scheduled_and_agent_routines_defer_while_awaiting_approval_until_resolved_or_manual_run_supersedes()
 {
    use krewos_runtime::clock::Clock;
    use krewos_runtime::{
        CreateRoutineInput, RoutineScheduleKind, RoutineStatus, RoutineTargetKind,
    };

    let (base_state, clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;

    let routine_id = {
        let hid = helios_id.clone();
        let now_ms = krewos_runtime::clock::unix_millis(clock.now());
        base_state
            .call_store(move |store| {
                let (routine, _) = store.create_routine(
                    &CreateRoutineInput {
                        title: "Periodic Check".into(),
                        target_kind: RoutineTargetKind::Agent,
                        target_id: hid,
                        schedule_kind: RoutineScheduleKind::Interval,
                        schedule_expr: "5".into(),
                        prompt: "Check status".into(),
                        skill_id: None,
                        status: RoutineStatus::Active,
                    },
                    now_ms,
                )?;
                Ok(routine.id)
            })
            .await
            .unwrap()
    };

    // Step 0: Helios DM turn parks on `shell_exec` (`appr_1`).
    // Step 1: Forge DM turn attempts `routine_run` on Helios's routine -> refused (`target_awaiting_approval`)!
    // Step 2: Forge post-tool reply.
    // Step 3: Operator clicks manual `POST /api/routines/:id/run` -> supersedes `appr_1` and runs Helios routine!
    let provider = krewos_runtime::StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            String::new(),
            String::new(),
            "Helios is awaiting approval, could not trigger routine.".into(),
            "Manual routine run completed cleanly.".into(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "helios_park_dm".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "echo need_approval" }),
            }],
            vec![ToolCallRequest {
                call_id: "forge_trigger_helios_routine".into(),
                tool_name: "routine_run".into(),
                arguments: json!({ "routine_id": routine_id }),
            }],
            Vec::new(),
            Vec::new(),
        ],
    )
    .with_prompt_capture();
    let state = base_state.with_ingress_stub_sequential_provider(provider);
    let api_router = store_api_test_router(state.clone());

    let dm_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Start task" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dm_resp.status(), StatusCode::OK);

    let pending_1 = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending_1.len(), 1);
    let appr_1 = pending_1[0].id.clone();

    // Advance clock past the 5-minute routine interval: scheduled `run_due_routines_pass` MUST defer!
    clock.advance(Duration::from_secs(6 * 60));
    let (_next_due, started_any) = run_due_routines_pass(&state).await;
    assert!(
        !started_any,
        "Scheduled routine must defer while target agent has a pending approval card"
    );
    let routine_row = {
        let rid = routine_id.clone();
        state
            .call_store(move |store| store.get_routine(&rid))
            .await
            .unwrap()
    };
    assert_eq!(routine_row.consecutive_failures, 0);
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval
    );

    // Agent-invoked `routine_run` from Forge MUST also refuse to wake parked Helios or supersede `appr_1`!
    let forge_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": forge_id, "message": "Trigger Helios routine" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forge_resp.status(), StatusCode::OK);
    let appr_after_agent_trigger = {
        let aid = appr_1.clone();
        state
            .call_store(move |store| store.get_tool_approval_request(&aid))
            .await
            .unwrap()
    };
    assert_eq!(
        appr_after_agent_trigger.status,
        ToolApprovalStatus::Pending,
        "Agent-triggered routine_run must never supersede a pending human approval card"
    );

    // Operator manually clicks `Run now` (`POST /api/routines/:id/run`) -> supersedes `appr_1` and runs!
    let manual_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/routines/{routine_id}/run"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(manual_resp.status(), StatusCode::OK);
    wait_for_running_routines_to_finish(&state).await;

    let appr_after_manual = state
        .call_store(move |store| store.get_tool_approval_request(&appr_1))
        .await
        .unwrap();
    assert_eq!(
        appr_after_manual.status,
        ToolApprovalStatus::Superseded,
        "Manual operator `Run now` must supersede stale DM pending approval card"
    );
}

#[tokio::test]
async fn cross_thread_dm_turn_while_circle_card_pending_answers_and_restores_awaiting_approval_presence()
 {
    let (base_state, _clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;

    let circle_id = {
        let h = helios_id.clone();
        let f = forge_id.clone();
        base_state
            .call_store(move |store| {
                let (circle, _) = store.create_group_thread(&[h, f])?;
                Ok(circle.id)
            })
            .await
            .unwrap()
    };

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            "Quick 1:1 DM answer while Circle card stays pending.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "circle_park_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "echo circle_op" }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());

    let circle_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": circle_id,
                        "message": "@Helios run circle op"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(circle_resp.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_circle = pending[0].id.clone();
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval
    );

    // Operator sends a 1:1 DM to Helios while `appr_circle` is still pending on `circle_id`.
    let dm_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Quick question in DM" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dm_resp.status(), StatusCode::OK);
    state.wait_for_dm_turns_idle(None, Some(&helios_id)).await;

    let reloaded = state
        .call_store(move |store| store.get_tool_approval_request(&appr_circle))
        .await
        .unwrap();
    assert_eq!(reloaded.status, ToolApprovalStatus::Pending);
    assert_eq!(
        agent_presence(&state, &helios_id),
        Presence::AwaitingApproval,
        "After answering in 1:1 DM, Helios must return to AwaitingApproval while its Circle card remains pending"
    );
}

#[tokio::test]
async fn circle_vault_request_secret_card_also_freezes_member_against_background_peer_wakes() {
    let (base_state, _clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;

    let circle_id = {
        let h = helios_id.clone();
        let f = forge_id.clone();
        base_state
            .call_store(move |store| {
                let (circle, _) = store.create_group_thread(&[h, f])?;
                Ok(circle.id)
            })
            .await
            .unwrap()
    };

    // Helios requests a Vault secret (`request_secret` -> parks!), then Forge sends a priority PM
    // to Helios AND posts on the canal. Helios must stay frozen (1 wake total, 1 Vault card).
    let provider = krewos_runtime::StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![
            "Need deploy token in Vault.".into(),
            String::new(),
            "Forge standing by until token is entered.".into(),
        ],
        vec![
            vec![ToolCallRequest {
                call_id: "helios_vault_1".into(),
                tool_name: "request_secret".into(),
                arguments: json!({
                    "prompt": "Provide DEPLOY_TOKEN",
                    "secrets": [{ "name": "DEPLOY_TOKEN", "label": "Deploy Token" }]
                }),
            }],
            vec![ToolCallRequest {
                call_id: "forge_pm_vault_helios".into(),
                tool_name: "send_to_agent".into(),
                arguments: json!({
                    "target": "Helios",
                    "message": "Ping me once token is set",
                    "priority": true
                }),
            }],
            Vec::new(),
        ],
    )
    .with_prompt_capture();
    let state = base_state.with_ingress_stub_sequential_provider(provider);
    let api_router = store_api_test_router(state.clone());

    let resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": circle_id,
                        "message": "Deploy service"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let captured = state
        .ingress_stub_sequential_provider()
        .unwrap()
        .captured_prompts();
    assert_eq!(
        captured.len(),
        3,
        "Helios parked on Vault card must not wake again on Forge's PM or canal post (expected 3 LLM calls total)"
    );
    let pending_vault = state
        .call_store(|store| store.list_pending_vault_secret_requests(None))
        .await
        .unwrap();
    assert_eq!(pending_vault.len(), 1);
}

async fn dm_thread_messages(
    state: &RuntimeApiState,
    agent_id: &str,
) -> Vec<krewos_runtime::store::Message> {
    let id = agent_id.to_string();
    state
        .call_store(move |store| {
            let t = store.agent_dm_thread(&id)?.expect("dm thread");
            store.list_messages_for_thread(&t.id)
        })
        .await
        .unwrap()
}

/// Regression (2026-11-17, `thread-9`): a fast approved command finished while the parked turn
/// still held the DM thread slot (post-turn compaction), and the resume turn was silently
/// dropped after ~6 s of polling. The continuation must be persisted and delivered once the
/// slot frees, ahead of any new operator message.
#[tokio::test]
async fn approved_continuation_survives_dm_slot_held_longer_than_old_polling_budget() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    std::fs::create_dir_all(dir.path().join("workspace").join(&helios_id)).expect("agent ws");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), "Resumed after slot release.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_fast_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "printf 'fast\\n'" }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());
    let post_turn = |message: &str| {
        Request::builder()
            .method("POST")
            .uri("/api/turns")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "agent_id": helios_id, "message": message }).to_string(),
            ))
            .unwrap()
    };

    let turn_resp = api_router
        .clone()
        .oneshot(post_turn("Run fast command"))
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_id = pending[0].id.clone();
    let thread_id = pending[0].thread_id.clone();

    // Simulate the parked turn still running post-turn compaction.
    let held = krewos_runtime::test_seams::dm_thread_turn_lock_try_acquire(&state, &thread_id)
        .expect("DM thread slot is free after the parked turn returned");

    let approve_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    // Outlast the former 80 x ~75 ms polling budget.
    tokio::time::sleep(Duration::from_millis(6_500)).await;

    let msgs_held = dm_thread_messages(&state, &helios_id).await;
    assert!(
        msgs_held.iter().any(|m| {
            m.role == krewos_runtime::store::MessageRole::System
                && m.body.starts_with("[Permissions: operator approved")
        }),
        "Approved tool result must be persisted durably while the DM slot is busy: {msgs_held:?}"
    );
    assert!(
        !msgs_held
            .iter()
            .any(|m| m.body.contains("Resumed after slot release.")),
        "Resume turn must not run while the DM slot is held"
    );

    // A new operator message cannot jump ahead of the queued continuation.
    let racing = api_router.clone().oneshot(post_turn("ok")).await.unwrap();
    assert_eq!(racing.status(), StatusCode::CONFLICT);
    assert_eq!(response_json(racing).await["error"], "turn_in_progress");

    drop(held);

    let mut resumed = false;
    for _ in 0..200 {
        let msgs = dm_thread_messages(&state, &helios_id).await;
        if msgs
            .iter()
            .any(|m| m.body.contains("Resumed after slot release."))
        {
            resumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        resumed,
        "Queued continuation must run once the DM slot is released"
    );
    let active = state
        .call_store(move |store| store.has_active_turn_on_thread(&thread_id))
        .await
        .unwrap();
    assert!(!active, "No turn may stay queued/running after resume");
}

/// Once an approved tool ran and its continuation turn finished, the agent must be idle again in
/// the activity tracker the dream worker reads, or its memory would never be consolidated.
#[tokio::test]
async fn approved_tool_and_continuation_leave_the_agent_idle_for_dreams() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    std::fs::create_dir_all(dir.path().join("workspace").join(&helios_id)).expect("agent ws");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), "Done after approval.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_idle_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({ "command": "printf 'fast\\n'" }),
            }),
            None,
        ],
    );
    let api_router = store_api_test_router(state.clone());
    let turn_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run fast command" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);
    assert!(
        !state.agent_activity().has_turn_in_flight(&helios_id),
        "a turn parked on its approval card leaves the agent idle"
    );

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let appr_id = pending[0].id.clone();
    let approve_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    let mut resumed = false;
    for _ in 0..200 {
        let msgs = dm_thread_messages(&state, &helios_id).await;
        if msgs.iter().any(|m| m.body.contains("Done after approval.")) {
            resumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(resumed, "continuation turn ran");

    let mut idle = false;
    for _ in 0..200 {
        if !state.agent_activity().has_turn_in_flight(&helios_id) {
            idle = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        idle,
        "approved tool + continuation must release every activity guard of the agent"
    );
}

/// A turn parked on an approval card must release its DM slot right away: the post-turn
/// compaction (a slow LLM call in production) is skipped because the resume turn compacts first.
#[tokio::test]
async fn turn_parked_on_approval_skips_post_turn_compaction() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    std::fs::create_dir_all(dir.path().join("workspace").join(&helios_id)).expect("agent ws");

    // 31 rows: the pre-turn check (history + new user text = 32) stays under the cap, the
    // post-turn check (+ user row + preamble assistant row = 33) would exceed it.
    let seed_id = helios_id.clone();
    let thread_id = base_state
        .call_store(move |store| {
            let thread = store.find_or_create_agent_owned_thread(&seed_id)?;
            for i in 0..15 {
                store.append_turn_messages(
                    &thread.id,
                    &format!("user-turn-{i}"),
                    &format!("assistant-turn-{i}"),
                )?;
            }
            store.append_message(
                &thread.id,
                krewos_runtime::store::MessageRole::Assistant,
                "extra-assistant-row",
            )?;
            Ok(thread.id)
        })
        .await
        .expect("seed history");

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec!["Checking the clusters now.".into()],
        vec![Some(ToolCallRequest {
            call_id: "call_park_1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "printf 'fast\\n'" }),
        })],
    );
    let api_router = store_api_test_router(state.clone());
    let turn_resp = api_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Run fast command" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let tid = thread_id.clone();
    let (pending, count, compaction) = state
        .call_store(move |store| {
            Ok((
                store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)?,
                store.count_messages_for_thread(&tid)?,
                store.get_thread_compaction(&tid)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1, "turn must park on the approval card");
    assert_eq!(count, 33, "seed + user row + preamble assistant row");
    assert!(
        compaction.summary.trim().is_empty(),
        "post-turn compaction must be skipped while the turn is parked: {compaction:?}"
    );
}

#[tokio::test]
async fn batch_permission_rules_supports_120_rule_upsert_declarative_replace_and_atomic_validation()
{
    let (state, _clock, _dir) = test_state_with_workspace();
    let ash_id = create_agent_in_store(&state, "Ash").await;
    let morgan_id = create_agent_in_store(&state, "Morgan").await;
    let router = store_api_test_router(state.clone());

    let secret_val = "sk_live_BatchSecretToken999";
    let vault_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "name": "API_TOKEN",
                        "value": secret_val,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vault_resp.status(), StatusCode::OK);

    // Seed Ash with one existing permanent rule (`npm publish * -> deny`) and one active timed grant (`docker ps * -> allow`).
    let seed_perm = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "matcher": "npm publish",
                        "effect": "deny",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seed_perm.status(), StatusCode::CREATED);

    let seed_timed = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "matcher": "docker ps *",
                        "effect": "allow",
                        "ttl": "1h",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seed_timed.status(), StatusCode::CREATED);

    // Subscribe to event bus to assert a single `PermissionsUpdated` SSE event is published for 120 rules.
    use futures::StreamExt;
    let mut sub = Box::pin(state.event_bus().subscribe());

    let mut lines = vec![
        "# Build & VCS suite for Ash".to_string(),
        String::new(),
        "git status".to_string(),
        "allow git status *".to_string(), // identical duplicate -> silent dedup
        "ALLOW: cargo test".to_string(),
        "deny: rm -rf /workspace *".to_string(),
        "ask kubectl apply *".to_string(),
        "allowlist-tool --check".to_string(), // binary starting with `allow` letters -> bare line (`allowlist-tool --check *`)
    ];
    for idx in 0..115 {
        lines.push(format!("mvn -pl mod-{idx:03} test"));
    }
    let batch_text = lines.join("\n");

    let upsert_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "mode": "upsert",
                        "default_effect": "allow",
                        "text": batch_text,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upsert_resp.status(), StatusCode::OK);
    let upsert_json = response_json(upsert_resp).await;
    assert_eq!(upsert_json["ok"], true);
    assert_eq!(upsert_json["applied_count"], 120);
    assert_eq!(upsert_json["first_matcher"], "git status *");

    // Drain bus: must see exactly ONE `PermissionsUpdated` event for the entire 120-rule batch!
    let mut perm_events = 0usize;
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(50), sub.as_mut().next()).await
    {
        if matches!(ev, krewos_events::RuntimeEvent::PermissionsUpdated(_)) {
            perm_events += 1;
        }
    }
    assert_eq!(
        perm_events, 1,
        "120-rule batch transaction must emit a single PermissionsUpdated event"
    );

    // Ash now has 122 rules (120 batch + `npm publish *` + `docker ps *`), while Morgan still has 0.
    let ash_snap = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{ash_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let ash_rules = ash_snap["rules"].as_array().expect("ash rules array");
    assert_eq!(ash_rules.len(), 122);
    assert!(
        ash_rules
            .iter()
            .any(|r| r["matcher"] == "npm publish *" && r["effect"] == "deny"),
        "upsert mode must preserve pre-existing rules not mentioned in the batch"
    );
    assert!(
        ash_rules
            .iter()
            .any(|r| r["matcher"] == "allowlist-tool --check *" && r["effect"] == "allow"),
        "commands beginning with `allow...` letters without whitespace/colon must not be misparsed as keyword"
    );

    let morgan_snap = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{morgan_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(morgan_snap["rules"].as_array().unwrap().len(), 0);

    // --- Atomic fail-closed validation checks (must reject with 1-based line number & keep DB untouched) ---
    let bad_cases = [
        (
            "# header\nallow git push\nallow ls\ndeny git push *",
            "Line 4",
            "conflicting verdict",
        ),
        (
            "allow git status *\nallow\ndeny rm *",
            "Line 2",
            "missing command pattern",
        ),
        (
            "allow git status *\nallow hard_deny.sandbox_escape",
            "Line 2",
            "Hard Deny",
        ),
        (
            &format!("allow git status *\nallow echo {}", "x".repeat(260)),
            "Line 2",
            "256",
        ),
        (
            &format!("allow git status *\n# comment\nallow curl -H {secret_val} *"),
            "Line 3",
            "Vault secret",
        ),
    ];
    for (bad_text, expected_line, expected_fragment) in bad_cases {
        let bad_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/rules/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "scope": format!("agent:{ash_id}"),
                            "mode": "replace",
                            "default_effect": "allow",
                            "text": bad_text,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        let err_json = response_json(bad_resp).await;
        let detail = err_json["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains(expected_line) && detail.contains(expected_fragment),
            "expected `{expected_line}` and `{expected_fragment}` in error detail, got: {detail}"
        );
    }

    // Verify none of the failed `replace` calls mutated Ash's 122 rules!
    let ash_after_bad = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{ash_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ash_after_bad["rules"].as_array().unwrap().len(), 122);

    // --- Declarative `replace` sync (`Text` mode Save): replaces permanent rules, preserves timed grant, omits redundant `ask *` ---
    let replace_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "# Declarative ruleset\nallow mvn test *\ndeny mvn deploy *\nask *\n",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replace_resp.status(), StatusCode::OK);

    let ash_replaced = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{ash_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let replaced_rules = ash_replaced["rules"].as_array().unwrap();
    // 2 permanent rules (`mvn deploy *`, `mvn test *`) + 1 preserved timed grant (`docker ps *`); no redundant `* -> ask` row!
    assert_eq!(
        replaced_rules.len(),
        3,
        "unexpected rules: {replaced_rules:?}"
    );
    assert!(
        replaced_rules
            .iter()
            .any(|r| r["matcher"] == "mvn test *" && r["effect"] == "allow")
    );
    assert!(
        replaced_rules
            .iter()
            .any(|r| r["matcher"] == "mvn deploy *" && r["effect"] == "deny")
    );
    assert!(
        replaced_rules
            .iter()
            .any(|r| r["matcher"] == "docker ps *" && r["expires_at_ms"].is_number())
    );
    assert!(!replaced_rules.iter().any(|r| r["matcher"] == "*"));

    // Setting `deny *` in `replace` mode persists root `* -> deny`; then clearing text resets back to default `ask *`!
    let deny_root_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "deny *\n",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deny_root_resp.status(), StatusCode::OK);

    let clear_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{ash_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "# cleared to default\n",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), StatusCode::OK);

    let ash_cleared = response_json(
        router
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{ash_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let cleared_rules = ash_cleared["rules"].as_array().unwrap();
    assert_eq!(
        cleared_rules.len(),
        1,
        "only the active timed grant should remain after clearing permanent rules"
    );
    assert_eq!(cleared_rules[0]["matcher"], "docker ps *");
}

#[tokio::test]
async fn workspace_journal_entry_api_and_ui_diff_fragment_return_scrubbed_full_diff() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let forge_id = create_agent_in_store(&base_state, "Forge").await;
    let agent_ws = dir.path().join("workspace").join(&helios_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");

    // Seed a 30-line file with two distant edits so the diff engine must produce 2 hunks + a gap.
    let mut initial_lines: Vec<String> = (1..=30).map(|i| format!("line {i} steady")).collect();
    initial_lines[1] = "line 2 before alpha".into();
    initial_lines[27] = "line 28 before omega".into();
    let initial_content = format!("{}\n", initial_lines.join("\n"));
    std::fs::write(agent_ws.join("AGENTS.md"), &initial_content).expect("seed AGENTS.md");

    let mut updated_lines: Vec<String> = (1..=30).map(|i| format!("line {i} steady")).collect();
    updated_lines[1] = "line 2 after alpha".into();
    updated_lines[27] = "line 28 after omega".into();
    let updated_content = format!("{}\n", updated_lines.join("\n"));

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), "Updated AGENTS.md.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_edit_agents".into(),
                tool_name: "write_file".into(),
                arguments: json!({
                    "path": "AGENTS.md",
                    "content": updated_content,
                    "overwrite": true
                }),
            }),
            None,
        ],
    );
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    let turn_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": helios_id, "message": "Trim AGENTS.md" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);

    let list_json = response_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{helios_id}/workspace/journal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let entry_id = list_json["entries"][0]["id"].as_str().unwrap().to_string();

    // Single-entry JSON API returns full structured hunks & expandable gaps.
    let detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/journal/{entry_id}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail_json = response_json(detail_resp).await;
    assert_eq!(detail_json["entry"]["path"], "AGENTS.md");
    assert_eq!(detail_json["entry"]["operation"], "modified");
    assert_eq!(detail_json["entry"]["diff"]["status"], "diff");
    assert_eq!(detail_json["entry"]["diff"]["truncated_lines"], 0);
    let sections = detail_json["entry"]["diff"]["sections"].as_array().unwrap();
    let hunk_count = sections.iter().filter(|s| s["type"] == "hunk").count();
    let gap_count = sections.iter().filter(|s| s["type"] == "gap").count();
    assert_eq!(hunk_count, 2, "two distant edits must produce two hunks");
    assert!(
        gap_count >= 1,
        "unchanged middle must be collapsed into a gap"
    );

    // Cross-agent access must fail closed with 404.
    let cross_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/agents/{forge_id}/workspace/journal/{entry_id}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_resp.status(), StatusCode::NOT_FOUND);

    // SSR modal fragment `GET /ui/diff` renders unified + split tables, intraline marks & gaps.
    let ui_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/diff?agent={helios_id}&entry={entry_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(ui_html.contains("data-diff-console"));
    assert!(ui_html.contains("AGENTS.md"));
    assert!(ui_html.contains("diff-table--unified"));
    assert!(ui_html.contains("diff-table--split"));
    assert!(ui_html.contains("diff-hl--del"));
    assert!(ui_html.contains("diff-hl--add"));
    assert!(ui_html.contains("line 15 steady"));
    assert!(!ui_html.contains("data-diff-context-toggle"));
    assert!(!ui_html.contains("data-diff-wrap-toggle"));
}

#[tokio::test]
async fn compound_for_loop_parks_with_multi_grant_and_atomic_approval_unlocks_subsequent_runs() {
    let (base_state, _clock, dir) = test_state_with_workspace();
    let casey_id = create_agent_in_store(&base_state, "Casey").await;
    let agent_ws = dir.path().join("workspace").join(&casey_id);
    std::fs::create_dir_all(&agent_ws).expect("agent ws");

    // Cross-platform compound `for` loop exercising `for ... in ...; do ... "$p" ... || exit 2; done` + `command -v`.
    let compound_cmd = "pwd; for p in a b; do test -n \"$p\" || exit 2; done; command -v echo";

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            "Checking workspace health with compound for loop.".into(),
            "First compound check finished.".into(),
            String::new(),
            "Second compound check ran automatically.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_for_1".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": compound_cmd,
                    "description": "Read-only check across paths"
                }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call_for_2".into(),
                tool_name: SHELL_EXEC_TOOL_NAME.into(),
                arguments: json!({
                    "command": compound_cmd,
                    "description": "Read-only check across paths"
                }),
            }),
            None,
        ],
    );
    let router = store_api_test_router(state.clone());

    // 1. First turn parks cleanly with `default.ask` (NOT `shell.unparsed_syntax`) and 3 safe matchers!
    let resp1 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": casey_id, "message": "Run check 1" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);

    let pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].rule_id, "default.ask");
    assert_eq!(pending[0].suggested_matcher, None);
    assert_eq!(
        pending[0].suggested_matchers(),
        vec!["pwd *", "test *", "command -v *"]
    );
    let appr_id = pending[0].id.clone();

    // 2. Rejecting an unsafe multi-grant (`bash *`) fails closed (400) and keeps approval pending with 0 rules!
    let bad_multi = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "grants": [
                            { "matcher": "pwd *", "ttl": "agent_permanent" },
                            { "matcher": "bash *", "ttl": "agent_permanent" }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_multi.status(), StatusCode::BAD_REQUEST);
    let still_pending = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert_eq!(still_pending.len(), 1);

    // 3. Approving with atomic multi-grant saves all 3 rules in one SQLite transaction!
    let good_multi = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/permissions/approvals/{appr_id}/approve"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "grants": [
                            { "matcher": "pwd *", "ttl": "agent_permanent" },
                            { "matcher": "test *", "ttl": "agent_permanent" },
                            { "matcher": "command -v *", "ttl": "agent_permanent" }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_multi.status(), StatusCode::OK);

    let mut saw_first = false;
    for _ in 0..160 {
        let msgs = {
            let id = casey_id.clone();
            state
                .call_store(move |store| {
                    let Some(t) = store.agent_dm_thread(&id)? else {
                        return Ok(Vec::new());
                    };
                    store.list_messages_for_thread(&t.id)
                })
                .await
                .unwrap()
        };
        if msgs
            .iter()
            .any(|m| m.body.contains("First compound check finished."))
        {
            saw_first = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_first, "approved compound check must complete");
    state.wait_for_dm_turns_idle(None, Some(&casey_id)).await;

    // 4. Second turn running the exact same compound `for` loop executes immediately without parking!
    let resp2 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "agent_id": casey_id, "message": "Run check 2" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let pending_after = state
        .call_store(|store| {
            store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
        })
        .await
        .unwrap();
    assert!(
        pending_after.is_empty(),
        "second compound `for` run must execute automatically without parking: {pending_after:?}"
    );
}

#[tokio::test]
async fn readonly_builtin_rule_end_to_end_http_sqlite_simulator_and_ui() {
    let (state, _clock, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&state, "Helios").await;

    let router = store_api_test_router(state.clone());
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    // 1. `deny @read-only` fails closed with 400 on single-rule and batch endpoints.
    let bad_single = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "matcher": "@read-only",
                        "effect": "deny"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_single.status(), StatusCode::BAD_REQUEST);

    let bad_batch = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "deny @read-only\nask *\n"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_batch.status(), StatusCode::BAD_REQUEST);

    // 2. Enabling `allow @read-only` via single-rule POST persists `@read-only` (without trailing ` *`).
    let allow_ro = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "scope": format!("agent:{helios_id}"),
                            "matcher": "@read-only",
                            "effect": "allow"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(allow_ro["ok"], true);
    assert_eq!(allow_ro["rule"]["matcher"], "@read-only");
    assert_eq!(allow_ro["rule"]["effect"], "allow");

    // 3. Simulator evaluates read-only as `allow`, mutating as `ask`, compound `ls && rm foo` as `ask` with `["rm *"]`.
    let sim_ro = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/evaluate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": helios_id,
                            "tool_name": "shell_exec",
                            "arguments": { "command": "ls -la" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sim_ro["effect"], "allow");

    let sim_mut = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/evaluate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": helios_id,
                            "tool_name": "shell_exec",
                            "arguments": { "command": "rm -rf build" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sim_mut["effect"], "ask");

    let sim_compound = response_json(
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/permissions/evaluate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": helios_id,
                            "tool_name": "shell_exec",
                            "arguments": { "command": "ls && rm foo" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sim_compound["effect"], "ask");
    assert_eq!(sim_compound["suggested_matchers"], json!(["rm *"]));

    // 4. `/ui/permissions` renders `"Read-only shell commands"` directly before `"All other shell commands"` with Ask/Allow only.
    let ui_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/permissions?scope=agent:{helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let ui_html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    let ro_pos = ui_html
        .find("Read-only shell commands")
        .expect("Read-only shell commands row");
    let root_pos = ui_html
        .find("All other shell commands")
        .expect("All other shell commands row");
    assert!(
        ro_pos < root_pos,
        "Read-only shell commands must appear directly before All other shell commands"
    );
    let ro_li_start = ui_html[..ro_pos].rfind("<li").expect("li start");
    let ro_li_end = ui_html[ro_pos..].find("</li>").expect("li end") + ro_pos;
    let ro_row_html = &ui_html[ro_li_start..ro_li_end];
    assert!(ro_row_html.contains("data-permissions-matcher=\"@read-only\""));
    assert!(ro_row_html.contains("data-permissions-rule-set=\"ask\""));
    assert!(ro_row_html.contains("data-permissions-rule-set=\"allow\""));
    assert!(!ro_row_html.contains("data-permissions-rule-set=\"deny\""));

    // 5. Text mode `replace` with `ask @read-only` prunes the DB row cleanly, and `allow @read-only` restores it.
    let replace_allow = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "allow @read-only\nask *\n"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replace_allow.status(), StatusCode::OK);

    let replace_ask = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/permissions/rules/batch")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": format!("agent:{helios_id}"),
                        "mode": "replace",
                        "default_effect": "allow",
                        "text": "ask @read-only\nask *\n"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replace_ask.status(), StatusCode::OK);

    let after_prune = response_json(
        router
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/permissions?scope=agent:{helios_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(after_prune["rules"].as_array().unwrap().len(), 0);
}
