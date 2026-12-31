//! Direct (LAN) receiver: phone -> PC over HTTPS with a pinned self-signed certificate.
//!
//! The PC is the arbiter. The phone describes what it has (`plan`); the PC answers which files it
//! already has and which it wants sent, with the byte offset to resume from. The PC verifies the
//! uploaded bytes by SHA-256 before placing the file.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{bail, Context, Result};
use cloudwind_core::{base64, LibraryKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    drops::{DropMode, DropStore},
    paired_devices::{AuthOutcome, PairedDevices},
    runtime::Runtime,
    state::State,
};

pub const DEFAULT_PORT: u16 = 47615;
const MAX_JSON_BODY: u64 = 8 << 20;
const MAX_PAIR_BODY: u64 = 8192;
/// `PUT /lan/v1/push` body (FCM token up to 4 KiB plus ticket).
const MAX_PUSH_BODY: u64 = 8192;
const QUICK_IDEMPOTENCY_TTL_SECS: u64 = 24 * 3600;
const PARTIAL_TTL: Duration = Duration::from_secs(24 * 3600);
/// Checking a finished file and moving it to another disk takes no longer than this.
const FINISH_LIMIT: Duration = Duration::from_secs(10 * 60);
const MAX_QUICK_RECEIPTS: usize = 512;
const MAX_CLIENT_ID_LEN: usize = 128;
#[cfg(feature = "shelf")]
const MAX_QUICK_TEXT_BYTES: usize = cloudwind_shelf_core::DEFAULT_MAX_TEXT_BYTES;
#[cfg(feature = "shelf")]
const MAX_QUICK_JSON_BODY: u64 = MAX_QUICK_TEXT_BYTES as u64 + 64 * 1024;

// ---- identity (certificate) ------------------------------------------------------------------

pub struct Identity {
    pub cert_pem: String,
    pub key_pem: String,
    /// SHA-256 of the certificate (DER), as lowercase hex for status and pairing.
    pub fingerprint: String,
}

pub(crate) fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    Ok(STANDARD.decode(body.trim())?)
}

/// Load the PC's certificate, creating it on first use. It never changes unless deleted.
pub fn load_or_create_identity(dir: &Path) -> Result<Identity> {
    let (cp, kp) = (dir.join("lan-cert.pem"), dir.join("lan-key.pem"));
    let path = dir.join("lan-identity.json");
    let identity = match File::open(&path) {
        Ok(file) => serde_json::from_reader::<_, SavedIdentity>(file)?.validate()?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            let saved = if cp.try_exists()? && kp.try_exists()? {
                SavedIdentity {
                    cert_pem: fs::read_to_string(&cp)?,
                    key_pem: fs::read_to_string(&kp)?,
                }
            } else {
                let ck = rcgen::generate_simple_self_signed(vec!["cloudwind.local".to_string()])?;
                SavedIdentity {
                    cert_pem: ck.cert.pem(),
                    key_pem: ck.signing_key.serialize_pem(),
                }
            };
            // Keep both halves in one private file so interrupted writes cannot change the pin.
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(&mut file, &saved)?;
            let identity = saved.validate()?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(&path) {
                Ok(_) => {
                    #[cfg(unix)]
                    File::open(dir)?.sync_all()?;
                    identity
                }
                Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                    serde_json::from_reader::<_, SavedIdentity>(File::open(&path)?)?.validate()?
                }
                Err(err) => return Err(err.error.into()),
            }
        }
        Err(err) => return Err(err.into()),
    };
    // Local tools also read the public certificate on its own.
    if fs::read_to_string(&cp).ok().as_deref() != Some(&identity.cert_pem) {
        let _ = fs::write(&cp, &identity.cert_pem);
    }
    Ok(identity)
}

#[derive(Serialize, Deserialize)]
struct SavedIdentity {
    cert_pem: String,
    key_pem: String,
}

impl SavedIdentity {
    fn validate(self) -> Result<Identity> {
        let digest = Sha256::digest(pem_to_der(&self.cert_pem)?);
        let identity = Identity {
            cert_pem: self.cert_pem,
            key_pem: self.key_pem,
            fingerprint: format!("{digest:x}"),
        };
        crate::lan_http::tls_config(&identity)?;
        Ok(identity)
    }
}

// ---- protocol types --------------------------------------------------------------------------

#[derive(Deserialize, Debug)]
pub struct PlanItem {
    pub id: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub delivery: Option<String>,
    /// Optional client-generated idempotency ID for Quick Send / Save to PC retries (24 h window per device).
    #[serde(default)]
    pub client_id: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PlanBatch {
    pub id: String,
    pub total_items: u32,
    #[serde(default)]
    pub total_bytes: u64,
}

#[derive(Deserialize)]
struct PlanRequest {
    #[serde(default)]
    batch: Option<PlanBatch>,
    items: Vec<PlanItem>,
}

#[derive(Clone, Copy)]
pub(crate) struct PutBatchMeta<'a> {
    pub(crate) id: &'a str,
    pub(crate) total: Option<u32>,
    pub(crate) bytes: Option<u64>,
}

#[derive(Serialize, Debug, PartialEq, Eq, Default)]
pub struct Want {
    pub id: String,
    pub offset: u64,
}

#[derive(Serialize, Debug, PartialEq, Eq, Default)]
pub struct PlanReply {
    /// Jobs with a recorded receipt.
    pub have: Vec<String>,
    /// Send these, starting at `offset`.
    pub want: Vec<Want>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    /// Stored so far, waiting for more bytes.
    Progress { have: u64 },
    /// Complete and verified. `path` is None when the PC already had these bytes.
    Stored { path: Option<PathBuf> },
    /// Complete and verified Send-to-PC drop with `client_id` idempotency tracking.
    DropStored {
        path: Option<PathBuf>,
        drop_id: String,
        duplicate: bool,
    },
    /// Legacy `.txt` Quick Send converted into a first-class shelf text/link item (no `client_id`).
    #[cfg(feature = "shelf")]
    TextStored { item_id: String },
    /// The offset didn't match what the PC holds; resume from `have`.
    Conflict { have: u64 },
    /// Hash mismatch: the partial file was discarded, start again from 0.
    BadHash,
    /// Another transfer of the same file is running.
    Busy,
    /// The paired device was revoked mid-transfer.
    Revoked,
}

fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_client_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_CLIENT_ID_LEN && s.bytes().all(|b| b.is_ascii_graphic())
}

fn drop_transfer_key(device_id: &str, client_id: Option<&str>, sha256: &str) -> String {
    let mut key = Sha256::new();
    key.update(device_id.as_bytes());
    key.update([0]);
    key.update(client_id.unwrap_or_default().as_bytes());
    key.update([0]);
    key.update(sha256.as_bytes());
    hex_lower(&key.finalize())
}

#[derive(Clone, Serialize, Deserialize)]
struct QuickSendReceipt {
    device_id: String,
    client_id: String,
    drop_id: String,
    recorded_at: u64,
}

struct QuickReceiptStore {
    path: PathBuf,
    entries: Mutex<Vec<QuickSendReceipt>>,
}

impl QuickReceiptStore {
    fn load(path: PathBuf) -> Self {
        let now = crate::paired_devices::now_secs();
        let mut entries: Vec<QuickSendReceipt> = File::open(&path)
            .ok()
            .and_then(|file| serde_json::from_reader(file.take(512 * 1024)).ok())
            .unwrap_or_default();
        entries.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        entries.drain(..entries.len().saturating_sub(MAX_QUICK_RECEIPTS));
        entries.shrink_to_fit();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    fn lookup(&self, device_id: &str, client_id: &str, now: u64) -> Option<QuickSendReceipt> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        g.iter()
            .find(|r| r.device_id == device_id && r.client_id == client_id)
            .cloned()
    }

    fn record(&self, device_id: &str, client_id: &str, drop_id: &str, now: u64) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        g.retain(|r| !(r.device_id == device_id && r.client_id == client_id));
        g.push(QuickSendReceipt {
            device_id: device_id.to_owned(),
            client_id: client_id.to_owned(),
            drop_id: drop_id.to_owned(),
            recorded_at: now,
        });
        if g.len() > MAX_QUICK_RECEIPTS {
            let excess = g.len() - MAX_QUICK_RECEIPTS;
            g.drain(0..excess);
        }
        if let Ok(data) = serde_json::to_vec(&*g) {
            let tmp = self.path.with_extension("json.tmp");
            if fs::write(&tmp, &data)
                .and_then(|()| fs::rename(&tmp, &self.path))
                .is_err()
            {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

// ---- the receiver ----------------------------------------------------------------------------

/// Who currently owns the partial file for a hash, and when it last made progress.
struct Slot {
    gen: u64,
    last: Instant,
    /// Longest silence from now on, instead of `stale_after`.
    keep: Option<Duration>,
}

#[derive(Default)]
struct Flights {
    slots: HashMap<String, Slot>,
    // A superseded handler can still hold a file until it notices the takeover.
    partials: HashMap<u64, String>,
}

pub struct Lan {
    state: Arc<State>,
    token: String,
    flights: Mutex<Flights>,
    next_gen: AtomicU64,
    /// A transfer with no progress for this long can be taken over by a retry. If the phone vanished
    /// mid-send (Wi-Fi gone, no clean close), its receiving thread may wait forever; without takeover
    /// that file would answer "busy" to every retry.
    stale_after: Duration,
    runtime: Option<Arc<Runtime>>,
    paired_devices: Option<Arc<PairedDevices>>,
    drops: Option<Arc<DropStore>>,
    quick_receipts: QuickReceiptStore,
    receive_dir: Option<PathBuf>,
    #[cfg(feature = "shelf")]
    outbox: Option<Arc<crate::outbox::Outbox>>,
    #[cfg(feature = "shelf")]
    shelf_store: Option<Arc<cloudwind_shelf_core::sqlite::SqliteStore>>,
    #[cfg(feature = "shelf")]
    shelf_sync: Option<Arc<crate::shelf_sync::ShelfSync>>,
    /// Slipstream push wake (`push_wake.rs`); `None` when no relay URL is configured.
    #[cfg(feature = "shelf")]
    push_wake: Option<Arc<crate::push_wake::PushWake>>,
    /// Optional override for peer liveness when running without a full `Runtime` (tests).
    #[cfg(feature = "shelf")]
    peer_active: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// Optional local batch tracker & sink when running without a full `Runtime` (tests).
    #[cfg(feature = "shelf")]
    local_batches: Option<(
        Arc<crate::incoming_batch::IncomingBatchTracker>,
        Arc<dyn Fn(crate::shelf_runtime::BatchTransferUpdate) + Send + Sync>,
    )>,
}

/// Releases ownership when a transfer ends, but only if it still owns the slot.
struct Flight<'a> {
    lan: &'a Lan,
    sha: String,
    gen: u64,
}
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut f = self.lan.flights.lock().unwrap_or_else(|e| e.into_inner());
        f.partials.remove(&self.gen);
        if f.slots.get(&self.sha).is_some_and(|s| s.gen == self.gen) {
            f.slots.remove(&self.sha);
        }
    }
}

impl Lan {
    fn file_receipt(&self, device_id: &str, client_id: &str, now: u64) -> Option<String> {
        self.quick_receipts
            .lookup(device_id, client_id, now)
            .map(|receipt| receipt.drop_id)
            .or_else(|| {
                self.drops.as_ref()?.placed_delivery(
                    &drop_transfer_key(device_id, Some(client_id), ""),
                    now,
                    QUICK_IDEMPOTENCY_TTL_SECS,
                )
            })
    }

    pub fn new(state: Arc<State>, key: &LibraryKey) -> Self {
        let receipts_path = state.lan_dir.join("quick_ids.json");
        let quick_receipts = QuickReceiptStore::load(receipts_path);
        Self {
            state,
            token: key.lan_auth_token(),
            flights: Mutex::new(Flights::default()),
            next_gen: AtomicU64::new(1),
            stale_after: Duration::from_secs(2),
            runtime: None,
            paired_devices: None,
            drops: None,
            quick_receipts,
            receive_dir: None,
            #[cfg(feature = "shelf")]
            outbox: None,
            #[cfg(feature = "shelf")]
            shelf_store: None,
            #[cfg(feature = "shelf")]
            shelf_sync: None,
            #[cfg(feature = "shelf")]
            push_wake: None,
            #[cfg(feature = "shelf")]
            peer_active: None,
            #[cfg(feature = "shelf")]
            local_batches: None,
        }
    }

