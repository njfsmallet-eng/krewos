//! `message_attachments`: uploaded images, orphaned until a user message claims them.
//!
//! Bytes live in `<data_dir>/attachments/<id>` (no extension); this table holds the metadata and
//! the owning message. Rows with `message_id IS NULL` are uploads not (yet) attached to a turn.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{OptionalExtension, Transaction, params};

use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, now_rfc3339_z};

const MESSAGE_ATTACHMENTS_DDL: &str = "
CREATE TABLE IF NOT EXISTS message_attachments (
    id TEXT PRIMARY KEY NOT NULL,
    message_id TEXT NULL REFERENCES messages (id) ON DELETE CASCADE,
    mime TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    position INTEGER,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_message_attachments_message_id
    ON message_attachments (message_id);
";

/// Directory name (under the data dir, next to the SQLite file) holding attachment bytes.
pub const ATTACHMENTS_DIR_NAME: &str = "attachments";

/// One stored attachment row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRow {
    pub id: String,
    pub message_id: Option<String>,
    pub mime: String,
    pub bytes: u64,
    pub position: Option<u32>,
    pub created_at: String,
}

/// Public reference carried on messages (`{"id","mime"}`), ordered by position.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttachmentRef {
    pub id: String,
    pub mime: String,
}

/// Outcome of [`SqliteStore::purge_orphan_attachments`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttachmentPurgeReport {
    /// Orphan rows deleted (with their files).
    pub rows: usize,
    /// Files without any row deleted.
    pub stray_files: usize,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Claim `attachment_ids` for `message_id` inside `txn` with ONE conditional `UPDATE`
/// (positions follow the slice order). Duplicated ids, or fewer rows affected than ids (unknown or
/// already claimed), fail with [`StoreError::UnknownAttachment`]; more than
/// [`crate::attachments::MAX_ATTACHMENTS_PER_TURN`] ids fail with
/// [`StoreError::TooManyAttachments`]. The caller drops `txn` (rollback).
pub(super) fn attach_in_txn(
    txn: &Transaction<'_>,
    message_id: &str,
    attachment_ids: &[String],
) -> Result<(), StoreError> {
    if attachment_ids.is_empty() {
        return Ok(());
    }
    let max = crate::attachments::MAX_ATTACHMENTS_PER_TURN;
    if attachment_ids.len() > max {
        return Err(StoreError::TooManyAttachments { max });
    }
    let unique: std::collections::HashSet<&str> =
        attachment_ids.iter().map(String::as_str).collect();
    if unique.len() != attachment_ids.len() {
        return Err(StoreError::UnknownAttachment);
    }
    let n = attachment_ids.len();
    // ?1 = message_id; ?2..=?n+1 = ids (CASE gives each its position); IN reuses the same params.
    let cases: String = (0..n)
        .map(|i| format!(" WHEN ?{} THEN {i}", i + 2))
        .collect();
    let in_list: Vec<String> = (0..n).map(|i| format!("?{}", i + 2)).collect();
    let sql = format!(
        "UPDATE message_attachments SET message_id = ?1, position = CASE id{cases} END \
         WHERE id IN ({}) AND message_id IS NULL",
        in_list.join(", ")
    );
    let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(n + 1);
    values.push(&message_id);
    for id in attachment_ids {
        values.push(id);
    }
    let changed = txn
        .execute(&sql, values.as_slice())
        .map_err(map_sqlite_write_error)?;
    if changed != n {
        return Err(StoreError::UnknownAttachment);
    }
    Ok(())
}

/// Release the attachments of `message_id` back to orphans (before the message row is deleted).
pub(super) fn detach_in_txn(txn: &Transaction<'_>, message_id: &str) -> Result<(), StoreError> {
    let has_table: Option<i64> = txn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'message_attachments' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_sqlite_error)?;
    if has_table.is_none() {
        return Ok(());
    }
    txn.execute(
        "UPDATE message_attachments SET message_id = NULL, position = NULL WHERE message_id = ?1",
        [message_id],
    )
    .map_err(map_sqlite_write_error)?;
    Ok(())
}

impl SqliteStore {
    pub(super) fn migrate_message_attachments(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(MESSAGE_ATTACHMENTS_DDL)
            .map_err(map_sqlite_error)
    }

