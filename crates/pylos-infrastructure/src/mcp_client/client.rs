//! McpClient: high-level API for connecting to and interacting with MCP servers.

use std::collections::HashMap;
use std::sync::Arc;

use pylos_core::PylosError;
use tokio::sync::RwLock;

use super::http_transport::{HttpConfig, HttpTransport};
use super::jsonrpc::JsonRpcRequest;
use super::sse_transport::{SseConfig, SseTransport};
use super::transport::{StdioConfig, StdioTransport};
use super::transport_trait::McpTransport;
use super::types::{
    InitializeResult, McpClientStatus, McpToolResult, McpToolSchema, ToolsListResult,
};

/// MCP protocol version supported by this client.
const PROTOCOL_VERSION: &str = "2025-03-26";

/// Client name sent during initialization.
const CLIENT_NAME: &str = "pylos";

/// Client version sent during initialization.
const CLIENT_VERSION: &str = "0.1.0";

/// High-level MCP client that manages connection lifecycle and tool interactions.
pub struct McpClient {
    /// Unique identifier for the server this client connects to.
    pub server_id: String,
    /// Human-readable server name (from config or initialize response).
    pub server_name: String,
    /// Tools discovered from the server after initialization.
    pub tools: Vec<McpToolSchema>,
    /// Current connection status.
    status: Arc<RwLock<McpClientStatus>>,
    /// Underlying transport (polymorphic: stdio, HTTP, SSE).
    transport: Box<dyn McpTransport>,
}

impl McpClient {
    /// Connect to an MCP server via stdio transport.
    ///
    /// Spawns the subprocess, performs the `initialize` handshake, and sends
    /// `notifications/initialized`. After this, the client is ready for `list_tools`
    /// and `call_tool`.
    pub async fn connect_stdio(
        server_id: impl Into<String>,
        server_name: impl Into<String>,
        config: StdioConfig,
    ) -> Result<Self, PylosError> {
        let server_id = server_id.into();
        let server_name = server_name.into();
        let status = Arc::new(RwLock::new(McpClientStatus::Connected));

        // Spawn the subprocess
        let transport = StdioTransport::spawn(&config, Arc::clone(&status)).await?;

        Self::initialize_handshake(server_id, server_name, Box::new(transport), status).await
    }

    /// Connect to an MCP server via Streamable HTTP transport (spec 2025-03-26).
    ///
    /// Creates an HTTP transport, performs the `initialize` handshake, and sends
    /// `notifications/initialized`. The server's `Mcp-Session-Id` is captured
    /// automatically and included in subsequent requests.
    pub async fn connect_http(
        server_id: impl Into<String>,
        server_name: impl Into<String>,
        url: impl Into<String>,
        headers: HashMap<String, String>,
    ) -> Result<Self, PylosError> {
        let server_id = server_id.into();
        let server_name = server_name.into();
        let status = Arc::new(RwLock::new(McpClientStatus::Connected));

        let config = HttpConfig {
            url: url.into(),
            headers,
        };
        let transport = HttpTransport::new(&config, Arc::clone(&status));

        Self::initialize_handshake(server_id, server_name, Box::new(transport), status).await
    }

    /// Connect to an MCP server via legacy HTTP+SSE transport (spec 2024-11-05).
    ///
    /// Opens a GET SSE stream, waits for the `endpoint` event, then performs
    /// the `initialize` handshake via POST. After this, the client is ready
    /// for `list_tools` and `call_tool`.
    pub async fn connect_sse(
        server_id: impl Into<String>,
        server_name: impl Into<String>,
        url: impl Into<String>,
        headers: HashMap<String, String>,
    ) -> Result<Self, PylosError> {
        let server_id = server_id.into();
        let server_name = server_name.into();
        let status = Arc::new(RwLock::new(McpClientStatus::Connected));

        let config = SseConfig {
            url: url.into(),
            headers,
        };
        let transport = SseTransport::connect(&config, Arc::clone(&status)).await?;

        Self::initialize_handshake(server_id, server_name, Box::new(transport), status).await
    }

