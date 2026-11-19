//! Soft bar contract repros (no runtime prompt/letter special-casing).

use axum::http::StatusCode;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT, GROUP_BROADCAST_SOFT_SYSTEM_HINT,
    GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT, GROUP_CIRCLE_LEAD_SYSTEM_HINT,
    GROUP_MENTIONED_SYSTEM_HINT, GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT, PEER_PM_WAKE_ADDRESSING_HINT,
    PEER_SENT_THIS_TURN_SYSTEM_PREFIX, RuntimeApiState, RuntimeEventBus,
    SEND_TO_AGENT_TOOL_SYSTEM_HINT, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, send_to_agent_openai_tool_wire,
    store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-canal-soft-bar-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn app_with_sequential_replies(
    store: SqliteStore,
    replies: Vec<String>,
) -> (axum::Router, PathBuf, RuntimeApiState) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies);
    (store_api_test_router(state.clone()), path, state)
}

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
}

fn letter(n: usize) -> String {
    assert!(n < 26);
    ((b'A' + n as u8) as char).to_string()
}

#[tokio::test]
async fn repro_alphabet_one_completion_stays_one_row_then_peer_wake_prefix_strip() {
    let store = open_migrated_store("alphabet-repro");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");

    let full_alphabet: String = (0..26).map(letter).collect();
    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            full_alphabet.clone(),
            String::new(),
            "Paul: B".into(),
            String::new(),
        ],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "Récitez l'alphabet une lettre à la fois, à tour de rôle jusqu'à Z.",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let bodies: Vec<String> = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect();
    assert_eq!(
        bodies,
        vec![full_alphabet, "B".to_string()],
        "Jack A–Z in one completion must stay one row; Paul: prefix stripped on peer wake"
    );
}

#[test]
fn continuation_hint_contract_exact_text() {
    assert_eq!(
        GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT,
        "Another member just posted; there is no new user message. Read the canal since the user's last message. Post only if you add value: answer a question addressed to you or take on a part the circle lead handed you; build on, correct, or complete another member's post; or move the shared task to its next step, following the circle lead's plan when there is one. If the ask is already done, or your post would repeat, approve, or summarize what is there, call stay_silent instead of posting. Do not restart the task from the beginning. Do not split one contribution into several posts. Call send_to_agent only for a new private message this wake requires; never resend one listed as already sent."
    );
}

#[test]
fn room_canal_system_hint_contract_exact_text() {
    assert_eq!(
        GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT,
        "This is a shared group canal: the user and every member read what you post here. Post when it moves things forward for the user or another member: you were asked something, your role or memory adds information nobody has given yet, you can correct an error or flag a risk, or you can unblock or hand off someone's task. When you would only agree, thank, acknowledge, rephrase, or summarize what is already in the canal, call stay_silent instead of posting. One post per wake. Coordination between members (questions, hand-off details, status checks) goes through send_to_agent, not the canal."
    );
}

#[test]
fn agent_private_dm_soft_hint_contract_exact_text() {
    assert_eq!(
        AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT,
        "This is a private 1:1 conversation with the user (not the shared group canal). Answer the user directly in plain language."
    );
}

#[test]
fn send_to_agent_tool_hint_contract_exact_text() {
    assert_eq!(
        SEND_TO_AGENT_TOOL_SYSTEM_HINT,
        "You are in a shared group canal with members whose roles, memories, and tools differ from yours. Coordinate with them privately through send_to_agent instead of in the canal, on your own initiative: ask the member best placed for a fact, check, or action their role, memory, or tools cover better than yours; hand off a sub-task with the details the user does not need to read; or pass on information only one member needs. Keep the canal for what the user should read: answers, decisions, and results. Call send_to_agent with \"target\" (the member's name from Group members), \"message\" (a self-contained request or fact), and \"priority\" (true when they must act during this turn, for example to answer you or to post in the canal; false when it can wait for their next turn). A priority recipient only wakes after you finish your current response—never while your tool loop is still running—so finish your turn to let them act and never send follow-up reminders waiting on their reply. Never send acknowledgments, thanks, or anything already in the canal. One target per call; call it again for each recipient. Never post private message bodies in the canal unless the user explicitly asks you to."
    );
}

#[test]
fn circle_lead_hint_contract_exact_text() {
    assert_eq!(
        GROUP_CIRCLE_LEAD_SYSTEM_HINT,
        "You lead this circle and speak first when the user writes to the group. When another member owns a workspace skill (/...) that covers the request, never execute that task or call its domain tools yourself: leave it to the skill owner (call stay_silent on a broadcast where they will wake, or delegate to them with send_to_agent and priority true if only you were @mentioned). Otherwise open with the direct answer or a short plan, and name the member best placed for each part you hand off; send each of them the details or context they need with send_to_agent rather than spelling them out in the canal. After that, step in only to settle a disagreement, correct course, or confirm the task is done."
    );
}

#[test]
fn send_to_agent_tool_wire_invites_coordination_by_member_name() {
    let wire = send_to_agent_openai_tool_wire();
    let function = &wire["function"];
    assert_eq!(
        function["description"],
        "Privately message one other member of this circle: ask for what their role, memory, or tools cover, hand off a sub-task, or pass on a fact only they need. Never shown in the group canal."
    );
    assert_eq!(
        function["parameters"]["properties"]["target"]["description"],
        "Recipient member name (as listed in Group members) or agent id; one peer only."
    );
    assert_eq!(
        function["parameters"]["properties"]["priority"]["description"],
        "When true, schedule the recipient to wake right after your current response finishes (they cannot run or reply while your tool loop is still active); when false, hold until their next group turn."
    );
}

