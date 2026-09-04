//! McpClientManager: centralized lifecycle management for MCP client connections.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::RwLock;

use pylos_core::domain::mcp_server::{McpServer, McpTransportConfig};
use pylos_core::PylosError;

use super::client::McpClient;
use super::transport::StdioConfig;
use super::types::{McpToolResult, McpToolSchema};

/// Centralized manager for all MCP client connections.
/// Handles lifecycle (connect/disconnect) and tool call routing.
pub struct McpClientManager {
    /// Active client connections: server_id → McpClient
    clients: Arc<RwLock<HashMap<String, McpClient>>>,
}

impl McpClientManager {
    /// Create an empty manager with no active connections.
    pub fn new() -> Self {
        Self {
            clients: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Connect to an MCP server, perform the initialize handshake, and discover tools.
    ///
    /// Returns the list of discovered tools on success.
    /// The caller is responsible for registering tools in the ToolRegistry.
    pub async fn connect(&self, server: &McpServer) -> Result<Vec<McpToolSchema>, PylosError> {
        let transport_config = server.transport_config.as_ref().ok_or_else(|| {
            PylosError::InvalidRequest(format!(
                "MCP server '{}' has no transport_config",
                server.id
            ))
        })?;

        let mut client = match transport_config {
            McpTransportConfig::Stdio { command, args, env } => {
                let config = StdioConfig {
                    command: command.clone(),
                    args: args.clone(),
                    env: env.clone(),
                };
                McpClient::connect_stdio(&server.id, &server.name, config).await?
            }
            McpTransportConfig::Http { url, headers } => {
                McpClient::connect_http(&server.id, &server.name, url.as_str(), headers.clone())
                    .await?
            }
            McpTransportConfig::Sse { url, headers } => {
                McpClient::connect_sse(&server.id, &server.name, url.as_str(), headers.clone())
                    .await?
            }
        };

        // Discover tools
        let tools = client.list_tools().await?.to_vec();

        tracing::info!(
            server_id = %server.id,
            server_name = %server.name,
            tool_count = tools.len(),
            "MCP server connected and tools discovered"
        );

        // Store client
        let mut clients = self.clients.write().await;
        clients.insert(server.id.clone(), client);

        Ok(tools)
    }

    /// Disconnect from a server and release resources.
    ///
    /// The caller is responsible for unregistering tools from the ToolRegistry.
    /// No-op if the server is not currently connected.
    pub async fn disconnect(&self, server_id: &str) {
        let client = {
            let mut clients = self.clients.write().await;
            clients.remove(server_id)
        };

        if let Some(client) = client {
            if let Err(e) = client.disconnect().await {
                tracing::warn!(
                    server_id = %server_id,
                    error = %e,
                    "Error during MCP client disconnect"
                );
            }
        }
    }

    /// Call a tool on a specific MCP server.
    ///
    /// The caller must look up the server_id from the ToolRegistry before calling this.
    pub async fn call_tool(
        &self,
        server_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<McpToolResult, PylosError> {
        let clients = self.clients.read().await;
        let client = clients.get(server_id).ok_or_else(|| {
            PylosError::NotFound(format!("MCP client for server '{}' not found", server_id))
        })?;

        client.call_tool(tool_name, args).await
    }

    /// Check whether a server is currently connected.
    pub async fn is_connected(&self, server_id: &str) -> bool {
        let clients = self.clients.read().await;
        clients.contains_key(server_id)
    }

    /// Bootstrap connections for all active servers.
    ///
    /// Errors on individual servers are logged as warnings — startup must not fail.
    /// Returns the total number of successfully connected servers.
    pub async fn bootstrap(
        &self,
        servers: Vec<McpServer>,
    ) -> Vec<(String, Vec<McpToolSchema>)> {
        let mut results = Vec::new();

        for server in servers {
            match self.connect(&server).await {
                Ok(tools) => {
                    tracing::info!(
                        server_id = %server.id,
                        server_name = %server.name,
                        tool_count = tools.len(),
                        "Bootstrap: MCP server connected"
                    );
                    results.push((server.id.clone(), tools));
                }
                Err(e) => {
                    tracing::warn!(
                        server_id = %server.id,
                        server_name = %server.name,
                        error = %e,
                        "Bootstrap: failed to connect MCP server (continuing)"
                    );
                }
            }
        }

        results
    }
}

impl Default for McpClientManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_disconnect_nonexistent_is_noop() {
        let manager = McpClientManager::new();
        // Should not panic or error
        manager.disconnect("nonexistent-server").await;
    }

    #[tokio::test]
    async fn test_call_tool_unknown_server() {
        let manager = McpClientManager::new();
        let result = manager
            .call_tool("unknown-server", "some_tool", serde_json::json!({}))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        match err {
            PylosError::NotFound(msg) => {
                assert!(msg.contains("unknown-server"));
            }
            other => panic!("Expected NotFound, got: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_is_connected_false_for_unknown() {
        let manager = McpClientManager::new();
        assert!(!manager.is_connected("srv-1").await);
    }

    #[tokio::test]
    async fn test_connect_missing_transport_config() {
        let manager = McpClientManager::new();
        let server = McpServer {
            id: "srv-no-transport".to_string(),
            name: "No Transport".to_string(),
            server_type: pylos_core::domain::mcp_server::McpServerType::Custom(
                "test".to_string(),
            ),
            status: pylos_core::domain::mcp_server::McpServerStatus::Active,
            target_url: None,
            container_image: None,
            env_vars: None,
            virtual_key_id: None,
            team_id: None,
            transport_config: None,
            created_at: 0,
            updated_at: 0,
        };
        let result = manager.connect(&server).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            PylosError::InvalidRequest(msg) => {
                assert!(msg.contains("no transport_config"));
            }
            other => panic!("Expected InvalidRequest, got: {:?}", other),
        }
    }
}
