//! Stdio transport layer: subprocess spawning and newline-delimited JSON-RPC I/O.

use std::collections::HashMap;
use std::process::ExitStatus;
use std::sync::Arc;

use async_trait::async_trait;
use pylos_core::PylosError;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex, RwLock};
use tokio::time::{timeout, Duration};

use super::jsonrpc::{JsonRpcRequest, JsonRpcResponse};
use super::transport_trait::McpTransport;
use super::types::McpClientStatus;

/// Default timeout for sending a request and waiting for its response.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration for spawning a stdio MCP server subprocess.
#[derive(Debug, Clone)]
pub struct StdioConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// Stdio transport: manages a child process and provides JSON-RPC I/O over stdin/stdout.
pub struct StdioTransport {
    stdin: Arc<Mutex<ChildStdin>>,
    reader: Arc<Mutex<BufReader<ChildStdout>>>,
    child: Arc<Mutex<Child>>,
    status: Arc<RwLock<McpClientStatus>>,
    _stderr_drain: tokio::task::JoinHandle<()>,
    exit_notify: Arc<tokio::sync::Notify>,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // Signal the exit monitor to stop
        self.exit_notify.notify_one();

        // Attempt to kill the child process to prevent orphaned zombies.
        // We use try_lock to avoid blocking in a Drop impl (which must be sync).
        if let Ok(mut child) = self.child.try_lock() {
            // First try a non-blocking wait to see if already exited
            match child.try_wait() {
                Ok(Some(_)) => {
                    // Already exited, nothing to do
                }
                _ => {
                    // Still running or error checking — kill it
                    let _ = child.start_kill();
                }
            }
        }

        // Abort the stderr drain task to prevent leaking
        self._stderr_drain.abort();
    }
}

impl StdioTransport {
    /// Spawn a subprocess with the given configuration and return a transport.
    ///
    /// The subprocess stdin/stdout are used for JSON-RPC communication.
    /// stderr is drained and logged via `tracing::debug!`.
    /// A background task monitors the process for unexpected exits.
    pub async fn spawn(
        config: &StdioConfig,
        status: Arc<RwLock<McpClientStatus>>,
    ) -> Result<Self, PylosError> {
        let mut cmd = tokio::process::Command::new(&config.command);
        cmd.args(&config.args);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        // Inject environment variables (AC5)
        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().map_err(|e| {
            PylosError::Internal(format!(
                "Failed to spawn MCP server '{}': {}",
                config.command, e
            ))
        })?;

        let child_stdin = child.stdin.take().ok_or_else(|| {
            PylosError::Internal("Failed to capture stdin of MCP subprocess".into())
        })?;

        let child_stdout = child.stdout.take().ok_or_else(|| {
            PylosError::Internal("Failed to capture stdout of MCP subprocess".into())
        })?;

        let child_stderr = child.stderr.take().ok_or_else(|| {
            PylosError::Internal("Failed to capture stderr of MCP subprocess".into())
        })?;

        let stdin = Arc::new(Mutex::new(child_stdin));
        let reader = Arc::new(Mutex::new(BufReader::new(child_stdout)));
        let child = Arc::new(Mutex::new(child));
        let exit_notify = Arc::new(tokio::sync::Notify::new());

        // Drain stderr in background to prevent buffer deadlock
        let stderr_drain = tokio::spawn(async move {
            let mut stderr_reader = BufReader::new(child_stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match stderr_reader.read_line(&mut line).await {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        tracing::debug!(target: "mcp_stderr", "{}", line.trim_end());
                    }
                    Err(_) => break,
                }
            }
        });

