#!/usr/bin/env python3
"""Mock MCP server for integration tests.

Reads JSON-RPC requests from stdin (newline-delimited), writes canned responses to stdout.
Supports: initialize, notifications/initialized, tools/list, tools/call.
Environment variable TEST_MCP_ENV is echoed back in the echo_env tool.

IMPORTANT: Uses sys.stdin.readline() instead of iteration to avoid Python's
internal buffering that would block on piped stdin.
"""

import json
import os
import sys


def main():
    while True:
        line = sys.stdin.readline()
        if not line:
            break  # EOF — stdin closed

        line = line.strip()
        if not line:
            continue

        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue

        method = msg.get("method", "")
        msg_id = msg.get("id")

        if method == "initialize":
            response = {
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {"listChanged": True}},
                    "serverInfo": {"name": "mock-mcp-server", "version": "1.0.0"},
                },
            }
            sys.stdout.write(json.dumps(response) + "\n")
            sys.stdout.flush()

        elif method == "notifications/initialized":
            # Notification — no response
            pass

        elif method == "tools/list":
            response = {
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": {
                    "tools": [
                        {
                            "name": "get_weather",
                            "description": "Get current weather for a location",
                            "inputSchema": {
                                "type": "object",
                                "properties": {"location": {"type": "string"}},
                                "required": ["location"],
                            },
                        },
                        {
                            "name": "echo_env",
                            "description": "Echo TEST_MCP_ENV variable",
                            "inputSchema": {"type": "object", "properties": {}},
                        },
                    ]
                },
            }
            sys.stdout.write(json.dumps(response) + "\n")
            sys.stdout.flush()

        elif method == "tools/call":
            tool_name = msg.get("params", {}).get("name", "")

            if tool_name == "get_weather":
                response = {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [
                            {"type": "text", "text": "72\u00b0F, sunny in Paris"}
                        ],
                        "isError": False,
                    },
                }
            elif tool_name == "echo_env":
                env_val = os.environ.get("TEST_MCP_ENV", "not_set")
                response = {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": env_val}],
                        "isError": False,
                    },
                }
            elif tool_name == "failing_tool":
                response = {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": "Tool execution failed: rate limit",
                            }
                        ],
                        "isError": True,
                    },
                }
            else:
                response = {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {
                        "code": -32601,
                        "message": f"Unknown tool: {tool_name}",
                    },
                }

            sys.stdout.write(json.dumps(response) + "\n")
            sys.stdout.flush()

        else:
            # Unknown method
            if msg_id is not None:
                response = {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {
                        "code": -32601,
                        "message": f"Method not found: {method}",
                    },
                }
                sys.stdout.write(json.dumps(response) + "\n")
                sys.stdout.flush()


if __name__ == "__main__":
    main()
