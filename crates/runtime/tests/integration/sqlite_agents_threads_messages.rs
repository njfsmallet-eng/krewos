//! SQLite persistence for agents, threads, and messages.
//!
//! BYOK / MCP server secrets / grant tokens are **not** persisted as plaintext in the DB schema
//! (settings encryption or out of scope). Fail-closed when the database is unavailable — no partial writes.
//! No new [`krewos_events::RuntimeEvent`] discriminants.
//!
//! CRUD round-trip, ordered lists, fail-closed writes (no partial rows),
//! Transactional `append_turn_messages` rollback, FK/not-found `create_thread`, schema/seed secret audit.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use krewos_runtime::store::{
    Message, MessageRole, SqliteStore, StoreError, UNAVAILABLE_FAIL_CLOSED_DETAIL, schema_sql,
};

const FORBIDDEN_SCHEMA_SUBSTRINGS: &[&str] = &[
    "api_key",
    "api-key",
    "byok",
    "bearer",
    "authorization",
    "mcp_secret",
    "server_secret",
    "grant_token",
    "openrouter",
    "sk-",
];

const FORBIDDEN_SEED_LITERALS: &[&str] = &[
    "krewos-red-byok-secret",
    "krewos-red-mcp-transport-secret",
    "sk-live",
    "sk-test",
];

fn sql_without_line_comments(sql: &str) -> String {
    sql.lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-red-store-{label}-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open temp sqlite");
    store.migrate().expect("migrate schema");
    store
}

fn assert_store_fail_closed(err: &StoreError) {
    assert!(
        matches!(err, StoreError::Unavailable | StoreError::FailClosed { .. }),
        "store must fail-closed, got {err:?}"
    );
}

