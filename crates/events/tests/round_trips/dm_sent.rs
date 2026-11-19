//! Canonical `dm.sent` serde round-trip.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn dm_sent_fixture_round_trip() {
    assert_canonical_fixture_round_trip("dm.sent.json");
}
