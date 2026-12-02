//! Dream worker over durable jobs (`agent_dream_job`): debounced, retried with backoff, and run
//! only while the agent has no turn in flight.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::agent_activity::AgentActivity;
use crate::agent_loop::{ByokCredentials, OneTurnLlmBackend, StubByokProvider};
use crate::agent_memory_dream::{
    DreamError, DreamRunOutcome, DreamRunReport, llm_dream_planner,
    run_dream_for_agent_with_service,
};
use crate::api_state::RuntimeApiState;
use crate::clock::{Clock, SystemClock, unix_millis};
use crate::dream_jobs::{DreamJobOutcome, DreamJobPolicy, DreamJobRow, DreamTrigger, on_enqueue};
use crate::ids::AgentId;
use crate::openai_compat::OpenAiCompatProvider;
use crate::store::{SqliteStore, StoreError};
use crate::store_service::SqliteService;
use krewos_events::{AGENT_DETAIL_DREAMING, AgentState, AgentStatus, RuntimeEvent};

/// Sleep cap with no pending job (enqueues wake the worker immediately).
const IDLE_RECHECK: Duration = Duration::from_secs(3_600);

/// After a failed claim, do not retry that agent until this backoff elapses.
const CLAIM_FAILURE_BACKOFF: Duration = Duration::from_secs(1);

/// When work is overdue but no dream started, avoid a zero sleep hot loop.
const OVERDUE_WORKER_SLEEP: Duration = Duration::from_secs(1);

#[derive(Default)]
struct DreamClaimScheduling {
    retry_after_ms: Mutex<HashMap<String, i64>>,
}

impl DreamClaimScheduling {
    fn blocks_claim(&self, agent_id: &str, now_ms: i64) -> bool {
        self.retry_after_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(agent_id)
            .is_some_and(|until| *until > now_ms)
    }

    fn record_failure(&self, agent_id: &str, now_ms: i64) {
        let until = now_ms.saturating_add(millis(CLAIM_FAILURE_BACKOFF));
        self.retry_after_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(agent_id.to_string(), until);
    }

    fn clear_backoff(&self, agent_id: &str) {
        self.retry_after_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(agent_id);
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Dream scheduling owned by one [`RuntimeApiState`] (no process-global queue).
pub struct DreamRuntime {
    activity: Arc<AgentActivity>,
    wake: Notify,
    clock: Arc<dyn Clock>,
    policy: DreamJobPolicy,
    claim: DreamClaimScheduling,
    #[cfg(feature = "test-seams")]
    panic_next_pass_count: std::sync::atomic::AtomicU32,
}

impl Default for DreamRuntime {
    fn default() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }
}

impl DreamRuntime {
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self::with_activity_and_clock(Arc::default(), clock)
    }

    /// Share `activity` (normally the event bus' tracker, which execution scopes hold) so dreams
    /// defer to every live execution of an agent, not only to admitted turns.
    pub fn with_activity_and_clock(activity: Arc<AgentActivity>, clock: Arc<dyn Clock>) -> Self {
        Self {
            activity,
            wake: Notify::new(),
            clock,
            policy: DreamJobPolicy::default(),
            claim: DreamClaimScheduling::default(),
            #[cfg(feature = "test-seams")]
            panic_next_pass_count: std::sync::atomic::AtomicU32::new(0),
        }
    }

