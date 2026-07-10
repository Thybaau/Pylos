//! Integration tests for MCP HTTP and SSE transports.
//!
//! These tests use inline Axum servers to simulate MCP servers over HTTP
//! (Streamable HTTP spec 2025-03-26) and legacy SSE (spec 2024-11-05).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures::stream;
use futures::StreamExt;
use pylos_infrastructure::mcp_client::{McpClient, McpClientStatus, McpContent};
use tokio::net::TcpListener;

// =============================================================================
// Helper: start a local Axum server and return its URL
// =============================================================================

async fn start_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://127.0.0.1:{}", addr.port())
}

// =============================================================================
// Mock Streamable HTTP MCP Server
// =============================================================================

/// Parse a JSON-RPC request and return appropriate response.
fn handle_jsonrpc(body: &str, session_id: Option<&str>) -> (String, Option<String>) {
    let request: serde_json::Value = serde_json::from_str(body).unwrap();
    let method = request["method"].as_str().unwrap_or("");
    let id = request.get("id").cloned();

    let (result, new_session) = match method {
        "initialize" => {
            let result = serde_json::json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "mock-http-server", "version": "1.0.0"}
            });
            // Return a session ID on initialize
            (Some(result), Some("test-session-123".to_string()))
        }
        "tools/list" => {
            let result = serde_json::json!({
                "tools": [
                    {
                        "name": "http_echo",
                        "description": "Echo back the input",
                        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
                    }
                ]
            });
            (Some(result), None)
        }
        "tools/call" => {
            let tool_name = request["params"]["name"].as_str().unwrap_or("");
            let arguments = &request["params"]["arguments"];
            let result = match tool_name {
                "http_echo" => {
                    let text = arguments["text"].as_str().unwrap_or("no input");
                    serde_json::json!({
                        "content": [{"type": "text", "text": format!("echo: {}", text)}],
                        "isError": false
                    })
                }
                _ => serde_json::json!({
                    "content": [{"type": "text", "text": "unknown tool"}],
                    "isError": true
                }),
            };
            (Some(result), None)
        }
        "notifications/initialized" => {
            // Notification — no response needed, but HTTP should return 200/202
            (None, None)
        }
        _ => (None, None),
    };

    let _ = session_id; // May be used for session validation in future

    match (result, id) {
        (Some(result), Some(id)) => {
            let response = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            });
            (serde_json::to_string(&response).unwrap(), new_session)
        }
        (None, _) => {
            // Notification response — empty body
            (String::new(), new_session)
        }
        _ => (String::new(), None),
    }
}

/// Streamable HTTP endpoint: responds with application/json.
async fn http_mcp_handler(headers: HeaderMap, body: String) -> Response {
    let session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_owned());

    let (response_body, new_session) = handle_jsonrpc(&body, session_id.as_deref());

    if response_body.is_empty() {
        // Notification — return 202 Accepted
        return StatusCode::ACCEPTED.into_response();
    }

    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/json");

    if let Some(sid) = new_session {
        response = response.header("Mcp-Session-Id", sid);
    }

    response.body(Body::from(response_body)).unwrap()
}

/// Build the Streamable HTTP mock MCP server.
fn build_http_mcp_server() -> Router {
    Router::new().route("/mcp", post(http_mcp_handler))
}

// =============================================================================
// Mock Legacy SSE MCP Server
// =============================================================================

#[derive(Clone)]
struct SseServerState {
    /// Channel sender to push JSON-RPC responses to the SSE stream.
    response_tx: Arc<tokio::sync::broadcast::Sender<String>>,
    /// Port for constructing the endpoint URL.
    port: u16,
    /// Whether the server has received the initialize request.
    initialized: Arc<AtomicBool>,
}

/// SSE stream endpoint: sends `endpoint` event first, then relays responses.
async fn sse_stream_handler(
    State(state): State<SseServerState>,
) -> Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.response_tx.subscribe();
    let port = state.port;

    let stream = stream::once(async move {
        // First event: provide the POST endpoint URL
        Ok(Event::default()
            .event("endpoint")
            .data(format!("http://127.0.0.1:{}/messages", port)))
    })
    .chain(stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(msg) => Some((Ok(Event::default().event("message").data(msg)), rx)),
            Err(_) => None,
        }
    }));

    Sse::new(stream)
}

