//! Canonical `thread.updated` must round-trip.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_thread_updated_fixture() {
    assert_canonical_fixture_round_trip("thread.updated.json");
}
