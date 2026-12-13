//! Supervised background worker and on-demand trigger for scheduled routines (`crew_routines`).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;

use crate::api_state::RuntimeApiState;
use crate::clock::unix_millis;
use crate::routines::{
    RoutineRow, RoutineRunRow, RoutineRunStatus, RoutineRunTrigger, RoutineTargetKind,
};
use crate::store::StoreError;
use crate::turns::{RoutineTurnOutcome, execute_routine_turn};

/// Maximum concurrent routine executions across scheduled and on-demand (`Manual` / `Agent`) triggers.
pub const MAX_CONCURRENT_ROUTINES: usize = 4;

/// Maximum sleep interval when no routine is due (woken early on create/update/toggle).
const IDLE_RECHECK: Duration = Duration::from_secs(60);

/// Floor sleep when a routine is overdue but its target agent/circle is currently busy.
const OVERDUE_WORKER_SLEEP: Duration = Duration::from_secs(1);

/// Routine scheduling coordination owned by [`RuntimeApiState`].
pub struct RoutineRuntime {
    wake: Notify,
    run_finished: Notify,
    concurrency: Arc<Semaphore>,
}

impl Default for RoutineRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutineRuntime {
    pub fn new() -> Self {
        Self {
            wake: Notify::new(),
            run_finished: Notify::new(),
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_ROUTINES)),
        }
    }

    pub(crate) fn notify_wake(&self) {
        self.wake.notify_one();
    }

    pub(crate) fn notify_run_finished(&self) {
        self.run_finished.notify_waiters();
    }
}

pub(crate) fn worker_sleep_after_pass(
    next_due_ms: Option<i64>,
    started_any: bool,
    now_ms: i64,
) -> Duration {
    crate::supervision::scheduled_worker_sleep_after_pass(
        next_due_ms,
        started_any,
        now_ms,
        IDLE_RECHECK,
        OVERDUE_WORKER_SLEEP,
    )
}

/// Spawn the supervised background routine worker (`SupervisedWorkerKind::RoutineWorker`).
pub fn spawn_routine_worker(state: RuntimeApiState) -> JoinHandle<()> {
    use crate::supervision::{SupervisedWorkerKind, spawn_supervised_worker};
    spawn_supervised_worker(
        state,
        SupervisedWorkerKind::RoutineWorker,
        |state| async move {
            if state.has_sqlite_store() {
                let now_ms = unix_millis(state.clock().now());
                if let Err(err) = state
                    .call_store(move |store| store.reset_running_routines(now_ms))
                    .await
                {
                    tracing::warn!(error = %err, "routine.reset_running_failed");
                }
            }
            let runtime = Arc::clone(state.routine_runtime());
            let mut idle_sub = state.agent_activity().subscribe_idle();
            while !state.is_shutting_down() {
                idle_sub.mark_seen();
                let (next_due, started_any) = run_due_routines_pass(&state).await;
                if state.is_shutting_down() {
                    break;
                }
                let now_ms = unix_millis(state.clock().now());
                let sleep_for = worker_sleep_after_pass(next_due, started_any, now_ms);
                tokio::select! {
                    _ = state.lifecycle().wait_for_shutdown() => break,
                    _ = runtime.wake.notified() => {}
                    _ = idle_sub.wait() => {}
                    _ = tokio::time::sleep(sleep_for) => {}
                }
            }
        },
        |state| async move {
            if state.has_sqlite_store() {
                let now_ms = unix_millis(state.clock().now());
                let _ = state
                    .call_store(move |store| store.reset_running_routines(now_ms))
                    .await;
            }
        },
    )
}

/// Run one pass of all due routines at `state.clock().now()`, returning `(next_due_ms, started_any)`.
pub async fn run_due_routines_pass(state: &RuntimeApiState) -> (Option<i64>, bool) {
    if state.is_shutting_down() || !state.has_sqlite_store() {
        return (None, false);
    }
    let now_ms = unix_millis(state.clock().now());
    let due = match state
        .call_store(move |store| store.list_due_routines(now_ms))
        .await
    {
        Ok(due) => due,
        Err(err) => {
            tracing::warn!(error = %err, "routine.list_due_failed");
            return (None, false);
        }
    };

    let mut started_any = false;
    for routine in due {
        if state.is_shutting_down() {
            break;
        }
        let Ok(_routine_permit) =
            Arc::clone(&state.routine_runtime().concurrency).try_acquire_owned()
        else {
            break;
        };
        if target_is_busy(state, &routine).await {
            continue;
        }
        let _in_flight = state.lifecycle().begin_in_flight_work();
        let claim_id = routine.id.clone();
        let claim_now_ms = unix_millis(state.clock().now());
        let claimed = match state
            .call_store(move |store| {
                store.claim_routine_run(&claim_id, RoutineRunTrigger::Schedule, claim_now_ms)
            })
            .await
        {
            Ok(Some((claimed_routine, run_row, outbox))) => {
                state.event_bus().publish_with_seq(outbox.seq, outbox.event);
                (claimed_routine, run_row)
            }
            Ok(None) => continue,
            Err(err) => {
                tracing::warn!(routine_id = %routine.id, error = %err, "routine.claim_failed");
                continue;
            }
        };
        started_any = true;
        let (claimed_routine, run_row) = claimed;
        let outcome = execute_routine_turn(state, &claimed_routine).await;
        finish_claimed_routine_run(state, &claimed_routine.id, &run_row.id, outcome).await;
    }

    let next_due = state
        .call_store(|store| store.next_routine_due_ms())
        .await
        .unwrap_or(None);
    (next_due, started_any)
}

