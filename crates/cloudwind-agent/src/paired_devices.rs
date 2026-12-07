//! Persistent per-phone pairing records and LAN authentication.
//!
//! Each newly paired phone redeems a single-use pairing offer (`pair_token` from the pairing QR)
//! over pinned TLS (`POST /lan/v1/pair`) and receives its own random 32-byte LAN bearer token.
//! Only the SHA-256 hash of each token is stored in `<state_dir>/paired_devices.json`.
//!
//! Upgrade / migration path:
//! - Before per-phone pairing, phones authenticated with `HMAC-SHA256(library_key, "cloudwind/lan-auth/v1")`.
//! - When `paired_devices.json` does not exist yet, legacy shared-key auth remains accepted and is
//!   represented as a single `"legacy"` device record (materialised immediately on load if prior
//!   LAN activity is detected, or on the first legacy LAN request).
//! - Unpairing `"legacy"` revokes the shared-key LAN token without affecting phones paired with
//!   per-device tokens.
//! - On a fresh installation (no legacy record exists when a phone pairs via `POST /lan/v1/pair`),
//!   legacy shared-key LAN auth is automatically disabled so a revoked phone cannot fall back to it.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const LEGACY_DEVICE_ID: &str = "legacy";
pub const ONLINE_SECS: u64 = 90;
const STORE_VERSION: u32 = 1;
const OFFER_TTL_SECS: u64 = 7 * 24 * 3600;
const MAX_PENDING_OFFERS: usize = 16;
const MAX_REVOKED_HASHES: usize = 64;
const LAST_SEEN_PERSIST_INTERVAL_SECS: u64 = 60;
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairedDevice {
    pub id: String,
    /// Phone-reported display name (from `X-Cloudwind-Device-Name` or pairing request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_name: Option<String>,
    /// SHA-256 lowercase hex of the phone's per-device LAN bearer token (`None` for the legacy record).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash: Option<String>,
    /// True for the migrated shared-key pairing record.
    #[serde(default)]
    pub legacy: bool,
    pub paired_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
    /// Slipstream push-wake registration (FCM token + relay ticket), sent by the phone at pairing
    /// or via `PUT /lan/v1/push`. Removed with the record on unpair. docs/PUSH_WAKE_SETUP.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slipstream_push: Option<PushRegistration>,
}

/// What the PC needs to ask the slipstream-wake relay to wake one phone. Never logged.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushRegistration {
    pub fcm_token: String,
    pub ticket: String,
    pub updated_at: u64,
}

impl std::fmt::Debug for PushRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushRegistration")
            .field("updated_at", &self.updated_at)
            .finish_non_exhaustive()
    }
}

impl PushRegistration {
    /// Validates the phone-supplied values. FCM tokens are opaque `[A-Za-z0-9_:.-]` strings; the
    /// relay ticket is base64url(HMAC-SHA256) without padding (43 chars).
    pub fn new(fcm_token: &str, ticket: &str, now: u64) -> Option<Self> {
        let token = fcm_token.trim();
        let ticket = ticket.trim();
        let token_ok = (20..=4096).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'));
        let ticket_ok = ticket.len() == 43
            && ticket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        (token_ok && ticket_ok).then(|| Self {
            fcm_token: token.to_owned(),
            ticket: ticket.to_owned(),
            updated_at: now,
        })
    }
}

impl PairedDevice {
    pub fn display_name(&self) -> String {
        if let Some(name) = self
            .reported_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return name.to_string();
        }
        if self.legacy {
            "Paired phone (legacy)".to_string()
        } else {
            "Paired phone".to_string()
        }
    }

    pub fn is_online(&self, now: u64) -> bool {
        self.last_seen
            .is_some_and(|seen| now.saturating_sub(seen) < ONLINE_SECS)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingOffer {
    token_hash: String,
    created_at: u64,
    expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default = "default_true")]
    legacy_allowed: bool,
    #[serde(default)]
    legacy_revoked: bool,
    #[serde(default)]
    devices: Vec<PairedDevice>,
    #[serde(default)]
    pending_offers: Vec<PendingOffer>,
    #[serde(default)]
    revoked_token_hashes: Vec<String>,
}

fn default_version() -> u32 {
    STORE_VERSION
}

fn default_true() -> bool {
    true
}

impl Default for StoreFile {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            legacy_allowed: true,
            legacy_revoked: false,
            devices: Vec::new(),
            pending_offers: Vec::new(),
            revoked_token_hashes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Authorized {
        device_id: String,
        display_name: String,
        legacy: bool,
    },
    Revoked,
    Unauthorized,
}

