//! Global tool registry: indexes all tools (MCP + built-in) for lookup and routing.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use pylos_infrastructure::mcp_client::McpToolSchema;

/// Source of a registered tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    /// Tool discovered from an external MCP server.
    Mcp,
    /// Tool compiled into Pylos (e.g. web_fetch).
    Builtin,
}

/// A tool registered in the global tool registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredTool {
    pub name: String,
    pub description: String,
    pub server_id: String,
    pub server_name: String,
    pub input_schema: Value,
    pub source: ToolSource,
}

/// Global registry of all available tools (MCP + built-in).
/// Thread-safe, queryable from handlers and future agent loop.
pub struct ToolRegistry {
    tools: RwLock<HashMap<String, RegisteredTool>>,
}

impl ToolRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
        }
    }

    /// Register tools discovered from a server. First registration wins on collision.
    pub async fn register_tools(
        &self,
        server_id: &str,
        server_name: &str,
        tools: Vec<McpToolSchema>,
        source: ToolSource,
    ) {
        let mut map = self.tools.write().await;
        for tool in tools {
            if let Some(existing) = map.get(&tool.name) {
                tracing::warn!(
                    tool_name = %tool.name,
                    existing_server = %existing.server_name,
                    new_server = %server_name,
                    "Tool name collision — keeping existing registration"
                );
                continue;
            }
            map.insert(
                tool.name.clone(),
                RegisteredTool {
                    name: tool.name,
                    description: tool.description.unwrap_or_default(),
                    server_id: server_id.to_string(),
                    server_name: server_name.to_string(),
                    input_schema: tool.input_schema,
                    source: source.clone(),
                },
            );
        }
    }

    /// Remove all tools belonging to a server.
    pub async fn unregister_server(&self, server_id: &str) {
        let mut map = self.tools.write().await;
        map.retain(|_, tool| tool.server_id != server_id);
    }

    /// Get a single tool by name.
    pub async fn get_tool(&self, name: &str) -> Option<RegisteredTool> {
        let map = self.tools.read().await;
        map.get(name).cloned()
    }

    /// List all registered tools.
    pub async fn list_all(&self) -> Vec<RegisteredTool> {
        let map = self.tools.read().await;
        map.values().cloned().collect()
    }

    /// Find which server provides a given tool (returns server_id).
    pub async fn find_server_for_tool(&self, name: &str) -> Option<String> {
        let map = self.tools.read().await;
        map.get(name).map(|t| t.server_id.clone())
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_tool(name: &str, desc: &str) -> McpToolSchema {
        McpToolSchema {
            name: name.to_string(),
            description: Some(desc.to_string()),
            input_schema: json!({"type": "object"}),
        }
    }

    #[tokio::test]
    async fn test_register_and_get() {
        let registry = ToolRegistry::new();
        let tools = vec![
            make_tool("get_weather", "Get weather"),
            make_tool("create_issue", "Create an issue"),
        ];
        registry
            .register_tools("srv-1", "Weather Server", tools, ToolSource::Mcp)
            .await;

        let tool = registry.get_tool("get_weather").await.unwrap();
        assert_eq!(tool.name, "get_weather");
        assert_eq!(tool.description, "Get weather");
        assert_eq!(tool.server_id, "srv-1");
        assert_eq!(tool.server_name, "Weather Server");
        assert_eq!(tool.source, ToolSource::Mcp);

        let tool2 = registry.get_tool("create_issue").await.unwrap();
        assert_eq!(tool2.name, "create_issue");
    }

    #[tokio::test]
    async fn test_register_collision_first_wins() {
        let registry = ToolRegistry::new();
        let tools1 = vec![make_tool("shared_tool", "From server A")];
        let tools2 = vec![make_tool("shared_tool", "From server B")];

        registry
            .register_tools("srv-a", "Server A", tools1, ToolSource::Mcp)
            .await;
        registry
            .register_tools("srv-b", "Server B", tools2, ToolSource::Mcp)
            .await;

        let tool = registry.get_tool("shared_tool").await.unwrap();
        assert_eq!(tool.server_id, "srv-a");
        assert_eq!(tool.description, "From server A");
    }

    #[tokio::test]
    async fn test_unregister_server() {
        let registry = ToolRegistry::new();
        let tools_a = vec![make_tool("tool_a1", "A1"), make_tool("tool_a2", "A2")];
        let tools_b = vec![make_tool("tool_b1", "B1")];

        registry
            .register_tools("srv-a", "Server A", tools_a, ToolSource::Mcp)
            .await;
        registry
            .register_tools("srv-b", "Server B", tools_b, ToolSource::Mcp)
            .await;

        registry.unregister_server("srv-a").await;

        assert!(registry.get_tool("tool_a1").await.is_none());
        assert!(registry.get_tool("tool_a2").await.is_none());
        assert!(registry.get_tool("tool_b1").await.is_some());
    }

    #[tokio::test]
    async fn test_list_all() {
        let registry = ToolRegistry::new();
        let tools = vec![make_tool("t1", "T1"), make_tool("t2", "T2")];
        registry
            .register_tools("srv-1", "Srv", tools, ToolSource::Builtin)
            .await;

        let all = registry.list_all().await;
        assert_eq!(all.len(), 2);
    }

    #[tokio::test]
    async fn test_find_server_for_tool() {
        let registry = ToolRegistry::new();
        let tools = vec![make_tool("my_tool", "desc")];
        registry
            .register_tools("srv-x", "Server X", tools, ToolSource::Mcp)
            .await;

        assert_eq!(
            registry.find_server_for_tool("my_tool").await,
            Some("srv-x".to_string())
        );
        assert_eq!(registry.find_server_for_tool("nonexistent").await, None);
    }

    #[tokio::test]
    async fn test_get_nonexistent() {
        let registry = ToolRegistry::new();
        assert!(registry.get_tool("does_not_exist").await.is_none());
    }
}
