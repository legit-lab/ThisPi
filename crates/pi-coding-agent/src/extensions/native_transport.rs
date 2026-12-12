//! Native extension JSON-RPC over the child's standard I/O.

mod framing;
mod incoming;

use std::collections::HashMap;
use std::future;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};

use self::framing::{RPC_LINE_BYTES, encode};

const IN_FLIGHT: usize = 32;
const BACKLOG_MESSAGES: usize = 256;
const BACKLOG_BYTES: usize = 2 * (RPC_LINE_BYTES + 1);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const KILL_TIMEOUT: Duration = Duration::from_secs(2);
const CANCEL: &str = "$/cancelRequest";

type Reply = Result<Value, RpcError>;
type ReplyReceiver = oneshot::Receiver<Reply>;

pub(super) type Handler = Arc<dyn Fn(String, Value, CancellationToken) -> BoxFuture<'static, Reply> + Send + Sync>;
pub(super) type Log = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub(super) struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl RpcError {
    pub(super) fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(-32603, message)
    }

    fn cancelled() -> Self {
        Self::new(-32800, "Native RPC request cancelled")
    }

    fn closed() -> Self {
        Self::internal("Native RPC transport closed")
    }
}

#[derive(Clone)]
pub(super) struct Peer {
    handle: Arc<Handle>,
}

struct Handle {
    rpc: Arc<Rpc>,
    shutdown: CancellationToken,
    _last_handle: DropGuard,
}

impl Peer {
    pub(super) fn terminate(&self) {
        self.handle.rpc.fail(RpcError::closed());
    }
    pub(super) fn spawn(mut command: Command, handler: Handler, log: Log) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Handle::try_current().context("Native RPC requires a Tokio runtime")?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("Failed to spawn native extension")?;
        let stdin = child.stdin.take().context("Missing native extension stdin")?;
        let stdout = child.stdout.take().context("Missing native extension stdout")?;
        let stderr = child.stderr.take().context("Missing native extension stderr")?;
        let (rpc, writes) = Rpc::new();
        let shutdown = CancellationToken::new();
        let abandoned = CancellationToken::new();
        let closed = rpc.closed.clone().drop_guard();
        let peer = Self {
            handle: Arc::new(Handle {
                rpc: Arc::clone(&rpc),
                shutdown: shutdown.clone(),
                _last_handle: abandoned.clone().drop_guard(),
            }),
        };
        runtime.spawn(async move {
            let _closed = closed;
            let stdin_closed = CancellationToken::new();
            let error = tokio::select! {
                biased;
                () = abandoned.cancelled() => RpcError::closed(),
                () = rpc.failed.cancelled() => rpc.close_reason(),
                error = graceful_shutdown(&rpc, shutdown, &stdin_closed) => error,
                error = write_stdin(stdin, writes, &stdin_closed) => error,
                error = async {
                    incoming::read_stderr(stderr, &log).await;
                    future::pending::<RpcError>().await
                } => error,
                error = incoming::read_stdout(stdout, &rpc, &handler, &log, &rpc.failed) => error,
                result = child.wait() => match result {
                    Ok(status) => RpcError::internal(format!("Native extension exited with {status}")),
                    Err(error) => RpcError::internal(format!("Waiting for native extension: {error}")),
                },
            };
            rpc.fail(error);
            reap(&mut child, &log).await;
        });
        Ok(peer)
    }

    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, RpcError> {
        self.handle.rpc.request(method, params, timeout, &cancel, SendKind::Normal).await
    }

    pub(super) fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.handle.rpc.send(encode(&call(None, method, params))?, SendKind::Normal)
    }

    pub(super) async fn closed(&self) {
        self.handle.rpc.closed.cancelled().await;
    }

    pub(super) async fn shutdown(&self) {
        self.handle.rpc.lock().shutting_down = true;
        self.handle.shutdown.cancel();
        self.closed().await;
    }
}