struct Inner {
    file: StoreFile,
    /// Last `last_seen` timestamp flushed to disk per device, so hot LAN loops avoid disk writes.
    last_persisted_seen: std::collections::HashMap<String, u64>,
    file_mtime: Option<SystemTime>,
}

type RevokeHook = Box<dyn Fn(&str) + Send + Sync>;

pub struct PairedDevices {
    path: PathBuf,
    inner: Mutex<Inner>,
    revoke_hooks: Mutex<Vec<RevokeHook>>,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn clean_device_name(raw: &str) -> Option<String> {
    let name: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    cloudwind_core::fill_random(&mut buf);
    hex_lower(&buf)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn write_atomic_private(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    {
        #[cfg(unix)]
        let mut f = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?
        };
        #[cfg(not(unix))]
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
        let _ = f.sync_all();
    }
    if fs::rename(&tmp, path).is_err() {
        fs::write(path, data)?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

fn file_mtime_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

impl PairedDevices {
    /// Load `<state_dir>/paired_devices.json`, migrating an existing shared-key pairing if detected.
    pub fn load(state_dir: &Path, legacy_name_hint: Option<String>) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let path = state_dir.join("paired_devices.json");
        let (file, should_persist) = if path.is_file() {
            let raw = fs::read_to_string(&path)?;
            let parsed: StoreFile = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
            (parsed, false)
        } else {
            let mut file = StoreFile::default();
            let phone_seen_path = state_dir.join("outbox").join("phone-seen");
            let seen_txt_path = state_dir.join("seen.txt");
            let has_phone_seen = phone_seen_path.is_file();
            let has_seen_files = fs::metadata(&seen_txt_path).is_ok_and(|m| m.len() > 0);
            let clean_hint = legacy_name_hint.as_deref().and_then(clean_device_name);

            if has_phone_seen || has_seen_files || clean_hint.is_some() {
                let now = now_secs();
                let last_seen = file_mtime_secs(&phone_seen_path)
                    .or_else(|| file_mtime_secs(&seen_txt_path));
                file.devices.push(PairedDevice {
                    id: LEGACY_DEVICE_ID.to_string(),
                    reported_name: clean_hint,
                    token_hash: None,
                    legacy: true,
                    paired_at: last_seen.unwrap_or(now),
                    last_seen,
                    slipstream_push: None,
                });
                (file, true)
            } else {
                (file, false)
            }
        };

        let mut last_persisted_seen = std::collections::HashMap::new();
        for d in &file.devices {
            if let Some(seen) = d.last_seen {
                last_persisted_seen.insert(d.id.clone(), seen);
            }
        }
        let store = Self {
            path,
            inner: Mutex::new(Inner {
                file,
                last_persisted_seen,
                file_mtime: None,
            }),
            revoke_hooks: Mutex::new(Vec::new()),
        };
        if should_persist {
            let mut g = store.inner.lock().unwrap_or_else(|e| e.into_inner());
            let _ = store.persist_locked(&mut g);
        } else {
            let mut g = store.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.file_mtime = fs::metadata(&store.path).ok().and_then(|m| m.modified().ok());
        }
        Ok(store)
    }

    /// Create an ephemeral in-memory store (used by unit tests).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn in_memory(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("paired_devices.json"),
            inner: Mutex::new(Inner {
                file: StoreFile::default(),
                last_persisted_seen: std::collections::HashMap::new(),
                file_mtime: None,
            }),
            revoke_hooks: Mutex::new(Vec::new()),
        }
    }

    fn persist_locked(&self, g: &mut Inner) -> Result<()> {
        let data = serde_json::to_vec_pretty(&g.file)?;
        write_atomic_private(&self.path, &data)?;
        g.file_mtime = fs::metadata(&self.path).ok().and_then(|m| m.modified().ok());
        for d in &g.file.devices {
            if let Some(seen) = d.last_seen {
                g.last_persisted_seen.insert(d.id.clone(), seen);
            }
        }
        Ok(())
    }

