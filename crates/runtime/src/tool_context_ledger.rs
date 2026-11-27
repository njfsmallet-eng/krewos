//! Compact durable tool execution ledger, structured approval-result bounding, and active
//! continuation coalescing.
//!
//! Keeps multi-step `shell_exec` approval loops from polluting the chat transcript as fake human
//! messages and gives the model an authoritative, Vault-scrubbed, token-bounded record of tools
//! actually executed across turns (especially native file writes and edits).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::permissions::WorkspaceEditJournalRow;
use crate::store::{ToolAuditDecision, ToolAuditOutcome, ToolAuditRow};
use crate::vault::VaultRedactor;
use crate::workspace_tools::{
    EDIT_FILE_TOOL_NAME, LIST_FILES_TOOL_NAME, LSP_TOOL_NAME, READ_FILE_TOOL_NAME,
    SEARCH_FILES_TOOL_NAME, WRITE_FILE_TOOL_NAME,
};

/// Runtime system block prefix for the verified tool execution ledger (placed in the KV-cache-safe
/// dynamic tail after the transcript; clearly marked as system metadata, not a user message).
pub const VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX: &str = "[KrewOS runtime state — system metadata, NOT a user message]\nVerified tool execution log for this conversation (runtime-recorded from SQLite audit & workspace journal — authoritative proof of tools already executed in prior turns and earlier steps of the current task; do NOT repeat already-completed file writes or commands unless explicitly asked):\n";

/// Maximum finalized tool executions rendered into the verified tool ledger per turn.
pub const MAX_TOOL_LEDGER_ENTRIES: usize = 24;

/// Soft UTF-8 character budget for the rendered verified tool ledger system block.
pub const TOOL_LEDGER_MAX_CHARS: usize = 4_000;

/// Maximum UTF-8 characters stored in `tool_audit_log.result_summary`.
pub const TOOL_AUDIT_RESULT_SUMMARY_MAX_CHARS: usize = 360;

/// Maximum UTF-8 characters kept per stream (`stdout`/`stderr`) in an approved tool result JSON.
pub const APPROVED_TOOL_STREAM_MAX_CHARS: usize = 3_200;

/// Overall UTF-8 character safety cap for a serialized approved tool result payload.
pub const APPROVED_TOOL_RESULT_MAX_CHARS: usize = 4_000;

/// Maximum UTF-8 characters kept per earlier continuation entry when coalescing an active task.
pub const ACTIVE_CONTINUATION_PRIOR_ITEM_MAX_CHARS: usize = 360;

/// Maximum total UTF-8 characters spent on earlier continuation entries inside a coalesced block.
pub const ACTIVE_CONTINUATION_PRIOR_TOTAL_MAX_CHARS: usize = 5_000;

/// Cap `text` to at most `max_chars` (UTF-8 scalar safe) while preserving BOTH head (~55%) and
/// tail (~45%) and embedding explicit omission volume metadata.
///
/// Returns `(bounded_text, total_chars, omitted_chars)`. When `total_chars <= max_chars`, returns
/// `text` verbatim with `omitted_chars = 0`.
pub fn cap_head_tail_with_metadata(text: &str, max_chars: usize) -> (String, usize, usize) {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return (text.to_string(), total_chars, 0);
    }

    // Reserve space for the explicit truncation marker so the final text stays concise and clear.
    let min_marker_overhead = 110usize;
    if max_chars <= min_marker_overhead + 16 {
        let kept_n = max_chars.saturating_sub(32).max(1).min(total_chars);
        let head: String = text.chars().take(kept_n).collect();
        let omitted_chars = total_chars.saturating_sub(kept_n);
        let omitted_bytes = text.len().saturating_sub(head.len());
        return (
            format!(
                "{head}\n[... truncated {omitted_chars} of {total_chars} chars ({omitted_bytes} bytes) ...]"
            ),
            total_chars,
            omitted_chars,
        );
    }

    let content_budget = max_chars.saturating_sub(min_marker_overhead);
    let mut head_n = ((content_budget * 55) / 100).max(1).min(total_chars);
    let mut tail_n = content_budget
        .saturating_sub(head_n)
        .min(total_chars.saturating_sub(head_n));

    loop {
        let head: String = text.chars().take(head_n).collect();
        let tail: String = text
            .chars()
            .skip(total_chars.saturating_sub(tail_n))
            .collect();
        let omitted_chars = total_chars.saturating_sub(head_n + tail_n);
        let omitted_bytes = text.len().saturating_sub(head.len() + tail.len());
        let marker = format!(
            "\n[... truncated {omitted_chars} of {total_chars} chars ({omitted_bytes} bytes); kept head {head_n} + tail {tail_n} chars ...]\n"
        );
        let candidate = format!("{head}{marker}{tail}");
        if candidate.chars().count() <= max_chars || head_n + tail_n <= 2 {
            return (candidate, total_chars, omitted_chars);
        }
        if head_n > tail_n {
            head_n = head_n.saturating_sub(1);
        } else {
            tail_n = tail_n.saturating_sub(1);
        }
    }
}

