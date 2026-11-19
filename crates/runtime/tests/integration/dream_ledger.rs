//! Dream over raw conversations: transcripts after each cursor become facts in the ledger, with
//! scoped passes, per-op validation, pins, compare-and-set and budgets. Planners are injected
//! closures (hermetic: no network). Bodies are short markers.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use krewos_runtime::ids::{AgentId, ThreadId};
use krewos_runtime::memory_ledger::{
    DreamLane, FactChange, FactSource, FactText, MemoryContext, MemoryScope, apply_dream_changes,
    load_memory_snapshot,
};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    DREAM_MESSAGE_MAX_CHARS, DREAM_PASS_MAX_CHARS, DreamError, DreamPassKind, DreamPrompt,
    DreamReply, DreamRunOutcome, STUB_DREAM_MEMORY_PREFIX, list_unread_sources,
    run_dream_for_agent_with, scoped_data_dir_env_for_test, stub_dream_reply,
};
use serde_json::json;

struct Fixture {
    dir: PathBuf,
    store: Mutex<SqliteStore>,
    agent: AgentId,
    peer: AgentId,
    group: ThreadId,
    dm: ThreadId,
    _guard: krewos_runtime::ScopedDataDirEnv,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn fixture(label: &str) -> Fixture {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-dream-ledger-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    let guard = scoped_data_dir_env_for_test(&dir);
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Dreamer").expect("agent");
    let peer = store.create_agent("Peer").expect("peer");
    let dm = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("dm");
    let (group, _) = store
        .create_group_thread(&[agent.id.clone(), peer.id.clone()])
        .expect("group");
    Fixture {
        dir,
        store: Mutex::new(store),
        agent: AgentId::parse(&agent.id).expect("agent id"),
        peer: AgentId::parse(&peer.id).expect("peer id"),
        group: ThreadId::parse(&group.id).expect("group id"),
        dm: ThreadId::parse(&dm.id).expect("dm id"),
        _guard: guard,
    }
}

impl Fixture {
    fn dm_turn(&self, user: &str, assistant: &str) {
        self.store
            .lock()
            .expect("lock")
            .append_turn_messages_for_agent(self.agent.as_str(), self.dm.as_str(), user, assistant)
            .expect("dm turn");
    }

    fn canal(&self, user: &str, peer_reply: &str) {
        let store = self.store.lock().expect("lock");
        store
            .append_user_message(self.group.as_str(), user)
            .expect("canal user");
        store
            .append_group_assistant_message(self.group.as_str(), self.peer.as_str(), peer_reply)
            .expect("canal peer");
    }

    fn peer_pm(&self, body: &str) {
        self.store
            .lock()
            .expect("lock")
            .insert_agent_peer_message(
                self.group.as_str(),
                self.peer.as_str(),
                self.agent.as_str(),
                body,
                false,
            )
            .expect("peer pm");
    }

    fn texts(&self, context: &MemoryContext) -> Vec<String> {
        self.store
            .lock()
            .expect("lock")
            .list_memory_facts(&self.agent, context)
            .expect("facts")
            .into_iter()
            .map(|fact| fact.text.as_str().to_string())
            .collect()
    }

    fn global(&self) -> Vec<String> {
        self.texts(&MemoryContext::Direct)
    }

    fn in_group(&self) -> Vec<String> {
        self.texts(&MemoryContext::Group(self.group.clone()))
    }

    fn unread_lines(&self) -> usize {
        list_unread_sources(&self.store.lock().expect("lock"), &self.agent)
            .expect("sources")
            .iter()
            .map(|source| source.lines.len())
            .sum()
    }

