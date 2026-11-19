//! Canonical `message.user` serde round-trip.

use super::support::{assert_canonical_fixture_round_trip, load_fixture};
use krewos_events::{RuntimeEvent, UserMessage};

#[test]
fn user_message_with_attachments_fixture_round_trip() {
    assert_canonical_fixture_round_trip("message.user.json");
}

#[test]
fn user_message_without_attachments_fixture_round_trip() {
    assert_canonical_fixture_round_trip("message.user.no_attachments.json");
    let event: RuntimeEvent =
        serde_json::from_str(&load_fixture("message.user.no_attachments.json"))
            .expect("message.user without attachments");
    assert!(matches!(
        &event,
        RuntimeEvent::UserMessage(UserMessage { attachments, .. }) if attachments.is_empty()
    ));
}

#[test]
fn user_message_omits_empty_attachments_on_serialize() {
    let event = RuntimeEvent::UserMessage(UserMessage {
        thread_id: "thread-1".into(),
        message_id: "turn-msg-8-0".into(),
        body: "hello".into(),
        created_at: "1791936000.000000000Z".into(),
        attachments: Vec::new(),
    });
    let value = serde_json::to_value(&event).expect("serialize message.user");
    assert!(
        value.get("attachments").is_none(),
        "empty attachments must be omitted: {value}"
    );
}

#[test]
fn user_message_removed_fixture_round_trip() {
    assert_canonical_fixture_round_trip("message.user_removed.json");
}
