//! Thread and thread-member persistence (`threads` and `thread_members` tables).

use rusqlite::{OptionalExtension, Transaction, params};

use super::agents::CREW_SUN_ID_SQL;
use super::{
    MessageRole, OutboxEvent, SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error,
    next_id, now_rfc3339_z,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    Agent,
    Group,
}

impl ThreadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Group => "group",
        }
    }

    pub(super) fn from_db(value: &str) -> Result<Self, StoreError> {
        match value {
            "agent" => Ok(Self::Agent),
            "group" => Ok(Self::Group),
            other => Err(StoreError::Internal {
                detail: format!("unknown thread kind `{other}`"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    pub id: String,
    pub kind: ThreadKind,
    pub agent_id: Option<String>,
    pub created_at: String,
    pub title: String,
    pub summary: String,
    pub summary_through_id: Option<String>,
}

impl Thread {
    pub fn is_group(&self) -> bool {
        self.kind == ThreadKind::Group
    }
}

/// Persisted compaction fields for compile (summary + watermark).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ThreadCompactionState {
    pub summary: String,
    pub summary_through_id: Option<String>,
}

pub(super) fn map_thread_row(row: &rusqlite::Row<'_>) -> Result<Thread, rusqlite::Error> {
    let kind_str: String = row.get(1)?;
    let kind = ThreadKind::from_db(&kind_str).map_err(|e| {
        rusqlite::Error::InvalidColumnType(1, e.to_string(), rusqlite::types::Type::Text)
    })?;
    Ok(Thread {
        id: row.get(0)?,
        kind,
        agent_id: row.get(2)?,
        created_at: row.get(3)?,
        title: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        summary: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        summary_through_id: row.get(6)?,
    })
}

impl SqliteStore {
    /// Load compaction fields for a thread.
    pub fn get_thread_compaction(
        &self,
        thread_id: &str,
    ) -> Result<ThreadCompactionState, StoreError> {
        self.conn
            .query_row(
                "SELECT COALESCE(summary, ''), summary_through_id FROM threads WHERE id = ?1",
                [thread_id],
                |row| {
                    Ok(ThreadCompactionState {
                        summary: row.get(0)?,
                        summary_through_id: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            })
    }

    /// Persist summary text and inclusive watermark message id (non-destructive to `messages`).
    pub fn update_thread_compaction(
        &self,
        thread_id: &str,
        summary: &str,
        summary_through_id: &str,
    ) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.thread_exists(thread_id)? {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        self.conn
            .execute(
                "UPDATE threads SET summary = ?1, summary_through_id = ?2 WHERE id = ?3",
                params![summary, summary_through_id, thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(())
    }

    /// Canonical private DM thread for `agent_id`, if one exists.
    pub fn agent_dm_thread(&self, agent_id: &str) -> Result<Option<Thread>, StoreError> {
        let Some(thread_id) = self.oldest_agent_owned_thread_id(agent_id)? else {
            return Ok(None);
        };
        self.get_thread(&thread_id).map(Some)
    }

    /// Oldest 1:1 thread for `agent_id`, or a newly created thread when none exist (canonical DM).
    pub fn find_or_create_agent_owned_thread(&self, agent_id: &str) -> Result<Thread, StoreError> {
        if let Some(thread_id) = self.oldest_agent_owned_thread_id(agent_id)? {
            return self.get_thread(&thread_id);
        }
        self.create_thread(agent_id)
    }

    /// Append assistant text on the agent's private 1:1 thread (`send_dm_to_user` tool path).
    pub fn persist_send_dm_to_user_thread(
        &self,
        agent_id: &str,
        message_body: &str,
    ) -> Result<String, StoreError> {
        let body = message_body.trim();
        if body.is_empty() {
            return Err(StoreError::BadRequest {
                detail: "dm message must not be empty".into(),
            });
        }
        let thread = self.find_or_create_agent_owned_thread(agent_id)?;
        self.append_message_for_agent(&thread.id, MessageRole::Assistant, body, Some(agent_id))?;
        Ok(thread.id)
    }

    pub(super) fn oldest_agent_owned_thread_id(
        &self,
        agent_id: &str,
    ) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(
                "SELECT id FROM threads WHERE kind = 'agent' AND agent_id = ?1 ORDER BY created_at ASC, id ASC LIMIT 1",
                [agent_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Create the canonical DM thread owned by `agent_id` (at most one per agent).
    pub fn create_thread(&self, agent_id: &str) -> Result<Thread, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.agent_exists(agent_id)? {
            return Err(StoreError::NotFound {
                entity: format!("agent:{agent_id}"),
            });
        }
        if self.oldest_agent_owned_thread_id(agent_id)?.is_some() {
            return Err(StoreError::BadRequest {
                detail: "agent already has a private thread".into(),
            });
        }
        let id = next_id("thread");
        let created_at = now_rfc3339_z();
        self.conn
            .execute(
                "INSERT INTO threads (id, kind, agent_id, created_at) VALUES (?1, 'agent', ?2, ?3)",
                params![id, agent_id, created_at],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(Thread {
            id,
            kind: ThreadKind::Agent,
            agent_id: Some(agent_id.to_string()),
            created_at,
            title: String::new(),
            summary: String::new(),
            summary_through_id: None,
        })
    }

    fn resolve_group_thread_members(&self, members: &[String]) -> Result<Vec<String>, StoreError> {
        if members.len() < 2 {
            return Err(StoreError::BadRequest {
                detail: "group thread requires at least two members".into(),
            });
        }
        if members.len() > 6 {
            return Err(StoreError::BadRequest {
                detail: "group thread allows at most six members".into(),
            });
        }

        let mut resolved = Vec::new();
        for raw in members {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(StoreError::BadRequest {
                    detail: "group member must not be empty".into(),
                });
            }
            let agent_id = self.resolve_agent_id(trimmed)?;
            if resolved.iter().any(|existing| existing == &agent_id) {
                continue;
            }
            resolved.push(agent_id);
        }

        if resolved.len() < 2 {
            return Err(StoreError::BadRequest {
                detail: "group thread requires at least two distinct members".into(),
            });
        }

        if let Some(sun_id) = self.crew_sun_agent_id()?
            && !resolved.iter().any(|id| id == &sun_id)
        {
            return Err(StoreError::BadRequest {
                detail: "group thread must include the crew chief (sun)".into(),
            });
        }

        Ok(resolved)
    }

    /// Create a group thread with at least two distinct member agents (`slug-or-id` each).
    pub fn create_group_thread(
        &self,
        members: &[String],
    ) -> Result<(Thread, Vec<String>), StoreError> {
        self.create_group_thread_with_title(members, "")
    }

    /// Create a group thread with an optional title override and at least two distinct members.
    pub fn create_group_thread_with_title(
        &self,
        members: &[String],
        title: &str,
    ) -> Result<(Thread, Vec<String>), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let resolved = self.resolve_group_thread_members(members)?;
        let stored_title =
            crate::turns::normalize_stored_thread_title_override(title).map_err(|detail| {
                StoreError::BadRequest {
                    detail: detail.into(),
                }
            })?;

        let id = next_id("thread");
        let created_at = now_rfc3339_z();
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;

        txn.execute(
            "INSERT INTO threads (id, kind, agent_id, created_at, title) VALUES (?1, 'group', NULL, ?2, ?3)",
            params![id, created_at, stored_title],
        )
        .map_err(map_sqlite_write_error)?;

        for member_id in &resolved {
            txn.execute(
                "INSERT INTO thread_members (thread_id, agent_id) VALUES (?1, ?2)",
                params![id, member_id],
            )
            .map_err(map_sqlite_write_error)?;
        }

        txn.commit().map_err(map_sqlite_write_error)?;

        Ok((
            Thread {
                id,
                kind: ThreadKind::Group,
                agent_id: None,
                created_at,
                title: stored_title,
                summary: String::new(),
                summary_through_id: None,
            },
            resolved,
        ))
    }

    /// Set stored thread title override (`''` clears override).
    pub fn update_thread_title(&self, thread_id: &str, title: &str) -> Result<Thread, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.get_thread(thread_id)?;
        self.conn
            .execute(
                "UPDATE threads SET title = ?1 WHERE id = ?2",
                params![title, thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        self.get_thread(thread_id)
    }

    /// Atomically update `threads.title` and record `thread.updated` in `event_outbox`.
    pub fn update_thread_title_with_outbox(
        &self,
        thread_id: &str,
        title: &str,
        display_title_fn: impl FnOnce(&str, Option<&str>, &str) -> String,
    ) -> Result<(Thread, String, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let txn = Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let changed = txn
            .execute(
                "UPDATE threads SET title = ?1 WHERE id = ?2",
                params![title, thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        let first_user: Option<String> = txn
            .query_row(
                "SELECT body FROM messages WHERE thread_id = ?1 AND role = 'user' \
                 ORDER BY created_at ASC, rowid ASC LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let display_title = display_title_fn(title, first_user.as_deref(), thread_id);
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            krewos_events::RuntimeEvent::ThreadUpdated(krewos_events::ThreadUpdated {
                id: thread_id.to_string(),
                title: display_title.clone(),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        let thread = self.get_thread(thread_id)?;
        Ok((thread, display_title, outbox))
    }

    /// Atomically update a group thread's title override and/or member list, and record
    /// `thread.updated` in `event_outbox`.
    pub fn update_group_thread_with_outbox(
        &self,
        thread_id: &str,
        title: Option<&str>,
        members: Option<&[String]>,
        display_title_fn: impl FnOnce(&str, Option<&str>, &str) -> String,
    ) -> Result<(Thread, Vec<String>, String, OutboxEvent), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        let existing = self.get_thread(thread_id)?;
        if existing.kind != ThreadKind::Group {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        let resolved_members = match members {
            Some(raw_members) => Some(self.resolve_group_thread_members(raw_members)?),
            None => None,
        };
        let txn = Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        let effective_title = match title {
            Some(new_title) => {
                let changed = txn
                    .execute(
                        "UPDATE threads SET title = ?1 WHERE id = ?2",
                        params![new_title, thread_id],
                    )
                    .map_err(map_sqlite_write_error)?;
                if changed == 0 {
                    return Err(StoreError::NotFound {
                        entity: format!("thread:{thread_id}"),
                    });
                }
                new_title.to_string()
            }
            None => existing.title,
        };
        if let Some(ref member_ids) = resolved_members {
            txn.execute(
                "DELETE FROM thread_members WHERE thread_id = ?1",
                params![thread_id],
            )
            .map_err(map_sqlite_write_error)?;
            for member_id in member_ids {
                txn.execute(
                    "INSERT INTO thread_members (thread_id, agent_id) VALUES (?1, ?2)",
                    params![thread_id, member_id],
                )
                .map_err(map_sqlite_write_error)?;
            }
        }
        let first_user: Option<String> = txn
            .query_row(
                "SELECT body FROM messages WHERE thread_id = ?1 AND role = 'user' \
                 ORDER BY created_at ASC, rowid ASC LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let display_title = display_title_fn(&effective_title, first_user.as_deref(), thread_id);
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            krewos_events::RuntimeEvent::ThreadUpdated(krewos_events::ThreadUpdated {
                id: thread_id.to_string(),
                title: display_title.clone(),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        let thread = self.get_thread(thread_id)?;
        let current_members = self.list_thread_members(thread_id)?;
        Ok((thread, current_members, display_title, outbox))
    }

    /// Hard-delete a thread row (messages and members cascade) and record `thread.deleted` in `event_outbox`.
    pub fn delete_thread_with_outbox(&self, thread_id: &str) -> Result<OutboxEvent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.ensure_event_outbox_table()?;
        self.get_thread(thread_id)?;
        let images = self.attachment_ids_in_threads("t.id = ?1", thread_id)?;
        let has_routines = self.table_exists("crew_routines")?;
        let txn = Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sqlite_write_error)?;
        if has_routines {
            txn.execute(
                "DELETE FROM crew_routines WHERE target_kind = 'circle' AND target_id = ?1",
                params![thread_id],
            )
            .map_err(map_sqlite_write_error)?;
        }
        let changed = txn
            .execute("DELETE FROM threads WHERE id = ?1", params![thread_id])
            .map_err(map_sqlite_write_error)?;
        if changed == 0 {
            return Err(StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            });
        }
        let outbox = Self::insert_outbox_event_in_txn(
            &txn,
            krewos_events::RuntimeEvent::ThreadDeleted(krewos_events::ThreadDeleted {
                id: thread_id.to_string(),
            }),
        )?;
        txn.commit().map_err(map_sqlite_write_error)?;
        self.remove_attachment_files(&images);
        Ok(outbox)
    }

    /// Hard-delete a thread row (messages and members cascade).
    pub fn delete_thread(&self, thread_id: &str) -> Result<(), StoreError> {
        self.delete_thread_with_outbox(thread_id).map(|_| ())
    }

    /// Load one thread row by id.
    pub fn get_thread(&self, thread_id: &str) -> Result<Thread, StoreError> {
        self.conn
            .query_row(
                "SELECT id, kind, agent_id, created_at, title, summary, summary_through_id \
                 FROM threads WHERE id = ?1",
                [thread_id],
                map_thread_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("thread:{thread_id}"),
            })
    }

    pub fn is_thread_member(&self, thread_id: &str, agent_id: &str) -> Result<bool, StoreError> {
        let thread = self.get_thread(thread_id)?;
        if thread.kind == ThreadKind::Agent {
            return Ok(thread.agent_id.as_deref() == Some(agent_id));
        }
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM thread_members WHERE thread_id = ?1 AND agent_id = ?2",
                params![thread_id, agent_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(map_sqlite_error)?
            .is_some())
    }

    /// Member ids of a thread: the crew's sun leads when it is a member — it speaks first in
    /// group turns — then the others by id.
    pub fn list_thread_members(&self, thread_id: &str) -> Result<Vec<String>, StoreError> {
        let _ = self.get_thread(thread_id)?;
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT agent_id FROM thread_members WHERE thread_id = ?1
                 ORDER BY agent_id = ({CREW_SUN_ID_SQL}) DESC, agent_id ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([thread_id], |row| row.get::<_, String>(0))
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// List threads for an agent (stable ordering: `created_at`, then `id`).
    pub fn list_threads_for_agent(&self, agent_id: &str) -> Result<Vec<Thread>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "
                SELECT DISTINCT t.id, t.kind, t.agent_id, t.created_at, t.title, t.summary, t.summary_through_id
                FROM threads t
                LEFT JOIN thread_members tm ON tm.thread_id = t.id
                WHERE t.agent_id = ?1 OR tm.agent_id = ?1
                ORDER BY t.created_at ASC, t.id ASC
                ",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([agent_id], map_thread_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Group conversations where `agent_id` is a member (sidebar list; excludes private DM).
    pub fn list_group_threads_for_agent(&self, agent_id: &str) -> Result<Vec<Thread>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "
                SELECT DISTINCT t.id, t.kind, t.agent_id, t.created_at, t.title, t.summary, t.summary_through_id
                FROM threads t
                INNER JOIN thread_members tm ON tm.thread_id = t.id
                WHERE t.kind = 'group' AND tm.agent_id = ?1
                ORDER BY t.created_at ASC, t.id ASC
                ",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([agent_id], map_thread_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Every group canal (constellation circles), oldest first.
    pub fn list_group_threads(&self) -> Result<Vec<Thread>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, agent_id, created_at, title, summary, summary_through_id
                 FROM threads WHERE kind = 'group'
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([], map_thread_row)
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Fail-closed when `thread_id` is missing, not owned (agent thread), or agent not a member (group).
    pub fn validate_thread_for_agent(
        &self,
        agent_id: &str,
        thread_id: &str,
    ) -> Result<(), StoreError> {
        let thread = self.get_thread(thread_id)?;
        match thread.kind {
            ThreadKind::Agent => {
                if thread.agent_id.as_deref() != Some(agent_id) {
                    return Err(StoreError::NotFound {
                        entity: format!("thread:{thread_id}"),
                    });
                }
                Ok(())
            }
            ThreadKind::Group => {
                if agent_id.trim().is_empty() {
                    return Err(StoreError::BadRequest {
                        detail: "agent_id required for group thread turn".into(),
                    });
                }
                if !self.is_thread_member(thread_id, agent_id)? {
                    return Err(StoreError::BadRequest {
                        detail: "agent is not a member of this group thread".into(),
                    });
                }
                Ok(())
            }
        }
    }

    pub(super) fn thread_agent_owner_id(
        &self,
        thread_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_id FROM threads WHERE id = ?1 AND kind = 'agent' LIMIT 1")
            .map_err(map_sqlite_error)?;
        let agent_id = stmt
            .query_row([thread_id], |row| row.get::<_, Option<String>>(0))
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(agent_id.flatten())
    }

    /// Total thread rows in the store (integration-test audit helper).
    pub fn count_all_threads(&self) -> Result<u32, StoreError> {
        self.conn
            .query_row("SELECT COUNT(*) FROM threads", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| count.max(0) as u32)
            .map_err(map_sqlite_error)
    }

    /// Count threads for an agent (test/audit helper).
    pub fn count_threads_for_agent(&self, agent_id: &str) -> Result<u32, StoreError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM threads WHERE agent_id = ?1",
                [agent_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.max(0) as u32)
            .map_err(map_sqlite_error)
    }

    pub(super) fn thread_exists(&self, thread_id: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM threads WHERE id = ?1", [thread_id], |_| {
                Ok(())
            })
            .optional()
            .map_err(map_sqlite_error)?
            .is_some())
    }
}