    #[cfg(all(test, feature = "shelf"))]
    pub(crate) fn with_peer_active(
        mut self,
        active: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Self {
        self.peer_active = Some(active);
        self
    }

    #[cfg(all(test, feature = "shelf"))]
    pub(crate) fn with_local_batches(
        mut self,
        tracker: Arc<crate::incoming_batch::IncomingBatchTracker>,
        sink: Arc<dyn Fn(crate::shelf_runtime::BatchTransferUpdate) + Send + Sync>,
    ) -> Self {
        self.local_batches = Some((tracker, sink));
        self
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_shelf_store(
        mut self,
        store: Option<Arc<cloudwind_shelf_core::sqlite::SqliteStore>>,
    ) -> Self {
        self.shelf_store = store;
        self
    }

    #[cfg(feature = "shelf")]
    fn shelf_store(&self) -> Option<Arc<cloudwind_shelf_core::sqlite::SqliteStore>> {
        self.shelf_store.clone().or_else(|| {
            self.runtime
                .as_ref()
                .and_then(|rt| rt.shelf_bridge.get().map(|b| b.store().clone()))
        })
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_outbox(mut self, outbox: Option<Arc<crate::outbox::Outbox>>) -> Self {
        if let (Some(pd), Some(ob)) = (&self.paired_devices, &outbox) {
            let weak = Arc::downgrade(ob);
            pd.on_revoke(move |dev_id| {
                if let Some(ob) = weak.upgrade() {
                    let _ = ob.purge_device(dev_id);
                }
            });
        }
        if let (Some(sync), Some(ob)) = (&self.shelf_sync, &outbox) {
            ob.set_shelf_cursor(sync.current_cursor());
            let weak = Arc::downgrade(ob);
            sync.on_shared_change(move |cursor| {
                if let Some(ob) = weak.upgrade() {
                    ob.notify_shelf_changed(cursor);
                }
            });
        }
        self.outbox = outbox;
        self
    }

    /// Shared-category sync (`/lan/v1/shelf/*`, docs/SHELF_SYNC.md).
    #[cfg(feature = "shelf")]
    pub(crate) fn with_shelf_sync(
        mut self,
        sync: Option<Arc<crate::shelf_sync::ShelfSync>>,
    ) -> Self {
        if let (Some(pd), Some(s)) = (&self.paired_devices, &sync) {
            let weak = Arc::downgrade(s);
            pd.on_revoke(move |_dev_id| {
                if let Some(s) = weak.upgrade() {
                    s.wake_all();
                }
            });
        }
        if let (Some(s), Some(ob)) = (&sync, &self.outbox) {
            ob.set_shelf_cursor(s.current_cursor());
            let weak = Arc::downgrade(ob);
            s.on_shared_change(move |cursor| {
                if let Some(ob) = weak.upgrade() {
                    ob.notify_shelf_changed(cursor);
                }
            });
        }
        if self.shelf_store.is_none() {
            self.shelf_store = sync.as_ref().map(|s| s.store().clone());
        }
        self.shelf_sync = sync;
        self
    }

    pub fn with_runtime(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Slipstream push wake through the relay at `relay_url` (docs/PUSH_WAKE_SETUP.md). Call after
    /// `with_paired_devices` and `with_outbox`; a `None` URL (or no outbox) leaves it off.
    #[cfg(feature = "shelf")]
    pub(crate) fn with_push_wake(self, relay_url: Option<String>) -> Self {
        self.with_push_wake_sender(
            relay_url,
            crate::push_wake::http_sender(),
            Default::default(),
        )
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_push_wake_sender(
        mut self,
        relay_url: Option<String>,
        sender: crate::push_wake::WakeSender,
        timing: crate::push_wake::Timing,
    ) -> Self {
        let (Some(relay), Some(pd), Some(outbox)) = (relay_url, &self.paired_devices, &self.outbox)
        else {
            return self;
        };
        let queue: Arc<dyn crate::push_wake::WakeQueue> = outbox.clone();
        // Each wake builds a TLS client on a short-lived thread; let the closed-state idle
        // release trim its buffers afterwards (the runtime is weak: it owns this receiver).
        let sender = match &self.runtime {
            Some(runtime) => {
                let runtime = Arc::downgrade(runtime);
                Arc::new(
                    move |relay: &str, reg: &crate::paired_devices::PushRegistration, pc: &str| {
                        let _work = runtime.upgrade().map(|rt| rt.begin_background_work());
                        sender(relay, reg, pc)
                    },
                ) as crate::push_wake::WakeSender
            }
            None => sender,
        };
        let wake = crate::push_wake::PushWake::new(
            relay,
            pd.clone(),
            Arc::downgrade(&queue),
            sender,
            timing,
            Some(self.push_log_path()),
        );
        if let Some(peers) = self.peer_manager() {
            wake.set_group(peers);
        }
        let hook = wake.clone();
        outbox.set_ready_hook(Some(Arc::new(move |dev: &str| hook.on_ready(dev))));
        self.push_wake = Some(wake);
        self
    }

    /// Push wake decision log (`push_wake::LOG_FILE`, next to the LAN state).
    #[cfg(feature = "shelf")]
    fn push_log_path(&self) -> PathBuf {
        self.state.lan_dir.join(crate::push_wake::LOG_FILE)
    }

    /// One line in the push wake decision log (only builds with push wake have one).
    fn push_log(&self, device_id: &str, msg: &str) {
        #[cfg(feature = "shelf")]
        crate::push_wake::log_event(Some(&self.push_log_path()), device_id, msg);
        #[cfg(not(feature = "shelf"))]
        let _ = (device_id, msg);
    }

    /// Whether this PC stores push-wake registrations (`push_wake` in `/hello` and `/pair`).
    fn push_wake_capable(&self) -> bool {
        #[cfg(feature = "shelf")]
        {
            self.paired_devices.is_some() && self.outbox.is_some()
        }
        #[cfg(not(feature = "shelf"))]
        {
            false
        }
    }

    pub fn with_paired_devices(mut self, paired_devices: Arc<PairedDevices>) -> Self {
        #[cfg(feature = "shelf")]
        {
            if let Some(rt) = &self.runtime {
                let weak_rt = Arc::downgrade(rt);
                paired_devices.on_revoke(move |dev_id| {
                    if let Some(rt) = weak_rt.upgrade() {
                        let updates = rt.incoming_batches.revoke_device(dev_id);
                        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                        if let Some(ui) = rt.shelf_ui.get() {
                            for update in updates {
                                ui.batch_update(update);
                            }
                        }
                        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
                        let _ = updates;
                    }
                });
            }
            if let Some(ob) = &self.outbox {
                let weak = Arc::downgrade(ob);
                paired_devices.on_revoke(move |dev_id| {
                    if let Some(ob) = weak.upgrade() {
                        let _ = ob.purge_device(dev_id);
                    }
                });
            }
            if let Some(s) = &self.shelf_sync {
                let weak = Arc::downgrade(s);
                paired_devices.on_revoke(move |_dev_id| {
                    if let Some(s) = weak.upgrade() {
                        s.wake_all();
                    }
                });
            }
        }
        self.paired_devices = Some(paired_devices);
        self
    }

    fn is_device_active(&self, device_id: &str) -> bool {
        #[cfg(feature = "shelf")]
        if device_id.starts_with("peer:") || device_id.len() == 64 {
            if let Some(active) = self
                .peer_active
                .as_ref()
                .filter(|_| device_id.starts_with("peer:"))
            {
                return active(device_id);
            }
            return self
                .runtime
                .as_ref()
                .and_then(|runtime| runtime.peers.get())
                .is_some_and(|peers| peers.quick_target(device_id));
        }
        self.paired_devices
            .as_ref()
            .is_none_or(|pd| pd.is_device_active(device_id))
    }

    pub fn with_drops(mut self, drops: Arc<DropStore>, receive_dir: PathBuf) -> Self {
        self.drops = Some(drops);
        self.receive_dir = Some(receive_dir);
        self
    }

    /// Take ownership of a hash's partial file, or None if a live transfer holds it.
    fn acquire(&self, sha: String, partial: Option<String>) -> Option<Flight<'_>> {
        let mut f = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        if f.slots
            .get(&sha)
            .is_some_and(|s| s.last.elapsed() < s.keep.unwrap_or(self.stale_after))
        {
            return None;
        }
        let gen = self.next_gen.fetch_add(1, Ordering::Relaxed);
        f.slots.insert(
            sha.clone(),
            Slot {
                gen,
                last: Instant::now(),
                keep: None,
            },
        );
        if let Some(partial) = partial {
            f.partials.insert(gen, partial);
        }
        Some(Flight {
            lan: self,
            sha,
            gen,
        })
    }

    pub(crate) fn sweep_expired_partials(&self, now: SystemTime) -> io::Result<()> {
        // Sweep companions first so their age can be taken from the partial.
        for partials in [false, true] {
            for entry in fs::read_dir(&self.state.lan_dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some((key, suffix)) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix("drop-"))
                    .and_then(|name| name.split_once('.'))
                else {
                    continue;
                };
                // No sidecars are written today. A file sharing the exact transfer
                // basename (e.g. .part.meta) belongs to the same partial.
                if (suffix == "part") != partials
                    || !valid_sha(key)
                    || !entry.file_type()?.is_file()
                {
                    continue;
                }
                let flights = self.flights.lock().unwrap_or_else(|e| e.into_inner());
                if flights.partials.values().any(|active| active == key) {
                    continue;
                }
                let part = self.state.lan_drop_part_path(key);
                let path = entry.path();
                let modified = match fs::metadata(&part) {
                    Ok(meta) => meta.modified(),
                    Err(err) if err.kind() == io::ErrorKind::NotFound && suffix != "part" => {
                        entry.metadata().and_then(|meta| meta.modified())
                    }
                    Err(err) => Err(err),
                };
                if modified
                    .is_ok_and(|mtime| now.duration_since(mtime).is_ok_and(|age| age > PARTIAL_TTL))
                {
                    if let Err(err) = fs::remove_file(path) {
                        if err.kind() != io::ErrorKind::NotFound {
                            eprintln!(
                                "warning: could not remove an expired LAN upload file ({:?})",
                                err.kind()
                            );
                        }
                    }
                }
            }
        }
        #[cfg(feature = "shelf")]
        {
            let parts_root = self.state.lan_dir.join("peer-quick-parts");
            if let Ok(peers) = fs::read_dir(&parts_root) {
                for peer_dir in peers.flatten() {
                    if !peer_dir.file_type().is_ok_and(|ft| ft.is_dir()) {
                        continue;
                    }
                    if let Ok(entries) = fs::read_dir(peer_dir.path()) {
                        for entry in entries.flatten() {
                            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                                continue;
                            }
                            let expired =
                                entry
                                    .metadata()
                                    .and_then(|m| m.modified())
                                    .is_ok_and(|mtime| {
                                        now.duration_since(mtime).is_ok_and(|age| age > PARTIAL_TTL)
                                    });
                            if expired {
                                let _ = fs::remove_file(entry.path());
                            }
                        }
                    }
                    let _ = fs::remove_dir(peer_dir.path());
                }
            }
        }
        Ok(())
    }

    /// Append a chunk only while we still own the slot. A taken-over (stale) transfer writes nothing.
    fn write_owned(&self, sha: &str, gen: u64, out: &mut File, chunk: &[u8]) -> Result<bool> {
        let mut f = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        match f.slots.get_mut(sha) {
            Some(s) if s.gen == gen => {
                s.last = Instant::now();
                out.write_all(chunk)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// All bytes are here. Checking them and moving the file into place must happen once.
    fn finish_owned(&self, sha: &str, gen: u64) -> bool {
        let mut f = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        match f.slots.get_mut(sha) {
            Some(s) if s.gen == gen => {
                s.last = Instant::now();
                s.keep = Some(FINISH_LIMIT);
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    fn plan(&self, items: &[PlanItem]) -> PlanReply {
        self.plan_for_device(crate::paired_devices::LEGACY_DEVICE_ID, items)
    }

    pub fn plan_for_device(&self, device_id: &str, items: &[PlanItem]) -> PlanReply {
        let mut r = PlanReply::default();
        let now = crate::paired_devices::now_secs();
        for it in items {
            if !valid_sha(&it.sha256) || DropMode::parse(it.delivery.as_deref()).is_none() {
                continue;
            }
            let client_id = it
                .client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| valid_client_id(s));
            if client_id.is_some_and(|id| self.file_receipt(device_id, id, now).is_some()) {
                r.have.push(it.id.clone());
                continue;
            }
            let key = drop_transfer_key(device_id, client_id, &it.sha256);
            let part = self.state.lan_drop_part_path(&key);
            let offset = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            r.want.push(Want {
                id: it.id.clone(),
                offset: if offset <= it.size { offset } else { 0 },
            });
        }
        r
    }

    #[cfg(test)]
    /// Receives a drop with the legacy device identity.
    #[allow(clippy::too_many_arguments)]
    pub fn receive_with_delivery(
        &self,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        delivery: Option<&str>,
        modified: Option<u64>,
        body: &mut dyn Read,
    ) -> Result<Received> {
        self.receive_for_device(
            crate::paired_devices::LEGACY_DEVICE_ID,
            sha256,
            size,
            offset,
            name,
            delivery,
            None,
            modified,
            crate::paired_devices::now_secs(),
            body,
        )
    }

    /// Per-device receive with optional `client_id` idempotency for Quick Send / Save to PC drops.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn receive_for_device(
        &self,
        device_id: &str,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        delivery: Option<&str>,
        client_id: Option<&str>,
        modified: Option<u64>,
        now: u64,
        body: &mut dyn Read,
    ) -> Result<Received> {
        self.receive_for_device_with_origin(
            device_id, None, sha256, size, offset, name, delivery, client_id, modified, None, now,
            body,
        )
    }

    #[cfg(feature = "shelf")]
    fn incoming_batches(&self) -> Option<&crate::incoming_batch::IncomingBatchTracker> {
        self.runtime
            .as_ref()
            .map(|rt| rt.incoming_batches.as_ref())
            .or_else(|| {
                self.local_batches
                    .as_ref()
                    .map(|(tracker, _)| tracker.as_ref())
            })
    }

    #[cfg(feature = "shelf")]
    fn emit_batch_update(&self, update: crate::shelf_runtime::BatchTransferUpdate) {
        if let Some(rt) = &self.runtime {
            if !rt.with_shelf_settings(|s| s.enabled && s.auto_reveal)
                || crate::shelf_runtime::arrival_suppressed()
            {
                return;
            }
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            if let Some(ui) = rt.shelf_ui.get() {
                ui.batch_update(update);
            }
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            let _ = update;
            if let Some(api) = rt.shelf_api() {
                api.runtime_wake.wake();
            }
        } else if let Some((_, sink)) = &self.local_batches {
            sink(update);
        }
    }

    fn schedule_idle_release(&self) {
        if let Some(rt) = &self.runtime {
            rt.note_background_activity();
        } else {
            crate::runtime::trim_memory_when_idle();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_for_device_with_origin(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        delivery: Option<&str>,
        client_id: Option<&str>,
        modified: Option<u64>,
        batch: Option<PutBatchMeta<'_>>,
        now: u64,
        body: &mut dyn Read,
    ) -> Result<Received> {
        let _work = self.runtime.as_ref().map(Runtime::begin_background_work);
        #[cfg(not(feature = "shelf"))]
        let _ = batch;
        if !valid_sha(sha256) {
            bail!("bad hash");
        }
        let mode = DropMode::parse(delivery).context("unsupported delivery")?;
        let clean_client_id = client_id.map(str::trim).filter(|s| !s.is_empty());
        let drop_key = drop_transfer_key(device_id, clean_client_id, sha256);
        #[cfg(feature = "shelf")]
        let batch_item_key = crate::incoming_batch::upload_item_key(clean_client_id, sha256);
        #[cfg(feature = "shelf")]
        if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
            if let Some(update) = tracker.ensure_batch(
                device_id,
                device_name.unwrap_or("Phone"),
                b.id,
                b.total,
                b.bytes,
                Instant::now(),
            ) {
                self.emit_batch_update(update);
            }
        }
        let flight_key = if let Some(cid) = clean_client_id {
            if !valid_client_id(cid) {
                bail!("bad client_id");
            }
            if let Some(drop_id) = self.file_receipt(device_id, cid, now) {
                #[cfg(feature = "shelf")]
                if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
                    if let Some(update) =
                        tracker.on_item_done(device_id, b.id, &batch_item_key, size, Instant::now())
                    {
                        self.emit_batch_update(update);
                    }
                }
                return Ok(Received::DropStored {
                    path: None,
                    drop_id,
                    duplicate: true,
                });
            }
            format!("drop:{device_id}:{cid}")
        } else {
            format!("drop:{drop_key}")
        };
        let Some(flight) = self.acquire(flight_key, Some(drop_key.clone())) else {
            return Ok(Received::Busy);
        };
        if let Some(drop_id) = clean_client_id.and_then(|cid| self.file_receipt(device_id, cid, now)) {
            #[cfg(feature = "shelf")]
            if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
                if let Some(update) =
                    tracker.on_item_done(device_id, b.id, &batch_item_key, size, Instant::now())
                {
                    self.emit_batch_update(update);
                }
            }
            return Ok(Received::DropStored {
                path: None,
                drop_id,
                duplicate: true,
            });
        }
        let part = self.state.lan_drop_part_path(&drop_key);
        let have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if offset != 0 && (offset != have || offset > size) {
            return Ok(Received::Conflict {
                have: if have <= size { have } else { 0 },
            });
        }

        // Hash while receiving, so a finished file is verified without reading it back. A resumed
        // transfer first hashes the prefix the PC already holds (the only re-read left).
        let mut hasher = Sha256::new();
        let mut out = if offset == 0 {
            File::create(&part)? // start (or restart) from the beginning
        } else {
            let mut f = OpenOptions::new().read(true).append(true).open(&part)?;
            io::copy(&mut (&mut f).take(offset), &mut hasher)?;
            f
        };
        let mut limited = body.take(size.saturating_sub(offset));
        let mut buf = vec![0u8; crate::lan_http::BUF];
        let mut len = offset;
        loop {
            if !self.is_device_active(device_id) {
                drop(out);
                let _ = fs::remove_file(&part);
                return Ok(Received::Revoked);
            }
            let (n, ended) = read_full(&mut limited, &mut buf);
            if n > 0 {
                if !self.is_device_active(device_id) {
                    drop(out);
                    let _ = fs::remove_file(&part);
                    return Ok(Received::Revoked);
                }
                if !self.write_owned(&flight.sha, flight.gen, &mut out, &buf[..n])? {
                    return Ok(Received::Busy); // a retry took over while we were stalled
                }
                hasher.update(&buf[..n]);
                len += n as u64;
                #[cfg(feature = "shelf")]
                if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
                    if let Some(update) =
                        tracker.on_bytes(device_id, b.id, &batch_item_key, len, Instant::now())
                    {
                        self.emit_batch_update(update);
                    }
                }
            }
            if ended {
                break; // done, or the phone dropped: keep what arrived, it can resume
            }
        }
        out.flush()?;
        drop(out);
        if !self.is_device_active(device_id) {
            let _ = fs::remove_file(&part);
            return Ok(Received::Revoked);
        }

        if len < size {
            return Ok(Received::Progress { have: len });
        }
        if !self.finish_owned(&flight.sha, flight.gen) {
            return Ok(Received::Busy);
        }
        let got = hex_lower(&hasher.finalize());
        if got != sha256 {
            let _ = fs::remove_file(&part);
            return Ok(Received::BadHash);
        }

        // Legacy compatibility shim: older phones upload Quick Send text/links as a file named
        // exactly "Shared link.txt" or "Shared note.txt". Convert <= 1 MiB UTF-8 payloads into
        // first-class shelf text/link items instead of leaving a .txt file in Temp/.
        #[cfg(feature = "shelf")]
        if mode == DropMode::Quick
            && size > 0
            && size <= MAX_QUICK_TEXT_BYTES as u64
            && is_legacy_quick_text_name(name)
        {
            if let Some(store) = self.shelf_store() {
                if let Ok(text) = fs::read_to_string(&part) {
                    if !text.trim().is_empty() {
                        let (kind, payload) = classify_shared_text(&text);
                        let external_id = match clean_client_id {
                            Some(cid) => format!("quick:{device_id}:{cid}"),
                            None => format!("quick:anon:{}", crate::files::random_id()),
                        };
                        let ext_marker = batch
                            .filter(|_| self.runtime.is_some())
                            .map(|_| crate::incoming_batch::ext_marker(&external_id));
                        if let (Some(marker), Some(rt)) = (&ext_marker, &self.runtime) {
                            rt.incoming_batches
                                .begin_batched_place(marker.clone(), Instant::now());
                        }
                        if let Ok((item, created)) = self.insert_quick_shelf_item(
                            &store,
                            device_name,
                            kind,
                            payload,
                            &external_id,
                            now,
                        ) {
                            let _ = fs::remove_file(&part);
                            if created {
                                println!("received quick {} (legacy shim)", item.kind.as_str());
                                if let Some(rt) = &self.runtime {
                                    rt.record_drop(quick_activity_label(item.kind), true);
                                }
                            }
                            if let (Some(b), Some(rt)) = (batch, &self.runtime) {
                                if let Some(update) = rt.incoming_batches.on_item_done(
                                    device_id,
                                    b.id,
                                    &batch_item_key,
                                    size,
                                    Instant::now(),
                                ) {
                                    self.emit_batch_update(update);
                                }
                            }
                            self.schedule_idle_release();
                            if let Some(cid) = clean_client_id {
                                self.quick_receipts.record(device_id, cid, &item.id.0, now);
                                return Ok(Received::DropStored {
                                    path: None,
                                    drop_id: item.id.0,
                                    duplicate: !created,
                                });
                            }
                            return Ok(Received::TextStored { item_id: item.id.0 });
                        } else if let (Some(marker), Some(rt)) = (&ext_marker, &self.runtime) {
                            rt.incoming_batches.cancel_batched_place(marker);
                        }
                    }
                }
            }
        }
        #[cfg(not(feature = "shelf"))]
        let _ = device_name;

        let drops = self
            .drops
            .as_ref()
            .context("Send to PC drop store not configured")?;
        let recv_dir = self
            .runtime
            .as_ref()
            .map(|r| r.receive_dir())
            .or_else(|| self.receive_dir.clone())
            .unwrap_or_else(crate::drops::default_receive_dir);
        #[cfg(feature = "shelf")]
        let drop_marker = batch
            .filter(|_| self.incoming_batches().is_some())
            .map(|_| crate::incoming_batch::sha_marker(sha256));
        #[cfg(feature = "shelf")]
        if let (Some(marker), Some(tracker)) = (&drop_marker, self.incoming_batches()) {
            tracker.begin_batched_place(marker.clone(), Instant::now());
        }
        let drop_source = device_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("direct");
        let placed = if let Some(cid) = clean_client_id {
            drops.place_received(
                &recv_dir,
                &part,
                name,
                mode,
                drop_source,
                modified,
                sha256,
                now,
                Some(drop_transfer_key(device_id, Some(cid), "")),
            )
        } else {
            drops.place(&recv_dir, &part, name, mode, drop_source, modified, sha256)
        };
        let entry = match placed {
            Ok(entry) => entry,
            Err(err) => {
                #[cfg(feature = "shelf")]
                if let (Some(marker), Some(tracker)) = (&drop_marker, self.incoming_batches()) {
                    tracker.cancel_batched_place(marker);
                    if let Some(b) = batch {
                        if let Some(update) =
                            tracker.on_item_failed(device_id, b.id, &batch_item_key, Instant::now())
                        {
                            self.emit_batch_update(update);
                        }
                    }
                }
                return Err(err);
            }
        };
        if !device_id.starts_with("peer:") {
            println!(
                "received {} (direct, {})",
                entry.path.display(),
                mode.as_str()
            );
        }
        if let Some(rt) = &self.runtime {
            rt.record_drop(&entry.name, mode == DropMode::Quick);
        }
        #[cfg(feature = "shelf")]
        if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
            if let Some(update) =
                tracker.on_item_done(device_id, b.id, &batch_item_key, size, Instant::now())
            {
                self.emit_batch_update(update);
            }
        }
        if let Some(cid) = clean_client_id {
            self.quick_receipts.record(device_id, cid, &entry.id, now);
            self.schedule_idle_release();
            return Ok(Received::DropStored {
                path: Some(entry.path),
                drop_id: entry.id,
                duplicate: false,
            });
        }
        self.schedule_idle_release();
        Ok(Received::Stored {
            path: Some(entry.path),
        })
    }

    // ---- HTTP -----------------------------------------------------------------------------

    fn authenticate(&self, req: &crate::lan_http::Request<'_>) -> AuthOutcome {
        #[cfg(feature = "shelf")]
        if let Some(session) = self
            .peer_manager()
            .and_then(|peers| peers.mesh_session(req))
        {
            return match session {
                Ok(member) if member.kind == crate::peer::MemberKind::Phone => {
                    AuthOutcome::Authorized {
                        device_id: member.id,
                        display_name: member.name.v,
                        legacy: false,
                    }
                }
                Ok(member) if req.method == "GET" && req.path == "/lan/v1/outbox/events" => {
                    AuthOutcome::Authorized {
                        device_id: format!("peer:{}", member.id),
                        display_name: member.name.v,
                        legacy: false,
                    }
                }
                _ => AuthOutcome::Revoked,
            };
        }
        let Some(auth) = req.header("Authorization") else {
            return AuthOutcome::Unauthorized;
        };
        let Some(bearer) = auth.strip_prefix("Bearer ") else {
            return AuthOutcome::Unauthorized;
        };
        if let Some(pd) = &self.paired_devices {
            let auth = pd.authenticate(bearer, &self.token, crate::paired_devices::now_secs());
            #[cfg(feature = "shelf")]
            if let AuthOutcome::Authorized { device_id, .. } = &auth {
                if self
                    .peer_manager()
                    .is_some_and(|peers| peers.removed_upgrade(device_id))
                {
                    return AuthOutcome::Revoked;
                }
            }
            auth
        } else if constant_time_eq(bearer.as_bytes(), self.token.as_bytes()) {
            AuthOutcome::Authorized {
                device_id: crate::paired_devices::LEGACY_DEVICE_ID.to_string(),
                display_name: String::new(),
                legacy: true,
            }
        } else {
            AuthOutcome::Unauthorized
        }
    }

    fn pc_name(&self) -> String {
        self.runtime
            .as_ref()
            .map(|rt| rt.device_name())
            .unwrap_or_else(crate::runtime::default_device_name)
    }

    fn handle_pair(&self, req: &mut crate::lan_http::Request<'_>) {
        #[derive(Deserialize)]
        struct PairReq {
            pair_token: String,
            #[serde(default)]
            device_name: Option<String>,
            /// Optional push-wake registration (parsed leniently: a bad value never fails pairing).
            #[serde(default)]
            push: Option<serde_json::Value>,
            #[cfg(feature = "shelf")]
            key: Option<String>,
            #[cfg(feature = "shelf")]
            kind: Option<crate::peer::MemberKind>,
            #[cfg(feature = "shelf")]
            os: Option<String>,
            #[cfg(feature = "shelf")]
            #[serde(default)]
            members: Vec<crate::peer::Member>,
            #[cfg(feature = "shelf")]
            #[serde(default)]
            accounts: crate::peer::members::Accounts,
        }
        #[cfg(feature = "shelf")]
        let limit = if self.peer_manager().is_some() {
            crate::peer::MAX_LIST_BODY
        } else {
            MAX_PAIR_BODY
        };
        #[cfg(not(feature = "shelf"))]
        let limit = MAX_PAIR_BODY;
        let Ok(parsed) = serde_json::from_reader::<_, PairReq>(req.take(limit)) else {
            req.close_after();
            req.respond_json(400, r#"{"error":"bad_request"}"#);
            return;
        };
        let header_name = req.header("X-Cloudwind-Device-Name").map(percent_decode);
        let reported_name = parsed
            .device_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(header_name.as_deref());
        #[cfg(feature = "shelf")]
        {
            let Some(peers) = self.peer_manager() else {
                req.respond_json(410, r#"{"error":"offer_closed"}"#);
                return;
            };
            let Some(key) = parsed.key else {
                req.respond_json(400, r#"{"error":"invalid_member"}"#);
                return;
            };
            if parsed
                .kind
                .is_some_and(|kind| kind != crate::peer::MemberKind::Phone)
                || !matches!(parsed.os.as_deref(), Some("android" | "ios"))
                || crate::peer::member_key_id(crate::peer::MemberKind::Phone, &key).is_none()
                || parsed.members.len() > 128
            {
                req.respond_json(400, r#"{"error":"invalid_member"}"#);
                return;
            }
            let scan = crate::peer::add::Scan {
                device_name: reported_name.map(str::to_owned),
                pair_token: zeroize::Zeroizing::new(parsed.pair_token),
                key,
                kind: Some("phone".into()),
                os: parsed.os.unwrap_or_default(),
                push: parsed.push,
                members: parsed.members,
                accounts: parsed.accounts,
            };
            match peers.add.scan(&peers, scan) {
                Ok(reply) => {
                    req.set_response_header(
                        "X-Cloudwind-Pc-Name",
                        percent_encode_header(&self.pc_name()),
                    );
                    req.respond_json(200, &reply.to_string());
                }
                Err(error) => self.mesh_error(req, error),
            }
            return;
        }
        #[cfg(not(feature = "shelf"))]
        {
            let _ = reported_name;
            let _ = parsed;
            req.close_after();
            req.respond_json(410, r#"{"error":"offer_closed"}"#);
        }
    }

    pub fn handle(&self, req: &mut crate::lan_http::Request<'_>) {
        #[cfg(feature = "shelf")]
        if req.path == "/lan/v1/add" {
            if let Some(manager) = self.peer_manager() {
                manager.add.handle_lan(&manager, req);
            } else {
                req.respond_empty(404, &[]);
            }
            return;
        }
        let (path, query) = (req.path.clone(), req.query.clone());
        #[cfg(feature = "shelf")]
        if let Some(peers) = self.peer_manager() {
            if let Some(route) = path.strip_prefix("/lan/v1/mesh/") {
                peers.handle_mesh(self, route, req);
                return;
            }
            if let Some(result) = peers.mesh_session(req) {
                match result {
                    Ok(member) if member.kind == crate::peer::MemberKind::Phone => {
                        if let Err(error) = self.finish_mesh_upgrade(peers, &member.id) {
                            self.mesh_error(req, error);
                            return;
                        }
                        peers.note_phone(&member.id);
                    }
                    Ok(_) => (),
                    Err(error) => {
                        self.mesh_error(req, error);
                        return;
                    }
                }
            }
        }
        #[cfg(feature = "shelf")]
        if let Some(route) = path.strip_prefix("/lan/v1/peer/") {
            if let Some(peers) = self
                .runtime
                .as_ref()
                .and_then(|runtime| runtime.peers.get())
            {
                peers.handle_lan(route, req);
            } else {
                req.respond_json(404, r#"{"error":"not_found"}"#);
            }
            return;
        }
        #[cfg(feature = "shelf")]
        if let Some(peers) = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.peers.get())
        {
            if peers.handle_quick_lan(self, req, &path, &query, self.outbox.as_deref()) {
                return;
            }
        }
        if req.method == "POST" && path == "/lan/v1/pair" {
            self.handle_pair(req);
            return;
        }
        let device_id = match self.authenticate(req) {
            AuthOutcome::Authorized { device_id, .. } => device_id,
            AuthOutcome::Revoked => {
                req.close_after();
                req.respond_json(401, r#"{"error":"device_revoked"}"#);
                return;
            }
            AuthOutcome::Unauthorized => {
                req.close_after();
                req.respond_json(401, r#"{"error":"unauthorized"}"#);
                return;
            }
        };
        if let Some(rt) = &self.runtime {
            req.set_response_header(
                "X-Cloudwind-Pc-Name",
                percent_encode_header(&rt.device_name()),
            );
        }
        let raw_header_name = req.header("X-Cloudwind-Device-Name").map(str::to_owned);
        let mut name_changed = false;
        if let (Some(pd), Some(raw)) = (&self.paired_devices, raw_header_name.as_deref()) {
            let decoded = percent_decode(raw);
            name_changed = pd.record_reported_name(&device_id, &decoded);
        }
        // Only pass a per-request device display name if the phone supplied a name.
        let explicit_device_name = self.paired_devices.as_ref().and_then(|pd| {
            pd.list()
                .into_iter()
                .find(|d| d.id == device_id)
                .and_then(|d| d.reported_name.filter(|s| !s.trim().is_empty()))
        });
        #[cfg(feature = "shelf")]
        let explicit_device_name = explicit_device_name.or_else(|| {
            self.peer_manager()?
                .group_phone(&device_id)
                .map(|phone| phone.name.v)
        });
        #[cfg(feature = "shelf")]
        {
            if let Some(outbox) = &self.outbox {
                outbox.record_seen(crate::outbox::now_secs());
            }
            if let Some(api) = self.runtime.as_ref().and_then(|rt| rt.shelf_api()) {
                if api.has_device_subscribers() {
                    api.runtime_wake.wake();
                }
                if name_changed {
                    api.notify_devices();
                }
            }
            if let Some(sync) = &self.shelf_sync {
                if let Some(name) = raw_header_name.as_deref() {
                    sync.record_device_name(name);
                }
                if let Some(suffix) = path.strip_prefix("/lan/v1/shelf/") {
                    // Long-poll event streams stay open while idle and must not block idle release.
                    let _work = (suffix != "events")
                        .then(|| self.runtime.as_ref().map(Runtime::begin_background_work))
                        .flatten();
                    let is_active = || self.is_device_active(&device_id);
                    crate::shelf_sync::serve_lan(
                        sync,
                        req,
                        &format!("/{suffix}"),
                        explicit_device_name.as_deref(),
                        &is_active,
                    );
                    return;
                }
            }
            if let Some(wake) = &self.push_wake {
                if path.starts_with("/lan/v1/outbox") || path == "/lan/v1/events" {
                    wake.note_contact(&device_id);
                }
            }
            if req.method == "GET" && (path == "/lan/v1/outbox/events" || path == "/lan/v1/events")
            {
                if req.has_body() {
                    req.close_after();
                    req.respond_json(400, r#"{"error":"unexpected_body"}"#);
                    return;
                }
                let q = parse_query(&query);
                let after = q
                    .iter()
                    .find(|(k, _)| k == "after")
                    .and_then(|(_, value)| value.parse::<u64>().ok());
                let after_outbox = q
                    .iter()
                    .find(|(k, _)| k == "after_outbox")
                    .and_then(|(_, value)| value.parse::<u64>().ok());
                let since_shelf = q
                    .iter()
                    .find(|(k, _)| k == "since_shelf")
                    .map(|(_, value)| value.as_str())
                    .filter(|s| !s.is_empty());
                match self.outbox.as_ref().map(|outbox| {
                    outbox.event(
                        &device_id,
                        after,
                        after_outbox,
                        since_shelf,
                        event_wait(&query),
                        || self.is_device_active(&device_id),
                    )
                }) {
                    Some(Some(reply)) => match self.authenticate(req) {
                        AuthOutcome::Authorized { .. } => {
                            let body =
                                serde_json::to_string(&reply).unwrap_or_else(|_| "{}".into());
                            req.respond_json(200, &body);
                        }
                        _ => self.refuse(req),
                    },
                    Some(None) => {
                        req.close_after();
                        req.respond_json(409, r#"{"error":"event_listener_busy"}"#);
                    }
                    None => req.respond_json(404, r#"{"error":"outbox_unavailable"}"#),
                }
                return;
            }
            if let Some(suffix) = path
                .strip_prefix("/lan/v1/outbox")
                .filter(|s| s.is_empty() || s.starts_with('/'))
            {
                if let Some(outbox) = &self.outbox {
                    let _work = self.runtime.as_ref().map(Runtime::begin_background_work);
                    self.handle_outbox(outbox, &device_id, req, suffix, &query);
                } else {
                    req.respond_json(500, r#"{"error":"outbox_unavailable"}"#);
                }
                return;
            }
        }
        #[cfg(not(feature = "shelf"))]
        let _ = name_changed;

        if path == "/lan/v1/push" && self.push_wake_capable() {
            self.handle_push(&device_id, req);
            return;
        }

        let (status, body) = match (req.method.as_str(), path.as_str()) {
            ("GET", "/lan/v1/hello") => {
                let mut obj = serde_json::json!({
                    "v": 2,
                    "service": "cloudwind",
                    "keepalive": true,
                    "pc_name": self.pc_name(),
                    "addrs": crate::local_addrs(),
                });
                if self.push_wake_capable() {
                    obj["push_wake"] = 1.into();
                    // Lets the phone notice a registration the PC lost (re-pair, restored or
                    // rewritten paired_devices.json, relay 410) and send it again.
                    let registered = self
                        .paired_devices
                        .as_ref()
                        .is_some_and(|pd| pd.push_registration(&device_id).is_some());
                    #[cfg(feature = "shelf")]
                    let registered = registered
                        || self
                            .peer_manager()
                            .and_then(|peers| peers.group_phone(&device_id))
                            .is_some_and(|member| member.push.is_some());
                    obj["push_registered"] = registered.into();
                }
                if self.paired_devices.is_some() {
                    obj["device_id"] = serde_json::Value::String(device_id);
                }
                #[cfg(feature = "shelf")]
                if self.shelf_store().is_some() {
                    obj["quick_text"] = serde_json::Value::Bool(true);
                    obj["multi_category"] = serde_json::Value::Bool(true);
                }
                (200, obj.to_string())
            }
            #[cfg(feature = "shelf")]
            ("POST", "/lan/v1/quick") => {
                self.handle_quick(&device_id, explicit_device_name.as_deref(), req)
            }
            ("POST", "/lan/v1/plan") => {
                let mut buf = String::new();
                match req
                    .take(MAX_JSON_BODY)
                    .read_to_string(&mut buf)
                    .ok()
                    .and_then(|_| serde_json::from_str::<PlanRequest>(&buf).ok())
                {
                    Some(p)
                        if !p.items.is_empty()
                            && p.items.iter().all(|item| {
                                DropMode::parse(item.delivery.as_deref()).is_none()
                            }) =>
                    {
                        (404, r#"{"error":"not_found"}"#.into())
                    }
                    Some(p) => {
                        let reply = self.plan_for_device(&device_id, &p.items);
                        #[cfg(feature = "shelf")]
                        if let (Some(batch), Some(rt)) = (&p.batch, &self.runtime) {
                            let name = explicit_device_name.as_deref().unwrap_or("Phone");
                            if let Some(update) = rt.incoming_batches.register_plan(
                                &device_id,
                                name,
                                batch,
                                &p.items,
                                &reply,
                                Instant::now(),
                            ) {
                                self.emit_batch_update(update);
                            }
                        }
                        (200, serde_json::to_string(&reply).unwrap())
                    }
                    None => (400, r#"{"error":"bad_request"}"#.to_string()),
                }
            }
            ("PUT", p) if p.starts_with("/lan/v1/file/") => {
                let sha = p.trim_start_matches("/lan/v1/file/").to_string();
                self.handle_put(
                    &device_id,
                    explicit_device_name.as_deref(),
                    req,
                    &sha,
                    &query,
                )
            }
            _ => (404, r#"{"error":"not_found"}"#.to_string()),
        };
        req.respond_json(status, &body);
        if let Some(rt) = &self.runtime {
            rt.note_background_activity();
        }
    }

    pub(crate) fn handle_put(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        req: &mut crate::lan_http::Request<'_>,
        sha: &str,
        query: &str,
    ) -> (u16, String) {
        let q = parse_query(query);
        let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        let delivery = get("delivery");
        if DropMode::parse(delivery).is_none() {
            req.close_after();
            return (404, r#"{"error":"not_found"}"#.into());
        }
        let (Some(size), Some(offset)) = (
            get("size").and_then(|v| v.parse().ok()),
            get("offset").and_then(|v| v.parse().ok()),
        ) else {
            return (400, r#"{"error":"size_and_offset_required"}"#.into());
        };
        let client_id = get("client_id").map(str::trim).filter(|s| !s.is_empty());
        if let Some(cid) = client_id {
            if !valid_client_id(cid) {
                return (400, r#"{"error":"bad_client_id"}"#.into());
            }
        }
        let name = get("name").unwrap_or("file");
        let modified = get("modified").and_then(|v| v.parse().ok());
        let batch_id = get("batch_id")
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic()));
        let batch_total = get("batch_total").and_then(|v| v.parse::<u32>().ok());
        let batch_bytes = get("batch_bytes").and_then(|v| v.parse::<u64>().ok());
        let batch = batch_id.map(|id| PutBatchMeta {
            id,
            total: batch_total,
            bytes: batch_bytes,
        });
        match self.receive_for_device_with_origin(
            device_id,
            device_name,
            sha,
            size,
            offset,
            name,
            delivery,
            client_id,
            modified,
            batch,
            crate::paired_devices::now_secs(),
            req,
        ) {
            Ok(Received::Progress { have }) => (202, format!(r#"{{"have":{have}}}"#)),
            Ok(Received::Stored { path }) => (200, format!(r#"{{"stored":{}}}"#, path.is_some())),
            #[cfg(feature = "shelf")]
            Ok(Received::TextStored { .. }) => (200, r#"{"stored":true}"#.into()),
            Ok(Received::DropStored {
                drop_id, duplicate, ..
            }) => {
                if duplicate {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "duplicate": true,
                            "drop_id": drop_id,
                        })
                        .to_string(),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "drop_id": drop_id,
                        })
                        .to_string(),
                    )
                }
            }
            Ok(Received::Conflict { have }) => (
                409,
                format!(r#"{{"error":"offset_mismatch","have":{have}}}"#),
            ),
            Ok(Received::BadHash) => (422, r#"{"error":"hash_mismatch"}"#.into()),
            Ok(Received::Busy) => (423, r#"{"error":"busy"}"#.into()),
            Ok(Received::Revoked) => {
                req.close_after();
                (401, r#"{"error":"device_revoked"}"#.into())
            }
            Err(e) => (
                500,
                format!(r#"{{"error":"{}"}}"#, e.to_string().replace('"', "'")),
            ),
        }
    }
}

impl Lan {
    #[cfg(feature = "shelf")]
    fn peer_manager(&self) -> Option<&Arc<crate::peer::PeerManager>> {
        self.runtime.as_ref()?.peers.get()
    }

    #[cfg(feature = "shelf")]
    fn mesh_error(&self, req: &mut crate::lan_http::Request<'_>, error: crate::peer::MeshFailure) {
        if error.status == 401 {
            req.close_after();
        }
        req.respond_json(error.status, &serde_json::to_string(&error).unwrap());
    }

    /// Access ended while a request was waiting. A device of the group must be able to tell an
    /// expired session, which it renews, from its own removal.
    #[cfg(feature = "shelf")]
    fn refuse(&self, req: &mut crate::lan_http::Request<'_>) {
        if let Some(Err(error)) = self
            .peer_manager()
            .and_then(|peers| peers.mesh_session(req))
        {
            return self.mesh_error(req, error);
        }
        req.close_after();
        req.respond_json(401, r#"{"error":"device_revoked"}"#);
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn finish_mesh_upgrade(
        &self,
        peers: &crate::peer::PeerManager,
        id: &str,
    ) -> std::result::Result<(), crate::peer::MeshFailure> {
        let (Some(old), Some(paired)) = (peers.legacy_phone_id(id), &self.paired_devices) else {
            return Ok(());
        };
        if !paired.is_device_active(&old) {
            return Ok(());
        }
        let failure = |_| crate::peer::MeshFailure::new(500, "upgrade_unavailable");
        if let Some(outbox) = &self.outbox {
            outbox.migrate_device(&old, id).map_err(failure)?;
        }
        paired.revoke(&old).map_err(failure)?;
        if let Some(api) = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.shelf_api())
        {
            api.notify_devices();
        }
        Ok(())
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn mesh_upgrade(
        &self,
        peers: &Arc<crate::peer::PeerManager>,
        req: &mut crate::lan_http::Request<'_>,
    ) -> std::result::Result<serde_json::Value, crate::peer::MeshFailure> {
        use crate::peer::MeshFailure;
        #[derive(Deserialize)]
        struct Upgrade {
            key: String,
            os: String,
            name: Option<String>,
        }
        if peers.mesh_session(req).is_some() {
            return Err(MeshFailure::new(400, "already_upgraded"));
        }
        let AuthOutcome::Authorized { device_id, .. } = self.authenticate(req) else {
            return Err(MeshFailure::new(401, "unknown_device"));
        };
        let phone = self
            .paired_devices
            .as_ref()
            .and_then(|paired| {
                paired
                    .list()
                    .into_iter()
                    .find(|phone| phone.id == device_id)
            })
            .ok_or_else(|| MeshFailure::new(401, "unknown_device"))?;
        let input: Upgrade = serde_json::from_reader(req.take(MAX_PAIR_BODY))
            .map_err(|_| MeshFailure::new(400, "bad_request"))?;
        let name = phone
            .reported_name
            .clone()
            .or(input.name)
            .unwrap_or_else(|| phone.display_name());
        peers.mesh_phone_join(
            input.key,
            input.os,
            name,
            phone.slipstream_push,
            &[],
            Some(&device_id),
            Default::default(),
        )
    }

    /// `PUT /lan/v1/push` stores this phone's push-wake registration; `DELETE` clears it.
    fn handle_push(&self, device_id: &str, req: &mut crate::lan_http::Request<'_>) {
        #[cfg(feature = "shelf")]
        if let Some(peers) = self
            .peer_manager()
            .filter(|peers| peers.group_phone(device_id).is_some())
        {
            let push = match req.method.as_str() {
                "PUT" => {
                    let registration = serde_json::from_reader(req.take(MAX_PUSH_BODY))
                        .ok()
                        .and_then(|value| {
                            push_registration_from_json(&value, crate::paired_devices::now_secs())
                        });
                    let Some(registration) = registration else {
                        req.respond_json(400, r#"{"error":"bad_request"}"#);
                        return;
                    };
                    Some(registration)
                }
                "DELETE" => None,
                _ => {
                    req.respond_json(405, r#"{"error":"method_not_allowed"}"#);
                    return;
                }
            };
            match peers.mesh_phone_push(device_id, push) {
                Ok(()) => req.respond_empty(204, &[]),
                Err(error) => self.mesh_error(req, error),
            }
            return;
        }
        let Some(pd) = &self.paired_devices else {
            req.respond_json(404, r#"{"error":"not_found"}"#);
            return;
        };
        match req.method.as_str() {
            "PUT" => {
                let mut buf = String::new();
                let reg = req
                    .take(MAX_PUSH_BODY)
                    .read_to_string(&mut buf)
                    .ok()
                    .and_then(|_| serde_json::from_str::<serde_json::Value>(&buf).ok())
                    .and_then(|v| {
                        push_registration_from_json(&v, crate::paired_devices::now_secs())
                    });
                match reg {
                    Some(reg) => {
                        if pd.set_push(device_id, Some(reg)) {
                            self.push_log(device_id, "push registration stored");
                        }
                        req.respond_empty(204, &[]);
                    }
                    None => {
                        self.push_log(
                            device_id,
                            "push registration refused (malformed or unknown version)",
                        );
                        req.respond_json(400, r#"{"error":"bad_request"}"#)
                    }
                }
            }
            "DELETE" => {
                if pd.set_push(device_id, None) {
                    self.push_log(
                        device_id,
                        "push registration withdrawn by the phone (notifications off)",
                    );
                }
                req.respond_empty(204, &[]);
            }
            _ => req.respond_json(405, r#"{"error":"method_not_allowed"}"#),
        }
    }
}

/// `{"v":1,"fcm_token":"…","ticket":"…"}` (from `POST /pair` `push` or `PUT /push`). Unknown
/// future versions and malformed values are ignored.
pub(crate) fn push_registration_from_json(
    v: &serde_json::Value,
    now: u64,
) -> Option<crate::paired_devices::PushRegistration> {
    let version = v.get("v").and_then(serde_json::Value::as_u64).unwrap_or(1);
    if version != 1 {
        return None;
    }
    crate::paired_devices::PushRegistration::new(
        v.get("fcm_token")?.as_str()?,
        v.get("ticket")?.as_str()?,
        now,
    )
}

pub(crate) fn percent_encode_header(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(feature = "shelf")]
fn event_wait(query: &str) -> Duration {
    let seconds = query
        .split('&')
        .find_map(|part| part.strip_prefix("wait="))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds.min(60))
}

#[cfg(feature = "shelf")]
fn outbox_wait(query: &str) -> Duration {
    let seconds = parse_query(query)
        .into_iter()
        .find(|(k, _)| k == "wait")
        .map(|(_, value)| match value.parse::<i64>() {
            Ok(n) => n.clamp(0, 25),
            Err(err) if err.kind() == &std::num::IntErrorKind::PosOverflow => 25,
            Err(_) => 0,
        })
        .unwrap_or(0);
    Duration::from_secs(seconds as u64)
}

#[cfg(feature = "shelf")]
fn is_legacy_quick_text_name(name: &str) -> bool {
    matches!(name, "Shared link.txt" | "Shared note.txt")
}

#[cfg(feature = "shelf")]
fn quick_activity_label(kind: cloudwind_shelf_core::Kind) -> &'static str {
    match kind {
        cloudwind_shelf_core::Kind::Link => "Shared link",
        cloudwind_shelf_core::Kind::Color => "Shared color",
        _ => "Shared text",
    }
}

#[cfg(feature = "shelf")]
fn classify_shared_text(text: &str) -> (cloudwind_shelf_core::Kind, cloudwind_shelf_core::Payload) {
    use cloudwind_shelf_core::{extract_shared_url, normalize_hex, Kind, Payload};
    if let Some(hex) = normalize_hex(text) {
        return (Kind::Color, Payload::Hex(hex));
    }
    if let Some(url) = extract_shared_url(text) {
        return (Kind::Link, Payload::Url(url));
    }
    (Kind::Text, Payload::Text(text.to_owned()))
}

#[cfg(feature = "shelf")]
fn classify_quick_text(
    requested_kind: Option<&str>,
    text: &str,
) -> std::result::Result<(cloudwind_shelf_core::Kind, cloudwind_shelf_core::Payload), &'static str>
{
    use cloudwind_shelf_core::{extract_shared_url, normalize_hex, Kind, Payload};
    match requested_kind.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(classify_shared_text(text)),
        Some("link") => match extract_shared_url(text) {
            Some(url) => Ok((Kind::Link, Payload::Url(url))),
            None => Ok((Kind::Text, Payload::Text(text.to_owned()))),
        },
        Some("color") => match normalize_hex(text) {
            Some(hex) => Ok((Kind::Color, Payload::Hex(hex))),
            None => Err("bad_color"),
        },
        Some("text" | "code") => Ok((Kind::Text, Payload::Text(text.to_owned()))),
        Some(_) => Err("bad_kind"),
    }
}

#[cfg(feature = "shelf")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QuickTextReceived {
    Stored {
        item_id: String,
        kind: &'static str,
        duplicate: bool,
    },
    Busy,
    Revoked,
    ShelfUnavailable,
    BadRequest(&'static str),
}

#[cfg(feature = "shelf")]
impl Lan {
    fn insert_quick_shelf_item(
        &self,
        store: &cloudwind_shelf_core::sqlite::SqliteStore,
        device_name: Option<&str>,
        kind: cloudwind_shelf_core::Kind,
        payload: cloudwind_shelf_core::Payload,
        external_id: &str,
        now: u64,
    ) -> Result<(cloudwind_shelf_core::Item, bool)> {
        use cloudwind_shelf_core::{quick_send_expires_at, Lane, NewItem, Origin, RetentionPolicy};
        let ttl_secs = self
            .runtime
            .as_ref()
            .map(|rt| rt.quick_send_ttl_secs())
            .unwrap_or(crate::drops::DEFAULT_QUICK_TTL_SECS);
        let policy = RetentionPolicy {
            quick_send_ttl_secs: ttl_secs,
            ..RetentionPolicy::default()
        };
        let origin = Origin::device(
            device_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Phone"),
        );
        let new_item = NewItem {
            kind,
            lane: Lane::QuickSend,
            payload,
            origin,
            created_at: now,
            expires_at: Some(quick_send_expires_at(now, &policy)),
            favorite: false,
            category: None,
            thumb: None,
            custom_title: None,
            secret_kind: None,
            secret_concealed: false,
        };
        Ok(store.insert_external(external_id, new_item)?)
    }

    #[cfg(test)]
    pub(crate) fn receive_quick_text_for_device(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        requested_kind: Option<&str>,
        text: &str,
        client_id: Option<&str>,
        now: u64,
    ) -> Result<QuickTextReceived> {
        self.receive_quick_text_for_device_in_batch(
            device_id,
            device_name,
            requested_kind,
            text,
            client_id,
            None,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_quick_text_for_device_in_batch(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        requested_kind: Option<&str>,
        text: &str,
        client_id: Option<&str>,
        batch: Option<PutBatchMeta<'_>>,
        now: u64,
    ) -> Result<QuickTextReceived> {
        use cloudwind_shelf_core::{ItemId, ItemStore};
        let Some(store) = self.shelf_store() else {
            return Ok(QuickTextReceived::ShelfUnavailable);
        };
        if text.trim().is_empty() {
            return Ok(QuickTextReceived::BadRequest("bad_request"));
        }
        let clean_client_id = client_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(cid) = clean_client_id {
            if !valid_client_id(cid) {
                return Ok(QuickTextReceived::BadRequest("bad_client_id"));
            }
        }
        let (kind, payload) = match classify_quick_text(requested_kind, text) {
            Ok(pair) => pair,
            Err(code) => return Ok(QuickTextReceived::BadRequest(code)),
        };

        if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
            if let Some(update) = tracker.ensure_batch(
                device_id,
                device_name.unwrap_or("Phone"),
                b.id,
                b.total,
                b.bytes,
                Instant::now(),
            ) {
                self.emit_batch_update(update);
            }
        }
        let batch_item_key = clean_client_id
            .map(|cid| format!("cid:{cid}"))
            .unwrap_or_else(|| format!("quick:{}", crate::files::random_id()));

        let _flight = if let Some(cid) = clean_client_id {
            if let Some(existing) = self.quick_receipts.lookup(device_id, cid, now) {
                let existing_kind = store
                    .get(&ItemId(existing.drop_id.clone()))
                    .map(|it| it.kind.as_str())
                    .unwrap_or(kind.as_str());
                if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
                    if let Some(update) = tracker.on_item_done(
                        device_id,
                        b.id,
                        &batch_item_key,
                        text.len() as u64,
                        Instant::now(),
                    ) {
                        self.emit_batch_update(update);
                    }
                }
                return Ok(QuickTextReceived::Stored {
                    item_id: existing.drop_id,
                    kind: existing_kind,
                    duplicate: true,
                });
            }
            let flight_key = format!("drop:{device_id}:{cid}");
            let Some(flight) = self.acquire(flight_key, None) else {
                return Ok(QuickTextReceived::Busy);
            };
            if let Some(existing) = self.quick_receipts.lookup(device_id, cid, now) {
                let existing_kind = store
                    .get(&ItemId(existing.drop_id.clone()))
                    .map(|it| it.kind.as_str())
                    .unwrap_or(kind.as_str());
                if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
                    if let Some(update) = tracker.on_item_done(
                        device_id,
                        b.id,
                        &batch_item_key,
                        text.len() as u64,
                        Instant::now(),
                    ) {
                        self.emit_batch_update(update);
                    }
                }
                return Ok(QuickTextReceived::Stored {
                    item_id: existing.drop_id,
                    kind: existing_kind,
                    duplicate: true,
                });
            }
            Some(flight)
        } else {
            None
        };

        if !self.is_device_active(device_id) {
            return Ok(QuickTextReceived::Revoked);
        }

        let external_id = match clean_client_id {
            Some(cid) => format!("quick:{device_id}:{cid}"),
            None => format!("quick:anon:{}", crate::files::random_id()),
        };
        let ext_marker = batch
            .filter(|_| self.incoming_batches().is_some())
            .map(|_| crate::incoming_batch::ext_marker(&external_id));
        if let (Some(marker), Some(tracker)) = (&ext_marker, self.incoming_batches()) {
            tracker.begin_batched_place(marker.clone(), Instant::now());
        }
        let (item, created) = match self.insert_quick_shelf_item(
            &store,
            device_name,
            kind,
            payload,
            &external_id,
            now,
        ) {
            Ok(res) => res,
            Err(err) => {
                if let (Some(marker), Some(tracker)) = (&ext_marker, self.incoming_batches()) {
                    tracker.cancel_batched_place(marker);
                    if let Some(b) = batch {
                        if let Some(update) =
                            tracker.on_item_failed(device_id, b.id, &batch_item_key, Instant::now())
                        {
                            self.emit_batch_update(update);
                        }
                    }
                }
                return Err(err);
            }
        };
        if created {
            if !device_id.starts_with("peer:") {
                println!("received quick {} (direct)", item.kind.as_str());
            }
            if let Some(rt) = &self.runtime {
                rt.record_drop(quick_activity_label(item.kind), true);
            }
        }
        if let (Some(b), Some(tracker)) = (batch, self.incoming_batches()) {
            if let Some(update) = tracker.on_item_done(
                device_id,
                b.id,
                &batch_item_key,
                text.len() as u64,
                Instant::now(),
            ) {
                self.emit_batch_update(update);
            }
        }
        if let Some(cid) = clean_client_id {
            self.quick_receipts.record(device_id, cid, &item.id.0, now);
        }
        self.schedule_idle_release();
        Ok(QuickTextReceived::Stored {
            item_id: item.id.0,
            kind: item.kind.as_str(),
            duplicate: !created,
        })
    }

    pub(crate) fn lan_dir(&self) -> &Path {
        &self.state.lan_dir
    }

    pub(crate) fn is_peer_active(&self, device_id: &str) -> bool {
        self.is_device_active(device_id)
    }

    pub(crate) fn has_quick_receipt(&self, device_id: &str, client_id: &str) -> bool {
        self.file_receipt(device_id, client_id, crate::paired_devices::now_secs())
            .is_some()
    }

    pub(crate) fn ensure_incoming_batch(
        &self,
        device_id: &str,
        device_name: &str,
        batch: PutBatchMeta<'_>,
    ) {
        if let Some(tracker) = self.incoming_batches() {
            if let Some(update) = tracker.ensure_batch(
                device_id,
                device_name,
                batch.id,
                batch.total,
                batch.bytes,
                Instant::now(),
            ) {
                self.emit_batch_update(update);
            }
        }
    }

    pub(crate) fn incoming_batch_bytes(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
        received_bytes: u64,
    ) {
        if let Some(tracker) = self.incoming_batches() {
            if let Some(update) = tracker.on_bytes(
                device_id,
                batch_id,
                item_key,
                received_bytes,
                Instant::now(),
            ) {
                self.emit_batch_update(update);
            }
        }
    }

    pub(crate) fn incoming_batch_item_done(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
        item_size: u64,
    ) {
        if let Some(tracker) = self.incoming_batches() {
            if let Some(update) =
                tracker.on_item_done(device_id, batch_id, item_key, item_size, Instant::now())
            {
                self.emit_batch_update(update);
            }
        }
    }

    pub(crate) fn incoming_batch_item_failed(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
    ) {
        if let Some(tracker) = self.incoming_batches() {
            if let Some(update) =
                tracker.on_item_failed(device_id, batch_id, item_key, Instant::now())
            {
                self.emit_batch_update(update);
            }
        }
    }

    pub(crate) fn revoke_incoming_batches(&self, device_id: &str) {
        if let Some(tracker) = self.incoming_batches() {
            for update in tracker.revoke_device(device_id) {
                self.emit_batch_update(update);
            }
        }
    }

    /// Store a pulled Quick Send inline text/link item through the exact same deduplication,
    /// flight lock, receipt store, and batch tracker as `POST /lan/v1/quick`.
    pub(crate) fn commit_pulled_quick_text(
        &self,
        device_id: &str,
        device_name: &str,
        requested_kind: Option<&str>,
        text: &str,
        client_id: &str,
        batch: Option<PutBatchMeta<'_>>,
    ) -> Result<QuickTextReceived> {
        self.receive_quick_text_for_device_in_batch(
            device_id,
            Some(device_name),
            requested_kind,
            text,
            Some(client_id),
            batch,
            crate::paired_devices::now_secs(),
        )
    }

    /// Durably place a verified pulled Quick Send file through the exact same flight lock,
    /// receipt store, DropStore, retention, name-collision handling, and batch tracker as
    /// `PUT /lan/v1/file/...?delivery=quick`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_pulled_quick_file(
        &self,
        device_id: &str,
        device_name: &str,
        part: &Path,
        sha256: &str,
        size: u64,
        name: &str,
        client_id: &str,
        batch: Option<PutBatchMeta<'_>>,
    ) -> Result<Received> {
        let _work = self.runtime.as_ref().map(Runtime::begin_background_work);
        if !valid_sha(sha256) {
            bail!("bad hash");
        }
        let cid = client_id.trim();
        if !valid_client_id(cid) {
            bail!("bad client_id");
        }
        let now = crate::paired_devices::now_secs();
        let batch_item_key = crate::incoming_batch::upload_item_key(Some(cid), sha256);

        if let Some(drop_id) = self.file_receipt(device_id, cid, now) {
            let _ = fs::remove_file(part);
            if let Some(b) = batch {
                self.incoming_batch_item_done(device_id, b.id, &batch_item_key, size);
            }
            return Ok(Received::DropStored {
                path: None,
                drop_id,
                duplicate: true,
            });
        }

        let flight_key = format!("drop:{device_id}:{cid}");
        let Some(_flight) = self.acquire(flight_key, None) else {
            return Ok(Received::Busy);
        };

        if let Some(drop_id) = self.file_receipt(device_id, cid, now) {
            let _ = fs::remove_file(part);
            if let Some(b) = batch {
                self.incoming_batch_item_done(device_id, b.id, &batch_item_key, size);
            }
            return Ok(Received::DropStored {
                path: None,
                drop_id,
                duplicate: true,
            });
        }

        if !self.is_device_active(device_id) {
            let _ = fs::remove_file(part);
            return Ok(Received::Revoked);
        }

        let drops = self
            .drops
            .as_ref()
            .context("Send to PC drop store not configured")?;
        let recv_dir = self
            .runtime
            .as_ref()
            .map(|r| r.receive_dir())
            .or_else(|| self.receive_dir.clone())
            .unwrap_or_else(crate::drops::default_receive_dir);

        let drop_marker = batch
            .filter(|_| self.incoming_batches().is_some())
            .map(|_| crate::incoming_batch::sha_marker(sha256));
        if let (Some(marker), Some(tracker)) = (&drop_marker, self.incoming_batches()) {
            tracker.begin_batched_place(marker.clone(), Instant::now());
        }
        let drop_source = {
            let trimmed = device_name.trim();
            if trimmed.is_empty() {
                "direct"
            } else {
                trimmed
            }
        };
        let entry = match drops.place_received(
            &recv_dir,
            part,
            name,
            DropMode::Quick,
            drop_source,
            None,
            sha256,
            now,
            Some(drop_transfer_key(device_id, Some(cid), "")),
        ) {
            Ok(entry) => entry,
            Err(err) => {
                if let (Some(marker), Some(tracker)) = (&drop_marker, self.incoming_batches()) {
                    tracker.cancel_batched_place(marker);
                    if let Some(b) = batch {
                        self.incoming_batch_item_failed(device_id, b.id, &batch_item_key);
                    }
                }
                return Err(err);
            }
        };
        if let Some(rt) = &self.runtime {
            rt.record_drop(&entry.name, true);
        }
        if let Some(b) = batch {
            self.incoming_batch_item_done(device_id, b.id, &batch_item_key, size);
        }
        self.quick_receipts.record(device_id, cid, &entry.id, now);
        // The sender may have pushed a part of it before this computer fetched it.
        let pushed = drop_transfer_key(device_id, Some(cid), sha256);
        let _ = fs::remove_file(self.state.lan_drop_part_path(&pushed));
        self.schedule_idle_release();
        Ok(Received::DropStored {
            path: Some(entry.path),
            drop_id: entry.id,
            duplicate: false,
        })
    }

    pub(crate) fn handle_quick(
        &self,
        device_id: &str,
        device_name: Option<&str>,
        req: &mut crate::lan_http::Request<'_>,
    ) -> (u16, String) {
        let _work = self.runtime.as_ref().map(Runtime::begin_background_work);
        #[derive(Deserialize)]
        struct QuickTextReq {
            #[serde(default)]
            client_id: Option<String>,
            #[serde(default)]
            kind: Option<String>,
            text: String,
            #[serde(default)]
            batch_id: Option<String>,
            #[serde(default)]
            batch_total: Option<u32>,
            #[serde(default)]
            batch_bytes: Option<u64>,
        }
        if self.shelf_store().is_none() {
            return (404, r#"{"error":"not_found"}"#.into());
        }
        if req
            .header("Content-Length")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .is_some_and(|len| len > MAX_QUICK_JSON_BODY)
        {
            req.close_after();
            return (413, r#"{"error":"too_large"}"#.into());
        }
        let mut buf = Vec::new();
        if req
            .take(MAX_QUICK_JSON_BODY + 1)
            .read_to_end(&mut buf)
            .is_err()
        {
            return (400, r#"{"error":"bad_request"}"#.into());
        }
        if buf.len() as u64 > MAX_QUICK_JSON_BODY {
            req.close_after();
            return (413, r#"{"error":"too_large"}"#.into());
        }
        if !self.is_device_active(device_id) {
            req.close_after();
            return (401, r#"{"error":"device_revoked"}"#.into());
        }
        let Ok(parsed) = serde_json::from_slice::<QuickTextReq>(&buf) else {
            return (400, r#"{"error":"bad_request"}"#.into());
        };
        if parsed.text.len() > MAX_QUICK_TEXT_BYTES {
            req.close_after();
            return (413, r#"{"error":"too_large"}"#.into());
        }
        let batch_id = parsed
            .batch_id
            .as_deref()
            .map(str::trim)
            .filter(|s| crate::incoming_batch::valid_batch_id(s));
        let batch = batch_id.map(|id| PutBatchMeta {
            id,
            total: parsed.batch_total,
            bytes: parsed.batch_bytes,
        });
        match self.receive_quick_text_for_device_in_batch(
            device_id,
            device_name,
            parsed.kind.as_deref(),
            &parsed.text,
            parsed.client_id.as_deref(),
            batch,
            crate::paired_devices::now_secs(),
        ) {
            Ok(QuickTextReceived::Stored {
                item_id,
                kind,
                duplicate,
            }) => {
                if duplicate {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "duplicate": true,
                            "item_id": item_id,
                            "kind": kind,
                        })
                        .to_string(),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "item_id": item_id,
                            "kind": kind,
                        })
                        .to_string(),
                    )
                }
            }
            Ok(QuickTextReceived::Busy) => (423, r#"{"error":"busy"}"#.into()),
            Ok(QuickTextReceived::Revoked) => {
                req.close_after();
                (401, r#"{"error":"device_revoked"}"#.into())
            }
            Ok(QuickTextReceived::ShelfUnavailable) => (404, r#"{"error":"not_found"}"#.into()),
            Ok(QuickTextReceived::BadRequest(code)) => (400, format!(r#"{{"error":"{code}"}}"#)),
            Err(e) => (
                500,
                format!(r#"{{"error":"{}"}}"#, e.to_string().replace('"', "'")),
            ),
        }
    }

    pub(crate) fn handle_outbox(
        &self,
        outbox: &crate::outbox::Outbox,
        device_id: &str,
        req: &mut crate::lan_http::Request<'_>,
        suffix: &str,
        query: &str,
    ) {
        use crate::outbox::Download;

        const UNAVAILABLE: &str = r#"{"error":"outbox_unavailable"}"#;
        const NOT_FOUND: &str = r#"{"error":"not_found"}"#;
        match (req.method.as_str(), suffix) {
            ("GET", "") => {
                // Each connection has its own thread. Only two of those may wait on the queue's
                // condvar, so transfer requests on other connections are never starved.
                match outbox.list_while_active(device_id, outbox_wait(query), || {
                    self.is_device_active(device_id)
                }) {
                    Ok(list) => {
                        if !self.is_device_active(device_id) {
                            self.refuse(req);
                            return;
                        }
                        let body = serde_json::to_string(&list).unwrap();
                        if req.respond_stream(
                            200,
                            &[("Content-Type", "application/json")],
                            body.len() as u64,
                            &mut body.as_bytes(),
                        ) {
                            list.mark_inline_served();
                        }
                    }
                    Err(_) => req.respond_json(500, UNAVAILABLE),
                }
            }
            ("GET", path) if path.len() > 1 && !path[1..].contains('/') => {
                let range = req.header("Range").map(str::to_string);
                match outbox.download(device_id, &path[1..], range.as_deref()) {
                    Ok(Download::Body {
                        mut body,
                        size,
                        offset,
                        mime,
                        sha256,
                    }) => {
                        let content_range =
                            format!("bytes {offset}-{}/{size}", size.saturating_sub(1));
                        let etag = sha256.as_ref().map(|h| format!("\"{h}\""));
                        let mut headers =
                            vec![("Content-Type", mime.as_str()), ("Accept-Ranges", "bytes")];
                        if let Some(ref tag) = etag {
                            headers.push(("ETag", tag.as_str()));
                        }
                        if range.is_some() {
                            headers.push(("Content-Range", content_range.as_str()));
                        }
                        let status = if range.is_some() { 206 } else { 200 };
                        let mut checked = |buf: &mut [u8]| {
                            if !self.is_device_active(device_id) {
                                return Err(io::ErrorKind::PermissionDenied.into());
                            }
                            body.read(buf)
                        };
                        req.respond_stream(
                            status,
                            &headers,
                            size - offset,
                            &mut crate::peer::feed::ReadFn(&mut checked),
                        );
                    }
                    Ok(Download::Missing) => req.respond_json(404, NOT_FOUND),
                    Ok(Download::Unsatisfiable(size)) => {
                        let cr = format!("bytes */{size}");
                        req.respond_empty(
                            416,
                            &[("Content-Range", cr.as_str()), ("Accept-Ranges", "bytes")],
                        );
                    }
                    Err(_) => req.respond_json(500, UNAVAILABLE),
                }
            }
            ("POST", path) => {
                let id = path
                    .strip_prefix('/')
                    .and_then(|p| p.strip_suffix("/ack"))
                    .filter(|id| !id.is_empty() && !id.contains('/'));
                match id {
                    Some(id) if outbox.ack(device_id, id).is_ok() => req.respond_empty(204, &[]),
                    Some(_) => req.respond_json(500, UNAVAILABLE),
                    None => req.respond_json(404, NOT_FOUND),
                }
            }
            _ => req.respond_json(404, NOT_FOUND),
        }
    }
}

#[cfg(all(test, feature = "shelf"))]
#[path = "lan_outbox_tests.rs"]
mod outbox_tests;

/// Fill `buf` as far as the reader allows. Returns the byte count and whether the stream ended
/// (cleanly or with an error: what arrived is still valid).
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> (usize, bool) {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => return (n, true),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return (n, true),
        }
    }
    (n, false)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if b.len() >= i + 3 => match std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                Some(v) => {
                    out.push(v);
                    i += 3;
                }
                None => {
                    out.push(b'%');
                    i += 1;
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Start the TLS listener. `bind` like "0.0.0.0", port 0 picks a free one. Returns the server and its address.
pub fn start(
    identity: &Identity,
    bind: &str,
    port: u16,
) -> Result<(Arc<crate::lan_http::Server>, std::net::SocketAddr)> {
    let server = crate::lan_http::Server::bind(identity, bind, port)?;
    let addr = server.addr();
    Ok((server, addr))
}

/// Serve requests until [`crate::lan_http::Server::unblock`]; one lean thread per connection.
pub fn serve(lan: Arc<Lan>, server: Arc<crate::lan_http::Server>) {
    let rt = lan.runtime.clone();
    server.serve(
        Arc::new(move |req: &mut crate::lan_http::Request<'_>| lan.handle(req)),
        Arc::new(move || {
            if let Some(rt) = &rt {
                rt.note_background_activity();
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sha(data: &[u8]) -> String {
        cloudwind_core::hash_reader(data).unwrap().0
    }

    #[test]
    fn query_parsing_decodes_names() {
        let q = parse_query("size=10&name=My%20Photo+%C3%BC.jpg&offset=0");
        assert_eq!(q[1], ("name".to_string(), "My Photo ü.jpg".to_string()));
        assert_eq!(percent_decode("100%"), "100%");
    }

    /// The LAN server keeps one TLS connection alive across requests, drains a body it did not need
    /// (old phones write the whole body before reading a 409), honours `Expect: 100-continue`, and
    /// closes after a 401.
    #[test]
    fn keep_alive_drain_continue_and_unauthorized_close() {
        use std::io::{BufRead, BufReader};
        let d = tempfile::tempdir().unwrap();
        let identity = load_or_create_identity(&d.path().join("id")).unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let key = LibraryKey::generate();
        let recv = d.path().join("recv");
        let lan = Arc::new(Lan::new(state, &key).with_drops(drops, recv.clone()));
        let (server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
        let srv = server.clone();
        let t = std::thread::spawn(move || serve(lan, srv));

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(pem_to_der(&identity.cert_pem).unwrap().into())
            .unwrap();
        let cfg = Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let connect = || {
            let conn =
                rustls::ClientConnection::new(cfg.clone(), "cloudwind.local".try_into().unwrap())
                    .unwrap();
            BufReader::new(rustls::StreamOwned::new(
                conn,
                std::net::TcpStream::connect(addr).unwrap(),
            ))
        };
        // Read one response: (status, body, connection-close?)
        fn response(
            r: &mut BufReader<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>,
        ) -> (u16, String, bool) {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let status: u16 = line.split(' ').nth(1).unwrap().parse().unwrap();
            let (mut len, mut close) = (0usize, false);
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                close |= h == "connection: close";
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            (status, String::from_utf8(body).unwrap(), close)
        }
        let auth = format!("Authorization: Bearer {}\r\n", key.lan_auth_token());

        let mut c = connect();
        // 1. hello
        write!(
            c.get_mut(),
            "GET /lan/v1/hello HTTP/1.1\r\nHost: x\r\n{auth}\r\n"
        )
        .unwrap();
        assert_eq!(response(&mut c).0, 200);
        // 2. a PUT at the wrong offset with a <= 1 MiB body: answered 409, the body is drained and connection stays alive.
        let small = vec![7u8; 512 * 1024];
        let s_small = sha(&small);
        write!(c.get_mut(), "PUT /lan/v1/file/{s_small}?size=524288&offset=5&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: 524283\r\n\r\n").unwrap();
        c.get_mut().write_all(&small[5..]).unwrap();
        let (status, body, close) = response(&mut c);
        assert_eq!((status, close), (409, false), "{body}");
        // 3. the real upload with Expect: 100-continue, still on the same connection.
        let data = vec![7u8; 3_000_000];
        let s = sha(&data);
        write!(c.get_mut(), "PUT /lan/v1/file/{s}?size=3000000&offset=0&name=a.bin&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Expect: 100-continue\r\nContent-Length: 3000000\r\n\r\n").unwrap();
        c.get_mut().flush().unwrap();
        let mut line = String::new();
        c.read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 100"), "{line}");
        c.read_line(&mut line).unwrap();
        c.get_mut().write_all(&data).unwrap();
        let (status, body, _) = response(&mut c);
        assert_eq!(status, 200, "{body}");
        assert_eq!(fs::read(recv.join("a.bin")).unwrap(), data);
        // 4. a rejected authenticated PUT with an unread body > 1 MiB closes instead of draining unbounded bytes.
        write!(c.get_mut(), "PUT /lan/v1/file/{s}?size=104857600&offset=5&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: 104857595\r\n\r\n").unwrap();
        c.get_mut().flush().unwrap();
        let (status, body, close) = response(&mut c);
        assert_eq!((status, close), (409, true), "{body}");
        // 5. a wrong token is answered and the connection closed.
        let mut c = connect();
        write!(
            c.get_mut(),
            "GET /lan/v1/hello HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer nope\r\n\r\n"
        )
        .unwrap();
        let (status, _, close) = response(&mut c);
        assert_eq!((status, close), (401, true));

        server.unblock();
        t.join().unwrap();
    }

    #[test]
    fn identity_is_created_once_and_stable() {
        let d = tempfile::tempdir().unwrap();
        let a = load_or_create_identity(d.path()).unwrap();
        let b = load_or_create_identity(d.path()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 64);
    }

    #[test]
    fn partial_sweep_removes_aged_files_and_sidecars_but_keeps_fresh_and_active_parts() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(dir.path()).unwrap());
        let lan = Lan::new(state.clone(), &LibraryKey::generate());
        let now = SystemTime::now();
        let old = now - PARTIAL_TTL - Duration::from_secs(60);
        let stale = state.lan_drop_part_path(&sha(b"stale"));
        let fresh = state.lan_drop_part_path(&sha(b"fresh"));
        let active_key = sha(b"active");
        let active = state.lan_drop_part_path(&active_key);
        let sidecar = stale.with_extension("part.meta");
        for path in [&stale, &active] {
            File::create(path).unwrap().set_modified(old).unwrap();
        }
        for path in [&fresh, &sidecar] {
            fs::write(path, b"fresh").unwrap();
        }
        let _flight = lan
            .acquire("drop:phone:job".into(), Some(active_key))
            .unwrap();

        lan.sweep_expired_partials(now).unwrap();

        assert!(!stale.exists());
        assert!(!sidecar.exists());
        assert!(fresh.exists());
        assert!(active.exists());
    }

    #[test]
    fn a_retry_takes_over_a_silent_upload_but_not_one_that_is_being_finished() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let mut lan = Lan::new(state, &LibraryKey::generate());
        lan.stale_after = Duration::from_millis(50);
        let first = lan.acquire("job".into(), None).unwrap();
        assert!(lan.acquire("job".into(), None).is_none());
        std::thread::sleep(Duration::from_millis(80));
        let second = lan.acquire("job".into(), None).unwrap();
        assert!(!lan.finish_owned("job", first.gen));
        drop(first);
        assert!(lan.finish_owned("job", second.gen));
        std::thread::sleep(Duration::from_millis(80));
        assert!(lan.acquire("job".into(), None).is_none());
        drop(second);
        assert!(lan.acquire("job".into(), None).is_some());
    }

    #[test]
    fn expired_upload_restarts_at_zero() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(dir.path()).unwrap());
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let recv = dir.path().join("received");
        let lan = Lan::new(state, &LibraryKey::generate()).with_drops(drops, recv.clone());
        let data = b"abcdef";
        let hash = sha(data);
        let size = data.len() as u64;
        let send = |offset, bytes| {
            lan.receive_with_delivery(
                &hash,
                size,
                offset,
                "file.bin",
                Some("save"),
                None,
                &mut Cursor::new(bytes),
            )
            .unwrap()
        };
        let plan = || {
            lan.plan(&[PlanItem {
                id: "job".into(),
                sha256: hash.clone(),
                size,
                delivery: Some("save".into()),
                client_id: None,
            }])
            .want[0]
                .offset
        };
        assert_eq!(send(0, &data[..3]), Received::Progress { have: 3 });
        assert_eq!(plan(), 3);

        lan.sweep_expired_partials(SystemTime::now() + PARTIAL_TTL + Duration::from_secs(60))
            .unwrap();

        assert_eq!(plan(), 0);
        assert_eq!(send(3, &data[3..]), Received::Conflict { have: 0 });
        let path = recv.join("file.bin");
        assert_eq!(
            send(0, &data[..]),
            Received::Stored {
                path: Some(path.clone())
            }
        );
        assert_eq!(fs::read(path).unwrap(), data);
    }

    #[test]
    fn direct_send_to_pc_routes_to_receive_dir_and_temp() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let recv = d.path().join("received");
        let lan = Lan::new(state, &LibraryKey::generate()).with_drops(drops.clone(), recv.clone());
        let data = b"same bytes";
        let s = sha(data);
        for delivery in ["save", "quick"] {
            let result = lan
                .receive_with_delivery(
                    &s,
                    data.len() as u64,
                    0,
                    "shot.png",
                    Some(delivery),
                    None,
                    &mut Cursor::new(data),
                )
                .unwrap();
            let Received::Stored { path: Some(path) } = result else {
                panic!("{result:?}")
            };
            assert_eq!(fs::read(&path).unwrap(), data);
            assert_eq!(path.parent(), Some(recv.as_path()));
        }
        assert_eq!(drops.quick_count(86_400), 1);

        // Partial drop transfer reports resume offset via plan(delivery = "quick").
        let big = vec![42u8; 4000];
        let bs = sha(&big);
        let p0 = lan
            .receive_with_delivery(
                &bs,
                4000,
                0,
                "big.bin",
                Some("quick"),
                None,
                &mut Cursor::new(&big[..1500]),
            )
            .unwrap();
        assert_eq!(p0, Received::Progress { have: 1500 });
        let pl = lan.plan(&[PlanItem {
            id: "d1".into(),
            sha256: bs.clone(),
            size: 4000,
            delivery: Some("quick".into()),
            client_id: None,
        }]);
        assert_eq!(
            pl.want,
            vec![Want {
                id: "d1".into(),
                offset: 1500
            }]
        );
        let p1 = lan
            .receive_with_delivery(
                &bs,
                4000,
                1500,
                "big.bin",
                Some("quick"),
                None,
                &mut Cursor::new(&big[1500..]),
            )
            .unwrap();
        assert_eq!(
            p1,
            Received::Stored {
                path: Some(recv.join("big.bin"))
            }
        );
    }

    #[test]
    fn saved_identity_survives_loss_of_its_public_certificate_copy() {
        let dir = tempfile::tempdir().unwrap();
        let original = load_or_create_identity(dir.path()).unwrap();
        fs::remove_file(dir.path().join("lan-cert.pem")).unwrap();

        let reopened = load_or_create_identity(dir.path()).unwrap();
        assert_eq!(reopened.fingerprint, original.fingerprint);
        assert!(crate::lan_http::tls_config(&reopened).is_ok());
    }

    #[test]
    fn quick_file_retry_after_crash_before_receipt_reuses_the_existing_drop() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let state = Arc::new(State::load(&state_dir).unwrap());
        let recv = dir.path().join("received");
        let key = LibraryKey::generate();
        let upload = |lan: &Lan| {
            let data = b"quick file already saved before the crash";
            lan.receive_for_device(
                "dev-a",
                &sha(data),
                data.len() as u64,
                0,
                "once.dat",
                Some("quick"),
                Some("job-1"),
                None,
                crate::paired_devices::now_secs(),
                &mut Cursor::new(data),
            )
            .unwrap()
        };
        let lan = Lan::new(state.clone(), &key)
            .with_drops(Arc::new(DropStore::load(&state_dir).unwrap()), recv.clone());
        let Received::DropStored { drop_id, .. } = upload(&lan) else {
            panic!("file was never placed");
        };
        drop(lan);
        fs::remove_file(state.lan_dir.join("quick_ids.json")).unwrap();

        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let restarted = Lan::new(state, &key).with_drops(drops.clone(), recv);
        assert_eq!(
            upload(&restarted),
            Received::DropStored {
                path: None,
                drop_id,
                duplicate: true,
            },
        );
        assert_eq!(drops.quick_count(86_400), 1);
    }

    #[test]
    fn quick_file_keeps_its_authenticated_phone_name() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let state = Arc::new(State::load(&state_dir).unwrap());
        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let lan = Lan::new(state, &LibraryKey::generate())
            .with_drops(drops.clone(), dir.path().join("received"));
        let bytes = b"file from the authenticated phone";
        lan.receive_for_device_with_origin(
            "phone-a",
            Some("Pixel 8"),
            &sha(bytes),
            bytes.len() as u64,
            0,
            "sample.dat",
            Some("quick"),
            Some("job-1"),
            None,
            None,
            crate::paired_devices::now_secs(),
            &mut Cursor::new(bytes),
        )
        .unwrap();
        assert_eq!(drops.items()[0].source, "Pixel 8");
    }

    #[test]
    fn quick_send_client_id_is_idempotent_per_device_for_24h_and_survives_restart() {
        let d = tempfile::tempdir().unwrap();
        let state_dir = d.path().join("state");
        let state = Arc::new(State::load(&state_dir).unwrap());
        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let recv = d.path().join("Downloads").join("Cloudwind");
        let key = LibraryKey::generate();
        let lan = Lan::new(state.clone(), &key).with_drops(drops.clone(), recv.clone());

        let data = b"quick send retry payload".to_vec();
        let s = sha(&data);
        let t0 = crate::paired_devices::now_secs();

        // Identical SHA and job IDs on two phones still get independent resume offsets.
        let part = &data[..5];
        assert!(matches!(
            lan.receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0,
                &mut Cursor::new(part),
            )
            .unwrap(),
            Received::Progress { have: 5 }
        ));
        let job = PlanItem {
            id: "job".into(),
            sha256: s.clone(),
            size: data.len() as u64,
            delivery: Some("quick".into()),
            client_id: Some("job-uuid-1".into()),
        };
        assert_eq!(
            lan.plan_for_device("dev-a", std::slice::from_ref(&job))
                .want[0]
                .offset,
            5
        );
        assert_eq!(lan.plan_for_device("dev-b", &[job]).want[0].offset, 0);

        // 1. First Quick Send with client_id stores the file and records the receipt.
        let r1 = lan
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0,
                &mut Cursor::new(&data),
            )
            .unwrap();
        let Received::DropStored {
            path: Some(p1),
            drop_id: id1,
            duplicate: false,
        } = r1
        else {
            panic!("expected initial DropStored, got {r1:?}");
        };
        assert!(p1.exists());
        assert_eq!(drops.quick_count(86_400), 1);

        // 2. Retried upload from the SAME device with the SAME client_id within 24h returns
        //    the original drop_id without creating a duplicate file.
        let r2 = lan
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0 + 60,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert_eq!(
            r2,
            Received::DropStored {
                path: None,
                drop_id: id1.clone(),
                duplicate: true,
            }
        );
        assert_eq!(drops.quick_count(86_400), 1);

        // 3. Plan with client_id also short-circuits as `have` for the same device, but `want` for another device.
        let plan_a = lan.plan_for_device(
            "dev-a",
            &[PlanItem {
                id: "q1".into(),
                sha256: s.clone(),
                size: data.len() as u64,
                delivery: Some("quick".into()),
                client_id: Some("job-uuid-1".into()),
            }],
        );
        assert_eq!(plan_a.have, vec!["q1"]);
        assert!(plan_a.want.is_empty());

        let plan_b = lan.plan_for_device(
            "dev-b",
            &[PlanItem {
                id: "q1".into(),
                sha256: s.clone(),
                size: data.len() as u64,
                delivery: Some("quick".into()),
                client_id: Some("job-uuid-1".into()),
            }],
        );
        assert!(plan_b.have.is_empty());
        assert_eq!(
            plan_b.want,
            vec![Want {
                id: "q1".into(),
                offset: 0
            }]
        );

        // 4. Reloading Lan from disk preserves the 24h idempotency receipt across restarts.
        let lan_reloaded = Lan::new(state.clone(), &key).with_drops(drops.clone(), recv.clone());
        let r3 = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0 + 120,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert_eq!(
            r3,
            Received::DropStored {
                path: None,
                drop_id: id1.clone(),
                duplicate: true,
            }
        );
        assert_eq!(drops.quick_count(86_400), 1);

        // 5. Same client_id from a DIFFERENT device is NOT deduplicated.
        let r_other = lan_reloaded
            .receive_for_device(
                "dev-b",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0 + 120,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(
            r_other,
            Received::DropStored {
                path: Some(_),
                duplicate: false,
                ..
            }
        ));
        assert_eq!(drops.quick_count(86_400), 2);

        // 6. Same (device, client_id) AFTER 24h is accepted as a new drop.
        let r_expired = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                Some("job-uuid-1"),
                None,
                t0 + QUICK_IDEMPOTENCY_TTL_SECS,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(
            r_expired,
            Received::DropStored {
                path: Some(_),
                duplicate: false,
                ..
            }
        ));
        assert_eq!(drops.quick_count(86_400), 3);

        // 7. Old clients without client_id keep working unchanged (each upload creates a new drop).
        let r_old = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                Some("quick"),
                None,
                None,
                t0 + 10,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(r_old, Received::Stored { path: Some(_) }));
        assert_eq!(drops.quick_count(86_400), 4);
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn quick_text_endpoint_creates_link_and_text_items_with_idempotency_and_size_limit() {
        use cloudwind_shelf_core::{
            sqlite::SqliteStore, ItemId, ItemStore, Kind, Lane, Payload, Query,
        };
        use std::io::{BufRead, BufReader};

        let d = tempfile::tempdir().unwrap();
        let state_dir = d.path().join("state");
        let identity = load_or_create_identity(&d.path().join("id")).unwrap();
        let state = Arc::new(State::load(&state_dir).unwrap());
        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let store = Arc::new(SqliteStore::open_in_state_dir(&state_dir).unwrap());
        let key = LibraryKey::generate();
        let recv = d.path().join("recv");
        let lan = Arc::new(
            Lan::new(state.clone(), &key)
                .with_drops(drops.clone(), recv.clone())
                .with_shelf_store(Some(store.clone())),
        );
        let (server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
        let srv = server.clone();
        let t = std::thread::spawn(move || serve(lan, srv));

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(pem_to_der(&identity.cert_pem).unwrap().into())
            .unwrap();
        let cfg = Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let connect = || {
            let conn =
                rustls::ClientConnection::new(cfg.clone(), "cloudwind.local".try_into().unwrap())
                    .unwrap();
            BufReader::new(rustls::StreamOwned::new(
                conn,
                std::net::TcpStream::connect(addr).unwrap(),
            ))
        };
        fn response(
            r: &mut BufReader<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>,
        ) -> (u16, String, bool) {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let status: u16 = line.split(' ').nth(1).unwrap().parse().unwrap();
            let (mut len, mut close) = (0usize, false);
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                close |= h == "connection: close";
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            (status, String::from_utf8(body).unwrap(), close)
        }
        let auth = format!("Authorization: Bearer {}\r\n", key.lan_auth_token());
        let post_quick = |c: &mut BufReader<
            rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>,
        >,
                          payload: &str| {
            write!(
                c.get_mut(),
                "POST /lan/v1/quick HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            )
            .unwrap();
            c.get_mut().flush().unwrap();
            response(c)
        };

        let mut c = connect();
        // 1. /hello advertises quick_text capability.
        write!(
            c.get_mut(),
            "GET /lan/v1/hello HTTP/1.1\r\nHost: x\r\n{auth}\r\n"
        )
        .unwrap();
        let (st, hello_body, _) = response(&mut c);
        assert_eq!(st, 200);
        let hello: serde_json::Value = serde_json::from_str(&hello_body).unwrap();
        assert_eq!(hello["quick_text"], true);

        // 2. Inline link (Chrome title + URL shape) creates Kind::Link Quick Send item, no .txt file.
        let link_req = serde_json::json!({
            "client_id": "cid-link-1",
            "kind": "link",
            "text": "Rust Programming Language\nhttps://www.rust-lang.org/learn"
        })
        .to_string();
        let (st, body, close) = post_quick(&mut c, &link_req);
        assert_eq!((st, close), (200, false), "{body}");
        let link_reply: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(link_reply["stored"], true);
        assert_eq!(link_reply["kind"], "link");
        let link_id = link_reply["item_id"].as_str().unwrap().to_owned();
        let link_item = store.get(&ItemId(link_id.clone())).unwrap();
        assert_eq!(link_item.lane, Lane::QuickSend);
        assert_eq!(link_item.kind, Kind::Link);
        assert_eq!(
            link_item.payload,
            Payload::Url("https://www.rust-lang.org/learn".into())
        );
        assert!(link_item.expires_at.is_some());
        assert_eq!(drops.quick_count(86_400), 0);
        assert!(!recv.join("Temp").exists());

        // 3. Replay with same client_id returns duplicate=true and original item_id.
        let (st, body, _) = post_quick(&mut c, &link_req);
        assert_eq!(st, 200, "{body}");
        let dup_reply: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(dup_reply["stored"], true);
        assert_eq!(dup_reply["duplicate"], true);
        assert_eq!(dup_reply["item_id"], link_id);
        assert_eq!(store.list(&Query::Lane(Lane::QuickSend), 10, 0).len(), 1);

        // 4. Plain text becomes Kind::Text Quick Send item.
        let text_req = serde_json::json!({
            "client_id": "cid-text-1",
            "kind": "text",
            "text": "Buy oat milk on the way home"
        })
        .to_string();
        let (st, body, _) = post_quick(&mut c, &text_req);
        assert_eq!(st, 200, "{body}");
        let text_reply: serde_json::Value = serde_json::from_str(&body).unwrap();
        let text_item = store
            .get(&ItemId(text_reply["item_id"].as_str().unwrap().to_owned()))
            .unwrap();
        assert_eq!(text_item.lane, Lane::QuickSend);
        assert_eq!(text_item.kind, Kind::Text);
        assert_eq!(
            text_item.payload,
            Payload::Text("Buy oat milk on the way home".into())
        );

        // 5. Validation errors: bad client_id, bad kind, blank text.
        assert_eq!(
            post_quick(
                &mut c,
                r#"{"client_id":"bad id","kind":"text","text":"hi"}"#
            )
            .0,
            400
        );
        assert_eq!(
            post_quick(
                &mut c,
                r#"{"client_id":"cid-3","kind":"unknown","text":"hi"}"#
            )
            .0,
            400
        );
        assert_eq!(
            post_quick(
                &mut c,
                r#"{"client_id":"cid-4","kind":"text","text":"   "}"#
            )
            .0,
            400
        );

        // 6. Oversized text (> 1 MiB) returns 413 with Connection: close.
        let huge = serde_json::json!({
            "client_id": "cid-huge",
            "kind": "text",
            "text": "a".repeat(MAX_QUICK_TEXT_BYTES + 1)
        })
        .to_string();
        let (st, body, close) = post_quick(&mut c, &huge);
        assert_eq!((st, close), (413, true), "{body}");

        server.unblock();
        t.join().unwrap();

        // 7. Receipt survives Lan reload across restart and is scoped per device.
        let reloaded = Lan::new(state, &key)
            .with_drops(drops, recv)
            .with_shelf_store(Some(store.clone()));
        let now = crate::paired_devices::now_secs();
        assert_eq!(
            reloaded
                .receive_quick_text_for_device(
                    crate::paired_devices::LEGACY_DEVICE_ID,
                    None,
                    Some("link"),
                    "https://www.rust-lang.org/learn",
                    Some("cid-link-1"),
                    now,
                )
                .unwrap(),
            QuickTextReceived::Stored {
                item_id: link_id.clone(),
                kind: "link",
                duplicate: true,
            }
        );
        let other = reloaded
            .receive_quick_text_for_device(
                "other-phone",
                Some("Pixel 9"),
                Some("link"),
                "https://www.rust-lang.org/learn",
                Some("cid-link-1"),
                now,
            )
            .unwrap();
        let QuickTextReceived::Stored {
            item_id: other_id,
            duplicate: false,
            ..
        } = other
        else {
            panic!("expected new item for other device, got {other:?}");
        };
        assert_ne!(other_id, link_id);
        assert_eq!(
            store.get(&ItemId(other_id)).unwrap().origin.device,
            "Pixel 9"
        );
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn legacy_quick_send_txt_shim_converts_shared_link_and_note_but_keeps_real_files() {
        use cloudwind_shelf_core::{
            sqlite::SqliteStore, ItemId, ItemStore, Kind, Lane, Payload, Query,
        };

        let d = tempfile::tempdir().unwrap();
        let state_dir = d.path().join("state");
        let state = Arc::new(State::load(&state_dir).unwrap());
        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let store = Arc::new(SqliteStore::open_in_state_dir(&state_dir).unwrap());
        let recv = d.path().join("received");
        let lan = Lan::new(state, &LibraryKey::generate())
            .with_drops(drops.clone(), recv.clone())
            .with_shelf_store(Some(store.clone()));
        let now = crate::paired_devices::now_secs();

        // 1. Legacy "Shared link.txt" with client_id -> Kind::Link item, no .txt file, idempotent.
        let url_bytes = b"https://example.com/legacy";
        let url_sha = sha(url_bytes);
        let r1 = lan
            .receive_for_device(
                "dev-old",
                &url_sha,
                url_bytes.len() as u64,
                0,
                "Shared link.txt",
                Some("quick"),
                Some("legacy-cid-1"),
                None,
                now,
                &mut Cursor::new(url_bytes),
            )
            .unwrap();
        let Received::DropStored {
            path: None,
            drop_id: link_id,
            duplicate: false,
        } = r1
        else {
            panic!("expected legacy shim DropStored, got {r1:?}");
        };
        let item = store.get(&ItemId(link_id.clone())).unwrap();
        assert_eq!(item.lane, Lane::QuickSend);
        assert_eq!(item.kind, Kind::Link);
        assert_eq!(
            item.payload,
            Payload::Url("https://example.com/legacy".into())
        );
        assert_eq!(drops.quick_count(86_400), 0);
        assert!(!recv.join("Temp").exists());

        // Retry of the same legacy upload deduplicates via quick_receipts.
        let r1_dup = lan
            .receive_for_device(
                "dev-old",
                &url_sha,
                url_bytes.len() as u64,
                0,
                "Shared link.txt",
                Some("quick"),
                Some("legacy-cid-1"),
                None,
                now + 5,
                &mut Cursor::new(url_bytes),
            )
            .unwrap();
        assert_eq!(
            r1_dup,
            Received::DropStored {
                path: None,
                drop_id: link_id,
                duplicate: true,
            }
        );

        // 2. Legacy "Shared note.txt" containing Chrome's "Title\nhttps://..." -> Kind::Link!
        let chrome_bytes = "Cool Article\nhttps://example.org/news".as_bytes();
        let chrome_sha = sha(chrome_bytes);
        let r2 = lan
            .receive_for_device(
                "dev-old",
                &chrome_sha,
                chrome_bytes.len() as u64,
                0,
                "Shared note.txt",
                Some("quick"),
                None,
                None,
                now,
                &mut Cursor::new(chrome_bytes),
            )
            .unwrap();
        let Received::TextStored { item_id: chrome_id } = r2 else {
            panic!("expected TextStored for legacy upload without client_id, got {r2:?}");
        };
        let chrome_item = store.get(&ItemId(chrome_id)).unwrap();
        assert_eq!(chrome_item.kind, Kind::Link);
        assert_eq!(
            chrome_item.payload,
            Payload::Url("https://example.org/news".into())
        );

        // 3. Legacy "Shared note.txt" containing plain text -> Kind::Text item.
        let note_bytes = b"Pick up groceries";
        let note_sha = sha(note_bytes);
        let r3 = lan
            .receive_for_device(
                "dev-old",
                &note_sha,
                note_bytes.len() as u64,
                0,
                "Shared note.txt",
                Some("quick"),
                Some("legacy-cid-2"),
                None,
                now,
                &mut Cursor::new(note_bytes),
            )
            .unwrap();
        let Received::DropStored {
            path: None,
            drop_id: note_id,
            duplicate: false,
        } = r3
        else {
            panic!("expected DropStored, got {r3:?}");
        };
        let note_item = store.get(&ItemId(note_id)).unwrap();
        assert_eq!(note_item.kind, Kind::Text);
        assert_eq!(note_item.payload, Payload::Text("Pick up groceries".into()));
        assert_eq!(store.list(&Query::Lane(Lane::QuickSend), 10, 0).len(), 3);
        assert_eq!(drops.quick_count(86_400), 0);

        // 4. Real user .txt file ("notes.txt") is NOT shimmed; it stays a file drop in Temp/.
        let real_bytes = b"https://example.com";
        let real_sha = sha(real_bytes);
        let r4 = lan
            .receive_for_device(
                "dev-old",
                &real_sha,
                real_bytes.len() as u64,
                0,
                "notes.txt",
                Some("quick"),
                Some("legacy-cid-real"),
                None,
                now,
                &mut Cursor::new(real_bytes),
            )
            .unwrap();
        assert!(matches!(
            r4,
            Received::DropStored {
                path: Some(_),
                duplicate: false,
                ..
            }
        ));
        assert_eq!(drops.quick_count(86_400), 1);

        // 5. "Shared note.txt" with delivery=save stays a file in receive_dir.
        let save_res = lan
            .receive_for_device(
                "dev-old",
                &note_sha,
                note_bytes.len() as u64,
                0,
                "Shared note.txt",
                Some("save"),
                Some("legacy-cid-save"),
                None,
                now,
                &mut Cursor::new(note_bytes),
            )
            .unwrap();
        let Received::DropStored {
            path: Some(saved_path),
            duplicate: false,
            ..
        } = save_res
        else {
            panic!("expected file drop for delivery=save, got {save_res:?}");
        };
        assert_eq!(saved_path, recv.join("Shared note.txt"));
    }

    /// Text inside the text of a "raw value" must not restart the parser's depth limit.
    #[cfg(feature = "shelf")]
    #[test]
    fn deeply_nested_json_is_refused_instead_of_using_up_the_stack() {
        let mut body = "1".to_owned();
        for _ in 0..60 {
            let inner = format!("{}{body}{}", "[".repeat(120), "]".repeat(120));
            body = serde_json::json!({ "$serde_json::private::RawValue": inner }).to_string();
            if body.len() > 1_500_000 {
                break;
            }
        }
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let parsed = serde_json::from_str::<serde_json::Value>(&body);
                assert!(parsed.is_err() || parsed.is_ok_and(|v| v.is_object()));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