fn seed_agent_and_thread(path: &PathBuf, agent_id: &str, thread_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed open");
    conn.execute_batch(schema_sql()).expect("seed schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Seed Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("seed agent");
    conn.execute(
        "INSERT INTO threads (id, agent_id, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![thread_id, agent_id, "2026-01-01T00:00:01Z"],
    )
    .expect("seed thread");
}

#[test]
fn open_missing_parent_fail_closed_without_database_file() {
    let base = crate::test_temp_dir().join(format!(
        "krewos-red-store-missing-parent-{}",
        std::process::id()
    ));
    let db_path = base.join("nested").join("store.sqlite");
    assert!(
        !db_path.parent().expect("parent").exists(),
        "parent must not exist before open"
    );

    let err = SqliteStore::open(&db_path).expect_err("missing parent must fail closed");
    assert_eq!(err, StoreError::Unavailable);
    assert!(
        !db_path.exists(),
        "fail-closed open must not create a database file when parent path is missing"
    );
}

#[test]
fn create_agent_thread_message_round_trip() {
    let store = open_migrated("round-trip");

    let agent = store
        .create_agent("Research Bot")
        .expect("create_agent must persist");
    assert_eq!(agent.name, "Research Bot");
    assert!(!agent.id.is_empty());

    let loaded = store
        .get_agent(&agent.id)
        .expect("get_agent must load persisted row");
    assert_eq!(loaded, agent);

    let thread = store
        .create_thread(&agent.id)
        .expect("create_thread must persist");
    assert_eq!(thread.agent_id.as_deref(), Some(agent.id.as_str()));

    let user = store
        .append_message(&thread.id, MessageRole::User, "hello sqlite")
        .expect("append user message");
    assert_eq!(user.thread_id, thread.id);
    assert_eq!(user.role, MessageRole::User);
    assert_eq!(user.body, "hello sqlite");

    let assistant = store
        .append_message(&thread.id, MessageRole::Assistant, "ack")
        .expect("append assistant message");
    assert_eq!(assistant.role, MessageRole::Assistant);

    let messages = store
        .list_messages_for_thread(&thread.id)
        .expect("list messages");
    assert_eq!(messages, vec![user, assistant]);
}

#[test]
fn list_group_threads_for_agent_excludes_private_dm() {
    let store = open_migrated("list-group-threads");
    let a = store.create_agent("A").expect("agent a");
    let b = store.create_agent("B").expect("agent b");
    let c = store.create_agent("C").expect("agent c");

    let _dm = store.create_thread(&b.id).expect("dm for b");

    let (g1, _) = store
        .create_group_thread(&[a.id.clone(), c.id.clone()])
        .expect("group 1");
    let (g2, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group 2");

    let listed = store
        .list_group_threads_for_agent(&b.id)
        .expect("list group threads for b");
    assert_eq!(listed.len(), 1, "b is member of g2 only");
    assert_eq!(listed[0].id, g2.id);

    let all_for_b = store
        .list_threads_for_agent(&b.id)
        .expect("audit list includes dm + groups");
    assert_eq!(all_for_b.len(), 2);
    assert_eq!(all_for_b[0].id, _dm.id);
    assert_eq!(all_for_b[1].id, g2.id);

    let listed_a = store
        .list_group_threads_for_agent(&a.id)
        .expect("list group threads for a");
    assert_eq!(listed_a.len(), 2);
    assert_eq!(listed_a[0].id, g1.id);
    assert_eq!(listed_a[1].id, g2.id);
}

#[test]
fn second_create_thread_for_same_agent_fails() {
    let store = open_migrated("one-dm");
    let agent = store.create_agent("Solo").expect("agent");
    store.create_thread(&agent.id).expect("first dm");
    let err = store
        .create_thread(&agent.id)
        .expect_err("second dm must fail");
    assert!(
        matches!(err, StoreError::BadRequest { .. }),
        "expected BadRequest, got {err:?}"
    );
}

#[test]
fn find_or_create_agent_owned_thread_is_idempotent() {
    let store = open_migrated("find-or-create-dm");
    let agent = store.create_agent("Dup").expect("agent");
    let t1 = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("first");
    let t2 = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("second");
    assert_eq!(t1.id, t2.id);
    assert_eq!(
        store
            .count_threads_for_agent(&agent.id)
            .expect("count owned agent threads"),
        1
    );
}

#[test]
#[cfg(unix)]
fn write_when_database_read_only_fail_closed_without_partial_thread() {
    let path = temp_db_path("readonly");
    {
        let conn = rusqlite::Connection::open(&path).expect("seed open");
        conn.execute_batch(schema_sql()).expect("seed schema");
        conn.execute_batch(include_str!("../fixtures/store_seed.sql"))
            .expect("seed agent row");
    }

    let store = SqliteStore::open(&path).expect("open seeded db");
    let agent_id = "agent-red-seed";

    let mut perms = fs::metadata(&path).expect("meta").permissions();
    perms.set_mode(0o444);
    fs::set_permissions(&path, perms.clone()).expect("chmod read-only");

    let err = store
        .create_thread(agent_id)
        .expect_err("write on read-only DB must fail closed");
    assert_eq!(
        err,
        StoreError::FailClosed {
            detail: UNAVAILABLE_FAIL_CLOSED_DETAIL.into(),
        }
    );

    perms.set_mode(0o644);
    fs::set_permissions(&path, perms).expect("chmod writable for verification");

    let reopened = SqliteStore::open(&path).expect("reopen");
    assert_eq!(
        reopened.count_threads_for_agent(agent_id).expect("count"),
        0,
        "fail-closed write must not leave a partial thread row"
    );
    let agent = reopened
        .get_agent(agent_id)
        .expect("seeded agent row must remain readable after fail-closed write");
    assert_eq!(agent.name, "Seed Agent");
}

#[test]
fn former_fault_sentinels_are_ordinary_message_content() {
    let store = open_migrated("ordinary-former-sentinels");
    let agent = store.create_agent("Ordinary Content").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    for (user, assistant) in [
        ("user turn body", "assistant turn body"),
        ("krewos-red-ingress-append-fail", "normal answer"),
    ] {
        let pair = store.append_turn_messages(&thread.id, user, assistant);
        assert!(
            pair.is_ok(),
            "message content must not inject a fault: {pair:?}"
        );
    }
    assert_eq!(
        store.count_messages_for_thread(&thread.id).expect("count"),
        4
    );
}

#[test]
fn append_turn_messages_rolls_back_on_mid_turn_failure() {
    let path = temp_db_path("append-turn-rollback");
    let agent_id = "agent-red-turn";
    let thread_id = "thread-red-turn";
    seed_agent_and_thread(&path, agent_id, thread_id);

    let store = SqliteStore::open(&path).expect("open seeded db");
    store.test_seam_fail_turn_transaction();
    let err = store
        .append_turn_messages(thread_id, "user turn body", "assistant turn body")
        .expect_err("mid-turn failure must fail-closed");
    assert_store_fail_closed(&err);
    assert_eq!(
        err,
        StoreError::FailClosed {
            detail: UNAVAILABLE_FAIL_CLOSED_DETAIL.into(),
        }
    );

    assert_eq!(
        store
            .count_messages_for_thread(thread_id)
            .expect("count messages"),
        0,
        "append_turn_messages must roll back the full turn — no user-only / partial messages"
    );
}

#[test]
fn append_turn_messages_lists_user_before_assistant_after_many_prior_turn_ids() {
    let store = open_migrated("append-turn-user-first");
    let agent = store
        .create_agent("Lexical Order Agent")
        .expect("create agent");

    let thread = store
        .find_or_create_agent_owned_thread(&agent.id)
        .expect("canonical dm");
    for i in 0..12 {
        store
            .append_turn_messages(
                &thread.id,
                &format!("user burn {i}"),
                &format!("assistant burn {i}"),
            )
            .expect("burn prior turn-msg sequence ids");
    }

    store
        .append_turn_messages(&thread.id, "final user", "final assistant")
        .expect("final append");
    let listed = store
        .list_messages_for_thread(&thread.id)
        .expect("list messages for thread");
    assert_eq!(
        listed.len(),
        26,
        "12 burn turns + final turn on canonical DM"
    );
    let last_two = &listed[listed.len() - 2..];
    assert_eq!(
        last_two[0].role,
        MessageRole::User,
        "user message must list before assistant (created_at/id stable order)"
    );
    assert_eq!(last_two[0].body, "final user");
    assert_eq!(last_two[1].role, MessageRole::Assistant);
    assert_eq!(last_two[1].body, "final assistant");
}

#[test]
fn create_thread_unknown_agent_id_fails_without_orphan_thread_row() {
    let store = open_migrated("create-thread-fk");
    let unknown_agent = "agent-does-not-exist";

    let err = store
        .create_thread(unknown_agent)
        .expect_err("unknown agent_id must not create a thread");
    assert_eq!(
        err,
        StoreError::NotFound {
            entity: format!("agent:{unknown_agent}"),
        }
    );

    assert_eq!(
        store.count_all_threads().expect("count threads"),
        0,
        "create_thread must not leave an orphan thread row when agent_id is unknown"
    );
}

#[test]
fn list_messages_for_thread_orders_by_created_at_then_id() {
    let path = temp_db_path("list-messages-order");
    let agent_id = "agent-red-msg-order";
    let thread_id = "thread-red-msg-order";
    seed_agent_and_thread(&path, agent_id, thread_id);

    {
        let conn = rusqlite::Connection::open(&path).expect("seed messages");
        conn.execute(
            "INSERT INTO messages (id, thread_id, role, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "msg-order-b",
                thread_id,
                "user",
                "second by timestamp",
                "2026-01-01T00:00:02Z",
            ],
        )
        .expect("seed msg b");
        conn.execute(
            "INSERT INTO messages (id, thread_id, role, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "msg-order-a",
                thread_id,
                "assistant",
                "first by timestamp",
                "2026-01-01T00:00:01Z",
            ],
        )
        .expect("seed msg a");
        conn.execute(
            "INSERT INTO messages (id, thread_id, role, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "msg-order-c",
                thread_id,
                "system",
                "tie-break on id",
                "2026-01-01T00:00:02Z",
            ],
        )
        .expect("seed msg c");
    }

    let expected = vec![
        Message {
            id: "msg-order-a".into(),
            thread_id: thread_id.into(),
            role: MessageRole::Assistant,
            body: "first by timestamp".into(),
            created_at: "2026-01-01T00:00:01Z".into(),
            agent_id: None,
            turn_status: None,
        },
        Message {
            id: "msg-order-b".into(),
            thread_id: thread_id.into(),
            role: MessageRole::User,
            body: "second by timestamp".into(),
            created_at: "2026-01-01T00:00:02Z".into(),
            agent_id: None,
            turn_status: None,
        },
        Message {
            id: "msg-order-c".into(),
            thread_id: thread_id.into(),
            role: MessageRole::System,
            body: "tie-break on id".into(),
            created_at: "2026-01-01T00:00:02Z".into(),
            agent_id: None,
            turn_status: None,
        },
    ];

    let store = SqliteStore::open(&path).expect("open seeded db");
    let listed = store
        .list_messages_for_thread(thread_id)
        .expect("list messages for thread");
    assert_eq!(
        listed, expected,
        "messages must be ordered by created_at then id (stable list contract)"
    );
}

