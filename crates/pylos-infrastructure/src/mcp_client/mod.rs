//! MCP Client module: connects to MCP servers and exposes tool discovery/invocation.

pub mod client;
pub mod jsonrpc;
pub mod transport;
pub mod types;

// Re-exports for convenience
pub use client::McpClient;
pub use transport::StdioConfig;
pub use types::{McpClientStatus, McpContent, McpToolResult, McpToolSchema};
