//! Effect RPC's JSON wire format on T3 Code's `/ws` (`RpcSerialization.layerJson`).
//!
//! Client → server: `Request {id, tag, payload, headers}`, `Ack {requestId}` after each chunk it
//! consumed, `Interrupt {requestId}`, `Ping`, `Eof`. Server → client: `Chunk {requestId, values}`
//! for streams, `Exit {requestId, exit}` ending every request, `Pong`, `Defect`,
//! `ClientProtocolError`. A frame holds one message or an array of them. Ids are whatever the
//! sender chose (T3's client counts up from 0) and are echoed with their JSON type.
//!
//! T3 reads frames with `JSON.parse`, so a number id is a double there: two integers above 2^53
//! are one id to T3. Numbers are only accepted as safe integers, which read the same on both
//! sides; the session still gives T3 ids of its own (see `Session`).

use crate::policy::Denial;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// The largest frame from a friend the proxy reads and judges. T3 Code's largest requests a
/// friend may make are a message (`PROVIDER_SEND_TURN_MAX_INPUT_CHARS`, 120k characters, at
/// most 720 kB escaped) with its composer context (`COMPOSER_CONTEXT_MAX_SERIALIZED_CHARS`, 16M
/// characters of JSON: 16 MB when ASCII). Images and files travel on the streamed upload route
/// once the client knows the server config; it inlines images as data URLs
/// (`assets.persistChatAttachments`, up to 80 MB) only where it does not upload, as when editing
/// a queued message. A larger request is refused with an answer
/// ([`super::Session::on_oversized_client_frame`]), not a closed socket.
pub const MAX_CLIENT_FRAME_BYTES: usize = 20 << 20;
/// How much of a frame over [`MAX_CLIENT_FRAME_BYTES`] is read to find the request it holds.
pub const OVERSIZED_PREFIX_BYTES: usize = 1024;
const MAX_MESSAGES_PER_FRAME: usize = 1024;
const MAX_STRING_ID_BYTES: usize = 128;
/// JavaScript's `Number.MAX_SAFE_INTEGER`.
pub const MAX_SAFE_ID: u64 = (1 << 53) - 1;

/// What a friend sees of a failure T3 does not explain to them in a form they need.
pub(crate) const GENERIC_FAILURE: &str = "The host's T3 Code could not complete this request.";

/// T3's `socketFrameParts`: a frame longer than one part goes as parts, each but the last
/// prefixed with a record separator, for clients that asked with `?frameParts=1`.
const PART_PREFIX: char = '\u{1e}';
const PART_BYTES: usize = 48 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RequestId {
    Number(u64),
    Text(String),
}

