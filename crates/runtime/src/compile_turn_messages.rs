//! Compile SQLite thread transcript + current user turn into OpenAI chat `messages[]`.
//!
//! Optional thread summary (system) + tail after watermark; soft trim remains fail-soft.
//!
//! System rows are assembled in one fixed order (see [`compile_turn`]); callers never insert
//! System hints into an already compiled list.

use std::collections::HashMap;

use crate::agent_identity::{
    AgentIdentityProfile, GROUP_CANAL_USER_SPEAKER_LABEL, agent_identity_system_content,
};
use crate::agent_memory::agent_memory_system_content;
use crate::agent_peer_pm::{
    PeerLane, peer_inbox_summary_active, peer_inbox_summary_system_content, peer_inbox_system_line,
    peer_inbox_tail_system_lines,
};
use crate::openai_compat::{ChatCompletionMessage, ChatImage};
use crate::store::{
    AttachmentRef, Message, MessageRole, PeerInboxCompactionState, PeerInboxRow,
    ThreadCompactionState,
};
use crate::thread_compaction::{THREAD_COMPACTION_TAIL_MESSAGES, messages_after_watermark};
use crate::workspace_agents_md::workspace_agents_md_system_content;

/// Recipient-scoped peer inbox lane for group canal compile.
#[derive(Debug, Clone)]
pub struct PeerInboxCompileInput {
    pub compaction: PeerInboxCompactionState,
    pub all_rows: Vec<PeerInboxRow>,
    pub from_agent_names: HashMap<String, String>,
    /// Injected wall clock for relative PM ages (`None` → ages omitted).
    pub now_unix_secs: Option<u64>,
}

/// Compiled messages plus the peer rows rendered in the New block (after soft trim), so the
/// Caller marks exactly those delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTurn {
    pub messages: Vec<ChatCompletionMessage>,
    pub new_peer_row_ids: Vec<String>,
    /// Count of trailing non-`system` rows in `messages` belonging to the active turn (never dropped under char budget).
    pub pinned_non_system_tail: usize,
}

/// One rendered peer row (Seen rows first, then New, each oldest first).
#[derive(Debug, Clone)]
struct PeerLine {
    row_id: String,
    lane: PeerLane,
    text: String,
}

/// Optional transcript shaping for group canal turns.
#[derive(Debug, Clone, Default)]
pub struct CompileTranscriptOptions {
    /// Map member `agent_id` → display `name` for speaker labels on canal history rows.
    pub group_canal_speaker_names: Option<HashMap<String, String>>,
    /// Member whose LLM call is compiled: its own canal rows stay `assistant` (unprefixed) and
    /// Every other member's rows become `user` lines prefixed with the speaker name.
    pub acting_agent_id: Option<String>,
}

/// How the current turn's input reaches the compiled transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentTurnInput<'a> {
    /// Not persisted yet (DM): appended once unless the last history row already equals it.
    AppendNew(&'a str),
    /// Already persisted in `thread_history` (group canal): never re-appended, kept through trim.
    InHistory { message_id: &'a str },
    /// Runtime-authored user line (peer PM wake): appended unlabeled, never persisted.
    Synthetic(&'a str),
}

/// Turn-ingress system hints placed at fixed slots by [`compile_turn`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnSystemHints {
    /// Group addressing hint (mentioned / broadcast / continuation / peer wake), placed in the
    /// Wake tail after the transcript so it never invalidates the leading system/tools/transcript KV cache.
    pub addressing: Option<String>,
    /// Static thread/agent hints placed in the leading system prefix right after acting identity
    /// (current date, tool offers, room or DM framing, roster, speaking identity, circle lead).
    pub trailing: Vec<String>,
    /// Volatile per-wake hints placed in the wake tail after the transcript (sent peer whispers,
    /// User preemption notice, already-posted circle members).
    pub wake_tail: Vec<String>,
}

impl TurnSystemHints {
    fn chars(&self) -> usize {
        self.addressing.as_deref().map(str::len).unwrap_or(0)
            + self.trailing.iter().map(String::len).sum::<usize>()
            + self.wake_tail.iter().map(String::len).sum::<usize>()
    }
}

/// Everything one LLM completion is compiled from.
#[derive(Debug, Clone, Copy)]
pub struct CompileTurnInput<'a> {
    pub skill_instructions: Option<&'a str>,
    pub workspace_agents_md: Option<&'a str>,
    pub agent_memory: Option<&'a str>,
    /// Compact structured active working plan for this `(thread, agent)` (KV-cache-safe dynamic tail).
    pub active_plan: Option<&'a str>,
    /// Compact verified tool execution ledger for this `(thread, agent)` (KV-cache-safe dynamic tail).
    pub tool_execution_ledger: Option<&'a str>,
    /// Store order (`created_at ASC, id ASC`).
    pub thread_history: &'a [Message],
    pub current_turn: CurrentTurnInput<'a>,
    /// Human user row id for the active group turn (pins that row and subsequent active-turn canal
    /// posts even when `current_turn` is [`CurrentTurnInput::Synthetic`], e.g. on `PeerPmWake`).
    pub active_turn_user_message_id: Option<&'a str>,
    pub compaction: Option<&'a ThreadCompactionState>,
    pub transcript_options: Option<&'a CompileTranscriptOptions>,
    pub acting_agent_identity: Option<&'a AgentIdentityProfile>,
    pub peer_inbox: Option<&'a PeerInboxCompileInput>,
    pub system_hints: Option<&'a TurnSystemHints>,
    /// Image attachments per message id (ordered by position) for human user rows.
    pub attachments: Option<&'a HashMap<String, Vec<AttachmentRef>>>,
    /// Extra characters reserved for accumulated tool-loop rounds during mid-turn rebuilds.
    pub reserved_chars: usize,
    /// Soft character cap applied during [`compile_turn_with_report`] (defaults to [`COMPILED_MESSAGES_MAX_CHARS`]).
    pub max_chars: usize,
}

impl<'a> CompileTurnInput<'a> {
    /// Minimal input: history + current turn, every optional block absent.
    pub fn new(thread_history: &'a [Message], current_turn: CurrentTurnInput<'a>) -> Self {
        Self {
            skill_instructions: None,
            workspace_agents_md: None,
            agent_memory: None,
            active_plan: None,
            tool_execution_ledger: None,
            thread_history,
            current_turn,
            active_turn_user_message_id: None,
            compaction: None,
            transcript_options: None,
            acting_agent_identity: None,
            peer_inbox: None,
            system_hints: None,
            attachments: None,
            reserved_chars: 0,
            max_chars: COMPILED_MESSAGES_MAX_CHARS,
        }
    }
}

/// `true` when `row` is an internal runtime continuation (`MessageRole::System` with a
/// `[Permissions: ...]` or `[Vault: ...]` prefix), never a real human `MessageRole::User` row.
pub(crate) fn is_internal_system_continuation_row(row: &Message) -> bool {
    row.role == MessageRole::System && crate::turns::is_system_continuation_turn_message(&row.body)
}

/// Max transcript rows (store history + current user), excluding optional skill system.
pub const THREAD_HISTORY_MAX_MESSAGES: usize = 32;

/// Canal rows kept before new peer PMs are trimmed (seen PMs always go first).
pub const GROUP_TRANSCRIPT_TRIM_FLOOR: usize = THREAD_COMPACTION_TAIL_MESSAGES / 2;

/// Soft cap on total UTF-8 bytes/chars across all compiled message bodies (inter-turn history).
pub const COMPILED_MESSAGES_MAX_CHARS: usize = 160_000;

/// Soft cap on total UTF-8 bytes/chars across compiled base + tool-loop rounds (`step > 0`).
pub const TOOL_LOOP_MESSAGES_MAX_CHARS: usize = 320_000;

/// Leading bytes kept when compacting an older tool output during a multi-step tool loop.
pub const TOOL_OUTPUT_HEAD_PREVIEW_CHARS: usize = 400;

/// Trailing bytes kept when compacting an older tool output during a multi-step tool loop.
pub const TOOL_OUTPUT_TAIL_PREVIEW_CHARS: usize = 200;

/// Fixed prefix for the compaction summary system message.
pub const THREAD_SUMMARY_SYSTEM_PREFIX: &str = "Thread summary:\n";

/// Placeholder substituted inside compacted older tool results when a multi-step tool loop exceeds budget.
pub const TOOL_OUTPUT_TRIMMED_PLACEHOLDER: &str = "[tool output trimmed for context budget]";

/// Number of most recent tool-loop rounds whose `tool_results` stay verbatim before archive pruning.
pub const RECENT_INTACT_TOOL_ROUNDS: usize = 2;

/// Minimum character/byte size above which an older digested tool output is replaced by a compact
/// SQLite `tool_archives` stub.
pub const PRUNED_TOOL_RESULT_THRESHOLD_CHARS: usize = 1_200;

const PRUNED_TOOL_HEAD_PREVIEW_CHARS: usize = 160;
const PRUNED_TOOL_TAIL_PREVIEW_CHARS: usize = 120;

fn flat_micro_preview(raw: &str, head_chars: usize, tail_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let total = flat.chars().count();
    if total <= head_chars + tail_chars + 8 {
        return flat;
    }
    let head: String = flat.chars().take(head_chars).collect();
    let tail: String = flat
        .chars()
        .skip(total.saturating_sub(tail_chars))
        .collect();
    format!("{head} ... {tail}")
}