    /// Merge pending offers written on disk by another process (e.g. `cloudwind pair` CLI while daemon runs).
    fn merge_external_offers_locked(&self, g: &mut Inner) {
        let Ok(meta) = fs::metadata(&self.path) else {
            return;
        };
        let Ok(mtime) = meta.modified() else {
            return;
        };
        if g.file_mtime.is_some_and(|prev| prev >= mtime) {
            return;
        }
        let Ok(raw) = fs::read_to_string(&self.path) else {
            return;
        };
        let Ok(disk) = serde_json::from_str::<StoreFile>(raw.trim_start_matches('\u{feff}')) else {
            return;
        };
        for offer in disk.pending_offers {
            if !g
                .file
                .pending_offers
                .iter()
                .any(|o| o.token_hash == offer.token_hash)
            {
                g.file.pending_offers.push(offer);
            }
        }
        g.file_mtime = Some(mtime);
    }

    /// Mint a fresh single-use pairing token to embed in a pairing QR code.
    pub fn create_offer(&self, now: u64) -> Result<String> {
        use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let mut bytes = [0u8; 16];
        cloudwind_core::fill_random(&mut bytes);
        let token = URL_SAFE_NO_PAD.encode(bytes);
        let token_hash = sha256_hex(token.as_bytes());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.file.pending_offers.retain(|o| o.expires_at > now);
        g.file.pending_offers.push(PendingOffer {
            token_hash,
            created_at: now,
            expires_at: now.saturating_add(OFFER_TTL_SECS),
        });
        if g.file.pending_offers.len() > MAX_PENDING_OFFERS {
            let excess = g.file.pending_offers.len() - MAX_PENDING_OFFERS;
            g.file.pending_offers.drain(0..excess);
        }
        self.persist_locked(&mut g)?;
        Ok(token)
    }

    /// Redeem a pairing offer from `POST /lan/v1/pair`. Returns the new device record and its
    /// plaintext per-device LAN bearer token (never stored in plaintext on the PC).
    pub fn redeem_offer(
        &self,
        offer_token: &str,
        reported_name: Option<&str>,
        now: u64,
    ) -> Result<Option<(PairedDevice, String)>> {
        let trimmed = offer_token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let presented_hash = sha256_hex(trimmed.as_bytes());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.file.pending_offers.retain(|o| o.expires_at > now);

        let mut matched_idx = g
            .file
            .pending_offers
            .iter()
            .position(|o| constant_time_eq(o.token_hash.as_bytes(), presented_hash.as_bytes()));

        if matched_idx.is_none() {
            self.merge_external_offers_locked(&mut g);
            g.file.pending_offers.retain(|o| o.expires_at > now);
            matched_idx = g
                .file
                .pending_offers
                .iter()
                .position(|o| constant_time_eq(o.token_hash.as_bytes(), presented_hash.as_bytes()));
        }

        let Some(idx) = matched_idx else {
            return Ok(None);
        };
        g.file.pending_offers.remove(idx);

        let device_id = format!("dev-{}", random_hex(8));
        let lan_token = random_hex(32);
        let token_hash = sha256_hex(lan_token.as_bytes());
        let device = PairedDevice {
            id: device_id,
            reported_name: reported_name.and_then(clean_device_name),
            token_hash: Some(token_hash),
            legacy: false,
            paired_at: now,
            last_seen: Some(now),
            slipstream_push: None,
        };
        g.file.devices.push(device.clone());
        // If there is no active legacy phone, disable legacy shared-key LAN auth so a revoked
        // per-device phone can never fall back to HMAC(library_key).
        if !g.file.devices.iter().any(|d| d.legacy) {
            g.file.legacy_allowed = false;
        }
        self.persist_locked(&mut g)?;
        Ok(Some((device, lan_token)))
    }

