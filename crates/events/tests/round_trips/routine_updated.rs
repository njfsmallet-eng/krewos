//! Canonical `routine.updated` round-trip test.

use krewos_events::{RoutineEventStatus, RoutineUpdated, RuntimeEvent};

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_routine_updated_fixture() {
    assert_canonical_fixture_round_trip("routine.updated.json");
}

#[test]
fn routine_updated_constructs_and_serializes_type() {
    let event = RuntimeEvent::RoutineUpdated(RoutineUpdated {
        routine_id: "routine-42".into(),
        status: RoutineEventStatus::Paused,
    });
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!(json["type"], "routine.updated");
    assert_eq!(json["routine_id"], "routine-42");
    assert_eq!(json["status"], "paused");
}
