//! Canonical `vault.updated` round-trip test.

use krewos_events::{RuntimeEvent, VaultEventStatus, VaultUpdated};

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_vault_updated_fixture() {
    assert_canonical_fixture_round_trip("vault.updated.json");
}

#[test]
fn vault_updated_constructs_and_serializes_type() {
    let event = RuntimeEvent::VaultUpdated(VaultUpdated {
        scope: "agent:helios".into(),
        status: VaultEventStatus::Stored,
        thread_id: None,
    });
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!(json["type"], "vault.updated");
    assert_eq!(json["scope"], "agent:helios");
    assert_eq!(json["status"], "stored");
    assert!(json.get("thread_id").is_none());
}
