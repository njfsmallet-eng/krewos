//! Canonical `turn.accepted` / `turn.completed` serde round-trips.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn turn_accepted_fixture_round_trip() {
    assert_canonical_fixture_round_trip("turn.accepted.json");
}

#[test]
fn turn_completed_fixture_round_trip() {
    assert_canonical_fixture_round_trip("turn.completed.json");
}
