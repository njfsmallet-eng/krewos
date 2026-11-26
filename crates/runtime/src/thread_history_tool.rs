//! Episodic recall built-in tool (`search_thread_history`) over the infinite SQLite archive.
//!
//! Strictly scoped to the calling `(thread_id, agent_id)`: lets an agent search older compacted
//! messages (via SQLite FTS5 with safe tokenization + `LIKE` fallback), search past finalized tool
//! executions / workspace file edits, and read verbatim message windows around any matched
//! `message_id`. All output is scrubbed through [`VaultRedactor`].

use serde_json::{Value, json};

use crate::store::{ThreadHistoryMessageHit, ThreadHistoryToolHit};
use crate::store_service::SqliteService;
use crate::vault::VaultRedactor;

/// Built-in tool name for searching and reading archived conversation & tool history.
pub const SEARCH_THREAD_HISTORY_TOOL_NAME: &str = "search_thread_history";

/// Audit token recorded in `tool_audit_log` for `search_thread_history` calls.
pub const THREAD_HISTORY_AUDIT_TOKEN: &str = "audit-thread-history";

/// Static system hint introducing `search_thread_history` to the model.
pub const THREAD_HISTORY_TOOL_SYSTEM_HINT: &str = "Archived history recall (`search_thread_history`): This conversation can span unlimited turns; older messages stay permanently stored in SQLite even after compaction. Whenever you need to recover an earlier specification, rule, identifier, architectural decision, or past tool/file edit that is no longer in the recent transcript window, call `search_thread_history` with `query` (and optionally follow up with `around_message_id` to inspect verbatim surrounding messages) instead of guessing.";

const DEFAULT_SEARCH_LIMIT: usize = 8;
const MAX_SEARCH_LIMIT: usize = 20;
const DEFAULT_AROUND_WINDOW: usize = 2;
const MAX_AROUND_WINDOW: usize = 6;
const MESSAGE_EXCERPT_MAX_CHARS: usize = 450;
const AROUND_MESSAGE_MAX_CHARS: usize = 1_400;

/// OpenAI-compatible `tools[]` declaration for `search_thread_history`.
pub fn search_thread_history_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SEARCH_THREAD_HISTORY_TOOL_NAME,
            "description": "Search the complete SQLite archive of the current conversation (including messages compacted behind the summary watermark, past tool runs, and file edits), or read verbatim surrounding messages around a matched `message_id`.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Keywords, file path, error text, or identifier to search for in this thread's archive."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["all", "messages", "tools"],
                        "description": "Which archive streams to search when `query` is provided (default: `all`)."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 20,
                        "description": "Max hits per stream (default: 8, max: 20)."
                    },
                    "before_message_id": {
                        "type": "string",
                        "description": "Optional message id cursor: only return message hits strictly older than this message."
                    },
                    "around_message_id": {
                        "type": "string",
                        "description": "Read verbatim messages surrounding this `message_id` (chronological context window)."
                    },
                    "window": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 6,
                        "description": "Number of messages before and after `around_message_id` to include (default: 2, max: 6)."
                    }
                },
                "additionalProperties": false
            }
        }
    })
}

fn scrub(raw: &str, redactor: &VaultRedactor) -> String {
    if redactor.is_empty() {
        raw.to_string()
    } else {
        redactor.redact_text(raw)
    }
}

fn bounded_excerpt(text: &str, query: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let lower_text = text.to_ascii_lowercase();
    let needle = query
        .split_whitespace()
        .find(|w| w.len() >= 2)
        .map(str::to_ascii_lowercase);
    if let Some(needle) = needle
        && let Some(byte_pos) = lower_text.find(&needle)
    {
        let char_pos = text[..byte_pos].chars().count();
        let half = max_chars / 2;
        let start = char_pos.saturating_sub(half);
        let end = (start + max_chars).min(total);
        let adjusted_start = end.saturating_sub(max_chars);
        let slice: String = text
            .chars()
            .skip(adjusted_start)
            .take(end.saturating_sub(adjusted_start))
            .collect();
        let prefix = if adjusted_start > 0 { "…" } else { "" };
        let suffix = if end < total { "…" } else { "" };
        return format!("{prefix}{slice}{suffix}");
    }
    let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(text, max_chars);
    bounded
}