    /// `<data_dir>/attachments` (sibling of the SQLite file).
    pub fn attachments_dir(&self) -> PathBuf {
        self.path
            .parent()
            .map(|parent| parent.join(ATTACHMENTS_DIR_NAME))
            .unwrap_or_else(|| PathBuf::from(ATTACHMENTS_DIR_NAME))
    }

    /// Path of the bytes of attachment `id` (ids are generated server-side, never user paths).
    pub fn attachment_file_path(&self, id: &str) -> PathBuf {
        self.attachments_dir().join(id)
    }

    /// Record a freshly uploaded (orphan) attachment whose file is already in place.
    pub fn insert_attachment(
        &self,
        id: &str,
        mime: &str,
        bytes: u64,
    ) -> Result<AttachmentRow, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let created_at = now_rfc3339_z();
        self.conn
            .execute(
                "INSERT INTO message_attachments (id, message_id, mime, bytes, position, created_at) \
                 VALUES (?1, NULL, ?2, ?3, NULL, ?4)",
                params![id, mime, bytes as i64, created_at],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(AttachmentRow {
            id: id.to_string(),
            message_id: None,
            mime: mime.to_string(),
            bytes,
            position: None,
            created_at,
        })
    }

    pub fn get_attachment(&self, id: &str) -> Result<Option<AttachmentRow>, StoreError> {
        self.conn
            .query_row(
                "SELECT id, message_id, mime, bytes, position, created_at \
                 FROM message_attachments WHERE id = ?1",
                [id],
                |row| {
                    Ok(AttachmentRow {
                        id: row.get(0)?,
                        message_id: row.get(1)?,
                        mime: row.get(2)?,
                        bytes: row.get::<_, i64>(3)?.max(0) as u64,
                        position: row.get::<_, Option<i64>>(4)?.map(|p| p.max(0) as u32),
                        created_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Total bytes of `attachment_ids` when every id exists, is unclaimed, and appears once
    /// ([`StoreError::UnknownAttachment`] otherwise).
    pub fn validate_attachable(&self, attachment_ids: &[String]) -> Result<u64, StoreError> {
        let mut seen = std::collections::HashSet::new();
        let mut total = 0u64;
        for id in attachment_ids {
            if !seen.insert(id.as_str()) {
                return Err(StoreError::UnknownAttachment);
            }
            match self.get_attachment(id)? {
                Some(row) if row.message_id.is_none() => total += row.bytes,
                _ => return Err(StoreError::UnknownAttachment),
            }
        }
        Ok(total)
    }

    /// Delete an upload that no message has claimed (the user took it back before sending).
    pub fn delete_orphan_attachment(&self, id: &str) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let deleted = self
            .conn
            .execute(
                "DELETE FROM message_attachments WHERE id = ?1 AND message_id IS NULL",
                [id],
            )
            .map_err(map_sqlite_write_error)?;
        if deleted == 0 {
            return match self.get_attachment(id)? {
                Some(_) => Err(StoreError::AttachmentInUse),
                None => Err(StoreError::NotFound {
                    entity: format!("attachment:{id}"),
                }),
            };
        }
        remove_file_if_exists(&self.attachment_file_path(id));
        Ok(())
    }

    /// Ids of every attachment claimed by a message of the threads matched by `thread_filter`
    /// (an SQL condition on `t`, bound to `?1`); read before a delete cascades the rows away.
    pub(super) fn attachment_ids_in_threads(
        &self,
        thread_filter: &str,
        param: &str,
    ) -> Result<Vec<String>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT a.id FROM message_attachments a \
                 JOIN messages m ON m.id = a.message_id \
                 JOIN threads t ON t.id = m.thread_id WHERE {thread_filter}"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([param], |row| row.get(0))
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// Unlink the files of attachments whose rows a committed delete cascaded away.
    pub(super) fn remove_attachment_files(&self, ids: &[String]) {
        for id in ids {
            remove_file_if_exists(&self.attachment_file_path(id));
        }
    }

    /// Attachments of one message, by position.
    pub fn list_attachments_for_message(
        &self,
        message_id: &str,
    ) -> Result<Vec<AttachmentRef>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, mime FROM message_attachments WHERE message_id = ?1 \
                 ORDER BY position ASC, id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([message_id], |row| {
                Ok(AttachmentRef {
                    id: row.get(0)?,
                    mime: row.get(1)?,
                })
            })
            .map_err(map_sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(map_sqlite_error)
    }

    /// `message_id → attachments` (by position) for every message of `thread_id` that has any.
    pub fn attachments_by_message_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<HashMap<String, Vec<AttachmentRef>>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.message_id, a.id, a.mime FROM message_attachments a \
                 JOIN messages m ON m.id = a.message_id \
                 WHERE m.thread_id = ?1 ORDER BY a.message_id, a.position ASC, a.id ASC",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([thread_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    AttachmentRef {
                        id: row.get(1)?,
                        mime: row.get(2)?,
                    },
                ))
            })
            .map_err(map_sqlite_error)?;
        let mut out: HashMap<String, Vec<AttachmentRef>> = HashMap::new();
        for row in rows {
            let (message_id, attachment) = row.map_err(map_sqlite_error)?;
            out.entry(message_id).or_default().push(attachment);
        }
        Ok(out)
    }

    /// `message_id → attachments` (by position) scoped to `message_ids` only.
    pub fn attachments_by_message_for_ids(
        &self,
        message_ids: &[String],
    ) -> Result<HashMap<String, Vec<AttachmentRef>>, StoreError> {
        if message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders: Vec<String> = (1..=message_ids.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "SELECT message_id, id, mime FROM message_attachments \
             WHERE message_id IN ({}) ORDER BY message_id, position ASC, id ASC",
            placeholders.join(", ")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(map_sqlite_error)?;
        let params: Vec<&dyn rusqlite::ToSql> = message_ids
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(params.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    AttachmentRef {
                        id: row.get(1)?,
                        mime: row.get(2)?,
                    },
                ))
            })
            .map_err(map_sqlite_error)?;
        let mut out: HashMap<String, Vec<AttachmentRef>> = HashMap::new();
        for row in rows {
            let (message_id, attachment) = row.map_err(map_sqlite_error)?;
            out.entry(message_id).or_default().push(attachment);
        }
        Ok(out)
    }

    /// Startup sweep: one `DELETE ... WHERE message_id IS NULL AND created_at < now-max_age`
    /// (rows linked to a message are never touched); files are unlinked only after the commit.
    /// Then files in the attachments dir with no row and older than `max_age_secs` (left behind
    /// when a cascade removed their row, or by an interrupted upload) are removed too.
    pub fn purge_orphan_attachments(
        &self,
        max_age_secs: u64,
    ) -> Result<AttachmentPurgeReport, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let cutoff = now_secs().saturating_sub(max_age_secs);
        // Store instants are `{secs}.{nanos}Z` with fixed-width secs, so text order is time order.
        let cutoff_instant = format!("{cutoff}.000000000Z");
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        let deleted: Vec<String> = {
            let mut stmt = txn
                .prepare(
                    "DELETE FROM message_attachments \
                     WHERE message_id IS NULL AND created_at < ?1 RETURNING id",
                )
                .map_err(map_sqlite_write_error)?;
            let rows = stmt
                .query_map([&cutoff_instant], |row| row.get(0))
                .map_err(map_sqlite_write_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_write_error)?
        };
        txn.commit().map_err(map_sqlite_write_error)?;
        for id in &deleted {
            remove_file_if_exists(&self.attachment_file_path(id));
        }
        let mut report = AttachmentPurgeReport {
            rows: deleted.len(),
            stray_files: 0,
        };

        let Ok(entries) = std::fs::read_dir(self.attachments_dir()) else {
            return Ok(report);
        };
        let cutoff_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(cutoff);
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let old = meta.modified().map(|m| m < cutoff_time).unwrap_or(false);
            if !meta.is_file() || !old {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.get_attachment(&name)?.is_none() {
                remove_file_if_exists(&entry.path());
                report.stray_files += 1;
            }
        }
        Ok(report)
    }
}

fn remove_file_if_exists(path: &std::path::Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to delete attachment file")
        }
    }
}
