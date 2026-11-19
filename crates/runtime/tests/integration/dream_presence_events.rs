//! Dream worker presence: a dirty agent dreams on the wire (Dreaming → Idle); a clean one is silent.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use krewos_events::{AGENT_DETAIL_DREAMING, AgentState, RuntimeEvent};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, dream_worker_drain_once_blocking,
    enqueue_dream_for_agent, scoped_data_dir_env_for_test,
};

const TEST_BYOK_SECRET: &str = "krewos-dream-presence-byok-not-real";

fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-dream-presence-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    dir
}

/// Runs one drained dream pass for `agent` and returns every bus event it published.
async fn dream_events(label: &str, dirty: bool) -> (String, Vec<RuntimeEvent>) {
    let dir = temp_dir(label);
    let guard = scoped_data_dir_env_for_test(&dir);

    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Dreamer").expect("agent");
    if dirty {
        let thread = store.create_thread(&agent.id).expect("thread");
        store
            .append_turn_messages_for_agent(&agent.id, &thread.id, "remember-v1", "ok")
            .expect("dm turn");
    }
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store);

    let mut sub = Box::pin(state.event_bus().subscribe());
    enqueue_dream_for_agent(&state, &agent.id);
    dream_worker_drain_once_blocking(&state);
    let _ = fs::remove_dir_all(&dir);
    // Events are already buffered on the broadcast channel; release the env guard before awaiting.
    drop(guard);

    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), sub.as_mut().next()).await
    {
        events.push(event);
    }
    (agent.id, events)
}

fn states(events: &[RuntimeEvent]) -> Vec<(Option<String>, AgentState, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            RuntimeEvent::AgentStatus(status) => {
                Some((status.agent_id.clone(), status.state, status.detail.clone()))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn dirty_agent_dreams_then_returns_idle() {
    let (agent_id, events) = dream_events("dirty", true).await;
    let observed = states(&events);
    assert_eq!(
        observed,
        vec![
            (
                Some(agent_id.clone()),
                AgentState::Dreaming,
                AGENT_DETAIL_DREAMING.to_string()
            ),
            (
                Some(agent_id.clone()),
                AgentState::Idle,
                AGENT_DETAIL_DREAMING.to_string()
            ),
        ],
        "events: {events:?}"
    );
    for event in &events {
        assert_eq!(event.agent_scope(), Some((agent_id.as_str(), None)));
    }
}

#[tokio::test]
async fn clean_agent_never_dreams_on_the_wire() {
    let (_agent_id, events) = dream_events("clean", false).await;
    assert!(
        events.is_empty(),
        "no dirty cursor, no presence: {events:?}"
    );
}
