//! One friend HTTP request: judged by [`coop_policy::http::decide`], answered here or forwarded
//! to T3 Code. Answers the policy rewrites are buffered (bounded, a few per friend at once);
//! everything else streams. An answer still flowing when the friend's grant narrows is cut.
//! Agents' tool calls go to [`super::mcp`]; a request the agent link sent reaches nothing else.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use coop_policy::http::{Credential, HttpDecision, ResponseRewrite, decide, rewrite_response};
use coop_policy::{Grant, Identity};
use futures_util::{StreamExt, stream};
use iroh::endpoint::{ReadToEndError, RecvStream, SendStream, VarInt};
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::friends::Friend;
use super::upstream::{UpstreamError, header_map};
use super::{HostProxy, grant, mcp, narrowed, now_ms};
use crate::wire::t3::{
    AUTH_MARKER, Access, Headers, REQUEST_HEADERS, RESPONSE_HEADERS, T3Response,
};
use crate::wire::write_frame;

/// Request bodies sent with the host's session are buffered (to repeat them with a renewed
/// session); the routes that carry one take tiny ones.
const MAX_SESSION_REQUEST_BODY: usize = 1 << 20;
/// Answers rewritten here are buffered; shell snapshots can run to several MB.
const MAX_REWRITTEN_BODY: usize = 64 << 20;
const REWRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest piece of a body passed on at once.
const CHUNK: usize = 64 * 1024;

/// `friend`'s request for `method` `path_and_query`, its body following on `recv`.
pub(super) async fn serve(
    proxy: &HostProxy,
    friend: &Arc<Friend>,
    method: &str,
    path_and_query: &str,
    headers: &Headers,
    mut send: SendStream,
    recv: RecvStream,
) {
    // Subscribed before the grant is read, so no change slips past `narrowed`.
    let mut store = proxy.store.subscribe();
    let Some(grant) = grant::effective(&store.borrow_and_update(), friend.id()) else {
        return respond(&mut send, 503, Some(&unavailable_body())).await;
    };
    let (path, query) = split_target(path_and_query);
    let decision = {
        let (minted, method) = (friend.clone(), method.to_owned());
        let (path, query) = (path.to_owned(), query.to_owned());
        proxy
            .judge(grant.clone(), move |policy| {
                decide(policy, &minted.minted(), now_ms(), &method, &path, &query)
            })
            .await
    };
    let link = markers(headers).any(|marker| marker == Access::Link.marker());
    match decision {
        None => respond(&mut send, 503, Some(&unavailable_body())).await,
        // The agent link opens tool calls and nothing else, and nothing else opens them.
        Some(HttpDecision::Mcp) if marked(headers, Access::Link) => {
            mcp::serve(proxy, friend, store, grant, headers, send, recv).await
        }
        Some(HttpDecision::Mcp) => respond(&mut send, 401, Some(&unauthorized_body())).await,
        Some(_) if link => respond(&mut send, 401, Some(&unauthorized_body())).await,
        Some(HttpDecision::Respond { status, body }) => {
            respond(&mut send, status, body.as_ref()).await
        }
        Some(HttpDecision::WebSocket { .. }) => {
            respond(
                &mut send,
                400,
                Some(&json!({"error": "websocket_required"})),
            )
            .await
        }
        Some(HttpDecision::Forward {
            target,
            rewrite,
            credential,
        }) => {
            let request = Forward {
                proxy,
                friend,
                grant: &grant,
                method,
                headers,
                target: &target,
                rewrite,
                credential,
            };
            tokio::select! {
                () = request.run(&mut send, recv) => {}
                // Whatever is still flowing stops once the share no longer covers it.
                () = narrowed(store, friend.id(), grant.clone()) => {
                    let _ = send.reset(VarInt::from_u32(0));
                }
            }
        }
    }
}

/// A request the policy lets through to T3 Code.
struct Forward<'a> {
    proxy: &'a HostProxy,
    friend: &'a Arc<Friend>,
    grant: &'a Grant,
    method: &'a str,
    headers: &'a Headers,
    target: &'a str,
    rewrite: Option<ResponseRewrite>,
    credential: Credential,
}