    /// Perform the MCP initialize handshake on an already-connected transport.
    ///
    /// Sends `initialize` request, parses the result, then sends
    /// `notifications/initialized`. Returns a fully-initialized `McpClient`.
    async fn initialize_handshake(
        server_id: String,
        server_name: String,
        transport: Box<dyn McpTransport>,
        status: Arc<RwLock<McpClientStatus>>,
    ) -> Result<Self, PylosError> {
        let init_params = serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": CLIENT_NAME,
                "version": CLIENT_VERSION
            }
        });

        let init_request = JsonRpcRequest::new("initialize", Some(init_params));
        let init_response = transport.send_request(&init_request).await?;

        // Parse initialize result
        let init_result: InitializeResult = match init_response.result {
            Some(value) => serde_json::from_value(value).map_err(|e| {
                PylosError::Internal(format!("Failed to parse initialize result: {}", e))
            })?,
            None => {
                if let Some(err) = init_response.error {
                    return Err(PylosError::ProviderError {
                        provider: server_name,
                        message: format!("Initialize failed: {}", err),
                    });
                }
                return Err(PylosError::Internal(
                    "Initialize response contained neither result nor error".into(),
                ));
            }
        };

        tracing::info!(
            server_id = %server_id,
            server_name = %server_name,
            protocol_version = %init_result.protocol_version,
            "MCP server initialized successfully"
        );

        // Send notifications/initialized (no response expected)
        let initialized_notif = JsonRpcRequest::notification("notifications/initialized");
        transport.send_notification(&initialized_notif).await?;

        Ok(Self {
            server_id,
            server_name,
            tools: Vec::new(),
            status,
            transport,
        })
    }

    /// Discover available tools from the MCP server via `tools/list` (AC2).
    ///
    /// Updates `self.tools` and returns a reference to the discovered tools.
    pub async fn list_tools(&mut self) -> Result<&[McpToolSchema], PylosError> {
        let request = JsonRpcRequest::new("tools/list", Some(serde_json::json!({})));
        let response = self.transport.send_request(&request).await?;

        let tools_result: ToolsListResult = match response.result {
            Some(value) => serde_json::from_value(value).map_err(|e| {
                PylosError::Internal(format!("Failed to parse tools/list result: {}", e))
            })?,
            None => {
                if let Some(err) = response.error {
                    return Err(PylosError::ProviderError {
                        provider: self.server_name.clone(),
                        message: format!("tools/list failed: {}", err),
                    });
                }
                return Err(PylosError::Internal(
                    "tools/list response contained neither result nor error".into(),
                ));
            }
        };

        tracing::info!(
            server_id = %self.server_id,
            tool_count = tools_result.tools.len(),
            "Discovered MCP tools"
        );

        self.tools = tools_result.tools;
        Ok(&self.tools)
    }

    /// Call a tool on the MCP server via `tools/call` (AC3).
    ///
    /// `arguments` is a JSON object of tool-specific parameters.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<McpToolResult, PylosError> {
        let params = serde_json::json!({
            "name": name,
            "arguments": arguments
        });

        let request = JsonRpcRequest::new("tools/call", Some(params));
        let response = self.transport.send_request(&request).await?;

        let tool_result: McpToolResult = match response.result {
            Some(value) => serde_json::from_value(value).map_err(|e| {
                PylosError::Internal(format!("Failed to parse tools/call result: {}", e))
            })?,
            None => {
                if let Some(err) = response.error {
                    return Err(PylosError::ProviderError {
                        provider: self.server_name.clone(),
                        message: format!("tools/call '{}' failed: {}", name, err),
                    });
                }
                return Err(PylosError::Internal(
                    "tools/call response contained neither result nor error".into(),
                ));
            }
        };

        tracing::debug!(
            server_id = %self.server_id,
            tool_name = %name,
            is_error = tool_result.is_error,
            "Tool call completed"
        );

        Ok(tool_result)
    }

    /// Gracefully disconnect from the MCP server (AC4).
    ///
    /// Closes stdin, waits for the process to exit, and kills it if necessary.
    pub async fn disconnect(self) -> Result<(), PylosError> {
        tracing::info!(server_id = %self.server_id, "Disconnecting MCP client");
        self.transport.shutdown().await
    }

    /// Get the current connection status.
    pub async fn status(&self) -> McpClientStatus {
        self.status.read().await.clone()
    }
}