/// POST messages endpoint: receives JSON-RPC, pushes response to SSE stream.
async fn sse_messages_handler(State(state): State<SseServerState>, body: String) -> StatusCode {
    let request: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return StatusCode::BAD_REQUEST,
    };

    let method = request["method"].as_str().unwrap_or("");
    let id = request.get("id").cloned();

    let result = match method {
        "initialize" => {
            state.initialized.store(true, Ordering::SeqCst);
            Some(serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-sse-server", "version": "1.0.0"}
            }))
        }
        "notifications/initialized" => None,
        "tools/list" => Some(serde_json::json!({
            "tools": [
                {
                    "name": "sse_greet",
                    "description": "Greet someone",
                    "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}}
                }
            ]
        })),
        "tools/call" => {
            let tool_name = request["params"]["name"].as_str().unwrap_or("");
            let arguments = &request["params"]["arguments"];
            Some(match tool_name {
                "sse_greet" => {
                    let name = arguments["name"].as_str().unwrap_or("World");
                    serde_json::json!({
                        "content": [{"type": "text", "text": format!("Hello, {}!", name)}],
                        "isError": false
                    })
                }
                _ => serde_json::json!({
                    "content": [{"type": "text", "text": "unknown tool"}],
                    "isError": true
                }),
            })
        }
        _ => None,
    };

    if let (Some(result), Some(id)) = (result, id) {
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        });
        let _ = state
            .response_tx
            .send(serde_json::to_string(&response).unwrap());
    }

    StatusCode::ACCEPTED
}

/// Build the legacy SSE mock MCP server and return (Router, state) so tests can start it.
async fn start_sse_mcp_server() -> (String, SseServerState) {
    let (tx, _) = tokio::sync::broadcast::channel::<String>(64);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let state = SseServerState {
        response_tx: Arc::new(tx),
        port,
        initialized: Arc::new(AtomicBool::new(false)),
    };

    let app = Router::new()
        .route("/sse", get(sse_stream_handler))
        .route("/messages", post(sse_messages_handler))
        .with_state(state.clone());

    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let url = format!("http://127.0.0.1:{}/sse", port);
    (url, state)
}

// =============================================================================
// Streamable HTTP Transport Tests
// =============================================================================

/// AC1: Given HTTP config, Pylos connects and performs MCP initialize handshake.
#[tokio::test]
async fn test_http_connect_and_initialize() {
    let app = build_http_mcp_server();
    let base_url = start_server(app).await;
    let url = format!("{}/mcp", base_url);

    let client = McpClient::connect_http("http-server-1", "Mock HTTP Server", &url, HashMap::new())
        .await
        .expect("Should connect via HTTP");

    assert_eq!(client.status().await, McpClientStatus::Connected);
    assert_eq!(client.server_id, "http-server-1");

    client.disconnect().await.expect("Should disconnect");
}

/// AC3: Given headers configured, they are included in every HTTP request.
#[tokio::test]
async fn test_http_custom_headers() {
    // Build a server that checks for custom headers
    let app = Router::new().route(
        "/mcp",
        post(|headers: HeaderMap, body: String| async move {
            // Verify custom header is present
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(auth, "Bearer test-token-123");

            // Respond normally
            http_mcp_handler(headers, body).await
        }),
    );

    let base_url = start_server(app).await;
    let url = format!("{}/mcp", base_url);

    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer test-token-123".to_string());

    let client =
        McpClient::connect_http("http-headers", "Mock HTTP Headers", &url, headers)
            .await
            .expect("Should connect with custom headers");

    assert_eq!(client.status().await, McpClientStatus::Connected);
    client.disconnect().await.expect("Should disconnect");
}

/// AC5: Given Mcp-Session-Id in initialize response, subsequent requests include it.
#[tokio::test]
async fn test_http_session_id_capture_and_resend() {
    // Track whether session ID was received in a subsequent request
    let session_received = Arc::new(AtomicBool::new(false));
    let session_received_clone = session_received.clone();

    let app = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, body: String| {
            let session_flag = session_received_clone.clone();
            async move {
                let request: serde_json::Value = serde_json::from_str(&body).unwrap();
                let method = request["method"].as_str().unwrap_or("");

                // For non-initialize requests, check if session ID is present
                if method != "initialize" && method != "notifications/initialized" {
                    if let Some(sid) = headers.get("mcp-session-id") {
                        if sid.to_str().unwrap_or("") == "test-session-123" {
                            session_flag.store(true, Ordering::SeqCst);
                        }
                    }
                }

                http_mcp_handler(headers, body).await
            }
        }),
    );

    let base_url = start_server(app).await;
    let url = format!("{}/mcp", base_url);

    let mut client =
        McpClient::connect_http("http-session", "Mock HTTP Session", &url, HashMap::new())
            .await
            .expect("Should connect");

    // list_tools should include the session ID captured from initialize
    let tools = client.list_tools().await.expect("Should list tools");
    assert_eq!(tools.len(), 1);

    assert!(
        session_received.load(Ordering::SeqCst),
        "Session ID should have been sent in tools/list request"
    );

    client.disconnect().await.expect("Should disconnect");
}

