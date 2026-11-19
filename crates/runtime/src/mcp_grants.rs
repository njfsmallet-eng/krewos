//! MCP tool grant table: `(agent_id, server_id, tool_name)` rows (MVP).

/// Identifies which agent is invoking a tool on which MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolTarget {
    pub agent_id: String,
    pub server_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct McpGrantRow {
    agent_id: String,
    server_id: String,
    tool_name: String,
}

/// In-memory grant table (production persistence is out of scope for MVP).
#[derive(Debug, Default, Clone)]
pub struct McpGrantTable {
    rows: Vec<McpGrantRow>,
}

impl McpGrantTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn grant(
        &mut self,
        agent_id: impl Into<String>,
        server_id: impl Into<String>,
        tool_name: impl Into<String>,
    ) {
        self.rows.push(McpGrantRow {
            agent_id: agent_id.into(),
            server_id: server_id.into(),
            tool_name: tool_name.into(),
        });
    }

    pub fn is_granted(&self, agent_id: &str, server_id: &str, tool_name: &str) -> bool {
        self.rows.iter().any(|row| {
            row.agent_id == agent_id && row.server_id == server_id && row.tool_name == tool_name
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_table_matches_triple() {
        let mut grants = McpGrantTable::new();
        grants.grant("agent-a", "github", "search_code");
        assert!(grants.is_granted("agent-a", "github", "search_code"));
        assert!(!grants.is_granted("agent-a", "github", "other"));
        assert!(!grants.is_granted("agent-b", "github", "search_code"));
    }
}
