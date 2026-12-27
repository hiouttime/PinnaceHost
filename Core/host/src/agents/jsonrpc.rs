//! Reusable bidirectional JSON-RPC 2.0 client over stdio child processes or Unix-domain WebSockets.
//!
//! Shared across JSON-RPC-based agent adapters (`codex app-server`, future ACP / stdio JSON-RPC agents).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::agents::{AgentError, items::ValueExt};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum Incoming {
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    Dropped,
}

type PendingMap = Mutex<HashMap<u64, oneshot::Sender<Result<Value, AgentError>>>>;

/// Bidirectional JSON-RPC 2.0 peer with automatic lazy connection and request correlation.
pub struct JsonRpcPeer {
    name: &'static str,
    transport: Mutex<Option<mpsc::UnboundedSender<String>>>,
    connecting: Mutex<()>,
    pending: Arc<PendingMap>,
    last_id: AtomicU64,
    incoming_tx: mpsc::UnboundedSender<Incoming>,
}

impl JsonRpcPeer {
    pub fn new(name: &'static str) -> (Arc<Self>, mpsc::UnboundedReceiver<Incoming>) {
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let peer = Arc::new(JsonRpcPeer {
            name,
            transport: Mutex::new(None),
            connecting: Mutex::new(()),
            pending: Arc::new(Mutex::new(HashMap::new())),
            last_id: AtomicU64::new(0),
            incoming_tx,
        });
        (peer, incoming_rx)
    }

    /// Ensures a live transport is open, running `connect` once if needed.
    pub async fn ensure_connected<F, Fut>(&self, connect: F) -> Result<mpsc::UnboundedSender<String>, AgentError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<mpsc::UnboundedSender<String>, AgentError>>,
    {
        if let Some(tx) = self.transport.lock().await.as_ref()
            && !tx.is_closed()
        {
            return Ok(tx.clone());
        }
        let _guard = self.connecting.lock().await;
        if let Some(tx) = self.transport.lock().await.as_ref()
            && !tx.is_closed()
        {
            return Ok(tx.clone());
        }
        let tx = connect().await?;
        *self.transport.lock().await = Some(tx.clone());
        Ok(tx)
    }

    pub async fn call_with<F, Fut>(&self, method: &str, params: Value, connect: F) -> Result<Value, AgentError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<mpsc::UnboundedSender<String>, AgentError>>,
    {
        let tx = self.ensure_connected(connect).await?;
        self.send_request(&tx, method, params).await
    }

    pub async fn call_as_with<R, F, Fut>(&self, method: &str, params: Value, connect: F) -> Result<R, AgentError>
    where
        R: DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<mpsc::UnboundedSender<String>, AgentError>>,
    {
        let value = self.call_with(method, params, connect).await?;
        serde_json::from_value(value).map_err(|error| AgentError::ActionFailed(error.to_string()))
    }

