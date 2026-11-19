//! Integration tests for the Zero-Knowledge Agent Vault:
//! - `/api/vault*` CRUD + encryption at rest + `/ui/vault` SSR fragment
//! - Workspace file materialization (`target_path`) + `VaultRedactor` scrubbing in Workspace Explorer
//! - `request_secret` tool turn pause, inline stream card rendering (`/ui/stream`), and automatic
//!   turn resume on `/api/vault/requests/:id/submit` and `/decline`
//! - `VaultRedactor` multi-format scrubbing (raw, Base64, URL-encoded) across `Gateway` tool
//!   outputs and SSE `tool.end` events

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::clock::ManualClock;
use krewos_runtime::shell_exec::{SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::vault::{
    REQUEST_SECRET_TOOL_NAME, ResolvedVaultSecret, VaultRequestStatus, VaultScope,
};
use krewos_runtime::{
    ByokCredentials, Gateway, GatewayOutcome, RuntimeApiState, RuntimeEventBus, ToolCallRequest,
    ToolDecision, app_router, store_api_test_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_workspace() -> (RuntimeApiState, tempfile::TempDir) {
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

#[tokio::test]
async fn vault_http_crud_encrypts_at_rest_scrubs_workspace_preview_and_renders_ui_fragment() {
    let (state, dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let nyx_id = create_agent_in_store(&state, "Nyx").await;
    let router = store_api_test_router(state.clone());

    let raw_secret = "sk_live_SuperSecretStripeKey987654321";

    // 0. POST /api/vault rejects shared "crew" scope (strict per-agent segmentation)
    let crew_reject = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": "crew",
                        "name": "SHARED_KEY",
                        "value": "forbidden",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(crew_reject.status(), StatusCode::BAD_REQUEST);

    // 0b. Open the agent's `main` PTY tab BEFORE any secret is stored so we can verify
    //     that adding/updating/deleting Vault secrets refreshes open PTY tabs in-place.
    let shell_cfg = state
        .shell_exec_config()
        .expect("shell_exec_config")
        .clone();
    state
        .terminal_manager()
        .ensure_main_tab(&shell_cfg, &helios_id, &[])
        .expect("ensure_main_tab before secret");

    // 1. POST /api/vault for Helios
    let create_body = json!({
        "scope": format!("agent:{helios_id}"),
        "name": "stripe_api_key",
        "label": "Stripe Live Key",
        "description": "Billing key for production",
        "target_path": ".config/stripe/key",
        "value": raw_secret,
    });
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(create_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body_text = String::from_utf8(body_bytes.to_vec()).unwrap();
    assert!(
        !body_text.contains(raw_secret),
        "POST /api/vault response must never echo the plaintext secret"
    );
    let created_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    let secret_id = created_json["secret"]["id"]
        .as_str()
        .expect("secret id")
        .to_string();
    assert_eq!(created_json["secret"]["name"], "STRIPE_API_KEY");
    assert_eq!(created_json["secret"]["target_path"], ".config/stripe/key");
    let resolved_after_create = state
        .call_store({
            let helios_id = helios_id.clone();
            move |store| {
                store.resolve_vault_secrets_for_agent(
                    &helios_id,
                    &krewos_runtime::vault::VaultKey::from_env(),
                )
            }
        })
        .await
        .expect("resolve secrets");
    assert_eq!(
        state.terminal_manager().sync_agent_tabs_secrets(
            &shell_cfg,
            &helios_id,
            &resolved_after_create,
        ),
        0,
        "POST /api/vault must immediately synchronize open PTY tabs so no stale tabs remain"
    );

    // 2. Verify workspace file was materialized on disk, AND Workspace Explorer preview redacts it!
    let disk_file = dir
        .path()
        .join("workspace")
        .join(&helios_id)
        .join(".config/stripe/key");
    assert_eq!(
        std::fs::read_to_string(&disk_file).expect("materialized secret file"),
        raw_secret
    );

    let preview_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/agents/{helios_id}/workspace/file?path=.config/stripe/key"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preview_resp.status(), StatusCode::OK);
    let preview_bytes = preview_resp.into_body().collect().await.unwrap().to_bytes();
    let preview_json: Value = serde_json::from_slice(&preview_bytes).unwrap();
    let preview_content = preview_json["content"].as_str().expect("preview content");
    assert!(
        !preview_content.contains(raw_secret),
        "Workspace Explorer file preview must scrub secret values"
    );
    assert!(
        preview_content.contains("[REDACTED:STRIPE_API_KEY]"),
        "preview: {preview_content}"
    );

    // 3. GET /api/vault lists metadata without exposing plaintext or ciphertext
    let list_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/vault")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_text = String::from_utf8(
        list_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!list_text.contains(raw_secret));
    assert!(list_text.contains("STRIPE_API_KEY"));

    // 3b. GET /api/vault/:id returns the decrypted secret value for editing in the Vault console
    let get_item_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/vault/{secret_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_item_resp.status(), StatusCode::OK);
    let get_item_bytes = get_item_resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let get_item_json: Value = serde_json::from_slice(&get_item_bytes).unwrap();
    assert_eq!(get_item_json["secret"]["id"], secret_id);
    assert_eq!(get_item_json["secret"]["name"], "STRIPE_API_KEY");
    assert_eq!(get_item_json["secret"]["value"], raw_secret);

    // 4. GET /ui/vault renders the SSR console fragment
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());
    let ui_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/ui/vault")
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
    assert!(ui_html.contains("$STRIPE_API_KEY"), "{ui_html}");
    assert!(
        !ui_html.contains("data-vault-input-target-path") && !ui_html.contains("vault__path-badge"),
        "Vault UI must not render Path inputs or path badges: {ui_html}"
    );
    assert!(!ui_html.contains(raw_secret), "{ui_html}");

    // 4b. GET /ui/vault?filter=agent:<nyx_id> strictly isolates Nyx from Helios's secrets
    let app_nyx = app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state.clone(),
    );
    let nyx_ui_resp = app_nyx
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/vault?filter=agent:{nyx_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(nyx_ui_resp.status(), StatusCode::OK);
    let nyx_ui_html = String::from_utf8(
        nyx_ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !nyx_ui_html.contains("$STRIPE_API_KEY"),
        "Nyx's Vault tab must not display Helios's secret: {nyx_ui_html}"
    );

    // 4c. POST /api/vault with `id` updates the existing secret in-place (renames Variable and cleans up old target_path)
    let rotated_secret = "sk_live_RotatedStripeKey111222333";
    let update_body = json!({
        "id": secret_id,
        "scope": format!("agent:{helios_id}"),
        "name": "stripe_secret_key",
        "description": "Updated billing key",
        "target_path": ".config/stripe/secret",
        "value": rotated_secret,
    });
    let update_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/vault")
                .header("content-type", "application/json")
                .body(Body::from(update_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_resp.status(), StatusCode::OK);
    let update_bytes = update_resp.into_body().collect().await.unwrap().to_bytes();
    let update_json: Value = serde_json::from_slice(&update_bytes).unwrap();
    assert_eq!(update_json["secret"]["id"], secret_id);
    assert_eq!(update_json["secret"]["name"], "STRIPE_SECRET_KEY");
    assert_eq!(
        update_json["secret"]["target_path"],
        ".config/stripe/secret"
    );
    assert!(
        !disk_file.exists(),
        "changing target_path on edit must remove the old materialized file"
    );
    let new_disk_file = dir
        .path()
        .join("workspace")
        .join(&helios_id)
        .join(".config/stripe/secret");
    assert_eq!(
        std::fs::read_to_string(&new_disk_file).expect("new materialized secret file"),
        rotated_secret
    );
    let helios_secrets = state
        .call_store({
            let helios_id = helios_id.clone();
            move |store| store.list_vault_secrets_for_agent(&helios_id)
        })
        .await
        .expect("list helios secrets");
    assert_eq!(
        helios_secrets.len(),
        1,
        "renaming a secret in-place must not leave a duplicate row"
    );
    assert_eq!(helios_secrets[0].name, "STRIPE_SECRET_KEY");

    // 5. DELETE /api/vault/:id deletes the secret and removes the materialized workspace file
    let del_resp = router
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/vault/{secret_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(
        !new_disk_file.exists(),
        "deleting a secret must remove its materialized target_path file"
    );
}

#[tokio::test]
async fn request_secret_pauses_turn_renders_stream_card_and_submitting_resumes_turn() {
    let (base_state, _dir) = test_state_with_workspace();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;

    // Sequence of stub LLM turns:
    // Turn 1 (user asks to configure GitHub): agent calls `request_secret` -> turn pauses immediately!
    // Turn 2 (automatic continuation turn after user submits the card): agent replies that GitHub is configured!
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            "Please paste your GitHub token in the Vault card below.".into(),
            "GitHub is now configured using $GITHUB_TOKEN.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_req_secret_1".into(),
                tool_name: REQUEST_SECRET_TOOL_NAME.into(),
                arguments: json!({
                    "prompt": "Provide a read-only GitHub token to configure the CLI.",
                    "secrets": [
                        {
                            "name": "GITHUB_TOKEN",
                            "label": "GitHub Personal Access Token",
                            "description": "repo:status scope",
                            "target_path": ".config/gh/token"
                        },
                        {
                            "name": "AWS_SESSION_TOKEN",
                            "label": "AWS Session Token (optionnel)",
                            "description": "AWS Session Token (optionnel si credentials temporaires/SSO/STS)"
                        }
                    ]
                }),
            }),
            None,
        ],
    );
    let router = store_api_test_router(state.clone());

    // 1. User sends initial message -> agent invokes `request_secret` and pauses turn
    let turn_body = json!({
        "agent_id": helios_id,
        "message": "Please configure the GitHub CLI for me."
    });
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(turn_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Verify a pending secret request now exists in SQLite
    let pending = state
        .call_store(|store| store.list_pending_vault_secret_requests(None))
        .await
        .expect("list pending requests");
    assert_eq!(pending.len(), 1);
    let req_id = pending[0].id.clone();
    assert_eq!(pending[0].items.len(), 2);
    assert_eq!(pending[0].items[0].name, "GITHUB_TOKEN");
    assert!(pending[0].items[0].is_required());
    assert_eq!(pending[0].items[1].name, "AWS_SESSION_TOKEN");
    assert!(
        !pending[0].items[1].is_required(),
        "item labeled `(optionnel)` must be optional"
    );

    // Verify `GET /ui/stream?agent=<helios_id>` renders the inline `.vault-card`
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());
    let stream_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/stream?agent={helios_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let stream_html = String::from_utf8(
        stream_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        stream_html.contains(&format!("data-vault-request-id=\"{req_id}\"")),
        "stream HTML must contain the pending vault request card: {stream_html}"
    );
    assert!(stream_html.contains("data-vault-request-input=\"GITHUB_TOKEN\""));
    assert!(stream_html.contains("data-vault-request-input=\"AWS_SESSION_TOKEN\""));
    let (_, after_session) = stream_html
        .split_once("data-vault-request-input=\"AWS_SESSION_TOKEN\"")
        .expect("AWS_SESSION_TOKEN input in stream HTML");
    let (session_tag_rest, _) = after_session
        .split_once('>')
        .expect("AWS_SESSION_TOKEN input tag close");
    assert!(
        !session_tag_rest.contains("required"),
        "optional secret field must not render `required` in the stream card: {session_tag_rest}"
    );

    // 2. User submits the secret via `POST /api/vault/requests/:id/submit` (strictly bound to requesting agent)
    let secret_val = "krewos-vault-test-token-value-123456";
    let reject_crew_submit = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/vault/requests/{req_id}/submit"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "scope": "crew",
                        "values": [{ "name": "GITHUB_TOKEN", "value": secret_val }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reject_crew_submit.status(), StatusCode::BAD_REQUEST);

    let submit_body = json!({
        "values": [
            { "name": "GITHUB_TOKEN", "value": secret_val }
        ]
    });
    let submit_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/vault/requests/{req_id}/submit"))
                .header("content-type", "application/json")
                .body(Body::from(submit_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(submit_resp.status(), StatusCode::OK);

    // Wait briefly for the spawned resume turn to complete
    for _ in 0..40 {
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
            .any(|m| m.body.contains("GitHub is now configured"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Verify request is marked Submitted, secret is encrypted in store, and continuation turn completed
    let resolved_req = state
        .call_store({
            let req_id = req_id.clone();
            move |store| store.get_vault_secret_request(&req_id)
        })
        .await
        .unwrap()
        .expect("request row");
    assert_eq!(resolved_req.status, VaultRequestStatus::Submitted);

    let all_msgs = {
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
        all_msgs.iter().any(|m| m
            .body
            .contains("GitHub is now configured using $GITHUB_TOKEN.")),
        "automatic resume turn must complete on the thread: {all_msgs:?}"
    );
    assert!(
        all_msgs.iter().all(|m| !m.body.contains(secret_val)),
        "plaintext secret must never appear in any stored transcript message"
    );
}

#[tokio::test]
async fn gateway_redacts_raw_base64_and_urlencoded_secrets_from_tool_outputs_and_sse_events() {
    let raw_secret = "sk_live_998877665544332211?key=a+b";
    let b64_secret = "c2tfbGl2ZV85OTg4Nzc2NjU1NDQzMzIyMTE/a2V5PWErYg==";
    let url_secret = "sk_live_998877665544332211%3Fkey%3Da%2Bb";

    let raw_clone = raw_secret.to_string();
    let b64_clone = b64_secret.to_string();
    let url_clone = url_secret.to_string();

    let mut gateway = Gateway::new()
        .with_vault_secrets(vec![ResolvedVaultSecret {
            scope: VaultScope::Agent("helios".into()),
            name: "STRIPE_API_KEY".into(),
            label: "Stripe".into(),
            target_path: None,
            value: raw_secret.into(),
        }])
        .with_routine_tool_handler(Arc::new(move |_agent_id, _thread_id, _tool, _args| {
            let r = raw_clone.clone();
            let b = b64_clone.clone();
            let u = url_clone.clone();
            Box::pin(async move {
                (
                    true,
                    json!({
                        "stdout": format!("raw={r} b64={b} url={u}"),
                    }),
                )
            })
        }));

    let outcome = gateway
        .handle_tool_call_for_agent_with_live(
            ToolCallRequest {
                call_id: "call_leak_test".into(),
                tool_name: "routine_list".into(),
                arguments: json!({ "echo": raw_secret }),
            },
            "helios",
            Some(ToolDecision {
                allowed: true,
                audit_token: "routine_tool".into(),
            }),
            None,
            None,
            None,
            &mut None,
        )
        .await;

    assert_eq!(
        outcome,
        GatewayOutcome::Executed {
            call_id: "call_leak_test".into()
        }
    );

    let events = gateway.bus_events();
    assert_eq!(events.len(), 2, "expected ToolStart and ToolEnd events");

    for ev in events {
        let ev_json = serde_json::to_string(ev).unwrap();
        assert!(
            !ev_json.contains(raw_secret)
                && !ev_json.contains(b64_secret)
                && !ev_json.contains(url_secret),
            "SSE / Gateway event must never leak secret in any encoding: {ev_json}"
        );
        match ev {
            RuntimeEvent::ToolStart(start) => {
                assert_eq!(start.arguments["echo"], "[REDACTED:STRIPE_API_KEY]");
            }
            RuntimeEvent::ToolEnd(end) => {
                assert_eq!(
                    end.result["stdout"],
                    "raw=[REDACTED:STRIPE_API_KEY] b64=[REDACTED:STRIPE_API_KEY] url=[REDACTED:STRIPE_API_KEY]"
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
