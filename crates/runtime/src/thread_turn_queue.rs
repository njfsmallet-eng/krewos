//! Per-group-thread FIFO queue for async group turn ingress (`POST /api/turns`).
//!
//! A thread is *claimed* by exactly one worker from the push that finds it idle until the
//! worker drains it; claim and release happen inside the same critical section as the queue
//! mutation, so two workers can never run turns of one thread concurrently.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use krewos_events::{RuntimeEvent, TurnAccepted};
use tokio::sync::Notify;

use crate::api_state::RuntimeApiState;
use crate::store::USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED;
use crate::supervision::{SupervisedWorkerKind, join_error_detail};
use crate::turn_trace::{HttpTurnOutcome, TurnKind, TurnTrace, http_outcome_from_one_turn};
use crate::turns::{GroupTurnPrepared, TurnIngressResult, execute_prepared_group_turn};

/// Result of queueing one job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PushOutcome {
    /// Jobs waiting ahead of this one (the running job is not counted).
    queue_position: u32,
    /// `true` when this push claimed an idle thread: the caller must start its worker.
    start_worker: bool,
}

/// Queue state machine: an entry exists exactly while a worker owns the thread.
struct ThreadQueues<J> {
    claimed: HashMap<String, VecDeque<J>>,
    enqueue_generations: HashMap<String, u64>,
    stop_generations: HashMap<String, u64>,
    stop_watchers: HashMap<String, tokio::sync::watch::Sender<u64>>,
    preempted_threads: HashSet<String>,
}

impl<J> Default for ThreadQueues<J> {
    fn default() -> Self {
        Self {
            claimed: HashMap::new(),
            enqueue_generations: HashMap::new(),
            stop_generations: HashMap::new(),
            stop_watchers: HashMap::new(),
            preempted_threads: HashSet::new(),
        }
    }
}

impl<J> ThreadQueues<J> {
    fn push(&mut self, thread_id: &str, job: J) -> PushOutcome {
        match self.claimed.get_mut(thread_id) {
            Some(pending) => {
                let queue_position = u32::try_from(pending.len()).unwrap_or(u32::MAX);
                pending.push_back(job);
                PushOutcome {
                    queue_position,
                    start_worker: false,
                }
            }
            None => {
                self.claimed
                    .insert(thread_id.to_string(), VecDeque::from([job]));
                PushOutcome {
                    queue_position: 0,
                    start_worker: true,
                }
            }
        }
    }

    fn bump_enqueue_generation(&mut self, thread_id: &str) -> u64 {
        let generation = self
            .enqueue_generations
            .entry(thread_id.to_string())
            .or_insert(0);
        *generation = generation.saturating_add(1);
        *generation
    }

    fn push_live(&mut self, thread_id: &str, job: J) -> PushOutcome {
        self.bump_enqueue_generation(thread_id);
        self.push(thread_id, job)
    }

    fn enqueue_generation(&self, thread_id: &str) -> u64 {
        self.enqueue_generations
            .get(thread_id)
            .copied()
            .unwrap_or(0)
    }

    fn stop_generation(&self, thread_id: &str) -> u64 {
        self.stop_generations.get(thread_id).copied().unwrap_or(0)
    }

    fn preempt_watch(
        &mut self,
        thread_id: &str,
        start_stop_gen: u64,
    ) -> crate::gateway::PreemptWatch {
        let current = self.stop_generation(thread_id);
        let tx = self
            .stop_watchers
            .entry(thread_id.to_string())
            .or_insert_with(|| tokio::sync::watch::channel(current).0);
        crate::gateway::PreemptWatch::new(tx.subscribe(), start_stop_gen)
    }

