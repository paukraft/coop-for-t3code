//! `GET /.well-known/t3/environment`: the friend's environment descriptor, read here before it
//! goes on. T3 Code reads it before pairing and every reconnect, and T3 Code's server before
//! linking and every agent tool call (`PeerLinks.ts`), which makes it the friend's word on who
//! the environment is and what may be sent there. So it must name this pair's own environment
//! ([`super::environment_id`]): a friend answering as another (one of the user's other linked
//! machines, another friend) would have this machine's T3 Code treat it as that one. The routes
//! a link may use besides `/mcp` are not offered, and the label, which reaches agents' context
//! through `t3_environment_links`, is kept short. Everything else passes as the host's proxy
//! filtered it.

use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::forward::{ANSWER_TIMEOUT, json_answer};
use super::{Proxy, bad_gateway};
use crate::wire::t3::Access;

/// Far more than any descriptor: a handful of fields and capability flags.
const MAX_DESCRIPTOR: usize = 64 * 1024;
/// Head and body together, as the friend's answer head alone was given before.
const DEADLINE: Duration = ANSWER_TIMEOUT;
/// Capabilities that would have this machine's T3 Code send the link token to routes other
/// than `/mcp` (`linkThreadStream`: `/api/links/thread/*`; `linkClientPairing` and
/// `linkPairingForLink`: `/api/peer-link/client-pairing`), which no friend serves.
const LINK_ROUTE_CAPABILITIES: [&str; 3] = [
    "linkThreadStream",
    "linkClientPairing",
    "linkPairingForLink",
];
/// T3's own bound on the names it shows for clients.
pub(super) const MAX_LABEL: usize = 100;

pub(super) async fn serve(proxy: &Proxy, parts: Parts) -> Response {
    let answer = json_answer(
        proxy,
        Access::Public,
        &parts,
        Body::empty(),
        MAX_DESCRIPTOR,
        DEADLINE,
    )
    .await;
    let descriptor = match answer {
        Ok(body) => serde_json::from_slice(&body).ok(),
        Err(unanswered) => return unanswered.into_response(),
    };
    match descriptor.and_then(|descriptor| tame(descriptor, &proxy.environment_id)) {
        Some(descriptor) => Json(descriptor).into_response(),
        None => bad_gateway("The friend's environment described itself as another."),
    }
}

/// `descriptor` as this proxy passes it on, if it names `environment_id`.
fn tame(mut descriptor: Value, environment_id: &str) -> Option<Value> {
    let fields = descriptor.as_object_mut()?;
    if fields.get("environmentId")?.as_str()? != environment_id {
        return None;
    }
    if let Some(Value::String(label)) = fields.get_mut("label")
        && label.chars().count() > MAX_LABEL
    {
        *label = label.chars().take(MAX_LABEL).collect();
    }
    if let Some(Value::Object(capabilities)) = fields.get_mut("capabilities") {
        for capability in LINK_ROUTE_CAPABILITIES {
            capabilities.remove(capability);
        }
    }
    Some(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_this_pairs_environment_passes_and_without_link_routes() {
        let descriptor = json!({
            "environmentId": "coop-1", "label": "x".repeat(500),
            "platform": {"os": "darwin", "arch": "arm64"}, "serverVersion": "0.1.13",
            "capabilities": {"mcpModeLimitHeader": true, "linkFence": true,
                "linkThreadStream": true, "linkClientPairing": true, "linkPairingForLink": true},
        });
        let tamed = tame(descriptor.clone(), "coop-1").unwrap();
        assert_eq!(tamed["label"].as_str().unwrap().chars().count(), MAX_LABEL);
        assert_eq!(
            tamed["capabilities"],
            json!({"mcpModeLimitHeader": true, "linkFence": true})
        );
        assert_eq!(tamed["platform"], descriptor["platform"]);
        assert_eq!(tame(descriptor, "coop-2"), None, "another environment");
        assert_eq!(tame(json!({"label": "x"}), "coop-1"), None, "no id");
        assert_eq!(tame(json!([]), "coop-1"), None);
    }
}
