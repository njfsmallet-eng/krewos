//! Canonical `tool.refused` must round-trip for gateway refuse/audit visibility.

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_tool_refused_fixture() {
    assert_canonical_fixture_round_trip("tool.refused.json");
}