    fn cancel_and_drain(&mut self, thread_id: &str) -> (bool, Vec<J>) {
        let was_active = self.claimed.contains_key(thread_id);
        let stop_gen = self
            .stop_generations
            .entry(thread_id.to_string())
            .or_insert(0);
        *stop_gen = stop_gen.saturating_add(1);
        let new_stop_gen = *stop_gen;
        if let Some(tx) = self.stop_watchers.get(thread_id) {
            let _ = tx.send(new_stop_gen);
        }
        self.bump_enqueue_generation(thread_id);
        if was_active {
            self.mark_next_turn_preempted(thread_id);
        }
        let drained = self
            .claimed
            .get_mut(thread_id)
            .map(|pending| pending.drain(..).collect())
            .unwrap_or_default();
        (was_active, drained)
    }

    fn mark_next_turn_preempted(&mut self, thread_id: &str) {
        self.preempted_threads.insert(thread_id.to_string());
    }

    fn take_turn_preempted(&mut self, thread_id: &str) -> bool {
        self.preempted_threads.remove(thread_id)
    }

    /// Next job for the owning worker, or release the thread when nothing is pending.
    fn next_or_release(&mut self, thread_id: &str) -> Option<J> {
        let pending = self.claimed.get_mut(thread_id)?;
        let job = pending.pop_front();
        if job.is_none() {
            self.claimed.remove(thread_id);
        }
        job
    }

    /// Drop a thread claim and its pending jobs (worker died or shutdown); returns how many were dropped.
    fn abandon(&mut self, thread_id: &str) -> usize {
        self.preempted_threads.remove(thread_id);
        self.claimed.remove(thread_id).map_or(0, |p| p.len())
    }

    fn is_idle(&self) -> bool {
        self.claimed.is_empty()
    }
}

/// Serializes group turn agent work per `thread_id`.
pub struct GroupTurnQueueHub {
    queues: Mutex<ThreadQueues<GroupTurnPrepared>>,
    /// Signalled whenever a worker releases its thread.
    released: Notify,
    /// Ensures startup recovery of persisted `queued` turns runs at most once per hub.
    recovered_started: std::sync::atomic::AtomicBool,
    #[cfg(feature = "test-seams")]
    panic_next_turn_count: std::sync::atomic::AtomicU32,
}

impl Default for GroupTurnQueueHub {
    fn default() -> Self {
        Self::new()
    }
}

impl GroupTurnQueueHub {
    pub fn new() -> Self {
        Self {
            queues: Mutex::new(ThreadQueues::default()),
            released: Notify::new(),
            recovered_started: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-seams")]
            panic_next_turn_count: std::sync::atomic::AtomicU32::new(0),
        }
    }

