//! The HTTP routes a friend's T3 Code may reach on the host. Default deny: everything not
//! listed here is refused, including every auth, pairing, settings, voice, MCP sign-in,
//! connect, webhook, device, preview-stream and static route. Agents' tool calls (`POST /mcp`)
//! are judged call by call ([`crate::mcp`]).
//!
//! Tokens and tickets for the friend's client are the guest proxy's business: the host never
//! forwards `/oauth/token` or ticket requests, and reaches its own server with its own token.
//! Only what T3 serves without a session goes without it: the environment descriptor (public:
//! T3 Code reads it before pairing and before every reconnect) and the URL-signed routes.

use crate::identity::Identity;
use crate::ids::is_canonical;
use crate::minted::MintedUrls;
use crate::policy::Policy;
use crate::scope::{effective_scopes, rewrite_auth_session};
use crate::shell::filter_snapshot;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpDecision {
    /// Send to the host's T3 server at `target` (path and query) with `credential`, and rewrite a
    /// JSON answer with `rewrite_response` when `rewrite` is set.
    Forward {
        target: String,
        rewrite: Option<ResponseRewrite>,
        credential: Credential,
    },
    /// Upgrade, connect upstream at `target` and run a `Session` with `split_frames`.
    WebSocket { target: String, split_frames: bool },
    /// An agent's tool call, if the request is the friend's T3 Code calling for one (the host
    /// checks it came as such): its body is one JSON-RPC `tools/call`, judged by
    /// [`crate::mcp::judge`] and sent to the host's `/mcp` with the host's own MCP credential.
    Mcp,
    /// Answer here; T3 is not involved.
    Respond { status: u16, body: Option<Value> },
}

/// What a forwarded request reaches T3 with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    /// The host's own session.
    Host,
    /// Nothing: the route is public (the descriptor), or the URL is its own credential (signed
    /// assets and uploads).
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseRewrite {
    Descriptor,
    AuthSession,
    Shell,
}

/// The `/ws` query parameters passed on: the protocol version T3 requires. Tickets, proofs and
/// analytics stay behind; frame parts are the proxy's to do towards the friend; client
/// capabilities stay behind too, since their one capability (`settingsSecretReferences`) shows
/// secret references in place of the redaction marker.
const WS_FORWARDED_PARAMS: [&str; 1] = ["orchestrationProtocol"];
const FRAME_PARTS_PARAM: &str = "frameParts";

fn forbidden() -> HttpDecision {
    HttpDecision::Respond {
        status: 403,
        body: Some(json!({"error": "forbidden", "message": "This is not available to friends."})),
    }
}

fn not_found() -> HttpDecision {
    HttpDecision::Respond {
        status: 404,
        body: Some(json!({"error": "not_found"})),
    }
}

fn forward(target: String, rewrite: Option<ResponseRewrite>) -> HttpDecision {
    HttpDecision::Forward {
        target,
        rewrite,
        credential: Credential::Host,
    }
}

fn forward_bare(target: String, rewrite: Option<ResponseRewrite>) -> HttpDecision {
    HttpDecision::Forward {
        target,
        rewrite,
        credential: Credential::None,
    }
}

