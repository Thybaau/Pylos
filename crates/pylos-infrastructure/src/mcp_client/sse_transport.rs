//! Legacy HTTP+SSE transport (MCP spec 2024-11-05 — DEPRECATED but still in use).
//!
//! Two-endpoint protocol:
//! 1. Client opens GET to the SSE URL → receives SSE stream
//! 2. First event type `endpoint` provides the URL for POSTing JSON-RPC messages
//! 3. Client sends JSON-RPC via POST to that endpoint
//! 4. Server sends JSON-RPC responses/notifications as SSE `message` events on the stream

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use pylos_core::PylosError;
use reqwest::Client;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::time::{timeout, Duration};
use url::Url;

use super::jsonrpc::{JsonRpcRequest, JsonRpcResponse};
use super::transport_trait::McpTransport;
use super::types::McpClientStatus;

/// Default timeout for waiting for a response on the SSE stream.
const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for the initial connection and endpoint event.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Configuration for legacy SSE transport.
#[derive(Debug, Clone)]
pub struct SseConfig {
    pub url: String,
    pub headers: HashMap<String, String>,
}

/// Legacy SSE transport: GET stream for receiving, POST to endpoint for sending.
pub struct SseTransport {
    /// The POST endpoint URL received via the `endpoint` SSE event.
    post_endpoint: String,
    /// HTTP client for POST requests.
    client: Client,
    /// Custom headers to include in every request.
    headers: HashMap<String, String>,
    /// Current connection status.
    status: Arc<RwLock<McpClientStatus>>,
    /// Channel receiving JSON-RPC responses from the background SSE listener.
    response_rx: Arc<Mutex<mpsc::UnboundedReceiver<JsonRpcResponse>>>,
    /// Handle to the background SSE listener task (aborted on drop).
    _sse_listener: tokio::task::JoinHandle<()>,
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        self._sse_listener.abort();
    }
}

impl SseTransport {
    /// Connect to a legacy SSE MCP server.
    ///
    /// Opens a GET request to the SSE URL, waits for the `endpoint` event,
    /// then spawns a background task to consume the SSE stream and route responses
    /// to an internal channel.
    pub async fn connect(
        config: &SseConfig,
        status: Arc<RwLock<McpClientStatus>>,
    ) -> Result<Self, PylosError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(300)) // Long timeout for SSE stream (keep-alive)
            .build()
            .expect("Failed to build reqwest client");

        // Build the GET request for SSE stream
        let mut req = client
            .get(&config.url)
            .header("Accept", "text/event-stream");

        for (key, value) in &config.headers {
            req = req.header(key.as_str(), value.as_str());
        }

        let response = timeout(CONNECT_TIMEOUT, req.send())
            .await
            .map_err(|_| {
                PylosError::Timeout(format!(
                    "Timeout connecting to SSE MCP server at {}",
                    config.url
                ))
            })?
            .map_err(|e| {
                if e.is_connect() {
                    PylosError::Internal(format!(
                        "Failed to connect to MCP SSE server at {}: {}",
                        config.url, e
                    ))
                } else {
                    PylosError::Internal(format!("SSE connection request failed: {}", e))
                }
            })?;

        if !response.status().is_success() {
            let status_code = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(PylosError::ProviderError {
                provider: config.url.clone(),
                message: format!("SSE connection HTTP {}: {}", status_code, body),
            });
        }

        // Parse the base URL for resolving relative endpoint paths
        let base_url = Url::parse(&config.url).map_err(|e| {
            PylosError::Internal(format!("Invalid SSE URL '{}': {}", config.url, e))
        })?;

        // Create the SSE event stream from the response body
        let mut event_stream = response.bytes_stream().eventsource();

        // Wait for the `endpoint` event (first event in the legacy protocol)
        let post_endpoint = timeout(CONNECT_TIMEOUT, async {
            while let Some(event) = event_stream.next().await {
                let event = event.map_err(|e| {
                    PylosError::Internal(format!("SSE parse error while waiting for endpoint: {}", e))
                })?;

                if event.event == "endpoint" {
                    let endpoint_path = event.data.trim().to_owned();
                    // Resolve relative URLs against the base
                    let resolved = base_url.join(&endpoint_path).map_err(|e| {
                        PylosError::Internal(format!(
                            "Failed to resolve endpoint URL '{}' against base '{}': {}",
                            endpoint_path, base_url, e
                        ))
                    })?;
                    return Ok::<String, PylosError>(resolved.to_string());
                }

                // Skip any other events before endpoint (tolerant)
                tracing::debug!(
                    event_type = %event.event,
                    "Skipping non-endpoint SSE event during connection"
                );
            }
            Err(PylosError::Internal(
                "SSE stream closed without providing endpoint event".into(),
            ))
        })
        .await
        .map_err(|_| {
            PylosError::Timeout("Timeout waiting for endpoint event from SSE server".into())
        })??;

        tracing::info!(
            sse_url = %config.url,
            post_endpoint = %post_endpoint,
            "SSE transport connected, endpoint received"
        );

        // Spawn background task to consume the remaining SSE stream
        let (response_tx, response_rx) = mpsc::unbounded_channel::<JsonRpcResponse>();
        let status_clone = Arc::clone(&status);

        let sse_listener = tokio::spawn(async move {
            while let Some(event) = event_stream.next().await {
                match event {
                    Ok(ev) => {
                        // Only process "message" events (default SSE type)
                        if ev.event == "message" || ev.event.is_empty() {
                            match serde_json::from_str::<JsonRpcResponse>(&ev.data) {
                                Ok(response) => {
                                    if response_tx.send(response).is_err() {
                                        // Receiver dropped, stop listening
                                        break;
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Failed to parse SSE message as JSON-RPC: {} — raw: {}",
                                        e,
                                        ev.data
                                    );
                                }
                            }
                        } else {
                            tracing::debug!(
                                event_type = %ev.event,
                                "Ignoring non-message SSE event"
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!("SSE stream error: {}", e);
                        let mut s = status_clone.write().await;
                        if *s == McpClientStatus::Connected {
                            *s = McpClientStatus::Error(format!("SSE stream error: {}", e));
                        }
                        break;
                    }
                }
            }

            // Stream ended — mark as error if still connected
            let mut s = status_clone.write().await;
            if *s == McpClientStatus::Connected {
                *s = McpClientStatus::Error("SSE stream closed unexpectedly".into());
            }
        });

        Ok(Self {
            post_endpoint,
            client,
            headers: config.headers.clone(),
            status,
            response_rx: Arc::new(Mutex::new(response_rx)),
            _sse_listener: sse_listener,
        })
    }

    /// Build a POST request to the endpoint with custom headers.
    fn build_post(&self, body: &str) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .post(&self.post_endpoint)
            .header("Content-Type", "application/json")
            .body(body.to_owned());

        for (key, value) in &self.headers {
            req = req.header(key.as_str(), value.as_str());
        }

        req
    }

    /// Check if the transport is still in a usable state.
    async fn check_status(&self) -> Result<(), PylosError> {
        let status = self.status.read().await;
        match &*status {
            McpClientStatus::Connected => Ok(()),
            McpClientStatus::Disconnected => {
                Err(PylosError::Internal("MCP SSE client is disconnected".into()))
            }
            McpClientStatus::Error(msg) => Err(PylosError::Internal(format!(
                "MCP SSE client is in error state: {}",
                msg
            ))),
        }
    }
}

