//! Dreams run only while the agent is idle: a turn in flight, a detached execution scope (e.g. an
//! operator-approved tool running after its turn parked), or a pending tool approval defers the
//! dream (no presence event), and the dream runs once the agent is idle again.

use std::fs;
use std::path::PathBuf;

use futures::{FutureExt, StreamExt};
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::permissions::{
    NewToolApprovalRequest, PermissionVector, RiskTier, ToolApprovalStatus,
};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, dream_worker_drain_once_blocking,
    enqueue_dream_for_agent, scoped_data_dir_env_for_test, spawn_dream_worker,
};

const TEST_BYOK_SECRET: &str = "krewos-dream-idle-byok-not-real";

fn temp_dir(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-dream-idle-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    dir
}

fn dirty_state(dir: &std::path::Path) -> (RuntimeApiState, String, String) {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Sleeper").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    store
        .append_turn_messages_for_agent(&agent.id, &thread.id, "remember-v1", "ok")
        .expect("dm turn");
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store);
    (state, agent.id, thread.id)
}

/// Events published so far (the dream runs synchronously, so they are already buffered).
fn drain_states(
    sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
) -> Vec<AgentState> {
    let mut states = Vec::new();
    while let Some(Some(event)) = sub.as_mut().next().now_or_never() {
        if let RuntimeEvent::AgentStatus(status) = event {
            states.push(status.state);
        }
    }
    states
}

#[tokio::test]
async fn dream_waits_for_the_turn_in_flight_then_runs() {
    let dir = temp_dir("deferred");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, _thread_id) = dirty_state(&dir);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let turn = state.agent_activity().begin_turn([agent_id.as_str()]);
    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream presence while a turn is in flight"
    );

    drop(turn);
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert_eq!(
        drain_states(&mut sub),
        vec![AgentState::Dreaming, AgentState::Idle],
        "deferred dream stayed queued and ran once idle"
    );
}

#[tokio::test]
async fn other_agents_dream_while_one_agent_is_busy() {
    let dir = temp_dir("other");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, _thread_id) = dirty_state(&dir);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let _turn = state.agent_activity().begin_turn(["someone-else"]);
    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert_eq!(
        drain_states(&mut sub),
        vec![AgentState::Dreaming, AgentState::Idle]
    );
}

#[tokio::test]
async fn dream_waits_for_a_detached_execution_scope_then_runs() {
    let dir = temp_dir("exec-scope");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, thread_id) = dirty_state(&dir);
    let mut sub = Box::pin(state.event_bus().subscribe());

    // An approved tool runs in its own execution scope after the parked turn already ended.
    let exec = state
        .event_bus()
        .begin_execution(&agent_id, Some(thread_id.as_str()));
    assert!(
        state.agent_activity().has_turn_in_flight(&agent_id),
        "a live execution scope marks the agent busy"
    );
    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream presence while an execution scope is alive"
    );

    drop(exec);
    assert!(!state.agent_activity().has_turn_in_flight(&agent_id));
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert_eq!(
        drain_states(&mut sub),
        vec![AgentState::Dreaming, AgentState::Idle],
        "deferred dream ran once the execution scope dropped"
    );
}

#[tokio::test]
async fn dream_waits_for_a_pending_tool_approval_then_runs() {
    let dir = temp_dir("pending-approval");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, thread_id) = dirty_state(&dir);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let request = NewToolApprovalRequest {
        thread_id: thread_id.clone(),
        turn_id: Some("turn-1".into()),
        routine_id: None,
        routine_title: None,
        call_id: "call-1".into(),
        audit_seq: None,
        agent_id: agent_id.clone(),
        origin_agent_id: None,
        tool_name: "shell_exec".into(),
        vector: PermissionVector::Shell,
        risk_tier: RiskTier::Tier2ExternalWrite,
        rule_id: "default.ask".into(),
        reason: "Requires approval by default".into(),
        suggested_matcher: None,
        arguments_json: r#"{"command":"sleep 60"}"#.into(),
        checkpoint_json: r#"{"version":1}"#.into(),
    };
    let approval_id = state
        .call_store(move |store| {
            store
                .create_tool_approval_request_with_outbox(&request, 1_000)
                .map(|(row, _)| row.id)
        })
        .await
        .expect("create approval");

    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream while a tool approval is pending"
    );
    // The blocked job must not count as due, or the worker would spin on it.
    let pending = state
        .call_store(|store| store.list_pending_dream_jobs())
        .await
        .expect("list pending");
    assert!(
        pending.iter().all(|row| row.agent.as_str() != agent_id),
        "a job blocked by a pending approval is not schedulable: {pending:?}"
    );

    state
        .call_store(move |store| {
            store.resolve_tool_approval_request_with_outbox(
                &approval_id,
                ToolApprovalStatus::Rejected,
                None,
                None,
                2_000,
            )
        })
        .await
        .expect("resolve approval");
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert_eq!(
        drain_states(&mut sub),
        vec![AgentState::Dreaming, AgentState::Idle],
        "deferred dream ran once the approval was resolved"
    );
}

