//! Durable dream jobs: one row per agent in `agent_dream_job`, scheduled by a pure policy.
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> pending: enqueue (debounced)
//!     pending --> running: claim (due, agent idle)
//!     running --> [*]: applied / nothing to do
//!     running --> pending: more sources, conflict, re-requested, failure (backoff)
//!     running --> parked: too many failures
//!     parked --> pending: turn enqueue (cron never revives)
//! ```

use std::time::Duration;

use crate::ids::AgentId;
use crate::store::{SqliteStore, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DreamJobStatus {
    Pending,
    Running,
    Parked,
}

impl DreamJobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Parked => "parked",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "parked" => Some(Self::Parked),
            _ => None,
        }
    }
}

/// Persisted job state of one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamJobRow {
    pub agent: AgentId,
    pub status: DreamJobStatus,
    pub due_at_ms: i64,
    pub first_requested_at_ms: i64,
    pub attempts: u32,
    pub conflicts: u32,
    /// A new request arrived while the job was running: run again after it.
    pub rerun: bool,
    /// Stable error code of the last failure (never bodies).
    pub last_error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DreamTrigger {
    /// A turn the agent took part in completed (revives parked jobs).
    Turn,
}

impl DreamTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DreamJobPolicy {
    /// Quiet period after the last request before a dream starts.
    pub debounce: Duration,
    /// Upper bound on debouncing since the first pending request.
    pub max_delay: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Failures (attempts) before the job parks.
    pub max_attempts: u32,
    /// Consecutive revision conflicts retried immediately before they count as failures.
    pub max_conflicts: u32,
}

impl Default for DreamJobPolicy {
    fn default() -> Self {
        Self {
            debounce: Duration::from_secs(30),
            max_delay: Duration::from_secs(300),
            backoff_base: Duration::from_secs(60),
            backoff_max: Duration::from_secs(3_600),
            max_attempts: 6,
            max_conflicts: 5,
        }
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

impl DreamJobPolicy {
    /// Delay before retry number `attempts` (1-based): base · 2^(attempts−1), capped.
    pub fn backoff(&self, attempts: u32) -> Duration {
        let exponent = attempts.saturating_sub(1).min(20);
        self.backoff_base
            .saturating_mul(1u32 << exponent)
            .min(self.backoff_max)
    }

    fn debounced_due(&self, first_requested_at_ms: i64, now_ms: i64) -> i64 {
        now_ms
            .saturating_add(millis(self.debounce))
            .min(first_requested_at_ms.saturating_add(millis(self.max_delay)))
    }
}

/// Result of one claimed run, as the scheduler sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamJobOutcome {
    /// Every planned pass applied; `more` when sources were deferred by the pass budget.
    Applied {
        more: bool,
    },
    NothingToDo,
    /// A turn started before the dream slot was taken: retry when the agent is idle.
    AgentBusy,
    /// Memory changed during the dream (revision CAS).
    Conflict,
    /// Credentials or store missing: retry slowly without counting an attempt.
    NotConfigured,
    /// LLM / ops / store failure with its stable code.
    Failed {
        code: &'static str,
    },
}

impl DreamJobOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Applied { .. } => "applied",
            Self::NothingToDo => "nothing_to_do",
            Self::AgentBusy => "agent_busy",
            Self::Conflict => "conflict",
            Self::NotConfigured => "not_configured",
            Self::Failed { .. } => "failed",
        }
    }
}

fn fresh(agent: &AgentId, now_ms: i64, policy: &DreamJobPolicy) -> DreamJobRow {
    DreamJobRow {
        agent: agent.clone(),
        status: DreamJobStatus::Pending,
        due_at_ms: policy.debounced_due(now_ms, now_ms),
        first_requested_at_ms: now_ms,
        attempts: 0,
        conflicts: 0,
        rerun: false,
        last_error_code: None,
    }
}

/// New row after a request; `None` = leave the stored row untouched.
pub fn on_enqueue(
    agent: &AgentId,
    existing: Option<&DreamJobRow>,
    trigger: DreamTrigger,
    now_ms: i64,
    policy: &DreamJobPolicy,
) -> Option<DreamJobRow> {
    let Some(row) = existing else {
        return Some(fresh(agent, now_ms, policy));
    };
    match (row.status, trigger) {
        (DreamJobStatus::Pending, _) => {
            let due = policy.debounced_due(row.first_requested_at_ms, now_ms);
            // Never pull a backoff earlier: a retry delay outlives new requests.
            let due_at_ms = row.due_at_ms.max(due);
            (due_at_ms != row.due_at_ms).then(|| DreamJobRow {
                due_at_ms,
                ..row.clone()
            })
        }
        (DreamJobStatus::Running, _) => (!row.rerun).then(|| DreamJobRow {
            rerun: true,
            ..row.clone()
        }),
        (DreamJobStatus::Parked, DreamTrigger::Turn) => Some(fresh(agent, now_ms, policy)),
    }
}

