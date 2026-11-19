//! Dream inputs: raw messages after each lane's cursor (1:1 / canal transcripts and private peer
//! messages), rendered as transcript lines from the dreaming agent's point of view, then planned
//! into budgeted passes (one per writable scope, plus correction-only passes that let a circle's canal
//! fix that circle's private facts).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::ids::{AgentId, ThreadId};
use crate::memory_ledger::{CursorAdvance, DreamLane, FactSource, MemoryContext, MemoryScope};
use crate::store::{MessageRole, SqliteStore, StoreError};

/// One message body longer than this is cut (start kept) before it reaches the dream prompt.
pub const DREAM_MESSAGE_MAX_CHARS: usize = 2_000;

/// Total transcript characters per dream run; later rows wait for the next run.
pub const DREAM_PASS_MAX_CHARS: usize = 20_000;

/// Rows read per lane and run (the pass budget usually stops earlier).
const DREAM_ROWS_PER_LANE: usize = 400;

/// Speaker label of the dreaming agent's own messages.
pub const DREAM_SELF_SPEAKER_LABEL: &str = "You";

/// Speaker label of user messages.
pub const DREAM_USER_SPEAKER_LABEL: &str = "User";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamSourceKind {
    /// Transcript of a 1:1 thread or group canal the agent belongs to.
    Thread(ThreadId),
    /// Private peer messages the agent received on a group thread.
    Peer(ThreadId),
}

/// One unread transcript line (`rowid` is the cursor position once consumed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamLine {
    pub rowid: i64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamSource {
    pub kind: DreamSourceKind,
    pub lines: Vec<DreamLine>,
}

impl DreamSource {
    pub fn thread_id(&self) -> &ThreadId {
        match &self.kind {
            DreamSourceKind::Thread(id) | DreamSourceKind::Peer(id) => id,
        }
    }

    pub fn lane(&self) -> DreamLane {
        match self.kind {
            DreamSourceKind::Thread(_) => DreamLane::Thread,
            DreamSourceKind::Peer(_) => DreamLane::Peer,
        }
    }

    /// Transcript text (one line per message, oldest first).
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Cursor after the last included line (`None` for an empty source).
    pub fn cursor_advance(&self) -> Option<CursorAdvance> {
        self.lines.last().map(|line| CursorAdvance {
            thread_id: self.thread_id().clone(),
            lane: self.lane(),
            last_rowid: line.rowid,
        })
    }

    fn first_rowid(&self) -> i64 {
        self.lines.first().map_or(i64::MAX, |line| line.rowid)
    }
}

/// What a pass may do with its writable scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DreamPassKind {
    /// Distill new facts and update or delete writable ones; advances its sources' cursors.
    Distill,
    /// Canal lines of a circle against that circle's private facts: update or delete only (adds
    /// are dropped), and no cursor moves (the Global pass over the same lines advances them).
    CorrectionOnly,
}

/// One LLM call: sources that may only write `writable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DreamPass {
    pub kind: DreamPassKind,
    pub writable: MemoryScope,
    pub sources: Vec<DreamSource>,
}

impl DreamPass {
    /// Memory view the pass reads (Global pass: Direct; group pass: Global + that group).
    pub fn context(&self) -> MemoryContext {
        match &self.writable {
            MemoryScope::Global => MemoryContext::Direct,
            MemoryScope::Group(thread_id) => MemoryContext::Group(thread_id.clone()),
        }
    }

    pub fn fact_source(&self) -> FactSource {
        match (self.kind, &self.writable) {
            (DreamPassKind::CorrectionOnly, _) | (DreamPassKind::Distill, MemoryScope::Global) => {
                FactSource::DreamThread
            }
            (DreamPassKind::Distill, MemoryScope::Group(_)) => FactSource::DreamPeer,
        }
    }

    /// Cursors this pass moves once applied (none for a correction pass).
    pub fn cursor_advances(&self) -> Vec<CursorAdvance> {
        match self.kind {
            DreamPassKind::Distill => self
                .sources
                .iter()
                .filter_map(DreamSource::cursor_advance)
                .collect(),
            DreamPassKind::CorrectionOnly => Vec::new(),
        }
    }
}

/// Passes to run now, and whether unread rows were left for a later run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DreamPlan {
    pub passes: Vec<DreamPass>,
    pub deferred_lines: usize,
}

/// One-line, capped message body.
fn line_body(body: &str) -> String {
    let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= DREAM_MESSAGE_MAX_CHARS {
        return flat;
    }
    let mut cut: String = flat.chars().take(DREAM_MESSAGE_MAX_CHARS).collect();
    cut.push('…');
    cut
}

