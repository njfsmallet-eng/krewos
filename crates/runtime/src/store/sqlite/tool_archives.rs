//! SQLite persistence for out-of-context tool output archives (`tool_archives`) and
//! runtime-attested verified facts (`agent_verified_facts`) — migration v14.

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};

/// Maximum UTF-8 characters stored in a single `tool_archives.raw_output` blob (~128 KiB).
pub const TOOL_ARCHIVE_MAX_CHARS: usize = 131_072;

/// Maximum UTF-8 characters captured per stream (`stdout` / `stderr`) for archiving.
pub const TOOL_ARCHIVE_STREAM_MAX_CHARS: usize = 65_536;

/// Ring-buffer retention cap per `(thread_id, agent_id)` in `tool_archives`.
pub const MAX_TOOL_ARCHIVES_PER_THREAD_AGENT: usize = 150;

/// Maximum active verified facts retained per `(thread_id, agent_id)`.
pub const MAX_VERIFIED_FACTS_PER_PLAN: usize = 48;

/// Time-to-live after which untouched verified facts expire from prompt injection (`24h`).
pub const VERIFIED_FACTS_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Maximum UTF-8 characters allowed for `fact_key`.
pub const VERIFIED_FACT_KEY_MAX_CHARS: usize = 80;

/// Maximum UTF-8 characters stored for `fact_value`.
pub const VERIFIED_FACT_VALUE_MAX_CHARS: usize = 320;

const TOOL_ARCHIVES_AND_FACTS_DDL: &str = "
CREATE TABLE IF NOT EXISTS tool_archives (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    call_id TEXT NOT NULL,
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    turn_id TEXT,
    audit_seq INTEGER,
    tool_name TEXT NOT NULL,
    cmd_digest TEXT,
    is_mutating INTEGER NOT NULL DEFAULT 0 CHECK (is_mutating IN (0, 1)),
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    exit_code INTEGER,
    timed_out INTEGER NOT NULL DEFAULT 0 CHECK (timed_out IN (0, 1)),
    raw_output TEXT NOT NULL,
    char_len INTEGER NOT NULL,
    line_count INTEGER NOT NULL,
    truncated INTEGER NOT NULL DEFAULT 0 CHECK (truncated IN (0, 1)),
    created_at TEXT NOT NULL,
    UNIQUE (thread_id, agent_id, call_id)
);

CREATE INDEX IF NOT EXISTS idx_tool_archives_thread_agent_seq
    ON tool_archives (thread_id, agent_id, seq DESC);

CREATE INDEX IF NOT EXISTS idx_tool_archives_cmd_digest
    ON tool_archives (thread_id, agent_id, cmd_digest, seq DESC)
    WHERE cmd_digest IS NOT NULL;

CREATE TABLE IF NOT EXISTS agent_verified_facts (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    fact_key TEXT NOT NULL,
    fact_value TEXT NOT NULL,
    step_id TEXT,
    source_call_id TEXT NOT NULL,
    source_seq INTEGER,
    source_tool_name TEXT NOT NULL,
    source_ok INTEGER NOT NULL CHECK (source_ok IN (0, 1)),
    source_exit_code INTEGER,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, agent_id, fact_key)
);

CREATE INDEX IF NOT EXISTS idx_agent_verified_facts_thread_agent
    ON agent_verified_facts (thread_id, agent_id, updated_at ASC);
";

/// Input payload for persisting one Vault-scrubbed tool output archive row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToolArchive {
    pub call_id: String,
    pub thread_id: String,
    pub agent_id: String,
    pub turn_id: Option<String>,
    pub audit_seq: Option<u64>,
    pub tool_name: String,
    pub cmd_digest: Option<String>,
    pub is_mutating: bool,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub raw_output: String,
    pub truncated: bool,
}

/// Compact metadata for one archived tool execution (without `raw_output`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolArchiveMeta {
    pub seq: u64,
    pub call_id: String,
    pub thread_id: String,
    pub agent_id: String,
    pub turn_id: Option<String>,
    pub audit_seq: Option<u64>,
    pub tool_name: String,
    pub cmd_digest: Option<String>,
    pub is_mutating: bool,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub char_len: usize,
    pub line_count: usize,
    pub truncated: bool,
    pub created_at: String,
}

/// Full archived tool output row including `raw_output`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArchiveRow {
    pub meta: ToolArchiveMeta,
    pub raw_output: String,
}

/// Runtime-verified provenance resolved from `tool_archives` or finalized `tool_audit_log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactSourceProof {
    pub call_id: String,
    pub seq: Option<u64>,
    pub tool_name: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
}