#[test]
fn peer_pm_wake_addressing_hint_contract_exact_text() {
    assert_eq!(
        PEER_PM_WAKE_ADDRESSING_HINT,
        "Another member sent you a private message (not visible in the canal) and woke you to act on it now. Do what it asks during this wake. When it asks you a question, answer the sender privately with send_to_agent (priority true when they wait on your answer to post). When it asks you to pass something on to another member, send it with send_to_agent and priority true if they must act during this turn. Post in the canal only when the user should see the result. Never send acknowledgments or repeat what the sender already knows. Do not repeat lines already posted in the canal. If nothing is required, call stay_silent."
    );
}

#[tokio::test]
async fn repro_nicolas_restart_loop_wake_schedule_does_not_stall_ingress() {
    let store = open_migrated_store("nicolas-restart-loop");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");

    // Model returns Nicolas RED sequence then silence; ingress must finish (no stall/crash).
    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            "A".into(),
            "B".into(),
            "C".into(),
            "D".into(),
            "A".into(),
            "B".into(),
            "A".into(),
            String::new(),
            String::new(),
        ],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "Récitez l'alphabet à tour de role une lettre à la fois, Jack tu commences",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "canal ingress must not crash/stall after restart-loop model replies"
    );

    let bodies: Vec<String> = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect();
    assert_eq!(
        bodies.iter().take(4).cloned().collect::<Vec<_>>(),
        vec![
            "A".to_string(),
            "B".to_string(),
            "C".to_string(),
            "D".to_string(),
        ],
        "opening alternation must reach D before restart replies: {bodies:?}"
    );
    assert!(
        bodies.len() < 64,
        "duplicate fan-out peer wakes must not burn the canal wake cap: {bodies:?}"
    );
}

#[tokio::test]
async fn repro_jack_commence_alphabet_alternates_without_duplicate_restart_loop() {
    let store = open_migrated_store("jack-commence-alphabet");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");

    // Opening fan-out A,B then peer alternation C,D,E — no duplicate A/B restart loop.
    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            "A".into(),
            "B".into(),
            "C".into(),
            "D".into(),
            "E".into(),
            String::new(),
            String::new(),
        ],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "Récitez l'alphabet à tour de role une lettre à la fois, Jack tu commences",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let bodies: Vec<String> = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect();
    assert_eq!(
        bodies,
        vec![
            "A".to_string(),
            "B".to_string(),
            "C".to_string(),
            "D".to_string(),
            "E".to_string(),
        ],
        "Nicolas repro: turn-taking must continue E after D without resetting to A"
    );
}

#[tokio::test]
async fn repro_intro_presentez_vous_stops_after_first_clean_pair() {
    let store = open_migrated_store("intro-repro");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");

    let (app, path, state) = app_with_sequential_replies(
        store,
        vec![
            "Je suis Jack.".into(),
            "Je suis Paul.".into(),
            String::new(),
            String::new(),
            "Jack: encore".into(),
            "Paul: encore".into(),
        ],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "Présentez-vous",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let assistants = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect::<Vec<_>>();
    assert_eq!(
        assistants.len(),
        2,
        "intro must not elongate with re-intros: {assistants:?}"
    );
    for row in &assistants {
        assert!(
            !row.body.contains("Jack:") && !row.body.contains("Paul:"),
            "no Name: prefix rows: {}",
            row.body
        );
    }
}

#[tokio::test]
async fn repro_meta_silence_and_trim_empty_persist_zero_assistant_rows() {
    let store = open_migrated_store("silence-repro");
    let jack = store.create_agent("Jack").expect("jack");
    let paul = store.create_agent("Paul").expect("paul");
    let (thread, _) = store
        .create_group_thread(&[jack.id.clone(), paul.id.clone()])
        .expect("group");

    let (app, path, state) = app_with_sequential_replies(
        store,
        vec!["ok".into(), "[Return empty text]".into(), String::new()],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "hello everyone",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let assistants = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect::<Vec<_>>();
    assert!(
        assistants
            .iter()
            .all(|m| !m.body.trim().is_empty() && !m.body.contains("Return empty")),
        "silent/meta rows must not persist: {assistants:?}"
    );
    assert_eq!(assistants.len(), 1);
    assert_eq!(assistants[0].body, "ok");
}

#[test]
fn mentioned_hint_contract_exact_text() {
    assert_eq!(
        GROUP_MENTIONED_SYSTEM_HINT,
        "You were @mentioned: the user is asking you directly. If the request requires a workspace skill (/...) owned by another member in Group members and not by you, do not execute their skill's task yourself—delegate it to that member with send_to_agent (priority true) or build on their reply if they already posted. Otherwise answer the request yourself. Stay silent only if another member has already fully answered it."
    );
}

#[test]
fn broadcast_hint_contract_exact_text() {
    assert_eq!(
        GROUP_BROADCAST_SOFT_SYSTEM_HINT,
        "This message has no @mentions: it is addressed to the whole group, and members reply one after another. First read the replies already posted since this message: if they answer it, call stay_silent. If another member listed in Group members owns a skill (/...) that covers this request and you do not, do not run tools or answer it in their place—call stay_silent so they handle it. Otherwise reply if your role, skills, or memory make you useful for it, or to add what the other replies are missing. If others are better placed, call stay_silent."
    );
}

#[test]
fn peer_sent_this_turn_prefix_contract_exact_text() {
    assert_eq!(
        PEER_SENT_THIS_TURN_SYSTEM_PREFIX,
        "Private messages you already sent during this turn (not in the canal; do not resend them):\n"
    );
}
