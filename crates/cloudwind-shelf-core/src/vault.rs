//! The encryption of locked collections (docs/LOCKED_COLLECTIONS.md): sealing for a public key,
//! the envelope of an item, the file format and the recovery code. No storage and no prompts.

use std::{
    collections::BTreeMap,
    fmt,
    io::{self, Read, Seek, SeekFrom, Write},
};

use aes_gcm::{
    aead::{rand_core::RngCore, Aead, AeadInPlace, KeyInit, OsRng, Payload},
    Aes256Gcm, Key, Nonce, Tag,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hkdf::Hkdf;
use p256::{ecdh, elliptic_curve::sec1::ToEncodedPoint, PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::{Result, ShelfError};

pub const ITEM_PURPOSE: &str = "slipstream-item/1";
/// Plaintext bytes in one piece of an encrypted file.
pub const PIECE: usize = 256 * 1024;
const TAG: usize = 16;
const PUBLIC: usize = 65;
const CODE_CHARS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 25;
/// A larger envelope moves its text into the file.
pub const MAX_ENVELOPE: usize = 900 * 1024;

fn unreadable() -> ShelfError {
    ShelfError::InvalidInput("This item can't be read. It may be damaged.".into())
}

fn derive(input: &[u8], salt: &[u8], info: &str) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(Some(salt), input)
        .expand(info.as_bytes(), key.as_mut())
        .expect("32 bytes is a valid length");
    key
}

fn cipher(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key))
}

/// A P-256 key pair: a vault, or the key with which a device receives vaults.
#[derive(Clone)]
pub struct KeyPair {
    secret: SecretKey,
    public: [u8; PUBLIC],
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyPair({})", self.id())
    }
}

fn encoded(key: &PublicKey) -> [u8; PUBLIC] {
    let mut bytes = [0; PUBLIC];
    bytes.copy_from_slice(key.to_encoded_point(false).as_bytes());
    bytes
}

impl KeyPair {
    pub fn generate() -> Self {
        Self::new(SecretKey::random(&mut OsRng))
    }

    fn new(secret: SecretKey) -> Self {
        let public = encoded(&secret.public_key());
        Self { secret, public }
    }

    pub fn from_secret(bytes: &[u8]) -> Result<Self> {
        SecretKey::from_slice(bytes)
            .map(Self::new)
            .map_err(|_| unreadable())
    }

    pub fn secret(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.secret.to_bytes().to_vec())
    }

    pub fn public(&self) -> &[u8; PUBLIC] {
        &self.public
    }

    pub fn id_bytes(&self) -> [u8; 8] {
        let mut id = [0; 8];
        id.copy_from_slice(&Sha256::digest(self.public)[..8]);
        id
    }

    /// The vault id: 16 hex digits.
    pub fn id(&self) -> String {
        hex(&self.id_bytes())
    }

    pub fn open(&self, purpose: &str, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let (head, body) = sealed.split_at_checked(1 + PUBLIC).ok_or_else(unreadable)?;
        if head[0] != 1 {
            return Err(ShelfError::InvalidInput(
                "This was locked by a newer version of Slipstream. Update Slipstream to open it."
                    .into(),
            ));
        }
        let sender = PublicKey::from_sec1_bytes(&head[1..]).map_err(|_| unreadable())?;
        let shared = ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), sender.as_affine());
        let key = box_key(shared.raw_secret_bytes(), &head[1..], &self.public);
        cipher(&key)
            .decrypt(
                &Nonce::default(),
                Payload {
                    msg: body,
                    aad: purpose.as_bytes(),
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| unreadable())
    }
}

fn box_key(shared: &[u8], ephemeral: &[u8], recipient: &[u8]) -> Zeroizing<[u8; 32]> {
    derive(shared, &[ephemeral, recipient].concat(), "slipstream-box/1")
}

/// Seal `bytes` for the holder of `recipient`'s private key. Needs no unlock.
pub fn seal_for(recipient: &[u8], purpose: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    seal_with(&KeyPair::generate(), recipient, purpose, bytes)
}

