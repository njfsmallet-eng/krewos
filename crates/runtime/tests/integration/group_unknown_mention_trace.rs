//! Group canal: unknown @mention with server BYOK must not trace as missing_byok.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use krewos_runtime::group_turn_post_helpers::post_group_turn_and_flush;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::json;

const TEST_BYOK: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_MODEL: &str = "krewos-fixture-llm-model";

fn install_log_capture() -> (Arc<Mutex<Vec<u8>>>, crate::trace_capture::TraceCaptureGuard) {
    let guard = crate::trace_capture::subscribe();
    (guard.buf(), guard)
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-unknown-mention-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn group_app_with_byok(path: &PathBuf) -> (Router, RuntimeApiState, String) {
    let store = SqliteStore::open(path).expect("open");
    store.migrate().expect("migrate");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
        "http://127.0.0.1:9",
        TEST_MODEL,
        store,
    );
    (store_api_test_router(state.clone()), state, thread.id)
}

fn user_turn_status(store: &SqliteStore, thread_id: &str) -> Option<String> {
    store
        .list_messages_for_thread(thread_id)
        .expect("messages")
        .into_iter()
        .find(|m| m.role == MessageRole::User)
        .and_then(|m| m.turn_status)
}

#[tokio::test]
async fn unknown_group_mention_traces_no_group_wake_not_missing_byok() {
    let (log_buf, _guard) = install_log_capture();
    let path = temp_db_path("trace");
    let (app, state, thread_id) = group_app_with_byok(&path);

    let (_status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "thread_id": thread_id,
            "message": "@NotAMember hello"
        }),
    )
    .await;

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        store
            .list_messages_for_thread(&thread_id)
            .expect("messages")
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .count(),
        0
    );
    assert!(
        user_turn_status(&store, &thread_id).is_none(),
        "unknown mention must not mark the user row failed"
    );

    let bytes = log_buf.lock().expect("log lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("turn.end"),
        "expected turn.end in logs, got:\n{text}"
    );
    assert!(
        text.contains("http_outcome=\"completed\""),
        "expected completed http_outcome, got:\n{text}"
    );
    assert!(
        text.contains("last_llm_outcome=\"no_group_wake\""),
        "expected no_group_wake trace label, got:\n{text}"
    );
    assert!(
        !text.contains("refused_missing_byok"),
        "must not trace missing_byok for unknown mention:\n{text}"
    );
    assert!(
        text.contains("wake_turns=0") || text.contains("wake_turns=\"0\""),
        "expected zero wakes, got:\n{text}"
    );
}
