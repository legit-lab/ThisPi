use std::io::{self, Write};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

use super::RpcError;

pub(super) const RPC_LINE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const STDERR_LINE_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct BoundedBytes(Vec<u8>);

impl Write for BoundedBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.0.len() + data.len() > RPC_LINE_BYTES {
            return Err(io::Error::other(format!("Native RPC line exceeds {RPC_LINE_BYTES} bytes")));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(message: &Value) -> Result<Vec<u8>, RpcError> {
    let mut buffer = BoundedBytes::default();
    serde_json::to_writer(&mut buffer, message).map_err(|error| RpcError::internal(error.to_string()))?;
    buffer.0.push(b'\n');
    Ok(buffer.0)
}

pub(super) enum Frame {
    Line(Vec<u8>),
    Oversized,
    End,
}

pub(super) struct Lines<R> {
    reader: BufReader<R>,
    buffer: Vec<u8>,
    max_bytes: usize,
    discarding: bool,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    pub(super) fn new(reader: R, max_bytes: usize) -> Self {
        Self { reader: BufReader::new(reader), buffer: Vec::new(), max_bytes, discarding: false }
    }

    // Keep partial lines in self: next() races handler completions in the read loop.
    pub(super) async fn next(&mut self) -> io::Result<Frame> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(if self.buffer.is_empty() { Frame::End } else { Frame::Line(self.take_line()) });
            }
            let lf = chunk.iter().position(|byte| *byte == b'\n');
            let end = lf.unwrap_or(chunk.len());
            let overflow = !self.discarding && self.buffer.len() + end > self.max_bytes;
            if overflow {
                self.buffer.clear();
                self.discarding = true;
            }
            let discard = self.discarding;
            if !discard {
                self.buffer.extend_from_slice(&chunk[..end]);
            }
            self.reader.consume(end + usize::from(lf.is_some()));
            if lf.is_some() {
                self.discarding = false;
            }
            if overflow {
                return Ok(Frame::Oversized);
            }
            if lf.is_some() && !discard {
                return Ok(Frame::Line(self.take_line()));
            }
        }
    }

    fn take_line(&mut self) -> Vec<u8> {
        // Preserve the wire size (including a possible CR) for the ingress budget.
        std::mem::take(&mut self.buffer)
    }
}
