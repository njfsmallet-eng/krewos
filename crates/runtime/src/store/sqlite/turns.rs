//! Durable `turns` table: atomic acceptance, FIFO group queue claims, startup recovery,
//! explicit retry, and request idempotency.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::{
    Message, MessageRole, NEXT_ID, OutboxEvent, SqliteStore, StoreError, ThreadKind, attachments,
    insert_message_in_txn, map_sqlite_error, map_sqlite_write_error, next_id, now_rfc3339_z,
};
use std::sync::atomic::Ordering;

/// Persisted on user rows when a running turn is interrupted by a process restart.
pub const USER_MESSAGE_TURN_STATUS_INTERRUPTED: &str = "interrupted";

const TURNS_DDL: &str = "
CREATE TABLE IF NOT EXISTS turns (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('agent', 'group')),
    agent_id TEXT REFERENCES agents (id) ON DELETE CASCADE,
    user_message_id TEXT NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    user_body TEXT NOT NULL,
    skill_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'interrupted')),
    error_code TEXT,
    assistant_message_id TEXT,
    assistant_reply TEXT,
    attempt_count INTEGER NOT NULL DEFAULT 1,
    idempotency_key TEXT,
    request_hash TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_id ON turns (id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_one_running_per_thread
    ON turns (thread_id) WHERE status = 'running';
CREATE UNIQUE INDEX IF NOT EXISTS idx_turns_idempotency_key
    ON turns (idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_turns_thread_queue ON turns (thread_id, status, seq);
CREATE INDEX IF NOT EXISTS idx_turns_user_message_id ON turns (user_message_id);
";

const TURN_COLUMNS: &str = "
    seq, id, thread_id, kind, agent_id, user_message_id, user_body, skill_id,
    status, error_code, assistant_message_id, assistant_reply, attempt_count,
    idempotency_key, request_hash, created_at, started_at, finished_at
";

/// Lifecycle state of a durable turn record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Interrupted,
}

impl TurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    fn from_db(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "interrupted" => Ok(Self::Interrupted),
            other => Err(StoreError::Internal {
                detail: format!("unknown turn status `{other}`"),
            }),
        }
    }
}

/// One durable turn row in `turns`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableTurn {
    pub seq: i64,
    pub id: String,
    pub thread_id: String,
    pub kind: ThreadKind,
    pub agent_id: Option<String>,
    pub user_message_id: String,
    pub user_body: String,
    pub skill_id: Option<String>,
    pub status: TurnStatus,
    pub error_code: Option<String>,
    pub assistant_message_id: Option<String>,
    pub assistant_reply: Option<String>,
    pub attempt_count: u32,
    pub idempotency_key: Option<String>,
    pub request_hash: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// Input to atomically accept a group turn (`status = 'queued'`).
pub struct AcceptGroupTurnInput<'a> {
    pub turn_id: &'a str,
    pub thread_id: &'a str,
    pub user_body: &'a str,
    pub skill_id: Option<&'a str>,
    pub attachment_ids: &'a [String],
    pub idempotency_key: Option<&'a str>,
    pub request_hash: Option<&'a str>,
    /// Internal system continuation turn (`MessageRole::System`, hidden from chat timeline).
    pub is_system_continuation: bool,
    /// Optional single target agent ID for a group system continuation wake.
    pub continuation_target_agent_id: Option<&'a str>,
}

/// Outcome of [`SqliteStore::accept_group_turn`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum AcceptGroupTurnOutcome {
    Accepted {
        turn: DurableTurn,
        user_message: Message,
        queue_position: u32,
        user_message_outbox: Option<OutboxEvent>,
        turn_accepted_outbox: OutboxEvent,
    },
    IdempotentReplay {
        turn: DurableTurn,
        queue_position: u32,
    },
    IdempotencyConflict,
}

/// Input to atomically accept a DM turn (`status = 'running'`).
pub struct AcceptDmTurnInput<'a> {
    pub turn_id: &'a str,
    pub agent_id: &'a str,
    pub thread_id: &'a str,
    pub user_body: &'a str,
    pub skill_id: Option<&'a str>,
    pub attachment_ids: &'a [String],
    pub idempotency_key: Option<&'a str>,
    pub request_hash: Option<&'a str>,
    /// Internal system continuation turn (`MessageRole::System`, hidden from chat timeline).
    pub is_system_continuation: bool,
}

/// Outcome of [`SqliteStore::accept_dm_turn`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum AcceptDmTurnOutcome {
    Accepted {
        turn: DurableTurn,
        user_message: Message,
        assistant_message_id: String,
        user_message_outbox: Option<OutboxEvent>,
    },
    IdempotentReplay {
        turn: DurableTurn,
    },
    IdempotencyConflict,
    TurnInProgress,
}

