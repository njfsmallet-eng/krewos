//! Shared helpers for serde round-trip tests (red → green → refactor).

use krewos_events::RuntimeEvent;

/// Serialize `event` to JSON and deserialize back; asserts equality.
pub fn assert_event_round_trip(event: &RuntimeEvent) {
    let json = serde_json::to_string(event).expect("serialize event");
    let back: RuntimeEvent = serde_json::from_str(&json).expect("deserialize event");
    assert_eq!(*event, back);
}

/// Load a fixture from `crates/events/tests/fixtures/`.
pub fn load_fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name);
    std::fs::read_to_string(&path).expect("read fixture")
}

/// Canonical AG-UI-style fixture: deserialize → serialize → JSON must match fixture exactly.
pub fn assert_canonical_fixture_round_trip(fixture_name: &str) {
    let json = load_fixture(fixture_name);
    let expected: serde_json::Value =
        serde_json::from_str(&json).expect("fixture must be valid JSON");
    let event: RuntimeEvent =
        serde_json::from_str(&json).expect("fixture must deserialize into RuntimeEvent");
    assert_event_round_trip(&event);
    let round: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&event).expect("serialize event"))
            .expect("serialized event must be valid JSON");
    assert_eq!(
        expected, round,
        "serde round-trip must preserve canonical fixture fields for {}",
        fixture_name
    );
}
