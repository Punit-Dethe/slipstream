//! Sealed payload envelope for user-protected items, plus the per-item OS-auth session window.
//!
//! # Envelope
//! Detected secrets seal their plaintext UTF-8 bytes directly (format v0, kept for existing
//! rows). Items the user protects with "Protect" seal a small binary envelope instead, so the
//! original payload type, rich formats and file details survive a later "Unprotect":
//!
//! ```text
//! "\0CWP1" | ptype u8 | size u64 LE | kind, text, html, rtf, file_name, mime, file_key
//! ```
//! Each trailing field is `u32 LE length` + bytes (`u32::MAX` = absent). The envelope only ever
//! exists in memory: it is sealed by the OS sealer (DPAPI / Keychain / Secret Service) before it
//! touches SQLite, and every in-memory copy is zeroized on drop.
//!
//! Protected *files* keep their bytes in an app-owned sealed blob (`<shelf>/sealed/<id>.cws`,
//! streamed XChaCha20-Poly1305 via `cloudwind-core`); the envelope holds that blob's random data
//! key, so the key is itself sealed by the OS.
//!
//! # Session window
//! [`SecretSessions`] records "authenticated until T" per item. It never holds plaintext.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use zeroize::Zeroize;

use crate::{model::Kind, ItemId, Result, ShelfError};

/// How long one successful OS authentication unlocks an item for every action.
pub const SECRET_SESSION_WINDOW: Duration = Duration::from_secs(60);

/// Authoritative lock state of an item, owned by the backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionState {
    /// Item is not protected; every action is unrestricted.
    Unprotected,
    /// Item is protected and currently locked; restricted actions require unlocking first.
    Locked,
    /// Item is protected and currently unlocked; all actions are enabled until `remaining` ends.
    /// `remaining` is `None` when OS authentication is turned off in settings.
    Unlocked { remaining: Option<Duration> },
}

/// Every distinct action a user or UI can attempt on a shelf item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemAction {
    /// Allowed even while Locked (metadata/organization only; never exposes or destroys content).
    Star,
    Categorize,
    RenameTitle,
    /// Restricted while Locked; enabled for the full backend unlock window once Unlocked.
    Preview,
    Copy,
    Open,
    DragExternal,
    Send,
    EditValue,
    Delete,
    Unprotect,
}

impl ItemAction {
    /// Whether this action is restricted in the [`ProtectionState::Locked`] state.
    pub const fn requires_unlock(self) -> bool {
        !matches!(self, Self::Star | Self::Categorize | Self::RenameTitle)
    }
}

impl ProtectionState {
    pub const fn is_unlocked(self) -> bool {
        matches!(self, Self::Unprotected | Self::Unlocked { .. })
    }

    pub const fn is_locked(self) -> bool {
        matches!(self, Self::Locked)
    }

    pub const fn remaining(self) -> Option<Duration> {
        match self {
            Self::Unlocked { remaining } => remaining,
            _ => None,
        }
    }

    /// Whether `action` is permitted in this protection state.
    pub const fn allows(self, action: ItemAction) -> bool {
        !action.requires_unlock() || self.is_unlocked()
    }
}

const MAGIC: &[u8; 5] = b"\0CWP1";
const ABSENT: u32 = u32::MAX;

/// Original payload type of a protected item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedType {
    Text,
    Url,
    Hex,
    File,
}

impl ProtectedType {
    fn byte(self) -> u8 {
        match self {
            Self::Text => 0,
            Self::Url => 1,
            Self::Hex => 2,
            Self::File => 3,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0 => Self::Text,
            1 => Self::Url,
            2 => Self::Hex,
            3 => Self::File,
            _ => return None,
        })
    }
}

/// Decrypted contents of a concealed item. Every byte buffer is zeroized on drop.
pub struct ProtectedPayload {
    pub ptype: ProtectedType,
    pub kind: Kind,
    /// Text, URL or hex colour; empty for files.
    pub text: String,
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
    /// Files only: original name, MIME type, size and the sealed blob's data key.
    pub file_name: String,
    pub mime: String,
    pub size: u64,
    pub file_key: Option<String>,
    /// `false` for detected secrets stored as bare UTF-8 (format v0).
    pub enveloped: bool,
}

impl std::fmt::Debug for ProtectedPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print plaintext.
        f.debug_struct("ProtectedPayload")
            .field("ptype", &self.ptype)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Drop for ProtectedPayload {
    fn drop(&mut self) {
        self.text.zeroize();
        if let Some(b) = self.html.as_mut() {
            b.zeroize();
        }
        if let Some(b) = self.rtf.as_mut() {
            b.zeroize();
        }
        self.file_name.zeroize();
        if let Some(k) = self.file_key.as_mut() {
            k.zeroize();
        }
    }
}

impl ProtectedPayload {
    /// A text-like payload (text, link, colour) with optional rich formats.
    pub fn text(ptype: ProtectedType, kind: Kind, text: String) -> Self {
        Self {
            ptype,
            kind,
            text,
            html: None,
            rtf: None,
            file_name: String::new(),
            mime: String::new(),
            size: 0,
            file_key: None,
            enveloped: true,
        }
    }