#[tokio::test]
async fn spawned_dream_worker_wakes_and_dreams_after_execution_scope_drops() {
    use krewos_runtime::clock::{Clock, ManualClock};
    let dir = temp_dir("spawned-exec");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = std::sync::Arc::new(ManualClock::at_unix_secs(2_100_000_000));
    let (base_state, agent_id, thread_id) = dirty_state(&dir);
    let state = base_state.with_clock(std::sync::Arc::clone(&clock) as std::sync::Arc<dyn Clock>);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let worker = spawn_dream_worker(state.clone());

    let exec = state
        .event_bus()
        .begin_execution(&agent_id, Some(thread_id.as_str()));
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(std::time::Duration::from_secs(31));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream while execution scope is held"
    );

    drop(exec);

    let mut saw_dreaming = false;
    let mut saw_idle = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(100), sub.next()).await
            && let RuntimeEvent::AgentStatus(status) = event
            && status.agent_id.as_deref() == Some(agent_id.as_str())
        {
            if status.state == AgentState::Dreaming {
                saw_dreaming = true;
            } else if status.state == AgentState::Idle && saw_dreaming {
                saw_idle = true;
                break;
            }
        }
    }
    worker.abort();
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert!(
        saw_dreaming && saw_idle,
        "dream worker must wake and run after exec drops"
    );
}

#[tokio::test]
async fn spawned_dream_worker_is_not_starved_by_co_running_routine_worker() {
    use krewos_runtime::clock::{Clock, ManualClock};
    use krewos_runtime::spawn_routine_worker;

    let dir = temp_dir("co-running-routine-worker");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = std::sync::Arc::new(ManualClock::at_unix_secs(2_100_000_000));
    let (base_state, agent_id, thread_id) = dirty_state(&dir);
    let state = base_state.with_clock(std::sync::Arc::clone(&clock) as std::sync::Arc<dyn Clock>);
    let mut sub = Box::pin(state.event_bus().subscribe());

    // Mirror production `main.rs`: both workers share `state.agent_activity()`.
    let routine_worker = spawn_routine_worker(state.clone());
    let dream_worker = spawn_dream_worker(state.clone());
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;

    // Hold an execution scope (like `turn-850` / `appr-850`) while enqueuing the dream:
    // `enqueue_dream_for_agent` wakes `DreamWorker`, which sees `has_turn_in_flight == true`,
    // sleeps for `IDLE_RECHECK` (3600s), and parks behind `RoutineWorker`.
    let exec = state
        .event_bus()
        .begin_execution(&agent_id, Some(thread_id.as_str()));
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(std::time::Duration::from_secs(31));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream while execution scope is held"
    );

    // Dropping `exec` transitions the agent to idle; BOTH workers must observe the transition
    // (`RoutineWorker` must never steal `DreamWorker`'s wakeup).
    drop(exec);

    let mut saw_dreaming = false;
    let mut saw_idle = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(100), sub.next()).await
            && let RuntimeEvent::AgentStatus(status) = event
            && status.agent_id.as_deref() == Some(agent_id.as_str())
        {
            if status.state == AgentState::Dreaming {
                saw_dreaming = true;
            } else if status.state == AgentState::Idle && saw_dreaming {
                saw_idle = true;
                break;
            }
        }
    }
    dream_worker.abort();
    routine_worker.abort();
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert!(
        saw_dreaming && saw_idle,
        "dream worker was starved when co-running with routine worker"
    );
}

#[tokio::test]
async fn dream_waits_for_a_pending_vault_secret_request_then_runs() {
    use krewos_runtime::vault::{VaultRequestItemSpec, VaultRequestStatus};

    let dir = temp_dir("pending-vault");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, thread_id) = dirty_state(&dir);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let items = vec![VaultRequestItemSpec {
        name: "API_TOKEN".into(),
        label: "API Token".into(),
        description: None,
        target_path: None,
        required: true,
    }];
    let req_agent = agent_id.clone();
    let req_thread = thread_id.clone();
    let vault_req_id = state
        .call_store(move |store| {
            store
                .create_vault_secret_request(
                    &req_thread,
                    Some("turn-1"),
                    "call-vault-1",
                    &req_agent,
                    Some("Provide token"),
                    &items,
                )
                .map(|(row, _)| row.id)
        })
        .await
        .expect("create vault request");

    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream while a vault secret request is pending"
    );
    let pending = state
        .call_store(|store| store.list_pending_dream_jobs())
        .await
        .expect("list pending");
    assert!(
        pending.iter().all(|row| row.agent.as_str() != agent_id),
        "a job blocked by a pending vault request must not be schedulable: {pending:?}"
    );

    state
        .call_store(move |store| {
            store.resolve_vault_secret_request(&vault_req_id, VaultRequestStatus::Declined)
        })
        .await
        .expect("resolve vault request");
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert_eq!(
        drain_states(&mut sub),
        vec![AgentState::Dreaming, AgentState::Idle],
        "deferred dream ran once the vault request was resolved"
    );
}

