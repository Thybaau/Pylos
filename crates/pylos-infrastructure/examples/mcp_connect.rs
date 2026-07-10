//! Manual test: connect to a real MCP server via HTTP or SSE.
//!
//! Usage:
//!   # Streamable HTTP (default)
//!   cargo run -p pylos-infrastructure --example mcp_connect -- http http://localhost:3001/mcp
//!
//!   # Legacy SSE
//!   cargo run -p pylos-infrastructure --example mcp_connect -- sse http://localhost:3001/sse
//!
//!   # Stdio (e.g. npx server)
//!   cargo run -p pylos-infrastructure --example mcp_connect -- stdio npx -y @modelcontextprotocol/server-everything

use std::collections::HashMap;

use pylos_infrastructure::mcp_client::{McpClient, StdioConfig};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("info,mcp=debug")
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("Usage:");
        eprintln!("  mcp_connect http <url>");
        eprintln!("  mcp_connect sse <url>");
        eprintln!("  mcp_connect stdio <command> [args...]");
        std::process::exit(1);
    }

    let transport = &args[0];

    let mut client = match transport.as_str() {
        "http" => {
            let url = args.get(1).expect("Missing URL argument");
            println!("🔌 Connecting via Streamable HTTP to {}", url);
            McpClient::connect_http("test", "test-server", url.as_str(), HashMap::new())
                .await
                .expect("Failed to connect via HTTP")
        }
        "sse" => {
            let url = args.get(1).expect("Missing URL argument");
            println!("🔌 Connecting via legacy SSE to {}", url);
            McpClient::connect_sse("test", "test-server", url.as_str(), HashMap::new())
                .await
                .expect("Failed to connect via SSE")
        }
        "stdio" => {
            let command = args.get(1).expect("Missing command");
            let cmd_args: Vec<String> = args[2..].to_vec();
            println!("🔌 Connecting via stdio: {} {:?}", command, cmd_args);
            let config = StdioConfig {
                command: command.clone(),
                args: cmd_args,
                env: HashMap::new(),
            };
            McpClient::connect_stdio("test", "test-server", config)
                .await
                .expect("Failed to connect via stdio")
        }
        other => {
            eprintln!("Unknown transport: {}. Use http, sse, or stdio.", other);
            std::process::exit(1);
        }
    };

    println!("✅ Connected! Status: {:?}", client.status().await);

    // List tools
    println!("\n📋 Listing tools...");
    let tools = client.list_tools().await.expect("Failed to list tools");
    println!("Found {} tools:", tools.len());
    for tool in tools {
        println!("  - {} : {}", tool.name, tool.description.as_deref().unwrap_or("(no desc)"));
    }

    // Call echo tool if available
    if client.tools.iter().any(|t| t.name == "echo") {
        println!("\n🔧 Calling 'echo' tool...");
        let result = client
            .call_tool("echo", serde_json::json!({"message": "Hello from Pylos!"}))
            .await
            .expect("Failed to call tool");
        println!("Result (is_error={}): {:?}", result.is_error, result.content);
    }

    // Disconnect
    println!("\n👋 Disconnecting...");
    client.disconnect().await.expect("Failed to disconnect");
    println!("Done.");
}
