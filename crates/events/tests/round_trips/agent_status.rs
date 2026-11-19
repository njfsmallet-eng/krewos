//! Canonical `agent.status` must round-trip with AG-UI-aligned fields.

use super::support::{assert_canonical_fixture_round_trip, load_fixture};
use krewos_events::{AgentState, RuntimeEvent};

#[test]
fn round_trip_agent_status_fixture() {
    assert_canonical_fixture_round_trip("agent.status.json");
}

#[test]
fn agent_status_error_and_idle_fixtures_round_trip() {
    for (name, expected) in [
        ("agent.status.error.json", AgentState::Error),
        ("agent.status.idle.json", AgentState::Idle),
    ] {
        assert_canonical_fixture_round_trip(name);
        let event: RuntimeEvent = serde_json::from_str(&load_fixture(name)).expect(name);
        match event {
            RuntimeEvent::AgentStatus(status) => assert_eq!(status.state, expected, "{name}"),
            other => panic!("{name}: expected agent.status, got {other:?}"),
        }
    }
}
