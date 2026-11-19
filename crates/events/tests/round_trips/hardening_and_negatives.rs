//! Negative and security-hardening tests for `krewos-events`:
//! - Strict schema (`#[serde(deny_unknown_fields)]` and forbidden `gateway.refuse` tag)
//! - Bounded envelope (`RuntimeEvent::from_json_str` / `MAX_RUNTIME_EVENT_JSON_BYTES`)
//! - Identifier byte & control-character bounds (`EVENT_ID_MAX_BYTES`) and attachment count cap (`MAX_USER_MESSAGE_ATTACHMENTS`)
//! - Whitespace / empty-string normalization on optional scope fields (`with_agent_scope`, `agent_scope`, `outbox_metadata`, serde)
//! - `VaultUpdated` `agent_id` extraction in `outbox_metadata`
//! - Closed status enums (`RoutineEventStatus`, `VaultEventStatus`, `TerminalEventStatus`)
//! - `Debug` redaction of `TerminalUpdated::chunk_b64`

use krewos_events::{
    AgentState, AgentStatus, EVENT_ID_MAX_BYTES, MAX_RUNTIME_EVENT_JSON_BYTES,
    MAX_USER_MESSAGE_ATTACHMENTS, PermissionsEventStatus, PermissionsUpdated, RoutineEventStatus,
    RoutineUpdated, RuntimeEvent, TerminalEventStatus, TerminalUpdated, VaultEventStatus,
    VaultUpdated,
};
use serde_json::json;

#[test]
fn rejects_forbidden_gateway_refuse_and_unknown_fields() {
    let gateway_refuse = json!({
        "type": "gateway.refuse",
        "call_id": "call-1",
        "tool_name": "shell_exec",
        "reason": "denied",
        "rule_id": "gateway.fail_closed"
    })
    .to_string();
    assert!(
        RuntimeEvent::from_json_str(&gateway_refuse).is_err(),
        "gateway.refuse must never deserialize"
    );

    for with_extra_field in [
        json!({
            "type": "thread.deleted",
            "id": "thread-1",
            "unexpected": true
        }),
        json!({
            "type": "tool.start",
            "call_id": "c1",
            "tool_name": "shell_exec",
            "arguments": {},
            "injected_key": "evil"
        }),
        json!({
            "type": "message.user",
            "thread_id": "t1",
            "message_id": "m1",
            "body": "hi",
            "created_at": "1.0Z",
            "attachments": [{ "id": "att_1", "mime": "image/png", "extra": 1 }]
        }),
    ] {
        assert!(
            RuntimeEvent::from_json_str(&with_extra_field.to_string()).is_err(),
            "must reject unknown fields in {with_extra_field}"
        );
    }
}

#[test]
fn enforces_envelope_id_and_attachment_bounds_on_deserialization() {
    let oversized_envelope = format!(
        r#"{{"type":"message.delta","conversation_id":"nova","message_id":"m1","parent_message_id":"","delta":"{}"}}"#,
        "x".repeat(MAX_RUNTIME_EVENT_JSON_BYTES + 1)
    );
    assert!(
        RuntimeEvent::from_json_str(&oversized_envelope).is_err(),
        "must reject JSON envelope exceeding MAX_RUNTIME_EVENT_JSON_BYTES"
    );

    let oversized_id = json!({
        "type": "thread.deleted",
        "id": "a".repeat(EVENT_ID_MAX_BYTES + 1)
    })
    .to_string();
    assert!(
        serde_json::from_str::<RuntimeEvent>(&oversized_id).is_err(),
        "must reject identifier exceeding EVENT_ID_MAX_BYTES"
    );

    let control_char_id = json!({
        "type": "thread.deleted",
        "id": "thread\0evil"
    })
    .to_string();
    assert!(
        serde_json::from_str::<RuntimeEvent>(&control_char_id).is_err(),
        "must reject identifier containing control characters"
    );

    let too_many_attachments = json!({
        "type": "message.user",
        "thread_id": "t1",
        "message_id": "m1",
        "body": "photos",
        "created_at": "1.0Z",
        "attachments": (0..=MAX_USER_MESSAGE_ATTACHMENTS)
            .map(|i| json!({ "id": format!("att_{i}"), "mime": "image/png" }))
            .collect::<Vec<_>>()
    })
    .to_string();
    assert!(
        serde_json::from_str::<RuntimeEvent>(&too_many_attachments).is_err(),
        "must reject attachments exceeding MAX_USER_MESSAGE_ATTACHMENTS"
    );
}

#[test]
fn normalizes_blank_optional_scope_fields_across_serde_and_builders() {
    let wire_blank = json!({
        "type": "agent.status",
        "state": "idle",
        "detail": "turn_done",
        "agent_id": "  nova  ",
        "thread_id": "   "
    })
    .to_string();
    let parsed = RuntimeEvent::from_json_str(&wire_blank).expect("valid status");
    assert_eq!(parsed.agent_scope(), Some(("nova", None)));
    match &parsed {
        RuntimeEvent::AgentStatus(s) => {
            assert_eq!(s.agent_id.as_deref(), Some("nova"));
            assert_eq!(
                s.thread_id, None,
                "blank thread_id must deserialize to None"
            );
        }
        other => panic!("unexpected variant {other:?}"),
    }

    let stale_blank = RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Idle,
        detail: "turn_done".into(),
        agent_id: Some("   ".into()),
        thread_id: Some(String::new()),
    })
    .with_agent_scope("  nova ", Some("   "));
    match &stale_blank {
        RuntimeEvent::AgentStatus(s) => {
            assert_eq!(s.agent_id.as_deref(), Some("nova"));
            assert_eq!(
                s.thread_id, None,
                "with_agent_scope must scrub pre-existing Some(\"\") when thread_id is blank"
            );
        }
        other => panic!("unexpected variant {other:?}"),
    }

    let direct_blank = RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Idle,
        detail: "turn_done".into(),
        agent_id: Some("   ".into()),
        thread_id: Some(String::new()),
    });
    let serialized = serde_json::to_value(&direct_blank).expect("serialize");
    assert!(serialized.get("agent_id").is_none(), "{serialized}");
    assert!(serialized.get("thread_id").is_none(), "{serialized}");
    assert_eq!(direct_blank.outbox_metadata(), ("agent.status", None, None));
}