/// Row after a claimed run finished; `None` = delete the job (nothing left to do).
pub fn on_finish(
    row: &DreamJobRow,
    outcome: &DreamJobOutcome,
    now_ms: i64,
    policy: &DreamJobPolicy,
) -> Option<DreamJobRow> {
    let pending = |due_at_ms: i64| DreamJobRow {
        status: DreamJobStatus::Pending,
        due_at_ms,
        rerun: false,
        ..row.clone()
    };
    let failure = |code: &str, attempts: u32| {
        let mut next = pending(now_ms.saturating_add(millis(policy.backoff(attempts))));
        next.attempts = attempts;
        next.last_error_code = Some(code.to_string());
        if attempts >= policy.max_attempts {
            next.status = DreamJobStatus::Parked;
        }
        next
    };
    match outcome {
        DreamJobOutcome::Applied { more: false } | DreamJobOutcome::NothingToDo => {
            row.rerun.then(|| fresh(&row.agent, now_ms, policy))
        }
        DreamJobOutcome::Applied { more: true } => {
            let mut next = pending(now_ms);
            next.attempts = 0;
            next.conflicts = 0;
            next.last_error_code = None;
            Some(next)
        }
        DreamJobOutcome::AgentBusy => Some(pending(row.due_at_ms)),
        DreamJobOutcome::Conflict => {
            let conflicts = row.conflicts.saturating_add(1);
            if conflicts > policy.max_conflicts {
                let mut next = failure("conflict", row.attempts.saturating_add(1));
                next.conflicts = 0;
                Some(next)
            } else {
                let mut next = pending(now_ms);
                next.conflicts = conflicts;
                Some(next)
            }
        }
        DreamJobOutcome::NotConfigured => {
            let mut next = pending(now_ms.saturating_add(millis(policy.backoff_max)));
            next.last_error_code = Some("not_configured".into());
            Some(next)
        }
        DreamJobOutcome::Failed { code } => Some(failure(code, row.attempts.saturating_add(1))),
    }
}

/// A job the worker owns (status `running`); only this type can finish a run.
#[derive(Debug)]
pub struct ClaimedDreamJob {
    row: DreamJobRow,
}

impl ClaimedDreamJob {
    pub(crate) fn new(row: DreamJobRow) -> Self {
        Self { row }
    }

    pub fn agent(&self) -> &AgentId {
        &self.row.agent
    }

    /// 1-based number of this attempt (for logs).
    pub fn attempt(&self) -> u32 {
        self.row.attempts.saturating_add(1)
    }

