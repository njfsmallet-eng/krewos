//! SQLite persistence for crew routines (`crew_routines`) and execution history (`crew_routine_runs`).

use krewos_events::{RoutineEventStatus, RoutineUpdated, RuntimeEvent};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::routines::{
    CreateRoutineInput, RoutineRow, RoutineRunRow, RoutineRunStatus, RoutineRunTrigger,
    RoutineScheduleKind, RoutineScheduleSpec, RoutineStatus, RoutineTargetKind, UpdateRoutinePatch,
    compute_finish_state, normalize_optional_skill_id, validate_routine_prompt,
    validate_routine_title,
};

use super::{
    OutboxEvent, SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, next_id,
    normalize_agent_name,
};

const CREW_ROUTINES_DDL: &str = "
CREATE TABLE IF NOT EXISTS crew_routines (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('agent')),
    target_id TEXT NOT NULL,
    schedule_kind TEXT NOT NULL CHECK (schedule_kind IN ('interval', 'daily', 'weekly', 'cron', 'once')),
    schedule_expr TEXT NOT NULL,
    prompt TEXT NOT NULL,
    skill_id TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'parked', 'completed')),
    running INTEGER NOT NULL DEFAULT 0 CHECK (running IN (0, 1)),
    next_run_at_ms INTEGER,
    last_run_at_ms INTEGER,
    last_run_status TEXT CHECK (last_run_status IS NULL OR last_run_status IN ('running', 'completed', 'silent', 'failed')),
    last_run_summary TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_crew_routines_due
    ON crew_routines (status, running, next_run_at_ms);

CREATE TABLE IF NOT EXISTS crew_routine_runs (
    id TEXT PRIMARY KEY NOT NULL,
    routine_id TEXT NOT NULL REFERENCES crew_routines (id) ON DELETE CASCADE,
    trigger_kind TEXT NOT NULL CHECK (trigger_kind IN ('schedule', 'manual', 'agent')),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'silent', 'failed')),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    turn_id TEXT,
    summary TEXT,
    error_code TEXT
);

CREATE INDEX IF NOT EXISTS idx_crew_routine_runs_routine_started
    ON crew_routine_runs (routine_id, started_at_ms DESC, id DESC);

DELETE FROM crew_routines WHERE target_kind != 'agent';
";

const ROUTINE_COLUMNS: &str = "id, title, target_kind, target_id, schedule_kind, schedule_expr, \
    prompt, skill_id, status, running, next_run_at_ms, last_run_at_ms, last_run_status, \
    last_run_summary, consecutive_failures, created_at_ms, updated_at_ms";

const ROUTINE_RUN_COLUMNS: &str = "id, routine_id, trigger_kind, status, started_at_ms, finished_at_ms, turn_id, summary, error_code";

const fn routine_event_status(status: RoutineStatus) -> RoutineEventStatus {
    match status {
        RoutineStatus::Active => RoutineEventStatus::Active,
        RoutineStatus::Paused => RoutineEventStatus::Paused,
        RoutineStatus::Parked => RoutineEventStatus::Parked,
        RoutineStatus::Completed => RoutineEventStatus::Completed,
    }
}

