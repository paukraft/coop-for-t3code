//! `coop/pair/1`: asking by a code, to be friends (a friend invite) or to join a session. The
//! secret tells the host which. The asker's identity is its QUIC-verified endpoint id, so it is
//! not part of the request. It opens one bi-stream, on which go, in this order:
//!
//! 1. asker → host: [`PairRequest`] with the code's secret and a [`Commitment`] to a fresh random
//!    value of its own;
//! 2. host → asker: for someone it does not know, [`PairResponse::Challenge`] with a fresh random
//!    value of its own; and
//! 3. asker → host: [`JoinReveal`], the value it committed to;
//! 4. host → asker: [`PairResponse::Waiting`] once its app holds the request, then once more when
//!    it is decided; or at once, when it cannot take it or the asker has what it asks for.
//!
//! Both then show the [`check_number`] of both values, both endpoint ids and the secret. The
//! asker commits before it sees the host's value, and the host sends its value before it sees
//! the asker's, so neither side, nor anyone relaying between them, can pick its value after
//! seeing the other's: each attempt draws a fresh number nobody steers, and someone in the
//! middle (two connections, so two pairs of endpoint ids) gets the two displays to match only by
//! a 1 in 10^4 chance per request the host sees. The asker keeps the connection open while it
//! waits; closing it withdraws the request. Only an asker holding the secret learns the
//! session's name.
//!
//! A session's code is an [`Invite`] of [`SESSION_CODE_VERSION`] behind its own prefix,
//! [`SESSION_PREFIX`].

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::b64;
use super::meet::ShortCode;
use crate::secret;

/// Scheme and path every friend invite's link starts with.
pub const INVITE_PREFIX: &str = "coop-for-t3code://invite/";
/// Scheme and path every session code's link starts with.
pub const SESSION_PREFIX: &str = "coop-for-t3code://join/";
/// A friend invite.
pub const INVITE_VERSION: u32 = 1;
/// A session's code. `v` tells it apart where no prefix does: what a short code leads to.
pub const SESSION_CODE_VERSION: u32 = 2;
/// Longest invite code accepted, well above any real one.
const MAX_INVITE_LEN: usize = 2048;
/// Domains of the check number's and the commitment's hashes: ours alone, and their own.
const CHECK_DOMAIN: &[u8] = b"coop-for-t3code/check/2";
const COMMIT_DOMAIN: &[u8] = b"coop-for-t3code/commit/1";

/// 256 random bits, base64url on the wire: a friend invite's single-use nonce, or a session's
/// secret, which its code carries for as long as the session keeps that code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Nonce(#[serde(with = "b64")] [u8; 32]);

impl Nonce {
    pub fn random() -> Self {
        Self(secret::random())
    }

    /// What the inviter stores and compares instead of the nonce.
    pub fn digest(&self) -> String {
        secret::digest(self.0)
    }

    /// Compares in constant time.
    pub fn matches(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }

    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// A fresh random one: a secret never defaults to a value anyone could know.
impl Default for Nonce {
    fn default() -> Self {
        Self::random()
    }
}

/// The 4 digits both sides of a request by code show beside the asker's name, so the host can ask
/// them over the channel the code went out on whether it is them: SHA-256 of the code's
/// secret, both QUIC-verified endpoint ids and both random values of the exchange (module
/// docs). It differs for every request, nobody without the secret can work it out, and nobody
/// can steer it: a device key chosen after seeing someone's number helps nothing.
pub fn check_number(
    secret: &Nonce,
    host: &EndpointId,
    asker: &EndpointId,
    asker_value: &Nonce,
    host_value: &Nonce,
) -> String {
    let hash = Sha256::new()
        .chain_update(CHECK_DOMAIN)
        .chain_update(secret.0)
        .chain_update(host.as_bytes())
        .chain_update(asker.as_bytes())
        .chain_update(asker_value.0)
        .chain_update(host_value.0)
        .finalize();
    let number = u64::from_be_bytes(hash[..8].try_into().expect("8 bytes")) % 10_000;
    format!("{number:04}")
}

/// The asker's commitment to its random value: SHA-256 of it, which hides it until revealed
/// and fits no other.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Commitment(#[serde(with = "b64")] [u8; 32]);

impl Commitment {
    pub fn to(value: &Nonce) -> Self {
        let hash = Sha256::new()
            .chain_update(COMMIT_DOMAIN)
            .chain_update(value.0)
            .finalize();
        Self(hash.into())
    }