impl RequestId {
    fn parse(value: &Value) -> Option<RequestId> {
        match value {
            Value::Number(n) => n
                .as_u64()
                .filter(|n| *n <= MAX_SAFE_ID)
                .map(RequestId::Number),
            Value::String(s) if !s.is_empty() && s.len() <= MAX_STRING_ID_BYTES => {
                Some(RequestId::Text(s.clone()))
            }
            _ => None,
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            RequestId::Number(n) => json!(n),
            RequestId::Text(s) => json!(s),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: RequestId,
    pub tag: String,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClientMessage {
    Request(Request),
    Ack(RequestId),
    Interrupt(RequestId),
    Ping,
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ServerMessage {
    Chunk {
        id: RequestId,
        values: Vec<Value>,
    },
    Exit {
        id: RequestId,
        exit: Value,
    },
    Pong,
    /// Socket-level failures: they end every request in flight.
    Defect(Value),
    ProtocolError(Value),
}

/// The frame could not be understood; the socket must close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

fn messages(text: &str) -> Result<Vec<Value>, Malformed> {
    let messages = match serde_json::from_str::<Value>(text).map_err(|_| Malformed("not JSON"))? {
        Value::Array(items) => items,
        one => vec![one],
    };
    if messages.is_empty() || messages.len() > MAX_MESSAGES_PER_FRAME {
        return Err(Malformed("message count"));
    }
    Ok(messages)
}

fn request_id(message: &Value, key: &str) -> Result<RequestId, Malformed> {
    message
        .get(key)
        .and_then(RequestId::parse)
        .ok_or(Malformed("request id"))
}

pub fn parse_client_frame(text: &str) -> Result<Vec<ClientMessage>, Malformed> {
    if text.len() > MAX_CLIENT_FRAME_BYTES {
        return Err(Malformed("frame too large"));
    }
    messages(text)?
        .into_iter()
        .map(|mut message| {
            Ok(match message["_tag"].as_str() {
                Some("Request") => ClientMessage::Request(Request {
                    id: request_id(&message, "id")?,
                    tag: message["tag"]
                        .as_str()
                        .ok_or(Malformed("request tag"))?
                        .to_owned(),
                    payload: message
                        .get_mut("payload")
                        .map(Value::take)
                        .unwrap_or(Value::Null),
                }),
                Some("Ack") => ClientMessage::Ack(request_id(&message, "requestId")?),
                Some("Interrupt") => ClientMessage::Interrupt(request_id(&message, "requestId")?),
                Some("Ping") => ClientMessage::Ping,
                Some("Eof") => ClientMessage::Eof,
                _ => return Err(Malformed("client message tag")),
            })
        })
        .collect()
}

/// The id of the request a frame too large to read opens with, from its first bytes: T3 Code's
/// client writes `_tag` and `id` ahead of the payload. `None` unless it starts that way.
pub(crate) fn oversized_request_id(prefix: &[u8]) -> Option<RequestId> {
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        // Cut inside a character: what comes before it.
        Err(error) => std::str::from_utf8(&prefix[..error.valid_up_to()]).ok()?,
    };
    let mut rest = text.trim_start().strip_prefix('{')?;
    let (mut tag, mut id) = (None, None);
    while tag.is_none() || id.is_none() {
        let (key, after) = leading::<String>(rest)?;
        let (value, after) = leading::<Value>(after.trim_start().strip_prefix(':')?)?;
        match key.as_str() {
            "_tag" if tag.is_none() => tag = Some(value),
            "id" if id.is_none() => id = Some(RequestId::parse(&value)?),
            _ => return None,
        }
        rest = after.trim_start().strip_prefix(',')?;
    }
    (tag? == "Request").then_some(id?)
}

/// The JSON value `text` starts with, and what follows it.
fn leading<T: DeserializeOwned>(text: &str) -> Option<(T, &str)> {
    let mut values = serde_json::Deserializer::from_str(text).into_iter::<T>();
    let value = values.next()?.ok()?;
    Some((value, &text[values.byte_offset()..]))
}

pub fn parse_server_frame(text: &str) -> Result<Vec<ServerMessage>, Malformed> {
    messages(text)?
        .into_iter()
        .map(|mut message| {
            Ok(match message["_tag"].as_str() {
                Some("Chunk") => ServerMessage::Chunk {
                    id: request_id(&message, "requestId")?,
                    values: match message["values"].take() {
                        Value::Array(values) => values,
                        _ => return Err(Malformed("chunk values")),
                    },
                },
                Some("Exit") => ServerMessage::Exit {
                    id: request_id(&message, "requestId")?,
                    exit: message["exit"].take(),
                },
                Some("Pong") => ServerMessage::Pong,
                Some("Defect") => ServerMessage::Defect(message),
                Some("ClientProtocolError") => ServerMessage::ProtocolError(message),
                _ => return Err(Malformed("server message tag")),
            })
        })
        .collect()
}

/// Rebuilt from the parsed fields only, under the proxy's own id: client headers and tracing
/// fields never reach T3.
pub fn request(id: &RequestId, request: &Request) -> Value {
    json!({"_tag": "Request", "id": id.to_json(), "tag": request.tag, "payload": request.payload, "headers": []})
}

pub fn ack(id: &RequestId) -> Value {
    json!({"_tag": "Ack", "requestId": id.to_json()})
}

pub fn interrupt(id: &RequestId) -> Value {
    json!({"_tag": "Interrupt", "requestId": id.to_json()})
}

pub fn chunk(id: &RequestId, values: Vec<Value>) -> Value {
    json!({"_tag": "Chunk", "requestId": id.to_json(), "values": values})
}

pub fn exit(id: &RequestId, exit: Value) -> Value {
    json!({"_tag": "Exit", "requestId": id.to_json(), "exit": exit})
}

pub fn exit_success(id: &RequestId, value: Value) -> Value {
    exit(id, json!({"_tag": "Success", "value": value}))
}

/// T3's `EnvironmentAuthorizationError`, which every RPC's error union includes.
pub fn exit_denied(id: &RequestId, denial: &Denial) -> Value {
    let mut error = Map::new();
    error.insert("_tag".into(), json!("EnvironmentAuthorizationError"));
    error.insert("message".into(), json!(denial.message));
    error.insert(
        "requiredScope".into(),
        json!(denial.permission.legacy().as_str()),
    );
    error.insert(
        "requiredPermission".into(),
        json!(denial.permission.as_str()),
    );
    exit(
        id,
        json!({"_tag": "Failure", "cause": [{"_tag": "Fail", "error": error}]}),
    )
}

pub fn pong() -> Value {
    json!({"_tag": "Pong"})
}

/// A socket-level defect without T3's detail.
pub fn defect() -> Value {
    json!({"_tag": "Defect", "defect": GENERIC_FAILURE})
}

pub fn is_success(exit: &Value) -> bool {
    exit["_tag"] == "Success"
}

/// Splits a frame for a client that reads parts, never inside a character.
pub fn split_frame(frame: String) -> Vec<String> {
    if frame.len() <= PART_BYTES {
        return vec![frame];
    }
    let mut parts = Vec::new();
    let mut part = String::from(PART_PREFIX);
    for c in frame.chars() {
        if part.len() + c.len_utf8() > PART_BYTES {
            parts.push(std::mem::replace(&mut part, String::from(PART_PREFIX)));
        }
        part.push(c);
    }
    // The last part carries no prefix: that is how the reader knows the frame is whole.
    parts.push(part.split_off(PART_PREFIX.len_utf8()));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;

    #[test]
    fn parses_single_and_batched_client_messages() {
        let one = parse_client_frame(r#"{"_tag":"Request","id":3,"tag":"server.probe","payload":{},"headers":[["x","y"]],"traceId":"t"}"#).unwrap();
        assert_eq!(
            one,
            vec![ClientMessage::Request(Request {
                id: RequestId::Number(3),
                tag: "server.probe".into(),
                payload: json!({})
            })]
        );
        let batch = parse_client_frame(r#"[{"_tag":"Ack","requestId":"a"},{"_tag":"Ping"},{"_tag":"Interrupt","requestId":1},{"_tag":"Eof"}]"#).unwrap();
        assert_eq!(
            batch,
            vec![
                ClientMessage::Ack(RequestId::Text("a".into())),
                ClientMessage::Ping,
                ClientMessage::Interrupt(RequestId::Number(1)),
                ClientMessage::Eof
            ]
        );
    }

    #[test]
    fn rejects_malformed_client_frames() {
        for bad in [
            "",
            "nope",
            "[]",
            r#"{"_tag":"Request","id":-1,"tag":"x"}"#,
            r#"{"_tag":"Request","id":1.5,"tag":"x"}"#,
            r#"{"_tag":"Request","id":"","tag":"x"}"#,
            r#"{"_tag":"Request","id":{},"tag":"x"}"#,
            r#"{"_tag":"Request","id":1}"#,
            r#"{"_tag":"Request","id":1,"tag":5}"#,
            r#"{"_tag":"Ack"}"#,
            r#"{"_tag":"Whatever"}"#,
            r#"{"id":1}"#,
            "\u{1e}{\"_tag\":\"Ping\"}",
        ] {
            assert!(parse_client_frame(bad).is_err(), "{bad:?}");
        }
        let long_id = format!(
            r#"{{"_tag":"Request","id":"{}","tag":"x"}}"#,
            "i".repeat(129)
        );
        assert!(parse_client_frame(&long_id).is_err());
        let many = format!("[{}]", vec![r#"{"_tag":"Ping"}"#; 1025].join(","));
        assert!(parse_client_frame(&many).is_err());
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(parse_client_frame(&deep).is_err());
    }

    #[test]
    fn oversized_requests_are_known_by_their_first_bytes() {
        let big = |head: &str| format!("{head}{}", "x".repeat(4096));
        let id = |text: &str| oversized_request_id(&text.as_bytes()[..OVERSIZED_PREFIX_BYTES]);
        assert_eq!(
            id(&big(
                r#"{"_tag":"Request","id":"7","tag":"assets.persistChatAttachments","payload":{"a":""#
            )),
            Some(RequestId::Text("7".into()))
        );
        assert_eq!(
            id(&big(
                r#" { "_tag" : "Request" , "id" : 12 , "tag": "x", "payload": ""#
            )),
            Some(RequestId::Number(12))
        );
        for refused in [
            big(r#"{"_tag":"Ack","id":1,"#),
            big(r#"{"id":1,"payload":""#),
            big(r#"{"_tag":"Request","payload":""#),
            big(r#"{"_tag":"Request","id":1.5,"#),
            big(r#"[{"_tag":"Request","id":1,"#),
            big("xxxx"),
        ] {
            assert_eq!(id(&refused), None, "{}", &refused[..40]);
        }
        // Cut inside a character.
        assert_eq!(
            oversized_request_id("{\"_tag\":\"é".as_bytes().split_last().unwrap().1),
            None
        );
    }

    #[test]
    fn parses_server_messages() {
        let frame = r#"[{"_tag":"Chunk","requestId":2,"values":[1,2]},{"_tag":"Exit","requestId":"s","exit":{"_tag":"Success","value":null}},{"_tag":"Pong"}]"#;
        let parsed = parse_server_frame(frame).unwrap();
        assert_eq!(
            parsed[0],
            ServerMessage::Chunk {
                id: RequestId::Number(2),
                values: vec![json!(1), json!(2)]
            }
        );
        assert!(
            matches!(&parsed[1], ServerMessage::Exit { id: RequestId::Text(s), exit } if s == "s" && is_success(exit))
        );
        assert_eq!(parsed[2], ServerMessage::Pong);
        assert!(parse_server_frame(r#"{"_tag":"Chunk","requestId":1,"values":{}}"#).is_err());
        assert!(parse_server_frame("\u{1e}partial").is_err());
    }

    #[test]
    fn denial_is_a_decodable_authorization_failure() {
        let frame = exit_denied(&RequestId::Number(7), &Denial::path(Scope::FilesystemRead));
        assert_eq!(frame["requestId"], 7);
        let error = &frame["exit"]["cause"][0];
        assert_eq!(error["_tag"], "Fail");
        assert_eq!(error["error"]["_tag"], "EnvironmentAuthorizationError");
        assert_eq!(error["error"]["requiredScope"], "orchestration:read");
        assert_eq!(error["error"]["requiredPermission"], "filesystem:read");
    }

    #[test]
    fn rebuilt_requests_drop_client_headers() {
        let req = Request {
            id: RequestId::Text("x".into()),
            tag: "t".into(),
            payload: json!({"a": 1}),
        };
        assert_eq!(
            request(&RequestId::Number(4), &req),
            json!({"_tag": "Request", "id": 4, "tag": "t", "payload": {"a": 1}, "headers": []})
        );
    }

    #[test]
    fn number_ids_must_read_the_same_in_javascript() {
        let id = |raw: &str| {
            parse_client_frame(&format!(r#"{{"_tag":"Ack","requestId":{raw}}}"#))
                .map(|m| m[0].clone())
        };
        assert_eq!(
            id("9007199254740991"),
            Ok(ClientMessage::Ack(RequestId::Number(MAX_SAFE_ID)))
        );
        for unsafe_id in [
            "9007199254740992",
            "9007199254740993",
            "18446744073709551615",
            "1e3",
            "-0",
            "1.0",
        ] {
            assert!(id(unsafe_id).is_err(), "{unsafe_id}");
        }
    }

    #[test]
    fn split_frames_rejoin_to_the_original() {
        assert_eq!(split_frame("small".into()), vec!["small".to_owned()]);
        let big = format!("{{\"text\":\"{}\"}}", "é🚀x".repeat(40_000));
        let parts = split_frame(big.clone());
        assert!(parts.len() > 1);
        let (last, rest) = parts.split_last().unwrap();
        assert!(!last.starts_with(PART_PREFIX));
        let mut joined = String::new();
        for part in rest {
            assert!(part.len() <= PART_BYTES);
            joined.push_str(part.strip_prefix(PART_PREFIX).unwrap());
        }
        joined.push_str(last);
        assert_eq!(joined, big);
    }
}