    /// Persist the next state (or delete the job). Re-reads the row first: a request may have
    /// set `rerun` while the dream ran.
    pub fn finish(
        self,
        store: &SqliteStore,
        outcome: &DreamJobOutcome,
        now_ms: i64,
        policy: &DreamJobPolicy,
    ) -> Result<(), StoreError> {
        let current = store.get_dream_job(&self.row.agent)?.unwrap_or(self.row);
        match on_finish(&current, outcome, now_ms, policy) {
            Some(next) => store.put_dream_job(&next),
            None => store.delete_dream_job(&current.agent),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000;

    fn agent() -> AgentId {
        AgentId::parse("nova").expect("id")
    }

    fn policy() -> DreamJobPolicy {
        DreamJobPolicy::default()
    }

    fn running(row: DreamJobRow) -> DreamJobRow {
        DreamJobRow {
            status: DreamJobStatus::Running,
            ..row
        }
    }

    #[test]
    fn first_request_is_debounced() {
        let row = on_enqueue(&agent(), None, DreamTrigger::Turn, 100 * S, &policy()).expect("row");
        assert_eq!(row.status, DreamJobStatus::Pending);
        assert_eq!(row.due_at_ms, 130 * S);
    }

    #[test]
    fn repeated_requests_push_the_due_time_but_never_past_max_delay() {
        let p = policy();
        let first = on_enqueue(&agent(), None, DreamTrigger::Turn, 0, &p).expect("first");
        let later =
            on_enqueue(&agent(), Some(&first), DreamTrigger::Turn, 20 * S, &p).expect("pushed");
        assert_eq!(later.due_at_ms, 50 * S);
        let much_later =
            on_enqueue(&agent(), Some(&later), DreamTrigger::Turn, 290 * S, &p).expect("capped");
        assert_eq!(
            much_later.due_at_ms,
            300 * S,
            "bounded by first + max_delay"
        );
        assert_eq!(much_later.first_requested_at_ms, 0);
    }

    #[test]
    fn backoff_is_exponential_and_capped() {
        let p = policy();
        assert_eq!(p.backoff(1), Duration::from_secs(60));
        assert_eq!(p.backoff(2), Duration::from_secs(120));
        assert_eq!(p.backoff(4), Duration::from_secs(480));
        assert_eq!(p.backoff(30), Duration::from_secs(3_600));
    }

    #[test]
    fn failures_back_off_then_park() {
        let p = policy();
        let mut row = running(fresh(&agent(), 0, &p));
        for attempt in 1..p.max_attempts {
            let next = on_finish(&row, &DreamJobOutcome::Failed { code: "upstream" }, 0, &p)
                .expect("retry");
            assert_eq!(next.status, DreamJobStatus::Pending);
            assert_eq!(next.attempts, attempt);
            assert_eq!(next.due_at_ms, millis(p.backoff(attempt)));
            assert_eq!(next.last_error_code.as_deref(), Some("upstream"));
            row = running(next);
        }
        let parked =
            on_finish(&row, &DreamJobOutcome::Failed { code: "upstream" }, 0, &p).expect("parked");
        assert_eq!(parked.status, DreamJobStatus::Parked);
    }

    #[test]
    fn a_pending_backoff_is_not_pulled_earlier_by_new_requests() {
        let p = policy();
        let row = on_finish(
            &running(fresh(&agent(), 0, &p)),
            &DreamJobOutcome::Failed { code: "upstream" },
            0,
            &p,
        )
        .expect("backoff");
        assert!(on_enqueue(&agent(), Some(&row), DreamTrigger::Turn, S, &p).is_none());
    }

    #[test]
    fn turn_revives_a_parked_job() {
        let p = policy();
        let parked = DreamJobRow {
            status: DreamJobStatus::Parked,
            attempts: p.max_attempts,
            ..fresh(&agent(), 0, &p)
        };
        let revived =
            on_enqueue(&agent(), Some(&parked), DreamTrigger::Turn, S, &p).expect("revived");
        assert_eq!(
            (revived.status, revived.attempts),
            (DreamJobStatus::Pending, 0)
        );
    }

    #[test]
    fn success_deletes_the_job_unless_it_was_re_requested_or_has_more() {
        let p = policy();
        let row = running(fresh(&agent(), 0, &p));
        assert!(on_finish(&row, &DreamJobOutcome::Applied { more: false }, S, &p).is_none());
        assert!(on_finish(&row, &DreamJobOutcome::NothingToDo, S, &p).is_none());
        let more = on_finish(&row, &DreamJobOutcome::Applied { more: true }, S, &p).expect("more");
        assert_eq!(more.due_at_ms, S, "deferred sources run right away");

        let rerequested =
            on_enqueue(&agent(), Some(&row), DreamTrigger::Turn, S, &p).expect("rerun flag");
        assert!(rerequested.rerun);
        let again = on_finish(
            &rerequested,
            &DreamJobOutcome::Applied { more: false },
            S,
            &p,
        )
        .expect("runs again");
        assert_eq!(
            (again.status, again.rerun),
            (DreamJobStatus::Pending, false)
        );
    }

    #[test]
    fn conflicts_retry_immediately_until_they_count_as_a_failure() {
        let p = policy();
        let mut row = running(fresh(&agent(), 0, &p));
        for n in 1..=p.max_conflicts {
            let next = on_finish(&row, &DreamJobOutcome::Conflict, 5 * S, &p).expect("retry");
            assert_eq!(
                (next.conflicts, next.attempts, next.due_at_ms),
                (n, 0, 5 * S)
            );
            row = running(next);
        }
        let failed = on_finish(&row, &DreamJobOutcome::Conflict, 5 * S, &p).expect("failure");
        assert_eq!((failed.attempts, failed.conflicts), (1, 0));
        assert_eq!(failed.last_error_code.as_deref(), Some("conflict"));
    }

    #[test]
    fn not_configured_waits_without_counting_an_attempt() {
        let p = policy();
        let row = running(fresh(&agent(), 0, &p));
        let next = on_finish(&row, &DreamJobOutcome::NotConfigured, 0, &p).expect("wait");
        assert_eq!(next.attempts, 0);
        assert_eq!(next.due_at_ms, millis(p.backoff_max));
    }

    #[test]
    fn busy_agent_keeps_its_due_time() {
        let p = policy();
        let row = running(fresh(&agent(), 0, &p));
        let next = on_finish(&row, &DreamJobOutcome::AgentBusy, 99 * S, &p).expect("pending");
        assert_eq!(
            (next.status, next.due_at_ms),
            (DreamJobStatus::Pending, row.due_at_ms)
        );
    }
}
