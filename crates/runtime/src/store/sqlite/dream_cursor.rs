//! Dream message cursors: per (agent, thread, lane) `rowid` of the last row a dream consumed.
//!
//! Message ids are not ordered and group canal `created_at` slots are allocated when a wake
//! starts, so neither is a safe cursor. `rowid` only grows within a thread (rows are never
//! deleted one by one; deleting a thread cascades its cursors).

use rusqlite::{Connection, params};

use super::{MessageRole, SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error};
use crate::ids::{AgentId, ThreadId};
use crate::memory_ledger::{CursorAdvance, DreamLane};

/// Created once; on an existing database every lane starts at its current end (no backlog).
const DREAM_CURSOR_DDL: &str = "
CREATE TABLE agent_dream_message_cursor (
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
    lane TEXT NOT NULL CHECK (lane IN ('thread', 'peer')),
    last_rowid INTEGER NOT NULL,
    PRIMARY KEY (agent_id, thread_id, lane)
);

INSERT OR IGNORE INTO agent_dream_message_cursor (agent_id, thread_id, lane, last_rowid)
SELECT t.agent_id, t.id, 'thread',
       COALESCE((SELECT MAX(m.rowid) FROM messages m WHERE m.thread_id = t.id), 0)
FROM threads t
WHERE t.kind = 'agent' AND t.agent_id IS NOT NULL;

INSERT OR IGNORE INTO agent_dream_message_cursor (agent_id, thread_id, lane, last_rowid)
SELECT tm.agent_id, tm.thread_id, 'thread',
       COALESCE((SELECT MAX(m.rowid) FROM messages m WHERE m.thread_id = tm.thread_id), 0)
FROM thread_members tm;

INSERT OR IGNORE INTO agent_dream_message_cursor (agent_id, thread_id, lane, last_rowid)
SELECT tm.agent_id, tm.thread_id, 'peer',
       COALESCE((SELECT MAX(p.rowid) FROM agent_peer_inbox p
                 WHERE p.group_thread_id = tm.thread_id AND p.to_agent_id = tm.agent_id), 0)
FROM thread_members tm;
";

/// One transcript row after a dream cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamThreadRow {
    pub rowid: i64,
    pub role: MessageRole,
    /// Speaking agent of an assistant row (`None` for user rows).
    pub agent_id: Option<String>,
    pub body: String,
}

/// One private peer message received by the dreaming agent after its cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamPeerRow {
    pub rowid: i64,
    pub from_agent_id: String,
    pub body: String,
}

fn role_from_db(value: &str) -> Option<MessageRole> {
    match value {
        "user" => Some(MessageRole::User),
        "assistant" => Some(MessageRole::Assistant),
        "system" => Some(MessageRole::System),
        _ => None,
    }
}

/// Move a cursor forward inside the caller's transaction (never backwards).
pub(super) fn advance_dream_cursor(
    conn: &Connection,
    agent: &AgentId,
    cursor: &CursorAdvance,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO agent_dream_message_cursor (agent_id, thread_id, lane, last_rowid)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(agent_id, thread_id, lane)
         DO UPDATE SET last_rowid = MAX(last_rowid, excluded.last_rowid)",
        params![
            agent.as_str(),
            cursor.thread_id.as_str(),
            cursor.lane.as_str(),
            cursor.last_rowid
        ],
    )
    .map_err(map_sqlite_write_error)?;
    Ok(())
}

impl SqliteStore {
    pub(super) fn migrate_agent_dream_message_cursor(&self) -> Result<(), StoreError> {
        if self.table_exists("agent_dream_message_cursor")? {
            return Ok(());
        }
        self.conn
            .execute_batch(DREAM_CURSOR_DDL)
            .map_err(map_sqlite_error)
    }

    /// Last consumed `rowid` of a lane (0 = nothing consumed yet).
    pub fn dream_message_cursor(
        &self,
        agent: &AgentId,
        thread_id: &ThreadId,
        lane: DreamLane,
    ) -> Result<i64, StoreError> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(last_rowid), 0) FROM agent_dream_message_cursor
                 WHERE agent_id = ?1 AND thread_id = ?2 AND lane = ?3",
                params![agent.as_str(), thread_id.as_str(), lane.as_str()],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)
    }

    /// Lanes an agent can learn from: its 1:1 thread, and for each group it belongs to the canal
    /// transcript plus its private peer inbox. Ordered by thread id, thread lane first.
    pub fn dream_lanes_for_agent(
        &self,
        agent: &AgentId,
    ) -> Result<Vec<(ThreadId, DreamLane)>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, 'thread' FROM threads WHERE kind = 'agent' AND agent_id = ?1
                 UNION
                 SELECT thread_id, 'thread' FROM thread_members WHERE agent_id = ?1
                 UNION
                 SELECT thread_id, 'peer' FROM thread_members WHERE agent_id = ?1
                 ORDER BY 1, 2 DESC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([agent.as_str()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        Ok(rows
            .into_iter()
            .filter_map(|(thread_id, lane)| {
                Some((ThreadId::parse(&thread_id)?, DreamLane::from_db(&lane)?))
            })
            .collect())
    }

    /// Transcript rows of `thread_id` after `after_rowid`, in insertion order (system rows skipped).
    pub fn list_thread_rows_after(
        &self,
        thread_id: &ThreadId,
        after_rowid: i64,
        limit: usize,
    ) -> Result<Vec<DreamThreadRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT rowid, role, agent_id, body FROM messages
                 WHERE thread_id = ?1 AND rowid > ?2 AND role IN ('user', 'assistant')
                 ORDER BY rowid LIMIT ?3",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(
                params![thread_id.as_str(), after_rowid, limit as i64],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        Ok(rows
            .into_iter()
            .filter_map(|(rowid, role, agent_id, body)| {
                Some(DreamThreadRow {
                    rowid,
                    role: role_from_db(&role)?,
                    agent_id,
                    body,
                })
            })
            .collect())
    }

    /// Private peer messages received by `to_agent` on `group_thread_id` after `after_rowid`.
    pub fn list_peer_rows_after(
        &self,
        group_thread_id: &ThreadId,
        to_agent: &AgentId,
        after_rowid: i64,
        limit: usize,
    ) -> Result<Vec<DreamPeerRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT rowid, from_agent_id, body FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND to_agent_id = ?2 AND rowid > ?3
                 ORDER BY rowid LIMIT ?4",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(
                params![
                    group_thread_id.as_str(),
                    to_agent.as_str(),
                    after_rowid,
                    limit as i64
                ],
                |row| {
                    Ok(DreamPeerRow {
                        rowid: row.get(0)?,
                        from_agent_id: row.get(1)?,
                        body: row.get(2)?,
                    })
                },
            )
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        Ok(rows)
    }

    /// `true` when any lane of `agent` has rows after its cursor (cron safety net).
    pub fn agent_has_unread_dream_rows(&self, agent: &AgentId) -> Result<bool, StoreError> {
        for (thread_id, lane) in self.dream_lanes_for_agent(agent)? {
            let after = self.dream_message_cursor(agent, &thread_id, lane)?;
            let unread = match lane {
                DreamLane::Thread => !self
                    .list_thread_rows_after(&thread_id, after, 1)?
                    .is_empty(),
                DreamLane::Peer => !self
                    .list_peer_rows_after(&thread_id, agent, after, 1)?
                    .is_empty(),
            };
            if unread {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
