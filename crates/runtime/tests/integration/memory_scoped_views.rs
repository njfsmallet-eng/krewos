//! Turns read memory from the ledger: a group turn sees Global facts plus that group's private
//! facts; a 1:1 turn sees Global facts only. Fact bodies are short markers (CI hygiene).

use std::fs;
use std::path::PathBuf;

use axum::http::StatusCode;
use krewos_runtime::ids::{AgentId, ThreadId};
use krewos_runtime::memory_ledger::{FactChange, FactSource, FactText, MemoryScope};
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    AGENT_MEMORY_SYSTEM_PREFIX, RuntimeApiState, RuntimeEventBus,
    agent_loop::ByokCredentials,
    group_turn_post_helpers::{post_group_turn_and_flush, post_turn_json},
    store_api_test_router,
};
use serde_json::json;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-scoped-memory-byok-not-real";
const NOW: &str = "2000000000.000000000Z";

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-memory-views-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn add(scope: MemoryScope, raw: &str) -> FactChange {
    FactChange::Add {
        scope,
        text: FactText::parse(raw).expect("text"),
        source: FactSource::DreamPeer,
        source_ref: None,
        pinned: false,
    }
}

struct Fixture {
    app: axum::Router,
    state: RuntimeApiState,
    alpha: String,
    g1: String,
}

fn fixture(dir: &std::path::Path, replies: Vec<String>) -> Fixture {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let alpha = store.create_agent("Alpha").expect("alpha").id;
    let beta = store.create_agent("Beta").expect("beta").id;
    let (g1, _) = store
        .create_group_thread(&[alpha.clone(), beta.clone()])
        .expect("g1");
    let (g2, _) = store
        .create_group_thread(&[alpha.clone(), beta.clone()])
        .expect("g2");
    let group = |id: &str| MemoryScope::Group(ThreadId::parse(id).expect("thread"));
    store
        .apply_memory_changes(
            &AgentId::parse(&alpha).expect("alpha id"),
            None,
            &[
                add(MemoryScope::Global, "alpha-global-marker"),
                add(group(&g1.id), "alpha-g1-marker"),
                add(group(&g2.id), "alpha-g2-marker"),
            ],
            &[],
            NOW,
        )
        .expect("seed facts");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies)
    .with_ingress_stub_prompt_capture();
    Fixture {
        app: store_api_test_router(state.clone()),
        state,
        alpha,
        g1: g1.id,
    }
}

/// Sync tests own the data-dir guard; async work runs on a local runtime.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().expect("runtime")
}

fn memory_messages(state: &RuntimeApiState) -> Vec<String> {
    let prompts: Vec<Vec<ChatCompletionMessage>> = state
        .ingress_stub_sequential_provider()
        .expect("stub provider")
        .captured_prompts();
    prompts
        .iter()
        .flatten()
        .filter(|m| m.role == "system" && m.content.starts_with(AGENT_MEMORY_SYSTEM_PREFIX))
        .map(|m| m.content.clone())
        .collect()
}

#[test]
fn group_turn_sees_global_and_own_group_facts_only() {
    let dir = temp_dir("group");
    let guard = krewos_runtime::scoped_data_dir_env_for_test(&dir);
    let fx = fixture(&dir, vec![String::new(), String::new()]);
    let (status, _) = runtime().block_on(post_group_turn_and_flush(
        &fx.app,
        &fx.state,
        json!({ "message": "hello crew", "thread_id": fx.g1 }),
    ));
    assert_eq!(status, StatusCode::ACCEPTED);
    let memories = memory_messages(&fx.state);
    drop(guard);
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(memories.len(), 1, "only Alpha has memory: {memories:?}");
    let memory = &memories[0];
    assert!(memory.contains("alpha-global-marker"));
    assert!(memory.contains("alpha-g1-marker"));
    assert!(
        !memory.contains("alpha-g2-marker"),
        "other group's facts never leak"
    );
}

#[test]
fn direct_turn_sees_global_facts_only() {
    let dir = temp_dir("direct");
    let guard = krewos_runtime::scoped_data_dir_env_for_test(&dir);
    let fx = fixture(&dir, vec!["ok".into()]);
    let (status, _) = runtime().block_on(post_turn_json(
        &fx.app,
        json!({ "message": "hello alpha", "agent_id": fx.alpha }),
    ));
    assert_eq!(status, StatusCode::OK);
    let memories = memory_messages(&fx.state);
    drop(guard);
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(memories.len(), 1, "{memories:?}");
    assert!(memories[0].contains("alpha-global-marker"));
    assert!(!memories[0].contains("alpha-g1-marker"));
    assert!(!memories[0].contains("alpha-g2-marker"));
}