    fn dream(
        &self,
        planner: impl FnMut(&DreamPrompt) -> Result<DreamReply, DreamError>,
    ) -> DreamRunOutcome {
        run_dream_for_agent_with(&self.store, &self.agent, SystemTime::now(), planner, || {})
    }
}

fn ops(value: serde_json::Value) -> Result<DreamReply, DreamError> {
    Ok(DreamReply {
        tool_arguments: Some(value.to_string()),
        text: String::new(),
    })
}

fn stub(prompt: &DreamPrompt) -> Result<DreamReply, DreamError> {
    Ok(stub_dream_reply(prompt))
}

fn stub_fact(line: &str) -> String {
    format!("{STUB_DREAM_MEMORY_PREFIX}{line}")
}

#[test]
fn nothing_new_means_no_call_and_no_announcement() {
    let fx = fixture("clean");
    let mut called = false;
    let mut started = false;
    let outcome = run_dream_for_agent_with(
        &fx.store,
        &fx.agent,
        SystemTime::now(),
        |_| {
            called = true;
            ops(json!({ "ops": [] }))
        },
        || started = true,
    );
    assert_eq!(outcome, DreamRunOutcome::NothingToDo);
    assert!(!called && !started);
}

#[test]
fn a_short_dm_is_remembered_without_any_compaction() {
    let fx = fixture("short-dm");
    fx.dm_turn("Please remember I like tea", "Noted!");
    let DreamRunOutcome::Applied(report) = fx.dream(stub) else {
        panic!("expected applied");
    };
    assert_eq!((report.passes_applied, report.lines), (1, 2));
    assert_eq!(
        fx.global(),
        vec![
            stub_fact("User: Please remember I like tea"),
            stub_fact("You: Noted!"),
        ]
    );
    let facts = fx
        .store
        .lock()
        .expect("lock")
        .list_all_memory_facts(&fx.agent)
        .expect("facts");
    assert!(facts[0].pinned, "explicit remember request is pinned");
    assert!(!facts[1].pinned);
    assert_eq!(fx.unread_lines(), 0, "cursor moved past both rows");
    assert!(
        matches!(fx.dream(stub), DreamRunOutcome::NothingToDo),
        "rows are never read twice"
    );
}

#[test]
fn canal_lines_name_the_speakers_and_feed_global_memory() {
    let fx = fixture("canal");
    fx.canal("hello crew", "Peer here, I own the release");
    let mut transcript = String::new();
    let outcome = fx.dream(|prompt| {
        transcript = prompt.sources[0].1.clone();
        ops(json!({ "ops": [
            { "op": "add", "text": "Peer owns the release", "source": "s1" }
        ]}))
    });
    assert!(
        matches!(outcome, DreamRunOutcome::Applied(_)),
        "{outcome:?}"
    );
    assert_eq!(
        transcript,
        "User: hello crew\nPeer: Peer here, I own the release"
    );
    assert_eq!(fx.global(), vec!["Peer owns the release"]);
}

#[test]
fn private_peer_messages_stay_in_their_group() {
    let fx = fixture("peer");
    fx.peer_pm("between us: the launch slips");
    let outcome = fx.dream(stub);
    assert!(
        matches!(outcome, DreamRunOutcome::Applied(_)),
        "{outcome:?}"
    );
    assert!(fx.global().is_empty(), "peer facts never reach Global");
    assert_eq!(
        fx.in_group(),
        vec![stub_fact(
            "Peer (private to you): between us: the launch slips"
        )]
    );
    let sender = fx
        .store
        .lock()
        .expect("lock")
        .list_all_memory_facts(&fx.peer)
        .expect("peer facts");
    assert!(sender.is_empty(), "the sender's memory is untouched");
}

#[test]
fn group_pass_sees_global_facts_read_only() {
    let fx = fixture("read-only");
    fx.dm_turn("I live in Paris", "ok");
    fx.dream(|_| {
        ops(json!({ "ops": [{ "op": "add", "text": "lives in Paris", "source": "s1" }] }))
    });
    fx.peer_pm("peer secret plan");
    let mut prompts = Vec::new();
    let outcome = fx.dream(|prompt| {
        prompts.push(prompt.messages[1].content.clone());
        ops(json!({ "ops": [
            { "op": "delete", "fact": "r1" },
            { "op": "update", "fact": "r1", "text": "hijacked" },
            { "op": "add", "text": "group-fact", "source": "s1" }
        ]}))
    });
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!(report.ops_dropped, 2);
    assert_eq!(fx.global(), vec!["lives in Paris"]);
    assert_eq!(fx.in_group(), vec!["lives in Paris", "group-fact"]);
    assert!(prompts[0].contains("r1: lives in Paris"));
}

#[test]
fn update_and_delete_use_writable_aliases_and_forget_can_unpin() {
    let fx = fixture("update");
    fx.dm_turn("remember: I live in Paris", "ok");
    fx.dream(|_| {
        ops(json!({ "ops": [
            { "op": "add", "text": "likes tea", "source": "s1" },
            { "op": "add", "text": "lives in Paris", "source": "s1", "pinned": true }
        ]}))
    });
    fx.dm_turn("I moved to Lyon, forget the tea thing", "ok");
    let mut prompt_body = String::new();
    let outcome = fx.dream(|prompt| {
        prompt_body = prompt.messages[1].content.clone();
        ops(json!({ "ops": [
            { "op": "update", "fact": "f2", "text": "lives in Lyon", "source": "s1" },
            { "op": "delete", "fact": "f1" }
        ]}))
    });
    assert!(
        matches!(outcome, DreamRunOutcome::Applied(_)),
        "{outcome:?}"
    );
    assert!(
        prompt_body.contains("f2 [pinned]: lives in Paris"),
        "{prompt_body}"
    );
    assert_eq!(fx.global(), vec!["lives in Lyon"]);
    let fact = fx
        .store
        .lock()
        .expect("lock")
        .list_all_memory_facts(&fx.agent)
        .expect("facts")
        .remove(0);
    assert!(fact.pinned, "an update without `pinned` keeps the pin");
}

#[test]
fn invalid_ops_change_nothing_and_keep_the_cursor() {
    let fx = fixture("invalid");
    fx.dm_turn("I like tea", "ok");
    let outcome = fx.dream(|_| {
        Ok(DreamReply {
            tool_arguments: None,
            text: "Sure! Here is the updated memory: ...".into(),
        })
    });
    match outcome {
        DreamRunOutcome::Failed { error, .. } => assert_eq!(error.code(), "invalid_ops"),
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(fx.global().is_empty());
    assert_eq!(fx.unread_lines(), 2);
}

#[test]
fn bad_ops_are_dropped_one_by_one() {
    let fx = fixture("drops");
    fx.dm_turn("facts", "ok");
    let secret = format!("key {}{}", "ghp_", "x".repeat(30));
    let outcome = fx.dream(|_| {
        ops(json!({ "ops": [
            { "op": "add", "text": secret },
            { "op": "add", "text": "z".repeat(401) },
            { "op": "add", "text": "good fact" }
        ]}))
    });
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!((report.ops_applied, report.ops_dropped), (1, 2));
    assert_eq!(fx.global(), vec!["good fact"]);
}

#[test]
fn a_concurrent_memory_change_aborts_the_pass_and_the_rows_are_read_again() {
    let fx = fixture("cas");
    fx.dm_turn("dream fact", "ok");
    let outcome = fx.dream(|prompt| {
        let seen = load_memory_snapshot(
            &fx.store,
            &fx.agent,
            &MemoryContext::Direct,
            SystemTime::now(),
        )
        .expect("seen");
        apply_dream_changes(
            &fx.store,
            &fx.agent,
            seen.revision,
            &[FactChange::Add {
                scope: MemoryScope::Global,
                text: FactText::parse("written meanwhile").expect("text"),
                source: FactSource::DreamThread,
                source_ref: None,
                pinned: false,
            }],
            &[],
            SystemTime::now(),
        )
        .expect("concurrent change");
        Ok(stub_dream_reply(prompt))
    });
    match outcome {
        DreamRunOutcome::Failed { error, .. } => assert_eq!(error, DreamError::Conflict),
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(fx.global(), vec!["written meanwhile"]);
    assert_eq!(fx.unread_lines(), 2, "cursor did not move");

    assert!(matches!(fx.dream(stub), DreamRunOutcome::Applied(_)));
    assert_eq!(fx.global().len(), 3);
}

#[test]
fn planner_runs_without_the_store_lock() {
    let fx = fixture("lock");
    fx.dm_turn("fact", "ok");
    let mut lock_was_free = false;
    fx.dream(|prompt| {
        lock_was_free = fx.store.try_lock().is_ok();
        Ok(stub_dream_reply(prompt))
    });
    assert!(lock_was_free);
}

#[test]
fn the_pass_budget_cuts_a_thread_and_the_next_run_resumes_there() {
    let fx = fixture("budget");
    let long = "b".repeat(DREAM_MESSAGE_MAX_CHARS);
    let turns = DREAM_PASS_MAX_CHARS / DREAM_MESSAGE_MAX_CHARS;
    for _ in 0..turns {
        fx.dm_turn(&long, &long);
    }
    let total = 2 * turns;
    let mut first_lines = 0;
    let first = fx.dream(|prompt| {
        first_lines = prompt.sources[0].1.lines().count();
        ops(json!({ "ops": [] }))
    });
    let DreamRunOutcome::Applied(report) = first else {
        panic!("expected applied, got {first:?}");
    };
    assert!(report.deferred_lines > 0, "budget defers the tail");
    assert_eq!(report.lines + report.deferred_lines, total);
    assert_eq!(fx.unread_lines(), report.deferred_lines);

    let mut seen = first_lines;
    let mut runs = 1;
    while fx.unread_lines() > 0 {
        fx.dream(|prompt| {
            seen += prompt.sources[0].1.lines().count();
            ops(json!({ "ops": [] }))
        });
        runs += 1;
        assert!(runs <= total, "every run makes progress");
    }
    assert!(runs > 1);
    assert_eq!(seen, total, "nothing skipped, nothing re-read");
}

#[test]
fn upgrading_an_existing_database_does_not_replay_old_history() {
    let fx = fixture("upgrade");
    fx.dm_turn("old history", "old reply");
    // Simulate a database created before message cursors and the migration journal existed.
    fx.store
        .lock()
        .expect("lock")
        .migrate()
        .expect("migrate is idempotent");
    let path = fx.dir.join("store.sqlite");
    let conn = rusqlite::Connection::open(&path).expect("raw");
    conn.execute_batch("DROP TABLE agent_dream_message_cursor; DROP TABLE schema_migrations; PRAGMA user_version = 0;")
        .expect("drop cursors");
    drop(conn);
    let upgraded = SqliteStore::open(&path).expect("reopen");
    upgraded
        .migrate()
        .expect("upgrade seeds cursors at the current end");
    let cursor = upgraded
        .dream_message_cursor(&fx.agent, &fx.dm, DreamLane::Thread)
        .expect("cursor");
    assert!(cursor > 0, "seeded at the existing rows");
    assert!(
        list_unread_sources(&upgraded, &fx.agent)
            .expect("sources")
            .is_empty()
    );
}

/// Jordan-style setup: a private peer PM became a Group-scoped fact, then the circle's canal
/// corrects it (MEMORY_BRAID G5).
fn with_group_captain_fact(label: &str) -> Fixture {
    let fx = fixture(label);
    fx.peer_pm("you are the release captain");
    let outcome = fx.dream(|_| {
        ops(json!({ "ops": [
            { "op": "add", "text": "captain is Dreamer", "source": "s1" }
        ]}))
    });
    assert!(
        matches!(outcome, DreamRunOutcome::Applied(_)),
        "{outcome:?}"
    );
    assert_eq!(fx.in_group(), vec!["captain is Dreamer"]);
    assert!(fx.global().is_empty());
    fx.canal("correction: Peer is captain now", "noted");
    fx
}

#[test]
fn a_canal_correction_updates_the_circle_private_fact() {
    let fx = with_group_captain_fact("correction-update");
    let mut kinds = Vec::new();
    let mut correction_prompt = String::new();
    let outcome = fx.dream(|prompt| {
        kinds.push(prompt.kind);
        match prompt.kind {
            DreamPassKind::CorrectionOnly => {
                correction_prompt = prompt.messages[0].content.clone();
                ops(json!({ "ops": [
                    { "op": "update", "fact": "f1", "text": "captain is Peer", "source": "s1" }
                ]}))
            }
            DreamPassKind::Distill => ops(json!({ "ops": [] })),
        }
    });
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!(
        kinds,
        vec![DreamPassKind::CorrectionOnly, DreamPassKind::Distill]
    );
    assert!(
        correction_prompt.contains("never add"),
        "{correction_prompt}"
    );
    assert_eq!(report.ops_applied, 1);
    assert_eq!(fx.in_group(), vec!["captain is Peer"]);
    assert!(fx.global().is_empty(), "the correction stays Group-scoped");
    let facts = fx
        .store
        .lock()
        .expect("lock")
        .list_all_memory_facts(&fx.agent)
        .expect("facts");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].scope, MemoryScope::Group(fx.group.clone()));
    assert_eq!(facts[0].source, FactSource::DreamThread);
    assert_eq!(fx.unread_lines(), 0, "the canal cursor moved once");
    assert!(matches!(fx.dream(stub), DreamRunOutcome::NothingToDo));
}

#[test]
fn a_canal_correction_can_delete_the_circle_private_fact() {
    let fx = with_group_captain_fact("correction-delete");
    let outcome = fx.dream(|prompt| match prompt.kind {
        DreamPassKind::CorrectionOnly => ops(json!({ "ops": [{ "op": "delete", "fact": "f1" }] })),
        DreamPassKind::Distill => ops(json!({ "ops": [] })),
    });
    assert!(
        matches!(outcome, DreamRunOutcome::Applied(_)),
        "{outcome:?}"
    );
    assert!(fx.in_group().is_empty());
}

#[test]
fn a_correction_pass_drops_adds_and_cannot_touch_global_facts() {
    let fx = with_group_captain_fact("correction-no-add");
    let mut correction_body = String::new();
    let outcome = fx.dream(|prompt| match prompt.kind {
        DreamPassKind::CorrectionOnly => {
            correction_body = prompt.messages[1].content.clone();
            ops(json!({ "ops": [
                { "op": "add", "text": "leaked into memory", "source": "s1" }
            ]}))
        }
        DreamPassKind::Distill => ops(json!({ "ops": [] })),
    });
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!(report.ops_dropped, 1);
    assert_eq!(report.ops_applied, 0);
    assert_eq!(fx.in_group(), vec!["captain is Dreamer"]);
    assert!(fx.global().is_empty());
    assert!(
        correction_body.contains("f1: captain is Dreamer"),
        "{correction_body}"
    );
}

#[test]
fn a_failed_correction_pass_keeps_every_cursor() {
    let fx = with_group_captain_fact("correction-fail");
    let outcome = fx.dream(|prompt| match prompt.kind {
        DreamPassKind::CorrectionOnly => Err(DreamError::Upstream("boom".into())),
        DreamPassKind::Distill => ops(json!({ "ops": [] })),
    });
    assert!(
        matches!(outcome, DreamRunOutcome::Failed { .. }),
        "{outcome:?}"
    );
    assert_eq!(fx.unread_lines(), 2, "the canal rows are read again");
    assert_eq!(fx.in_group(), vec!["captain is Dreamer"]);
}

#[test]
fn the_stub_planner_proposes_no_correction() {
    let fx = with_group_captain_fact("correction-stub");
    let outcome = fx.dream(stub);
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!(report.passes_applied, 2);
    assert_eq!(report.ops_dropped, 0);
    assert_eq!(
        fx.in_group().first().map(String::as_str),
        Some("captain is Dreamer")
    );
}

#[test]
fn canal_lines_without_circle_facts_make_a_single_call() {
    let fx = fixture("no-correction");
    fx.canal("hello", "hi");
    let mut calls = 0;
    fx.dream(|_| {
        calls += 1;
        ops(json!({ "ops": [] }))
    });
    assert_eq!(calls, 1);
}
