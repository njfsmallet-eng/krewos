//! Runtime lifecycle, background worker supervision, and bounded graceful shutdown.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle};

use crate::api_state::RuntimeApiState;

/// Default drain window for in-flight turns and dreams after a shutdown signal arrives.
pub const DEFAULT_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum consecutive panics before a supervised background worker stops restarting.
pub const MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES: u32 = 5;

/// Base backoff before restarting a panicked background worker.
pub const SUPERVISED_WORKER_INITIAL_BACKOFF: Duration = Duration::from_millis(50);

/// Ceiling on exponential restart backoff for supervised background workers.
pub const SUPERVISED_WORKER_MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Compute the sleep duration after a scheduled background worker pass (`DreamWorker` / `RoutineWorker`).
pub fn scheduled_worker_sleep_after_pass(
    next_due_ms: Option<i64>,
    started_any: bool,
    now_ms: i64,
    idle_recheck: Duration,
    overdue_floor: Duration,
) -> Duration {
    match next_due_ms {
        Some(due) => {
            let delay_ms = due.saturating_sub(now_ms);
            let sleep =
                Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0)).min(idle_recheck);
            if !started_any && delay_ms <= 0 {
                sleep.max(overdue_floor)
            } else {
                sleep
            }
        }
        None => idle_recheck,
    }
}

/// Identifiers of supervised background workers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisedWorkerKind {
    DreamWorker,
    RoutineWorker,
    AttachmentPurger,
    GroupTurnWorkers,
}

impl SupervisedWorkerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DreamWorker => "dream_worker",
            Self::RoutineWorker => "routine_worker",
            Self::AttachmentPurger => "attachment_purger",
            Self::GroupTurnWorkers => "group_turn_workers",
        }
    }
}

/// Lifecycle state of one worker reported on `GET /api/health/ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerHealthState {
    #[default]
    Idle,
    Running,
    Degraded,
    Failed,
    Stopped,
}

/// Point-in-time health snapshot of one supervised worker.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkerStatusSnapshot {
    pub state: WorkerHealthState,
    pub restart_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct TrackedWorkerState {
    state: WorkerHealthState,
    restart_count: u32,
    consecutive_failures: u32,
    last_error: Option<String>,
}

/// Summary returned by [`RuntimeApiState::shutdown_with_timeout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    pub drained_in_time: bool,
    pub aborted_in_flight_tasks: usize,
    pub interrupted_turns_recovered: usize,
    pub reset_dream_jobs: usize,
}

/// Coordinates shutdown, tracks in-flight work, and records background worker supervision state.
pub struct RuntimeLifecycle {
    shutting_down: AtomicBool,
    shutdown_notify: Notify,
    sqlite_worker_failed: AtomicBool,
    in_flight_count: AtomicUsize,
    in_flight_zero_notify: Notify,
    next_task_id: AtomicU64,
    in_flight_aborts: Mutex<HashMap<u64, AbortHandle>>,
    background_handles: Mutex<Vec<AbortHandle>>,
    workers: Mutex<HashMap<SupervisedWorkerKind, TrackedWorkerState>>,
}

impl Default for RuntimeLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeLifecycle {
    pub fn new() -> Self {
        let mut workers = HashMap::new();
        workers.insert(
            SupervisedWorkerKind::DreamWorker,
            TrackedWorkerState::default(),
        );
        workers.insert(
            SupervisedWorkerKind::RoutineWorker,
            TrackedWorkerState::default(),
        );
        workers.insert(
            SupervisedWorkerKind::AttachmentPurger,
            TrackedWorkerState::default(),
        );
        workers.insert(
            SupervisedWorkerKind::GroupTurnWorkers,
            TrackedWorkerState {
                state: WorkerHealthState::Running,
                ..TrackedWorkerState::default()
            },
        );
        Self {
            shutting_down: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            sqlite_worker_failed: AtomicBool::new(false),
            in_flight_count: AtomicUsize::new(0),
            in_flight_zero_notify: Notify::new(),
            next_task_id: AtomicU64::new(1),
            in_flight_aborts: Mutex::new(HashMap::new()),
            background_handles: Mutex::new(Vec::new()),
            workers: Mutex::new(workers),
        }
    }

