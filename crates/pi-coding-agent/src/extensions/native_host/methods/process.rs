use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio_util::sync::CancellationToken;

use super::{RpcError, internal, invalid, required};

const OUTPUT_LIMIT: usize = 3 * 1024 * 1024;

pub(super) async fn exec(cwd: &Path, params: &Value, cancel: CancellationToken) -> Result<Value, RpcError> {
    let program = required(params, "command")?;
    let args = if params["args"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value::<Vec<String>>(params["args"].clone()).map_err(invalid)?
    };
    let timeout = match &params["timeout"] {
        Value::Null => Duration::from_secs(300),
        value => Duration::from_millis(
            value
                .as_u64()
                .filter(|ms| *ms > 0)
                .ok_or_else(|| invalid("timeout must be positive milliseconds"))?
                .min(300_000),
        ),
    };
    let max = match &params["maxBuffer"] {
        Value::Null => OUTPUT_LIMIT,
        value => usize::try_from(value.as_u64().ok_or_else(|| invalid("maxBuffer must be a nonnegative integer"))?)
            .unwrap_or(usize::MAX)
            .min(OUTPUT_LIMIT),
    };
    let cwd = params["cwd"].as_str().map_or_else(|| cwd.to_path_buf(), |path| cwd.join(PathBuf::from(path)));
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(pi_ai::env::process_env().into_iter().filter(|(name, _)| super::super::runtime_env(name)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    pi_durable::env::local::run_in_new_session(command.as_std_mut());
    let mut child = command.spawn().map_err(internal)?;
    let stdout = child.stdout.take().ok_or_else(|| internal("Missing stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| internal("Missing stderr"))?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let input = params["stdin"].as_str().unwrap_or_default();
    let stdin = child.stdin.take();
    let run = async {
        let (_, status, truncated) = tokio::try_join!(
            write_stdin(stdin, input),
            child.wait(),
            collect(stdout, stderr, max, &mut out, &mut err)
        )?;
        Ok::<_, std::io::Error>((status, truncated))
    };
    // An output limit terminates the child immediately, including a child that keeps writing.
    let result = tokio::select! {
        () = cancel.cancelled() => None,
        outcome = tokio::time::timeout(timeout, run) => outcome.ok(),
    };
    let (code, killed, truncated) = match result {
        Some(Ok((status, truncated))) => (exit_code(status), false, truncated),
        Some(Err(error)) => {
            crate::tools::shell_process::kill_tree(&mut child).await;
            if error.kind() != std::io::ErrorKind::FileTooLarge {
                return Err(internal(error));
            }
            (137, true, true)
        }
        None => {
            crate::tools::shell_process::kill_tree(&mut child).await;
            (137, true, false)
        }
    };
    Ok(json!({"stdout":text(&out),"stderr":text(&err),"code":code,"killed":killed,"truncated":truncated}))
}

async fn write_stdin(mut stdin: Option<ChildStdin>, input: &str) -> std::io::Result<()> {
    if let Some(stdin) = &mut stdin
        && let Err(error) = stdin.write_all(input.as_bytes()).await
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(error);
    }
    Ok(())
}

async fn collect(
    mut stdout: impl AsyncRead + Unpin,
    mut stderr: impl AsyncRead + Unpin,
    max: usize,
    out: &mut Vec<u8>,
    err: &mut Vec<u8>,
) -> std::io::Result<bool> {
    let mut open = [true, true];
    let mut a = [0_u8; 8192];
    let mut b = [0_u8; 8192];
    while open.contains(&true) {
        let (index, chunk) = tokio::select! {
            count = stdout.read(&mut a), if open[0] => (0,&a[..count?]),
            count = stderr.read(&mut b), if open[1] => (1,&b[..count?]),
        };
        if chunk.is_empty() {
            open[index] = false;
            continue;
        }
        let remaining = max.saturating_sub(out.len() + err.len());
        let target = if index == 0 { &mut *out } else { &mut *err };
        target.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if chunk.len() > remaining {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
    }
    Ok(false)
}

fn text(bytes: &[u8]) -> String {
    let mut output = String::from_utf8_lossy(bytes);
    if let Err(error) = std::str::from_utf8(bytes)
        && error.error_len().is_none()
    {
        output = String::from_utf8_lossy(&bytes[..error.valid_up_to()]);
    }
    output.into_owned()
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(1)
    }
    #[cfg(not(unix))]
    status.code().unwrap_or(1)
}
