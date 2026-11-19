//! Peer inbox deterministic compile lane + orchestration `delivered` bookkeeping.

use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    PeerInboxCompileInput, STUB_PEER_INBOX_SUMMARY_PREFIX, compile_turn_messages_with_compaction,
    peer_inbox_summary_system_content,
};
use std::collections::HashMap;

fn open_store(label: &str) -> SqliteStore {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-peer-compile-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("store.sqlite");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    store
}

#[test]
fn peer_compaction_summary_hides_watermarked_bodies() {
    let store = open_store("watermark");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id;
    let old_id = store
        .insert_agent_peer_message(&canal_id, &morgan.id, &jordan.id, "old secret", false)
        .expect("peer old");
    let _new_id = store
        .insert_agent_peer_message(&canal_id, &morgan.id, &jordan.id, "new secret", false)
        .expect("peer new");
    store
        .update_peer_inbox_compaction(
            &canal_id,
            &jordan.id,
            &format!("{STUB_PEER_INBOX_SUMMARY_PREFIX}1"),
            &old_id,
        )
        .expect("compact");

    let rows = store
        .list_peer_inbox_for_recipient(&canal_id, &jordan.id)
        .expect("list");
    let compaction = store
        .get_peer_inbox_compaction(&canal_id, &jordan.id)
        .expect("get");
    let peer = PeerInboxCompileInput {
        compaction,
        all_rows: rows,
        from_agent_names: HashMap::from([
            (morgan.id.clone(), "Morgan".into()),
            (jordan.id.clone(), "Jordan".into()),
        ]),
        now_unix_secs: None,
    };
    let compiled = compile_turn_messages_with_compaction(
        None,
        None,
        &[],
        "hello",
        None,
        None,
        None,
        Some(&peer),
    );
    assert!(
        compiled.iter().any(|m| m.content
            == peer_inbox_summary_system_content(&format!("{STUB_PEER_INBOX_SUMMARY_PREFIX}1"))),
        "peer summary must be present"
    );
    assert!(
        !compiled.iter().any(|m| m.content.contains("old secret")),
        "watermarked peer body must not appear in tail"
    );
    assert!(
        compiled.iter().any(|m| m.content.contains("new secret")),
        "post-watermark peer body must appear"
    );
}
