//! Thread compaction (summary + watermark) without deleting raw messages.

use crate::agent_loop::{ByokCredentials, OneTurnLlmBackend, StubByokProvider};
use crate::agent_memory::agent_memory_system_content;
use crate::compile_turn_messages::{
    COMPILED_MESSAGES_MAX_CHARS, THREAD_HISTORY_MAX_MESSAGES, is_internal_system_continuation_row,
    thread_summary_system_content,
};
use crate::openai_compat::{ChatCompletionMessage, OpenAiCompatError};
use crate::workspace_agents_md::workspace_agents_md_system_content;
use std::collections::HashMap;
use std::sync::Mutex;

use crate::agent_identity::GROUP_CANAL_USER_SPEAKER_LABEL;
use crate::store::{
    MAX_LLM_CONTEXT_MESSAGES, Message, MessageRole, SqliteStore, ThreadCompactionState, ThreadKind,
};

/// Recent transcript rows kept after the watermark for LLM compile.
pub const THREAD_COMPACTION_TAIL_MESSAGES: usize = 16;

/// Hard upper bound (UTF-8 chars) on a persisted compacted thread summary so recursive
/// compactions on an infinite thread never silently consume the active prompt window.
pub const THREAD_SUMMARY_MAX_CHARS: usize = 6_000;

/// Maximum characters of verified tool audit / file edit ledger embedded into one compaction prompt.
pub const COMPACTION_TOOL_EXCERPT_MAX_CHARS: usize = 3_000;

/// Prefix for deterministic stub summaries (integration tests).
pub const STUB_COMPACTION_SUMMARY_PREFIX: &str = "krewos-stub-thread-summary:";

/// Whether the full store transcript (+ current user) would exceed soft caps.
pub fn thread_would_exceed_soft_caps(
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    thread_history: &[Message],
    current_user_text: &str,
) -> bool {
    thread_would_exceed_soft_caps_with_workspace_agents_md(
        skill_instructions,
        None,
        agent_memory,
        thread_history,
        current_user_text,
    )
}

pub(crate) fn thread_would_exceed_soft_caps_with_workspace_agents_md(
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    thread_history: &[Message],
    current_user_text: &str,
) -> bool {
    thread_would_exceed_soft_caps_with_context(
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        None,
        thread_history,
        current_user_text,
    )
}

fn thread_would_exceed_soft_caps_with_context(
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    prior_summary: Option<&str>,
    thread_history: &[Message],
    current_user_text: &str,
) -> bool {
    thread_would_exceed_soft_caps_with_budget(
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        prior_summary,
        0,
        COMPILED_MESSAGES_MAX_CHARS,
        thread_history,
        current_user_text,
    )
}

#[allow(clippy::too_many_arguments)]
fn thread_would_exceed_soft_caps_with_budget(
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    prior_summary: Option<&str>,
    extra_overhead_chars: usize,
    max_chars: usize,
    thread_history: &[Message],
    current_user_text: &str,
) -> bool {
    let mut transcript: Vec<ChatCompletionMessage> = thread_history
        .iter()
        .filter(|row| !is_internal_system_continuation_row(row))
        .filter_map(|row| {
            let body = row.body.trim();
            if body.is_empty() {
                return None;
            }
            Some(ChatCompletionMessage::system_user(
                row.role.as_str(),
                body.to_string(),
            ))
        })
        .collect();
    let current = current_user_text.trim();
    if !current.is_empty() {
        let already_last = transcript
            .last()
            .is_some_and(|m| m.role == "user" && m.content.trim() == current);
        if !already_last {
            transcript.push(ChatCompletionMessage::system_user(
                "user",
                current.to_string(),
            ));
        }
    }
    let overhead = compaction_overhead_chars(
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        prior_summary,
        extra_overhead_chars,
    );
    transcript.len() > THREAD_HISTORY_MAX_MESSAGES
        || overhead + transcript.iter().map(|m| m.content.len()).sum::<usize>() > max_chars
}

fn compaction_overhead_chars(
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    prior_summary: Option<&str>,
    extra_overhead_chars: usize,
) -> usize {
    skill_instructions.map(str::len).unwrap_or(0)
        + workspace_agents_md
            .filter(|m| !m.trim().is_empty())
            .map(|m| workspace_agents_md_system_content(m).len())
            .unwrap_or(0)
        + agent_memory
            .filter(|m| !m.trim().is_empty())
            .map(|m| agent_memory_system_content(m).len())
            .unwrap_or(0)
        + prior_summary
            .filter(|s| !s.trim().is_empty())
            .map(|s| thread_summary_system_content(s).len())
            .unwrap_or(0)
        + extra_overhead_chars
}

/// Messages strictly after `summary_through_id` in store order (empty when watermark missing/unknown).
pub fn messages_after_watermark(
    thread_history: &[Message],
    summary_through_id: Option<&str>,
) -> Vec<Message> {
    let Some(through_id) = summary_through_id.filter(|id| !id.trim().is_empty()) else {
        return thread_history.to_vec();
    };
    let Some(idx) = thread_history.iter().position(|m| m.id == through_id) else {
        return thread_history.to_vec();
    };
    thread_history[idx + 1..].to_vec()
}

