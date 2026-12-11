//! Integration tests for the KrewOS Interactive Terminal Console & `terminal` LLM tool:
//! - `/ui/terminal` SSR fragment and `/api/agents/{id}/terminal` JSON snapshot
//! - Persistent multi-tab PTY lifecycle (`open`, `input`, `rename`/`resize`, `close`, 6-tab limit, 64 KiB ringbuffer)
//! - Live `TerminalUpdated` (`pty_output`, `exec_started`, `exec_output`, `exec_finished`) SSE bus events
//! - Vault secret `$ENV` injection into PTY tabs and `VaultRedactor` scrubbing on `terminal` tool `read`
//! - Live `shell_exec` streaming (`Stdio::null()` stdin) and `kill` (`/exec/{exec_id}/kill`)
//! - Built-in `terminal` LLM tool (`list`, `open`, `send`, `read`, `signal`, `close`)
//! - Automatic PTY cleanup on `DELETE /api/agents/{id}`

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::clock::ManualClock;
use krewos_runtime::shell_exec::{SHELL_EXEC_TOOL_NAME, SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::terminal::{TERMINAL_TOOL_AUDIT_TOKEN, TERMINAL_TOOL_NAME};
use krewos_runtime::vault::{ResolvedVaultSecret, VaultScope};
use krewos_runtime::{
    ByokCredentials, Gateway, GatewayOutcome, RuntimeApiState, RuntimeEventBus, ToolCallRequest,
    ToolDecision, app_router, store_api_test_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_terminal() -> (RuntimeApiState, tempfile::TempDir) {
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
            .with_vault_tools(true)
            .with_attached_sqlite_store(store);
    (state, dir)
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

#[cfg(unix)]
#[tokio::test]
async fn pty_tabs_crud_ringbuffer_limit_and_ui_fragment() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let nyx_id = create_agent_in_store(&state, "Nyx").await;
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let router = app_router(leptos_opts, state.clone());

    let mut sub = Box::pin(state.event_bus().subscribe());

    // 1. GET /ui/terminal?agent=nyx lazily spawns the "main" tab and renders the console HTML
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/terminal?agent={nyx_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(html_bytes.to_vec()).unwrap();
    assert!(html.contains(&format!("data-terminal-agent=\"{nyx_id}\"")));
    assert!(html.contains("data-terminal-tab=\"main\""));

    // 2. Send a command to the "main" PTY tab and verify output is captured & streamed via SSE
    let cmd_b64 = base64::engine::general_purpose::STANDARD.encode("echo PTY_HELLO_WORLD\n");
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/main/input"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "data_b64": cmd_b64 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let input_resp_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let input_resp_json: Value = serde_json::from_slice(&input_resp_bytes).unwrap();
    assert_eq!(input_resp_json["ok"], true);
    assert!(
        input_resp_json["tab"]["seq"].is_u64() && input_resp_json["tab"]["buffer_b64"].is_string(),
        "POST /input must return the updated tab snapshot for immediate screen sync: {input_resp_json}"
    );

    // Wait until the ringbuffer contains PTY_HELLO_WORLD
    let mut snapshot_json = Value::Null;
    for _ in 0..40 {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{nyx_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        let screen_text = data["tabs"][0]["screen_text"].as_str().unwrap_or("");
        if screen_text.contains("PTY_HELLO_WORLD") && screen_text.contains("~ $") {
            snapshot_json = data;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        snapshot_json["tabs"][0]["screen_text"]
            .as_str()
            .unwrap_or("")
            .contains("PTY_HELLO_WORLD"),
        "expected PTY ringbuffer to contain PTY_HELLO_WORLD, got: {snapshot_json}"
    );
    let main_screen = snapshot_json["tabs"][0]["screen_text"]
        .as_str()
        .unwrap_or("");
    assert!(
        main_screen.contains("~ $"),
        "expected default PTY prompt to be `~ $` (not `bash-X.Y$`), got: {main_screen:?}"
    );
    assert!(
        !main_screen.contains(&format!("{nyx_id}:~ $")),
        "default PTY prompt must not include the agent name, got: {main_screen:?}"
    );
    assert!(
        !main_screen.contains("~ $ ~ $"),
        "initial PTY prompt must not be duplicated on the same line, got: {main_screen:?}"
    );

    // Check that a TerminalUpdated pty_output event was published on the bus
    let mut saw_pty_output_event = false;
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(50), sub.as_mut().next()).await
    {
        if let RuntimeEvent::TerminalUpdated(t) = ev
            && t.agent_id == nyx_id
            && t.status == krewos_events::TerminalEventStatus::PtyOutput
            && t.tab_id.as_deref() == Some("main")
        {
            saw_pty_output_event = true;
        }
    }
    assert!(
        saw_pty_output_event,
        "expected TerminalUpdated pty_output SSE event"
    );

    // 2b. Pasting Windows CRLF (\r\n) multi-line input into `cat > crlf_paste.txt` must not insert
    // empty lines between each line (POSIX PTY ICRNL would otherwise turn \r\n into \n\n).
    let start_cat_b64 = base64::engine::general_purpose::STANDARD.encode("cat > crlf_paste.txt\r");
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/main/input"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "data_b64": start_cat_b64 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let windows_paste_b64 =
        base64::engine::general_purpose::STANDARD.encode("ligne 1\r\nligne 2\r\nligne 3\r\n\x04");
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/main/input"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "data_b64": windows_paste_b64 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let pasted_file = _dir
        .path()
        .join("workspace")
        .join(&nyx_id)
        .join("crlf_paste.txt");
    let mut file_contents = String::new();
    for _ in 0..40 {
        if let Ok(contents) = std::fs::read_to_string(&pasted_file)
            && contents.contains("ligne 3")
        {
            file_contents = contents;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        file_contents, "ligne 1\nligne 2\nligne 3\n",
        "Windows CRLF paste into `cat > crlf_paste.txt` must not add empty lines between lines"
    );

    // 3. Create additional tabs up to the 6-tab maximum per agent
    let mut created_ids = Vec::new();
    for idx in 2..=6 {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/agents/{nyx_id}/terminal/tabs"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "title": format!("shell-{idx}") }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let tab: Value = serde_json::from_slice(&bytes).unwrap();
        created_ids.push(tab["id"].as_str().unwrap().to_string());
    }

    // 7th tab must be rejected with 409 Conflict
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "overflow" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // 4. Rename and resize a tab via PATCH
    let second_tab = &created_ids[0];
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/{second_tab}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "title": " logs-watcher ", "cols": 120, "rows": 40 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let patched: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(patched["title"], "logs-watcher");
    assert_eq!(patched["cols"], 120);
    assert_eq!(patched["rows"], 40);

    // 5. Close a tab via DELETE, and close another tab via native Ctrl+D (EOF \x04) at the bash prompt
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/{second_tab}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let third_tab = &created_ids[1];
    let eof_b64 = base64::engine::general_purpose::STANDARD.encode("\x04");
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{nyx_id}/terminal/tabs/{third_tab}/input"
                ))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "data_b64": eof_b64 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    for _ in 0..120 {
        if state.terminal_manager().agent_tab_count(&nyx_id) == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        state.terminal_manager().agent_tab_count(&nyx_id),
        4,
        "Ctrl+D (EOF) at bash prompt must exit bash and automatically remove the tab"
    );

    // 6. Deleting the agent (Nyx, not crew chief Helios) cleans up all of Nyx's PTY tabs
    let _ = helios_id;
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/agents/{nyx_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(state.terminal_manager().agent_tab_count(&nyx_id), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn live_shell_exec_streams_output_has_null_stdin_and_supports_kill() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let api_router = store_api_test_router(state.clone());
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    // 1. Run a shell_exec command that tries to read from stdin: must immediately get EOF (/dev/null)
    let state_for_exec = state.clone();
    let helios_for_exec = helios_id.clone();
    let cfg_for_exec = shell_cfg.clone();
    let exec_task = tokio::spawn(async move {
        let mut gateway =
            Gateway::new().with_terminal_manager(Arc::clone(state_for_exec.terminal_manager()));
        let req = ToolCallRequest {
            call_id: "call-eof-1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({
                "command": "if read ans; then echo \"GOT:$ans\"; else echo \"STDIN_EOF\"; fi"
            }),
        };
        let outcome = gateway
            .handle_shell_exec_call(
                req,
                &helios_for_exec,
                Some(ToolDecision {
                    allowed: true,
                    audit_token: "audit-shell-exec".into(),
                }),
                Some(&cfg_for_exec),
                None,
            )
            .await;
        (outcome, gateway.bus_events().to_vec())
    });

    let (outcome, events) = tokio::time::timeout(Duration::from_secs(5), exec_task)
        .await
        .expect("shell_exec reading stdin should immediately hit EOF (/dev/null)")
        .expect("join exec_task");
    assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
    let tool_end = events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("ToolEnd event");
    assert!(tool_end.ok);
    assert!(
        tool_end.result["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("STDIN_EOF"),
        "expected stdout to include STDIN_EOF, got: {}",
        tool_end.result
    );

    // 2. Start a long-running shell_exec and kill it via POST /api/agents/{id}/terminal/exec/{exec_id}/kill
    let state_for_kill = state.clone();
    let helios_for_kill = helios_id.clone();
    let cfg_for_kill = shell_cfg.clone();
    let kill_task = tokio::spawn(async move {
        let mut gateway =
            Gateway::new().with_terminal_manager(Arc::clone(state_for_kill.terminal_manager()));
        let req = ToolCallRequest {
            call_id: "call-sleep-1".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({
                "command": "echo READY_TO_KILL; sleep 30"
            }),
        };
        gateway
            .handle_shell_exec_call(
                req,
                &helios_for_kill,
                Some(ToolDecision {
                    allowed: true,
                    audit_token: "audit-shell-exec".into(),
                }),
                Some(&cfg_for_kill),
                None,
            )
            .await
    });

    let mut sleep_exec_id = None;
    for _ in 0..40 {
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{helios_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let snap: Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(runs) = snap["exec_runs"].as_array()
            && let Some(run) = runs.iter().find(|r| r["status"] == "running")
            && run["stdout"]
                .as_str()
                .unwrap_or("")
                .contains("READY_TO_KILL")
        {
            sleep_exec_id = run["exec_id"].as_str().map(str::to_string);
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let sleep_exec_id = sleep_exec_id.expect("running sleep command should be visible");

    let resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/agents/{helios_id}/terminal/exec/{sleep_exec_id}/kill"
                ))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let kill_outcome = tokio::time::timeout(Duration::from_secs(3), kill_task)
        .await
        .expect("killed shell_exec must exit promptly")
        .expect("join kill_task");
    assert!(matches!(kill_outcome, GatewayOutcome::Executed { .. }));

    // Verify status is recorded as "killed" in snapshot
    let resp = api_router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{helios_id}/terminal"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let snap: Value = serde_json::from_slice(&bytes).unwrap();
    let killed_run = snap["exec_runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["exec_id"] == sleep_exec_id)
        .expect("killed run in history");
    assert_eq!(killed_run["status"], "killed");
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_llm_tool_manages_pty_and_scrubs_vault_secrets() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let secret_val = "tok_super_secret_terminal_999111";
    let secrets = vec![ResolvedVaultSecret {
        scope: VaultScope::Agent(helios_id.clone()),
        name: "TERMINAL_API_TOKEN".into(),
        label: "Terminal API Token".into(),
        target_path: None,
        value: secret_val.into(),
    }];

    let mut gateway = Gateway::new()
        .with_terminal_manager(Arc::clone(state.terminal_manager()))
        .with_vault_secrets(secrets);

    // 1. Open a new PTY tab via the `terminal` LLM tool
    let open_req = ToolCallRequest {
        call_id: "call-term-open".into(),
        tool_name: TERMINAL_TOOL_NAME.into(),
        arguments: json!({
            "action": "open",
            "title": "bg-worker"
        }),
    };
    let outcome = gateway
        .handle_terminal_tool_call(
            open_req,
            &helios_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
            }),
            Some(&shell_cfg),
        )
        .await;
    assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
    let open_end = gateway
        .bus_events()
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end.clone()),
            _ => None,
        })
        .expect("ToolEnd for open");
    assert!(open_end.ok, "{open_end:?}");
    let tab_id = open_end.result["tab"]["id"]
        .as_str()
        .expect("opened tab id")
        .to_string();

    // 2. Send a command that prints the injected $TERMINAL_API_TOKEN environment variable
    let send_req = ToolCallRequest {
        call_id: "call-term-send".into(),
        tool_name: TERMINAL_TOOL_NAME.into(),
        arguments: json!({
            "action": "send",
            "tab_id": tab_id,
            "input": "printf 'SECRET_IS=%s\\n' \"$TERMINAL_API_TOKEN\"\n"
        }),
    };
    let outcome = gateway
        .handle_terminal_tool_call(
            send_req,
            &helios_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
            }),
            Some(&shell_cfg),
        )
        .await;
    assert!(matches!(outcome, GatewayOutcome::Executed { .. }));

    // 3. Read the PTY screen buffer via the `terminal` tool and verify the secret was injected into the PTY
    //    AND scrubbed by VaultRedactor before reaching the LLM tool output!
    let mut read_result = Value::Null;
    for _ in 0..40 {
        let read_req = ToolCallRequest {
            call_id: "call-term-read".into(),
            tool_name: TERMINAL_TOOL_NAME.into(),
            arguments: json!({
                "action": "read",
                "tab_id": tab_id,
                "lines": 40
            }),
        };
        gateway
            .handle_terminal_tool_call(
                read_req,
                &helios_id,
                Some(ToolDecision {
                    allowed: true,
                    audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
                }),
                Some(&shell_cfg),
            )
            .await;
        let end = gateway
            .bus_events()
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) => Some(end.clone()),
                _ => None,
            })
            .expect("ToolEnd for read");
        let matched = {
            let output = end.result["output"].as_str().unwrap_or("");
            output.contains("SECRET_IS=[REDACTED") || output.contains(secret_val)
        };
        read_result = end.result;
        if matched {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let output_str = read_result["output"].as_str().unwrap_or("");
    assert!(
        output_str.contains("SECRET_IS=[REDACTED:TERMINAL_API_TOKEN]"),
        "expected VaultRedactor to scrub secret in terminal read output, got: {output_str:?}"
    );
    assert!(
        !output_str.contains(secret_val),
        "raw secret must never leak into terminal tool read output"
    );

    // 3b. Dynamically add a new secret (`OPENAI_API_KEY`) AFTER the PTY tab is already open,
    //     sync the agent's tabs, and verify `env` / `$OPENAI_API_KEY` is immediately present
    //     in the existing tab without closing it or restarting!
    let dynamic_secret_val = "sk_gateway_live_dynamic_secret_424242";
    let updated_secrets = vec![
        ResolvedVaultSecret {
            scope: VaultScope::Agent(helios_id.clone()),
            name: "TERMINAL_API_TOKEN".into(),
            label: "Terminal API Token".into(),
            target_path: None,
            value: secret_val.into(),
        },
        ResolvedVaultSecret {
            scope: VaultScope::Agent(helios_id.clone()),
            name: "OPENAI_API_KEY".into(),
            label: "OpenAI API Key".into(),
            target_path: None,
            value: dynamic_secret_val.into(),
        },
    ];
    let refreshed_count =
        state
            .terminal_manager()
            .sync_agent_tabs_secrets(&shell_cfg, &helios_id, &updated_secrets);
    assert!(
        refreshed_count >= 1,
        "expected open PTY tab(s) to be refreshed with the newly added secret"
    );
    gateway = gateway.with_vault_secrets(updated_secrets);

    let send_dyn_req = ToolCallRequest {
        call_id: "call-term-send-dyn".into(),
        tool_name: TERMINAL_TOOL_NAME.into(),
        arguments: json!({
            "action": "send",
            "tab_id": tab_id,
            "input": "printf 'DYN_KEY=%s\\n' \"$OPENAI_API_KEY\"\n"
        }),
    };
    gateway
        .handle_terminal_tool_call(
            send_dyn_req,
            &helios_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
            }),
            Some(&shell_cfg),
        )
        .await;

    let mut dyn_output = String::new();
    for _ in 0..40 {
        let read_req = ToolCallRequest {
            call_id: "call-term-read-dyn".into(),
            tool_name: TERMINAL_TOOL_NAME.into(),
            arguments: json!({
                "action": "read",
                "tab_id": tab_id,
                "lines": 50
            }),
        };
        gateway
            .handle_terminal_tool_call(
                read_req,
                &helios_id,
                Some(ToolDecision {
                    allowed: true,
                    audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
                }),
                Some(&shell_cfg),
            )
            .await;
        if let Some(end) = gateway.bus_events().iter().rev().find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) if end.call_id == "call-term-read-dyn" => Some(end),
            _ => None,
        }) {
            dyn_output = end.result["output"].as_str().unwrap_or("").to_string();
            if dyn_output.contains("DYN_KEY=[REDACTED:OPENAI_API_KEY]") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        dyn_output.contains("DYN_KEY=[REDACTED:OPENAI_API_KEY]"),
        "expected newly added OPENAI_API_KEY to be immediately available in already-open PTY tab, got: {dyn_output:?}"
    );
    assert!(
        !dyn_output.contains("~ $ ~ $"),
        "Vault secret refresh must not duplicate the shell prompt on the same line, got: {dyn_output:?}"
    );

    // 3c. Verify PATCH /api/agents/{id}/terminal/tabs/{tab_id} also scrubs Vault secrets in screen_text & buffer_b64
    state
        .call_store({
            let helios_id = helios_id.clone();
            move |store| {
                let scope = VaultScope::Agent(helios_id);
                let ciphertext = krewos_runtime::vault::VaultKey::from_env()
                    .encrypt(&scope, "OPENAI_API_KEY", dynamic_secret_val)
                    .expect("encrypt");
                store.save_vault_secret(
                    None,
                    &scope,
                    "OPENAI_API_KEY",
                    "OpenAI API Key",
                    None,
                    None,
                    &ciphertext,
                    None,
                )?;
                Ok(())
            }
        })
        .await
        .expect("save secret in store");
    let api_router = store_api_test_router(state.clone());
    let patch_resp = api_router
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/agents/{helios_id}/terminal/tabs/{tab_id}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "renamed-tab" }).to_string()))
                .expect("patch request"),
        )
        .await
        .expect("patch response");
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patch_bytes = patch_resp.into_body().collect().await.unwrap().to_bytes();
    let patch_json: Value = serde_json::from_slice(&patch_bytes).unwrap();
    let patched_screen = patch_json["screen_text"].as_str().unwrap_or("");
    assert!(
        !patched_screen.contains(dynamic_secret_val),
        "PATCH terminal tab response must redact Vault secrets in screen_text, got: {patched_screen:?}"
    );
    assert!(
        patched_screen.contains("[REDACTED:OPENAI_API_KEY]"),
        "PATCH terminal tab response must include redaction marker, got: {patched_screen:?}"
    );

    // 4. Signal and close the PTY tab via the `terminal` LLM tool
    let sig_req = ToolCallRequest {
        call_id: "call-term-signal".into(),
        tool_name: TERMINAL_TOOL_NAME.into(),
        arguments: json!({
            "action": "signal",
            "tab_id": tab_id,
            "signal": "SIGINT"
        }),
    };
    let sig_outcome = gateway
        .handle_terminal_tool_call(
            sig_req,
            &helios_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
            }),
            Some(&shell_cfg),
        )
        .await;
    assert!(matches!(sig_outcome, GatewayOutcome::Executed { .. }));

    let close_req = ToolCallRequest {
        call_id: "call-term-close".into(),
        tool_name: TERMINAL_TOOL_NAME.into(),
        arguments: json!({
            "action": "close",
            "tab_id": tab_id
        }),
    };
    let close_outcome = gateway
        .handle_terminal_tool_call(
            close_req,
            &helios_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: TERMINAL_TOOL_AUDIT_TOKEN.into(),
            }),
            Some(&shell_cfg),
        )
        .await;
    assert!(matches!(close_outcome, GatewayOutcome::Executed { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn pty_tab_automatically_sources_agent_bashrc_on_launch() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let agent_home = shell_cfg.workspace_root().join(&helios_id);
    std::fs::create_dir_all(agent_home.join("subdir")).expect("create agent home and subdir");
    std::fs::write(
        agent_home.join(".bashrc"),
        "export AGENT_BASHRC_MARKER=\"bashrc_loaded_ok_42\"\n",
    )
    .expect("write .bashrc");

    let api_router = store_api_test_router(state.clone());

    // Concurrent `ensure_main_tab` calls must never spawn duplicate `main` tabs or double the prompt
    let (r1, r2) = tokio::join!(
        api_router.clone().oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{helios_id}/terminal"))
                .body(Body::empty())
                .unwrap(),
        ),
        api_router.clone().oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{helios_id}/terminal"))
                .body(Body::empty())
                .unwrap(),
        ),
    );
    assert_eq!(r1.unwrap().status(), StatusCode::OK);
    assert_eq!(r2.unwrap().status(), StatusCode::OK);
    assert_eq!(state.terminal_manager().agent_tab_count(&helios_id), 1);

    // 1. Opening a tab in a subdirectory still sources `$HOME/.bashrc` from the agent workspace root
    let resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{helios_id}/terminal/tabs"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "title": "sub-shell", "cwd": "subdir" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let tab_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let tab_json: Value = serde_json::from_slice(&tab_bytes).unwrap();
    let sub_tab_id = tab_json["id"].as_str().expect("sub tab id").to_string();

    for (target_tab, expected_prompt) in [("main", "~ $"), (sub_tab_id.as_str(), "~/subdir $")] {
        let cmd_b64 = base64::engine::general_purpose::STANDARD
            .encode("printf 'MARKER=%s USER=%s\\n' \"$AGENT_BASHRC_MARKER\" \"$USER\"\n");
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/agents/{helios_id}/terminal/tabs/{target_tab}/input"
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "data_b64": cmd_b64 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let mut matched = false;
        let mut last_screen = String::new();
        for _ in 0..40 {
            let resp = api_router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/api/agents/{helios_id}/terminal"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let snap: Value = serde_json::from_slice(&bytes).unwrap();
            if let Some(tab) = snap["tabs"]
                .as_array()
                .and_then(|tabs| tabs.iter().find(|t| t["id"] == target_tab))
            {
                last_screen = tab["screen_text"].as_str().unwrap_or("").to_string();
                if last_screen.contains(&format!("MARKER=bashrc_loaded_ok_42 USER={helios_id}"))
                    && last_screen.contains(expected_prompt)
                {
                    matched = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            matched,
            "expected tab `{target_tab}` to automatically source `$HOME/.bashrc`, set `$USER`, and show `{expected_prompt}`, got screen_text: {last_screen:?}"
        );
        assert!(
            !last_screen.contains("I have no name!"),
            "prompt must never show `I have no name!`, got: {last_screen:?}"
        );
        assert!(
            !last_screen.contains(&format!("{helios_id}:")),
            "default prompt must not include agent name `{helios_id}:`, got: {last_screen:?}"
        );
        assert!(
            !last_screen.contains(&format!("{expected_prompt} {expected_prompt}")),
            "prompt must not be duplicated on the same line, got: {last_screen:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn pty_tab_renders_prompt_command_prompt_on_initial_launch_without_enter() {
    let (state, _dir) = test_state_with_terminal();
    let ash_id = create_agent_in_store(&state, "Ash").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let agent_home = shell_cfg.workspace_root().join(&ash_id);
    std::fs::create_dir_all(&agent_home).expect("create agent home");
    // Simulate Starship's `starship init bash` pattern: register `PROMPT_COMMAND` and a `DEBUG`
    // trap in `.bashrc` without mutating `PS1` directly during `.bashrc` sourcing. Bash must
    // execute `PROMPT_COMMAND` before displaying the very first prompt (no fallback `~ $ `).
    std::fs::write(
        agent_home.join(".bashrc"),
        concat!(
            "starship_preexec() { :; }\n",
            "starship_precmd() { PS1='k-zero-rpr in \\w → '; }\n",
            "trap starship_preexec DEBUG\n",
            "PROMPT_COMMAND='starship_precmd'\n",
        ),
    )
    .expect("write starship-style .bashrc");

    let api_router = store_api_test_router(state.clone());

    // Open the terminal without sending any input or pressing Enter.
    let mut initial_screen = String::new();
    for _ in 0..60 {
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{ash_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let snap: Value = serde_json::from_slice(&bytes).unwrap();
        initial_screen = snap["tabs"][0]["screen_text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if initial_screen.contains("k-zero-rpr in ~ →") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(
        initial_screen.contains("k-zero-rpr in ~ →"),
        "expected Starship-style PROMPT_COMMAND prompt on initial launch without pressing Enter, got: {initial_screen:?}"
    );
    assert!(
        !initial_screen.contains("~ $"),
        "fallback `~ $` prompt must not appear before the PROMPT_COMMAND prompt, got: {initial_screen:?}"
    );
    assert!(
        !initial_screen.contains("I have no name!"),
        "prompt must never show `I have no name!`, got: {initial_screen:?}"
    );

    // Updating a Vault secret while idle at the custom `→ ` prompt must overwrite cleanly.
    let updated_secrets = vec![ResolvedVaultSecret {
        scope: VaultScope::Agent(ash_id.clone()),
        name: "KUBE_TOKEN".into(),
        label: "Kube Token".into(),
        target_path: None,
        value: "kube-secret-value-42".into(),
    }];
    let refreshed =
        state
            .terminal_manager()
            .sync_agent_tabs_secrets(&shell_cfg, &ash_id, &updated_secrets);
    assert_eq!(refreshed, 1);

    let mut post_refresh_screen = String::new();
    for _ in 0..60 {
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{ash_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let snap: Value = serde_json::from_slice(&bytes).unwrap();
        post_refresh_screen = snap["tabs"][0]["screen_text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if post_refresh_screen.contains("k-zero-rpr in ~ →") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        post_refresh_screen.trim(),
        "k-zero-rpr in ~ →",
        "respawning an idle custom Starship prompt on Vault update must leave a single prompt, got: {post_refresh_screen:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn vault_secret_refresh_on_idle_pty_tab_does_not_duplicate_prompt() {
    let (state, _dir) = test_state_with_terminal();
    let casey_id = create_agent_in_store(&state, "Casey").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    state
        .terminal_manager()
        .ensure_main_tab(&shell_cfg, &casey_id, &[])
        .expect("open initial main tab");

    let api_router = store_api_test_router(state.clone());

    // Wait for initial `~ $ ` prompt before Vault secret addition
    let mut initial_screen = String::new();
    for _ in 0..40 {
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{casey_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let snap: Value = serde_json::from_slice(&bytes).unwrap();
        initial_screen = snap["tabs"][0]["screen_text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if initial_screen.contains("~ $") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        initial_screen.contains("~ $") && !initial_screen.contains("~ $ ~ $"),
        "expected single initial prompt before Vault update, got: {initial_screen:?}"
    );

    // Add a Vault secret while the PTY tab is sitting at its idle `~ $ ` prompt (Casey scenario)
    let updated_secrets = vec![ResolvedVaultSecret {
        scope: VaultScope::Agent(casey_id.clone()),
        name: "JCDECAUX_GITLAB_PAT".into(),
        label: "GitLab PAT".into(),
        target_path: None,
        value: "glpat-test-secret-token-9999".into(),
    }];
    let refreshed =
        state
            .terminal_manager()
            .sync_agent_tabs_secrets(&shell_cfg, &casey_id, &updated_secrets);
    assert_eq!(refreshed, 1);

    let mut post_refresh_screen = String::new();
    for _ in 0..40 {
        let resp = api_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{casey_id}/terminal"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let snap: Value = serde_json::from_slice(&bytes).unwrap();
        post_refresh_screen = snap["tabs"][0]["screen_text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if post_refresh_screen.contains("~ $") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        post_refresh_screen.trim(),
        "~ $",
        "respawning an idle PTY tab on Vault secret update must leave a single `~ $` prompt, got: {post_refresh_screen:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn pty_tab_fds_are_cloexec_and_do_not_leak_into_sibling_child_processes() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let nyx_id = create_agent_in_store(&state, "Nyx").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    // Open an interactive PTY tab for Helios (leaving its master PTY fd open in the runtime).
    state
        .terminal_manager()
        .ensure_main_tab(&shell_cfg, &helios_id, &[])
        .expect("open Helios main PTY tab");

    // Run an unrelated `shell_exec` command as another agent (Nyx) and inspect `/proc/self/fd`.
    // Neither Helios's PTY master (`/dev/ptmx`) nor any slave (`/dev/pts/*`) may leak across exec.
    let mut gateway = Gateway::new().with_terminal_manager(Arc::clone(state.terminal_manager()));
    let req = ToolCallRequest {
        call_id: "call-fd-leak-check".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({
            "command": "leaks=''; for f in /proc/self/fd/*; do n=${f##*/}; [ \"$n\" -le 2 ] && continue; t=$(readlink \"$f\" 2>/dev/null || true); case \"$t\" in *ptmx*|*/dev/pts/*) leaks=\"$leaks $n:$t\" ;; esac; done; if [ -z \"$leaks\" ]; then echo NO_PTY_FD_LEAK; else echo \"LEAKED:$leaks\"; fi"
        }),
    };
    let outcome = gateway
        .handle_shell_exec_call(
            req,
            &nyx_id,
            Some(ToolDecision {
                allowed: true,
                audit_token: "audit-shell-exec".into(),
            }),
            Some(&shell_cfg),
            None,
        )
        .await;
    assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
    let tool_end = gateway
        .bus_events()
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("ToolEnd event");
    assert!(tool_end.ok, "shell_exec failed: {tool_end:?}");
    let stdout = tool_end.result["stdout"].as_str().unwrap_or("");
    assert!(
        stdout.contains("NO_PTY_FD_LEAK"),
        "PTY master/slave file descriptors must have O_CLOEXEC and never leak into sibling child processes, got stdout: {stdout:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn ctrl_d_eof_sent_during_slow_bashrc_startup_still_exits_and_removes_tab() {
    let (state, _dir) = test_state_with_terminal();
    let nyx_id = create_agent_in_store(&state, "Nyx").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let agent_home = shell_cfg.workspace_root().join(&nyx_id);
    std::fs::create_dir_all(&agent_home).expect("create agent home");
    // Emit output and sleep in `.bashrc` so the PTY remains in canonical mode (`ICANON`)
    // after `POST /tabs` returns, reproducing the slow-startup Ctrl+D race deterministically.
    std::fs::write(
        agent_home.join(".bashrc"),
        "echo SLOW_BASHRC_BOOT\nsleep 0.25\n",
    )
    .expect("write slow .bashrc");

    let api_router = store_api_test_router(state.clone());
    let open_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "slow-boot" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(open_resp.status(), StatusCode::OK);
    let open_bytes = open_resp.into_body().collect().await.unwrap().to_bytes();
    let opened_tab: Value = serde_json::from_slice(&open_bytes).unwrap();
    let tab_id = opened_tab["id"]
        .as_str()
        .expect("opened tab id")
        .to_string();
    assert_eq!(state.terminal_manager().agent_tab_count(&nyx_id), 2);

    // Immediately send Ctrl+D (EOF `\x04`) while `.bashrc` is still running in canonical mode.
    let eof_b64 = base64::engine::general_purpose::STANDARD.encode("\x04");
    let input_resp = api_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{nyx_id}/terminal/tabs/{tab_id}/input"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "data_b64": eof_b64 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(input_resp.status(), StatusCode::OK);

    for _ in 0..120 {
        if state.terminal_manager().agent_tab_count(&nyx_id) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        state.terminal_manager().agent_tab_count(&nyx_id),
        1,
        "Ctrl+D (EOF) sent while a newly opened PTY tab is still initializing must wait for interactive readline readiness and exit the tab"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_terminal_session_manager_terminates_open_pty_shells() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    state
        .terminal_manager()
        .ensure_main_tab(&shell_cfg, &helios_id, &[])
        .expect("open main PTY tab");
    state
        .terminal_manager()
        .write_tab_input(&helios_id, "main", b"printf 'PTY_SHELL_PID=%d\\n' $$\n")
        .expect("write pid probe");

    let mut shell_pid: Option<i32> = None;
    let empty_redactor = krewos_runtime::vault::VaultRedactor::default();
    for _ in 0..80 {
        let snap = state
            .terminal_manager()
            .snapshot_for_agent(&helios_id, true, &empty_redactor);
        if let Some(tab) = snap.tabs.first() {
            for line in tab.screen_text.lines() {
                if let Some(raw) = line.trim().strip_prefix("PTY_SHELL_PID=")
                    && let Ok(pid) = raw.trim().parse::<i32>()
                {
                    shell_pid = Some(pid);
                    break;
                }
            }
        }
        if shell_pid.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = nix::unistd::Pid::from_raw(shell_pid.expect("observed PTY shell PID"));
    assert!(
        nix::sys::signal::kill(pid, None).is_ok(),
        "expected PTY shell pid {pid} to be alive before drop"
    );

    drop(state);

    let mut exited = false;
    for _ in 0..80 {
        if matches!(
            nix::sys::signal::kill(pid, None),
            Err(nix::errno::Errno::ESRCH)
        ) {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        exited,
        "dropping TerminalSessionManager must terminate and reap open PTY shell process {pid}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn pty_tab_exposes_xdg_data_dirs_and_supports_tab_completion() {
    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let agent_home = shell_cfg.workspace_root().join(&helios_id);
    std::fs::create_dir_all(&agent_home).expect("create agent home");
    // Record whether `bash-completion` helpers were already loaded before `.bashrc` ran,
    // and register a programmable completion spec to test live `<Tab>` completion in the PTY.
    std::fs::write(
        agent_home.join(".bashrc"),
        concat!(
            "COMP_HELPER_IN_BASHRC=$(type -t _get_comp_words_by_ref 2>/dev/null || echo missing)\n",
            "complete -W \"cluster-alpha beta-two\" krew_demo_cmd\n",
        ),
    )
    .expect("write completion test .bashrc");

    state
        .terminal_manager()
        .ensure_main_tab(&shell_cfg, &helios_id, &[])
        .expect("open main PTY tab");

    let has_system_bash_completion =
        std::path::Path::new("/usr/share/bash-completion/bash_completion").exists()
            || std::path::Path::new("/etc/bash_completion").exists()
            || std::path::Path::new("/home/linuxbrew/.linuxbrew/etc/profile.d/bash_completion.sh")
                .exists();

    state
        .terminal_manager()
        .write_tab_input(
            &helios_id,
            "main",
            b"printf 'XDG=%s HELPER=%s\\n' \"$XDG_DATA_DIRS\" \"$COMP_HELPER_IN_BASHRC\"\n",
        )
        .expect("probe XDG_DATA_DIRS and bash-completion helper");

    let empty_redactor = krewos_runtime::vault::VaultRedactor::default();
    let mut last_screen = String::new();
    let mut env_ok = false;
    let expected_xdg = "XDG=/home/linuxbrew/.linuxbrew/share:/usr/local/share:/usr/share";
    for _ in 0..80 {
        let snap = state
            .terminal_manager()
            .snapshot_for_agent(&helios_id, true, &empty_redactor);
        if let Some(tab) = snap.tabs.first() {
            last_screen = tab.screen_text.clone();
            if last_screen.contains(expected_xdg)
                && (!has_system_bash_completion || last_screen.contains("HELPER=function"))
            {
                env_ok = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        env_ok,
        "expected PTY to export `{expected_xdg}` and load bash-completion before `.bashrc` (system_present={has_system_bash_completion}), got: {last_screen:?}"
    );

    // Send partial command + Tab and verify readline completes it cleanly.
    state
        .terminal_manager()
        .write_tab_input(&helios_id, "main", b"krew_demo_cmd clus\t")
        .expect("send Tab completion input");

    let mut tab_completed = false;
    for _ in 0..80 {
        let snap = state
            .terminal_manager()
            .snapshot_for_agent(&helios_id, true, &empty_redactor);
        if let Some(tab) = snap.tabs.first() {
            last_screen = tab.screen_text.clone();
            if last_screen.contains("krew_demo_cmd cluster-alpha") {
                tab_completed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        tab_completed,
        "expected `<Tab>` in interactive PTY to complete `krew_demo_cmd cluster-alpha`, got: {last_screen:?}"
    );
    assert!(
        !last_screen.contains("command not found"),
        "Tab completion must not emit `command not found`, got: {last_screen:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn get_ui_terminal_includes_initial_prompt_on_slow_bashrc_without_enter() {
    let (state, _dir) = test_state_with_terminal();
    let morgan_id = create_agent_in_store(&state, "Morgan").await;
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec config")
        .clone();

    let agent_home = shell_cfg.workspace_root().join(&morgan_id);
    std::fs::create_dir_all(&agent_home).expect("create agent home");
    // Simulate cold container startup / completion sourcing taking > 80ms (150ms) before the
    // first prompt is rendered. A single `GET /ui/terminal` request must already include the
    // rendered prompt in `data-terminal-tab-buffer` without pressing Enter or polling.
    std::fs::write(agent_home.join(".bashrc"), "sleep 0.15\n").expect("write slow .bashrc");

    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let router = app_router(leptos_opts, state.clone());

    let resp = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/terminal?agent={morgan_id}&tab=main"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(html_bytes.to_vec()).unwrap();

    let marker = "data-terminal-tab-buffer=\"";
    let start = html
        .find(marker)
        .expect("response must include data-terminal-tab-buffer")
        + marker.len();
    let end = html[start..]
        .find('"')
        .expect("closing quote for data-terminal-tab-buffer")
        + start;
    let b64 = &html[start..end];
    assert!(
        !b64.is_empty(),
        "initial GET /ui/terminal must include non-empty data-terminal-tab-buffer even when shell startup takes 150ms"
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .expect("valid base64 buffer");
    let screen = krewos_runtime::terminal::strip_ansi_for_screen_text(&decoded);
    assert!(
        screen.contains("~ $"),
        "expected initial GET /ui/terminal buffer to contain `~ $` prompt without pressing Enter, got: {screen:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_websocket_streams_live_pty_prompt_input_and_output() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let (state, _dir) = test_state_with_terminal();
    let helios_id = create_agent_in_store(&state, "Helios").await;

    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Trigger SSR fragment once so the `main` PTY shell is spawned before attaching WebSocket.
    let client = reqwest::Client::new();
    let ui_resp = client
        .get(format!(
            "http://{addr}/ui/terminal?agent={helios_id}&tab=main"
        ))
        .send()
        .await
        .expect("ui terminal");
    assert_eq!(ui_resp.status(), StatusCode::OK);

    let ws_url = format!("ws://{addr}/api/agents/{helios_id}/terminal/tabs/main/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect terminal ws");

    let meta_msg = ws.next().await.expect("meta").expect("ws ok");
    let WsMsg::Text(meta_txt) = meta_msg else {
        panic!("expected meta text frame, got {meta_msg:?}");
    };
    let meta: Value = serde_json::from_str(&meta_txt).expect("meta json");
    assert_eq!(meta["type"], "meta");

    let snap_msg = ws.next().await.expect("snapshot").expect("ws ok");
    let WsMsg::Binary(snap) = snap_msg else {
        panic!("expected binary snapshot frame, got {snap_msg:?}");
    };
    assert_eq!(snap.first().copied(), Some(0x01));

    let mut payload = vec![0x00_u8];
    payload.extend_from_slice(b"printf 'ws-live-ok\\n'\n");
    ws.send(WsMsg::Binary(payload))
        .await
        .expect("send pty input");

    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !collected.contains("ws-live-ok") {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(WsMsg::Binary(frame))))
                if matches!(frame.first().copied(), Some(0x00 | 0x01)) =>
            {
                collected.push_str(&String::from_utf8_lossy(&frame[1..]));
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    assert!(
        collected.contains("ws-live-ok"),
        "expected live PTY WebSocket stream to contain command output, got: {collected:?}"
    );

    server_task.abort();
}
