use std::process::ExitCode;

use pi_ext_sdk::prelude::*;
use serde::Deserialize;

#[path = "../../support/mcp.rs"]
mod mcp;

const SERVER: &str = "example";
const TOOL: &str = "echo";

#[derive(Deserialize)]
struct Echo {
    message: String,
}

async fn echo(args: Echo, ctx: ToolCtx) -> Result<ToolResult> {
    let reply = mcp::call_mcp_tool(ctx.host(), SERVER, TOOL, json!({"message": args.message})).await?;
    Ok(ToolResult {
        content: reply.content,
        details: reply.structured_content.map(|content| json!({"structuredContent": content})),
        is_error: reply.is_error,
        ..ToolResult::default()
    })
}

fn extension() -> Extension {
    Extension::new("mcp-adapter").tool(
        ToolSpec::new("thispi_mcp_echo", "Echo a message through the configured example MCP server").parameters(
            json!({
                "type": "object", "required": ["message"], "properties": {"message": {"type": "string"}}
            }),
        ),
        echo,
    )
}

fn main() -> ExitCode {
    extension().run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ext_sdk::test_util::{TestHost, ctx};

    fn request(message: &str) -> Value {
        json!({"name": "thispi_mcp_echo", "toolCallId": "echo", "params": {"message": message}, "ctx": ctx()})
    }

    #[tokio::test]
    async fn forwards_the_call_and_preserves_mcp_content() {
        let mut host = TestHost::start(extension());
        let registration = host.initialize().await;
        assert_eq!(registration["tools"][0]["name"], "thispi_mcp_echo");

        let blocks = json!([{"type": "text", "text": " Hello! "}, {"type": "image", "data": "dGVzdA==", "mimeType": "image/png"}]);
        let result = host
            .drive(1, "tool.execute", request(" Hello! "), |method, params| {
                assert_eq!(method, "mcp.callTool");
                assert_eq!(
                    params,
                    &json!({"server": "example", "tool": "echo", "args": {"message": " Hello! "}, "timeout": 15_000})
                );
                json!({"content": blocks, "structuredContent": {"echoed": true}})
            })
            .await;
        assert_eq!(result["result"]["content"], blocks);
        assert_eq!(result["result"]["details"]["structuredContent"], json!({"echoed": true}));
        assert!(result["result"]["isError"].is_null());
        host.finish().await.unwrap();
    }

    #[tokio::test]
    async fn preserves_tool_failure_and_host_rpc_error() {
        let mut host = TestHost::start(extension());
        host.initialize().await;

        let failed = host
            .drive(1, "tool.execute", request("test"), |method, _| {
                assert_eq!(method, "mcp.callTool");
                json!({"content": [{"type": "text", "text": "Rejected"}], "isError": true})
            })
            .await;
        assert_eq!(failed["result"]["isError"], true);
        assert_eq!(failed["result"]["content"][0]["text"], "Rejected");

        host.request(2, "tool.execute", request("test")).await;
        let (id, _) = host.expect_request("mcp.callTool").await;
        let error = json!({"code": -32004, "message": "MCP support is off in this session"});
        host.send(json!({"jsonrpc": "2.0", "id": id, "error": error})).await;
        assert_eq!(host.expect_response(2).await["error"], error);
        host.finish().await.unwrap();
    }
}
