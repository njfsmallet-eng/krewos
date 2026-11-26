//! Durable tool audit (`tool_audit_log`, migration v5): one row per tool decision, committed
//! before the tool runs and completed with its final outcome.

use rusqlite::{OptionalExtension, params};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};

/// Upper bound on stored tool arguments (UTF-8 chars); longer payloads are truncated.
pub const TOOL_AUDIT_ARGUMENTS_MAX_CHARS: usize = 4096;

const TOOL_AUDIT_DDL: &str = "
CREATE TABLE IF NOT EXISTS tool_audit_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    turn_id TEXT,
    thread_id TEXT,
    agent_id TEXT NOT NULL,
    call_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    audit_token TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('allowed', 'refused', 'asked')),
    rule_id TEXT,
    refuse_reason TEXT,
    outcome_status TEXT NOT NULL CHECK (outcome_status IN
        ('pending', 'awaiting_approval', 'refused', 'rejected_by_user', 'executed', 'failed', 'timed_out', 'interrupted')),
    ok INTEGER,
    arguments_json TEXT NOT NULL,
    result_summary TEXT,
    created_at TEXT NOT NULL,
    finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_tool_audit_turn ON tool_audit_log (turn_id, seq);
CREATE INDEX IF NOT EXISTS idx_tool_audit_agent ON tool_audit_log (agent_id, seq);
CREATE INDEX IF NOT EXISTS idx_tool_audit_thread_agent ON tool_audit_log (thread_id, agent_id, seq);
";

/// Policy decision recorded before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAuditDecision {
    Allowed,
    Refused,
    Asked,
}

impl ToolAuditDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Refused => "refused",
            Self::Asked => "asked",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "allowed" => Some(Self::Allowed),
            "refused" => Some(Self::Refused),
            "asked" => Some(Self::Asked),
            _ => None,
        }
    }
}

/// Lifecycle of one audited call (`pending` or `awaiting_approval` until the call finishes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAuditOutcome {
    Pending,
    AwaitingApproval,
    Refused,
    RejectedByUser,
    Executed,
    Failed,
    TimedOut,
    Interrupted,
}

impl ToolAuditOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Refused => "refused",
            Self::RejectedByUser => "rejected_by_user",
            Self::Executed => "executed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Interrupted => "interrupted",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pending" => Some(Self::Pending),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "refused" => Some(Self::Refused),
            "rejected_by_user" => Some(Self::RejectedByUser),
            "executed" => Some(Self::Executed),
            "failed" => Some(Self::Failed),
            "timed_out" => Some(Self::TimedOut),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// A decision to commit before the tool runs (refusals are final immediately).
#[derive(Debug, Clone, PartialEq)]
pub struct NewToolAudit {
    pub turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub audit_token: String,
    pub decision: ToolAuditDecision,
    pub rule_id: Option<String>,
    pub refuse_reason: Option<String>,
    pub arguments: serde_json::Value,
}

/// One committed audit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuditRow {
    pub seq: u64,
    pub turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub audit_token: String,
    pub decision: ToolAuditDecision,
    pub rule_id: Option<String>,
    pub refuse_reason: Option<String>,
    pub outcome: ToolAuditOutcome,
    pub ok: Option<bool>,
    pub arguments_json: String,
    pub result_summary: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

/// Upper bound on stored `result_summary` (UTF-8 chars).
pub const TOOL_AUDIT_RESULT_SUMMARY_STORE_MAX_CHARS: usize = 512;

fn bounded_arguments(arguments: &serde_json::Value) -> String {
    let text = arguments.to_string();
    if text.chars().count() <= TOOL_AUDIT_ARGUMENTS_MAX_CHARS {
        return text;
    }
    let head: String = text.chars().take(TOOL_AUDIT_ARGUMENTS_MAX_CHARS).collect();
    format!("{head}…[truncated]")
}

fn bounded_result_summary(summary: &str) -> String {
    let trimmed = summary.trim();
    if trimmed.chars().count() <= TOOL_AUDIT_RESULT_SUMMARY_STORE_MAX_CHARS {
        return trimmed.to_string();
    }
    let head: String = trimmed
        .chars()
        .take(TOOL_AUDIT_RESULT_SUMMARY_STORE_MAX_CHARS)
        .collect();
    format!("{head}…")
}

const TOOL_AUDIT_SELECT_COLUMNS: &str = "seq, turn_id, thread_id, agent_id, call_id, tool_name, \
    audit_token, decision, rule_id, refuse_reason, outcome_status, ok, arguments_json, \
    result_summary, created_at, finished_at";

