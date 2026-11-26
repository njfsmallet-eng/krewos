//! Per-agent memory load and compile order (memory is written by dreams only).
//! Do not `println` or assert with full MEMORY bodies (CI hygiene).

use std::fs;

use krewos_runtime::store::{Message, MessageRole, ThreadCompactionState};
use krewos_runtime::{
    AGENT_MEMORY_MAX_CHARS, AGENT_MEMORY_SYSTEM_PREFIX, COMPILED_MESSAGES_MAX_CHARS,
    KREWOS_DATA_DIR_ENV, agent_memory_file_path, agent_memory_system_content,
    compile_turn_messages, compile_turn_messages_with_compaction, data_dir_env_test_serial_guard,
    load_agent_memory, thread_summary_system_content, write_agent_memory,
};

fn msg(id: &str, role: MessageRole, body: &str) -> Message {
    Message {
        id: id.into(),
        thread_id: "t1".into(),
        role,
        body: body.into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        agent_id: None,
        turn_status: None,
    }
}

fn with_data_dir<F: FnOnce(&std::path::Path)>(f: F) {
    let _guard = data_dir_env_test_serial_guard();
    let dir = crate::test_temp_dir().join(format!(
        "krewos-slice3-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    let previous = std::env::var(KREWOS_DATA_DIR_ENV).ok();
    unsafe {
        std::env::set_var(KREWOS_DATA_DIR_ENV, dir.to_string_lossy().as_ref());
    }
    f(&dir);
    let _ = fs::remove_dir_all(&dir);
    match previous {
        Some(prev) => unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, prev) },
        None => unsafe { std::env::remove_var(KREWOS_DATA_DIR_ENV) },
    }
}

const MEMORY_FIXTURE_TEXT: &str = "fixture-memory-v1";

#[test]
fn missing_memory_file_loads_empty() {
    with_data_dir(|_| {
        assert_eq!(load_agent_memory("agent-a"), "");
    });
}

#[test]
fn load_prefix_truncates_at_8k_chars() {
    with_data_dir(|_| {
        let agent_id = "agent-truncate";
        let long = "z".repeat(AGENT_MEMORY_MAX_CHARS + 500);
        write_agent_memory(agent_id, &long).expect("write");
        let loaded = load_agent_memory(agent_id);
        assert_eq!(loaded.chars().count(), AGENT_MEMORY_MAX_CHARS);
        assert!(loaded.starts_with('z'));
    });
}

#[test]
fn missing_or_empty_memory_omits_system_message() {
    let compiled = compile_turn_messages(None, None, &[], "user-only");
    assert_eq!(compiled.len(), 1);
    assert!(
        !compiled
            .iter()
            .any(|m| m.content.starts_with(AGENT_MEMORY_SYSTEM_PREFIX)),
    );
}

#[test]
fn compile_48k_budget_counts_prefixed_agent_memory_system() {
    let memory_body = "n".repeat(COMPILED_MESSAGES_MAX_CHARS.saturating_sub(1_000));
    let padded = "p".repeat(1_200);
    let history = vec![msg("m1", MessageRole::User, &padded)];
    let compiled = compile_turn_messages_with_compaction(
        None,
        Some(&memory_body),
        &history,
        "tail",
        None,
        None,
        None,
        None,
    );
    let chars: usize = compiled.iter().map(|m| m.content.len()).sum();
    assert!(chars <= COMPILED_MESSAGES_MAX_CHARS);
    assert!(
        compiled
            .iter()
            .any(|m| m.content == agent_memory_system_content(&memory_body)),
    );
    assert!(!compiled.iter().any(|m| m.content == padded));
}

#[test]
fn compile_order_skill_memory_summary_tail() {
    let history = vec![
        msg("m0", MessageRole::User, "before"),
        msg("m1", MessageRole::Assistant, "mid"),
        msg("m2", MessageRole::User, "after"),
    ];
    let compaction = ThreadCompactionState {
        summary: "thread facts".into(),
        summary_through_id: Some("m0".into()),
    };
    let compiled = compile_turn_messages_with_compaction(
        Some("skill-body"),
        Some("remembers cats"),
        &history,
        "latest-user",
        Some(&compaction),
        None,
        None,
        None,
    );
    assert_eq!(compiled.len(), 6);
    assert_eq!(compiled[0].role, "system");
    assert_eq!(compiled[0].content, "skill-body");
    assert_eq!(compiled[1].role, "system");
    assert_eq!(
        compiled[1].content,
        agent_memory_system_content("remembers cats")
    );
    assert_eq!(compiled[2].role, "system");
    assert_eq!(
        compiled[2].content,
        thread_summary_system_content("thread facts")
    );
    assert_eq!(compiled.last().unwrap().content, "latest-user");
}

#[test]
fn agent_memory_path_under_data_dir_agents() {
    with_data_dir(|_| {
        let path = agent_memory_file_path("my-agent");
        assert!(
            path.to_string_lossy()
                .replace('\\', "/")
                .contains("agents/my-agent/MEMORY.md")
        );
        write_agent_memory("my-agent", MEMORY_FIXTURE_TEXT).expect("write");
        assert!(path.is_file());
        let raw = fs::read_to_string(path).expect("read");
        assert_eq!(raw, MEMORY_FIXTURE_TEXT);
    });
}

#[test]
fn agent_memory_system_prefix_constant() {
    assert_eq!(AGENT_MEMORY_SYSTEM_PREFIX, "Agent memory:\n");
}
