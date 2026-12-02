//! Pure-Rust RFC 6455 client speaking the OBS WebSocket v5 protocol.

use std::collections::hash_map::RandomState;
use std::collections::VecDeque;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use aether_types::ObsOutputEvent;
use serde_json::{json, Value};

use crate::crypto::{base64, obs_auth, sha1};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(350);
const IO_TIMEOUT: Duration = Duration::from_millis(400);
/// Total time one ordinary request/handshake step may take.
pub(crate) const REQUEST_DEADLINE: Duration = Duration::from_millis(800);
const MAX_HTTP_HEAD: usize = 8 * 1024;
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// `EventSubscription::Outputs` (1 << 6): record / stream / replay-buffer events.
pub(crate) const EVENT_SUB_OUTPUTS: u64 = 1 << 6;
/// Oldest events are dropped beyond this many undrained events.
const MAX_QUEUED_EVENTS: usize = 256;
/// Upper bound on bytes pulled from the socket by one non-blocking drain.
const MAX_DRAIN_BYTES: usize = 1024 * 1024;

pub(crate) const OP_CONT: u8 = 0x0;
pub(crate) const OP_TEXT: u8 = 0x1;
pub(crate) const OP_CLOSE: u8 = 0x8;
pub(crate) const OP_PING: u8 = 0x9;
pub(crate) const OP_PONG: u8 = 0xA;

/// obs-websocket `NotReady` request status.
const STATUS_NOT_READY: u64 = 207;

#[derive(Debug)]
pub(crate) enum WsError {
    /// The connection is unusable and must be dropped.
    Transport(String),
    /// Authentication is missing or was rejected.
    Auth(String),
    /// OBS answered but refused the request; the connection stays usable.
    Request { code: u64, message: String },
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(m) | Self::Auth(m) => f.write_str(m),
            Self::Request { code, message } => write!(f, "{message} (OBS status {code})"),
        }
    }
}

fn transport(msg: impl Into<String>) -> WsError {
    WsError::Transport(msg.into())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub masked: bool,
    pub payload: Vec<u8>,
}

/// Encode a final frame; client frames must supply a mask.
pub(crate) fn encode_frame(opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n @ 0..=125 => out.push(mask_bit | n as u8),
        n @ 126..=0xFFFF => {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(mask_bit | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(key) => {
            out.extend_from_slice(&key);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// Decode one frame from the front of `buf`; `Ok(None)` means more bytes are needed.
pub(crate) fn decode_frame(buf: &[u8]) -> Result<Option<(Frame, usize)>, String> {
    let [b0, b1, ..] = *buf else {
        return Ok(None);
    };
    if b0 & 0x70 != 0 {
        return Err("WebSocket frame uses unsupported extension bits".into());
    }
    let (fin, opcode, masked) = (b0 & 0x80 != 0, b0 & 0x0F, b1 & 0x80 != 0);
    let mut pos = 2;
    let len = match b1 & 0x7F {
        126 => {
            let Some(b) = buf.get(2..4) else {
                return Ok(None);
            };
            pos = 4;
            u64::from(u16::from_be_bytes([b[0], b[1]]))
        }
        127 => {
            let Some(b) = buf.get(2..10) else {
                return Ok(None);
            };
            pos = 10;
            b.iter().fold(0u64, |n, byte| (n << 8) | u64::from(*byte))
        }
        n => u64::from(n),
    };
    if opcode >= 0x8 && (!fin || len > 125) {
        return Err("Invalid WebSocket control frame".into());
    }
    if len > MAX_MESSAGE as u64 {
        return Err("WebSocket frame exceeds size limit".into());
    }
    let len = len as usize;
    let mut key = [0u8; 4];
    if masked {
        let Some(b) = buf.get(pos..pos + 4) else {
            return Ok(None);
        };
        key.copy_from_slice(b);
        pos += 4;
    }
    let Some(raw) = buf.get(pos..pos + len) else {
        return Ok(None);
    };
    let payload = raw
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % 4])
        .collect();
    let frame = Frame {
        fin,
        opcode,
        masked,
        payload,
    };
    Ok(Some((frame, pos + len)))
}

pub(crate) fn accept_key(key: &str) -> String {
    base64(&sha1(format!("{key}{WS_GUID}").as_bytes()))
}

/// Fresh value from the OS-seeded std hasher (masks/nonces, not secrets).
fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        h.write_u128(d.as_nanos());
    }
    h.finish()
}

