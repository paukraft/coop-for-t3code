//! Plain HTTP requests carried to the friend over `coop/t3/1`, streamed both ways. Headers
//! cross by allowlist in both directions: what T3's server reads goes to the friend, what T3
//! Code reads comes back, and nothing else (cookies, CORS, redirects, the client's identity).

use std::io;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, stream};
use iroh::endpoint::{RecvStream, SendStream, VarInt};

use super::auth::TICKET_PARAM;
use super::{Proxy, bad_gateway, is_json, unavailable};
use crate::wire::t3::{
    AUTH_MARKER, Access, Headers, REQUEST_HEADERS, RESPONSE_HEADERS, T3Request, T3Response,
};
use crate::wire::{read_frame, write_frame};

/// Largest piece of a response body read off the stream at once.
const CHUNK: usize = 64 * 1024;
/// How long the friend may take to start answering.
pub(super) const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Every friend response is a document from an opaque origin: it cannot act as `localhost`
/// (its storage, other local apps' cookies, this proxy as T3 Code). Scripts and the rest stay
/// as T3 gives its own HTML assets, and the frames T3 Code shows them in allow no more.
const SANDBOX: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";
/// Query parameters that stay here: the proxy's own credentials (its ticket and the DPoP proof
/// T3 Code sends along with it) and T3 Code's hashes of who is connecting.
const LOCAL_PARAMS: &[&str] = &[TICKET_PARAM, "dpop", "clientOwner", "clientDevice"];

pub(super) async fn http(proxy: &Proxy, access: Access, parts: Parts, body: Body) -> Response {
    match ask(proxy, access, &parts, body, ANSWER_TIMEOUT).await {
        Ok((status, headers, recv)) => response(status, &headers, recv),
        Err(unanswered) => unanswered.into_response(),
    }
}

/// The friend's whole answer, for what this proxy reads before passing it on (the descriptor,
/// agents' tool calls): `200` with a JSON body of at most `max` bytes, all of it within
/// `deadline`. Anything else is a bad gateway: a friend can neither stream without end nor
/// trickle forever into what reads it whole.
pub(super) async fn json_answer(
    proxy: &Proxy,
    access: Access,
    parts: &Parts,
    body: Body,
    max: usize,
    deadline: Duration,
) -> Result<Bytes, Unanswered> {
    let answered = async {
        let (status, headers, mut recv) = ask(proxy, access, parts, body, deadline).await?;
        let json = headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("content-type") && is_json(value));
        if status != StatusCode::OK.as_u16() || !json {
            return Err(Unanswered::Unusable("The friend did not answer with JSON."));
        }
        let body = recv.read_to_end(max).await;
        body.map(Bytes::from)
            .map_err(|_| Unanswered::Unusable("The friend's answer was too large or broke off."))
    };
    tokio::time::timeout(deadline, answered)
        .await
        .unwrap_or(Err(Unanswered::TimedOut))
}

/// Sends the request to the friend: their answer's status and headers, within `wait`, and its
/// body still on the stream.
async fn ask(
    proxy: &Proxy,
    access: Access,
    parts: &Parts,
    body: Body,
    wait: Duration,
) -> Result<(u16, Headers, RecvStream), Unanswered> {
    let Ok((mut send, mut recv)) = proxy.peer.open_t3().await else {
        return Err(Unanswered::Lost);
    };
    let request = T3Request::Http {
        method: parts.method.to_string(),
        path_and_query: target(&parts.uri),
        headers: upstream_headers(&parts.headers, access),
    };
    if write_frame(&mut send, &request).await.is_err() {
        return Err(Unanswered::Lost);
    }
    // The friend may answer before the body is through (or without reading it at all).
    tokio::spawn(upload(body, send, proxy.stopping.stopped()));
    match answer(&mut recv, wait).await? {
        T3Response::Http { status, headers } => Ok((status, headers, recv)),
        T3Response::WsAccepted { .. } => {
            Err(Unanswered::Unusable("The friend accepted a socket here."))
        }
    }
}

/// Streams T3 Code's request body to the friend, until it ends or the proxy stops.
async fn upload(body: Body, mut send: SendStream, stopped: impl Future<Output = ()>) {
    let copied = async {
        let mut body = body.into_data_stream();
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else { return false };
            if send.write_chunk(chunk).await.is_err() {
                return false;
            }
        }
        true
    };
    let complete = tokio::select! {
        complete = copied => complete,
        () = stopped => false,
    };
    // A body cut short must not reach the friend as a complete one.
    if complete {
        let _ = send.finish();
    } else {
        let _ = send.reset(VarInt::from_u32(0));
    }
}

/// Why the friend's answer did not come, or cannot go on.
pub(super) enum Unanswered {
    /// It is not one T3 Code may get.
    Unusable(&'static str),
    /// The friend could not be asked, or the stream broke.
    Lost,
    TimedOut,
}

impl IntoResponse for Unanswered {
    fn into_response(self) -> Response {
        match self {
            Unanswered::Unusable(why) => bad_gateway(why),
            Unanswered::Lost => unavailable(),
            Unanswered::TimedOut => StatusCode::GATEWAY_TIMEOUT.into_response(),
        }
    }
}

/// The friend's response header, within `wait`.
pub(super) async fn answer(
    recv: &mut RecvStream,
    wait: Duration,
) -> Result<T3Response, Unanswered> {
    match tokio::time::timeout(wait, read_frame(recv)).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
            Err(Unanswered::Unusable("The friend's answer was malformed."))
        }
        Ok(Err(_)) => Err(Unanswered::Lost),
        Err(_) => Err(Unanswered::TimedOut),
    }
}