/// Unverified fact mutation submitted by the model via `update_plan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFactInput {
    pub fact_key: String,
    pub fact_value: String,
    pub step_id: Option<String>,
    pub source_call_id: String,
}

/// Persisted runtime-attested fact scoped to `(thread_id, agent_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFact {
    pub thread_id: String,
    pub agent_id: String,
    pub fact_key: String,
    pub fact_value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub source_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_seq: Option<u64>,
    pub source_tool_name: String,
    pub source_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_exit_code: Option<i32>,
    pub updated_at: String,
}

fn count_lines_nonempty(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count().max(1)
    }
}

/// Validate and normalize a fact key (`[a-zA-Z0-9_.:/-]{1,80}`).
pub fn normalize_verified_fact_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("fact `key` cannot be empty".to_string());
    }
    let char_count = trimmed.chars().count();
    if char_count > VERIFIED_FACT_KEY_MAX_CHARS {
        return Err(format!(
            "fact `key` `{trimmed}` exceeds {VERIFIED_FACT_KEY_MAX_CHARS} chars"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '-'))
    {
        return Err(format!(
            "fact `key` `{trimmed}` contains invalid characters (allowed: ASCII letters, digits, `_`, `.`, `:`, `/`, `-`)"
        ));
    }
    Ok(trimmed.to_string())
}

const ARCHIVE_META_COLUMNS: &str = "seq, call_id, thread_id, agent_id, turn_id, audit_seq, \
    tool_name, cmd_digest, is_mutating, ok, exit_code, timed_out, char_len, line_count, \
    truncated, created_at";

fn parse_archive_meta(row: &rusqlite::Row<'_>) -> Result<ToolArchiveMeta, rusqlite::Error> {
    let seq: i64 = row.get(0)?;
    let audit_seq: Option<i64> = row.get(5)?;
    let is_mutating: i64 = row.get(8)?;
    let ok: i64 = row.get(9)?;
    let timed_out: i64 = row.get(11)?;
    let char_len: i64 = row.get(12)?;
    let line_count: i64 = row.get(13)?;
    let truncated: i64 = row.get(14)?;
    Ok(ToolArchiveMeta {
        seq: seq.max(1) as u64,
        call_id: row.get(1)?,
        thread_id: row.get(2)?,
        agent_id: row.get(3)?,
        turn_id: row.get(4)?,
        audit_seq: audit_seq.map(|v| v.max(1) as u64),
        tool_name: row.get(6)?,
        cmd_digest: row.get(7)?,
        is_mutating: is_mutating != 0,
        ok: ok != 0,
        exit_code: row.get(10)?,
        timed_out: timed_out != 0,
        char_len: char_len.max(0) as usize,
        line_count: line_count.max(0) as usize,
        truncated: truncated != 0,
        created_at: row.get(15)?,
    })
}

