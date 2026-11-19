//! Agent roster API paths used by the cosmos markup (`GET`/`POST /api/agents`, item `PATCH`/`DELETE`).

use crate::bootstrap::query_escape;

/// Runtime roster route.
pub const AGENTS_API_PATH: &str = "/api/agents";

/// AI-assisted profile refinement endpoint (`POST /api/agents/optimize-profile`).
pub const AGENTS_OPTIMIZE_PROFILE_API_PATH: &str = "/api/agents/optimize-profile";

/// Frozen PATCH/DELETE path template for one agent.
pub const AGENTS_ITEM_PATH_TEMPLATE: &str = "/api/agents/{agent_id}";

pub fn agent_item_api_path(agent_id: &str) -> String {
    AGENTS_ITEM_PATH_TEMPLATE.replace("{agent_id}", &query_escape(agent_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_item_api_path_percent_encodes_reserved_characters() {
        assert_eq!(agent_item_api_path("rook"), "/api/agents/rook");
        assert_eq!(
            agent_item_api_path("rook/../../etc?x=1#y"),
            "/api/agents/rook%2F..%2F..%2Fetc%3Fx%3D1%23y"
        );
    }
}
