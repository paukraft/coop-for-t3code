//! `coop/t3/1`: T3 Code HTTP and WebSocket traffic, guest proxy → host policy proxy. One QUIC
//! bi-stream per HTTP request or WebSocket connection:
//!
//! ```text
//! HTTP request
//!   guest → host: frame(T3Request::Http { method, pathAndQuery, headers })
//!                 raw request body bytes … FIN          (FIN right away if there is no body)
//!   host → guest: frame(T3Response::Http { status, headers })
//!                 raw response body bytes … FIN
//!
//! WebSocket
//!   guest → host: frame(T3Request::WsOpen { pathAndQuery, headers })
//!   host → guest: frame(T3Response::WsAccepted { headers })   then WebSocket frames both ways
//!             or: frame(T3Response::Http { status, headers }), raw body … FIN   (rejected)
//!   both ways:    ws_frame* … then FIN. A side sends Close before its FIN when it has a code.
//! ```
//!
//! `frame(..)` is a length-prefixed JSON header ([`super::write_frame`] /
//! [`super::read_frame`]). Headers are `[name, value]` pairs in order, duplicates allowed. Both
//! sides pass only the headers listed here: [`REQUEST_HEADERS`] on `Http` requests,
//! [`RESPONSE_HEADERS`] on answers, and on every request exactly one [`AUTH_MARKER`] (see
//! [`Access`]). A `WsOpen` carries the marker alone: the host opens its own socket upstream.
//! A host that cannot serve answers `Http { status: 503 }` (also for `WsOpen`).
//!
//! Agent tool calls ([`Access::Link`]) are `POST /mcp` requests whose body is one JSON-RPC
//! `tools/call` request, as T3's server sends it to a linked environment. The MCP session is the
//! guest proxy's own: `initialize` and notifications never cross. The host answers `200` with
//! the JSON-RPC response as `application/json` (a refusal is a tool result with `isError`),
//! having made the call in its own MCP session on its T3 Code.
//!
//! A WebSocket frame ([`write_ws_frame`] / [`read_ws_frame`]) is one opcode byte, a
//! big-endian `u32` payload length (at most [`MAX_WS_FRAME`]), then the payload:
//!
//! | opcode | frame  | payload                                                    |
//! |--------|--------|------------------------------------------------------------|
//! | 0      | text   | UTF-8                                                      |
//! | 1      | binary | bytes                                                      |
//! | 2      | ping   | bytes                                                      |
//! | 3      | pong   | bytes                                                      |
//! | 4      | close  | empty (no code), or `u16` BE code followed by UTF-8 reason |

use std::io;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Header name/value pairs, in order.
pub type Headers = Vec<(String, String)>;

/// Largest WebSocket payload accepted (T3 snapshots can be several MB).
pub const MAX_WS_FRAME: usize = 64 << 20;

/// Largest `POST /mcp` body either side reads: one tool call, whose biggest part is a message's
/// text (T3 takes 120,000 characters).
pub const MAX_MCP_REQUEST: usize = 1 << 20;

/// Request headers T3's server reads, passed on from T3 Code (lowercase). Credentials, cookies,
/// origins, tracing and the client's identity stay behind. `accept-encoding` goes only where the
/// host passes the answer on as it is.
pub const REQUEST_HEADERS: &[&str] = &[
    "accept",
    "accept-encoding",
    "content-type",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "range",
    "t3-mode-limit",
    "x-t3-orchestration-protocol",
];

/// Response headers T3 Code reads, or that keep what is served to what it is, passed back from
/// T3's server (lowercase). Cookies, redirects and CORS never cross.
pub const RESPONSE_HEADERS: &[&str] = &[
    "accept-ranges",
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-length",
    "content-range",
    "content-security-policy",
    "content-type",
    "etag",
    "expires",
    "last-modified",
    "retry-after",
    "vary",
    "x-content-type-options",
];

/// The request header that says how the guest proxy let a request in.
pub const AUTH_MARKER: &str = "x-coop-auth";

/// How the guest proxy let a request in, which decides what the host may forward it with.
///
/// | value       | let in by                                     | the host forwards it         |
/// |-------------|-----------------------------------------------|------------------------------|
/// | `client`    | T3 Code's client token, or a ticket bought with it | with its own T3 session |
/// | `url-token` | nothing: `GET`/`HEAD /api/assets/…`, `POST /api/attachments/upload/…`, whose URL carries T3's own signed token | without any credential |
/// | `none`      | nothing: `GET /.well-known/t3/environment`, which T3 serves to anyone | without any credential |
/// | `link`      | the agent link's token, held by the local T3 Code server for its agents | `POST /mcp` only, as a tool call in its own MCP session |
///
/// Anything on the guest's machine can make the `url-token` and `none` requests, so the host
/// must not lend them its session. The marker only narrows: `client` means the local T3 Code
/// asked, not more than the friend's policy allows; `link` likewise for its agents, and the two
/// never open each other's routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// T3 Code itself: its client token, or a ticket bought with it.
    Client,
    /// No credential; the URL carries T3's own signed token.
    UrlToken,
    /// No credential: the public environment descriptor.
    Public,
    /// T3 Code's server, for its agents: the token of its link to this environment.
    Link,
}