impl Forward<'_> {
    async fn run(self, send: &mut SendStream, mut recv: RecvStream) {
        let Ok(method) = Method::from_bytes(self.method.as_bytes()) else {
            return respond(send, 400, None).await;
        };
        // Rewritten answers are read here, so they must come uncompressed; the rest pass through.
        let passes = |name: &str| {
            let name = name.to_ascii_lowercase();
            REQUEST_HEADERS.contains(&name.as_str())
                && (self.rewrite.is_none() || name != "accept-encoding")
        };
        let headers = header_map(
            self.headers
                .iter()
                .filter(|(name, _)| passes(name))
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        let upstream = &self.proxy.upstream;
        let sent = match self.credential {
            Credential::Host => {
                if !from_client(self.headers) {
                    return respond(send, 401, Some(&unauthorized_body())).await;
                }
                let body = match recv.read_to_end(MAX_SESSION_REQUEST_BODY).await {
                    Ok(body) => Bytes::from(body),
                    Err(ReadToEndError::TooLong) => return respond(send, 413, None).await,
                    Err(ReadToEndError::Read(_)) => return respond(send, 400, None).await,
                };
                upstream
                    .send_with_session(&method, self.target, &headers, body)
                    .await
            }
            Credential::None => {
                let body = stream::try_unfold(recv, |mut recv| async move {
                    Ok::<_, iroh::endpoint::ReadError>(
                        recv.read_chunk(CHUNK).await?.map(|chunk| (chunk, recv)),
                    )
                });
                let body = reqwest::Body::wrap_stream(body);
                upstream
                    .send_bare(&method, self.target, &headers, body)
                    .await
            }
        };
        let response = match sent {
            Ok(response) => response,
            Err(error) => return respond_upstream_error(send, error).await,
        };
        let status = response.status();
        let passes_as_is = status.is_success() || status == StatusCode::NOT_MODIFIED;
        let own = self.credential == Credential::None && self.rewrite.is_none();
        match self.rewrite {
            // Failures carry T3's own detail; the friend gets the status alone. URL-signed
            // routes are the friend's own, and pass as they are.
            _ if !passes_as_is && !own => respond(send, failure_status(status), None).await,
            None => stream_back(send, response).await,
            Some(rewrite) => self.rewrite_back(rewrite, send, response).await,
        }
    }

    async fn rewrite_back(
        &self,
        rewrite: ResponseRewrite,
        send: &mut SendStream,
        response: reqwest::Response,
    ) {
        let status = response.status().as_u16();
        let _turn = self.friend.rewrite().await;
        let read = read_bounded(response, MAX_REWRITTEN_BODY);
        let body = match tokio::time::timeout(REWRITE_TIMEOUT, read).await {
            Ok(Some(body)) => body,
            _ => return respond(send, 502, None).await,
        };
        let identity = self.proxy.identity(self.friend.id());
        let rewritten = self
            .proxy
            .judge(self.grant.clone(), move |policy| {
                rewritten(rewrite, policy, &identity, &body)
            })
            .await;
        match rewritten {
            Some(Ok(body)) => respond_json(send, status, body).await,
            Some(Err(status)) => respond(send, status, None).await,
            None => respond(send, 503, Some(&unavailable_body())).await,
        }
    }
}

/// `body` rewritten and serialized, or the status to answer instead.
fn rewritten(
    rewrite: ResponseRewrite,
    policy: &coop_policy::Policy,
    identity: &Identity,
    body: &[u8],
) -> Result<Vec<u8>, u16> {
    let mut body = serde_json::from_slice::<Value>(body).map_err(|_| 502u16)?;
    // The friend's own credential was checked by their guest proxy: a session T3 calls invalid
    // is the host's, and the friend must not take it for theirs.
    if rewrite == ResponseRewrite::AuthSession && body["authenticated"] != Value::Bool(true) {
        return Err(502);
    }
    rewrite_response(rewrite, policy, identity, &mut body);
    serde_json::to_vec(&body).map_err(|_| 502u16)
}

/// What the friend is told when T3 Code turns down a request made with the host's session. A
/// 401 is about the host's session, which survived renewal; their client must not read it as
/// its own.
fn failure_status(status: StatusCode) -> u16 {
    match status {
        StatusCode::UNAUTHORIZED => 502,
        status => status.as_u16(),
    }
}

async fn stream_back(send: &mut SendStream, response: reqwest::Response) {
    let head = T3Response::Http {
        status: response.status().as_u16(),
        headers: response_headers(response.headers()),
    };
    if write_frame(send, &head).await.is_err() {
        return;
    }
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let Ok(chunk) = chunk else {
            // A body cut short must not reach the friend as a complete one.
            let _ = send.reset(VarInt::from_u32(0));
            return;
        };
        if send.write_chunk(chunk).await.is_err() {
            return;
        }
    }
    let _ = send.finish();
}