/// Scrub an approved tool result through `redactor` and bound oversized fields **inside the JSON
/// object** using head+tail preservation + explicit omission metadata, so `exit_code`, `stderr`,
/// `timed_out`, `truncated`, and chained-command tails are never silently chopped off.
pub fn format_bounded_approved_tool_result(raw_val: &Value, redactor: &VaultRedactor) -> String {
    let mut val = if redactor.is_empty() {
        raw_val.clone()
    } else {
        redactor.redact_json_value(raw_val)
    };

    if let Some(obj) = val.as_object_mut() {
        let string_keys: Vec<String> = obj
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|_| k.clone()))
            .collect();
        let mut any_truncated = false;
        let mut metadata_additions: Vec<(String, Value)> = Vec::new();
        for key in string_keys {
            let Some(current) = obj.get(&key).and_then(Value::as_str) else {
                continue;
            };
            let (bounded, total_chars, omitted_chars) =
                cap_head_tail_with_metadata(current, APPROVED_TOOL_STREAM_MAX_CHARS);
            if omitted_chars > 0 {
                any_truncated = true;
                obj.insert(key.clone(), Value::String(bounded));
                metadata_additions.push((format!("{key}_total_chars"), json!(total_chars)));
                metadata_additions.push((format!("{key}_omitted_chars"), json!(omitted_chars)));
            }
        }
        if any_truncated {
            obj.insert("truncated".to_string(), Value::Bool(true));
            for (k, v) in metadata_additions {
                obj.entry(k).or_insert(v);
            }
        }
    }

    let serialized = val.to_string();
    if serialized.chars().count() <= APPROVED_TOOL_RESULT_MAX_CHARS {
        return serialized;
    }

    // If a non-stream JSON object (e.g. deep MCP structure) still exceeds the safety cap,
    // shrink remaining large string fields tighter before falling back to head+tail with metadata.
    if let Some(obj) = val.as_object_mut() {
        let mut shrunk = false;
        let string_keys: Vec<String> = obj
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|_| k.clone()))
            .collect();
        for key in string_keys {
            let Some(current) = obj.get(&key).and_then(Value::as_str) else {
                continue;
            };
            if current.chars().count() > 1_200 {
                let (bounded, total_chars, omitted_chars) =
                    cap_head_tail_with_metadata(current, 1_200);
                if omitted_chars > 0 {
                    shrunk = true;
                    obj.insert(key.clone(), Value::String(bounded));
                    obj.entry(format!("{key}_total_chars"))
                        .or_insert_with(|| json!(total_chars));
                    obj.entry(format!("{key}_omitted_chars"))
                        .or_insert_with(|| json!(omitted_chars));
                    obj.insert("truncated".to_string(), Value::Bool(true));
                }
            }
        }
        if shrunk {
            let reserialized = val.to_string();
            if reserialized.chars().count() <= APPROVED_TOOL_RESULT_MAX_CHARS {
                return reserialized;
            }
            let (bounded, _, _) =
                cap_head_tail_with_metadata(&reserialized, APPROVED_TOOL_RESULT_MAX_CHARS);
            return bounded;
        }
    }

    let (bounded, _, _) = cap_head_tail_with_metadata(&serialized, APPROVED_TOOL_RESULT_MAX_CHARS);
    bounded
}

fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    if max_chars <= 24 {
        let head: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        return format!("{head}…");
    }
    let head_n = (max_chars * 60) / 100;
    let tail_n = max_chars.saturating_sub(head_n + 5);
    let total = flat.chars().count();
    let head: String = flat.chars().take(head_n).collect();
    let tail: String = flat.chars().skip(total.saturating_sub(tail_n)).collect();
    format!("{head} ... {tail}")
}

fn short_rev(rev: &str) -> &str {
    let trimmed = rev.trim();
    let end = trimmed.floor_char_boundary(trimmed.len().min(8));
    &trimmed[..end]
}

fn scrub_str(raw: &str, redactor: &VaultRedactor) -> String {
    if redactor.is_empty() {
        raw.to_string()
    } else {
        redactor.redact_text(raw)
    }
}

