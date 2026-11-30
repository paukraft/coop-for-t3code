//! `coop/meet/1` and the short code it serves (threat model in `crate::meet`).
//!
//! A [`ShortCode`] is 8 Crockford base32 characters (40 bits), shown as `K7QM-2XPD`. Both sides
//! stretch it with Argon2id into [`MeetKeys`]: the secret key of the inviter's meeting endpoint,
//! and an [`Access`] secret. The invitee dials the meeting endpoint by its id, opens one
//! bi-stream and sends a [`MeetRequest`] frame with the access secret; the inviter answers with
//! a [`MeetResponse`] frame carrying what the code is for (an [`Invite`]: a friend invite or a
//! session's code), which the invitee then takes on `coop/pair/1`.
//!
//! Everyone holding the code holds the meeting's key too, so whoever answers there proves
//! nothing. What it answers does: the code is [`ShortCode::of`] the invite it leads to, a slow
//! hash of its kind, its inviter's endpoint id and its secret, so the invitee checks that the
//! answer is the one the code was made for, and nobody can make an answer naming another
//! endpoint fit a given code short of some 2^40 Argon2id runs.
//!
//! The code format and the derivations below are protocol: changing either needs a new ALPN.

use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use iroh::SecretKey;
use rand::Rng;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::b64;
use super::pair::{Invite, InviteError};

/// Characters of a short code: digits and capitals without I, L, O and U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Characters per code; each carries 5 bits.
pub const SHORT_CODE_LEN: usize = 8;
/// Argon2id salt: fixed, so both sides derive alike, and ours alone (domain separation).
const SALT: &[u8] = b"coop-for-t3code/meet/1";
/// Argon2id salt of a code from what it leads to ([`ShortCode::of`]).
const CODE_SALT: &[u8] = b"coop-for-t3code/code/2";
/// Argon2id cost: 128 MiB, 3 passes, 1 lane. About 0.2 s on an Apple M1 Pro.
const KDF_MEMORY_KIB: u32 = 128 * 1024;
const KDF_PASSES: u32 = 3;

/// A short code, canonical: upper case, no separator. Stored as its text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ShortCode([u8; SHORT_CODE_LEN]);

/// A random one, as [`ShortCode::random`]: leads nowhere, never a value anyone could know.
impl Default for ShortCode {
    fn default() -> Self {
        Self::random()
    }
}

impl ShortCode {
    /// Any code at all, which leads nowhere: for trying wrong ones.
    pub fn random() -> Self {
        let mut rng = rand::rngs::OsRng;
        Self(std::array::from_fn(|_| {
            ALPHABET[rng.gen_range(0..ALPHABET.len())]
        }))
    }

    /// The code of `invite`: 40 bits of Argon2id (as [`Self::derive`]) of its kind, endpoint id
    /// and secret, not its name. The secret is random, so the code is as random as any; and it
    /// fits no other invite but by a 2^-40 chance per (slow) try. Deliberately slow: run it off
    /// the async runtime.
    pub fn of(invite: &Invite) -> Self {
        let mut input = Vec::with_capacity(68);
        input.extend_from_slice(&invite.v.to_be_bytes());
        input.extend_from_slice(invite.endpoint_id.as_bytes());
        input.extend_from_slice(invite.nonce.bytes());
        let mut out = [0; 8];
        argon2()
            .hash_password_into(&input, CODE_SALT, &mut out[3..])
            .expect("valid lengths");
        let bits = u64::from_be_bytes(out);
        Self(std::array::from_fn(|i| {
            ALPHABET[(bits >> (5 * (SHORT_CODE_LEN - 1 - i)) & 31) as usize]
        }))
    }

