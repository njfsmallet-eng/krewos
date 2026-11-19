//! Group canal prompt shape: what each member's LLM call actually receives.
//!
//! Uses the stub prompt-capture seam (`with_ingress_stub_prompt_capture`) so assertions run on
//! the compiled `ChatCompletionMessage` list instead of persisted rows only.

use axum::http::StatusCode;
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-prompt-shape-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

struct GroupFixture {
    app: axum::Router,
    state: RuntimeApiState,
    thread_id: String,
    agent_ids: Vec<String>,
}

fn group_fixture(label: &str, names: &[&str], replies: Vec<String>) -> GroupFixture {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    let agent_ids: Vec<String> = names
        .iter()
        .map(|name| store.create_agent(name).expect("agent").id)
        .collect();
    let (thread, _) = store.create_group_thread(&agent_ids).expect("group");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies)
    .with_ingress_stub_prompt_capture();
    GroupFixture {
        app: store_api_test_router(state.clone()),
        state,
        thread_id: thread.id,
        agent_ids,
    }
}

fn captured(state: &RuntimeApiState) -> Vec<Vec<ChatCompletionMessage>> {
    state
        .ingress_stub_sequential_provider()
        .expect("stub provider")
        .captured_prompts()
}

#[tokio::test]
async fn stub_prompt_capture_records_each_llm_call() {
    let fx = group_fixture(
        "capture-seam",
        &["Alpha", "Beta"],
        vec![String::new(), String::new()],
    );
    let (status, _) = post_group_turn_and_flush(
        &fx.app,
        &fx.state,
        json!({ "message": "capture seam probe", "thread_id": fx.thread_id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(fx.agent_ids.len(), 2);

    let prompts = captured(&fx.state);
    assert_eq!(
        prompts.len(),
        2,
        "one captured prompt per member wake: {prompts:?}"
    );
    for prompt in &prompts {
        assert!(
            prompt
                .iter()
                .any(|m| m.role == "user" && m.content.contains("capture seam probe")),
            "each member prompt must carry the user line: {prompt:?}"
        );
    }
}

fn user_line_occurrences(prompt: &[ChatCompletionMessage], needle: &str) -> usize {
    prompt
        .iter()
        .filter(|m| m.role != "system" && m.content.contains(needle))
        .count()
}

async fn broadcast_four_members(label: &str) -> Vec<Vec<ChatCompletionMessage>> {
    let fx = group_fixture(
        label,
        &["Alpha", "Beta", "Gamma", "Delta"],
        vec![
            "reply-alpha".into(),
            "reply-beta".into(),
            "reply-gamma".into(),
            "reply-delta".into(),
        ],
    );
    let (status, _) = post_group_turn_and_flush(
        &fx.app,
        &fx.state,
        json!({ "message": "broadcast line for everyone", "thread_id": fx.thread_id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    captured(&fx.state)
}

#[tokio::test]
async fn group_user_line_appears_exactly_once_in_every_member_prompt() {
    let prompts = broadcast_four_members("user-once").await;
    assert!(
        prompts.len() > 4,
        "opening fan-out plus continuation wakes expected, got {}",
        prompts.len()
    );
    for (index, prompt) in prompts.iter().enumerate() {
        assert_eq!(
            user_line_occurrences(prompt, "broadcast line for everyone"),
            1,
            "prompt #{index} must carry the persisted user line once (no re-append): {prompt:?}"
        );
    }
}

#[tokio::test]
async fn group_peer_posts_are_user_role_with_speaker_prefix() {
    let prompts = broadcast_four_members("peer-roles").await;
    let beta_opening = &prompts[1];
    assert!(
        beta_opening
            .iter()
            .any(|m| m.role == "user" && m.content == "Alpha: reply-alpha"),
        "another member's canal post must be a user-role line prefixed with its name: \
         {beta_opening:?}"
    );
    assert!(
        !beta_opening.iter().any(|m| m.role == "assistant"),
        "Beta has not posted yet, so no assistant-role rows: {beta_opening:?}"
    );
}

#[tokio::test]
async fn group_own_previous_post_is_unprefixed_assistant_role() {
    let prompts = broadcast_four_members("own-role").await;
    // Opening batch = prompts[0..4]; Alpha's continuation wake comes first afterwards.
    let alpha_continuation = &prompts[4];
    assert!(
        alpha_continuation
            .iter()
            .any(|m| m.role == "assistant" && m.content == "reply-alpha"),
        "the acting member's own post must be assistant role without a name prefix: \
         {alpha_continuation:?}"
    );
    assert!(
        alpha_continuation
            .iter()
            .any(|m| m.role == "user" && m.content == "Beta: reply-beta"),
        "peer posts stay user role with prefix: {alpha_continuation:?}"
    );
    assert!(
        !alpha_continuation
            .iter()
            .any(|m| m.role == "assistant" && m.content.contains("reply-beta")),
        "peer posts must never be assistant role for another member: {alpha_continuation:?}"
    );
}

#[tokio::test]
async fn queued_turn_user_line_does_not_leak_into_the_running_turn() {
    use krewos_runtime::group_turn_post_helpers::post_turn_json;

    let fx = group_fixture(
        "queued-leak",
        &["Alpha", "Beta"],
        vec!["first-reply".into(), String::new()],
    );
    // No flush between posts: both user rows are persisted before turn 1's worker runs.
    let (s1, _) = post_turn_json(
        &fx.app,
        json!({ "message": "@Alpha first message", "thread_id": fx.thread_id }),
    )
    .await;
    let (s2, _) = post_turn_json(
        &fx.app,
        json!({ "message": "@Beta second message", "thread_id": fx.thread_id }),
    )
    .await;
    assert_eq!((s1, s2), (StatusCode::ACCEPTED, StatusCode::ACCEPTED));
    fx.state.flush_group_turn_queues().await;

    let prompts = captured(&fx.state);
    let is_member = |prompt: &Vec<ChatCompletionMessage>, name: &str| {
        prompt
            .iter()
            .any(|m| m.role == "system" && m.content.contains(&format!("Your name is {name}.")))
    };
    let turn_one: Vec<_> = prompts.iter().filter(|p| is_member(p, "Alpha")).collect();
    assert!(!turn_one.is_empty(), "turn 1 wakes Alpha: {prompts:?}");
    for prompt in &turn_one {
        assert_eq!(user_line_occurrences(prompt, "first message"), 1);
        assert_eq!(
            user_line_occurrences(prompt, "second message"),
            0,
            "the running turn must not see a later queued user message: {prompt:?}"
        );
    }
    let turn_two = prompts.last().expect("turn 2 prompt");
    assert!(
        is_member(turn_two, "Beta"),
        "turn 2 wakes Beta last: {prompts:?}"
    );
    let order: Vec<&str> = turn_two
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        order,
        vec![
            "User: @Alpha first message",
            "Alpha: first-reply",
            "User: @Beta second message"
        ],
        "turn 2 sees turn 1 in order, then its own line once"
    );
}