/// Execute `search_thread_history` strictly scoped to `(thread_id, agent_id)`.
pub async fn execute_search_thread_history_tool(
    sqlite: &SqliteService,
    agent_id: &str,
    thread_id: &str,
    arguments: &Value,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let around_id = arguments
        .get("around_message_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if around_id.is_none() && query.is_none() {
        return (
            false,
            json!({ "error": "provide either `query` (search mode) or `around_message_id` (context window read mode)" }),
        );
    }

    let thread_owned = thread_id.to_string();
    let agent_owned = agent_id.to_string();

    if let Some(target_msg_id) = around_id {
        let window = arguments
            .get("window")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).min(MAX_AROUND_WINDOW))
            .unwrap_or(DEFAULT_AROUND_WINDOW);
        let target_clone = target_msg_id.clone();
        let res = sqlite.submit(move |store| {
            store.read_thread_messages_around(&thread_owned, &target_clone, window)
        });
        return match res {
            Ok(fut) => match fut.await {
                Ok(Some(rows)) => {
                    let formatted: Vec<Value> = rows
                        .into_iter()
                        .map(|m| {
                            let clean = scrub(&m.body, redactor);
                            let (body, truncated) =
                                if clean.chars().count() > AROUND_MESSAGE_MAX_CHARS {
                                    let (b, _, _) =
                                        crate::tool_context_ledger::cap_head_tail_with_metadata(
                                            &clean,
                                            AROUND_MESSAGE_MAX_CHARS,
                                        );
                                    (b, true)
                                } else {
                                    (clean, false)
                                };
                            json!({
                                "message_id": m.id,
                                "role": m.role.as_str(),
                                "agent_id": m.agent_id,
                                "created_at": m.created_at,
                                "is_target": m.id == target_msg_id,
                                "truncated": truncated,
                                "body": body,
                            })
                        })
                        .collect();
                    (
                        true,
                        json!({
                            "ok": true,
                            "mode": "around_message",
                            "target_message_id": target_msg_id,
                            "messages": formatted,
                        }),
                    )
                }
                Ok(None) => (
                    false,
                    json!({ "error": format!("message `{target_msg_id}` not found in this thread") }),
                ),
                Err(err) => (
                    false,
                    json!({ "error": format!("failed to read message window: {err}") }),
                ),
            },
            Err(err) => (
                false,
                json!({ "error": format!("store unavailable: {err}") }),
            ),
        };
    }

    let query_text = query.unwrap_or_default();
    let scope = arguments
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("all");
    let (search_messages, search_tools) = match scope {
        "all" => (true, true),
        "messages" => (true, false),
        "tools" => (false, true),
        other => {
            return (
                false,
                json!({ "error": format!("invalid `scope` `{other}` (expected all | messages | tools)") }),
            );
        }
    };
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_SEARCH_LIMIT))
        .unwrap_or(DEFAULT_SEARCH_LIMIT);
    let before_message_id = arguments
        .get("before_message_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let q_for_store = query_text.clone();
    let res = sqlite.submit(move |store| {
        let msg_hits: Vec<ThreadHistoryMessageHit> = if search_messages {
            store.search_thread_messages_archive(
                &thread_owned,
                &q_for_store,
                before_message_id.as_deref(),
                limit,
            )?
        } else {
            Vec::new()
        };
        let tool_hits: Vec<ThreadHistoryToolHit> = if search_tools {
            store.search_thread_tool_archive(&thread_owned, &agent_owned, &q_for_store, limit)?
        } else {
            Vec::new()
        };
        Ok((msg_hits, tool_hits))
    });

    match res {
        Ok(fut) => match fut.await {
            Ok((msg_hits, tool_hits)) => {
                let messages_json: Vec<Value> = msg_hits
                    .into_iter()
                    .map(|hit| {
                        let clean = scrub(&hit.body, redactor);
                        let excerpt =
                            bounded_excerpt(&clean, &query_text, MESSAGE_EXCERPT_MAX_CHARS);
                        json!({
                            "message_id": hit.message_id,
                            "role": hit.role.as_str(),
                            "agent_id": hit.agent_id,
                            "created_at": hit.created_at,
                            "archived_before_watermark": hit.archived_before_watermark,
                            "excerpt": excerpt,
                        })
                    })
                    .collect();
                let tools_json: Vec<Value> = tool_hits
                    .into_iter()
                    .map(|hit| {
                        let args_clean = scrub(&hit.arguments_preview, redactor);
                        let summary_clean =
                            hit.result_summary.as_deref().map(|s| scrub(s, redactor));
                        json!({
                            "seq": hit.seq,
                            "tool_name": hit.tool_name,
                            "outcome": hit.outcome,
                            "ok": hit.ok,
                            "created_at": hit.created_at,
                            "arguments_preview": args_clean,
                            "result_summary": summary_clean,
                            "edited_paths": hit.edited_paths,
                        })
                    })
                    .collect();
                (
                    true,
                    json!({
                        "ok": true,
                        "mode": "search",
                        "query": query_text,
                        "scope": scope,
                        "message_hits_count": messages_json.len(),
                        "tool_hits_count": tools_json.len(),
                        "message_hits": messages_json,
                        "tool_hits": tools_json,
                    }),
                )
            }
            Err(err) => (
                false,
                json!({ "error": format!("history search failed: {err}") }),
            ),
        },
        Err(err) => (
            false,
            json!({ "error": format!("store unavailable: {err}") }),
        ),
    }
}