    #[cfg(feature = "test-seams")]
    pub(crate) fn inject_turn_panics(&self, count: u32) {
        self.panic_next_turn_count
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(feature = "test-seams")]
    fn should_panic_this_turn(&self) -> bool {
        use std::sync::atomic::Ordering;
        let mut cur = self.panic_next_turn_count.load(Ordering::SeqCst);
        while cur > 0 {
            match self.panic_next_turn_count.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
        false
    }

    fn lock(&self) -> MutexGuard<'_, ThreadQueues<GroupTurnPrepared>> {
        // Queue state is updated in single statements; a poisoned guard is still consistent.
        self.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn claim_startup_recovery(&self) -> bool {
        self.recovered_started
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    /// Enqueue recovered `queued` turns after a process restart without re-emitting `turn.accepted`.
    pub(crate) fn resume_recovered_turns(
        self: &Arc<Self>,
        state: Arc<RuntimeApiState>,
        prepared_turns: Vec<GroupTurnPrepared>,
        runtime: &tokio::runtime::Handle,
    ) {
        if state.is_shutting_down() {
            return;
        }
        for prepared in prepared_turns {
            let thread_id = prepared.thread_id.clone();
            let outcome = self.lock().push(&thread_id, prepared);
            if outcome.start_worker {
                runtime.spawn(Arc::clone(self).run_worker(state.clone(), thread_id));
            }
        }
    }

    /// User row is already persisted; enqueue agent ingress.
    pub fn enqueue(
        self: &Arc<Self>,
        state: Arc<RuntimeApiState>,
        prepared: GroupTurnPrepared,
    ) -> u32 {
        self.enqueue_on(state, prepared, &tokio::runtime::Handle::current())
    }

    /// Allow the SQLite thread to enqueue immediately after persistence on the caller's runtime.
    pub(crate) fn enqueue_on(
        self: &Arc<Self>,
        state: Arc<RuntimeApiState>,
        prepared: GroupTurnPrepared,
        runtime: &tokio::runtime::Handle,
    ) -> u32 {
        let thread_id = prepared.thread_id.clone();
        let turn_id = prepared.turn_id.clone();
        let accepted_outbox_seq = prepared.accepted_outbox_seq;
        let outcome = self.lock().push_live(&thread_id, prepared);

        let accepted_event = RuntimeEvent::TurnAccepted(TurnAccepted {
            thread_id: thread_id.clone(),
            turn_id,
            queue_position: outcome.queue_position,
        });
        if let Some(seq) = accepted_outbox_seq {
            state.event_bus().publish_with_seq(seq, accepted_event);
        } else {
            state.event_bus().publish(accepted_event);
        }

        if outcome.start_worker {
            runtime.spawn(Arc::clone(self).run_worker(state, thread_id));
        }
        outcome.queue_position
    }

    /// Enqueue an internal system continuation turn (approval resolution or vault secret
    /// fulfillment) on a group circle WITHOUT incrementing `enqueue_generation` so active peer
    /// wakes are not falsely preempted with `canal_stop = user_preempted`.
    pub fn enqueue_continuation(
        self: &Arc<Self>,
        state: Arc<RuntimeApiState>,
        prepared: GroupTurnPrepared,
    ) -> u32 {
        self.enqueue_continuation_on(state, prepared, &tokio::runtime::Handle::current())
    }

    pub(crate) fn enqueue_continuation_on(
        self: &Arc<Self>,
        state: Arc<RuntimeApiState>,
        prepared: GroupTurnPrepared,
        runtime: &tokio::runtime::Handle,
    ) -> u32 {
        let thread_id = prepared.thread_id.clone();
        let turn_id = prepared.turn_id.clone();
        let accepted_outbox_seq = prepared.accepted_outbox_seq;
        let outcome = self.lock().push(&thread_id, prepared);

        let accepted_event = RuntimeEvent::TurnAccepted(TurnAccepted {
            thread_id: thread_id.clone(),
            turn_id,
            queue_position: outcome.queue_position,
        });
        if let Some(seq) = accepted_outbox_seq {
            state.event_bus().publish_with_seq(seq, accepted_event);
        } else {
            state.event_bus().publish(accepted_event);
        }

        if outcome.start_worker {
            runtime.spawn(Arc::clone(self).run_worker(state, thread_id));
        }
        outcome.queue_position
    }

    /// Monotonic counter incremented each time a live user turn is enqueued on `thread_id`.
    pub fn enqueue_generation(&self, thread_id: &str) -> u64 {
        self.lock().enqueue_generation(thread_id)
    }

    /// Monotonic counter incremented each time `POST /api/turns/stop` cancels `thread_id`.
    pub fn stop_generation(&self, thread_id: &str) -> u64 {
        self.lock().stop_generation(thread_id)
    }

    /// Async preemption watcher that fires as soon as `enqueue_generation(thread_id) > start_gen`.
    pub fn preempt_watch(&self, thread_id: &str, start_gen: u64) -> crate::gateway::PreemptWatch {
        self.lock().preempt_watch(thread_id, start_gen)
    }

    /// Preempt any running turn on `thread_id` and drain any still-queued turns.
    pub fn cancel_and_drain_thread(&self, thread_id: &str) -> (bool, Vec<GroupTurnPrepared>) {
        self.lock().cancel_and_drain(thread_id)
    }

    /// Record that the currently running turn on `thread_id` was preempted so the next turn receives the interruption system hint.
    pub fn mark_next_turn_preempted(&self, thread_id: &str) {
        self.lock().mark_next_turn_preempted(thread_id);
    }

    /// Consume and return whether the prior turn on `thread_id` was preempted by a user message.
    pub fn take_turn_preempted(&self, thread_id: &str) -> bool {
        self.lock().take_turn_preempted(thread_id)
    }

    /// Whether a worker is currently running or draining turns for `thread_id`.
    pub fn is_thread_claimed(&self, thread_id: &str) -> bool {
        self.lock().claimed.contains_key(thread_id)
    }

    /// Wait until `thread_id` has no running or queued group turns.
    pub async fn wait_for_thread_idle(&self, thread_id: &str) {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if !self.lock().claimed.contains_key(thread_id) {
                return;
            }
            released.await;
        }
    }

    /// Test seam: wait until all queued group turns finish.
    pub async fn flush(&self) {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self.lock().is_idle() {
                return;
            }
            released.await;
        }
    }

