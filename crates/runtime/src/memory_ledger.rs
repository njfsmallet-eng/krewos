//! Per-agent memory ledger: facts in SQLite are the source of truth, `MEMORY.md` is a generated view.
//!
//! A fact is one line of memory with a scope: [`MemoryScope::Global`] facts follow the agent
//! everywhere; [`MemoryScope::Group`] facts (distilled from private peer messages of one group)
//! are only rendered into that agent's turns in that group. Every change bumps a per-agent
//! [`MemoryRevision`] and dreams apply with compare-and-set. Memory is written by dreams only.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use crate::agent_memory::{
    AGENT_MEMORY_MAX_CHARS, agent_memory_file_path, content_contains_obvious_secret,
    write_agent_memory,
};
use crate::clock::StoreTimestamp;
use crate::ids::{AgentId, ThreadId};
use crate::store::{SqliteStore, StoreError};

/// Header line before group-scoped facts in a group turn's memory view.
pub const MEMORY_GROUP_SECTION_HEADER: &str = "In this group (private to you):";

/// Slack when comparing a legacy `MEMORY.md` mtime with the agent's creation time.
const LEGACY_FILE_STALE_SLACK: Duration = Duration::from_secs(2);

/// Ledger row id (never reused).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FactId(i64);

impl FactId {
    pub(crate) fn from_raw(raw: i64) -> Self {
        Self(raw)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

/// Per-agent memory revision (0 = empty ledger, bumped by every change).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct MemoryRevision(u64);

impl MemoryRevision {
    pub(crate) fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for MemoryRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FactTextError {
    #[error("fact text is empty")]
    Empty,
    #[error("fact text spans several lines")]
    MultiLine,
}

/// One memory line: trimmed, non-empty, single line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FactText(String);

impl FactText {
    pub fn parse(raw: &str) -> Result<Self, FactTextError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(FactTextError::Empty);
        }
        if trimmed.contains(['\n', '\r']) {
            return Err(FactTextError::MultiLine);
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a fact is visible.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MemoryScope {
    Global,
    Group(ThreadId),
}

/// Which memory view a turn needs: a 1:1 turn sees Global facts, a group turn adds that group's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryContext {
    Direct,
    Group(ThreadId),
}

impl MemoryContext {
    /// `Group` when `group_thread_id` is a non-empty id, else `Direct`.
    pub fn for_group_thread(group_thread_id: Option<&str>) -> Self {
        match group_thread_id.and_then(ThreadId::parse) {
            Some(thread_id) => Self::Group(thread_id),
            None => Self::Direct,
        }
    }
}

/// Provenance of a fact (also its eviction priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FactSource {
    Import,
    /// Written by the removed `memory_write` tool (legacy rows only; imported as pinned).
    MemoryWrite,
    DreamThread,
    DreamPeer,
}

impl FactSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::MemoryWrite => "memory_write",
            Self::DreamThread => "dream_thread",
            Self::DreamPeer => "dream_peer",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "import" => Some(Self::Import),
            "memory_write" => Some(Self::MemoryWrite),
            "dream_thread" => Some(Self::DreamThread),
            "dream_peer" => Some(Self::DreamPeer),
            _ => None,
        }
    }

    /// Lower ranks are evicted first (after the pin): dream facts, then imports, then legacy
    /// `memory_write` facts.
    fn eviction_rank(self) -> u8 {
        match self {
            Self::DreamThread | Self::DreamPeer => 0,
            Self::Import => 1,
            Self::MemoryWrite => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub id: FactId,
    pub scope: MemoryScope,
    pub text: FactText,
    pub source: FactSource,
    /// Thread / group id the fact was distilled from (dream facts only).
    pub source_ref: Option<String>,
    /// The user explicitly asked to remember it: evicted only after every unpinned fact.
    pub pinned: bool,
    pub ord: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One ledger mutation (applied atomically with the others of its batch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactChange {
    Add {
        scope: MemoryScope,
        text: FactText,
        source: FactSource,
        source_ref: Option<String>,
        pinned: bool,
    },
    Update {
        id: FactId,
        text: FactText,
        source: FactSource,
        source_ref: Option<String>,
        /// `None` keeps the current pin.
        pinned: Option<bool>,
    },
    Delete {
        id: FactId,
    },
}

/// Which message stream of a thread a dream cursor follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DreamLane {
    /// Transcript rows of a 1:1 thread or group canal (`messages`).
    Thread,
    /// Private peer messages received by the agent on a group thread (`agent_peer_inbox`).
    Peer,
}

impl DreamLane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Peer => "peer",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "thread" => Some(Self::Thread),
            "peer" => Some(Self::Peer),
            _ => None,
        }
    }
}

