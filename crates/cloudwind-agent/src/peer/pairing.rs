//! Shared identity, error, and key-derivation helpers for device enrollment and sessions.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::PeerOs;

pub(super) const MAX_CONTROL_BODY: u64 = 8192;

#[derive(Clone, Serialize)]
pub(super) struct Device {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Session {
    pub session: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Failure {
    #[serde(skip)]
    pub status: u16,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempts_left: Option<u8>,
    /// With `removed`: the signed removal, so the caller need not take our word for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<super::members::Member>,
}

impl Failure {
    pub fn new(status: u16, error: &str) -> Self {
        Self {
            status,
            error: error.into(),
            attempts_left: None,
            members: Vec::new(),
        }
    }
}

pub(super) fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) type Secret = Zeroizing<[u8; 32]>;

pub(super) fn mac(key: &[u8], parts: &[&[u8]]) -> Secret {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC supports arbitrary key sizes");
    for part in parts {
        hmac.update(part);
    }
    let mut result = hmac.finalize().into_bytes();
    let secret = Zeroizing::new(result.into());
    use zeroize::Zeroize as _;
    result.as_mut_slice().zeroize();
    secret
}

pub(super) fn join_input(server: &str, client: &str, session: &str) -> String {
    format!("slipstream-join/1\n{server}\n{client}\n{session}")
}
