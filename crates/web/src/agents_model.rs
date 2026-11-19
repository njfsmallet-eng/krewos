//! Store-shaped agent roster rows (`GET /api/agents` wire allowlist).

use serde::Deserialize;

use crate::persona::Persona;

/// Public agent row: identity profile plus persona (sigil seed + dials).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "AgentWire")]
pub struct AgentListItem {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub persona: Persona,
}

/// Wire allowlist: any other key (secrets, timestamps, typos) rejects the whole row.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentWire {
    id: String,
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    persona: Option<Persona>,
}

impl From<AgentWire> for AgentListItem {
    fn from(wire: AgentWire) -> Self {
        let persona = wire
            .persona
            .unwrap_or_else(|| Persona::derived_from_seed(wire.id.as_str()));
        Self {
            id: wire.id,
            name: wire.name,
            title: wire.title,
            description: wire.description,
            persona,
        }
    }
}

pub fn parse_agents_list_response(wire: &str) -> Option<Vec<AgentListItem>> {
    serde_json::from_str(wire).ok()
}

/// Every row is an object whose keys are all in the public profile allowlist.
pub fn agent_list_json_is_store_safe(value: &serde_json::Value) -> bool {
    serde_json::from_value::<Vec<AgentListItem>>(value.clone()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persona::Persona;
    use serde_json::json;

    #[test]
    fn full_profile_and_legacy_rows_parse() {
        let wire = json!([
            {
                "id": "nova",
                "name": "Nova",
                "title": "Cartographer",
                "description": "Maps unknown codebases.",
                "persona": { "seed": "nova", "hue": 210, "energy": 80, "warmth": 35, "rigor": 90 }
            },
            { "id": "old-bot", "name": "Old Bot" }
        ])
        .to_string();
        let parsed = parse_agents_list_response(&wire).expect("allowlisted rows");
        assert_eq!(parsed[0].title, "Cartographer");
        assert_eq!(parsed[0].description, "Maps unknown codebases.");
        assert_eq!(parsed[0].persona.hue().get(), 210);
        assert_eq!(parsed[1].title, "");
        assert_eq!(
            parsed[1].persona,
            Persona::derived_from_seed("old-bot"),
            "rows without a persona get the deterministic legacy one"
        );
        assert!(agent_list_json_is_store_safe(
            &serde_json::from_str(&wire).expect("json")
        ));
    }

    #[test]
    fn keys_outside_the_allowlist_are_rejected() {
        for bad in [
            json!([{ "id": "a", "name": "A", "created_at": "now" }]),
            json!([{ "id": "a", "name": "A", "api_key": "x" }]),
            json!([{ "id": "a" }]),
            json!([{ "id": "a", "name": "A",
                     "persona": { "seed": "a", "hue": 1, "energy": 1, "warmth": 1, "rigor": 1, "x": 1 } }]),
        ] {
            assert!(
                parse_agents_list_response(&bad.to_string()).is_none(),
                "{bad}"
            );
            assert!(!agent_list_json_is_store_safe(&bad), "{bad}");
        }
    }
}
