//! Streamable HTTP transport (MCP spec 2025-03-26).
//!
//! Single-endpoint transport: all JSON-RPC messages are sent as HTTP POST to one URL.
//! Server can respond with either `application/json` (single response) or
//! `text/event-stream` (SSE stream with response events).
//! Supports `Mcp-Session-Id` for session management.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use pylos_core::PylosError;
use reqwest::Client;
use tokio::sync::RwLock;

use super::jsonrpc::{JsonRpcRequest, JsonRpcResponse};
use super::transport_trait::McpTransport;
use super::types::McpClientStatus;

/// Default timeout for HTTP requests (30 seconds).
const DEFAULT_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Configuration for Streamable HTTP transport.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub url: String,
    pub headers: HashMap<String, String>,
}

/// Streamable HTTP transport: sends JSON-RPC via POST, handles JSON and SSE responses.
pub struct HttpTransport {
    url: String,
    client: Client,
    headers: HashMap<String, String>,
    session_id: Arc<RwLock<Option<String>>>,
    status: Arc<RwLock<McpClientStatus>>,
}

impl HttpTransport {
    /// Create a new HTTP transport connected to the given URL.
    ///
    /// The transport is immediately usable for sending requests.
    /// The `Mcp-Session-Id` is captured from the server's initialize response
    /// and automatically included in subsequent requests.
    pub fn new(config: &HttpConfig, status: Arc<RwLock<McpClientStatus>>) -> Self {
        let client = Client::builder()
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .build()
            .expect("Failed to build reqwest client");

        Self {
            url: config.url.clone(),
            client,
            headers: config.headers.clone(),
            session_id: Arc::new(RwLock::new(None)),
            status,
        }
    }

    /// Build a POST request with all required headers.
    fn build_request(&self, body: &str, session_id: &Option<String>) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(body.to_owned());

        // Add custom headers
        for (key, value) in &self.headers {
            req = req.header(key.as_str(), value.as_str());
        }

        // Add session ID if available
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid.as_str());
        }

        req
    }

    /// Parse an SSE stream response to extract the JSON-RPC response matching expected_id.
    async fn parse_sse_response(
        &self,
        response: reqwest::Response,
        expected_id: Option<u64>,
    ) -> Result<JsonRpcResponse, PylosError> {
        let mut event_stream = response.bytes_stream().eventsource();

        while let Some(event) = event_stream.next().await {
            let event = event.map_err(|e| {
                PylosError::Internal(format!("SSE parse error in HTTP response: {}", e))
            })?;

            // Default SSE event type is "message" (or empty)
            if event.event == "message" || event.event.is_empty() {
                let response: JsonRpcResponse =
                    serde_json::from_str(&event.data).map_err(|e| {
                        PylosError::Internal(format!(
                            "JSON-RPC parse error in SSE event: {} — raw: {}",
                            e, event.data
                        ))
                    })?;

                if response.id == expected_id {
                    return Ok(response);
                }

                // Log and skip non-matching messages (server notifications, etc.)
                tracing::debug!(
                    "Skipping SSE message with id={:?} (expected {:?})",
                    response.id,
                    expected_id
                );
            }
        }

        Err(PylosError::Internal(
            "SSE stream closed without matching response".into(),
        ))
    }

    /// Check if the transport is still in a usable state.
    async fn check_status(&self) -> Result<(), PylosError> {
        let status = self.status.read().await;
        match &*status {
            McpClientStatus::Connected => Ok(()),
            McpClientStatus::Disconnected => {
                Err(PylosError::Internal("MCP HTTP client is disconnected".into()))
            }
            McpClientStatus::Error(msg) => Err(PylosError::Internal(format!(
                "MCP HTTP client is in error state: {}",
                msg
            ))),
        }
    }
}