/// Dream message cursor (SQLite `rowid` of the last consumed row), advanced in the same
/// transaction as the facts distilled from those rows. Cursors never move backwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorAdvance {
    pub thread_id: ThreadId,
    pub lane: DreamLane,
    pub last_rowid: i64,
}

/// What one ledger apply changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryApplied {
    pub revision: MemoryRevision,
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    /// Facts removed to keep every view within [`AGENT_MEMORY_MAX_CHARS`].
    pub evicted: usize,
    /// Changes that no longer applied (unknown/foreign fact, duplicate, unchanged text).
    pub skipped: usize,
}

impl MemoryApplied {
    pub fn changed_facts(&self) -> bool {
        self.added + self.updated + self.deleted + self.evicted > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemoryApplyError {
    #[error("memory revision conflict: expected {expected}, found {actual}")]
    Conflict {
        expected: MemoryRevision,
        actual: MemoryRevision,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Memory view of one turn.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemorySnapshot {
    pub revision: MemoryRevision,
    pub global: Vec<Fact>,
    pub group: Vec<Fact>,
}

impl MemorySnapshot {
    /// Prompt body (without the `Agent memory:` prefix); empty when there are no facts.
    pub fn render(&self) -> String {
        render_view(&self.global, &self.group)
    }
}

/// Global lines, then (when present) the group header and group lines.
pub fn render_view(global: &[Fact], group: &[Fact]) -> String {
    let mut lines: Vec<&str> = global.iter().map(|fact| fact.text.as_str()).collect();
    if !group.is_empty() {
        lines.push(MEMORY_GROUP_SECTION_HEADER);
        lines.extend(group.iter().map(|fact| fact.text.as_str()));
    }
    lines.join("\n")
}

/// Human-readable `MEMORY.md` export: Global lines, then one section per group.
pub fn render_export(facts: &[Fact]) -> String {
    let mut global = Vec::new();
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for fact in facts {
        match &fact.scope {
            MemoryScope::Global => global.push(fact.text.as_str()),
            MemoryScope::Group(thread_id) => groups
                .entry(thread_id.as_str())
                .or_default()
                .push(fact.text.as_str()),
        }
    }
    let mut out = global.join("\n");
    for (thread_id, lines) in groups {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("In group {thread_id} (private to you):\n"));
        out.push_str(&lines.join("\n"));
    }
    out
}

fn view_chars(global: &[&Fact], group: &[&Fact]) -> usize {
    let lines = global.iter().chain(group.iter());
    let mut chars: usize = 0;
    let mut count: usize = 0;
    for fact in lines {
        chars += fact.text.as_str().chars().count();
        count += 1;
    }
    if !group.is_empty() {
        chars += MEMORY_GROUP_SECTION_HEADER.chars().count();
        count += 1;
    }
    chars + count.saturating_sub(1)
}

/// Facts to evict so that every renderable view (Global, and Global + each group) fits `cap`.
/// Victims come from the largest overflowing view: dream facts first, oldest update first.
pub fn plan_eviction(facts: &[Fact], cap: usize) -> Vec<FactId> {
    let mut live: Vec<&Fact> = facts.iter().collect();
    let mut evicted = Vec::new();
    loop {
        let global: Vec<&Fact> = live
            .iter()
            .copied()
            .filter(|fact| fact.scope == MemoryScope::Global)
            .collect();
        let mut groups: BTreeMap<&ThreadId, Vec<&Fact>> = BTreeMap::new();
        for fact in live.iter().copied() {
            if let MemoryScope::Group(thread_id) = &fact.scope {
                groups.entry(thread_id).or_default().push(fact);
            }
        }
        let mut worst_chars = view_chars(&global, &[]);
        let mut worst_group: Option<&ThreadId> = None;
        for (thread_id, group) in &groups {
            let chars = view_chars(&global, group);
            if chars > worst_chars {
                worst_chars = chars;
                worst_group = Some(thread_id);
            }
        }
        if worst_chars <= cap {
            return evicted;
        }
        let victim = live
            .iter()
            .copied()
            .filter(|fact| match (&fact.scope, worst_group) {
                (MemoryScope::Global, _) => true,
                (MemoryScope::Group(thread_id), Some(worst)) => thread_id == worst,
                (MemoryScope::Group(_), None) => false,
            })
            .min_by_key(|fact| {
                (
                    fact.pinned,
                    fact.source.eviction_rank(),
                    StoreTimestamp::parse(&fact.updated_at),
                    fact.id,
                )
            })
            .map(|fact| fact.id);
        let Some(victim) = victim else {
            return evicted;
        };
        live.retain(|fact| fact.id != victim);
        evicted.push(victim);
    }
}

/// Distinct non-empty trimmed lines of a memory body, in order.
pub fn memory_lines(content: &str) -> Vec<FactText> {
    let mut seen = HashSet::new();
    content
        .lines()
        .filter_map(|line| FactText::parse(line).ok())
        .filter(|text| seen.insert(text.as_str().to_string()))
        .collect()
}

/// Facts imported from a legacy `MEMORY.md` (one per line; secret-shaped lines dropped).
pub fn facts_from_legacy_memory(raw: &str) -> Vec<FactText> {
    let capped: String = raw.chars().take(AGENT_MEMORY_MAX_CHARS).collect();
    memory_lines(&capped)
        .into_iter()
        .filter(|text| !content_contains_obvious_secret(text.as_str()))
        .collect()
}

/// `true` when a legacy file predates its agent (left over by a deleted agent with the same slug).
pub fn legacy_memory_file_is_stale(file_modified: SystemTime, agent_created_at: &str) -> bool {
    match StoreTimestamp::parse(agent_created_at) {
        Some(created) => file_modified + LEGACY_FILE_STALE_SLACK < created.to_system_time(),
        None => false,
    }
}

fn lock(store: &Mutex<SqliteStore>) -> std::sync::MutexGuard<'_, SqliteStore> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Head revision of `agent`, creating it (with a one-time legacy `MEMORY.md` import) when missing.
fn ensure_memory_head(
    store: &SqliteStore,
    agent: &AgentId,
    now: SystemTime,
) -> Result<MemoryRevision, StoreError> {
    if let Some(revision) = store.memory_revision(agent)? {
        return Ok(revision);
    }
    let created_at = store.get_agent(agent.as_str())?.created_at;
    let imported = legacy_memory_import(agent, &created_at);
    store.init_memory_head(
        agent,
        &imported,
        &StoreTimestamp::from_system_time(now).format(),
    )
}

fn legacy_memory_import(agent: &AgentId, agent_created_at: &str) -> Vec<FactText> {
    let path = agent_memory_file_path(agent.as_str());
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let stale = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| legacy_memory_file_is_stale(modified, agent_created_at));
    if stale {
        tracing::info!(agent_id = %agent, "memory.legacy_import_skipped_stale_file");
        return Vec::new();
    }
    facts_from_legacy_memory(&raw)
}

/// Memory view for one turn (`Direct` = Global facts; `Group(G)` adds G's private facts).
pub fn load_memory_snapshot_in_store(
    store: &SqliteStore,
    agent: &AgentId,
    context: &MemoryContext,
    now: SystemTime,
) -> Result<MemorySnapshot, StoreError> {
    let revision = ensure_memory_head(store, agent, now)?;
    let facts = store.list_memory_facts(agent, context)?;
    let (global, group) = facts
        .into_iter()
        .partition(|fact| fact.scope == MemoryScope::Global);
    Ok(MemorySnapshot {
        revision,
        global,
        group,
    })
}

/// Memory view for one turn (`Direct` = Global facts; `Group(G)` adds G's private facts).
pub fn load_memory_snapshot(
    store: &Mutex<SqliteStore>,
    agent: &AgentId,
    context: &MemoryContext,
    now: SystemTime,
) -> Result<MemorySnapshot, StoreError> {
    let store = lock(store);
    load_memory_snapshot_in_store(&store, agent, context, now)
}

/// Rendered memory for one turn; ledger errors degrade to empty memory (logged, fail-soft).
pub fn load_rendered_memory_in_store(
    store: &SqliteStore,
    agent_id: &str,
    context: &MemoryContext,
    now: SystemTime,
) -> String {
    let Some(agent) = AgentId::parse(agent_id) else {
        return String::new();
    };
    match load_memory_snapshot_in_store(store, &agent, context, now) {
        Ok(snapshot) => snapshot.render(),
        Err(err) => {
            tracing::warn!(agent_id = %agent, error = %err, "memory.load_failed");
            String::new()
        }
    }
}

/// Rendered memory for one turn; ledger errors degrade to empty memory (logged, fail-soft).
pub fn load_rendered_memory(
    store: &Mutex<SqliteStore>,
    agent_id: &str,
    context: &MemoryContext,
    now: SystemTime,
) -> String {
    let store = lock(store);
    load_rendered_memory_in_store(&store, agent_id, context, now)
}

/// Apply dream changes with compare-and-set on `expected` (cursors advance in the same transaction).
pub fn apply_dream_changes_in_store(
    store: &SqliteStore,
    agent: &AgentId,
    expected: MemoryRevision,
    changes: &[FactChange],
    cursors: &[CursorAdvance],
    now: SystemTime,
) -> Result<MemoryApplied, MemoryApplyError> {
    let now_ts = StoreTimestamp::from_system_time(now).format();
    let applied = store.apply_memory_changes(agent, Some(expected), changes, cursors, &now_ts)?;
    if applied.changed_facts() {
        export_memory_view(store, agent);
    }
    Ok(applied)
}

/// Apply dream changes with compare-and-set on `expected` (cursors advance in the same transaction).
pub fn apply_dream_changes(
    store: &Mutex<SqliteStore>,
    agent: &AgentId,
    expected: MemoryRevision,
    changes: &[FactChange],
    cursors: &[CursorAdvance],
    now: SystemTime,
) -> Result<MemoryApplied, MemoryApplyError> {
    let store = lock(store);
    apply_dream_changes_in_store(&store, agent, expected, changes, cursors, now)
}

/// Rewrite `MEMORY.md` from the ledger (best effort: the ledger stays authoritative).
fn export_memory_view(store: &SqliteStore, agent: &AgentId) {
    let facts = match store.list_all_memory_facts(agent) {
        Ok(facts) => facts,
        Err(err) => {
            tracing::warn!(agent_id = %agent, error = %err, "memory.export_failed");
            return;
        }
    };
    if let Err(err) = write_agent_memory(agent.as_str(), &render_export(&facts)) {
        tracing::warn!(agent_id = %agent, error = %err, "memory.export_failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: i64, scope: MemoryScope, text: &str, source: FactSource, updated: u64) -> Fact {
        Fact {
            id: FactId(id),
            scope,
            text: FactText::parse(text).expect("text"),
            source,
            source_ref: None,
            pinned: false,
            ord: id,
            created_at: format!("{updated}.000000000Z"),
            updated_at: format!("{updated}.000000000Z"),
        }
    }

    fn group(id: &str) -> MemoryScope {
        MemoryScope::Group(ThreadId::parse(id).expect("thread"))
    }

    #[test]
    fn fact_text_is_single_trimmed_line() {
        assert_eq!(FactText::parse("  a  ").expect("ok").as_str(), "a");
        assert_eq!(FactText::parse(" "), Err(FactTextError::Empty));
        assert_eq!(FactText::parse("a\nb"), Err(FactTextError::MultiLine));
    }

    #[test]
    fn render_view_puts_group_facts_under_the_header() {
        let global = vec![fact(
            1,
            MemoryScope::Global,
            "likes tea",
            FactSource::Import,
            1,
        )];
        let grp = vec![fact(
            2,
            group("g1"),
            "orion owes a report",
            FactSource::DreamPeer,
            1,
        )];
        assert_eq!(render_view(&global, &[]), "likes tea");
        assert_eq!(
            render_view(&global, &grp),
            format!("likes tea\n{MEMORY_GROUP_SECTION_HEADER}\norion owes a report")
        );
        assert_eq!(render_view(&[], &[]), "");
    }

    #[test]
    fn export_lists_each_group_section() {
        let facts = vec![
            fact(1, MemoryScope::Global, "likes tea", FactSource::Import, 1),
            fact(2, group("g2"), "b", FactSource::DreamPeer, 1),
            fact(3, group("g1"), "a", FactSource::DreamPeer, 1),
        ];
        assert_eq!(
            render_export(&facts),
            "likes tea\n\nIn group g1 (private to you):\na\n\nIn group g2 (private to you):\nb"
        );
    }

    #[test]
    fn eviction_keeps_views_under_cap_and_drops_old_dream_facts_first() {
        let facts = vec![
            fact(
                1,
                MemoryScope::Global,
                &"w".repeat(40),
                FactSource::MemoryWrite,
                1,
            ),
            fact(
                2,
                MemoryScope::Global,
                &"d".repeat(40),
                FactSource::DreamThread,
                5,
            ),
            fact(
                3,
                MemoryScope::Global,
                &"o".repeat(40),
                FactSource::DreamThread,
                2,
            ),
            fact(
                4,
                MemoryScope::Global,
                &"i".repeat(40),
                FactSource::Import,
                1,
            ),
        ];
        assert!(plan_eviction(&facts, 1_000).is_empty());
        assert_eq!(plan_eviction(&facts, 123), vec![FactId(3)]);
        assert_eq!(plan_eviction(&facts, 82), vec![FactId(3), FactId(2)]);
        assert_eq!(
            plan_eviction(&facts, 41),
            vec![FactId(3), FactId(2), FactId(4)],
            "memory_write facts go last"
        );
    }

    #[test]
    fn eviction_only_touches_the_overflowing_group_view() {
        let facts = vec![
            fact(
                1,
                MemoryScope::Global,
                &"g".repeat(20),
                FactSource::MemoryWrite,
                1,
            ),
            fact(2, group("big"), &"b".repeat(60), FactSource::DreamPeer, 1),
            fact(3, group("small"), &"s".repeat(5), FactSource::DreamPeer, 1),
        ];
        let header = MEMORY_GROUP_SECTION_HEADER.chars().count();
        let cap = 20 + 1 + header + 1 + 5;
        assert_eq!(plan_eviction(&facts, cap), vec![FactId(2)]);
    }

    #[test]
    fn pinned_facts_are_evicted_after_every_unpinned_fact() {
        let mut pinned_old = fact(
            1,
            MemoryScope::Global,
            &"p".repeat(40),
            FactSource::DreamThread,
            1,
        );
        pinned_old.pinned = true;
        let facts = vec![
            pinned_old,
            fact(
                2,
                MemoryScope::Global,
                &"w".repeat(40),
                FactSource::MemoryWrite,
                9,
            ),
            fact(
                3,
                MemoryScope::Global,
                &"d".repeat(40),
                FactSource::DreamThread,
                9,
            ),
        ];
        assert_eq!(
            plan_eviction(&facts, 41),
            vec![FactId(3), FactId(2)],
            "an old pinned dream fact outlives newer unpinned facts of every source"
        );
    }

    #[test]
    fn legacy_import_drops_blank_duplicate_and_secret_lines() {
        let secret = format!("token: {}{}", "ghp_", "x".repeat(30));
        let raw = format!("# Notes\n\n likes tea \nlikes tea\n{secret}\n");
        let facts = facts_from_legacy_memory(&raw);
        let texts: Vec<&str> = facts.iter().map(FactText::as_str).collect();
        assert_eq!(texts, vec!["# Notes", "likes tea"]);
    }

    #[test]
    fn legacy_file_older_than_its_agent_is_stale() {
        let created = "1000.000000000Z";
        let at = |secs| std::time::UNIX_EPOCH + Duration::from_secs(secs);
        assert!(legacy_memory_file_is_stale(at(990), created));
        assert!(!legacy_memory_file_is_stale(at(999), created));
        assert!(!legacy_memory_file_is_stale(at(1_500), created));
        assert!(!legacy_memory_file_is_stale(at(1), "not-a-timestamp"));
    }

    #[test]
    fn memory_context_from_group_thread() {
        assert_eq!(MemoryContext::for_group_thread(None), MemoryContext::Direct);
        assert_eq!(
            MemoryContext::for_group_thread(Some(" ")),
            MemoryContext::Direct
        );
        assert_eq!(
            MemoryContext::for_group_thread(Some("g1")),
            MemoryContext::Group(ThreadId::parse("g1").expect("g1"))
        );
    }
}