/// Replace an oversized older `tool_result` with a deterministic 1-line stub referencing its
/// persisted `tool_archives` row (`call_id`) and reminding the model to rely on `Verified facts`
/// or `read_tool_archive` rather than re-running discovery commands.
pub fn prune_digested_tool_output(call_id: Option<&str>, content: &str) -> String {
    if content.len() <= PRUNED_TOOL_RESULT_THRESHOLD_CHARS {
        return content.to_string();
    }
    let cid = call_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("?");
    let parsed_json = serde_json::from_str::<serde_json::Value>(content).ok();
    let exit_part = parsed_json
        .as_ref()
        .and_then(|v| v.get("exit_code"))
        .and_then(serde_json::Value::as_i64)
        .map(|code| format!(", exit={code}"))
        .unwrap_or_default();
    let body_for_stats = parsed_json
        .as_ref()
        .and_then(|v| {
            v.get("stdout")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| v.get("text").and_then(serde_json::Value::as_str))
        })
        .unwrap_or(content);
    let total_chars = content.chars().count();
    let total_lines = body_for_stats.lines().count().max(1);
    let preview = flat_micro_preview(
        body_for_stats,
        PRUNED_TOOL_HEAD_PREVIEW_CHARS,
        PRUNED_TOOL_TAIL_PREVIEW_CHARS,
    );
    format!(
        "[Output archived in SQLite as call_id={cid:?} ({total_chars} chars, {total_lines} lines{exit_part}) — Extracted facts stay pinned in Verified facts; call read_tool_archive(call_id={cid:?}, query=\"...\") only if specific raw lines are needed. Preview: {preview}]"
    )
}

/// Shrink an oversized older tool output to a UTF-8-safe head + tail preview with explicit omitted
/// volume metadata so reasoning models retain discovered identifiers and exit summaries even when
/// raw tool dumps are compacted.
pub fn compact_tool_output_for_budget(content: &str) -> String {
    let min_shrink_len = TOOL_OUTPUT_HEAD_PREVIEW_CHARS + 120 + TOOL_OUTPUT_TAIL_PREVIEW_CHARS;
    if content.len() <= min_shrink_len {
        return content.to_string();
    }
    let head_end = content.floor_char_boundary(TOOL_OUTPUT_HEAD_PREVIEW_CHARS);
    let tail_start =
        content.ceil_char_boundary(content.len().saturating_sub(TOOL_OUTPUT_TAIL_PREVIEW_CHARS));
    if head_end >= tail_start {
        return content.to_string();
    }
    let head = &content[..head_end];
    let tail = &content[tail_start..];
    let total_chars = content.chars().count();
    let kept_chars = head.chars().count() + tail.chars().count();
    let omitted_chars = total_chars.saturating_sub(kept_chars);
    let omitted_bytes = content.len().saturating_sub(head.len() + tail.len());
    let marker = format!(
        "\n...{TOOL_OUTPUT_TRIMMED_PLACEHOLDER}: omitted {omitted_chars} of {total_chars} chars ({omitted_bytes} bytes)...\n"
    );
    format!("{head}{marker}{tail}")
}

/// Total UTF-8 bytes across `rounds` once older rounds (`0..rounds.len() - 1`) are compacted with
/// [`compact_tool_output_for_budget`] while the latest round remains intact.
pub fn compacted_tool_loop_rounds_chars(rounds: &[ToolLoopRound]) -> usize {
    let older_end = rounds.len().saturating_sub(1);
    let older_chars: usize = rounds
        .iter()
        .take(older_end)
        .map(|round| {
            round.assistant.content.len()
                + round
                    .tool_results
                    .iter()
                    .map(|m| compact_tool_output_for_budget(&m.content).len())
                    .sum::<usize>()
        })
        .sum();
    let latest_chars = rounds.last().map(ToolLoopRound::chars).unwrap_or(0);
    older_chars.saturating_add(latest_chars)
}

/// One completed tool-call round (`assistant` with `tool_calls` + matching `tool` result rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLoopRound {
    pub assistant: ChatCompletionMessage,
    pub tool_results: Vec<ChatCompletionMessage>,
}

impl ToolLoopRound {
    /// Total UTF-8 bytes across `assistant.content` and all `tool_results[].content`.
    pub fn chars(&self) -> usize {
        self.assistant.content.len()
            + self
                .tool_results
                .iter()
                .map(|m| m.content.len())
                .sum::<usize>()
    }
}

/// Rebuild the prompt message list for a subsequent tool-loop step (`step > 0`), enforcing
/// `max_chars` while keeping every `assistant(tool_calls) ↔ tool(tool_call_id)` pair valid.
///
/// Trimming order when `base_messages + rounds` exceeds `max_chars`:
/// 1. Compact `tool_results[].content` in older rounds (`0..rounds.len() - 1`) to a head+tail
///    preview ([`compact_tool_output_for_budget`]), oldest round first; the latest round stays intact.
/// 2. Drop oldest prior-turn non-`system` rows from `base_messages`, keeping the active-turn tail.
/// 3. If still above `max_chars`, collapse older previews down to [`TOOL_OUTPUT_TRIMMED_PLACEHOLDER`].
pub fn rebuild_tool_loop_messages(
    base_messages: &[ChatCompletionMessage],
    rounds: &[ToolLoopRound],
    max_chars: usize,
) -> Vec<ChatCompletionMessage> {
    rebuild_tool_loop_messages_with_pinned_tail(base_messages, rounds, max_chars, 1)
}

/// Like [`rebuild_tool_loop_messages`], keeping at least `pinned_non_system_tail` trailing
/// non-`system` rows in `base_messages` pinned against char-budget trimming.
pub fn rebuild_tool_loop_messages_with_pinned_tail(
    base_messages: &[ChatCompletionMessage],
    rounds: &[ToolLoopRound],
    max_chars: usize,
    pinned_non_system_tail: usize,
) -> Vec<ChatCompletionMessage> {
    rebuild_tool_loop_messages_with_archive_pruning(
        base_messages,
        rounds,
        max_chars,
        pinned_non_system_tail,
        false,
    )
}

/// Rebuild the prompt message list for a subsequent tool-loop step (`step > 0`), optionally
/// applying proactive asymmetric pruning on older digested tool outputs backed by `tool_archives`.
///
/// When `archive_pruning_enabled` is `true`, any oversized tool output (`> 1,200` chars) that is:
/// - strictly older than the last `RECENT_INTACT_TOOL_ROUNDS` (2) rounds, OR
/// - from a round strictly preceding an `update_plan` checkpoint round
///
/// is immediately replaced with [`prune_digested_tool_output`] so verbose infrastructure dumps
/// never drown model attention across multi-step discovery & implementation loops.
pub fn rebuild_tool_loop_messages_with_archive_pruning(
    base_messages: &[ChatCompletionMessage],
    rounds: &[ToolLoopRound],
    max_chars: usize,
    pinned_non_system_tail: usize,
    archive_pruning_enabled: bool,
) -> Vec<ChatCompletionMessage> {
    let mut base: Vec<ChatCompletionMessage> = base_messages.to_vec();
    let mut rounds: Vec<ToolLoopRound> = rounds.to_vec();

    if archive_pruning_enabled && rounds.len() > 1 {
        let last_plan_checkpoint_idx = rounds.iter().rposition(|r| {
            r.assistant
                .tool_calls
                .iter()
                .any(|tc| tc.tool_name == crate::working_plan::UPDATE_PLAN_TOOL_NAME)
        });
        let intact_tail_start = rounds.len().saturating_sub(RECENT_INTACT_TOOL_ROUNDS);
        for (round_idx, round) in rounds.iter_mut().enumerate() {
            let before_plan_checkpoint =
                last_plan_checkpoint_idx.is_some_and(|cp_idx| round_idx < cp_idx);
            let outside_intact_tail = round_idx < intact_tail_start;
            if !before_plan_checkpoint && !outside_intact_tail {
                continue;
            }
            for (msg_idx, tool_msg) in round.tool_results.iter_mut().enumerate() {
                let tc_name = round
                    .assistant
                    .tool_calls
                    .get(msg_idx)
                    .map(|tc| tc.tool_name.as_str())
                    .unwrap_or("");
                if matches!(
                    tc_name,
                    crate::working_plan::UPDATE_PLAN_TOOL_NAME
                        | crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME
                ) {
                    continue;
                }
                let call_id = tool_msg.tool_call_id.as_deref().or_else(|| {
                    round
                        .assistant
                        .tool_calls
                        .get(msg_idx)
                        .map(|tc| tc.call_id.as_str())
                });
                let pruned = prune_digested_tool_output(call_id, &tool_msg.content);
                if pruned.len() < tool_msg.content.len() {
                    tool_msg.content = pruned;
                }
            }
        }
    }

    let mut current_chars: usize = base.iter().map(|m| m.content.len()).sum::<usize>()
        + rounds.iter().map(ToolLoopRound::chars).sum::<usize>();

    // 1. Compact older tool-loop rounds' tool outputs to head+tail previews first (keep latest intact).
    let older_end = rounds.len().saturating_sub(1);
    'preview_rounds: for round in rounds.iter_mut().take(older_end) {
        for tool_msg in &mut round.tool_results {
            if current_chars <= max_chars {
                break 'preview_rounds;
            }
            let compacted = compact_tool_output_for_budget(&tool_msg.content);
            if compacted.len() < tool_msg.content.len() {
                let saved = tool_msg.content.len() - compacted.len();
                tool_msg.content = compacted;
                current_chars = current_chars.saturating_sub(saved);
            }
        }
    }

    // 2. Trim oldest unpinned prior-turn non-system rows from base_messages.
    let keep_tail = pinned_non_system_tail.max(1);
    while current_chars > max_chars {
        let non_system_indices: Vec<usize> = base
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| (m.role != "system").then_some(idx))
            .collect();
        if non_system_indices.len() <= keep_tail {
            break;
        }
        let drop_idx = non_system_indices[0];
        let removed = base.remove(drop_idx);
        current_chars = current_chars.saturating_sub(removed.content.len());
    }

    // 3. Final fallback when even head+tail previews + pinned base exceed a tight max_chars.
    'bare_rounds: for round in rounds.iter_mut().take(older_end) {
        for tool_msg in &mut round.tool_results {
            if current_chars <= max_chars {
                break 'bare_rounds;
            }
            if tool_msg.content.len() > TOOL_OUTPUT_TRIMMED_PLACEHOLDER.len() {
                let saved = tool_msg.content.len() - TOOL_OUTPUT_TRIMMED_PLACEHOLDER.len();
                tool_msg.content = TOOL_OUTPUT_TRIMMED_PLACEHOLDER.to_string();
                current_chars = current_chars.saturating_sub(saved);
            }
        }
    }

    let extra: usize = rounds.iter().map(|r| 1 + r.tool_results.len()).sum();
    let mut out = Vec::with_capacity(base.len() + extra);
    out.extend(base);
    for round in rounds {
        out.push(round.assistant);
        out.extend(round.tool_results);
    }
    out
}

