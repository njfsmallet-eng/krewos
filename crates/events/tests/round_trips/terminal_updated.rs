//! Canonical `terminal.updated` round-trip test.

use krewos_events::{RuntimeEvent, TerminalEventStatus, TerminalUpdated};

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_terminal_updated_fixture() {
    assert_canonical_fixture_round_trip("terminal.updated.json");
}

#[test]
fn terminal_updated_constructs_and_serializes_type() {
    let event = RuntimeEvent::TerminalUpdated(TerminalUpdated {
        agent_id: "helios".into(),
        status: TerminalEventStatus::TabOpened,
        tab_id: Some("main".into()),
        exec_id: None,
        seq: None,
        chunk_b64: None,
    });
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!(json["type"], "terminal.updated");
    assert_eq!(json["agent_id"], "helios");
    assert_eq!(json["status"], "tab_opened");
    assert_eq!(json["tab_id"], "main");
    assert!(json.get("exec_id").is_none());
}