/// Group turns: drop user rows persisted after `current_user_message_id` (later queued turns).
///
/// Group POSTs persist the user row immediately while agent work waits in the per-thread queue, so
/// The store can already hold the next turn's user line. Assistant rows of the running turn
/// Sort before it and are kept. Unknown id → history unchanged.
pub fn history_through_current_user_turn(
    thread_history: Vec<Message>,
    current_user_message_id: &str,
) -> Vec<Message> {
    let Some(idx) = thread_history
        .iter()
        .position(|m| m.id == current_user_message_id)
    else {
        return thread_history;
    };
    thread_history
        .into_iter()
        .enumerate()
        .filter(|(i, m)| *i <= idx || m.role != MessageRole::User)
        .map(|(_, m)| m)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPlan {
    pub new_summary_through_id: String,
    pub messages_to_summarize: Vec<Message>,
    pub prior_summary: Option<String>,
    /// Watermark the plan was built from; apply is skipped when it moved meanwhile.
    pub base_summary_through_id: Option<String>,
    /// Group canals: member id → display name for summary speaker labels (empty for DMs).
    pub speaker_names: HashMap<String, String>,
    /// Vault-scrubbed summary of finalized tool calls & workspace file edits inside the compacted
    /// window so mutations and verification results survive watermark advancement.
    pub tool_ledger_excerpt: Option<String>,
}

/// Build a compaction plan when soft caps would be exceeded and a prefix can be summarized.
pub(crate) fn causal_compaction_state(
    history: &[Message],
    state: ThreadCompactionState,
) -> ThreadCompactionState {
    if state
        .summary_through_id
        .as_ref()
        .is_some_and(|id| history.iter().any(|row| &row.id == id))
    {
        state
    } else {
        ThreadCompactionState::default()
    }
}

/// Pin the current input and exclude queued inputs from summarization.
#[cfg(test)]
pub(crate) fn plan_thread_compaction_at_turn(
    history: &[Message],
    state: &ThreadCompactionState,
    current_id: &str,
) -> Option<CompactionPlan> {
    plan_thread_compaction_at_turn_with_budget(
        history,
        state,
        current_id,
        0,
        COMPILED_MESSAGES_MAX_CHARS,
    )
}

pub(crate) fn plan_thread_compaction_at_turn_with_budget(
    history: &[Message],
    state: &ThreadCompactionState,
    current_id: &str,
    overhead_chars: usize,
    max_chars: usize,
) -> Option<CompactionPlan> {
    let current_index = history.iter().position(|row| row.id == current_id)?;
    let causal = history_through_current_user_turn(history.to_vec(), current_id);
    let state = causal_compaction_state(&causal, state.clone());
    let mut plan = plan_thread_compaction_with_budget(&causal, &state, overhead_chars, max_chars)?;
    plan.messages_to_summarize.retain(|row| {
        history[..current_index]
            .iter()
            .any(|older| older.id == row.id)
    });
    plan.new_summary_through_id = plan.messages_to_summarize.last()?.id.clone();
    Some(plan)
}

pub(crate) struct TurnCompactionRequest<'a> {
    pub skill_instructions: Option<&'a str>,
    pub agent_memory: Option<&'a str>,
    pub current_user_text: &'a str,
    pub current_user_message_id: &'a str,
    pub extra_overhead_chars: usize,
    pub max_chars: usize,
    pub agent_id: Option<&'a str>,
}

/// Returns `true` when both messages exist in `thread_id` and `candidate_id` is at or before
/// `reference_id` in canonical `(created_at, id)` store order.
fn message_is_at_or_before(
    store: &SqliteStore,
    thread_id: &str,
    candidate_id: &str,
    reference_id: &str,
) -> bool {
    if candidate_id == reference_id {
        return true;
    }
    let Some(candidate_ts) = store
        .get_message_created_at_in_thread(thread_id, candidate_id)
        .ok()
        .flatten()
    else {
        return false;
    };
    let Some(reference_ts) = store
        .get_message_created_at_in_thread(thread_id, reference_id)
        .ok()
        .flatten()
    else {
        return false;
    };
    (candidate_ts.as_str(), candidate_id) <= (reference_ts.as_str(), reference_id)
}

