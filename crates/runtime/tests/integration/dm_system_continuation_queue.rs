//! Durable DM system continuations (`[Permissions: ...]` / `[Vault: ...]`): queued in SQLite
//! alongside a still-running turn, claimed FIFO once the thread is free, resumed after restart,
//! and interrupted (history kept) by operator Stop.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use krewos_runtime::store::{MessageRole, SqliteStore, TurnStatus};
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router, test_seams,
};
use serde_json::json;
use tower::ServiceExt;

const CONTINUATION: &str =
    "[Permissions: operator approved `shell_exec` with arguments {\"command\":\"true\"}.]";

fn open_store(dir: &tempfile::TempDir) -> SqliteStore {
    let store = SqliteStore::open(dir.path().join("krewos.sqlite")).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn agent_with_dm_thread(store: &SqliteStore, name: &str) -> (String, String) {
    let agent = store.create_agent(name).expect("agent");
    let thread = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("dm thread");
    (agent.id, thread.id)
}

fn turn_status(store: &SqliteStore, turn_id: &str) -> TurnStatus {
    store
        .get_turn(turn_id)
        .expect("get turn")
        .expect("turn exists")
        .status
}

#[test]
fn continuation_queues_beside_a_running_turn_and_is_claimed_only_once_the_thread_is_free() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir);
    let (agent_id, thread_id) = agent_with_dm_thread(&store, "Helios");

    let running = match store
        .accept_dm_turn(krewos_runtime::store::AcceptDmTurnInput {
            turn_id: "turn-parked",
            agent_id: &agent_id,
            thread_id: &thread_id,
            user_body: "Run fast command",
            skill_id: None,
            attachment_ids: &[],
            idempotency_key: None,
            request_hash: None,
            is_system_continuation: false,
        })
        .expect("accept")
    {
        krewos_runtime::store::AcceptDmTurnOutcome::Accepted { turn, .. } => turn,
        other => panic!("unexpected accept outcome: {other:?}"),
    };

    let queued = store
        .enqueue_dm_system_continuation("turn-cont", &agent_id, &thread_id, CONTINUATION)
        .expect("enqueue beside running turn");
    assert_eq!(queued.status, TurnStatus::Queued);
    let msgs = store.list_messages_for_thread(&thread_id).expect("msgs");
    let cont_msg = msgs
        .iter()
        .find(|m| m.id == queued.user_message_id)
        .expect("continuation message persisted");
    assert_eq!(cont_msg.role, MessageRole::System);
    assert_eq!(cont_msg.body, CONTINUATION);

    assert!(
        store
            .claim_next_queued_dm_turn(&thread_id)
            .expect("claim")
            .is_none(),
        "must not claim while another turn is running"
    );

    store
        .complete_turn(&running.id, None, None)
        .expect("complete parked turn");
    assert!(
        store.has_active_turn_on_thread(&thread_id).expect("active"),
        "queued continuation keeps the thread busy for new operator turns"
    );

    let claimed = store
        .claim_next_queued_dm_turn(&thread_id)
        .expect("claim")
        .expect("queued continuation claimed");
    assert_eq!(claimed.id, queued.id);
    assert_eq!(claimed.status, TurnStatus::Running);
    assert_eq!(turn_status(&store, &queued.id), TurnStatus::Running);
    assert!(
        store
            .claim_next_queued_dm_turn(&thread_id)
            .expect("claim")
            .is_none()
    );
}

#[test]
fn queued_dm_continuation_survives_startup_recovery_and_stop_interrupts_it_keeping_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir);
    let (agent_id, thread_id) = agent_with_dm_thread(&store, "Helios");

    let queued = store
        .enqueue_dm_system_continuation("turn-cont", &agent_id, &thread_id, CONTINUATION)
        .expect("enqueue");
    store.recover_interrupted_turns().expect("recover");
    assert_eq!(turn_status(&store, &queued.id), TurnStatus::Queued);
    let listed = store.list_queued_dm_turns().expect("list");
    assert_eq!(
        listed.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec![queued.id.as_str()]
    );

    let interrupted = store
        .interrupt_queued_dm_turns(&thread_id)
        .expect("interrupt");
    assert_eq!(interrupted, 1);
    assert_eq!(turn_status(&store, &queued.id), TurnStatus::Interrupted);
    assert!(!store.has_active_turn_on_thread(&thread_id).expect("active"));
    assert!(
        store
            .list_messages_for_thread(&thread_id)
            .expect("msgs")
            .iter()
            .any(|m| m.role == MessageRole::System && m.body == CONTINUATION),
        "stopped continuation must stay in history so the next turn still sees the tool result"
    );
}

