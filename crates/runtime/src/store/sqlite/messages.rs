//! Message transcript persistence (`messages` table).

use std::sync::atomic::Ordering;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    NEXT_ID, OutboxEvent, SqliteStore, StoreError, Thread, ThreadKind, attachments,
    created_at_strictly_after, map_sqlite_error, map_sqlite_write_error, next_id, now_rfc3339_z,
    store_instant_key,
};

/// Default page size for UI bootstrap and paginated transcript HTTP endpoints.
pub const DEFAULT_TRANSCRIPT_PAGE_LIMIT: usize = 50;

/// Maximum page size accepted by paginated transcript and whisper HTTP endpoints.
pub const MAX_TRANSCRIPT_PAGE_LIMIT: usize = 200;

/// Upper bound on post-watermark rows loaded for LLM compilation and compaction planning.
pub const MAX_LLM_CONTEXT_MESSAGES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

impl MessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }
}

/// Persisted on user rows when a turn ends without a stored assistant reply.
pub const USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED: &str = "upstream_failed";
pub const USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED: &str = "upstream_unauthorized";
pub const USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED: &str = "upstream_rate_limited";
pub const USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE: &str = "upstream_unreachable";
pub const USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES: &str = "upstream_rejected_images";
pub const USER_MESSAGE_TURN_STATUS_MISSING_BYOK: &str = "missing_byok";
pub const USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND: &str = "skill_not_found";
pub const USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND: &str = "agent_not_found";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Message {
    pub id: String,
    pub thread_id: String,
    pub role: MessageRole,
    pub body: String,
    pub created_at: String,
    /// Assistant attribution (`agent_id` of the speaking member); omitted for user rows.
    pub agent_id: Option<String>,
    /// Ingress outcome marker for user rows (e.g. upstream failure with no assistant line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_status: Option<String>,
}

/// One bounded page of thread messages in chronological (`created_at ASC, id ASC`) order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

pub(super) fn map_message_row(row: &rusqlite::Row<'_>) -> Result<Message, rusqlite::Error> {
    let role_str: String = row.get(2)?;
    let role = match role_str.as_str() {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        "system" => MessageRole::System,
        other => {
            return Err(rusqlite::Error::InvalidColumnType(
                2,
                format!("invalid message role: {other}"),
                rusqlite::types::Type::Text,
            ));
        }
    };
    Ok(Message {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        role,
        body: row.get(3)?,
        created_at: row.get(4)?,
        agent_id: row.get(5)?,
        turn_status: row.get(6)?,
    })
}

fn append_user_turn_message_in_txn(
    txn: &Transaction<'_>,
    thread_id: &str,
    user_body: &str,
) -> Result<Message, StoreError> {
    let turn_msg_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let user_id = format!("turn-msg-{turn_msg_seq}-0");
    let user_created = now_rfc3339_z();
    insert_message_in_txn(
        txn,
        &user_id,
        thread_id,
        MessageRole::User,
        user_body,
        &user_created,
        None,
    )
}

fn append_turn_messages_in_txn(
    txn: &Transaction<'_>,
    thread_id: &str,
    user_body: &str,
    assistant_body: &str,
    assistant_agent_id: Option<&str>,
    #[cfg(feature = "test-seams")] force_mid_turn_failure: bool,
) -> Result<(Message, Message), StoreError> {
    #[cfg(not(feature = "test-seams"))]
    let force_mid_turn_failure = false;
    let (user_id, assistant_id) = if force_mid_turn_failure {
        let id = "turn-msg-rollback-test".to_string();
        (id.clone(), id)
    } else {
        // One sequence per turn; `-0`/`-1` suffixes sort user before assistant when
        // `created_at` ties (avoids `msg-10` lexically before `msg-9` after many test runs).
        let turn_msg_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        (
            format!("turn-msg-{turn_msg_seq}-0"),
            format!("turn-msg-{turn_msg_seq}-1"),
        )
    };
    let user_created = now_rfc3339_z();
    let assistant_created = created_at_strictly_after(&user_created);

    let user = insert_message_in_txn(
        txn,
        &user_id,
        thread_id,
        MessageRole::User,
        user_body,
        &user_created,
        None,
    )?;

    let assistant = insert_message_in_txn(
        txn,
        &assistant_id,
        thread_id,
        MessageRole::Assistant,
        assistant_body,
        &assistant_created,
        assistant_agent_id,
    )?;

    Ok((user, assistant))
}