#[test]
fn vault_updated_outbox_metadata_extracts_agent_id_from_agent_scope() {
    let scoped = RuntimeEvent::VaultUpdated(VaultUpdated {
        scope: "agent:helios".into(),
        status: VaultEventStatus::Stored,
        thread_id: Some("circle-1".into()),
    });
    assert_eq!(
        scoped.outbox_metadata(),
        ("vault.updated", Some("circle-1"), Some("helios"))
    );

    let blank_suffix = RuntimeEvent::VaultUpdated(VaultUpdated {
        scope: "agent:   ".into(),
        status: VaultEventStatus::Deleted,
        thread_id: None,
    });
    assert_eq!(
        blank_suffix.outbox_metadata(),
        ("vault.updated", None, None)
    );

    let perm_scoped = RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
        scope: "agent:helios".into(),
        status: PermissionsEventStatus::ApprovalRequested,
        thread_id: Some("circle-1".into()),
        approval_id: Some("appr-1".into()),
    });
    assert_eq!(
        perm_scoped.outbox_metadata(),
        ("permissions.updated", Some("circle-1"), Some("helios"))
    );

    let perm_global = RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
        scope: "global".into(),
        status: PermissionsEventStatus::RuleSaved,
        thread_id: None,
        approval_id: None,
    });
    assert_eq!(
        perm_global.outbox_metadata(),
        ("permissions.updated", None, None)
    );
}

#[test]
fn closed_status_enums_round_trip_and_reject_unknown_statuses() {
    for status in RoutineEventStatus::ALL {
        let ev = RuntimeEvent::RoutineUpdated(RoutineUpdated {
            routine_id: "r1".into(),
            status,
        });
        let val = serde_json::to_value(&ev).expect("serialize routine");
        assert_eq!(val["status"], status.as_str());
        let back: RuntimeEvent = serde_json::from_value(val).expect("deserialize routine");
        assert_eq!(back, ev);
    }

    for status in VaultEventStatus::ALL {
        let ev = RuntimeEvent::VaultUpdated(VaultUpdated {
            scope: "agent:nova".into(),
            status,
            thread_id: None,
        });
        let val = serde_json::to_value(&ev).expect("serialize vault");
        assert_eq!(val["status"], status.as_str());
        let back: RuntimeEvent = serde_json::from_value(val).expect("deserialize vault");
        assert_eq!(back, ev);
    }

    for status in TerminalEventStatus::ALL {
        let ev = RuntimeEvent::TerminalUpdated(TerminalUpdated {
            agent_id: "nova".into(),
            status,
            tab_id: Some("main".into()),
            exec_id: None,
            seq: Some(1),
            chunk_b64: None,
        });
        let val = serde_json::to_value(&ev).expect("serialize terminal");
        assert_eq!(val["status"], status.as_str());
        let back: RuntimeEvent = serde_json::from_value(val).expect("deserialize terminal");
        assert_eq!(back, ev);
    }

    for status in PermissionsEventStatus::ALL {
        assert_eq!(
            PermissionsEventStatus::from_wire_str(status.as_str()),
            Some(status)
        );
        let ev = RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
            scope: "agent:nova".into(),
            status,
            thread_id: None,
            approval_id: None,
        });
        let val = serde_json::to_value(&ev).expect("serialize permissions");
        assert_eq!(val["status"], status.as_str());
        let back: RuntimeEvent = serde_json::from_value(val).expect("deserialize permissions");
        assert_eq!(back, ev);
    }

    for bad_status in [
        json!({ "type": "routine.updated", "routine_id": "r1", "status": "unknown" }),
        json!({ "type": "vault.updated", "scope": "agent:nova", "status": "leaked" }),
        json!({ "type": "terminal.updated", "agent_id": "nova", "status": "tab_open" }),
        json!({ "type": "permissions.updated", "scope": "agent:nova", "status": "bypassed" }),
        json!({ "type": "permissions.updated", "scope": "agent:nova", "status": "posture_changed" }),
    ] {
        assert!(
            serde_json::from_value::<RuntimeEvent>(bad_status.clone()).is_err(),
            "must reject unknown status in {bad_status}"
        );
    }
}

#[test]
fn terminal_updated_debug_redacts_pty_chunk_payload() {
    let secret_b64 = "c3VwZXItc2VjcmV0LXB0eS10b2tlbg==";
    let ev = RuntimeEvent::TerminalUpdated(TerminalUpdated {
        agent_id: "nova".into(),
        status: TerminalEventStatus::PtyOutput,
        tab_id: Some("main".into()),
        exec_id: None,
        seq: Some(7),
        chunk_b64: Some(secret_b64.into()),
    });
    let dbg_text = format!("{ev:?}");
    assert!(
        !dbg_text.contains(secret_b64),
        "Debug formatting must never expose raw chunk_b64: {dbg_text}"
    );
    assert!(
        dbg_text.contains("redacted"),
        "Debug formatting should indicate redaction: {dbg_text}"
    );
}