/// The friend's answer, its body streamed until FIN.
///
/// A 401 from the friend is about the host's own T3 session, never T3 Code's credential, which
/// only this proxy checks: passed on, it would make T3 Code drop its pairing. It goes on as a
/// bad gateway, which T3 Code retries. A 403 is the friend's policy saying no, and goes on as
/// such: T3 Code shows it as a missing permission.
pub(super) fn response(status: u16, headers: &[(String, String)], recv: RecvStream) -> Response {
    let status = match StatusCode::from_u16(status) {
        Ok(StatusCode::UNAUTHORIZED) => {
            return bad_gateway("The friend's environment refused its own session.");
        }
        Ok(status) if !status.is_informational() => status,
        _ => return bad_gateway("The friend answered with an unusable status."),
    };
    let Some(headers) = response_headers(headers) else {
        return bad_gateway("The friend's answer had a conflicting length.");
    };
    let body = stream::try_unfold(recv, |mut recv| async move {
        Ok::<_, iroh::endpoint::ReadError>(recv.read_chunk(CHUNK).await?.map(|chunk| (chunk, recv)))
    });
    let mut response = Response::new(Body::from_stream(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// The allowlisted response headers, with the friend's documents sandboxed (a friend's own
/// `content-security-policy` only restricts further, so it stays); `None` if the length is
/// unclear. A body that ends short of its length fails the connection, so T3 Code
/// never takes a truncated one for whole.
fn response_headers(from: &[(String, String)]) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in from {
        let Ok(name) = HeaderName::try_from(name.as_str()) else {
            continue;
        };
        if !RESPONSE_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let Ok(value) = HeaderValue::try_from(value.as_str()) else {
            continue;
        };
        headers.append(name, value);
    }
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    if let Some(first) = lengths.next() {
        let valid = first
            .to_str()
            .is_ok_and(|length| length.parse::<u64>().is_ok());
        if !valid || lengths.any(|other| other != first) {
            return None;
        }
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SANDBOX),
    );
    Some(headers)
}

/// T3 Code's request headers as they go to the friend: the allowlisted ones, and the auth
/// marker for `access`.
fn upstream_headers(headers: &HeaderMap, access: Access) -> Headers {
    headers
        .iter()
        .filter(|(name, _)| REQUEST_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .chain([marker(access)])
        .collect()
}

/// The auth marker for `access`.
pub(super) fn marker(access: Access) -> (String, String) {
    (AUTH_MARKER.to_owned(), access.marker().to_owned())
}

/// Path and query on the friend's side, without the parameters that stay here.
pub(super) fn target(uri: &Uri) -> String {
    let query: Vec<&str> = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| {
            let name = url::form_urlencoded::parse(pair.as_bytes()).next();
            name.is_some_and(|(name, _)| !LOCAL_PARAMS.contains(&name.as_ref()))
        })
        .collect();
    if query.is_empty() {
        uri.path().to_owned()
    } else {
        format!("{}?{}", uri.path(), query.join("&"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_params_are_dropped_however_spelled() {
        let target = |uri: &str| target(&uri.parse().unwrap());
        assert_eq!(target("/ws"), "/ws");
        assert_eq!(target("/ws?wsTicket=t"), "/ws");
        assert_eq!(
            target("/ws?a=1&wsTicket=t&dpop=p&b=%20x&&"),
            "/ws?a=1&b=%20x"
        );
        assert_eq!(target("/x?ws%54icket=t&c"), "/x?c");
        assert_eq!(
            target("/ws?clientSurface=desktop&clientOwner=h1&clientDevice=h2"),
            "/ws?clientSurface=desktop"
        );
    }

    #[test]
    fn only_allowlisted_headers_cross_with_the_marker() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("authorization", "Bearer secret"),
            ("dpop", "proof"),
            ("cookie", "other=app"),
            ("host", "localhost:1"),
            ("connection", "upgrade"),
            ("user-agent", "T3 Code/1.0 (Macintosh)"),
            ("origin", "t3code://app"),
            ("traceparent", "00-abc-def-01"),
            ("x-coop-auth", "client"),
            ("accept", "*/*"),
            ("range", "bytes=0-1"),
        ] {
            headers.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            upstream_headers(&headers, Access::UrlToken),
            [
                pair("accept", "*/*"),
                pair("range", "bytes=0-1"),
                pair(AUTH_MARKER, "url-token"),
            ]
        );
    }

    #[test]
    fn friend_headers_are_allowlisted_and_documents_sandboxed() {
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let headers = response_headers(&[
            pair("content-type", "text/html"),
            pair("content-length", "5"),
            pair("set-cookie", "planted=1"),
            pair("clear-site-data", "\"*\""),
            pair("location", "http://localhost:1/"),
            pair("access-control-allow-origin", "https://evil.example"),
            pair("x-content-type-options", "sniff-away"),
            pair("content-security-policy", "default-src 'none'"),
        ])
        .unwrap();
        let names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(
            names,
            [
                "content-type",
                "content-length",
                "x-content-type-options",
                "content-security-policy"
            ]
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        let policies: Vec<_> = headers
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .collect();
        assert_eq!(policies, ["default-src 'none'", SANDBOX]);

        for lengths in [&["x"][..], &["5", "6"], &["-1"]] {
            let headers: Headers = lengths.iter().map(|l| pair("content-length", l)).collect();
            assert!(response_headers(&headers).is_none(), "{lengths:?}");
        }
        assert!(
            response_headers(&[pair("content-length", "5"), pair("content-length", "5")]).is_some()
        );
    }
}
