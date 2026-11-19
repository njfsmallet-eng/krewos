//! Dream: turn raw conversation into durable facts in the agent's memory ledger.
//!
//! Each run reads the messages after every lane's cursor (oldest first), plans one pass per
//! writable scope (1:1 / canal transcripts → Global, private peer messages of group G →
//! Group(G); canal lines of G also get a correction-only pass over G's existing private facts),
//! asks the model for ops on prompt-local aliases, validates every op, and applies each pass
//! atomically with compare-and-set on the memory revision (cursors advance in the same
//! transaction). Memory is fully automatic: there is no agent tool to write it.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::json;

use crate::agent_loop::{ByokCredentials, OneTurnLlmBackend};
use crate::dream_ops::{
    DREAM_OPS_TOOL_NAME, DreamParseError, PromptAliases, dream_ops_openai_tool_wire, drop_adds,
    parse_dream_ops, validate_ops,
};
use crate::dream_sources::{
    DREAM_PASS_MAX_CHARS, DREAM_USER_SPEAKER_LABEL, DreamPass, DreamPassKind, DreamSourceKind,
    list_unread_sources, plan_passes,
};
use crate::ids::{AgentId, ThreadId};
use crate::memory_ledger::{MemoryApplyError, MemoryRevision, MemoryScope, MemorySnapshot};
use crate::openai_compat::{ChatCompletionMessage, OpenAiCompatError, ToolOffer};
use crate::store::{SqliteStore, StoreError};
use crate::turn_trace::redact_upstream_detail;

/// Prefix for deterministic stub dream output (integration tests).
pub const STUB_DREAM_MEMORY_PREFIX: &str = "krewos-stub-dream-memory:";

const DREAM_SYSTEM_CONTRACT: &str = "You maintain the durable long-term memory of an AI agent: a \
list of one-line facts written from the agent's point of view (\"You\" in the transcripts is the \
agent). Read the new conversation lines and call apply_memory_ops with the changes they require. \
Keep durable facts about the user (identity, preferences, constraints), about the agent itself, \
about other agents, and standing decisions or commitments. Update a writable fact (f1, f2, …) when \
newer information changes it; delete a writable fact that is now wrong. Read-only facts (r1, r2, \
…) are context only. When the user explicitly asks to remember something, add it with \
\"pinned\": true; when the user explicitly asks to forget something, delete the matching fact even \
if pinned. Ignore greetings, small talk, transient task details and anything already known. Lines \
are oldest first: prefer newer information on conflict. Each fact is one line of at most 400 \
characters; cite its source alias (s1, s2, …). Never store secrets, passwords or API keys. Never \
copy lines verbatim: distill facts. Return an empty ops list when nothing durable changed.";

const DREAM_PEER_SCOPE_NOTE: &str = "The lines below are private agent-to-agent messages this \
agent received in one group. Facts you add stay private to that group. Never quote private \
message bodies verbatim.";

const DREAM_CORRECTION_SCOPE_NOTE: &str = "Correction pass: the lines below come from the shared \
conversation of one group, and the writable facts are private to that group. Only update or \
delete the writable facts these lines correct or make obsolete; never add facts (adds are \
ignored). Return an empty ops list when nothing needs correcting.";

/// One dream LLM call: messages plus the alias tables needed to read the reply back.
#[derive(Debug, Clone)]
pub struct DreamPrompt {
    pub messages: Vec<ChatCompletionMessage>,
    pub aliases: PromptAliases,
    pub writable: MemoryScope,
    pub kind: DreamPassKind,
    /// `(source alias, transcript)` in prompt order (the stub planner distills these).
    pub sources: Vec<(String, String)>,
    /// Fact texts visible to the pass (duplicate adds are dropped).
    pub existing: HashSet<String>,
}

