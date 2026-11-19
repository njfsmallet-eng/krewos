//! Canonical `permissions.updated` and `awaiting_approval` round-trip tests.

use krewos_events::{PermissionsEventStatus, PermissionsUpdated, RuntimeEvent};

use super::support::assert_canonical_fixture_round_trip;

#[test]
fn round_trip_permissions_updated_fixture() {
    assert_canonical_fixture_round_trip("permissions.updated.json");
    assert_canonical_fixture_round_trip("presence.changed.awaiting_approval.json");
}

#[test]
fn permissions_updated_constructs_and_serializes_type() {
    let event = RuntimeEvent::PermissionsUpdated(PermissionsUpdated {
        scope: "agent:helios".into(),
        status: PermissionsEventStatus::WorkspaceEditReverted,
        thread_id: None,
        approval_id: None,
    });
    let json = serde_json::to_value(&event).expect("serialize");
    assert_eq!(json["type"], "permissions.updated");
    assert_eq!(json["scope"], "agent:helios");
    assert_eq!(json["status"], "workspace_edit_reverted");
    assert!(json.get("thread_id").is_none());
    assert!(json.get("approval_id").is_none());
}
