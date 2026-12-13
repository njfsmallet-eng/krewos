//! Peer PM (`agent_peer_inbox` and `agent_peer_compaction` tables) persistence.

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    MAX_TRANSCRIPT_PAGE_LIMIT, SqliteStore, StoreError, ThreadKind, map_sqlite_error,
    map_sqlite_write_error, next_id, now_rfc3339_z,
};

/// Upper bound on whispers loaded for one UI bootstrap / stream slice in a circle.
pub const MAX_BOOTSTRAP_WHISPERS: usize = 100;

/// One row in `agent_peer_inbox` (recipient-scoped compile lane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInboxRow {
    pub id: String,
    pub from_agent_id: String,
    pub body: String,
    pub created_at: String,
    /// Already rendered as New in a recipient compile (shown as Seen afterwards).
    pub delivered: bool,
}

/// One private peer PM between canal members (wire shape of `GET /api/threads/{id}/whispers`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Whisper {
    pub id: String,
    pub from_agent_id: String,
    pub to_agent_id: String,
    pub body: String,
    pub created_at: String,
}

/// Persisted peer inbox compaction for `(group_thread_id, to_agent_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PeerInboxCompactionState {
    pub summary: String,
    pub summary_through_peer_id: Option<String>,
}

/// One bounded page of group canal whispers in chronological (`created_at ASC, id ASC`) order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperPage {
    pub whispers: Vec<Whisper>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

fn map_whisper_row(row: &rusqlite::Row<'_>) -> Result<Whisper, rusqlite::Error> {
    Ok(Whisper {
        id: row.get(0)?,
        from_agent_id: row.get(1)?,
        to_agent_id: row.get(2)?,
        body: row.get(3)?,
        created_at: row.get(4)?,
    })
}

fn map_peer_inbox_row(row: &rusqlite::Row<'_>) -> Result<PeerInboxRow, rusqlite::Error> {
    let delivered_raw: i64 = row.get(4)?;
    Ok(PeerInboxRow {
        id: row.get(0)?,
        from_agent_id: row.get(1)?,
        body: row.get(2)?,
        created_at: row.get(3)?,
        delivered: delivered_raw != 0,
    })
}

impl SqliteStore {
    /// Insert one hors-canal peer PM row for a group thread.
    pub fn insert_agent_peer_message(
        &self,
        group_thread_id: &str,
        from_agent_id: &str,
        to_agent_id: &str,
        body: &str,
        priority_wake: bool,
    ) -> Result<String, StoreError> {
        self.insert_agent_peer_message_at(
            group_thread_id,
            from_agent_id,
            to_agent_id,
            body,
            priority_wake,
            None,
        )
    }