/// Produce a concise, deterministic, Vault-scrubbed summary of one finished tool execution for
/// persistence in `tool_audit_log.result_summary`.
pub fn summarize_tool_execution_for_audit(
    tool_name: &str,
    arguments: &Value,
    ok: bool,
    result_json: &Value,
    redactor: &VaultRedactor,
) -> String {
    let scrubbed_result = if redactor.is_empty() {
        result_json.clone()
    } else {
        redactor.redact_json_value(result_json)
    };
    let scrubbed_args = if redactor.is_empty() {
        arguments.clone()
    } else {
        redactor.redact_json_value(arguments)
    };

    let raw = match tool_name {
        WRITE_FILE_TOOL_NAME | EDIT_FILE_TOOL_NAME => {
            summarize_workspace_mutation_result(tool_name, &scrubbed_args, ok, &scrubbed_result)
        }
        READ_FILE_TOOL_NAME => {
            let path = scrubbed_result
                .get("path")
                .or_else(|| scrubbed_args.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("path={path:?} error={err}")
            } else {
                let start = scrubbed_result.get("start_line").and_then(Value::as_u64);
                let end = scrubbed_result.get("end_line").and_then(Value::as_u64);
                let total = scrubbed_result.get("total_lines").and_then(Value::as_u64);
                match (start, end, total) {
                    (Some(s), Some(e), Some(t)) => format!("read {path:?} lines {s}..{e}/{t}"),
                    _ => format!("read {path:?}"),
                }
            }
        }
        LIST_FILES_TOOL_NAME => {
            let path = scrubbed_result
                .get("path")
                .or_else(|| scrubbed_args.get("path"))
                .and_then(Value::as_str)
                .unwrap_or(".");
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("path={path:?} error={err}")
            } else {
                let count = scrubbed_result
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                let trunc = scrubbed_result
                    .get("truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if trunc {
                    format!("listed {path:?} ({count} entries, truncated)")
                } else {
                    format!("listed {path:?} ({count} entries)")
                }
            }
        }
        SEARCH_FILES_TOOL_NAME => {
            let query = scrubbed_args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("query={:?} error={err}", single_line_preview(query, 60))
            } else {
                let count = scrubbed_result
                    .get("matches")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                format!("query={:?} matches={count}", single_line_preview(query, 60))
            }
        }
        LSP_TOOL_NAME => {
            let op = scrubbed_args
                .get("operation")
                .and_then(Value::as_str)
                .unwrap_or("op");
            let path = scrubbed_args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("{op} {path:?} error={err}")
            } else {
                format!("{op} {path:?} ok")
            }
        }
        crate::shell_exec::SHELL_EXEC_TOOL_NAME => summarize_shell_exec_result(&scrubbed_result),
        crate::thread_history_tool::SEARCH_THREAD_HISTORY_TOOL_NAME => {
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("error={err}")
            } else if let Some(target) = scrubbed_result
                .get("target_message_id")
                .and_then(Value::as_str)
            {
                let count = scrubbed_result
                    .get("messages")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                format!("read {count} message(s) around {target:?}")
            } else {
                let query = scrubbed_args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let m_hits = scrubbed_result
                    .get("message_hits_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_hits = scrubbed_result
                    .get("tool_hits_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                format!(
                    "query={:?} hits={m_hits} msg, {t_hits} tool",
                    single_line_preview(query, 60)
                )
            }
        }
        crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME => {
            if !ok {
                let err = scrubbed_result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                format!("error={}", single_line_preview(err, 120))
            } else {
                let mode = scrubbed_result
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("read");
                let cid = scrubbed_result
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("*");
                format!("archive {mode} call_id={cid:?}")
            }
        }
        _ => {
            if !ok {
                if let Some(err) = scrubbed_result.get("error").and_then(Value::as_str) {
                    format!("error={}", single_line_preview(err, 160))
                } else {
                    single_line_preview(&scrubbed_result.to_string(), 180)
                }
            } else if let Some(text) = scrubbed_result.get("text").and_then(Value::as_str) {
                single_line_preview(text, 180)
            } else {
                single_line_preview(&scrubbed_result.to_string(), 180)
            }
        }
    };

    let final_scrubbed = scrub_str(&raw, redactor);
    if final_scrubbed.chars().count() <= TOOL_AUDIT_RESULT_SUMMARY_MAX_CHARS {
        final_scrubbed
    } else {
        let (bounded, _, _) =
            cap_head_tail_with_metadata(&final_scrubbed, TOOL_AUDIT_RESULT_SUMMARY_MAX_CHARS);
        bounded
    }
}

