//! Transactional event outbox (`event_outbox`): durable domain events committed atomically
//! with their SQLite state mutations and replayed by cursor on SSE reconnect.

use krewos_events::RuntimeEvent;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};

/// Bounded retention cap for `event_outbox` rows.
pub const OUTBOX_MAX_ROWS: u64 = 10_000;

const EVENT_OUTBOX_DDL: &str = "
CREATE TABLE IF NOT EXISTS event_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    thread_id TEXT,
    agent_id TEXT,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_event_outbox_thread_seq ON event_outbox (thread_id, seq);
";

/// One committed row in `event_outbox`.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxEvent {
    pub seq: u64,
    pub event: RuntimeEvent,
}

/// Replay result when a client connects with a cursor (`?after=<cursor>` or `Last-Event-ID`).
#[derive(Debug, Clone, PartialEq)]
pub enum OutboxReplay {
    Events {
        events: Vec<OutboxEvent>,
        latest_cursor: u64,
    },
    CursorAhead {
        latest_cursor: u64,
    },
    CursorExpired {
        skipped: u64,
        latest_cursor: u64,
    },
}

impl SqliteStore {
    pub(crate) fn migrate_event_outbox(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(EVENT_OUTBOX_DDL)
            .map_err(map_sqlite_write_error)
    }

    pub(crate) fn ensure_event_outbox_table(&self) -> Result<(), StoreError> {
        if self.table_exists("event_outbox")? {
            return Ok(());
        }
        self.migrate_event_outbox()
    }

    /// Insert one durable event into `event_outbox` inside an existing SQLite transaction and
    /// enforce the bounded retention window ([`OUTBOX_MAX_ROWS`]).
    pub(crate) fn insert_outbox_event_in_txn(
        txn: &Transaction<'_>,
        event: RuntimeEvent,
    ) -> Result<OutboxEvent, StoreError> {
        let (event_type, thread_id, agent_id) = event.outbox_metadata();
        let payload_json = serde_json::to_string(&event).map_err(|err| StoreError::Internal {
            detail: format!("serialize outbox event: {err}"),
        })?;
        let created_at = now_rfc3339_z();
        txn.execute(
            "INSERT INTO event_outbox (event_type, thread_id, agent_id, payload_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![event_type, thread_id, agent_id, payload_json, created_at],
        )
        .map_err(map_sqlite_write_error)?;
        let seq = txn.last_insert_rowid().max(1) as u64;
        if seq > OUTBOX_MAX_ROWS {
            let cutoff = (seq - OUTBOX_MAX_ROWS) as i64;
            txn.execute("DELETE FROM event_outbox WHERE seq <= ?1", [cutoff])
                .map_err(map_sqlite_write_error)?;
        }
        Ok(OutboxEvent { seq, event })
    }

    /// Persist a standalone durable event in `event_outbox`.
    pub fn record_outbox_event(&self, event: RuntimeEvent) -> Result<OutboxEvent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let outbox = Self::insert_outbox_event_in_txn(&txn, event)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(outbox)
    }

    /// Highest sequence number ever committed to `event_outbox` (`0` when no event was committed).
    pub fn latest_outbox_seq(&self) -> Result<u64, StoreError> {
        if !self.table_exists("event_outbox")? {
            return Ok(0);
        }
        let max_row: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM event_outbox",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        let seq_table: i64 = if self.table_exists("sqlite_sequence")? {
            self.conn
                .query_row(
                    "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'event_outbox'), 0)",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0)
        } else {
            0
        };
        Ok(max_row.max(seq_table).max(0) as u64)
    }

    /// List committed outbox events with `seq > after_seq` in `seq ASC` order.
    pub fn list_outbox_events_after(&self, after_seq: u64) -> Result<Vec<OutboxEvent>, StoreError> {
        if !self.table_exists("event_outbox")? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare("SELECT seq, payload_json FROM event_outbox WHERE seq > ?1 ORDER BY seq ASC")
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([after_seq as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        let mut events = Vec::new();
        for row in rows {
            let (seq, payload_json) = row.map_err(map_sqlite_error)?;
            let event =
                RuntimeEvent::from_json_str(&payload_json).map_err(|err| StoreError::Internal {
                    detail: format!("deserialize outbox event seq={seq}: {err}"),
                })?;
            events.push(OutboxEvent {
                seq: seq.max(1) as u64,
                event,
            });
        }
        Ok(events)
    }

    /// Evaluate a client cursor against the outbox retention window and return either the missed
    /// events in `seq ASC` order or the resync reason (`CursorAhead` / `CursorExpired`).
    pub fn outbox_replay_since(&self, cursor: u64) -> Result<OutboxReplay, StoreError> {
        let latest_cursor = self.latest_outbox_seq()?;
        if cursor > latest_cursor {
            return Ok(OutboxReplay::CursorAhead { latest_cursor });
        }
        if cursor == latest_cursor {
            return Ok(OutboxReplay::Events {
                events: Vec::new(),
                latest_cursor,
            });
        }
        let min_seq: Option<i64> = self
            .conn
            .query_row("SELECT MIN(seq) FROM event_outbox", [], |row| row.get(0))
            .optional()
            .map_err(map_sqlite_error)?
            .flatten();
        let Some(min_seq) = min_seq.map(|v| v.max(1) as u64) else {
            return Ok(OutboxReplay::CursorExpired {
                skipped: latest_cursor - cursor,
                latest_cursor,
            });
        };
        if cursor + 1 < min_seq {
            return Ok(OutboxReplay::CursorExpired {
                skipped: (min_seq - 1) - cursor,
                latest_cursor,
            });
        }
        let events = self.list_outbox_events_after(cursor)?;
        Ok(OutboxReplay::Events {
            events,
            latest_cursor,
        })
    }

    /// Prune outbox rows with `seq < min_seq_to_keep`.
    pub fn prune_outbox_before_seq(&self, min_seq_to_keep: u64) -> Result<usize, StoreError> {
        if !self.table_exists("event_outbox")? {
            return Ok(0);
        }
        self.fail_closed_if_database_not_writable()?;
        self.conn
            .execute(
                "DELETE FROM event_outbox WHERE seq < ?1",
                [min_seq_to_keep as i64],
            )
            .map_err(map_sqlite_write_error)
    }
}
