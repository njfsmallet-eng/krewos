//! Canonical `events.resync_required` serde round-trips.

use krewos_events::{EventsResyncRequired, ResyncReason, RuntimeEvent};

use super::support::{assert_canonical_fixture_round_trip, assert_event_round_trip};

#[test]
fn events_resync_required_broadcast_lagged_fixture_round_trip() {
    assert_canonical_fixture_round_trip("events.resync_required.json");
}

#[test]
fn events_resync_required_cursor_expired_fixture_round_trip() {
    assert_canonical_fixture_round_trip("events.resync_required.cursor_expired.json");
}

#[test]
fn events_resync_required_cursor_ahead_round_trip() {
    let event = RuntimeEvent::EventsResyncRequired(EventsResyncRequired {
        reason: ResyncReason::CursorAhead,
        skipped: 0,
        latest_cursor: 7,
    });
    assert_event_round_trip(&event);
}
