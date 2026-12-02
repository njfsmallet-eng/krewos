//! Automatic memory: every DM turn enqueues a durable dream that turns the new raw messages into
//! facts (no agent tool, no compaction needed). Fail-soft and per-op validation on the way.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use krewos_runtime::ids::AgentId;
use krewos_runtime::memory_ledger::MemoryContext;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, DreamRunOutcome, OneTurnLlmBackend, OpenAiCompatConfig, OpenAiCompatProvider,
    RuntimeApiState, RuntimeEventBus, STUB_DREAM_MEMORY_PREFIX, StubByokProvider,
    dream_worker_drain_once_blocking, group_turn_post_helpers::post_turn_json, llm_dream_planner,
    load_agent_memory, run_dream_for_agent_with, store_api_test_router, write_agent_memory,
};
use serde_json::json;

const TEST_BYOK_SECRET: &str = "krewos-slice4-byok-not-real";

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
    let path = crate::test_temp_dir().join(format!("krewos-slice4-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("dir");
    let guard = krewos_runtime::scoped_data_dir_env_for_test(&path);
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

fn global_texts(store: &std::sync::Mutex<SqliteStore>, agent: &AgentId) -> Vec<String> {
    store
        .lock()
        .expect("lock")
        .list_memory_facts(agent, &MemoryContext::Direct)
        .expect("facts")
        .into_iter()
        .map(|fact| fact.text.as_str().to_string())
        .collect()
}

#[test]
fn a_dm_turn_enqueues_a_dream_that_remembers_it() {
    let dir = data_dir("turn");
    let store = open_store(&dir.path);
    let agent_id = store.create_agent("Dreamer").expect("agent").id;
    write_agent_memory(&agent_id, "existing-fact").expect("legacy memory file");
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store)
    .with_ingress_stub_sequential_replies(vec!["Noted!".into()]);
    let app = store_api_test_router(state.clone());

    let (status, _) = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(post_turn_json(
            &app,
            json!({ "agent_id": agent_id, "message": "remember that I like tea" }),
        ));
    assert_eq!(status, StatusCode::OK);
    let agent = AgentId::parse(&agent_id).expect("id");
    let job = state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .get_dream_job(&agent)
        .expect("job");
    assert!(job.is_some(), "the turn enqueued a durable dream job");

    dream_worker_drain_once_blocking(&state);
    let store = Arc::clone(state.sqlite_store().expect("store"));
    let texts = global_texts(&store, &agent);
    assert_eq!(
        texts[0], "existing-fact",
        "the legacy file is imported first"
    );
    assert!(texts.contains(&format!(
        "{STUB_DREAM_MEMORY_PREFIX}User: remember that I like tea"
    )));
    let exported = load_agent_memory(&agent_id);
    assert!(
        exported.contains("remember that I like tea"),
        "export follows"
    );
}

#[test]
fn dream_fail_soft_leaves_memory_and_cursor_untouched_when_llm_fails() {
    let dir = data_dir("fail");
    let store = open_store(&dir.path);
    let agent_id = store.create_agent("Fail").expect("agent").id;
    let dm = store
        .find_or_create_agent_owned_thread(&agent_id)
        .expect("dm");
    store
        .append_turn_messages_for_agent(&agent_id, &dm.id, "new facts", "ok")
        .expect("turn");
    let store = std::sync::Mutex::new(store);
    let agent = AgentId::parse(&agent_id).expect("id");
    let byok = ByokCredentials::new("llm", TEST_BYOK_SECRET);
    let llm = OneTurnLlmBackend::OpenAiCompatible(OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("http://127.0.0.1:1", "bad").with_max_retries(0),
    ));
    let outcome = run_dream_for_agent_with(
        &store,
        &agent,
        std::time::SystemTime::now(),
        llm_dream_planner(&llm, &byok),
        || {},
    );
    match outcome {
        DreamRunOutcome::Failed { error, .. } => assert_eq!(error.code(), "upstream"),
        other => panic!("expected an upstream failure, got {other:?}"),
    }
    assert!(global_texts(&store, &agent).is_empty());
    let unread =
        krewos_runtime::list_unread_sources(&store.lock().expect("lock"), &agent).expect("sources");
    assert_eq!(unread.len(), 1, "rows stay unread for a retry");
}

#[test]
fn dream_drops_over_long_and_secret_facts_one_by_one() {
    let dir = data_dir("validate");
    let store = open_store(&dir.path);
    let agent_id = store.create_agent("Validate").expect("agent").id;
    let dm = store
        .find_or_create_agent_owned_thread(&agent_id)
        .expect("dm");
    let long = "x".repeat(krewos_runtime::DREAM_FACT_MAX_CHARS + 1);
    let secret = format!("Bearer {}", "z".repeat(20));
    store
        .append_turn_messages_for_agent(&agent_id, &dm.id, &long, &secret)
        .expect("turn 1");
    store
        .append_turn_messages_for_agent(&agent_id, &dm.id, "short durable fact", "ok")
        .expect("turn 2");
    let store = std::sync::Mutex::new(store);
    let agent = AgentId::parse(&agent_id).expect("id");
    let llm = OneTurnLlmBackend::Stub(StubByokProvider::with_reply("x"));
    let byok = ByokCredentials::new("llm", TEST_BYOK_SECRET);
    let outcome = run_dream_for_agent_with(
        &store,
        &agent,
        std::time::SystemTime::now(),
        llm_dream_planner(&llm, &byok),
        || {},
    );
    let DreamRunOutcome::Applied(report) = outcome else {
        panic!("expected applied, got {outcome:?}");
    };
    assert_eq!((report.ops_applied, report.ops_dropped), (2, 2));
    assert_eq!(
        global_texts(&store, &agent),
        vec![
            format!("{STUB_DREAM_MEMORY_PREFIX}User: short durable fact"),
            format!("{STUB_DREAM_MEMORY_PREFIX}You: ok"),
        ]
    );
}
