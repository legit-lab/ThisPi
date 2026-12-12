use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::time::timeout;

use super::framing::{Frame, Lines, STDERR_LINE_BYTES};
use super::*;

const TEST_WAIT: Duration = Duration::from_secs(5);

fn message(write: Write) -> Value {
    assert_eq!(write.line.last(), Some(&b'\n'));
    serde_json::from_slice(&write.line).unwrap()
}

async fn recv(writes: &mut mpsc::Receiver<Write>) -> Value {
    message(timeout(TEST_WAIT, writes.recv()).await.unwrap().unwrap())
}

#[tokio::test]
async fn bounded_lines_handle_split_crlf_final_line_and_recover_after_overflow() {
    let (mut stdin, stdout) = duplex(8);
    let mut lines = Lines::new(stdout, 4);
    stdin.write_all(b"a").await.unwrap();
    assert!(timeout(Duration::ZERO, lines.next()).await.is_err());
    let write = tokio::spawn(async move {
        stdin.write_all(b"b\r\n1234\n12345\nz\nend").await.unwrap();
    });
    for expected in [b"ab\r".as_slice(), b"1234"] {
        assert!(matches!(lines.next().await.unwrap(), Frame::Line(line) if line == expected));
    }
    assert!(matches!(lines.next().await.unwrap(), Frame::Oversized));
    for expected in [b"z".as_slice(), b"end"] {
        assert!(matches!(lines.next().await.unwrap(), Frame::Line(line) if line == expected));
    }
    assert!(matches!(lines.next().await.unwrap(), Frame::End));
    write.await.unwrap();
}

#[test]
fn outgoing_limit_counts_utf8_bytes_and_excludes_newline() {
    let suffix = "é".repeat((RPC_LINE_BYTES - 2) / 2);
    let accepted = encode(&json!(suffix)).unwrap();
    assert_eq!(accepted.len(), RPC_LINE_BYTES + 1);
    assert_eq!(accepted.last(), Some(&b'\n'));
    assert_eq!(encode(&json!(format!("{suffix}x"))).unwrap_err().code, -32603);
}

#[test]
fn write_backlog_limits_both_bytes_and_messages_including_active_write() {
    let (rpc, mut writes) = Rpc::new();
    for _ in 0..2 {
        rpc.send(vec![0; RPC_LINE_BYTES + 1], SendKind::Normal).unwrap();
    }
    let _active = writes.try_recv().unwrap();
    assert_eq!(rpc.send(vec![0], SendKind::Normal).unwrap_err().code, -32000);
    assert!(rpc.failed.is_cancelled());

    let (rpc, mut writes) = Rpc::new();
    for _ in 0..BACKLOG_MESSAGES {
        rpc.send(vec![0], SendKind::Normal).unwrap();
    }
    drop(writes.try_recv().unwrap());
    rpc.send(vec![0], SendKind::Normal).unwrap();
    assert_eq!(rpc.send(vec![0], SendKind::Normal).unwrap_err().code, -32000);
}

#[tokio::test]
async fn pending_requests_are_bounded_and_release_slot_on_abandonment() {
    let (rpc, mut writes) = Rpc::new();
    let mut pending = Vec::new();
    for id in 1..=IN_FLIGHT {
        pending.push(rpc.start_request("wait", Value::Null, SendKind::Normal).ok().unwrap());
        assert_eq!(recv(&mut writes).await["id"], id);
    }
    assert_eq!(rpc.start_request("wait", Value::Null, SendKind::Normal).err().unwrap().code, -32000);
    drop(pending.pop());
    let cancel = recv(&mut writes).await;
    assert_eq!(cancel["method"], CANCEL);
    assert_eq!(cancel["params"]["id"], IN_FLIGHT);
    assert!(rpc.start_request("wait", Value::Null, SendKind::Normal).is_ok());
}

#[tokio::test(start_paused = true)]
async fn timeout_and_cancellation_send_wire_cancellation_and_ignore_late_replies() {
    let (rpc, mut writes) = Rpc::new();
    let cancel = CancellationToken::new();
    let request = rpc.request("tool.execute", Value::Null, TEST_WAIT, &cancel, SendKind::Normal);
    let trigger = async {
        let call = recv(&mut writes).await;
        cancel.cancel();
        let message = recv(&mut writes).await;
        assert_eq!(message["method"], CANCEL);
        assert_eq!(message["params"]["id"], call["id"]);
        rpc.settle(call["id"].as_u64().unwrap(), Ok(Value::Null));
    };
    let (result, ()) = tokio::join!(request, trigger);
    assert_eq!(result.unwrap_err().code, -32800);
    // A pre-cancelled call never reaches the child.
    assert_eq!(
        rpc.request("event", Value::Null, Duration::from_millis(10), &cancel, SendKind::Normal).await.unwrap_err().code,
        -32800
    );
    assert!(writes.try_recv().is_err());
    let cancel = CancellationToken::new();
    let request = rpc.request("event", Value::Null, Duration::from_millis(10), &cancel, SendKind::Normal);
    let trigger = async {
        let call = recv(&mut writes).await;
        let message = recv(&mut writes).await;
        assert_eq!(message["method"], CANCEL);
        assert_eq!(message["params"]["id"], call["id"]);
    };
    let (result, ()) = tokio::join!(request, trigger);
    assert_eq!(result.unwrap_err().code, -32005);
    assert!(rpc.lock().pending.is_empty());
}