    /// Initiate shutdown (`idempotent`): stops admission and wakes SSE streams and background loops.
    pub fn begin_shutdown(&self) -> bool {
        let first = !self.shutting_down.swap(true, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
        first
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// Record that the critical `SqliteService` worker thread failed unexpectedly and initiate shutdown.
    pub fn mark_sqlite_worker_failed(&self) {
        self.sqlite_worker_failed.store(true, Ordering::SeqCst);
        self.begin_shutdown();
    }

    pub fn is_sqlite_worker_failed(&self) -> bool {
        self.sqlite_worker_failed.load(Ordering::SeqCst)
    }

    /// Resolves as soon as shutdown has been initiated.
    pub async fn wait_for_shutdown(&self) {
        loop {
            let notified = self.shutdown_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_shutting_down() {
                return;
            }
            notified.await;
        }
    }

    /// Owned future that resolves as soon as shutdown has been initiated (for SSE `take_until`).
    pub async fn wait_for_shutdown_owned(self: Arc<Self>) {
        self.wait_for_shutdown().await;
    }

    /// Track an in-flight turn or dream execution until the returned guard is dropped.
    pub fn begin_in_flight_work(self: &Arc<Self>) -> InFlightWorkGuard {
        let task_id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        self.in_flight_count.fetch_add(1, Ordering::SeqCst);
        InFlightWorkGuard {
            lifecycle: Arc::clone(self),
            task_id,
        }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight_count.load(Ordering::SeqCst)
    }

    /// Wait until all currently tracked in-flight turns and dream passes finish.
    pub async fn wait_for_in_flight_drain(&self) {
        loop {
            let notified = self.in_flight_zero_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_count() == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Abort any remaining registered in-flight turn tasks after the drain window expires.
    pub fn abort_in_flight_tasks(&self) -> usize {
        let handles: Vec<AbortHandle> = {
            let mut map = self
                .in_flight_aborts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, handle)| handle).collect()
        };
        let count = handles.len();
        for handle in handles {
            handle.abort();
        }
        count
    }

    pub fn register_background_worker(&self, handle: AbortHandle) {
        self.background_handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(handle);
    }

    pub fn abort_background_workers(&self) {
        let handles: Vec<AbortHandle> = {
            let mut list = self
                .background_handles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *list)
        };
        for handle in handles {
            handle.abort();
        }
    }

    pub fn mark_worker_running(&self, kind: SupervisedWorkerKind) {
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = workers.entry(kind).or_default();
        entry.consecutive_failures = 0;
        entry.state = if entry.restart_count > 0 {
            WorkerHealthState::Degraded
        } else {
            WorkerHealthState::Running
        };
    }

    pub fn mark_worker_stopped(&self, kind: SupervisedWorkerKind) {
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = workers.entry(kind).or_default();
        if entry.state != WorkerHealthState::Failed {
            entry.state = WorkerHealthState::Stopped;
        }
    }

    /// Record a worker panic and return `(consecutive_failures, should_restart)`.
    pub fn record_worker_panic(
        &self,
        kind: SupervisedWorkerKind,
        detail: impl Into<String>,
    ) -> (u32, bool) {
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = workers.entry(kind).or_default();
        entry.restart_count = entry.restart_count.saturating_add(1);
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = Some(detail.into());
        if entry.consecutive_failures >= MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES {
            entry.state = WorkerHealthState::Failed;
            (entry.consecutive_failures, false)
        } else {
            entry.state = WorkerHealthState::Degraded;
            (entry.consecutive_failures, true)
        }
    }

    pub fn worker_snapshot(&self, kind: SupervisedWorkerKind) -> WorkerStatusSnapshot {
        let workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        workers
            .get(&kind)
            .map(|w| WorkerStatusSnapshot {
                state: w.state,
                restart_count: w.restart_count,
                last_error: w.last_error.clone(),
            })
            .unwrap_or_default()
    }
}

/// RAII token for one in-flight turn or dream pass.
pub struct InFlightWorkGuard {
    lifecycle: Arc<RuntimeLifecycle>,
    task_id: u64,
}

impl InFlightWorkGuard {
    pub fn task_id(&self) -> u64 {
        self.task_id
    }