fn random_mask() -> [u8; 4] {
    (random_u64() as u32).to_be_bytes()
}

fn check_upgrade(head: &str, key: &str) -> Result<(), WsError> {
    let status = head.split("\r\n").next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("101") {
        return Err(transport("Server refused the WebSocket upgrade"));
    }
    let header = |name: &str| {
        head.split("\r\n").skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    let upgrade_ok = header("Upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let conn_ok = header("Connection").is_some_and(|v| {
        v.split(',')
            .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
    });
    let accept_ok = header("Sec-WebSocket-Accept") == Some(accept_key(key).as_str());
    if upgrade_ok && conn_ok && accept_ok {
        Ok(())
    } else {
        Err(transport("Invalid WebSocket handshake response"))
    }
}

const STARTED: &str = "OBS_WEBSOCKET_OUTPUT_STARTED";
const STOPPED: &str = "OBS_WEBSOCKET_OUTPUT_STOPPED";

/// Map an obs-websocket `Event` (op 5) payload to an output event we care about.
/// Transitional states (STARTING / STOPPING / PAUSED ...) are not reported.
pub(crate) fn parse_event(d: &Value) -> Option<ObsOutputEvent> {
    let data = &d["eventData"];
    let state = data["outputState"].as_str();
    let active = data["outputActive"].as_bool();
    let path = |key: &str| {
        data[key]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(str::to_string)
    };
    match d["eventType"].as_str()? {
        "ReplayBufferSaved" => {
            path("savedReplayPath").map(|path| ObsOutputEvent::ReplaySaved { path })
        }
        "RecordStateChanged" => match state {
            Some(STARTED) => Some(ObsOutputEvent::RecordingStarted),
            Some(STOPPED) => {
                path("outputPath").map(|path| ObsOutputEvent::RecordingStopped { path })
            }
            Some(_) => None,
            None => (active == Some(true)).then_some(ObsOutputEvent::RecordingStarted),
        },
        "ReplayBufferStateChanged" => match state {
            Some(STARTED) => Some(ObsOutputEvent::ReplayBufferState(true)),
            Some(STOPPED) => Some(ObsOutputEvent::ReplayBufferState(false)),
            Some(_) => None,
            None => active.map(ObsOutputEvent::ReplayBufferState),
        },
        _ => None,
    }
}