fn seal_with(once: &KeyPair, recipient: &[u8], purpose: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let recipient = PublicKey::from_sec1_bytes(recipient).map_err(|_| unreadable())?;
    let shared = ecdh::diffie_hellman(once.secret.to_nonzero_scalar(), recipient.as_affine());
    let key = box_key(
        shared.raw_secret_bytes(),
        &once.public,
        &encoded(&recipient),
    );
    let sealed = cipher(&key)
        .encrypt(
            &Nonce::default(),
            Payload {
                msg: bytes,
                aad: purpose.as_bytes(),
            },
        )
        .map_err(|_| unreadable())?;
    let mut out = Vec::with_capacity(1 + PUBLIC + sealed.len());
    out.push(1);
    out.extend_from_slice(&once.public);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub fn vault_purpose(vault: &str, member: &str) -> String {
    format!("slipstream-vault/1\n{vault}\n{member}")
}

/// A new recovery code, as shown: `K7MPQ-4XQ2R-…`.
pub fn new_code() -> Zeroizing<String> {
    let mut random = Zeroizing::new([0u8; CODE_LEN]);
    OsRng.fill_bytes(random.as_mut());
    let mut code = Zeroizing::new(String::with_capacity(CODE_LEN + 4));
    for (i, byte) in random.iter().enumerate() {
        if i > 0 && i % 5 == 0 {
            code.push('-');
        }
        code.push(char::from(CODE_CHARS[usize::from(byte & 31)]));
    }
    code
}

/// What was typed, as it was shown but without dashes. `None` if it cannot be a code.
pub fn normalize_code(typed: &str) -> Option<Zeroizing<String>> {
    let mut code = Zeroizing::new(String::with_capacity(CODE_LEN));
    for c in typed.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !c.is_ascii() || !CODE_CHARS.contains(&(c as u8)) || code.len() == CODE_LEN {
            return None;
        }
        code.push(c);
    }
    (code.len() == CODE_LEN).then_some(code)
}

fn code_key(code: &str, vault: &[u8; 8]) -> Option<Zeroizing<[u8; 32]>> {
    let code = normalize_code(code)?;
    Some(derive(code.as_bytes(), vault, "slipstream-recovery/1"))
}

pub fn seal_with_code(vault: &KeyPair, code: &str) -> Result<Vec<u8>> {
    let key = code_key(code, &vault.id_bytes()).ok_or_else(unreadable)?;
    cipher(&key)
        .encrypt(&Nonce::default(), vault.secret().as_slice())
        .map_err(|_| unreadable())
}

/// `None` if the code is not the right one.
pub fn open_with_code(vault: &str, sealed: &[u8], code: &str) -> Option<KeyPair> {
    let id: [u8; 8] = unhex(vault)?.try_into().ok()?;
    let key = code_key(code, &id)?;
    let secret = Zeroizing::new(cipher(&key).decrypt(&Nonce::default(), sealed).ok()?);
    KeyPair::from_secret(&secret)
        .ok()
        .filter(|pair| pair.id() == vault)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeLink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Everything about a sealed item that is not a star, a membership, its time or its device.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    /// `text`, `link`, `color`, `image` or `file`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub formats: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<EnvelopeLink>,
    /// Where it was before it was sealed: `all` and collection uids.
    #[serde(default, rename = "in", skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<String>,
    /// It was protected by itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

impl fmt::Debug for Envelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print what is locked.
        f.debug_struct("Envelope")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Zeroize for Envelope {
    fn zeroize(&mut self) {
        for value in [
            &mut self.text,
            &mut self.title,
            &mut self.name,
            &mut self.key,
            &mut self.thumb,
        ]
        .into_iter()
        .flatten()
        {
            value.zeroize();
        }
        for value in self.formats.values_mut() {
            value.zeroize();
        }
    }
}

impl Envelope {
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|_| unreadable())
    }

    /// `sealed` as stored with an item: the vault id, then the box.
    pub fn seal(&self, vault: &KeyPair) -> Result<Vec<u8>> {
        let mut sealed = vault.id_bytes().to_vec();
        sealed.extend(seal_for(&vault.public, ITEM_PURPOSE, &self.encode()?)?);
        Ok(sealed)
    }

    pub fn open<'a>(
        sealed: &[u8],
        vaults: impl IntoIterator<Item = &'a KeyPair>,
    ) -> Result<Option<Zeroizing<Self>>> {
        let (id, body) = sealed.split_at_checked(8).ok_or_else(unreadable)?;
        let Some(vault) = vaults.into_iter().find(|vault| vault.id_bytes() == *id) else {
            return Ok(None);
        };
        let envelope: Zeroizing<Self> = serde_json::from_slice(&vault.open(ITEM_PURPOSE, body)?)
            .map(Zeroizing::new)
            .map_err(|_| unreadable())?;
        if envelope.v != 1 {
            return Err(unreadable());
        }
        Ok(Some(envelope))
    }

    pub fn file_key(&self) -> Result<Option<FileKey>> {
        self.key.as_deref().map(FileKey::from_base64).transpose()
    }
}

/// The key of one encrypted file.
pub struct FileKey(Zeroizing<[u8; 32]>);

fn piece_nonce(index: u64, last: bool) -> Nonce<aes_gcm::aead::consts::U12> {
    let mut nonce = [0; 12];
    nonce[0] = u8::from(last);
    nonce[4..].copy_from_slice(&index.to_be_bytes());
    nonce.into()
}

