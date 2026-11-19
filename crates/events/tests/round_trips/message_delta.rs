//! Canonical `message.delta` must round-trip with AG-UI-aligned fields.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_message_delta_fixture() {
    assert_canonical_fixture_round_trip("message.delta.json");
}