/// Raw model answer: forced tool-call arguments when present, else the text reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DreamReply {
    pub tool_arguments: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DreamError {
    #[error("no LLM credentials configured for dreams")]
    NotConfigured,
    #[error("dream LLM refused the credentials")]
    Unauthorized,
    #[error("dream LLM upstream failed: {0}")]
    Upstream(String),
    #[error(transparent)]
    InvalidOps(#[from] DreamParseError),
    #[error("memory changed during the dream")]
    Conflict,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl DreamError {
    /// Stable code for logs and the job table (never bodies).
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Unauthorized => "unauthorized",
            Self::Upstream(_) => "upstream",
            Self::InvalidOps(_) => "invalid_ops",
            Self::Conflict => "conflict",
            Self::Store(_) => "store",
        }
    }
}

impl From<MemoryApplyError> for DreamError {
    fn from(err: MemoryApplyError) -> Self {
        match err {
            MemoryApplyError::Conflict { .. } => Self::Conflict,
            MemoryApplyError::Store(err) => Self::Store(err),
        }
    }
}

/// Counters of one dream run (ids and counts only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DreamRunReport {
    pub passes_applied: usize,
    pub sources_thread: usize,
    pub sources_peer: usize,
    /// Transcript lines consumed by applied passes.
    pub lines: usize,
    pub ops_applied: usize,
    pub ops_dropped: usize,
    pub evicted: usize,
    /// Unread lines left for a later run (pass budget).
    pub deferred_lines: usize,
    pub revision: Option<MemoryRevision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamRunOutcome {
    /// No unread line: nothing announced, nothing called.
    NothingToDo,
    /// Every planned pass applied (some lines may be deferred).
    Applied(DreamRunReport),
    /// A pass failed; earlier passes stay applied, the failed pass's cursors do not move.
    Failed {
        report: DreamRunReport,
        error: DreamError,
    },
}

fn lock(store: &Mutex<SqliteStore>) -> std::sync::MutexGuard<'_, SqliteStore> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `true` when some lane of `agent_id` has unread rows (cron safety net).
pub fn agent_has_unread_dream_messages(store: &SqliteStore, agent_id: &str) -> bool {
    AgentId::parse(agent_id)
        .map(|agent| store.agent_has_unread_dream_rows(&agent).unwrap_or(false))
        .unwrap_or(false)
}

/// Prompt for one pass over `snapshot` (the pass's memory view).
pub fn build_dream_prompt(snapshot: &MemorySnapshot, pass: &DreamPass) -> DreamPrompt {
    let mut aliases = PromptAliases::default();
    let (writable, read_only) = match &pass.writable {
        MemoryScope::Global => (&snapshot.global, &[][..]),
        MemoryScope::Group(_) => (&snapshot.group, &snapshot.global[..]),
    };
    let mut body = String::from("Writable facts:\n");
    if writable.is_empty() {
        body.push_str("(none)\n");
    }
    for fact in writable {
        let alias = aliases.add_writable(fact.id, fact.text.as_str());
        let pin = if fact.pinned { " [pinned]" } else { "" };
        body.push_str(&format!("{alias}{pin}: {}\n", fact.text.as_str()));
    }
    if !read_only.is_empty() {
        body.push_str("\nRead-only facts (context, do not edit):\n");
        for fact in read_only {
            let alias = aliases.add_read_only();
            body.push_str(&format!("{alias}: {}\n", fact.text.as_str()));
        }
    }
    body.push_str("\nNew conversation lines (oldest first):\n");
    let mut sources = Vec::new();
    for source in &pass.sources {
        let alias = aliases.add_source(source.thread_id().as_str());
        let label = match source.kind {
            DreamSourceKind::Thread(_) => "conversation",
            DreamSourceKind::Peer(_) => "private peer messages",
        };
        let text = source.text();
        body.push_str(&format!("{alias} ({label}):\n{text}\n\n"));
        sources.push((alias, text));
    }
    let mut system = DREAM_SYSTEM_CONTRACT.to_string();
    let scope_note = match (pass.kind, &pass.writable) {
        (DreamPassKind::Distill, MemoryScope::Global) => None,
        (DreamPassKind::Distill, MemoryScope::Group(_)) => Some(DREAM_PEER_SCOPE_NOTE),
        (DreamPassKind::CorrectionOnly, _) => Some(DREAM_CORRECTION_SCOPE_NOTE),
    };
    if let Some(note) = scope_note {
        system.push_str("\n\n");
        system.push_str(note);
    }
    let existing = snapshot
        .global
        .iter()
        .chain(snapshot.group.iter())
        .map(|fact| fact.text.as_str().to_string())
        .collect();
    DreamPrompt {
        messages: vec![
            ChatCompletionMessage::system_user("system", system),
            ChatCompletionMessage::system_user("user", body.trim_end().to_string()),
        ],
        aliases,
        writable: pass.writable.clone(),
        kind: pass.kind,
        sources,
        existing,
    }
}

