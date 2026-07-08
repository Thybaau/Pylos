//! Tests for McpTransportConfig — serde, CRUD, backward compat.

use std::collections::HashMap;

use pylos_application::McpServerStore;
use pylos_core::domain::mcp_server::{
    McpServer, McpServerStatus, McpServerType, McpTransportConfig,
};

fn make_server(id: &str, transport_config: Option<McpTransportConfig>) -> McpServer {
    McpServer {
        id: id.to_string(),
        name: format!("server-{id}"),
        server_type: McpServerType::Python,
        status: McpServerStatus::Active,
        target_url: Some("http://localhost:8080".to_string()),
        container_image: None,
        env_vars: None,
        virtual_key_id: None,
        team_id: None,
        transport_config,
        created_at: 1000,
        updated_at: 1000,
    }
}

// ─── Serde round-trip tests ─────────────────────────────────────────────────

#[test]
fn test_serde_stdio_roundtrip() {
    let config = McpTransportConfig::Stdio {
        command: "uvx".to_string(),
        args: vec!["mcp-server-github".to_string(), "--token".to_string()],
        env: HashMap::from([
            ("GITHUB_TOKEN".to_string(), "ghp_xxx".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]),
    };

    let json = serde_json::to_string(&config).unwrap();
    let deserialized: McpTransportConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(config, deserialized);

    // Verify tagged format
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["type"], "stdio");
    assert_eq!(value["command"], "uvx");
}

#[test]
fn test_serde_http_roundtrip() {
    let config = McpTransportConfig::Http {
        url: "http://localhost:3000/mcp".to_string(),
        headers: HashMap::from([
            ("Authorization".to_string(), "Bearer token123".to_string()),
            ("X-Custom".to_string(), "value".to_string()),
        ]),
    };

    let json = serde_json::to_string(&config).unwrap();
    let deserialized: McpTransportConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(config, deserialized);

    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["type"], "http");
    assert_eq!(value["url"], "http://localhost:3000/mcp");
}

#[test]
fn test_serde_sse_roundtrip() {
    let config = McpTransportConfig::Sse {
        url: "http://localhost:3001/sse".to_string(),
        headers: HashMap::new(),
    };

    let json = serde_json::to_string(&config).unwrap();
    let deserialized: McpTransportConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(config, deserialized);

    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["type"], "sse");
}

#[test]
fn test_serde_stdio_empty_env_default() {
    // Verify that missing "env" field defaults to empty HashMap
    let json = r#"{"type":"stdio","command":"node","args":["server.js"]}"#;
    let config: McpTransportConfig = serde_json::from_str(json).unwrap();
    match config {
        McpTransportConfig::Stdio { env, .. } => assert!(env.is_empty()),
        _ => panic!("Expected Stdio variant"),
    }
}

#[test]
fn test_serde_http_empty_headers_default() {
    // Verify that missing "headers" field defaults to empty HashMap
    let json = r#"{"type":"http","url":"http://localhost:3000"}"#;
    let config: McpTransportConfig = serde_json::from_str(json).unwrap();
    match config {
        McpTransportConfig::Http { headers, .. } => assert!(headers.is_empty()),
        _ => panic!("Expected Http variant"),
    }
}

#[test]
fn test_serde_unknown_type_fails() {
    let json = r#"{"type":"grpc","url":"http://localhost:50051"}"#;
    let result = serde_json::from_str::<McpTransportConfig>(json);
    assert!(result.is_err(), "Unknown transport type should fail");
}

// ─── Store CRUD tests ───────────────────────────────────────────────────────

#[tokio::test]
async fn test_store_create_with_stdio_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    let config = McpTransportConfig::Stdio {
        command: "npx".to_string(),
        args: vec!["-y".to_string(), "@modelcontextprotocol/server-github".to_string()],
        env: HashMap::from([("GITHUB_TOKEN".to_string(), "ghp_test".to_string())]),
    };
    let server = make_server("srv-stdio", Some(config.clone()));

    let created = store.create(&server).await.unwrap();
    assert_eq!(created.transport_config, Some(config.clone()));

    // Re-read from DB
    let fetched = store.get("srv-stdio").await.unwrap();
    assert_eq!(fetched.transport_config, Some(config));
}

#[tokio::test]
async fn test_store_create_with_http_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    let config = McpTransportConfig::Http {
        url: "https://mcp.example.com/v1".to_string(),
        headers: HashMap::from([("Authorization".to_string(), "Bearer secret".to_string())]),
    };
    let server = make_server("srv-http", Some(config.clone()));

    store.create(&server).await.unwrap();
    let fetched = store.get("srv-http").await.unwrap();
    assert_eq!(fetched.transport_config, Some(config));
}

