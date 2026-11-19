//! Memory ledger store: migration, scopes, cascades, compare-and-set, cursors, pins, import, export.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krewos_runtime::ids::{AgentId, ThreadId};
use krewos_runtime::memory_ledger::{
    CursorAdvance, DreamLane, FactChange, FactSource, FactText, MEMORY_GROUP_SECTION_HEADER,
    MemoryApplyError, MemoryContext, MemoryScope, apply_dream_changes, load_memory_snapshot,
};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{agent_memory_file_path, scoped_data_dir_env_for_test};

const NOW: &str = "2000000000.000000000Z";

struct DataDir {
    path: PathBuf,
    _guard: krewos_runtime::ScopedDataDirEnv,
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn data_dir(label: &str) -> DataDir {
    let path = crate::test_temp_dir().join(format!(
        "krewos-memory-ledger-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("dir");
    let guard = scoped_data_dir_env_for_test(&path);
    DataDir {
        path,
        _guard: guard,
    }
}

fn open_store(dir: &Path) -> SqliteStore {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

fn text(raw: &str) -> FactText {
    FactText::parse(raw).expect("fact text")
}

fn agent_id(raw: &str) -> AgentId {
    AgentId::parse(raw).expect("agent id")
}

fn group_scope(thread_id: &str) -> MemoryScope {
    MemoryScope::Group(ThreadId::parse(thread_id).expect("thread id"))
}

fn add(scope: MemoryScope, raw: &str, source: FactSource) -> FactChange {
    FactChange::Add {
        scope,
        text: text(raw),
        source,
        source_ref: None,
        pinned: false,
    }
}

fn thread_cursor(thread_id: &str, last_rowid: i64) -> CursorAdvance {
    CursorAdvance {
        thread_id: ThreadId::parse(thread_id).expect("thread id"),
        lane: DreamLane::Thread,
        last_rowid,
    }
}

fn cursor_of(store: &SqliteStore, agent: &AgentId, thread_id: &str) -> i64 {
    store
        .dream_message_cursor(
            agent,
            &ThreadId::parse(thread_id).expect("thread id"),
            DreamLane::Thread,
        )
        .expect("cursor")
}

fn texts(store: &SqliteStore, agent: &AgentId, context: &MemoryContext) -> Vec<String> {
    store
        .list_memory_facts(agent, context)
        .expect("facts")
        .into_iter()
        .map(|fact| fact.text.as_str().to_string())
        .collect()
}

#[test]
fn migration_is_idempotent() {
    let dir = data_dir("migrate");
    let store = open_store(&dir.path);
    store.migrate().expect("second migrate");
    let reopened = open_store(&dir.path);
    reopened.migrate().expect("third migrate");
}

#[test]
fn group_facts_are_only_visible_in_their_group() {
    let dir = data_dir("scopes");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let orion = store.create_agent("Orion").expect("orion");
    let (g1, _) = store
        .create_group_thread(&[nova.id.clone(), orion.id.clone()])
        .expect("g1");
    let (g2, _) = store
        .create_group_thread(&[nova.id.clone(), orion.id.clone()])
        .expect("g2");
    let agent = agent_id(&nova.id);
    store
        .apply_memory_changes(
            &agent,
            None,
            &[
                add(MemoryScope::Global, "likes tea", FactSource::MemoryWrite),
                add(
                    group_scope(&g1.id),
                    "orion owes a report",
                    FactSource::DreamPeer,
                ),
                add(group_scope(&g2.id), "g2 secret plan", FactSource::DreamPeer),
            ],
            &[],
            NOW,
        )
        .expect("apply");

    assert_eq!(
        texts(&store, &agent, &MemoryContext::Direct),
        vec!["likes tea"]
    );
    let in_g1 = MemoryContext::Group(ThreadId::parse(&g1.id).expect("g1 id"));
    assert_eq!(
        texts(&store, &agent, &in_g1),
        vec!["likes tea", "orion owes a report"]
    );
}

#[test]
fn facts_cascade_on_agent_and_group_deletion() {
    let dir = data_dir("cascade");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let orion = store.create_agent("Orion").expect("orion");
    let vega = store.create_agent("Vega").expect("vega");
    let (group, _) = store
        .create_group_thread(&[nova.id.clone(), orion.id.clone(), vega.id.clone()])
        .expect("group");
    let agent = agent_id(&nova.id);
    let other = agent_id(&vega.id);
    for who in [&agent, &other] {
        store
            .apply_memory_changes(
                who,
                None,
                &[
                    add(MemoryScope::Global, "global fact", FactSource::MemoryWrite),
                    add(group_scope(&group.id), "group fact", FactSource::DreamPeer),
                ],
                &[],
                NOW,
            )
            .expect("apply");
    }

    store.delete_thread(&group.id).expect("delete group");
    assert_eq!(
        texts(&store, &agent, &MemoryContext::Direct),
        vec!["global fact"]
    );
    assert_eq!(store.list_all_memory_facts(&agent).expect("all").len(), 1);

    store.delete_agent(&vega.id).expect("delete vega");
    assert!(store.list_all_memory_facts(&other).expect("all").is_empty());
    assert!(store.memory_revision(&other).expect("head").is_none());
}

#[test]
fn stale_revision_is_a_conflict_and_changes_nothing() {
    let dir = data_dir("cas");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let thread = store.create_thread(&nova.id).expect("thread");
    let agent = agent_id(&nova.id);
    let first = store
        .apply_memory_changes(
            &agent,
            None,
            &[add(MemoryScope::Global, "a", FactSource::MemoryWrite)],
            &[],
            NOW,
        )
        .expect("first");
    assert_eq!(first.revision.get(), 1);

    let stale = krewos_runtime::memory_ledger::MemoryRevision::default();
    let err = store
        .apply_memory_changes(
            &agent,
            Some(stale),
            &[add(MemoryScope::Global, "b", FactSource::DreamThread)],
            &[thread_cursor(&thread.id, 7)],
            NOW,
        )
        .expect_err("conflict");
    assert!(matches!(err, MemoryApplyError::Conflict { .. }), "{err:?}");
    assert_eq!(texts(&store, &agent, &MemoryContext::Direct), vec!["a"]);
    assert_eq!(
        cursor_of(&store, &agent, &thread.id),
        0,
        "cursor did not move"
    );
}

#[test]
fn cursors_advance_with_the_facts() {
    let dir = data_dir("cursors");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let thread = store.create_thread(&nova.id).expect("thread");
    let agent = agent_id(&nova.id);
    let applied = store
        .apply_memory_changes(
            &agent,
            Some(Default::default()),
            &[add(MemoryScope::Global, "fact", FactSource::DreamThread)],
            &[thread_cursor(&thread.id, 7)],
            NOW,
        )
        .expect("apply");
    assert_eq!((applied.added, applied.revision.get()), (1, 1));
    assert_eq!(cursor_of(&store, &agent, &thread.id), 7);
    store
        .apply_memory_changes(&agent, None, &[], &[thread_cursor(&thread.id, 3)], NOW)
        .expect("older cursor");
    assert_eq!(
        cursor_of(&store, &agent, &thread.id),
        7,
        "cursors never move backwards"
    );
}

#[test]
fn duplicate_adds_and_foreign_ids_are_skipped_without_bumping_the_revision() {
    let dir = data_dir("skip");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let orion = store.create_agent("Orion").expect("orion");
    let agent = agent_id(&nova.id);
    let other = agent_id(&orion.id);
    store
        .apply_memory_changes(
            &other,
            None,
            &[add(
                MemoryScope::Global,
                "orion fact",
                FactSource::MemoryWrite,
            )],
            &[],
            NOW,
        )
        .expect("orion");
    let foreign = store.list_all_memory_facts(&other).expect("all")[0].id;
    store
        .apply_memory_changes(
            &agent,
            None,
            &[add(MemoryScope::Global, "a", FactSource::MemoryWrite)],
            &[],
            NOW,
        )
        .expect("nova");

    let applied = store
        .apply_memory_changes(
            &agent,
            None,
            &[
                add(MemoryScope::Global, "a", FactSource::DreamThread),
                FactChange::Delete { id: foreign },
                FactChange::Update {
                    id: foreign,
                    text: text("hijacked"),
                    source: FactSource::DreamThread,
                    source_ref: None,
                    pinned: Some(true),
                },
            ],
            &[],
            NOW,
        )
        .expect("apply");
    assert_eq!(applied.skipped, 3);
    assert!(!applied.changed_facts());
    assert_eq!(applied.revision.get(), 1);
    assert_eq!(
        texts(&store, &other, &MemoryContext::Direct),
        vec!["orion fact"]
    );
}

#[test]
fn over_cap_dream_facts_are_evicted_oldest_first() {
    let dir = data_dir("evict");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let agent = agent_id(&nova.id);
    let line = |c: char| c.to_string().repeat(390);
    let changes: Vec<FactChange> = ('a'..='u')
        .map(|c| add(MemoryScope::Global, &line(c), FactSource::DreamThread))
        .collect();
    let applied = store
        .apply_memory_changes(&agent, None, &changes, &[], NOW)
        .expect("apply");
    assert_eq!(applied.added, 21);
    assert_eq!(applied.evicted, 1, "21 × 391 chars exceed 8000 by one fact");
    let kept = texts(&store, &agent, &MemoryContext::Direct);
    assert_eq!(kept.len(), 20);
    assert!(
        !kept.contains(&line('a')),
        "lowest id goes first on equal timestamps"
    );
}

fn set_mtime(path: &Path, time: SystemTime) {
    let file = fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(time).expect("mtime");
}

#[test]
fn legacy_memory_file_is_imported_once() {
    let dir = data_dir("import");
    let store = Mutex::new(open_store(&dir.path));
    let nova = store
        .lock()
        .expect("lock")
        .create_agent("Nova")
        .expect("nova");
    let path = agent_memory_file_path(&nova.id);
    fs::create_dir_all(path.parent().expect("parent")).expect("agent dir");
    fs::write(&path, "likes tea\n\nprefers short answers\n").expect("legacy");
    let agent = agent_id(&nova.id);

    let snapshot = load_memory_snapshot(&store, &agent, &MemoryContext::Direct, SystemTime::now())
        .expect("snapshot");
    assert_eq!(snapshot.render(), "likes tea\nprefers short answers");
    assert_eq!(snapshot.revision.get(), 1);

    fs::write(&path, "edited by hand").expect("rewrite");
    let again = load_memory_snapshot(&store, &agent, &MemoryContext::Direct, SystemTime::now())
        .expect("snapshot");
    assert_eq!(
        again.render(),
        "likes tea\nprefers short answers",
        "no re-import"
    );
}

#[test]
fn legacy_file_left_by_a_deleted_agent_is_not_imported() {
    let dir = data_dir("stale");
    let store = Mutex::new(open_store(&dir.path));
    let nova = store
        .lock()
        .expect("lock")
        .create_agent("Nova")
        .expect("nova");
    let path = agent_memory_file_path(&nova.id);
    fs::create_dir_all(path.parent().expect("parent")).expect("agent dir");
    fs::write(&path, "memory of a previous agent").expect("legacy");
    set_mtime(&path, UNIX_EPOCH + Duration::from_secs(1_000));

    let snapshot = load_memory_snapshot(
        &store,
        &agent_id(&nova.id),
        &MemoryContext::Direct,
        SystemTime::now(),
    )
    .expect("snapshot");
    assert_eq!(snapshot.render(), "");
}

#[test]
fn dream_changes_export_every_scope_and_render_the_group_view() {
    let dir = data_dir("export");
    let store = Mutex::new(open_store(&dir.path));
    let (nova, orion) = {
        let guard = store.lock().expect("lock");
        (
            guard.create_agent("Nova").expect("nova"),
            guard.create_agent("Orion").expect("orion"),
        )
    };
    let (group, _) = store
        .lock()
        .expect("lock")
        .create_group_thread(&[nova.id.clone(), orion.id.clone()])
        .expect("group");
    let agent = agent_id(&nova.id);
    let now = SystemTime::now();
    let seen = load_memory_snapshot(&store, &agent, &MemoryContext::Direct, now).expect("seen");
    apply_dream_changes(
        &store,
        &agent,
        seen.revision,
        &[
            add(MemoryScope::Global, "a", FactSource::DreamThread),
            add(MemoryScope::Global, "c", FactSource::DreamThread),
            add(group_scope(&group.id), "private", FactSource::DreamPeer),
        ],
        &[],
        now,
    )
    .expect("dream");

    let exported = fs::read_to_string(agent_memory_file_path(&nova.id)).expect("export");
    assert_eq!(
        exported,
        format!("a\nc\n\nIn group {} (private to you):\nprivate", group.id)
    );
    let in_group = MemoryContext::Group(ThreadId::parse(&group.id).expect("group id"));
    let view = load_memory_snapshot(&store, &agent, &in_group, now).expect("view");
    assert_eq!(
        view.render(),
        format!("a\nc\n{MEMORY_GROUP_SECTION_HEADER}\nprivate")
    );
}

#[test]
fn pins_are_stored_and_updates_can_change_them() {
    let dir = data_dir("pins");
    let store = open_store(&dir.path);
    let nova = store.create_agent("Nova").expect("nova");
    let agent = agent_id(&nova.id);
    let pinned_add = FactChange::Add {
        scope: MemoryScope::Global,
        text: text("call me Nico"),
        source: FactSource::DreamThread,
        source_ref: None,
        pinned: true,
    };
    store
        .apply_memory_changes(&agent, None, &[pinned_add], &[], NOW)
        .expect("add");
    let fact = store
        .list_all_memory_facts(&agent)
        .expect("facts")
        .remove(0);
    assert!(fact.pinned);

    let unpin = FactChange::Update {
        id: fact.id,
        text: text("call me Nico"),
        source: FactSource::DreamThread,
        source_ref: None,
        pinned: Some(false),
    };
    let applied = store
        .apply_memory_changes(&agent, None, &[unpin], &[], NOW)
        .expect("unpin");
    assert_eq!(applied.updated, 1, "a pin change alone is an update");
    assert!(!store.list_all_memory_facts(&agent).expect("facts")[0].pinned);
}

#[test]
fn legacy_memory_write_facts_become_pinned_on_upgrade() {
    let dir = data_dir("pin-upgrade");
    let path = dir.path.join("store.sqlite");
    {
        let store = open_store(&dir.path);
        let nova = store.create_agent("Nova").expect("nova");
        store
            .apply_memory_changes(
                &agent_id(&nova.id),
                None,
                &[
                    add(MemoryScope::Global, "asked", FactSource::MemoryWrite),
                    add(MemoryScope::Global, "inferred", FactSource::DreamThread),
                ],
                &[],
                NOW,
            )
            .expect("seed");
    }
    // Simulate a database from before the `pinned` column and versioned migration journal.
    let conn = rusqlite::Connection::open(&path).expect("raw");
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE fact_old AS SELECT id, agent_id, scope_kind, scope_thread_id, text,
             source_kind, source_ref, ord, created_at, updated_at FROM agent_memory_fact;
         DROP TABLE agent_memory_fact;
          ALTER TABLE fact_old RENAME TO agent_memory_fact;
          DROP TABLE schema_migrations;
          PRAGMA user_version = 0;",
    )
    .expect("downgrade");
    drop(conn);

    let store = SqliteStore::open(&path).expect("reopen");
    store.migrate().expect("upgrade");
    let agent = agent_id(&store.list_agents().expect("agents")[0].id);
    let pins: Vec<(String, bool)> = store
        .list_all_memory_facts(&agent)
        .expect("facts")
        .into_iter()
        .map(|f| (f.text.as_str().to_string(), f.pinned))
        .collect();
    assert_eq!(
        pins,
        vec![("asked".to_string(), true), ("inferred".to_string(), false)]
    );
}
