//! Agent roster persistence (`agents` and `agent_uid_sequence` tables).

use krewos_domain::persona::{MoonCount, Persona, PersonaTraits, validate_agent_profile_text};
use rusqlite::{OptionalExtension, params};

use super::{
    SqliteStore, StoreError, map_sqlite_error, map_sqlite_write_error, next_id, now_rfc3339_z,
};

/// Base Linux UID assigned to the first crew agent (Helios); each subsequent agent increments by 1
/// and deleted agent UIDs are never reused.
pub const DEFAULT_AGENT_SANDBOX_UID_BASE: u32 = 20_001;

/// Maximum display-name length after trim (Unicode scalar count).
pub const AGENT_DISPLAY_NAME_MAX_LEN: usize = 64;

const AGENT_COLUMNS: &str = "id, name, created_at, title, description, persona, sandbox_uid";

/// The crew's sun: first agent in roster order (same order as [`SqliteStore::list_agents`]).
pub(super) const CREW_SUN_ID_SQL: &str =
    "SELECT id FROM agents ORDER BY created_at ASC, id ASC LIMIT 1";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub created_at: String,
    /// Short role shown under the sigil and given to the LLM identity (may be empty).
    pub title: String,
    /// Persona prompt shown on the identity card and given to the LLM identity (may be empty).
    pub description: String,
    /// Sigil persona; the seed is always the agent id.
    pub persona: Persona,
    /// Dedicated monotonic Linux UID (`20001+`) for OS-level sandbox isolation.
    #[serde(default = "default_agent_sandbox_uid")]
    pub sandbox_uid: u32,
}

const fn default_agent_sandbox_uid() -> u32 {
    DEFAULT_AGENT_SANDBOX_UID_BASE
}

/// Optional profile supplied at agent creation (genesis).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewAgentProfile {
    pub title: String,
    pub description: String,
    /// `None` derives the traits from the agent id.
    pub traits: Option<PersonaTraits>,
}

/// Partial agent profile update; `None` keeps the stored value. The name is fixed at genesis:
/// the type has no field for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProfilePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub traits: Option<PersonaTraits>,
}

impl AgentProfilePatch {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.description.is_none() && self.traits.is_none()
    }
}

fn parse_stored_persona_traits(id: &str, persona_json: &str) -> PersonaTraits {
    if let Ok(traits) = serde_json::from_str::<PersonaTraits>(persona_json) {
        return traits;
    }
    if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(persona_json)
        && let Some(obj) = value.as_object_mut()
        && obj
            .get("moons")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|m| m > u64::from(MoonCount::MAX))
    {
        obj.insert("moons".into(), serde_json::json!(MoonCount::MAX));
        if let Ok(traits) = serde_json::from_value::<PersonaTraits>(value) {
            return traits;
        }
    }
    PersonaTraits::derived_from_seed(id)
}

fn agent_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    let id: String = row.get(0)?;
    let persona_json: String = row.get(5)?;
    let raw_uid: i64 = row.get(6)?;
    let sandbox_uid = u32::try_from(raw_uid)
        .ok()
        .filter(|uid| *uid >= DEFAULT_AGENT_SANDBOX_UID_BASE)
        .unwrap_or(DEFAULT_AGENT_SANDBOX_UID_BASE);
    // Legacy rows store '' (pre-persona) or legacy moons > 1; unreadable JSON falls back to derived traits.
    let traits = parse_stored_persona_traits(&id, &persona_json);
    Ok(Agent {
        persona: Persona::new(id.clone(), traits),
        id,
        name: row.get(1)?,
        created_at: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        sandbox_uid,
    })
}

fn validated_profile_text(title: &str, description: &str) -> Result<(), StoreError> {
    validate_agent_profile_text(title, description).map_err(|err| StoreError::BadRequest {
        detail: err.to_string(),
    })
}

fn persona_traits_json(traits: &PersonaTraits) -> Result<String, StoreError> {
    serde_json::to_string(traits).map_err(|err| StoreError::Internal {
        detail: format!("persona json: {err}"),
    })
}

/// Trim, NFC-normalize, and enforce non-empty / length limits for a new agent display name.
pub fn prepare_agent_display_name(name: &str) -> Result<String, StoreError> {
    use unicode_normalization::UnicodeNormalization;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(StoreError::BadRequest {
            detail: "name must not be empty".into(),
        });
    }
    let nfc = trimmed.nfc().collect::<String>();
    if nfc.chars().count() > AGENT_DISPLAY_NAME_MAX_LEN {
        return Err(StoreError::BadRequest {
            detail: format!("name must be at most {AGENT_DISPLAY_NAME_MAX_LEN} characters"),
        });
    }
    Ok(nfc)
}