    /// Authenticate a LAN request's bearer token. Hot path: O(N) over paired phones (typically 1-5),
    /// constant-time comparisons, no disk I/O except throttled `last_seen` persistence.
    pub fn authenticate(&self, bearer_token: &str, legacy_token: &str, now: u64) -> AuthOutcome {
        let presented_hash = sha256_hex(bearer_token.as_bytes());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Per-device credentials (fast in-memory check)
        if let Some(idx) = g.file.devices.iter().position(|d| {
            d.token_hash
                .as_deref()
                .is_some_and(|h| constant_time_eq(h.as_bytes(), presented_hash.as_bytes()))
        }) {
            let (id, display_name, should_persist) = {
                let inner = &mut *g;
                let dev = &mut inner.file.devices[idx];
                dev.last_seen = Some(now);
                let prev = inner.last_persisted_seen.get(&dev.id).copied().unwrap_or(0);
                let should_persist = now.saturating_sub(prev) >= LAST_SEEN_PERSIST_INTERVAL_SECS;
                (dev.id.clone(), dev.display_name(), should_persist)
            };
            if should_persist {
                let _ = self.persist_locked(&mut g);
            }
            return AuthOutcome::Authorized {
                device_id: id,
                display_name,
                legacy: false,
            };
        }

        // 2. Explicitly revoked per-device token
        if g.file
            .revoked_token_hashes
            .iter()
            .any(|h| constant_time_eq(h.as_bytes(), presented_hash.as_bytes()))
        {
            return AuthOutcome::Revoked;
        }

        // 3. Legacy shared-key HMAC token
        if constant_time_eq(bearer_token.as_bytes(), legacy_token.as_bytes()) {
            if g.file.legacy_allowed {
                let mut created = false;
                let idx = if let Some(i) = g.file.devices.iter().position(|d| d.legacy) {
                    i
                } else {
                    created = true;
                    g.file.devices.push(PairedDevice {
                        id: LEGACY_DEVICE_ID.to_string(),
                        reported_name: None,
                        token_hash: None,
                        legacy: true,
                        paired_at: now,
                        last_seen: Some(now),
                        slipstream_push: None,
                    });
                    g.file.devices.len() - 1
                };
                let (id, display_name, should_persist) = {
                    let inner = &mut *g;
                    let dev = &mut inner.file.devices[idx];
                    dev.last_seen = Some(now);
                    let prev = inner.last_persisted_seen.get(&dev.id).copied().unwrap_or(0);
                    let should_persist =
                        created || now.saturating_sub(prev) >= LAST_SEEN_PERSIST_INTERVAL_SECS;
                    (dev.id.clone(), dev.display_name(), should_persist)
                };
                if should_persist {
                    let _ = self.persist_locked(&mut g);
                }
                return AuthOutcome::Authorized {
                    device_id: id,
                    display_name,
                    legacy: true,
                };
            }
            if g.file.legacy_revoked || !g.file.revoked_token_hashes.is_empty() {
                return AuthOutcome::Revoked;
            }
        }

        AuthOutcome::Unauthorized
    }