    pub async fn send_request(
        &self,
        tx: &mpsc::UnboundedSender<String>,
        method: &str,
        params: Value,
    ) -> Result<Value, AgentError> {
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.pending.lock().await.insert(id, reply_tx);
        let body = json!({ "id": id, "method": method, "params": params }).to_string();
        if tx.send(body).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(self.disconnected_err());
        }
        match tokio::time::timeout(REQUEST_TIMEOUT, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(self.disconnected_err()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(AgentError::ActionFailed(format!("{} didn't answer", self.name)))
            }
        }
    }

    pub async fn respond(&self, id: &Value, result: Value) -> Result<(), AgentError> {
        self.write_raw(json!({ "id": id, "result": result }).to_string()).await
    }

    pub async fn reject(&self, id: &Value, code: i32, message: &str) -> Result<(), AgentError> {
        self.write_raw(json!({ "id": id, "error": { "code": code, "message": message } }).to_string())
            .await
    }

    async fn write_raw(&self, body: String) -> Result<(), AgentError> {
        let guard = self.transport.lock().await;
        let tx = guard.as_ref().ok_or_else(|| self.disconnected_err())?;
        tx.send(body).map_err(|_| self.disconnected_err())
    }

    fn disconnected_err(&self) -> AgentError {
        AgentError::ActionFailed(format!("{} isn't connected", self.name))
    }

    /// Spawns a child process speaking newline-delimited JSON-RPC over stdin/stdout.
    pub async fn connect_stdio(&self, binary: &Path, args: &[&str]) -> Result<mpsc::UnboundedSender<String>, AgentError> {
        let mut child = Command::new(binary)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

        let writing = tokio::spawn(async move {
            let _child = child;
            while let Some(mut line) = out_rx.recv().await {
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        let pending = Arc::clone(&self.pending);
        let incoming_tx = self.incoming_tx.clone();
        let name = self.name;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    dispatch_message(line.as_bytes(), &pending, &incoming_tx).await;
                }
            }
            disconnected(name, writing, &pending, &incoming_tx).await;
        });

        Ok(out_tx)
    }

    /// Connects to a local Unix-domain WebSocket JSON-RPC endpoint (`GET <path> HTTP/1.1` upgrade).
    #[cfg(unix)]
    pub async fn connect_unix_websocket(
        &self,
        socket: &Path,
        http_path: &str,
    ) -> Result<mpsc::UnboundedSender<String>, AgentError> {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD as BASE64;
        use rand::RngCore;
        use tokio::io::AsyncReadExt;
        use tokio::net::UnixStream;

        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
        let mut nonce = [0u8; 16];
        rand::rng().fill_bytes(&mut nonce);
        let upgrade = format!(
            "GET {http_path} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            BASE64.encode(nonce)
        );
        stream
            .write_all(upgrade.as_bytes())
            .await
            .map_err(|error| AgentError::ActionFailed(error.to_string()))?;

        let mut head = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|error| AgentError::ActionFailed(error.to_string()))?;
            if n == 0 {
                return Err(self.disconnected_err());
            }
            head.extend_from_slice(&buf[..n]);
        };
        if !head[..header_end].starts_with(b"HTTP/1.1 101") {
            return Err(AgentError::ActionFailed(format!("{} refused WebSocket upgrade", self.name)));
        }
        let leftover = head[header_end..].to_vec();
        let (mut reader, mut writer) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();

        let writing = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(text) = out_rx.recv() => {
                        if writer.write_all(&WebSocketReader::frame(OPCODE_TEXT, text.as_bytes())).await.is_err() {
                            break;
                        }
                    }
                    Some(payload) = pong_rx.recv() => {
                        if writer.write_all(&WebSocketReader::frame(OPCODE_PONG, &payload)).await.is_err() {
                            break;
                        }
                    }
                    else => break,
                }
            }
        });

        let pending = Arc::clone(&self.pending);
        let incoming_tx = self.incoming_tx.clone();
        let name = self.name;
        tokio::spawn(async move {
            let mut ws = WebSocketReader::new(leftover);
            let mut chunk = vec![0u8; 64 * 1024];
            'connected: loop {
                while let Some(frame) = ws.next_frame() {
                    match frame {
                        WsFrame::Message(payload) => dispatch_message(&payload, &pending, &incoming_tx).await,
                        WsFrame::Ping(payload) => {
                            let _ = pong_tx.send(payload);
                        }
                        WsFrame::Close => break 'connected,
                    }
                }
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => ws.buffer.extend_from_slice(&chunk[..n]),
                }
            }
            disconnected(name, writing, &pending, &incoming_tx).await;
        });

        Ok(out_tx)
    }
}