#[async_trait]
impl McpTransport for HttpTransport {
    async fn send_request(&self, request: &JsonRpcRequest) -> Result<JsonRpcResponse, PylosError> {
        self.check_status().await?;

        let expected_id = request.id;

        let body = serde_json::to_string(request).map_err(|e| {
            PylosError::Internal(format!("Failed to serialize JSON-RPC request: {}", e))
        })?;

        // Read current session ID
        let session_id = self.session_id.read().await.clone();

        let req = self.build_request(&body, &session_id);

        let response = req.send().await.map_err(|e| {
            if e.is_timeout() {
                PylosError::Timeout(format!("MCP HTTP request timeout: {}", self.url))
            } else if e.is_connect() {
                PylosError::Internal(format!(
                    "Failed to connect to MCP server at {}: {}",
                    self.url, e
                ))
            } else {
                PylosError::Internal(format!("HTTP request failed: {}", e))
            }
        })?;

        // Check for HTTP error status codes
        let status_code = response.status();
        if !status_code.is_success() {
            let body_text = response.text().await.unwrap_or_default();
            return Err(PylosError::ProviderError {
                provider: self.url.clone(),
                message: format!("HTTP {}: {}", status_code, body_text),
            });
        }

        // Capture Mcp-Session-Id from response headers (AC5)
        if let Some(new_session_id) = response.headers().get("mcp-session-id") {
            if let Ok(sid) = new_session_id.to_str() {
                let mut current_sid = self.session_id.write().await;
                *current_sid = Some(sid.to_owned());
                tracing::debug!(session_id = %sid, "Captured MCP session ID");
            }
        }

        // Determine response type from Content-Type header
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        if content_type.contains("text/event-stream") {
            // SSE stream response — parse events until we find our response
            self.parse_sse_response(response, expected_id).await
        } else {
            // JSON response (default path)
            let text = response.text().await.map_err(|e| {
                PylosError::Internal(format!("Failed to read HTTP response body: {}", e))
            })?;

            serde_json::from_str(&text).map_err(|e| {
                PylosError::Internal(format!(
                    "Failed to parse JSON-RPC response: {} — raw: {}",
                    e, text
                ))
            })
        }
    }

    async fn send_notification(&self, request: &JsonRpcRequest) -> Result<(), PylosError> {
        self.check_status().await?;

        let body = serde_json::to_string(request).map_err(|e| {
            PylosError::Internal(format!("Failed to serialize JSON-RPC notification: {}", e))
        })?;

        let session_id = self.session_id.read().await.clone();
        let req = self.build_request(&body, &session_id);

        let response = req.send().await.map_err(|e| {
            if e.is_timeout() {
                PylosError::Timeout(format!("MCP HTTP notification timeout: {}", self.url))
            } else {
                PylosError::Internal(format!("HTTP notification request failed: {}", e))
            }
        })?;

        let status_code = response.status();
        // Accept 200 OK or 202 Accepted for notifications
        if !status_code.is_success() {
            let body_text = response.text().await.unwrap_or_default();
            return Err(PylosError::ProviderError {
                provider: self.url.clone(),
                message: format!("HTTP {} on notification: {}", status_code, body_text),
            });
        }

        Ok(())
    }

    async fn shutdown(&self) -> Result<(), PylosError> {
        // Mark as disconnected
        {
            let mut status = self.status.write().await;
            *status = McpClientStatus::Disconnected;
        }

        // If we have a session ID, attempt to terminate the session via HTTP DELETE (best-effort)
        let session_id = self.session_id.read().await.clone();
        if let Some(sid) = session_id {
            let mut req = self.client.delete(&self.url).header("Mcp-Session-Id", &sid);

            for (key, value) in &self.headers {
                req = req.header(key.as_str(), value.as_str());
            }

            // Best-effort: don't fail if the server doesn't support DELETE (405)
            match req.send().await {
                Ok(resp) => {
                    tracing::debug!(
                        status = %resp.status(),
                        "MCP session termination response"
                    );
                }
                Err(e) => {
                    tracing::debug!("Failed to terminate MCP session (best-effort): {}", e);
                }
            }
        }

        Ok(())
    }
}