impl Access {
    /// The [`AUTH_MARKER`] value.
    pub fn marker(self) -> &'static str {
        match self {
            Access::Client => "client",
            Access::UrlToken => "url-token",
            Access::Public => "none",
            Access::Link => "link",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum T3Request {
    Http {
        method: String,
        path_and_query: String,
        headers: Headers,
    },
    WsOpen {
        path_and_query: String,
        headers: Headers,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum T3Response {
    /// An HTTP response, or the rejection of a `WsOpen`; a raw body follows until FIN.
    Http { status: u16, headers: Headers },
    /// The WebSocket is open; WebSocket frames follow.
    WsAccepted { headers: Headers },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Bytes),
    Ping(Bytes),
    Pong(Bytes),
    Close(Option<CloseFrame>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    pub code: u16,
    pub reason: String,
}

mod opcode {
    pub const TEXT: u8 = 0;
    pub const BINARY: u8 = 1;
    pub const PING: u8 = 2;
    pub const PONG: u8 = 3;
    pub const CLOSE: u8 = 4;
}

pub async fn write_ws_frame(to: &mut (impl AsyncWrite + Unpin), frame: &WsFrame) -> io::Result<()> {
    let close;
    let (op, payload): (u8, &[u8]) = match frame {
        WsFrame::Text(text) => (opcode::TEXT, text.as_bytes()),
        WsFrame::Binary(data) => (opcode::BINARY, data),
        WsFrame::Ping(data) => (opcode::PING, data),
        WsFrame::Pong(data) => (opcode::PONG, data),
        WsFrame::Close(None) => (opcode::CLOSE, &[]),
        WsFrame::Close(Some(CloseFrame { code, reason })) => {
            close = [&code.to_be_bytes()[..], reason.as_bytes()].concat();
            (opcode::CLOSE, &close)
        }
    };
    if payload.len() > MAX_WS_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "WebSocket frame of {} bytes exceeds {MAX_WS_FRAME}",
                payload.len()
            ),
        ));
    }
    let mut head = [0u8; 5];
    head[0] = op;
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    to.write_all(&head).await?;
    to.write_all(payload).await
}

/// Reads one WebSocket frame, or `None` once the sender finished the stream. The payload
/// buffer grows with what actually arrives, never with what the header claims.
pub async fn read_ws_frame(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<WsFrame>> {
    match read_ws_frame_head(from).await? {
        Some(head) => read_ws_frame_body(from, head).await.map(Some),
        None => Ok(None),
    }
}

/// A WebSocket frame's opcode and payload length, read ahead of its payload so a reader can
/// refuse or budget the payload before buffering any of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsFrameHead {
    op: u8,
    len: u32,
}

impl WsFrameHead {
    /// The payload length the frame announces.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_text(&self) -> bool {
        self.op == opcode::TEXT
    }
}

/// Reads a frame's head, or `None` once the sender finished the stream.
pub async fn read_ws_frame_head(
    from: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<WsFrameHead>> {
    let mut op = [0u8; 1];
    if from.read(&mut op).await? == 0 {
        return Ok(None);
    }
    let op = op[0];
    if op > opcode::CLOSE {
        return Err(invalid(format!("unknown WebSocket opcode {op}")));
    }
    let len = from.read_u32().await?;
    if len as usize > MAX_WS_FRAME {
        return Err(invalid(format!(
            "WebSocket frame of {len} bytes exceeds {MAX_WS_FRAME}"
        )));
    }
    Ok(Some(WsFrameHead { op, len }))
}

/// Reads the payload `head` announced. The buffer grows with what actually arrives.
pub async fn read_ws_frame_body(
    from: &mut (impl AsyncRead + Unpin),
    head: WsFrameHead,
) -> io::Result<WsFrame> {
    let WsFrameHead { op, len } = head;
    let mut payload = Vec::new();
    if from.take(len.into()).read_to_end(&mut payload).await? < len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|_| invalid("text is not UTF-8"));
    Ok(match op {
        opcode::TEXT => WsFrame::Text(text(payload)?),
        opcode::BINARY => WsFrame::Binary(payload.into()),
        opcode::PING => WsFrame::Ping(payload.into()),
        opcode::PONG => WsFrame::Pong(payload.into()),
        // Only close is left.
        _ if payload.is_empty() => WsFrame::Close(None),
        _ if payload.len() >= 2 => WsFrame::Close(Some(CloseFrame {
            code: u16::from_be_bytes([payload[0], payload[1]]),
            reason: text(payload[2..].to_vec())?,
        })),
        _ => return Err(invalid("close payload of 1 byte")),
    })
}

