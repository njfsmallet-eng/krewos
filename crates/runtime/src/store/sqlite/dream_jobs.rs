//! `agent_dream_job`: durable dream queue (one row per agent; policy in [`crate::dream_jobs`]).

use rusqlite::{OptionalExtension, params};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};
use crate::dream_jobs::{ClaimedDreamJob, DreamJobRow, DreamJobStatus};
use crate::ids::AgentId;

const DREAM_JOB_DDL: &str = "
CREATE TABLE IF NOT EXISTS agent_dream_job (
    agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'parked')),
    due_at_ms INTEGER NOT NULL,
    first_requested_at_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    conflicts INTEGER NOT NULL DEFAULT 0,
    rerun INTEGER NOT NULL DEFAULT 0 CHECK (rerun IN (0, 1)),
    last_error_code TEXT,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_dream_job_due
    ON agent_dream_job (status, due_at_ms);
";

const JOB_COLUMNS: &str = "agent_id, status, due_at_ms, first_requested_at_ms, attempts, conflicts, rerun, last_error_code";

/// A job is schedulable only while its agent has no `pending` interactive card (`tool_approval_requests`
/// or `vault_secret_requests`): the agent's turn is parked on that card, and dreaming meanwhile
/// would overwrite its presence and consolidate memory around a half-finished turn.
const NO_PENDING_INTERACTIVE_CARD: &str = "NOT EXISTS (
    SELECT 1 FROM tool_approval_requests ap
    WHERE ap.agent_id = agent_dream_job.agent_id AND ap.status = 'pending'
) AND NOT EXISTS (
    SELECT 1 FROM vault_secret_requests vr
    WHERE vr.agent_id = agent_dream_job.agent_id AND vr.status = 'pending'
)";

type JobRow = (String, String, i64, i64, i64, i64, i64, Option<String>);

fn job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
    ))
}

fn job_from_row(row: JobRow) -> Result<DreamJobRow, StoreError> {
    let (agent_id, status, due, first, attempts, conflicts, rerun, last_error_code) = row;
    let corrupt = |what: &str| StoreError::Internal {
        detail: format!("dream job {agent_id}: invalid {what}"),
    };
    Ok(DreamJobRow {
        agent: AgentId::parse(&agent_id).ok_or_else(|| corrupt("agent"))?,
        status: DreamJobStatus::from_db(&status).ok_or_else(|| corrupt("status"))?,
        due_at_ms: due,
        first_requested_at_ms: first,
        attempts: u32::try_from(attempts).unwrap_or(0),
        conflicts: u32::try_from(conflicts).unwrap_or(0),
        rerun: rerun != 0,
        last_error_code,
    })
}

impl SqliteStore {
    pub(super) fn migrate_agent_dream_job(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(DREAM_JOB_DDL)
            .map_err(map_sqlite_error)
    }

    pub fn get_dream_job(&self, agent: &AgentId) -> Result<Option<DreamJobRow>, StoreError> {
        let row = self
            .conn
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM agent_dream_job WHERE agent_id = ?1"),
                [agent.as_str()],
                job_row,
            )
            .optional()
            .map_err(map_sqlite_error)?;
        row.map(job_from_row).transpose()
    }

    /// Insert or replace the job row of `row.agent` (unknown agents are ignored).
    pub fn put_dream_job(&self, row: &DreamJobRow) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.agent_exists(row.agent.as_str())? {
            return Ok(());
        }
        self.conn
            .execute(
                "INSERT INTO agent_dream_job
                     (agent_id, status, due_at_ms, first_requested_at_ms, attempts, conflicts,
                      rerun, last_error_code, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(agent_id) DO UPDATE SET
                     status = excluded.status,
                     due_at_ms = excluded.due_at_ms,
                     first_requested_at_ms = excluded.first_requested_at_ms,
                     attempts = excluded.attempts,
                     conflicts = excluded.conflicts,
                     rerun = excluded.rerun,
                     last_error_code = excluded.last_error_code,
                     updated_at = excluded.updated_at",
                params![
                    row.agent.as_str(),
                    row.status.as_str(),
                    row.due_at_ms,
                    row.first_requested_at_ms,
                    i64::from(row.attempts),
                    i64::from(row.conflicts),
                    i64::from(row.rerun),
                    row.last_error_code.as_deref(),
                    now_rfc3339_z(),
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }

    pub fn delete_dream_job(&self, agent: &AgentId) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.conn
            .execute(
                "DELETE FROM agent_dream_job WHERE agent_id = ?1",
                [agent.as_str()],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }

    /// Pending jobs due at `now_ms`, earliest first (agents awaiting an interactive card are skipped).
    pub fn list_due_dream_jobs(&self, now_ms: i64) -> Result<Vec<DreamJobRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {JOB_COLUMNS} FROM agent_dream_job
                 WHERE status = 'pending' AND due_at_ms <= ?1 AND {NO_PENDING_INTERACTIVE_CARD}
                 ORDER BY due_at_ms, agent_id"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([now_ms], job_row)
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// Every schedulable pending job, earliest due first (worker sleep among idle agents).
    pub fn list_pending_dream_jobs(&self) -> Result<Vec<DreamJobRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {JOB_COLUMNS} FROM agent_dream_job
                 WHERE status = 'pending' AND {NO_PENDING_INTERACTIVE_CARD}
                 ORDER BY due_at_ms, agent_id"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([], job_row)
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        rows.into_iter().map(job_from_row).collect()
    }

    /// Earliest due time among schedulable pending jobs (worker sleep target).
    pub fn next_dream_job_due_at_ms(&self) -> Result<Option<i64>, StoreError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT MIN(due_at_ms) FROM agent_dream_job
                     WHERE status = 'pending' AND {NO_PENDING_INTERACTIVE_CARD}"
                ),
                [],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map_err(map_sqlite_error)
    }

    /// Mark a pending job running; `None` when it is no longer pending (claimed or removed) or its
    /// agent now awaits an interactive card.
    pub fn claim_dream_job(&self, agent: &AgentId) -> Result<Option<ClaimedDreamJob>, StoreError> {
        #[cfg(feature = "test-seams")]
        self.test_seam_check_dream_claim(agent)?;
        self.fail_closed_if_database_not_writable()?;
        let changed = self
            .conn
            .execute(
                &format!(
                    "UPDATE agent_dream_job SET status = 'running', updated_at = ?2
                     WHERE agent_id = ?1 AND status = 'pending' AND {NO_PENDING_INTERACTIVE_CARD}"
                ),
                params![agent.as_str(), now_rfc3339_z()],
            )
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(self.get_dream_job(agent)?.map(ClaimedDreamJob::new))
    }

    /// Startup recovery: jobs left `running` by a crash become pending again.
    pub fn reset_running_dream_jobs(&self) -> Result<usize, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.conn
            .execute(
                "UPDATE agent_dream_job SET status = 'pending', updated_at = ?1
                 WHERE status = 'running'",
                [now_rfc3339_z()],
            )
            .map_err(map_sqlite_write_error)
    }
}
