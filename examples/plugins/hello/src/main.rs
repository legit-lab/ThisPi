use std::process::ExitCode;

use pi_ext_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Greeting {
    name: String,
}

fn greet(name: &str) -> pi_ext_sdk::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(pi_ext_sdk::Error::invalid_params("Enter a name of 1–120 characters"));
    }
    Ok(format!("Hello, {name}!"))
}

fn extension() -> Extension {
    Extension::new("hello")
        .tool(
            ToolSpec::new("thispi_hello", "Greet someone by name").parameters(json!({
                "type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}
            })),
            |args: Greeting, _ctx: ToolCtx| async move { greet(&args.name) },
        )
        .command("thispi-hello", "Greet someone by name", |args, ctx: CommandCtx| async move {
            ctx.host().notify_info(greet(&args)?).await
        })
        .on("session_start", |_ctx: EventCtx| async {
            pi_ext_sdk::debug!("hello session started");
            Ok(())
        })
}

fn main() -> ExitCode {
    extension().run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ext_sdk::test_util::{TestHost, ctx};

    #[tokio::test]
    async fn registers_and_executes_a_tool_command_and_event() {
        let mut host = TestHost::start(extension());
        let registrations = host.initialize().await;
        assert_eq!(registrations["events"][0], "session_start");
        assert_eq!(registrations["commands"][0]["name"], "thispi-hello");
        let result = host
            .drive(
                2,
                "tool.execute",
                json!({
                    "name": "thispi_hello", "toolCallId": "call", "params": {"name": " Ada "}, "ctx": ctx()
                }),
                |_, _| Value::Null,
            )
            .await;
        assert_eq!(result["result"]["content"][0]["text"], "Hello, Ada!");
        host.request(3, "command.run", json!({"name": "thispi-hello", "args": "Ada", "ctx": ctx()})).await;
        let (id, params) = host.expect_request("ui.notify").await;
        assert_eq!(params["message"], "Hello, Ada!");
        host.answer(&id, Value::Null).await;
        assert!(host.expect_response(3).await["error"].is_null());
        host.request(4, "event", json!({"name": "session_start", "event": {}, "ctx": ctx()})).await;
        assert!(host.expect_response(4).await["error"].is_null());
        assert_eq!(greet(" ").unwrap_err().code(), -32602);
        host.finish().await.unwrap();
    }
}