    pub fn is_file(&self) -> bool {
        self.ptype == ProtectedType::File
    }

    /// Serialize into the in-memory envelope (caller seals it, then drops it: it zeroizes).
    pub fn encode(&self) -> ZeroizingBytes {
        if !self.enveloped {
            return ZeroizingBytes(self.text.as_bytes().to_vec());
        }
        let mut out = Vec::with_capacity(
            64 + self.text.len()
                + self.html.as_ref().map_or(0, Vec::len)
                + self.rtf.as_ref().map_or(0, Vec::len)
                + self.file_name.len(),
        );
        out.extend_from_slice(MAGIC);
        out.push(self.ptype.byte());
        out.extend_from_slice(&self.size.to_le_bytes());
        let fields: [Option<&[u8]>; 7] = [
            Some(self.kind.as_str().as_bytes()),
            Some(self.text.as_bytes()),
            self.html.as_deref(),
            self.rtf.as_deref(),
            Some(self.file_name.as_bytes()),
            Some(self.mime.as_bytes()),
            self.file_key.as_deref().map(str::as_bytes),
        ];
        for field in fields {
            match field {
                Some(bytes) => {
                    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    out.extend_from_slice(bytes);
                }
                None => out.extend_from_slice(&ABSENT.to_le_bytes()),
            }
        }
        ZeroizingBytes(out)
    }

    /// Parse unsealed bytes. Bare UTF-8 (detected secrets) becomes a plain text payload.
    /// Consumes and zeroizes `bytes`.
    pub fn decode(bytes: Vec<u8>) -> Result<Self> {
        let bytes = ZeroizingBytes(bytes);
        let data = bytes.0.as_slice();
        if !data.starts_with(MAGIC) {
            let text = std::str::from_utf8(data)
                .map_err(|_| ShelfError::Other(anyhow::anyhow!("sealed secret is not valid UTF-8")))?
                .to_owned();
            let mut payload = Self::text(ProtectedType::Text, Kind::Text, text);
            payload.enveloped = false;
            return Ok(payload);
        }
        let bad = || ShelfError::Other(anyhow::anyhow!("corrupted protected item envelope"));
        let mut pos = MAGIC.len();
        let ptype = data.get(pos).copied().and_then(ProtectedType::from_byte).ok_or_else(bad)?;
        pos += 1;
        let size = u64::from_le_bytes(data.get(pos..pos + 8).ok_or_else(bad)?.try_into().map_err(|_| bad())?);
        pos += 8;
        let mut next = || -> Result<Option<Vec<u8>>> {
            let len = u32::from_le_bytes(
                data.get(pos..pos + 4).ok_or_else(bad)?.try_into().map_err(|_| bad())?,
            );
            pos += 4;
            if len == ABSENT {
                return Ok(None);
            }
            let end = pos.checked_add(len as usize).ok_or_else(bad)?;
            let field = data.get(pos..end).ok_or_else(bad)?.to_vec();
            pos = end;
            Ok(Some(field))
        };
        let utf8 = |v: Option<Vec<u8>>| -> Result<String> {
            String::from_utf8(v.unwrap_or_default()).map_err(|e| {
                let mut raw = e.into_bytes();
                raw.zeroize();
                bad()
            })
        };
        let kind_str = utf8(next()?)?;
        let text = utf8(next()?)?;
        let html = next()?;
        let rtf = next()?;
        let file_name = utf8(next()?)?;
        let mime = utf8(next()?)?;
        let file_key = next()?.map(|v| utf8(Some(v))).transpose()?;
        let kind = Kind::ALL
            .into_iter()
            .find(|k| k.as_str() == kind_str)
            .unwrap_or(Kind::Text);
        Ok(Self {
            ptype,
            kind,
            text,
            html,
            rtf,
            file_name,
            mime,
            size,
            file_key,
            enveloped: true,
        })
    }
}

/// A byte buffer that is overwritten with zeros when dropped.
pub struct ZeroizingBytes(pub Vec<u8>);

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::ops::Deref for ZeroizingBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// Per-item "authenticated until" markers. One successful OS authentication unlocks every item
/// it was requested for (a single card, or every concealed card in a multi-selection action) for
/// [`SECRET_SESSION_WINDOW`]. Holds no plaintext. Closing the shelf calls [`Self::end_all`].
#[derive(Debug, Default)]
pub struct SecretSessions {
    until: Mutex<HashMap<ItemId, Instant>>,
}

impl SecretSessions {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<ItemId, Instant>> {
        self.until.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `id` has an unexpired session at `now`.
    pub fn is_unlocked(&self, id: &ItemId, now: Instant) -> bool {
        self.remaining(id, now).is_some()
    }