/// Build OpenAI-compatible chat messages for one LLM completion.
///
/// - Optional `skill_instructions` → single leading **system** message (never counted toward
///   [`THREAD_HISTORY_MAX_MESSAGES`]).
/// - `thread_history` must be store order (`created_at ASC, id ASC`).
/// - `current_user_text` is appended once unless the last history row is already that user body.
/// - Empty store bodies are skipped.
/// - Soft trim drops oldest transcript rows first; the latest user message is always kept.
pub fn compile_turn_messages(
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    thread_history: &[Message],
    current_user_text: &str,
) -> Vec<ChatCompletionMessage> {
    compile_turn_messages_with_compaction(
        skill_instructions,
        agent_memory,
        thread_history,
        current_user_text,
        None,
        None,
        None,
        None,
    )
}

/// Like [`compile_turn_messages`] with optional persisted compaction (summary + watermark).
#[allow(clippy::too_many_arguments)]
pub fn compile_turn_messages_with_compaction(
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    thread_history: &[Message],
    current_user_text: &str,
    compaction: Option<&ThreadCompactionState>,
    transcript_options: Option<&CompileTranscriptOptions>,
    acting_agent_identity: Option<&AgentIdentityProfile>,
    peer_inbox: Option<&PeerInboxCompileInput>,
) -> Vec<ChatCompletionMessage> {
    compile_turn(&CompileTurnInput {
        skill_instructions,
        workspace_agents_md: None,
        agent_memory,
        active_plan: None,
        tool_execution_ledger: None,
        thread_history,
        current_turn: CurrentTurnInput::AppendNew(current_user_text),
        active_turn_user_message_id: None,
        compaction,
        transcript_options,
        acting_agent_identity,
        peer_inbox,
        system_hints: None,
        attachments: None,
        reserved_chars: 0,
        max_chars: COMPILED_MESSAGES_MAX_CHARS,
    })
}

/// Compile one completion. System order is fixed:
/// Skill → identity → trailing hints (date, tools, skills, framing, roster) →
/// workspace `~/AGENTS.md` → memory → thread summary → peer summary → transcript →
/// peer lines → addressing → wake tail.
pub fn compile_turn(input: &CompileTurnInput<'_>) -> Vec<ChatCompletionMessage> {
    compile_turn_with_report(input).messages
}

/// [`compile_turn`] plus the ids of peer rows rendered as New.
pub fn compile_turn_with_report(input: &CompileTurnInput<'_>) -> CompiledTurn {
    let history_for_compile = match input.compaction {
        Some(state) if thread_summary_active(state) => {
            messages_after_watermark(input.thread_history, state.summary_through_id.as_deref())
        }
        _ => input.thread_history.to_vec(),
    };
    let mut transcript = transcript_from_store(
        &history_for_compile,
        input.current_turn,
        input.active_turn_user_message_id,
        input.transcript_options,
        input.attachments,
    );

    let mut peer_tail_lines = input.peer_inbox.map(peer_lines).unwrap_or_default();

    let identity_content = input
        .acting_agent_identity
        .filter(|p| !p.name.trim().is_empty())
        .map(agent_identity_system_content);
    let fixed_system_chars = identity_content.as_deref().map(str::len).unwrap_or(0)
        + input.system_hints.map(TurnSystemHints::chars).unwrap_or(0)
        + input.reserved_chars;

    soft_trim_transcript_with_peer(
        &TrimBudget {
            skill_instructions: input.skill_instructions,
            workspace_agents_md: input.workspace_agents_md,
            agent_memory: input.agent_memory,
            active_plan: input.active_plan,
            tool_execution_ledger: input.tool_execution_ledger,
            compaction: input.compaction,
            peer_compaction: input.peer_inbox.map(|p| &p.compaction),
            fixed_system_chars,
            max_chars: input.max_chars,
        },
        &mut peer_tail_lines,
        &mut transcript,
    );
    let pinned_non_system_tail = transcript
        .iter()
        .rev()
        .filter(|line| line.message.role != "system")
        .take_while(|line| line.pinned || line.active_turn)
        .count()
        .max(1);
    let new_peer_row_ids = peer_tail_lines
        .iter()
        .filter(|line| line.lane == PeerLane::New)
        .map(|line| line.row_id.clone())
        .collect();
    CompiledTurn {
        messages: assemble_system_and_transcript(
            input,
            identity_content,
            &peer_tail_lines,
            transcript,
        ),
        new_peer_row_ids,
        pinned_non_system_tail,
    }
}

/// Peer rows after the summary watermark: Seen block, then New block (each oldest first).
/// Relative ages are intentionally omitted so prompt tokens never mutate as wall-clock minutes pass.
fn peer_lines(peer: &PeerInboxCompileInput) -> Vec<PeerLine> {
    let tail_rows = peer_inbox_rows_after_watermark(
        &peer.all_rows,
        peer.compaction.summary_through_peer_id.as_deref(),
    );
    let line_for = |row: &PeerInboxRow| {
        let lane = PeerLane::of(row);
        let name = peer
            .from_agent_names
            .get(&row.from_agent_id)
            .cloned()
            .unwrap_or_else(|| row.from_agent_id.clone());
        PeerLine {
            row_id: row.id.clone(),
            lane,
            text: peer_inbox_system_line(lane, &name, None, &row.body),
        }
    };
    let (seen, new): (Vec<&PeerInboxRow>, Vec<&PeerInboxRow>) = tail_rows
        .iter()
        .partition(|row| PeerLane::of(row) == PeerLane::Seen);
    seen.into_iter().chain(new).map(line_for).collect()
}

/// UTF-8 size of peer inbox summary + tail lines (compile budget).
pub fn peer_inbox_compile_block_chars(
    _compaction: &PeerInboxCompactionState,
    tail_rows: &[PeerInboxRow],
    from_name: impl Fn(&str) -> String,
) -> usize {
    let tail_lines = peer_inbox_tail_system_lines(tail_rows, from_name);
    tail_lines.iter().map(|l| l.len()).sum::<usize>()
}