pub(crate) fn plan_thread_compaction_at_turn_in_store(
    store: &SqliteStore,
    thread_id: &str,
    input: &TurnCompactionRequest<'_>,
) -> Option<CompactionPlan> {
    let state = store.get_thread_compaction(thread_id).ok()?;
    let watermark = (!state.summary.trim().is_empty())
        .then_some(state.summary_through_id.as_deref())
        .flatten();
    if let Some(wm_id) = watermark
        && message_is_at_or_before(store, thread_id, input.current_user_message_id, wm_id)
    {
        return None;
    }
    let mut history = store
        .list_messages_for_thread_from_watermark(thread_id, watermark, MAX_LLM_CONTEXT_MESSAGES)
        .ok()?;
    if watermark.is_some()
        && !history
            .iter()
            .any(|m| m.id == input.current_user_message_id)
    {
        history = store
            .list_messages_for_thread_from_watermark(thread_id, None, MAX_LLM_CONTEXT_MESSAGES)
            .ok()?;
    }
    let causal = history_through_current_user_turn(history.clone(), input.current_user_message_id);
    let causal_state = causal_compaction_state(&causal, state.clone());
    let causal_watermark = (!causal_state.summary.trim().is_empty())
        .then_some(causal_state.summary_through_id.as_deref())
        .flatten();
    let active_window = messages_after_watermark(&causal, causal_watermark);
    let prior_summary =
        (!causal_state.summary.trim().is_empty()).then_some(causal_state.summary.as_str());
    let max_chars = if input.max_chars > 0 {
        input.max_chars
    } else {
        COMPILED_MESSAGES_MAX_CHARS
    };
    let exceeds_caps = thread_would_exceed_soft_caps_with_budget(
        input.skill_instructions,
        None,
        input.agent_memory,
        prior_summary,
        input.extra_overhead_chars,
        max_chars,
        &active_window,
        input.current_user_text,
    );
    if !exceeds_caps {
        return None;
    }
    let overhead_chars = compaction_overhead_chars(
        input.skill_instructions,
        None,
        input.agent_memory,
        prior_summary,
        input.extra_overhead_chars,
    );
    let mut plan = plan_thread_compaction_at_turn_with_budget(
        &history,
        &state,
        input.current_user_message_id,
        overhead_chars,
        max_chars,
    )?;
    if let Some(wm_id) = watermark
        && message_is_at_or_before(store, thread_id, &plan.new_summary_through_id, wm_id)
    {
        return None;
    }
    plan.base_summary_through_id = state.summary_through_id;
    plan.speaker_names = group_speaker_names(store, thread_id);
    if let Some(agent_id) = input.agent_id {
        plan.tool_ledger_excerpt = build_compaction_tool_excerpt(
            store,
            thread_id,
            agent_id,
            &plan.messages_to_summarize,
            &crate::vault::VaultRedactor::new(&[]),
        );
    }
    Some(plan)
}

/// Build a compaction plan when soft caps would be exceeded and a prefix can be summarized.
///
/// Internal `[Permissions: ...]` / `[Vault: ...]` continuation rows never count toward the
/// [`THREAD_COMPACTION_TAIL_MESSAGES`] conversation tail, and the compaction watermark never
/// advances to or past the most recent human `MessageRole::User` row so an active multi-step
/// approval task can never evict the human prompt that started it.
pub fn plan_thread_compaction(
    thread_history: &[Message],
    compaction: &ThreadCompactionState,
) -> Option<CompactionPlan> {
    plan_thread_compaction_with_budget(thread_history, compaction, 0, usize::MAX)
}

/// Budget-aware compaction planner: compacts both on message-count overflow
/// (`> THREAD_COMPACTION_TAIL_MESSAGES`) AND on character-budget overflow even when fewer than
/// [`THREAD_COMPACTION_TAIL_MESSAGES`] messages exist (eliminating silent soft-trim blind holes
/// on rich coding threads). Never advances the watermark to or past the latest human prompt.
pub fn plan_thread_compaction_with_budget(
    thread_history: &[Message],
    compaction: &ThreadCompactionState,
    overhead_chars: usize,
    max_chars: usize,
) -> Option<CompactionPlan> {
    let real_indices: Vec<usize> = thread_history
        .iter()
        .enumerate()
        .filter_map(|(idx, m)| (!is_internal_system_continuation_row(m)).then_some(idx))
        .collect();
    if real_indices.len() <= 1 {
        return None;
    }
    let last_human_idx = thread_history
        .iter()
        .rposition(|m| m.role == MessageRole::User);

    let after_watermark =
        messages_after_watermark(thread_history, compaction.summary_through_id.as_deref());
    if after_watermark.is_empty() {
        return None;
    }
    let watermark_pos = compaction
        .summary_through_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .and_then(|wm| thread_history.iter().position(|m| m.id == wm));
    let first_uncompacted_real_pos = real_indices
        .iter()
        .position(|&idx| watermark_pos.is_none_or(|wm_idx| idx > wm_idx))?;

    let mut tail_real_pos = if real_indices.len() > THREAD_COMPACTION_TAIL_MESSAGES {
        real_indices.len() - THREAD_COMPACTION_TAIL_MESSAGES
    } else {
        // Under the message-count threshold: only compact when overhead + uncompacted real messages
        // actually exceed `max_chars` (prevents silent soft-trim drops without summary).
        let uncompacted_chars: usize = real_indices[first_uncompacted_real_pos..]
            .iter()
            .map(|&idx| thread_history[idx].body.trim().len())
            .sum();
        if overhead_chars.saturating_add(uncompacted_chars) <= max_chars {
            return None;
        }
        first_uncompacted_real_pos
    };

    // Determine the upper bound on `tail_real_pos`: never advance past `last_human_idx`, and always
    // leave at least the final real message uncompacted.
    let max_tail_real_pos = match last_human_idx {
        Some(h_idx) => real_indices
            .iter()
            .position(|&idx| idx >= h_idx)
            .unwrap_or(real_indices.len().saturating_sub(1)),
        None => real_indices.len().saturating_sub(1),
    };
    tail_real_pos = tail_real_pos.min(max_tail_real_pos);

    // If the kept tail + overhead still exceeds `max_chars`, advance `tail_real_pos` further
    // (still strictly <= `max_tail_real_pos`) so the overflowing prefix is summarized instead of
    // silently discarded by compile-time soft trim.
    if max_chars < usize::MAX {
        let mut kept_chars: usize = real_indices[tail_real_pos..]
            .iter()
            .map(|&idx| thread_history[idx].body.trim().len())
            .sum();
        while tail_real_pos < max_tail_real_pos
            && overhead_chars.saturating_add(kept_chars) > max_chars
        {
            kept_chars = kept_chars.saturating_sub(
                thread_history[real_indices[tail_real_pos]]
                    .body
                    .trim()
                    .len(),
            );
            tail_real_pos += 1;
        }
    }

    let tail_start = real_indices[tail_real_pos];
    if tail_start == 0 {
        return None;
    }
    let new_through_id = thread_history[tail_start - 1].id.clone();
    let tail_first_id = thread_history[tail_start].id.clone();
    let messages_to_summarize: Vec<Message> = after_watermark
        .iter()
        .take_while(|m| m.id != tail_first_id)
        .cloned()
        .collect();
    if messages_to_summarize.is_empty() {
        return None;
    }
    if compaction
        .summary_through_id
        .as_deref()
        .is_some_and(|id| id == new_through_id)
    {
        return None;
    }

    Some(CompactionPlan {
        new_summary_through_id: new_through_id,
        messages_to_summarize,
        prior_summary: (!compaction.summary.trim().is_empty()).then(|| compaction.summary.clone()),
        base_summary_through_id: compaction.summary_through_id.clone(),
        speaker_names: HashMap::new(),
        tool_ledger_excerpt: None,
    })
}

