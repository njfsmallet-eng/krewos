//! Unified group turn orchestrator: canal continuation and priority peer-PM wakes share one queue.
//!
//! Stub-driven: each LLM step consumes one scripted reply + optional tool call, in call order
//! Across all members. Prompt capture lets tests assert what each wake actually saw.

use axum::http::StatusCode;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::openai_compat::ChatCompletionMessage;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    PEER_SENT_THIS_TURN_SYSTEM_PREFIX, PeerPmMaxHopDepth, PostTurnBody, RuntimeApiState,
    RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, SEND_TO_AGENT_TOOL_SYSTEM_HINT, ToolCallRequest,
    TurnIngressResult, TurnLimits, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, run_turn_ingress, store_api_test_router,
};
use serde_json::json;
use std::path::PathBuf;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-group-orchestrator-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

struct Fixture {
    app: axum::Router,
    state: RuntimeApiState,
    path: PathBuf,
    canal_id: String,
    ids: Vec<String>,
}

/// `script`: one `(reply, tool_call)` per LLM step, in global call order.
fn fixture(
    label: &str,
    names: &[&str],
    script: impl FnOnce(&[String]) -> Vec<(&'static str, Option<ToolCallRequest>)>,
) -> Fixture {
    fixture_with_limits(label, names, TurnLimits::default(), script)
}

fn fixture_with_limits(
    label: &str,
    names: &[&str],
    turn_limits: TurnLimits,
    script: impl FnOnce(&[String]) -> Vec<(&'static str, Option<ToolCallRequest>)>,
) -> Fixture {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    let ids: Vec<String> = names
        .iter()
        .map(|name| store.create_agent(name).expect("agent").id)
        .collect();
    let (thread, _) = store.create_group_thread(&ids).expect("group");
    let (replies, tools): (Vec<String>, Vec<Option<ToolCallRequest>>) = script(&ids)
        .into_iter()
        .map(|(reply, tool)| (reply.to_string(), tool))
        .unzip();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tools)
    .with_ingress_stub_prompt_capture()
    .with_turn_limits(turn_limits);
    Fixture {
        app: store_api_test_router(state.clone()),
        state,
        path,
        canal_id: thread.id,
        ids,
    }
}

impl Fixture {
    async fn post(&self, message: &str) {
        let (status, _) = post_group_turn_and_flush(
            &self.app,
            &self.state,
            json!({ "thread_id": self.canal_id, "message": message }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    fn prompts(&self) -> Vec<Vec<ChatCompletionMessage>> {
        self.state
            .ingress_stub_sequential_provider()
            .expect("stub provider")
            .captured_prompts()
    }

    fn audit(&self) -> SqliteStore {
        SqliteStore::open(&self.path).expect("reopen")
    }

    fn canal_assistant_bodies(&self) -> Vec<String> {
        self.audit()
            .list_messages_for_thread(&self.canal_id)
            .expect("canal")
            .into_iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .map(|m| m.body)
            .collect()
    }
}

fn priority_pm(target: &str, message: &str) -> Option<ToolCallRequest> {
    Some(ToolCallRequest {
        call_id: format!("peer-{message}"),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": target, "message": message, "priority": true }),
    })
}

fn prompt_text(prompt: &[ChatCompletionMessage]) -> String {
    prompt
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

const MORGAN_CANAL_LINE: &str = "MORGAN-CANAL-LINE";

#[tokio::test]
async fn continuation_wake_offers_send_to_agent_and_lists_pms_already_sent() {
    let fx = fixture("sent-this-turn", &["Morgan", "Jordan"], |ids| {
        vec![
            ("", held_pm(&ids[1], "hello-jordan")),
            (MORGAN_CANAL_LINE, None),
            ("JORDAN-CANAL-LINE", None),
            ("", None),
        ]
    });
    fx.post("@Morgan @Jordan message Jordan privately then post a canal line")
        .await;

    let prompts = fx.prompts();
    assert_eq!(
        prompts.len(),
        4,
        "opening tool pass + reply, then one continuation"
    );
    let opening = prompt_text(&prompts[0]);
    assert!(
        !opening.contains(PEER_SENT_THIS_TURN_SYSTEM_PREFIX),
        "nothing sent yet on the first pass"
    );
    let continuation = prompt_text(&prompts[3]);
    assert!(
        continuation.contains(&format!(
            "{PEER_SENT_THIS_TURN_SYSTEM_PREFIX}- to Jordan: hello-jordan"
        )),
        "the continuation wake must see the PM it already sent, got:\n{continuation}"
    );
    assert!(
        continuation.contains(SEND_TO_AGENT_TOOL_SYSTEM_HINT),
        "send_to_agent stays offered on continuation wakes"
    );
}

#[tokio::test]
async fn pm_woken_member_sees_the_senders_canal_post() {
    let fx = fixture("persist-first", &["Morgan", "Jordan"], |ids| {
        vec![
            ("", priority_pm(&ids[1], "check the canal")),
            (MORGAN_CANAL_LINE, None),
            ("JORDAN-CANAL-LINE", None),
            ("", None),
        ]
    });
    fx.post("@Morgan ping Jordan privately then post a canal line")
        .await;

    let prompts = fx.prompts();
    let jordan_wake = prompts
        .iter()
        .skip(2)
        .map(|p| prompt_text(p))
        .find(|text| text.contains("check the canal"))
        .expect("Jordan peer-PM wake prompt");
    assert!(
        jordan_wake.contains(MORGAN_CANAL_LINE),
        "the sender's canal post must be persisted before the recipient wakes"
    );
}

#[tokio::test]
async fn priority_ping_pong_stops_at_configured_max_hop_depth() {
    let limits = TurnLimits {
        peer_pm_max_hop_depth: PeerPmMaxHopDepth::new(3).expect("in range"),
        ..TurnLimits::default()
    };
    let fx = fixture_with_limits("ping-pong", &["Morgan", "Jordan"], limits, |ids| {
        let (morgan, jordan) = (&ids[0], &ids[1]);
        vec![
            ("", priority_pm(jordan, "ping-1")),
            ("", None),
            ("", priority_pm(morgan, "ping-2")),
            ("", None),
            ("", priority_pm(jordan, "ping-3")),
            ("", None),
            ("", priority_pm(morgan, "ping-4")),
            ("", None),
        ]
    });
    fx.post("@Morgan start a private ping-pong with Jordan")
        .await;

    assert_eq!(
        fx.prompts().len(),
        8,
        "opening + 3 priority hops (2 LLM steps each); the 4th PM must not wake Morgan"
    );
    let audit = fx.audit();
    assert_eq!(
        audit
            .count_undelivered_peer_messages(&fx.canal_id, &fx.ids[0])
            .expect("undelivered"),
        1,
        "ping-4 is stored held for Morgan's next turn"
    );
    assert!(
        audit
            .list_pending_priority_peer_wakes(&fx.canal_id)
            .expect("pending")
            .is_empty()
    );
}

const MORGAN_ACK: &str = "MORGAN-ACK";

#[tokio::test]
async fn post_from_nested_pm_wake_triggers_canal_continuation() {
    let fx = fixture("nested-go", &["Morgan", "Jordan", "Riley"], |ids| {
        let (jordan, riley) = (&ids[1], &ids[2]);
        vec![
            ("", priority_pm(riley, "relay-to-riley")),
            ("", None),
            ("", priority_pm(jordan, "GO")),
            ("", None),
            ("GO", None),
            (MORGAN_ACK, None),
        ]
    });
    fx.post("@Morgan chain relay via Riley to Jordan").await;

    let bodies = fx.canal_assistant_bodies();
    assert_eq!(
        bodies,
        vec!["GO".to_string(), MORGAN_ACK.to_string()],
        "Jordan's GO must wake Morgan for a continuation in the same ingress"
    );
    let morgan_continuation = prompt_text(&fx.prompts()[5]);
    assert!(morgan_continuation.contains("GO"));
}

fn held_pm(target: &str, message: &str) -> Option<ToolCallRequest> {
    Some(ToolCallRequest {
        call_id: format!("held-{message}"),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": target, "message": message, "priority": false }),
    })
}

const HELD_OLD: &str = "HELD-OLD-PM";

#[tokio::test]
async fn delivered_pm_moves_from_new_to_seen_block() {
    let fx = fixture("new-then-seen", &["Morgan", "Jordan"], |ids| {
        vec![
            ("", held_pm(&ids[1], HELD_OLD)),
            ("", None),
            ("", None),
            ("", None),
        ]
    });
    fx.post("@Morgan leave Jordan a private note").await;
    fx.post("@Jordan anything for you?").await;
    fx.post("@Jordan and now?").await;

    let prompts = fx.prompts();
    assert_eq!(prompts.len(), 4);
    let peer_lines = |prompt: &[ChatCompletionMessage]| -> Vec<String> {
        prompt
            .iter()
            .filter(|m| m.role == "system" && m.content.contains(HELD_OLD))
            .map(|m| m.content.clone())
            .collect()
    };
    let first_turn = peer_lines(&prompts[2]);
    assert_eq!(first_turn.len(), 1);
    assert!(
        first_turn[0].starts_with("New private peer message from Morgan"),
        "first Jordan turn renders the PM as new: {first_turn:?}"
    );
    let second_turn = peer_lines(&prompts[3]);
    assert_eq!(second_turn.len(), 1);
    assert!(
        second_turn[0].starts_with("Already seen private peer message from Morgan"),
        "later Jordan turns render the PM as already seen: {second_turn:?}"
    );
}

#[tokio::test]
async fn peer_inbox_compaction_runs_for_the_woken_member_not_only_the_first() {
    let fx = fixture(
        "per-recipient-peer-compaction",
        &["Morgan", "Jordan"],
        |_| vec![("", None)],
    );
    // Members are listed by agent id: target whichever member is not first.
    let (recipient, sender) = if fx.ids[0] < fx.ids[1] {
        (1, 0)
    } else {
        (0, 1)
    };
    let names = ["Morgan", "Jordan"];
    {
        let seed = fx.audit();
        for i in 0..40 {
            seed.insert_agent_peer_message(
                &fx.canal_id,
                &fx.ids[sender],
                &fx.ids[recipient],
                &format!("note-{i:02} {}", "x".repeat(200)),
                false,
            )
            .expect("seed peer pm");
        }
    }
    fx.post(&format!(
        "@{} what did {} send you?",
        names[recipient], names[sender]
    ))
    .await;

    let compaction = fx
        .audit()
        .get_peer_inbox_compaction(&fx.canal_id, &fx.ids[recipient])
        .expect("jordan peer compaction");
    assert!(
        !compaction.summary.trim().is_empty(),
        "the woken non-first member must get its own peer-inbox compaction"
    );
}

#[tokio::test]
async fn direct_ingress_rejects_group_threads_which_only_run_through_the_queue() {
    let fx = fixture("direct-ingress-group", &["Morgan", "Jordan"], |_| {
        vec![("must not run", None)]
    });
    let result = run_turn_ingress(
        &fx.state,
        PostTurnBody {
            agent_id: Some(fx.ids[0].clone()),
            message: "hello canal".into(),
            thread_id: Some(fx.canal_id.clone()),
            skill_id: None,
            attachment_ids: Vec::new(),
        },
    )
    .await;
    assert!(
        matches!(
            result,
            TurnIngressResult::StorePrecondition(
                krewos_runtime::store::StoreError::BadRequest { .. }
            )
        ),
        "group threads are queued by POST /api/turns, never run inline"
    );
    assert!(fx.prompts().is_empty(), "no LLM call");
    assert!(
        fx.audit()
            .list_messages_for_thread(&fx.canal_id)
            .expect("canal")
            .is_empty()
    );
}

async fn drain_bus(
    sub: &mut std::pin::Pin<Box<impl futures::Stream<Item = RuntimeEvent>>>,
) -> Vec<RuntimeEvent> {
    use futures::StreamExt;
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), sub.as_mut().next()).await
    {
        events.push(event);
    }
    events
}

fn status_of(event: &RuntimeEvent) -> Option<(&str, AgentState)> {
    match event {
        RuntimeEvent::AgentStatus(status) => Some((status.agent_id.as_deref()?, status.state)),
        _ => None,
    }
}

#[tokio::test]
async fn every_member_is_queued_before_the_first_llm_call_and_ends_idle() {
    let fx = fixture("queued-then-idle", &["Morgan", "Jordan"], |_| {
        vec![
            ("MORGAN-HI", None),
            ("JORDAN-HI", None),
            ("", None),
            ("", None),
        ]
    });
    let mut sub = Box::pin(fx.state.event_bus().subscribe());
    fx.post("hello everyone").await;
    let events = drain_bus(&mut sub).await;

    let first_running = events
        .iter()
        .position(|e| matches!(status_of(e), Some((_, AgentState::Running))))
        .expect("at least one member runs");
    for id in &fx.ids {
        let queued = events.iter().position(|e| {
            e.agent_scope() == Some((id.as_str(), Some(fx.canal_id.as_str())))
                && matches!(status_of(e), Some((_, AgentState::Queued)))
        });
        assert!(
            queued.is_some_and(|q| q < first_running),
            "{id} must be queued before the first LLM call: {events:?}"
        );
        let last = events
            .iter()
            .rev()
            .find_map(|e| status_of(e).filter(|(agent, _)| agent == id));
        assert_eq!(
            last.map(|(_, state)| state),
            Some(AgentState::Idle),
            "{id} must end idle: {events:?}"
        );
    }
}

#[tokio::test]
async fn tool_loop_republishes_running_before_each_llm_pass_with_scoped_tool_events() {
    let fx = fixture("tool-loop-scope", &["Morgan", "Jordan"], |ids| {
        vec![
            ("", held_pm(&ids[1], "scoped-whisper")),
            ("MORGAN-DONE", None),
        ]
    });
    let mut sub = Box::pin(fx.state.event_bus().subscribe());
    fx.post("@Morgan whisper to Jordan").await;
    let events = drain_bus(&mut sub).await;

    let morgan = fx.ids[0].as_str();
    let canal = Some(fx.canal_id.as_str());
    let morgan_events: Vec<&RuntimeEvent> = events
        .iter()
        .filter(|e| e.agent_scope().is_some_and(|(agent, _)| agent == morgan))
        .collect();
    let first_wake_running = morgan_events
        .iter()
        .take_while(|e| !matches!(status_of(e), Some((_, AgentState::Idle))))
        .filter(|e| matches!(status_of(e), Some((_, AgentState::Running))))
        .count();
    assert_eq!(
        first_wake_running, 2,
        "the first wake has one Running per LLM pass (tool step, then reply): {morgan_events:?}"
    );

    let tool_end = morgan_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("send_to_agent tool.end scoped to Morgan");
    assert_eq!(tool_end.agent_id.as_deref(), Some(morgan));
    assert_eq!(tool_end.thread_id.as_deref(), canal);
    assert_eq!(tool_end.result["to_agent_id"], json!(fx.ids[1]));
}

/// `(secs, nanos)` of a store instant, so assertions compare times rather than strings.
fn instant(raw: &str) -> (u64, u32) {
    let (secs, nanos) = raw
        .strip_suffix('Z')
        .and_then(|rest| rest.split_once('.'))
        .unwrap_or_else(|| panic!("store instant {raw}"));
    (secs.parse().expect("secs"), nanos.parse().expect("nanos"))
}

const WHISPER_BEFORE_POST: &str = "WHISPER-BEFORE-POST";
const POST_AFTER_WHISPER: &str = "POST-AFTER-WHISPER";

#[tokio::test]
async fn a_canal_post_is_stamped_after_the_whispers_its_wake_sent() {
    let fx = fixture("post-after-whisper", &["Morgan", "Jordan"], |ids| {
        vec![
            ("", held_pm(&ids[1], WHISPER_BEFORE_POST)),
            (POST_AFTER_WHISPER, None),
            ("", None),
            ("", None),
        ]
    });
    fx.post("@Morgan brief Jordan privately, then answer me")
        .await;

    let store = fx.audit();
    let messages = store.list_messages_for_thread(&fx.canal_id).expect("canal");
    let user = messages
        .iter()
        .find(|m| m.role == MessageRole::User)
        .expect("user row");
    let post = messages
        .iter()
        .find(|m| m.body == POST_AFTER_WHISPER)
        .expect("morgan post");
    let whispers = store
        .list_whispers_for_group_thread(&fx.canal_id)
        .expect("whispers");
    let whisper = whispers
        .iter()
        .find(|w| w.body == WHISPER_BEFORE_POST)
        .expect("whisper");
    assert!(
        instant(&user.created_at) < instant(&whisper.created_at),
        "user {} then whisper {}",
        user.created_at,
        whisper.created_at
    );
    assert!(
        instant(&whisper.created_at) < instant(&post.created_at),
        "the whisper {} was sent before the post {} it led to",
        whisper.created_at,
        post.created_at
    );
}