/// `path` and `query` as received (still percent-encoded); `query` without the `?`.
pub fn decide(
    policy: &Policy,
    minted: &MintedUrls,
    now_ms: u64,
    method: &str,
    path: &str,
    query: &str,
) -> HttpDecision {
    if !plain_path(path) || query.contains('#') {
        return forbidden();
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    let with_query = |path: &str| {
        if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        }
    };
    match (method, segments.as_slice()) {
        ("GET", [".well-known", "t3", "environment"]) => {
            forward_bare(path.to_owned(), Some(ResponseRewrite::Descriptor))
        }
        ("GET", ["api", "auth", "session"]) => {
            forward(path.to_owned(), Some(ResponseRewrite::AuthSession))
        }
        ("GET", ["ws"]) => websocket(query),
        ("POST", ["mcp"]) if query.is_empty() && !policy.grant.paused => HttpDecision::Mcp,
        // Resume cursors and omissions are dropped as on the socket (see `rpc::fields`).
        ("GET", ["api", "orchestration", "shell"]) => {
            forward(path.to_owned(), Some(ResponseRewrite::Shell))
        }
        (
            "GET",
            ["api", "orchestration", "threads", thread]
            | [
                "api",
                "orchestration",
                "threads",
                thread,
                "bounded" | "history" | "transcript",
            ],
        ) => match decode_segment(thread) {
            Some(thread) if policy.thread(&thread).is_some() => forward(with_query(path), None),
            _ => not_found(),
        },
        // T3 Code appends cache-busting revisions (`?workspace-revision=…`) to asset URLs; T3
        // ignores queries there, so they stay here.
        ("GET" | "HEAD", ["api", "assets", ..]) => signed(policy, minted, now_ms, path),
        ("POST", ["api", "attachments", "upload", _]) if query.is_empty() => {
            signed(policy, minted, now_ms, path)
        }
        // Renderer traces: accepted and dropped.
        ("POST", ["api", "observability", "v1", "traces"]) => HttpDecision::Respond {
            status: 204,
            body: None,
        },
        _ => forbidden(),
    }
}

pub fn rewrite_response(
    rewrite: ResponseRewrite,
    policy: &Policy,
    identity: &Identity,
    body: &mut Value,
) {
    match rewrite {
        ResponseRewrite::Descriptor => identity.rewrite_descriptor(body, policy.grant),
        ResponseRewrite::AuthSession => rewrite_auth_session(body, &effective_scopes(policy.grant)),
        ResponseRewrite::Shell => {
            // `{resumable: true}` cannot be answered: the request carried no cursor.
            filter_snapshot(policy, body);
        }
    }
}

/// A URL T3 signed for this friend, while the share still covers it.
fn signed(policy: &Policy, minted: &MintedUrls, now_ms: u64, path: &str) -> HttpDecision {
    if !policy.grant.paused && minted.allows(policy, path, now_ms) {
        forward_bare(path.to_owned(), None)
    } else {
        not_found()
    }
}

fn websocket(query: &str) -> HttpDecision {
    let pairs = query.split('&').filter(|p| !p.is_empty());
    let name = |pair: &&str| pair.split('=').next().unwrap_or_default().to_owned();
    let split_frames = pairs.clone().any(|p| name(&p) == FRAME_PARTS_PARAM);
    let kept: Vec<&str> = pairs
        .filter(|p| WS_FORWARDED_PARAMS.contains(&name(p).as_str()))
        .collect();
    HttpDecision::WebSocket {
        target: format!("/ws?{}", kept.join("&")),
        split_frames,
    }
}

