//! Server-side presence: the registry turns scoped lifecycle events into `presence.changed`
//! transitions and in-flight drafts, which SSR renders and the UI applies verbatim.

use std::time::Duration;

use futures::StreamExt;
use krewos_events::{
    AgentState, AgentStatus, MessageDelta, PermissionsEventStatus, PermissionsUpdated, Presence,
    PresenceChanged, RuntimeEvent, ThreadUpdated, ToolEnd, ToolRefused, ToolStart, TurnCompleted,
};
use krewos_runtime::presence_registry::{AgentPresence, Draft, PresenceRegistry, reduce};
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, spawn_presence_registry};

const CANAL: &str = "thread-canal";

fn status(state: AgentState) -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state,
        ..Default::default()
    })
    .with_agent_scope("nova", Some(CANAL))
}

fn delta(message_id: &str, text: &str) -> RuntimeEvent {
    RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "nova".into(),
        message_id: message_id.into(),
        parent_message_id: "u1".into(),
        delta: text.into(),
        thread_id: Some(CANAL.into()),
    })
}

fn tool_start(name: &str) -> RuntimeEvent {
    RuntimeEvent::ToolStart(ToolStart {
        call_id: "c1".into(),
        tool_name: name.into(),
        ..Default::default()
    })
    .with_agent_scope("nova", Some(CANAL))
}

fn presence(p: Presence) -> AgentPresence {
    AgentPresence {
        presence: p,
        thread_id: Some(CANAL.into()),
        tool_name: None,
    }
}

#[test]
fn every_scoped_lifecycle_event_reduces_to_one_presence() {
    let idle = AgentPresence::default();
    let cases = [
        (status(AgentState::Running), Presence::Thinking),
        (status(AgentState::Idle), Presence::Idle),
        (status(AgentState::Error), Presence::Error),
        (status(AgentState::Dreaming), Presence::Dreaming),
        (status(AgentState::Queued), Presence::Queued),
        (delta("m1", "Hi"), Presence::Speaking),
        (
            RuntimeEvent::ToolEnd(ToolEnd::default()).with_agent_scope("nova", Some(CANAL)),
            Presence::Thinking,
        ),
        (
            RuntimeEvent::ToolRefused(ToolRefused::default()).with_agent_scope("nova", Some(CANAL)),
            Presence::Thinking,
        ),
    ];
    for (event, expected) in cases {
        assert_eq!(reduce(&idle, &event), Some(presence(expected)), "{event:?}");
    }
    assert_eq!(
        reduce(&idle, &tool_start("memory_write")),
        Some(AgentPresence {
            tool_name: Some("memory_write".into()),
            ..presence(Presence::Tool)
        })
    );
}

#[test]
fn unscoped_and_non_lifecycle_events_change_nothing() {
    let idle = AgentPresence::default();
    for event in [
        RuntimeEvent::AgentStatus(AgentStatus {
            state: AgentState::Running,
            ..Default::default()
        }),
        RuntimeEvent::ThreadUpdated(ThreadUpdated {
            id: CANAL.into(),
            title: "t".into(),
        }),
        RuntimeEvent::TurnCompleted(TurnCompleted {
            thread_id: CANAL.into(),
            turn_id: "t1".into(),
            http_outcome: "ok".into(),
        }),
        RuntimeEvent::PresenceChanged(PresenceChanged {
            agent_id: "nova".into(),
            thread_id: None,
            presence: Presence::Speaking,
            tool_name: None,
        }),
    ] {
        assert_eq!(reduce(&idle, &event), None, "{event:?}");
    }
    let registry = PresenceRegistry::default();
    assert_eq!(
        registry.observe(&RuntimeEvent::ToolStart(ToolStart::default())),
        None
    );
    assert!(registry.snapshot().agents.is_empty());
}

#[test]
fn transitions_publish_once_and_repeats_are_silent() {
    let registry = PresenceRegistry::default();
    let changed = registry.observe(&status(AgentState::Running));
    assert_eq!(
        changed,
        Some(PresenceChanged {
            agent_id: "nova".into(),
            thread_id: Some(CANAL.into()),
            presence: Presence::Thinking,
            tool_name: None,
        })
    );
    assert_eq!(registry.observe(&status(AgentState::Running)), None);
    assert!(registry.observe(&delta("m1", "Hel")).is_some());
    assert_eq!(registry.observe(&delta("m1", "lo")), None, "still speaking");
    assert_eq!(
        registry
            .observe(&tool_start("memory_write"))
            .map(|c| c.tool_name),
        Some(Some("memory_write".into()))
    );
    assert_eq!(
        registry
            .observe(&tool_start("web_search"))
            .map(|c| c.tool_name),
        Some(Some("web_search".into())),
        "another tool is a new fact"
    );
}

#[test]
fn deltas_build_the_draft_and_idle_clears_it() {
    let registry = PresenceRegistry::default();
    registry.observe(&status(AgentState::Running));
    registry.observe(&delta("m1", "Half "));
    registry.observe(&delta("m1", "a sent"));
    assert_eq!(
        registry.snapshot().drafts,
        vec![Draft {
            agent_id: "nova".into(),
            thread_id: Some(CANAL.into()),
            message_id: "m1".into(),
            text: "Half a sent".into(),
        }]
    );
    assert_eq!(
        registry.snapshot().agents.get("nova").map(|p| p.presence),
        Some(Presence::Speaking)
    );

    registry.observe(&delta("m2", "Fresh"));
    assert_eq!(
        registry.snapshot().drafts[0].text,
        "Fresh",
        "a new message id starts a new draft"
    );

    registry.observe(&status(AgentState::Idle));
    assert!(registry.snapshot().drafts.is_empty());
    assert_eq!(
        registry.snapshot().agents.get("nova").map(|p| p.presence),
        Some(Presence::Idle)
    );
}