    /// Parses a typed or pasted code: case does not matter, whitespace and dashes are ignored,
    /// and O, I and L read as 0, 1 and 1.
    pub fn parse(text: &str) -> Result<Self, InviteError> {
        let mut code = [0; SHORT_CODE_LEN];
        let mut len = 0;
        for c in text.chars().filter(|&c| !c.is_whitespace() && c != '-') {
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            };
            let slot = code.get_mut(len).ok_or(InviteError::NotAnInvite)?;
            *slot = u8::try_from(c)
                .ok()
                .filter(|byte| ALPHABET.contains(byte))
                .ok_or(InviteError::NotAnInvite)?;
            len += 1;
        }
        if len == SHORT_CODE_LEN {
            Ok(Self(code))
        } else {
            Err(InviteError::NotAnInvite)
        }
    }

    /// Stretches the code into the meeting's keys. Deliberately slow (Argon2id, see
    /// [`KDF_MEMORY_KIB`]): run it off the async runtime.
    pub fn derive(&self) -> MeetKeys {
        let mut out = [0; 64];
        argon2()
            .hash_password_into(&self.0, SALT, &mut out)
            .expect("valid lengths");
        let (key, access) = out.split_at(32);
        MeetKeys {
            secret_key: SecretKey::from_bytes(key.try_into().expect("32 bytes")),
            access: Access(access.try_into().expect("32 bytes")),
        }
    }
}

/// The one Argon2id of both derivations: 128 MiB, 3 passes, 1 lane.
fn argon2() -> Argon2<'static> {
    let params = Params::new(KDF_MEMORY_KIB, KDF_PASSES, 1, None).expect("valid params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

impl TryFrom<String> for ShortCode {
    type Error = InviteError;

    fn try_from(text: String) -> Result<Self, InviteError> {
        Self::parse(&text)
    }
}

impl From<ShortCode> for String {
    fn from(code: ShortCode) -> Self {
        code.to_string()
    }
}

/// `K7QM-2XPD`.
impl fmt::Display for ShortCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = std::str::from_utf8(&self.0).expect("ASCII");
        let (first, second) = text.split_at(SHORT_CODE_LEN / 2);
        write!(f, "{first}-{second}")
    }
}

impl fmt::Debug for ShortCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShortCode(..)")
    }
}

/// What a short code stretches into.
#[derive(Debug)]
pub struct MeetKeys {
    /// The inviter's meeting endpoint key; its public half is the endpoint id both sides know.
    pub secret_key: SecretKey,
    /// What the invitee proves knowing the code with: the endpoint id alone is no secret.
    pub access: Access,
}

/// 256 bits derived from a short code, base64url on the wire.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Access(#[serde(with = "b64")] [u8; 32]);

impl Access {
    /// Compares in constant time.
    pub fn matches(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Access(..)")
    }
}

/// Invitee → inviter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetRequest {
    pub access: Access,
}

