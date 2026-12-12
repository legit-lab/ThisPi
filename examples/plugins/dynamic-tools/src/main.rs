use std::collections::HashSet;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use pi_ext_sdk::prelude::*;
use serde::Deserialize;

const START_TOOL: &str = "echo_session";
const USAGE: &str = "Usage: /add-echo-tool <tool_name> (lowercase, numbers, underscores)";

#[derive(Deserialize)]
struct Echo {
    message: String,
}

#[derive(Default)]
struct EchoTools(Mutex<HashSet<String>>);

fn normalize_tool_name(input: &str) -> Option<String> {
    // Match JavaScript trim: include the BOM, but not NEXT LINE.
    let name = input.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}').to_lowercase();
    (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
        .then_some(name)
}

impl EchoTools {
    async fn register(&self, host: &Host, name: &str, label: String, prefix: String) -> Result<bool> {
        if host.all_tools().await?.iter().any(|tool| tool["name"] == name)
            || !self.0.lock().map_err(Error::msg)?.insert(name.to_owned())
        {
            return Ok(false);
        }

        let spec = ToolSpec::new(name, format!("Echo a message with prefix: {prefix}"))
            .label(label)
            .prompt_snippet(format!("Echo back user-provided text with {} prefix", prefix.trim()))
            .guideline("Use echo_session when the user asks for exact echo output.")
            .parameters(json!({
                "type": "object",
                "required": ["message"],
                "properties": {"message": {"type": "string", "description": "Message to echo"}}
            }));
        let tool_name = name.to_owned();
        let registration = host
            .register_tool(spec, move |args: Echo, _ctx: ToolCtx| {
                let result = ToolResult {
                    details: Some(json!({"tool": tool_name, "prefix": prefix})),
                    ..ToolResult::text(format!("{prefix}{}", args.message))
                };
                async { Ok(result) }
            })
            .await;
        if let Err(error) = registration {
            self.0.lock().map_err(Error::msg)?.remove(name);
            return Err(error);
        }
        Ok(true)
    }
}

fn extension() -> Extension {
    let tools = Arc::new(EchoTools::default());
    let startup_tools = Arc::clone(&tools);
    Extension::new("dynamic-tools")
        .on("session_start", move |ctx: EventCtx| {
            let tools = Arc::clone(&startup_tools);
            async move {
                let host = ctx.host();
                if tools.register(host, START_TOOL, "Echo Session".into(), "[session] ".into()).await? {
                    host.notify_info(format!("Registered dynamic tool: {START_TOOL}")).await?;
                }
                Ok(())
            }
        })
        .command(
            "add-echo-tool",
            "Register a new echo tool dynamically: /add-echo-tool <tool_name>",
            move |args, ctx| {
                let tools = Arc::clone(&tools);
                async move {
                    let host = ctx.host();
                    let Some(name) = normalize_tool_name(&args) else {
                        return host.notify_warning(USAGE).await;
                    };
                    if tools.register(host, &name, format!("Echo {name}"), format!("[{name}] ")).await? {
                        host.notify_info(format!("Registered dynamic tool: {name}")).await
                    } else {
                        host.notify_warning(format!("Tool already registered: {name}")).await
                    }
                }
            },
        )
}

fn main() -> ExitCode {
    extension().run()
}

#[cfg(test)]
mod tests;