#[test]
fn group_canal_assistant_rows_list_in_wake_slot_order_when_persisted_out_of_order() {
    let store = open_migrated("group-canal-slot-order");
    let agent_a = store.create_agent("Agent A").expect("agent a");
    let agent_b = store.create_agent("Agent B").expect("agent b");
    let (thread, _) = store
        .create_group_thread(&[agent_a.id.clone(), agent_b.id.clone()])
        .expect("group");
    let user = store
        .append_user_message(&thread.id, "hello group")
        .expect("user");
    let thread_id = thread.id.as_str();
    let agent_a = agent_a.id.as_str();
    let agent_b = agent_b.id.as_str();
    let mut cursor = Some(user.created_at.clone());
    let (id_a, ts_a) = SqliteStore::allocate_group_canal_message_slot(&mut cursor);
    let (id_b, ts_b) = SqliteStore::allocate_group_canal_message_slot(&mut cursor);
    assert!(
        ts_a < ts_b,
        "wake slot timestamps must increase: {ts_a} vs {ts_b}"
    );

    store
        .append_group_assistant_message_with_id(
            thread_id,
            agent_b,
            "peer pm first on wire",
            Some(&id_b),
            Some(&ts_b),
        )
        .expect("persist b");
    store
        .append_group_assistant_message_with_id(
            thread_id,
            agent_a,
            "opening poster second on wire",
            Some(&id_a),
            Some(&ts_a),
        )
        .expect("persist a");

    let assistants: Vec<_> = store
        .list_messages_for_thread(thread_id)
        .expect("list")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(assistants.len(), 2);
    assert_eq!(
        assistants[0].id,
        id_a,
        "list order must follow wake slot order (opening poster before peer PM), got {:?}",
        assistants
            .iter()
            .map(|m| (&m.id, &m.body))
            .collect::<Vec<_>>()
    );
    assert_eq!(assistants[1].id, id_b);
}

