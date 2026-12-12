//! A bounded, tool-free subprocess using ThisPi's existing print mode.

use pi_ext_sdk::{Error, ExecRequest, Host, Result};

pub async fn delegate_read_only(host: &Host, executable: &str, prompt: &str) -> Result<String> {
    if prompt.trim().is_empty() || prompt.len() > 8_192 {
        return Err(Error::invalid_params("Enter a prompt of at most 8 KiB"));
    }
    let request = ExecRequest::new(
        executable,
        &[
            "--no-session",
            "--no-extensions",
            "--no-mcp",
            "--no-tools",
            "--no-approve",
            "--no-context-files",
            "--no-skills",
            "--no-prompt-templates",
            "--max-turns",
            "1",
            "--print",
            "--",
            prompt,
        ],
    )
    .cwd(host.cwd().to_string_lossy())
    .timeout_ms(60_000)
    .max_buffer(64 * 1024);
    let output = host.exec_with(request).await?;
    if output.truncated {
        return Err(Error::msg("Subagent output exceeded 64 KiB"));
    }
    if !output.success() {
        return Err(Error::msg(format!("Subagent failed (exit status {:?}, stopped: {})", output.code, output.killed)));
    }
    Ok(output.stdout)
}