#[tokio::test]
async fn inbound_ids_limits_cancellation_and_error_codes() {
    let (rpc, mut writes) = Rpc::new();
    let (mut stdout, reader) = duplex(4096);
    let called = Arc::new(Semaphore::new(0));
    let calls = Arc::clone(&called);
    let handler: Handler = Arc::new(move |method, params, token| {
        let called = Arc::clone(&calls);
        Box::pin(async move {
            match method.as_str() {
                "wait" => {
                    called.add_permits(1);
                    token.cancelled().await;
                    Err(RpcError::cancelled())
                }
                "echo" => Ok(params),
                _ => Err(RpcError::new(-32601, "Unknown method")),
            }
        })
    });
    let log: Log = Arc::new(|_| {});
    let inner = Arc::clone(&rpc);
    let read =
        tokio::spawn(
            async move { incoming::read_stdout(reader, &inner, &handler, &log, &CancellationToken::new()).await },
        );
    for (line, code) in [
        ("{", -32700),
        (r#"{"jsonrpc":"1.0","id":9,"method":"echo"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":9,"method":"echo","params":0}"#, -32602),
        (r#"{"jsonrpc":"2.0","id":9,"method":"unknown"}"#, -32601),
    ] {
        stdout.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        assert_eq!(recv(&mut writes).await["error"]["code"], code);
    }
    for id in 0..IN_FLIGHT {
        stdout.write_all(encode(&json!({"jsonrpc":"2.0","id":id,"method":"wait"})).unwrap().as_slice()).await.unwrap();
    }
    let permits = timeout(TEST_WAIT, called.acquire_many(u32::try_from(IN_FLIGHT).unwrap())).await.unwrap().unwrap();
    permits.forget();
    stdout.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"next\",\"method\":\"wait\"}\n").await.unwrap();
    assert_eq!(recv(&mut writes).await["error"]["code"], -32000);
    stdout.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"wait\"}\n").await.unwrap();
    let duplicate = recv(&mut writes).await;
    assert_eq!(duplicate["error"]["code"], -32600);
    assert!(duplicate["id"].is_null());
    stdout.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"$/cancelRequest\",\"params\":{\"id\":0}}\n").await.unwrap();
    let cancelled = recv(&mut writes).await;
    assert_eq!(cancelled["id"], 0);
    assert_eq!(cancelled["error"]["code"], -32800);
    stdout.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"next\",\"method\":\"echo\",\"params\":[1]}\n").await.unwrap();
    assert_eq!(recv(&mut writes).await["result"], json!([1]));
    drop(stdout);
    assert_eq!(timeout(TEST_WAIT, read).await.unwrap().unwrap().code, -32603);
}

#[tokio::test]
async fn oversized_stdout_is_fatal_but_oversized_stderr_is_discarded() {
    let (rpc, _) = Rpc::new();
    let handler: Handler = Arc::new(|_, _, _| Box::pin(async { Ok(Value::Null) }));
    let log: Log = Arc::new(|_| {});
    let oversized = vec![b'x'; RPC_LINE_BYTES + 1];
    let error = incoming::read_stdout(oversized.as_slice(), &rpc, &handler, &log, &CancellationToken::new()).await;
    assert!(error.message.contains("stdout line exceeds"));

    let lines = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&lines);
    let log: Log = Arc::new(move |line| captured.lock().unwrap().push(line.to_owned()));
    let mut oversized = vec![b'x'; STDERR_LINE_BYTES + 1];
    oversized.extend(b"\nnext\r\nfinal");
    incoming::read_stderr(oversized.as_slice(), &log).await;
    assert_eq!(*lines.lock().unwrap(), ["stderr line exceeds 65536 bytes", "next", "final"]);
}

#[tokio::test]
async fn shutdown_writes_shutdown_then_exit_then_eof() {
    let (rpc, writes) = Rpc::new();
    let (stdin, writer) = duplex(256);
    let mut stdin = BufReader::new(stdin);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let stdin_closed = CancellationToken::new();
    let closed = stdin_closed.clone();
    let inner = Arc::clone(&rpc);
    let shutdown = tokio::spawn(async move { graceful_shutdown(&inner, cancel, &closed).await });
    let write = tokio::spawn(async move { write_stdin(writer, writes, &stdin_closed).await });
    let mut line = Vec::new();
    timeout(TEST_WAIT, stdin.read_until(b'\n', &mut line)).await.unwrap().unwrap();
    let request: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(request["method"], "shutdown");
    rpc.settle(request["id"].as_u64().unwrap(), Ok(Value::Null));
    line.clear();
    timeout(TEST_WAIT, stdin.read_to_end(&mut line)).await.unwrap().unwrap();
    let exit: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(exit["method"], "exit");
    assert!(exit.get("id").is_none());
    shutdown.abort();
    write.abort();
}
