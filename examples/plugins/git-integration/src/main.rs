use std::process::ExitCode;

use pi_ext_sdk::prelude::*;
use pi_ext_sdk::{Error, ExecOutput, ExecRequest};

fn status_text(output: ExecOutput) -> pi_ext_sdk::Result<String> {
    if output.truncated || !output.success() {
        return Err(Error::msg(
            "Git status failed. Check that the workspace is a Git repository and Git is available.",
        ));
    }
    Ok(output.stdout.trim_end().to_owned())
}

async fn status(host: &Host) -> pi_ext_sdk::Result<String> {
    let request = ExecRequest::new(
        "git",
        &["--no-optional-locks", "status", "--porcelain=v1", "--branch", "--untracked-files=no"],
    )
    .cwd(host.cwd().to_string_lossy())
    .timeout_ms(5_000)
    .max_buffer(128 * 1024);
    status_text(host.exec_with(request).await?)
}

fn main() -> ExitCode {
    Extension::new("git-integration")
        .tool(
            ToolSpec::new("thispi_git_status", "Show branch and tracked Git changes"),
            |_args: Value, ctx: ToolCtx| async move { status(ctx.host()).await },
        )
        .command("thispi-git-status", "Show tracked Git status", |args, ctx: CommandCtx| async move {
            if !args.trim().is_empty() {
                return Err(Error::invalid_params("This command takes no arguments"));
            }
            let host = ctx.host();
            host.notify_info(status(host).await?).await
        })
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_or_incomplete_status() {
        assert!(status_text(ExecOutput::default()).is_err());
        assert!(status_text(ExecOutput { code: Some(0), truncated: true, ..Default::default() }).is_err());
        let output = ExecOutput { code: Some(0), stdout: "## main\n M file\n".into(), ..Default::default() };
        assert_eq!(status_text(output).unwrap(), "## main\n M file");
    }
}