/// Unread lanes of `agent` as transcript sources, oldest rows first.
pub fn list_unread_sources(
    store: &SqliteStore,
    agent: &AgentId,
) -> Result<Vec<DreamSource>, StoreError> {
    let names: HashMap<String, String> = store
        .list_agents()?
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();
    let name_of = |agent_id: &str| {
        names
            .get(agent_id)
            .cloned()
            .unwrap_or_else(|| "Another agent".to_string())
    };
    let mut sources = Vec::new();
    for (thread_id, lane) in store.dream_lanes_for_agent(agent)? {
        let after = store.dream_message_cursor(agent, &thread_id, lane)?;
        let lines: Vec<DreamLine> = match lane {
            DreamLane::Thread => store
                .list_thread_rows_after(&thread_id, after, DREAM_ROWS_PER_LANE)?
                .into_iter()
                .filter(|row| row.role != MessageRole::System)
                .map(|row| {
                    let speaker = match (row.role, row.agent_id.as_deref()) {
                        (MessageRole::User, _) => DREAM_USER_SPEAKER_LABEL.to_string(),
                        // Unattributed assistant rows live in the agent's own 1:1 thread.
                        (_, None) => DREAM_SELF_SPEAKER_LABEL.to_string(),
                        (_, Some(id)) if id == agent.as_str() => {
                            DREAM_SELF_SPEAKER_LABEL.to_string()
                        }
                        (_, Some(id)) => name_of(id),
                    };
                    DreamLine {
                        rowid: row.rowid,
                        text: format!("{speaker}: {}", line_body(&row.body)),
                    }
                })
                .collect(),
            DreamLane::Peer => store
                .list_peer_rows_after(&thread_id, agent, after, DREAM_ROWS_PER_LANE)?
                .into_iter()
                .map(|row| DreamLine {
                    rowid: row.rowid,
                    text: format!(
                        "{} (private to you): {}",
                        name_of(&row.from_agent_id),
                        line_body(&row.body)
                    ),
                })
                .collect(),
        };
        if lines.is_empty() {
            continue;
        }
        let kind = match lane {
            DreamLane::Thread => DreamSourceKind::Thread(thread_id),
            DreamLane::Peer => DreamSourceKind::Peer(thread_id),
        };
        sources.push(DreamSource { kind, lines });
    }
    sources.sort_by_key(DreamSource::first_rowid);
    Ok(sources)
}