        // Monitor process exit in background (AC4).
        // Uses a periodic poll rather than holding the child lock indefinitely.
        let exit_child = Arc::clone(&child);
        let exit_status = Arc::clone(&status);
        let exit_notify_clone = Arc::clone(&exit_notify);
        tokio::spawn(async move {
            let exit_result: Result<ExitStatus, std::io::Error>;
            loop {
                // Try to check if the process has exited without blocking forever
                {
                    let mut child_guard = exit_child.lock().await;
                    match child_guard.try_wait() {
                        Ok(Some(exit_code)) => {
                            exit_result = Ok(exit_code);
                            break;
                        }
                        Ok(None) => {
                            // Still running, drop the lock and wait a bit
                        }
                        Err(e) => {
                            exit_result = Err(e);
                            break;
                        }
                    }
                }
                // Check every 50ms; also listen for shutdown notification
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    _ = exit_notify_clone.notified() => {
                        // Shutdown requested, stop monitoring
                        return;
                    }
                }
            }

            match exit_result {
                Ok(exit_status_code) => {
                    let mut s = exit_status.write().await;
                    // Only set error if we were still connected (not a graceful disconnect)
                    if *s == McpClientStatus::Connected {
                        *s = McpClientStatus::Error(format!(
                            "MCP server process exited unexpectedly with {}",
                            exit_status_code
                        ));
                    }
                }
                Err(e) => {
                    let mut s = exit_status.write().await;
                    if *s == McpClientStatus::Connected {
                        *s = McpClientStatus::Error(format!(
                            "Failed to wait on MCP server process: {}",
                            e
                        ));
                    }
                }
            }
        });

        Ok(Self {
            stdin,
            reader,
            child,
            status,
            _stderr_drain: stderr_drain,
            exit_notify,
        })
    }

    /// Send a JSON-RPC request and wait for the corresponding response.
    pub async fn send_request(
        &self,
        request: &JsonRpcRequest,
    ) -> Result<JsonRpcResponse, PylosError> {
        self.check_status().await?;

        let request_id = request.id;

        // Serialize and send
        self.write_message(request).await?;

        // Read response, skipping notifications (messages without matching id)
        let response = timeout(DEFAULT_REQUEST_TIMEOUT, self.read_response(request_id))
            .await
            .map_err(|_| {
                PylosError::Timeout(format!(
                    "Timeout waiting for response to request {:?} (method: {})",
                    request_id, request.method
                ))
            })??;

        Ok(response)
    }

    /// Send a JSON-RPC notification (no response expected).
    pub async fn send_notification(&self, request: &JsonRpcRequest) -> Result<(), PylosError> {
        self.check_status().await?;
        self.write_message(request).await
    }

    /// Gracefully shut down the subprocess: close stdin, wait, then SIGTERM/SIGKILL.
    pub async fn shutdown(&self) -> Result<(), PylosError> {
        // Signal the exit monitor to stop
        self.exit_notify.notify_one();

        // Mark as disconnected first to prevent further operations
        {
            let mut status = self.status.write().await;
            *status = McpClientStatus::Disconnected;
        }

        // Close stdin to signal the child to exit
        {
            let mut stdin = self.stdin.lock().await;
            let _ = stdin.shutdown().await;
        }

        // Give the process a short time to exit gracefully, then kill
        let mut child_guard = self.child.lock().await;
        let wait_result = timeout(Duration::from_millis(500), child_guard.wait()).await;

        match wait_result {
            Ok(Ok(_)) => {
                // Process exited gracefully
            }
            _ => {
                // Force kill if still running
                let _ = child_guard.kill().await;
                let _ = child_guard.wait().await;
            }
        }

        Ok(())
    }

    /// Write a JSON-RPC message as a single line to stdin.
    async fn write_message(&self, request: &JsonRpcRequest) -> Result<(), PylosError> {
        let mut json = serde_json::to_string(request).map_err(|e| {
            PylosError::Internal(format!("Failed to serialize JSON-RPC request: {}", e))
        })?;
        json.push('\n');

        let mut stdin = self.stdin.lock().await;
        stdin.write_all(json.as_bytes()).await.map_err(|e| {
            PylosError::Internal(format!("Failed to write to MCP server stdin: {}", e))
        })?;
        stdin.flush().await.map_err(|e| {
            PylosError::Internal(format!("Failed to flush MCP server stdin: {}", e))
        })?;
        Ok(())
    }

    /// Read lines from stdout until we find a response matching the expected request ID.
    /// Notifications and messages with non-matching IDs are silently skipped.
    async fn read_response(
        &self,
        expected_id: Option<u64>,
    ) -> Result<JsonRpcResponse, PylosError> {
        let mut reader = self.reader.lock().await;
        let mut line = String::new();

        loop {
            line.clear();
            let bytes_read = reader.read_line(&mut line).await.map_err(|e| {
                PylosError::Internal(format!("Failed to read from MCP server stdout: {}", e))
            })?;

            if bytes_read == 0 {
                return Err(PylosError::Internal(
                    "MCP server stdout closed unexpectedly (EOF)".into(),
                ));
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Try to parse as JSON-RPC response; skip non-JSON lines gracefully
            let response: JsonRpcResponse = match serde_json::from_str(trimmed) {
                Ok(resp) => resp,
                Err(e) => {
                    tracing::warn!(
                        "Skipping non-JSON line from MCP server stdout: {} — raw: {}",
                        e,
                        trimmed
                    );
                    continue;
                }
            };

            // Skip notifications (no id) or non-matching responses
            if response.id == expected_id {
                return Ok(response);
            }

            // Log and skip unsolicited messages (notifications from server, etc.)
            tracing::debug!(
                "Skipping unsolicited message (id={:?}, expected={:?})",
                response.id,
                expected_id
            );
        }
    }

    /// Check if the transport is still in a usable state.
    async fn check_status(&self) -> Result<(), PylosError> {
        let status = self.status.read().await;
        match &*status {
            McpClientStatus::Connected => Ok(()),
            McpClientStatus::Disconnected => {
                Err(PylosError::Internal("MCP client is disconnected".into()))
            }
            McpClientStatus::Error(msg) => Err(PylosError::Internal(format!(
                "MCP client is in error state: {}",
                msg
            ))),
        }
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn send_request(&self, request: &JsonRpcRequest) -> Result<JsonRpcResponse, PylosError> {
        StdioTransport::send_request(self, request).await
    }

    async fn send_notification(&self, request: &JsonRpcRequest) -> Result<(), PylosError> {
        StdioTransport::send_notification(self, request).await
    }

    async fn shutdown(&self) -> Result<(), PylosError> {
        StdioTransport::shutdown(self).await
    }
}
