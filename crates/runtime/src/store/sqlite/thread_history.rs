//! SQLite FTS5 + fallback archive search over one thread's messages, tool audit log, and
//! workspace edit journal.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};

use super::messages::map_message_row;
use super::{Message, MessageRole, SqliteStore, StoreError, map_sqlite_error};

/// One archived message match returned by [`SqliteStore::search_thread_messages_archive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHistoryMessageHit {
    pub message_id: String,
    pub role: MessageRole,
    pub agent_id: Option<String>,
    pub created_at: String,
    pub body: String,
    pub archived_before_watermark: bool,
}

/// One historical finalized tool execution match returned by [`SqliteStore::search_thread_tool_archive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHistoryToolHit {
    pub seq: u64,
    pub tool_name: String,
    pub outcome: String,
    pub ok: Option<bool>,
    pub created_at: String,
    pub arguments_preview: String,
    pub result_summary: Option<String>,
    pub edited_paths: Vec<String>,
}

/// Convert free-form user/agent search input into a safe FTS5 `MATCH` query (quoting every token
/// so punctuation like `-`, `:`, `/`, `.`, `*` never causes an FTS5 syntax error).
fn build_safe_fts5_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .take(10)
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    out.push('%');
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out.push('%');
    out
}

impl SqliteStore {
    /// Search non-system messages of `thread_id` (using FTS5 `messages_fts`, falling back to
    /// `LIKE` substring matching for exact punctuation/paths/tokens). Most recent matches first.
    pub fn search_thread_messages_archive(
        &self,
        thread_id: &str,
        query: &str,
        before_message_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ThreadHistoryMessageHit>, StoreError> {
        let cap = limit.clamp(1, 50) as i64;
        let compaction = self.get_thread_compaction(thread_id).ok();
        let watermark_anchor: Option<(String, String)> = compaction
            .as_ref()
            .filter(|c| !c.summary.trim().is_empty())
            .and_then(|c| c.summary_through_id.as_deref())
            .and_then(|wm_id| {
                self.get_message_created_at_in_thread(thread_id, wm_id)
                    .ok()
                    .flatten()
                    .map(|ts| (ts, wm_id.to_string()))
            });
        let before_anchor: Option<(String, String)> = before_message_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .and_then(|id| {
                self.get_message_created_at_in_thread(thread_id, id)
                    .ok()
                    .flatten()
                    .map(|ts| (ts, id.to_string()))
            });

        let mut rows: Vec<Message> = Vec::new();
        if let Some(fts_query) = build_safe_fts5_query(query) {
            let fts_res: Result<Vec<Message>, rusqlite::Error> = (|| {
                if let Some((ref before_ts, ref before_id)) = before_anchor {
                    let mut stmt = self.conn.prepare(
                        "SELECT m.id, m.thread_id, m.role, m.body, m.created_at, m.agent_id, m.turn_status
                         FROM messages_fts f
                         JOIN messages m ON m.rowid = f.rowid
                         WHERE messages_fts MATCH ?1
                           AND m.thread_id = ?2
                           AND m.role != 'system'
                           AND (m.created_at < ?3 OR (m.created_at = ?3 AND m.id < ?4))
                         ORDER BY m.created_at DESC, m.id DESC
                         LIMIT ?5",
                    )?;
                    let mapped = stmt.query_map(
                        params![fts_query, thread_id, before_ts, before_id, cap],
                        map_message_row,
                    )?;
                    mapped.collect()
                } else {
                    let mut stmt = self.conn.prepare(
                        "SELECT m.id, m.thread_id, m.role, m.body, m.created_at, m.agent_id, m.turn_status
                         FROM messages_fts f
                         JOIN messages m ON m.rowid = f.rowid
                         WHERE messages_fts MATCH ?1
                           AND m.thread_id = ?2
                           AND m.role != 'system'
                         ORDER BY m.created_at DESC, m.id DESC
                         LIMIT ?3",
                    )?;
                    let mapped =
                        stmt.query_map(params![fts_query, thread_id, cap], map_message_row)?;
                    mapped.collect()
                }
            })();
            if let Ok(found) = fts_res {
                rows = found;
            }
        }

        // Fallback to case-insensitive LIKE substring search when FTS5 finds nothing (e.g. partial
        // token, punctuation, or non-indexed substring like `src/turns.rs`).
        if rows.is_empty() {
            let like_pat = escape_like_pattern(query.trim());
            rows = if let Some((ref before_ts, ref before_id)) = before_anchor {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                         FROM messages
                         WHERE thread_id = ?1
                           AND role != 'system'
                           AND body LIKE ?2 ESCAPE '\\'
                           AND (created_at < ?3 OR (created_at = ?3 AND id < ?4))
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?5",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(
                        params![thread_id, like_pat, before_ts, before_id, cap],
                        map_message_row,
                    )
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            } else {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                         FROM messages
                         WHERE thread_id = ?1
                           AND role != 'system'
                           AND body LIKE ?2 ESCAPE '\\'
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?3",
                    )
                    .map_err(map_sqlite_error)?;
                let mapped = stmt
                    .query_map(params![thread_id, like_pat, cap], map_message_row)
                    .map_err(map_sqlite_error)?;
                mapped
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sqlite_error)?
            };
        }

        Ok(rows
            .into_iter()
            .map(|m| {
                let archived_before_watermark =
                    watermark_anchor.as_ref().is_some_and(|(wm_ts, wm_id)| {
                        (m.created_at.as_str(), m.id.as_str()) <= (wm_ts.as_str(), wm_id.as_str())
                    });
                ThreadHistoryMessageHit {
                    message_id: m.id,
                    role: m.role,
                    agent_id: m.agent_id,
                    created_at: m.created_at,
                    body: m.body,
                    archived_before_watermark,
                }
            })
            .collect())
    }

    /// Read `±window` non-system chronological messages around `target_message_id` inside `thread_id`.
    /// Returns `Ok(None)` when `target_message_id` does not belong to `thread_id`.
    pub fn read_thread_messages_around(
        &self,
        thread_id: &str,
        target_message_id: &str,
        window: usize,
    ) -> Result<Option<Vec<Message>>, StoreError> {
        let target: Option<Message> = self
            .conn
            .query_row(
                "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                 FROM messages
                 WHERE thread_id = ?1 AND id = ?2 AND role != 'system'",
                params![thread_id, target_message_id],
                map_message_row,
            )
            .optional()
            .map_err(map_sqlite_error)?;
        let Some(target) = target else {
            return Ok(None);
        };
        let win = window.min(10) as i64;
        let mut before = if win > 0 {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                     FROM messages
                     WHERE thread_id = ?1
                       AND role != 'system'
                       AND (created_at < ?2 OR (created_at = ?2 AND id < ?3))
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?4",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, target.created_at, target.id, win],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            let mut v = mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?;
            v.reverse();
            v
        } else {
            Vec::new()
        };
        let after = if win > 0 {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, thread_id, role, body, created_at, agent_id, turn_status
                     FROM messages
                     WHERE thread_id = ?1
                       AND role != 'system'
                       AND (created_at > ?2 OR (created_at = ?2 AND id > ?3))
                     ORDER BY created_at ASC, id ASC
                     LIMIT ?4",
                )
                .map_err(map_sqlite_error)?;
            let mapped = stmt
                .query_map(
                    params![thread_id, target.created_at, target.id, win],
                    map_message_row,
                )
                .map_err(map_sqlite_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sqlite_error)?
        } else {
            Vec::new()
        };
        before.push(target);
        before.extend(after);
        Ok(Some(before))
    }

    /// Search finalized `tool_audit_log` rows (plus linked `workspace_edit_journal` file paths)
    /// strictly scoped to `(thread_id, agent_id)`. Most recent matches first.
    pub fn search_thread_tool_archive(
        &self,
        thread_id: &str,
        agent_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ThreadHistoryToolHit>, StoreError> {
        let cap = limit.clamp(1, 50) as i64;
        let like_pat = escape_like_pattern(query.trim());

        let journal_rows = self
            .list_workspace_edit_journal(Some(agent_id), Some(thread_id), 256)
            .unwrap_or_default();
        let mut paths_by_call: HashMap<String, Vec<String>> = HashMap::new();
        for entry in journal_rows {
            let label = if entry.reverted_at_ms.is_some() {
                format!("{} [REVERTED]", entry.path)
            } else {
                entry.path
            };
            paths_by_call.entry(entry.call_id).or_default().push(label);
        }

        let mut stmt = self
            .conn
            .prepare(
                "SELECT seq, call_id, tool_name, outcome_status, ok, created_at, arguments_json, result_summary
                 FROM tool_audit_log
                 WHERE thread_id = ?1
                   AND agent_id = ?2
                   AND outcome_status NOT IN ('pending', 'awaiting_approval')
                   AND (
                       tool_name LIKE ?3 ESCAPE '\\'
                       OR arguments_json LIKE ?3 ESCAPE '\\'
                       OR COALESCE(result_summary, '') LIKE ?3 ESCAPE '\\'
                       OR COALESCE(refuse_reason, '') LIKE ?3 ESCAPE '\\'
                   )
                 ORDER BY seq DESC
                 LIMIT ?4",
            )
            .map_err(map_sqlite_error)?;
        let mapped = stmt
            .query_map(params![thread_id, agent_id, like_pat, cap], |row| {
                let seq_i64: i64 = row.get(0)?;
                let call_id: String = row.get(1)?;
                let tool_name: String = row.get(2)?;
                let outcome: String = row.get(3)?;
                let ok: Option<i64> = row.get(4)?;
                let created_at: String = row.get(5)?;
                let arguments_json: String = row.get(6)?;
                let result_summary: Option<String> = row.get(7)?;
                let preview = if arguments_json.chars().count() > 220 {
                    let head: String = arguments_json.chars().take(219).collect();
                    format!("{head}…")
                } else {
                    arguments_json
                };
                Ok((
                    seq_i64.max(0) as u64,
                    call_id,
                    tool_name,
                    outcome,
                    ok.map(|v| v != 0),
                    created_at,
                    preview,
                    result_summary,
                ))
            })
            .map_err(map_sqlite_error)?;

        let mut hits = Vec::new();
        for item in mapped {
            let (
                seq,
                call_id,
                tool_name,
                outcome,
                ok,
                created_at,
                arguments_preview,
                result_summary,
            ) = item.map_err(map_sqlite_error)?;
            let edited_paths = paths_by_call.remove(&call_id).unwrap_or_default();
            hits.push(ThreadHistoryToolHit {
                seq,
                tool_name,
                outcome,
                ok,
                created_at,
                arguments_preview,
                result_summary,
                edited_paths,
            });
        }
        Ok(hits)
    }
}