#[test]
fn error_and_turn_completed_clear_drafts() {
    let registry = PresenceRegistry::default();
    registry.observe(&delta("m1", "partial"));
    registry.observe(&status(AgentState::Error));
    assert!(registry.snapshot().drafts.is_empty());

    registry.observe(&delta("m2", "again"));
    registry.observe(&RuntimeEvent::TurnCompleted(TurnCompleted {
        thread_id: CANAL.into(),
        turn_id: "t1".into(),
        http_outcome: "ok".into(),
    }));
    assert!(registry.snapshot().drafts.is_empty());
}

#[tokio::test]
async fn spawned_registry_publishes_presence_changed_on_the_bus() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let mut events = Box::pin(state.event_bus().subscribe());
    let _task = spawn_presence_registry(&state);

    state.event_bus().publish(status(AgentState::Running));
    let changed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(event) = events.next().await {
            if let RuntimeEvent::PresenceChanged(changed) = event {
                return Some(changed);
            }
        }
        None
    })
    .await
    .expect("presence.changed within budget")
    .expect("bus open");
    assert_eq!(changed.presence, Presence::Thinking);
    assert_eq!(
        state
            .presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .map(|p| p.presence),
        Some(Presence::Thinking)
    );
}

#[test]
fn awaiting_approval_survives_execution_scope_drop_until_resolved() {
    let bus = RuntimeEventBus::new();
    bus.enable_presence_broadcast();
    {
        let scope = bus.begin_execution("nova", Some(CANAL));
        scope.publish(tool_start("shell_exec"));
        assert_eq!(
            bus.presence_registry()
                .snapshot()
                .agents
                .get("nova")
                .map(|p| p.presence),
            Some(Presence::Tool)
        );
        bus.publish(RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
            scope: "agent:nova".into(),
            status: PermissionsEventStatus::ApprovalRequested,
            thread_id: Some(CANAL.into()),
            approval_id: Some("appr-1".into()),
        }));
        assert_eq!(
            bus.presence_registry()
                .snapshot()
                .agents
                .get("nova")
                .map(|p| p.presence),
            Some(Presence::AwaitingApproval)
        );
    }
    assert_eq!(
        bus.presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .map(|p| p.presence),
        Some(Presence::AwaitingApproval),
        "dropping ExecutionPresenceScope when parked must preserve awaiting_approval"
    );

    bus.publish(RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
        scope: "agent:nova".into(),
        status: PermissionsEventStatus::ApprovalApproved,
        thread_id: Some(CANAL.into()),
        approval_id: Some("appr-1".into()),
    }));
    assert_eq!(
        bus.presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .map(|p| p.presence),
        Some(Presence::Idle)
    );
}

#[test]
fn cross_thread_execution_restores_awaiting_approval_presence_until_card_resolved() {
    let bus = RuntimeEventBus::new();
    bus.enable_presence_broadcast();

    // Nova parks awaiting approval in CANAL (`appr-circle-1`).
    {
        let scope = bus.begin_execution("nova", Some(CANAL));
        scope.publish(tool_start("shell_exec"));
        bus.publish(RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
            scope: "agent:nova".into(),
            status: PermissionsEventStatus::ApprovalRequested,
            thread_id: Some(CANAL.into()),
            approval_id: Some("appr-circle-1".into()),
        }));
    }
    assert_eq!(
        bus.presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .cloned(),
        Some(AgentPresence {
            presence: Presence::AwaitingApproval,
            thread_id: Some(CANAL.into()),
            tool_name: None,
        })
    );

    // Operator chats with Nova in another thread (`dm-nova`) without touching `appr-circle-1`.
    {
        let dm_scope = bus.begin_execution("nova", Some("dm-nova"));
        dm_scope.publish(status(AgentState::Running).with_agent_scope("nova", Some("dm-nova")));
        assert_eq!(
            bus.presence_registry()
                .snapshot()
                .agents
                .get("nova")
                .map(|p| (p.presence, p.thread_id.as_deref())),
            Some((Presence::Thinking, Some("dm-nova")))
        );
        dm_scope.publish(delta("m-dm", "hi from dm").with_agent_scope("nova", Some("dm-nova")));
        assert_eq!(
            bus.presence_registry()
                .snapshot()
                .agents
                .get("nova")
                .map(|p| (p.presence, p.thread_id.as_deref())),
            Some((Presence::Speaking, Some("dm-nova")))
        );
    }

    // Once `dm-nova` finishes, Nova still has `appr-circle-1` pending on CANAL so Presence MUST
    // return to `AwaitingApproval` on CANAL instead of `Idle`.
    assert_eq!(
        bus.presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .cloned(),
        Some(AgentPresence {
            presence: Presence::AwaitingApproval,
            thread_id: Some(CANAL.into()),
            tool_name: None,
        }),
        "finishing an execution on another thread must restore awaiting_approval while a card remains pending"
    );

    // Resolving `appr-circle-1` finally transitions Nova to `Idle`.
    bus.publish(RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
        scope: "agent:nova".into(),
        status: PermissionsEventStatus::ApprovalRejected,
        thread_id: Some(CANAL.into()),
        approval_id: Some("appr-circle-1".into()),
    }));
    assert_eq!(
        bus.presence_registry()
            .snapshot()
            .agents
            .get("nova")
            .map(|p| p.presence),
        Some(Presence::Idle)
    );
}