    /// Like [`Self::insert_agent_peer_message`], stamped `created_at` when given (a group turn's
    /// canal clock, so the whisper sorts between the canal lines of its wake) instead of now.
    pub fn insert_agent_peer_message_at(
        &self,
        group_thread_id: &str,
        from_agent_id: &str,
        to_agent_id: &str,
        body: &str,
        priority_wake: bool,
        created_at: Option<&str>,
    ) -> Result<String, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(StoreError::BadRequest {
                detail: "peer message must not be empty".into(),
            });
        }
        let thread = self.get_thread(group_thread_id)?;
        if thread.kind != ThreadKind::Group {
            return Err(StoreError::BadRequest {
                detail: "peer PM requires a group thread".into(),
            });
        }
        let id = next_id("peer");
        let created_at = created_at.map_or_else(now_rfc3339_z, str::to_string);
        let wake = if priority_wake { 1 } else { 0 };
        self.conn
            .execute(
                "INSERT INTO agent_peer_inbox (id, group_thread_id, from_agent_id, to_agent_id, body, priority_wake, delivered, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                params![
                    id,
                    group_thread_id,
                    from_agent_id,
                    to_agent_id,
                    trimmed,
                    wake,
                    created_at
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(id)
    }

    /// All peer inbox rows for one recipient on a group thread (compile lane; read-only).
    pub fn list_peer_inbox_for_recipient(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
    ) -> Result<Vec<PeerInboxRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, from_agent_id, body, created_at, delivered FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND to_agent_id = ?2
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![group_thread_id, to_agent_id], map_peer_inbox_row)
            .map_err(map_sqlite_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)?;
        Ok(rows)
    }

    /// Bounded peer inbox rows for `(group_thread_id, to_agent_id)` starting at `watermark_peer_id`
    /// (inclusive, so callers that split after the watermark see it at index 0), capped to the most
    /// recent `limit` rows when the tail exceeds `limit`.
    pub fn list_peer_inbox_for_recipient_from_watermark(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
        watermark_peer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PeerInboxRow>, StoreError> {
        let cap = limit.max(1) as i64;
        let watermark_row = match watermark_peer_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(wm_id) => self
                .conn
                .query_row(
                    "SELECT id, from_agent_id, body, created_at, delivered FROM agent_peer_inbox
                     WHERE group_thread_id = ?1 AND to_agent_id = ?2 AND id = ?3",
                    params![group_thread_id, to_agent_id, wm_id],
                    map_peer_inbox_row,
                )
                .optional()
                .map_err(map_sqlite_error)?,
            None => None,
        };
        let mut rows: Vec<PeerInboxRow> = if let Some(ref wm) = watermark_row {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, from_agent_id, body, created_at, delivered FROM agent_peer_inbox
                     WHERE group_thread_id = ?1 AND to_agent_id = ?2
                       AND (created_at > ?3 OR (created_at = ?3 AND id >= ?4))
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?5",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![group_thread_id, to_agent_id, wm.created_at, wm.id, cap],
                    map_peer_inbox_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, from_agent_id, body, created_at, delivered FROM agent_peer_inbox
                     WHERE group_thread_id = ?1 AND to_agent_id = ?2
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?3",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![group_thread_id, to_agent_id, cap],
                    map_peer_inbox_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };
        rows.reverse();
        if let Some(wm) = watermark_row
            && rows.first().map(|r| r.id.as_str()) != Some(wm.id.as_str())
        {
            rows.insert(0, wm);
        }
        Ok(rows)
    }

    /// Peer PMs `from_agent_id` sent on a group canal at or after `since` (store timestamp),
    /// oldest first — what the sender already said privately during the current user turn.
    pub fn list_whispers_sent_since(
        &self,
        group_thread_id: &str,
        from_agent_id: &str,
        since: &str,
    ) -> Result<Vec<Whisper>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND from_agent_id = ?2 AND created_at >= ?3
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(
                params![group_thread_id, from_agent_id, since],
                map_whisper_row,
            )
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Every peer PM (whisper) of a group canal, oldest first — the constellation filaments.
    /// A DM thread has no peer inbox and yields `[]`; an unknown thread is `NotFound`.
    pub fn list_whispers_for_group_thread(
        &self,
        group_thread_id: &str,
    ) -> Result<Vec<Whisper>, StoreError> {
        let _ = self.get_thread(group_thread_id)?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                 WHERE group_thread_id = ?1
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([group_thread_id], map_whisper_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Cursor-paginated peer PMs (whispers) of a group canal, returned oldest first (`ASC`).
    pub fn list_whispers_for_group_thread_page(
        &self,
        group_thread_id: &str,
        before_id: Option<&str>,
        limit: usize,
    ) -> Result<WhisperPage, StoreError> {
        let _ = self.get_thread(group_thread_id)?;
        if limit == 0 || limit > MAX_TRANSCRIPT_PAGE_LIMIT {
            return Err(StoreError::BadRequest {
                detail: "invalid_limit".into(),
            });
        }
        let fetch_limit = (limit + 1) as i64;
        let mut rows: Vec<Whisper> = if let Some(raw_cursor) = before_id {
            let cursor_id = raw_cursor.trim();
            if cursor_id.is_empty() {
                return Err(StoreError::BadRequest {
                    detail: "invalid_cursor".into(),
                });
            }
            let Some(cursor_created_at): Option<String> = self
                .conn
                .query_row(
                    "SELECT created_at FROM agent_peer_inbox WHERE group_thread_id = ?1 AND id = ?2",
                    params![group_thread_id, cursor_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_error)?
            else {
                return Err(StoreError::BadRequest {
                    detail: "invalid_cursor".into(),
                });
            };
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                     WHERE group_thread_id = ?1
                       AND (created_at < ?2 OR (created_at = ?2 AND id < ?3))
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?4",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![group_thread_id, cursor_created_at, cursor_id, fetch_limit],
                    map_whisper_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                     WHERE group_thread_id = ?1
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?2",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(params![group_thread_id, fetch_limit], map_whisper_row)
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        rows.reverse();
        let next_cursor = if has_more {
            rows.first().map(|w| w.id.clone())
        } else {
            None
        };
        Ok(WhisperPage {
            whispers: rows,
            has_more,
            next_cursor,
        })
    }

    /// Whispers in `[since_created_at ..= until_created_at]` for one circle bootstrap page,
    /// capped to the most recent `limit` rows in that window and returned oldest first (`ASC`).
    pub fn list_whispers_for_group_thread_window(
        &self,
        group_thread_id: &str,
        since_created_at: Option<&str>,
        until_created_at: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Whisper>, StoreError> {
        let _ = self.get_thread(group_thread_id)?;
        let cap = limit.max(1) as i64;
        let mut rows: Vec<Whisper> = match (since_created_at, until_created_at) {
            (Some(since), Some(until)) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                         WHERE group_thread_id = ?1 AND created_at >= ?2 AND created_at <= ?3
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?4",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(params![group_thread_id, since, until, cap], map_whisper_row)
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            }
            (Some(since), None) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                         WHERE group_thread_id = ?1 AND created_at >= ?2
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?3",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(params![group_thread_id, since, cap], map_whisper_row)
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            }
            (None, Some(until)) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                         WHERE group_thread_id = ?1 AND created_at <= ?2
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?3",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(params![group_thread_id, until, cap], map_whisper_row)
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            }
            (None, None) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, from_agent_id, to_agent_id, body, created_at FROM agent_peer_inbox
                         WHERE group_thread_id = ?1
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?2",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(params![group_thread_id, cap], map_whisper_row)
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            }
        };
        rows.reverse();
        Ok(rows)
    }

    pub fn get_peer_inbox_compaction(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
    ) -> Result<PeerInboxCompactionState, StoreError> {
        let compaction_row = self
            .conn
            .query_row(
                "SELECT summary, summary_through_peer_id FROM agent_peer_compaction
                 WHERE group_thread_id = ?1 AND to_agent_id = ?2",
                params![group_thread_id, to_agent_id],
                |row| {
                    Ok(PeerInboxCompactionState {
                        summary: row.get(0)?,
                        summary_through_peer_id: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(compaction_row.unwrap_or_default())
    }

    /// Persist peer inbox summary and inclusive watermark peer id.
    pub fn update_peer_inbox_compaction(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
        summary: &str,
        summary_through_peer_id: &str,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.thread_exists(group_thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{group_thread_id}"),
            });
        }
        self.conn
            .execute(
                "INSERT INTO agent_peer_compaction (group_thread_id, to_agent_id, summary, summary_through_peer_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(group_thread_id, to_agent_id) DO UPDATE SET
                   summary = excluded.summary,
                   summary_through_peer_id = excluded.summary_through_peer_id",
                params![group_thread_id, to_agent_id, summary, summary_through_peer_id],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }

    /// Mark exactly the peer rows a recipient compile rendered as New (they render as Seen next).
    pub fn mark_peer_inbox_rows_delivered(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
        row_ids: &[String],
    ) -> Result<(), StoreError> {
        if row_ids.is_empty() {
            return Ok(());
        }
        self.fail_closed_if_database_not_writable()?;
        let txn = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        {
            let mut stmt = txn
                .prepare(
                    "UPDATE agent_peer_inbox SET delivered = 1
                     WHERE group_thread_id = ?1 AND to_agent_id = ?2 AND id = ?3",
                )
                .map_err(map_sqlite_error)?;
            for row_id in row_ids {
                stmt.execute(params![group_thread_id, to_agent_id, row_id])
                    .map_err(map_sqlite_write_error)?;
            }
        }
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(())
    }

    /// Count undelivered peer rows (contract tests).
    pub fn count_undelivered_peer_messages(
        &self,
        group_thread_id: &str,
        to_agent_id: &str,
    ) -> Result<usize, StoreError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND to_agent_id = ?2 AND delivered = 0",
                params![group_thread_id, to_agent_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(count as usize)
    }

    /// Total peer inbox rows for a group thread (contract tests).
    pub fn count_peer_inbox_for_group_thread(
        &self,
        group_thread_id: &str,
    ) -> Result<usize, StoreError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM agent_peer_inbox WHERE group_thread_id = ?1",
                [group_thread_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        Ok(count as usize)
    }

    /// Distinct `(from, to)` priority peer pairs awaiting orchestration wake (oldest first).
    pub fn list_pending_priority_peer_wakes(
        &self,
        group_thread_id: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT from_agent_id, to_agent_id FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND priority_wake = 1 AND delivered = 0
                 GROUP BY from_agent_id, to_agent_id
                 ORDER BY MIN(created_at) ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([group_thread_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Distinct wake targets after a priority `send_to_agent` from `from_agent_id`.
    pub fn list_priority_wake_targets_from_sender(
        &self,
        group_thread_id: &str,
        from_agent_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DISTINCT to_agent_id FROM agent_peer_inbox
                 WHERE group_thread_id = ?1 AND from_agent_id = ?2
                   AND priority_wake = 1 AND delivered = 0
                 ORDER BY to_agent_id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map(params![group_thread_id, from_agent_id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }
}
