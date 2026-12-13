//! Integration tests for execution-scoped presence, authoritative drafts, transactional event
//! outbox, detectable broadcast loss, and cursor/snapshot resynchronization.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::{
    AgentState, AgentStatus, MessageDelta, Presence, ResyncReason, RuntimeEvent, ToolStart,
};
use krewos_runtime::presence_registry::Draft;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, RuntimeApiState, RuntimeEventBus, spawn_presence_registry,
    store_api_test_router,
};
use krewos_web::bootstrap::ShellBootstrap;
use krewos_web::cosmos::cosmos_html;
use serde_json::json;
use tower::ServiceExt;

const TEST_BYOK: &str = "presence-outbox-resync-byok-not-real";

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = crate::test_temp_dir().join(format!(
        "krewos-presence-outbox-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let db = dir.join("store.sqlite");
    (dir, db)
}

#[test]
fn burst_of_300_deltas_without_spawn_presence_registry_retains_complete_authoritative_draft() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let thread_id = "thread-burst";

    state.event_bus().publish(
        RuntimeEvent::AgentStatus(AgentStatus {
            state: AgentState::Running,
            ..Default::default()
        })
        .with_agent_scope("nova", Some(thread_id)),
    );

    // 300 deltas exceed BUS_CAPACITY (256) in a tight synchronous loop without yielding.
    for i in 0..300 {
        state
            .event_bus()
            .publish(RuntimeEvent::MessageDelta(MessageDelta {
                conversation_id: "nova".into(),
                message_id: "msg-burst-1".into(),
                parent_message_id: "u-1".into(),
                delta: format!("w{i} "),
                thread_id: Some(thread_id.into()),
            }));
    }

    let snap = state.presence_registry().snapshot();
    assert_eq!(
        snap.agents.get("nova").map(|p| p.presence),
        Some(Presence::Speaking),
        "presence must be updated synchronously without spawn_presence_registry"
    );
    let expected_text: String = (0..300).map(|i| format!("w{i} ")).collect();
    assert_eq!(
        snap.drafts,
        vec![Draft {
            agent_id: "nova".into(),
            thread_id: Some(thread_id.into()),
            message_id: "msg-burst-1".into(),
            text: expected_text,
        }],
        "authoritative draft must retain all 300 chunks without broadcast channel loss"
    );
}

#[tokio::test]
async fn execution_presence_scope_clears_draft_and_restores_idle_on_drop_and_isolates_stale_scopes()
{
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let _task = spawn_presence_registry(&state);
    let bus = state.event_bus();
    let thread_id = "thread-scope";

    let scope1 = bus.begin_execution("nova", Some(thread_id));
    scope1.publish(
        RuntimeEvent::AgentStatus(AgentStatus {
            state: AgentState::Running,
            ..Default::default()
        })
        .with_agent_scope("nova", Some(thread_id)),
    );
    scope1.publish(RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "nova".into(),
        message_id: "m-scope-1".into(),
        parent_message_id: "u1".into(),
        delta: "partial from scope 1".into(),
        thread_id: Some(thread_id.into()),
    }));

    assert_eq!(
        state.presence_registry().snapshot().drafts.len(),
        1,
        "scope 1 draft should be active"
    );

    // A newer execution starts on the same (agent, thread) before scope 1 is dropped.
    let scope2 = bus.begin_execution("nova", Some(thread_id));
    scope2.publish(
        RuntimeEvent::ToolStart(ToolStart {
            call_id: "c-2".into(),
            tool_name: "web_search".into(),
            ..Default::default()
        })
        .with_agent_scope("nova", Some(thread_id)),
    );

    // Late delta from stale scope 1 must be ignored and must not clobber scope 2.
    scope1.publish(RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "nova".into(),
        message_id: "m-scope-1".into(),
        parent_message_id: "u1".into(),
        delta: " stale tail".into(),
        thread_id: Some(thread_id.into()),
    }));
    drop(scope1);

    let snap_during_scope2 = state.presence_registry().snapshot();
    assert_eq!(
        snap_during_scope2.agents.get("nova").map(|p| p.presence),
        Some(Presence::Tool),
        "dropping stale scope 1 must not clobber active scope 2 presence"
    );
    assert!(
        snap_during_scope2.drafts.is_empty(),
        "stale scope 1 draft must be cleared when superseded"
    );

    // Scope 2 streams a partial draft and is then dropped abruptly (simulating abort/panic).
    scope2.publish(RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "nova".into(),
        message_id: "m-scope-2".into(),
        parent_message_id: "u2".into(),
        delta: "aborted stream".into(),
        thread_id: Some(thread_id.into()),
    }));
    assert_eq!(state.presence_registry().snapshot().drafts.len(), 1);

    drop(scope2);

    let snap_after_drop = state.presence_registry().snapshot();
    assert!(
        snap_after_drop.drafts.is_empty(),
        "dropping active execution scope must clear lingering in-flight draft"
    );
    assert_eq!(
        snap_after_drop.agents.get("nova").map(|p| p.presence),
        Some(Presence::Idle),
        "dropping active execution scope must restore agent presence to Idle"
    );
}