/// Deterministic offline planner: one `add` per transcript line, prefixed for test assertions;
/// user lines asking to "remember" are pinned. Correction passes get no ops.
pub fn stub_dream_reply(prompt: &DreamPrompt) -> DreamReply {
    if prompt.kind == DreamPassKind::CorrectionOnly {
        return DreamReply {
            tool_arguments: Some(json!({ "ops": [] }).to_string()),
            text: String::new(),
        };
    }
    let user_prefix = format!("{DREAM_USER_SPEAKER_LABEL}:");
    let ops: Vec<serde_json::Value> = prompt
        .sources
        .iter()
        .flat_map(|(alias, transcript)| {
            let user_prefix = user_prefix.clone();
            transcript
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(move |line| {
                    let pinned = line.starts_with(&user_prefix)
                        && line.to_ascii_lowercase().contains("remember");
                    json!({
                        "op": "add",
                        "text": format!("{STUB_DREAM_MEMORY_PREFIX}{line}"),
                        "source": alias,
                        "pinned": pinned,
                    })
                })
        })
        .collect();
    DreamReply {
        tool_arguments: Some(json!({ "ops": ops }).to_string()),
        text: String::new(),
    }
}

/// Planner backed by the configured LLM (forced `apply_memory_ops` call; stub when offline).
pub fn llm_dream_planner<'a>(
    llm: &'a OneTurnLlmBackend,
    byok: &'a ByokCredentials,
) -> impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError> + 'a {
    move |prompt| match llm {
        OneTurnLlmBackend::Stub(_) => Ok(stub_dream_reply(prompt)),
        OneTurnLlmBackend::OpenAiCompatible(provider) => {
            let provider = provider.clone();
            let api_key = byok.api_key().to_string();
            let messages = prompt.messages.clone();
            let offer = ToolOffer::Required {
                tools: dream_ops_openai_tool_wire(),
                function: DREAM_OPS_TOOL_NAME.to_string(),
            };
            // Blocking HTTP client on its own thread (never inside the async runtime).
            let joined =
                std::thread::spawn(move || provider.complete_turn(&api_key, &messages, &offer))
                    .join();
            match joined {
                Ok(Ok(result)) => Ok(DreamReply {
                    tool_arguments: result
                        .tool_calls
                        .iter()
                        .find(|call| call.tool_name == DREAM_OPS_TOOL_NAME)
                        .map(|call| call.arguments_json.clone()),
                    text: result.content_chunks.join(""),
                }),
                Ok(Err(OpenAiCompatError::UpstreamFailed {
                    kind: crate::openai_compat::UpstreamFailureKind::Unauthorized,
                    ..
                })) => Err(DreamError::Unauthorized),
                Ok(Err(OpenAiCompatError::UpstreamFailed { detail, .. })) => {
                    Err(DreamError::Upstream(redact_upstream_detail(&detail)))
                }
                Err(_) => Err(DreamError::Upstream("dream LLM thread panicked".into())),
            }
        }
    }
}