/// One line per row. With `speaker_names` (group canal), rows are labelled `User` / member name.
fn format_messages_for_summary(
    messages: &[Message],
    speaker_names: &HashMap<String, String>,
) -> String {
    let mut out = String::new();
    for msg in messages {
        if is_internal_system_continuation_row(msg) {
            continue;
        }
        let speaker = msg.agent_id.as_ref().and_then(|id| speaker_names.get(id));
        let label = match (msg.role, speaker) {
            (MessageRole::User, _) if !speaker_names.is_empty() => GROUP_CANAL_USER_SPEAKER_LABEL,
            (MessageRole::Assistant, Some(name)) => name.as_str(),
            (MessageRole::User | MessageRole::Assistant | MessageRole::System, _) => {
                msg.role.as_str()
            }
        };
        out.push_str(label);
        out.push_str(": ");
        out.push_str(msg.body.trim());
        out.push('\n');
    }
    out
}

fn summarization_chat_messages(
    prior_summary: Option<&str>,
    batch: &[Message],
    speaker_names: &HashMap<String, String>,
    tool_ledger_excerpt: Option<&str>,
) -> Vec<ChatCompletionMessage> {
    let mut user_body = String::from(
        "Update the durable engineering summary for this continuous conversation (keep total output <= 5000 characters). \
Merge the prior summary (if any) with the new messages and verified tool log below without losing active constraints or duplicating finished details.\n\
Use these exact Markdown sections (omit any empty section):\n\
## Active Objective & Constraints\n\
- Current task/goal, explicit user rules, witness tokens/identifiers, acceptance criteria.\n\
## Technical & Architectural Decisions\n\
- Confirmed design choices, API/schema contracts, conventions, rejected options.\n\
## Verified Workspace & Tool State\n\
- Files created/modified/reverted, key commands/tests executed and their outcomes (grounded in tool log).\n\
## Open Items & Blockers\n\
- Remaining steps, unresolved bugs, open questions.\n\
## Completed Topics Archive\n\
- Ultra-brief 1-line bullets of finished past topics (prune stale details first to stay compact).\n\n\
Reply with the updated structured summary only.\n\n",
    );
    if let Some(prior) = prior_summary.filter(|s| !s.trim().is_empty()) {
        user_body.push_str("Prior summary:\n");
        user_body.push_str(prior.trim());
        user_body.push_str("\n\n");
    }
    user_body.push_str("New messages:\n");
    user_body.push_str(&format_messages_for_summary(batch, speaker_names));
    if let Some(tools) = tool_ledger_excerpt.filter(|s| !s.trim().is_empty()) {
        user_body.push_str("\nVerified tool executions during this excerpt:\n");
        user_body.push_str(tools.trim());
        user_body.push('\n');
    }
    vec![
        ChatCompletionMessage::system_user(
            "system",
            "You compress chat transcripts into durable, structured engineering summaries.",
        ),
        ChatCompletionMessage::system_user("user", user_body),
    ]
}

/// Run summarization LLM (stub or OpenAI-compat). Fail-soft: returns `None` on any error.
pub fn summarize_for_compaction(
    llm: &OneTurnLlmBackend,
    byok: &ByokCredentials,
    plan: &CompactionPlan,
) -> Option<String> {
    summarize_for_compaction_with_redactor(llm, byok, plan, &crate::vault::VaultRedactor::new(&[]))
}