#[tokio::test]
async fn transactional_event_outbox_persists_domain_events_atomically_and_rolls_back_on_error() {
    let (dir, db_path) = temp_db_path("outbox-atomic");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    assert!(
        store.schema_version().expect("version") >= 4,
        "schema version must include migration v4 (transactional_event_outbox)"
    );
    assert_eq!(store.latest_outbox_seq().expect("initial cursor"), 0);

    let a1 = store.create_agent("Nova").expect("agent 1");
    let a2 = store.create_agent("Orion").expect("agent 2");
    let (group, _) = store
        .create_group_thread(&[a1.id.clone(), a2.id.clone()])
        .expect("group thread");

    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
    )
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state.clone());

    // 1. Failed turn with unknown attachment must roll back without writing to event_outbox.
    let bad_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": group.id,
                        "message": "should fail",
                        "attachment_ids": ["att_missing_999"]
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    let seq_after_bad = state
        .sqlite_service()
        .expect("service")
        .submit(|s| s.latest_outbox_seq())
        .expect("submit")
        .await
        .expect("seq");
    assert_eq!(
        seq_after_bad, 0,
        "rolled-back turn must not leave any event in event_outbox"
    );

    // 2. DM turn persists message.user and turn.completed in event_outbox.
    let dm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": a1.id,
                        "message": "hello dm"
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(dm_resp.status(), StatusCode::OK);

    // 3. Group turn persists message.user, turn.accepted, and turn.completed in event_outbox.
    let grp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": group.id,
                        "message": "hello group"
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(grp_resp.status(), StatusCode::ACCEPTED);
    state.group_turn_queues().flush().await;

    // 4. Rename and delete group thread persist thread.updated and thread.deleted.
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/threads/{}", group.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "Renamed Circle" }).to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(patch_resp.status(), StatusCode::OK);

    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/threads/{}", group.id))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

    let outbox_events = state
        .sqlite_service()
        .expect("service")
        .submit(|s| s.list_outbox_events_after(0))
        .expect("submit")
        .await
        .expect("list outbox");
    let seqs: Vec<u64> = outbox_events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<u64>>());

    let kinds: Vec<&str> = outbox_events.iter().map(|e| e.event.wire_type()).collect();
    assert_eq!(
        kinds,
        vec![
            "message.user",
            "turn.completed",
            "message.user",
            "turn.accepted",
            "turn.completed",
            "thread.updated",
            "thread.deleted",
        ]
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Read SSE `data:` JSON frames (with optional `id:`) from the `/api/events` body stream.
async fn read_sse_events(
    body: Body,
    max_events: usize,
    timeout: Duration,
) -> Vec<(Option<String>, RuntimeEvent)> {
    let mut stream = body.into_data_stream();
    let mut buffer = String::new();
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;

    while out.len() < max_events && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining.min(Duration::from_millis(250)), stream.frame()).await
        {
            Ok(Some(Ok(frame))) => {
                if let Ok(data_ref) = frame.into_data() {
                    buffer.push_str(&String::from_utf8_lossy(&data_ref));
                    while let Some(idx) = buffer.find("\n\n") {
                        let raw_block = buffer[..idx].to_string();
                        buffer.drain(..idx + 2);
                        let mut event_id = None;
                        let mut data_lines = Vec::new();
                        for line in raw_block.lines() {
                            if let Some(rest) = line.strip_prefix("id:") {
                                event_id = Some(rest.trim().to_string());
                            } else if let Some(rest) = line.strip_prefix("data:") {
                                data_lines.push(rest.trim().to_string());
                            }
                        }
                        if !data_lines.is_empty() {
                            let joined = data_lines.join("\n");
                            if let Ok(ev) = serde_json::from_str::<RuntimeEvent>(&joined) {
                                out.push((event_id, ev));
                                if out.len() >= max_events {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    out
}

#[tokio::test]
async fn sse_replays_missed_outbox_events_and_emits_resync_required_on_lag_or_invalid_cursor() {
    let (dir, db_path) = temp_db_path("sse-resync");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Nova").expect("agent");

    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
    )
    .with_attached_sqlite_store(store);
    let _presence_task = spawn_presence_registry(&state);
    let app = store_api_test_router(state.clone());

    // Run one DM turn to populate outbox events (seq 1 = message.user, seq 2 = turn.completed).
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": agent.id,
                        "message": "first turn"
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);

    // Check ShellBootstrap and SSR HTML expose data-event-cursor="2".
    let cursor = state
        .sqlite_service()
        .expect("service")
        .submit(|s| s.latest_outbox_seq())
        .expect("submit")
        .await
        .expect("cursor");
    assert_eq!(cursor, 2);
    let bootstrap = ShellBootstrap {
        event_cursor: cursor,
        ..Default::default()
    };
    let html = cosmos_html(&bootstrap);
    assert!(
        html.contains(r#"data-event-cursor="2""#),
        "SSR cosmos root must render data-event-cursor=\"2\""
    );
    let ui_cosmos_resp = krewos_runtime::ui_routes::get_ui_cosmos(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(None),
    )
    .await;
    assert_eq!(ui_cosmos_resp.status(), StatusCode::OK);
    let ui_cosmos_bytes = ui_cosmos_resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let ui_cosmos_str = String::from_utf8_lossy(&ui_cosmos_bytes);
    assert!(
        ui_cosmos_str.contains(r#"data-event-cursor="2""#),
        "/ui/cosmos fragment must render data-event-cursor=\"2\""
    );

    // 1. Connect to /api/events?after=0 -> replays seq 1 (message.user) and seq 2 (turn.completed).
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/events?after=0")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("sse response");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let replayed = read_sse_events(sse_resp.into_body(), 2, Duration::from_secs(2)).await;
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0].0.as_deref(), Some("1"));
    assert!(matches!(replayed[0].1, RuntimeEvent::UserMessage(_)));
    assert_eq!(replayed[1].0.as_deref(), Some("2"));
    assert!(matches!(replayed[1].1, RuntimeEvent::TurnCompleted(_)));

    // 2. Connect with cursor ahead (?after=99) -> emits events.resync_required (cursor_ahead).
    let ahead_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/events?after=99")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("sse response");
    let ahead_events = read_sse_events(ahead_resp.into_body(), 1, Duration::from_secs(2)).await;
    assert_eq!(ahead_events.len(), 1);
    match &ahead_events[0].1 {
        RuntimeEvent::EventsResyncRequired(resync) => {
            assert_eq!(resync.reason, ResyncReason::CursorAhead);
            assert_eq!(resync.latest_cursor, 2);
        }
        other => panic!("expected EventsResyncRequired(CursorAhead), got {other:?}"),
    }

    // 3. Prune outbox row 1 and connect with ?after=0 -> emits events.resync_required (cursor_expired).
    state
        .sqlite_service()
        .expect("service")
        .submit(|s| s.prune_outbox_before_seq(2))
        .expect("submit")
        .await
        .expect("prune");
    let expired_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/events?after=0")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("sse response");
    let expired_events = read_sse_events(expired_resp.into_body(), 1, Duration::from_secs(2)).await;
    assert_eq!(expired_events.len(), 1);
    match &expired_events[0].1 {
        RuntimeEvent::EventsResyncRequired(resync) => {
            assert_eq!(resync.reason, ResyncReason::CursorExpired);
            assert_eq!(resync.skipped, 1);
            assert_eq!(resync.latest_cursor, 2);
        }
        other => panic!("expected EventsResyncRequired(CursorExpired), got {other:?}"),
    }

    // 4. Broadcast lag: open SSE stream, overflow the broadcast buffer (> RuntimeEventBus::CAPACITY events) before reading,
    // and verify the stream emits EventsResyncRequired(BroadcastLagged).
    let lag_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/events")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("sse response");
    for i in 0..(RuntimeEventBus::CAPACITY + 64) {
        state
            .event_bus()
            .publish(RuntimeEvent::MessageDelta(MessageDelta {
                conversation_id: agent.id.clone(),
                message_id: "m-lag".into(),
                parent_message_id: "u-lag".into(),
                delta: format!("{i}"),
                thread_id: None,
            }));
    }
    let lag_events = read_sse_events(lag_resp.into_body(), 5, Duration::from_secs(2)).await;
    let lagged = lag_events.iter().find_map(|(_, ev)| match ev {
        RuntimeEvent::EventsResyncRequired(r) => Some(r),
        _ => None,
    });
    let lagged = lagged.expect("expected EventsResyncRequired(BroadcastLagged) after overflow");
    assert_eq!(lagged.reason, ResyncReason::BroadcastLagged);
    assert!(lagged.skipped > 0);
    assert_eq!(lagged.latest_cursor, 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn outbox_replay_enforces_from_json_str_bounds_and_indexes_vault_agent_id() {
    use krewos_events::{MAX_RUNTIME_EVENT_JSON_BYTES, VaultEventStatus, VaultUpdated};

    let (dir, db_path) = temp_db_path("outbox-from-json-str");
    let store = SqliteStore::open(&db_path).expect("open store");
    store.migrate().expect("migrate");

    let recorded = store
        .record_outbox_event(RuntimeEvent::VaultUpdated(VaultUpdated {
            scope: "agent:nyx".into(),
            status: VaultEventStatus::Stored,
            thread_id: Some("thread-vault-1".into()),
        }))
        .expect("record vault outbox");
    assert_eq!(recorded.seq, 1);

    // Verify SQLite `event_outbox.agent_id` is indexed from `scope = "agent:nyx"`.
    let raw_conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
    let (event_type, thread_id, agent_id): (String, Option<String>, Option<String>) = raw_conn
        .query_row(
            "SELECT event_type, thread_id, agent_id FROM event_outbox WHERE seq = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("select outbox row");
    assert_eq!(event_type, "vault.updated");
    assert_eq!(thread_id.as_deref(), Some("thread-vault-1"));
    assert_eq!(agent_id.as_deref(), Some("nyx"));

    let replayed = store.list_outbox_events_after(0).expect("replay valid row");
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].event, recorded.event);

    // Inject an oversized payload (> MAX_RUNTIME_EVENT_JSON_BYTES) directly into SQLite and ensure
    // `list_outbox_events_after` fails closed via `RuntimeEvent::from_json_str`.
    let oversized_delta = "x".repeat(MAX_RUNTIME_EVENT_JSON_BYTES + 64);
    let oversized_json = format!(
        r#"{{"type":"message.delta","conversation_id":"nyx","message_id":"m1","parent_message_id":"u1","delta":"{oversized_delta}"}}"#
    );
    raw_conn
        .execute(
            "INSERT INTO event_outbox (event_type, thread_id, agent_id, payload_json, created_at) \
             VALUES ('message.delta', NULL, 'nyx', ?1, '2026-11-10T00:00:00Z')",
            [oversized_json],
        )
        .expect("insert oversized outbox row");
    drop(raw_conn);

    let err = store
        .outbox_replay_since(0)
        .expect_err("oversized outbox payload must be rejected by from_json_str");
    assert!(
        err.to_string().contains("runtime event JSON exceeds"),
        "expected size-cap error from RuntimeEvent::from_json_str, got: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}
