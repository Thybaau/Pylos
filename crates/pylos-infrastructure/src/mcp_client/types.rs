//! MCP protocol types: tool schemas, tool results, initialization, and client status.

use serde::{Deserialize, Serialize};

/// A tool discovered from an MCP server via `tools/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolSchema {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: serde_json::Value,
}

/// Result of a `tools/call` invocation.
#[derive(Debug, Clone, Deserialize)]
pub struct McpToolResult {
    pub content: Vec<McpContent>,
    #[serde(default)]
    #[serde(rename = "isError")]
    pub is_error: bool,
}

/// Content items returned by MCP tool calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpContent {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

/// Server capabilities and info returned by the `initialize` handshake.
#[derive(Debug, Clone, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: serde_json::Value,
    #[serde(rename = "serverInfo")]
    pub server_info: Option<ServerInfo>,
}

/// Server identification returned during initialization.
#[derive(Debug, Clone, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: Option<String>,
}

/// Status of an MCP client connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpClientStatus {
    Connected,
    Disconnected,
    Error(String),
}

/// Wrapper for the `tools/list` response result field.
#[derive(Debug, Deserialize)]
pub struct ToolsListResult {
    pub tools: Vec<McpToolSchema>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_tool_schema_deserialization() {
        let json = r#"{
            "name": "get_weather",
            "description": "Get current weather",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "location": {"type": "string"}
                },
                "required": ["location"]
            }
        }"#;
        let schema: McpToolSchema = serde_json::from_str(json).unwrap();
        assert_eq!(schema.name, "get_weather");
        assert_eq!(schema.description.as_deref(), Some("Get current weather"));
        assert_eq!(schema.input_schema["type"], "object");
    }

    #[test]
    fn test_mcp_tool_result_success() {
        let json = r#"{
            "content": [{"type": "text", "text": "72°F, sunny"}],
            "isError": false
        }"#;
        let result: McpToolResult = serde_json::from_str(json).unwrap();
        assert!(!result.is_error);
        assert_eq!(result.content.len(), 1);
        match &result.content[0] {
            McpContent::Text { text } => assert_eq!(text, "72°F, sunny"),
            _ => panic!("Expected text content"),
        }
    }

    #[test]
    fn test_mcp_tool_result_error() {
        let json = r#"{
            "content": [{"type": "text", "text": "API rate limit exceeded"}],
            "isError": true
        }"#;
        let result: McpToolResult = serde_json::from_str(json).unwrap();
        assert!(result.is_error);
    }

    #[test]
    fn test_mcp_tool_result_default_is_error() {
        // isError defaults to false when not present
        let json = r#"{"content": [{"type": "text", "text": "ok"}]}"#;
        let result: McpToolResult = serde_json::from_str(json).unwrap();
        assert!(!result.is_error);
    }

    #[test]
    fn test_initialize_result_deserialization() {
        let json = r#"{
            "protocolVersion": "2025-03-26",
            "capabilities": {"tools": {"listChanged": true}},
            "serverInfo": {"name": "test-server", "version": "1.0.0"}
        }"#;
        let result: InitializeResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.protocol_version, "2025-03-26");
        assert_eq!(result.server_info.as_ref().unwrap().name, "test-server");
        assert_eq!(
            result.server_info.as_ref().unwrap().version.as_deref(),
            Some("1.0.0")
        );
    }

    #[test]
    fn test_tools_list_result_deserialization() {
        let json = r#"{
            "tools": [
                {
                    "name": "read_file",
                    "description": "Read a file",
                    "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}
                },
                {
                    "name": "write_file",
                    "description": null,
                    "inputSchema": {"type": "object"}
                }
            ]
        }"#;
        let result: ToolsListResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.tools.len(), 2);
        assert_eq!(result.tools[0].name, "read_file");
        assert!(result.tools[1].description.is_none());
    }

    #[test]
    fn test_mcp_content_image_variant() {
        let json = r#"{"type": "image", "data": "base64data", "mimeType": "image/png"}"#;
        let content: McpContent = serde_json::from_str(json).unwrap();
        match content {
            McpContent::Image { data, mime_type } => {
                assert_eq!(data, "base64data");
                assert_eq!(mime_type, "image/png");
            }
            _ => panic!("Expected image content"),
        }
    }

    #[test]
    fn test_mcp_client_status_equality() {
        assert_eq!(McpClientStatus::Connected, McpClientStatus::Connected);
        assert_eq!(McpClientStatus::Disconnected, McpClientStatus::Disconnected);
        assert_eq!(
            McpClientStatus::Error("crash".into()),
            McpClientStatus::Error("crash".into())
        );
        assert_ne!(McpClientStatus::Connected, McpClientStatus::Disconnected);
    }
}