async fn reap(child: &mut Child, log: &Log) {
    match child.try_wait() {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(error) => log(&format!("Waiting for native extension: {error}")),
    }
    if let Err(error) = child.kill().await {
        log(&format!("Stopping native extension: {error}"));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SendKind {
    Normal,
    Control,
    Exit,
}

struct Write {
    line: Vec<u8>,
    exit: bool,
    _bytes: OwnedSemaphorePermit,
    _message: OwnedSemaphorePermit,
}

struct Rpc {
    state: Mutex<State>,
    failed: CancellationToken,
    closed: CancellationToken,
}

struct State {
    writes: mpsc::Sender<Write>,
    write_bytes: Arc<Semaphore>,
    write_messages: Arc<Semaphore>,
    next_id: u64,
    pending: HashMap<u64, oneshot::Sender<Reply>>,
    failure: Option<RpcError>,
    shutting_down: bool,
    exit_queued: bool,
}

impl Rpc {
    fn new() -> (Arc<Self>, mpsc::Receiver<Write>) {
        let (writes, receiver) = mpsc::channel(BACKLOG_MESSAGES);
        let rpc = Self {
            state: Mutex::new(State {
                writes,
                write_bytes: Arc::new(Semaphore::new(BACKLOG_BYTES)),
                write_messages: Arc::new(Semaphore::new(BACKLOG_MESSAGES)),
                next_id: 1,
                pending: HashMap::new(),
                failure: None,
                shutting_down: false,
                exit_queued: false,
            }),
            failed: CancellationToken::new(),
            closed: CancellationToken::new(),
        };
        (Arc::new(rpc), receiver)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close_reason(&self) -> RpcError {
        self.lock().failure.clone().unwrap_or_else(RpcError::closed)
    }

    fn exit_queued(&self) -> bool {
        self.lock().exit_queued
    }

    fn fail(&self, error: RpcError) {
        self.fail_locked(&mut self.lock(), error);
    }

    fn fail_locked(&self, state: &mut State, error: RpcError) {
        if state.failure.is_some() {
            return;
        }
        for (_, pending) in state.pending.drain() {
            drop(pending.send(Err(error.clone())));
        }
        state.failure = Some(error);
        self.failed.cancel();
    }

    fn send(&self, line: Vec<u8>, kind: SendKind) -> Result<(), RpcError> {
        self.send_locked(&mut self.lock(), line, kind)
    }

    fn send_locked(&self, state: &mut State, line: Vec<u8>, kind: SendKind) -> Result<(), RpcError> {
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        if state.exit_queued || self.closed.is_cancelled() || (state.shutting_down && kind == SendKind::Normal) {
            return Err(RpcError::closed());
        }
        if let Err(error) = state.enqueue(line, kind) {
            self.fail_locked(state, error.clone());
            return Err(error);
        }
        state.exit_queued = kind == SendKind::Exit;
        Ok(())
    }

    fn start_request(
        &self,
        method: &str,
        params: Value,
        kind: SendKind,
    ) -> Result<(Pending<'_>, ReplyReceiver), RpcError> {
        let mut state = self.lock();
        // Keep one lifecycle slot available so shutdown can run even if application calls are blocked.
        if state.pending.len() >= IN_FLIGHT + usize::from(kind == SendKind::Control) {
            return Err(RpcError::new(-32000, "Too many pending native RPC requests"));
        }
        let id = state.next_id;
        state.next_id += 1;
        let line = encode(&call(Some(id), method, params))?;
        self.send_locked(&mut state, line, kind)?;
        let (send, receive) = oneshot::channel();
        state.pending.insert(id, send);
        Ok((Pending { rpc: self, id }, receive))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &CancellationToken,
        kind: SendKind,
    ) -> Result<Value, RpcError> {
        if cancel.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        let deadline = tokio::time::sleep(timeout);
        let (_pending, receive) = self.start_request(method, params, kind)?;
        tokio::select! {
            biased;
            result = receive => result.unwrap_or_else(|_| Err(self.close_reason())),
            () = self.closed.cancelled() => Err(self.close_reason()),
            () = cancel.cancelled() => Err(RpcError::cancelled()),
            () = deadline => Err(RpcError::new(-32005, format!("Native RPC {method} timed out"))),
        }
    }

    fn settle(&self, id: u64, result: Result<Value, RpcError>) {
        if let Some(pending) = self.lock().pending.remove(&id) {
            drop(pending.send(result));
        }
    }
}

impl State {
    fn enqueue(&self, line: Vec<u8>, kind: SendKind) -> Result<(), RpcError> {
        let backlog = |_| RpcError::new(-32000, "Native RPC stdin backlog limit exceeded");
        let size = u32::try_from(line.len()).map_err(|_| RpcError::internal("Native RPC line too long"))?;
        let bytes = Arc::clone(&self.write_bytes).try_acquire_many_owned(size).map_err(backlog)?;
        let message = Arc::clone(&self.write_messages).try_acquire_owned().map_err(backlog)?;
        self.writes.try_send(Write { line, exit: kind == SendKind::Exit, _bytes: bytes, _message: message }).map_err(
            |error| match error {
                mpsc::error::TrySendError::Full(_) => RpcError::new(-32000, "Native RPC stdin backlog limit exceeded"),
                mpsc::error::TrySendError::Closed(_) => RpcError::closed(),
            },
        )
    }
}

struct Pending<'a> {
    rpc: &'a Rpc,
    id: u64,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut state = self.rpc.lock();
        if state.pending.remove(&self.id).is_none() {
            return;
        }
        if let Ok(line) = encode(&call(None, CANCEL, json!({ "id": self.id }))) {
            // A missing receiver or a full queue is handled by send_locked.
            drop(self.rpc.send_locked(&mut state, line, SendKind::Control));
        }
    }
}

fn call(id: Option<u64>, method: &str, params: Value) -> Value {
    let mut message = json!({ "jsonrpc": "2.0", "method": method });
    if let Some(id) = id {
        message["id"] = id.into();
    }
    message["params"] = if params.is_null() { json!({}) } else { params };
    message
}

async fn write_stdin(
    mut stdin: impl AsyncWrite + Unpin,
    mut writes: mpsc::Receiver<Write>,
    stdin_closed: &CancellationToken,
) -> RpcError {
    let error = |error| RpcError::internal(format!("Native RPC stdin: {error}"));
    while let Some(write) = writes.recv().await {
        if let Err(err) = stdin.write_all(&write.line).await {
            return error(err);
        }
        if write.exit {
            if let Err(err) = stdin.shutdown().await {
                return error(err);
            }
            drop(stdin);
            drop(writes);
            stdin_closed.cancel();
            return future::pending().await;
        }
    }
    RpcError::closed()
}

async fn graceful_shutdown(rpc: &Rpc, shutdown: CancellationToken, stdin_closed: &CancellationToken) -> RpcError {
    shutdown.cancelled().await;
    let cancel = CancellationToken::new();
    // Both an RPC error and timeout still require the exit notification and EOF.
    drop(rpc.request("shutdown", json!({}), SHUTDOWN_TIMEOUT, &cancel, SendKind::Control).await);
    if let Err(error) = encode(&call(None, "exit", Value::Null)).and_then(|line| rpc.send(line, SendKind::Exit)) {
        return error;
    }
    if tokio::time::timeout(KILL_TIMEOUT, stdin_closed.cancelled()).await.is_err() {
        return RpcError::internal("Native RPC stdin did not close after shutdown");
    }
    tokio::time::sleep(KILL_TIMEOUT).await;
    RpcError::internal("Native extension did not exit after shutdown")
}

#[cfg(test)]
mod tests;