/// Whether a full compile (canal + peer lane + user) would exceed soft caps.
#[allow(clippy::too_many_arguments)]
pub fn compile_would_exceed_soft_caps(
    skill_instructions: Option<&str>,
    agent_memory: Option<&str>,
    thread_summary_chars: usize,
    peer_compaction: &PeerInboxCompactionState,
    peer_tail_rows: &[PeerInboxRow],
    from_name: impl Fn(&str) -> String,
    thread_history: &[Message],
    current_user_text: &str,
) -> bool {
    compile_would_exceed_soft_caps_with_workspace_agents_md(
        skill_instructions,
        None,
        agent_memory,
        thread_summary_chars,
        peer_compaction,
        peer_tail_rows,
        from_name,
        thread_history,
        current_user_text,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_would_exceed_soft_caps_with_workspace_agents_md(
    skill_instructions: Option<&str>,
    workspace_agents_md: Option<&str>,
    agent_memory: Option<&str>,
    thread_summary_chars: usize,
    peer_compaction: &PeerInboxCompactionState,
    peer_tail_rows: &[PeerInboxRow],
    from_name: impl Fn(&str) -> String,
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
    let peer_tail_chars =
        peer_inbox_compile_block_chars(peer_compaction, peer_tail_rows, from_name);
    let peer_summary_chars = if peer_compaction.summary.trim().is_empty() {
        0
    } else {
        peer_inbox_summary_system_content(&peer_compaction.summary).len()
    };
    let message_count = transcript.len()
        + peer_tail_rows.len()
        + usize::from(!peer_compaction.summary.trim().is_empty());
    message_count > THREAD_HISTORY_MAX_MESSAGES
        || skill_instructions.map(str::len).unwrap_or(0)
            + workspace_agents_md
                .filter(|m| !m.trim().is_empty())
                .map(|m| workspace_agents_md_system_content(m).len())
                .unwrap_or(0)
            + agent_memory
                .filter(|m| !m.trim().is_empty())
                .map(|m| agent_memory_system_content(m).len())
                .unwrap_or(0)
            + thread_summary_chars
            + peer_summary_chars
            + peer_tail_chars
            + transcript.iter().map(|m| m.content.len()).sum::<usize>()
            > COMPILED_MESSAGES_MAX_CHARS
}

fn peer_inbox_rows_after_watermark(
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

pub(crate) fn thread_summary_active(state: &ThreadCompactionState) -> bool {
    !state.summary.trim().is_empty()
}

/// Wire body for the summary system message (prefix + stored summary text).
pub fn thread_summary_system_content(summary: &str) -> String {
    format!("{}{}", THREAD_SUMMARY_SYSTEM_PREFIX, summary.trim())
}

/// One compiled transcript row; `pinned` survives both message-count and char-budget soft trim,
/// while `active_turn` rows (human question + canal posts of the active turn) never drop for
/// char-budget pressure.
#[derive(Debug, Clone)]
struct TranscriptLine {
    message: ChatCompletionMessage,
    pinned: bool,
    active_turn: bool,
}

fn transcript_from_store(
    history: &[Message],
    current_turn: CurrentTurnInput<'_>,
    active_turn_user_message_id: Option<&str>,
    options: Option<&CompileTranscriptOptions>,
    attachments: Option<&HashMap<String, Vec<AttachmentRef>>>,
) -> Vec<TranscriptLine> {
    let current_is_continuation = match current_turn {
        CurrentTurnInput::InHistory { message_id } => history
            .iter()
            .find(|row| row.id == message_id)
            .is_some_and(is_internal_system_continuation_row),
        CurrentTurnInput::AppendNew(text) => {
            let trimmed = text.trim();
            !trimmed.is_empty()
                && history.last().is_some_and(|row| {
                    is_internal_system_continuation_row(row) && row.body.trim() == trimmed
                })
        }
        CurrentTurnInput::Synthetic(_) => false,
    };
    let active_human_history_idx = if current_is_continuation {
        history
            .iter()
            .rposition(|row| row.role == MessageRole::User)
    } else {
        None
    };
    let pinned_id = if current_is_continuation {
        active_human_history_idx.map(|idx| history[idx].id.as_str())
    } else {
        active_turn_user_message_id.or(match current_turn {
            CurrentTurnInput::InHistory { message_id } => Some(message_id),
            CurrentTurnInput::AppendNew(_) | CurrentTurnInput::Synthetic(_) => None,
        })
    };
    let mut in_active_turn = false;
    let mut last_human_user_line = None;
    let mut active_continuations: Vec<&str> = Vec::new();
    let mut transcript: Vec<TranscriptLine> = Vec::with_capacity(history.len());
    for (idx, row) in history.iter().enumerate() {
        if is_internal_system_continuation_row(row) {
            if current_is_continuation && active_human_history_idx.is_none_or(|h_idx| idx > h_idx) {
                let trimmed = row.body.trim();
                if !trimmed.is_empty() {
                    active_continuations.push(trimmed);
                }
            }
            continue;
        }
        let images: Vec<ChatImage> = match (row.role, attachments) {
            (MessageRole::User, Some(map)) => map
                .get(&row.id)
                .map(|refs| {
                    refs.iter()
                        .map(|r| ChatImage {
                            id: r.id.clone(),
                            mime: r.mime.clone(),
                            inline: false,
                            data_url: None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let message = if images.is_empty() {
            store_message_to_chat(row, options)
        } else {
            // Image-only rows have an empty body but still belong in the transcript.
            Some(store_user_row_with_images(row, options, images))
        };
        let Some(message) = message else { continue };
        if row.role == MessageRole::User {
            last_human_user_line = Some(transcript.len());
        }
        let is_pinned_user = pinned_id == Some(row.id.as_str());
        if is_pinned_user {
            in_active_turn = true;
        }
        transcript.push(TranscriptLine {
            message,
            pinned: is_pinned_user,
            active_turn: in_active_turn,
        });
    }
    // Only the last human user message carries its images inline (continuation wakes included).
    if let Some(index) = last_human_user_line {
        for image in &mut transcript[index].message.images {
            image.inline = true;
        }
    }

    if current_is_continuation && !active_continuations.is_empty() {
        let coalesced =
            crate::tool_context_ledger::coalesce_active_system_continuations(&active_continuations);
        if !coalesced.is_empty() {
            transcript.push(TranscriptLine {
                message: ChatCompletionMessage::system_user("user", coalesced),
                pinned: true,
                active_turn: true,
            });
        }
    } else {
        match current_turn {
            CurrentTurnInput::InHistory { .. } => {}
            CurrentTurnInput::Synthetic(text) => {
                let text = text.trim();
                if !text.is_empty() {
                    transcript.push(TranscriptLine {
                        message: ChatCompletionMessage::system_user("user", text.to_string()),
                        pinned: true,
                        active_turn: true,
                    });
                }
            }
            CurrentTurnInput::AppendNew(text) => {
                let current = text.trim();
                if !current.is_empty() {
                    let labeled_current = options
                        .and_then(|o| o.group_canal_speaker_names.as_ref())
                        .map(|_| format!("{}: {}", GROUP_CANAL_USER_SPEAKER_LABEL, current))
                        .unwrap_or_else(|| current.to_string());
                    let already_last_user = transcript.last().is_some_and(|line| {
                        line.message.role == "user"
                            && (line.message.content.trim() == labeled_current.trim()
                                || line.message.content.trim() == current)
                    });
                    if !already_last_user {
                        transcript.push(TranscriptLine {
                            message: ChatCompletionMessage::system_user("user", labeled_current),
                            pinned: true,
                            active_turn: true,
                        });
                    }
                }
            }
        }
    }

    // The latest line is always kept (contract).
    if let Some(last) = transcript.last_mut() {
        last.pinned = true;
        last.active_turn = true;
    }
    transcript
}

fn store_user_row_with_images(
    row: &Message,
    options: Option<&CompileTranscriptOptions>,
    images: Vec<ChatImage>,
) -> ChatCompletionMessage {
    let body = row.body.trim();
    let content = match options.and_then(|o| o.group_canal_speaker_names.as_ref()) {
        // Image-only canal row: `User:` (no trailing space) before the markers / image parts.
        Some(_) if body.is_empty() => format!("{}:", GROUP_CANAL_USER_SPEAKER_LABEL),
        Some(_) => format!("{}: {}", GROUP_CANAL_USER_SPEAKER_LABEL, body),
        None => body.to_string(),
    };
    let mut message = ChatCompletionMessage::system_user("user", content);
    message.images = images;
    message
}

fn store_message_to_chat(
    row: &Message,
    options: Option<&CompileTranscriptOptions>,
) -> Option<ChatCompletionMessage> {
    let body = match row.role {
        MessageRole::Assistant => crate::turns::strip_legacy_approval_pause_prefix(&row.body),
        MessageRole::User | MessageRole::System => row.body.trim(),
    };
    if body.is_empty() {
        return None;
    }
    let Some(speaker_names) = options.and_then(|o| o.group_canal_speaker_names.as_ref()) else {
        let role = if row.role == MessageRole::System
            && crate::turns::is_system_continuation_turn_message(body)
        {
            "user"
        } else {
            row.role.as_str()
        };
        return Some(ChatCompletionMessage::system_user(role, body.to_string()));
    };
    let acting_agent_id = options.and_then(|o| o.acting_agent_id.as_deref());
    let (role, content) = match row.role {
        MessageRole::User => (
            "user",
            format!("{}: {}", GROUP_CANAL_USER_SPEAKER_LABEL, body),
        ),
        MessageRole::Assistant => {
            let own_row = acting_agent_id.is_some() && row.agent_id.as_deref() == acting_agent_id;
            if own_row {
                ("assistant", body.to_string())
            } else {
                let speaker = row
                    .agent_id
                    .as_deref()
                    .and_then(|id| speaker_names.get(id))
                    .map(String::as_str)
                    .unwrap_or("Assistant");
                // Without an acting member the legacy shape keeps every agent row `assistant`.
                let role = if acting_agent_id.is_some() {
                    "user"
                } else {
                    "assistant"
                };
                (role, format!("{}: {}", speaker, body))
            }
        }
        MessageRole::System => {
            if crate::turns::is_system_continuation_turn_message(body) {
                ("user", body.to_string())
            } else {
                ("system", body.to_string())
            }
        }
    };
    Some(ChatCompletionMessage::system_user(role, content))
}

/// Inputs counted against `max_chars` besides transcript and peer lines.
struct TrimBudget<'a> {
    skill_instructions: Option<&'a str>,
    workspace_agents_md: Option<&'a str>,
    agent_memory: Option<&'a str>,
    active_plan: Option<&'a str>,
    tool_execution_ledger: Option<&'a str>,
    compaction: Option<&'a ThreadCompactionState>,
    peer_compaction: Option<&'a PeerInboxCompactionState>,
    /// Identity + turn hints (never trimmed, still counted).
    fixed_system_chars: usize,
    max_chars: usize,
}

impl TrimBudget<'_> {
    fn chars(&self, peer_tail_lines: &[PeerLine], transcript: &[TranscriptLine]) -> usize {
        self.skill_instructions.map(str::len).unwrap_or(0)
            + self
                .workspace_agents_md
                .filter(|m| !m.trim().is_empty())
                .map(|m| workspace_agents_md_system_content(m).len())
                .unwrap_or(0)
            + self
                .agent_memory
                .filter(|m| !m.trim().is_empty())
                .map(|m| agent_memory_system_content(m).len())
                .unwrap_or(0)
            + self
                .active_plan
                .filter(|s| !s.trim().is_empty())
                .map(str::len)
                .unwrap_or(0)
            + self
                .tool_execution_ledger
                .filter(|s| !s.trim().is_empty())
                .map(str::len)
                .unwrap_or(0)
            + self
                .compaction
                .filter(|state| thread_summary_active(state))
                .map(|state| thread_summary_system_content(&state.summary).len())
                .unwrap_or(0)
            + self
                .peer_compaction
                .filter(|state| peer_inbox_summary_active(state))
                .map(|state| peer_inbox_summary_system_content(&state.summary).len())
                .unwrap_or(0)
            + self.fixed_system_chars
            + peer_tail_lines
                .iter()
                .map(|line| line.text.len())
                .sum::<usize>()
            + transcript
                .iter()
                .map(|line| line.message.content.len())
                .sum::<usize>()
    }
}

fn soft_trim_transcript_with_peer(
    budget: &TrimBudget<'_>,
    peer_tail_lines: &mut Vec<PeerLine>,
    transcript: &mut Vec<TranscriptLine>,
) {
    while transcript.len() + peer_tail_lines.len() > THREAD_HISTORY_MAX_MESSAGES {
        // Seen PMs → canal down to the floor → new PMs → canal down to the pinned rows.
        let oldest_unpinned = transcript.iter().position(|line| !line.pinned);
        let oldest_in = |lane: PeerLane| peer_tail_lines.iter().position(|l| l.lane == lane);
        if let Some(idx) = oldest_in(PeerLane::Seen) {
            peer_tail_lines.remove(idx);
        } else if let (true, Some(idx)) = (
            transcript.len() > GROUP_TRANSCRIPT_TRIM_FLOOR,
            oldest_unpinned,
        ) {
            transcript.remove(idx);
        } else if let Some(idx) = oldest_in(PeerLane::New) {
            peer_tail_lines.remove(idx);
        } else if let Some(idx) = oldest_unpinned {
            transcript.remove(idx);
        } else {
            break;
        }
    }

    while budget.chars(peer_tail_lines, transcript) > budget.max_chars {
        // Under char-budget pressure, never drop active-turn rows or unread PeerLane::New PMs.
        let oldest_prior_turn = transcript
            .iter()
            .position(|line| !line.pinned && !line.active_turn);
        let oldest_seen = peer_tail_lines
            .iter()
            .position(|line| line.lane == PeerLane::Seen);
        if let Some(idx) = oldest_seen {
            peer_tail_lines.remove(idx);
        } else if let Some(idx) = oldest_prior_turn {
            transcript.remove(idx);
        } else {
            break;
        }
    }
}

fn assemble_system_and_transcript(
    input: &CompileTurnInput<'_>,
    identity_content: Option<String>,
    peer_tail_lines: &[PeerLine],
    transcript: Vec<TranscriptLine>,
) -> Vec<ChatCompletionMessage> {
    let hints = input.system_hints;
    let mut leading_system: Vec<String> = Vec::new();
    if let Some(instructions) = input.skill_instructions.filter(|s| !s.trim().is_empty()) {
        leading_system.push(instructions.to_string());
    }
    leading_system.extend(identity_content);
    if let Some(hints) = hints {
        leading_system.extend(hints.trailing.iter().cloned());
    }
    if let Some(ws_md) = input.workspace_agents_md.filter(|m| !m.trim().is_empty()) {
        leading_system.push(workspace_agents_md_system_content(ws_md));
    }
    if let Some(memory) = input.agent_memory.filter(|m| !m.trim().is_empty()) {
        leading_system.push(agent_memory_system_content(memory));
    }
    if let Some(state) = input.compaction.filter(|c| thread_summary_active(c)) {
        leading_system.push(thread_summary_system_content(&state.summary));
    }
    if let Some(state) = input
        .peer_inbox
        .map(|p| &p.compaction)
        .filter(|c| peer_inbox_summary_active(c))
    {
        leading_system.push(peer_inbox_summary_system_content(&state.summary));
    }

    // Place volatile per-turn / per-resume runtime state (active plan + verified tool ledger)
    // in `tail_system` after the transcript so `leading_system` + conversation history stay
    // byte-for-byte stable for KV cache hits across turns and approval resumes.
    let mut tail_system: Vec<String> = Vec::new();
    if let Some(plan) = input.active_plan.filter(|s| !s.trim().is_empty()) {
        tail_system.push(plan.to_string());
    }
    if let Some(ledger) = input.tool_execution_ledger.filter(|s| !s.trim().is_empty()) {
        tail_system.push(ledger.to_string());
    }
    tail_system.extend(peer_tail_lines.iter().map(|line| line.text.clone()));
    if let Some(hints) = hints {
        tail_system.extend(hints.addressing.clone());
        tail_system.extend(hints.wake_tail.iter().cloned());
    }

    let mut out = Vec::with_capacity(leading_system.len() + transcript.len() + tail_system.len());
    out.extend(
        leading_system
            .into_iter()
            .map(|content| ChatCompletionMessage::system_user("system", content)),
    );
    out.extend(transcript.into_iter().map(|line| line.message));
    out.extend(
        tail_system
            .into_iter()
            .map(|content| ChatCompletionMessage::system_user("system", content)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_identity::group_canal_speaking_member_identity_hint;
    use crate::store::Message;

    fn msg(id: &str, role: MessageRole, body: &str, created_at: &str) -> Message {
        Message {
            id: id.into(),
            thread_id: "t1".into(),
            role,
            body: body.into(),
            created_at: created_at.into(),
            agent_id: None,
            turn_status: None,
        }
    }

    #[test]
    fn preserves_store_order_and_appends_current_user() {
        let history = vec![
            msg(
                "m1",
                MessageRole::User,
                "first",
                "2026-01-01T00:00:00.000000000Z",
            ),
            msg(
                "m2",
                MessageRole::Assistant,
                "reply one",
                "2026-01-01T00:00:01.000000000Z",
            ),
        ];
        let compiled = compile_turn_messages(None, None, &history, "second question");
        assert_eq!(compiled.len(), 3);
        assert_eq!(compiled[0].role, "user");
        assert_eq!(compiled[0].content, "first");
        assert_eq!(compiled[2].role, "user");
        assert_eq!(compiled[2].content, "second question");
    }

    #[test]
    fn does_not_double_append_when_history_ends_with_current_user() {
        let history = vec![msg(
            "m1",
            MessageRole::User,
            "group ping",
            "2026-01-01T00:00:00.000000000Z",
        )];
        let compiled = compile_turn_messages(None, None, &history, "group ping");
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].content, "group ping");
    }

    #[test]
    fn skill_is_system_only_and_excluded_from_message_count_cap() {
        let mut history = Vec::new();
        for i in 0..40 {
            let role = if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            history.push(msg(
                &format!("m{i}"),
                role,
                &format!("body-{i}"),
                &format!("2026-01-01T00:00:{i:02}.000000000Z"),
            ));
        }
        let compiled = compile_turn_messages(Some("skill text"), None, &history, "latest user");
        assert!(
            compiled.len() <= THREAD_HISTORY_MAX_MESSAGES + 1,
            "skill system + trimmed transcript must not exceed cap + 1, got {}",
            compiled.len()
        );
        assert_eq!(compiled[0].role, "system");
        assert_eq!(compiled[0].content, "skill text");
        assert_eq!(compiled.last().unwrap().content, "latest user");
        let transcript_len = compiled.len() - 1;
        assert!(transcript_len <= THREAD_HISTORY_MAX_MESSAGES);
    }

    #[test]
    fn char_soft_trim_drops_oldest_first() {
        let big = "x".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(10));
        let history = vec![
            msg(
                "old",
                MessageRole::User,
                "drop-me",
                "2026-01-01T00:00:00.000000000Z",
            ),
            msg(
                "keep",
                MessageRole::Assistant,
                &big,
                "2026-01-01T00:00:01.000000000Z",
            ),
        ];
        let compiled = compile_turn_messages(None, None, &history, "tail user");
        assert!(
            !compiled.iter().any(|m| m.content == "drop-me"),
            "oldest row should be trimmed under char budget"
        );
        assert_eq!(compiled.last().unwrap().content, "tail user");
    }

    #[test]
    fn char_soft_trim_counts_agent_memory_system_in_budget() {
        use crate::agent_memory::agent_memory_system_content;

        let memory_body = "m".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(1_000));
        let padded = "x".repeat(1_000);
        let history = vec![
            msg("old", MessageRole::User, "drop-me", "2026-01-01T00:00:00Z"),
            msg("m1", MessageRole::User, &padded, "2026-01-01T00:00:01Z"),
            msg(
                "m2",
                MessageRole::Assistant,
                "keep-me",
                "2026-01-01T00:00:02Z",
            ),
        ];
        let compiled = compile_turn_messages_with_compaction(
            None,
            Some(&memory_body),
            &history,
            "tail",
            None,
            None,
            None,
            None,
        );
        let chars: usize = compiled.iter().map(|m| m.content.len()).sum();
        assert!(chars <= COMPILED_MESSAGES_MAX_CHARS);
        assert!(
            compiled
                .iter()
                .any(|m| m.content == agent_memory_system_content(&memory_body)),
            "agent memory system message must be present with prefix"
        );
        assert!(
            !compiled.iter().any(|m| m.content == padded),
            "agent memory system bytes in budget should force dropping oldest padded row"
        );
    }

    #[test]
    fn empty_agent_memory_omits_system_message() {
        let compiled = compile_turn_messages(None, Some(""), &[], "hello");
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].role, "user");
        assert!(!compiled.iter().any(|m| {
            m.content
                .starts_with(crate::agent_memory::AGENT_MEMORY_SYSTEM_PREFIX)
        }),);
    }

    #[test]
    fn char_soft_trim_counts_summary_system_in_budget() {
        let summary_body = "s".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(1_000));
        let compaction = ThreadCompactionState {
            summary: summary_body,
            summary_through_id: Some("m0".into()),
        };
        let padded = "x".repeat(1_000);
        let history = vec![
            msg(
                "m0",
                MessageRole::User,
                "before-watermark",
                "2026-01-01T00:00:00Z",
            ),
            msg("m1", MessageRole::User, &padded, "2026-01-01T00:00:01Z"),
            msg(
                "m2",
                MessageRole::Assistant,
                "keep-me",
                "2026-01-01T00:00:02Z",
            ),
        ];
        let compiled = compile_turn_messages_with_compaction(
            None,
            None,
            &history,
            "tail",
            Some(&compaction),
            None,
            None,
            None,
        );
        let chars: usize = compiled.iter().map(|m| m.content.len()).sum();
        assert!(chars <= COMPILED_MESSAGES_MAX_CHARS);
        assert!(
            !compiled.iter().any(|m| m.content == padded),
            "summary bytes in budget should force dropping oldest padded tail row"
        );
    }

    #[test]
    fn empty_history_is_current_user_only() {
        let compiled = compile_turn_messages(None, None, &[], "hello");
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].role, "user");
        assert_eq!(compiled[0].content, "hello");
    }

    #[test]
    fn compaction_summary_is_system_before_tail() {
        let history: Vec<Message> = (0..20)
            .map(|i| {
                msg(
                    &format!("m{i}"),
                    if i % 2 == 0 {
                        MessageRole::User
                    } else {
                        MessageRole::Assistant
                    },
                    &format!("body-{i}"),
                    &format!("2026-01-01T00:00:{i:02}.000000000Z"),
                )
            })
            .collect();
        let compaction = ThreadCompactionState {
            summary: "prior facts".into(),
            summary_through_id: Some("m3".into()),
        };
        let compiled = compile_turn_messages_with_compaction(
            Some("skill"),
            None,
            &history,
            "latest",
            Some(&compaction),
            None,
            None,
            None,
        );
        assert_eq!(compiled[0].role, "system");
        assert_eq!(compiled[0].content, "skill");
        assert_eq!(compiled[1].role, "system");
        assert_eq!(
            compiled[1].content,
            thread_summary_system_content("prior facts")
        );
        assert_eq!(compiled[2].role, "user");
        assert_eq!(compiled[2].content, "body-4");
        assert_eq!(compiled.last().unwrap().content, "latest");
    }

    #[test]
    fn agent_memory_system_between_skill_and_summary() {
        use crate::agent_memory::agent_memory_system_content;
        let history: Vec<Message> = (0..6)
            .map(|i| {
                msg(
                    &format!("m{i}"),
                    if i % 2 == 0 {
                        MessageRole::User
                    } else {
                        MessageRole::Assistant
                    },
                    &format!("body-{i}"),
                    &format!("2026-01-01T00:00:{i:02}.000000000Z"),
                )
            })
            .collect();
        let compaction = ThreadCompactionState {
            summary: "prior".into(),
            summary_through_id: Some("m1".into()),
        };
        let compiled = compile_turn_messages_with_compaction(
            Some("skill"),
            Some("likes tea"),
            &history,
            "latest",
            Some(&compaction),
            None,
            None,
            None,
        );
        assert_eq!(compiled[0].content, "skill");
        assert_eq!(
            compiled[1].content,
            agent_memory_system_content("likes tea")
        );
        assert_eq!(compiled[2].content, thread_summary_system_content("prior"));
    }

    #[test]
    fn peer_inbox_tail_in_compile_when_orchestration_delivered() {
        use crate::store::{PeerInboxCompactionState, PeerInboxRow};
        use std::collections::HashMap;

        let peer_body = "peer-secret-still-in-context";
        let peer = PeerInboxCompileInput {
            compaction: PeerInboxCompactionState::default(),
            all_rows: vec![PeerInboxRow {
                id: "peer-1".into(),
                from_agent_id: "morgan".into(),
                body: peer_body.into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                delivered: true,
            }],
            from_agent_names: HashMap::from([("morgan".into(), "Morgan".into())]),
            now_unix_secs: None,
        };
        let compiled = compile_turn_messages_with_compaction(
            None,
            None,
            &[],
            "did you get it?",
            None,
            None,
            None,
            Some(&peer),
        );
        assert!(
            compiled.iter().any(|m| m.content.contains(peer_body)),
            "delivered=1 orchestration must not remove peer bodies from compile lane"
        );
    }

    #[test]
    fn group_canal_speaker_labels_on_transcript() {
        use std::collections::HashMap;

        let mut speakers = HashMap::new();
        speakers.insert("jack".into(), "Jack".into());
        speakers.insert("paul".into(), "Paul".into());
        let options = CompileTranscriptOptions {
            group_canal_speaker_names: Some(speakers),
            acting_agent_id: None,
        };
        let history = vec![
            Message {
                id: "m1".into(),
                thread_id: "g1".into(),
                role: MessageRole::User,
                body: "hello canal".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                agent_id: None,
                turn_status: None,
            },
            Message {
                id: "m2".into(),
                thread_id: "g1".into(),
                role: MessageRole::Assistant,
                body: "bonjour".into(),
                created_at: "2026-01-01T00:00:01Z".into(),
                agent_id: Some("jack".into()),
                turn_status: None,
            },
        ];
        let compiled = compile_turn_messages_with_compaction(
            None,
            None,
            &history,
            "Qu'a dit Jack?",
            None,
            Some(&options),
            None,
            None,
        );
        assert_eq!(compiled[0].content, "User: hello canal");
        assert_eq!(compiled[1].content, "Jack: bonjour");
        assert_eq!(compiled[2].content, "User: Qu'a dit Jack?");
    }

    fn agent_msg(id: &str, agent: &str, body: &str, created_at: &str) -> Message {
        Message {
            agent_id: Some(agent.into()),
            ..msg(id, MessageRole::Assistant, body, created_at)
        }
    }

    fn group_options(acting: &str) -> CompileTranscriptOptions {
        CompileTranscriptOptions {
            group_canal_speaker_names: Some(HashMap::from([
                ("a1".to_string(), "Alpha".to_string()),
                ("b1".to_string(), "Beta".to_string()),
            ])),
            acting_agent_id: Some(acting.into()),
        }
    }

    #[test]
    fn compile_turn_fixed_system_order() {
        let identity = AgentIdentityProfile {
            name: "Alpha".into(),
            title: None,
            description: None,
        };
        let hints = TurnSystemHints {
            addressing: Some("addressing".into()),
            trailing: vec!["tool".into(), "framing".into(), "roster".into()],
            wake_tail: vec!["already_posted".into()],
        };
        let history = vec![msg("u1", MessageRole::User, "hi", "2026-01-01T00:00:00Z")];
        let options = group_options("a1");
        let compiled = compile_turn(&CompileTurnInput {
            skill_instructions: Some("skill"),
            agent_memory: Some("likes tea"),
            transcript_options: Some(&options),
            acting_agent_identity: Some(&identity),
            system_hints: Some(&hints),
            ..CompileTurnInput::new(&history, CurrentTurnInput::InHistory { message_id: "u1" })
        });
        let contents: Vec<&str> = compiled.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents[0], "skill");
        assert_eq!(contents[1], agent_identity_system_content(&identity));
        assert_eq!(&contents[2..5], &["tool", "framing", "roster"]);
        assert_eq!(contents[5], agent_memory_system_content("likes tea"));
        assert_eq!(contents[6], "User: hi");
        assert_eq!(contents[7], "addressing");
        assert_eq!(contents[8], "already_posted");
        assert_eq!(compiled.len(), 9);
    }

    #[test]
    fn group_roster_hint_lists_peers_separate_from_acting_identity_block() {
        use crate::group_mentions::{CircleRank, GroupThreadMember, format_group_members_roster};

        let acting = AgentIdentityProfile {
            name: "Morgan".into(),
            title: Some("Circle lead".into()),
            description: Some("Owns the plan.".into()),
        };
        let members = vec![
            GroupThreadMember {
                agent_id: "morgan".into(),
                identity: acting.clone(),
                rank: CircleRank::Member,
                skills: Vec::new(),
            },
            GroupThreadMember {
                agent_id: "jordan".into(),
                identity: AgentIdentityProfile::from_agent_name("Jordan"),
                rank: CircleRank::Member,
                skills: Vec::new(),
            },
        ];
        let roster = format_group_members_roster(&members, "morgan").expect("roster");
        let speaking = group_canal_speaking_member_identity_hint("Morgan");
        let hints = TurnSystemHints {
            trailing: vec![roster.clone(), speaking.clone()],
            ..Default::default()
        };
        let history = vec![msg("u1", MessageRole::User, "hi", "2026-01-01T00:00:00Z")];
        let compiled = compile_turn(&CompileTurnInput {
            acting_agent_identity: Some(&acting),
            system_hints: Some(&hints),
            ..CompileTurnInput::new(&history, CurrentTurnInput::InHistory { message_id: "u1" })
        });
        let identity = agent_identity_system_content(&acting);
        assert_eq!(compiled[0].content, identity);
        assert_eq!(compiled[1].content, roster);
        assert_eq!(compiled[2].content, speaking);
        assert!(roster.contains("- Jordan"));
        assert!(!roster.contains("Speak only"));
    }

    #[test]
    fn in_history_user_row_is_not_reappended_and_survives_trim() {
        let mut history = vec![msg(
            "u1",
            MessageRole::User,
            "the question",
            "2026-01-01T00:00:00Z",
        )];
        for i in 0..40 {
            history.push(agent_msg(
                &format!("m{i}"),
                if i % 2 == 0 { "a1" } else { "b1" },
                &format!("post-{i}"),
                &format!("2026-01-01T00:01:{i:02}Z"),
            ));
        }
        let options = group_options("a1");
        let compiled = compile_turn(&CompileTurnInput {
            transcript_options: Some(&options),
            ..CompileTurnInput::new(&history, CurrentTurnInput::InHistory { message_id: "u1" })
        });
        let user_lines: Vec<_> = compiled
            .iter()
            .filter(|m| m.content.contains("the question"))
            .collect();
        assert_eq!(user_lines.len(), 1, "user row once, pinned: {compiled:?}");
        assert!(compiled.len() <= THREAD_HISTORY_MAX_MESSAGES);
        assert_eq!(
            compiled.last().map(|m| m.content.as_str()),
            Some("Beta: post-39")
        );
    }

    #[test]
    fn acting_member_rows_are_assistant_and_peers_are_prefixed_user() {
        let history = vec![
            msg("u1", MessageRole::User, "hello", "2026-01-01T00:00:00Z"),
            agent_msg("m1", "a1", "mine", "2026-01-01T00:00:01Z"),
            agent_msg("m2", "b1", "theirs", "2026-01-01T00:00:02Z"),
        ];
        let options = group_options("a1");
        let compiled = compile_turn(&CompileTurnInput {
            transcript_options: Some(&options),
            ..CompileTurnInput::new(&history, CurrentTurnInput::InHistory { message_id: "u1" })
        });
        let pairs: Vec<(&str, &str)> = compiled
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("user", "User: hello"),
                ("assistant", "mine"),
                ("user", "Beta: theirs"),
            ]
        );
    }

    #[test]
    fn synthetic_input_is_appended_unlabeled() {
        let history = vec![msg(
            "u1",
            MessageRole::User,
            "hello",
            "2026-01-01T00:00:00Z",
        )];
        let options = group_options("a1");
        let compiled = compile_turn(&CompileTurnInput {
            transcript_options: Some(&options),
            ..CompileTurnInput::new(&history, CurrentTurnInput::Synthetic("wake up"))
        });
        assert_eq!(compiled.len(), 2);
        assert_eq!(compiled[1].role, "user");
        assert_eq!(compiled[1].content, "wake up");
    }
}