/// Like [`summarize_for_compaction`], scrubbing any vaulted secrets and capping output to
/// [`THREAD_SUMMARY_MAX_CHARS`] so repeated compactions on infinite threads remain bounded.
pub fn summarize_for_compaction_with_redactor(
    llm: &OneTurnLlmBackend,
    byok: &ByokCredentials,
    plan: &CompactionPlan,
    redactor: &crate::vault::VaultRedactor,
) -> Option<String> {
    match llm {
        OneTurnLlmBackend::Stub(provider) => Some(stub_compaction_summary(
            provider,
            &plan.messages_to_summarize,
        )),
        OneTurnLlmBackend::OpenAiCompatible(provider) => {
            let api_key = byok.api_key().to_string();
            let provider = provider.clone();
            let messages = summarization_chat_messages(
                plan.prior_summary.as_deref(),
                &plan.messages_to_summarize,
                &plan.speaker_names,
                plan.tool_ledger_excerpt.as_deref(),
            );
            let result =
                std::thread::spawn(move || provider.complete_one_turn(&api_key, &messages)).join();
            match result {
                Ok(Ok(chunks)) => {
                    let joined = chunks.join("");
                    let trimmed = joined.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    let scrubbed = if redactor.is_empty() {
                        trimmed.to_string()
                    } else {
                        redactor.redact_text(trimmed)
                    };
                    if scrubbed.chars().count() <= THREAD_SUMMARY_MAX_CHARS {
                        Some(scrubbed)
                    } else {
                        let (bounded, _, _) =
                            crate::tool_context_ledger::cap_head_tail_with_metadata(
                                &scrubbed,
                                THREAD_SUMMARY_MAX_CHARS,
                            );
                        Some(bounded)
                    }
                }
                Ok(Err(OpenAiCompatError::UpstreamFailed { .. })) | Err(_) => None,
            }
        }
    }
}

pub(crate) fn build_compaction_tool_excerpt(
    store: &SqliteStore,
    thread_id: &str,
    agent_id: &str,
    messages_to_summarize: &[Message],
    redactor: &crate::vault::VaultRedactor,
) -> Option<String> {
    let first_ts = messages_to_summarize
        .first()
        .map(|m| m.created_at.as_str())?;
    let last_ts = messages_to_summarize
        .last()
        .map(|m| m.created_at.as_str())?;
    let mut audit_rows = store
        .list_tool_audit_for_thread_agent(thread_id, agent_id, 128)
        .unwrap_or_default();
    audit_rows.retain(|r| r.created_at.as_str() >= first_ts && r.created_at.as_str() <= last_ts);
    if audit_rows.is_empty() {
        return None;
    }
    let all_journals = store
        .list_workspace_edit_journal(Some(agent_id), Some(thread_id), 128)
        .unwrap_or_default();
    let window_journals = crate::tool_context_ledger::filter_journal_rows_by_timestamp_window(
        &all_journals,
        None,
        Some(last_ts),
    );
    crate::tool_context_ledger::render_verified_tool_ledger(
        &audit_rows,
        &window_journals,
        redactor,
        32,
        COMPACTION_TOOL_EXCERPT_MAX_CHARS,
    )
}

fn stub_compaction_summary(_provider: &StubByokProvider, batch: &[Message]) -> String {
    format!("{}{}", STUB_COMPACTION_SUMMARY_PREFIX, batch.len())
}

/// Read-only half of compaction: build a plan when soft caps would be exceeded.
pub fn plan_thread_compaction_in_store(
    store: &SqliteStore,
    thread_id: &str,
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    current_user_text: &str,
) -> Option<CompactionPlan> {
    plan_thread_compaction_in_store_with_workspace_agents_md(
        store,
        thread_id,
        skill_instructions,
        None,
        agent_memory,
        current_user_text,
    )
}