fn summarize_workspace_mutation_result(
    tool_name: &str,
    args: &Value,
    ok: bool,
    result: &Value,
) -> String {
    if !ok {
        let path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let err = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("failed");
        return if path.is_empty() {
            format!("error={}", single_line_preview(err, 160))
        } else {
            format!("path={path:?} error={}", single_line_preview(err, 140))
        };
    }

    if let Some(entries) = result.get("journal_entries").and_then(Value::as_array)
        && !entries.is_empty()
    {
        let parts: Vec<String> = entries
            .iter()
            .take(4)
            .map(|e| {
                let path = e.get("path").and_then(Value::as_str).unwrap_or("?");
                let existed = e
                    .get("existed_before")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let action = if !existed {
                    "created"
                } else if tool_name == WRITE_FILE_TOOL_NAME {
                    "overwrote"
                } else {
                    "edited"
                };
                let added = e.get("added_lines").and_then(Value::as_u64).unwrap_or(0);
                let removed = e.get("removed_lines").and_then(Value::as_u64).unwrap_or(0);
                let rev = e
                    .get("after_rev")
                    .and_then(Value::as_str)
                    .map(short_rev)
                    .unwrap_or("");
                if rev.is_empty() {
                    format!("{action} {path:?} (+{added}/-{removed})")
                } else {
                    format!("{action} {path:?} (+{added}/-{removed}, rev={rev})")
                }
            })
            .collect();
        let extra = entries.len().saturating_sub(parts.len());
        return if extra > 0 {
            format!("{} (+{extra} more file(s))", parts.join(", "))
        } else {
            parts.join(", ")
        };
    }

    let path = result
        .get("path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("?");
    let created = result
        .get("created")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let action = if created {
        "created"
    } else if tool_name == WRITE_FILE_TOOL_NAME {
        "wrote"
    } else {
        "edited"
    };
    let rev = result
        .get("rev")
        .or_else(|| result.get("after_rev"))
        .and_then(Value::as_str)
        .map(short_rev)
        .unwrap_or("");
    let bytes = result.get("bytes").and_then(Value::as_u64);
    match (rev.is_empty(), bytes) {
        (false, Some(b)) => format!("{action} {path:?} ({b} bytes, rev={rev})"),
        (false, None) => format!("{action} {path:?} (rev={rev})"),
        (true, Some(b)) => format!("{action} {path:?} ({b} bytes)"),
        (true, None) => format!("{action} {path:?}"),
    }
}

fn summarize_shell_exec_result(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(code) = result.get("exit_code").and_then(Value::as_i64) {
        parts.push(format!("exit={code}"));
    } else if let Some(sig) = result.get("signal").and_then(Value::as_i64) {
        parts.push(format!("signal={sig}"));
    }
    if result.get("timed_out").and_then(Value::as_bool) == Some(true) {
        parts.push("timed_out=true".to_string());
    }
    if let Some(err) = result.get("error").and_then(Value::as_str) {
        parts.push(format!("error={}", single_line_preview(err, 120)));
    }
    let stdout = result.get("stdout").and_then(Value::as_str).unwrap_or("");
    let stderr = result.get("stderr").and_then(Value::as_str).unwrap_or("");
    let truncated = result
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !stdout.trim().is_empty() {
        let total = result
            .get("stdout_total_chars")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or_else(|| stdout.chars().count());
        let suffix = if truncated {
            format!(" ({total} chars, truncated)")
        } else {
            String::new()
        };
        parts.push(format!(
            "stdout={:?}{suffix}",
            single_line_preview(stdout, 110)
        ));
    }
    if !stderr.trim().is_empty() {
        parts.push(format!("stderr={:?}", single_line_preview(stderr, 80)));
    }
    if parts.is_empty() {
        "completed".to_string()
    } else {
        parts.join(", ")
    }
}

fn is_ledger_excluded_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        crate::agent_silence::STAY_SILENT_TOOL_NAME
            | crate::agent_peer_pm::SEND_TO_AGENT_TOOL_NAME
            | crate::agent_dm::SEND_DM_TO_USER_TOOL_NAME
            | crate::working_plan::UPDATE_PLAN_TOOL_NAME
            | crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME
    )
}

fn is_archive_excluded_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        crate::agent_silence::STAY_SILENT_TOOL_NAME
            | crate::agent_peer_pm::SEND_TO_AGENT_TOOL_NAME
            | crate::agent_dm::SEND_DM_TO_USER_TOOL_NAME
            | crate::working_plan::UPDATE_PLAN_TOOL_NAME
            | crate::thread_history_tool::SEARCH_THREAD_HISTORY_TOOL_NAME
            | crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME
            | crate::vault::REQUEST_SECRET_TOOL_NAME
    )
}