#[async_trait]
impl McpTransport for SseTransport {
    async fn send_request(&self, request: &JsonRpcRequest) -> Result<JsonRpcResponse, PylosError> {
        self.check_status().await?;

        let expected_id = request.id;

        let body = serde_json::to_string(request).map_err(|e| {
            PylosError::Internal(format!("Failed to serialize JSON-RPC request: {}", e))
        })?;

        // POST the request to the endpoint
        let req = self.build_post(&body);
        let post_response = req.send().await.map_err(|e| {
            if e.is_timeout() {
                PylosError::Timeout(format!(
                    "Timeout posting to MCP SSE endpoint: {}",
                    self.post_endpoint
                ))
            } else {
                PylosError::Internal(format!("Failed to POST to SSE endpoint: {}", e))
            }
        })?;

        if !post_response.status().is_success() {
            let status_code = post_response.status();
            let body_text = post_response.text().await.unwrap_or_default();
            return Err(PylosError::ProviderError {
                provider: self.post_endpoint.clone(),
                message: format!("HTTP {} on SSE POST: {}", status_code, body_text),
            });
        }

        // Wait for the response on the SSE stream (matched by id)
        let mut rx = self.response_rx.lock().await;
        let response = timeout(DEFAULT_RESPONSE_TIMEOUT, async {
            loop {
                match rx.recv().await {
                    Some(resp) => {
                        if resp.id == expected_id {
                            return Ok(resp);
                        }
                        // Non-matching response (e.g. server notification) — skip
                        tracing::debug!(
                            "Skipping SSE response with id={:?} (expected {:?})",
                            resp.id,
                            expected_id
                        );
                    }
                    None => {
                        return Err(PylosError::Internal(
                            "SSE response channel closed — stream terminated".into(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            PylosError::Timeout(format!(
                "Timeout waiting for SSE response to request {:?}",
                expected_id
            ))
        })??;

        Ok(response)
    }

    async fn send_notification(&self, request: &JsonRpcRequest) -> Result<(), PylosError> {
        self.check_status().await?;

        let body = serde_json::to_string(request).map_err(|e| {
            PylosError::Internal(format!("Failed to serialize JSON-RPC notification: {}", e))
        })?;

        let req = self.build_post(&body);
        let response = req.send().await.map_err(|e| {
            if e.is_timeout() {
                PylosError::Timeout(format!(
                    "Timeout posting notification to SSE endpoint: {}",
                    self.post_endpoint
                ))
            } else {
                PylosError::Internal(format!("Failed to POST notification to SSE endpoint: {}", e))
            }
        })?;

        if !response.status().is_success() {
            let status_code = response.status();
            let body_text = response.text().await.unwrap_or_default();
            return Err(PylosError::ProviderError {
                provider: self.post_endpoint.clone(),
                message: format!("HTTP {} on SSE notification POST: {}", status_code, body_text),
            });
        }

        Ok(())
    }

    async fn shutdown(&self) -> Result<(), PylosError> {
        // Mark as disconnected — the Drop impl will abort the SSE listener
        let mut status = self.status.write().await;
        *status = McpClientStatus::Disconnected;
        Ok(())
    }
}