pub(super) fn insert_message_in_txn(
    txn: &Transaction<'_>,
    id: &str,
    thread_id: &str,
    role: MessageRole,
    body: &str,
    created_at: &str,
    agent_id: Option<&str>,
) -> Result<Message, StoreError> {
    txn.execute(
        "INSERT INTO messages (id, thread_id, role, body, created_at, agent_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, thread_id, role.as_str(), body, created_at, agent_id],
    )
    .map_err(map_sqlite_write_error)?;
    Ok(Message {
        id: id.to_string(),
        thread_id: thread_id.to_string(),
        role,
        body: body.to_string(),
        created_at: created_at.to_string(),
        agent_id: agent_id.map(|value| value.to_string()),
        turn_status: None,
    })
}

pub(super) fn insert_message_with_agent_id(
    conn: &Connection,
    id: &str,
    thread_id: &str,
    role: MessageRole,
    body: &str,
    created_at: &str,
    agent_id: Option<&str>,
) -> Result<Message, StoreError> {
    conn.execute(
        "INSERT INTO messages (id, thread_id, role, body, created_at, agent_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, thread_id, role.as_str(), body, created_at, agent_id],
    )
    .map_err(map_sqlite_write_error)?;
    Ok(Message {
        id: id.to_string(),
        thread_id: thread_id.to_string(),
        role,
        body: body.to_string(),
        created_at: created_at.to_string(),
        agent_id: agent_id.map(str::to_string),
        turn_status: None,
    })
}

impl SqliteStore {
    /// Append a message to a thread.
    pub fn append_message(
        &self,
        thread_id: &str,
        role: MessageRole,
        body: &str,
    ) -> Result<Message, StoreError> {
        self.append_message_for_agent(thread_id, role, body, None)
    }

    /// Append a message to a thread, optionally attributing it to an agent.
    pub fn append_message_for_agent(
        &self,
        thread_id: &str,
        role: MessageRole,
        body: &str,
        agent_id: Option<&str>,
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        let id = next_id("msg");
        let created_at = now_rfc3339_z();
        insert_message_with_agent_id(
            &self.conn,
            &id,
            thread_id,
            role,
            body,
            &created_at,
            agent_id,
        )
    }

    /// Persist exactly one user message on a group thread (fan-out turns).
    pub fn append_user_message(
        &self,
        thread_id: &str,
        user_body: &str,
    ) -> Result<Message, StoreError> {
        self.append_user_message_with_attachments(thread_id, user_body, &[])
    }

    /// Group user row plus its images, claimed in the same transaction as the insert.
    pub fn append_user_message_with_attachments(
        &self,
        thread_id: &str,
        user_body: &str,
        attachment_ids: &[String],
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let thread = self.get_thread(thread_id)?;
        if thread.kind != ThreadKind::Group {
            return Err(StoreError::BadRequest {
                detail: "append_user_message requires a group thread".into(),
            });
        }
        let id = next_id("msg");
        let created_at = now_rfc3339_z();
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        txn.execute(
            "INSERT INTO messages (id, thread_id, role, body, created_at, agent_id) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![id, thread_id, MessageRole::User.as_str(), user_body, created_at],
        )
        .map_err(map_sqlite_write_error)?;
        attachments::attach_in_txn(&txn, &id, attachment_ids)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(Message {
            id,
            thread_id: thread_id.to_string(),
            role: MessageRole::User,
            body: user_body.to_string(),
            created_at,
            agent_id: None,
            turn_status: None,
        })
    }