    /// Associate a spawned task's [`AbortHandle`] with this in-flight guard so drain timeout can cancel it.
    pub fn register_abort_handle(&self, handle: AbortHandle) {
        self.lifecycle
            .register_abort_handle_for_task(self.task_id, handle);
    }
}

impl RuntimeLifecycle {
    /// Associate a spawned task's [`AbortHandle`] with an active `task_id` if it is still in flight.
    pub fn register_abort_handle_for_task(&self, task_id: u64, handle: AbortHandle) {
        self.in_flight_aborts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(task_id, handle);
    }
}

impl Drop for InFlightWorkGuard {
    fn drop(&mut self) {
        self.lifecycle
            .in_flight_aborts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.task_id);
        if self
            .lifecycle
            .in_flight_count
            .fetch_sub(1, Ordering::SeqCst)
            == 1
        {
            self.lifecycle.in_flight_zero_notify.notify_waiters();
        }
    }
}

/// Compute bounded exponential backoff for a supervised worker restart attempt (`attempt >= 1`).
pub fn restart_backoff_for_attempt(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    SUPERVISED_WORKER_INITIAL_BACKOFF
        .saturating_mul(factor)
        .min(SUPERVISED_WORKER_MAX_BACKOFF)
}

/// Extract a human-readable message from a task [`tokio::task::JoinError`].
pub fn join_error_detail(err: &tokio::task::JoinError) -> String {
    if err.is_panic() {
        "worker task panicked".to_string()
    } else if err.is_cancelled() {
        "worker task cancelled".to_string()
    } else {
        err.to_string()
    }
}

/// Wait for OS termination signal (`SIGINT` on all platforms, plus `SIGTERM` on Unix) or programmatic
/// shutdown triggered on `state`.
pub async fn wait_for_shutdown_signal(state: RuntimeApiState) {
    let lifecycle = Arc::clone(state.lifecycle());
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received SIGINT; starting bounded graceful shutdown");
            }
            _ = async {
                match &mut sigterm {
                    Some(stream) => {
                        let _ = stream.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                tracing::info!("received SIGTERM; starting bounded graceful shutdown");
            }
            _ = lifecycle.wait_for_shutdown() => {
                tracing::info!("runtime shutdown triggered internally");
            }
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received Ctrl+C; starting bounded graceful shutdown");
            }
            _ = lifecycle.wait_for_shutdown() => {
                tracing::info!("runtime shutdown triggered internally");
            }
        }
    }
    lifecycle.begin_shutdown();
}

/// Spawn a supervised background loop that catches panics, records restart metrics, backs off,
/// and exits cleanly on shutdown.
pub(crate) fn spawn_supervised_worker<F, Fut, R, ResetFut>(
    state: RuntimeApiState,
    kind: SupervisedWorkerKind,
    mut run_iteration: F,
    mut on_panic_cleanup: R,
) -> JoinHandle<()>
where
    F: FnMut(RuntimeApiState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
    R: FnMut(RuntimeApiState) -> ResetFut + Send + 'static,
    ResetFut: std::future::Future<Output = ()> + Send + 'static,
{
    let lifecycle = Arc::clone(state.lifecycle());
    let register_lifecycle = Arc::clone(&lifecycle);
    let join = tokio::spawn(async move {
        lifecycle.mark_worker_running(kind);
        while !lifecycle.is_shutting_down() {
            let iter_state = state.clone();
            let mut task = tokio::spawn(run_iteration(iter_state));
            let outcome = tokio::select! {
                res = &mut task => Some(res),
                _ = lifecycle.wait_for_shutdown() => {
                    task.abort();
                    let _ = task.await;
                    None
                }
            };
            let Some(res) = outcome else {
                break;
            };
            match res {
                Ok(()) => {
                    // Normal exit of the worker loop (e.g., no store attached or shutdown observed).
                    break;
                }
                Err(join_err) if join_err.is_cancelled() && lifecycle.is_shutting_down() => {
                    break;
                }
                Err(join_err) => {
                    let detail = join_error_detail(&join_err);
                    let (failures, should_restart) = lifecycle.record_worker_panic(kind, &detail);
                    tracing::error!(
                        worker = kind.as_str(),
                        consecutive_failures = failures,
                        should_restart,
                        error = %detail,
                        "supervised background worker crashed"
                    );
                    on_panic_cleanup(state.clone()).await;
                    if !should_restart || lifecycle.is_shutting_down() {
                        break;
                    }
                    let backoff = restart_backoff_for_attempt(failures);
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = lifecycle.wait_for_shutdown() => break,
                    }
                }
            }
        }
        lifecycle.mark_worker_stopped(kind);
    });
    register_lifecycle.register_background_worker(join.abort_handle());
    join
}
