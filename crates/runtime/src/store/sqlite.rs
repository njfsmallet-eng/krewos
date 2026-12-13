//! Rusqlite-backed agent / thread / message store.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub use agents::{
    AGENT_DISPLAY_NAME_MAX_LEN, Agent, AgentProfilePatch, DEFAULT_AGENT_SANDBOX_UID_BASE,
    NewAgentProfile, agent_slug_from_name, is_agent_name_combining_diacritic, normalize_agent_name,
    normalize_agent_name_no_trim, prepare_agent_display_name,
};
pub use attachments::{ATTACHMENTS_DIR_NAME, AttachmentPurgeReport, AttachmentRef, AttachmentRow};
pub use dream_cursor::{DreamPeerRow, DreamThreadRow};
pub use messages::{
    DEFAULT_TRANSCRIPT_PAGE_LIMIT, MAX_LLM_CONTEXT_MESSAGES, MAX_TRANSCRIPT_PAGE_LIMIT, Message,
    MessagePage, MessageRole, USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND,
    USER_MESSAGE_TURN_STATUS_MISSING_BYOK, USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED, USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED, USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE,
};
pub use migrations::LATEST_SCHEMA_VERSION;
pub use outbox::{OUTBOX_MAX_ROWS, OutboxEvent, OutboxReplay};
pub use peer_inbox::{
    MAX_BOOTSTRAP_WHISPERS, PeerInboxCompactionState, PeerInboxRow, Whisper, WhisperPage,
};
pub use permissions::{MAX_PERMISSION_MATCHER_CHARS, MAX_WORKSPACE_EDIT_JOURNAL_PER_AGENT};
use rusqlite::{Connection, Error as SqlError, OptionalExtension, params};
pub use thread_history::{ThreadHistoryMessageHit, ThreadHistoryToolHit};
pub use threads::{Thread, ThreadCompactionState, ThreadKind};
pub use tool_archives::{
    FactSourceProof, MAX_TOOL_ARCHIVES_PER_THREAD_AGENT, MAX_VERIFIED_FACTS_PER_PLAN,
    NewToolArchive, TOOL_ARCHIVE_MAX_CHARS, TOOL_ARCHIVE_STREAM_MAX_CHARS, ToolArchiveMeta,
    ToolArchiveRow, VERIFIED_FACT_KEY_MAX_CHARS, VERIFIED_FACT_VALUE_MAX_CHARS, VerifiedFact,
    VerifiedFactInput, normalize_verified_fact_key,
};
pub use tool_audit::{
    NewToolAudit, TOOL_AUDIT_ARGUMENTS_MAX_CHARS, ToolAuditDecision, ToolAuditOutcome, ToolAuditRow,
};
pub use turns::{
    AcceptDmTurnInput, AcceptDmTurnOutcome, AcceptGroupTurnInput, AcceptGroupTurnOutcome,
    DurableTurn, RetryTurnOutcome, TurnStatus, USER_MESSAGE_TURN_STATUS_INTERRUPTED,
    compute_turn_request_hash,
};

use messages::insert_message_in_txn;

mod agents;
mod attachments;
mod auth;
#[cfg(feature = "test-seams")]
mod dream_claim_test_seam;
#[cfg(feature = "test-seams")]
mod dream_claim_test_seam_impl;
mod dream_cursor;
mod dream_jobs;
mod memory;
mod messages;
mod migrations;
mod outbox;
mod peer_inbox;
mod permissions;
mod routines;
mod thread_history;
mod threads;
mod tool_archives;
mod tool_audit;
mod turns;
mod vault;
mod working_plan;