    /// Whether `value` is the one committed to; compared in constant time.
    pub fn opens(&self, value: &Nonce) -> bool {
        Self::to(value).0.ct_eq(&self.0).into()
    }
}

impl fmt::Debug for Commitment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Commitment(..)")
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Nonce(..)")
    }
}

/// What an invite code carries: a friend invite ([`INVITE_VERSION`],
/// `coop-for-t3code://invite/<base64url(json)>`) or a session's code ([`SESSION_CODE_VERSION`],
/// `coop-for-t3code://join/<base64url(json)>`, `nonce` being the session's secret). Its short
/// code is [`ShortCode::of`] it. The names are what the inviter's app said when it made it, for
/// showing only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub endpoint_id: EndpointId,
    pub name: String,
    pub nonce: Nonce,
    /// A session's code: the session's name. Left out for a friend invite.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    pub v: u32,
}

/// What the user typed or pasted to accept an invite: either form of it.
#[derive(Debug, Clone, PartialEq)]
pub enum InviteCode {
    /// The full `coop-for-t3code://invite/…` or `…://join/…` link.
    Link(Invite),
    /// A short code like `K7QM-2XPD`, which leads to the link (`coop/meet/1`).
    Short(ShortCode),
}

impl InviteCode {
    pub fn parse(text: &str) -> Result<Self, InviteError> {
        let text = text.trim();
        if text.starts_with(INVITE_PREFIX) || text.starts_with(SESSION_PREFIX) {
            Invite::parse(text).map(Self::Link)
        } else {
            ShortCode::parse(text).map(Self::Short)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InviteError {
    #[error("neither a Co-op for T3 Code invite link nor a short code")]
    NotAnInvite,
    #[error("invite is malformed")]
    Malformed,
    #[error("invite version {0} is not supported; update Co-op for T3 Code")]
    Version(u32),
}

impl Invite {
    /// Whether it is a session's code rather than a friend invite.
    pub fn is_session_code(&self) -> bool {
        self.v == SESSION_CODE_VERSION
    }

    fn prefix(&self) -> &'static str {
        if self.is_session_code() {
            SESSION_PREFIX
        } else {
            INVITE_PREFIX
        }
    }

    pub fn to_code(&self) -> String {
        let json = serde_json::to_vec(self).expect("invite serializes");
        format!("{}{}", self.prefix(), URL_SAFE_NO_PAD.encode(json))
    }

    /// Parses a pasted code, tolerating surrounding whitespace and base64 padding.
    pub fn parse(code: &str) -> Result<Self, InviteError> {
        let code = code.trim();
        if code.len() > MAX_INVITE_LEN {
            return Err(InviteError::Malformed);
        }
        let (payload, version) = match code.strip_prefix(INVITE_PREFIX) {
            Some(payload) => (payload, INVITE_VERSION),
            None => code
                .strip_prefix(SESSION_PREFIX)
                .map(|payload| (payload, SESSION_CODE_VERSION))
                .ok_or(InviteError::NotAnInvite)?,
        };
        let json = URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .map_err(|_| InviteError::Malformed)?;
        let invite: Self = serde_json::from_slice(&json).map_err(|_| InviteError::Malformed)?;
        if invite.v != version {
            return Err(InviteError::Version(invite.v));
        }
        Ok(invite)
    }
}

/// Asker → host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRequest {
    pub nonce: Nonce,
    /// The asker's display name.
    pub name: String,
    /// The asker's commitment to its random value (module docs).
    pub commit: Commitment,
}

/// Asker → host, after [`PairResponse::Challenge`]: the value it committed to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinReveal {
    pub value: Nonce,
}