/// Unicode combining diacritical marks folded out during case- and accent-insensitive
/// agent name matching (`Élodie`, `E\u{0301}lodie`, `elodie` → `elodie`), while keeping
/// non-diacritic scripts (CJK, Hangul, Japanese dakuten, emoji) distinct.
pub fn is_agent_name_combining_diacritic(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Diacritic-folded, NFC-normalized lowercase without trimming (used by `@mention` prefix windows).
pub fn normalize_agent_name_no_trim(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfd()
        .filter(|c| !is_agent_name_combining_diacritic(*c))
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// Diacritic-folded, NFC-normalized trim + lowercase for case- and accent-insensitive
/// agent name uniqueness and resolution (`Élodie`, `E\u{0301}lodie`, `elodie` → `elodie`).
pub fn normalize_agent_name(name: &str) -> String {
    normalize_agent_name_no_trim(name.trim())
}

/// Soft slug from a display name (`Research Bot` → `research-bot`, `Élodie` → `elodie`).
/// Uses deunicode transliteration; an empty slug is handled by [`unique_agent_slug_id`]
/// (generated `agent-N` id), not by inventing a fallback string here.
pub fn agent_slug_from_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let nfc = name.trim().nfc().collect::<String>();
    let transliterated = deunicode::deunicode(&nfc);
    let mut out = String::new();
    let mut last_hyphen = false;
    for c in transliterated.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_hyphen = false;
        } else if !last_hyphen && !out.is_empty() {
            out.push('-');
            last_hyphen = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn unique_generated_agent_id(store: &SqliteStore) -> Result<String, StoreError> {
    for _ in 0..1024 {
        let candidate = next_id("agent");
        if !store.agent_exists(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(StoreError::Internal {
        detail: "exhausted generated agent ids".into(),
    })
}

/// Resolve a unique agent id from a display name: transliterated slug when non-empty, else `agent-N`.
fn unique_agent_slug_id(store: &SqliteStore, trimmed_name: &str) -> Result<String, StoreError> {
    let base = agent_slug_from_name(trimmed_name);
    if base.is_empty() {
        return unique_generated_agent_id(store);
    }
    if !store.agent_exists(&base)? {
        return Ok(base);
    }
    for suffix in 2.. {
        let candidate = format!("{base}-{suffix}");
        if !store.agent_exists(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(StoreError::Internal {
        detail: "exhausted agent slug suffixes".into(),
    })
}

impl SqliteStore {
    pub(super) fn allocate_next_agent_sandbox_uid(&self) -> Result<u32, StoreError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS agent_uid_sequence (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    last_uid INTEGER NOT NULL
                );
                ",
            )
            .map_err(map_sqlite_write_error)?;
        let floor = i64::from(DEFAULT_AGENT_SANDBOX_UID_BASE - 1);
        let max_in_agents: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(sandbox_uid), ?1) FROM agents",
                params![floor],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        let effective_floor = max_in_agents.max(floor);
        self.conn
            .execute(
                "INSERT INTO agent_uid_sequence (id, last_uid) VALUES (1, ?1 + 1)
                 ON CONFLICT(id) DO UPDATE SET last_uid = MAX(agent_uid_sequence.last_uid, ?1) + 1",
                params![effective_floor],
            )
            .map_err(map_sqlite_write_error)?;
        let allocated: i64 = self
            .conn
            .query_row(
                "SELECT last_uid FROM agent_uid_sequence WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;
        u32::try_from(allocated).map_err(|_| StoreError::Internal {
            detail: "allocated sandbox_uid overflowed u32".into(),
        })
    }

    /// Create a new agent row (trimmed display name, server-generated slug id with `-2`, `-3` on collision).
    pub fn create_agent(&self, name: &str) -> Result<Agent, StoreError> {
        self.create_agent_with_profile(name, NewAgentProfile::default())
    }

    /// Create an agent with its genesis profile; the persona seed is the new slug id.
    pub fn create_agent_with_profile(
        &self,
        name: &str,
        profile: NewAgentProfile,
    ) -> Result<Agent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        let name = prepare_agent_display_name(name)?;
        let title = profile.title.trim();
        let description = profile.description.trim();
        validated_profile_text(title, description)?;
        self.assert_agent_name_available(&name, None)?;
        let name_normalized = normalize_agent_name(&name);
        let id = unique_agent_slug_id(self, &name)?;
        let traits = profile
            .traits
            .unwrap_or_else(|| PersonaTraits::derived_from_seed(&id));
        let created_at = now_rfc3339_z();
        let sandbox_uid = self.allocate_next_agent_sandbox_uid()?;
        self.conn
            .execute(
                "INSERT INTO agents (id, name, name_normalized, created_at, title, description, persona, sandbox_uid)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    name,
                    name_normalized,
                    created_at,
                    title,
                    description,
                    persona_traits_json(&traits)?,
                    i64::from(sandbox_uid)
                ],
            )
            .map_err(map_sqlite_write_error)?;
        Ok(Agent {
            persona: Persona::new(id.clone(), traits),
            id,
            name: name.to_string(),
            created_at,
            title: title.to_string(),
            description: description.to_string(),
            sandbox_uid,
        })
    }

    /// List all agents for roster APIs (`id`, `name` fields exposed over HTTP separately).
    pub fn list_agents(&self) -> Result<Vec<Agent>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {AGENT_COLUMNS} FROM agents ORDER BY created_at ASC, id ASC"
            ))
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([], agent_from_row)
            .map_err(map_sqlite_error)?;
        let mut agents = Vec::new();
        for row in rows {
            agents.push(row.map_err(map_sqlite_error)?);
        }
        Ok(agents)
    }

    /// Patch title, description, and/or persona traits (id, name, and persona seed never change).
    pub fn update_agent_profile(
        &self,
        agent_id: &str,
        patch: AgentProfilePatch,
    ) -> Result<Agent, StoreError> {
        self.fail_closed_if_database_not_writable()?;
        if patch.is_empty() {
            return Err(StoreError::BadRequest {
                detail: "agent profile patch must change at least one field".into(),
            });
        }
        let existing = self.get_agent(agent_id)?;
        let title = patch
            .title
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.title);
        let description = patch
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.description);
        validated_profile_text(title, description)?;
        if let Some(traits) = patch.traits {
            self.conn
                .execute(
                    "UPDATE agents SET title = ?1, description = ?2, persona = ?3 WHERE id = ?4",
                    params![title, description, persona_traits_json(&traits)?, agent_id],
                )
                .map_err(map_sqlite_write_error)?;
        } else {
            self.conn
                .execute(
                    "UPDATE agents SET title = ?1, description = ?2 WHERE id = ?3",
                    params![title, description, agent_id],
                )
                .map_err(map_sqlite_write_error)?;
        }
        self.get_agent(agent_id)
    }

    /// Delete an agent when safe: removes `thread_members` rows via FK, drops agent-owned 1:1 threads.
    pub fn delete_agent(&self, agent_id: &str) -> Result<(), StoreError> {
        self.fail_closed_if_database_not_writable()?;
        self.get_agent(agent_id)?;

        let mut stmt = self
            .conn
            .prepare(
                "
                SELECT t.id,
                    (SELECT COUNT(*) FROM thread_members tm2 WHERE tm2.thread_id = t.id) AS member_count
                FROM threads t
                INNER JOIN thread_members tm ON tm.thread_id = t.id AND tm.agent_id = ?1
                WHERE t.kind = 'group'
                ",
            )
            .map_err(map_sqlite_error)?;
        let rows = stmt
            .query_map([agent_id], |row| row.get::<_, i64>(1))
            .map_err(map_sqlite_error)?;
        for member_count in rows.flatten() {
            if member_count <= 2 {
                return Err(StoreError::BadRequest {
                    detail:
                        "cannot delete agent: would leave a group thread with fewer than two members"
                            .into(),
                });
            }
        }
        if self.crew_sun_agent_id()?.as_deref() == Some(agent_id) {
            let in_group: bool = self
                .conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM thread_members tm
                        INNER JOIN threads t ON t.id = tm.thread_id
                        WHERE tm.agent_id = ?1 AND t.kind = 'group'
                    )",
                    [agent_id],
                    |row| row.get(0),
                )
                .map_err(map_sqlite_error)?;
            if in_group {
                return Err(StoreError::BadRequest {
                    detail: "cannot delete crew lead while assigned to a group thread".into(),
                });
            }
        }

        let images =
            self.attachment_ids_in_threads("t.kind = 'agent' AND t.agent_id = ?1", agent_id)?;
        let has_routines = self.table_exists("crew_routines")?;
        let has_permission_rules = self.table_exists("permission_rules")?;
        let has_tool_audit = self.table_exists("tool_audit_log")?;
        let has_vault_secrets = self.table_exists("vault_secrets")?;
        let txn = self
            .conn
            .unchecked_transaction()
            .map_err(map_sqlite_write_error)?;
        if has_routines {
            txn.execute(
                "DELETE FROM crew_routines WHERE target_kind = 'agent' AND target_id = ?1",
                params![agent_id],
            )
            .map_err(map_sqlite_write_error)?;
        }
        if has_permission_rules {
            txn.execute(
                "DELETE FROM permission_rules WHERE scope = ?1",
                params![format!("agent:{agent_id}")],
            )
            .map_err(map_sqlite_write_error)?;
        }
        if has_tool_audit {
            txn.execute(
                "DELETE FROM tool_audit_log WHERE agent_id = ?1",
                params![agent_id],
            )
            .map_err(map_sqlite_write_error)?;
        }
        if has_vault_secrets {
            txn.execute(
                "DELETE FROM vault_secrets WHERE scope = ?1",
                params![format!("agent:{agent_id}")],
            )
            .map_err(map_sqlite_write_error)?;
        }
        txn.execute(
            "DELETE FROM threads WHERE kind = 'agent' AND agent_id = ?1",
            params![agent_id],
        )
        .map_err(map_sqlite_write_error)?;
        txn.execute("DELETE FROM agents WHERE id = ?1", params![agent_id])
            .map_err(map_sqlite_write_error)?;
        txn.commit().map_err(map_sqlite_write_error)?;
        self.remove_attachment_files(&images);
        Ok(())
    }

    /// Fetch an agent by id.
    pub fn get_agent(&self, id: &str) -> Result<Agent, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {AGENT_COLUMNS} FROM agents WHERE id = ?1"),
                [id],
                agent_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)?
            .ok_or_else(|| StoreError::NotFound {
                entity: format!("agent:{id}"),
            })
    }

    /// Resolve an agent by its allocated Linux sandbox UID (`20001+`), if any.
    pub fn get_agent_by_sandbox_uid(&self, sandbox_uid: u32) -> Result<Option<Agent>, StoreError> {
        if sandbox_uid < DEFAULT_AGENT_SANDBOX_UID_BASE {
            return Ok(None);
        }
        self.conn
            .query_row(
                &format!("SELECT {AGENT_COLUMNS} FROM agents WHERE sandbox_uid = ?1 LIMIT 1"),
                [i64::from(sandbox_uid)],
                agent_from_row,
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    /// Resolve an agent roster id or display name to a canonical agent id (case-insensitive).
    pub fn resolve_agent_id(&self, slug_or_id: &str) -> Result<String, StoreError> {
        let trimmed = slug_or_id.trim();
        if trimmed.is_empty() {
            return Err(StoreError::NotFound {
                entity: format!("agent:{slug_or_id}"),
            });
        }
        if self.agent_exists(trimmed)? {
            return Ok(trimmed.to_string());
        }
        let ascii_id = trimmed.to_ascii_lowercase();
        if ascii_id != trimmed && self.agent_exists(&ascii_id)? {
            return Ok(ascii_id);
        }
        let normalized = normalize_agent_name(trimmed);
        if let Some(id) = self.agent_id_for_normalized_name(&normalized)? {
            return Ok(id);
        }
        let slug = agent_slug_from_name(trimmed);
        if !slug.is_empty() && self.agent_exists(&slug)? {
            return Ok(slug);
        }
        Err(StoreError::NotFound {
            entity: format!("agent:{slug_or_id}"),
        })
    }

    /// The crew's sun: first agent of the roster (`None` when there is no agent yet).
    pub fn crew_sun_agent_id(&self) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(CREW_SUN_ID_SQL, [], |row| row.get(0))
            .optional()
            .map_err(map_sqlite_error)
    }

    pub(super) fn agent_exists(&self, agent_id: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM agents WHERE id = ?1", [agent_id], |_| Ok(()))
            .optional()
            .map_err(map_sqlite_error)?
            .is_some())
    }

    fn agent_id_for_normalized_name(&self, normalized: &str) -> Result<Option<String>, StoreError> {
        if normalized.is_empty() {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT id FROM agents WHERE name_normalized = ?1 LIMIT 1",
                [normalized],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_error)
    }

    fn existing_agent_name_for_normalized(
        &self,
        normalized: &str,
        exclude_agent_id: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        if normalized.is_empty() {
            return Ok(None);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM agents WHERE name_normalized = ?1 LIMIT 1")
            .map_err(map_sqlite_error)?;
        let found = stmt
            .query_row([normalized], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional()
            .map_err(map_sqlite_error)?;
        Ok(match found {
            Some((id, _name)) if exclude_agent_id == Some(id.as_str()) => None,
            Some((_id, name)) => Some(name),
            None => None,
        })
    }

    fn assert_agent_name_available(
        &self,
        name: &str,
        exclude_agent_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let normalized = normalize_agent_name(name);
        if normalized.is_empty() {
            return Err(StoreError::BadRequest {
                detail: "agent name must not be empty".into(),
            });
        }
        if let Some(existing_name) =
            self.existing_agent_name_for_normalized(&normalized, exclude_agent_id)?
        {
            return Err(StoreError::AgentNameTaken { existing_name });
        }
        Ok(())
    }
}
