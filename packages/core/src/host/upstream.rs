//! The host's own T3 Code server, reached with this app's session (never a friend's
//! credentials): plain requests and WebSockets. When T3 Code turns the session down and
//! `/api/auth/session` confirms it is no longer valid (the user revoked it), it is renewed once
//! through [`T3Local`], which also bounds how often that happens.

use std::time::Duration;

use anyhow::{Context, anyhow};
use bytes::Bytes;
use coop_policy::http::plain_path;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::{Position, Url};

use crate::t3local::T3Local;
use crate::wire::t3::MAX_WS_FRAME;

pub(super) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A socket handshake on loopback that takes this long is a server that is not answering.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub(super) enum UpstreamError {
    /// T3 Code is not running, not answering, or refuses this app's session.
    #[error("T3 Code is unavailable: {0:#}")]
    Unavailable(anyhow::Error),
    /// The target would not reach T3 Code exactly as judged.
    #[error("refused target {0:?}")]
    Target(String),
    /// T3 Code answered a WebSocket handshake with this status instead of upgrading.
    #[error("T3 Code refused the WebSocket with {0}")]
    Refused(StatusCode),
}

type Result<T> = std::result::Result<T, UpstreamError>;

fn unavailable(error: impl Into<anyhow::Error>) -> UpstreamError {
    UpstreamError::Unavailable(error.into())
}

pub(super) struct Upstream {
    t3: T3Local,
}

impl Upstream {
    pub(super) fn new(t3: T3Local) -> Self {
        Self { t3 }
    }

    /// `target` with this app's session; `body` is buffered so the request can be repeated
    /// with a renewed session.
    pub(super) async fn send_with_session(
        &self,
        method: &Method,
        target: &str,
        headers: &HeaderMap,
        body: Bytes,
    ) -> Result<reqwest::Response> {
        let url = self.url(target)?;
        let send = |token: String| {
            let request = self
                .t3
                .http()
                .request(method.clone(), url.clone())
                .headers(headers.clone())
                .body(body.clone());
            async move {
                request
                    .header(AUTHORIZATION, bearer(&token)?)
                    .send()
                    .await
                    .map_err(unavailable)
            }
        };
        let token = self.token().await?;
        let response = send(token.clone()).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        match self.renewed(&token).await? {
            Some(token) => send(token).await,
            None => Ok(response),
        }
    }

    /// `target` without any credential: routes whose URL is their own token.
    pub(super) async fn send_bare(
        &self,
        method: &Method,
        target: &str,
        headers: &HeaderMap,
        body: reqwest::Body,
    ) -> Result<reqwest::Response> {
        self.t3
            .http()
            .request(method.clone(), self.url(target)?)
            .headers(headers.clone())
            .body(body)
            .send()
            .await
            .map_err(unavailable)
    }

    /// A WebSocket at `target` with this app's session.
    pub(super) async fn websocket(&self, target: &str) -> Result<Socket> {
        let mut url = self.url(target)?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|()| UpstreamError::Target(target.to_owned()))?;
        let mut token = self.token().await?;
        let mut renewed = false;
        loop {
            let mut request = url
                .as_str()
                .into_client_request()
                .map_err(|_| UpstreamError::Target(target.to_owned()))?;
            if request.uri().path_and_query().map(|p| p.as_str()) != Some(target) {
                return Err(UpstreamError::Target(target.to_owned()));
            }
            request.headers_mut().insert(AUTHORIZATION, bearer(&token)?);
            let config = tungstenite::protocol::WebSocketConfig::default()
                .max_message_size(Some(MAX_WS_FRAME))
                .max_frame_size(Some(MAX_WS_FRAME));
            let connect =
                tokio_tungstenite::connect_async_with_config(request, Some(config), false);
            let status = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connect).await {
                Err(_) => return Err(unavailable(anyhow!("WebSocket handshake timed out"))),
                Ok(Ok((socket, _))) => return Ok(socket),
                Ok(Err(tungstenite::Error::Http(response))) => response.status(),
                Ok(Err(error)) => return Err(unavailable(error)),
            };
            if status != StatusCode::UNAUTHORIZED || renewed {
                return Err(UpstreamError::Refused(status));
            }
            token = self
                .renewed(&token)
                .await?
                .ok_or(UpstreamError::Refused(status))?;
            renewed = true;
        }
    }

    fn url(&self, target: &str) -> Result<Url> {
        let origin = self.t3.origin().map_err(unavailable)?;
        exact_url(&origin, target).ok_or_else(|| UpstreamError::Target(target.to_owned()))
    }

    async fn token(&self) -> Result<String> {
        self.t3.session_token().await.map_err(unavailable)
    }

    /// A new session if T3 Code confirms `rejected` is no longer valid; `None` when it still is
    /// (whatever was turned down, it was not the session).
    async fn renewed(&self, rejected: &str) -> Result<Option<String>> {
        let state = self.t3.session_state(rejected).await.map_err(unavailable)?;
        if state.authenticated {
            return Ok(None);
        }
        tracing::info!("T3 Code no longer accepts this app's session; issuing a new one");
        self.t3
            .renew_session_token(rejected)
            .await
            .context("renewing the T3 Code session")
            .map(Some)
            .map_err(unavailable)
    }
}

fn bearer(token: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| unavailable(anyhow!("the T3 Code session token is not a header value")))
}

/// `origin` + `target`, unless the URL would send anything but `target` byte for byte: the
/// policy judged that exact path, and a URL parser normalizing it (dot segments, encodings)
/// would reach a different one.
fn exact_url(origin: &str, target: &str) -> Option<Url> {
    let path = target.split_once('?').map_or(target, |(path, _)| path);
    if !plain_path(path) {
        return None;
    }
    let url = Url::parse(&format!("{}{target}", origin.trim_end_matches('/'))).ok()?;
    (&url[Position::BeforePath..Position::AfterQuery] == target).then_some(url)
}

/// Request headers, as names and values that are valid HTTP.
pub(super) fn header_map<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> HeaderMap {
    headers
        .into_iter()
        .filter_map(|(name, value)| {
            Some((
                HeaderName::try_from(name).ok()?,
                HeaderValue::try_from(value).ok()?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "http://127.0.0.1:3773";

    #[test]
    fn urls_carry_the_judged_target_exactly() {
        for target in [
            "/api/orchestration/shell",
            "/ws?",
            "/ws?orchestrationProtocol=2&clientCapabilities=a%20b",
            "/api/orchestration/threads/t%20x/bounded?deferWork=1",
        ] {
            let url = exact_url(ORIGIN, target).unwrap();
            assert_eq!(&url[Position::BeforePath..Position::AfterQuery], target);
        }
        assert!(exact_url("http://127.0.0.1:3773/", "/api/x").is_some());
    }

    #[test]
    fn targets_a_parser_would_rewrite_are_refused() {
        for target in [
            "/api/./x",
            "/api/../x",
            "/api/%2e%2E/x",
            "/api//x",
            "/api/a%2Fb",
            "/api\\x",
            "api/x",
            "/api/{x}",
            "/api/x y",
            "/api/x#y",
        ] {
            assert!(exact_url(ORIGIN, target).is_none(), "{target}");
        }
    }

    #[test]
    fn websocket_requests_keep_the_target() {
        let mut url = exact_url(ORIGIN, "/ws?orchestrationProtocol=2").unwrap();
        url.set_scheme("ws").unwrap();
        let request = url.as_str().into_client_request().unwrap();
        assert_eq!(
            request.uri().path_and_query().unwrap().as_str(),
            "/ws?orchestrationProtocol=2"
        );
    }
}
