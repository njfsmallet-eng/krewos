//! Canonical `tool.end` must round-trip with AG-UI-aligned fields.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_tool_end_fixture() {
    assert_canonical_fixture_round_trip("tool.end.json");
}
