//! Wire protocol: the ALPNs and their messages.
//!
//! Every message header is a length-prefixed JSON frame: a big-endian `u32` byte length, then
//! that many bytes of UTF-8 JSON, at most [`MAX_HEADER`]. What follows a header (raw bodies,
//! WebSocket frames, raw TCP) is described per ALPN in the submodules.
//!
//! Nobody's app updates by itself, so versions mix: every one works with v1, the first public
//! release, both ways (`tests/compat.rs`, which can't catch a changed meaning). So this only
//! ever grows:
//!
//! - **New fields are optional** (`#[serde(default)]`); leaving one out means what v1 does. Never
//!   rename, remove or retype a field, or change what it means. Never `deny_unknown_fields`.
//! - **New message types and enum values only go to an app that knows them.** Only control
//!   ignores unknown message types; anything else fails the request, and a bad known control
//!   message ends the connection. A reply has them only if the request showed the asker knows
//!   them.
//! - **Ask for features, not versions.** The first that needs it adds `PeerState.features:
//!   Vec<String>`; missing means v1. `appVersion` is only for display. Without a feature, hide it
//!   or say they need to update; never fall back to looser access.
//! - **The host enforces access** by its own version's rules; a friend's app never does.
//! - **What adding can't do** takes a new ALPN beside the old one, which stays served; the newest
//!   both know wins. Drop one only for a security hole, and then say an update is needed.
//! - Short codes, links, the check number and size limits are protocol too.

pub mod control;
pub mod meet;
pub mod pair;
pub mod t3;
pub mod tunnel;

use std::io;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Asking by a code, to be friends or to join a session. The only ALPN unknown
/// peers may use, and only while an invite is open or a session is live.
pub const PAIR_ALPN: &[u8] = b"coop/pair/1";
/// Short invite codes: served only by an inviter's short-lived meeting endpoint (see
/// [`meet`]), never by the node's own.
pub const MEET_ALPN: &[u8] = b"coop-for-t3code/meet/1";
/// Long-lived per-friend control stream.
pub const CONTROL_ALPN: &[u8] = b"coop/control/1";
/// T3 Code HTTP + WebSocket proxy streams, guest to host.
pub const T3_ALPN: &[u8] = b"coop/t3/1";
/// Dev-server TCP tunnels, guest to host.
pub const TUNNEL_ALPN: &[u8] = b"coop/tunnel/1";

/// Largest JSON header accepted.
pub const MAX_HEADER: usize = 64 * 1024;

/// Writes `value` as one length-prefixed JSON frame.
pub async fn write_frame<T: Serialize>(
    to: &mut (impl AsyncWrite + Unpin),
    value: &T,
) -> io::Result<()> {
    let json = serde_json::to_vec(value)?;
    if json.len() > MAX_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("frame of {} bytes exceeds {MAX_HEADER}", json.len()),
        ));
    }
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&(json.len() as u32).to_be_bytes());
    buf.extend_from_slice(&json);
    to.write_all(&buf).await
}

/// Reads one length-prefixed JSON frame; the stream ending first is an error.
pub async fn read_frame<T: DeserializeOwned>(from: &mut (impl AsyncRead + Unpin)) -> io::Result<T> {
    read_frame_or_end(from)
        .await?
        .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

/// Reads one length-prefixed JSON frame, or `None` if the stream ended cleanly before it.
pub async fn read_frame_or_end<T: DeserializeOwned>(
    from: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<T>> {
    let Some(len) = read_len(from).await? else {
        return Ok(None);
    };
    let len = len as usize;
    if len > MAX_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes exceeds {MAX_HEADER}"),
        ));
    }
    let mut json = vec![0; len];
    from.read_exact(&mut json).await?;
    Ok(Some(serde_json::from_slice(&json)?))
}

/// 32-byte secrets as unpadded base64url strings, for `#[serde(with = "b64")]`.
mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(text)
            .map_err(serde::de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 32 bytes"))
    }
}

/// Reads a big-endian `u32`, or `None` on a clean end of stream before its first byte.
async fn read_len(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<u32>> {
    let mut len = [0u8; 4];
    if from.read(&mut len[..1]).await? == 0 {
        return Ok(None);
    }
    from.read_exact(&mut len[1..]).await?;
    Ok(Some(u32::from_be_bytes(len)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Msg {
        a: u32,
        b: String,
    }

    #[tokio::test]
    async fn frames_round_trip_then_end() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let msg = Msg {
            a: 7,
            b: "x".into(),
        };
        write_frame(&mut a, &msg).await.unwrap();
        write_frame(&mut a, &msg).await.unwrap();
        drop(a);
        assert_eq!(read_frame::<Msg>(&mut b).await.unwrap(), msg);
        assert_eq!(read_frame_or_end::<Msg>(&mut b).await.unwrap(), Some(msg));
        assert_eq!(read_frame_or_end::<Msg>(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn rejects_oversized_frames() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let big = Msg {
            a: 0,
            b: "x".repeat(MAX_HEADER),
        };
        assert!(write_frame(&mut a, &big).await.is_err());
        a.write_all(&(MAX_HEADER as u32 + 1).to_be_bytes())
            .await
            .unwrap();
        let err = read_frame::<Msg>(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn truncated_frame_is_an_error() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        a.write_all(&10u32.to_be_bytes()).await.unwrap();
        a.write_all(b"{}").await.unwrap();
        drop(a);
        assert!(read_frame_or_end::<Msg>(&mut b).await.is_err());
    }
}