#[tokio::test]
async fn test_store_create_with_sse_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    let config = McpTransportConfig::Sse {
        url: "http://localhost:8080/sse".to_string(),
        headers: HashMap::new(),
    };
    let server = make_server("srv-sse", Some(config.clone()));

    store.create(&server).await.unwrap();
    let fetched = store.get("srv-sse").await.unwrap();
    assert_eq!(fetched.transport_config, Some(config));
}

#[tokio::test]
async fn test_store_backward_compat_no_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    // Create a server WITHOUT transport_config (legacy mode)
    let server = make_server("srv-legacy", None);

    store.create(&server).await.unwrap();
    let fetched = store.get("srv-legacy").await.unwrap();
    assert_eq!(fetched.transport_config, None);
    // Verify other fields are intact
    assert_eq!(fetched.name, "server-srv-legacy");
    assert_eq!(fetched.target_url, Some("http://localhost:8080".to_string()));
}

#[tokio::test]
async fn test_store_update_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    // Create with Stdio
    let initial_config = McpTransportConfig::Stdio {
        command: "python".to_string(),
        args: vec!["server.py".to_string()],
        env: HashMap::new(),
    };
    let server = make_server("srv-update", Some(initial_config));
    store.create(&server).await.unwrap();

    // Update to Http
    let new_config = McpTransportConfig::Http {
        url: "http://new-endpoint.com/mcp".to_string(),
        headers: HashMap::from([("X-Api-Key".to_string(), "key123".to_string())]),
    };
    let mut updated_server = store.get("srv-update").await.unwrap();
    updated_server.transport_config = Some(new_config.clone());
    updated_server.updated_at = 2000;

    store.update(&updated_server).await.unwrap();
    let fetched = store.get("srv-update").await.unwrap();
    assert_eq!(fetched.transport_config, Some(new_config));
    assert_eq!(fetched.updated_at, 2000);
}

#[tokio::test]
async fn test_store_list_includes_transport_config() {
    let store = McpServerStore::in_memory().await.unwrap();

    let config = McpTransportConfig::Sse {
        url: "http://sse.example.com".to_string(),
        headers: HashMap::new(),
    };
    store.create(&make_server("srv-list-1", Some(config.clone()))).await.unwrap();
    store.create(&make_server("srv-list-2", None)).await.unwrap();

    let servers = store.list().await.unwrap();
    assert_eq!(servers.len(), 2);

    let with_config = servers.iter().find(|s| s.id == "srv-list-1").unwrap();
    assert_eq!(with_config.transport_config, Some(config));

    let without_config = servers.iter().find(|s| s.id == "srv-list-2").unwrap();
    assert_eq!(without_config.transport_config, None);
}

// ─── Handler DTO deserialization test ────────────────────────────────────────

#[test]
fn test_handler_dto_deserialize_with_transport_config() {
    // Simulate a JSON body as received by the create handler
    let json = r#"{
        "name": "my-server",
        "server_type": "python",
        "target_url": "http://localhost:8080",
        "transport_config": {
            "type": "stdio",
            "command": "uvx",
            "args": ["mcp-server-github"],
            "env": {"GITHUB_TOKEN": "ghp_xxx"}
        }
    }"#;

    // Deserialize as the same struct shape as CreateMcpServerRequest
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct CreateReq {
        name: String,
        server_type: String,
        transport_config: Option<McpTransportConfig>,
    }

    let req: CreateReq = serde_json::from_str(json).unwrap();
    assert_eq!(req.name, "my-server");
    assert!(req.transport_config.is_some());
    match req.transport_config.unwrap() {
        McpTransportConfig::Stdio { command, args, env } => {
            assert_eq!(command, "uvx");
            assert_eq!(args, vec!["mcp-server-github"]);
            assert_eq!(env.get("GITHUB_TOKEN").unwrap(), "ghp_xxx");
        }
        _ => panic!("Expected Stdio"),
    }
}

#[test]
fn test_handler_dto_deserialize_without_transport_config() {
    let json = r#"{
        "name": "legacy-server",
        "server_type": "node"
    }"#;

    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct CreateReq {
        name: String,
        server_type: String,
        transport_config: Option<McpTransportConfig>,
    }

    let req: CreateReq = serde_json::from_str(json).unwrap();
    assert_eq!(req.name, "legacy-server");
    assert_eq!(req.transport_config, None);
}

#[test]
fn test_handler_dto_deserialize_explicit_null_transport_config() {
    let json = r#"{
        "name": "null-config",
        "server_type": "custom:docker",
        "transport_config": null
    }"#;

    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct CreateReq {
        name: String,
        server_type: String,
        transport_config: Option<McpTransportConfig>,
    }

    let req: CreateReq = serde_json::from_str(json).unwrap();
    assert_eq!(req.transport_config, None);
}