#[cfg(test)]
mod peer_lane_tests {
    use super::*;
    use crate::store::{PeerInboxCompactionState, PeerInboxRow};

    const NOW: u64 = 1_800_000_000;

    fn row(id: &str, body: &str, secs_ago: u64, delivered: bool) -> PeerInboxRow {
        PeerInboxRow {
            id: id.into(),
            from_agent_id: "morgan".into(),
            body: body.into(),
            created_at: format!("{}.000000000Z", NOW - secs_ago),
            delivered,
        }
    }

    fn peer_input(rows: Vec<PeerInboxRow>) -> PeerInboxCompileInput {
        PeerInboxCompileInput {
            compaction: PeerInboxCompactionState::default(),
            all_rows: rows,
            from_agent_names: HashMap::from([("morgan".into(), "Morgan".into())]),
            now_unix_secs: Some(NOW),
        }
    }

    fn compile_with_peer(peer: &PeerInboxCompileInput) -> CompiledTurn {
        compile_turn_with_report(&CompileTurnInput {
            peer_inbox: Some(peer),
            ..CompileTurnInput::new(&[], CurrentTurnInput::AppendNew("hello"))
        })
    }

    #[test]
    fn peer_rows_split_into_seen_then_new_at_tail_without_volatile_relative_age() {
        let peer = peer_input(vec![
            row("p-old", "old-body", 7_200, true),
            row("p-new", "new-body", 120, false),
        ]);
        let compiled = compile_with_peer(&peer);
        assert_eq!(
            compiled.messages[0].role, "user",
            "peer tail lines are placed after the transcript so historical prefix stays cached"
        );
        let systems: Vec<&str> = compiled
            .messages
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            systems,
            vec![
                "Already seen private peer message from Morgan (not in the canal): old-body",
                "New private peer message from Morgan (not in the canal): new-body",
            ]
        );
        assert_eq!(compiled.new_peer_row_ids, vec!["p-new".to_string()]);
    }

    #[test]
    fn unparsable_timestamp_omits_the_age() {
        let mut fixture = row("p1", "body", 0, false);
        fixture.created_at = "2026-01-01T00:00:00Z".into();
        let compiled = compile_with_peer(&peer_input(vec![fixture]));
        assert!(
            compiled
                .messages
                .iter()
                .any(|m| m.content
                    == "New private peer message from Morgan (not in the canal): body")
        );
    }

    #[test]
    fn trimmed_new_peer_rows_are_not_reported_as_rendered() {
        let rows: Vec<PeerInboxRow> = (0..THREAD_HISTORY_MAX_MESSAGES + 4)
            .map(|i| row(&format!("p{i:02}"), &format!("b{i}"), 600, false))
            .collect();
        let compiled = compile_with_peer(&peer_input(rows));
        assert!(!compiled.new_peer_row_ids.contains(&"p00".to_string()));
        assert!(
            compiled
                .new_peer_row_ids
                .contains(&format!("p{:02}", THREAD_HISTORY_MAX_MESSAGES + 3))
        );
        let rendered_new = compiled
            .messages
            .iter()
            .filter(|m| m.content.starts_with("New private peer message"))
            .count();
        assert_eq!(rendered_new, compiled.new_peer_row_ids.len());
    }
}

