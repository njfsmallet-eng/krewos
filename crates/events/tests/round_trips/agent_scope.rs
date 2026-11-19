//! Per-agent scope on lifecycle events (`agent_id` / `thread_id`) and `presence.changed`.

use super::support::{assert_canonical_fixture_round_trip, load_fixture};
use krewos_events::{
    AgentState, AgentStatus, DmSent, EventsResyncRequired, MessageAttachment, MessageDelta,
    PermissionsEventStatus, PermissionsUpdated, Presence, PresenceChanged, ResyncReason,
    RoutineEventStatus, RoutineUpdated, RuntimeEvent, TerminalEventStatus, TerminalUpdated,
    ThreadDeleted, ThreadUpdated, ToolEnd, ToolRefused, ToolStart, TurnAccepted, TurnCompleted,
    UserMessage, UserMessageRemoved, VaultEventStatus, VaultUpdated,
};

#[test]
fn scoped_fixtures_round_trip() {
    for name in [
        "agent.status.scoped.json",
        "agent.status.dreaming.json",
        "agent.status.queued.json",
        "tool.start.scoped.json",
        "tool.end.scoped.json",
        "tool.refused.scoped.json",
        "message.delta.scoped.json",
        "presence.changed.json",
        "presence.changed.minimal.json",
    ] {
        assert_canonical_fixture_round_trip(name);
    }
}

#[test]
fn legacy_unscoped_fixtures_deserialize_without_scope() {
    let event: RuntimeEvent =
        serde_json::from_str(&load_fixture("agent.status.json")).expect("legacy agent.status");
    assert_eq!(event.agent_scope(), None);
    let event: RuntimeEvent =
        serde_json::from_str(&load_fixture("tool.start.json")).expect("legacy tool.start");
    assert_eq!(event.agent_scope(), None);
}

#[test]
fn presence_wire_names_are_snake_case_and_cover_every_variant() {
    let names: Vec<String> = Presence::ALL
        .iter()
        .map(|p| serde_json::to_value(p).expect("presence"))
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "idle",
            "queued",
            "thinking",
            "speaking",
            "tool",
            "awaiting_approval",
            "dreaming",
            "error"
        ]
    );
    for p in Presence::ALL {
        assert_eq!(serde_json::to_value(p).expect("presence"), p.as_str());
    }
}

fn every_variant() -> Vec<RuntimeEvent> {
    vec![
        RuntimeEvent::MessageDelta(MessageDelta {
            conversation_id: "nova".into(),
            message_id: "m".into(),
            delta: "d".into(),
            ..Default::default()
        }),
        RuntimeEvent::ToolStart(ToolStart {
            call_id: "c".into(),
            tool_name: "t".into(),
            ..Default::default()
        }),
        RuntimeEvent::ToolEnd(ToolEnd {
            call_id: "c".into(),
            ok: true,
            ..Default::default()
        }),
        RuntimeEvent::ToolRefused(ToolRefused {
            call_id: "c".into(),
            tool_name: "t".into(),
            ..Default::default()
        }),
        RuntimeEvent::AgentStatus(AgentStatus {
            state: AgentState::Running,
            ..Default::default()
        }),
        RuntimeEvent::ThreadUpdated(ThreadUpdated {
            id: "t".into(),
            title: "x".into(),
        }),
        RuntimeEvent::ThreadDeleted(ThreadDeleted { id: "t".into() }),
        RuntimeEvent::DmSent(DmSent {
            group_thread_id: "g".into(),
            agent_id: "a".into(),
            agent_name: "A".into(),
            dm_thread_id: "d".into(),
            preview: "p".into(),
        }),
        RuntimeEvent::TurnAccepted(TurnAccepted {
            thread_id: "t".into(),
            turn_id: "u".into(),
            queue_position: 0,
        }),
        RuntimeEvent::TurnCompleted(TurnCompleted {
            thread_id: "t".into(),
            turn_id: "u".into(),
            http_outcome: "completed".into(),
        }),
        RuntimeEvent::PresenceChanged(PresenceChanged {
            agent_id: "iris".into(),
            thread_id: None,
            presence: Presence::Idle,
            tool_name: None,
        }),
        RuntimeEvent::UserMessage(UserMessage {
            thread_id: "t".into(),
            message_id: "m".into(),
            body: "look".into(),
            created_at: "1.000000000Z".into(),
            attachments: vec![MessageAttachment {
                id: "att_1".into(),
                mime: "image/png".into(),
            }],
        }),
        RuntimeEvent::UserMessageRemoved(UserMessageRemoved {
            thread_id: "t".into(),
            message_id: "m".into(),
        }),
        RuntimeEvent::EventsResyncRequired(EventsResyncRequired {
            reason: ResyncReason::BroadcastLagged,
            skipped: 1,
            latest_cursor: 5,
        }),
        RuntimeEvent::RoutineUpdated(RoutineUpdated {
            routine_id: "routine-1".into(),
            status: RoutineEventStatus::Active,
        }),
        RuntimeEvent::VaultUpdated(VaultUpdated {
            scope: "agent:nova".into(),
            status: VaultEventStatus::Stored,
            thread_id: Some("circle-1".into()),
        }),
        RuntimeEvent::TerminalUpdated(TerminalUpdated {
            agent_id: "nova".into(),
            status: TerminalEventStatus::TabOpened,
            tab_id: Some("main".into()),
            exec_id: None,
            seq: None,
            chunk_b64: None,
        }),
        RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
            scope: "agent:nova".into(),
            status: PermissionsEventStatus::ApprovalRequested,
            thread_id: Some("circle-1".into()),
            approval_id: Some("appr-1".into()),
        }),
    ]
}