pub(crate) fn plan_thread_compaction_in_store_with_workspace_agents_md(
    store: &SqliteStore,
    thread_id: &str,
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    current_user_text: &str,
) -> Option<CompactionPlan> {
    plan_thread_compaction_in_store_with_budget(
        store,
        thread_id,
        None,
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        0,
        COMPILED_MESSAGES_MAX_CHARS,
        current_user_text,
        &crate::vault::VaultRedactor::new(&[]),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_thread_compaction_in_store_with_budget(
    store: &SqliteStore,
    thread_id: &str,
    agent_id: Option<&str>,
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    extra_overhead_chars: usize,
    max_chars: usize,
    current_user_text: &str,
    redactor: &crate::vault::VaultRedactor,
) -> Option<CompactionPlan> {
    let compaction = store.get_thread_compaction(thread_id).unwrap_or_default();
    let watermark = (!compaction.summary.trim().is_empty())
        .then_some(compaction.summary_through_id.as_deref())
        .flatten();
    let thread_history = store
        .list_messages_for_thread_from_watermark(thread_id, watermark, MAX_LLM_CONTEXT_MESSAGES)
        .unwrap_or_default();
    let active_window = messages_after_watermark(&thread_history, watermark);
    let prior_summary =
        (!compaction.summary.trim().is_empty()).then_some(compaction.summary.as_str());
    let effective_max = if max_chars > 0 {
        max_chars
    } else {
        COMPILED_MESSAGES_MAX_CHARS
    };
    let exceeds_caps = thread_would_exceed_soft_caps_with_budget(
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        prior_summary,
        extra_overhead_chars,
        effective_max,
        &active_window,
        current_user_text,
    );
    if !exceeds_caps {
        return None;
    }
    let overhead_chars = compaction_overhead_chars(
        skill_instructions,
        workspace_agents_md,
        agent_memory,
        prior_summary,
        extra_overhead_chars,
    );
    let mut plan = plan_thread_compaction_with_budget(
        &thread_history,
        &compaction,
        overhead_chars,
        effective_max,
    )?;
    plan.speaker_names = group_speaker_names(store, thread_id);
    if let Some(agent_id) = agent_id {
        plan.tool_ledger_excerpt = build_compaction_tool_excerpt(
            store,
            thread_id,
            agent_id,
            &plan.messages_to_summarize,
            redactor,
        );
    }
    Some(plan)
}

/// Member id → name for group canals; empty for DMs or on lookup failure (fail-soft).
fn group_speaker_names(store: &SqliteStore, thread_id: &str) -> HashMap<String, String> {
    let is_group = store
        .get_thread(thread_id)
        .is_ok_and(|thread| thread.kind == ThreadKind::Group);
    if !is_group {
        return HashMap::new();
    }
    store
        .list_thread_members(thread_id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| store.get_agent(&id).ok().map(|agent| (id, agent.name)))
        .collect()
}

/// Write half of compaction (compare-and-set): only applies when the stored watermark still
/// Equals the plan's base, so a concurrent compaction is never overwritten by a stale summary.
pub fn apply_thread_compaction(
    store: &SqliteStore,
    thread_id: &str,
    plan: &CompactionPlan,
    summary_text: &str,
) -> bool {
    let current = store.get_thread_compaction(thread_id).unwrap_or_default();
    if current.summary_through_id != plan.base_summary_through_id {
        return false;
    }
    if let Some(existing_id) = current
        .summary_through_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        && message_is_at_or_before(store, thread_id, &plan.new_summary_through_id, existing_id)
    {
        return false;
    }
    store
        .update_thread_compaction(thread_id, summary_text, &plan.new_summary_through_id)
        .is_ok()
}

/// Plan under the store lock, summarize with the lock released, then apply under the lock.
/// Fail-soft: returns the applied summary, or `None` when nothing was written.
pub fn compact_thread_with(
    store: &Mutex<SqliteStore>,
    thread_id: &str,
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    current_user_text: &str,
    summarize: impl FnOnce(&CompactionPlan) -> Option<String>,
) -> Option<String> {
    let plan = {
        let guard = store.lock().ok()?;
        plan_thread_compaction_in_store(
            &guard,
            thread_id,
            skill_instructions,
            agent_memory,
            current_user_text,
        )?
    };
    let summary_text = summarize(&plan)?;
    let guard = store.lock().ok()?;
    apply_thread_compaction(&guard, thread_id, &plan, &summary_text).then_some(summary_text)
}

/// Apply compaction to SQLite when needed. Never propagates errors (fail-soft).
/// Returns the new summary text when compaction was applied successfully.
pub fn try_compact_thread_in_store(
    store: &Mutex<SqliteStore>,
    thread_id: &str,
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    current_user_text: &str,
    llm: &OneTurnLlmBackend,
    byok: &ByokCredentials,
) -> Option<String> {
    compact_thread_with(
        store,
        thread_id,
        skill_instructions,
        agent_memory,
        current_user_text,
        |plan| summarize_for_compaction(llm, byok, plan),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MessageRole;

    fn msg(id: &str, body: &str) -> Message {
        Message {
            id: id.into(),
            thread_id: "t".into(),
            role: MessageRole::User,
            body: body.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            agent_id: None,
            turn_status: None,
        }
    }

    #[test]
    fn watermark_splits_tail() {
        let history: Vec<Message> = (0..20)
            .map(|i| msg(&format!("m{i}"), &format!("b{i}")))
            .collect();
        let tail = messages_after_watermark(&history, Some("m3"));
        assert_eq!(tail.len(), 16);
        assert_eq!(tail[0].id, "m4");
    }

    #[test]
    fn plan_requires_more_than_tail_rows() {
        let history: Vec<Message> = (0..10).map(|i| msg(&format!("m{i}"), "x")).collect();
        let compaction = ThreadCompactionState::default();
        assert!(plan_thread_compaction(&history, &compaction).is_none());
    }

    #[test]
    fn causal_plan_never_summarizes_queued_user_messages_or_the_current_input() {
        let history: Vec<Message> = (0..70)
            .map(|i| msg(&format!("m{i}"), &format!("request {i}")))
            .collect();
        let plan =
            plan_thread_compaction_at_turn(&history, &ThreadCompactionState::default(), "m20")
                .expect("older prefix");
        assert!(
            plan.messages_to_summarize
                .iter()
                .all(|row| row.id[1..].parse::<usize>().expect("id") < 20)
        );
        assert_eq!(plan.new_summary_through_id, "m4");
        assert!(
            plan_thread_compaction_at_turn(&history, &ThreadCompactionState::default(), "m0")
                .is_none()
        );
    }

    #[test]
    fn a_future_summary_cannot_be_used_by_an_earlier_turn() {
        let history: Vec<Message> = (0..5).map(|i| msg(&format!("m{i}"), "body")).collect();
        let future = ThreadCompactionState {
            summary: "future request".into(),
            summary_through_id: Some("m9".into()),
        };
        assert_eq!(
            causal_compaction_state(&history, future),
            ThreadCompactionState::default()
        );
    }
}

#[cfg(test)]
mod lock_scope_tests {
    use super::*;
    use std::sync::Mutex;

    fn temp_store_path() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krewos-{}-lock-scope-{}-{n}",
            module_path!().replace("::", "-"),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("store.sqlite")
    }

    fn store_with_long_thread() -> (Mutex<SqliteStore>, String) {
        let store = SqliteStore::open(temp_store_path()).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Compact").expect("agent");
        let thread = store.create_thread(&agent.id).expect("thread");
        for i in 0..20 {
            store
                .append_turn_messages(&thread.id, &format!("user-{i}"), &format!("reply-{i}"))
                .expect("append");
        }
        (Mutex::new(store), thread.id)
    }

    #[test]
    fn summarizer_runs_without_holding_the_store_lock() {
        let (store, thread_id) = store_with_long_thread();
        let mut lock_was_free = false;
        let applied = compact_thread_with(&store, &thread_id, None, None, "next", |_plan| {
            lock_was_free = store.try_lock().is_ok();
            Some("summary".into())
        });
        assert!(
            lock_was_free,
            "summarization must not run under the store lock"
        );
        assert_eq!(applied.as_deref(), Some("summary"));
    }

    #[test]
    fn apply_is_skipped_when_the_watermark_moved_during_summarization() {
        let (store, thread_id) = store_with_long_thread();
        let applied = compact_thread_with(&store, &thread_id, None, None, "next", |plan| {
            let guard = store.lock().expect("lock");
            guard
                .update_thread_compaction(&thread_id, "concurrent", &plan.new_summary_through_id)
                .expect("concurrent compaction");
            Some("stale".into())
        });
        assert!(applied.is_none(), "stale summary must not overwrite");
        let guard = store.lock().expect("lock");
        let state = guard.get_thread_compaction(&thread_id).expect("state");
        assert_eq!(state.summary, "concurrent");
    }
}

#[cfg(test)]
mod speaker_name_tests {
    use super::*;
    use std::collections::HashMap;

    fn row(role: MessageRole, agent_id: Option<&str>, body: &str) -> Message {
        Message {
            id: format!("m-{body}"),
            thread_id: "g".into(),
            role,
            body: body.into(),
            created_at: "1.000000000Z".into(),
            agent_id: agent_id.map(str::to_string),
            turn_status: None,
        }
    }

    #[test]
    fn group_summary_input_labels_speakers_by_name() {
        let names = HashMap::from([("j1".to_string(), "Jordan".to_string())]);
        let text = format_messages_for_summary(
            &[
                row(MessageRole::User, None, "ship it?"),
                row(MessageRole::Assistant, Some("j1"), "yes"),
                row(MessageRole::Assistant, Some("unknown"), "maybe"),
            ],
            &names,
        );
        assert_eq!(text, "User: ship it?\nJordan: yes\nassistant: maybe\n");
    }

    #[test]
    fn dm_summary_input_keeps_role_labels() {
        let text = format_messages_for_summary(
            &[
                row(MessageRole::User, None, "hi"),
                row(MessageRole::Assistant, Some("a1"), "hello"),
            ],
            &HashMap::new(),
        );
        assert_eq!(text, "user: hi\nassistant: hello\n");
    }

    #[test]
    fn workspace_agents_md_counts_toward_thread_soft_cap() {
        let base_body = "x".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(12_000));
        let history = vec![row(MessageRole::User, None, &base_body)];
        assert!(!thread_would_exceed_soft_caps_with_workspace_agents_md(
            None, None, None, &history, "ping",
        ));
        let ws_md = "r".repeat(14_000);
        assert!(thread_would_exceed_soft_caps_with_workspace_agents_md(
            None,
            Some(&ws_md),
            None,
            &history,
            "ping",
        ));
    }

    #[test]
    fn already_compacted_long_thread_does_not_recompact_every_turn() {
        let dir = std::env::temp_dir().join(format!(
            "krewos-recompact-active-window-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Helios").expect("agent");
        let thread = store.create_thread(&agent.id).expect("thread");
        for i in 0..20 {
            store
                .append_turn_messages(&thread.id, &format!("user-{i}"), &format!("reply-{i}"))
                .expect("append");
        }
        // First compaction brings active window after watermark down to 16 messages.
        let initial_plan =
            plan_thread_compaction_in_store(&store, &thread.id, None, None, "next").expect("plan");
        assert!(apply_thread_compaction(
            &store,
            &thread.id,
            &initial_plan,
            "summary-v1"
        ));

        // Add one more exchange (18 rows after watermark, 42 total > 32).
        let (u_next, _) = store
            .append_turn_messages(&thread.id, "follow-up", "done")
            .expect("append follow-up");
        assert!(
            plan_thread_compaction_in_store(&store, &thread.id, None, None, "follow-up").is_none(),
            "active window (18 msgs) below 32 must not trigger re-compaction on every turn"
        );
        assert!(
            plan_thread_compaction_at_turn_in_store(
                &store,
                &thread.id,
                &TurnCompactionRequest {
                    skill_instructions: None,
                    agent_memory: None,
                    current_user_text: "follow-up",
                    current_user_message_id: &u_next.id,
                    extra_overhead_chars: 0,
                    max_chars: COMPILED_MESSAGES_MAX_CHARS,
                    agent_id: None,
                },
            )
            .is_none(),
            "group active window below 32 must not trigger re-compaction on every turn"
        );

        // Grow active window past 32 messages again -> re-compaction triggers.
        for i in 0..9 {
            store
                .append_turn_messages(&thread.id, &format!("more-u-{i}"), &format!("more-a-{i}"))
                .expect("append more");
        }
        let next_plan =
            plan_thread_compaction_in_store(&store, &thread.id, None, None, "trigger-again");
        assert!(
            next_plan.is_some(),
            "once active window after watermark exceeds 32 messages, re-compaction must trigger"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prior_summary_size_counts_toward_recompaction_char_cap() {
        let dir = std::env::temp_dir().join(format!(
            "krewos-recompact-summary-chars-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Helios").expect("agent");
        let thread = store.create_thread(&agent.id).expect("thread");
        for i in 0..10 {
            store
                .append_turn_messages(&thread.id, &format!("u-{i}"), &"x".repeat(1_500))
                .expect("append");
        }
        let history = store.list_messages_for_thread(&thread.id).expect("list");
        // Set a watermark at message 1 (so 18 rows remain after watermark) with a large summary.
        store
            .update_thread_compaction(
                &thread.id,
                &"s".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(12_000)),
                &history[1].id,
            )
            .expect("set compaction");
        assert!(
            plan_thread_compaction_in_store(&store, &thread.id, None, None, "ping").is_some(),
            "large prior summary + active tail exceeding char cap must trigger re-compaction"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_turn_compaction_never_plans_or_applies_a_backwards_watermark() {
        let dir = std::env::temp_dir().join(format!(
            "krewos-no-backwards-watermark-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Helios").expect("agent");
        let thread = store.create_thread(&agent.id).expect("thread");
        for i in 0..22 {
            store
                .append_turn_messages(&thread.id, &format!("user-{i}"), &format!("reply-{i}"))
                .expect("append");
        }
        let history = store.list_messages_for_thread(&thread.id).expect("list");
        // Simulate a newer compaction that already moved the watermark to a later User row (index 36),
        // while a stale detached group compaction still runs for an earlier User turn (index 34).
        let stale_turn_user = &history[34];
        let newer_watermark = &history[36];
        assert_eq!(stale_turn_user.role, MessageRole::User);
        assert_eq!(newer_watermark.role, MessageRole::User);
        store
            .update_thread_compaction(&thread.id, "newer-summary", &newer_watermark.id)
            .expect("set newer compaction");

        // 1. Planning for the older turn must return None instead of planning a backwards watermark.
        let stale_plan = plan_thread_compaction_at_turn_in_store(
            &store,
            &thread.id,
            &TurnCompactionRequest {
                skill_instructions: None,
                agent_memory: None,
                current_user_text: &stale_turn_user.body,
                current_user_message_id: &stale_turn_user.id,
                extra_overhead_chars: 0,
                max_chars: COMPILED_MESSAGES_MAX_CHARS,
                agent_id: None,
            },
        );
        assert!(
            stale_plan.is_none(),
            "stale turn behind existing watermark must never plan a backwards compaction: {stale_plan:?}"
        );

        // 2. Defense-in-depth: apply_thread_compaction must also reject any plan whose target
        // watermark is older than or equal to the currently stored watermark, even with matching base.
        let backwards_plan = CompactionPlan {
            new_summary_through_id: history[10].id.clone(),
            messages_to_summarize: history[..=10].to_vec(),
            prior_summary: None,
            base_summary_through_id: Some(newer_watermark.id.clone()),
            speaker_names: HashMap::new(),
            tool_ledger_excerpt: None,
        };
        assert!(
            !apply_thread_compaction(&store, &thread.id, &backwards_plan, "stale-summary"),
            "apply_thread_compaction must refuse to move watermark backwards"
        );
        let stored = store.get_thread_compaction(&thread.id).expect("stored");
        assert_eq!(stored.summary, "newer-summary");
        assert_eq!(
            stored.summary_through_id.as_deref(),
            Some(newer_watermark.id.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_continuations_do_not_trigger_compaction_or_enter_summary_text() {
        let mut history = vec![row(MessageRole::User, None, "ANCHOR-SPEC-7391")];
        for i in 1..=25 {
            history.push(row(
                MessageRole::System,
                None,
                &format!(
                    "[Permissions: operator approved `shell_exec` with arguments {{\"command\":\"step-{i}\"}}. Execution succeeded: {{\"stdout\":\"{}\"}}.]",
                    "x".repeat(2_400)
                ),
            ));
        }
        assert!(
            !thread_would_exceed_soft_caps_with_workspace_agents_md(
                None,
                None,
                None,
                &history,
                "follow-up"
            ),
            "internal system continuations must not inflate soft-cap detection"
        );
        assert!(
            plan_thread_compaction(&history, &ThreadCompactionState::default()).is_none(),
            "thread with 1 human row and 25 system continuations must not plan compaction"
        );
        let summary_input = format_messages_for_summary(&history, &HashMap::new());
        assert!(summary_input.contains("ANCHOR-SPEC-7391"));
        assert!(!summary_input.contains("[Permissions: operator approved"));
    }
}
