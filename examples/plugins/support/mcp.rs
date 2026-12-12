//! Typed access to the protocol v1 MCP tool call.

use pi_ext_sdk::{Error, Host, Result};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolReply {
    pub content: Vec<Value>,
    #[serde(default)]
    pub is_error: bool,
    pub structured_content: Option<Value>,
}

pub async fn call_mcp_tool(host: &Host, server: &str, tool: &str, args: Value) -> Result<McpToolReply> {
    if server.is_empty() || tool.is_empty() || !args.is_object() {
        return Err(Error::invalid_params("MCP requires a server, a tool and an argument object"));
    }
    host.call_as("mcp.callTool", json!({"server": server, "tool": tool, "args": args, "timeout": 15_000})).await
}