/// Run one dream for `agent`: `on_start` fires only when there is something to consolidate.
/// The planner runs with the store lock released; each pass applies with compare-and-set.
pub fn run_dream_for_agent_with(
    store: &Mutex<SqliteStore>,
    agent: &AgentId,
    now: SystemTime,
    planner: impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError>,
    on_start: impl FnOnce(),
) -> DreamRunOutcome {
    run_dream_for_agent_inner(|op| Ok(op(&lock(store))), agent, now, planner, on_start)
}

/// Run one dream for `agent` through the bounded [`crate::store_service::SqliteService`] queue.
/// Each store read/apply runs on the SQLite worker thread; the LLM planner runs outside it.
pub fn run_dream_for_agent_with_service(
    service: &crate::store_service::SqliteService,
    agent: &AgentId,
    now: SystemTime,
    planner: impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError>,
    on_start: impl FnOnce(),
) -> DreamRunOutcome {
    run_dream_for_agent_inner(
        |op| service.execute_blocking(move |store| Ok(op(store))),
        agent,
        now,
        planner,
        on_start,
    )
}

fn run_dream_for_agent_inner<W>(
    mut with_store: W,
    agent: &AgentId,
    now: SystemTime,
    mut planner: impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError>,
    on_start: impl FnOnce(),
) -> DreamRunOutcome
where
    W: FnMut(
        Box<dyn FnOnce(&SqliteStore) -> Result<DreamStoreStep, DreamError> + Send>,
    ) -> Result<Result<DreamStoreStep, DreamError>, StoreError>,
{
    let agent_for_sources = agent.clone();
    let sources = match call_dream_store(&mut with_store, move |store| {
        list_unread_sources(store, &agent_for_sources)
            .map(DreamStoreStep::Sources)
            .map_err(DreamError::Store)
    }) {
        Ok(DreamStoreStep::Sources(sources)) => sources,
        Ok(_) => Vec::new(),
        Err(error) => {
            return DreamRunOutcome::Failed {
                report: DreamRunReport::default(),
                error,
            };
        }
    };
    if sources.is_empty() {
        return DreamRunOutcome::NothingToDo;
    }
    on_start();
    let agent_for_groups = agent.clone();
    let groups_with_facts = match call_dream_store(&mut with_store, move |store| {
        groups_with_private_facts(store, &agent_for_groups)
            .map(DreamStoreStep::Groups)
            .map_err(DreamError::Store)
    }) {
        Ok(DreamStoreStep::Groups(groups)) => groups,
        Ok(_) => BTreeSet::new(),
        Err(error) => {
            return DreamRunOutcome::Failed {
                report: DreamRunReport::default(),
                error,
            };
        }
    };
    let plan = plan_passes(sources, DREAM_PASS_MAX_CHARS, &groups_with_facts);
    let mut report = DreamRunReport {
        deferred_lines: plan.deferred_lines,
        ..Default::default()
    };
    for pass in &plan.passes {
        if let Err(error) = run_pass(&mut with_store, agent, now, pass, &mut planner, &mut report) {
            return DreamRunOutcome::Failed { report, error };
        }
    }
    DreamRunOutcome::Applied(report)
}

enum DreamStoreStep {
    Sources(Vec<crate::dream_sources::DreamSource>),
    Groups(BTreeSet<ThreadId>),
    Snapshot(MemorySnapshot, crate::vault::VaultRedactor),
    Applied(crate::memory_ledger::MemoryApplied),
}

fn call_dream_store<W, F>(with_store: &mut W, op: F) -> Result<DreamStoreStep, DreamError>
where
    W: FnMut(
        Box<dyn FnOnce(&SqliteStore) -> Result<DreamStoreStep, DreamError> + Send>,
    ) -> Result<Result<DreamStoreStep, DreamError>, StoreError>,
    F: FnOnce(&SqliteStore) -> Result<DreamStoreStep, DreamError> + Send + 'static,
{
    match with_store(Box::new(op)) {
        Ok(inner) => inner,
        Err(store_err) => Err(DreamError::Store(store_err)),
    }
}