/// An absolute path with nothing a router or file server could resolve differently from a plain
/// segment match: no empty, `.` or `..` segments, no `\`, no encoded separators, dots or NULs,
/// printable ASCII only. Every hop checks paths with this: the guest proxy before it routes, the
/// policy here, and the host before it builds the URL it sends.
pub fn plain_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    rest.bytes().all(|b| b.is_ascii_graphic())
        && !rest.contains('\\')
        && !["%2e", "%2f", "%5c", "%00"]
            .iter()
            .any(|bad| lower.contains(bad))
        && rest
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// A percent-decoded path segment, as T3's router decodes `:threadId` (and an asset's path,
/// whose `/`, `\`, `.` and NUL `plain_path` keeps unencoded).
pub(crate) fn decode_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let &[high, low] = bytes.get(i + 1..i + 3)? else {
                return None;
            };
            out.push((hex_digit(high)? << 4) | hex_digit(low)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .ok()
        .filter(|s| is_canonical(s) && !s.contains('/'))
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|d| d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::grant::Grant;
    use crate::minted::MintedUrl;
    use crate::rpc::Guard;
    use crate::world::World;

    fn decide_with(
        grant: &Grant,
        world: &World,
        minted: &MintedUrls,
        method: &str,
        path: &str,
        query: &str,
    ) -> HttpDecision {
        decide(
            &Policy::new(grant, world),
            minted,
            1_000,
            method,
            path,
            query,
        )
    }

    fn get(path: &str, query: &str) -> HttpDecision {
        decide_with(
            &fixtures::grant(),
            &fixtures::world(),
            &MintedUrls::default(),
            "GET",
            path,
            query,
        )
    }

    #[test]
    fn descriptor_session_and_shell_are_forwarded_for_rewriting() {
        assert_eq!(
            get("/.well-known/t3/environment", ""),
            forward_bare(
                "/.well-known/t3/environment".into(),
                Some(ResponseRewrite::Descriptor)
            )
        );
        assert_eq!(
            get("/api/auth/session", ""),
            forward(
                "/api/auth/session".into(),
                Some(ResponseRewrite::AuthSession)
            )
        );
        assert_eq!(
            get(
                "/api/orchestration/shell",
                "resumeFrom=5&omitOlderSettled=1"
            ),
            forward(
                "/api/orchestration/shell".into(),
                Some(ResponseRewrite::Shell)
            )
        );
    }

    #[test]
    fn thread_routes_need_a_visible_thread() {
        assert_eq!(
            get("/api/orchestration/threads/t-shared/bounded", "deferWork=1"),
            forward(
                "/api/orchestration/threads/t-shared/bounded?deferWork=1".into(),
                None
            )
        );
        assert!(matches!(
            get("/api/orchestration/threads/t-sub", ""),
            HttpDecision::Forward { .. }
        ));
        assert!(matches!(
            get("/api/orchestration/threads/t-ro/history", "cursor=c"),
            HttpDecision::Forward { .. }
        ));
        for hidden in [
            "/api/orchestration/threads/t-hidden/bounded",
            "/api/orchestration/threads/t-hidden-sub/transcript",
            "/api/orchestration/threads/t-unknown",
            "/api/orchestration/threads/%20t-shared/bounded",
            "/api/orchestration/threads/t-shared%2f..%2ft-hidden/bounded",
            // `from_str_radix` would read `+f` as 15.
            "/api/orchestration/threads/t-shared%+f/bounded",
            "/api/orchestration/threads/t-shared%-1/bounded",
            "/api/orchestration/threads/t-shared%4/bounded",
        ] {
            assert!(
                matches!(
                    get(hidden, ""),
                    HttpDecision::Respond {
                        status: 403 | 404,
                        ..
                    }
                ),
                "{hidden}"
            );
        }
        assert_eq!(
            get("/api/orchestration/threads/t-shared/other", ""),
            forbidden()
        );
    }

    #[test]
    fn traversal_and_odd_paths_are_refused() {
        for path in [
            "/api/orchestration/threads/t-shared/../../projects",
            "/api/orchestration/threads/t-shared/./bounded",
            "/api//auth/session",
            "/api/auth/session/",
            "api/auth/session",
            "/api/%2e%2e/auth/session",
            "/api/auth\\session",
            "/api/auth/séssion",
            "/api/assets/%2E./x",
            "/api/assets/a%5cb",
            "/api/assets/a%00b",
            "/",
            "",
        ] {
            assert_eq!(get(path, ""), forbidden(), "{path:?}");
        }
        assert_eq!(get("/api/auth/session", "a#b"), forbidden());
    }

    #[test]
    fn credentials_and_management_routes_are_refused() {
        let (grant, world, minted) = (fixtures::grant(), fixtures::world(), MintedUrls::default());
        for (method, path) in [
            ("POST", "/oauth/token"),
            ("POST", "/api/auth/websocket-ticket"),
            ("POST", "/api/auth/websocket-ticket/rpc"),
            ("POST", "/api/auth/pairing-token"),
            ("POST", "/api/auth/clients/revoke"),
            ("GET", "/api/projects"),
            ("POST", "/api/projects/mutate"),
            ("POST", "/api/pull-requests/diff"),
            ("GET", "/api/voice/cloud/keys"),
            ("POST", "/api/connect/unlink"),
            ("POST", "/api/t3-connect/mint-credential"),
            ("GET", "/oauth/mcp/authorize"),
            ("POST", "/oauth/mcp/token"),
            ("GET", "/mcp"),
            ("DELETE", "/mcp"),
            ("POST", "/api/hooks/h/t"),
            ("GET", "/api/preview-stream/x"),
            ("GET", "/api/device-hub/x"),
            ("GET", "/index.html"),
            ("POST", "/api/auth/session"),
            ("DELETE", "/api/orchestration/threads/t-shared"),
        ] {
            assert_eq!(
                decide_with(&grant, &world, &minted, method, path, ""),
                forbidden(),
                "{method} {path}"
            );
        }
    }

    #[test]
    fn agent_tool_calls_are_judged_call_by_call_unless_paused() {
        assert_eq!(
            decide_with(
                &fixtures::grant(),
                &fixtures::world(),
                &MintedUrls::default(),
                "POST",
                "/mcp",
                ""
            ),
            HttpDecision::Mcp
        );
        let paused = Grant {
            paused: true,
            ..fixtures::grant()
        };
        for (grant, query) in [(&fixtures::grant(), "x=1"), (&paused, "")] {
            assert_eq!(
                decide_with(
                    grant,
                    &fixtures::world(),
                    &MintedUrls::default(),
                    "POST",
                    "/mcp",
                    query
                ),
                forbidden(),
                "{query}"
            );
        }
    }

    #[test]
    fn assets_and_uploads_only_when_minted_for_this_friend() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let mut minted = MintedUrls::default();
        for (url, expires_at_ms) in [
            ("/api/assets/key/sig", 2_000),
            ("/api/attachments/upload/tok", 500),
        ] {
            minted.insert(MintedUrl::new(
                url.into(),
                Some(expires_at_ms),
                Guard::Always,
                None,
            ));
        }
        assert_eq!(
            decide_with(&grant, &world, &minted, "GET", "/api/assets/key/sig", ""),
            HttpDecision::Forward {
                target: "/api/assets/key/sig".into(),
                rewrite: None,
                credential: Credential::None,
            }
        );
        assert!(matches!(
            decide_with(&grant, &world, &minted, "HEAD", "/api/assets/key/sig", ""),
            HttpDecision::Forward { .. }
        ));
        assert_eq!(
            decide_with(&grant, &world, &minted, "GET", "/api/assets/key/forged", ""),
            not_found()
        );
        assert_eq!(
            decide_with(
                &grant,
                &world,
                &minted,
                "GET",
                "/api/assets/key/sig",
                "workspace-revision=3"
            ),
            forward_bare("/api/assets/key/sig".into(), None),
            "the query stays here"
        );
        assert_eq!(
            decide_with(
                &grant,
                &world,
                &minted,
                "GET",
                "/api/assets/key/forged",
                "x=1"
            ),
            not_found()
        );
        assert_eq!(
            decide_with(
                &grant,
                &world,
                &minted,
                "POST",
                "/api/attachments/upload/tok",
                ""
            ),
            not_found(),
            "expired"
        );
        assert_eq!(
            decide_with(&grant, &world, &minted, "POST", "/api/assets/key/sig", ""),
            forbidden()
        );
        let paused = Grant {
            paused: true,
            ..grant
        };
        assert_eq!(
            decide_with(&paused, &world, &minted, "GET", "/api/assets/key/sig", ""),
            not_found()
        );
    }

    #[test]
    fn plain_paths_keep_what_no_server_rewrites() {
        for path in [
            "/ws",
            "/api/assets/eyJ.sig/a.b.png",
            "/api/assets/t/dir/x..y",
            "/api/assets/t/%20space",
        ] {
            assert!(plain_path(path), "{path}");
        }
    }

    #[test]
    fn only_public_and_url_signed_routes_go_without_the_hosts_credential() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let mut minted = MintedUrls::default();
        minted.insert(MintedUrl::new(
            "/api/attachments/upload/tok".into(),
            Some(2_000),
            Guard::Always,
            None,
        ));
        let credential = |method, path| match decide_with(&grant, &world, &minted, method, path, "")
        {
            HttpDecision::Forward { credential, .. } => credential,
            other => panic!("{path}: {other:?}"),
        };
        // T3 serves its descriptor to anyone, and T3 Code asks for it without a credential.
        for (method, path) in [
            ("POST", "/api/attachments/upload/tok"),
            ("GET", "/.well-known/t3/environment"),
        ] {
            assert_eq!(credential(method, path), Credential::None, "{path}");
        }
        for path in [
            "/api/orchestration/shell",
            "/api/orchestration/threads/t-shared/bounded",
            "/api/auth/session",
        ] {
            assert_eq!(credential("GET", path), Credential::Host, "{path}");
        }
    }

    #[test]
    fn websocket_query_keeps_only_protocol_params() {
        assert_eq!(
            get(
                "/ws",
                "orchestrationProtocol=2&wsTicket=secret&frameParts=1&clientSurface=desktop&clientCapabilities=settingsSecretReferences&dpop=p"
            ),
            HttpDecision::WebSocket {
                target: "/ws?orchestrationProtocol=2".into(),
                split_frames: true
            }
        );
        assert_eq!(
            get("/ws", ""),
            HttpDecision::WebSocket {
                target: "/ws?".into(),
                split_frames: false
            }
        );
    }

    #[test]
    fn response_rewrites() {
        let (grant, world) = (fixtures::grant(), fixtures::world());
        let policy = Policy::new(&grant, &world);
        let identity = Identity::new(b"h", b"f", "Host");
        let mut descriptor = json!({"environmentId": "real", "label": "machine"});
        rewrite_response(
            ResponseRewrite::Descriptor,
            &policy,
            &identity,
            &mut descriptor,
        );
        assert_eq!(descriptor["label"], "Host");
        let mut session = json!({"authenticated": true, "scopes": ["access:write"]});
        rewrite_response(
            ResponseRewrite::AuthSession,
            &policy,
            &identity,
            &mut session,
        );
        assert_eq!(
            session["scopes"],
            json!(["orchestration:read", "orchestration:operate"])
        );
        let mut shell = fixtures::world_snapshot();
        rewrite_response(ResponseRewrite::Shell, &policy, &identity, &mut shell);
        assert!(!shell.to_string().contains("t-hidden"));
        // T3 never answers `resumable` to a request without a cursor; nothing else passes.
        let mut resumable = json!({"resumable": true});
        rewrite_response(ResponseRewrite::Shell, &policy, &identity, &mut resumable);
        assert_eq!(resumable, json!({}));
    }

    #[test]
    fn minted_urls_follow_the_share() {
        let (mut grant, world) = (fixtures::grant(), fixtures::world());
        let mut minted = MintedUrls::default();
        minted.insert(MintedUrl::new(
            "/api/assets/key/sig".into(),
            None,
            Guard::Thread(crate::ids::ThreadId::new("t-shared")),
            None,
        ));
        let fetch =
            |grant: &Grant| decide_with(grant, &world, &minted, "GET", "/api/assets/key/sig", "");
        assert!(matches!(fetch(&grant), HttpDecision::Forward { .. }));
        crate::grant::test_support::show(
            &mut grant,
            "p-shared",
            crate::grant::test_support::selected(["t-other-chat"]),
        );
        assert_eq!(fetch(&grant), not_found());
    }
}