#[tokio::test]
async fn stopping_parked_interactive_cards_cancels_vault_supersedes_approval_and_wakes_dream_worker()
 {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use krewos_runtime::clock::{Clock, ManualClock};
    use krewos_runtime::vault::{VaultRequestItemSpec, VaultRequestStatus};
    use krewos_runtime::{spawn_routine_worker, store_api_test_router};
    use serde_json::json;
    use tower::ServiceExt;

    let dir = temp_dir("stop-parked-cards");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = std::sync::Arc::new(ManualClock::at_unix_secs(2_100_000_000));
    let (base_state, agent_id, thread_id) = dirty_state(&dir);
    let state = base_state.with_clock(std::sync::Arc::clone(&clock) as std::sync::Arc<dyn Clock>);
    let mut sub = Box::pin(state.event_bus().subscribe());

    let appr_req = NewToolApprovalRequest {
        thread_id: thread_id.clone(),
        turn_id: Some("turn-1".into()),
        routine_id: None,
        routine_title: None,
        call_id: "call-stop-1".into(),
        audit_seq: None,
        agent_id: agent_id.clone(),
        origin_agent_id: None,
        tool_name: "shell_exec".into(),
        vector: PermissionVector::Shell,
        risk_tier: RiskTier::Tier2ExternalWrite,
        rule_id: "default.ask".into(),
        reason: "Requires approval by default".into(),
        suggested_matcher: None,
        arguments_json: r#"{"command":"echo hi"}"#.into(),
        checkpoint_json: r#"{"version":1}"#.into(),
    };
    let vault_items = vec![VaultRequestItemSpec {
        name: "SECRET_KEY".into(),
        label: "Secret Key".into(),
        description: None,
        target_path: None,
        required: true,
    }];
    let setup_agent = agent_id.clone();
    let setup_thread = thread_id.clone();
    let (approval_id, vault_req_id) = state
        .call_store(move |store| {
            let (appr, _) = store.create_tool_approval_request_with_outbox(&appr_req, 1_000)?;
            let (vreq, _) = store.create_vault_secret_request(
                &setup_thread,
                Some("turn-1"),
                "call-vault-stop-1",
                &setup_agent,
                None,
                &vault_items,
            )?;
            Ok((appr.id, vreq.id))
        })
        .await
        .expect("create interactive cards");

    let routine_worker = spawn_routine_worker(state.clone());
    let dream_worker = spawn_dream_worker(state.clone());
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(std::time::Duration::from_secs(31));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(
        drain_states(&mut sub).is_empty(),
        "no dream while approval and vault cards are pending"
    );

    let router = store_api_test_router(state.clone());
    let stop_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns/stop")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "thread_id": thread_id }).to_string()))
                .expect("request"),
        )
        .await
        .expect("stop response");
    assert_eq!(stop_resp.status(), StatusCode::OK);

    let (appr_status, vault_status) = state
        .call_store(move |store| {
            let appr = store.get_tool_approval_request(&approval_id)?;
            let vreq = store
                .get_vault_secret_request(&vault_req_id)?
                .expect("vault req exists");
            Ok((appr.status, vreq.status))
        })
        .await
        .expect("inspect resolved cards");
    assert_eq!(appr_status, ToolApprovalStatus::Superseded);
    assert_eq!(vault_status, VaultRequestStatus::Cancelled);

    let mut saw_dreaming = false;
    let mut saw_idle = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(100), sub.next()).await
            && let RuntimeEvent::AgentStatus(status) = event
            && status.agent_id.as_deref() == Some(agent_id.as_str())
        {
            if status.state == AgentState::Dreaming {
                saw_dreaming = true;
            } else if status.state == AgentState::Idle && saw_dreaming {
                saw_idle = true;
                break;
            }
        }
    }
    dream_worker.abort();
    routine_worker.abort();
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
    assert!(
        saw_dreaming && saw_idle,
        "POST /api/turns/stop on parked interactive cards must wake DreamWorker"
    );
}

#[test]
fn debug_logs_trace_enqueue_and_defer_without_leaking_content() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedBuf {
        type Writer = SharedBuf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    let dir = temp_dir("debug-logs");
    let guard = scoped_data_dir_env_for_test(&dir);
    let (state, agent_id, _thread_id) = dirty_state(&dir);
    let buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("krewos_runtime=debug"))
        .with_writer(SharedBuf(Arc::clone(&buf)))
        .finish();
    let sub_guard = tracing::subscriber::set_default(subscriber);

    let turn = state.agent_activity().begin_turn([agent_id.as_str()]);
    enqueue_dream_for_agent(&state, &agent_id);
    dream_worker_drain_once_blocking(&state);
    drop(turn);
    drop(sub_guard);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);

    let logs = String::from_utf8(buf.lock().expect("lock").clone()).expect("utf8");
    assert!(
        logs.contains("dream.enqueue"),
        "expected dream.enqueue debug event in logs: {logs}"
    );
    assert!(
        logs.contains("dream.defer") && logs.contains("reason=\"agent_busy\""),
        "expected dream.defer with reason=agent_busy in logs: {logs}"
    );
    assert!(
        !logs.contains("remember-v1"),
        "debug logs must never include message or memory text"
    );
}