fn parse_message(text: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// Identified OBS WebSocket v5 session.
pub(crate) struct ObsWs {
    stream: TcpStream,
    buf: Vec<u8>,
    /// Fragments of a text message whose final frame has not arrived yet.
    partial: Option<Vec<u8>>,
    next_id: u64,
    /// Output events seen while waiting for responses, oldest first.
    events: VecDeque<ObsOutputEvent>,
}

impl ObsWs {
    /// Connect, upgrade and identify. No error text contains the password: messages are fixed
    /// strings, and server-supplied close reasons are discarded.
    pub fn connect(host: &str, port: u16, password: Option<&str>) -> Result<Self, WsError> {
        let addrs = (host, port)
            .to_socket_addrs()
            .map_err(|_| transport("Cannot resolve OBS host"))?;
        let stream = addrs
            .take(4)
            .find_map(|a| TcpStream::connect_timeout(&a, CONNECT_TIMEOUT).ok())
            .ok_or_else(|| transport(format!("OBS WebSocket not reachable on port {port}")))?;
        stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
            .and_then(|()| stream.set_nodelay(true))
            .map_err(|e| transport(format!("Socket setup failed: {e}")))?;
        let mut ws = Self::from_stream(stream);
        ws.upgrade(host, port)?;
        ws.identify(password)?;
        Ok(ws)
    }

    fn from_stream(stream: TcpStream) -> Self {
        Self {
            stream,
            buf: Vec::new(),
            partial: None,
            next_id: 0,
            events: VecDeque::new(),
        }
    }

    fn upgrade(&mut self, host: &str, port: u16) -> Result<(), WsError> {
        let mut nonce = random_u64().to_be_bytes().to_vec();
        nonce.extend_from_slice(&random_u64().to_be_bytes());
        let key = base64(&nonce);
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let req = format!(
            "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        self.write(req.as_bytes())?;
        let deadline = Instant::now() + REQUEST_DEADLINE;
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                return check_upgrade(&String::from_utf8_lossy(&head), &key);
            }
            if self.buf.len() > MAX_HTTP_HEAD {
                return Err(transport("Oversized WebSocket handshake response"));
            }
            self.fill(deadline)?;
        }
    }

    fn identify(&mut self, password: Option<&str>) -> Result<(), WsError> {
        let hello = self.read_op(0, Instant::now() + REQUEST_DEADLINE)?;
        let mut data = json!({ "rpcVersion": 1, "eventSubscriptions": EVENT_SUB_OUTPUTS });
        let auth = &hello["authentication"];
        if let (Some(salt), Some(challenge)) = (auth["salt"].as_str(), auth["challenge"].as_str()) {
            let password = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                WsError::Auth("OBS WebSocket requires a password; none available".into())
            })?;
            data["authentication"] = json!(obs_auth(password, salt, challenge));
        }
        self.send_json(&json!({ "op": 1, "d": data }))?;
        self.read_op(2, Instant::now() + REQUEST_DEADLINE)?;
        Ok(())
    }

    /// Whether the peer still holds the connection open (non-blocking check).
    pub fn is_alive(&self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let alive = match self.stream.peek(&mut [0u8; 1]) {
            Ok(n) => n > 0,
            Err(e) => e.kind() == ErrorKind::WouldBlock,
        };
        self.stream.set_nonblocking(false).is_ok() && alive
    }

    /// Queued output events plus any already sitting on the socket. Never blocks; transport
    /// problems are left for the next request / `is_alive` check to report.
    pub fn drain_events(&mut self) -> Vec<ObsOutputEvent> {
        if self.stream.set_nonblocking(true).is_ok() {
            let mut chunk = [0u8; 8192];
            let mut pulled = 0;
            while pulled < MAX_DRAIN_BYTES {
                match self.stream.read(&mut chunk) {
                    Ok(n) if n > 0 => {
                        self.buf.extend_from_slice(&chunk[..n]);
                        pulled += n;
                    }
                    _ => break,
                }
            }
            let _ = self.stream.set_nonblocking(false);
        }
        // Unsolicited non-event messages (e.g. late responses) are discarded here;
        // `request_once` already ignores responses with a foreign `requestId`.
        while let Ok(Some(text)) = self.take_message() {
            if let Some(msg) = parse_message(&text) {
                self.note_message(&msg);
            }
        }
        self.events.drain(..).collect()
    }

    fn note_message(&mut self, msg: &Value) {
        if msg["op"].as_u64() != Some(5) {
            return;
        }
        if let Some(event) = parse_event(&msg["d"]) {
            if self.events.len() >= MAX_QUEUED_EVENTS {
                self.events.pop_front();
            }
            self.events.push_back(event);
        }
    }

    pub fn request(&mut self, kind: &str, data: Value) -> Result<Value, WsError> {
        self.request_within(kind, data, REQUEST_DEADLINE)
    }

    /// Issue one request, retrying only when OBS reports it has not acted yet (`NotReady`).
    pub fn request_within(
        &mut self,
        kind: &str,
        data: Value,
        limit: Duration,
    ) -> Result<Value, WsError> {
        let deadline = Instant::now() + limit;
        loop {
            match self.request_once(kind, &data, deadline) {
                Err(WsError::Request {
                    code: STATUS_NOT_READY,
                    ..
                }) if Instant::now() + Duration::from_millis(250) < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                other => return other,
            }
        }
    }

    fn request_once(
        &mut self,
        kind: &str,
        data: &Value,
        deadline: Instant,
    ) -> Result<Value, WsError> {
        self.next_id += 1;
        let id = self.next_id.to_string();
        let mut d = json!({ "requestType": kind, "requestId": id });
        if !data.is_null() {
            d["requestData"] = data.clone();
        }
        self.send_json(&json!({ "op": 6, "d": d }))?;
        loop {
            let mut resp = self.read_op(7, deadline)?;
            if resp["requestId"].as_str() != Some(id.as_str()) {
                continue;
            }
            let status = &resp["requestStatus"];
            if status["result"].as_bool() == Some(true) {
                return Ok(resp["responseData"].take());
            }
            return Err(WsError::Request {
                code: status["code"].as_u64().unwrap_or(0),
                message: match status["comment"].as_str() {
                    Some(c) if !c.is_empty() => format!("{kind}: {c}"),
                    _ => format!("{kind} failed"),
                },
            });
        }
    }

    fn send_json(&mut self, v: &Value) -> Result<(), WsError> {
        let frame = encode_frame(OP_TEXT, v.to_string().as_bytes(), Some(random_mask()));
        self.write(&frame)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), WsError> {
        self.stream
            .write_all(bytes)
            .map_err(|e| transport(format!("OBS WebSocket write failed: {:?}", e.kind())))
    }

    /// Read messages until one carries `op`; returns its `d` object.
    fn read_op(&mut self, op: u64, deadline: Instant) -> Result<Value, WsError> {
        loop {
            let text = self.read_text(deadline)?;
            let mut msg =
                parse_message(&text).ok_or_else(|| transport("Malformed OBS WebSocket message"))?;
            self.note_message(&msg);
            if msg["op"].as_u64() == Some(op) {
                let d = msg["d"].take();
                return if d.is_object() {
                    Ok(d)
                } else {
                    Err(transport("Malformed OBS WebSocket message"))
                };
            }
        }
    }

    fn read_text(&mut self, deadline: Instant) -> Result<Vec<u8>, WsError> {
        loop {
            if let Some(text) = self.take_message()? {
                return Ok(text);
            }
            // Bounds peers that flood control frames without ever answering.
            if Instant::now() >= deadline {
                return Err(transport("OBS WebSocket timed out"));
            }
            self.fill(deadline)?;
        }
    }

    /// Consume buffered frames until one completes a text message. Fragments persist in
    /// `partial`, so a timeout or a non-blocking drain never loses half a message.
    fn take_message(&mut self) -> Result<Option<Vec<u8>>, WsError> {
        loop {
            let Some((frame, used)) = decode_frame(&self.buf).map_err(WsError::Transport)? else {
                return Ok(None);
            };
            self.buf.drain(..used);
            if frame.masked {
                return Err(transport("Server sent a masked WebSocket frame"));
            }
            match (frame.opcode, self.partial.as_mut()) {
                (OP_TEXT, None) => self.partial = Some(frame.payload),
                (OP_CONT, Some(m)) => m.extend_from_slice(&frame.payload),
                (OP_PING, _) => {
                    let pong = encode_frame(OP_PONG, &frame.payload, Some(random_mask()));
                    self.write(&pong)?;
                    continue;
                }
                (OP_PONG, _) => continue,
                (OP_CLOSE, _) => return Err(close_error(&frame.payload)),
                _ => return Err(transport("Unexpected WebSocket frame")),
            }
            if self.partial.as_ref().is_some_and(|m| m.len() > MAX_MESSAGE) {
                return Err(transport("WebSocket message exceeds size limit"));
            }
            if frame.fin {
                return Ok(Some(self.partial.take().unwrap_or_default()));
            }
        }
    }

    fn fill(&mut self, deadline: Instant) -> Result<(), WsError> {
        let mut chunk = [0u8; 8192];
        loop {
            if Instant::now() >= deadline {
                return Err(transport("OBS WebSocket timed out"));
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(transport("OBS closed the WebSocket connection")),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(());
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => {
                    return Err(transport(format!(
                        "OBS WebSocket read failed: {:?}",
                        e.kind()
                    )))
                }
            }
        }
    }
}