/// The whole body, unless it is larger than `max` or breaks off.
pub(super) async fn read_bounded(response: reqwest::Response, max: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.ok()?;
        if body.len() + chunk.len() > max {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// Whether the guest proxy says its own T3 Code client sent this (see [`Access`]); a peer that
/// says anything else, or says it twice, gets no session.
pub(super) fn from_client(headers: &Headers) -> bool {
    marked(headers, Access::Client)
}

/// Whether the guest proxy says `access` let this in, and says nothing else.
fn marked(headers: &Headers, access: Access) -> bool {
    let mut markers = markers(headers);
    markers.next() == Some(access.marker()) && markers.next().is_none()
}

fn markers(headers: &Headers) -> impl Iterator<Item = &str> {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(AUTH_MARKER))
        .map(|(_, value)| value.as_str())
}

fn response_headers(headers: &HeaderMap) -> Headers {
    headers
        .iter()
        .filter(|(name, _)| RESPONSE_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect()
}

/// Answers for T3 Code when it could not be reached as judged.
pub(super) async fn respond_upstream_error(send: &mut SendStream, error: UpstreamError) {
    match error {
        UpstreamError::Target(_) => respond(send, 403, None).await,
        UpstreamError::Unavailable(error) => {
            tracing::debug!("{error:#}");
            respond(send, 503, Some(&unavailable_body())).await
        }
        // The friend's client asked for a protocol T3 Code does not speak.
        UpstreamError::Refused(StatusCode::UPGRADE_REQUIRED) => {
            respond(send, 426, Some(&json!({"error": "upgrade_required"}))).await
        }
        UpstreamError::Refused(status) => respond(send, failure_status(status), None).await,
    }
}

/// Answers the stream here: `status` with `body` as JSON, or no body.
pub(super) async fn respond(send: &mut SendStream, status: u16, body: Option<&Value>) {
    match body {
        Some(body) => respond_json(send, status, body.to_string().into_bytes()).await,
        None => answer(send, status, Vec::new(), None).await,
    }
}

pub(super) async fn respond_json(send: &mut SendStream, status: u16, body: Vec<u8>) {
    let headers = vec![("content-type".into(), "application/json".into())];
    answer(send, status, headers, Some(body)).await
}

async fn answer(send: &mut SendStream, status: u16, headers: Headers, body: Option<Vec<u8>>) {
    let answered = async {
        write_frame(send, &T3Response::Http { status, headers }).await?;
        if let Some(body) = body {
            send.write_all(&body).await?;
        }
        send.finish()?;
        anyhow::Ok(())
    };
    if let Err(error) = answered.await {
        tracing::debug!("answering a t3 stream: {error:#}");
    }
}

pub(super) fn busy_body() -> Value {
    json!({"error": "too_many_requests"})
}

pub(super) fn unauthorized_body() -> Value {
    json!({"error": "unauthorized"})
}

pub(super) fn unavailable_body() -> Value {
    json!({"error": "unavailable", "message": "T3 Code is not shared from this machine right now."})
}

/// Path and query (without its `?`), as received.
pub(super) fn split_target(path_and_query: &str) -> (&str, &str) {
    path_and_query
        .split_once('?')
        .unwrap_or((path_and_query, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_split_at_the_first_question_mark() {
        assert_eq!(split_target("/ws"), ("/ws", ""));
        assert_eq!(split_target("/ws?a=1?b"), ("/ws", "a=1?b"));
    }

    #[test]
    fn only_a_single_client_marker_earns_the_session() {
        let marked = |values: &[&str]| -> Headers {
            values
                .iter()
                .map(|value| ("X-Coop-Auth".to_owned(), (*value).to_owned()))
                .collect()
        };
        assert!(from_client(&marked(&["client"])));
        for refused in [
            &[][..],
            &["url-token"],
            &["none"],
            &["client", "client"],
            &["Client"],
        ] {
            assert!(!from_client(&marked(refused)), "{refused:?}");
        }
    }

    #[test]
    fn only_listed_response_headers_pass() {
        let headers = header_map([
            ("set-cookie", "session=host"),
            ("content-type", "application/json"),
            ("www-authenticate", "Bearer"),
            ("location", "http://elsewhere/"),
            ("x-powered-by", "t3"),
        ]);
        assert_eq!(
            response_headers(&headers),
            [("content-type".to_owned(), "application/json".to_owned())]
        );
    }
}
