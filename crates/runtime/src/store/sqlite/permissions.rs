//! SQLite persistence (`v10`) for `permission_rules`, `tool_approval_requests`, and
//! `workspace_edit_journal`.

use krewos_events::{PermissionsEventStatus, PermissionsUpdated, RuntimeEvent};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::permissions::{
    NewPermissionRule, NewToolApprovalRequest, NewWorkspaceEditJournalEntry, PermissionBatchMode,
    PermissionEffect, PermissionRuleRow, PermissionScope, PermissionVector, RiskTier,
    ToolApprovalRequestRow, ToolApprovalStatus, WorkspaceEditJournalRow,
};

use super::{
    OutboxEvent, SqliteStore, StoreError, ToolAuditOutcome, map_sqlite_error,
    map_sqlite_write_error, next_id,
};

/// Maximum number of retained workspace edit snapshots per agent.
pub const MAX_WORKSPACE_EDIT_JOURNAL_PER_AGENT: usize = 100;

/// Maximum number of resolved/superseded approval history rows retained across the crew.
pub const MAX_TOOL_APPROVAL_HISTORY: usize = 500;

/// Maximum UTF-8 character length of a permission rule matcher string.
pub const MAX_PERMISSION_MATCHER_CHARS: usize = 256;

/// Maximum UTF-8 character length stored in `tool_approval_requests.arguments_json`.
const MAX_APPROVAL_ARGUMENTS_JSON_CHARS: usize = 65_536;