#[test]
fn next_id_resumes_after_store_reopen() {
    let path = temp_db_path("id-resume-reopen");
    let (thread_id, first_message_id) = {
        let store = SqliteStore::open(&path).expect("open");
        store.migrate().expect("migrate");
        let alice = store.create_agent("Alice").expect("alice");
        let bob = store.create_agent("Bob").expect("bob");
        let (group, _) = store
            .create_group_thread(&[alice.id.clone(), bob.id.clone()])
            .expect("group");
        let first = store
            .append_user_message(&group.id, "before restart")
            .expect("append user");
        (group.id, first.id)
    };
    let store = SqliteStore::open(&path).expect("reopen");
    store.migrate().expect("migrate re-seed");
    let second = store
        .append_user_message(&thread_id, "after restart")
        .expect("append after reopen must not collide on msg-* ids");
    assert_ne!(
        second.id, first_message_id,
        "reopened store must allocate a fresh message id"
    );
    let new_suffix = second
        .id
        .strip_prefix("msg-")
        .and_then(|s| s.parse::<u64>().ok());
    let prior_suffix = first_message_id
        .strip_prefix("msg-")
        .and_then(|s| s.parse::<u64>().ok());
    if let (Some(a), Some(b)) = (new_suffix, prior_suffix) {
        assert!(a > b, "new id suffix must be greater than prior row");
    }
}

#[test]
fn schema_and_seed_fixtures_contain_no_byok_or_mcp_plaintext_secrets() {
    let ddl = sql_without_line_comments(schema_sql());
    let ddl_lower = ddl.to_ascii_lowercase();
    for token in FORBIDDEN_SCHEMA_SUBSTRINGS {
        assert!(
            !ddl_lower.contains(token),
            "schema.sql must not reference plaintext secret column/token `{token}`"
        );
    }

    let seed = sql_without_line_comments(include_str!("../fixtures/store_seed.sql"));
    let seed_lower = seed.to_ascii_lowercase();
    for token in FORBIDDEN_SCHEMA_SUBSTRINGS {
        assert!(
            !seed_lower.contains(token),
            "store_red_seed.sql must not reference `{token}`"
        );
    }
    for literal in FORBIDDEN_SEED_LITERALS {
        assert!(
            !seed.contains(literal),
            "store_red_seed.sql must not embed secret-like literal `{literal}`"
        );
    }

    let migrated = open_migrated("schema-audit");
    migrated.migrate().expect("idempotent migrate");
}

#[test]
fn a_settled_canal_post_closes_the_ticks_its_wake_stamped() {
    let mut cursor = Some("100.000000000Z".to_string());
    let (_, slot) = SqliteStore::allocate_group_canal_message_slot(&mut cursor);
    assert_eq!(slot, "100.000000001Z");
    assert_eq!(
        SqliteStore::settle_group_canal_message_slot(&slot, &mut cursor),
        slot,
        "a wake that stamped nothing posts on its slot"
    );

    let (_, slot) = SqliteStore::allocate_group_canal_message_slot(&mut cursor);
    let whisper = SqliteStore::next_canal_instant(cursor.as_deref().expect("cursor"));
    cursor = Some(whisper.clone());
    let post = SqliteStore::settle_group_canal_message_slot(&slot, &mut cursor);
    assert_eq!(
        (slot.as_str(), whisper.as_str()),
        ("100.000000002Z", "100.000000003Z")
    );
    assert_eq!(
        post, "100.000000004Z",
        "the post follows its wake's whisper"
    );
    assert_eq!(cursor.as_deref(), Some(post.as_str()));

    let (_, next_slot) = SqliteStore::allocate_group_canal_message_slot(&mut cursor);
    assert_eq!(
        next_slot, "100.000000005Z",
        "the next wake starts after the post"
    );
}