    async fn run_worker(self: Arc<Self>, state: Arc<RuntimeApiState>, thread_id: String) {
        let mut guard = WorkerClaim {
            hub: &self,
            thread_id: &thread_id,
            released: false,
        };
        loop {
            if state.is_shutting_down() {
                // Leave remaining queued turns in SQLite (`status = 'queued'`) for next startup.
                let _ = self.lock().abandon(&thread_id);
                guard.released = true;
                break;
            }
            let next = self.lock().next_or_release(&thread_id);
            let Some(prepared) = next else {
                guard.released = true;
                break;
            };
            let turn_id = prepared.turn_id.clone();
            let user_message_id = prepared.user_message_id.clone();
            let trace = TurnTrace::with_turn_id(turn_id.clone());
            trace.log_start(
                TurnKind::Group,
                Some(prepared.thread_id.as_str()),
                prepared.body.message.len(),
            );
            // Bounded wait: the per-thread queue is capped at admission, and the turn stays
            // `queued` (not claimed) until a global turn slot frees.
            let turn_slot = tokio::select! {
                slot = state.acquire_turn_permit() => slot,
                _ = state.lifecycle().wait_for_shutdown() => {
                    let _ = self.lock().abandon(&thread_id);
                    guard.released = true;
                    break;
                }
            };
            if state.is_shutting_down() {
                let _ = self.lock().abandon(&thread_id);
                guard.released = true;
                break;
            }
            let in_flight = state.lifecycle().begin_in_flight_work();
            let state_for_turn = Arc::clone(&state);
            #[cfg(feature = "test-seams")]
            let panic_turn = self.should_panic_this_turn();
            let turn_task = tokio::spawn(async move {
                let _slot = turn_slot;
                #[cfg(feature = "test-seams")]
                if panic_turn {
                    // Claim the turn in SQLite first so it is in `running` state when the panic hits.
                    let claim_thread = prepared.thread_id.clone();
                    let _ = state_for_turn
                        .call_store(move |store| store.claim_next_queued_group_turn(&claim_thread))
                        .await;
                    panic!("injected group turn worker panic");
                }
                execute_prepared_group_turn(state_for_turn, prepared, trace).await
            });
            in_flight.register_abort_handle(turn_task.abort_handle());
            let task_res = turn_task.await;
            drop(in_flight);

            let http_outcome = match task_res {
                Ok(result) => match &result {
                    TurnIngressResult::Ok(success) => http_outcome_from_one_turn(&success.outcome),
                    TurnIngressResult::StorePrecondition(_) => HttpTurnOutcome::StorePrecondition,
                    TurnIngressResult::Persist(_) => HttpTurnOutcome::Persist,
                    TurnIngressResult::TurnInProgress => HttpTurnOutcome::TurnInProgress,
                    TurnIngressResult::RuntimeBusy => HttpTurnOutcome::RuntimeBusy,
                },
                Err(join_err) if join_err.is_cancelled() && state.is_shutting_down() => {
                    // Drain deadline expired; `shutdown_with_timeout` will recover interrupted turns.
                    let _ = self.lock().abandon(&thread_id);
                    guard.released = true;
                    break;
                }
                Err(join_err) => {
                    let detail = join_error_detail(&join_err);
                    let (failures, _should_restart) = state
                        .lifecycle()
                        .record_worker_panic(SupervisedWorkerKind::GroupTurnWorkers, &detail);
                    tracing::error!(
                        thread_id = %thread_id,
                        turn_id = %turn_id,
                        consecutive_failures = failures,
                        error = %detail,
                        "group turn panicked; marking turn failed and continuing thread queue"
                    );
                    if state.has_sqlite_store() {
                        let fail_thread = thread_id.clone();
                        let fail_turn = turn_id.clone();
                        let fail_user = user_message_id.clone();
                        let _ = state
                            .call_store(move |store| {
                                let _ = store.mark_user_message_turn_status(
                                    &fail_thread,
                                    &fail_user,
                                    USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED,
                                );
                                store.fail_turn(
                                    &fail_turn,
                                    USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED,
                                    true,
                                )
                            })
                            .await;
                    }
                    HttpTurnOutcome::Persist
                }
            };
            crate::turns::publish_turn_completed_with_outbox(
                &state,
                &thread_id,
                &turn_id,
                http_outcome,
            )
            .await;
        }
        drop(guard);
        self.released.notify_waiters();
    }
}