/// Construct a Vault-scrubbed [`crate::store::NewToolArchive`] for a finalized tool execution.
///
/// Returns `None` for coordination/meta tools (`update_plan`, `read_tool_archive`, `stay_silent`,
/// etc.), deduplicated cache hits, or calls without a thread scope.
#[allow(clippy::too_many_arguments)]
pub fn build_tool_archive_entry(
    thread_id: Option<&str>,
    turn_id: Option<&str>,
    agent_id: &str,
    call_id: &str,
    tool_name: &str,
    arguments: &Value,
    ok: bool,
    timed_out: bool,
    result_json: &Value,
    shell_archive_capture: Option<&(String, bool, Option<i32>, bool)>,
    redactor: &VaultRedactor,
) -> Option<crate::store::NewToolArchive> {
    let tid = thread_id?.trim();
    if tid.is_empty()
        || call_id.trim().is_empty()
        || is_archive_excluded_tool(tool_name)
        || result_json.get("deduplicated").and_then(Value::as_bool) == Some(true)
        || result_json.get("status").and_then(Value::as_str) == Some("awaiting_approval")
    {
        return None;
    }

    let is_mutating = crate::permissions::impact::is_tool_call_mutating(tool_name, arguments);
    let cmd_digest = if tool_name == crate::shell_exec::SHELL_EXEC_TOOL_NAME {
        arguments
            .get("command")
            .and_then(Value::as_str)
            .and_then(crate::permissions::impact::canonical_readonly_probe_digest)
    } else {
        None
    };

    let (raw_unscrubbed, truncated, exit_code, effective_timed_out) =
        if tool_name == crate::shell_exec::SHELL_EXEC_TOOL_NAME {
            if let Some((arch_text, arch_trunc, arch_exit, arch_to)) = shell_archive_capture {
                (
                    arch_text.clone(),
                    *arch_trunc,
                    *arch_exit,
                    timed_out || *arch_to,
                )
            } else {
                let out = result_json
                    .get("stdout")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let err = result_json
                    .get("stderr")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let combined = match (out.is_empty(), err.is_empty()) {
                    (false, true) => out.to_string(),
                    (true, false) => format!("[stderr]\n{err}"),
                    (false, false) => format!("{out}\n[stderr]\n{err}"),
                    (true, true) => String::new(),
                };
                let exit = result_json
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|c| i32::try_from(c).ok());
                let trunc = result_json
                    .get("truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let to = timed_out
                    || result_json
                        .get("timed_out")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                (combined, trunc, exit, to)
            }
        } else if let Some(text) = result_json.get("text").and_then(Value::as_str) {
            (text.to_string(), false, None, timed_out)
        } else if let Some(content) = result_json.get("content").and_then(Value::as_str) {
            let trunc = result_json
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (content.to_string(), trunc, None, timed_out)
        } else {
            (result_json.to_string(), false, None, timed_out)
        };

    let scrubbed_output = scrub_str(&raw_unscrubbed, redactor);
    Some(crate::store::NewToolArchive {
        call_id: call_id.trim().to_string(),
        thread_id: tid.to_string(),
        agent_id: agent_id.to_string(),
        turn_id: turn_id.map(str::to_string),
        audit_seq: None,
        tool_name: tool_name.to_string(),
        cmd_digest,
        is_mutating,
        ok,
        exit_code,
        timed_out: effective_timed_out,
        raw_output: scrubbed_output,
        truncated,
    })
}

/// Filter `workspace_edit_journal` rows to those created strictly after a `StoreTimestamp` watermark
/// (or within `[after_ts, through_ts]` when building a compaction excerpt).
pub fn filter_journal_rows_by_timestamp_window(
    rows: &[WorkspaceEditJournalRow],
    after_ts: Option<&str>,
    through_ts: Option<&str>,
) -> Vec<WorkspaceEditJournalRow> {
    let after_ms = after_ts
        .and_then(crate::clock::StoreTimestamp::parse)
        .map(|ts| crate::clock::unix_millis(ts.to_system_time()));
    let through_ms = through_ts
        .and_then(crate::clock::StoreTimestamp::parse)
        .map(|ts| crate::clock::unix_millis(ts.to_system_time()));
    rows.iter()
        .filter(|row| {
            after_ms.is_none_or(|min_ms| row.created_at_ms > min_ms)
                && through_ms.is_none_or(|max_ms| row.created_at_ms <= max_ms)
        })
        .cloned()
        .collect()
}

fn is_mutation_tool(tool_name: &str) -> bool {
    matches!(tool_name, WRITE_FILE_TOOL_NAME | EDIT_FILE_TOOL_NAME)
}

fn compact_arg_descriptor(tool_name: &str, arguments_json: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(arguments_json) else {
        return single_line_preview(arguments_json, 80);
    };
    match tool_name {
        crate::shell_exec::SHELL_EXEC_TOOL_NAME => val
            .get("command")
            .and_then(Value::as_str)
            .map(|c| format!("cmd={:?}", single_line_preview(c, 90)))
            .unwrap_or_default(),
        WRITE_FILE_TOOL_NAME | EDIT_FILE_TOOL_NAME | READ_FILE_TOOL_NAME | LIST_FILES_TOOL_NAME => {
            if let Some(path) = val.get("path").and_then(Value::as_str) {
                format!("path={path:?}")
            } else if let Some(files) = val.get("files").and_then(Value::as_array) {
                let names: Vec<&str> = files
                    .iter()
                    .take(3)
                    .filter_map(|f| f.get("path").and_then(Value::as_str))
                    .collect();
                format!("files={names:?}")
            } else {
                String::new()
            }
        }
        SEARCH_FILES_TOOL_NAME => val
            .get("query")
            .and_then(Value::as_str)
            .map(|q| format!("query={:?}", single_line_preview(q, 60)))
            .unwrap_or_default(),
        LSP_TOOL_NAME => {
            let op = val.get("operation").and_then(Value::as_str).unwrap_or("");
            let path = val.get("path").and_then(Value::as_str).unwrap_or("");
            format!("{op} {path:?}").trim().to_string()
        }
        crate::terminal::TERMINAL_TOOL_NAME => val
            .get("action")
            .and_then(Value::as_str)
            .map(|a| format!("action={a}"))
            .unwrap_or_default(),
        _ => {
            let preview = single_line_preview(arguments_json, 80);
            if preview == "{}" {
                String::new()
            } else {
                preview
            }
        }
    }
}