/// Host → asker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PairResponse {
    /// Both sides are friends, and by a session's code the asker is a member of the session;
    /// named as in [`Self::Waiting`].
    Accepted {
        name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session: String,
    },
    Rejected {
        reason: String,
    },
    /// To someone the host does not know: the host's random value (module docs).
    Challenge {
        value: Nonce,
    },
    /// The host's app holds the request; a second frame follows once it is decided. `name` is
    /// the host's, `session` the session's (left out for a friend invite); `friend`: the host
    /// knows the asker as a friend, so it shows no check number.
    Waiting {
        name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session: String,
        friend: bool,
    },
    /// The host declined.
    Declined,
    /// The host does not take the request now: too many with this code, or from this
    /// device. Not listed; asking again later may work.
    Busy,
    /// A session's code while the session is not running, for an asker the host does not know; named as
    /// in [`Self::Waiting`].
    NotRunning {
        name: String,
        session: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use std::collections::BTreeSet;

    fn invite() -> Invite {
        Invite {
            endpoint_id: SecretKey::generate().public(),
            name: "Pau".into(),
            nonce: Nonce::random(),
            session: String::new(),
            v: INVITE_VERSION,
        }
    }

    #[test]
    fn code_round_trips() {
        let invite = invite();
        let code = invite.to_code();
        assert!(code.starts_with(INVITE_PREFIX));
        assert_eq!(Invite::parse(&format!("  {code}\n")).unwrap(), invite);
    }

    #[test]
    fn code_json_shape() {
        let invite = invite();
        let json: serde_json::Value = serde_json::to_value(&invite).unwrap();
        assert_eq!(json["endpointId"], invite.endpoint_id.to_string());
        assert_eq!(json["v"], 1);
        assert_eq!(json["nonce"].as_str().unwrap().len(), 43);
    }

    #[test]
    fn rejects_bad_codes() {
        assert!(matches!(
            Invite::parse("https://example.com"),
            Err(InviteError::NotAnInvite)
        ));
        assert!(matches!(
            Invite::parse("coop-for-t3code://invite/!!!"),
            Err(InviteError::Malformed)
        ));
        let mut future = invite();
        future.v = 3;
        assert!(matches!(
            Invite::parse(&future.to_code()),
            Err(InviteError::Version(3))
        ));
    }

    #[test]
    fn either_form_parses() {
        let invite = invite();
        assert_eq!(
            InviteCode::parse(&format!(" {}", invite.to_code())).unwrap(),
            InviteCode::Link(invite)
        );
        assert_eq!(
            InviteCode::parse(" k7qm 2xpd ").unwrap(),
            InviteCode::Short(ShortCode::parse("K7QM-2XPD").unwrap())
        );
        assert!(matches!(
            InviteCode::parse("coop-for-t3code://invite/!!!"),
            Err(InviteError::Malformed)
        ));
        assert!(matches!(
            InviteCode::parse("hello"),
            Err(InviteError::NotAnInvite)
        ));
    }

    #[test]
    fn nonces_are_unique_and_digests_stable() {
        let (a, b) = (Nonce::random(), Nonce::random());
        assert_ne!(a, b);
        assert_eq!(a.digest(), a.clone().digest());
        assert_ne!(a.digest(), b.digest());
    }

    #[test]
    fn response_shape() {
        let accepted = PairResponse::Accepted {
            name: "Pau".into(),
            session: String::new(),
        };
        let json = serde_json::to_value(accepted).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "accepted", "name": "Pau"}),
            "no session for a friend invite"
        );
        let waiting = PairResponse::Waiting {
            name: "Pau".into(),
            session: "Jam".into(),
            friend: false,
        };
        assert_eq!(
            serde_json::to_value(waiting).unwrap(),
            serde_json::json!({"type": "waiting", "name": "Pau", "session": "Jam", "friend": false})
        );
        let not_running = PairResponse::NotRunning {
            name: "Pau".into(),
            session: "Jam".into(),
        };
        assert_eq!(
            serde_json::to_value(not_running).unwrap(),
            serde_json::json!({"type": "notRunning", "name": "Pau", "session": "Jam"})
        );
    }

    fn key(byte: u8) -> EndpointId {
        SecretKey::from_bytes(&[byte; 32]).public()
    }

    #[test]
    fn check_numbers_agree_and_depend_on_every_input() {
        let (secret, asker_value, host_value) = (Nonce([7; 32]), Nonce([8; 32]), Nonce([9; 32]));
        let (host, asker) = (key(1), key(2));
        let check = check_number(&secret, &host, &asker, &asker_value, &host_value);
        assert_eq!(check, PINNED_CHECK, "both sides alike, across versions");
        let other = Nonce([10; 32]);
        for changed in [
            check_number(&other, &host, &asker, &asker_value, &host_value),
            check_number(&secret, &key(3), &asker, &asker_value, &host_value),
            check_number(&secret, &host, &key(3), &asker_value, &host_value),
            check_number(&secret, &host, &asker, &other, &host_value),
            check_number(&secret, &host, &asker, &asker_value, &other),
            check_number(&secret, &asker, &host, &asker_value, &host_value),
        ] {
            assert_ne!(changed, check);
        }
    }
    const PINNED_CHECK: &str = "3622";

    /// Grinding device keys: a key fixed in advance does not fix the number, which follows the
    /// host's value, drawn only after the asker committed.
    #[test]
    fn a_device_key_chosen_in_advance_does_not_fix_the_number() {
        let (secret, asker_value) = (Nonce([7; 32]), Nonce([8; 32]));
        let numbers: BTreeSet<String> = (0..20)
            .map(|byte| check_number(&secret, &key(1), &key(2), &asker_value, &Nonce([byte; 32])))
            .collect();
        assert!(numbers.len() > 15, "{numbers:?}");
    }

    #[test]
    fn a_commitment_opens_to_its_value_only() {
        let value = Nonce::random();
        let commitment = Commitment::to(&value);
        assert!(commitment.opens(&value));
        assert!(!commitment.opens(&Nonce::random()));
        assert_eq!(
            serde_json::to_value(&commitment)
                .unwrap()
                .as_str()
                .unwrap()
                .len(),
            43
        );
    }

    /// Someone in the middle holding the code (Eve, `m`) relays every value between Max (`a`)
    /// and Pau (`h`), asking Pau from a device of hers (`m2`). The values match on both sides,
    /// the endpoint ids cannot: Max's connection is with Eve, Pau's with Eve's device. So the
    /// two displays differ; and since each value is fixed before the other is seen, choosing
    /// `m2` after seeing Max's number is all she could steer, which is no help: Pau's number
    /// depends on a value of Pau's she sees only after committing.
    #[test]
    fn a_relay_in_the_middle_does_not_get_matching_numbers() {
        let secret = Nonce([7; 32]);
        let (max_value, pau_value) = (Nonce([8; 32]), Nonce([9; 32]));
        let (max, pau, eve, eves_device) = (key(1), key(2), key(3), key(4));
        let max_sees = check_number(&secret, &eve, &max, &max_value, &pau_value);
        let pau_sees = check_number(&secret, &pau, &eves_device, &max_value, &pau_value);
        assert_ne!(max_sees, pau_sees);
        assert_eq!(
            check_number(&secret, &pau, &max, &max_value, &pau_value),
            check_number(&secret, &pau, &max, &max_value, &pau_value),
            "without her, both sides compute the same"
        );
    }

    #[test]
    fn each_kind_of_code_parses_only_behind_its_own_prefix() {
        let code = Invite {
            session: "Jam".into(),
            v: SESSION_CODE_VERSION,
            ..invite()
        };
        assert!(code.is_session_code() && !invite().is_session_code());
        assert!(code.to_code().starts_with(SESSION_PREFIX));
        assert_eq!(Invite::parse(&code.to_code()).unwrap(), code);
        let swapped = code.to_code().replace(SESSION_PREFIX, INVITE_PREFIX);
        assert!(matches!(
            Invite::parse(&swapped),
            Err(InviteError::Version(2))
        ));
    }
}
