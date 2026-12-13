//! Read-only built-in tool (`read_tool_archive`) for inspecting full out-of-context tool outputs.
//!
//! Strictly scoped to `(thread_id, agent_id)`: lets an agent list recent archived tool outputs or
//! read specific line ranges / regex-or-substring filtered matches from `tool_archives` in ~1 ms
//! with zero `Ask` approval prompts and zero redundant remote infrastructure calls.

use serde_json::{Value, json};

use crate::store_service::SqliteService;
use crate::vault::VaultRedactor;

/// Built-in tool name for reading archived raw tool outputs.
pub const READ_TOOL_ARCHIVE_TOOL_NAME: &str = "read_tool_archive";

/// Audit token recorded in `tool_audit_log` for `read_tool_archive` calls.
pub const TOOL_ARCHIVE_AUDIT_TOKEN: &str = "audit-tool-archive";

/// Static system hint introducing `read_tool_archive` to the model.
pub const TOOL_ARCHIVE_TOOL_SYSTEM_HINT: &str = "Tool output archive (`read_tool_archive`): Full raw outputs of recent tool executions (up to 128 KiB per call, including middle lines omitted by stream truncation or context pruning) are stored in SQLite for this thread under their `call_id`. Whenever an output was truncated or pruned to an archive stub, call `read_tool_archive` with `call_id` (and optional `query` filter or `start_line`/`max_lines` slice) to inspect exact lines locally — NEVER re-run `shell_exec` commands (`aws`, `kubectl`, etc.) just to re-read or filter already-archived output.";

const DEFAULT_LIST_LIMIT: usize = 20;
const MAX_LIST_LIMIT: usize = 40;
const DEFAULT_SLICE_MAX_LINES: usize = 120;
const MAX_SLICE_MAX_LINES: usize = 300;
const DEFAULT_QUERY_CONTEXT_LINES: usize = 2;
const MAX_QUERY_CONTEXT_LINES: usize = 5;
const MAX_QUERY_MATCH_WINDOWS: usize = 40;
const READ_ARCHIVE_MAX_OUTPUT_CHARS: usize = 12_000;

/// OpenAI-compatible `tools[]` declaration for `read_tool_archive`.
pub fn read_tool_archive_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": READ_TOOL_ARCHIVE_TOOL_NAME,
            "description": "Inspect full raw tool outputs archived in SQLite for the current thread (up to 128 KiB per call). Omit `call_id` to list recent archived calls, or pass `call_id` with optional `query` filter or `start_line`/`max_lines` pagination.",
            "parameters": {
                "type": "object",
                "properties": {
                    "call_id": {
                        "type": "string",
                        "description": "Tool `call_id` to inspect (omit to list recent archived tool calls in this thread)."
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive substring or regex pattern to filter matching lines inside `call_id`'s archived output."
                    },
                    "context_lines": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 5,
                        "description": "Surrounding lines before and after each `query` hit (default: 2, max: 5)."
                    },
                    "start_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based starting line when reading a slice without `query` (default: 1)."
                    },
                    "max_lines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 300,
                        "description": "Maximum lines to return in slice mode (default: 120, max: 300)."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 40,
                        "description": "Maximum archive entries returned when listing without `call_id` (default: 20, max: 40)."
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

fn build_line_matcher(query: &str) -> Box<dyn Fn(&str) -> bool> {
    if let Ok(re) = regex::RegexBuilder::new(query)
        .case_insensitive(true)
        .size_limit(256 * 1024)
        .build()
    {
        Box::new(move |line: &str| re.is_match(line))
    } else {
        let lower = query.to_lowercase();
        Box::new(move |line: &str| line.to_lowercase().contains(&lower))
    }
}

