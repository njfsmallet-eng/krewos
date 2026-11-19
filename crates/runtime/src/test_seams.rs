//! Integration-test helpers; built only with the `test-seams` crate feature.

use std::sync::Arc;
use std::time::Duration;

use crate::api_state::RuntimeApiState;
use crate::mcp_transport::McpTransportClient;

pub use crate::api_state::DmThreadTurnGuard;
use crate::clock::unix_millis;
use crate::dream_worker::{run_due_dream_jobs_pass, worker_sleep_after_pass};

/// One background dream-worker iteration: run due jobs, then the sleep duration the worker would use.
pub fn dream_worker_pass_for_test(state: &RuntimeApiState) -> (Option<i64>, bool, Duration) {
    let now_ms = unix_millis(state.clock().now());
    let (next_due, started_dream) = run_due_dream_jobs_pass(state);
    (
        next_due,
        started_dream,
        worker_sleep_after_pass(next_due, started_dream, now_ms),
    )
}

/// Force `claim_dream_job` to fail for one agent (store-level seam).
pub fn dream_test_set_claim_always_fails(state: &RuntimeApiState, agent_id: &str) {
    let store = state
        .sqlite_store()
        .expect("sqlite store required for dream tests");
    store
        .lock()
        .expect("store lock")
        .test_seam_set_dream_claim_always_fails(agent_id);
}

/// Entries in the per-thread DM turn lock map (0 when no detached turn holds a slot).
pub fn dm_thread_turn_lock_map_len(state: &RuntimeApiState) -> usize {
    state.dm_thread_turn_lock_map_len()
}

/// Try to claim the per-thread DM turn slot (integration tests for the lock primitive).
pub fn dm_thread_turn_lock_try_acquire(
    state: &RuntimeApiState,
    thread_id: &str,
) -> Option<DmThreadTurnGuard> {
    state.try_lock_dm_thread(Some(thread_id), "")
}

/// Submit an internal `[Permissions: ...]` / `[Vault: ...]` continuation turn as the approval
/// and Vault handlers do.
pub async fn submit_system_continuation_turn(
    state: &RuntimeApiState,
    thread_id: &str,
    agent_id: &str,
    system_body: String,
) {
    crate::turns::submit_system_continuation_turn(state, thread_id, agent_id, system_body).await;
}

/// End this guard's map hold while keeping the guard alive (simulates a superseding acquire).
pub fn dm_thread_turn_lock_force_release_held_slot(guard: &DmThreadTurnGuard) {
    guard.release_map_slot_for_test();
}

/// In-process scripted MCP transport (see `fixture_sse_result` / `fixture_echo` tools).
pub fn connect_scripted_mcp_transport_for_tests(max_chars: usize) -> Arc<McpTransportClient> {
    connect_scripted_mcp_transport_for_tests_with_call_timeout(max_chars, Duration::from_secs(60))
}

pub fn connect_scripted_mcp_transport_for_tests_with_call_timeout(
    max_chars: usize,
    call_timeout: Duration,
) -> Arc<McpTransportClient> {
    Arc::new(
        crate::mcp_transport::scripted_fixture_for_tests::connect_scripted_mcp_transport(
            max_chars,
            call_timeout,
        ),
    )
}

pub use crate::tool_call_bus::{ShellExecRecordSeams, ShellRecordEndGate};

pub fn dream_test_claim_failure_attempt_count(state: &RuntimeApiState) -> usize {
    let store = state
        .sqlite_store()
        .expect("sqlite store required for dream tests");
    store
        .lock()
        .expect("store lock")
        .test_seam_dream_claim_failure_attempt_count()
}

/// Force the next `count` iterations of `spawn_dream_worker` to panic inside the supervised pass.
pub fn dream_test_inject_pass_panics(state: &RuntimeApiState, count: u32) {
    state.dream_runtime().inject_pass_panics(count);
}

/// Force the next `count` group turn executions in `GroupTurnQueueHub` to panic after claiming the turn.
pub fn group_turn_test_inject_panics(state: &RuntimeApiState, count: u32) {
    state.group_turn_queues().inject_turn_panics(count);
}