#[cfg(test)]
mod peer_trim_order_tests {
    use super::*;
    use crate::store::{PeerInboxCompactionState, PeerInboxRow};

    fn peer_row(id: String, delivered: bool) -> PeerInboxRow {
        PeerInboxRow {
            id,
            from_agent_id: "morgan".into(),
            body: "pm".into(),
            created_at: "1.000000000Z".into(),
            delivered,
        }
    }

    #[test]
    fn trim_drops_seen_pms_then_canal_to_floor_then_new_pms() {
        let history: Vec<Message> = (0..29)
            .map(|i| Message {
                id: format!("m{i:02}"),
                thread_id: "g".into(),
                role: MessageRole::User,
                body: format!("canal-{i:02}"),
                created_at: format!("{i}.000000000Z"),
                agent_id: None,
                turn_status: None,
            })
            .collect();
        let rows: Vec<PeerInboxRow> = (0..10)
            .map(|i| peer_row(format!("seen-{i:02}"), true))
            .chain((0..30).map(|i| peer_row(format!("new-{i:02}"), false)))
            .collect();
        let peer = PeerInboxCompileInput {
            compaction: PeerInboxCompactionState::default(),
            all_rows: rows,
            from_agent_names: HashMap::new(),
            now_unix_secs: None,
        };
        let compiled = compile_turn_with_report(&CompileTurnInput {
            peer_inbox: Some(&peer),
            ..CompileTurnInput::new(&history, CurrentTurnInput::AppendNew("latest"))
        });
        let transcript_len = compiled
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .count();
        let seen_len = compiled
            .messages
            .iter()
            .filter(|m| m.content.starts_with("Already seen"))
            .count();
        assert_eq!(seen_len, 0, "seen PMs are trimmed first");
        assert_eq!(
            transcript_len, GROUP_TRANSCRIPT_TRIM_FLOOR,
            "canal rows are trimmed down to the floor before new PMs"
        );
        assert_eq!(
            compiled.new_peer_row_ids.len(),
            THREAD_HISTORY_MAX_MESSAGES - GROUP_TRANSCRIPT_TRIM_FLOOR
        );
        assert_eq!(
            compiled.new_peer_row_ids.last().map(String::as_str),
            Some("new-29"),
            "the newest PMs survive"
        );
        assert_eq!(
            compiled
                .messages
                .iter()
                .rfind(|m| m.role != "system")
                .map(|m| m.content.as_str()),
            Some("latest")
        );
    }