/// Outcome of [`SqliteStore::prepare_retry_turn`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum RetryTurnOutcome {
    ReadyDm {
        turn: DurableTurn,
        assistant_message_id: String,
        attachment_ids: Vec<String>,
    },
    QueuedGroup {
        turn: DurableTurn,
        user_message_created_at: String,
        attachment_ids: Vec<String>,
        queue_position: u32,
        turn_accepted_outbox: OutboxEvent,
    },
    NotFound,
    NotRetryable,
    TurnInProgress,
}

/// Compute a canonical SHA-256 hex digest over the logical turn request payload.
pub fn compute_turn_request_hash(
    agent_id: Option<&str>,
    thread_id: Option<&str>,
    user_body: &str,
    skill_id: Option<&str>,
    attachment_ids: &[String],
) -> String {
    let mut hasher = Sha256::new();
    let write_field = |h: &mut Sha256, tag: &str, val: &str| {
        h.update(tag.as_bytes());
        h.update(b":");
        h.update(val.len().to_string().as_bytes());
        h.update(b":");
        h.update(val.as_bytes());
        h.update(b"\n");
    };
    write_field(&mut hasher, "agent_id", agent_id.unwrap_or("").trim());
    write_field(&mut hasher, "thread_id", thread_id.unwrap_or("").trim());
    write_field(&mut hasher, "message", user_body.trim());
    write_field(&mut hasher, "skill_id", skill_id.unwrap_or("").trim());
    hasher.update(b"attachments:");
    hasher.update(attachment_ids.len().to_string().as_bytes());
    hasher.update(b"\n");
    for att in attachment_ids {
        write_field(&mut hasher, "att", att.trim());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn map_turn_row(row: &rusqlite::Row<'_>) -> Result<DurableTurn, rusqlite::Error> {
    let kind_str: String = row.get(3)?;
    let kind = ThreadKind::from_db(&kind_str).map_err(|e| {
        rusqlite::Error::InvalidColumnType(3, e.to_string(), rusqlite::types::Type::Text)
    })?;
    let status_str: String = row.get(8)?;
    let status = TurnStatus::from_db(&status_str).map_err(|e| {
        rusqlite::Error::InvalidColumnType(8, e.to_string(), rusqlite::types::Type::Text)
    })?;
    let attempt_count: i64 = row.get(12)?;
    Ok(DurableTurn {
        seq: row.get(0)?,
        id: row.get(1)?,
        thread_id: row.get(2)?,
        kind,
        agent_id: row.get(4)?,
        user_message_id: row.get(5)?,
        user_body: row.get(6)?,
        skill_id: row.get(7)?,
        status,
        error_code: row.get(9)?,
        assistant_message_id: row.get(10)?,
        assistant_reply: row.get(11)?,
        attempt_count: attempt_count.max(1) as u32,
        idempotency_key: row.get(13)?,
        request_hash: row.get(14)?,
        created_at: row.get(15)?,
        started_at: row.get(16)?,
        finished_at: row.get(17)?,
    })
}

fn is_retryable_status(status: TurnStatus, error_code: Option<&str>) -> bool {
    match status {
        TurnStatus::Interrupted => true,
        TurnStatus::Failed => match error_code {
            Some(code) => {
                code == USER_MESSAGE_TURN_STATUS_INTERRUPTED || code.starts_with("upstream_")
            }
            None => true,
        },
        TurnStatus::Queued | TurnStatus::Running | TurnStatus::Completed => false,
    }
}

fn list_message_attachments_in_txn(
    txn: &Transaction<'_>,
    message_id: &str,
) -> Result<Vec<krewos_events::MessageAttachment>, StoreError> {
    let has_table: Option<i64> = txn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'message_attachments' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    if has_table.is_none() {
        return Ok(Vec::new());
    }
    let mut stmt = txn
        .prepare(
            "SELECT id, mime FROM message_attachments WHERE message_id = ?1 \
             ORDER BY position ASC, id ASC",
        )
        .map_err(map_sqlite_error)?;
    let rows = stmt
        .query_map([message_id], |row| {
            Ok(krewos_events::MessageAttachment {
                id: row.get(0)?,
                mime: row.get(1)?,
            })
        })
        .map_err(map_sqlite_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(map_sqlite_error)
}

fn resolve_unique_turn_id_in_txn(
    txn: &Transaction<'_>,
    preferred: &str,
) -> Result<String, StoreError> {
    let mut candidate = if preferred.trim().is_empty() {
        next_id("turn")
    } else {
        preferred.trim().to_string()
    };
    loop {
        let exists: Option<i64> = txn
            .query_row(
                "SELECT 1 FROM turns WHERE id = ?1 LIMIT 1",
                [&candidate],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        if exists.is_none() {
            if let Some(n) = candidate
                .strip_prefix("turn-")
                .and_then(|s| s.parse::<u64>().ok())
            {
                let next = n.saturating_add(1);
                NEXT_ID.fetch_max(next, Ordering::SeqCst);
                crate::turn_trace::seed_turn_id_counter(next);
            }
            return Ok(candidate);
        }
        let max_turn: i64 = txn
            .query_row(
                "SELECT COALESCE(MAX(CAST(substr(id, 6) AS INTEGER)), 0) FROM turns WHERE id GLOB 'turn-[0-9]*'",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        let next = (max_turn.max(0) as u64).saturating_add(1);
        NEXT_ID.fetch_max(next.saturating_add(1), Ordering::SeqCst);
        crate::turn_trace::seed_turn_id_counter(next.saturating_add(1));
        candidate = format!("turn-{next}");
    }
}

impl SqliteStore {
    pub(crate) fn migrate_durable_turns(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(TURNS_DDL)
            .map_err(map_sqlite_write_error)
    }

    pub(crate) fn ensure_turns_table(&self) -> Result<(), StoreError> {
        if self.table_exists("turns")? {
            return Ok(());
        }
        self.migrate_durable_turns()
    }

    /// Look up a turn by its `idempotency_key`.
    pub fn find_turn_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<DurableTurn>, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(None);
        }
        self.conn
            .query_row(
                &format!("SELECT {TURN_COLUMNS} FROM turns WHERE idempotency_key = ?1 LIMIT 1"),
                [idempotency_key],
                map_turn_row,
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Look up a turn by `id` or `user_message_id`.
    pub fn get_turn(&self, id_or_user_message_id: &str) -> Result<Option<DurableTurn>, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(None);
        }
        self.conn
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns \
                     WHERE id = ?1 OR user_message_id = ?1 \
                     ORDER BY seq DESC LIMIT 1"
                ),
                [id_or_user_message_id],
                map_turn_row,
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Queue position (number of `queued` turns ahead of `seq` on `thread_id`).
    pub fn queue_position_for_turn(&self, thread_id: &str, seq: i64) -> Result<u32, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(0);
        }
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM turns WHERE thread_id = ?1 AND status = 'queued' AND seq < ?2",
                params![thread_id, seq],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(count.max(0) as u32)
    }

    /// Number of `queued` (not yet running) turns on `thread_id` (group queue admission).
    pub fn count_queued_turns_for_thread(&self, thread_id: &str) -> Result<usize, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(0);
        }
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM turns WHERE thread_id = ?1 AND status = 'queued'",
                params![thread_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(count.max(0) as usize)
    }

    /// Whether a turn is currently `queued` or `running` on `thread_id`.
    pub fn has_active_turn_on_thread(&self, thread_id: &str) -> Result<bool, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(false);
        }
        let active: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM turns WHERE thread_id = ?1 AND status IN ('queued', 'running') LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(active.is_some())
    }

    /// Map `user_message_id -> turn_id` for all turns in `thread_id`.
    pub fn turn_ids_by_user_message_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<HashMap<String, String>, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(HashMap::new());
        }
        let mut stmt = self
            .conn
            .prepare("SELECT user_message_id, id FROM turns WHERE thread_id = ?1 ORDER BY seq ASC")
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([thread_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        let mut map = HashMap::new();
        for row in rows {
            let (msg_id, turn_id) = row.map_err(map_sqlite_error)?;
            map.insert(msg_id, turn_id);
        }
        Ok(map)
    }

    /// Map `user_message_id -> turn_id` for `message_ids` in `thread_id`.
    pub fn turn_ids_by_user_message_for_ids(
        &self,
        thread_id: &str,
        message_ids: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
        if message_ids.is_empty() || !self.table_exists("turns")? {
            return Ok(HashMap::new());
        }
        let placeholders: Vec<String> = (2..=message_ids.len() + 1)
            .map(|i| format!("?{i}"))
            .collect();
        let sql = format!(
            "SELECT user_message_id, id FROM turns \
             WHERE thread_id = ?1 AND user_message_id IN ({}) ORDER BY seq ASC",
            placeholders.join(", ")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(message_ids.len() + 1);
        params.push(&thread_id);
        for id in message_ids {
            params.push(id);
        }
        let rows = stmt
            .query_map(params.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        let mut map = HashMap::new();
        for row in rows {
            let (msg_id, turn_id) = row.map_err(map_sqlite_error)?;
            map.insert(msg_id, turn_id);
        }
        Ok(map)
    }

    /// Atomically accept a group turn: check idempotency, insert user message, claim attachments,
    /// and insert a `queued` turn record in a single `IMMEDIATE` transaction.
    pub fn accept_group_turn(
        &self,
        input: AcceptGroupTurnInput<'_>,
    ) -> Result<AcceptGroupTurnOutcome, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        self.ensure_event_outbox_table()?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        if let Some(key) = input.idempotency_key {
            let existing: Option<DurableTurn> = txn
                .query_row(
                    &format!("SELECT {TURN_COLUMNS} FROM turns WHERE idempotency_key = ?1 LIMIT 1"),
                    [key],
                    map_turn_row,
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if let Some(turn) = existing {
                if turn.request_hash.as_deref() != input.request_hash {
                    return Ok(AcceptGroupTurnOutcome::IdempotencyConflict);
                }
                let queue_position = if turn.status == TurnStatus::Queued {
                    let count: i64 = txn
                        .query_row(
                            "SELECT COUNT(*) FROM turns WHERE thread_id = ?1 AND status = 'queued' AND seq < ?2",
                            params![turn.thread_id, turn.seq],
                            |row| row.get(0),
                        )
                        .map_err(map_sqlite_error)?;
                    count.max(0) as u32
                } else {
                    0
                };
                return Ok(AcceptGroupTurnOutcome::IdempotentReplay {
                    turn,
                    queue_position,
                });
            }
        }

        let thread = self.get_thread(input.thread_id)?;
        if thread.kind != ThreadKind::Group {
            return Err(StoreError::BadRequest {
                detail: "append_user_message requires a group thread".into(),
            });
        }

        let msg_id = next_id("msg");
        let latest_msg_created_at: Option<String> = txn
            .query_row(
                "SELECT created_at FROM messages WHERE thread_id = ?1 \
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [input.thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let wall_now = now_rfc3339_z();
        let created_at = match latest_msg_created_at {
            Some(ref latest)
                if super::store_instant_key(&wall_now) <= super::store_instant_key(latest) =>
            {
                super::created_at_strictly_after(latest)
            }
            _ => wall_now,
        };
        let msg_role = if input.is_system_continuation {
            MessageRole::System
        } else {
            MessageRole::User
        };
        txn.execute(
            "INSERT INTO messages (id, thread_id, role, body, created_at, agent_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![
                msg_id,
                input.thread_id,
                msg_role.as_str(),
                input.user_body,
                created_at
            ],
        )
        .map_err(map_sqlite_write_error)?;
        attachments::attach_in_txn(&txn, &msg_id, input.attachment_ids)?;
        let msg_attachments = list_message_attachments_in_txn(&txn, &msg_id)?;

        let turn_id = resolve_unique_turn_id_in_txn(&txn, input.turn_id)?;
        let target_agent_id = input
            .continuation_target_agent_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        txn.execute(
            "INSERT INTO turns (
                id, thread_id, kind, agent_id, user_message_id, user_body, skill_id,
                status, attempt_count, idempotency_key, request_hash, created_at
            ) VALUES (?1, ?2, 'group', ?3, ?4, ?5, ?6, 'queued', 1, ?7, ?8, ?9)",
            params![
                turn_id,
                input.thread_id,
                target_agent_id,
                msg_id,
                input.user_body,
                input.skill_id,
                input.idempotency_key,
                input.request_hash,
                created_at
            ],
        )
        .map_err(map_sqlite_write_error)?;
        let seq = txn.last_insert_rowid();
        let count: i64 = txn
            .query_row(
                "SELECT COUNT(*) FROM turns WHERE thread_id = ?1 AND status = 'queued' AND seq < ?2",
                params![input.thread_id, seq],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        let queue_position = count.max(0) as u32;
        let user_message_outbox = if input.is_system_continuation {
            None
        } else {
            Some(Self::insert_outbox_event_in_txn(
                &txn,
                krewos_events::RuntimeEvent::UserMessage(krewos_events::UserMessage {
                    thread_id: input.thread_id.to_string(),
                    message_id: msg_id.clone(),
                    body: input.user_body.to_string(),
                    created_at: created_at.clone(),
                    attachments: msg_attachments,
                }),
            )?)
        };
        let turn_accepted_outbox = Self::insert_outbox_event_in_txn(
            &txn,
            krewos_events::RuntimeEvent::TurnAccepted(krewos_events::TurnAccepted {
                thread_id: input.thread_id.to_string(),
                turn_id: turn_id.clone(),
                queue_position,
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;

        let user_message = Message {
            id: msg_id.clone(),
            thread_id: input.thread_id.to_string(),
            role: msg_role,
            body: input.user_body.to_string(),
            created_at: created_at.clone(),
            agent_id: None,
            turn_status: None,
        };
        let turn = DurableTurn {
            seq,
            id: turn_id,
            thread_id: input.thread_id.to_string(),
            kind: ThreadKind::Group,
            agent_id: target_agent_id.map(str::to_string),
            user_message_id: msg_id,
            user_body: input.user_body.to_string(),
            skill_id: input.skill_id.map(str::to_string),
            status: TurnStatus::Queued,
            error_code: None,
            assistant_message_id: None,
            assistant_reply: None,
            attempt_count: 1,
            idempotency_key: input.idempotency_key.map(str::to_string),
            request_hash: input.request_hash.map(str::to_string),
            created_at,
            started_at: None,
            finished_at: None,
        };
        Ok(AcceptGroupTurnOutcome::Accepted {
            turn,
            user_message,
            queue_position,
            user_message_outbox,
            turn_accepted_outbox,
        })
    }

    /// Atomically accept a DM turn: check idempotency, verify no turn is active on the thread,
    /// insert the user message, claim attachments, and insert a `running` turn record in a single
    /// `IMMEDIATE` transaction.
    pub fn accept_dm_turn(
        &self,
        input: AcceptDmTurnInput<'_>,
    ) -> Result<AcceptDmTurnOutcome, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        self.ensure_event_outbox_table()?;
        self.validate_thread_for_agent(input.agent_id, input.thread_id)?;
        if !self.thread_exists(input.thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{}", input.thread_id),
            });
        }

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        if let Some(key) = input.idempotency_key {
            let existing: Option<DurableTurn> = txn
                .query_row(
                    &format!("SELECT {TURN_COLUMNS} FROM turns WHERE idempotency_key = ?1 LIMIT 1"),
                    [key],
                    map_turn_row,
                )
                .optional()
                .map_err(map_sqlite_error)?;
            if let Some(turn) = existing {
                if turn.request_hash.as_deref() != input.request_hash {
                    return Ok(AcceptDmTurnOutcome::IdempotencyConflict);
                }
                return Ok(AcceptDmTurnOutcome::IdempotentReplay { turn });
            }
        }

        let active: Option<i64> = txn
            .query_row(
                "SELECT 1 FROM turns WHERE thread_id = ?1 AND status IN ('queued', 'running') LIMIT 1",
                [input.thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        if active.is_some() {
            return Ok(AcceptDmTurnOutcome::TurnInProgress);
        }

        let turn_msg_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let user_id = format!("turn-msg-{turn_msg_seq}-0");
        let assistant_message_id = format!("turn-msg-{turn_msg_seq}-1");
        let created_at = now_rfc3339_z();

        let msg_role = if input.is_system_continuation {
            MessageRole::System
        } else {
            MessageRole::User
        };
        let user_message = insert_message_in_txn(
            &txn,
            &user_id,
            input.thread_id,
            msg_role,
            input.user_body,
            &created_at,
            None,
        )?;
        attachments::attach_in_txn(&txn, &user_message.id, input.attachment_ids)?;
        let msg_attachments = list_message_attachments_in_txn(&txn, &user_message.id)?;

        let turn_id = resolve_unique_turn_id_in_txn(&txn, input.turn_id)?;
        txn.execute(
            "INSERT INTO turns (
                id, thread_id, kind, agent_id, user_message_id, user_body, skill_id,
                status, attempt_count, idempotency_key, request_hash, created_at, started_at
            ) VALUES (?1, ?2, 'agent', ?3, ?4, ?5, ?6, 'running', 1, ?7, ?8, ?9, ?9)",
            params![
                turn_id,
                input.thread_id,
                input.agent_id,
                user_message.id,
                input.user_body,
                input.skill_id,
                input.idempotency_key,
                input.request_hash,
                created_at
            ],
        )
        .map_err(map_sqlite_write_error)?;
        let seq = txn.last_insert_rowid();
        let user_message_outbox = if input.is_system_continuation {
            None
        } else {
            Some(Self::insert_outbox_event_in_txn(
                &txn,
                krewos_events::RuntimeEvent::UserMessage(krewos_events::UserMessage {
                    thread_id: input.thread_id.to_string(),
                    message_id: user_message.id.clone(),
                    body: input.user_body.to_string(),
                    created_at: created_at.clone(),
                    attachments: msg_attachments,
                }),
            )?)
        };
        txn.commit().map_err(map_sqlite_write_error)?;

        let turn = DurableTurn {
            seq,
            id: turn_id,
            thread_id: input.thread_id.to_string(),
            kind: ThreadKind::Agent,
            agent_id: Some(input.agent_id.to_string()),
            user_message_id: user_message.id.clone(),
            user_body: input.user_body.to_string(),
            skill_id: input.skill_id.map(str::to_string),
            status: TurnStatus::Running,
            error_code: None,
            assistant_message_id: None,
            assistant_reply: None,
            attempt_count: 1,
            idempotency_key: input.idempotency_key.map(str::to_string),
            request_hash: input.request_hash.map(str::to_string),
            created_at: created_at.clone(),
            started_at: Some(created_at),
            finished_at: None,
        };
        Ok(AcceptDmTurnOutcome::Accepted {
            turn,
            user_message,
            assistant_message_id,
            user_message_outbox,
        })
    }

    /// Claim the oldest `queued` group turn for `thread_id` in FIFO (`seq ASC`) order,
    /// transitioning it to `status = 'running'`. Returns `None` if no queued turn is waiting
    /// or if another turn is already running on `thread_id`.
    pub fn claim_next_queued_group_turn(
        &self,
        thread_id: &str,
    ) -> Result<Option<DurableTurn>, StoreError> {
        self.claim_next_queued_turn_on_thread(thread_id)
    }

    /// Atomically claim the oldest `queued` DM system continuation on `thread_id`
    /// (`queued -> running`) unless another turn is still running there.
    pub fn claim_next_queued_dm_turn(
        &self,
        thread_id: &str,
    ) -> Result<Option<DurableTurn>, StoreError> {
        self.claim_next_queued_turn_on_thread(thread_id)
    }

    /// Durably queue an internal DM system continuation (`[Permissions: ...]` / `[Vault: ...]`):
    /// the `System` message and a `queued` turn commit together, even while the parked turn is
    /// still `running`, so the tool result can never be lost and new operator turns on the
    /// thread return `turn_in_progress` until it runs.
    pub fn enqueue_dm_system_continuation(
        &self,
        turn_id: &str,
        agent_id: &str,
        thread_id: &str,
        body: &str,
    ) -> Result<DurableTurn, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        self.validate_thread_for_agent(agent_id, thread_id)?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let turn_msg_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let message_id = format!("turn-msg-{turn_msg_seq}-0");
        let created_at = now_rfc3339_z();
        let message = insert_message_in_txn(
            &txn,
            &message_id,
            thread_id,
            MessageRole::System,
            body,
            &created_at,
            None,
        )?;
        let turn_id = resolve_unique_turn_id_in_txn(&txn, turn_id)?;
        txn.execute(
            "INSERT INTO turns (
                id, thread_id, kind, agent_id, user_message_id, user_body,
                status, attempt_count, created_at
            ) VALUES (?1, ?2, 'agent', ?3, ?4, ?5, 'queued', 1, ?6)",
            params![turn_id, thread_id, agent_id, message.id, body, created_at],
        )
        .map_err(map_sqlite_write_error)?;
        let seq = txn.last_insert_rowid();
        txn.commit().map_err(map_sqlite_write_error)?;

        Ok(DurableTurn {
            seq,
            id: turn_id,
            thread_id: thread_id.to_string(),
            kind: ThreadKind::Agent,
            agent_id: Some(agent_id.to_string()),
            user_message_id: message.id,
            user_body: body.to_string(),
            skill_id: None,
            status: TurnStatus::Queued,
            error_code: None,
            assistant_message_id: None,
            assistant_reply: None,
            attempt_count: 1,
            idempotency_key: None,
            request_hash: None,
            created_at,
            started_at: None,
            finished_at: None,
        })
    }

    /// List all `queued` DM turns in FIFO (`seq ASC`) order for startup recovery.
    pub fn list_queued_dm_turns(&self) -> Result<Vec<DurableTurn>, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TURN_COLUMNS} FROM turns \
                 WHERE kind = 'agent' AND status = 'queued' \
                 ORDER BY seq ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt.query_map([], map_turn_row).map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Operator Stop: mark every `queued` DM turn on `thread_id` `interrupted`. Their `System`
    /// messages stay in history, so the next turn still sees the tool results.
    pub fn interrupt_queued_dm_turns(&self, thread_id: &str) -> Result<usize, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(0);
        }
        self.fail_closed_if_database_not_writable()?;
        self.conn
            .execute(
                "UPDATE turns SET status = 'interrupted', error_code = ?2, finished_at = ?3 \
                 WHERE thread_id = ?1 AND kind = 'agent' AND status = 'queued'",
                params![
                    thread_id,
                    USER_MESSAGE_TURN_STATUS_INTERRUPTED,
                    now_rfc3339_z()
                ],
            )
            .map_err(map_sqlite_write_error)
    }

    fn claim_next_queued_turn_on_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<DurableTurn>, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        let already_running: Option<i64> = txn
            .query_row(
                "SELECT 1 FROM turns WHERE thread_id = ?1 AND status = 'running' LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        if already_running.is_some() {
            return Ok(None);
        }

        let next: Option<DurableTurn> = txn
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns \
                     WHERE thread_id = ?1 AND status = 'queued' \
                     ORDER BY seq ASC LIMIT 1"
                ),
                [thread_id],
                map_turn_row,
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some(mut turn) = next else {
            return Ok(None);
        };

        let started_at = now_rfc3339_z();
        txn.execute(
            "UPDATE turns SET status = 'running', started_at = ?2 WHERE id = ?1 AND status = 'queued'",
            params![turn.id, started_at],
        )
        .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;

        turn.status = TurnStatus::Running;
        turn.started_at = Some(started_at);
        Ok(Some(turn))
    }

    /// Mark a running turn `completed` and clear any failure marker on its user message row.
    pub fn complete_turn(
        &self,
        turn_id: &str,
        assistant_message_id: Option<&str>,
        assistant_reply: Option<&str>,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        let finished_at = now_rfc3339_z();
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "UPDATE messages SET turn_status = NULL \
             WHERE id = (SELECT user_message_id FROM turns WHERE id = ?1 AND status IN ('queued', 'running')) \
             AND role = 'user'",
            [turn_id],
        )
        .map_err(map_sqlite_write_error)?;
        txn.execute(
            "UPDATE turns SET status = 'completed', error_code = NULL, \
             assistant_message_id = ?2, assistant_reply = ?3, finished_at = ?4 \
             WHERE id = ?1 AND status IN ('queued', 'running')",
            params![turn_id, assistant_message_id, assistant_reply, finished_at],
        )
        .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)
    }

    /// Mark a running turn `failed` with `error_code` and stamp `messages.turn_status` when given.
    pub fn fail_turn(
        &self,
        turn_id: &str,
        error_code: &str,
        mark_user_message: bool,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        let finished_at = now_rfc3339_z();
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        if mark_user_message {
            txn.execute(
                "UPDATE messages SET turn_status = ?2 \
                 WHERE id = (SELECT user_message_id FROM turns WHERE id = ?1 AND status = 'running') \
                 AND role = 'user'",
                params![turn_id, error_code],
            )
            .map_err(map_sqlite_write_error)?;
        }
        txn.execute(
            "UPDATE turns SET status = 'failed', error_code = ?2, finished_at = ?3 \
             WHERE id = ?1 AND status = 'running'",
            params![turn_id, error_code, finished_at],
        )
        .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)
    }

    /// Startup recovery: transition every `running` turn to `interrupted` and stamp its user
    /// message with `turn_status = 'interrupted'`. Queued turns remain `queued` for FIFO drain.
    pub fn recover_interrupted_turns(&self) -> Result<usize, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(0);
        }
        self.fail_closed_if_database_not_writable()?;
        let finished_at = now_rfc3339_z();
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "UPDATE messages SET turn_status = ?1 \
             WHERE id IN (SELECT user_message_id FROM turns WHERE status = 'running') \
             AND role = 'user'",
            [USER_MESSAGE_TURN_STATUS_INTERRUPTED],
        )
        .map_err(map_sqlite_write_error)?;
        let count = txn
            .execute(
                "UPDATE turns SET status = 'interrupted', error_code = ?1, finished_at = ?2 \
                 WHERE status = 'running'",
                params![USER_MESSAGE_TURN_STATUS_INTERRUPTED, finished_at],
            )
            .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(count)
    }

    /// List all `queued` group turns in FIFO (`seq ASC`) order for startup recovery.
    pub fn list_queued_group_turns(&self) -> Result<Vec<DurableTurn>, StoreError> {
        if !self.table_exists("turns")? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TURN_COLUMNS} FROM turns \
                 WHERE kind = 'group' AND status = 'queued' \
                 ORDER BY seq ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt.query_map([], map_turn_row).map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Attachment ids already claimed by `message_id`, in position order.
    pub fn attachment_ids_for_message(&self, message_id: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .list_attachments_for_message(message_id)?
            .into_iter()
            .map(|a| a.id)
            .collect())
    }

    /// Atomically validate and transition a failed or interrupted turn for explicit retry.
    pub fn prepare_retry_turn(
        &self,
        id_or_user_message_id: &str,
    ) -> Result<RetryTurnOutcome, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_turns_table()?;
        self.ensure_event_outbox_table()?;

        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;

        let existing: Option<DurableTurn> = txn
            .query_row(
                &format!(
                    "SELECT {TURN_COLUMNS} FROM turns \
                     WHERE id = ?1 OR user_message_id = ?1 \
                     ORDER BY seq DESC LIMIT 1"
                ),
                [id_or_user_message_id],
                map_turn_row,
            )
            .optional()
            .map_err(map_sqlite_error)?;

        let mut turn = match existing {
            Some(t) => t,
            None => {
                // Adopt an orphan user message with turn_status if present (e.g. deferred seam).
                let orphan: Option<(String, String, String, String, Option<String>)> = txn
                    .query_row(
                        "SELECT id, thread_id, body, created_at, turn_status FROM messages \
                         WHERE id = ?1 AND role = 'user'",
                        [id_or_user_message_id],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(map_sqlite_error)?;
                let Some((msg_id, thread_id, body, created_at, turn_status)) = orphan else {
                    return Ok(RetryTurnOutcome::NotFound);
                };
                let (kind_str, agent_id): (String, Option<String>) = txn
                    .query_row(
                        "SELECT kind, agent_id FROM threads WHERE id = ?1",
                        [&thread_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(map_sqlite_error)?;
                let kind = ThreadKind::from_db(&kind_str)?;
                let status = match turn_status.as_deref() {
                    Some(USER_MESSAGE_TURN_STATUS_INTERRUPTED) => TurnStatus::Interrupted,
                    Some(code) if code.starts_with("upstream_") => TurnStatus::Failed,
                    _ => return Ok(RetryTurnOutcome::NotRetryable),
                };
                let turn_id = next_id("turn");
                txn.execute(
                    "INSERT INTO turns (
                        id, thread_id, kind, agent_id, user_message_id, user_body,
                        status, error_code, attempt_count, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9)",
                    params![
                        turn_id,
                        thread_id,
                        kind.as_str(),
                        agent_id,
                        msg_id,
                        body,
                        status.as_str(),
                        turn_status,
                        created_at
                    ],
                )
                .map_err(map_sqlite_write_error)?;
                let seq = txn.last_insert_rowid();
                DurableTurn {
                    seq,
                    id: turn_id,
                    thread_id,
                    kind,
                    agent_id,
                    user_message_id: msg_id,
                    user_body: body,
                    skill_id: None,
                    status,
                    error_code: turn_status,
                    assistant_message_id: None,
                    assistant_reply: None,
                    attempt_count: 1,
                    idempotency_key: None,
                    request_hash: None,
                    created_at,
                    started_at: None,
                    finished_at: None,
                }
            }
        };

        if !is_retryable_status(turn.status, turn.error_code.as_deref()) {
            return Ok(RetryTurnOutcome::NotRetryable);
        }

        match turn.kind {
            ThreadKind::Agent => {
                let active: Option<i64> = txn
                    .query_row(
                        "SELECT 1 FROM turns WHERE thread_id = ?1 AND status IN ('queued', 'running') LIMIT 1",
                        [&turn.thread_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(map_sqlite_error)?;
                if active.is_some() {
                    return Ok(RetryTurnOutcome::TurnInProgress);
                }
                let started_at = now_rfc3339_z();
                txn.execute(
                    "UPDATE messages SET turn_status = NULL WHERE id = ?1 AND thread_id = ?2",
                    params![turn.user_message_id, turn.thread_id],
                )
                .map_err(map_sqlite_write_error)?;
                txn.execute(
                    "UPDATE turns SET status = 'running', error_code = NULL, \
                     attempt_count = attempt_count + 1, started_at = ?2, finished_at = NULL \
                     WHERE id = ?1",
                    params![turn.id, started_at],
                )
                .map_err(map_sqlite_write_error)?;
                txn.commit().map_err(map_sqlite_write_error)?;

                turn.status = TurnStatus::Running;
                turn.error_code = None;
                turn.attempt_count += 1;
                turn.started_at = Some(started_at);
                turn.finished_at = None;
                let attachment_ids = self.attachment_ids_for_message(&turn.user_message_id)?;
                let assistant_message_id =
                    Self::dm_assistant_message_id_for_user(&turn.user_message_id)
                        .unwrap_or_else(Self::allocate_message_id);
                Ok(RetryTurnOutcome::ReadyDm {
                    turn,
                    assistant_message_id,
                    attachment_ids,
                })
            }
            ThreadKind::Group => {
                txn.execute(
                    "UPDATE messages SET turn_status = NULL WHERE id = ?1 AND thread_id = ?2",
                    params![turn.user_message_id, turn.thread_id],
                )
                .map_err(map_sqlite_write_error)?;
                txn.execute(
                    "UPDATE turns SET status = 'queued', error_code = NULL, \
                     attempt_count = attempt_count + 1, started_at = NULL, finished_at = NULL \
                     WHERE id = ?1",
                    params![turn.id],
                )
                .map_err(map_sqlite_write_error)?;
                let count: i64 = txn
                    .query_row(
                        "SELECT COUNT(*) FROM turns WHERE thread_id = ?1 AND status = 'queued' AND seq < ?2",
                        params![turn.thread_id, turn.seq],
                        |row| row.get(0),
                    )
                    .map_err(map_sqlite_error)?;
                let queue_position = count.max(0) as u32;
                let user_message_created_at: String = txn
                    .query_row(
                        "SELECT created_at FROM messages WHERE id = ?1",
                        [&turn.user_message_id],
                        |row| row.get(0),
                    )
                    .unwrap_or_else(|_| turn.created_at.clone());
                let turn_accepted_outbox = Self::insert_outbox_event_in_txn(
                    &txn,
                    krewos_events::RuntimeEvent::TurnAccepted(krewos_events::TurnAccepted {
                        thread_id: turn.thread_id.clone(),
                        turn_id: turn.id.clone(),
                        queue_position,
                    }),
                )?;
                txn.commit().map_err(map_sqlite_write_error)?;

                turn.status = TurnStatus::Queued;
                turn.error_code = None;
                turn.attempt_count += 1;
                turn.started_at = None;
                turn.finished_at = None;
                let attachment_ids = self.attachment_ids_for_message(&turn.user_message_id)?;
                Ok(RetryTurnOutcome::QueuedGroup {
                    turn,
                    user_message_created_at,
                    attachment_ids,
                    queue_position,
                    turn_accepted_outbox,
                })
            }
        }
    }
}
