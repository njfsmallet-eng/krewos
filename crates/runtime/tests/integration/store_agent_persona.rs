//! Agent profile in the store: title, description, and persona traits (seed = agent id).

use std::path::PathBuf;

use krewos_runtime::store::{AgentProfilePatch, NewAgentProfile, SqliteStore, StoreError};
use krewos_web::persona::{AGENT_TITLE_MAX_CHARS, Persona, PersonaTraits};
use serde_json::json;

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-store-persona-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn store(label: &str) -> SqliteStore {
    let store = SqliteStore::open(temp_db_path(label)).expect("open");
    store.migrate().expect("migrate");
    store
}

fn traits(hue: u16, energy: u8, warmth: u8, rigor: u8) -> PersonaTraits {
    serde_json::from_value(json!({
        "hue": hue, "energy": energy, "warmth": warmth, "rigor": rigor
    }))
    .expect("valid traits")
}

#[test]
fn full_profile_round_trips_through_get_and_list() {
    let store = store("round-trip");
    let chosen = traits(210, 80, 35, 90);
    let created = store
        .create_agent_with_profile(
            "Nova",
            NewAgentProfile {
                title: "Cartographer".into(),
                description: "Maps unknown codebases.".into(),
                traits: Some(chosen),
            },
        )
        .expect("create");
    assert_eq!(created.id, "nova");
    assert_eq!(created.title, "Cartographer");
    assert_eq!(created.description, "Maps unknown codebases.");
    assert_eq!(created.persona, Persona::new("nova", chosen));

    assert_eq!(store.get_agent("nova").expect("get"), created);
    assert_eq!(store.list_agents().expect("list"), vec![created]);
}

#[test]
fn name_only_create_gets_a_persona_derived_from_its_id() {
    let store = store("derived");
    let agent = store.create_agent("Rook").expect("create");
    assert_eq!(agent.title, "");
    assert_eq!(agent.description, "");
    assert_eq!(agent.persona, Persona::derived_from_seed("rook"));
}

#[test]
fn profile_patch_keeps_the_name_and_the_seed() {
    let store = store("profile-patch");
    let created = store
        .create_agent_with_profile(
            "Iris",
            NewAgentProfile {
                title: "Archivist".into(),
                description: String::new(),
                traits: Some(traits(10, 20, 30, 40)),
            },
        )
        .expect("create");

    let patched = store
        .update_agent_profile(
            "iris",
            AgentProfilePatch {
                description: Some("Keeps every thread.".into()),
                traits: Some(traits(300, 20, 30, 40)),
                ..Default::default()
            },
        )
        .expect("patch");
    assert_eq!(patched.name, "Iris", "the name is fixed at genesis");
    assert_eq!(patched.title, "Archivist", "unpatched fields are kept");
    assert_eq!(patched.description, "Keeps every thread.");
    assert_eq!(patched.persona.seed(), created.persona.seed());
    assert_eq!(patched.persona.hue().get(), 300);
}

#[test]
fn over_long_profile_text_is_rejected_without_writing() {
    let store = store("caps");
    let too_long = "t".repeat(AGENT_TITLE_MAX_CHARS + 1);
    let err = store
        .create_agent_with_profile(
            "Vex",
            NewAgentProfile {
                title: too_long.clone(),
                ..Default::default()
            },
        )
        .expect_err("title cap");
    assert!(matches!(err, StoreError::BadRequest { .. }));
    assert!(store.list_agents().expect("list").is_empty());

    store.create_agent("Vex").expect("create");
    let err = store
        .update_agent_profile(
            "vex",
            AgentProfilePatch {
                title: Some(too_long),
                ..Default::default()
            },
        )
        .expect_err("title cap on patch");
    assert!(matches!(err, StoreError::BadRequest { .. }));
    assert_eq!(store.get_agent("vex").expect("get").title, "");
}

#[test]
fn empty_patch_and_unknown_agent_are_rejected() {
    let store = store("empty-patch");
    store.create_agent("Kai").expect("create");
    assert!(matches!(
        store.update_agent_profile("kai", AgentProfilePatch::default()),
        Err(StoreError::BadRequest { .. })
    ));
    assert!(matches!(
        store.update_agent_profile(
            "ghost",
            AgentProfilePatch {
                title: Some("x".into()),
                ..Default::default()
            }
        ),
        Err(StoreError::NotFound { .. })
    ));
}

#[test]
fn legacy_three_column_agents_table_migrates_idempotently() {
    let path = temp_db_path("legacy");
    {
        let conn = rusqlite::Connection::open(&path).expect("legacy db");
        conn.execute_batch(
            "CREATE TABLE agents (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, created_at TEXT NOT NULL);
             INSERT INTO agents (id, name, created_at) VALUES ('old-bot', 'Old Bot', '2025-01-01T00:00:00Z');",
        )
        .expect("legacy schema");
    }
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("first migrate");
    store.migrate().expect("second migrate is a no-op");
    let agent = store.get_agent("old-bot").expect("legacy agent");
    assert_eq!(agent.name, "Old Bot");
    assert_eq!(agent.title, "");
    assert_eq!(agent.persona, Persona::derived_from_seed("old-bot"));
}

#[test]
fn the_store_has_no_crew_cap() {
    let store = store("crew-unbounded");
    for i in 0..40 {
        store
            .create_agent(&format!("Agent {i}"))
            .expect("the cosmos always has room");
    }
    assert_eq!(store.list_agents().expect("list").len(), 40);
}