pub(super) const PERMISSIONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS permission_rules (
    id TEXT PRIMARY KEY NOT NULL,
    scope TEXT NOT NULL,
    vector TEXT NOT NULL CHECK (vector IN ('workspace', 'shell', 'browser', 'mcp', 'routine')),
    matcher TEXT NOT NULL,
    effect TEXT NOT NULL CHECK (effect IN ('allow', 'ask', 'deny')),
    thread_id TEXT REFERENCES threads (id) ON DELETE CASCADE,
    expires_at_ms INTEGER,
    source TEXT NOT NULL DEFAULT 'ui',
    description TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_permission_rules_unique_key
    ON permission_rules (scope, vector, matcher, COALESCE(thread_id, ''));

CREATE INDEX IF NOT EXISTS idx_permission_rules_scope_vector
    ON permission_rules (scope, vector, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS tool_approval_requests (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    turn_id TEXT,
    routine_id TEXT,
    routine_title TEXT,
    call_id TEXT NOT NULL,
    audit_seq INTEGER,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    origin_agent_id TEXT,
    tool_name TEXT NOT NULL,
    vector TEXT NOT NULL CHECK (vector IN ('workspace', 'shell', 'browser', 'mcp', 'routine')),
    risk_tier TEXT NOT NULL CHECK (risk_tier IN ('tier0_read', 'tier1_local_write', 'tier2_external_write', 'tier3_destructive')),
    rule_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    suggested_matcher TEXT,
    arguments_json TEXT NOT NULL,
    edited_arguments_json TEXT,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'edited', 'rejected', 'superseded')),
    steer_note TEXT,
    checkpoint_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tool_approval_requests_status
    ON tool_approval_requests (status, created_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_tool_approval_requests_thread
    ON tool_approval_requests (thread_id, status, created_at_ms DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_tool_approvals_one_pending_per_agent_thread
    ON tool_approval_requests (thread_id, agent_id) WHERE status = 'pending';

CREATE TABLE IF NOT EXISTS workspace_edit_journal (
    id TEXT PRIMARY KEY NOT NULL,
    turn_id TEXT,
    thread_id TEXT,
    call_id TEXT NOT NULL,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    tool_name TEXT NOT NULL,
    path TEXT NOT NULL,
    existed_before INTEGER NOT NULL CHECK (existed_before IN (0, 1)),
    before_content TEXT,
    after_content TEXT,
    added_lines INTEGER NOT NULL DEFAULT 0,
    removed_lines INTEGER NOT NULL DEFAULT 0,
    after_rev TEXT NOT NULL,
    reversible INTEGER NOT NULL DEFAULT 1 CHECK (reversible IN (0, 1)),
    reverted_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_workspace_edit_journal_agent
    ON workspace_edit_journal (agent_id, created_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_workspace_edit_journal_thread
    ON workspace_edit_journal (thread_id, created_at_ms DESC);

DELETE FROM permission_rules WHERE scope NOT LIKE 'agent:%';
";

const PERMISSION_RULE_COLUMNS: &str = "id, scope, vector, matcher, effect, thread_id, \
    expires_at_ms, source, description, created_at_ms, updated_at_ms";

const TOOL_APPROVAL_COLUMNS: &str = "id, thread_id, turn_id, routine_id, routine_title, call_id, \
    audit_seq, agent_id, origin_agent_id, tool_name, vector, risk_tier, rule_id, reason, \
    suggested_matcher, arguments_json, edited_arguments_json, status, steer_note, checkpoint_json, \
    created_at_ms, updated_at_ms";

const WORKSPACE_JOURNAL_COLUMNS: &str = "id, turn_id, thread_id, call_id, agent_id, tool_name, \
    path, existed_before, before_content, after_content, added_lines, removed_lines, after_rev, \
    reversible, reverted_at_ms, created_at_ms";

fn rule_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PermissionRuleRow> {
    let scope_raw: String = row.get(1)?;
    let scope = PermissionScope::parse(&scope_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            1,
            format!("invalid permission scope: {scope_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let vector_raw: String = row.get(2)?;
    let vector = PermissionVector::parse(&vector_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            2,
            format!("invalid permission vector: {vector_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let effect_raw: String = row.get(4)?;
    let effect = PermissionEffect::parse(&effect_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            4,
            format!("invalid permission effect: {effect_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    Ok(PermissionRuleRow {
        id: row.get(0)?,
        scope,
        vector,
        matcher: row.get(3)?,
        effect,
        thread_id: row.get(5)?,
        expires_at_ms: row.get(6)?,
        source: row.get(7)?,
        description: row.get(8)?,
        created_at_ms: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

fn approval_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ToolApprovalRequestRow> {
    let vector_raw: String = row.get(10)?;
    let vector = PermissionVector::parse(&vector_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            10,
            format!("invalid approval vector: {vector_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let tier_raw: String = row.get(11)?;
    let risk_tier = RiskTier::parse(&tier_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            11,
            format!("invalid risk tier: {tier_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let status_raw: String = row.get(17)?;
    let status = ToolApprovalStatus::parse(&status_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            17,
            format!("invalid approval status: {status_raw}"),
            rusqlite::types::Type::Text,
        )
    })?;
    let audit_seq_raw: Option<i64> = row.get(6)?;
    Ok(ToolApprovalRequestRow {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        turn_id: row.get(2)?,
        routine_id: row.get(3)?,
        routine_title: row.get(4)?,
        call_id: row.get(5)?,
        audit_seq: audit_seq_raw.and_then(|v| u64::try_from(v).ok()),
        agent_id: row.get(7)?,
        origin_agent_id: row.get(8)?,
        tool_name: row.get(9)?,
        vector,
        risk_tier,
        rule_id: row.get(12)?,
        reason: row.get(13)?,
        suggested_matcher: row.get(14)?,
        arguments_json: row.get(15)?,
        edited_arguments_json: row.get(16)?,
        status,
        steer_note: row.get(18)?,
        checkpoint_json: row.get(19)?,
        created_at_ms: row.get(20)?,
        updated_at_ms: row.get(21)?,
    })
}

fn journal_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkspaceEditJournalRow> {
    let existed_raw: i64 = row.get(7)?;
    let added_raw: i64 = row.get(10)?;
    let removed_raw: i64 = row.get(11)?;
    let reversible_raw: i64 = row.get(13)?;
    Ok(WorkspaceEditJournalRow {
        id: row.get(0)?,
        turn_id: row.get(1)?,
        thread_id: row.get(2)?,
        call_id: row.get(3)?,
        agent_id: row.get(4)?,
        tool_name: row.get(5)?,
        path: row.get(6)?,
        existed_before: existed_raw != 0,
        before_content: row.get(8)?,
        after_content: row.get(9)?,
        added_lines: u32::try_from(added_raw.max(0)).unwrap_or(u32::MAX),
        removed_lines: u32::try_from(removed_raw.max(0)).unwrap_or(u32::MAX),
        after_rev: row.get(12)?,
        reversible: reversible_raw != 0,
        reverted_at_ms: row.get(14)?,
        created_at_ms: row.get(15)?,
    })
}

fn validate_matcher(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::BadRequest {
            detail: "permission matcher must not be empty".into(),
        });
    }
    if trimmed.chars().count() > MAX_PERMISSION_MATCHER_CHARS {
        return Err(StoreError::BadRequest {
            detail: format!(
                "permission matcher must be at most {MAX_PERMISSION_MATCHER_CHARS} characters"
            ),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StoreError::BadRequest {
            detail: "permission matcher must not contain control characters".into(),
        });
    }
    Ok(trimmed.to_string())
}

fn bound_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        raw.to_string()
    } else {
        raw.chars().take(max_chars).collect()
    }
}

impl SqliteStore {
    pub(crate) fn migrate_permissions_and_governance(&self) -> Result<(), StoreError> {
        self.migrate_tool_audit_v10_statuses()?;
        self.conn
            .execute_batch(PERMISSIONS_DDL)
            .map_err(map_sqlite_write_error)
    }

    pub(crate) fn purge_legacy_global_permission_rules(&self) -> Result<(), StoreError> {
        if !self.table_exists("permission_rules")?
            || self.fail_closed_if_database_not_writable().is_err()
        {
            return Ok(());
        }
        let legacy_count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM permission_rules WHERE scope NOT LIKE 'agent:%'",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        if legacy_count > 0 {
            self.conn
                .execute(
                    "DELETE FROM permission_rules WHERE scope NOT LIKE 'agent:%'",
                    [],
                )
                .map_err(map_sqlite_write_error)?;
        }
        // Ensure unique key index exists even on dev databases migrated before the index was added.
        self.conn
            .execute_batch(
                "DELETE FROM permission_rules
                 WHERE rowid NOT IN (
                     SELECT MAX(rowid) FROM permission_rules
                     GROUP BY scope, vector, matcher, COALESCE(thread_id, '')
                 );
                 CREATE UNIQUE INDEX IF NOT EXISTS idx_permission_rules_unique_key
                     ON permission_rules (scope, vector, matcher, COALESCE(thread_id, ''));",
            )
            .map_err(map_sqlite_write_error)?;
        self.ensure_single_pending_interactive_card_indexes()?;
        Ok(())
    }

    fn ensure_single_pending_interactive_card_indexes(&self) -> Result<(), StoreError> {
        let has_approvals = self.table_exists("tool_approval_requests")?;
        let has_vault_reqs = self.table_exists("vault_secret_requests")?;
        if !has_approvals && !has_vault_reqs {
            return Ok(());
        }
        let has_audit = self.table_exists("tool_audit_log")?;
        let now_iso = super::now_rfc3339_z();
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        if has_approvals {
            if has_audit {
                let _ = txn.execute(
                    "UPDATE tool_audit_log
                     SET outcome_status = ?1,
                         ok = 0,
                         refuse_reason = 'superseded_duplicate_pending',
                         finished_at = ?2
                     WHERE outcome_status = 'awaiting_approval'
                       AND seq IN (
                           SELECT audit_seq FROM tool_approval_requests
                           WHERE status = 'pending'
                             AND audit_seq IS NOT NULL
                             AND rowid NOT IN (
                                 SELECT MAX(rowid) FROM tool_approval_requests
                                 WHERE status = 'pending'
                                 GROUP BY thread_id, agent_id
                             )
                       )",
                    params![ToolAuditOutcome::Interrupted.as_str(), now_iso],
                );
            }
            txn.execute(
                "UPDATE tool_approval_requests
                 SET status = 'superseded'
                 WHERE status = 'pending'
                   AND rowid NOT IN (
                       SELECT MAX(rowid) FROM tool_approval_requests
                       WHERE status = 'pending'
                       GROUP BY thread_id, agent_id
                   )",
                [],
            )
            .map_err(map_sqlite_write_error)?;
            txn.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_tool_approvals_one_pending_per_agent_thread
                     ON tool_approval_requests (thread_id, agent_id) WHERE status = 'pending';",
            )
            .map_err(map_sqlite_write_error)?;
        }
        if has_vault_reqs {
            txn.execute(
                "UPDATE vault_secret_requests
                 SET status = 'cancelled'
                 WHERE status = 'pending'
                   AND rowid NOT IN (
                       SELECT MAX(rowid) FROM vault_secret_requests
                       WHERE status = 'pending'
                       GROUP BY thread_id, agent_id
                   )",
                [],
            )
            .map_err(map_sqlite_write_error)?;
            txn.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_requests_one_pending_per_agent_thread
                     ON vault_secret_requests (thread_id, agent_id) WHERE status = 'pending';",
            )
            .map_err(map_sqlite_write_error)?;
        }
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(())
    }

    /// Clean up orphaned `tool_audit_log` rows left in `'pending'` or `'awaiting_approval'`
    /// after an unclean process restart (when no `'pending'` approval row still owns `audit_seq`).
    pub fn recover_orphaned_permission_audits(&self) -> Result<usize, StoreError> {
        if !self.table_exists("tool_audit_log")?
            || self.fail_closed_if_database_not_writable().is_err()
        {
            return Ok(0);
        }
        let now_iso = super::now_rfc3339_z();
        let has_approvals = self.table_exists("tool_approval_requests")?;
        let changed = if has_approvals {
            self.conn
                .execute(
                    "UPDATE tool_audit_log
                     SET outcome_status = 'interrupted', ok = 0,
                         refuse_reason = COALESCE(refuse_reason, 'process_restarted'),
                         finished_at = COALESCE(finished_at, ?1)
                     WHERE outcome_status = 'pending'
                        OR (outcome_status = 'awaiting_approval'
                            AND NOT EXISTS (
                                SELECT 1 FROM tool_approval_requests r
                                WHERE r.audit_seq = tool_audit_log.seq AND r.status = 'pending'
                            ))",
                    [&now_iso],
                )
                .map_err(map_sqlite_write_error)?
        } else {
            self.conn
                .execute(
                    "UPDATE tool_audit_log
                     SET outcome_status = 'interrupted', ok = 0,
                         refuse_reason = COALESCE(refuse_reason, 'process_restarted'),
                         finished_at = COALESCE(finished_at, ?1)
                     WHERE outcome_status IN ('pending', 'awaiting_approval')",
                    [&now_iso],
                )
                .map_err(map_sqlite_write_error)?
        };
        Ok(changed)
    }

    fn migrate_tool_audit_v10_statuses(&self) -> Result<(), StoreError> {
        if !self.table_exists("tool_audit_log")? {
            return self.migrate_tool_audit();
        }
        let create_sql: Option<String> = self
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tool_audit_log'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        if create_sql.as_deref().is_some_and(|sql| {
            sql.contains("awaiting_approval")
                && sql.contains("asked")
                && sql.contains("rejected_by_user")
        }) {
            return Ok(());
        }
        self.conn
            .execute_batch(
                "
                DROP INDEX IF EXISTS idx_tool_audit_turn;
                DROP INDEX IF EXISTS idx_tool_audit_agent;
                ALTER TABLE tool_audit_log RENAME TO tool_audit_log_v9_legacy;
                CREATE TABLE tool_audit_log (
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
                    created_at TEXT NOT NULL,
                    finished_at TEXT
                );
                INSERT INTO tool_audit_log (
                    seq, turn_id, thread_id, agent_id, call_id, tool_name, audit_token,
                    decision, rule_id, refuse_reason, outcome_status, ok, arguments_json,
                    created_at, finished_at
                )
                SELECT
                    seq, turn_id, thread_id, agent_id, call_id, tool_name, audit_token,
                    decision, rule_id, refuse_reason, outcome_status, ok, arguments_json,
                    created_at, finished_at
                FROM tool_audit_log_v9_legacy;
                DROP TABLE tool_audit_log_v9_legacy;
                CREATE INDEX idx_tool_audit_turn ON tool_audit_log (turn_id, seq);
                CREATE INDEX idx_tool_audit_agent ON tool_audit_log (agent_id, seq);
                ",
            )
            .map_err(map_sqlite_write_error)
    }

    fn upsert_permission_rule_in_txn(
        txn: &rusqlite::Transaction<'_>,
        existing_id: Option<&str>,
        input: &NewPermissionRule,
        now_ms: i64,
    ) -> Result<(PermissionRuleRow, OutboxEvent), StoreError> {
        let matcher = validate_matcher(&input.matcher)?;
        if matcher == crate::permissions::shell_parser::READ_ONLY_SHELL_MATCHER
            && input.effect == PermissionEffect::Deny
        {
            return Err(StoreError::BadRequest {
                detail: "`@read-only` only supports `allow` or `ask`".into(),
            });
        }
        let scope_str = input.scope.as_str();
        let thread_id = input
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let source = {
            let s = input.source.trim();
            if s.is_empty() { "ui" } else { s }
        };
        let description = input
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Opportunistically prune expired timed grants so `permission_rules` never accumulates dead rows.
        txn.execute(
            "DELETE FROM permission_rules WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            [now_ms],
        )
        .map_err(map_sqlite_write_error)?;

        let target_id = if let Some(edit_id) = existing_id.map(str::trim).filter(|s| !s.is_empty())
        {
            let found_scope: Option<String> = txn
                .query_row(
                    "SELECT scope FROM permission_rules WHERE id = ?1",
                    [edit_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            let Some(orig_scope) = found_scope else {
                return Err(StoreError::NotFound {
                    entity: format!("permission_rule:{edit_id}"),
                });
            };
            if orig_scope != scope_str {
                return Err(StoreError::BadRequest {
                    detail: "cannot change permission rule scope across agents".into(),
                });
            }
            // Remove any conflicting sibling row with the same `(scope, vector, matcher, thread_id)`
            // before updating `edit_id` so uniqueness holds cleanly.
            txn.execute(
                "DELETE FROM permission_rules
                 WHERE id != ?1 AND scope = ?2 AND vector = ?3 AND matcher = ?4
                   AND COALESCE(thread_id, '') = COALESCE(?5, '')",
                params![
                    edit_id,
                    scope_str,
                    input.vector.as_str(),
                    matcher,
                    thread_id
                ],
            )
            .map_err(map_sqlite_write_error)?;
            txn.execute(
                "UPDATE permission_rules
                 SET vector = ?1, matcher = ?2, effect = ?3, thread_id = ?4,
                     expires_at_ms = ?5, source = ?6, description = ?7, updated_at_ms = ?8
                 WHERE id = ?9",
                params![
                    input.vector.as_str(),
                    matcher,
                    input.effect.as_str(),
                    thread_id,
                    input.expires_at_ms,
                    source,
                    description,
                    now_ms,
                    edit_id,
                ],
            )
            .map_err(map_sqlite_write_error)?;
            edit_id.to_string()
        } else {
            let matched_existing: Option<String> = txn
                .query_row(
                    "SELECT id FROM permission_rules
                     WHERE scope = ?1 AND vector = ?2 AND matcher = ?3
                       AND COALESCE(thread_id, '') = COALESCE(?4, '')
                     LIMIT 1",
                    params![scope_str, input.vector.as_str(), matcher, thread_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if let Some(id) = matched_existing {
                txn.execute(
                    "UPDATE permission_rules
                     SET effect = ?1, expires_at_ms = ?2,
                         source = ?3, description = COALESCE(?4, description), updated_at_ms = ?5
                     WHERE id = ?6",
                    params![
                        input.effect.as_str(),
                        input.expires_at_ms,
                        source,
                        description,
                        now_ms,
                        id,
                    ],
                )
                .map_err(map_sqlite_write_error)?;
                id
            } else {
                let id = next_id("perm-rule");
                txn.execute(
                    "INSERT INTO permission_rules (
                        id, scope, vector, matcher, effect, thread_id, expires_at_ms,
                        source, description, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        id,
                        scope_str,
                        input.vector.as_str(),
                        matcher,
                        input.effect.as_str(),
                        thread_id,
                        input.expires_at_ms,
                        source,
                        description,
                        now_ms,
                        now_ms,
                    ],
                )
                .map_err(map_sqlite_write_error)?;
                id
            }
        };

        let row = txn
            .query_row(
                &format!("SELECT {PERMISSION_RULE_COLUMNS} FROM permission_rules WHERE id = ?1"),
                [&target_id],
                rule_from_row,
            )
            .map_err(map_sqlite_error)?;
        let outbox = Self::insert_outbox_event_in_txn(
            txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope: scope_str,
                status: PermissionsEventStatus::RuleSaved,
                thread_id: thread_id.map(str::to_string),
                approval_id: None,
            }),
        )?;
        Ok((row, outbox))
    }

    /// Create or update a permission rule/grant (`permission_rules`) and emit `permissions.updated` (`rule_saved`).
    pub fn save_permission_rule_with_outbox(
        &self,
        existing_id: Option<&str>,
        input: &NewPermissionRule,
        now_ms: i64,
    ) -> Result<(PermissionRuleRow, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let PermissionScope::Agent(ref aid) = input.scope;
        let _ = self.get_agent(aid)?;
        if let Some(tid) = input
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !self.thread_exists(tid)?
        {
            return Err(StoreError::NotFound {
                entity: format!("thread:{tid}"),
            });
        }
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let res = Self::upsert_permission_rule_in_txn(&txn, existing_id, input, now_ms)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(res)
    }

    /// Atomically upsert or declaratively replace an agent's permanent shell rules in a single
    /// `IMMEDIATE` SQLite transaction and emit one `permissions.updated` (`rule_saved`) outbox event.
    pub fn apply_permission_rules_batch_with_outbox(
        &self,
        scope: &PermissionScope,
        mode: PermissionBatchMode,
        rules: &[(String, PermissionEffect)],
        now_ms: i64,
    ) -> Result<(Vec<PermissionRuleRow>, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let PermissionScope::Agent(ref aid) = *scope;
        let _ = self.get_agent(aid)?;
        let scope_str = scope.as_str();

        let mut validated: Vec<(String, PermissionEffect)> = Vec::with_capacity(rules.len());
        for (raw_matcher, effect) in rules {
            let matcher = validate_matcher(raw_matcher)?;
            if matcher == crate::permissions::shell_parser::READ_ONLY_SHELL_MATCHER
                && *effect == PermissionEffect::Deny
            {
                return Err(StoreError::BadRequest {
                    detail: "`@read-only` only supports `allow` or `ask`".into(),
                });
            }
            validated.push((matcher, *effect));
        }

        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        txn.execute(
            "DELETE FROM permission_rules WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1",
            [now_ms],
        )
        .map_err(map_sqlite_write_error)?;

        if mode == PermissionBatchMode::Replace {
            let retained: std::collections::BTreeSet<&str> = validated
                .iter()
                .filter(|(m, eff)| {
                    !((m == "*" || m == crate::permissions::shell_parser::READ_ONLY_SHELL_MATCHER)
                        && *eff == PermissionEffect::Ask)
                })
                .map(|(m, _)| m.as_str())
                .collect();

            let existing_permanent: Vec<(String, String)> = {
                let mut stmt = txn
                    .prepare(
                        "SELECT id, matcher FROM permission_rules
                         WHERE scope = ?1 AND vector = 'shell'
                           AND COALESCE(thread_id, '') = ''
                           AND expires_at_ms IS NULL",
                    )
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map([&scope_str], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            };

            for (existing_id, existing_matcher) in existing_permanent {
                if !retained.contains(existing_matcher.as_str()) {
                    txn.execute("DELETE FROM permission_rules WHERE id = ?1", [&existing_id])
                        .map_err(map_sqlite_write_error)?;
                }
            }
        }

        for (matcher, effect) in &validated {
            if (matcher == "*"
                || matcher == crate::permissions::shell_parser::READ_ONLY_SHELL_MATCHER)
                && *effect == PermissionEffect::Ask
            {
                txn.execute(
                    "DELETE FROM permission_rules
                     WHERE scope = ?1 AND vector = 'shell' AND matcher = ?2
                       AND COALESCE(thread_id, '') = ''
                       AND expires_at_ms IS NULL",
                    params![scope_str, matcher],
                )
                .map_err(map_sqlite_write_error)?;
                continue;
            }

            let matched_existing: Option<String> = txn
                .query_row(
                    "SELECT id FROM permission_rules
                     WHERE scope = ?1 AND vector = 'shell' AND matcher = ?2
                       AND COALESCE(thread_id, '') = ''
                     LIMIT 1",
                    params![scope_str, matcher],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;

            if let Some(id) = matched_existing {
                txn.execute(
                    "UPDATE permission_rules
                     SET effect = ?1, expires_at_ms = NULL, source = 'ui', updated_at_ms = ?2
                     WHERE id = ?3",
                    params![effect.as_str(), now_ms, id],
                )
                .map_err(map_sqlite_write_error)?;
            } else {
                let id = next_id("perm-rule");
                txn.execute(
                    "INSERT INTO permission_rules (
                        id, scope, vector, matcher, effect, thread_id, expires_at_ms,
                        source, description, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, 'shell', ?3, ?4, NULL, NULL, 'ui', NULL, ?5, ?6)",
                    params![id, scope_str, matcher, effect.as_str(), now_ms, now_ms],
                )
                .map_err(map_sqlite_write_error)?;
            }
        }

        let active_rows = {
            let mut stmt = txn
                .prepare(&format!(
                    "SELECT {PERMISSION_RULE_COLUMNS} FROM permission_rules
                     WHERE scope = ?1 AND vector = 'shell'
                       AND (expires_at_ms IS NULL OR expires_at_ms > ?2)
                     ORDER BY vector ASC, matcher ASC, id ASC"
                ))
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(params![scope_str, now_ms], rule_from_row)
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };

        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope: scope_str,
                status: PermissionsEventStatus::RuleSaved,
                thread_id: None,
                approval_id: None,
            }),
        )?;

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((active_rows, outbox))
    }

    /// Delete a permission rule/grant by id and emit `permissions.updated` (`rule_deleted`).
    pub fn delete_permission_rule_with_outbox(
        &self,
        rule_id: &str,
    ) -> Result<OutboxEvent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let existing: Option<(String, Option<String>)> = txn
            .query_row(
                "SELECT scope, thread_id FROM permission_rules WHERE id = ?1",
                [rule_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some((scope, thread_id)) = existing else {
            return Err(StoreError::NotFound {
                entity: format!("permission_rule:{rule_id}"),
            });
        };
        txn.execute("DELETE FROM permission_rules WHERE id = ?1", [rule_id])
            .map_err(map_sqlite_write_error)?;
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope,
                status: PermissionsEventStatus::RuleDeleted,
                thread_id,
                approval_id: None,
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(outbox)
    }

    /// List permission rules, optionally filtered to one `agent:<id>` scope and active at `now_ms`.
    pub fn list_permission_rules(
        &self,
        scope: Option<&PermissionScope>,
        active_at_ms: Option<i64>,
    ) -> Result<Vec<PermissionRuleRow>, StoreError> {
        if !self.table_exists("permission_rules")? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if let Some(sc) = scope {
            let scope_str = sc.as_str();
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {PERMISSION_RULE_COLUMNS} FROM permission_rules \
                     WHERE scope = ?1 ORDER BY vector ASC, matcher ASC, id ASC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([scope_str], rule_from_row)
                .map_err(map_sqlite_error)?;
            for r in rows {
                let row = r.map_err(map_sqlite_error)?;
                if active_at_ms.is_none_or(|now| row.expires_at_ms.is_none_or(|exp| now < exp)) {
                    out.push(row);
                }
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT {PERMISSION_RULE_COLUMNS} FROM permission_rules \
                     WHERE scope LIKE 'agent:%' \
                     ORDER BY scope ASC, vector ASC, matcher ASC, id ASC"
                ))
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([], rule_from_row)
                .map_err(map_sqlite_error)?;
            for r in rows {
                let row = r.map_err(map_sqlite_error)?;
                if active_at_ms.is_none_or(|now| row.expires_at_ms.is_none_or(|exp| now < exp)) {
                    out.push(row);
                }
            }
        }
        Ok(out)
    }

    /// Load all active `agent:<agent_id>` rules for deterministic policy evaluation.
    pub fn list_effective_rules_for_agent(
        &self,
        agent_id: &str,
        now_ms: i64,
    ) -> Result<Vec<PermissionRuleRow>, StoreError> {
        if !self.table_exists("permission_rules")? {
            return Ok(Vec::new());
        }
        let agent_scope = format!("agent:{agent_id}");
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {PERMISSION_RULE_COLUMNS} FROM permission_rules
                 WHERE scope = ?1
                   AND (expires_at_ms IS NULL OR expires_at_ms > ?2)
                 ORDER BY updated_at_ms DESC, id ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![agent_scope, now_ms], rule_from_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Persist a new `pending` approval ticket and emit `permissions.updated` (`approval_requested`),
    /// atomically superseding any prior `pending` approval for the same `(thread_id, agent_id)`.
    pub fn create_tool_approval_request_with_outbox(
        &self,
        input: &NewToolApprovalRequest,
        now_ms: i64,
    ) -> Result<(ToolApprovalRequestRow, Vec<OutboxEvent>), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let id = next_id("appr");
        let audit_seq_i64 = input.audit_seq.and_then(|v| i64::try_from(v).ok());
        let bounded_args = bound_chars(&input.arguments_json, MAX_APPROVAL_ARGUMENTS_JSON_CHARS);
        let now_iso = super::now_rfc3339_z();
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        let prior_pending: Vec<(String, Option<i64>)> = {
            let mut stmt = txn
                .prepare(
                    "SELECT id, audit_seq FROM tool_approval_requests
                     WHERE thread_id = ?1 AND agent_id = ?2 AND status = 'pending'
                     ORDER BY created_at_ms ASC, rowid ASC",
                )
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map(params![input.thread_id, input.agent_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .map_err(map_sqlite_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };

        let mut outboxes = Vec::with_capacity(prior_pending.len() + 1);
        for (old_id, old_audit_seq) in prior_pending {
            let changed = txn
                .execute(
                    "UPDATE tool_approval_requests
                     SET status = 'superseded', updated_at_ms = ?1
                     WHERE id = ?2 AND status = 'pending'",
                    params![now_ms, old_id],
                )
                .map_err(map_sqlite_write_error)?;
            if changed > 0 {
                if let Some(seq) = old_audit_seq {
                    let _ = txn.execute(
                        "UPDATE tool_audit_log
                         SET outcome_status = ?1,
                             ok = 0,
                             refuse_reason = 'superseded_by_newer_request',
                             finished_at = ?2
                         WHERE seq = ?3 AND outcome_status = 'awaiting_approval'",
                        params![ToolAuditOutcome::Interrupted.as_str(), now_iso, seq],
                    );
                }
                outboxes.push(Self::insert_outbox_event_in_txn(
                    &txn,
                    RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                        scope: format!("agent:{}", input.agent_id),
                        status: PermissionsEventStatus::ApprovalSuperseded,
                        thread_id: Some(input.thread_id.clone()),
                        approval_id: Some(old_id),
                    }),
                )?);
            }
        }

        txn.execute(
            "INSERT INTO tool_approval_requests (
                id, thread_id, turn_id, routine_id, routine_title, call_id, audit_seq,
                agent_id, origin_agent_id, tool_name, vector, risk_tier, rule_id, reason,
                suggested_matcher, arguments_json, edited_arguments_json, status, steer_note,
                checkpoint_json, created_at_ms, updated_at_ms
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, NULL, 'pending', NULL,
                ?17, ?18, ?19
             )",
            params![
                id,
                input.thread_id,
                input.turn_id,
                input.routine_id,
                input.routine_title,
                input.call_id,
                audit_seq_i64,
                input.agent_id,
                input.origin_agent_id,
                input.tool_name,
                input.vector.as_str(),
                input.risk_tier.as_str(),
                input.rule_id,
                input.reason,
                input.suggested_matcher,
                bounded_args,
                input.checkpoint_json,
                now_ms,
                now_ms,
            ],
        )
        .map_err(map_sqlite_write_error)?;
        // Bound non-pending historical approval rows while never evicting active `pending` cards.
        txn.execute(
            "DELETE FROM tool_approval_requests
             WHERE status != 'pending'
               AND id NOT IN (
                   SELECT id FROM tool_approval_requests
                   WHERE status != 'pending'
                   ORDER BY updated_at_ms DESC, rowid DESC
                   LIMIT ?1
               )",
            [MAX_TOOL_APPROVAL_HISTORY as i64],
        )
        .map_err(map_sqlite_write_error)?;
        let row = txn
            .query_row(
                &format!(
                    "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests WHERE id = ?1"
                ),
                [&id],
                approval_from_row,
            )
            .map_err(map_sqlite_error)?;
        outboxes.push(Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope: format!("agent:{}", input.agent_id),
                status: PermissionsEventStatus::ApprovalRequested,
                thread_id: Some(input.thread_id.clone()),
                approval_id: Some(id),
            }),
        )?);
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((row, outboxes))
    }

    /// Fetch one approval request by id.
    pub fn get_tool_approval_request(
        &self,
        approval_id: &str,
    ) -> Result<ToolApprovalRequestRow, StoreError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests WHERE id = ?1"
                ),
                [approval_id],
                approval_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("tool_approval:{approval_id}"),
            })
    }

    /// List approval tickets ordered newest first, optionally filtered by `thread_id` and/or `status`.
    pub fn list_tool_approval_requests(
        &self,
        thread_id: Option<&str>,
        status: Option<ToolApprovalStatus>,
        limit: usize,
    ) -> Result<Vec<ToolApprovalRequestRow>, StoreError> {
        if !self.table_exists("tool_approval_requests")? {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 200) as i64;
        match (thread_id, status) {
            (Some(tid), Some(st)) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests
                         WHERE thread_id = ?1 AND status = ?2
                         ORDER BY created_at_ms DESC, id DESC LIMIT ?3"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![tid, st.as_str(), capped], approval_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (Some(tid), None) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests
                         WHERE thread_id = ?1
                         ORDER BY created_at_ms DESC, id DESC LIMIT ?2"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![tid, capped], approval_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (None, Some(st)) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests
                         WHERE status = ?1
                         ORDER BY created_at_ms DESC, id DESC LIMIT ?2"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![st.as_str(), capped], approval_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (None, None) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests
                         ORDER BY created_at_ms DESC, id DESC LIMIT ?1"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map([capped], approval_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
        }
    }

    /// Count currently `pending` approval tickets across the whole crew.
    pub fn count_pending_tool_approvals(&self) -> Result<usize, StoreError> {
        if !self.table_exists("tool_approval_requests")? {
            return Ok(0);
        }
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM tool_approval_requests WHERE status = 'pending'",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(usize::try_from(count.max(0)).unwrap_or(0))
    }

    /// List `pending` approval tickets for one `agent_id`, ordered newest first.
    pub fn list_pending_tool_approval_requests_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ToolApprovalRequestRow>, StoreError> {
        if !self.table_exists("tool_approval_requests")? {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 200) as i64;
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests
                 WHERE agent_id = ?1 AND status = 'pending'
                 ORDER BY created_at_ms DESC, id DESC LIMIT ?2"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![agent_id, capped], approval_from_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Distinct `agent_id`s currently parked on a `pending` approval or Vault secret card in `thread_id`.
    pub fn parked_interactive_agent_ids_on_thread(
        &self,
        thread_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut ids = std::collections::BTreeSet::new();
        if self.table_exists("tool_approval_requests")? {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT DISTINCT agent_id FROM tool_approval_requests
                     WHERE thread_id = ?1 AND status = 'pending'",
                )
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([thread_id], |row| row.get::<_, String>(0))
                .map_err(map_sqlite_error)?;
            for row in rows {
                ids.insert(row.map_err(map_sqlite_error)?);
            }
        }
        if self.table_exists("vault_secret_requests")? {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT DISTINCT agent_id FROM vault_secret_requests
                     WHERE thread_id = ?1 AND status = 'pending'",
                )
                .map_err(map_sqlite_error)?;
            let rows = stmt
                .query_map([thread_id], |row| row.get::<_, String>(0))
                .map_err(map_sqlite_error)?;
            for row in rows {
                ids.insert(row.map_err(map_sqlite_error)?);
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// Whether `agent_id` currently has a `pending` approval or Vault secret card in `thread_id`.
    pub fn has_pending_interactive_card_on_thread(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Result<bool, StoreError> {
        if self.table_exists("tool_approval_requests")? {
            let hit: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM tool_approval_requests
                     WHERE thread_id = ?1 AND agent_id = ?2 AND status = 'pending' LIMIT 1",
                    params![thread_id, agent_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        if self.table_exists("vault_secret_requests")? {
            let hit: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM vault_secret_requests
                     WHERE thread_id = ?1 AND agent_id = ?2 AND status = 'pending' LIMIT 1",
                    params![thread_id, agent_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `agent_id` currently has any `pending` approval or Vault secret card across all threads.
    pub fn agent_has_pending_interactive_card(&self, agent_id: &str) -> Result<bool, StoreError> {
        if self.table_exists("tool_approval_requests")? {
            let hit: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM tool_approval_requests
                     WHERE agent_id = ?1 AND status = 'pending' LIMIT 1",
                    [agent_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        if self.table_exists("vault_secret_requests")? {
            let hit: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM vault_secret_requests
                     WHERE agent_id = ?1 AND status = 'pending' LIMIT 1",
                    [agent_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Atomically transition a `pending` approval ticket (`approved | edited | rejected`) AND
    /// upsert zero or more companion grant/deny rules in a single `IMMEDIATE` transaction so any
    /// rule validation failure never leaves the approval orphaned in a resolved state.
    pub fn resolve_tool_approval_and_rules_with_outbox(
        &self,
        approval_id: &str,
        new_status: ToolApprovalStatus,
        edited_arguments_json: Option<&str>,
        steer_note: Option<&str>,
        rules: &[NewPermissionRule],
        now_ms: i64,
    ) -> Result<(ToolApprovalRequestRow, Vec<OutboxEvent>), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let event_status = match new_status {
            ToolApprovalStatus::Approved => PermissionsEventStatus::ApprovalApproved,
            ToolApprovalStatus::Edited => PermissionsEventStatus::ApprovalEdited,
            ToolApprovalStatus::Rejected => PermissionsEventStatus::ApprovalRejected,
            ToolApprovalStatus::Superseded => PermissionsEventStatus::ApprovalSuperseded,
            ToolApprovalStatus::Pending => {
                return Err(StoreError::BadRequest {
                    detail: "cannot resolve approval to pending".into(),
                });
            }
        };
        for rule in rules {
            let _ = validate_matcher(&rule.matcher)?;
        }
        let bounded_edited =
            edited_arguments_json.map(|s| bound_chars(s, MAX_APPROVAL_ARGUMENTS_JSON_CHARS));

        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let existing = txn
            .query_row(
                &format!(
                    "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests WHERE id = ?1"
                ),
                [approval_id],
                approval_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("tool_approval:{approval_id}"),
            })?;
        if existing.status != ToolApprovalStatus::Pending {
            return Err(StoreError::BadRequest {
                detail: "approval_already_resolved".into(),
            });
        }
        for rule in rules {
            if rule.scope.agent_id() != Some(existing.agent_id.as_str()) {
                return Err(StoreError::BadRequest {
                    detail: "approval rule scope must match approval agent".into(),
                });
            }
        }

        txn.execute(
            "UPDATE tool_approval_requests
             SET status = ?1, edited_arguments_json = ?2, steer_note = ?3, updated_at_ms = ?4
             WHERE id = ?5 AND status = 'pending'",
            params![
                new_status.as_str(),
                bounded_edited.as_deref(),
                steer_note,
                now_ms,
                approval_id,
            ],
        )
        .map_err(map_sqlite_write_error)?;
        let updated = txn
            .query_row(
                &format!(
                    "SELECT {TOOL_APPROVAL_COLUMNS} FROM tool_approval_requests WHERE id = ?1"
                ),
                [approval_id],
                approval_from_row,
            )
            .map_err(map_sqlite_error)?;

        let mut outboxes = Vec::with_capacity(1 + rules.len());
        outboxes.push(Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope: format!("agent:{}", updated.agent_id),
                status: event_status,
                thread_id: Some(updated.thread_id.clone()),
                approval_id: Some(updated.id.clone()),
            }),
        )?);

        for rule in rules {
            let (_, rule_outbox) = Self::upsert_permission_rule_in_txn(&txn, None, rule, now_ms)?;
            outboxes.push(rule_outbox);
        }

        if new_status == ToolApprovalStatus::Rejected
            && let Some(seq) = updated.audit_seq
        {
            let now_iso = super::now_rfc3339_z();
            let reason = steer_note.unwrap_or("rejected_by_operator");
            let _ = txn.execute(
                "UPDATE tool_audit_log
                 SET outcome_status = ?1, ok = 0, refuse_reason = ?2, finished_at = ?3
                 WHERE seq = ?4",
                params![
                    ToolAuditOutcome::RejectedByUser.as_str(),
                    reason,
                    now_iso,
                    seq as i64
                ],
            );
        }

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((updated, outboxes))
    }

    /// Atomically transition a `pending` approval ticket (`approved | edited | rejected`) AND
    /// optionally upsert a companion grant/deny rule in a single `IMMEDIATE` transaction so a rule
    /// validation failure never leaves the approval orphaned in a resolved state.
    pub fn resolve_tool_approval_and_optional_rule_with_outbox(
        &self,
        approval_id: &str,
        new_status: ToolApprovalStatus,
        edited_arguments_json: Option<&str>,
        steer_note: Option<&str>,
        optional_rule: Option<&NewPermissionRule>,
        now_ms: i64,
    ) -> Result<(ToolApprovalRequestRow, Vec<OutboxEvent>), StoreError> {
        let rules = optional_rule.map(std::slice::from_ref).unwrap_or(&[]);
        self.resolve_tool_approval_and_rules_with_outbox(
            approval_id,
            new_status,
            edited_arguments_json,
            steer_note,
            rules,
            now_ms,
        )
    }

    /// Atomically transition a `pending` approval ticket to `approved | edited | rejected` and emit outbox event.
    pub fn resolve_tool_approval_request_with_outbox(
        &self,
        approval_id: &str,
        new_status: ToolApprovalStatus,
        edited_arguments_json: Option<&str>,
        steer_note: Option<&str>,
        now_ms: i64,
    ) -> Result<(ToolApprovalRequestRow, OutboxEvent), StoreError> {
        let (updated, mut outboxes) = self.resolve_tool_approval_and_optional_rule_with_outbox(
            approval_id,
            new_status,
            edited_arguments_json,
            steer_note,
            None,
            now_ms,
        )?;
        let outbox = outboxes.pop().ok_or_else(|| StoreError::Internal {
            detail: "missing approval outbox event".into(),
        })?;
        Ok((updated, outbox))
    }

    /// Supersede all `pending` approvals on `thread_id` when a newer human turn arrives, Stop is clicked,
    /// or the thread is deleted.
    pub fn supersede_pending_approvals_for_thread(
        &self,
        thread_id: &str,
        now_ms: i64,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        self.supersede_pending_approvals_filtered(thread_id, None, now_ms)
    }

    /// Supersede `pending` approvals on `thread_id` belonging to agents no longer in `retained_member_ids`.
    pub fn supersede_pending_approvals_for_excluded_members(
        &self,
        thread_id: &str,
        retained_member_ids: &[String],
        now_ms: i64,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        self.supersede_pending_approvals_filtered(thread_id, Some(retained_member_ids), now_ms)
    }

    fn supersede_pending_approvals_filtered(
        &self,
        thread_id: &str,
        retained_member_ids: Option<&[String]>,
        now_ms: i64,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        if !self.table_exists("tool_approval_requests")? {
            return Ok(Vec::new());
        }
        let pending: Vec<_> = self
            .list_tool_approval_requests(Some(thread_id), Some(ToolApprovalStatus::Pending), 200)?
            .into_iter()
            .filter(|item| {
                retained_member_ids.is_none_or(|kept| !kept.iter().any(|k| k == &item.agent_id))
            })
            .collect();
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let now_iso = super::now_rfc3339_z();
        let mut events = Vec::with_capacity(pending.len());
        for item in pending {
            let changed = txn
                .execute(
                    "UPDATE tool_approval_requests
                     SET status = 'superseded', updated_at_ms = ?1
                     WHERE id = ?2 AND status = 'pending'",
                    params![now_ms, item.id],
                )
                .map_err(map_sqlite_write_error)?;
            if changed > 0 {
                if let Some(seq) = item.audit_seq {
                    let _ = txn.execute(
                        "UPDATE tool_audit_log
                         SET outcome_status = ?1, ok = 0, refuse_reason = 'superseded_by_operator', finished_at = ?2
                         WHERE seq = ?3 AND outcome_status = 'awaiting_approval'",
                        params![ToolAuditOutcome::Interrupted.as_str(), now_iso, seq as i64],
                    );
                }
                events.push(Self::insert_outbox_event_in_txn(
                    &txn,
                    RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                        scope: format!("agent:{}", item.agent_id),
                        status: PermissionsEventStatus::ApprovalSuperseded,
                        thread_id: Some(item.thread_id),
                        approval_id: Some(item.id),
                    }),
                )?);
            }
        }
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(events)
    }

    /// Record a bounded workspace edit snapshot for 1-click revert.
    pub fn record_workspace_edit_journal_entry(
        &self,
        entry: &NewWorkspaceEditJournalEntry,
        now_ms: i64,
    ) -> Result<WorkspaceEditJournalRow, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let id = next_id("ws-edit");
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "INSERT INTO workspace_edit_journal (
                id, turn_id, thread_id, call_id, agent_id, tool_name, path,
                existed_before, before_content, after_content, added_lines, removed_lines,
                after_rev, reversible, reverted_at_ms, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15)",
            params![
                id,
                entry.turn_id,
                entry.thread_id,
                entry.call_id,
                entry.agent_id,
                entry.tool_name,
                entry.path,
                i64::from(entry.existed_before),
                entry.before_content,
                entry.after_content,
                i64::from(entry.added_lines),
                i64::from(entry.removed_lines),
                entry.after_rev,
                i64::from(entry.reversible),
                now_ms,
            ],
        )
        .map_err(map_sqlite_write_error)?;
        txn.execute(
            "DELETE FROM workspace_edit_journal
             WHERE agent_id = ?1
               AND id NOT IN (
                   SELECT id FROM workspace_edit_journal
                   WHERE agent_id = ?1
                   ORDER BY created_at_ms DESC, rowid DESC
                   LIMIT ?2
               )",
            params![entry.agent_id, MAX_WORKSPACE_EDIT_JOURNAL_PER_AGENT as i64],
        )
        .map_err(map_sqlite_write_error)?;
        let row = txn
            .query_row(
                &format!(
                    "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal WHERE id = ?1"
                ),
                [&id],
                journal_from_row,
            )
            .map_err(map_sqlite_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(row)
    }

    /// Fetch one workspace edit journal entry by id.
    pub fn get_workspace_edit_journal_entry(
        &self,
        entry_id: &str,
    ) -> Result<WorkspaceEditJournalRow, StoreError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal WHERE id = ?1"
                ),
                [entry_id],
                journal_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("workspace_edit:{entry_id}"),
            })
    }

    /// List recent workspace edit journal entries filtered by `agent_id` and/or `thread_id`.
    pub fn list_workspace_edit_journal(
        &self,
        agent_id: Option<&str>,
        thread_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WorkspaceEditJournalRow>, StoreError> {
        if !self.table_exists("workspace_edit_journal")? {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 200) as i64;
        match (agent_id, thread_id) {
            (Some(aid), Some(tid)) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal
                         WHERE agent_id = ?1 AND thread_id = ?2
                         ORDER BY created_at_ms DESC, rowid DESC LIMIT ?3"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![aid, tid, capped], journal_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (Some(aid), None) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal
                         WHERE agent_id = ?1
                         ORDER BY created_at_ms DESC, rowid DESC LIMIT ?2"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![aid, capped], journal_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (None, Some(tid)) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal
                         WHERE thread_id = ?1
                         ORDER BY created_at_ms DESC, rowid DESC LIMIT ?2"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map(params![tid, capped], journal_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
            (None, None) => {
                let mut stmt = self
                    .conn
                    .prepare(&format!(
                        "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal
                         ORDER BY created_at_ms DESC, rowid DESC LIMIT ?1"
                    ))
                    .map_err(map_sqlite_error)?;
                let rows = stmt
                    .query_map([capped], journal_from_row)
                    .map_err(map_sqlite_error)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)
            }
        }
    }

    /// Atomically mark a workspace edit journal entry as reverted and emit `workspace_edit_reverted`.
    pub fn mark_workspace_edit_reverted_with_outbox(
        &self,
        entry_id: &str,
        now_ms: i64,
    ) -> Result<(WorkspaceEditJournalRow, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let txn = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let existing = txn
            .query_row(
                &format!(
                    "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal WHERE id = ?1"
                ),
                [entry_id],
                journal_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("workspace_edit:{entry_id}"),
            })?;
        if existing.reverted_at_ms.is_some() {
            return Err(StoreError::BadRequest {
                detail: "edit_already_reverted".into(),
            });
        }
        txn.execute(
            "UPDATE workspace_edit_journal SET reverted_at_ms = ?1 WHERE id = ?2 AND reverted_at_ms IS NULL",
            params![now_ms, entry_id],
        )
        .map_err(map_sqlite_write_error)?;
        let updated = txn
            .query_row(
                &format!(
                    "SELECT {WORKSPACE_JOURNAL_COLUMNS} FROM workspace_edit_journal WHERE id = ?1"
                ),
                [entry_id],
                journal_from_row,
            )
            .map_err(map_sqlite_error)?;
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
                scope: format!("agent:{}", updated.agent_id),
                status: PermissionsEventStatus::WorkspaceEditReverted,
                thread_id: updated.thread_id.clone(),
                approval_id: None,
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((updated, outbox))
    }

    /// Mark a workspace edit journal entry as reverted.
    pub fn mark_workspace_edit_reverted(
        &self,
        entry_id: &str,
        now_ms: i64,
    ) -> Result<WorkspaceEditJournalRow, StoreError> {
        self.mark_workspace_edit_reverted_with_outbox(entry_id, now_ms)
            .map(|(row, _)| row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(dir.path().join("perm.sqlite")).expect("open");
        store.migrate().expect("migrate");
        (dir, store)
    }

    #[test]
    fn v10_migrates_v9_audit_rows_enforces_unique_rules_and_rolls_back_approval_on_invalid_rule() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("upgrade.sqlite");
        let store = SqliteStore::open(&db_path).expect("open");
        assert!(store.migrate_with_failure(10).is_err());
        assert_eq!(store.schema_version().expect("v9"), 9);
        store
            .conn
            .execute(
                "INSERT INTO tool_audit_log (turn_id, thread_id, agent_id, call_id, tool_name, \
                 audit_token, decision, rule_id, refuse_reason, outcome_status, ok, arguments_json, \
                 created_at, finished_at) \
                 VALUES ('t-v9', 'thr-v9', 'helios', 'c-v9', 'read_file', 'tok', 'allowed', \
                 NULL, NULL, 'executed', 1, '{}', '1.0Z', '2.0Z')",
                [],
            )
            .expect("insert v9 audit row");

        store.migrate().expect("upgrade from v9");
        assert_eq!(
            store.schema_version().expect("latest"),
            crate::store::LATEST_SCHEMA_VERSION
        );
        let preserved = store.list_tool_audit_for_turn("t-v9").expect("v9 row");
        assert_eq!(preserved.len(), 1);

        let agent = store.create_agent("Helios").expect("agent");
        let other_agent = store.create_agent("Nova").expect("other");
        let thread = store.create_thread(&agent.id).expect("thread");

        let (r1, _) = store
            .save_permission_rule_with_outbox(
                None,
                &NewPermissionRule {
                    scope: PermissionScope::Agent(agent.id.clone()),
                    vector: PermissionVector::Shell,
                    matcher: "gh pr create *".into(),
                    effect: PermissionEffect::Ask,
                    thread_id: None,
                    expires_at_ms: None,
                    source: "ui".into(),
                    description: Some("Review PRs".into()),
                },
                1_000,
            )
            .expect("save rule");

        // Cross-agent scope mutation on `existing_id` MUST fail closed!
        let cross_scope_err = store.save_permission_rule_with_outbox(
            Some(&r1.id),
            &NewPermissionRule {
                scope: PermissionScope::Agent(other_agent.id),
                vector: PermissionVector::Shell,
                matcher: "gh pr create *".into(),
                effect: PermissionEffect::Allow,
                thread_id: None,
                expires_at_ms: None,
                source: "ui".into(),
                description: None,
            },
            1_500,
        );
        assert!(cross_scope_err.is_err());

        // Atomic approval + invalid rule (> 256 chars) MUST leave approval `pending`!
        let (appr, _) = store
            .create_tool_approval_request_with_outbox(
                &NewToolApprovalRequest {
                    thread_id: thread.id.clone(),
                    turn_id: Some("turn-1".into()),
                    routine_id: None,
                    routine_title: None,
                    call_id: "call-1".into(),
                    audit_seq: None,
                    agent_id: agent.id.clone(),
                    origin_agent_id: None,
                    tool_name: "shell_exec".into(),
                    vector: PermissionVector::Shell,
                    risk_tier: RiskTier::Tier2ExternalWrite,
                    rule_id: "default.ask".into(),
                    reason: "External command".into(),
                    suggested_matcher: Some("git push *".into()),
                    arguments_json: r#"{"command":"git push origin feat"}"#.into(),
                    checkpoint_json: r#"{"version":1}"#.into(),
                },
                3_000,
            )
            .expect("create approval");

        let oversized_rule = NewPermissionRule {
            scope: PermissionScope::Agent(agent.id.clone()),
            vector: PermissionVector::Shell,
            matcher: "x".repeat(MAX_PERMISSION_MATCHER_CHARS + 5),
            effect: PermissionEffect::Allow,
            thread_id: None,
            expires_at_ms: None,
            source: "approval_grant".into(),
            description: None,
        };
        assert!(
            store
                .resolve_tool_approval_and_optional_rule_with_outbox(
                    &appr.id,
                    ToolApprovalStatus::Approved,
                    None,
                    None,
                    Some(&oversized_rule),
                    4_000,
                )
                .is_err(),
            "oversized rule matcher must fail atomically"
        );
        assert_eq!(
            store
                .get_tool_approval_request(&appr.id)
                .expect("still exists")
                .status,
            ToolApprovalStatus::Pending,
            "failed rule validation must NOT commit partial approval resolution"
        );
    }

    #[test]
    fn superseding_pending_approvals_clears_only_target_thread_or_removed_members() {
        let (_dir, store) = fixture();
        let a1 = store.create_agent("Helios").expect("a1");
        let a2 = store.create_agent("Nova").expect("a2");
        let (circle, _) = store
            .create_group_thread(&[a1.id.clone(), a2.id.clone()])
            .expect("circle");

        for aid in [&a1.id, &a2.id] {
            store
                .create_tool_approval_request_with_outbox(
                    &NewToolApprovalRequest {
                        thread_id: circle.id.clone(),
                        turn_id: None,
                        routine_id: None,
                        routine_title: None,
                        call_id: "c1".into(),
                        audit_seq: None,
                        agent_id: aid.clone(),
                        origin_agent_id: None,
                        tool_name: "shell_exec".into(),
                        vector: PermissionVector::Shell,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        rule_id: "r".into(),
                        reason: "ask".into(),
                        suggested_matcher: None,
                        arguments_json: "{}".into(),
                        checkpoint_json: "{}".into(),
                    },
                    1_000,
                )
                .expect("create");
        }
        // Keep only `a1` -> `a2`'s pending approval is superseded while `a1` remains pending!
        let evs = store
            .supersede_pending_approvals_for_excluded_members(
                &circle.id,
                std::slice::from_ref(&a1.id),
                2_000,
            )
            .expect("supersede excluded");
        assert_eq!(evs.len(), 1);
        assert_eq!(store.count_pending_tool_approvals().expect("remaining"), 1);
    }

    #[test]
    fn same_agent_and_thread_supersedes_prior_pending_approval_while_distinct_agents_coexist() {
        let (_dir, store) = fixture();
        let a1 = store.create_agent("Helios").expect("a1");
        let a2 = store.create_agent("Nova").expect("a2");
        let (circle, _) = store
            .create_group_thread(&[a1.id.clone(), a2.id.clone()])
            .expect("circle");

        let make_req = |agent_id: &str, call_id: &str, cmd: &str| NewToolApprovalRequest {
            thread_id: circle.id.clone(),
            turn_id: Some("turn-dup".into()),
            routine_id: None,
            routine_title: None,
            call_id: call_id.into(),
            audit_seq: None,
            agent_id: agent_id.into(),
            origin_agent_id: None,
            tool_name: "shell_exec".into(),
            vector: PermissionVector::Shell,
            risk_tier: RiskTier::Tier2ExternalWrite,
            rule_id: "default.ask".into(),
            reason: "Ask".into(),
            suggested_matcher: Some("echo *".into()),
            arguments_json: format!(r#"{{"command":"{cmd}"}}"#),
            checkpoint_json: "{}".into(),
        };

        let (first_a1, _) = store
            .create_tool_approval_request_with_outbox(&make_req(&a1.id, "c1", "echo one"), 1_000)
            .expect("first a1");
        let (first_a2, _) = store
            .create_tool_approval_request_with_outbox(&make_req(&a2.id, "c2", "echo peer"), 1_100)
            .expect("first a2");
        let (second_a1, _) = store
            .create_tool_approval_request_with_outbox(&make_req(&a1.id, "c3", "echo two"), 1_200)
            .expect("second a1");

        let reloaded_first_a1 = store
            .get_tool_approval_request(&first_a1.id)
            .expect("reload first a1");
        assert_eq!(
            reloaded_first_a1.status,
            ToolApprovalStatus::Superseded,
            "prior pending approval for the same (thread_id, agent_id) must be atomically superseded"
        );
        assert_eq!(
            store
                .get_tool_approval_request(&second_a1.id)
                .expect("reload second a1")
                .status,
            ToolApprovalStatus::Pending
        );
        assert_eq!(
            store
                .get_tool_approval_request(&first_a2.id)
                .expect("reload first a2")
                .status,
            ToolApprovalStatus::Pending,
            "another member's pending approval on the same circle must remain untouched"
        );

        let pending_on_circle = store
            .list_tool_approval_requests(Some(&circle.id), Some(ToolApprovalStatus::Pending), 20)
            .expect("list pending");
        assert_eq!(pending_on_circle.len(), 2);

        // Partial unique index must reject raw duplicate `pending` insert for `(circle.id, a1.id)`.
        let raw_dup = store.conn.execute(
            "INSERT INTO tool_approval_requests (
                id, thread_id, call_id, agent_id, tool_name, vector, risk_tier, rule_id, reason,
                arguments_json, status, checkpoint_json, created_at_ms, updated_at_ms
             ) VALUES (
                'appr-raw-dup', ?1, 'c-raw', ?2, 'shell_exec', 'shell', 'tier2_external_write',
                'default.ask', 'Ask', '{}', 'pending', '{}', 2000, 2000
             )",
            params![circle.id, a1.id],
        );
        assert!(
            raw_dup.is_err(),
            "SQLite partial unique index must forbid two pending approvals for the same (thread_id, agent_id)"
        );
    }

    #[test]
    fn migrate_deduplicates_legacy_stacked_pending_cards_and_adds_unique_indexes() {
        let (_dir, store) = fixture();
        let a1 = store.create_agent("Helios").expect("a1");
        let thread = store.create_thread(&a1.id).expect("thread");

        // Simulate a pre-fix database that had no partial unique indexes and accumulated
        // duplicate `pending` rows for the same `(thread_id, agent_id)`.
        store
            .conn
            .execute_batch(
                "DROP INDEX IF EXISTS idx_tool_approvals_one_pending_per_agent_thread;
                 DROP INDEX IF EXISTS idx_vault_requests_one_pending_per_agent_thread;",
            )
            .expect("drop indexes");
        for (id, cmd, ms) in [
            ("appr-old-1", "echo 1", 1_000_i64),
            ("appr-old-2", "echo 2", 2_000_i64),
            ("appr-newest", "echo 3", 3_000_i64),
        ] {
            store
                .conn
                .execute(
                    "INSERT INTO tool_approval_requests (
                        id, thread_id, call_id, agent_id, tool_name, vector, risk_tier, rule_id,
                        reason, arguments_json, status, checkpoint_json, created_at_ms, updated_at_ms
                     ) VALUES (
                        ?1, ?2, 'c-leg', ?3, 'shell_exec', 'shell', 'tier2_external_write',
                        'default.ask', 'Ask', ?4, 'pending', '{}', ?5, ?5
                     )",
                    params![id, thread.id, a1.id, cmd, ms],
                )
                .expect("insert legacy pending approval");
        }
        for (id, ms) in [("vreq-old", 1_000_i64), ("vreq-newest", 2_000_i64)] {
            store
                .conn
                .execute(
                    "INSERT INTO vault_secret_requests (
                        id, thread_id, call_id, agent_id, items_json, status, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, 'vc', ?3, '[]', 'pending', ?4, ?4)",
                    params![id, thread.id, a1.id, ms],
                )
                .expect("insert legacy pending vault request");
        }

        store.migrate().expect("re-run migrate cleanly");

        let pending_approvals = store
            .list_tool_approval_requests(Some(&thread.id), Some(ToolApprovalStatus::Pending), 10)
            .expect("pending approvals");
        assert_eq!(pending_approvals.len(), 1);
        assert_eq!(pending_approvals[0].id, "appr-newest");
        assert_eq!(
            store
                .get_tool_approval_request("appr-old-1")
                .expect("old 1")
                .status,
            ToolApprovalStatus::Superseded
        );
        assert_eq!(
            store
                .get_tool_approval_request("appr-old-2")
                .expect("old 2")
                .status,
            ToolApprovalStatus::Superseded
        );

        let pending_vault = store
            .list_pending_vault_secret_requests(Some(&thread.id))
            .expect("pending vault");
        assert_eq!(pending_vault.len(), 1);
        assert_eq!(pending_vault[0].id, "vreq-newest");
    }
}
