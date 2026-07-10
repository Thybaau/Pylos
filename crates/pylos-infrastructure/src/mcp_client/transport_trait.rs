//! Async trait abstraction for MCP transport layers.
//!
//! This trait defines the contract that all MCP transports (stdio, HTTP, SSE) must implement,
//! allowing `McpClient` to operate polymorphically over any transport.

use async_trait::async_trait;
use pylos_core::PylosError;

use super::jsonrpc::{JsonRpcRequest, JsonRpcResponse};

/// Trait abstraction for MCP transport layers.
///
/// Implemented by `StdioTransport`, `HttpTransport`, and `SseTransport`.
/// Each transport is responsible for sending JSON-RPC messages to a remote MCP server
/// and receiving responses through its specific wire protocol.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Send a JSON-RPC request and wait for the corresponding response.
    async fn send_request(&self, request: &JsonRpcRequest) -> Result<JsonRpcResponse, PylosError>;

    /// Send a JSON-RPC notification (no response expected).
    async fn send_notification(&self, request: &JsonRpcRequest) -> Result<(), PylosError>;

    /// Gracefully shut down the transport, releasing any resources.
    async fn shutdown(&self) -> Result<(), PylosError>;
}
