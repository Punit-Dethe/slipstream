use cloudwind_core::base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::cloud::hub::SealingKey;
use crate::peer::pairing::{mac, valid_hex, Secret};

pub(super) const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub(super) const LIMIT: usize = 180_000;

pub(super) fn code(raw: &str) -> Option<Zeroizing<String>> {
    let mut code = Zeroizing::new(String::with_capacity(8));
    for byte in raw
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'-')
    {
        let byte = match byte.to_ascii_uppercase() {
            b'O' => b'0',
            b'I' | b'L' => b'1',
            byte => byte,
        };
        if code.len() == 8 || !CODE_ALPHABET.contains(&byte) {
            return None;
        }
        code.push(char::from(byte));
    }
    (code.len() == 8).then_some(code)
}

pub(super) fn new_code() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0u8; 8]);
    cloudwind_core::fill_random(&mut *bytes);
    Zeroizing::new(
        bytes
            .iter()
            .map(|byte| char::from(CODE_ALPHABET[(byte & 31) as usize]))
            .collect(),
    )
}

pub(super) fn address() -> String {
    let mut bytes = [0u8; 16];
    cloudwind_core::fill_random(&mut bytes);
    let mut out = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(super) fn room(meeting: &str) -> Zeroizing<String> {
    Zeroizing::new(
        URL_SAFE_NO_PAD.encode(mac(b"slipstream-add/1", &[b"room\n", meeting.as_bytes()]).as_ref()),
    )
}

pub(super) fn marker(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))[..16].into()
}

#[derive(Serialize, Deserialize)]
pub(super) struct Frame {
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub b: Zeroizing<String>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("from", &self.from)
            .field("to", &self.to)
            .finish_non_exhaustive()
    }
}

impl Frame {
    pub fn clear<T: Serialize>(from: &str, to: Option<&str>, value: &T) -> Option<Self> {
        let mut body = Zeroizing::new(vec![0]);
        serde_json::to_writer(&mut *body, value).ok()?;
        if body.len() > LIMIT + 1 {
            return None;
        }
        if body.len() < 41 {
            body.resize(41, b' ');
        }
        Some(Self {
            from: from.into(),
            to: to.map(str::to_owned),
            b: Zeroizing::new(STANDARD.encode(&*body)),
        })
    }

    pub fn read<T: DeserializeOwned>(&self, type_byte: u8, key: Option<&SealingKey>) -> Option<T> {
        if !valid_hex(&self.from, 32)
            || self.to.as_ref().is_some_and(|to| !valid_hex(to, 32))
            || self.b.len() > (LIMIT + 29).div_ceil(3) * 4
        {
            return None;
        }
        let mut bytes = Zeroizing::new(STANDARD.decode(self.b.as_str()).ok()?);
        if *bytes.first()? != type_byte {
            return None;
        }
        if let Some(key) = key {
            bytes.remove(0);
            let body = key.open(bytes, &aad(&self.from, self.to.as_deref()))?;
            if body.len() > LIMIT {
                return None;
            }
            serde_json::from_slice(&body).ok()
        } else {
            if bytes.len() - 1 > LIMIT {
                return None;
            }
            serde_json::from_slice(&bytes[1..]).ok()
        }
    }

    pub fn sealed<T: Serialize>(
        from: &str,
        to: Option<&str>,
        kind: u8,
        key: &SealingKey,
        value: &T,
    ) -> Option<Self> {
        let plain = Zeroizing::new(serde_json::to_vec(value).ok()?);
        if plain.len() > LIMIT {
            return None;
        }
        let sealed = key.seal(&plain, &aad(from, to))?;
        let mut body = Zeroizing::new(Vec::with_capacity(sealed.len() + 1));
        body.push(kind);
        body.extend_from_slice(&sealed);
        Some(Self {
            from: from.into(),
            to: to.map(str::to_owned),
            b: Zeroizing::new(STANDARD.encode(&*body)),
        })
    }

    #[cfg(test)]
    pub fn sealed_at(
        from: &str,
        to: Option<&str>,
        kind: u8,
        key: &SealingKey,
        plain: &[u8],
        nonce: [u8; 12],
    ) -> Option<Self> {
        if plain.len() > LIMIT {
            return None;
        }
        let sealed = key.seal_at(plain, &aad(from, to), nonce)?;
        let mut body = Zeroizing::new(Vec::with_capacity(sealed.len() + 1));
        body.push(kind);
        body.extend_from_slice(&sealed);
        Some(Self {
            from: from.into(),
            to: to.map(str::to_owned),
            b: Zeroizing::new(STANDARD.encode(&*body)),
        })
    }
}

pub(super) fn aad(from: &str, to: Option<&str>) -> String {
    format!("slipstream-add/1\n{from}\n{}", to.unwrap_or("*"))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub(super) enum Clear {
    Find,
    Ready,
    Hi { msg: String },
    Ok { mac: Zeroizing<String> },
    No,
    Closed,
}

pub(super) struct Keys {
    pub seal: SealingKey,
    n: Secret,
    s: Secret,
    pub session: String,
}

impl Keys {
    pub fn start(is_new: bool, code: &str, n: &str, s: &str) -> (Spake2<Ed25519Group>, Vec<u8>) {
        let n = Identity::new(format!("slipstream-add/1|n|{n}").as_bytes());
        let s = Identity::new(format!("slipstream-add/1|s|{s}").as_bytes());
        let password = Password::new(code.as_bytes());
        if is_new {
            Spake2::start_a(&password, &n, &s)
        } else {
            Spake2::start_b(&password, &n, &s)
        }
    }

    pub fn finish(
        state: Spake2<Ed25519Group>,
        n: &str,
        s: &str,
        msg_n: &[u8],
        msg_s: &[u8],
        is_new: bool,
    ) -> Option<Self> {
        let shared = Zeroizing::new(state.finish(if is_new { msg_s } else { msg_n }).ok()?);
        let derive = |label: &[u8]| mac(&shared, &[label, b"\0", n.as_bytes(), s.as_bytes()]);
        let mut transcript = Sha256::new();
        for part in [n.as_bytes(), s.as_bytes(), msg_n, msg_s] {
            transcript.update(part);
        }
        let transcript = transcript.finalize();
        let session = derive(b"session")[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Some(Self {
            seal: SealingKey::new(derive(b"seal").as_ref()),
            n: mac(derive(b"confirm-n").as_ref(), &[&transcript]),
            s: mac(derive(b"confirm-s").as_ref(), &[&transcript]),
            session,
        })
    }

    pub fn confirmation(&self, is_new: bool) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(if is_new { &*self.n } else { &*self.s }))
    }

    pub fn accepts(&self, encoded: &str, from_new: bool) -> bool {
        let Some(bytes) = STANDARD.decode(encoded).ok().map(Zeroizing::new) else {
            return false;
        };
        let expected = if from_new { &*self.n } else { &*self.s };
        bool::from(expected.as_slice().ct_eq(&bytes))
    }
}

pub(super) fn scan_key(token: &str) -> SealingKey {
    SealingKey::new(mac(token.as_bytes(), &[b"slipstream-add/1 seal"]).as_ref())
}
