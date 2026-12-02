//! SQLite persistence for per-(thread, agent) working plans (`agent_working_plans`) and
//! migration v13 (`agent_working_plans` + `messages_fts` full-text index & sync triggers).

use rusqlite::{OptionalExtension, params};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};
use crate::working_plan::{PlanStep, WorkingPlan};

impl SqliteStore {
    /// Migration v13: create `agent_working_plans` and `messages_fts` (FTS5 index + sync triggers +
    /// idempotent backfill of existing non-system messages).
    pub(super) fn migrate_working_plans_and_messages_fts(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS agent_working_plans (
                    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                    objective TEXT NOT NULL DEFAULT '',
                    constraints_json TEXT NOT NULL DEFAULT '[]',
                    steps_json TEXT NOT NULL DEFAULT '[]',
                    notes TEXT NOT NULL DEFAULT '',
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (thread_id, agent_id)
                );

                CREATE INDEX IF NOT EXISTS idx_agent_working_plans_agent
                    ON agent_working_plans (agent_id, updated_at DESC);

                CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                    message_id UNINDEXED,
                    thread_id UNINDEXED,
                    role UNINDEXED,
                    body,
                    tokenize = 'unicode61 remove_diacritics 2'
                );

                CREATE TRIGGER IF NOT EXISTS trg_messages_fts_insert
                AFTER INSERT ON messages
                WHEN NEW.role != 'system' AND length(trim(NEW.body)) > 0
                BEGIN
                    INSERT INTO messages_fts(rowid, message_id, thread_id, role, body)
                    VALUES (NEW.rowid, NEW.id, NEW.thread_id, NEW.role, NEW.body);
                END;

                CREATE TRIGGER IF NOT EXISTS trg_messages_fts_delete
                AFTER DELETE ON messages
                WHEN OLD.role != 'system'
                BEGIN
                    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_messages_fts_update
                AFTER UPDATE OF body, role ON messages
                BEGIN
                    DELETE FROM messages_fts WHERE rowid = OLD.rowid;
                    INSERT INTO messages_fts(rowid, message_id, thread_id, role, body)
                    SELECT NEW.rowid, NEW.id, NEW.thread_id, NEW.role, NEW.body
                    WHERE NEW.role != 'system' AND length(trim(NEW.body)) > 0;
                END;

                INSERT INTO messages_fts(rowid, message_id, thread_id, role, body)
                SELECT m.rowid, m.id, m.thread_id, m.role, m.body
                FROM messages m
                WHERE m.role != 'system'
                  AND length(trim(m.body)) > 0
                  AND m.rowid NOT IN (SELECT rowid FROM messages_fts);
                ",
            )
            .map_err(map_sqlite_write_error)
    }

    /// Fetch the active working plan for `(thread_id, agent_id)`, if any.
    pub fn get_working_plan(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Result<Option<WorkingPlan>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT thread_id, agent_id, objective, constraints_json, steps_json, notes, updated_at
                 FROM agent_working_plans
                 WHERE thread_id = ?1 AND agent_id = ?2",
                params![thread_id, agent_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some((thread_id, agent_id, objective, constraints_json, steps_json, notes, updated_at)) =
            row
        else {
            return Ok(None);
        };
        let constraints: Vec<String> = serde_json::from_str(&constraints_json).unwrap_or_default();
        let steps: Vec<PlanStep> = serde_json::from_str(&steps_json).unwrap_or_default();
        Ok(Some(WorkingPlan {
            thread_id,
            agent_id,
            objective,
            constraints,
            steps,
            notes,
            updated_at,
        }))
    }

    /// Create or replace the active working plan for `(plan.thread_id, plan.agent_id)`.
    pub fn upsert_working_plan(&self, plan: &WorkingPlan) -> Result<WorkingPlan, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let constraints_json =
            serde_json::to_string(&plan.constraints).map_err(|err| StoreError::Internal {
                detail: format!("serialize working plan constraints: {err}"),
            })?;
        let steps_json =
            serde_json::to_string(&plan.steps).map_err(|err| StoreError::Internal {
                detail: format!("serialize working plan steps: {err}"),
            })?;
        let updated_at = now_rfc3339_z();
        self.conn
            .execute(
                "INSERT INTO agent_working_plans
                    (thread_id, agent_id, objective, constraints_json, steps_json, notes, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(thread_id, agent_id) DO UPDATE SET
                    objective = excluded.objective,
                    constraints_json = excluded.constraints_json,
                    steps_json = excluded.steps_json,
                    notes = excluded.notes,
                    updated_at = excluded.updated_at",
                params![
                    plan.thread_id,
                    plan.agent_id,
                    plan.objective,
                    constraints_json,
                    steps_json,
                    plan.notes,
                    updated_at,
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(WorkingPlan {
            thread_id: plan.thread_id.clone(),
            agent_id: plan.agent_id.clone(),
            objective: plan.objective.clone(),
            constraints: plan.constraints.clone(),
            steps: plan.steps.clone(),
            notes: plan.notes.clone(),
            updated_at,
        })
    }

    /// Delete the active working plan for `(thread_id, agent_id)`. Returns `true` if a row existed.
    pub fn delete_working_plan(&self, thread_id: &str, agent_id: &str) -> Result<bool, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let affected = self
            .conn
            .execute(
                "DELETE FROM agent_working_plans WHERE thread_id = ?1 AND agent_id = ?2",
                params![thread_id, agent_id],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(affected > 0)
    }

    /// Delete the working plan for `(thread_id, agent_id)` when all of its steps are terminal
    /// (`done` or `skipped`). Preserves in-progress/blocked plans and verified facts.
    pub fn delete_working_plan_if_completed(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Result<bool, StoreError> {
        let Some(plan) = self.get_working_plan(thread_id, agent_id)? else {
            return Ok(false);
        };
        if plan.is_completed() {
            self.delete_working_plan(thread_id, agent_id)
        } else {
            Ok(false)
        }
    }
}