    /// Remaining unlock duration for `id` at `now` (`None` if locked or expired).
    pub fn remaining(&self, id: &ItemId, now: Instant) -> Option<Duration> {
        self.map()
            .get(id)
            .and_then(|&until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    /// Whether any item currently holds an unexpired unlock window at `now`.
    pub fn has_active(&self, now: Instant) -> bool {
        let mut map = self.map();
        map.retain(|_, t| *t > now);
        !map.is_empty()
    }

    /// Start a session for every locked/expired id in `ids`, from `now`.
    /// Preserves any existing unexpired timer so an already-unlocked item is never silently
    /// reset back to 60 s by an unrelated action.
    pub fn grant(&self, ids: &[ItemId], now: Instant) {
        let until = now + SECRET_SESSION_WINDOW;
        let mut map = self.map();
        map.retain(|_, t| *t > now);
        for id in ids {
            map.entry(id.clone()).or_insert(until);
        }
    }

    /// Immediately re-lock one item, ending its unlock window.
    pub fn lock(&self, id: &ItemId) {
        self.map().remove(id);
    }

    /// Drop the session of one item (deleted, unprotected).
    pub fn forget(&self, id: &ItemId) {
        self.map().remove(id);
    }

    /// End every session.
    pub fn end_all(&self) {
        self.map().clear();
    }

    /// Succeed without prompting when auth is off or every id is already unlocked; otherwise
    /// call `authenticate` once (outside the lock) and, on success, unlock all of `ids` from the
    /// moment the prompt returned (`clock()`).
    pub fn authorize(
        &self,
        ids: &[ItemId],
        require_auth: bool,
        clock: impl Fn() -> Instant,
        authenticate: impl FnOnce() -> std::result::Result<bool, String>,
    ) -> Result<()> {
        if !require_auth || ids.is_empty() {
            return Ok(());
        }
        let now = clock();
        if ids.iter().all(|id| self.is_unlocked(id, now)) {
            return Ok(());
        }
        match authenticate() {
            Ok(true) => {
                self.grant(ids, clock());
                Ok(())
            }
            Ok(false) => Err(ShelfError::InvalidInput("Authentication cancelled".into())),
            Err(err) => Err(ShelfError::Other(anyhow::anyhow!(
                "Authentication unavailable: {err}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn envelope_roundtrips_and_bare_text_decodes_as_v0() {
        let mut p = ProtectedPayload::text(ProtectedType::Url, Kind::Link, "https://x.test/?k=sk-test-XXXX".into());
        p.html = Some(b"<b>sk-test-XXXX</b>".to_vec());
        let bytes = p.encode().0.clone();
        let back = ProtectedPayload::decode(bytes).unwrap();
        assert_eq!(back.ptype, ProtectedType::Url);
        assert_eq!(back.kind, Kind::Link);
        assert_eq!(back.text, "https://x.test/?k=sk-test-XXXX");
        assert_eq!(back.html.as_deref(), Some(&b"<b>sk-test-XXXX</b>"[..]));
        assert!(back.rtf.is_none() && back.file_key.is_none());

        let mut f = ProtectedPayload::text(ProtectedType::File, Kind::File, String::new());
        f.file_name = "report.pdf".into();
        f.mime = "application/pdf".into();
        f.size = 1234;
        f.file_key = Some("k".repeat(43));
        let back = ProtectedPayload::decode(f.encode().0.clone()).unwrap();
        assert!(back.is_file());
        assert_eq!((back.file_name.as_str(), back.size), ("report.pdf", 1234));

        let raw = ProtectedPayload::decode(b"sk-test-XXXX".to_vec()).unwrap();
        assert!(!raw.enveloped);
        assert_eq!(raw.text, "sk-test-XXXX");
        assert_eq!(&*raw.encode(), b"sk-test-XXXX");
        assert!(ProtectedPayload::decode(b"\0CWP1\x09".to_vec()).is_err());
    }

    #[test]
    fn session_skips_reauth_within_window_and_expires_after() {
        let sessions = SecretSessions::default();
        let t0 = Instant::now();
        let now = Cell::new(t0);
        let prompts = Cell::new(0);
        let a = ItemId("a".into());
        let b = ItemId("b".into());
        let auth = || {
            prompts.set(prompts.get() + 1);
            Ok(true)
        };
        sessions.authorize(&[a.clone(), b.clone()], true, || now.get(), auth).unwrap();
        assert_eq!(prompts.get(), 1);
        now.set(t0 + Duration::from_secs(59));
        sessions.authorize(&[a.clone()], true, || now.get(), auth).unwrap();
        sessions.authorize(&[b.clone()], true, || now.get(), auth).unwrap();
        assert_eq!(prompts.get(), 1, "one auth unlocks the whole multi-selection");
        now.set(t0 + Duration::from_secs(60));
        sessions.authorize(&[a.clone()], true, || now.get(), auth).unwrap();
        assert_eq!(prompts.get(), 2, "the window ends after 60 s");
        sessions.end_all();
        sessions.authorize(&[a.clone()], true, || now.get(), auth).unwrap();
        assert_eq!(prompts.get(), 3, "closing the shelf ends the window");
        // Auth off: never prompts.
        sessions.end_all();
        sessions.authorize(&[a.clone()], false, || now.get(), auth).unwrap();
        assert_eq!(prompts.get(), 3);
        // Cancel keeps it locked.
        let err = sessions
            .authorize(&[b.clone()], true, || now.get(), || Ok(false))
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!(!sessions.is_unlocked(&b, now.get()));
    }
}