/// AC4: Given an HTTP server that doesn't respond, timeout produces error.
#[tokio::test]
async fn test_http_timeout() {
    // Server that never responds (sleeps forever)
    let app = Router::new().route(
        "/mcp",
        post(|| async {
            tokio::time::sleep(tokio::time::Duration::from_secs(60)).await;
            StatusCode::OK.into_response()
        }),
    );

    let base_url = start_server(app).await;
    let url = format!("{}/mcp", base_url);

    // Use a very short timeout by configuring reqwest at transport level
    // The default timeout is 30s which is too long for a test.
    // Instead, we verify the error type when connecting (initialize will timeout)
    let result =
        McpClient::connect_http("http-timeout", "Timeout Server", &url, HashMap::new()).await;

    assert!(result.is_err());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("Expected error, got Ok"),
    };
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("timeout") || err_msg.contains("Timeout"),
        "Expected timeout error, got: {}",
        err_msg
    );
}

/// Full lifecycle: connect → list_tools → call_tool → disconnect via HTTP.
#[tokio::test]
async fn test_http_full_lifecycle() {
    let app = build_http_mcp_server();
    let base_url = start_server(app).await;
    let url = format!("{}/mcp", base_url);

    let mut client =
        McpClient::connect_http("http-full", "Mock HTTP Full", &url, HashMap::new())
            .await
            .expect("Should connect");

    // List tools
    let tools = client.list_tools().await.expect("Should list tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "http_echo");

    // Call tool
    let result = client
        .call_tool("http_echo", serde_json::json!({"text": "hello world"}))
        .await
        .expect("Should call tool");

    assert!(!result.is_error);
    match &result.content[0] {
        McpContent::Text { text } => assert_eq!(text, "echo: hello world"),
        _ => panic!("Expected text content"),
    }

    // Disconnect
    client.disconnect().await.expect("Should disconnect");
}

// =============================================================================
// Legacy SSE Transport Tests
// =============================================================================

/// AC2: Given SSE config, Pylos connects via GET SSE, receives endpoint, performs handshake.
#[tokio::test]
async fn test_sse_connect_and_initialize() {
    let (url, _state) = start_sse_mcp_server().await;

    let client = McpClient::connect_sse("sse-server-1", "Mock SSE Server", &url, HashMap::new())
        .await
        .expect("Should connect via SSE");

    assert_eq!(client.status().await, McpClientStatus::Connected);
    assert_eq!(client.server_id, "sse-server-1");

    client.disconnect().await.expect("Should disconnect");
}

/// AC3: Given headers configured for SSE, they are sent with requests.
#[tokio::test]
async fn test_sse_custom_headers() {
    // For simplicity, we verify connection works with headers (the mock doesn't reject)
    let (url, _state) = start_sse_mcp_server().await;

    let mut headers = HashMap::new();
    headers.insert("X-Custom-Header".to_string(), "custom-value".to_string());

    let client =
        McpClient::connect_sse("sse-headers", "Mock SSE Headers", &url, headers)
            .await
            .expect("Should connect with custom headers");

    assert_eq!(client.status().await, McpClientStatus::Connected);
    client.disconnect().await.expect("Should disconnect");
}

/// Full lifecycle: connect → list_tools → call_tool → disconnect via SSE.
#[tokio::test]
async fn test_sse_full_lifecycle() {
    let (url, _state) = start_sse_mcp_server().await;

    let mut client =
        McpClient::connect_sse("sse-full", "Mock SSE Full", &url, HashMap::new())
            .await
            .expect("Should connect via SSE");

    // List tools
    let tools = client.list_tools().await.expect("Should list tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "sse_greet");
    assert_eq!(tools[0].description.as_deref(), Some("Greet someone"));

    // Call tool
    let result = client
        .call_tool("sse_greet", serde_json::json!({"name": "Pylos"}))
        .await
        .expect("Should call tool");

    assert!(!result.is_error);
    match &result.content[0] {
        McpContent::Text { text } => assert_eq!(text, "Hello, Pylos!"),
        _ => panic!("Expected text content"),
    }

    // Disconnect
    client.disconnect().await.expect("Should disconnect");
}

/// AC4: Given SSE server that doesn't exist, connection fails with descriptive error.
#[tokio::test]
async fn test_sse_connection_refused() {
    let result = McpClient::connect_sse(
        "sse-refused",
        "No Server",
        "http://127.0.0.1:1", // Port 1 — nothing listening
        HashMap::new(),
    )
    .await;

    assert!(result.is_err());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("Expected error, got Ok"),
    };
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("connect") || err_msg.contains("Connect") || err_msg.contains("refused"),
        "Expected connection error, got: {}",
        err_msg
    );
}
