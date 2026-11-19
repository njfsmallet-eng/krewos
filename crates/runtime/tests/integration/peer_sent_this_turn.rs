//! Outbound peer PMs of the acting agent: store lookup since the current user message and the
//! Compile line that keeps later wakes of the same turn from resending them.

use krewos_runtime::store::SqliteStore;
use krewos_runtime::{PEER_SENT_THIS_TURN_SYSTEM_PREFIX, sent_peer_messages_system_content};
use std::collections::HashMap;

fn open_store(label: &str) -> SqliteStore {
    let dir =
        crate::test_temp_dir().join(format!("krewos-peer-sent-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

#[test]
fn sent_since_lists_only_the_senders_pms_from_the_cutoff_on() {
    let store = open_store("since");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let riley = store.create_agent("Riley").expect("riley");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone(), riley.id.clone()])
        .expect("group");
    store
        .insert_agent_peer_message(&thread.id, &morgan.id, &jordan.id, "to jordan", false)
        .expect("pm 1");
    store
        .insert_agent_peer_message(&thread.id, &morgan.id, &riley.id, "to riley", true)
        .expect("pm 2");
    store
        .insert_agent_peer_message(&thread.id, &jordan.id, &morgan.id, "reply", false)
        .expect("pm 3");

    let all = store
        .list_whispers_sent_since(&thread.id, &morgan.id, "0.000000000Z")
        .expect("list");
    let bodies: Vec<&str> = all.iter().map(|w| w.body.as_str()).collect();
    assert_eq!(
        bodies,
        vec!["to jordan", "to riley"],
        "sender-scoped, oldest first"
    );
    assert!(all.iter().all(|w| w.from_agent_id == morgan.id));

    let none = store
        .list_whispers_sent_since(&thread.id, &morgan.id, "9999999999.000000000Z")
        .expect("list");
    assert!(
        none.is_empty(),
        "PMs before the cutoff belong to earlier turns"
    );
}

#[test]
fn sent_line_names_recipients_and_is_absent_when_nothing_was_sent() {
    let store = open_store("render");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    store
        .insert_agent_peer_message(&thread.id, &morgan.id, &jordan.id, "ping", false)
        .expect("pm");
    let sent = store
        .list_whispers_sent_since(&thread.id, &morgan.id, "0.000000000Z")
        .expect("list");
    let names = HashMap::from([(jordan.id.clone(), "Jordan".to_string())]);

    assert_eq!(
        sent_peer_messages_system_content(&sent, &names).as_deref(),
        Some(format!("{PEER_SENT_THIS_TURN_SYSTEM_PREFIX}- to Jordan: ping").as_str())
    );
    assert_eq!(sent_peer_messages_system_content(&[], &names), None);
}