/// Fill `budget` characters with whole lines, oldest sources first (a source may be cut; the
/// very first line always runs so a run always makes progress), then split into scope passes.
///
/// Canal lines of a circle listed in `groups_with_facts` (the agent already holds private facts
/// there) also get a correction-only pass for that circle. Correction passes run first: they move
/// no cursor, so when one fails the whole run is retried from the same rows.
pub fn plan_passes(
    sources: Vec<DreamSource>,
    budget: usize,
    groups_with_facts: &BTreeSet<ThreadId>,
) -> DreamPlan {
    let mut used = 0usize;
    let mut deferred_lines = 0usize;
    let mut global = Vec::new();
    let mut groups: BTreeMap<ThreadId, Vec<DreamSource>> = BTreeMap::new();
    for source in sources {
        let mut kept = Vec::new();
        // Once one line of a source does not fit, the rest of it waits too (cursor order).
        let mut cut = false;
        for line in source.lines {
            let chars = line.text.chars().count() + 1;
            if cut || (used > 0 && used + chars > budget) {
                cut = true;
                deferred_lines += 1;
                continue;
            }
            used += chars;
            kept.push(line);
        }
        if kept.is_empty() {
            continue;
        }
        let source = DreamSource {
            kind: source.kind,
            lines: kept,
        };
        match &source.kind {
            DreamSourceKind::Thread(_) => global.push(source),
            DreamSourceKind::Peer(group) => groups.entry(group.clone()).or_default().push(source),
        }
    }
    let mut corrections: BTreeMap<ThreadId, Vec<DreamSource>> = BTreeMap::new();
    for source in &global {
        if let DreamSourceKind::Thread(thread) = &source.kind
            && groups_with_facts.contains(thread)
        {
            corrections
                .entry(thread.clone())
                .or_default()
                .push(source.clone());
        }
    }
    let mut passes: Vec<DreamPass> = corrections
        .into_iter()
        .map(|(group, sources)| DreamPass {
            kind: DreamPassKind::CorrectionOnly,
            writable: MemoryScope::Group(group),
            sources,
        })
        .collect();
    if !global.is_empty() {
        passes.push(DreamPass {
            kind: DreamPassKind::Distill,
            writable: MemoryScope::Global,
            sources: global,
        });
    }
    passes.extend(groups.into_iter().map(|(group, sources)| DreamPass {
        kind: DreamPassKind::Distill,
        writable: MemoryScope::Group(group),
        sources,
    }));
    DreamPlan {
        passes,
        deferred_lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(kind: DreamSourceKind, rows: &[(i64, usize)]) -> DreamSource {
        DreamSource {
            kind,
            lines: rows
                .iter()
                .map(|(rowid, chars)| DreamLine {
                    rowid: *rowid,
                    text: "x".repeat(*chars),
                })
                .collect(),
        }
    }

    fn thread(id: &str) -> DreamSourceKind {
        DreamSourceKind::Thread(ThreadId::parse(id).expect("id"))
    }

    fn peer(id: &str) -> DreamSourceKind {
        DreamSourceKind::Peer(ThreadId::parse(id).expect("id"))
    }

    fn no_group_facts() -> BTreeSet<ThreadId> {
        BTreeSet::new()
    }

    fn tid(id: &str) -> ThreadId {
        ThreadId::parse(id).expect("id")
    }

    #[test]
    fn canal_lines_of_a_circle_with_private_facts_also_get_a_correction_pass() {
        let plan = plan_passes(
            vec![
                source(thread("g1"), &[(1, 10)]),
                source(thread("g2"), &[(2, 10)]),
                source(peer("g1"), &[(3, 10)]),
                source(thread("dm"), &[(4, 10)]),
            ],
            1_000,
            &BTreeSet::from([tid("g1"), tid("g3")]),
        );
        let shape: Vec<(DreamPassKind, MemoryScope, Vec<ThreadId>)> = plan
            .passes
            .iter()
            .map(|pass| {
                (
                    pass.kind,
                    pass.writable.clone(),
                    pass.sources
                        .iter()
                        .map(|source| source.thread_id().clone())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (
                    DreamPassKind::CorrectionOnly,
                    MemoryScope::Group(tid("g1")),
                    vec![tid("g1")]
                ),
                (
                    DreamPassKind::Distill,
                    MemoryScope::Global,
                    vec![tid("g1"), tid("g2"), tid("dm")]
                ),
                (
                    DreamPassKind::Distill,
                    MemoryScope::Group(tid("g1")),
                    vec![tid("g1")]
                ),
            ],
            "g3 has facts but no unread canal line: no correction pass"
        );
        let correction = &plan.passes[0];
        assert_eq!(correction.context(), MemoryContext::Group(tid("g1")));
        assert_eq!(correction.fact_source(), FactSource::DreamThread);
        assert!(
            correction.cursor_advances().is_empty(),
            "only the Global pass moves the canal cursor"
        );
        assert_eq!(plan.passes[1].cursor_advances().len(), 3);
    }

    #[test]
    fn without_private_facts_canal_lines_only_feed_the_global_pass() {
        let plan = plan_passes(
            vec![source(thread("g1"), &[(1, 10)])],
            1_000,
            &no_group_facts(),
        );
        assert_eq!(plan.passes.len(), 1);
        assert_eq!(plan.passes[0].kind, DreamPassKind::Distill);
    }

    #[test]
    fn peer_sources_get_their_own_group_pass() {
        let plan = plan_passes(
            vec![
                source(thread("t1"), &[(1, 10)]),
                source(peer("g1"), &[(2, 10)]),
                source(peer("g2"), &[(3, 10)]),
                source(thread("t2"), &[(4, 10)]),
            ],
            1_000,
            &no_group_facts(),
        );
        assert_eq!(plan.deferred_lines, 0);
        let scopes: Vec<(MemoryScope, usize)> = plan
            .passes
            .iter()
            .map(|pass| (pass.writable.clone(), pass.sources.len()))
            .collect();
        assert_eq!(
            scopes,
            vec![
                (MemoryScope::Global, 2),
                (MemoryScope::Group(ThreadId::parse("g1").expect("g1")), 1),
                (MemoryScope::Group(ThreadId::parse("g2").expect("g2")), 1),
            ]
        );
        assert_eq!(plan.passes[1].fact_source(), FactSource::DreamPeer);
        assert_eq!(plan.passes[0].context(), MemoryContext::Direct);
    }

    #[test]
    fn budget_cuts_a_source_mid_way_and_the_cursor_stops_there() {
        let plan = plan_passes(
            vec![
                source(thread("t1"), &[(1, 9), (2, 9), (3, 9)]),
                source(thread("t2"), &[(4, 9)]),
            ],
            20,
            &no_group_facts(),
        );
        assert_eq!(plan.deferred_lines, 2);
        let t1 = &plan.passes[0].sources[0];
        assert_eq!(t1.lines.len(), 2);
        assert_eq!(t1.cursor_advance().map(|c| c.last_rowid), Some(2));
        assert_eq!(plan.passes[0].sources.len(), 1, "t2 waits for the next run");
    }

    #[test]
    fn the_first_line_always_runs_even_over_budget() {
        let plan = plan_passes(
            vec![source(thread("t1"), &[(7, 50), (8, 5)])],
            10,
            &no_group_facts(),
        );
        assert_eq!(plan.passes[0].sources[0].lines.len(), 1);
        assert_eq!(plan.deferred_lines, 1);
    }

    #[test]
    fn message_bodies_are_flattened_and_capped() {
        assert_eq!(line_body("a\n b\tc"), "a b c");
        let long = "z".repeat(DREAM_MESSAGE_MAX_CHARS + 10);
        assert_eq!(
            line_body(&long).chars().count(),
            DREAM_MESSAGE_MAX_CHARS + 1
        );
    }
}