fn parse_verified_fact(row: &rusqlite::Row<'_>) -> Result<VerifiedFact, rusqlite::Error> {
    let source_seq: Option<i64> = row.get(6)?;
    let source_ok: i64 = row.get(8)?;
    Ok(VerifiedFact {
        thread_id: row.get(0)?,
        agent_id: row.get(1)?,
        fact_key: row.get(2)?,
        fact_value: row.get(3)?,
        step_id: row.get(4)?,
        source_call_id: row.get(5)?,
        source_seq: source_seq.map(|v| v.max(1) as u64),
        source_tool_name: row.get(7)?,
        source_ok: source_ok != 0,
        source_exit_code: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn parse_exit_code_from_summary(summary: Option<&str>) -> Option<i32> {
    let text = summary?;
    let rest = text.strip_prefix("exit=")?;
    let token = rest.split([',', ' ']).next()?;
    token.parse::<i32>().ok()
}

fn is_verified_fact_expired(updated_at: &str, now: std::time::SystemTime) -> bool {
    let Some(ts) = crate::clock::StoreTimestamp::parse(updated_at) else {
        return false;
    };
    now.duration_since(ts.to_system_time())
        .is_ok_and(|age| age > VERIFIED_FACTS_TTL)
}

impl SqliteStore {
    /// Migration v14: create `tool_archives` and `agent_verified_facts`.
    pub(super) fn migrate_tool_archives_and_verified_facts(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(TOOL_ARCHIVES_AND_FACTS_DDL)
            .map_err(map_sqlite_write_error)
    }

    fn thread_and_agent_exist(&self, thread_id: &str, agent_id: &str) -> Result<bool, StoreError> {
        let thread_ok: Option<i64> = self
            .conn
            .query_row("SELECT 1 FROM threads WHERE id = ?1", [thread_id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(map_sqlite_error)?;
        if thread_ok.is_none() {
            return Ok(false);
        }
        let agent_ok: Option<i64> = self
            .conn
            .query_row("SELECT 1 FROM agents WHERE id = ?1", [agent_id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(agent_ok.is_some())
    }

    /// Persist or update one Vault-scrubbed tool output archive and enforce the per-`(thread, agent)`
    /// ring-buffer ceiling (`MAX_TOOL_ARCHIVES_PER_THREAD_AGENT`).
    ///
    /// Returns `Ok(None)` when `thread_id` or `agent_id` is a synthetic test identifier with no row
    /// in `threads`/`agents` (keeping foreign-key integrity strict without failing synthetic unit tests).
    pub fn record_tool_archive(
        &self,
        entry: &NewToolArchive,
    ) -> Result<Option<ToolArchiveMeta>, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if entry.call_id.trim().is_empty()
            || entry.thread_id.trim().is_empty()
            || entry.agent_id.trim().is_empty()
        {
            return Ok(None);
        }
        if !self.thread_and_agent_exist(&entry.thread_id, &entry.agent_id)? {
            return Ok(None);
        }

        let (bounded_output, _, omitted) = crate::tool_context_ledger::cap_head_tail_with_metadata(
            &entry.raw_output,
            TOOL_ARCHIVE_MAX_CHARS,
        );
        let truncated = entry.truncated || omitted > 0;
        let char_len = bounded_output.chars().count();
        let line_count = count_lines_nonempty(&bounded_output);
        let created_at = now_rfc3339_z();

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "INSERT INTO tool_archives (
                call_id, thread_id, agent_id, turn_id, audit_seq, tool_name, cmd_digest,
                is_mutating, ok, exit_code, timed_out, raw_output, char_len, line_count,
                truncated, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            ON CONFLICT(thread_id, agent_id, call_id) DO UPDATE SET
                turn_id = COALESCE(excluded.turn_id, tool_archives.turn_id),
                audit_seq = COALESCE(excluded.audit_seq, tool_archives.audit_seq),
                tool_name = excluded.tool_name,
                cmd_digest = excluded.cmd_digest,
                is_mutating = excluded.is_mutating,
                ok = excluded.ok,
                exit_code = excluded.exit_code,
                timed_out = excluded.timed_out,
                raw_output = excluded.raw_output,
                char_len = excluded.char_len,
                line_count = excluded.line_count,
                truncated = excluded.truncated,
                created_at = excluded.created_at",
            params![
                entry.call_id.trim(),
                entry.thread_id,
                entry.agent_id,
                entry.turn_id,
                entry.audit_seq.map(|v| v as i64),
                entry.tool_name,
                entry.cmd_digest,
                i64::from(entry.is_mutating),
                i64::from(entry.ok),
                entry.exit_code,
                i64::from(entry.timed_out),
                bounded_output,
                char_len as i64,
                line_count as i64,
                i64::from(truncated),
                created_at,
            ],
        )
        .map_err(map_sqlite_write_error)?;

        txn.execute(
            "DELETE FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2
               AND seq NOT IN (
                   SELECT seq FROM tool_archives
                   WHERE thread_id = ?1 AND agent_id = ?2
                   ORDER BY seq DESC
                   LIMIT ?3
               )",
            params![
                entry.thread_id,
                entry.agent_id,
                MAX_TOOL_ARCHIVES_PER_THREAD_AGENT as i64
            ],
        )
        .map_err(map_sqlite_write_error)?;

        let sql = format!(
            "SELECT {ARCHIVE_META_COLUMNS} FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2 AND call_id = ?3"
        );
        let meta = txn
            .query_row(
                &sql,
                params![entry.thread_id, entry.agent_id, entry.call_id.trim()],
                parse_archive_meta,
            )
            .optional()
            .map_err(map_sqlite_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(meta)
    }

    /// Read one archived tool output strictly scoped to `(thread_id, agent_id, call_id)`.
    pub fn get_tool_archive(
        &self,
        thread_id: &str,
        agent_id: &str,
        call_id: &str,
    ) -> Result<Option<ToolArchiveRow>, StoreError> {
        let sql = format!(
            "SELECT {ARCHIVE_META_COLUMNS}, raw_output FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2 AND call_id = ?3"
        );
        self.conn
            .query_row(&sql, params![thread_id, agent_id, call_id.trim()], |row| {
                let meta = parse_archive_meta(row)?;
                let raw_output: String = row.get(16)?;
                Ok(ToolArchiveRow { meta, raw_output })
            })
            .optional()
            .map_err(map_sqlite_error)
    }

    /// List the most recent `limit` archive headers for `(thread_id, agent_id)` (newest first).
    pub fn list_tool_archives_meta(
        &self,
        thread_id: &str,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<ToolArchiveMeta>, StoreError> {
        let capped = limit.clamp(1, MAX_TOOL_ARCHIVES_PER_THREAD_AGENT) as i64;
        let sql = format!(
            "SELECT {ARCHIVE_META_COLUMNS} FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2
             ORDER BY seq DESC
             LIMIT ?3"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![thread_id, agent_id, capped], parse_archive_meta)
            .map_err(map_sqlite_error)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_sqlite_error)?);
        }
        Ok(out)
    }

    /// Find an identical read-only `shell_exec` archive (`cmd_digest`) that already succeeded with
    /// `exit_code == 0` in `(thread_id, agent_id)` after the most recent mutating tool call and
    /// with no subsequent workspace edit/revert.
    pub fn find_unmutated_duplicate_shell_archive(
        &self,
        thread_id: &str,
        agent_id: &str,
        cmd_digest: &str,
    ) -> Result<Option<ToolArchiveMeta>, StoreError> {
        if cmd_digest.trim().is_empty() {
            return Ok(None);
        }
        let max_mutating_seq: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM tool_archives
                 WHERE thread_id = ?1 AND agent_id = ?2 AND is_mutating = 1",
                params![thread_id, agent_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;

        let sql = format!(
            "SELECT {ARCHIVE_META_COLUMNS} FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2 AND cmd_digest = ?3
               AND seq > ?4 AND ok = 1 AND exit_code = 0 AND timed_out = 0
             ORDER BY seq DESC
             LIMIT 1"
        );
        let Some(candidate) = self
            .conn
            .query_row(
                &sql,
                params![thread_id, agent_id, cmd_digest, max_mutating_seq],
                parse_archive_meta,
            )
            .optional()
            .map_err(map_sqlite_error)?
        else {
            return Ok(None);
        };

        // Also invalidate if any workspace_edit_journal mutation or operator revert happened at/after
        // the candidate probe's timestamp.
        if let Some(candidate_ts) = crate::clock::StoreTimestamp::parse(&candidate.created_at) {
            let candidate_ms = crate::clock::unix_millis(candidate_ts.to_system_time());
            let newer_ws_change: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM workspace_edit_journal
                     WHERE agent_id = ?1
                       AND (thread_id IS NULL OR thread_id = ?2)
                       AND (created_at_ms >= ?3 OR COALESCE(reverted_at_ms, 0) >= ?3)
                     LIMIT 1",
                    params![agent_id, thread_id, candidate_ms],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if newer_ws_change.is_some() {
                return Ok(None);
            }
        }

        Ok(Some(candidate))
    }

    /// Verify that `source_call_id` corresponds to a real finalized tool execution in `(thread_id, agent_id)`.
    ///
    /// Prefers `tool_archives` (exact exit code & sequence), falling back to finalized `executed`/`failed`
    /// rows in `tool_audit_log` so older calls beyond the archive ring buffer remain verifiable.
    pub fn resolve_fact_source_proof(
        &self,
        thread_id: &str,
        agent_id: &str,
        source_call_id: &str,
    ) -> Result<Option<FactSourceProof>, StoreError> {
        let call_id = source_call_id.trim();
        if call_id.is_empty() {
            return Ok(None);
        }
        if call_id.eq_ignore_ascii_case("latest") {
            let latest_sql = format!(
                "SELECT {ARCHIVE_META_COLUMNS} FROM tool_archives
                 WHERE thread_id = ?1 AND agent_id = ?2
                 ORDER BY seq DESC
                 LIMIT 1"
            );
            if let Some(meta) = self
                .conn
                .query_row(
                    &latest_sql,
                    params![thread_id, agent_id],
                    parse_archive_meta,
                )
                .optional()
                .map_err(map_sqlite_error)?
            {
                return Ok(Some(FactSourceProof {
                    call_id: meta.call_id,
                    seq: Some(meta.audit_seq.unwrap_or(meta.seq)),
                    tool_name: meta.tool_name,
                    ok: meta.ok,
                    exit_code: meta.exit_code,
                }));
            }
            return Ok(None);
        }
        let sql = format!(
            "SELECT {ARCHIVE_META_COLUMNS} FROM tool_archives
             WHERE thread_id = ?1 AND agent_id = ?2 AND call_id = ?3"
        );
        if let Some(meta) = self
            .conn
            .query_row(
                &sql,
                params![thread_id, agent_id, call_id],
                parse_archive_meta,
            )
            .optional()
            .map_err(map_sqlite_error)?
        {
            return Ok(Some(FactSourceProof {
                call_id: meta.call_id,
                seq: Some(meta.audit_seq.unwrap_or(meta.seq)),
                tool_name: meta.tool_name,
                ok: meta.ok,
                exit_code: meta.exit_code,
            }));
        }

        if !self.table_exists("tool_audit_log")? {
            return Ok(None);
        }
        let audit_hit: Option<(i64, String, Option<bool>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT seq, tool_name, ok, result_summary
                 FROM tool_audit_log
                 WHERE thread_id = ?1 AND agent_id = ?2 AND call_id = ?3
                   AND outcome_status IN ('executed', 'failed')
                 ORDER BY seq DESC
                 LIMIT 1",
                params![thread_id, agent_id, call_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(
            audit_hit.map(|(seq, tool_name, ok, summary)| FactSourceProof {
                call_id: call_id.to_string(),
                seq: Some(seq.max(1) as u64),
                tool_name,
                ok: ok.unwrap_or(true),
                exit_code: parse_exit_code_from_summary(summary.as_deref()),
            }),
        )
    }

    /// Upsert runtime-verified facts and/or delete keys for `(thread_id, agent_id)`.
    ///
    /// Fails closed (`StoreError::BadRequest`) without mutating rows if any `source_call_id`
    /// cannot be verified against a finalized tool execution in `(thread_id, agent_id)`.
    pub fn apply_verified_fact_mutations(
        &self,
        thread_id: &str,
        agent_id: &str,
        upserts: &[VerifiedFactInput],
        remove_keys: &[String],
    ) -> Result<Vec<VerifiedFact>, StoreError> {
        self.apply_verified_fact_mutations_inner(thread_id, agent_id, false, upserts, remove_keys)
    }

    /// Validate all `upserts` proofs first, then clear all prior verified facts for
    /// `(thread_id, agent_id)` and persist `upserts`. Fails closed without wiping existing facts
    /// if any `source_call_id` is invalid.
    pub fn replace_verified_facts(
        &self,
        thread_id: &str,
        agent_id: &str,
        upserts: &[VerifiedFactInput],
        remove_keys: &[String],
    ) -> Result<Vec<VerifiedFact>, StoreError> {
        self.apply_verified_fact_mutations_inner(thread_id, agent_id, true, upserts, remove_keys)
    }

    /// Atomically apply verified-fact mutations (if any) and upsert the active working plan inside
    /// a single `IMMEDIATE` transaction so partial failures roll back cleanly.
    pub fn save_working_plan_and_facts(
        &self,
        plan: &crate::working_plan::WorkingPlan,
        clear_facts: bool,
        upserts: &[VerifiedFactInput],
        remove_keys: &[String],
    ) -> Result<(crate::working_plan::WorkingPlan, Vec<VerifiedFact>), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let saved_facts = if clear_facts || !upserts.is_empty() || !remove_keys.is_empty() {
            self.apply_verified_fact_mutations_inner(
                &plan.thread_id,
                &plan.agent_id,
                clear_facts,
                upserts,
                remove_keys,
            )?
        } else {
            self.list_verified_facts(&plan.thread_id, &plan.agent_id)?
        };
        let saved_plan = self.upsert_working_plan(plan)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((saved_plan, saved_facts))
    }

    fn purge_expired_verified_facts(
        &self,
        thread_id: &str,
        agent_id: &str,
        now: std::time::SystemTime,
    ) -> Result<(), StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT fact_key, updated_at FROM agent_verified_facts
                 WHERE thread_id = ?1 AND agent_id = ?2",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![thread_id, agent_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        let mut expired_keys = Vec::new();
        for row in rows {
            let (key, updated_at) = row.map_err(map_sqlite_error)?;
            if is_verified_fact_expired(&updated_at, now) {
                expired_keys.push(key);
            }
        }
        for key in expired_keys {
            self.conn
                .execute(
                    "DELETE FROM agent_verified_facts
                     WHERE thread_id = ?1 AND agent_id = ?2 AND fact_key = ?3",
                    params![thread_id, agent_id, key],
                )
                .map_err(map_sqlite_write_error)?;
        }
        Ok(())
    }

    fn apply_verified_fact_mutations_inner(
        &self,
        thread_id: &str,
        agent_id: &str,
        clear_prior: bool,
        upserts: &[VerifiedFactInput],
        remove_keys: &[String],
    ) -> Result<Vec<VerifiedFact>, StoreError> {
        self.fail_closed_if_database_not_writable()?;

        let mut validated: Vec<(VerifiedFactInput, FactSourceProof)> =
            Vec::with_capacity(upserts.len());
        for item in upserts {
            let key = normalize_verified_fact_key(&item.fact_key)
                .map_err(|detail| StoreError::BadRequest { detail })?;
            if item.fact_value.trim().is_empty() {
                return Err(StoreError::BadRequest {
                    detail: format!("fact `{key}` requires a non-empty `value`"),
                });
            }
            let Some(proof) =
                self.resolve_fact_source_proof(thread_id, agent_id, &item.source_call_id)?
            else {
                let recent: Vec<String> = self
                    .list_tool_archives_meta(thread_id, agent_id, 6)?
                    .into_iter()
                    .map(|m| format!("{} ({})", m.call_id, m.tool_name))
                    .collect();
                let hint = if recent.is_empty() {
                    "run the discovery tool first, then pass its exact `call_id`".to_string()
                } else {
                    format!(
                        "recent valid call_ids in this thread: {}",
                        recent.join(", ")
                    )
                };
                return Err(StoreError::BadRequest {
                    detail: format!(
                        "fact `{key}` cites unknown or unexecuted `source_call_id` `{}`; {hint}",
                        item.source_call_id.trim()
                    ),
                });
            };
            validated.push((
                VerifiedFactInput {
                    fact_key: key,
                    fact_value: item.fact_value.clone(),
                    step_id: item.step_id.clone(),
                    source_call_id: proof.call_id.clone(),
                },
                proof,
            ));
        }

        if clear_prior {
            self.clear_verified_facts(thread_id, agent_id)?;
        } else {
            self.purge_expired_verified_facts(thread_id, agent_id, std::time::SystemTime::now())?;
        }

        for raw_key in remove_keys {
            let trimmed = raw_key.trim();
            if !trimmed.is_empty() {
                self.conn
                    .execute(
                        "DELETE FROM agent_verified_facts
                         WHERE thread_id = ?1 AND agent_id = ?2 AND fact_key = ?3",
                        params![thread_id, agent_id, trimmed],
                    )
                    .map_err(map_sqlite_write_error)?;
            }
        }

        for (item, proof) in validated {
            let updated_at = now_rfc3339_z();
            self.conn
                .execute(
                    "INSERT INTO agent_verified_facts (
                        thread_id, agent_id, fact_key, fact_value, step_id,
                        source_call_id, source_seq, source_tool_name, source_ok, source_exit_code,
                        updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                    ON CONFLICT(thread_id, agent_id, fact_key) DO UPDATE SET
                        fact_value = excluded.fact_value,
                        step_id = COALESCE(excluded.step_id, agent_verified_facts.step_id),
                        source_call_id = excluded.source_call_id,
                        source_seq = excluded.source_seq,
                        source_tool_name = excluded.source_tool_name,
                        source_ok = excluded.source_ok,
                        source_exit_code = excluded.source_exit_code,
                        updated_at = excluded.updated_at",
                    params![
                        thread_id,
                        agent_id,
                        item.fact_key,
                        item.fact_value,
                        item.step_id,
                        proof.call_id,
                        proof.seq.map(|v| v as i64),
                        proof.tool_name,
                        i64::from(proof.ok),
                        proof.exit_code,
                        updated_at,
                    ],
                )
                .map_err(map_sqlite_write_error)?;
        }

        // Enforce `MAX_VERIFIED_FACTS_PER_PLAN` by keeping the most recently updated facts.
        self.conn
            .execute(
                "DELETE FROM agent_verified_facts
                 WHERE thread_id = ?1 AND agent_id = ?2
                   AND fact_key NOT IN (
                       SELECT fact_key FROM agent_verified_facts
                       WHERE thread_id = ?1 AND agent_id = ?2
                       ORDER BY updated_at DESC, fact_key ASC
                       LIMIT ?3
                   )",
                params![thread_id, agent_id, MAX_VERIFIED_FACTS_PER_PLAN as i64],
            )
            .map_err(map_sqlite_write_error)?;

        self.list_verified_facts(thread_id, agent_id)
    }

    /// List active non-expired verified facts (`<= VERIFIED_FACTS_TTL`) for `(thread_id, agent_id)`
    /// in deterministic chronological order.
    pub fn list_verified_facts(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Result<Vec<VerifiedFact>, StoreError> {
        let now = std::time::SystemTime::now();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT thread_id, agent_id, fact_key, fact_value, step_id, source_call_id,
                        source_seq, source_tool_name, source_ok, source_exit_code, updated_at
                 FROM agent_verified_facts
                 WHERE thread_id = ?1 AND agent_id = ?2
                 ORDER BY updated_at ASC, fact_key ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![thread_id, agent_id], parse_verified_fact)
            .map_err(map_sqlite_error)?;
        let mut out = Vec::new();
        for row in rows {
            let fact = row.map_err(map_sqlite_error)?;
            if !is_verified_fact_expired(&fact.updated_at, now) {
                out.push(fact);
            }
        }
        Ok(out)
    }

    /// Clear all verified facts for `(thread_id, agent_id)`. Returns number of deleted rows.
    pub fn clear_verified_facts(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Result<usize, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.conn
            .execute(
                "DELETE FROM agent_verified_facts WHERE thread_id = ?1 AND agent_id = ?2",
                params![thread_id, agent_id],
            )
            .map_err(map_sqlite_write_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, SqliteStore, String, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(dir.path().join("archives.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Ash").expect("create agent");
        let thread = store.create_thread(&agent.id).expect("create thread");
        (dir, store, thread.id, agent.id)
    }

    #[test]
    fn ring_buffer_caps_archives_without_evicting_verified_facts() {
        let (_dir, store, tid, aid) = fixture();

        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-seed".into(),
                thread_id: tid.clone(),
                agent_id: aid.clone(),
                turn_id: Some("turn-1".into()),
                audit_seq: Some(7),
                tool_name: "shell_exec".into(),
                cmd_digest: Some("digest-seed".into()),
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "{\"VpcId\":\"vpc-0abc\"}".into(),
                truncated: false,
            })
            .expect("record seed")
            .expect("meta");

        let facts = store
            .apply_verified_fact_mutations(
                &tid,
                &aid,
                &[VerifiedFactInput {
                    fact_key: "vpc.id".into(),
                    fact_value: "vpc-0abc".into(),
                    step_id: Some("s1".into()),
                    source_call_id: "call-seed".into(),
                }],
                &[],
            )
            .expect("record fact");
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].source_seq, Some(7));
        assert_eq!(facts[0].source_exit_code, Some(0));
        assert!(facts[0].source_ok);

        // Overflow ring buffer past MAX_TOOL_ARCHIVES_PER_THREAD_AGENT (150).
        for idx in 0..(MAX_TOOL_ARCHIVES_PER_THREAD_AGENT + 12) {
            store
                .record_tool_archive(&NewToolArchive {
                    call_id: format!("call-extra-{idx}"),
                    thread_id: tid.clone(),
                    agent_id: aid.clone(),
                    turn_id: None,
                    audit_seq: None,
                    tool_name: "shell_exec".into(),
                    cmd_digest: None,
                    is_mutating: false,
                    ok: true,
                    exit_code: Some(0),
                    timed_out: false,
                    raw_output: format!("line {idx}"),
                    truncated: false,
                })
                .expect("record extra");
        }

        let remaining = store
            .list_tool_archives_meta(&tid, &aid, MAX_TOOL_ARCHIVES_PER_THREAD_AGENT)
            .expect("list");
        assert_eq!(remaining.len(), MAX_TOOL_ARCHIVES_PER_THREAD_AGENT);
        assert!(
            store
                .get_tool_archive(&tid, &aid, "call-seed")
                .expect("lookup evicted")
                .is_none(),
            "oldest archive blob must be evicted once ring buffer overflows"
        );

        // Verified fact survives archive blob GC with its stamped provenance intact!
        let surviving_facts = store.list_verified_facts(&tid, &aid).expect("facts");
        assert_eq!(surviving_facts.len(), 1);
        assert_eq!(surviving_facts[0].fact_key, "vpc.id");
        assert_eq!(surviving_facts[0].fact_value, "vpc-0abc");
        assert_eq!(surviving_facts[0].source_call_id, "call-seed");
        assert_eq!(surviving_facts[0].source_exit_code, Some(0));
    }

    #[test]
    fn duplicate_probe_lookup_resets_after_mutating_call_and_stamps_nonzero_exit_facts() {
        let (_dir, store, tid, aid) = fixture();

        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-probe-1".into(),
                thread_id: tid.clone(),
                agent_id: aid.clone(),
                turn_id: None,
                audit_seq: Some(10),
                tool_name: "shell_exec".into(),
                cmd_digest: Some("sha256:subnets".into()),
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "subnet-111\nsubnet-222\n".into(),
                truncated: false,
            })
            .expect("probe 1");

        let dup = store
            .find_unmutated_duplicate_shell_archive(&tid, &aid, "sha256:subnets")
            .expect("dup query")
            .expect("should hit unmutated duplicate");
        assert_eq!(dup.call_id, "call-probe-1");
        assert_eq!(dup.line_count, 2);

        // Record a negative probe (exit=254 NoSuchEntity) and verify harness stamps true exit_code=254.
        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-iam-404".into(),
                thread_id: tid.clone(),
                agent_id: aid.clone(),
                turn_id: None,
                audit_seq: Some(11),
                tool_name: "shell_exec".into(),
                cmd_digest: Some("sha256:iam-role".into()),
                is_mutating: false,
                ok: false,
                exit_code: Some(254),
                timed_out: false,
                raw_output: "NoSuchEntity: Role foo not found".into(),
                truncated: false,
            })
            .expect("negative probe");

        // Failed probe must NOT trigger duplicate short-circuit.
        assert!(
            store
                .find_unmutated_duplicate_shell_archive(&tid, &aid, "sha256:iam-role")
                .expect("failed dup query")
                .is_none()
        );

        // But negative probe CAN be cited as a verified fact, stamped with `source_exit_code = Some(254)`.
        let facts = store
            .apply_verified_fact_mutations(
                &tid,
                &aid,
                &[VerifiedFactInput {
                    fact_key: "iam.foo_role".into(),
                    fact_value: "absent (NoSuchEntity)".into(),
                    step_id: Some("s1".into()),
                    source_call_id: "call-iam-404".into(),
                }],
                &[],
            )
            .expect("negative fact");
        assert_eq!(facts[0].source_exit_code, Some(254));
        assert!(!facts[0].source_ok);

        // Unknown call_id is rejected fail-closed.
        let err = store
            .apply_verified_fact_mutations(
                &tid,
                &aid,
                &[VerifiedFactInput {
                    fact_key: "fake.fact".into(),
                    fact_value: "invented".into(),
                    step_id: None,
                    source_call_id: "call-nonexistent".into(),
                }],
                &[],
            )
            .expect_err("must reject unexecuted call_id");
        assert!(err.to_string().contains("call-nonexistent"), "{err}");

        // Now record a mutating command: prior probe digest must no longer short-circuit!
        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-mutate-1".into(),
                thread_id: tid.clone(),
                agent_id: aid.clone(),
                turn_id: None,
                audit_seq: Some(12),
                tool_name: "shell_exec".into(),
                cmd_digest: None,
                is_mutating: true,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "Created subnet-333".into(),
                truncated: false,
            })
            .expect("mutating call");

        assert!(
            store
                .find_unmutated_duplicate_shell_archive(&tid, &aid, "sha256:subnets")
                .expect("post-mutation dup query")
                .is_none(),
            "mutating command must advance watermark and allow re-probing"
        );
    }

    #[test]
    fn verified_facts_expire_after_24h_ttl_and_evict_stale_rows_on_mutation() {
        let (_dir, store, tid, aid) = fixture();

        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-probe".into(),
                thread_id: tid.clone(),
                agent_id: aid.clone(),
                turn_id: None,
                audit_seq: Some(1),
                tool_name: "shell_exec".into(),
                cmd_digest: None,
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "ok".into(),
                truncated: false,
            })
            .expect("seed archive");

        store
            .apply_verified_fact_mutations(
                &tid,
                &aid,
                &[
                    VerifiedFactInput {
                        fact_key: "kubecost.old".into(),
                        fact_value: "stale-25h".into(),
                        step_id: None,
                        source_call_id: "call-probe".into(),
                    },
                    VerifiedFactInput {
                        fact_key: "kubecost.recent".into(),
                        fact_value: "fresh-23h".into(),
                        step_id: None,
                        source_call_id: "call-probe".into(),
                    },
                ],
                &[],
            )
            .expect("seed facts");

        let now = std::time::SystemTime::now();
        let ts_25h_ago = crate::clock::StoreTimestamp::from_system_time(
            now - std::time::Duration::from_secs(25 * 3600),
        )
        .format();
        let ts_23h_ago = crate::clock::StoreTimestamp::from_system_time(
            now - std::time::Duration::from_secs(23 * 3600),
        )
        .format();

        store
            .conn
            .execute(
                "UPDATE agent_verified_facts SET updated_at = ?1 WHERE fact_key = 'kubecost.old'",
                [&ts_25h_ago],
            )
            .expect("age old fact");
        store
            .conn
            .execute(
                "UPDATE agent_verified_facts SET updated_at = ?1 WHERE fact_key = 'kubecost.recent'",
                [&ts_23h_ago],
            )
            .expect("age recent fact");

        // `list_verified_facts` hides the >24h fact while preserving the <24h fact.
        let visible = store.list_verified_facts(&tid, &aid).expect("list facts");
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].fact_key, "kubecost.recent");

        // Next mutation garbage-collects the expired >24h row from SQLite.
        let after_mut = store
            .apply_verified_fact_mutations(
                &tid,
                &aid,
                &[VerifiedFactInput {
                    fact_key: "postgres.port".into(),
                    fact_value: "5432".into(),
                    step_id: None,
                    source_call_id: "call-probe".into(),
                }],
                &[],
            )
            .expect("mutate facts");
        assert_eq!(after_mut.len(), 2);
        let raw_count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM agent_verified_facts WHERE thread_id = ?1 AND agent_id = ?2",
                params![tid, aid],
                |r| r.get(0),
            )
            .expect("raw count");
        assert_eq!(raw_count, 2, "expired >24h row must be purged from SQLite");
    }
}