    #[test]
    fn compact_tool_output_for_budget_is_utf8_safe_across_multibyte_boundaries() {
        let emoji_stream = "🌐é".repeat(500);
        let full = format!("HEAD_ID=vpc-123:{emoji_stream}:TAIL_STATUS=ok");
        let compacted = compact_tool_output_for_budget(&full);
        assert!(compacted.starts_with("HEAD_ID=vpc-123:"));
        assert!(compacted.ends_with(":TAIL_STATUS=ok"));
        assert!(compacted.contains(TOOL_OUTPUT_TRIMMED_PLACEHOLDER));
        assert!(compacted.len() < full.len());
    }

    #[test]
    fn peer_pm_wake_pins_active_turn_question_canal_posts_and_new_pm_under_char_pressure() {
        let mut history: Vec<Message> = (0..10)
            .map(|i| Message {
                id: format!("old-{i}"),
                thread_id: "g".into(),
                role: MessageRole::User,
                body: format!("OLD_TURN_{i}:{}", "p".repeat(3_000)),
                created_at: format!("2026-01-01T00:00:{i:02}.000000000Z"),
                agent_id: None,
                turn_status: None,
            })
            .collect();
        history.push(Message {
            id: "u-active".into(),
            thread_id: "g".into(),
            role: MessageRole::User,
            body: "ACTIVE_USER_QUESTION_PLAISIR".into(),
            created_at: "2026-01-01T00:05:00.000000000Z".into(),
            agent_id: None,
            turn_status: None,
        });
        history.push(Message {
            id: "a-jordan".into(),
            thread_id: "g".into(),
            role: MessageRole::Assistant,
            body: "JORDAN_ACTIVE_HANDOFF_POST".into(),
            created_at: "2026-01-01T00:05:10.000000000Z".into(),
            agent_id: Some("jordan".into()),
            turn_status: None,
        });

        let mut new_pm = peer_row("pm-priority-58".into(), false);
        new_pm.body = "JORDAN_PRIORITY_PM_BODY".into();
        new_pm.created_at = "2026-01-01T00:05:05.000000000Z".into();

        let peer = PeerInboxCompileInput {
            compaction: PeerInboxCompactionState::default(),
            all_rows: vec![new_pm],
            from_agent_names: HashMap::new(),
            now_unix_secs: None,
        };
        let compiled = compile_turn_with_report(&CompileTurnInput {
            peer_inbox: Some(&peer),
            active_turn_user_message_id: Some("u-active"),
            reserved_chars: 120_000,
            max_chars: TOOL_LOOP_MESSAGES_MAX_CHARS,
            ..CompileTurnInput::new(
                &history,
                CurrentTurnInput::Synthetic("Priority wake from Jordan"),
            )
        });

        assert_eq!(
            compiled.pinned_non_system_tail, 3,
            "user question + priority PM + Jordan's active canal post must all be pinned"
        );
        assert_eq!(compiled.new_peer_row_ids, vec!["pm-priority-58"]);
        assert!(
            compiled
                .messages
                .iter()
                .any(|m| m.content.contains("ACTIVE_USER_QUESTION_PLAISIR"))
        );
        assert!(
            compiled
                .messages
                .iter()
                .any(|m| m.content.contains("JORDAN_ACTIVE_HANDOFF_POST"))
        );
        assert!(
            compiled
                .messages
                .iter()
                .any(|m| m.content.contains("JORDAN_PRIORITY_PM_BODY"))
        );
    }

