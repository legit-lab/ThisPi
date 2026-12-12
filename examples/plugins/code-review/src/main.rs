use std::process::ExitCode;

use pi_ext_sdk::prelude::*;
use pi_ext_sdk::{Error, ExecRequest};

fn added_findings(diff: &str) -> Vec<String> {
    diff.lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let added = line.strip_prefix('+').filter(|line| !line.starts_with("++ "))?;
            let issue = if ["<<<<<<< ", "=======", ">>>>>>> "].iter().any(|marker| added.starts_with(marker)) {
                "possible merge conflict marker"
            } else if added.ends_with([' ', '\t']) {
                "trailing whitespace"
            } else {
                return None;
            };
            Some(format!("Diff line {}: {issue}", index + 1))
        })
        .take(30)
        .collect()
}

fn main() -> ExitCode {
    Extension::new("code-review")
        .tool(
            ToolSpec::new("thispi_review_diff", "Review added lines in the current Git diff"),
            |_args: Value, ctx: ToolCtx| async move {
                let host = ctx.host();
                let request = ExecRequest::new(
                    "git",
                    &["--no-pager", "diff", "--no-ext-diff", "--no-textconv", "--no-color", "HEAD", "--"],
                )
                .cwd(host.cwd().to_string_lossy())
                .timeout_ms(10_000)
                .max_buffer(1024 * 1024);
                let output = host.exec_with(request).await?;
                if output.truncated || !output.success() {
                    return Err(Error::msg("Could not read the Git diff from HEAD within the size and time limits"));
                }
                let findings = added_findings(&output.stdout);
                Ok(if findings.is_empty() {
                    "No conflict markers or trailing whitespace in added lines.".into()
                } else {
                    findings.join("\n")
                })
            },
        )
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviews_only_added_content() {
        let diff = "+++ b/src.rs\n-removed \n context \n+clean\n+<<<<<<< old\n+new \n";
        assert_eq!(
            added_findings(diff),
            ["Diff line 5: possible merge conflict marker", "Diff line 6: trailing whitespace"]
        );
        assert!(added_findings("+clean").is_empty());
    }
}