/// Releases the thread claim if the worker unwinds mid-turn, so the thread is not stuck forever.
struct WorkerClaim<'a> {
    hub: &'a GroupTurnQueueHub,
    thread_id: &'a str,
    released: bool,
}

impl Drop for WorkerClaim<'_> {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let dropped = self.hub.lock().abandon(self.thread_id);
        tracing::error!(
            thread_id = self.thread_id,
            dropped_pending_turns = dropped,
            "group turn worker aborted; thread claim released"
        );
        self.hub.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_push_on_an_idle_thread_starts_a_worker() {
        let mut queues: ThreadQueues<u32> = ThreadQueues::default();
        let first = queues.push("t1", 1);
        let second = queues.push("t1", 2);
        assert_eq!(
            first,
            PushOutcome {
                queue_position: 0,
                start_worker: true
            }
        );
        assert_eq!(
            second,
            PushOutcome {
                queue_position: 1,
                start_worker: false
            },
            "a second push while the thread is claimed must not start another worker"
        );
    }

    #[test]
    fn running_job_is_not_counted_in_queue_position() {
        let mut queues: ThreadQueues<u32> = ThreadQueues::default();
        queues.push("t1", 1);
        assert_eq!(queues.next_or_release("t1"), Some(1));
        let while_running = queues.push("t1", 2);
        assert_eq!(
            while_running,
            PushOutcome {
                queue_position: 0,
                start_worker: false
            }
        );
    }

    #[test]
    fn worker_releases_thread_atomically_when_queue_drains() {
        let mut queues: ThreadQueues<u32> = ThreadQueues::default();
        queues.push("t1", 1);
        assert_eq!(queues.next_or_release("t1"), Some(1));
        assert_eq!(queues.next_or_release("t1"), None);
        assert!(queues.is_idle(), "drained thread must be released");
        let after = queues.push("t1", 3);
        assert!(after.start_worker, "released thread needs a fresh worker");
    }

    #[test]
    fn threads_are_independent() {
        let mut queues: ThreadQueues<u32> = ThreadQueues::default();
        assert!(queues.push("t1", 1).start_worker);
        assert!(queues.push("t2", 2).start_worker);
        assert_eq!(queues.next_or_release("t2"), Some(2));
        assert_eq!(queues.next_or_release("t2"), None);
        assert!(!queues.is_idle(), "t1 still claimed");
    }
}