fn routine_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRow> {
    let target_kind_raw: String = row.get(2)?;
    let target_kind = RoutineTargetKind::parse(&target_kind_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            2,
            format!("invalid target_kind: {target_kind_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let schedule_kind_raw: String = row.get(4)?;
    let schedule_kind = RoutineScheduleKind::parse(&schedule_kind_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            4,
            format!("invalid schedule_kind: {schedule_kind_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let status_raw: String = row.get(8)?;
    let status = RoutineStatus::parse(&status_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            8,
            format!("invalid status: {status_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let running_int: i64 = row.get(9)?;
    let last_run_status_raw: Option<String> = row.get(12)?;
    let last_run_status = match last_run_status_raw {
        Some(ref raw) => Some(RoutineRunStatus::parse(raw).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(
                12,
                format!("invalid last_run_status: {raw}"),
                rusqlite::types::Type::Text,
            )
        })?),
        None => None,
    };
    let failures_int: i64 = row.get(14)?;

    Ok(RoutineRow {
        id: row.get(0)?,
        title: row.get(1)?,
        target_kind,
        target_id: row.get(3)?,
        schedule_kind,
        schedule_expr: row.get(5)?,
        prompt: row.get(6)?,
        skill_id: row.get(7)?,
        status,
        running: running_int != 0,
        next_run_at_ms: row.get(10)?,
        last_run_at_ms: row.get(11)?,
        last_run_status,
        last_run_summary: row.get(13)?,
        consecutive_failures: u32::try_from(failures_int.max(0)).unwrap_or(0),
        created_at_ms: row.get(15)?,
        updated_at_ms: row.get(16)?,
    })
}

fn routine_run_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRunRow> {
    let trigger_raw: String = row.get(2)?;
    let trigger_kind = RoutineRunTrigger::parse(&trigger_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            2,
            format!("invalid trigger_kind: {trigger_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let status_raw: String = row.get(3)?;
    let status = RoutineRunStatus::parse(&status_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            3,
            format!("invalid run status: {status_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    Ok(RoutineRunRow {
        id: row.get(0)?,
        routine_id: row.get(1)?,
        trigger_kind,
        status,
        started_at_ms: row.get(4)?,
        finished_at_ms: row.get(5)?,
        turn_id: row.get(6)?,
        summary: row.get(7)?,
        error_code: row.get(8)?,
    })
}

impl SqliteStore {
    pub(crate) fn migrate_crew_routines(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(CREW_ROUTINES_DDL)
            .map_err(map_sqlite_write_error)
    }

    pub(crate) fn ensure_crew_routines_tables(&self) -> Result<(), StoreError> {
        if self.table_exists("crew_routines")? && self.table_exists("crew_routine_runs")? {
            return Ok(());
        }
        self.migrate_crew_routines()
    }

    /// Resolve and validate a routine target (`agent` id/name).
    pub fn resolve_routine_target(
        &self,
        target_kind: RoutineTargetKind,
        raw_target_id: &str,
    ) -> Result<String, StoreError> {
        let trimmed = raw_target_id.trim();
        if trimmed.is_empty() {
            return Err(StoreError::BadRequest {
                detail: "target_id must not be empty".into(),
            });
        }
        match target_kind {
            RoutineTargetKind::Agent => {
                if self.agent_exists(trimmed)? {
                    return Ok(trimmed.to_string());
                }
                let needle = normalize_agent_name(trimmed);
                for agent in self.list_agents()? {
                    if normalize_agent_name(&agent.name) == needle || agent.id == needle {
                        return Ok(agent.id);
                    }
                }
                Err(StoreError::NotFound {
                    entity: format!("agent:{trimmed}"),
                })
            }
        }
    }

    /// Create a new routine and record `routine.updated` in `event_outbox`.
    pub fn create_routine(
        &self,
        input: &CreateRoutineInput,
        now_ms: i64,
    ) -> Result<(RoutineRow, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_crew_routines_tables()?;
        self.ensure_event_outbox_table()?;

        let title = validate_routine_title(&input.title)
            .map_err(|e| StoreError::BadRequest { detail: e.detail })?;
        let prompt = validate_routine_prompt(&input.prompt)
            .map_err(|e| StoreError::BadRequest { detail: e.detail })?;
        let spec = RoutineScheduleSpec::parse(input.schedule_kind, &input.schedule_expr)
            .map_err(|e| StoreError::BadRequest { detail: e.detail })?;
        let target_id = self.resolve_routine_target(input.target_kind, &input.target_id)?;
        let skill_id = normalize_optional_skill_id(input.skill_id.as_deref());
        let status = match input.status {
            RoutineStatus::Paused => RoutineStatus::Paused,
            _ => RoutineStatus::Active,
        };
        let next_run_at_ms = if status == RoutineStatus::Active {
            spec.initial_next_run_ms(now_ms)
        } else {
            None
        };
        let canonical_expr = spec.canonical_expr();
        let id = self.next_unique_routine_id()?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "INSERT INTO crew_routines (
                id, title, target_kind, target_id, schedule_kind, schedule_expr,
                prompt, skill_id, status, running, next_run_at_ms, last_run_at_ms,
                last_run_status, last_run_summary, consecutive_failures, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, NULL, NULL, NULL, 0, ?11, ?11)",
            params![
                id,
                title,
                input.target_kind.as_str(),
                target_id,
                input.schedule_kind.as_str(),
                canonical_expr,
                prompt,
                skill_id,
                status.as_str(),
                next_run_at_ms,
                now_ms,
            ],
        )
        .map_err(map_sqlite_write_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::RoutineUpdated(RoutineUpdated {
                routine_id: id.clone(),
                status: routine_event_status(status),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;

        let row = self.get_routine(&id)?;
        Ok((row, outbox))
    }

    fn next_unique_routine_id(&self) -> Result<String, StoreError> {
        for _ in 0..1024 {
            let candidate = next_id("routine");
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM crew_routines WHERE id = ?1 LIMIT 1",
                    [&candidate],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if exists.is_none() {
                return Ok(candidate);
            }
        }
        Err(StoreError::Internal {
            detail: "exhausted routine ids".into(),
        })
    }

    fn next_unique_routine_run_id(txn: &Transaction<'_>) -> Result<String, StoreError> {
        for _ in 0..1024 {
            let candidate = next_id("routine-run");
            let exists: Option<i64> = txn
                .query_row(
                    "SELECT 1 FROM crew_routine_runs WHERE id = ?1 LIMIT 1",
                    [&candidate],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if exists.is_none() {
                return Ok(candidate);
            }
        }
        Err(StoreError::Internal {
            detail: "exhausted routine run ids".into(),
        })
    }

    /// Fetch one routine by id.
    pub fn get_routine(&self, routine_id: &str) -> Result<RoutineRow, StoreError> {
        if !self.table_exists("crew_routines")? {
            return Err(StoreError::NotFound {
                entity: format!("routine:{routine_id}"),
            });
        }
        self.conn
            .query_row(
                &format!("SELECT {ROUTINE_COLUMNS} FROM crew_routines WHERE id = ?1"),
                [routine_id],
                routine_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("routine:{routine_id}"),
            })
    }

    /// List all routines in stable creation order (`created_at_ms ASC, id ASC`).
    pub fn list_routines(&self) -> Result<Vec<RoutineRow>, StoreError> {
        if !self.table_exists("crew_routines")? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {ROUTINE_COLUMNS} FROM crew_routines ORDER BY created_at_ms ASC, id ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([], routine_from_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Update an existing routine and record `routine.updated` in `event_outbox`.
    pub fn update_routine(
        &self,
        routine_id: &str,
        patch: &UpdateRoutinePatch,
        now_ms: i64,
    ) -> Result<(RoutineRow, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_crew_routines_tables()?;
        self.ensure_event_outbox_table()?;

        let existing = self.get_routine(routine_id)?;

        let title = match patch.title.as_deref() {
            Some(raw) => validate_routine_title(raw)
                .map_err(|e| StoreError::BadRequest { detail: e.detail })?,
            None => existing.title.clone(),
        };
        let prompt = match patch.prompt.as_deref() {
            Some(raw) => validate_routine_prompt(raw)
                .map_err(|e| StoreError::BadRequest { detail: e.detail })?,
            None => existing.prompt.clone(),
        };
        let target_kind = patch.target_kind.unwrap_or(existing.target_kind);
        let raw_target_id = patch
            .target_id
            .as_deref()
            .unwrap_or(existing.target_id.as_str());
        let target_id = self.resolve_routine_target(target_kind, raw_target_id)?;

        let schedule_kind = patch.schedule_kind.unwrap_or(existing.schedule_kind);
        let raw_schedule_expr = patch
            .schedule_expr
            .as_deref()
            .unwrap_or(existing.schedule_expr.as_str());
        let spec = RoutineScheduleSpec::parse(schedule_kind, raw_schedule_expr)
            .map_err(|e| StoreError::BadRequest { detail: e.detail })?;
        let canonical_expr = spec.canonical_expr();

        let skill_id = match &patch.skill_id {
            Some(inner) => normalize_optional_skill_id(inner.as_deref()),
            None => existing.skill_id.clone(),
        };

        let schedule_changed =
            schedule_kind != existing.schedule_kind || canonical_expr != existing.schedule_expr;

        let new_status = match patch.status {
            Some(s) => s,
            None => {
                // If editing a completed one-shot routine with a new schedule, reactivate it.
                if existing.status == RoutineStatus::Completed && schedule_changed {
                    RoutineStatus::Active
                } else {
                    existing.status
                }
            }
        };

        let (next_run_at_ms, consecutive_failures) = match new_status {
            RoutineStatus::Active => {
                let next_ms = if existing.status != RoutineStatus::Active
                    || schedule_changed
                    || existing.next_run_at_ms.is_none()
                {
                    spec.initial_next_run_ms(now_ms)
                } else {
                    existing.next_run_at_ms
                };
                let failures = if existing.status != RoutineStatus::Active {
                    0
                } else {
                    existing.consecutive_failures
                };
                (next_ms, failures)
            }
            RoutineStatus::Paused | RoutineStatus::Parked | RoutineStatus::Completed => {
                (None, existing.consecutive_failures)
            }
        };

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "UPDATE crew_routines
             SET title = ?1,
                 target_kind = ?2,
                 target_id = ?3,
                 schedule_kind = ?4,
                 schedule_expr = ?5,
                 prompt = ?6,
                 skill_id = ?7,
                 status = ?8,
                 next_run_at_ms = ?9,
                 consecutive_failures = ?10,
                 updated_at_ms = ?11
             WHERE id = ?12",
            params![
                title,
                target_kind.as_str(),
                target_id,
                schedule_kind.as_str(),
                canonical_expr,
                prompt,
                skill_id,
                new_status.as_str(),
                next_run_at_ms,
                i64::from(consecutive_failures),
                now_ms,
                routine_id,
            ],
        )
        .map_err(map_sqlite_write_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::RoutineUpdated(RoutineUpdated {
                routine_id: routine_id.to_string(),
                status: routine_event_status(new_status),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;

        let updated = self.get_routine(routine_id)?;
        Ok((updated, outbox))
    }

    /// Toggle a routine between `active` and `paused` (resuming from `paused`, `parked`, or `completed`).
    pub fn toggle_routine_status(
        &self,
        routine_id: &str,
        now_ms: i64,
    ) -> Result<(RoutineRow, OutboxEvent), StoreError> {
        let existing = self.get_routine(routine_id)?;
        let target_status = match existing.status {
            RoutineStatus::Active => RoutineStatus::Paused,
            RoutineStatus::Paused | RoutineStatus::Parked | RoutineStatus::Completed => {
                RoutineStatus::Active
            }
        };
        let patch = UpdateRoutinePatch {
            status: Some(target_status),
            ..Default::default()
        };
        self.update_routine(routine_id, &patch, now_ms)
    }

    /// Delete a routine (cascading its run history) and record `routine.updated` (`status = "deleted"`).
    pub fn delete_routine(&self, routine_id: &str) -> Result<OutboxEvent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_crew_routines_tables()?;
        self.ensure_event_outbox_table()?;
        let _ = self.get_routine(routine_id)?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let changed = txn
            .execute("DELETE FROM crew_routines WHERE id = ?1", [routine_id])
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Err(StoreError::NotFound {
                entity: format!("routine:{routine_id}"),
            });
        }
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::RoutineUpdated(RoutineUpdated {
                routine_id: routine_id.to_string(),
                status: RoutineEventStatus::Deleted,
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(outbox)
    }

    /// List recent runs for `routine_id` in reverse chronological order (`started_at_ms DESC, id DESC`).
    pub fn list_routine_runs(
        &self,
        routine_id: &str,
        limit: usize,
    ) -> Result<Vec<RoutineRunRow>, StoreError> {
        if !self.table_exists("crew_routine_runs")? {
            return Ok(Vec::new());
        }
        let bounded = i64::try_from(limit.clamp(1, 200)).unwrap_or(25);
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {ROUTINE_RUN_COLUMNS} FROM crew_routine_runs
                 WHERE routine_id = ?1
                 ORDER BY started_at_ms DESC, id DESC
                 LIMIT ?2"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![routine_id, bounded], routine_run_from_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// List active, idle routines whose `next_run_at_ms <= due_by_ms`.
    pub fn list_due_routines(&self, due_by_ms: i64) -> Result<Vec<RoutineRow>, StoreError> {
        if !self.table_exists("crew_routines")? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {ROUTINE_COLUMNS} FROM crew_routines
                 WHERE status = 'active'
                   AND running = 0
                   AND next_run_at_ms IS NOT NULL
                   AND next_run_at_ms <= ?1
                 ORDER BY next_run_at_ms ASC, id ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([due_by_ms], routine_from_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Earliest `next_run_at_ms` across all active, non-running routines.
    pub fn next_routine_due_ms(&self) -> Result<Option<i64>, StoreError> {
        if !self.table_exists("crew_routines")? {
            return Ok(None);
        }
        let next: Option<i64> = self
            .conn
            .query_row(
                "SELECT MIN(next_run_at_ms) FROM crew_routines
                 WHERE status = 'active' AND running = 0 AND next_run_at_ms IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?
            .flatten();
        Ok(next)
    }

    /// Atomically claim a routine for execution (`running = 1`) and insert a `running` row in `crew_routine_runs`.
    /// Returns `Ok(None)` if the routine is already running (or no longer eligible for a `Schedule` claim).
    pub fn claim_routine_run(
        &self,
        routine_id: &str,
        trigger: RoutineRunTrigger,
        now_ms: i64,
    ) -> Result<Option<(RoutineRow, RoutineRunRow, OutboxEvent)>, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_crew_routines_tables()?;
        self.ensure_event_outbox_table()?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let existing: Option<RoutineRow> = txn
            .query_row(
                &format!("SELECT {ROUTINE_COLUMNS} FROM crew_routines WHERE id = ?1"),
                [routine_id],
                routine_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some(existing) = existing else {
            return Err(StoreError::NotFound {
                entity: format!("routine:{routine_id}"),
            });
        };
        if existing.running {
            return Ok(None);
        }
        if trigger == RoutineRunTrigger::Schedule {
            if existing.status != RoutineStatus::Active {
                return Ok(None);
            }
            if existing.next_run_at_ms.is_none_or(|due| due > now_ms) {
                return Ok(None);
            }
        }

        let changed = txn
            .execute(
                "UPDATE crew_routines
                 SET running = 1,
                     last_run_at_ms = ?1,
                     last_run_status = 'running',
                     updated_at_ms = ?1
                 WHERE id = ?2 AND running = 0",
                params![now_ms, routine_id],
            )
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Ok(None);
        }

        let run_id = Self::next_unique_routine_run_id(&txn)?;
        txn.execute(
            "INSERT INTO crew_routine_runs (
                id, routine_id, trigger_kind, status, started_at_ms,
                finished_at_ms, turn_id, summary, error_code
            ) VALUES (?1, ?2, ?3, 'running', ?4, NULL, NULL, NULL, NULL)",
            params![run_id, routine_id, trigger.as_str(), now_ms],
        )
        .map_err(map_sqlite_write_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::RoutineUpdated(RoutineUpdated {
                routine_id: routine_id.to_string(),
                status: RoutineEventStatus::Running,
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;

        let updated_routine = self.get_routine(routine_id)?;
        let run_row = self
            .conn
            .query_row(
                &format!("SELECT {ROUTINE_RUN_COLUMNS} FROM crew_routine_runs WHERE id = ?1"),
                [&run_id],
                routine_run_from_row,
            )
            .map_err(map_sqlite_error)?;
        Ok(Some((updated_routine, run_row, outbox)))
    }

    /// Complete a claimed routine run, applying misfire coalescing and auto-parking after 5 failures.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_routine_run(
        &self,
        routine_id: &str,
        run_id: &str,
        run_status: RoutineRunStatus,
        turn_id: Option<&str>,
        summary: Option<&str>,
        error_code: Option<&str>,
        finish_now_ms: i64,
    ) -> Result<(RoutineRow, RoutineRunRow, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_crew_routines_tables()?;
        self.ensure_event_outbox_table()?;

        let existing = self.get_routine(routine_id)?;
        let finish_state = compute_finish_state(&existing, run_status, finish_now_ms);
        let bounded_summary = summary.map(|s| {
            let trimmed = s.trim();
            if trimmed.chars().count() > 240 {
                let mut out: String = trimmed.chars().take(240).collect();
                out.push('…');
                out
            } else {
                trimmed.to_string()
            }
        });

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "UPDATE crew_routine_runs
             SET status = ?1,
                 finished_at_ms = ?2,
                 turn_id = ?3,
                 summary = ?4,
                 error_code = ?5
             WHERE id = ?6 AND routine_id = ?7",
            params![
                run_status.as_str(),
                finish_now_ms,
                turn_id,
                bounded_summary.as_deref(),
                error_code,
                run_id,
                routine_id,
            ],
        )
        .map_err(map_sqlite_write_error)?;

        txn.execute(
            "UPDATE crew_routines
             SET running = 0,
                 status = ?1,
                 next_run_at_ms = ?2,
                 last_run_at_ms = ?3,
                 last_run_status = ?4,
                 last_run_summary = ?5,
                 consecutive_failures = ?6,
                 updated_at_ms = ?3
             WHERE id = ?7",
            params![
                finish_state.status.as_str(),
                finish_state.next_run_at_ms,
                finish_now_ms,
                run_status.as_str(),
                bounded_summary.as_deref(),
                i64::from(finish_state.consecutive_failures),
                routine_id,
            ],
        )
        .map_err(map_sqlite_write_error)?;

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::RoutineUpdated(RoutineUpdated {
                routine_id: routine_id.to_string(),
                status: routine_event_status(finish_state.status),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;

        let updated_routine = self.get_routine(routine_id)?;
        let run_row = self
            .conn
            .query_row(
                &format!("SELECT {ROUTINE_RUN_COLUMNS} FROM crew_routine_runs WHERE id = ?1"),
                [run_id],
                routine_run_from_row,
            )
            .map_err(map_sqlite_error)?;
        Ok((updated_routine, run_row, outbox))
    }

    /// Startup/shutdown recovery: reset any routines left `running = 1` back to `running = 0`.
    pub fn reset_running_routines(&self, now_ms: i64) -> Result<usize, StoreError> {
        if !self.table_exists("crew_routines")? {
            return Ok(0);
        }
        self.fail_closed_if_database_not_writable()?;
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        if self.table_exists("crew_routine_runs")? {
            txn.execute(
                "UPDATE crew_routine_runs
                 SET status = 'failed',
                     finished_at_ms = ?1,
                     error_code = 'interrupted',
                     summary = COALESCE(summary, 'Interrupted before completion')
                 WHERE status = 'running'",
                [now_ms],
            )
            .map_err(map_sqlite_write_error)?;
        }
        let reset = txn
            .execute(
                "UPDATE crew_routines
                 SET running = 0,
                     last_run_status = CASE WHEN last_run_status = 'running' THEN 'failed' ELSE last_run_status END,
                     updated_at_ms = ?1
                 WHERE running = 1",
                [now_ms],
            )
            .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(reset)
    }
}