impl FileKey {
    pub fn generate() -> Self {
        let mut key = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(key.as_mut());
        Self(key)
    }

    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0.as_ref())
    }

    pub fn from_base64(text: &str) -> Result<Self> {
        let bytes = Zeroizing::new(STANDARD.decode(text).map_err(|_| unreadable())?);
        let mut key = Zeroizing::new([0; 32]);
        if bytes.len() != key.len() {
            return Err(unreadable());
        }
        key.copy_from_slice(&bytes);
        Ok(Self(key))
    }

    /// Encrypt all of `from`. Returns the plain size, the encrypted size and its SHA-256.
    pub fn encrypt(
        &self,
        mut from: impl Read,
        mut to: impl Write,
    ) -> io::Result<(u64, u64, String)> {
        let cipher = cipher(&self.0);
        let mut digest = Sha256::new();
        let mut piece = Zeroizing::new(vec![0; PIECE]);
        let mut next = Zeroizing::new(vec![0; PIECE]);
        let mut filled = fill(&mut from, &mut piece)?;
        let (mut plain, mut written, mut index) = (0, 0, 0);
        loop {
            // Only a full piece can have one after it.
            let after = if filled == PIECE {
                fill(&mut from, &mut next)?
            } else {
                0
            };
            let last = after == 0;
            let tag = cipher
                .encrypt_in_place_detached(&piece_nonce(index, last), b"", &mut piece[..filled])
                .map_err(|_| io::Error::other("encryption failed"))?;
            for part in [&piece[..filled], tag.as_slice()] {
                digest.update(part);
                to.write_all(part)?;
                written += part.len() as u64;
            }
            plain += filled as u64;
            if last {
                return Ok((plain, written, hex(&digest.finalize())));
            }
            std::mem::swap(&mut piece, &mut next);
            filled = after;
            index += 1;
        }
    }

    pub fn decrypt(&self, from: impl Read + Seek, mut to: impl Write) -> io::Result<u64> {
        let mut reader = FileReader::new(self, from)?;
        let mut buf = Zeroizing::new(vec![0; PIECE]);
        let mut total = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                return Ok(total);
            }
            to.write_all(&buf[..n])?;
            total += n as u64;
        }
    }
}

fn fill(from: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match from.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// The plain content of an encrypted file, from any position, one piece in memory.
pub struct FileReader<R> {
    cipher: Aes256Gcm,
    from: R,
    pieces: u64,
    size: u64,
    at: u64,
    piece: Zeroizing<Vec<u8>>,
    loaded: Option<u64>,
}

impl<R: Read + Seek> FileReader<R> {
    pub fn new(key: &FileKey, mut from: R) -> io::Result<Self> {
        let sealed = from.seek(SeekFrom::End(0))?;
        let full = (PIECE + TAG) as u64;
        let pieces = sealed.div_ceil(full);
        // The last piece holds at least its tag, and only a whole file of nothing is empty.
        let tail = sealed - pieces.saturating_sub(1) * full;
        if pieces == 0 || tail < TAG as u64 || (pieces > 1 && tail == TAG as u64) {
            return Err(damaged());
        }
        Ok(Self {
            cipher: cipher(&key.0),
            from,
            pieces,
            size: sealed - pieces * TAG as u64,
            at: 0,
            piece: Zeroizing::new(Vec::new()),
            loaded: None,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    fn load(&mut self, index: u64) -> io::Result<()> {
        if self.loaded == Some(index) {
            return Ok(());
        }
        self.loaded = None;
        self.from
            .seek(SeekFrom::Start(index * (PIECE + TAG) as u64))?;
        self.piece.resize(PIECE + TAG, 0);
        let filled = fill(&mut self.from, &mut self.piece)?;
        let body = filled.checked_sub(TAG).ok_or_else(damaged)?;
        let tag = Tag::clone_from_slice(&self.piece[body..filled]);
        self.piece.truncate(body);
        self.cipher
            .decrypt_in_place_detached(
                &piece_nonce(index, index + 1 == self.pieces),
                b"",
                &mut self.piece,
                &tag,
            )
            .map_err(|_| damaged())?;
        self.loaded = Some(index);
        Ok(())
    }
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The encrypted file is damaged")
}

impl<R: Read + Seek> Read for FileReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Also proves that an empty file is really the whole file.
        if self.at >= self.size && !(self.size == 0 && self.loaded.is_none()) {
            return Ok(0);
        }
        self.load(self.at / PIECE as u64)?;
        let start = (self.at % PIECE as u64) as usize;
        let n = buf.len().min(self.piece.len() - start);
        buf[..n].copy_from_slice(&self.piece[start..start + n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for FileReader<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.size.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

#[cfg(test)]
#[path = "vault_tests.rs"]
mod tests;
