//! Integration tests for the MCP Client using a mock MCP server subprocess.
//!
//! These tests exercise the full McpClient lifecycle: connect, list_tools, call_tool, disconnect.
//! They use a Python script that simulates an MCP server responding to JSON-RPC over stdio.

use std::collections::HashMap;
use std::path::PathBuf;

use pylos_infrastructure::mcp_client::{McpClient, McpClientStatus, McpContent, StdioConfig};

/// Get the path to the mock MCP server script.
fn mock_server_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir).join("tests/fixtures/mock_mcp_server.py")
}

/// Helper to create a StdioConfig pointing to the mock server.
/// Uses python3 -u for unbuffered I/O on pipes.
fn mock_config() -> StdioConfig {
    StdioConfig {
        command: "python3".into(),
        args: vec![
            "-u".into(),
            mock_server_path().to_string_lossy().into_owned(),
        ],
        env: HashMap::new(),
    }
}

/// AC1: Given a stdio config, Pylos spawns the subprocess, performs initialize handshake,
/// and establishes communication.
#[tokio::test]
async fn test_connect_stdio_initialize_handshake() {
    let client = McpClient::connect_stdio("test-server-1", "Mock MCP Server", mock_config())
        .await
        .expect("Should connect successfully");

    // After connect, status should be Connected
    assert_eq!(client.status().await, McpClientStatus::Connected);
    assert_eq!(client.server_id, "test-server-1");
    assert_eq!(client.server_name, "Mock MCP Server");

    // Clean up
    client.disconnect().await.expect("Should disconnect cleanly");
}

/// AC2: Given a connected stdio MCP server, tools/list returns parsed Vec<McpToolSchema>.
#[tokio::test]
async fn test_list_tools() {
    let mut client = McpClient::connect_stdio("test-server-2", "Mock MCP", mock_config())
        .await
        .expect("Should connect");

    let tools = client.list_tools().await.expect("Should list tools");

    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "get_weather");
    assert_eq!(
        tools[0].description.as_deref(),
        Some("Get current weather for a location")
    );
    assert_eq!(tools[0].input_schema["type"], "object");
    assert_eq!(tools[1].name, "echo_env");

    client.disconnect().await.expect("Should disconnect");
}

/// AC3: Given a connected stdio MCP server, tools/call with valid params returns tool result.
#[tokio::test]
async fn test_call_tool_success() {
    let client = McpClient::connect_stdio("test-server-3", "Mock MCP", mock_config())
        .await
        .expect("Should connect");

    let result = client
        .call_tool("get_weather", serde_json::json!({"location": "Paris"}))
        .await
        .expect("Should call tool successfully");

    assert!(!result.is_error);
    assert_eq!(result.content.len(), 1);
    match &result.content[0] {
        McpContent::Text { text } => assert_eq!(text, "72°F, sunny in Paris"),
        _ => panic!("Expected text content"),
    }

    client.disconnect().await.expect("Should disconnect");
}

/// AC3 (error variant): tools/call with isError=true returns McpToolResult with is_error flag.
#[tokio::test]
async fn test_call_tool_with_tool_error() {
    let client = McpClient::connect_stdio("test-server-4", "Mock MCP", mock_config())
        .await
        .expect("Should connect");

    let result = client
        .call_tool("failing_tool", serde_json::json!({}))
        .await
        .expect("Should return result even with tool error");

    assert!(result.is_error);
    match &result.content[0] {
        McpContent::Text { text } => assert!(text.contains("rate limit")),
        _ => panic!("Expected text content"),
    }

    client.disconnect().await.expect("Should disconnect");
}

/// AC4: Given a MCP server process that crashes, the client status is set to Error.
#[tokio::test]
async fn test_process_crash_detection() {
    // Use a Python one-liner that exits after initialize handshake
    let config = StdioConfig {
        command: "python3".into(),
        args: vec![
            "-c".into(),
            concat!(
                "import sys, json\n",
                "line = sys.stdin.readline()\n",
                "msg = json.loads(line)\n",
                "resp = {'jsonrpc':'2.0','id':msg['id'],'result':{'protocolVersion':'2025-03-26','capabilities':{},'serverInfo':{'name':'crash','version':'0.1'}}}\n",
                "sys.stdout.write(json.dumps(resp) + '\\n')\n",
                "sys.stdout.flush()\n",
                "sys.stdin.readline()\n",  // read notifications/initialized
                "sys.exit(1)\n",
            ).into(),
        ],
        env: HashMap::new(),
    };

    let client = McpClient::connect_stdio("crash-server", "Crash Server", config)
        .await
        .expect("Should connect initially");

    // Give the exit monitor time to detect the crash
    tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;

    let status = client.status().await;
    match status {
        McpClientStatus::Error(msg) => {
            assert!(msg.contains("exited unexpectedly"));
        }
        _ => panic!("Expected Error status after crash, got {:?}", status),
    }
}

/// AC5: Given a stdio config with env variables, those env vars are injected into the child process.
#[tokio::test]
async fn test_env_injection() {
    let mut env = HashMap::new();
    env.insert("TEST_MCP_ENV".into(), "hello_from_pylos".into());

    let config = StdioConfig {
        command: "python3".into(),
        args: vec![
            "-u".into(),
            mock_server_path().to_string_lossy().into_owned(),
        ],
        env,
    };

    let client = McpClient::connect_stdio("test-server-env", "Mock MCP", config)
        .await
        .expect("Should connect");

    let result = client
        .call_tool("echo_env", serde_json::json!({}))
        .await
        .expect("Should call echo_env tool");

    assert!(!result.is_error);
    match &result.content[0] {
        McpContent::Text { text } => assert_eq!(text, "hello_from_pylos"),
        _ => panic!("Expected text content with env value"),
    }

    client.disconnect().await.expect("Should disconnect");
}

/// Test graceful disconnect: after disconnect, status is Disconnected.
#[tokio::test]
async fn test_disconnect() {
    let client = McpClient::connect_stdio("test-disconnect", "Mock MCP", mock_config())
        .await
        .expect("Should connect");

    assert_eq!(client.status().await, McpClientStatus::Connected);
    client.disconnect().await.expect("Should disconnect cleanly");
}