/// Inviter → invitee.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MeetResponse {
    /// What to ask with on `coop/pair/1`.
    Invite {
        invite: Invite,
    },
    Refused {
        reason: MeetRefusal,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
pub enum MeetRefusal {
    /// The access secret is wrong: another code that stretches into the same endpoint key.
    #[error("the code does not match")]
    WrongCode,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::pair::{INVITE_VERSION, Nonce, SESSION_CODE_VERSION};

    fn code(text: &str) -> ShortCode {
        ShortCode::parse(text).unwrap()
    }

    #[test]
    fn random_codes_parse_back() {
        let a = ShortCode::random();
        let shown = a.to_string();
        assert_eq!(shown.len(), SHORT_CODE_LEN + 1);
        assert_eq!(&shown[4..5], "-");
        assert_eq!(code(&shown), a);
        assert_ne!(ShortCode::random(), a);
    }

    #[test]
    fn parsing_forgives_case_separators_and_look_alikes() {
        let canonical = code("K7QM-2XPD");
        for typed in ["k7qm2xpd", " K7QM 2XPD\n", "k7-qm-2x-pd", "K 7 Q M 2 X P D"] {
            assert_eq!(code(typed), canonical, "{typed:?}");
        }
        assert_eq!(code("oILl-0000"), code("0111-0000"));
        assert_eq!(code("0111-0000").to_string(), "0111-0000");
    }

    #[test]
    fn rejects_what_is_no_code() {
        for text in [
            "",
            "K7QM-2XP",
            "K7QM-2XPDD",
            "K7QM-2XPU",
            "K7QM_2XPD",
            "K7QM-2XPÉ",
            "coop-for-t3code://invite/abc",
        ] {
            assert!(
                matches!(ShortCode::parse(text), Err(InviteError::NotAnInvite)),
                "{text:?}"
            );
        }
    }

    fn invite(v: u32) -> Invite {
        Invite {
            endpoint_id: SecretKey::from_bytes(&[1; 32]).public(),
            name: "Pau".into(),
            nonce: serde_json::from_value(serde_json::json!(
                "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc"
            ))
            .unwrap(),
            session: String::new(),
            v,
        }
    }

    /// A code fits the invite it was made for and nothing that names another endpoint, secret
    /// or kind; its name is no part of it.
    #[test]
    fn a_code_is_bound_to_its_invite() {
        let session = invite(SESSION_CODE_VERSION);
        let code = ShortCode::of(&session);
        // Pinned: the code shown stays the same across versions, and both sides agree.
        assert_eq!(code.to_string(), PINNED_CODE);
        let renamed = Invite {
            name: "Eve".into(),
            session: "Jam".into(),
            ..session.clone()
        };
        assert_eq!(ShortCode::of(&renamed), code);
        let elsewhere = Invite {
            endpoint_id: SecretKey::generate().public(),
            ..session.clone()
        };
        let other_secret = Invite {
            nonce: Nonce::random(),
            ..session.clone()
        };
        for other in [elsewhere, other_secret, invite(INVITE_VERSION)] {
            assert_ne!(ShortCode::of(&other), code);
        }
        // Stored as its text.
        let json = serde_json::to_value(&code).unwrap();
        assert_eq!(json, serde_json::json!(PINNED_CODE));
        assert_eq!(serde_json::from_value::<ShortCode>(json).unwrap(), code);
        assert!(serde_json::from_value::<ShortCode>(serde_json::json!("nope")).is_err());
    }
    const PINNED_CODE: &str = "2Z2F-Z03B";

    #[test]
    fn derivation_is_pinned() {
        // Both sides must derive alike across versions: this pins the KDF and its parameters.
        let keys = code("K7QM-2XPD").derive();
        assert_eq!(
            keys.secret_key.public().to_string(),
            "c6c2136c1e57ff18d0709a0117470e7df68dac4d80db7b3d3593fed900c90eb1"
        );
        let again = code("k7qm 2xpd").derive();
        assert_eq!(again.secret_key.public(), keys.secret_key.public());
        assert!(again.access.matches(&keys.access));
    }

    #[test]
    fn derivation_separates_codes_and_halves() {
        let a = code("K7QM-2XPD").derive();
        let b = code("K7QM-2XPE").derive();
        assert_ne!(a.secret_key.public(), b.secret_key.public());
        assert!(!a.access.matches(&b.access));
        // The access secret is not the key: knowing the endpoint (and key) gives no access.
        assert_ne!(a.secret_key.to_bytes(), a.access.0);
        // Ours alone: the bare Argon2id of the code with another salt is unrelated.
        let mut other = [0; 64];
        Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(KDF_MEMORY_KIB, KDF_PASSES, 1, Some(64)).unwrap(),
        )
        .hash_password_into(b"K7QM2XPD", b"another-app/meet/1", &mut other)
        .unwrap();
        assert_ne!(&other[..32], a.secret_key.to_bytes().as_slice());
    }

    #[test]
    fn message_shapes() {
        let refused = MeetResponse::Refused {
            reason: MeetRefusal::WrongCode,
        };
        assert_eq!(
            serde_json::to_value(refused).unwrap(),
            serde_json::json!({"type": "refused", "reason": "wrongCode"})
        );
        let request = MeetRequest {
            access: code("K7QM-2XPD").derive().access,
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["access"].as_str().unwrap().len(), 43);
        let back: MeetRequest = serde_json::from_value(json).unwrap();
        assert!(back.access.matches(&request.access));
    }
}