impl Drop for ObsWs {
    fn drop(&mut self) {
        // Best-effort normal closure (1000).
        let frame = encode_frame(OP_CLOSE, &1000u16.to_be_bytes(), Some(random_mask()));
        let _ = self.stream.write_all(&frame);
    }
}

fn close_error(payload: &[u8]) -> WsError {
    let code = match payload {
        [a, b, ..] => u16::from_be_bytes([*a, *b]),
        _ => 1005,
    };
    if code == 4009 {
        WsError::Auth("OBS WebSocket authentication failed".into())
    } else {
        transport(format!("OBS closed the WebSocket connection ({code})"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    /// Minimal in-process OBS WebSocket server. `handler` maps a request to `Ok(data)` or a
    /// status code; the thread returns every request type received.
    pub(crate) fn mock_obs(
        password: &'static str,
        mut handler: impl FnMut(&str, &Value) -> Result<Value, u64> + Send + 'static,
    ) -> (u16, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let join = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
                let n = s.read(&mut chunk).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
            };
            let head: Vec<u8> = buf.drain(..head_end).collect();
            let head = String::from_utf8(head).unwrap();
            let key = head
                .split("\r\n")
                .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap();
            write!(
                s,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                 Connection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_key(key)
            )
            .unwrap();
            let send = |s: &mut TcpStream, v: Value| {
                let _ = s.write_all(&encode_frame(OP_TEXT, v.to_string().as_bytes(), None));
            };
            send(
                &mut s,
                json!({"op":0,"d":{"rpcVersion":1,"authentication":{"salt":"salt","challenge":"chal"}}}),
            );
            let mut seen = Vec::new();
            loop {
                let Some((frame, used)) = decode_frame(&buf).unwrap() else {
                    match s.read(&mut chunk) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                        _ => return seen,
                    }
                    continue;
                };
                buf.drain(..used);
                assert!(frame.masked, "client frames must be masked");
                if frame.opcode == OP_CLOSE {
                    return seen;
                }
                if frame.opcode != OP_TEXT {
                    continue;
                }
                let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
                let d = &msg["d"];
                if msg["op"] == 1 {
                    assert_eq!(d["rpcVersion"], 1);
                    assert_eq!(d["eventSubscriptions"], EVENT_SUB_OUTPUTS);
                    if d["authentication"] != json!(obs_auth(password, "salt", "chal")) {
                        let _ = s.write_all(&encode_frame(OP_CLOSE, &4009u16.to_be_bytes(), None));
                        return seen;
                    }
                    send(&mut s, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
                    continue;
                }
                let kind = d["requestType"].as_str().unwrap();
                seen.push(kind.to_string());
                // Noise the client has to skip: a ping and an unrelated response.
                let _ = s.write_all(&encode_frame(OP_PING, b"hi", None));
                send(
                    &mut s,
                    json!({"op":7,"d":{"requestId":"other","requestStatus":{"result":true}}}),
                );
                let (status, data) = match handler(kind, &d["requestData"]) {
                    Ok(mut v) => {
                        // `__events`: op 5 Event payloads pushed before the response.
                        let events = v.as_object_mut().and_then(|o| o.remove("__events"));
                        for e in events.iter().filter_map(Value::as_array).flatten() {
                            send(&mut s, json!({"op":5,"d":e}));
                        }
                        (json!({"result":true,"code":100}), v)
                    }
                    Err(c) => (
                        json!({"result":false,"code":c,"comment":"nope"}),
                        Value::Null,
                    ),
                };
                // Split the response into two fragments.
                let body = json!({"op":7,"d":{"requestType":kind,"requestId":d["requestId"],
                    "requestStatus":status,"responseData":data}})
                .to_string();
                let (a, b) = body.as_bytes().split_at(body.len() / 2);
                let mut first = encode_frame(OP_TEXT, a, None);
                first[0] &= 0x7F;
                let _ = s.write_all(&first);
                let _ = s.write_all(&encode_frame(OP_CONT, b, None));
            }
        });
        (port, join)
    }

    #[test]
    fn rfc6455_accept_key() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn rfc6455_hello_vectors() {
        let masked = [
            0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
        ];
        assert_eq!(
            encode_frame(OP_TEXT, b"Hello", Some([0x37, 0xfa, 0x21, 0x3d])),
            masked
        );
        let (frame, used) = decode_frame(&masked).unwrap().unwrap();
        assert_eq!((used, frame.payload.as_slice()), (11, &b"Hello"[..]));
        assert!(frame.fin && frame.masked && frame.opcode == OP_TEXT);
        assert_eq!(
            encode_frame(OP_TEXT, b"Hello", None),
            [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]
        );
    }

    #[test]
    fn frame_roundtrip_all_length_classes() {
        for len in [0, 1, 125, 126, 127, 65_535, 65_536, 70_000] {
            let payload: Vec<u8> = (0..len).map(|i| i as u8).collect();
            for mask in [None, Some([1, 2, 3, 4])] {
                let enc = encode_frame(OP_TEXT, &payload, mask);
                assert_eq!(decode_frame(&enc[..enc.len() - 1]).unwrap(), None);
                let (f, used) = decode_frame(&enc).unwrap().unwrap();
                assert_eq!((used, f.payload), (enc.len(), payload.clone()));
            }
        }
    }

    #[test]
    fn decode_rejects_bad_frames() {
        assert_eq!(decode_frame(&[]).unwrap(), None);
        assert!(decode_frame(&[0xC1, 0x00]).is_err()); // RSV1
        assert!(decode_frame(&[0x09, 0x00]).is_err()); // fragmented ping
        let mut huge = vec![0x81, 127];
        huge.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(decode_frame(&huge).is_err());
    }

    #[test]
    fn upgrade_response_is_validated() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let good = "HTTP/1.1 101 Switching Protocols\r\nupgrade: WebSocket\r\n\
                    connection: keep-alive, Upgrade\r\n\
                    sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        assert!(check_upgrade(good, key).is_ok());
        assert!(check_upgrade(good, "other").is_err());
        assert!(check_upgrade("HTTP/1.1 403 Forbidden\r\n\r\n", key).is_err());
    }

    #[test]
    fn session_authenticates_and_requests() {
        let (port, join) = mock_obs("hunter2", |kind, data| match kind {
            "Echo" => Ok(data.clone()),
            _ => Err(604),
        });
        let mut ws = ObsWs::connect("127.0.0.1", port, Some("hunter2")).unwrap();
        assert!(ws.is_alive());
        assert_eq!(ws.request("Echo", json!({"a": 1})).unwrap()["a"], 1);
        assert!(matches!(
            ws.request("Nope", Value::Null),
            Err(WsError::Request { code: 604, .. })
        ));
        assert!(ws.request("Echo", json!({"b": 2})).is_ok());
        drop(ws);
        assert_eq!(join.join().unwrap(), ["Echo", "Nope", "Echo"]);
    }

    pub(crate) fn event(kind: &str, data: Value) -> Value {
        json!({"eventType": kind, "eventIntent": EVENT_SUB_OUTPUTS, "eventData": data})
    }

    fn rec_event(state: &str, active: bool, path: &str) -> Value {
        event(
            "RecordStateChanged",
            json!({"outputActive": active, "outputState": state, "outputPath": path}),
        )
    }

    #[test]
    fn parses_output_events() {
        let saved = event(
            "ReplayBufferSaved",
            json!({"savedReplayPath": "C:/v/Replay 1.mkv"}),
        );
        assert_eq!(
            parse_event(&saved),
            Some(ObsOutputEvent::ReplaySaved {
                path: "C:/v/Replay 1.mkv".into()
            })
        );
        let rec = |state, active, path| parse_event(&rec_event(state, active, path));
        assert_eq!(
            rec(STARTED, true, ""),
            Some(ObsOutputEvent::RecordingStarted)
        );
        assert_eq!(rec("OBS_WEBSOCKET_OUTPUT_STOPPING", true, ""), None);
        assert_eq!(rec(STOPPED, false, ""), None);
        assert_eq!(
            rec(STOPPED, false, "C:/v/a.mp4"),
            Some(ObsOutputEvent::RecordingStopped {
                path: "C:/v/a.mp4".into()
            })
        );
        let rb = |state: &str, active: bool| {
            parse_event(&event(
                "ReplayBufferStateChanged",
                json!({"outputActive": active, "outputState": state}),
            ))
        };
        assert_eq!(
            rb(STARTED, true),
            Some(ObsOutputEvent::ReplayBufferState(true))
        );
        assert_eq!(
            rb(STOPPED, false),
            Some(ObsOutputEvent::ReplayBufferState(false))
        );
        assert_eq!(rb("OBS_WEBSOCKET_OUTPUT_STARTING", false), None);
        assert_eq!(parse_event(&event("SceneCreated", json!({}))), None);
        assert_eq!(parse_event(&json!({})), None);
    }

    #[test]
    fn events_are_captured_while_waiting_and_drained() {
        let (port, join) = mock_obs("p", |kind, _| match kind {
            "Save" => Ok(json!({"__events": [
                event("ReplayBufferSaved", json!({"savedReplayPath": "C:/r/Replay.mkv"})),
                rec_event(STARTED, true, ""),
                event("CurrentProgramSceneChanged", json!({"sceneName": "x"})),
            ]})),
            "Stop" => Ok(json!({"__events": [rec_event(STOPPED, false, "C:/r/a.mkv")]})),
            _ => Ok(json!({})),
        });
        let mut ws = ObsWs::connect("127.0.0.1", port, Some("p")).unwrap();
        assert!(ws.drain_events().is_empty());
        ws.request("Save", Value::Null).unwrap();
        assert_eq!(
            ws.drain_events(),
            [
                ObsOutputEvent::ReplaySaved {
                    path: "C:/r/Replay.mkv".into()
                },
                ObsOutputEvent::RecordingStarted
            ]
        );
        assert!(ws.drain_events().is_empty());
        ws.request("Stop", Value::Null).unwrap();
        assert_eq!(
            ws.drain_events(),
            [ObsOutputEvent::RecordingStopped {
                path: "C:/r/a.mkv".into()
            }]
        );
        assert!(ws.request("Other", Value::Null).is_ok());
        drop(ws);
        assert_eq!(join.join().unwrap(), ["Save", "Stop", "Other"]);
    }

    #[test]
    fn non_blocking_drain_keeps_partial_messages() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let mut ws = ObsWs::from_stream(client);
        let msg = json!({"op": 5, "d": event("ReplayBufferSaved",
            json!({"savedReplayPath": "C:/x/Replay 2.mp4"}))})
        .to_string();
        let (a, b) = msg.as_bytes().split_at(msg.len() / 2);
        let mut first = encode_frame(OP_TEXT, a, None);
        first[0] &= 0x7F;
        server.write_all(&first).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        assert!(
            ws.drain_events().is_empty(),
            "half a message yields nothing"
        );
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "drain must not block"
        );
        server.write_all(&encode_frame(OP_CONT, b, None)).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        let mut got = Vec::new();
        while got.is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            got = ws.drain_events();
        }
        assert_eq!(
            got,
            [ObsOutputEvent::ReplaySaved {
                path: "C:/x/Replay 2.mp4".into()
            }]
        );
    }

    #[test]
    fn not_ready_is_retried() {
        let mut calls = 0;
        let (port, join) = mock_obs("p", move |_, _| {
            calls += 1;
            if calls < 2 {
                Err(STATUS_NOT_READY)
            } else {
                Ok(json!({}))
            }
        });
        let mut ws = ObsWs::connect("127.0.0.1", port, Some("p")).unwrap();
        assert!(ws.request("X", Value::Null).is_ok());
        drop(ws);
        assert_eq!(join.join().unwrap().len(), 2);
    }

    #[test]
    fn bad_password_is_auth_error_without_leak() {
        let (port, _join) = mock_obs("right", |_, _| Ok(Value::Null));
        let err = ObsWs::connect("127.0.0.1", port, Some("wrong-secret"))
            .err()
            .unwrap();
        assert!(matches!(err, WsError::Auth(_)));
        assert!(!format!("{err} {err:?}").contains("wrong-secret"));

        let (port, _join) = mock_obs("right", |_, _| Ok(Value::Null));
        let err = ObsWs::connect("127.0.0.1", port, None).err().unwrap();
        assert!(matches!(err, WsError::Auth(_)));
    }
}
