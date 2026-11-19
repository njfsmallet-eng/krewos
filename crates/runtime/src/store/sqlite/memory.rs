//! Memory ledger tables: per-agent head revision plus facts (source of truth for agent memory).

use rusqlite::{Connection, OptionalExtension, params};

use super::dream_cursor::advance_dream_cursor;
use super::{SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error};
use crate::agent_memory::AGENT_MEMORY_MAX_CHARS;
use crate::ids::{AgentId, ThreadId};
use crate::memory_ledger::{
    CursorAdvance, Fact, FactChange, FactId, FactSource, FactText, MemoryApplied, MemoryApplyError,
    MemoryContext, MemoryRevision, MemoryScope, plan_eviction,
};

const MEMORY_LEDGER_DDL: &str = "
CREATE TABLE IF NOT EXISTS agent_memory_head (
    agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 0,
    imported_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_memory_fact (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id TEXT NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'group')),
    scope_thread_id TEXT REFERENCES threads (id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    source_kind TEXT NOT NULL
        CHECK (source_kind IN ('import', 'memory_write', 'dream_thread', 'dream_peer')),
    source_ref TEXT,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    ord INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (
        (scope_kind = 'global' AND scope_thread_id IS NULL)
        OR (scope_kind = 'group' AND scope_thread_id IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_agent_memory_fact_agent_scope
    ON agent_memory_fact (agent_id, scope_kind, scope_thread_id, ord);
";

const FACT_COLUMNS: &str = "id, scope_kind, scope_thread_id, text, source_kind, source_ref, \
     pinned, ord, created_at, updated_at";

struct FactRow {
    id: i64,
    scope_kind: String,
    scope_thread_id: Option<String>,
    text: String,
    source_kind: String,
    source_ref: Option<String>,
    pinned: bool,
    ord: i64,
    created_at: String,
    updated_at: String,
}

fn fact_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FactRow> {
    Ok(FactRow {
        id: row.get(0)?,
        scope_kind: row.get(1)?,
        scope_thread_id: row.get(2)?,
        text: row.get(3)?,
        source_kind: row.get(4)?,
        source_ref: row.get(5)?,
        pinned: row.get::<_, i64>(6)? != 0,
        ord: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn fact_from_row(row: FactRow) -> Result<Fact, StoreError> {
    let id = row.id;
    let corrupt = |what: &str| StoreError::Internal {
        detail: format!("memory fact {id}: invalid {what}"),
    };
    let scope = match (row.scope_kind.as_str(), row.scope_thread_id.as_deref()) {
        ("global", None) => MemoryScope::Global,
        ("group", Some(thread_id)) => {
            MemoryScope::Group(ThreadId::parse(thread_id).ok_or_else(|| corrupt("scope"))?)
        }
        _ => return Err(corrupt("scope")),
    };
    Ok(Fact {
        id: FactId::from_raw(id),
        scope,
        text: FactText::parse(&row.text).map_err(|_| corrupt("text"))?,
        source: FactSource::from_db(&row.source_kind).ok_or_else(|| corrupt("source"))?,
        source_ref: row.source_ref,
        pinned: row.pinned,
        ord: row.ord,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn scope_columns(scope: &MemoryScope) -> (&'static str, Option<&str>) {
    match scope {
        MemoryScope::Global => ("global", None),
        MemoryScope::Group(thread_id) => ("group", Some(thread_id.as_str())),
    }
}

fn head_revision(conn: &Connection, agent: &AgentId) -> Result<Option<MemoryRevision>, StoreError> {
    conn.query_row(
        "SELECT revision FROM agent_memory_head WHERE agent_id = ?1",
        [agent.as_str()],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map_err(map_sqlite_error)
    .map(|revision| revision.map(|raw| MemoryRevision::from_raw(raw.max(0) as u64)))
}

fn query_facts(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Fact>, StoreError> {
    let mut stmt = conn.prepare(sql).map_err(map_sqlite_error)?;
    let rows = stmt
        .query_map(params, fact_row)
        .map_err(map_sqlite_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sqlite_error)?;
    rows.into_iter().map(fact_from_row).collect()
}

fn all_facts(conn: &Connection, agent: &AgentId) -> Result<Vec<Fact>, StoreError> {
    query_facts(
        conn,
        &format!(
            "SELECT {FACT_COLUMNS} FROM agent_memory_fact WHERE agent_id = ?1 ORDER BY ord, id"
        ),
        [agent.as_str()],
    )
}

fn next_ord(conn: &Connection, agent: &AgentId) -> Result<i64, StoreError> {
    conn.query_row(
        "SELECT COALESCE(MAX(ord), 0) + 1 FROM agent_memory_fact WHERE agent_id = ?1",
        [agent.as_str()],
        |row| row.get(0),
    )
    .map_err(map_sqlite_error)
}

/// Columns of one inserted fact.
struct NewFact<'a> {
    scope: &'a MemoryScope,
    text: &'a FactText,
    source: FactSource,
    source_ref: Option<&'a str>,
    pinned: bool,
}

fn insert_fact(
    conn: &Connection,
    agent: &AgentId,
    fact: &NewFact<'_>,
    now: &str,
) -> Result<(), StoreError> {
    let (scope_kind, scope_thread_id) = scope_columns(fact.scope);
    let ord = next_ord(conn, agent)?;
    conn.execute(
        "INSERT INTO agent_memory_fact
             (agent_id, scope_kind, scope_thread_id, text, source_kind, source_ref, pinned, ord,
              created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            agent.as_str(),
            scope_kind,
            scope_thread_id,
            fact.text.as_str(),
            fact.source.as_str(),
            fact.source_ref,
            i64::from(fact.pinned),
            ord,
            now
        ],
    )
    .map_err(map_sqlite_write_error)?;
    Ok(())
}

fn scope_has_text(
    conn: &Connection,
    agent: &AgentId,
    scope: &MemoryScope,
    text: &FactText,
) -> Result<bool, StoreError> {
    let (scope_kind, scope_thread_id) = scope_columns(scope);
    conn.query_row(
        "SELECT COUNT(*) FROM agent_memory_fact
         WHERE agent_id = ?1 AND scope_kind = ?2 AND scope_thread_id IS ?3 AND text = ?4",
        params![agent.as_str(), scope_kind, scope_thread_id, text.as_str()],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .map_err(map_sqlite_error)
}

impl SqliteStore {
    pub(super) fn migrate_agent_memory_ledger(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(MEMORY_LEDGER_DDL)
            .map_err(map_sqlite_error)?;
        if !self.table_has_column("agent_memory_fact", "pinned")? {
            // Facts the removed `memory_write` tool stored were explicit user requests.
            self.conn
                .execute_batch(
                    "ALTER TABLE agent_memory_fact
                         ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1));
                     UPDATE agent_memory_fact SET pinned = 1 WHERE source_kind = 'memory_write';",
                )
                .map_err(map_sqlite_error)?;
        }
        Ok(())
    }

    /// Head revision of `agent`'s ledger (`None` until the first load imports or creates it).
    pub fn memory_revision(&self, agent: &AgentId) -> Result<Option<MemoryRevision>, StoreError> {
        head_revision(&self.conn, agent)
    }

    /// Create the head row once, importing `imported` facts; returns the existing head when present.
    pub fn init_memory_head(
        &self,
        agent: &AgentId,
        imported: &[FactText],
        now: &str,
    ) -> Result<MemoryRevision, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if !self.agent_exists(agent.as_str())? {
            return Err(StoreError::NotFound {
                entity: format!("agent:{agent}"),
            });
        }
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        if let Some(revision) = head_revision(&txn, agent)? {
            return Ok(revision);
        }
        let revision = if imported.is_empty() {
            MemoryRevision::default()
        } else {
            MemoryRevision::default().next()
        };
        txn.execute(
            "INSERT INTO agent_memory_head (agent_id, revision, imported_at) VALUES (?1, ?2, ?3)",
            params![agent.as_str(), revision.get() as i64, now],
        )
        .map_err(map_sqlite_write_error)?;
        for text in imported {
            let fact = NewFact {
                scope: &MemoryScope::Global,
                text,
                source: FactSource::Import,
                source_ref: None,
                pinned: false,
            };
            insert_fact(&txn, agent, &fact, now)?;
        }
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(revision)
    }

    /// Facts visible in `context`, in display order (Global first is up to the renderer).
    pub fn list_memory_facts(
        &self,
        agent: &AgentId,
        context: &MemoryContext,
    ) -> Result<Vec<Fact>, StoreError> {
        match context {
            MemoryContext::Direct => query_facts(
                &self.conn,
                &format!(
                    "SELECT {FACT_COLUMNS} FROM agent_memory_fact
                     WHERE agent_id = ?1 AND scope_kind = 'global' ORDER BY ord, id"
                ),
                [agent.as_str()],
            ),
            MemoryContext::Group(thread_id) => query_facts(
                &self.conn,
                &format!(
                    "SELECT {FACT_COLUMNS} FROM agent_memory_fact
                     WHERE agent_id = ?1
                       AND (scope_kind = 'global' OR (scope_kind = 'group' AND scope_thread_id = ?2))
                     ORDER BY ord, id"
                ),
                params![agent.as_str(), thread_id.as_str()],
            ),
        }
    }

    /// Every fact of `agent` across scopes (export, eviction).
    pub fn list_all_memory_facts(&self, agent: &AgentId) -> Result<Vec<Fact>, StoreError> {
        all_facts(&self.conn, agent)
    }

    /// Apply `changes` and `cursors` in one transaction, then evict to keep every view within the
    /// 8k cap. `expected = Some(rev)` is compare-and-set (dreams); `None` applies on the head.
    /// The revision is bumped only when facts changed.
    pub fn apply_memory_changes(
        &self,
        agent: &AgentId,
        expected: Option<MemoryRevision>,
        changes: &[FactChange],
        cursors: &[CursorAdvance],
        now: &str,
    ) -> Result<MemoryApplied, MemoryApplyError> {
        self.fail_closed_if_database_not_writable()?;
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        let current = match head_revision(&txn, agent)? {
            Some(revision) => revision,
            None => {
                txn.execute(
                    "INSERT INTO agent_memory_head (agent_id, revision, imported_at) VALUES (?1, 0, ?2)",
                    params![agent.as_str(), now],
                )
                .map_err(map_sqlite_write_error)?;
                MemoryRevision::default()
            }
        };
        if let Some(expected) = expected
            && expected != current
        {
            return Err(MemoryApplyError::Conflict {
                expected,
                actual: current,
            });
        }

        let mut applied = MemoryApplied::default();
        for change in changes {
            let rows = match change {
                FactChange::Add {
                    scope,
                    text,
                    source,
                    source_ref,
                    pinned,
                } => {
                    if scope_has_text(&txn, agent, scope, text)? {
                        0
                    } else {
                        let fact = NewFact {
                            scope,
                            text,
                            source: *source,
                            source_ref: source_ref.as_deref(),
                            pinned: *pinned,
                        };
                        insert_fact(&txn, agent, &fact, now)?;
                        applied.added += 1;
                        1
                    }
                }
                FactChange::Update {
                    id,
                    text,
                    source,
                    source_ref,
                    pinned,
                } => {
                    let rows = txn
                        .execute(
                            "UPDATE agent_memory_fact
                             SET text = ?1, source_kind = ?2, source_ref = ?3, updated_at = ?4,
                                 pinned = COALESCE(?7, pinned)
                             WHERE id = ?5 AND agent_id = ?6
                               AND (text <> ?1 OR pinned <> COALESCE(?7, pinned))",
                            params![
                                text.as_str(),
                                source.as_str(),
                                source_ref.as_deref(),
                                now,
                                id.get(),
                                agent.as_str(),
                                pinned.map(i64::from)
                            ],
                        )
                        .map_err(map_sqlite_write_error)?;
                    applied.updated += rows;
                    rows
                }
                FactChange::Delete { id } => {
                    let rows = txn
                        .execute(
                            "DELETE FROM agent_memory_fact WHERE id = ?1 AND agent_id = ?2",
                            params![id.get(), agent.as_str()],
                        )
                        .map_err(map_sqlite_write_error)?;
                    applied.deleted += rows;
                    rows
                }
            };
            if rows == 0 {
                applied.skipped += 1;
            }
        }

        let facts = all_facts(&txn, agent)?;
        for id in plan_eviction(&facts, AGENT_MEMORY_MAX_CHARS) {
            txn.execute("DELETE FROM agent_memory_fact WHERE id = ?1", [id.get()])
                .map_err(map_sqlite_write_error)?;
            applied.evicted += 1;
        }

        for cursor in cursors {
            advance_dream_cursor(&txn, agent, cursor)?;
        }

        applied.revision = if applied.changed_facts() {
            let next = current.next();
            txn.execute(
                "UPDATE agent_memory_head SET revision = ?1 WHERE agent_id = ?2",
                params![next.get() as i64, agent.as_str()],
            )
            .map_err(map_sqlite_write_error)?;
            next
        } else {
            current
        };
        txn.commit().map_err(map_sqlite_write_error)?;
        Ok(applied)
    }
}