async fn wait_for_turn_status(
    state: &RuntimeApiState,
    turn_id: &str,
    expected: TurnStatus,
) -> bool {
    for _ in 0..200 {
        let id = turn_id.to_string();
        let status = state
            .call_store(move |store| Ok(store.get_turn(&id)?.map(|t| t.status)))
            .await
            .expect("get turn");
        if status == Some(expected) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_dm_continuation_is_resumed_after_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir);
    let (agent_id, thread_id) = agent_with_dm_thread(&store, "Helios");
    let queued = store
        .enqueue_dm_system_continuation("turn-cont", &agent_id, &thread_id, CONTINUATION)
        .expect("enqueue before crash");
    drop(store);

    let reopened = open_store(&dir);
    reopened.recover_interrupted_turns().expect("recover");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        reopened,
    )
    .with_ingress_stub_sequential_replies(vec!["resumed-after-restart".into()]);
    state.resume_queued_turns();

    assert!(
        wait_for_turn_status(&state, &queued.id, TurnStatus::Completed).await,
        "recovered DM continuation must run to completion"
    );
    let tid = thread_id.clone();
    let msgs = state
        .call_store(move |store| store.list_messages_for_thread(&tid))
        .await
        .expect("msgs");
    assert!(
        msgs.iter()
            .any(|m| m.role == MessageRole::Assistant && m.body == "resumed-after-restart"),
        "{msgs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_interrupts_a_waiting_dm_continuation_without_an_llm_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = open_store(&dir);
    let (agent_id, thread_id) = agent_with_dm_thread(&store, "Helios");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        store,
    )
    .with_ingress_stub_sequential_replies(vec!["must-not-run".into()]);
    let app = store_api_test_router(state.clone());

    let held = test_seams::dm_thread_turn_lock_try_acquire(&state, &thread_id).expect("slot free");
    let submit_state = state.clone();
    let (submit_tid, submit_aid) = (thread_id.clone(), agent_id.clone());
    let submit = tokio::spawn(async move {
        test_seams::submit_system_continuation_turn(
            &submit_state,
            &submit_tid,
            &submit_aid,
            CONTINUATION.to_string(),
        )
        .await;
    });

    let queued_id = {
        let mut found = None;
        for _ in 0..200 {
            let tid = thread_id.clone();
            let queued = state
                .call_store(move |store| {
                    Ok(store
                        .list_queued_dm_turns()?
                        .into_iter()
                        .find(|t| t.thread_id == tid))
                })
                .await
                .expect("list queued");
            if let Some(turn) = queued {
                found = Some(turn.id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        found.expect("continuation queued while slot is held")
    };

    // Operator Stop while the slot is still busy: Stop interrupts the queued continuation first,
    // then waits for the (cancelled) holder, which releases shortly after.
    let stop = tokio::spawn(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns/stop")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "thread_id": thread_id }).to_string()))
                .unwrap(),
        ),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(held);
    let stop = tokio::time::timeout(Duration::from_secs(5), stop)
        .await
        .expect("stop returns")
        .expect("join")
        .unwrap();
    assert_eq!(stop.status(), StatusCode::OK);

    tokio::time::timeout(Duration::from_secs(5), submit)
        .await
        .expect("continuation driver exits after Stop")
        .expect("join");

    let tid = thread_id.clone();
    let (status, msgs) = state
        .call_store(move |store| {
            Ok((
                store.get_turn(&queued_id)?.map(|t| t.status),
                store.list_messages_for_thread(&tid)?,
            ))
        })
        .await
        .expect("read back");
    assert_eq!(status, Some(TurnStatus::Interrupted));
    assert!(
        !msgs.iter().any(|m| m.body == "must-not-run"),
        "Stopped continuation must not reach the LLM: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.role == MessageRole::System && m.body == CONTINUATION)
    );
}