type RawAuditTuple = (
    i64,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<bool>,
    String,
    Option<String>,
    String,
    Option<String>,
);

fn parse_audit_tuple(row: &rusqlite::Row<'_>) -> Result<RawAuditTuple, rusqlite::Error> {
    Ok((
        row.get::<_, i64>(0)?,
        row.get::<_, Option<String>>(1)?,
        row.get::<_, Option<String>>(2)?,
        row.get::<_, String>(3)?,
        row.get::<_, String>(4)?,
        row.get::<_, String>(5)?,
        row.get::<_, String>(6)?,
        row.get::<_, String>(7)?,
        row.get::<_, Option<String>>(8)?,
        row.get::<_, Option<String>>(9)?,
        row.get::<_, String>(10)?,
        row.get::<_, Option<bool>>(11)?,
        row.get::<_, String>(12)?,
        row.get::<_, Option<String>>(13)?,
        row.get::<_, String>(14)?,
        row.get::<_, Option<String>>(15)?,
    ))
}

fn map_audit_tuple(tuple: RawAuditTuple) -> Result<ToolAuditRow, StoreError> {
    let (
        seq,
        turn_id,
        thread_id,
        agent_id,
        call_id,
        tool_name,
        audit_token,
        decision,
        rule_id,
        refuse_reason,
        outcome,
        ok,
        arguments_json,
        result_summary,
        created_at,
        finished_at,
    ) = tuple;
    let corrupt = |field: &str| StoreError::Internal {
        detail: format!("tool_audit_log seq={seq}: invalid {field}"),
    };
    Ok(ToolAuditRow {
        seq: seq.max(1) as u64,
        turn_id,
        thread_id,
        agent_id,
        call_id,
        tool_name,
        audit_token,
        decision: ToolAuditDecision::parse(&decision).ok_or_else(|| corrupt("decision"))?,
        rule_id,
        refuse_reason,
        outcome: ToolAuditOutcome::parse(&outcome).ok_or_else(|| corrupt("outcome"))?,
        ok,
        arguments_json,
        result_summary,
        created_at,
        finished_at,
    })
}

impl SqliteStore {
    pub(crate) fn migrate_tool_audit(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(TOOL_AUDIT_DDL)
            .map_err(map_sqlite_write_error)
    }