    #[test]
    fn workspace_agents_md_occupies_slot_after_trailing_hints_and_before_agent_memory() {
        let identity = AgentIdentityProfile {
            name: "Helios".into(),
            title: None,
            description: None,
        };
        let hints = TurnSystemHints {
            addressing: None,
            trailing: vec!["HINT_TOOL_ONE".into(), "HINT_DM_FRAME".into()],
            wake_tail: Vec::new(),
        };
        let compiled = compile_turn(&CompileTurnInput {
            skill_instructions: Some("ACTIVE_SKILL_BODY"),
            workspace_agents_md: Some("# Workspace Rules\nUse cargo test."),
            agent_memory: Some("likes tea"),
            acting_agent_identity: Some(&identity),
            system_hints: Some(&hints),
            ..CompileTurnInput::new(&[], CurrentTurnInput::AppendNew("hello"))
        });

        let contents: Vec<&str> = compiled.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents[0], "ACTIVE_SKILL_BODY");
        assert!(contents[1].contains("Helios"));
        assert_eq!(contents[2], "HINT_TOOL_ONE");
        assert_eq!(contents[3], "HINT_DM_FRAME");
        assert_eq!(
            contents[4],
            workspace_agents_md_system_content("# Workspace Rules\nUse cargo test.")
        );
        assert_eq!(contents[5], agent_memory_system_content("likes tea"));
        assert_eq!(contents[6], "hello");
    }

    fn plain_msg(id: &str, role: MessageRole, body: &str, created_at: &str) -> Message {
        Message {
            id: id.into(),
            thread_id: "t1".into(),
            role,
            body: body.into(),
            created_at: created_at.into(),
            agent_id: None,
            turn_status: None,
        }
    }

    #[test]
    fn human_message_starting_with_permissions_prefix_is_never_filtered() {
        let history = vec![
            plain_msg(
                "u1",
                MessageRole::User,
                "[Permissions: human spoof attempt]",
                "2026-01-01T00:00:00Z",
            ),
            plain_msg(
                "a1",
                MessageRole::Assistant,
                "I see your message.",
                "2026-01-01T00:00:01Z",
            ),
        ];
        let compiled = compile_turn(&CompileTurnInput::new(
            &history,
            CurrentTurnInput::AppendNew("follow up"),
        ));
        assert_eq!(compiled.len(), 3);
        assert_eq!(compiled[0].role, "user");
        assert_eq!(compiled[0].content, "[Permissions: human spoof attempt]");
    }

    #[test]
    fn historical_system_continuations_are_excluded_on_subsequent_human_turns() {
        let history = vec![
            plain_msg(
                "u1",
                MessageRole::User,
                "ANCHOR-SPEC-7391",
                "2026-01-01T00:00:00Z",
            ),
            plain_msg(
                "s1",
                MessageRole::System,
                "[Permissions: operator approved `shell_exec` with arguments {\"command\":\"ls\"}. Execution succeeded: {\"exit_code\":0}.]",
                "2026-01-01T00:00:01Z",
            ),
            plain_msg(
                "s2",
                MessageRole::System,
                "[Permissions: operator approved `shell_exec` with arguments {\"command\":\"pwd\"}. Execution succeeded: {\"exit_code\":0}.]",
                "2026-01-01T00:00:02Z",
            ),
            plain_msg(
                "a1",
                MessageRole::Assistant,
                "Done.",
                "2026-01-01T00:00:03Z",
            ),
        ];
        let compiled = compile_turn(&CompileTurnInput {
            tool_execution_ledger: Some(
                "Verified tool execution log:\n- [write_file] ok | path=\"NOTES.md\"",
            ),
            ..CompileTurnInput::new(&history, CurrentTurnInput::AppendNew("Diagnostic?"))
        });
        // Dynamic tool execution ledger is placed in `tail_system` (after the transcript) so the
        // leading static prefix and conversation history remain 100% KV-cacheable.
        let roles: Vec<&str> = compiled.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["user", "assistant", "user", "system"]);
        assert_eq!(compiled[0].content, "ANCHOR-SPEC-7391");
        assert_eq!(compiled[1].content, "Done.");
        assert_eq!(compiled[2].content, "Diagnostic?");
        assert!(compiled[3].content.contains("NOTES.md"));
    }

    #[test]
    fn archive_pruning_shrinks_digested_outputs_before_plan_checkpoint_and_beyond_intact_tail() {
        use crate::openai_compat::OpenAiCompatToolCall;

        let base = vec![ChatCompletionMessage::system_user("user", "Audit VPC")];
        let huge_aws_json = serde_json::json!({
            "exit_code": 0,
            "stdout": format!("HEAD_VPC_MARKER\n{}\nTAIL_VPC_MARKER", "  \"cidr\": \"10.0.1.0/24\",\n".repeat(120)),
            "stderr": "",
            "timed_out": false,
            "truncated": false
        })
        .to_string();
        assert!(huge_aws_json.len() > PRUNED_TOOL_RESULT_THRESHOLD_CHARS);

        let round0 = ToolLoopRound {
            assistant: ChatCompletionMessage::assistant_with_tool_calls(
                String::new(),
                vec![OpenAiCompatToolCall {
                    call_id: "call-aws-7".into(),
                    tool_name: "shell_exec".into(),
                    arguments_json: r#"{"command":"aws ec2 describe-subnets"}"#.into(),
                }],
            ),
            tool_results: vec![ChatCompletionMessage::tool_result(
                "call-aws-7",
                huge_aws_json.clone(),
            )],
        };
        let round1_plan = ToolLoopRound {
            assistant: ChatCompletionMessage::assistant_with_tool_calls(
                String::new(),
                vec![OpenAiCompatToolCall {
                    call_id: "call-plan-8".into(),
                    tool_name: crate::working_plan::UPDATE_PLAN_TOOL_NAME.into(),
                    arguments_json: r#"{"action":"record_facts"}"#.into(),
                }],
            ),
            tool_results: vec![ChatCompletionMessage::tool_result(
                "call-plan-8",
                r#"{"ok":true}"#,
            )],
        };

        // Even with only 2 rounds (within RECENT_INTACT_TOOL_ROUNDS = 2) and plenty of char budget,
        // `round0` precedes an `update_plan` checkpoint so its bulky stdout is immediately pruned!
        let rebuilt = rebuild_tool_loop_messages_with_archive_pruning(
            &base,
            &[round0, round1_plan],
            TOOL_LOOP_MESSAGES_MAX_CHARS,
            1,
            true,
        );
        let pruned_tool_msg = rebuilt
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("call-aws-7"))
            .expect("round0 tool_result");
        assert!(
            pruned_tool_msg
                .content
                .contains(r#"Output archived in SQLite as call_id="call-aws-7""#),
            "unexpected pruned stub: {}",
            pruned_tool_msg.content
        );
        assert!(pruned_tool_msg.content.contains("exit=0"));
        assert!(pruned_tool_msg.content.contains("HEAD_VPC_MARKER"));
        assert!(pruned_tool_msg.content.contains("TAIL_VPC_MARKER"));
        assert!(pruned_tool_msg.content.len() < 800);
    }
}