fn format_journal_entries_for_call(entries: &[&WorkspaceEditJournalRow]) -> String {
    let parts: Vec<String> = entries
        .iter()
        .take(4)
        .map(|e| {
            let action = if !e.existed_before {
                "created"
            } else if e.tool_name == WRITE_FILE_TOOL_NAME {
                "overwrote"
            } else {
                "edited"
            };
            let reverted = if e.reverted_at_ms.is_some() {
                " [REVERTED by operator]"
            } else {
                ""
            };
            format!(
                "{action} {:?} (+{}/-{}, rev={}){reverted}",
                e.path,
                e.added_lines,
                e.removed_lines,
                short_rev(&e.after_rev)
            )
        })
        .collect();
    let extra = entries.len().saturating_sub(parts.len());
    if extra > 0 {
        format!("{} (+{extra} more file(s))", parts.join(", "))
    } else {
        parts.join(", ")
    }
}

/// Render finalized `tool_audit_log` + `workspace_edit_journal` rows into a compact, deterministic,
/// Vault-scrubbed leading system section.
///
/// Prioritizes file mutations (`write_file`, `edit_file`) and most recent executions when trimming
/// to fit `(max_entries, max_chars)`.
pub fn render_verified_tool_ledger(
    audit_rows: &[ToolAuditRow],
    journal_rows: &[WorkspaceEditJournalRow],
    redactor: &VaultRedactor,
    max_entries: usize,
    max_chars: usize,
) -> Option<String> {
    if max_entries == 0 || max_chars <= VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX.len() + 32 {
        return None;
    }

    let mut journal_by_call: HashMap<&str, Vec<&WorkspaceEditJournalRow>> = HashMap::new();
    for entry in journal_rows {
        journal_by_call
            .entry(entry.call_id.as_str())
            .or_default()
            .push(entry);
    }

    struct LedgerItem {
        line: String,
        is_mutation: bool,
    }

    let mut items: Vec<LedgerItem> = Vec::new();
    for row in audit_rows {
        if is_ledger_excluded_tool(&row.tool_name) {
            continue;
        }
        if matches!(
            row.outcome,
            ToolAuditOutcome::Pending | ToolAuditOutcome::AwaitingApproval
        ) {
            continue;
        }
        let status = match (row.outcome, row.ok) {
            (ToolAuditOutcome::Executed, Some(false)) | (ToolAuditOutcome::Failed, _) => "failed",
            (ToolAuditOutcome::Executed, _) => {
                if row.decision == ToolAuditDecision::Asked {
                    "ok (approved)"
                } else {
                    "ok"
                }
            }
            (ToolAuditOutcome::TimedOut, _) => "timed_out",
            (ToolAuditOutcome::Interrupted, _) => "interrupted",
            (ToolAuditOutcome::RejectedByUser, _) => "rejected_by_operator",
            (ToolAuditOutcome::Refused, _) => "refused",
            (ToolAuditOutcome::Pending | ToolAuditOutcome::AwaitingApproval, _) => continue,
        };
        let arg_desc = compact_arg_descriptor(&row.tool_name, &row.arguments_json);
        let call_journals = journal_by_call.get(row.call_id.as_str());
        let detail = if let Some(j_entries) = call_journals
            && !j_entries.is_empty()
        {
            format_journal_entries_for_call(j_entries)
        } else if let Some(summary) = row
            .result_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            summary.to_string()
        } else if let Some(reason) = row
            .refuse_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("reason={}", single_line_preview(reason, 120))
        } else {
            String::new()
        };

        let mut line = format!("- [{}] {}", row.tool_name, status);
        if !arg_desc.is_empty() {
            line.push_str(" | ");
            line.push_str(&arg_desc);
        }
        if !detail.is_empty() {
            line.push_str(" | ");
            line.push_str(&detail);
        }
        let scrubbed_line = scrub_str(&line, redactor);
        let is_mutation =
            is_mutation_tool(&row.tool_name) || call_journals.is_some_and(|v| !v.is_empty());
        items.push(LedgerItem {
            line: scrubbed_line,
            is_mutation,
        });
    }

    if items.is_empty() {
        return None;
    }

    let total_items = items.len();
    let mut keep = vec![true; total_items];

    // 1. Enforce `max_entries` by dropping oldest non-mutation items first, then oldest mutations.
    let mut kept_count = total_items;
    if kept_count > max_entries {
        for i in 0..total_items {
            if kept_count <= max_entries {
                break;
            }
            if !items[i].is_mutation {
                keep[i] = false;
                kept_count -= 1;
            }
        }
        for flag in &mut keep {
            if kept_count <= max_entries {
                break;
            }
            if *flag {
                *flag = false;
                kept_count -= 1;
            }
        }
    }

    let render_kept = |flags: &[bool]| -> String {
        let omitted = flags.iter().filter(|&&f| !f).count();
        let mut out = String::from(VERIFIED_TOOL_LEDGER_SYSTEM_PREFIX);
        if omitted > 0 {
            out.push_str(&format!("(... {omitted} earlier tool call(s) omitted)\n"));
        }
        for (idx, item) in items.iter().enumerate() {
            if flags[idx] {
                out.push_str(&item.line);
                out.push('\n');
            }
        }
        out.trim_end().to_string()
    };

    // 2. Enforce `max_chars` by dropping oldest non-mutation items first, then oldest mutations,
    //    always keeping at least the most recent item if it fits.
    let mut rendered = render_kept(&keep);
    if rendered.chars().count() > max_chars {
        for pass_mutations in [false, true] {
            for i in 0..total_items {
                if rendered.chars().count() <= max_chars {
                    break;
                }
                if keep[i] && items[i].is_mutation == pass_mutations && kept_count > 1 {
                    keep[i] = false;
                    kept_count -= 1;
                    rendered = render_kept(&keep);
                }
            }
        }
    }

    if rendered.chars().count() > max_chars {
        let (bounded, _, _) = cap_head_tail_with_metadata(&rendered, max_chars);
        Some(bounded)
    } else {
        Some(rendered)
    }
}

