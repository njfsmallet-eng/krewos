//! Canonical `tool.start` must round-trip with AG-UI-aligned fields.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_tool_start_fixture() {
    assert_canonical_fixture_round_trip("tool.start.json");
}