    /// Update the phone-reported display name for an authenticated device. Returns `true` if changed.
    pub fn record_reported_name(&self, device_id: &str, raw_name: &str) -> bool {
        let Some(name) = clean_device_name(raw_name) else {
            return false;
        };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dev) = g.file.devices.iter_mut().find(|d| d.id == device_id) else {
            return false;
        };
        if dev.reported_name.as_deref() == Some(name.as_str()) {
            return false;
        }
        dev.reported_name = Some(name);
        let _ = self.persist_locked(&mut g);
        true
    }

    /// Store (`Some`) or clear (`None`) a phone's push-wake registration. Returns `true` if it
    /// changed. Unknown devices are ignored.
    pub fn set_push(&self, device_id: &str, reg: Option<PushRegistration>) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dev) = g.file.devices.iter_mut().find(|d| d.id == device_id) else {
            return false;
        };
        let same = match (&dev.slipstream_push, &reg) {
            (Some(a), Some(b)) => a.fcm_token == b.fcm_token && a.ticket == b.ticket,
            (None, None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        dev.slipstream_push = reg;
        let _ = self.persist_locked(&mut g);
        true
    }

    /// The phone's push-wake registration, if it sent one.
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn push_registration(&self, device_id: &str) -> Option<PushRegistration> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.file
            .devices
            .iter()
            .find(|d| d.id == device_id)
            .and_then(|d| d.slipstream_push.clone())
    }

    /// Forget a registration the relay reported as dead, unless the phone already sent a newer one.
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn clear_push_if_token(&self, device_id: &str, fcm_token: &str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dev) = g.file.devices.iter_mut().find(|d| d.id == device_id) else {
            return false;
        };
        if dev
            .slipstream_push
            .as_ref()
            .is_none_or(|p| p.fcm_token != fcm_token)
        {
            return false;
        }
        dev.slipstream_push = None;
        let _ = self.persist_locked(&mut g);
        true
    }

    /// Effective display name of a specific paired device (reported name > default).
    #[cfg(test)]
    pub fn display_name(&self, device_id: &str) -> Option<String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.file
            .devices
            .iter()
            .find(|d| d.id == device_id)
            .map(PairedDevice::display_name)
    }

    /// Register a callback invoked immediately after a device is revoked (used to purge queues
    /// and wake parked long-polls).
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn on_revoke(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        self.revoke_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(hook));
    }

    /// Fast in-memory check whether `device_id` is still an active (non-revoked) paired phone.
    pub fn is_device_active(&self, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file
            .devices
            .iter()
            .any(|d| d.id == device_id)
    }

    /// Revoke and remove one paired phone. Returns `Ok(true)` if removed, `Ok(false)` if unknown.
    pub fn revoke(&self, device_id: &str) -> Result<bool> {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(idx) = g.file.devices.iter().position(|d| d.id == device_id) else {
                return Ok(false);
            };
            let previous = g.file.clone();
            let removed = g.file.devices.remove(idx);
            g.last_persisted_seen.remove(&removed.id);
            if removed.legacy {
                g.file.legacy_allowed = false;
                g.file.legacy_revoked = true;
            } else if let Some(hash) = removed.token_hash {
                if !g.file.revoked_token_hashes.contains(&hash) {
                    g.file.revoked_token_hashes.push(hash);
                    if g.file.revoked_token_hashes.len() > MAX_REVOKED_HASHES {
                        let excess = g.file.revoked_token_hashes.len() - MAX_REVOKED_HASHES;
                        g.file.revoked_token_hashes.drain(0..excess);
                    }
                }
            }
            if let Err(err) = self.persist_locked(&mut g) {
                g.file = previous;
                return Err(err);
            }
        }
        let hooks = self.revoke_hooks.lock().unwrap_or_else(|e| e.into_inner());
        for hook in hooks.iter() {
            hook(device_id);
        }
        Ok(true)
    }

    /// List all active paired phones, newest-seen first (then newest-paired).
    pub fn list(&self) -> Vec<PairedDevice> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = g.file.devices.clone();
        out.sort_by(|a, b| {
            b.last_seen
                .unwrap_or(0)
                .cmp(&a.last_seen.unwrap_or(0))
                .then_with(|| b.paired_at.cmp(&a.paired_at))
        });
        out
    }

    #[cfg(feature = "shelf")]
    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file
            .devices
            .is_empty()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn is_empty_for_test(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file
            .devices
            .is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_phone_reported_name_and_revocation() {
        let d = tempfile::tempdir().unwrap();
        let store = PairedDevices::load(d.path(), None).unwrap();
        let offer = store.create_offer(1000).unwrap();
        let (dev, tok) = store
            .redeem_offer(&offer, Some("Pixel 8 Pro"), 1005)
            .unwrap()
            .expect("offer should redeem");
        assert!(!dev.legacy);
        assert_eq!(dev.display_name(), "Pixel 8 Pro");
        // Single-use offer cannot be redeemed twice
        assert!(store.redeem_offer(&offer, Some("Other"), 1006).unwrap().is_none());

        // Authenticates with per-device token; legacy token is now rejected on fresh setup
        assert_eq!(
            store.authenticate(&tok, "legacy-hmac", 1010),
            AuthOutcome::Authorized {
                device_id: dev.id.clone(),
                display_name: "Pixel 8 Pro".into(),
                legacy: false,
            }
        );
        assert_eq!(
            store.authenticate("legacy-hmac", "legacy-hmac", 1010),
            AuthOutcome::Unauthorized
        );

        // Reload from disk preserves records
        let reloaded = PairedDevices::load(d.path(), None).unwrap();
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].display_name(), "Pixel 8 Pro");
        // Plaintext token must not appear on disk
        let raw = fs::read_to_string(d.path().join("paired_devices.json")).unwrap();
        assert!(!raw.contains(&tok));

        // The phone updates its reported name
        assert!(reloaded.record_reported_name(&dev.id, "Pixel 9 Pro"));
        assert_eq!(reloaded.display_name(&dev.id).as_deref(), Some("Pixel 9 Pro"));

        // Revoke rejects this phone with Revoked
        assert!(reloaded.revoke(&dev.id).unwrap());
        assert_eq!(
            reloaded.authenticate(&tok, "legacy-hmac", 1020),
            AuthOutcome::Revoked
        );
        // Revoked phone cannot fall back to legacy HMAC either
        assert_eq!(
            reloaded.authenticate("legacy-hmac", "legacy-hmac", 1020),
            AuthOutcome::Revoked
        );

        // Revocation survives restart
        let reloaded2 = PairedDevices::load(d.path(), None).unwrap();
        assert!(reloaded2.is_empty_for_test());
        assert_eq!(
            reloaded2.authenticate(&tok, "legacy-hmac", 1030),
            AuthOutcome::Revoked
        );
    }

    #[test]
    fn migrates_legacy_pairing_and_allows_independent_revocation() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("outbox")).unwrap();
        fs::write(d.path().join("outbox").join("phone-seen"), []).unwrap();

        let store = PairedDevices::load(d.path(), Some("Old Pixel".into())).unwrap();
        let list = store.list();
        assert_eq!(list.len(), 1);
        assert!(list[0].legacy);
        assert_eq!(list[0].id, LEGACY_DEVICE_ID);
        assert_eq!(list[0].display_name(), "Old Pixel");

        // Pair a second phone with per-device token
        let offer = store.create_offer(2000).unwrap();
        let (dev2, tok2) = store.redeem_offer(&offer, Some("New Galaxy"), 2001).unwrap().unwrap();

        // Both work
        assert!(matches!(
            store.authenticate("legacy-hmac", "legacy-hmac", 2005),
            AuthOutcome::Authorized { legacy: true, .. }
        ));
        assert!(matches!(
            store.authenticate(&tok2, "legacy-hmac", 2005),
            AuthOutcome::Authorized { legacy: false, .. }
        ));

        // Revoking legacy rejects legacy token while keeping new phone working
        assert!(store.revoke(LEGACY_DEVICE_ID).unwrap());
        assert_eq!(
            store.authenticate("legacy-hmac", "legacy-hmac", 2010),
            AuthOutcome::Revoked
        );
        assert_eq!(
            store.authenticate(&tok2, "legacy-hmac", 2010),
            AuthOutcome::Authorized {
                device_id: dev2.id.clone(),
                display_name: "New Galaxy".into(),
                legacy: false,
            }
        );
    }

    #[test]
    fn push_registration_is_validated_persisted_and_removed_on_unpair() {
        let d = tempfile::tempdir().unwrap();
        let store = PairedDevices::load(d.path(), None).unwrap();
        let offer = store.create_offer(100).unwrap();
        let (dev, _tok) = store.redeem_offer(&offer, Some("Phone"), 101).unwrap().unwrap();
        assert!(store.push_registration(&dev.id).is_none());

        let token = "fcm-token_0123456789:ABCDEFGHIJ.klmnop";
        let ticket = "A".repeat(43);
        assert!(PushRegistration::new("short", &ticket, 1).is_none());
        assert!(PushRegistration::new(token, "bad ticket", 1).is_none());
        assert!(PushRegistration::new(&format!("{token} x"), &ticket, 1).is_none());
        let reg = PushRegistration::new(token, &ticket, 102).unwrap();
        assert!(!format!("{reg:?}").contains(token));

        assert!(!store.set_push("dev-unknown", Some(reg.clone())));
        assert!(store.set_push(&dev.id, Some(reg.clone())));
        assert!(!store.set_push(&dev.id, Some(reg.clone())), "same token+ticket is a no-op");
        let reloaded = PairedDevices::load(d.path(), None).unwrap();
        assert_eq!(reloaded.push_registration(&dev.id), Some(reg.clone()));

        // A dead-token report only clears the token it was about.
        assert!(!reloaded.clear_push_if_token(&dev.id, "some-other-token-0123456789"));
        assert!(reloaded.clear_push_if_token(&dev.id, token));
        assert!(reloaded.push_registration(&dev.id).is_none());

        // Unpair removes the registration with the record.
        assert!(reloaded.set_push(&dev.id, Some(reg)));
        assert!(reloaded.revoke(&dev.id).unwrap());
        assert!(reloaded.push_registration(&dev.id).is_none());
        let raw = fs::read_to_string(d.path().join("paired_devices.json")).unwrap();
        assert!(!raw.contains(token));
    }

    #[test]
    fn two_paired_phones_revoking_one_keeps_the_other_working() {
        let d = tempfile::tempdir().unwrap();
        let store = PairedDevices::load(d.path(), None).unwrap();
        let o1 = store.create_offer(100).unwrap();
        let o2 = store.create_offer(100).unwrap();
        let (p1, t1) = store.redeem_offer(&o1, Some("Phone One"), 101).unwrap().unwrap();
        let (p2, t2) = store.redeem_offer(&o2, Some("Phone Two"), 102).unwrap().unwrap();
        assert_ne!(p1.id, p2.id);
        assert_ne!(t1, t2);

        assert!(store.revoke(&p1.id).unwrap());
        assert_eq!(store.authenticate(&t1, "legacy", 110), AuthOutcome::Revoked);
        assert_eq!(
            store.authenticate(&t2, "legacy", 110),
            AuthOutcome::Authorized {
                device_id: p2.id.clone(),
                display_name: "Phone Two".into(),
                legacy: false,
            }
        );
    }
}