/// Strip the repetitive live-resume instruction footer from an older continuation message so
/// coalesced prior steps stay compact and do not repeat imperative boilerplate.
fn compact_prior_continuation_body(body: &str) -> String {
    let trimmed = body.trim();
    let without_brackets = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let stripped_footer = without_brackets
        .split_once(" Continue the task from this result")
        .map(|(head, _)| head.trim())
        .unwrap_or(without_brackets);
    let compact = single_line_preview(stripped_footer, ACTIVE_CONTINUATION_PRIOR_ITEM_MAX_CHARS);
    format!("- {compact}")
}

/// Coalesce 1 or more active-task `[Permissions: ...]` / `[Vault: ...]` continuation messages into
/// a single bounded message: earlier steps are condensed into a capped summary list while the
/// latest continuation (which just woke this resume turn) is preserved in full.
pub fn coalesce_active_system_continuations(bodies: &[&str]) -> String {
    let non_empty: Vec<&str> = bodies
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let Some((&latest, prior)) = non_empty.split_last() else {
        return String::new();
    };
    if prior.is_empty() {
        return latest.to_string();
    }

    let mut prior_lines: Vec<String> = prior
        .iter()
        .map(|body| compact_prior_continuation_body(body))
        .collect();
    let mut dropped_prior = 0usize;
    let total_prior_chars =
        |lines: &[String]| -> usize { lines.iter().map(|l| l.chars().count() + 1).sum::<usize>() };
    while prior_lines.len() > 1
        && total_prior_chars(&prior_lines) > ACTIVE_CONTINUATION_PRIOR_TOTAL_MAX_CHARS
    {
        prior_lines.remove(0);
        dropped_prior += 1;
    }

    let mut out = String::new();
    out.push_str("[Earlier approved/resolved actions in this active task (already executed — do NOT repeat):\n");
    if dropped_prior > 0 {
        out.push_str(&format!(
            "(... {dropped_prior} earlier step(s) omitted; see Verified tool execution log in system prompt)\n"
        ));
    }
    for line in &prior_lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("]\n\n");
    out.push_str(latest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_head_tail_preserves_head_tail_and_exact_omission_metadata() {
        let raw = format!("HEAD-START-{}-TAIL-END", "x".repeat(5_000));
        let (capped, total, omitted) = cap_head_tail_with_metadata(&raw, 600);
        assert_eq!(total, raw.chars().count());
        assert!(omitted > 4_000);
        assert!(capped.chars().count() <= 600);
        assert!(capped.starts_with("HEAD-START-"));
        assert!(capped.ends_with("-TAIL-END"));
        assert!(capped.contains(&format!("truncated {omitted} of {total} chars")));
        assert!(capped.contains("kept head"));
        assert!(capped.contains("tail"));
    }

    #[test]
    fn approved_tool_result_keeps_valid_json_and_tail_for_chained_shell_output() {
        let big_stdout = format!(
            "CMD1_BEGIN\n{}\nCMD2_FINAL_MARKER: OK-42",
            "line-output-data\n".repeat(400)
        );
        let raw = json!({
            "exit_code": 0,
            "signal": null,
            "stdout": big_stdout,
            "stderr": "",
            "timed_out": false,
            "truncated": false
        });
        let formatted = format_bounded_approved_tool_result(&raw, &VaultRedactor::new(&[]));
        let parsed: Value = serde_json::from_str(&formatted).expect("output must stay valid JSON");
        assert_eq!(parsed["exit_code"], json!(0));
        assert_eq!(parsed["timed_out"], json!(false));
        assert_eq!(parsed["truncated"], json!(true));
        let stdout_str = parsed["stdout"].as_str().expect("stdout string");
        assert!(stdout_str.contains("CMD1_BEGIN"));
        assert!(stdout_str.contains("CMD2_FINAL_MARKER: OK-42"));
        assert!(stdout_str.contains("truncated "));
        assert!(parsed["stdout_total_chars"].as_u64().unwrap_or(0) > 6_000);
        assert!(parsed["stdout_omitted_chars"].as_u64().unwrap_or(0) > 2_000);
    }

    #[test]
    fn verified_tool_ledger_prioritizes_file_mutations_and_marks_reverted() {
        let mut audit = Vec::new();
        audit.push(ToolAuditRow {
            seq: 1,
            turn_id: Some("t1".into()),
            thread_id: Some("thr1".into()),
            agent_id: "a1".into(),
            call_id: "c-write".into(),
            tool_name: "write_file".into(),
            audit_token: "audit-workspace-tools".into(),
            decision: ToolAuditDecision::Allowed,
            rule_id: None,
            refuse_reason: None,
            outcome: ToolAuditOutcome::Executed,
            ok: Some(true),
            arguments_json: r#"{"path":"NOTES.md"}"#.into(),
            result_summary: Some("created \"NOTES.md\" (+2/-0, rev=12345678)".into()),
            created_at: "2026-01-01T00:00:01Z".into(),
            finished_at: Some("2026-01-01T00:00:01Z".into()),
        });
        for i in 2..=30u64 {
            audit.push(ToolAuditRow {
                seq: i,
                turn_id: Some("t1".into()),
                thread_id: Some("thr1".into()),
                agent_id: "a1".into(),
                call_id: format!("c-sh-{i}"),
                tool_name: "shell_exec".into(),
                audit_token: "audit-shell-exec".into(),
                decision: ToolAuditDecision::Asked,
                rule_id: None,
                refuse_reason: None,
                outcome: ToolAuditOutcome::Executed,
                ok: Some(true),
                arguments_json: format!(r#"{{"command":"echo step-{i}"}}"#),
                result_summary: Some(format!("exit=0, stdout=\"step-{i}\"")),
                created_at: format!("2026-01-01T00:00:{i:02}Z"),
                finished_at: Some(format!("2026-01-01T00:00:{i:02}Z")),
            });
        }
        let journal = vec![WorkspaceEditJournalRow {
            id: "ws-1".into(),
            turn_id: Some("t1".into()),
            thread_id: Some("thr1".into()),
            call_id: "c-write".into(),
            agent_id: "a1".into(),
            tool_name: "write_file".into(),
            path: "NOTES.md".into(),
            existed_before: false,
            before_content: None,
            after_content: None,
            added_lines: 2,
            removed_lines: 0,
            after_rev: "abcdef0123456789".into(),
            reversible: true,
            reverted_at_ms: Some(12345),
            created_at_ms: 1000,
        }];
        let rendered =
            render_verified_tool_ledger(&audit, &journal, &VaultRedactor::new(&[]), 10, 2_000)
                .expect("ledger");
        assert!(rendered.contains("NOTES.md"));
        assert!(rendered.contains("[REVERTED by operator]"));
        assert!(rendered.contains("echo step-30"));
        assert!(rendered.contains("earlier tool call(s) omitted"));
    }

    #[test]
    fn coalesce_active_continuations_condenses_prior_and_keeps_latest_full() {
        let s1 = "[Permissions: operator approved `shell_exec` with arguments {\"command\":\"ls /usr/bin\"}. Execution succeeded: {\"exit_code\":0,\"stdout\":\"bin-data\"}. Continue the task from this result without repeating the executed command; if another command is needed next, invoke `shell_exec` via a real tool call (never write pause text in your reply).]";
        let s2 = "[Permissions: operator approved `shell_exec` with arguments {\"command\":\"cat /etc/services\"}. Execution succeeded: {\"exit_code\":0,\"stdout\":\"services-data\"}. Continue the task from this result without repeating the executed command; if another command is needed next, invoke `shell_exec` via a real tool call (never write pause text in your reply).]";
        let merged = coalesce_active_system_continuations(&[s1, s2]);
        assert!(merged.contains("Earlier approved/resolved actions"));
        assert!(merged.contains("ls /usr/bin"));
        assert!(merged.ends_with(s2));
        // Repetitive footer stripped from s1, kept once in s2:
        assert_eq!(
            merged.matches("Continue the task from this result").count(),
            1
        );
    }
}