    /// Migration v12: add `result_summary` column and `(thread_id, agent_id, seq)` index to `tool_audit_log`.
    pub(crate) fn migrate_tool_audit_result_summary(&self) -> Result<(), StoreError> {
        if !self.table_exists("tool_audit_log")? {
            return self.migrate_tool_audit();
        }
        if !self.table_has_column("tool_audit_log", "result_summary")? {
            self.conn
                .execute(
                    "ALTER TABLE tool_audit_log ADD COLUMN result_summary TEXT",
                    [],
                )
                .map_err(map_sqlite_write_error)?;
        }
        self.conn
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_tool_audit_thread_agent \
                 ON tool_audit_log (thread_id, agent_id, seq);",
            )
            .map_err(map_sqlite_write_error)
    }

    fn ensure_tool_audit_table(&self) -> Result<(), StoreError> {
        if !self.table_exists("tool_audit_log")? {
            return self.migrate_tool_audit();
        }
        if !self.table_has_column("tool_audit_log", "result_summary")? {
            return self.migrate_tool_audit_result_summary();
        }
        Ok(())
    }

    /// Commit a decision. Allowed calls start `pending`; refusals are final (`refused`).
    pub fn record_tool_audit(&self, entry: NewToolAudit) -> Result<u64, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_tool_audit_table()?;
        let outcome = match entry.decision {
            ToolAuditDecision::Allowed => ToolAuditOutcome::Pending,
            ToolAuditDecision::Asked => ToolAuditOutcome::AwaitingApproval,
            ToolAuditDecision::Refused => ToolAuditOutcome::Refused,
        };
        let now = now_rfc3339_z();
        let finished_at = (outcome == ToolAuditOutcome::Refused).then(|| now.clone());
        self.conn
            .execute(
                "INSERT INTO tool_audit_log (turn_id, thread_id, agent_id, call_id, tool_name, \
                 audit_token, decision, rule_id, refuse_reason, outcome_status, ok, arguments_json, \
                 result_summary, created_at, finished_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, NULL, ?12, ?13)",
                params![
                    entry.turn_id,
                    entry.thread_id,
                    entry.agent_id,
                    entry.call_id,
                    entry.tool_name,
                    entry.audit_token,
                    entry.decision.as_str(),
                    entry.rule_id,
                    entry.refuse_reason,
                    outcome.as_str(),
                    bounded_arguments(&entry.arguments),
                    now,
                    finished_at,
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(self.conn.last_insert_rowid().max(1) as u64)
    }

    /// Complete a `pending` or `awaiting_approval` row; finished rows are never rewritten.
    pub fn finish_tool_audit(
        &self,
        seq: u64,
        outcome: ToolAuditOutcome,
        ok: Option<bool>,
        refuse_reason: Option<&str>,
        rule_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.finish_tool_audit_with_details(seq, outcome, ok, refuse_reason, rule_id, None, None)
    }

    /// Like [`Self::finish_tool_audit`] with an optional Vault-scrubbed compact `result_summary`
    /// and optional edited `effective_arguments` (used when an operator edits & approves a call).
    #[allow(clippy::too_many_arguments)]
    pub fn finish_tool_audit_with_details(
        &self,
        seq: u64,
        outcome: ToolAuditOutcome,
        ok: Option<bool>,
        refuse_reason: Option<&str>,
        rule_id: Option<&str>,
        result_summary: Option<&str>,
        effective_arguments: Option<&serde_json::Value>,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_tool_audit_table()?;
        let bounded_summary = result_summary
            .map(bounded_result_summary)
            .filter(|s| !s.is_empty());
        let bounded_args = effective_arguments.map(bounded_arguments);
        let updated = self
            .conn
            .execute(
                "UPDATE tool_audit_log SET outcome_status = ?2, ok = ?3, \
                 refuse_reason = COALESCE(?4, refuse_reason), rule_id = COALESCE(?5, rule_id), \
                 result_summary = COALESCE(?6, result_summary), \
                 arguments_json = COALESCE(?7, arguments_json), \
                 finished_at = ?8 WHERE seq = ?1 AND outcome_status IN ('pending', 'awaiting_approval')",
                params![
                    seq as i64,
                    outcome.as_str(),
                    ok,
                    refuse_reason,
                    rule_id,
                    bounded_summary,
                    bounded_args,
                    now_rfc3339_z()
                ],
            )
            .map_err(map_sqlite_write_error)?;
        if updated == 0 {
            let exists: Option<i64> = self
                .conn
                .query_row(
                    "SELECT seq FROM tool_audit_log WHERE seq = ?1",
                    [seq as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if exists.is_none() {
                return Err(StoreError::NotFound {
                    entity: format!("tool_audit:{seq}"),
                });
            }
        }
        Ok(())
    }

    /// Audit rows of one turn in commit order.
    pub fn list_tool_audit_for_turn(&self, turn_id: &str) -> Result<Vec<ToolAuditRow>, StoreError> {
        if !self.table_exists("tool_audit_log")? {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log WHERE turn_id = ?1 ORDER BY seq ASC"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([turn_id], parse_audit_tuple)
            .map_err(map_sqlite_error)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(map_audit_tuple(row.map_err(map_sqlite_error)?)?);
        }
        Ok(out)
    }

    /// Most recent finalized audit rows for `(thread_id, agent_id)`, returned in chronological
    /// (`seq ASC`) order for compiling cross-turn verified tool execution context.
    pub fn list_tool_audit_for_thread_agent(
        &self,
        thread_id: &str,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ToolAuditRow>, StoreError> {
        if !self.table_exists("tool_audit_log")?
            || !self.table_has_column("tool_audit_log", "result_summary")?
        {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 250) as i64;
        let sql = format!(
            "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log \
             WHERE thread_id = ?1 AND agent_id = ?2 \
               AND outcome_status NOT IN ('pending', 'awaiting_approval') \
             ORDER BY seq DESC LIMIT ?3"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let raw_rows: Vec<RawAuditTuple> = stmt
            .query_map(params![thread_id, agent_id, capped], parse_audit_tuple)
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        let mut out = Vec::with_capacity(raw_rows.len());
        for tuple in raw_rows.into_iter().rev() {
            out.push(map_audit_tuple(tuple)?);
        }
        Ok(out)
    }

    /// Recent audit rows across turns (newest first), optionally filtered by `agent_id` and `outcome`.
    pub fn list_tool_audit_recent(
        &self,
        agent_id: Option<&str>,
        outcome: Option<ToolAuditOutcome>,
        limit: usize,
    ) -> Result<Vec<ToolAuditRow>, StoreError> {
        if !self.table_exists("tool_audit_log")? {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 250) as i64;
        let sql = match (agent_id, outcome) {
            (Some(_), Some(_)) => format!(
                "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log \
                 WHERE agent_id = ?1 AND outcome_status = ?2 ORDER BY seq DESC LIMIT ?3"
            ),
            (Some(_), None) => format!(
                "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log \
                 WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2"
            ),
            (None, Some(_)) => format!(
                "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log \
                 WHERE outcome_status = ?1 ORDER BY seq DESC LIMIT ?2"
            ),
            (None, None) => format!(
                "SELECT {TOOL_AUDIT_SELECT_COLUMNS} FROM tool_audit_log \
                 ORDER BY seq DESC LIMIT ?1"
            ),
        };
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let raw_rows: Vec<RawAuditTuple> = match (agent_id, outcome) {
            (Some(aid), Some(st)) => stmt
                .query_map(params![aid, st.as_str(), capped], parse_audit_tuple)
                .map_err(map_sqlite_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?,
            (Some(aid), None) => stmt
                .query_map(params![aid, capped], parse_audit_tuple)
                .map_err(map_sqlite_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?,
            (None, Some(st)) => stmt
                .query_map(params![st.as_str(), capped], parse_audit_tuple)
                .map_err(map_sqlite_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?,
            (None, None) => stmt
                .query_map([capped], parse_audit_tuple)
                .map_err(map_sqlite_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?,
        };
        let mut out = Vec::with_capacity(raw_rows.len());
        for tuple in raw_rows {
            out.push(map_audit_tuple(tuple)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().expect("dir");
        let store = SqliteStore::open(dir.path().join("audit.sqlite")).expect("open");
        store.migrate().expect("migrate");
        (dir, store)
    }

    fn entry(call_id: &str, decision: ToolAuditDecision) -> NewToolAudit {
        NewToolAudit {
            turn_id: Some("turn-1".into()),
            thread_id: Some("thr-1".into()),
            agent_id: "agent-1".into(),
            call_id: call_id.into(),
            tool_name: "shell_exec".into(),
            audit_token: "audit-shell-exec".into(),
            decision,
            rule_id: None,
            refuse_reason: None,
            arguments: json!({ "command": "ls" }),
        }
    }

    #[test]
    fn allowed_rows_start_pending_and_complete_once() {
        let (_dir, store) = store();
        let seq = store
            .record_tool_audit(entry("c1", ToolAuditDecision::Allowed))
            .expect("record");
        let rows = store.list_tool_audit_for_turn("turn-1").expect("list");
        assert_eq!(rows[0].outcome, ToolAuditOutcome::Pending);
        assert_eq!(rows[0].finished_at, None);
        store
            .finish_tool_audit(seq, ToolAuditOutcome::Executed, Some(true), None, None)
            .expect("finish");
        // A finished row is immutable.
        store
            .finish_tool_audit(seq, ToolAuditOutcome::Failed, Some(false), None, None)
            .expect("idempotent");
        let rows = store.list_tool_audit_for_turn("turn-1").expect("list");
        assert_eq!(rows[0].outcome, ToolAuditOutcome::Executed);
        assert_eq!(rows[0].ok, Some(true));
        assert!(rows[0].finished_at.is_some());
    }

    #[test]
    fn refusals_are_final_on_insert() {
        let (_dir, store) = store();
        let mut refused = entry("c2", ToolAuditDecision::Refused);
        refused.refuse_reason = Some("tool_not_offered".into());
        store.record_tool_audit(refused).expect("record");
        let rows = store.list_tool_audit_for_turn("turn-1").expect("list");
        assert_eq!(rows[0].outcome, ToolAuditOutcome::Refused);
        assert!(rows[0].finished_at.is_some());
    }

    #[test]
    fn arguments_are_bounded_and_unknown_rows_are_reported() {
        let (_dir, store) = store();
        let mut big = entry("c3", ToolAuditDecision::Allowed);
        big.arguments = json!({ "command": "x".repeat(10_000) });
        store.record_tool_audit(big).expect("record");
        let rows = store.list_tool_audit_for_turn("turn-1").expect("list");
        assert!(rows[0].arguments_json.chars().count() < 4200);
        assert!(rows[0].arguments_json.ends_with("[truncated]"));
        assert!(matches!(
            store.finish_tool_audit(999, ToolAuditOutcome::Executed, None, None, None),
            Err(StoreError::NotFound { .. })
        ));
    }

    #[test]
    fn schema_version_includes_the_audit_migration() {
        let (_dir, store) = store();
        assert_eq!(
            store.schema_version().expect("version"),
            crate::store::LATEST_SCHEMA_VERSION
        );
        assert!(store.table_exists("tool_audit_log").expect("table"));
    }
}