/// Execute `read_tool_archive` strictly scoped to `(thread_id, agent_id)`.
pub async fn execute_read_tool_archive_tool(
    sqlite: &SqliteService,
    agent_id: &str,
    thread_id: &str,
    arguments: &Value,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let call_id_opt = arguments
        .get("call_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let thread_owned = thread_id.to_string();
    let agent_owned = agent_id.to_string();

    let Some(call_id) = call_id_opt else {
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, MAX_LIST_LIMIT))
            .unwrap_or(DEFAULT_LIST_LIMIT);
        let res = sqlite
            .submit(move |store| store.list_tool_archives_meta(&thread_owned, &agent_owned, limit));
        return match res {
            Ok(fut) => match fut.await {
                Ok(items) => {
                    let entries: Vec<Value> = items
                        .into_iter()
                        .map(|m| {
                            json!({
                                "call_id": m.call_id,
                                "seq": m.seq,
                                "tool_name": m.tool_name,
                                "ok": m.ok,
                                "exit_code": m.exit_code,
                                "timed_out": m.timed_out,
                                "char_len": m.char_len,
                                "line_count": m.line_count,
                                "truncated": m.truncated,
                                "created_at": m.created_at,
                            })
                        })
                        .collect();
                    (
                        true,
                        json!({
                            "ok": true,
                            "mode": "list",
                            "count": entries.len(),
                            "archives": entries,
                        }),
                    )
                }
                Err(err) => (
                    false,
                    json!({ "error": format!("failed to list tool archives: {err}") }),
                ),
            },
            Err(err) => (
                false,
                json!({ "error": format!("store unavailable: {err}") }),
            ),
        };
    };

    let call_id_lookup = call_id.clone();
    let res = sqlite.submit(move |store| {
        let row = store.get_tool_archive(&thread_owned, &agent_owned, &call_id_lookup)?;
        let recent = if row.is_none() {
            store.list_tool_archives_meta(&thread_owned, &agent_owned, 6)?
        } else {
            Vec::new()
        };
        Ok((row, recent))
    });

    let (row, recent) = match res {
        Ok(fut) => match fut.await {
            Ok(pair) => pair,
            Err(err) => {
                return (
                    false,
                    json!({ "error": format!("failed to read tool archive: {err}") }),
                );
            }
        },
        Err(err) => {
            return (
                false,
                json!({ "error": format!("store unavailable: {err}") }),
            );
        }
    };

    let Some(archive) = row else {
        let available: Vec<String> = recent
            .into_iter()
            .map(|m| format!("{} ({})", m.call_id, m.tool_name))
            .collect();
        return (
            false,
            json!({
                "error": format!("archive `{call_id}` not found in this thread"),
                "recent_call_ids": available,
            }),
        );
    };

    let scrubbed = scrub(&archive.raw_output, redactor);
    let lines: Vec<&str> = scrubbed.lines().collect();
    let total_lines = lines.len();

    if let Some(query) = arguments
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let ctx = arguments
            .get("context_lines")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).min(MAX_QUERY_CONTEXT_LINES))
            .unwrap_or(DEFAULT_QUERY_CONTEXT_LINES);
        let matcher = build_line_matcher(query);

        let mut hit_indices: Vec<usize> = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if matcher(line) {
                hit_indices.push(idx);
            }
        }
        let total_matching_lines = hit_indices.len();

        // Merge overlapping `[idx - ctx, idx + ctx]` windows up to MAX_QUERY_MATCH_WINDOWS.
        let mut windows: Vec<(usize, usize)> = Vec::new();
        for &idx in &hit_indices {
            let start = idx.saturating_sub(ctx);
            let end = (idx + ctx + 1).min(total_lines);
            if let Some(last) = windows.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
                continue;
            }
            if windows.len() >= MAX_QUERY_MATCH_WINDOWS {
                break;
            }
            windows.push((start, end));
        }

        let mut rendered = String::new();
        let mut rendered_chars = 0usize;
        let mut omitted_windows = false;
        for (w_idx, (start, end)) in windows.iter().copied().enumerate() {
            if w_idx > 0 {
                rendered.push_str("---\n");
                rendered_chars += 4;
            }
            for (offset, line) in lines[start..end].iter().enumerate() {
                let line_no = start + offset + 1;
                let entry = format!("{line_no}: {line}\n");
                let entry_chars = entry.chars().count();
                if rendered_chars + entry_chars > READ_ARCHIVE_MAX_OUTPUT_CHARS {
                    omitted_windows = true;
                    break;
                }
                rendered.push_str(&entry);
                rendered_chars += entry_chars;
            }
            if omitted_windows {
                break;
            }
        }

        return (
            true,
            json!({
                "ok": true,
                "mode": "query",
                "call_id": archive.meta.call_id,
                "tool_name": archive.meta.tool_name,
                "exit_code": archive.meta.exit_code,
                "total_lines": total_lines,
                "matching_lines_count": total_matching_lines,
                "truncated": omitted_windows || archive.meta.truncated,
                "matches": rendered.trim_end(),
            }),
        );
    }

    let start_line = arguments
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).max(1))
        .unwrap_or(1);
    let max_lines = arguments
        .get("max_lines")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_SLICE_MAX_LINES))
        .unwrap_or(DEFAULT_SLICE_MAX_LINES);

    if total_lines == 0 || start_line > total_lines {
        return (
            true,
            json!({
                "ok": true,
                "mode": "slice",
                "call_id": archive.meta.call_id,
                "tool_name": archive.meta.tool_name,
                "exit_code": archive.meta.exit_code,
                "start_line": start_line,
                "end_line": 0,
                "total_lines": total_lines,
                "has_more": false,
                "content": "",
            }),
        );
    }

    let start_idx = start_line - 1;
    let target_end_idx = (start_idx + max_lines).min(total_lines);
    let mut content = String::new();
    let mut content_chars = 0usize;
    let mut actual_end_line = start_line;
    let mut char_capped = false;
    for (offset, line) in lines[start_idx..target_end_idx].iter().enumerate() {
        let line_no = start_idx + offset + 1;
        let formatted = format!("{line_no}: {line}\n");
        let formatted_chars = formatted.chars().count();
        if !content.is_empty() && content_chars + formatted_chars > READ_ARCHIVE_MAX_OUTPUT_CHARS {
            char_capped = true;
            break;
        }
        content.push_str(&formatted);
        content_chars += formatted_chars;
        actual_end_line = line_no;
    }
    if content.is_empty() && start_idx < total_lines {
        // Single mega-line (e.g. minified JSON): slice safely with head+tail cap.
        let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(
            lines[start_idx],
            READ_ARCHIVE_MAX_OUTPUT_CHARS,
        );
        content = format!("{start_line}: {bounded}");
        actual_end_line = start_line;
        char_capped = true;
    }

    let has_more = actual_end_line < total_lines;
    (
        true,
        json!({
            "ok": true,
            "mode": "slice",
            "call_id": archive.meta.call_id,
            "tool_name": archive.meta.tool_name,
            "exit_code": archive.meta.exit_code,
            "start_line": start_line,
            "end_line": actual_end_line,
            "total_lines": total_lines,
            "has_more": has_more,
            "char_capped": char_capped,
            "archive_truncated": archive.meta.truncated,
            "content": content.trim_end(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewToolArchive, SqliteStore};
    use crate::vault::ResolvedVaultSecret;

    #[tokio::test]
    async fn read_tool_archive_lists_slices_filters_and_enforces_agent_isolation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(dir.path().join("read_arch.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let ash = store.create_agent("Ash").expect("ash");
        let rook = store.create_agent("Rook").expect("rook");
        let thread = store.create_thread(&ash.id).expect("thread");

        let mut big_lines = Vec::new();
        for i in 1..=250 {
            if i == 142 {
                big_lines.push(
                    "  \"SubnetId\": \"subnet-0deadbeef42\", \"CidrBlock\": \"10.42.0.0/20\","
                        .to_string(),
                );
            } else {
                big_lines.push(format!("  \"Pad_{i}\": \"value-{i}\","));
            }
        }
        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-aws-subnets".into(),
                thread_id: thread.id.clone(),
                agent_id: ash.id.clone(),
                turn_id: Some("turn-1".into()),
                audit_seq: Some(3),
                tool_name: "shell_exec".into(),
                cmd_digest: Some("sha256:abc".into()),
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: format!("{}\ntoken=sk-late-vault-secret", big_lines.join("\n")),
                truncated: false,
            })
            .expect("record");

        let sqlite = SqliteService::start(
            std::sync::Arc::new(std::sync::Mutex::new(store)),
            crate::store_service::QueueCapacity::default(),
        )
        .expect("service");
        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: crate::vault::VaultScope::Agent(ash.id.clone()),
            name: "SECRET_TOK".into(),
            label: "Secret".into(),
            value: "sk-late-vault-secret".into(),
            target_path: None,
        }]);

        // 1. List mode without call_id.
        let (ok, list_res) =
            execute_read_tool_archive_tool(&sqlite, &ash.id, &thread.id, &json!({}), &redactor)
                .await;
        assert!(ok);
        assert_eq!(list_res["count"], 1);
        assert_eq!(list_res["archives"][0]["call_id"], "call-aws-subnets");

        // 2. Query mode finds middle line 142 with context.
        let (ok, query_res) = execute_read_tool_archive_tool(
            &sqlite,
            &ash.id,
            &thread.id,
            &json!({ "call_id": "call-aws-subnets", "query": "\"SubnetId\":" }),
            &redactor,
        )
        .await;
        assert!(ok, "{query_res}");
        assert_eq!(query_res["matching_lines_count"], 1);
        let matches_str = query_res["matches"].as_str().expect("matches");
        assert!(matches_str.contains("142:   \"SubnetId\": \"subnet-0deadbeef42\""));

        // 3. Slice mode reads tail and scrubs late Vault secret.
        let (ok, slice_res) = execute_read_tool_archive_tool(
            &sqlite,
            &ash.id,
            &thread.id,
            &json!({ "call_id": "call-aws-subnets", "start_line": 248, "max_lines": 10 }),
            &redactor,
        )
        .await;
        assert!(ok);
        let slice_text = slice_res["content"].as_str().expect("content");
        assert!(!slice_text.contains("sk-late-vault-secret"));

        // 4. Another agent cannot read Ash's archive on the same thread.
        let (ok_other, _) = execute_read_tool_archive_tool(
            &sqlite,
            &rook.id,
            &thread.id,
            &json!({ "call_id": "call-aws-subnets" }),
            &redactor,
        )
        .await;
        assert!(!ok_other);
    }
}
