use std::future;
use std::panic::AssertUnwindSafe;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;

use super::framing::{Frame, Lines, RPC_LINE_BYTES, STDERR_LINE_BYTES, encode};
use super::{CANCEL, Handler, IN_FLIGHT, Log, Rpc, RpcError, SendKind};

const INCOMING_BYTES: usize = 2 * RPC_LINE_BYTES;

pub(super) async fn read_stderr(stderr: impl AsyncRead + Unpin, log: &Log) {
    let mut lines = Lines::new(stderr, STDERR_LINE_BYTES);
    loop {
        match lines.next().await {
            Ok(Frame::Line(line)) => log(&String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(&line))),
            Ok(Frame::Oversized) => log(&format!("stderr line exceeds {STDERR_LINE_BYTES} bytes")),
            Ok(Frame::End) => return,
            Err(error) => {
                log(&format!("stderr: {error}"));
                return;
            }
        }
    }
}

pub(super) async fn read_stdout(
    stdout: impl AsyncRead + Unpin,
    rpc: &Rpc,
    handler: &Handler,
    log: &Log,
    stopped: &CancellationToken,
) -> RpcError {
    let mut lines = Lines::new(stdout, RPC_LINE_BYTES);
    let mut incoming = Incoming::default();
    loop {
        let result = tokio::select! {
            frame = lines.next() => match frame {
                Ok(Frame::Line(line)) => incoming.receive(rpc, handler, log, stopped, &line),
                Ok(Frame::Oversized) => return RpcError::internal(
                    format!("Native RPC stdout line exceeds {RPC_LINE_BYTES} bytes")
                ),
                Ok(Frame::End) if rpc.exit_queued() => return future::pending().await,
                Ok(Frame::End) => return RpcError::internal("Native RPC stdout closed"),
                Err(error) => return RpcError::internal(format!("Native RPC stdout: {error}")),
            },
            Some(completion) = incoming.tasks.next() => incoming.complete(rpc, log, completion),
        };
        if let Err(error) = result {
            return error;
        }
    }
}

#[derive(Default)]
struct Incoming {
    active: Vec<(Value, CancellationToken)>,
    tasks: FuturesUnordered<BoxFuture<'static, Completion>>,
    notifications: usize,
    bytes: usize,
    notification_overflow: bool,
}

struct Completion {
    id: Option<Value>,
    method: String,
    bytes: usize,
    result: Result<Value, RpcError>,
}

impl Incoming {
    fn receive(
        &mut self,
        rpc: &Rpc,
        handler: &Handler,
        log: &Log,
        stopped: &CancellationToken,
        line: &[u8],
    ) -> Result<(), RpcError> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let mut message = match serde_json::from_slice::<Value>(line) {
            Ok(Value::Object(message)) => message,
            Ok(_) => return invalid(rpc, Value::Null),
            Err(_) => return respond(rpc, Value::Null, Err(RpcError::new(-32700, "Parse error"))),
        };
        let id = message.remove("id");
        let valid_id = id.as_ref().is_none_or(|id| id.is_null() || id.is_string() || id.is_number());
        let valid_version = message.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
        let method = message.remove("method");
        let result = message.remove("result");
        let error = message.remove("error");
        if method.is_none() && (result.is_some() || error.is_some()) {
            // Never answer a response, even if it is malformed.
            if let Some(id) = id.and_then(|id| id.as_u64()) {
                let result = match (valid_version, result, error) {
                    (true, Some(result), None) => Ok(result),
                    (true, None, Some(error)) => Err(serde_json::from_value(error)
                        .unwrap_or_else(|_| RpcError::internal("Invalid native RPC error response"))),
                    _ => Err(RpcError::internal("Invalid native RPC response")),
                };
                rpc.settle(id, result);
            }
            return Ok(());
        }
        let Some(Value::String(method)) =
            method.filter(|_| valid_version && valid_id && result.is_none() && error.is_none())
        else {
            return invalid(rpc, id.filter(|_| valid_id).unwrap_or(Value::Null));
        };
        let params = message.remove("params").filter(|params| !params.is_null()).unwrap_or_else(|| json!({}));
        if method == CANCEL {
            if id.is_some() {
                return invalid(rpc, id.unwrap_or(Value::Null));
            }
            if let Some((_, token)) = self.active.iter().find(|(id, _)| params.get("id") == Some(id)) {
                token.cancel();
            }
            return Ok(());
        }
        if let Some(id) = &id
            && self.active.iter().any(|(active, _)| active == id)
        {
            return respond(rpc, Value::Null, Err(RpcError::new(-32600, "Duplicate native RPC request ID")));
        }
        if !params.is_object() && !params.is_array() {
            if let Some(id) = id {
                return respond(rpc, id, Err(RpcError::new(-32602, "Invalid native RPC params")));
            }
            return Ok(());
        }
        let bytes = line.len();
        let active = if id.is_some() { self.active.len() } else { self.notifications };
        if active >= IN_FLIGHT || self.bytes + bytes > INCOMING_BYTES {
            if let Some(id) = id {
                return respond(rpc, id, Err(RpcError::new(-32000, "Too many in-flight native RPC messages")));
            }
            if !self.notification_overflow {
                self.notification_overflow = true;
                log("Too many in-flight native RPC messages; dropping notifications");
            }
            return Ok(());
        }
        self.bytes += bytes;
        let cancel = stopped.child_token();
        if let Some(id) = &id {
            self.active.push((id.clone(), cancel.clone()));
        } else {
            self.notifications += 1;
            self.notification_overflow = false;
        }
        let handler = handler.clone();
        self.tasks.push(Box::pin(async move {
            let invoke = AssertUnwindSafe(async {
                tokio::select! {
                    biased;
                    result = handler(method.clone(), params, cancel.clone()) => result,
                    () = cancel.cancelled() => Err(RpcError::cancelled()),
                }
            })
            .catch_unwind();
            let result = invoke.await.unwrap_or_else(|_| Err(RpcError::internal("Native RPC handler panicked")));
            Completion { id, method, bytes, result }
        }));
        Ok(())
    }

    fn complete(&mut self, rpc: &Rpc, log: &Log, completion: Completion) -> Result<(), RpcError> {
        self.bytes -= completion.bytes;
        if let Some(id) = completion.id {
            self.active.retain(|(active, _)| *active != id);
            return respond(rpc, id, completion.result);
        }
        self.notifications -= 1;
        if let Err(error) = completion.result
            && error.code != -32601
        {
            log(&format!("{} failed: {error}", completion.method));
        }
        Ok(())
    }
}

fn invalid(rpc: &Rpc, id: Value) -> Result<(), RpcError> {
    respond(rpc, id, Err(RpcError::new(-32600, "Invalid request")))
}

fn respond(rpc: &Rpc, id: Value, result: Result<Value, RpcError>) -> Result<(), RpcError> {
    if rpc.exit_queued() {
        return Ok(());
    }
    let mut message = json!({ "jsonrpc": "2.0" });
    message["id"] = id;
    match result {
        Ok(result) => message["result"] = result,
        Err(error) => message["error"] = json!(error),
    }
    let line = match encode(&message) {
        Ok(line) => line,
        Err(error) => encode(&json!({
            "jsonrpc": "2.0", "id": message["id"], "error": { "code": -32603, "message": error.message }
        }))?,
    };
    match rpc.send(line, SendKind::Control) {
        // Shutdown may have enqueued exit while the response was being encoded.
        Err(_) if rpc.exit_queued() => Ok(()),
        result => result,
    }
}