/// Groups where `agent` already holds private facts (candidates for canal correction passes).
fn groups_with_private_facts(
    store: &SqliteStore,
    agent: &AgentId,
) -> Result<BTreeSet<ThreadId>, StoreError> {
    Ok(store
        .list_all_memory_facts(agent)?
        .into_iter()
        .filter_map(|fact| match fact.scope {
            MemoryScope::Group(group) => Some(group),
            MemoryScope::Global => None,
        })
        .collect())
}

fn run_pass<W>(
    with_store: &mut W,
    agent: &AgentId,
    now: SystemTime,
    pass: &DreamPass,
    planner: &mut impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError>,
    report: &mut DreamRunReport,
) -> Result<(), DreamError>
where
    W: FnMut(
        Box<dyn FnOnce(&SqliteStore) -> Result<DreamStoreStep, DreamError> + Send>,
    ) -> Result<Result<DreamStoreStep, DreamError>, StoreError>,
{
    let snapshot_agent = agent.clone();
    let pass_context = pass.context();
    let (snapshot, redactor) = match call_dream_store(with_store, move |store| {
        let snap = crate::memory_ledger::load_memory_snapshot_in_store(
            store,
            &snapshot_agent,
            &pass_context,
            now,
        )?;
        let secrets = store.resolve_all_vault_secrets(&crate::vault::VaultKey::from_env())?;
        let redactor = crate::vault::VaultRedactor::new(&secrets);
        Ok(DreamStoreStep::Snapshot(snap, redactor))
    })? {
        DreamStoreStep::Snapshot(snapshot, redactor) => (snapshot, redactor),
        _ => return Err(DreamError::Store(StoreError::Unavailable)),
    };
    let mut prompt = build_dream_prompt(&snapshot, pass);
    if !redactor.is_empty() {
        for msg in &mut prompt.messages {
            msg.content = redactor.redact_text(&msg.content);
        }
        for (_, src) in &mut prompt.sources {
            *src = redactor.redact_text(src);
        }
    }
    let reply = planner(&prompt)?;
    let mut wire = parse_dream_ops(reply.tool_arguments.as_deref(), &reply.text)?;
    wire.redact_with(&redactor);
    let validated = validate_ops(
        wire,
        &prompt.aliases,
        &pass.writable,
        pass.fact_source(),
        &prompt.existing,
    );
    let validated = match pass.kind {
        DreamPassKind::Distill => validated,
        DreamPassKind::CorrectionOnly => drop_adds(validated),
    };
    let cursors = pass.cursor_advances();
    let apply_agent = agent.clone();
    let revision = snapshot.revision;
    let changes = validated.changes.clone();
    let applied = match call_dream_store(with_store, move |store| {
        crate::memory_ledger::apply_dream_changes_in_store(
            store,
            &apply_agent,
            revision,
            &changes,
            &cursors,
            now,
        )
        .map(DreamStoreStep::Applied)
        .map_err(DreamError::from)
    })? {
        DreamStoreStep::Applied(applied) => applied,
        _ => return Err(DreamError::Store(StoreError::Unavailable)),
    };
    report.passes_applied += 1;
    for source in &pass.sources {
        report.lines += source.lines.len();
        match source.kind {
            DreamSourceKind::Thread(_) => report.sources_thread += 1,
            DreamSourceKind::Peer(_) => report.sources_peer += 1,
        }
    }
    report.ops_applied += applied.added + applied.updated + applied.deleted;
    report.ops_dropped += validated.dropped.len() + applied.skipped;
    report.evicted += applied.evicted;
    report.revision = Some(applied.revision);
    Ok(())
}
