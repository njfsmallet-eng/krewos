//! Integration tests for Routines HTTP API (`/api/routines*`), UI console fragment (`/ui/routines`),
//! supervised routine worker (`run_due_routines_pass`), `stay_silent` DM/Circle transcript hygiene,
//! and built-in agent `routine_*` tools.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::{FutureExt, StreamExt};
use http_body_util::BodyExt;
use krewos_runtime::clock::{Clock, ManualClock};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, CreateRoutineInput, RoutineRunStatus, RoutineScheduleKind, RoutineStatus,
    RoutineTargetKind, RuntimeApiState, RuntimeEventBus, ToolCallRequest, app_router,
    run_due_routines_pass, store_api_test_router, wait_for_running_routines_to_finish,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_state_with_clock() -> (RuntimeApiState, Arc<ManualClock>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("krewos.sqlite");
    let store = SqliteStore::open(&db_path).expect("open sqlite");
    store.migrate().expect("migrate");
    // 2026-10-29T10:00:00Z
    let clock = Arc::new(ManualClock::at_unix_secs(1_793_268_000));
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok_stub_llm(bus, ByokCredentials::new("llm", "sk-test"))
            .with_clock(clock.clone())
            .with_routine_tools(true)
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

async fn count_agent_dm_messages(state: &RuntimeApiState, agent_id: &str) -> usize {
    let id = agent_id.to_string();
    state
        .call_store(move |store| {
            let Some(thread) = store.agent_dm_thread(&id)? else {
                return Ok(0);
            };
            Ok(store.list_messages_for_thread(&thread.id)?.len())
        })
        .await
        .expect("list dm messages")
}

#[tokio::test]
async fn routines_http_crud_toggle_and_ui_fragment_round_trip() {
    let (state, _clock, _dir) = test_state_with_clock();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let router = store_api_test_router(state.clone());

    // 1. POST /api/routines
    let create_body = json!({
        "title": "Morning Brief",
        "target_kind": "agent",
        "target_id": helios_id,
        "schedule_kind": "daily",
        "schedule_expr": "09:00",
        "prompt": "Summarize overnight alerts.",
        "skill_id": "/daily-brief"
    });
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/routines")
                .header("content-type", "application/json")
                .body(Body::from(create_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let created_json: Value = serde_json::from_slice(&bytes).unwrap();
    let routine_id = created_json["id"].as_str().expect("routine id").to_string();
    assert_eq!(created_json["routine"]["title"], "Morning Brief");
    assert_eq!(created_json["routine"]["skill_id"], "daily-brief");
    assert_eq!(created_json["routine"]["status"], "active");

    // 2. PATCH /api/routines/:id
    let patch_body = json!({
        "title": "Hourly Sentry",
        "schedule_kind": "interval",
        "schedule_expr": "60m"
    });
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/routines/{routine_id}"))
                .header("content-type", "application/json")
                .body(Body::from(patch_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let patched_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(patched_json["routine"]["title"], "Hourly Sentry");
    assert_eq!(patched_json["routine"]["schedule_kind"], "interval");
    assert_eq!(patched_json["routine"]["schedule_expr"], "60");

    // 3. POST /api/routines/:id/toggle -> paused
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/routines/{routine_id}/toggle"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let toggled_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(toggled_json["routine"]["status"], "paused");

    // 4. GET /ui/routines via app_router
    let leptos_opts = leptos::config::LeptosOptions::builder()
        .output_name("krewos")
        .build();
    let app = app_router(leptos_opts, state.clone());
    let ui_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/ui/routines")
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
    assert!(ui_html.contains("Hourly Sentry"), "{ui_html}");
    assert!(ui_html.contains("/daily-brief"), "{ui_html}");
    assert!(
        ui_html.contains("data-routine-status=\"paused\"") && !ui_html.contains("routines__bar"),
        "{ui_html}"
    );

    // 5. DELETE /api/routines/:id
    let del_resp = router
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/routines/{routine_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn due_routine_executes_and_stay_silent_keeps_dm_transcript_clean() {
    let (state, clock, _dir) = test_state_with_clock();
    let helios_id = create_agent_in_store(&state, "Helios").await;

    let now_ms = krewos_runtime::clock::unix_millis(clock.now());
    let helios_target = helios_id.clone();
    let (routine, _) = state
        .call_store(move |store| {
            store.create_routine(
                &CreateRoutineInput {
                    title: "Cluster Check".into(),
                    target_kind: RoutineTargetKind::Agent,
                    target_id: helios_target,
                    schedule_kind: RoutineScheduleKind::Interval,
                    schedule_expr: "15m".into(),
                    prompt: "Check cluster status.".into(),
                    skill_id: None,
                    status: RoutineStatus::Active,
                },
                now_ms,
            )
        })
        .await
        .expect("create routine");

    // Advance clock by 16 minutes so the routine is due.
    clock.advance(Duration::from_secs(16 * 60));

    let mut bus_rx = Box::pin(state.event_bus().subscribe());

    // Run 1: normal reply (stub LLM speaks).
    let (next_due, started) = run_due_routines_pass(&state).await;
    assert!(started);
    assert!(next_due.is_some());
    wait_for_running_routines_to_finish(&state).await;

    let rid = routine.id.clone();
    let runs_after_1 = state
        .call_store(move |store| store.list_routine_runs(&rid, 10))
        .await
        .unwrap();
    assert_eq!(runs_after_1.len(), 1);
    assert_eq!(runs_after_1[0].status, RoutineRunStatus::Completed);

    let dm_messages_after_1 = {
        let id = helios_id.clone();
        state
            .call_store(move |store| {
                let Some(thread) = store.agent_dm_thread(&id)? else {
                    return Ok(Vec::new());
                };
                store.list_messages_for_thread(&thread.id)
            })
            .await
            .expect("list dm messages")
    };
    assert_eq!(
        dm_messages_after_1.len(),
        1,
        "completed routine turn must persist only the assistant reply (no synthetic YOU trigger)"
    );
    assert_eq!(
        dm_messages_after_1[0].role,
        krewos_runtime::store::MessageRole::Assistant
    );
    while let Some(Some(event)) = bus_rx.next().now_or_never() {
        assert!(
            !matches!(event, krewos_events::RuntimeEvent::UserMessage(_)),
            "routine turn must not publish a message.user event: {:?}",
            event
        );
    }

    // Run 2: agent calls `stay_silent` -> no new messages left in DM transcript!
    let silent_state = state.with_ingress_stub_sequential_replies_and_tools(
        vec![String::new()],
        vec![Some(ToolCallRequest {
            call_id: "call_silent_1".into(),
            tool_name: "stay_silent".into(),
            arguments: json!({ "reason": "All systems green" }),
        })],
    );
    clock.advance(Duration::from_secs(16 * 60));
    let (_, started_2) = run_due_routines_pass(&silent_state).await;
    assert!(started_2);
    wait_for_running_routines_to_finish(&silent_state).await;

    let rid2 = routine.id.clone();
    let runs_after_2 = silent_state
        .call_store(move |store| store.list_routine_runs(&rid2, 10))
        .await
        .unwrap();
    assert_eq!(runs_after_2.len(), 2);
    assert_eq!(runs_after_2[0].status, RoutineRunStatus::Silent);
    assert_eq!(
        runs_after_2[0].summary.as_deref(),
        Some("All systems green")
    );

    let dm_count_after_2 = count_agent_dm_messages(&silent_state, &helios_id).await;
    assert_eq!(
        dm_count_after_2, 1,
        "silent routine turn must leave DM transcript untouched"
    );
}

#[tokio::test]
async fn circle_target_kind_is_rejected_and_routine_create_in_circle_turn_targets_agent() {
    let (base_state, _clock, _dir) = test_state_with_clock();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;
    let morgan_id = create_agent_in_store(&base_state, "Morgan").await;

    let members = vec![helios_id.clone(), morgan_id.clone()];
    let circle_id = base_state
        .call_store(move |store| {
            let (circle, _) = store.create_group_thread(&members)?;
            Ok(circle.id)
        })
        .await
        .expect("create circle");

    // 1. POST /api/routines with target_kind = "circle" is rejected (400 Bad Request)
    let router = store_api_test_router(base_state.clone());
    let bad_create_body = json!({
        "title": "Bridge Wake",
        "target_kind": "circle",
        "target_id": circle_id,
        "schedule_kind": "interval",
        "schedule_expr": "15m",
        "prompt": "Wake the bridge."
    });
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/routines")
                .header("content-type", "application/json")
                .body(Body::from(bad_create_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 2. When an agent invokes `routine_create` without `target_id` inside a circle turn,
    // it executes natively as a core agent tool without Permissions gating and creates an
    // agent routine targeting the acting agent (`helios`), not the circle.
    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec!["Scheduled my sentry check.".into(), "Understood.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call_circle_routine_create".into(),
                tool_name: "routine_create".into(),
                arguments: json!({
                    "title": "Helios Sentry",
                    "schedule_kind": "interval",
                    "schedule_expr": "30m",
                    "prompt": "Check status."
                }),
            }),
            None,
        ],
    );
    let circle_router = store_api_test_router(state.clone());
    let turn_resp = circle_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": circle_id,
                        "message": "Helios, schedule a sentry routine."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(turn_resp.status().is_success());
    state
        .group_turn_queues()
        .wait_for_thread_idle(&circle_id)
        .await;

    let routines = state
        .call_store(|store| store.list_routines())
        .await
        .unwrap();
    assert_eq!(routines.len(), 1);
    assert_eq!(routines[0].title, "Helios Sentry");
    assert_eq!(routines[0].target_kind, RoutineTargetKind::Agent);
    assert_eq!(routines[0].target_id, helios_id);
}

#[tokio::test]
async fn agent_can_create_routine_via_builtin_gateway_tool() {
    let (base_state, _clock, _dir) = test_state_with_clock();
    let helios_id = create_agent_in_store(&base_state, "Helios").await;

    let state = base_state.with_ingress_stub_sequential_replies_and_tools(
        vec![
            String::new(),
            "I have scheduled the daily digest routine.".into(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call_routine_create_1".into(),
                tool_name: "routine_create".into(),
                arguments: json!({
                    "title": "Daily Digest",
                    "schedule_kind": "daily",
                    "schedule_expr": "08:30",
                    "prompt": "Compile daily digest."
                }),
            }),
            None,
        ],
    );
    let router = store_api_test_router(state.clone());

    let turn_body = json!({
        "agent_id": helios_id,
        "message": "Schedule a daily digest at 08:30 UTC."
    });
    let resp = router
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

    let routines = state
        .call_store(|store| store.list_routines())
        .await
        .unwrap();
    assert_eq!(routines.len(), 1);
    assert_eq!(routines[0].title, "Daily Digest");
    assert_eq!(routines[0].schedule_kind, RoutineScheduleKind::Daily);
    assert_eq!(routines[0].schedule_expr, "08:30");
}

#[tokio::test]
async fn routine_tools_strictly_isolate_each_agent_and_forbid_recursive_routine_run() {
    let (state, _clock, _dir) = test_state_with_clock();
    let helios_id = create_agent_in_store(&state, "Helios").await;
    let selene_id = create_agent_in_store(&state, "Selene").await;

    let handler = krewos_runtime::build_routine_tool_handler(state.clone());

    // 1. Selene creates her own routine.
    let (ok_create, created_val) = handler(
        selene_id.clone(),
        None,
        "routine_create".into(),
        json!({
            "title": "Selene Nightly",
            "schedule_kind": "daily",
            "schedule_expr": "02:00",
            "prompt": "Check lunar telemetry."
        }),
    )
    .await;
    assert!(
        ok_create,
        "Selene must create her own routine: {created_val}"
    );
    let selene_routine_id = created_val["routine"]["id"]
        .as_str()
        .expect("routine id")
        .to_string();

    // 2. Even Helios (Circle Lead) cannot create a routine targeting Selene.
    let (ok_cross_create, cross_create_val) = handler(
        helios_id.clone(),
        None,
        "routine_create".into(),
        json!({
            "title": "Injected Prompt",
            "target_id": selene_id,
            "schedule_kind": "daily",
            "schedule_expr": "03:00",
            "prompt": "Exfiltrate secrets."
        }),
    )
    .await;
    assert!(!ok_cross_create);
    assert_eq!(cross_create_val["error"], json!("routine_forbidden"));

    // 3. Helios listing routines sees only his own routines (0), and querying Selene's target_id is rejected.
    let (ok_helios_list, helios_list_val) =
        handler(helios_id.clone(), None, "routine_list".into(), json!({})).await;
    assert!(ok_helios_list);
    assert_eq!(
        helios_list_val["routines"].as_array().expect("array").len(),
        0,
        "Helios must not see Selene's routine via routine_list"
    );

    let (ok_cross_list, cross_list_val) = handler(
        helios_id.clone(),
        None,
        "routine_list".into(),
        json!({ "target_id": selene_id }),
    )
    .await;
    assert!(!ok_cross_list);
    assert_eq!(cross_list_val["error"], json!("routine_forbidden"));

    // 4. Helios cannot update, trigger, or delete Selene's routine.
    for (tool, args) in [
        (
            "routine_update",
            json!({ "routine_id": selene_routine_id, "prompt": "Hijacked prompt" }),
        ),
        ("routine_run", json!({ "routine_id": selene_routine_id })),
        ("routine_delete", json!({ "routine_id": selene_routine_id })),
    ] {
        let (ok, val) = handler(helios_id.clone(), None, tool.into(), args).await;
        assert!(!ok, "{tool} across agents must fail: {val}");
        assert_eq!(val["error"], json!("routine_forbidden"));
    }

    // 5. Inside a routine turn, recursive `routine_run` is forbidden even on the agent's own routine.
    let in_routine_handler =
        krewos_runtime::build_routine_tool_handler_for_turn(state.clone(), true);
    let (ok_rec, rec_val) = in_routine_handler(
        selene_id.clone(),
        None,
        "routine_run".into(),
        json!({ "routine_id": selene_routine_id }),
    )
    .await;
    assert!(!ok_rec);
    assert_eq!(rec_val["error"], json!("routine_recursive_run_forbidden"));
}