/// Reads at most `max` bytes of the payload `head` announced and drops the rest unbuffered.
pub async fn read_ws_frame_prefix(
    from: &mut (impl AsyncRead + Unpin),
    head: WsFrameHead,
    max: usize,
) -> io::Result<Vec<u8>> {
    let len = u64::from(head.len);
    let keep = len.min(max as u64);
    let mut prefix = Vec::new();
    let read = (&mut *from).take(keep).read_to_end(&mut prefix).await? as u64;
    let dropped =
        tokio::io::copy(&mut (&mut *from).take(len - keep), &mut tokio::io::sink()).await?;
    if read + dropped < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(prefix)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{read_frame, write_frame};
    use coop_policy::close_code;

    #[test]
    fn header_shapes() {
        let request = T3Request::Http {
            method: "GET".into(),
            path_and_query: "/api/x?y=1".into(),
            headers: vec![("accept".into(), "*/*".into())],
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "type": "http", "method": "GET", "pathAndQuery": "/api/x?y=1",
                "headers": [["accept", "*/*"]]
            })
        );
        let open = T3Request::WsOpen {
            path_and_query: "/ws".into(),
            headers: vec![],
        };
        assert_eq!(serde_json::to_value(&open).unwrap()["type"], "wsOpen");
        let accepted = T3Response::WsAccepted { headers: vec![] };
        assert_eq!(
            serde_json::to_value(&accepted).unwrap()["type"],
            "wsAccepted"
        );
    }

    #[tokio::test]
    async fn http_exchange_over_one_stream() {
        let (mut guest, mut host) = tokio::io::duplex(1 << 16);
        let request = T3Request::Http {
            method: "POST".into(),
            path_and_query: "/api/upload".into(),
            headers: vec![("content-type".into(), "text/plain".into())],
        };
        write_frame(&mut guest, &request).await.unwrap();
        guest.write_all(b"hello body").await.unwrap();
        guest.shutdown().await.unwrap();

        assert_eq!(read_frame::<T3Request>(&mut host).await.unwrap(), request);
        let mut body = Vec::new();
        host.read_to_end(&mut body).await.unwrap();
        assert_eq!(body, b"hello body");
    }

    #[tokio::test]
    async fn ws_frames_round_trip() {
        let frames = [
            WsFrame::Text("héllo".into()),
            WsFrame::Binary(Bytes::from_static(&[0, 1, 2])),
            WsFrame::Ping(Bytes::new()),
            WsFrame::Pong(Bytes::from_static(b"p")),
            WsFrame::Close(Some(CloseFrame {
                code: close_code::SERVICE_RESTART,
                reason: "grants changed".into(),
            })),
            WsFrame::Close(None),
        ];
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        for frame in &frames {
            write_ws_frame(&mut a, frame).await.unwrap();
        }
        drop(a);
        for frame in &frames {
            assert_eq!(read_ws_frame(&mut b).await.unwrap().as_ref(), Some(frame));
        }
        assert_eq!(read_ws_frame(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn ws_rejects_bad_frames() {
        for bytes in [
            &[9u8, 0, 0, 0, 0][..],
            &[opcode::TEXT, 0, 0, 0, 1, 0xff][..],
            &[opcode::CLOSE, 0, 0, 0, 1, 3][..],
            &[opcode::BINARY, 0xff, 0xff, 0xff, 0xff][..],
        ] {
            let (mut a, mut b) = tokio::io::duplex(64);
            a.write_all(bytes).await.unwrap();
            drop(a);
            let err = read_ws_frame(&mut b).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{bytes:?}");
        }
    }

    #[tokio::test]
    async fn ws_unknown_opcode_fails_before_the_length() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[9]).await.unwrap();
        // No length follows and the stream stays open: the opcode alone decides.
        let err = read_ws_frame(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn ws_truncated_frame_is_an_eof_error() {
        let (mut a, mut b) = tokio::io::duplex(64);
        // Claims the largest allowed payload, then ends after 3 bytes.
        a.write_all(&[opcode::BINARY]).await.unwrap();
        a.write_all(&(MAX_WS_FRAME as u32).to_be_bytes())
            .await
            .unwrap();
        a.write_all(b"abc").await.unwrap();
        drop(a);
        let err = read_ws_frame(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn a_frame_can_be_read_in_part() {
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        let long = WsFrame::Text("x".repeat(10_000));
        write_ws_frame(&mut a, &long).await.unwrap();
        write_ws_frame(&mut a, &WsFrame::Text("next".into()))
            .await
            .unwrap();
        drop(a);
        let head = read_ws_frame_head(&mut b).await.unwrap().unwrap();
        assert!(head.is_text() && head.len() == 10_000);
        let prefix = read_ws_frame_prefix(&mut b, head, 16).await.unwrap();
        assert_eq!(prefix, b"x".repeat(16));
        assert_eq!(
            read_ws_frame(&mut b).await.unwrap(),
            Some(WsFrame::Text("next".into()))
        );
    }

    #[tokio::test]
    async fn ws_oversized_frame_is_refused_from_its_header() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[opcode::TEXT]).await.unwrap();
        a.write_all(&(MAX_WS_FRAME as u32 + 1).to_be_bytes())
            .await
            .unwrap();
        let err = read_ws_frame(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let too_big = WsFrame::Binary(vec![0; MAX_WS_FRAME + 1].into());
        let err = write_ws_frame(&mut a, &too_big).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