    /// Mark a persisted user row with a turn ingress outcome (no assistant line stored).
    pub fn mark_user_message_turn_status(
        &self,
        thread_id: &str,
        user_message_id: &str,
        turn_status: &str,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let updated = self
            .conn
            .execute(
                "UPDATE messages SET turn_status = ?1 WHERE id = ?2 AND thread_id = ?3 AND role IN ('user', 'system')",
                params![turn_status, user_message_id, thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        if updated == 0 {
            return Err(StoreError::NotFound {
                entity: format!("message:{user_message_id}"),
            });
        }
        Ok(())
    }

    /// Allocate a unique message id (matches ids used when persisting canal assistant rows).
    pub fn allocate_message_id() -> String {
        next_id("msg")
    }

    /// Assistant row id paired with a persisted user turn line (`turn-msg-{n}-0` → `turn-msg-{n}-1`).
    pub fn dm_assistant_message_id_for_user(user_message_id: &str) -> Option<String> {
        user_message_id
            .strip_suffix("-0")
            .map(|base| format!("{base}-1"))
    }

    /// Persist one assistant line on an agent-owned DM thread (user line already stored).
    pub fn append_assistant_turn_message_for_agent(
        &self,
        agent_id: &str,
        thread_id: &str,
        message_id: &str,
        assistant_body: &str,
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.validate_thread_for_agent(agent_id, thread_id)?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        let created_at = now_rfc3339_z();
        insert_message_with_agent_id(
            &self.conn,
            message_id,
            thread_id,
            MessageRole::Assistant,
            assistant_body,
            &created_at,
            Some(agent_id),
        )
    }

    /// Allocate id + monotonic `created_at` for one group-canal assistant slot (wake start order).
    ///
    /// `cursor` is the previous slot timestamp (typically the user message `created_at` before the
    /// first assistant slot). Later slots chain via [`created_at_strictly_after`].
    pub fn allocate_group_canal_message_slot(cursor: &mut Option<String>) -> (String, String) {
        let id = next_id("msg");
        let created_at = match cursor.as_deref() {
            None => now_rfc3339_z(),
            Some(prev) => created_at_strictly_after(prev),
        };
        *cursor = Some(created_at.clone());
        (id, created_at)
    }

    /// `created_at` to persist a canal slot's post with: its slot, or just after whatever the wake
    /// stamped since (its whispers), so the post closes its wake. Advances `cursor`.
    pub fn settle_group_canal_message_slot(slot: &str, cursor: &mut Option<String>) -> String {
        let created_at = match cursor.as_deref() {
            Some(last) if store_instant_key(last) > store_instant_key(slot) => {
                created_at_strictly_after(last)
            }
            _ => slot.to_string(),
        };
        *cursor = Some(created_at.clone());
        created_at
    }

    /// Next tick of a group turn's canal clock, strictly after `prev` (see [`Self::allocate_group_canal_message_slot`]).
    pub fn next_canal_instant(prev: &str) -> String {
        created_at_strictly_after(prev)
    }

    /// Persist one attributed assistant message for a group member (caller skips empty replies).
    pub fn append_group_assistant_message(
        &self,
        thread_id: &str,
        agent_id: &str,
        assistant_body: &str,
    ) -> Result<Message, StoreError> {
        self.append_group_assistant_message_with_id(thread_id, agent_id, assistant_body, None, None)
    }

    /// Like [`append_group_assistant_message`] but uses `message_id` when provided (SSE + store alignment).
    pub fn append_group_assistant_message_with_id(
        &self,
        thread_id: &str,
        agent_id: &str,
        assistant_body: &str,
        message_id: Option<&str>,
        message_created_at: Option<&str>,
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.is_thread_member(thread_id, agent_id)? {
            return Err(StoreError::BadRequest {
                detail: "agent is not a member of this group thread".into(),
            });
        }
        self.insert_group_assistant_message(
            thread_id,
            agent_id,
            assistant_body,
            message_id,
            message_created_at,
        )
    }

    /// Persist a group assistant message for a wake whose participant list was snapshot when the
    /// turn started (so a mid-turn member edit does not abort an already-running wake).
    pub(crate) fn append_group_turn_assistant_message_with_id(
        &self,
        thread_id: &str,
        agent_id: &str,
        assistant_body: &str,
        message_id: Option<&str>,
        message_created_at: Option<&str>,
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let thread = self.get_thread(thread_id)?;
        if thread.kind != ThreadKind::Group {
            return Err(StoreError::BadRequest {
                detail: "append_group_assistant_message requires a group thread".into(),
            });
        }
        self.insert_group_assistant_message(
            thread_id,
            agent_id,
            assistant_body,
            message_id,
            message_created_at,
        )
    }

    fn insert_group_assistant_message(
        &self,
        thread_id: &str,
        agent_id: &str,
        assistant_body: &str,
        message_id: Option<&str>,
        message_created_at: Option<&str>,
    ) -> Result<Message, StoreError> {
        let id = message_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| next_id("msg"));
        let created_at = message_created_at
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(now_rfc3339_z);
        self.conn
            .execute(
                "INSERT INTO messages (id, thread_id, role, body, created_at, agent_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    thread_id,
                    MessageRole::Assistant.as_str(),
                    assistant_body,
                    created_at,
                    agent_id
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(Message {
            id,
            thread_id: thread_id.to_string(),
            role: MessageRole::Assistant,
            body: assistant_body.to_string(),
            created_at,
            agent_id: Some(agent_id.to_string()),
            turn_status: None,
        })
    }

    /// List messages for a thread (stable ordering: `created_at`, then `id`).
    pub fn list_messages_for_thread(&self, thread_id: &str) -> Result<Vec<Message>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages WHERE thread_id = ?1 ORDER BY created_at ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([thread_id], map_message_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Cursor-paginated messages for `thread_id`, returned in chronological (`created_at ASC, id ASC`)
    /// order. When `only_transcript_roles` is true, `system` rows are excluded (UI stream).
    pub fn list_messages_for_thread_page(
        &self,
        thread_id: &str,
        before_id: Option<&str>,
        limit: usize,
        only_transcript_roles: bool,
    ) -> Result<MessagePage, StoreError> {
        if limit == 0 || limit > MAX_TRANSCRIPT_PAGE_LIMIT {
            return Err(StoreError::BadRequest {
                detail: "invalid_limit".into(),
            });
        }
        let role_filter = if only_transcript_roles {
            " AND role IN ('user', 'assistant')"
        } else {
            ""
        };
        let fetch_limit = (limit + 1) as i64;
        let mut rows: Vec<Message> = if let Some(raw_cursor) = before_id {
            let cursor_id = raw_cursor.trim();
            if cursor_id.is_empty() {
                return Err(StoreError::BadRequest {
                    detail: "invalid_cursor".into(),
                });
            }
            let cursor_sql = format!(
                "SELECT created_at FROM messages WHERE thread_id = ?1 AND id = ?2{role_filter}"
            );
            let Some(cursor_created_at): Option<String> = self
                .conn
                .query_row(&cursor_sql, params![thread_id, cursor_id], |row| row.get(0))
                .optional()
                .map_err(map_sqlite_error)?
            else {
                return Err(StoreError::BadRequest {
                    detail: "invalid_cursor".into(),
                });
            };
            let page_sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages \
                 WHERE thread_id = ?1{role_filter} \
                   AND (created_at < ?2 OR (created_at = ?2 AND id < ?3)) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ?4"
            );
            let mut stmt = self.conn.prepare(&page_sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, cursor_created_at, cursor_id, fetch_limit],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            let page_sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages \
                 WHERE thread_id = ?1{role_filter} \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&page_sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(params![thread_id, fetch_limit], map_message_row)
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
            rows.first().map(|m| m.id.clone())
        } else {
            None
        };
        Ok(MessagePage {
            messages: rows,
            has_more,
            next_cursor,
        })
    }

    /// Bounded messages for `thread_id` starting at `watermark_id` (inclusive, so callers that
    /// Load messages at or after `watermark_id` in chronological order (including the watermark row
    /// so callers that split after the watermark see it at index 0), capped to the most recent
    /// `limit` real conversation rows (excluding internal `[Permissions: ...]` / `[Vault: ...]`
    /// `system` continuations from the `limit` quota) plus any active-task system continuations
    /// persisted after the latest `user` row (capped at 64). Falls back to the latest `limit` rows
    /// when `watermark_id` is `None` or not found in `thread_id`.
    pub fn list_messages_for_thread_from_watermark(
        &self,
        thread_id: &str,
        watermark_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>, StoreError> {
        const ACTIVE_CONTINUATION_SQL_LIMIT: i64 = 64;
        const NON_INTERNAL_SYSTEM_PREDICATE: &str =
            "NOT (role = 'system' AND (body LIKE '[Permissions:%' OR body LIKE '[Vault:%'))";
        const INTERNAL_SYSTEM_PREDICATE: &str =
            "(role = 'system' AND (body LIKE '[Permissions:%' OR body LIKE '[Vault:%'))";

        let cap = limit.max(1) as i64;
        let watermark_msg = match watermark_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(wm_id) => self
                .conn
                .query_row(
                    "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                     FROM messages WHERE thread_id = ?1 AND id = ?2",
                    params![thread_id, wm_id],
                    map_message_row,
                )
                .optional()
                .map_err(map_sqlite_error)?,
            None => None,
        };
        let mut rows: Vec<Message> = if let Some(ref wm) = watermark_msg {
            let sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages
                 WHERE thread_id = ?1
                   AND {NON_INTERNAL_SYSTEM_PREDICATE}
                   AND (created_at > ?2 OR (created_at = ?2 AND id >= ?3))
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?4"
            );
            let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, wm.created_at, wm.id, cap],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            let sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages
                 WHERE thread_id = ?1
                   AND {NON_INTERNAL_SYSTEM_PREDICATE}
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(params![thread_id, cap], map_message_row)
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };
        rows.reverse();

        // Also attach active-task internal system continuations persisted after the latest human
        // `user` row (or after the watermark when no human row exists yet) so multi-step approval
        // resumes always see their continuation chain without starving historical user/assistant rows.
        let latest_user_anchor: Option<(&str, &str)> = rows
            .iter()
            .rev()
            .find(|m| m.role == MessageRole::User)
            .map(|m| (m.created_at.as_str(), m.id.as_str()))
            .or_else(|| {
                watermark_msg
                    .as_ref()
                    .map(|wm| (wm.created_at.as_str(), wm.id.as_str()))
            });
        let mut active_continuations: Vec<Message> = if let Some((ts, id)) = latest_user_anchor {
            let sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages
                 WHERE thread_id = ?1
                   AND {INTERNAL_SYSTEM_PREDICATE}
                   AND (created_at > ?2 OR (created_at = ?2 AND id > ?3))
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?4"
            );
            let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, ts, id, ACTIVE_CONTINUATION_SQL_LIMIT],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            let sql = format!(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status FROM messages
                 WHERE thread_id = ?1
                   AND {INTERNAL_SYSTEM_PREDICATE}
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, ACTIVE_CONTINUATION_SQL_LIMIT],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        };
        active_continuations.reverse();
        if !active_continuations.is_empty() {
            rows.extend(active_continuations);
            rows.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            rows.dedup_by(|a, b| a.id == b.id);
        }

        if let Some(wm) = watermark_msg
            && rows.first().map(|m| m.id.as_str()) != Some(wm.id.as_str())
        {
            rows.retain(|m| m.id != wm.id);
            rows.insert(0, wm);
        }
        Ok(rows)
    }

    /// Look up `created_at` of a message by id within `thread_id`.
    pub fn get_message_created_at_in_thread(
        &self,
        thread_id: &str,
        message_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(
                "SELECT created_at FROM messages WHERE thread_id = ?1 AND id = ?2 LIMIT 1",
                params![thread_id, message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Find or create canonical DM for `agent_id` and persist one turn (user + assistant) in one transaction.
    pub fn create_thread_and_append_turn_messages(
        &self,
        agent_id: &str,
        user_body: &str,
        assistant_body: &str,
    ) -> Result<(Thread, Message, Message), StoreError> {
        let thread = self.find_or_create_agent_owned_thread(agent_id)?;
        let (user, assistant) =
            self.append_turn_messages_for_agent(agent_id, &thread.id, user_body, assistant_body)?;
        Ok((thread, user, assistant))
    }

    /// Append one turn when `thread_id` must belong to `agent_id` (404 when missing or foreign).
    pub fn append_turn_messages_for_agent(
        &self,
        agent_id: &str,
        thread_id: &str,
        user_body: &str,
        assistant_body: &str,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_messages_for_agent_with_attachments(
            agent_id,
            thread_id,
            user_body,
            assistant_body,
            &[],
        )
    }

    /// [`Self::append_turn_messages_for_agent`] whose user row also claims `attachment_ids`, in
    /// the same transaction.
    pub fn append_turn_messages_for_agent_with_attachments(
        &self,
        agent_id: &str,
        thread_id: &str,
        user_body: &str,
        assistant_body: &str,
        attachment_ids: &[String],
    ) -> Result<(Message, Message), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.validate_thread_for_agent(agent_id, thread_id)?;
        self.append_turn_messages_for_assistant_agent(
            thread_id,
            user_body,
            assistant_body,
            Some(agent_id),
            attachment_ids,
        )
    }

    /// Persist only the user half of a 1:1 turn when the assistant chose silence (no placeholder row).
    pub fn append_user_turn_message_for_agent(
        &self,
        agent_id: &str,
        thread_id: &str,
        user_body: &str,
    ) -> Result<Message, StoreError> {
        self.append_user_turn_message_for_agent_with_attachments(
            agent_id,
            thread_id,
            user_body,
            &[],
        )
    }

    /// Like [`Self::append_user_turn_message_for_agent`], claiming `attachment_ids` in the same
    /// transaction (unknown / claimed / duplicate ids roll everything back: `unknown_attachment`).
    pub fn append_user_turn_message_for_agent_with_attachments(
        &self,
        agent_id: &str,
        thread_id: &str,
        user_body: &str,
        attachment_ids: &[String],
    ) -> Result<Message, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.validate_thread_for_agent(agent_id, thread_id)?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }

        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;

        let user =
            match append_user_turn_message_in_txn(&txn, thread_id, user_body).and_then(|message| {
                attachments::attach_in_txn(&txn, &message.id, attachment_ids)?;
                Ok(message)
            }) {
                Ok(message) => message,
                Err(e) => {
                    drop(txn);
                    return Err(e);
                }
            };

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(user)
    }

    /// Remove a user line stored before the model ran when the turn is then refused (fail closed)
    /// and record `message.user_removed` in `event_outbox` in the same transaction.
    pub fn delete_user_turn_message_for_agent_with_outbox(
        &self,
        agent_id: &str,
        thread_id: &str,
        message_id: &str,
    ) -> Result<OutboxEvent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        self.validate_thread_for_agent(agent_id, thread_id)?;
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        // Its images go back to orphans (purged later, or re-attachable on a retry) instead of
        // cascading away with the row and leaving their files behind.
        attachments::detach_in_txn(&txn, message_id)?;
        let changed = txn
            .execute(
                "DELETE FROM messages WHERE id = ?1 AND thread_id = ?2 AND role IN ('user', 'system')",
                params![message_id, thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Err(StoreError::NotFound {
                entity: format!("message:{message_id}"),
            });
        }
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            krewos_events::RuntimeEvent::UserMessageRemoved(krewos_events::UserMessageRemoved {
                thread_id: thread_id.to_string(),
                message_id: message_id.to_string(),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(outbox)
    }

    /// Remove a user line stored before the model ran when the turn is then refused (fail closed).
    pub fn delete_user_turn_message_for_agent(
        &self,
        agent_id: &str,
        thread_id: &str,
        message_id: &str,
    ) -> Result<(), StoreError> {
        self.delete_user_turn_message_for_agent_with_outbox(agent_id, thread_id, message_id)
            .map(|_| ())
    }

    /// Find or create canonical DM and persist only the user message (silent assistant turn).
    pub fn create_thread_and_append_user_message(
        &self,
        agent_id: &str,
        user_body: &str,
    ) -> Result<(Thread, Message), StoreError> {
        let thread = self.find_or_create_agent_owned_thread(agent_id)?;
        let user = self.append_user_turn_message_for_agent(agent_id, &thread.id, user_body)?;
        Ok((thread, user))
    }

    /// Persist user + assistant messages for one turn in a single transaction (no partial rows on error).
    pub fn append_turn_messages(
        &self,
        thread_id: &str,
        user_body: &str,
        assistant_body: &str,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_messages_for_assistant_agent(
            thread_id,
            user_body,
            assistant_body,
            None,
            &[],
        )
    }

    fn append_turn_messages_for_assistant_agent(
        &self,
        thread_id: &str,
        user_body: &str,
        assistant_body: &str,
        assistant_agent_id: Option<&str>,
        attachment_ids: &[String],
    ) -> Result<(Message, Message), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }

        let resolved_assistant_agent_id = match assistant_agent_id {
            Some(id) => Some(id.to_string()),
            None => self.thread_agent_owner_id(thread_id)?,
        };

        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;

        let (user, assistant) = match append_turn_messages_in_txn(
            &txn,
            thread_id,
            user_body,
            assistant_body,
            resolved_assistant_agent_id.as_deref(),
            #[cfg(feature = "test-seams")]
            self.turn_fault.get(),
        )
        .and_then(|(user, assistant)| {
            attachments::attach_in_txn(&txn, &user.id, attachment_ids)?;
            Ok((user, assistant))
        }) {
            Ok(pair) => pair,
            Err(e) => {
                drop(txn);
                return Err(e);
            }
        };

        txn.commit().map_err(map_sqlite_write_error)?;
        Ok((user, assistant))
    }

    /// First user message body for thread list `title` derivation (ingress trim + trunc 60).
    pub fn first_user_message_body_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(
                "SELECT body FROM messages WHERE thread_id = ?1 AND role = 'user' \
                 ORDER BY created_at ASC, id ASC LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Count assistant messages in `thread_id` without loading message bodies.
    pub fn count_assistant_messages_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<usize, StoreError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND role = 'assistant'",
                [thread_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.max(0) as usize)
            .map_err(map_sqlite_error)
    }

    /// Latest assistant message id in `thread_id` (`created_at DESC, id DESC LIMIT 1`).
    pub fn latest_assistant_message_id_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(
                "SELECT id FROM messages WHERE thread_id = ?1 AND role = 'assistant' \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Total message rows in the store (integration-test audit helper).
    pub fn count_all_messages(&self) -> Result<u32, StoreError> {
        self.conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| count.max(0) as u32)
            .map_err(map_sqlite_error)
    }

    /// Count messages for a thread (test/audit helper).
    pub fn count_messages_for_thread(&self, thread_id: &str) -> Result<u32, StoreError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE thread_id = ?1",
                [thread_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.max(0) as u32)
            .map_err(map_sqlite_error)
    }
}