async fn dispatch_message(payload: &[u8], pending: &PendingMap, incoming_tx: &mpsc::UnboundedSender<Incoming>) {
    let Ok(envelope) = serde_json::from_slice::<Value>(payload) else { return };
    let id = envelope.get("id").filter(|v| !v.is_null());
    match (id, envelope.str("method")) {
        (Some(id), Some(method)) => {
            let params = envelope.get("params").cloned().unwrap_or(Value::Null);
            let _ = incoming_tx.send(Incoming::Request { id: id.clone(), method: method.to_owned(), params });
        }
        (Some(id), None) => {
            let Some(num) = id.as_u64() else { return };
            let Some(reply) = pending.lock().await.remove(&num) else { return };
            let result = match envelope.get("error") {
                Some(err) => Err(AgentError::ActionFailed(err.str_or("message", "RPC request failed").to_owned())),
                None => Ok(envelope.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = reply.send(result);
        }
        (None, Some(method)) => {
            let params = envelope.get("params").cloned().unwrap_or(Value::Null);
            let _ = incoming_tx.send(Incoming::Notification { method: method.to_owned(), params });
        }
        (None, None) => {}
    }
}

/// Ends a connection whose reading ended. `writing` goes first, and with it the receiving end of the transport: the next
/// call then connects again, where one sent to the dead connection would wait out `REQUEST_TIMEOUT`.
async fn disconnected(
    name: &str,
    writing: JoinHandle<()>,
    pending: &PendingMap,
    incoming_tx: &mpsc::UnboundedSender<Incoming>,
) {
    writing.abort();
    let _ = writing.await;
    let drained: Vec<_> = pending.lock().await.drain().collect();
    let err = format!("{name} closed the connection");
    for (_, tx) in drained {
        let _ = tx.send(Err(AgentError::ActionFailed(err.clone())));
    }
    let _ = incoming_tx.send(Incoming::Dropped);
}

/// Locates an executable binary among `extra_candidates` or `PATH`.
pub fn discover_cli(binary_name: &str, extra_candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    if let Some(found) = extra_candidates.into_iter().find(|path| is_executable(path)) {
        return Some(found);
    }
    let binary = if cfg!(windows) && !binary_name.ends_with(".exe") {
        format!("{binary_name}.exe")
    } else {
        binary_name.to_owned()
    };
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(&binary))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub const OPCODE_CONT: u8 = 0;
pub const OPCODE_TEXT: u8 = 1;
pub const OPCODE_BINARY: u8 = 2;
pub const OPCODE_CLOSE: u8 = 8;
pub const OPCODE_PING: u8 = 9;
pub const OPCODE_PONG: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Message(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

pub struct WebSocketReader {
    pub buffer: Vec<u8>,
    fragments: Vec<u8>,
}

impl WebSocketReader {
    pub fn new(buffer: Vec<u8>) -> Self {
        WebSocketReader { buffer, fragments: Vec::new() }
    }

    pub fn next_frame(&mut self) -> Option<WsFrame> {
        loop {
            if self.buffer.len() < 2 {
                return None;
            }
            let short_len = usize::from(self.buffer[1] & 0x7F);
            let len_bytes = match short_len {
                126 => 2,
                127 => 8,
                _ => 0,
            };
            let masked = self.buffer[1] & 0x80 != 0;
            let header = 2 + len_bytes + if masked { 4 } else { 0 };
            if self.buffer.len() < header {
                return None;
            }
            let length = match len_bytes {
                0 => short_len,
                2 => usize::from(u16::from_be_bytes([self.buffer[2], self.buffer[3]])),
                _ => u64::from_be_bytes(self.buffer[2..10].try_into().unwrap()) as usize,
            };
            if self.buffer.len() < header + length {
                return None;
            }
            let opcode = self.buffer[0] & 0x0F;
            let is_final = self.buffer[0] & 0x80 != 0;
            let mut payload = self.buffer[header..header + length].to_vec();
            if masked {
                let mask_offset = header - 4;
                for (index, byte) in payload.iter_mut().enumerate() {
                    *byte ^= self.buffer[mask_offset + index % 4];
                }
            }
            self.buffer.drain(..header + length);
            match opcode {
                OPCODE_CLOSE => return Some(WsFrame::Close),
                OPCODE_PING => return Some(WsFrame::Ping(payload)),
                OPCODE_PONG => continue,
                OPCODE_CONT | OPCODE_TEXT | OPCODE_BINARY => {
                    self.fragments.extend_from_slice(&payload);
                    if is_final {
                        return Some(WsFrame::Message(std::mem::take(&mut self.fragments)));
                    }
                }
                _ => continue,
            }
        }
    }

    pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        use rand::RngCore;
        let mut mask = [0u8; 4];
        rand::rng().fill_bytes(&mut mask);
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.push(0x80 | opcode);
        match payload.len() {
            len if len < 126 => out.push(0x80 | len as u8),
            len if len < 65_536 => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            out.push(byte ^ mask[index % 4]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn a_call_after_the_connection_drops_connects_again() {
        let (peer, mut incoming) = JsonRpcPeer::new("Test");
        let shell = |script: &'static str| {
            let peer = Arc::clone(&peer);
            move || async move { peer.connect_stdio(Path::new("/bin/sh"), &["-c", script]).await }
        };
        let soon = Duration::from_secs(5);

        let unanswered = peer.call_with("first", Value::Null, shell("read request"));
        assert!(tokio::time::timeout(soon, unanswered).await.expect("fails once the child ends").is_err());
        assert!(matches!(incoming.recv().await, Some(Incoming::Dropped)));

        let answering = shell(r#"read request; echo '{"id":2,"result":"back"}'; read more"#);
        let answered = peer.call_with("second", Value::Null, answering);
        assert_eq!(tokio::time::timeout(soon, answered).await.expect("connects again").unwrap(), json!("back"));
    }

    #[test]
    fn websocket_frames_round_trip() {
        for length in [5usize, 300, 70_000] {
            let payload: Vec<u8> = (0..length).map(|i| i as u8).collect();
            let mut reader = WebSocketReader::new(WebSocketReader::frame(OPCODE_TEXT, &payload));
            assert_eq!(reader.next_frame(), Some(WsFrame::Message(payload)));
            assert_eq!(reader.next_frame(), None);
            assert!(reader.buffer.is_empty());
        }
    }

    #[test]
    fn websocket_reader_joins_fragments_around_pings() {
        let mut bytes = vec![0x01, 2];
        bytes.extend_from_slice(b"ab");
        bytes.extend_from_slice(&[0x89, 1, 7, 0x80, 1]);
        bytes.push(b'c');
        bytes.extend_from_slice(&[0x81, 3]);
        let mut reader = WebSocketReader::new(bytes);
        assert_eq!(reader.next_frame(), Some(WsFrame::Ping(vec![7])));
        assert_eq!(reader.next_frame(), Some(WsFrame::Message(b"abc".to_vec())));
        assert_eq!(reader.next_frame(), None);
        reader.buffer.extend_from_slice(b"def\x88\x00");
        assert_eq!(reader.next_frame(), Some(WsFrame::Message(b"def".to_vec())));
        assert_eq!(reader.next_frame(), Some(WsFrame::Close));
    }
}