async fn target_is_busy(state: &RuntimeApiState, routine: &RoutineRow) -> bool {
    match routine.target_kind {
        RoutineTargetKind::Agent => {
            if state
                .agent_activity()
                .has_turn_in_flight(&routine.target_id)
            {
                return true;
            }
            if state.has_sqlite_store() {
                let target_id = routine.target_id.clone();
                if state
                    .call_store(move |store| store.agent_has_pending_interactive_card(&target_id))
                    .await
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            false
        }
    }
}

async fn finish_claimed_routine_run(
    state: &RuntimeApiState,
    routine_id: &str,
    run_id: &str,
    outcome: RoutineTurnOutcome,
) {
    let (run_status, turn_id, summary, error_code) = match outcome {
        RoutineTurnOutcome::Completed { turn_id, summary } => {
            (RoutineRunStatus::Completed, turn_id, summary, None)
        }
        RoutineTurnOutcome::Silent { turn_id, summary } => {
            (RoutineRunStatus::Silent, turn_id, summary, None)
        }
        RoutineTurnOutcome::Failed { turn_id, error } => (
            RoutineRunStatus::Failed,
            turn_id,
            Some(error.clone()),
            Some(error),
        ),
    };
    let finish_now_ms = unix_millis(state.clock().now());
    let r_id = routine_id.to_string();
    let rn_id = run_id.to_string();
    match state
        .call_store(move |store| {
            store.finish_routine_run(
                &r_id,
                &rn_id,
                run_status,
                turn_id.as_deref(),
                summary.as_deref(),
                error_code.as_deref(),
                finish_now_ms,
            )
        })
        .await
    {
        Ok((_routine, _run, outbox)) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
        }
        Err(err) => {
            tracing::warn!(routine_id = %routine_id, run_id = %run_id, error = %err, "routine.finish_failed");
        }
    }
    state.routine_runtime().notify_run_finished();
    state.routine_runtime().notify_wake();
}

/// Immediately claim a routine for an on-demand run (`Manual` or `Agent`) and spawn its execution task.
/// Returns `StoreError::BadRequest { detail: "routine_already_running" }` if already running.
pub async fn trigger_routine_now(
    state: &RuntimeApiState,
    routine_id: String,
    trigger: RoutineRunTrigger,
) -> Result<(RoutineRow, RoutineRunRow), StoreError> {
    if state.is_shutting_down() || !state.has_sqlite_store() {
        return Err(StoreError::Unavailable);
    }
    let Ok(routine_permit) = Arc::clone(&state.routine_runtime().concurrency).try_acquire_owned()
    else {
        return Err(StoreError::BadRequest {
            detail: "routine_concurrency_limit".into(),
        });
    };
    let now_ms = unix_millis(state.clock().now());
    let claim_id = routine_id.clone();
    let claimed = state
        .call_store(move |store| {
            if trigger == RoutineRunTrigger::Agent {
                let existing = store.get_routine(&claim_id)?;
                if existing.target_kind == RoutineTargetKind::Agent
                    && store.agent_has_pending_interactive_card(&existing.target_id)?
                {
                    return Err(StoreError::BadRequest {
                        detail: "target_awaiting_approval".into(),
                    });
                }
            }
            let Some((claimed_routine, run_row, outbox)) =
                store.claim_routine_run(&claim_id, trigger, now_ms)?
            else {
                return Ok(None);
            };
            let mut supersede_outboxes = Vec::new();
            if trigger == RoutineRunTrigger::Manual
                && claimed_routine.target_kind == RoutineTargetKind::Agent
                && let Ok(Some(dm)) = store.agent_dm_thread(&claimed_routine.target_id)
            {
                if let Ok(Some(vault_ev)) = store.cancel_pending_vault_requests_for_thread(&dm.id) {
                    supersede_outboxes.push(vault_ev);
                }
                if let Ok(perm_evs) = store.supersede_pending_approvals_for_thread(&dm.id, now_ms) {
                    supersede_outboxes.extend(perm_evs);
                }
            }
            Ok(Some((claimed_routine, run_row, outbox, supersede_outboxes)))
        })
        .await?;
    let Some((claimed_routine, run_row, outbox, supersede_outboxes)) = claimed else {
        return Err(StoreError::BadRequest {
            detail: "routine_already_running".into(),
        });
    };
    let had_supersedes = !supersede_outboxes.is_empty();
    for sup_ev in supersede_outboxes {
        state.event_bus().publish_with_seq(sup_ev.seq, sup_ev.event);
    }
    if had_supersedes {
        state.routine_runtime().notify_wake();
        state.dream_runtime().notify_wake();
    }
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);

    let state_for_task = state.clone();
    let routine_for_task = claimed_routine.clone();
    let run_id_for_task = run_row.id.clone();
    let in_flight = state.lifecycle().begin_in_flight_work();
    let task_id = in_flight.task_id();
    let join = tokio::spawn(async move {
        let _guard = in_flight;
        let _permit = routine_permit;
        let outcome = execute_routine_turn(&state_for_task, &routine_for_task).await;
        finish_claimed_routine_run(
            &state_for_task,
            &routine_for_task.id,
            &run_id_for_task,
            outcome,
        )
        .await;
    });
    state
        .lifecycle()
        .register_abort_handle_for_task(task_id, join.abort_handle());

    Ok((claimed_routine, run_row))
}

/// Wait until no routine is marked `running = 1` in SQLite (test helper for on-demand runs).
pub async fn wait_for_running_routines_to_finish(state: &RuntimeApiState) {
    if !state.has_sqlite_store() {
        return;
    }
    loop {
        let notified = state.routine_runtime().run_finished.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let any_running = state
            .call_store(|store| {
                let rows = store.list_routines()?;
                Ok(rows.iter().any(|r| r.running))
            })
            .await
            .unwrap_or(false);
        if !any_running {
            return;
        }
        notified.await;
    }
}
