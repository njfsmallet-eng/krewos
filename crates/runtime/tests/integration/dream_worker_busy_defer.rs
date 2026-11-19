//! Busy agents are skipped without rewriting dream rows; idle peers and idle wake stay fast.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::clock::{Clock, ManualClock};
use krewos_runtime::dream_jobs::DreamJobRow;
use krewos_runtime::ids::AgentId;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::test_seams::{
    dream_test_claim_failure_attempt_count, dream_test_set_claim_always_fails,
    dream_worker_pass_for_test,
};
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, enqueue_dream_for_agent,
    run_due_dream_jobs_blocking, scoped_data_dir_env_for_test, spawn_dream_worker,
};

const TEST_BYOK_SECRET: &str = "krewos-dream-busy-defer-byok-not-real";
const T0: u64 = 2_100_000_000;

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-dream-busy-defer-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    dir
}

fn seed_agent(store: &SqliteStore, name: &str) -> String {
    let agent = store.create_agent(name).expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    store
        .append_turn_messages_for_agent(&agent.id, &thread.id, "remember", "ok")
        .expect("dm turn");
    agent.id
}

fn state(dir: &Path, clock: &Arc<ManualClock>) -> RuntimeApiState {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store)
    .with_clock(Arc::clone(clock) as Arc<dyn Clock>)
}

fn dream_job(state: &RuntimeApiState, agent_id: &str) -> Option<DreamJobRow> {
    state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .get_dream_job(&AgentId::parse(agent_id).expect("id"))
        .expect("job")
}

async fn wait_for_dreaming(
    sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
    agent_id: &str,
    within: Duration,
) {
    tokio::time::timeout(within, async {
        while let Some(event) = sub.next().await {
            if let RuntimeEvent::AgentStatus(status) = event
                && status.state == AgentState::Dreaming
                && status.agent_id.as_deref() == Some(agent_id)
            {
                return;
            }
        }
        panic!("event bus ended before {agent_id} dreamed");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {agent_id} to dream"));
}

#[tokio::test]
async fn idle_peer_dream_runs_while_another_agent_is_busy() {
    let dir = temp_dir("peer");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir, &clock);
    let store = state.sqlite_store().expect("store").clone();
    let store = store.lock().expect("lock");
    let busy_id = seed_agent(&store, "Busy");
    let idle_id = seed_agent(&store, "Idle");
    drop(store);

    enqueue_dream_for_agent(&state, &busy_id);
    enqueue_dream_for_agent(&state, &idle_id);
    clock.advance(Duration::from_secs(31));

    let turn = state.agent_activity().begin_turn([busy_id.as_str()]);
    let mut sub = Box::pin(state.event_bus().subscribe());

    run_due_dream_jobs_blocking(&state);
    assert!(
        dream_job(&state, &busy_id).is_some(),
        "busy job stays pending"
    );
    assert!(
        dream_job(&state, &idle_id).is_none(),
        "idle peer dream finished in the same pass"
    );

    let mut states = Vec::new();
    while let Some(Some(event)) = sub.as_mut().next().now_or_never() {
        if let RuntimeEvent::AgentStatus(status) = event {
            states.push(status.state);
        }
    }
    assert_eq!(states, vec![AgentState::Dreaming, AgentState::Idle]);

    drop(turn);
    let _ = fs::remove_dir_all(&dir);
    drop(guard);
}

#[test]
fn busy_agent_dream_starts_soon_after_turn_ends_not_after_sixty_seconds() {
    let dir = temp_dir("idle-wake");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir, &clock);
    let agent_id = seed_agent(
        &state.sqlite_store().expect("store").lock().expect("lock"),
        "Solo",
    );

    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    let due_before = dream_job(&state, &agent_id).expect("job").due_at_ms;

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let worker = spawn_dream_worker(state.clone());
        let mut sub = Box::pin(state.event_bus().subscribe());
        let turn = state.agent_activity().begin_turn([agent_id.as_str()]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            dream_job(&state, &agent_id)
                .expect("still pending")
                .due_at_ms,
            due_before,
            "due_at is not rewritten while the agent is busy"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(turn);
        wait_for_dreaming(&mut sub, &agent_id, Duration::from_secs(3)).await;
        worker.abort();
    });

    let _ = fs::remove_dir_all(&dir);
    drop(guard);
}

#[test]
fn enqueue_while_agent_is_busy_is_not_lost_when_worker_skips() {
    let dir = temp_dir("enqueue");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir, &clock);
    let agent_id = seed_agent(
        &state.sqlite_store().expect("store").lock().expect("lock"),
        "Solo",
    );

    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(20));
    let before_busy = dream_job(&state, &agent_id).expect("job").due_at_ms;
    let turn = state.agent_activity().begin_turn([agent_id.as_str()]);
    clock.advance(Duration::from_secs(20));
    run_due_dream_jobs_blocking(&state);

    enqueue_dream_for_agent(&state, &agent_id);
    let after_enqueue = dream_job(&state, &agent_id).expect("job");
    assert!(
        after_enqueue.due_at_ms > before_busy,
        "on_enqueue while busy must still update the row"
    );

    drop(turn);
    clock.advance(Duration::from_secs(40));
    run_due_dream_jobs_blocking(&state);
    assert!(dream_job(&state, &agent_id).is_none());

    let _ = fs::remove_dir_all(&dir);
    drop(guard);
}

#[tokio::test]
async fn claim_failure_backoff_prevents_zero_sleep_spin() {
    let dir = temp_dir("claim-spin");
    let guard = scoped_data_dir_env_for_test(&dir);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir, &clock);
    let agent_id = seed_agent(
        &state.sqlite_store().expect("store").lock().expect("lock"),
        "Solo",
    );
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    dream_test_set_claim_always_fails(&state, &agent_id);
    drop(guard);

    tokio::time::pause();
    for _ in 0..10 {
        let (_, _, sleep) = dream_worker_pass_for_test(&state);
        clock.advance(sleep);
        tokio::time::sleep(sleep).await;
    }
    let attempts = dream_test_claim_failure_attempt_count(&state);

    let _ = fs::remove_dir_all(&dir);

    assert!(
        attempts <= 11,
        "expected at most ~11 claim attempts in 10s with 1s backoff, got {attempts}"
    );
    assert!(
        attempts >= 8,
        "expected roughly one attempt per second, got {attempts}"
    );
}

#[test]
fn only_one_dream_runs_per_agent_at_a_time() {
    let activity = Arc::new(krewos_runtime::AgentActivity::default());
    let first = activity.try_begin_dream("nova", || {});
    assert!(first.is_some());
    assert!(activity.try_begin_dream("nova", || {}).is_none());
    drop(first);
    assert!(activity.try_begin_dream("nova", || {}).is_some());
}