    pub fn activity(&self) -> &Arc<AgentActivity> {
        &self.activity
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn policy(&self) -> &DreamJobPolicy {
        &self.policy
    }

    pub(crate) fn notify_wake(&self) {
        self.wake.notify_one();
    }

    #[cfg(feature = "test-seams")]
    pub(crate) fn inject_pass_panics(&self, count: u32) {
        self.panic_next_pass_count.store(count, Ordering::SeqCst);
        self.notify_wake();
    }

    #[cfg(feature = "test-seams")]
    fn should_panic_this_pass(&self) -> bool {
        let mut cur = self.panic_next_pass_count.load(Ordering::SeqCst);
        while cur > 0 {
            match self.panic_next_pass_count.compare_exchange_weak(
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

    fn now_ms(&self) -> i64 {
        unix_millis(self.clock.now())
    }
}

fn dream_llm_backend(state: &RuntimeApiState) -> OneTurnLlmBackend {
    if state.ingress_uses_stub_llm() {
        return OneTurnLlmBackend::Stub(StubByokProvider::with_reply("dream-stub"));
    }
    if let Some(config) = state.dream_openai_compat_config() {
        let dream_cfg = config
            .clone()
            .with_max_retries(crate::openai_compat::LLM_DREAM_MAX_RETRIES.min(config.max_retries));
        return OneTurnLlmBackend::OpenAiCompatible(OpenAiCompatProvider::new(dream_cfg));
    }
    OneTurnLlmBackend::Stub(StubByokProvider::with_reply("dream-stub"))
}

fn configured_byok(state: &RuntimeApiState) -> Option<ByokCredentials> {
    state
        .server_byok()
        .cloned()
        .filter(|credentials| !credentials.api_key().is_empty())
}

pub(crate) fn enqueue_dream_in_store(
    store: &SqliteStore,
    runtime: &DreamRuntime,
    agent: &AgentId,
    trigger: DreamTrigger,
) -> Result<(Option<DreamJobRow>, i64), StoreError> {
    let now_ms = runtime.now_ms();
    let existing = store.get_dream_job(agent)?;
    match on_enqueue(agent, existing.as_ref(), trigger, now_ms, runtime.policy()) {
        Some(row) => {
            store.put_dream_job(&row)?;
            Ok((Some(row), now_ms))
        }
        None => Ok((None, now_ms)),
    }
}

pub(crate) fn log_dream_enqueue(
    agent: &AgentId,
    trigger: DreamTrigger,
    updated: Option<&DreamJobRow>,
    now_ms: i64,
) {
    match updated {
        Some(row) => tracing::debug!(
            agent_id = %agent,
            trigger = trigger.as_str(),
            status = row.status.as_str(),
            due_at_ms = row.due_at_ms,
            due_in_ms = row.due_at_ms.saturating_sub(now_ms),
            rerun = row.rerun,
            "dream.enqueue"
        ),
        None => tracing::debug!(
            agent_id = %agent,
            trigger = trigger.as_str(),
            status = "unchanged",
            "dream.enqueue"
        ),
    }
}

/// Request a dream after a turn the agent took part in (debounced, durable).
pub fn enqueue_dream_for_agent(state: &RuntimeApiState, agent_id: &str) {
    enqueue_dream(state, agent_id, DreamTrigger::Turn);
}

/// Request a dream for `agent_id`; coalesces with any pending job of that agent.
pub fn enqueue_dream(state: &RuntimeApiState, agent_id: &str, trigger: DreamTrigger) {
    let Some(agent) = AgentId::parse(agent_id) else {
        return;
    };
    if !state.has_sqlite_store() || state.is_shutting_down() {
        return;
    }
    let runtime = Arc::clone(state.dream_runtime());
    let agent_for_store = agent.clone();
    let result = state.call_store_blocking(move |store| {
        enqueue_dream_in_store(store, &runtime, &agent_for_store, trigger)
    });
    match result {
        Ok((updated, now_ms)) => {
            log_dream_enqueue(&agent, trigger, updated.as_ref(), now_ms);
            state.dream_runtime().notify_wake();
        }
        Err(err) => {
            tracing::warn!(agent_id = %agent, trigger = trigger.as_str(), error = %err, "dream.enqueue_failed")
        }
    }
}

/// Background worker: runs due jobs, then sleeps until the next due time, an enqueue, or an
/// agent becoming idle. Jobs left `running` by a crash are reset first.
pub fn spawn_dream_worker(state: RuntimeApiState) -> JoinHandle<()> {
    use crate::supervision::{SupervisedWorkerKind, spawn_supervised_worker};
    spawn_supervised_worker(
        state,
        SupervisedWorkerKind::DreamWorker,
        |state| async move {
            if state.has_sqlite_store() {
                let reset = state
                    .call_store(|store| store.reset_running_dream_jobs())
                    .await;
                if let Err(err) = reset {
                    tracing::warn!(error = %err, "dream.reset_running_failed");
                }
            }
            let runtime = Arc::clone(state.dream_runtime());
            let mut idle_sub = runtime.activity.subscribe_idle();
            while !state.is_shutting_down() {
                #[cfg(feature = "test-seams")]
                if runtime.should_panic_this_pass() {
                    panic!("injected dream worker pass panic");
                }
                idle_sub.mark_seen();
                let worker_state = state.clone();
                let (next_due, started_dream) = match tokio::task::spawn_blocking(move || {
                    run_due_dream_jobs_pass(&worker_state)
                })
                .await
                {
                    Ok(pair) => pair,
                    Err(join_err) if join_err.is_panic() => {
                        std::panic::resume_unwind(join_err.into_panic());
                    }
                    Err(join_err) => {
                        tracing::error!(error = %join_err, "dream task cancelled");
                        break;
                    }
                };
                if state.is_shutting_down() {
                    break;
                }
                let now_ms = runtime.now_ms();
                let sleep_for = worker_sleep_after_pass(next_due, started_dream, now_ms);
                tracing::debug!(
                    next_due_ms = next_due,
                    started_dream,
                    sleep_ms = sleep_for.as_millis() as u64,
                    "dream.sleep"
                );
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
                let _ = state
                    .call_store(|store| store.reset_running_dream_jobs())
                    .await;
            }
        },
    )
}

pub(crate) fn worker_sleep_after_pass(
    next_due: Option<i64>,
    started_dream: bool,
    now_ms: i64,
) -> Duration {
    crate::supervision::scheduled_worker_sleep_after_pass(
        next_due,
        started_dream,
        now_ms,
        IDLE_RECHECK,
        OVERDUE_WORKER_SLEEP,
    )
}

/// Run every due job whose agent is idle; returns the next pending due time (ms since epoch).
pub fn run_due_dream_jobs_blocking(state: &RuntimeApiState) -> Option<i64> {
    run_due_dream_jobs_pass(state).0
}

pub(crate) fn run_due_dream_jobs_pass(state: &RuntimeApiState) -> (Option<i64>, bool) {
    let now_ms = state.dream_runtime().now_ms();
    run_dream_jobs_due_by(state, now_ms)
}

/// Integration tests: run every pending job now, ignoring debounce and backoff due times.
pub fn dream_worker_drain_once_blocking(state: &RuntimeApiState) {
    run_dream_jobs_due_by(state, i64::MAX);
}

/// Earliest pending due time among agents that are not mid-turn, plus busy pending rows skipped.
fn next_dream_due_among_idle_agents(
    store: &SqliteStore,
    activity: &AgentActivity,
) -> (Option<i64>, Vec<(AgentId, i64)>) {
    match store.list_pending_dream_jobs() {
        Ok(rows) => {
            let mut min_due: Option<i64> = None;
            let mut busy_skipped = Vec::new();
            for row in rows {
                if activity.has_turn_in_flight(row.agent.as_str()) {
                    busy_skipped.push((row.agent, row.due_at_ms));
                } else {
                    min_due = Some(min_due.map_or(row.due_at_ms, |cur| cur.min(row.due_at_ms)));
                }
            }
            (min_due, busy_skipped)
        }
        Err(err) => {
            tracing::warn!(error = %err, "dream.list_pending_failed");
            (None, Vec::new())
        }
    }
}

fn run_dream_jobs_due_by(state: &RuntimeApiState, due_by_ms: i64) -> (Option<i64>, bool) {
    if state.is_shutting_down() {
        return (None, false);
    }
    let Ok(service) = state.sqlite_service() else {
        return (None, false);
    };
    let runtime = state.dream_runtime();
    let now_ms = runtime.now_ms();
    let due = match service.execute_blocking(move |store| store.list_due_dream_jobs(due_by_ms)) {
        Ok(due) => due,
        Err(err) => {
            tracing::warn!(error = %err, "dream.list_due_failed");
            return (None, false);
        }
    };
    let mut started_dream = false;
    let mut logged_busy = HashSet::new();
    for row in due {
        if state.is_shutting_down() {
            break;
        }
        let agent_id = row.agent.as_str();
        if runtime.activity().has_turn_in_flight(agent_id) {
            tracing::debug!(
                agent_id = %row.agent,
                reason = "agent_busy",
                due_at_ms = row.due_at_ms,
                "dream.defer"
            );
            logged_busy.insert(row.agent);
            continue;
        }
        if runtime.claim.blocks_claim(agent_id, now_ms) {
            tracing::debug!(
                agent_id = %row.agent,
                reason = "claim_backoff",
                due_at_ms = row.due_at_ms,
                "dream.defer"
            );
            continue;
        }
        let _in_flight = state.lifecycle().begin_in_flight_work();
        let claim_agent = row.agent.clone();
        let claimed =
            match service.execute_blocking(move |store| store.claim_dream_job(&claim_agent)) {
                Ok(Some(claimed)) => {
                    runtime.claim.clear_backoff(agent_id);
                    claimed
                }
                Ok(None) => continue,
                Err(err) => {
                    runtime.claim.record_failure(agent_id, now_ms);
                    tracing::warn!(agent_id = %row.agent, error = %err, "dream.claim_failed");
                    continue;
                }
            };
        started_dream = true;
        let started = Instant::now();
        let (outcome, report) = run_claimed_dream(state, &service, claimed.agent());
        log_dream_job(
            claimed.agent(),
            claimed.attempt(),
            &outcome,
            &report,
            started,
        );
        let agent = claimed.agent().clone();
        let finish_now_ms = runtime.now_ms();
        let policy = *runtime.policy();
        if let Err(err) = service
            .execute_blocking(move |store| claimed.finish(store, &outcome, finish_now_ms, &policy))
        {
            tracing::warn!(agent_id = %agent, error = %err, "dream.finish_failed");
        }
    }
    let activity = Arc::clone(runtime.activity());
    let (next_due, busy_skipped) = service
        .execute_blocking(move |store| Ok(next_dream_due_among_idle_agents(store, &activity)))
        .unwrap_or((None, Vec::new()));
    for (agent, due_at_ms) in busy_skipped {
        if !logged_busy.contains(&agent) {
            tracing::debug!(
                agent_id = %agent,
                reason = "agent_busy",
                due_at_ms,
                "dream.defer"
            );
        }
    }
    (next_due, started_dream)
}

fn run_claimed_dream(
    state: &RuntimeApiState,
    service: &SqliteService,
    agent: &AgentId,
) -> (DreamJobOutcome, DreamRunReport) {
    let Some(byok) = configured_byok(state) else {
        return (DreamJobOutcome::NotConfigured, DreamRunReport::default());
    };
    let announced = Arc::new(AtomicBool::new(false));
    let announced_status = |state_after: AgentState| {
        let announced = Arc::clone(&announced);
        let bus = state.event_bus().clone();
        let agent_id = agent.as_str().to_string();
        move || {
            if announced.load(Ordering::SeqCst) {
                bus.publish(dream_status(&agent_id, state_after));
            }
        }
    };
    let Some(slot) = state
        .dream_runtime()
        .activity()
        .try_begin_dream_with_resume(
            agent.as_str(),
            announced_status(AgentState::Idle),
            announced_status(AgentState::Dreaming),
        )
    else {
        return (DreamJobOutcome::AgentBusy, DreamRunReport::default());
    };
    let llm = dream_llm_backend(state);
    let outcome = run_dream_for_agent_with_service(
        service,
        agent,
        state.clock().now(),
        llm_dream_planner(&llm, &byok),
        || {
            announced.store(true, Ordering::SeqCst);
            state
                .event_bus()
                .publish(dream_status(agent.as_str(), AgentState::Dreaming));
        },
    );
    drop(slot);
    match outcome {
        DreamRunOutcome::NothingToDo => (DreamJobOutcome::NothingToDo, DreamRunReport::default()),
        DreamRunOutcome::Applied(report) => (
            DreamJobOutcome::Applied {
                more: report.deferred_lines > 0,
            },
            report,
        ),
        DreamRunOutcome::Failed {
            report,
            error: DreamError::Conflict,
        } => (DreamJobOutcome::Conflict, report),
        DreamRunOutcome::Failed { report, error } => {
            (DreamJobOutcome::Failed { code: error.code() }, report)
        }
    }
}

/// One `dream.job` line per run: ids, counts and codes only (never memory or summary text).
/// Expected no-ops (`nothing_to_do`, `agent_busy`) log at DEBUG: a burst of turns often finds
/// nothing new to consolidate.
fn log_dream_job(
    agent: &AgentId,
    attempt: u32,
    outcome: &DreamJobOutcome,
    report: &DreamRunReport,
    started: Instant,
) {
    let (error_code, quiet) = match outcome {
        DreamJobOutcome::Failed { code } => (*code, false),
        DreamJobOutcome::NothingToDo | DreamJobOutcome::AgentBusy => ("", true),
        DreamJobOutcome::Applied { .. }
        | DreamJobOutcome::Conflict
        | DreamJobOutcome::NotConfigured => ("", false),
    };
    macro_rules! dream_job_event {
        ($level:expr) => {
            tracing::event!(
                $level,
                agent_id = %agent,
                attempt,
                outcome = outcome.as_str(),
                error_code,
                passes = report.passes_applied,
                sources_thread = report.sources_thread,
                sources_peer = report.sources_peer,
                ops_applied = report.ops_applied,
                ops_dropped = report.ops_dropped,
                evicted = report.evicted,
                lines = report.lines,
                deferred = report.deferred_lines,
                revision = report.revision.map(|revision| revision.get()),
                duration_ms = started.elapsed().as_millis() as u64,
                "dream.job"
            )
        };
    }
    if quiet {
        dream_job_event!(tracing::Level::DEBUG);
    } else {
        dream_job_event!(tracing::Level::INFO);
    }
}

/// Dream presence for one agent; dreams belong to no thread.
fn dream_status(agent_id: &str, state: AgentState) -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state,
        detail: AGENT_DETAIL_DREAMING.into(),
        ..Default::default()
    })
    .with_agent_scope(agent_id, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai_compat::OpenAiCompatConfig;
    use crate::tool_bus::RuntimeEventBus;

    fn model_of(backend: &OneTurnLlmBackend) -> Option<&str> {
        match backend {
            OneTurnLlmBackend::OpenAiCompatible(provider) => Some(provider.config().model.as_str()),
            OneTurnLlmBackend::Stub(_) => None,
        }
    }

    #[test]
    fn overdue_idle_pass_without_a_dream_floors_worker_sleep_to_one_second() {
        let now_ms = 1_000_000_i64;
        assert_eq!(
            worker_sleep_after_pass(Some(now_ms - 1), false, now_ms),
            OVERDUE_WORKER_SLEEP
        );
        assert_eq!(
            worker_sleep_after_pass(Some(now_ms - 1), true, now_ms),
            Duration::ZERO
        );
    }

    #[test]
    fn dreams_use_the_dedicated_model_when_configured() {
        let base = RuntimeApiState::new(RuntimeEventBus::new()).with_openai_compat_config(
            OpenAiCompatConfig::new("https://llm.example.test/v1", "turn-model"),
        );
        assert_eq!(model_of(&dream_llm_backend(&base)), Some("turn-model"));
        let dedicated = base.with_dream_openai_compat_config(OpenAiCompatConfig::new(
            "https://llm.example.test/v1",
            "cheap-model",
        ));
        assert_eq!(
            model_of(&dream_llm_backend(&dedicated)),
            Some("cheap-model")
        );
    }
}
