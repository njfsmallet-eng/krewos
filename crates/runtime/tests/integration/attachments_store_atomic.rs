//! Store-level atomic attach (no HTTP pre-check): the single
//! `UPDATE … WHERE id IN (…) AND message_id IS NULL` + rows-affected check must roll back the
//! user insert whenever any id is already attached, unknown, or duplicated.

use krewos_runtime::store::{MessageRole, SqliteStore, StoreError};

struct Fixture {
    dir: std::path::PathBuf,
    store: SqliteStore,
    thread_id: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture(label: &str) -> Fixture {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-att-store-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = SqliteStore::open(dir.join("store.sqlite")).unwrap();
    store.migrate().unwrap();
    let a = store.create_agent("Ada").unwrap();
    let b = store.create_agent("Bob").unwrap();
    let (group, _) = store.create_group_thread(&[a.id, b.id]).unwrap();
    Fixture {
        dir,
        store,
        thread_id: group.id,
    }
}

fn att(store: &SqliteStore, id: &str) -> String {
    store.insert_attachment(id, "image/png", 4).unwrap();
    id.to_string()
}

fn user_rows(f: &Fixture) -> usize {
    f.store
        .list_messages_for_thread(&f.thread_id)
        .unwrap()
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .count()
}

fn owner(f: &Fixture, id: &str) -> Option<String> {
    f.store.get_attachment(id).unwrap().unwrap().message_id
}

#[test]
fn already_attached_id_rolls_back_the_user_insert() {
    let f = fixture("attached");
    let taken = att(&f.store, "att_00000000000000000000000001");
    let first = f
        .store
        .append_user_message_with_attachments(&f.thread_id, "first", std::slice::from_ref(&taken))
        .unwrap();
    assert_eq!(owner(&f, &taken).as_deref(), Some(first.id.as_str()));

    let err = f.store.append_user_message_with_attachments(
        &f.thread_id,
        "steal",
        std::slice::from_ref(&taken),
    );
    assert!(err.is_err(), "{err:?}");
    assert_eq!(user_rows(&f), 1, "the second user row was rolled back");
    assert_eq!(
        owner(&f, &taken).as_deref(),
        Some(first.id.as_str()),
        "not stolen"
    );
}

#[test]
fn mix_of_free_and_attached_ids_rolls_back_and_the_free_one_stays_null() {
    let f = fixture("mix");
    let taken = att(&f.store, "att_00000000000000000000000002");
    let free = att(&f.store, "att_00000000000000000000000003");
    let first = f
        .store
        .append_user_message_with_attachments(&f.thread_id, "first", std::slice::from_ref(&taken))
        .unwrap();

    let err = f.store.append_user_message_with_attachments(
        &f.thread_id,
        "mixed",
        &[free.clone(), taken.clone()],
    );
    assert!(err.is_err(), "{err:?}");
    assert_eq!(user_rows(&f), 1);
    assert_eq!(owner(&f, &free), None, "partial claim rolled back");
    assert_eq!(owner(&f, &taken).as_deref(), Some(first.id.as_str()));
}

#[test]
fn unknown_and_duplicate_ids_are_rejected_without_a_user_row() {
    let f = fixture("dup");
    let free = att(&f.store, "att_00000000000000000000000004");
    for ids in [
        vec![free.clone(), free.clone()],
        vec!["att_0000000000000000000000NOPE".to_string()],
    ] {
        let err = f
            .store
            .append_user_message_with_attachments(&f.thread_id, "x", &ids);
        assert!(err.is_err(), "{ids:?}: {err:?}");
    }
    assert_eq!(user_rows(&f), 0);
    assert_eq!(owner(&f, &free), None);
}

#[test]
fn claim_failures_are_typed_store_errors() {
    let f = fixture("typed");
    let free = att(&f.store, "att_00000000000000000000000005");
    let err = f.store.append_user_message_with_attachments(
        &f.thread_id,
        "dup",
        &[free.clone(), free.clone()],
    );
    assert!(matches!(err, Err(StoreError::UnknownAttachment)), "{err:?}");
}

#[test]
fn the_store_itself_refuses_more_than_six_images_per_message() {
    let f = fixture("seven");
    let ids: Vec<String> = (10..17)
        .map(|n| att(&f.store, &format!("att_000000000000000000000000{n}")))
        .collect();
    let err = f
        .store
        .append_user_message_with_attachments(&f.thread_id, "seven", &ids);
    assert!(
        matches!(err, Err(StoreError::TooManyAttachments { max: 6 })),
        "{err:?}"
    );
    assert_eq!(user_rows(&f), 0);
    assert!(ids.iter().all(|id| owner(&f, id).is_none()));
}

#[test]
fn a_dm_user_and_reply_pair_attaches_the_user_images() {
    let f = fixture("dm-pair");
    let agent = f.store.create_agent("Cy").unwrap();
    let dm = f.store.create_thread(&agent.id).unwrap();
    let png = att(&f.store, "att_00000000000000000000000020");
    let (user, _reply) = f
        .store
        .append_turn_messages_for_agent_with_attachments(
            &agent.id,
            &dm.id,
            "look",
            "seen",
            std::slice::from_ref(&png),
        )
        .unwrap();
    assert_eq!(owner(&f, &png).as_deref(), Some(user.id.as_str()));
}
