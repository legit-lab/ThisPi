use std::process::ExitCode;

use pi_ext_sdk::prelude::*;
use serde::Deserialize;

#[path = "../../support/subagent.rs"]
mod subagent;

const EXECUTABLE: &str = match option_env!("PI_CONFIG_NAME") {
    Some(name) => name,
    None => "pi",
};

#[derive(Deserialize)]
struct Delegation {
    prompt: String,
}

async fn delegate(args: Delegation, ctx: ToolCtx) -> Result<String> {
    // Pi treats leading @ as a file attachment even after --.
    if args.prompt.starts_with('@') {
        return Err(Error::invalid_params("A subagent prompt cannot start with a file attachment"));
    }
    subagent::delegate_read_only(ctx.host(), EXECUTABLE, &args.prompt).await
}

fn extension() -> Extension {
    Extension::new("subagent-delegation").tool(
        ToolSpec::new("thispi_delegate", "Ask a tool-free subagent to answer a self-contained prompt").parameters(
            json!({
                "type": "object", "required": ["prompt"],
                "properties": {"prompt": {"type": "string", "minLength": 1, "maxLength": 8192}}
            }),
        ),
        delegate,
    )
}

fn main() -> ExitCode {
    extension().run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ext_sdk::code;
    use pi_ext_sdk::test_util::{TestHost, ctx};

    fn request(prompt: &str) -> Value {
        json!({"name": "thispi_delegate", "toolCallId": "delegate", "params": {"prompt": prompt}, "ctx": ctx()})
    }

    #[tokio::test]
    async fn calls_the_bounded_tool_free_subprocess() {
        let mut host = TestHost::start(extension());
        let registration = host.initialize().await;
        assert_eq!(registration["tools"][0]["name"], "thispi_delegate");

        let result = host
            .drive(1, "tool.execute", request("--help"), |method, params| {
                assert_eq!(method, "exec");
                assert_eq!(
                    params,
                    &json!({
                        "command": EXECUTABLE, "cwd": "/work", "timeout": 60_000, "maxBuffer": 65_536,
                        "args": ["--no-session", "--no-extensions", "--no-mcp", "--no-tools", "--no-approve",
                            "--no-context-files", "--no-skills", "--no-prompt-templates", "--max-turns", "1",
                            "--print", "--", "--help"]
                    })
                );
                json!({"code": 0, "stdout": "Delegated reply\n"})
            })
            .await;
        assert_eq!(result["result"]["content"][0]["text"], "Delegated reply\n");
        host.finish().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_empty_oversized_and_attachment_prompts_before_exec() {
        let mut host = TestHost::start(extension());
        host.initialize().await;

        let oversized = "é".repeat(4_097);
        for (id, prompt) in [(1, " "), (2, oversized.as_str()), (3, "@local.txt")] {
            host.request(id, "tool.execute", request(prompt)).await;
            assert_eq!(host.expect_response(id).await["error"]["code"], code::INVALID_PARAMS);
        }
        host.finish().await.unwrap();
    }

    #[tokio::test]
    async fn reports_truncated_or_failed_process_output() {
        let mut host = TestHost::start(extension());
        host.initialize().await;

        for (id, reply, message) in [
            (1, json!({"code": 0, "stdout": "partial", "truncated": true}), "exceeded 64 KiB"),
            (2, json!({"code": 1, "stdout": "partial"}), "exit status Some(1)"),
        ] {
            let result = host
                .drive(id, "tool.execute", request("Summarize this task."), |method, _| {
                    assert_eq!(method, "exec");
                    reply.clone()
                })
                .await;
            assert_eq!(result["error"]["code"], code::INTERNAL_ERROR);
            assert!(result["error"]["message"].as_str().unwrap().contains(message));
        }
        host.finish().await.unwrap();
    }
}