/// Stable detail string for fail-closed writes when the database is unavailable.
pub const UNAVAILABLE_FAIL_CLOSED_DETAIL: &str = "database unavailable";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("store unavailable (fail-closed)")]
    Unavailable,
    #[error("SQLite operation queue is full")]
    Busy,
    #[error("store fail-closed: {detail}")]
    FailClosed { detail: String },
    #[error("not found: {entity}")]
    NotFound { entity: String },
    #[error("bad request: {detail}")]
    BadRequest { detail: String },
    #[error("agent name taken: {existing_name}")]
    AgentNameTaken { existing_name: String },
    #[error("store internal error: {detail}")]
    Internal { detail: String },
    /// An attachment id is unknown, repeated, or already claimed by a message.
    #[error("unknown attachment")]
    UnknownAttachment,
    /// More images than one message may carry.
    #[error("too many attachments: at most {max} per message")]
    TooManyAttachments { max: usize },
    /// The attachment belongs to a sent message and cannot be deleted on its own.
    #[error("attachment in use")]
    AttachmentInUse,
    #[error("unsupported database schema version {found}; latest supported version is {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("invalid database migration history: {detail}")]
    MigrationHistory { detail: String },
}

/// SQLite-backed agent/thread/message store.
pub struct SqliteStore {
    conn: Connection,
    path: PathBuf,
    #[cfg(feature = "test-seams")]
    dream_claim_test: dream_claim_test_seam::DreamClaimTestSeam,
    #[cfg(feature = "test-seams")]
    turn_fault: std::cell::Cell<bool>,
    #[cfg(feature = "test-seams")]
    defer_dm_user: std::cell::Cell<bool>,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Open (or create) a database file. Missing parent directories fail closed without creating a file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            return Err(StoreError::Unavailable);
        }
        let db_path = path.to_path_buf();
        let conn = Connection::open(&db_path).map_err(|e| StoreError::Internal {
            detail: e.to_string(),
        })?;
        let store = Self {
            conn,
            path: db_path,
            #[cfg(feature = "test-seams")]
            dream_claim_test: dream_claim_test_seam::DreamClaimTestSeam::default(),
            #[cfg(feature = "test-seams")]
            turn_fault: std::cell::Cell::new(false),
            #[cfg(feature = "test-seams")]
            defer_dm_user: std::cell::Cell::new(false),
        };
        store.enable_foreign_keys()?;
        store.configure_performance_pragmas();
        store.seed_next_id_counter_from_database()?;
        Ok(store)
    }

    /// Apply each pending schema migration atomically and reject unknown schema versions.
    pub fn migrate(&self) -> Result<(), StoreError> {
        self.run_migrations(
            #[cfg(test)]
            None,
        )?;
        self.purge_legacy_global_permission_rules()?;
        self.seed_next_id_counter_from_database()?;
        Ok(())
    }

    /// Inject a transaction failure independently of message content.
    #[cfg(feature = "test-seams")]
    pub fn test_seam_fail_turn_transaction(&self) {
        self.turn_fault.set(true);
        self.defer_dm_user.set(true);
    }

    /// Exercise late DM persistence without changing production message semantics.
    #[cfg(feature = "test-seams")]
    pub fn test_seam_defer_dm_user_persist(&self) {
        self.defer_dm_user.set(true);
    }

    #[cfg(feature = "test-seams")]
    pub(crate) fn test_seam_dm_user_persist_deferred(&self) -> bool {
        self.defer_dm_user.get()
    }

    /// Bump the in-process id counters above any `msg-*`, `thread-*`, `peer-*`, `turn-*`, or `turn-msg-*` row.
    fn seed_next_id_counter_from_database(&self) -> Result<(), StoreError> {
        let mut floor = 0u64;
        if self.table_exists("messages")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn, "messages", "id", "msg-",
            )?);
            floor = floor.max(max_turn_msg_sequence_suffix(&self.conn)?);
        }
        if self.table_exists("threads")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn, "threads", "id", "thread-",
            )?);
        }
        if self.table_exists("agent_peer_inbox")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "agent_peer_inbox",
                "id",
                "peer-",
            )?);
        }
        if self.table_exists("turns")? {
            let max_turn = max_prefixed_numeric_suffix(&self.conn, "turns", "id", "turn-")?;
            floor = floor.max(max_turn);
            crate::turn_trace::seed_turn_id_counter(max_turn.saturating_add(1));
        }
        if self.table_exists("crew_routines")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "crew_routines",
                "id",
                "routine-",
            )?);
        }
        if self.table_exists("crew_routine_runs")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "crew_routine_runs",
                "id",
                "routine-run-",
            )?);
        }
        if self.table_exists("permission_rules")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "permission_rules",
                "id",
                "perm-rule-",
            )?);
        }
        if self.table_exists("tool_approval_requests")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "tool_approval_requests",
                "id",
                "appr-",
            )?);
        }
        if self.table_exists("workspace_edit_journal")? {
            floor = floor.max(max_prefixed_numeric_suffix(
                &self.conn,
                "workspace_edit_journal",
                "id",
                "ws-edit-",
            )?);
        }
        let next = floor.saturating_add(1);
        NEXT_ID.fetch_max(next, Ordering::SeqCst);
        crate::turn_trace::seed_turn_id_counter(next);
        Ok(())
    }

    fn migrate_one_agent_dm_per_agent(&self) -> Result<(), StoreError> {
        self.conn
            .execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_threads_one_agent_dm ON threads (agent_id) WHERE kind = 'agent'",
                [],
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    fn migrate_agent_peer_compaction(&self) -> Result<(), StoreError> {
        if self.table_exists("agent_peer_compaction")? {
            return Ok(());
        }
        self.conn
            .execute_batch(
                "
                CREATE TABLE agent_peer_compaction (
                    group_thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
                    to_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
                    summary TEXT NOT NULL DEFAULT '',
                    summary_through_peer_id TEXT,
                    PRIMARY KEY (group_thread_id, to_agent_id)
                );
                ",
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    fn migrate_agent_peer_inbox(&self) -> Result<(), StoreError> {
        if self.table_exists("agent_peer_inbox")? {
            return Ok(());
        }
        self.conn
            .execute_batch(
                "
                CREATE TABLE agent_peer_inbox (
                    id TEXT PRIMARY KEY NOT NULL,
                    group_thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
                    from_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
                    to_agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
                    body TEXT NOT NULL,
                    priority_wake INTEGER NOT NULL CHECK (priority_wake IN (0, 1)),
                    delivered INTEGER NOT NULL DEFAULT 0 CHECK (delivered IN (0, 1)),
                    created_at TEXT NOT NULL
                );
                CREATE INDEX idx_agent_peer_inbox_to_delivered
                    ON agent_peer_inbox (group_thread_id, to_agent_id, delivered, created_at);
                ",
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    /// Database file path (integration tests / audit).
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn table_exists(&self, table: &str) -> Result<bool, StoreError> {
        let count = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get::<_, i64>(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(count > 0)
    }

    fn migrate_threads_group_support(&self) -> Result<(), StoreError> {
        if !self.table_has_column("threads", "kind")? {
            self.conn
                .execute_batch(
                    "
                    CREATE TABLE threads_group_migrate (
                        id TEXT PRIMARY KEY NOT NULL,
                        kind TEXT NOT NULL DEFAULT 'agent' CHECK (kind IN ('agent', 'group')),
                        agent_id TEXT REFERENCES agents (id) ON DELETE CASCADE,
                        created_at TEXT NOT NULL,
                        CHECK (
                            (kind = 'agent' AND agent_id IS NOT NULL)
                            OR (kind = 'group' AND agent_id IS NULL)
                        )
                    );
                    INSERT INTO threads_group_migrate (id, kind, agent_id, created_at)
                        SELECT id, 'agent', agent_id, created_at FROM threads;
                    DROP TABLE threads;
                    ALTER TABLE threads_group_migrate RENAME TO threads;
                    CREATE INDEX IF NOT EXISTS idx_threads_agent_id ON threads (agent_id);
                    ",
                )
                .map_err(map_sqlite_error)?;
        }

        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS thread_members (
                    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
                    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
                    PRIMARY KEY (thread_id, agent_id)
                );
                CREATE INDEX IF NOT EXISTS idx_thread_members_agent_id ON thread_members (agent_id);
                ",
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    fn migrate_messages_agent_attribution(&self) -> Result<(), StoreError> {
        if self.table_has_column("messages", "agent_id")? {
            return Ok(());
        }
        self.conn
            .execute_batch(
                "
                ALTER TABLE messages ADD COLUMN agent_id TEXT REFERENCES agents (id) ON DELETE SET NULL;
                CREATE INDEX IF NOT EXISTS idx_messages_agent_id ON messages (agent_id);
                ",
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    fn migrate_messages_turn_status(&self) -> Result<(), StoreError> {
        if self.table_has_column("messages", "turn_status")? {
            return Ok(());
        }
        self.conn
            .execute("ALTER TABLE messages ADD COLUMN turn_status TEXT", [])
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    /// Add genesis profile columns (`title`, `description`, `persona` traits JSON) to legacy rows.
    fn migrate_agents_profile(&self) -> Result<(), StoreError> {
        for column in ["title", "description", "persona"] {
            if self.table_has_column("agents", column)? {
                continue;
            }
            self.conn
                .execute(
                    &format!("ALTER TABLE agents ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"),
                    [],
                )
                .map_err(map_sqlite_error)?;
        }
        Ok(())
    }

    /// Unicode-normalized display names for case-insensitive uniqueness and resolution.
    fn migrate_agents_name_normalized(&self) -> Result<(), StoreError> {
        if !self.table_has_column("agents", "name_normalized")? {
            self.conn
                .execute(
                    "ALTER TABLE agents ADD COLUMN name_normalized TEXT NOT NULL DEFAULT ''",
                    [],
                )
                .map_err(map_sqlite_error)?;
        }
        let mut rows = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT id, name, name_normalized FROM agents ORDER BY id ASC")
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(map_sqlite_error)?;
            for row in mapped {
                rows.push(row.map_err(map_sqlite_error)?);
            }
        }
        for (id, name, current_normalized) in rows {
            let target = normalize_agent_name(&name);
            if target.is_empty() {
                continue;
            }
            if current_normalized == target {
                continue;
            }
            let conflict_id: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM agents WHERE name_normalized = ?1 AND id != ?2 LIMIT 1",
                    params![target, id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if let Some(other_agent_id) = conflict_id {
                tracing::warn!(
                    agent_id = %id,
                    other_agent_id = %other_agent_id,
                    normalized = %target,
                    "agents.name_normalized recompute skipped row; keeping existing value to avoid duplicate"
                );
                continue;
            }
            self.conn
                .execute(
                    "UPDATE agents SET name_normalized = ?1 WHERE id = ?2",
                    params![target, id],
                )
                .map_err(map_sqlite_write_error)?;
        }
        let duplicate_groups: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM (
                    SELECT name_normalized FROM agents
                    WHERE name_normalized != ''
                    GROUP BY name_normalized HAVING COUNT(*) > 1
                 )",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        if duplicate_groups > 0 {
            tracing::warn!(
                duplicate_groups,
                "agents.name_normalized has case-insensitive duplicates; skipping unique index"
            );
            return Ok(());
        }
        self.conn
            .execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_name_normalized
                 ON agents (name_normalized) WHERE name_normalized != ''",
                [],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }

    fn migrate_agents_sandbox_uid(&self) -> Result<(), StoreError> {
        if !self.table_has_column("agents", "sandbox_uid")? {
            self.conn
                .execute(
                    "ALTER TABLE agents ADD COLUMN sandbox_uid INTEGER NOT NULL DEFAULT 20001",
                    [],
                )
                .map_err(map_sqlite_write_error)?;
        }
        Ok(())
    }

    fn migrate_threads_title(&self) -> Result<(), StoreError> {
        if self.table_has_column("threads", "title")? {
            return Ok(());
        }
        self.conn
            .execute(
                "ALTER TABLE threads ADD COLUMN title TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(map_sqlite_error)?;
        Ok(())
    }

    fn migrate_threads_compaction_summary(&self) -> Result<(), StoreError> {
        if !self.table_has_column("threads", "summary")? {
            self.conn
                .execute(
                    "ALTER TABLE threads ADD COLUMN summary TEXT NOT NULL DEFAULT ''",
                    [],
                )
                .map_err(map_sqlite_error)?;
        } else {
            self.conn
                .execute("UPDATE threads SET summary = '' WHERE summary IS NULL", [])
                .map_err(map_sqlite_error)?;
        }
        if !self.table_has_column("threads", "summary_through_id")? {
            self.conn
                .execute("ALTER TABLE threads ADD COLUMN summary_through_id TEXT", [])
                .map_err(map_sqlite_error)?;
        }
        Ok(())
    }

    fn table_has_column(&self, table: &str, column: &str) -> Result<bool, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(map_sqlite_error)?;
        for name in rows.flatten() {
            if name == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn fail_closed_if_database_not_writable(&self) -> Result<(), StoreError> {
        #[cfg(unix)]
        {
            if self.path == Path::new(":memory:") {
                return Ok(());
            }
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(&self.path).map_err(|e| StoreError::Internal {
                detail: e.to_string(),
            })?;
            if meta.permissions().mode() & 0o200 == 0 {
                return Err(StoreError::FailClosed {
                    detail: UNAVAILABLE_FAIL_CLOSED_DETAIL.into(),
                });
            }
        }
        Ok(())
    }

    fn enable_foreign_keys(&self) -> Result<(), StoreError> {
        self.conn
            .pragma_update(None, "foreign_keys", true)
            .map_err(map_sqlite_error)
    }

    fn configure_performance_pragmas(&self) {
        let _ = self.conn.pragma_update(None, "busy_timeout", 5000);
        if self.path != Path::new(":memory:") {
            let _ = self.conn.pragma_update(None, "journal_mode", "WAL");
            let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        }
        let _ = self.conn.pragma_update(None, "cache_size", -16_384);
        let _ = self.conn.pragma_update(None, "temp_store", "MEMORY");
    }
}

fn next_id(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{n}")
}

fn max_prefixed_numeric_suffix(
    conn: &Connection,
    table: &str,
    column: &str,
    prefix: &str,
) -> Result<u64, StoreError> {
    let start_index = prefix.len() + 1;
    let glob = format!("{prefix}[0-9]*");
    let sql = format!(
        "SELECT MAX(CAST(substr({column}, ?1) AS INTEGER)) FROM {table} WHERE {column} GLOB ?2"
    );
    let max: Option<i64> = conn
        .query_row(&sql, params![start_index, glob], |row| row.get(0))
        .optional()
        .map_err(map_sqlite_error)?
        .flatten();
    Ok(max.unwrap_or(0).max(0) as u64)
}

fn max_turn_msg_sequence_suffix(conn: &Connection) -> Result<u64, StoreError> {
    let mut stmt = conn
        .prepare("SELECT id FROM messages WHERE id GLOB 'turn-msg-[0-9]*'")
        .map_err(map_sqlite_error)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(map_sqlite_error)?;
    let mut floor = 0u64;
    for id in rows {
        let id = id.map_err(map_sqlite_error)?;
        let Some(rest) = id.strip_prefix("turn-msg-") else {
            continue;
        };
        let Some(n_str) = rest.split('-').next() else {
            continue;
        };
        if let Ok(n) = n_str.parse::<u64>() {
            floor = floor.max(n);
        }
    }
    Ok(floor)
}

/// Wall-clock timestamp for store columns (`{unix_secs}.{nanos}Z`).
pub fn store_timestamp_now() -> String {
    now_rfc3339_z()
}

fn now_rfc3339_z() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:09}Z", duration.as_secs(), duration.subsec_nanos())
}

/// Stable `list_messages_for_thread` order when ids are lexically ambiguous (`msg-10` before `msg-9`).
/// `(secs, nanos)` of a `{unix_secs}.{nanos}Z` instant; `None` sorts before every valid instant.
fn store_instant_key(raw: &str) -> Option<(u64, u32)> {
    let (secs, nanos) = raw.strip_suffix('Z')?.split_once('.')?;
    Some((secs.parse().ok()?, nanos.parse().ok()?))
}

fn created_at_strictly_after(earlier: &str) -> String {
    if let Some(dot) = earlier.find('.')
        && let Some(z) = earlier.rfind('Z')
        && dot < z
    {
        let secs: u64 = earlier[..dot].parse().unwrap_or(0);
        let nanos: u32 = earlier[dot + 1..z].parse().unwrap_or(0);
        if nanos < 999_999_999 {
            return format!("{}.{:09}Z", secs, nanos + 1);
        }
        return format!("{}.{:09}Z", secs + 1, 0);
    }
    now_rfc3339_z()
}

fn map_sqlite_error(e: SqlError) -> StoreError {
    StoreError::Internal {
        detail: e.to_string(),
    }
}

fn map_sqlite_write_error(e: SqlError) -> StoreError {
    if is_fail_closed_sqlite_error(&e) {
        return StoreError::FailClosed {
            detail: UNAVAILABLE_FAIL_CLOSED_DETAIL.into(),
        };
    }
    StoreError::Internal {
        detail: e.to_string(),
    }
}

fn is_fail_closed_sqlite_error(e: &SqlError) -> bool {
    match e {
        SqlError::SqliteFailure(code, _) => matches!(
            code.code,
            rusqlite::ErrorCode::ReadOnly
                | rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::PermissionDenied
                | rusqlite::ErrorCode::ConstraintViolation
        ),
        SqlError::ExecuteReturnedResults => false,
        _ => false,
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().expect("fixture");
        let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
        (dir, store)
    }

    #[test]
    fn schema_versions_are_recorded_once_and_survive_reopen() {
        let (dir, store) = fixture();
        store.migrate().expect("migrate");
        assert_eq!(
            store.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
        let count = || {
            store
                .conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("history")
        };
        assert_eq!(count(), i64::from(LATEST_SCHEMA_VERSION));
        store.migrate().expect("repeat");
        assert_eq!(count(), i64::from(LATEST_SCHEMA_VERSION));
        drop(store);
        let reopened = SqliteStore::open(dir.path().join("test.sqlite")).expect("reopen");
        assert_eq!(
            reopened.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
    }

    #[test]
    fn v10_accented_agent_migrates_to_v11_diacritic_folded_uniqueness() {
        let (_dir, store) = fixture();
        store.migrate().expect("migrate");
        store.create_agent("Élodie").expect("create Élodie");
        // Simulate a v10 database whose row still holds pre-v11 NFC-only `élodie`.
        store
            .conn
            .execute(
                "UPDATE agents SET name_normalized = 'élodie' WHERE id = 'elodie'",
                [],
            )
            .expect("seed v10 normalized name");
        store
            .conn
            .execute("DELETE FROM schema_migrations WHERE version >= 11", [])
            .expect("rewind journal to v10");
        store
            .conn
            .pragma_update(None, "user_version", 10)
            .expect("rewind user_version to v10");

        store.migrate().expect("upgrade v10 -> latest");
        assert_eq!(
            store.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
        assert!(matches!(
            store.create_agent("elodie"),
            Err(StoreError::AgentNameTaken { existing_name }) if existing_name == "Élodie"
        ));
    }

    #[test]
    fn migration_drops_legacy_routines_and_routine_fire_state_tables() {
        let (_dir, store) = fixture();
        store
            .conn
            .execute_batch(
                "
                CREATE TABLE routines (
                    id TEXT PRIMARY KEY NOT NULL,
                    agent_id TEXT NOT NULL,
                    cron TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    prompt TEXT NOT NULL,
                    last_fired_at TEXT
                );
                CREATE TABLE routine_fire_state (
                    id TEXT PRIMARY KEY NOT NULL,
                    last_fired_at TEXT
                );
                INSERT INTO routine_fire_state (id, last_fired_at)
                    VALUES ('legacy-1', '1700000000.000000000Z');
                ",
            )
            .expect("seed legacy routine tables");
        store.migrate().expect("migrate");
        assert!(!store.table_exists("routines").expect("routines dropped"));
        assert!(
            !store
                .table_exists("routine_fire_state")
                .expect("routine_fire_state dropped")
        );
    }

    #[test]
    fn legacy_thread_rebuild_preserves_referencing_messages() {
        let (_dir, store) = fixture();
        store.conn.execute_batch("CREATE TABLE agents(id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL);
            CREATE TABLE threads(id TEXT PRIMARY KEY, agent_id TEXT REFERENCES agents(id) ON DELETE CASCADE, created_at TEXT NOT NULL);
            CREATE TABLE messages(id TEXT PRIMARY KEY, thread_id TEXT REFERENCES threads(id) ON DELETE CASCADE, role TEXT NOT NULL, body TEXT NOT NULL, created_at TEXT NOT NULL);
            INSERT INTO agents VALUES ('alpha', 'Alpha', '1000.000000000Z');
            INSERT INTO threads VALUES ('t1', 'alpha', '1000.000000000Z');
            INSERT INTO messages VALUES ('m1', 't1', 'user', 'keep this message', '1000.000000000Z');").expect("legacy fixture");
        store.migrate().expect("adopt legacy schema");
        assert_eq!(
            store.get_thread("t1").expect("thread").kind,
            ThreadKind::Agent
        );
        assert_eq!(
            store.list_messages_for_thread("t1").expect("messages")[0].body,
            "keep this message"
        );
        assert_eq!(
            store
                .conn
                .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .expect("foreign keys"),
            1
        );
    }

    #[test]
    fn failure_rolls_back_schema_and_history_and_restores_foreign_keys() {
        let (_dir, store) = fixture();
        assert!(store.migrate_with_failure(1).is_err());
        assert!(!store.table_exists("agents").expect("table"));
        assert_eq!(store.schema_version().expect("version"), 0);
        assert_eq!(
            store
                .conn
                .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .expect("foreign keys"),
            1
        );
        store.migrate().expect("retry");
        assert_eq!(
            store.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
    }

    #[test]
    fn failure_of_second_migration_keeps_the_first_committed_and_can_resume() {
        let (_dir, store) = fixture();
        assert!(store.migrate_with_failure(2).is_err());
        assert_eq!(store.schema_version().expect("version"), 1);
        assert!(store.table_exists("agents").expect("agents"));
        assert!(!store.table_exists("auth_sessions").expect("sessions"));
        store.migrate().expect("resume");
        assert_eq!(
            store.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
    }

    #[test]
    fn future_schema_is_rejected_without_creating_or_changing_tables() {
        let (_dir, store) = fixture();
        store
            .conn
            .pragma_update(None, "user_version", 99)
            .expect("future version");
        assert!(store.migrate().is_err());
        assert!(!store.table_exists("agents").expect("table"));
        assert!(!store.table_exists("schema_migrations").expect("history"));
        assert_eq!(
            store
                .conn
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .expect("version"),
            99
        );
    }

    #[test]
    fn altered_migration_history_is_rejected_without_rewriting_it() {
        let (_dir, store) = fixture();
        store.migrate().expect("migrate");
        store
            .conn
            .execute(
                "UPDATE schema_migrations SET name = 'unknown_history' WHERE version = 1",
                [],
            )
            .expect("alter history");
        assert!(matches!(
            store.migrate(),
            Err(StoreError::MigrationHistory { .. })
        ));
        let name: String = store
            .conn
            .query_row(
                "SELECT name FROM schema_migrations WHERE version = 1",
                [],
                |row| row.get(0),
            )
            .expect("history");
        assert_eq!(name, "unknown_history");
        assert_eq!(
            store.schema_version().expect("version"),
            LATEST_SCHEMA_VERSION
        );
    }

    #[test]
    fn foreign_key_corruption_is_rejected_without_discarding_user_data() {
        let (_dir, store) = fixture();
        store.migrate().expect("migrate");
        store
            .conn
            .pragma_update(None, "foreign_keys", false)
            .expect("disable for corrupt fixture");
        store.conn.execute("INSERT INTO messages(id, thread_id, role, body, created_at) VALUES ('orphan', 'missing', 'user', 'preserve for recovery', '1000.000000000Z')", []).expect("fixture");
        store.enable_foreign_keys().expect("restore");
        assert!(matches!(
            store.migrate(),
            Err(StoreError::MigrationHistory { .. })
        ));
        let body: String = store
            .conn
            .query_row("SELECT body FROM messages WHERE id = 'orphan'", [], |row| {
                row.get(0)
            })
            .expect("preserved row");
        assert_eq!(body, "preserve for recovery");
    }

    #[test]
    fn concurrent_startups_adopt_each_version_once() {
        for _ in 0..8 {
            let (dir, store) = fixture();
            store.conn.execute_batch("CREATE TABLE agents(id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL);").expect("unversioned legacy schema");
            drop(store);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let path = dir.path().join("test.sqlite");
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        let store = SqliteStore::open(path).expect("connection");
                        barrier.wait();
                        store.migrate()
                    })
                })
                .collect();
            for handle in handles {
                assert_eq!(handle.join().expect("thread"), Ok(()));
            }
            let audit = SqliteStore::open(dir.path().join("test.sqlite")).expect("audit");
            assert_eq!(
                audit.schema_version().expect("version"),
                LATEST_SCHEMA_VERSION
            );
            assert_eq!(
                audit
                    .conn
                    .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row
                        .get::<_, i64>(0))
                    .expect("journal"),
                i64::from(LATEST_SCHEMA_VERSION)
            );
        }
    }

    #[test]
    fn cursor_pagination_and_watermark_queries_walk_chronologically_without_gaps() {
        let (_dir, store) = fixture();
        store.migrate().expect("migrate");
        let agent = store.create_agent("Alpha").expect("agent");
        let thread = store.create_thread(&agent.id).expect("thread");

        let mut all_ids = Vec::new();
        for idx in 0..5 {
            let (u, a) = store
                .append_turn_messages_for_agent(
                    &agent.id,
                    &thread.id,
                    &format!("user-{idx}"),
                    &format!("assistant-{idx}"),
                )
                .expect("append turn");
            all_ids.push(u.id);
            all_ids.push(a.id);
        }

        // Latest page of 4 messages -> indices 6..10
        let page1 = store
            .list_messages_for_thread_page(&thread.id, None, 4, true)
            .expect("page1");
        assert!(page1.has_more);
        assert_eq!(
            page1
                .messages
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            all_ids[6..10].to_vec()
        );
        assert_eq!(page1.next_cursor.as_deref(), Some(all_ids[6].as_str()));

        // Next page of 4 before page1's cursor -> indices 2..6
        let page2 = store
            .list_messages_for_thread_page(&thread.id, page1.next_cursor.as_deref(), 4, true)
            .expect("page2");
        assert!(page2.has_more);
        assert_eq!(
            page2
                .messages
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            all_ids[2..6].to_vec()
        );
        assert_eq!(page2.next_cursor.as_deref(), Some(all_ids[2].as_str()));

        // Final page -> indices 0..2
        let page3 = store
            .list_messages_for_thread_page(&thread.id, page2.next_cursor.as_deref(), 4, true)
            .expect("page3");
        assert!(!page3.has_more);
        assert_eq!(page3.next_cursor, None);
        assert_eq!(
            page3
                .messages
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            all_ids[0..2].to_vec()
        );

        // Invalid cursor -> BadRequest
        assert!(matches!(
            store.list_messages_for_thread_page(&thread.id, Some("missing-id"), 4, true),
            Err(StoreError::BadRequest { ref detail }) if detail == "invalid_cursor"
        ));

        // Watermark query includes the watermark at index 0 and only rows at/after it
        let from_wm = store
            .list_messages_for_thread_from_watermark(&thread.id, Some(&all_ids[5]), 100)
            .expect("from_wm");
        assert_eq!(
            from_wm.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
            all_ids[5..10].to_vec()
        );
        assert_eq!(
            store
                .count_assistant_messages_for_thread(&thread.id)
                .expect("count"),
            5
        );
        assert_eq!(
            store
                .latest_assistant_message_id_for_thread(&thread.id)
                .expect("latest")
                .as_deref(),
            Some(all_ids[9].as_str())
        );
    }
}
