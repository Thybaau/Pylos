//! MCP Client module: connects to MCP servers and exposes tool discovery/invocation.

pub mod client;
pub mod http_transport;
pub mod jsonrpc;
pub mod manager;
pub mod sse_transport;
pub mod transport;
pub mod transport_trait;
pub mod types;

// Re-exports for convenience
pub use client::McpClient;
pub use http_transport::HttpConfig;
pub use manager::McpClientManager;
pub use sse_transport::SseConfig;
pub use transport::StdioConfig;
pub use transport_trait::McpTransport;
pub use types::{McpClientStatus, McpContent, McpToolResult, McpToolSchema};
