//! Peer inbox compaction (summary + watermark per recipient on a group thread).

use crate::agent_loop::{ByokCredentials, OneTurnLlmBackend};
use crate::compile_turn_messages::{
    compile_would_exceed_soft_caps_with_workspace_agents_md, thread_summary_system_content,
};
use crate::openai_compat::{ChatCompletionMessage, OpenAiCompatError};
use crate::store::{MAX_LLM_CONTEXT_MESSAGES, PeerInboxCompactionState, PeerInboxRow, SqliteStore};
use std::collections::HashMap;
use std::sync::Mutex;

use crate::thread_compaction::THREAD_COMPACTION_TAIL_MESSAGES;

/// Prefix for deterministic stub peer inbox summaries (integration tests).
pub const STUB_PEER_INBOX_SUMMARY_PREFIX: &str = "krewos-stub-peer-summary:";

/// Peer rows strictly after `summary_through_peer_id` in store order.
pub fn peer_rows_after_watermark(
    rows: &[PeerInboxRow],
    summary_through_peer_id: Option<&str>,
) -> Vec<PeerInboxRow> {
    let Some(through_id) = summary_through_peer_id.filter(|id| !id.trim().is_empty()) else {
        return rows.to_vec();
    };
    let Some(idx) = rows.iter().position(|r| r.id == through_id) else {
        return rows.to_vec();
    };
    rows[idx + 1..].to_vec()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInboxCompactionPlan {
    pub new_summary_through_peer_id: String,
    pub rows_to_summarize: Vec<PeerInboxRow>,
    pub prior_summary: Option<String>,
    /// Watermark the plan was built from; apply is skipped when it moved meanwhile.
    pub base_summary_through_peer_id: Option<String>,
}

pub fn plan_peer_inbox_compaction(
    rows: &[PeerInboxRow],
    compaction: &PeerInboxCompactionState,
) -> Option<PeerInboxCompactionPlan> {
    if rows.len() <= THREAD_COMPACTION_TAIL_MESSAGES {
        return None;
    }
    let tail_start = rows.len() - THREAD_COMPACTION_TAIL_MESSAGES;
    let new_through_id = rows[tail_start - 1].id.clone();

    let after_watermark =
        peer_rows_after_watermark(rows, compaction.summary_through_peer_id.as_deref());
    if after_watermark.is_empty() {
        return None;
    }
    let tail_first_id = rows[tail_start].id.clone();
    let rows_to_summarize: Vec<PeerInboxRow> = after_watermark
        .iter()
        .take_while(|r| r.id != tail_first_id)
        .cloned()
        .collect();
    if rows_to_summarize.is_empty() {
        return None;
    }
    if compaction
        .summary_through_peer_id
        .as_deref()
        .is_some_and(|id| id == new_through_id)
    {
        return None;
    }

    Some(PeerInboxCompactionPlan {
        new_summary_through_peer_id: new_through_id,
        rows_to_summarize,
        prior_summary: (!compaction.summary.trim().is_empty()).then(|| compaction.summary.clone()),
        base_summary_through_peer_id: compaction.summary_through_peer_id.clone(),
    })
}

pub fn format_peer_rows_for_summary(
    rows: &[PeerInboxRow],
    from_agent_names: &HashMap<String, String>,
) -> String {
    let mut out = String::new();
    for row in rows {
        let name = from_agent_names
            .get(&row.from_agent_id)
            .cloned()
            .unwrap_or_else(|| row.from_agent_id.clone());
        out.push_str("peer from ");
        out.push_str(&name);
        out.push_str(": ");
        out.push_str(row.body.trim());
        out.push('\n');
    }
    out
}

fn peer_summarization_chat_messages(
    prior_summary: Option<&str>,
    batch: &[PeerInboxRow],
    from_agent_names: &HashMap<String, String>,
) -> Vec<ChatCompletionMessage> {
    let mut user_body = String::from(
        "Summarize the private peer message excerpt below for future context. \
Be concise; preserve facts and commitments. Reply with summary text only.\n\n",
    );
    if let Some(prior) = prior_summary.filter(|s| !s.trim().is_empty()) {
        user_body.push_str("Prior summary:\n");
        user_body.push_str(prior.trim());
        user_body.push_str("\n\nNew messages:\n");
    }
    user_body.push_str(&format_peer_rows_for_summary(batch, from_agent_names));
    vec![
        ChatCompletionMessage::system_user(
            "system",
            "You compress private peer message transcripts into durable summaries.",
        ),
        ChatCompletionMessage::system_user("user", user_body),
    ]
}

/// Run summarization LLM for peer inbox. Fail-soft: returns `None` on any error.
pub fn summarize_peer_inbox_for_compaction(
    llm: &OneTurnLlmBackend,
    byok: &ByokCredentials,
    plan: &PeerInboxCompactionPlan,
    from_agent_names: &HashMap<String, String>,
) -> Option<String> {
    match llm {
        OneTurnLlmBackend::Stub(_provider) => {
            Some(stub_peer_inbox_compaction_summary(&plan.rows_to_summarize))
        }
        OneTurnLlmBackend::OpenAiCompatible(provider) => {
            let api_key = byok.api_key().to_string();
            let provider = provider.clone();
            let from_agent_names = from_agent_names.clone();
            let messages = peer_summarization_chat_messages(
                plan.prior_summary.as_deref(),
                &plan.rows_to_summarize,
                &from_agent_names,
            );
            let result =
                std::thread::spawn(move || provider.complete_one_turn(&api_key, &messages)).join();
            match result {
                Ok(Ok(chunks)) => {
                    let joined = chunks.join("");
                    let trimmed = joined.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                Ok(Err(OpenAiCompatError::UpstreamFailed { .. })) | Err(_) => None,
            }
        }
    }
}

fn stub_peer_inbox_compaction_summary(batch: &[PeerInboxRow]) -> String {
    format!("{}{}", STUB_PEER_INBOX_SUMMARY_PREFIX, batch.len())
}

/// Turn inputs that size the compiled prompt when deciding whether peer compaction is needed.
#[derive(Debug, Clone, Copy)]
pub struct PeerInboxCompactionContext<'a> {
    pub skill_instructions: Option<&'a str>,
    pub agent_memory: Option<&'a str>,
    pub current_user_text: &'a str,
}

/// Read-only half of peer compaction: plan plus sender display names, when soft caps would be
/// exceeded for this recipient.
pub fn plan_peer_inbox_compaction_in_store(
    store: &SqliteStore,
    group_thread_id: &str,
    to_agent_id: &str,
    context: PeerInboxCompactionContext<'_>,
) -> Option<(PeerInboxCompactionPlan, HashMap<String, String>)> {
    plan_peer_inbox_compaction_in_store_with_workspace_agents_md(
        store,
        group_thread_id,
        to_agent_id,
        context,
        None,
    )
}

pub(crate) fn plan_peer_inbox_compaction_in_store_with_workspace_agents_md(
    store: &SqliteStore,
    group_thread_id: &str,
    to_agent_id: &str,
    context: PeerInboxCompactionContext<'_>,
    workspace_agents_md: Option<&str>,
) -> Option<(PeerInboxCompactionPlan, HashMap<String, String>)> {
    let compaction = store
        .get_peer_inbox_compaction(group_thread_id, to_agent_id)
        .unwrap_or_default();
    let peer_watermark = (!compaction.summary.trim().is_empty())
        .then_some(compaction.summary_through_peer_id.as_deref())
        .flatten();
    let all_rows = store
        .list_peer_inbox_for_recipient_from_watermark(
            group_thread_id,
            to_agent_id,
            peer_watermark,
            MAX_LLM_CONTEXT_MESSAGES,
        )
        .unwrap_or_default();
    let mut from_agent_names = HashMap::new();
    for row in &all_rows {
        if from_agent_names.contains_key(&row.from_agent_id) {
            continue;
        }
        let name = store
            .get_agent(&row.from_agent_id)
            .map(|agent| agent.name)
            .unwrap_or_else(|_| row.from_agent_id.clone());
        from_agent_names.insert(row.from_agent_id.clone(), name);
    }
    let thread_compaction = store
        .get_thread_compaction(group_thread_id)
        .unwrap_or_default();
    let thread_watermark = (!thread_compaction.summary.trim().is_empty())
        .then_some(thread_compaction.summary_through_id.as_deref())
        .flatten();
    let thread_history = store
        .list_messages_for_thread_from_watermark(
            group_thread_id,
            thread_watermark,
            MAX_LLM_CONTEXT_MESSAGES,
        )
        .unwrap_or_default();
    let thread_summary_chars = if !thread_compaction.summary.trim().is_empty() {
        thread_summary_system_content(&thread_compaction.summary).len()
    } else {
        0
    };
    let tail_rows =
        peer_rows_after_watermark(&all_rows, compaction.summary_through_peer_id.as_deref());
    let name_lookup = |from_id: &str| {
        from_agent_names
            .get(from_id)
            .cloned()
            .unwrap_or_else(|| from_id.to_string())
    };
    if !compile_would_exceed_soft_caps_with_workspace_agents_md(
        context.skill_instructions,
        workspace_agents_md,
        context.agent_memory,
        thread_summary_chars,
        &compaction,
        &tail_rows,
        name_lookup,
        &thread_history,
        context.current_user_text,
    ) {
        return None;
    }
    let plan = plan_peer_inbox_compaction(&all_rows, &compaction)?;
    Some((plan, from_agent_names))
}

/// Write half of peer compaction (compare-and-set on the recipient's watermark).
pub fn apply_peer_inbox_compaction(
    store: &SqliteStore,
    group_thread_id: &str,
    to_agent_id: &str,
    plan: &PeerInboxCompactionPlan,
    summary_text: &str,
) -> bool {
    let current = store
        .get_peer_inbox_compaction(group_thread_id, to_agent_id)
        .unwrap_or_default();
    if current.summary_through_peer_id != plan.base_summary_through_peer_id {
        return false;
    }
    store
        .update_peer_inbox_compaction(
            group_thread_id,
            to_agent_id,
            summary_text,
            &plan.new_summary_through_peer_id,
        )
        .is_ok()
}

/// Plan under the store lock, summarize with the lock released, then apply under the lock.
pub fn compact_peer_inbox_with(
    store: &Mutex<SqliteStore>,
    group_thread_id: &str,
    to_agent_id: &str,
    context: PeerInboxCompactionContext<'_>,
    summarize: impl FnOnce(&PeerInboxCompactionPlan, &HashMap<String, String>) -> Option<String>,
) -> Option<String> {
    let (plan, from_agent_names) = {
        let guard = store.lock().ok()?;
        plan_peer_inbox_compaction_in_store(&guard, group_thread_id, to_agent_id, context)?
    };
    let summary_text = summarize(&plan, &from_agent_names)?;
    let guard = store.lock().ok()?;
    apply_peer_inbox_compaction(&guard, group_thread_id, to_agent_id, &plan, &summary_text)
        .then_some(summary_text)
}

/// Apply peer inbox compaction when combined compile would exceed soft caps. Fail-soft.
pub fn try_compact_peer_inbox_in_store(
    store: &Mutex<SqliteStore>,
    group_thread_id: &str,
    to_agent_id: &str,
    context: PeerInboxCompactionContext<'_>,
    llm: &OneTurnLlmBackend,
    byok: &ByokCredentials,
) -> Option<String> {
    compact_peer_inbox_with(
        store,
        group_thread_id,
        to_agent_id,
        context,
        |plan, from_agent_names| {
            summarize_peer_inbox_for_compaction(llm, byok, plan, from_agent_names)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer_row(id: &str, body: &str) -> PeerInboxRow {
        PeerInboxRow {
            id: id.into(),
            from_agent_id: "a1".into(),
            body: body.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            delivered: false,
        }
    }

    #[test]
    fn peer_watermark_splits_tail() {
        let rows: Vec<PeerInboxRow> = (0..20)
            .map(|i| peer_row(&format!("p{i}"), &format!("b{i}")))
            .collect();
        let tail = peer_rows_after_watermark(&rows, Some("p3"));
        assert_eq!(tail.len(), 16);
        assert_eq!(tail[0].id, "p4");
    }

    #[test]
    fn peer_plan_requires_more_than_tail_rows() {
        let rows: Vec<PeerInboxRow> = (0..10).map(|i| peer_row(&format!("p{i}"), "x")).collect();
        let compaction = PeerInboxCompactionState::default();
        assert!(plan_peer_inbox_compaction(&rows, &compaction).is_none());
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

    struct Fixture {
        store: Mutex<SqliteStore>,
        group_id: String,
        to_agent: String,
    }

    fn store_with_long_inbox() -> Fixture {
        let store = SqliteStore::open(temp_store_path()).expect("open");
        store.migrate().expect("migrate");
        let from = store.create_agent("Morgan").expect("agent");
        let to = store.create_agent("Jordan").expect("agent");
        let (group, _) = store
            .create_group_thread(&[from.id.clone(), to.id.clone()])
            .expect("group");
        let body = "x".repeat(2_000);
        for _ in 0..40 {
            store
                .insert_agent_peer_message(&group.id, &from.id, &to.id, &body, false)
                .expect("peer row");
        }
        Fixture {
            store: Mutex::new(store),
            group_id: group.id,
            to_agent: to.id,
        }
    }

    fn compact(
        fx: &Fixture,
        summarize: impl FnOnce(&PeerInboxCompactionPlan, &HashMap<String, String>) -> Option<String>,
    ) -> Option<String> {
        compact_peer_inbox_with(
            &fx.store,
            &fx.group_id,
            &fx.to_agent,
            PeerInboxCompactionContext {
                skill_instructions: None,
                agent_memory: None,
                current_user_text: "next",
            },
            summarize,
        )
    }

    #[test]
    fn peer_summarizer_runs_without_holding_the_store_lock() {
        let fx = store_with_long_inbox();
        let mut lock_was_free = false;
        let applied = compact(&fx, |_plan, _names| {
            lock_was_free = fx.store.try_lock().is_ok();
            Some("peer summary".into())
        });
        assert!(
            lock_was_free,
            "summarization must not run under the store lock"
        );
        assert_eq!(applied.as_deref(), Some("peer summary"));
    }

    #[test]
    fn peer_apply_is_skipped_when_the_watermark_moved_during_summarization() {
        let fx = store_with_long_inbox();
        let applied = compact(&fx, |plan, _names| {
            let guard = fx.store.lock().expect("lock");
            guard
                .update_peer_inbox_compaction(
                    &fx.group_id,
                    &fx.to_agent,
                    "concurrent",
                    &plan.new_summary_through_peer_id,
                )
                .expect("concurrent compaction");
            Some("stale".into())
        });
        assert!(applied.is_none(), "stale summary must not overwrite");
        let guard = fx.store.lock().expect("lock");
        let state = guard
            .get_peer_inbox_compaction(&fx.group_id, &fx.to_agent)
            .expect("state");
        assert_eq!(state.summary, "concurrent");
    }
}