#[test]
fn with_agent_scope_sets_scope_on_lifecycle_variants_only() {
    for event in every_variant() {
        let before = event.clone();
        let scoped = event.with_agent_scope("nova", Some("circle-1"));
        match &before {
            RuntimeEvent::ToolStart(_)
            | RuntimeEvent::ToolEnd(_)
            | RuntimeEvent::ToolRefused(_)
            | RuntimeEvent::AgentStatus(_)
            | RuntimeEvent::MessageDelta(_) => {
                assert_eq!(
                    scoped.agent_scope(),
                    Some(("nova", Some("circle-1"))),
                    "{before:?}"
                );
            }
            RuntimeEvent::ThreadUpdated(_)
            | RuntimeEvent::ThreadDeleted(_)
            | RuntimeEvent::DmSent(_)
            | RuntimeEvent::TurnAccepted(_)
            | RuntimeEvent::TurnCompleted(_)
            | RuntimeEvent::PresenceChanged(_)
            | RuntimeEvent::UserMessage(_)
            | RuntimeEvent::UserMessageRemoved(_)
            | RuntimeEvent::EventsResyncRequired(_)
            | RuntimeEvent::RoutineUpdated(_)
            | RuntimeEvent::VaultUpdated(_)
            | RuntimeEvent::TerminalUpdated(_)
            | RuntimeEvent::PermissionsUpdated(_) => {
                assert_eq!(scoped, before, "unscoped variants pass through");
            }
        }
    }
}

#[test]
fn with_agent_scope_keeps_an_existing_thread_when_none_is_given() {
    let event = RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Idle,
        thread_id: Some("circle-9".into()),
        ..Default::default()
    })
    .with_agent_scope("rook", None);
    assert_eq!(event.agent_scope(), Some(("rook", Some("circle-9"))));
}

#[test]
fn message_delta_scope_agent_is_the_conversation_id() {
    let event = RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "nova".into(),
        ..Default::default()
    });
    assert_eq!(event.agent_scope(), Some(("nova", None)));
}

#[test]
fn empty_agent_or_thread_ids_are_normalized_in_agent_scope_and_with_agent_scope() {
    let blank_status = RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Idle,
        agent_id: Some(String::new()),
        thread_id: Some(String::new()),
        ..Default::default()
    });
    assert_eq!(blank_status.agent_scope(), None);

    let blank_thread = RuntimeEvent::ToolStart(ToolStart {
        call_id: "c1".into(),
        tool_name: "shell_exec".into(),
        agent_id: Some("nova".into()),
        thread_id: Some(String::new()),
        ..Default::default()
    });
    assert_eq!(blank_thread.agent_scope(), Some(("nova", None)));

    let default_delta = RuntimeEvent::MessageDelta(MessageDelta::default())
        .with_agent_scope("nova", Some("circle-1"));
    assert_eq!(
        default_delta.agent_scope(),
        Some(("nova", Some("circle-1")))
    );

    let existing_delta = RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "helios".into(),
        ..Default::default()
    })
    .with_agent_scope("nova", Some("circle-1"));
    assert_eq!(
        existing_delta.agent_scope(),
        Some(("helios", Some("circle-1")))
    );
}

#[test]
fn wire_type_and_outbox_metadata_match_serialized_tag_for_every_variant() {
    for event in every_variant() {
        let value = serde_json::to_value(&event).expect("serialize event");
        let expected_type = value["type"].as_str().expect("type tag string");
        assert_eq!(event.wire_type(), expected_type, "{event:?}");
        let (meta_type, meta_thread, meta_agent) = event.outbox_metadata();
        assert_eq!(meta_type, expected_type, "{event:?}");
        assert!(meta_thread.is_none_or(|t| !t.is_empty()), "{event:?}");
        assert!(meta_agent.is_none_or(|a| !a.is_empty()), "{event:?}");
    }

    let empty_delta = RuntimeEvent::MessageDelta(MessageDelta::default());
    assert_eq!(empty_delta.outbox_metadata(), ("message.delta", None, None));
}

#[test]
fn agent_state_and_resync_reason_wire_names_cover_every_variant() {
    let states: Vec<String> = AgentState::ALL
        .iter()
        .map(|s| serde_json::to_value(s).expect("state"))
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(states, ["idle", "running", "error", "dreaming", "queued"]);
    for state in AgentState::ALL {
        assert_eq!(serde_json::to_value(state).expect("state"), state.as_str());
    }

    let reasons: Vec<String> = ResyncReason::ALL
        .iter()
        .map(|r| serde_json::to_value(r).expect("reason"))
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        reasons,
        ["broadcast_lagged", "cursor_expired", "cursor_ahead"]
    );
    for reason in ResyncReason::ALL {
        assert_eq!(
            serde_json::to_value(reason).expect("reason"),
            reason.as_str()
        );
    }
}

#[test]
fn all_json_fixtures_in_directory_round_trip() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("read fixtures dir")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                path.file_name()?.to_str().map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    assert!(
        names.len() >= 29,
        "expected at least 29 canonical JSON fixtures, found {}",
        names.len()
    );
    for name in names {
        assert_canonical_fixture_round_trip(&name);
    }
}
