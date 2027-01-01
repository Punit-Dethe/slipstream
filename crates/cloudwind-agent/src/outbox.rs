//! Durable per-device PC-to-phone Quick Send queue.
//!
//! - Small files (<= 16 MiB), temporary files, screenshots, and >64 KiB text messages are staged as
//!   private `.data` copies in `state/outbox/` off-thread on a single bounded worker using a fixed
//!   64 KiB streaming buffer (computing SHA-256 in the same pass).
//! - Large non-temporary files (> 16 MiB) are referenced in place instead of duplicated on disk:
//!   the worker streams 64 KiB chunks only to compute SHA-256 and records `(source_path, size,
//!   mtime, sha256)`, re-checking `(size, mtime)` before serving downloads. This keeps RAM flat at
//!   64 KiB and avoids doubling multi-GB disk usage.
//! - Per-device caps: 200 items and 2 GiB queued bytes per paired phone, 7-day expiry TTL.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
use cloudwind_shelf_core::{SendProgress, SendState};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Virtual send target ID that fans out one send to all currently paired phones with per-device acks.
pub(crate) const ALL_PHONES_ID: &str = "all-phones";
/// Legacy single-phone target alias kept for backward compatibility when exactly one phone is paired.
pub(crate) const LEGACY_TARGET_ID: &str = "cloudwind-phone";
const TTL: u64 = 7 * 24 * 60 * 60;
const ONLINE_SECS: u64 = 90;
const INLINE_LIMIT: usize = 64 * 1024;
const LIST_LIMIT: usize = 100;
const POLL_LIMIT: usize = 2;
// Leave room in the LAN server's 32-connection limit for ordinary requests.
const EVENT_LIMIT: usize = 4;
/// Per-device queue caps (P0-8).
pub(crate) const MAX_ITEMS_PER_DEVICE: usize = 200;
pub(crate) const MAX_BYTES_PER_DEVICE: u64 = 2 * 1024 * 1024 * 1024;
/// Non-temp files strictly larger than this are referenced in place rather than copied.
const DEFAULT_REFERENCE_THRESHOLD: u64 = 16 * 1024 * 1024;
/// Fixed streaming copy/hash buffer size (keeps peak staging RAM flat at 64 KiB).
const STAGE_BUF_SIZE: usize = 64 * 1024;
/// How long an idle staging worker stays alive waiting for follow-up files before exiting
/// and freeing its 64 KiB streaming buffer and stack.
const WORKER_IDLE_EXIT: Duration = Duration::from_secs(15);
/// Maximum queued background staging batches.
const MAX_STAGING_JOBS: usize = 64;
const MAX_STAGING_MEMORY: u64 = 64 * 1024 * 1024;
#[cfg(feature = "shelf")]
pub(crate) const MAX_PRIVATE_SEND_BYTES: u64 = MAX_STAGING_MEMORY;
/// Trailing debounce for Instant Receive event wakes so bursts (e.g., 50 quick adds) collapse into one wake.
const COALESCE_TRAILING: Duration = Duration::from_millis(150);
/// Hard upper bound on burst coalescing so continuous streams still wake promptly.
const COALESCE_MAX: Duration = Duration::from_millis(1000);

#[derive(Clone)]
pub(crate) enum Outgoing {
    File {
        path: PathBuf,
        name: String,
        mime: String,
    },
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    Png(Vec<u8>),
    Text(String),
    Link(String),
    #[cfg(feature = "shelf")]
    Private {
        bytes: Zeroizing<Vec<u8>>,
        file: Option<(String, String)>,
        link: bool,
    },
}

#[derive(Clone)]
struct PrivatePayload(Arc<Zeroizing<Vec<u8>>>);

impl AsRef<[u8]> for PrivatePayload {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    File,
    Text,
    Link,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    id: String,
    /// Owning paired device ID (`dev-...` or `"legacy"`). Empty only on pre-migration v1 manifests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    device_id: String,
    /// Shared `.data` file stem when fanned out to multiple phones (`None` means `<id>.data`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blob_id: Option<String>,
    /// When set, the file is streamed directly from its original path rather than a `.data` copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_path: Option<PathBuf>,
    /// Modified timestamp (Unix secs) recorded when referencing `source_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_mtime: Option<u64>,
    /// Lowercase hex SHA-256 digest of the file payload (computed while staging or referencing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    /// Multi-item batch metadata so the receiving phone knows batch size and bytes up front.
    /// Omitted on single-item sends and safely ignored by older phone clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_total: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_bytes: Option<u64>,
    kind: Kind,
    name: Option<String>,
    size: u64,
    mime: Option<String>,
    text: Option<String>,
    #[serde(skip)]
    private: Option<PrivatePayload>,
    created: u64,
}

impl Item {
    fn uses_blob_copy(&self) -> bool {
        self.kind == Kind::File && self.source_path.is_none() && self.private.is_none()
    }

    fn payload_stem(&self) -> &str {
        self.blob_id.as_deref().unwrap_or(&self.id)
    }

    fn wire(&self) -> WireItem {
        WireItem {
            id: self.id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            size: self.size,
            mime: self.mime.clone(),
            text: match &self.private {
                Some(payload) if self.kind != Kind::File => {
                    std::str::from_utf8(payload.as_ref()).ok().map(str::to_owned)
                }
                _ => self.text.clone(),
            },
            sha256: self.sha256.clone(),
            created: self.created,
            batch_id: self.batch_id.clone(),
            batch_total: self.batch_total,
            batch_bytes: self.batch_bytes,
        }
    }
}

/// Phone-facing wire item shape (keeps internal `device_id`, `blob_id`, `source_path` off the wire).
#[derive(Clone, Serialize)]
struct WireItem {
    id: String,
    kind: Kind,
    name: Option<String>,
    size: u64,
    mime: Option<String>,
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_total: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_bytes: Option<u64>,
}

#[derive(Clone, PartialEq, Eq)]
enum Delivery {
    Staging,
    Waiting,
    Sending,
    Delivered,
    Cancelled,
    Expired,
    Failed(String),
}

struct Ticket {
    id: String,
    size: u64,
    /// `(delivery_state, bytes_transferred_or_staged)`.
    progress: Mutex<(Delivery, u64)>,
    /// Where a download last broke off, so one that never gets further is not asked for forever.
    cut_at: AtomicU64,
}

impl Ticket {
    fn new(id: String, size: u64, initial: Delivery) -> Arc<Self> {
        Arc::new(Self {
            id,
            size,
            progress: Mutex::new((initial, 0)),
            cut_at: AtomicU64::new(0),
        })
    }

    /// A download ended at `offset`. True when it is unfinished, still wanted and got further than
    /// the last one that broke off.
    fn broke_off(&self, offset: u64) -> bool {
        let wanted = self.progress.lock().unwrap_or_else(|e| e.into_inner()).0 == Delivery::Sending;
        wanted && offset < self.size && self.cut_at.swap(offset, Ordering::Relaxed) < offset
    }

    fn staged(&self, bytes: u64) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if progress.0 == Delivery::Staging {
            progress.1 = progress.1.max(bytes).min(self.size);
        }
    }

    fn ready(&self) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if progress.0 == Delivery::Staging {
            *progress = (Delivery::Waiting, 0);
        }
    }

    fn served(&self, bytes: u64) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(progress.0, Delivery::Waiting | Delivery::Sending) {
            *progress = (Delivery::Sending, progress.1.max(bytes));
        }
    }

    fn fail(&self, message: &str) {
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            progress.0,
            Delivery::Staging | Delivery::Waiting | Delivery::Sending
        ) {
            progress.0 = Delivery::Failed(message.to_owned());
        }
    }
}

#[derive(Clone)]
struct Pending {
    item: Item,
    ticket: Arc<Ticket>,
}

impl Pending {
    fn new(item: Item) -> Self {
        let ticket = Ticket::new(item.id.clone(), item.size, Delivery::Waiting);
        Self { item, ticket }
    }
}

/// Placeholder for an item currently being copied/hashed on the background worker thread.
#[derive(Clone)]
struct StagingEntry {
    id: String,
    device_id: String,
    kind: Kind,
    name: Option<String>,
    size: u64,
    created: u64,
    ticket: Arc<Ticket>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Serialize)]
pub(crate) struct Listing {
    v: u8,
    items: Vec<WireItem>,
    #[serde(skip)]
    tickets: Vec<(Kind, u64, Arc<Ticket>)>,
}

impl Listing {
    pub(crate) fn mark_inline_served(&self) {
        for (kind, size, ticket) in &self.tickets {
            if *kind != Kind::File {
                ticket.served(*size);
            }
        }
    }
}

/// Desktop-app view without the inline payload.
#[derive(Clone, Serialize)]
pub(crate) struct Summary {
    id: String,
    device_id: String,
    kind: Kind,
    name: Option<String>,
    size: u64,
    bytes_served: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes_staged: Option<u64>,
    /// `"staging"`, `"queued"`, `"sending"`, or `"failed"`.
    state: &'static str,
    /// Why a failed one did not arrive.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    created: u64,
}

/// Failed sends the desktop app keeps showing until they are dismissed or Slipstream restarts.
const MAX_FAILED: usize = 20;

struct Batch {
    id: String,
    tickets: Vec<Arc<Ticket>>,
}

impl Batch {
    fn progress(&self) -> SendProgress {
        let mut bytes_sent = 0u64;
        let mut bytes_total = 0u64;
        let mut items_done = 0;
        let mut staging = false;
        let mut waiting = false;
        let mut sending = false;
        let mut cancelled = false;
        let mut expired = false;
        let mut failed: Option<String> = None;
        for ticket in &self.tickets {
            let (delivery, bytes) = ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            bytes_total = bytes_total.saturating_add(ticket.size);
            match delivery {
                Delivery::Staging => staging = true,
                Delivery::Waiting => waiting = true,
                Delivery::Sending => {
                    sending = true;
                    bytes_sent = bytes_sent.saturating_add(bytes);
                }
                Delivery::Delivered => {
                    items_done += 1;
                    bytes_sent = bytes_sent.saturating_add(ticket.size);
                }
                Delivery::Cancelled => cancelled = true,
                Delivery::Expired => expired = true,
                Delivery::Failed(msg) => {
                    if failed.is_none() {
                        failed = Some(msg);
                    }
                }
            }
        }
        let state = if sending {
            SendState::Sending
        } else if staging || waiting {
            SendState::Queued
        } else if let Some(msg) = failed {
            SendState::Failed(msg)
        } else if expired {
            SendState::Expired
        } else if cancelled {
            SendState::Cancelled
        } else {
            SendState::Done
        };
        SendProgress {
            state,
            bytes_sent,
            bytes_total,
            items_done,
            items_total: self.tickets.len() as u32,
        }
    }
}

struct StagedSourceSpec {
    payload: StagedPayload,
    name: Option<String>,
    mime: Option<String>,
    size: u64,
    /// Per-target `(item_id, device_id, ticket, cancelled)`.
    targets: Vec<(String, String, Arc<Ticket>, Arc<AtomicBool>)>,
}

enum StagedPayload {
    FileCopy { path: PathBuf },
    FileRef { path: PathBuf, mtime: Option<u64> },
    Bytes(Vec<u8>),
    InlineText { kind: Kind, text: String },
    #[cfg(feature = "shelf")]
    Private { kind: Kind, data: PrivatePayload },
}

struct StagingJob {
    memory: u64,
    created: u64,
    batch_meta: Option<(String, u32, u64)>,
    specs: Vec<StagedSourceSpec>,
}

/// Wire response for `GET /lan/v1/events` and `GET /lan/v1/outbox/events`.
/// Backward compatible with older Android clients that only read `v` and `generation`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct EventReply {
    pub(crate) v: u8,
    pub(crate) generation: String,
    /// `"none"` (snapshot/heartbeat), `"outbox"`, `"shelf"`, or `"both"`.
    pub(crate) kind: &'static str,
    /// Subset of `["outbox", "shelf"]` indicating which planes changed.
    pub(crate) kinds: Vec<&'static str>,
    pub(crate) outbox_generation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shelf_cursor: Option<String>,
}

struct State {
    pending: Vec<Pending>,
    staging: Vec<StagingEntry>,
    failed: VecDeque<Summary>,
    jobs: VecDeque<StagingJob>,
    active_jobs: usize,
    worker_running: bool,
    staging_memory: u64,
    batches: VecDeque<Batch>,
    garbage: Vec<PathBuf>,
    known_phone: bool,
    last_seen: Option<u64>,
    waiters: usize,
    waiter_devices: HashMap<String, usize>,
    generation_seed: u64,
    device_generations: HashMap<String, u64>,
    last_outbox_change: HashMap<String, Instant>,
    shelf_generation: u64,
    shelf_cursor: Option<String>,
    last_shelf_change: Option<Instant>,
    revoked_epoch: u64,
    /// The poll each device waits with, by its number.
    event_devices: HashMap<String, u64>,
    last_event_poll: u64,
    max_items_per_device: usize,
    max_bytes_per_device: u64,
}

impl State {
    fn note_failed(&mut self, failed: Summary) {
        self.failed.push_back(failed);
        if self.failed.len() > MAX_FAILED {
            self.failed.pop_front();
        }
    }

    fn outbox_generation_for(&self, device_id: &str) -> u64 {
        self.device_generations
            .get(device_id)
            .copied()
            .unwrap_or(0)
    }

    fn generation_for(&self, device_id: &str) -> u64 {
        self.generation_seed
            .wrapping_add(self.outbox_generation_for(device_id))
            .wrapping_add(self.shelf_generation)
    }

    fn bump_generation(&mut self, device_id: &str) {
        let entry = self
            .device_generations
            .entry(device_id.to_owned())
            .or_insert(0);
        *entry = entry.wrapping_add(1);
        self.last_outbox_change
            .insert(device_id.to_owned(), Instant::now());
    }

    /// A device either gives back what it got here or, with the older protocol, names its own
    /// cursor of `/shelf/changes`, which is only the first half.
    fn shelf_moved_since(&self, seen: &str) -> bool {
        self.shelf_cursor.as_deref().is_some_and(|now| {
            if seen.contains('/') { now != seen } else { now.split('/').next() != Some(seen) }
        })
    }

    fn latest_change_at(&self, device_id: &str) -> Option<Instant> {
        match (
            self.last_outbox_change.get(device_id).copied(),
            self.last_shelf_change,
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn has_pending_for(&self, device_id: &str) -> bool {
        self.pending
            .iter()
            .any(|entry| entry.item.device_id == device_id)
    }

    fn device_usage(&self, device_id: &str) -> (usize, u64) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        for entry in &self.pending {
            if entry.item.device_id == device_id {
                count += 1;
                bytes = bytes.saturating_add(entry.item.size);
            }
        }
        for entry in &self.staging {
            if entry.device_id == device_id && !entry.cancelled.load(Ordering::Relaxed) {
                count += 1;
                bytes = bytes.saturating_add(entry.size);
            }
        }
        (count, bytes)
    }
}

pub(crate) type ReadyHook = Arc<dyn Fn(&str) + Send + Sync>;

struct Inner {
    dir: PathBuf,
    state: Mutex<State>,
    ready: Condvar,
    worker_cv: Condvar,
    stop: AtomicBool,
    reference_threshold: AtomicU64,
    worker_idle_exit_ms: AtomicU64,
    /// Called (under the state lock; must stay cheap and non-blocking) when items become
    /// visible to a phone. Used by Slipstream push wake (`push_wake.rs`).
    ready_hook: Mutex<Option<ReadyHook>>,
    /// Separate non-blocking wake hook for computer peers (`peer:<id>`), used by
    /// `SyncFeed` / `PeerQuickSend` so phone push-wake never overwrites it.
    #[cfg(feature = "shelf")]
    peer_ready_hook: Mutex<Option<ReadyHook>>,
}

struct WorkerExitGuard {
    inner: Arc<Inner>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        if state.worker_running {
            state.worker_running = false;
            self.inner.worker_cv.notify_all();
        }
    }
}

pub(crate) struct Outbox {
    inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn new_id() -> String {
    let mut bytes = [0; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("{:032x}", u128::from_be_bytes(bytes))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn delete_copy(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

fn mtime_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

#[cfg(windows)]
fn available_disk_bytes(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    let result = unsafe {
        GetDiskFreeSpaceExW(path.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut())
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

fn is_temp_path(path: &Path) -> bool {
    let temp_dir = std::env::temp_dir();
    if path.starts_with(&temp_dir) {
        return true;
    }
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("temp"))
    })
}

fn clean_mime(mime: String) -> String {
    if mime.contains('/') && mime.bytes().all(|b| b.is_ascii_graphic()) {
        mime
    } else {
        "application/octet-stream".into()
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn notify_ready(&self, device_id: &str) {
        let hook = self
            .ready_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(device_id);
        }
        #[cfg(feature = "shelf")]
        {
            let peer_hook = self
                .peer_ready_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(peer_hook) = peer_hook {
                peer_hook(device_id);
            }
        }
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.data"))
    }

    fn persist<'a>(&self, items: impl Iterator<Item = &'a Item>) -> Result<()> {
        let path = self.dir.join("queue.tmp");
        let mut file = BufWriter::new(File::create(&path)?);
        let durable = items.filter(|item| item.private.is_none()).collect::<Vec<_>>();
        serde_json::to_writer(&mut file, &durable)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        fs::rename(path, self.dir.join("queue.json"))?;
        Ok(())
    }

    fn remove(
        &self,
        state: &mut State,
        delivery: Delivery,
        matches: impl Fn(&Item) -> bool,
    ) -> Result<bool> {
        if !state.pending.iter().any(|entry| matches(&entry.item)) {
            return Ok(false);
        }
        self.persist(
            state
                .pending
                .iter()
                .filter(|entry| !matches(&entry.item))
                .map(|entry| &entry.item),
        )?;
        let mut candidate_stems: Vec<String> = Vec::new();
        let why = match &delivery {
            Delivery::Failed(message) => Some(message.clone()),
            Delivery::Expired => Some("The device didn't connect in time".to_owned()),
            _ => None,
        };
        if let Some(why) = why {
            let failed: Vec<_> = state
                .pending
                .iter()
                .filter(|entry| matches(&entry.item))
                .map(|entry| Summary {
                    id: entry.item.id.clone(),
                    device_id: entry.item.device_id.clone(),
                    kind: entry.item.kind,
                    name: entry.item.name.clone(),
                    size: entry.item.size,
                    bytes_served: None,
                    bytes_staged: None,
                    state: "failed",
                    error: Some(why.clone()),
                    created: entry.item.created,
                })
                .collect();
            for failed in failed {
                state.note_failed(failed);
            }
        }
        state.pending.retain(|entry| {
            if !matches(&entry.item) {
                return true;
            }
            let mut progress = entry
                .ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            progress.0 = delivery.clone();
            if delivery == Delivery::Delivered {
                progress.1 = entry.item.size;
            }
            if entry.item.uses_blob_copy() {
                candidate_stems.push(entry.item.payload_stem().to_owned());
            }
            false
        });
        let still_referenced: HashSet<&str> = state
            .pending
            .iter()
            .filter(|entry| entry.item.uses_blob_copy())
            .map(|entry| entry.item.payload_stem())
            .collect();
        let mut deleted_stems = HashSet::new();
        for stem in candidate_stems {
            if !still_referenced.contains(stem.as_str()) && deleted_stems.insert(stem.clone()) {
                let path = self.data_path(&stem);
                if !delete_copy(&path) {
                    state.garbage.push(path);
                }
            }
        }
        Ok(true)
    }

    fn trim_finished_batches(state: &mut State) {
        let mut finished = 0;
        let mut i = state.batches.len();
        while i > 0 {
            i -= 1;
            if state.batches[i].progress().state.is_finished() {
                finished += 1;
                if finished > 128 {
                    state.batches.remove(i);
                }
            }
        }
    }

    /// Stream from `source` into `dst` (or hash-only when `dst` is `None`) using a fixed 64 KiB
    /// buffer, checking cancellation/shutdown on every chunk.
    fn stream_and_hash(
        &self,
        source: &mut dyn Read,
        mut dst: Option<&mut File>,
        expected_size: u64,
        targets: &[(String, String, Arc<Ticket>, Arc<AtomicBool>)],
        buf: &mut [u8],
    ) -> Result<Option<(u64, String)>> {
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        loop {
            if self.stop.load(Ordering::Acquire)
                || targets.iter().all(|(_, _, _, c)| c.load(Ordering::Relaxed))
            {
                return Ok(None);
            }
            let n = source.read(buf)?;
            if n == 0 {
                break;
            }
            if let Some(ref mut out) = dst {
                out.write_all(&buf[..n])?;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
            for (_, _, ticket, cancelled) in targets {
                if !cancelled.load(Ordering::Relaxed) {
                    ticket.staged(total);
                }
            }
            if total > expected_size {
                bail!("The file changed while it was being sent. Send it again");
            }
        }
        if total != expected_size {
            bail!("The file changed while it was being sent. Send it again");
        }
        if let Some(out) = dst {
            out.sync_all()?;
        }
        Ok(Some((total, hex_lower(&hasher.finalize()))))
    }

    fn run_staging_job(&self, job: StagingJob, buf: &mut [u8]) {
        let mut created_blobs: Vec<String> = Vec::new();
        let mut ready_entries: Vec<Pending> = Vec::new();
        let mut all_staged_ids: HashSet<String> = HashSet::new();
        for spec in &job.specs {
            for (id, _, _, _) in &spec.targets {
                all_staged_ids.insert(id.clone());
            }
        }

        let (job_batch_id, job_batch_total, job_batch_bytes) = match &job.batch_meta {
            Some((id, total, bytes)) => (Some(id.clone()), Some(*total), Some(*bytes)),
            None => (None, None, None),
        };
        let outcome: Result<()> = (|| {
            #[cfg(windows)]
            {
                let bytes_to_copy = job.specs.iter().filter(|spec| matches!(
                    spec.payload, StagedPayload::FileCopy { .. } | StagedPayload::Bytes(_)
                )).map(|spec| spec.size).sum();
                if bytes_to_copy > 0 && available_disk_bytes(&self.dir)? < bytes_to_copy {
                    bail!("The disk is full. Free some space and send it again");
                }
            }
            for spec in &job.specs {
                if self.stop.load(Ordering::Acquire)
                    || spec
                        .targets
                        .iter()
                        .all(|(_, _, _, c)| c.load(Ordering::Relaxed))
                {
                    continue;
                }
                match &spec.payload {
                    StagedPayload::InlineText { kind, text } => {
                        for (id, dev_id, ticket, cancelled) in &spec.targets {
                            if cancelled.load(Ordering::Relaxed) {
                                continue;
                            }
                            ready_entries.push(Pending {
                                item: Item {
                                    id: id.clone(),
                                    device_id: dev_id.clone(),
                                    blob_id: None,
                                    source_path: None,
                                    source_mtime: None,
                                    sha256: None,
                                    batch_id: job_batch_id.clone(),
                                    batch_total: job_batch_total,
                                    batch_bytes: job_batch_bytes,
                                    kind: *kind,
                                    name: None,
                                    size: text.len() as u64,
                                    mime: None,
                                    text: Some(text.clone()),
                                    private: None,
                                    created: job.created,
                                },
                                ticket: ticket.clone(),
                            });
                        }
                    }
                    #[cfg(feature = "shelf")]
                    StagedPayload::Private { kind, data } => {
                        let sha256 = (*kind == Kind::File)
                            .then(|| hex_lower(&Sha256::digest(data.as_ref())));
                        for (id, dev_id, ticket, cancelled) in &spec.targets {
                            if cancelled.load(Ordering::Relaxed) {
                                continue;
                            }
                            ready_entries.push(Pending {
                                item: Item {
                                    id: id.clone(),
                                    device_id: dev_id.clone(),
                                    blob_id: None,
                                    source_path: None,
                                    source_mtime: None,
                                    sha256: sha256.clone(),
                                    batch_id: job_batch_id.clone(),
                                    batch_total: job_batch_total,
                                    batch_bytes: job_batch_bytes,
                                    kind: *kind,
                                    name: spec.name.clone(),
                                    size: spec.size,
                                    mime: spec.mime.clone(),
                                    text: None,
                                    private: Some(data.clone()),
                                    created: job.created,
                                },
                                ticket: ticket.clone(),
                            });
                        }
                    }
                    StagedPayload::FileRef { path, mtime } => {
                        let mut f = File::open(path)?;
                        let Some((size, sha256)) =
                            self.stream_and_hash(&mut f, None, spec.size, &spec.targets, buf)?
                        else {
                            continue;
                        };
                        let meta = f.metadata()?;
                        if meta.len() != spec.size || mtime_secs(&meta) != *mtime {
                            bail!("The file changed while it was being sent. Send it again");
                        }
                        for (id, dev_id, ticket, cancelled) in &spec.targets {
                            if cancelled.load(Ordering::Relaxed) {
                                continue;
                            }
                            ready_entries.push(Pending {
                                item: Item {
                                    id: id.clone(),
                                    device_id: dev_id.clone(),
                                    blob_id: None,
                                    source_path: Some(path.clone()),
                                    source_mtime: *mtime,
                                    sha256: Some(sha256.clone()),
                                    batch_id: job_batch_id.clone(),
                                    batch_total: job_batch_total,
                                    batch_bytes: job_batch_bytes,
                                    kind: Kind::File,
                                    name: spec.name.clone(),
                                    size,
                                    mime: spec.mime.clone(),
                                    text: None,
                                    private: None,
                                    created: job.created,
                                },
                                ticket: ticket.clone(),
                            });
                        }
                    }
                    StagedPayload::FileCopy { path } => {
                        let blob_stem = spec.targets[0].0.clone();
                        let dst_path = self.data_path(&blob_stem);
                        let mut src = File::open(path)?;
                        let mut dst = OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&dst_path)?;
                        let res = self.stream_and_hash(
                            &mut src,
                            Some(&mut dst),
                            spec.size,
                            &spec.targets,
                            buf,
                        );
                        drop(dst);
                        let Some((size, sha256)) = (match res {
                            Ok(v) => v,
                            Err(err) => {
                                let _ = delete_copy(&dst_path);
                                return Err(err);
                            }
                        }) else {
                            let _ = delete_copy(&dst_path);
                            continue;
                        };
                        created_blobs.push(blob_stem.clone());
                        let shared_blob = (spec.targets.len() > 1).then(|| blob_stem.clone());
                        for (id, dev_id, ticket, cancelled) in &spec.targets {
                            if cancelled.load(Ordering::Relaxed) {
                                continue;
                            }
                            let blob_id = if shared_blob.is_some() || id != &blob_stem {
                                Some(blob_stem.clone())
                            } else {
                                None
                            };
                            ready_entries.push(Pending {
                                item: Item {
                                    id: id.clone(),
                                    device_id: dev_id.clone(),
                                    blob_id,
                                    source_path: None,
                                    source_mtime: None,
                                    sha256: Some(sha256.clone()),
                                    batch_id: job_batch_id.clone(),
                                    batch_total: job_batch_total,
                                    batch_bytes: job_batch_bytes,
                                    kind: Kind::File,
                                    name: spec.name.clone(),
                                    size,
                                    mime: spec.mime.clone(),
                                    text: None,
                                    private: None,
                                    created: job.created,
                                },
                                ticket: ticket.clone(),
                            });
                        }
                    }
                    StagedPayload::Bytes(bytes) => {
                        let blob_stem = spec.targets[0].0.clone();
                        let dst_path = self.data_path(&blob_stem);
                        let mut src = Cursor::new(bytes.as_slice());
                        let mut dst = OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&dst_path)?;
                        let res = self.stream_and_hash(
                            &mut src,
                            Some(&mut dst),
                            bytes.len() as u64,
                            &spec.targets,
                            buf,
                        );
                        drop(dst);
                        let Some((size, sha256)) = (match res {
                            Ok(v) => v,
                            Err(err) => {
                                let _ = delete_copy(&dst_path);
                                return Err(err);
                            }
                        }) else {
                            let _ = delete_copy(&dst_path);
                            continue;
                        };
                        created_blobs.push(blob_stem.clone());
                        let shared_blob = (spec.targets.len() > 1).then(|| blob_stem.clone());
                        for (id, dev_id, ticket, cancelled) in &spec.targets {
                            if cancelled.load(Ordering::Relaxed) {
                                continue;
                            }
                            let blob_id = if shared_blob.is_some() || id != &blob_stem {
                                Some(blob_stem.clone())
                            } else {
                                None
                            };
                            ready_entries.push(Pending {
                                item: Item {
                                    id: id.clone(),
                                    device_id: dev_id.clone(),
                                    blob_id,
                                    source_path: None,
                                    source_mtime: None,
                                    sha256: Some(sha256.clone()),
                                    batch_id: job_batch_id.clone(),
                                    batch_total: job_batch_total,
                                    batch_bytes: job_batch_bytes,
                                    kind: Kind::File,
                                    name: spec.name.clone(),
                                    size,
                                    mime: spec.mime.clone(),
                                    text: None,
                                    private: None,
                                    created: job.created,
                                },
                                ticket: ticket.clone(),
                            });
                        }
                    }
                }
            }

            let mut state = self.lock();
            // Filter out any target that was cancelled/purged between copy end and lock acquisition.
            ready_entries.retain_mut(|entry| {
                if let Some(staged) = state.staging.iter()
                    .find(|s| s.id == entry.item.id && !s.cancelled.load(Ordering::Relaxed))
                {
                    entry.item.device_id.clone_from(&staged.device_id);
                    true
                } else {
                    false
                }
            });
            state.staging.retain(|s| !all_staged_ids.contains(&s.id));

            if ready_entries.is_empty() {
                return Ok(());
            }

            let mut ordered: Vec<_> = state
                .pending
                .iter()
                .chain(&ready_entries)
                .map(|entry| &entry.item)
                .collect();
            ordered.sort_by_key(|item| item.created);
            self.persist(ordered.into_iter())?;

            let mut woken_devices: HashSet<String> = HashSet::new();
            let mut committed_blobs: HashSet<String> = HashSet::new();
            for entry in &ready_entries {
                entry.ticket.ready();
                woken_devices.insert(entry.item.device_id.clone());
                if entry.item.uses_blob_copy() {
                    committed_blobs.insert(entry.item.payload_stem().to_owned());
                }
            }
            state.pending.append(&mut ready_entries);
            state.pending.sort_by_key(|entry| entry.item.created);
            for dev_id in woken_devices {
                state.bump_generation(&dev_id);
                self.notify_ready(&dev_id);
            }
            self.ready.notify_all();
            created_blobs.retain(|stem| !committed_blobs.contains(stem));
            Ok(())
        })();

        if let Err(err) = outcome {
            let msg = cloudwind_shelf_core::plain_message(&err);
            let mut state = self.lock();
            let failed: Vec<_> = state
                .staging
                .iter()
                .filter(|s| all_staged_ids.contains(&s.id) && !s.cancelled.load(Ordering::Relaxed))
                .map(|s| Summary {
                    id: s.id.clone(),
                    device_id: s.device_id.clone(),
                    kind: s.kind,
                    name: s.name.clone(),
                    size: s.size,
                    bytes_served: None,
                    bytes_staged: None,
                    state: "failed",
                    error: Some(msg.clone()),
                    created: s.created,
                })
                .collect();
            for failed in failed {
                state.note_failed(failed);
            }
            state.staging.retain(|s| !all_staged_ids.contains(&s.id));
            drop(state);
            for spec in &job.specs {
                for (_, _, ticket, cancelled) in &spec.targets {
                    if !cancelled.load(Ordering::Relaxed) {
                        ticket.fail(&msg);
                    }
                }
            }
        } else if !created_blobs.is_empty() {
            // Remove any blob whose targets were all cancelled before commit.
            for blob in &created_blobs {
                let _ = delete_copy(&self.data_path(blob));
            }
            return;
        }
        for blob in created_blobs {
            let _ = delete_copy(&self.data_path(&blob));
        }
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Outbox {
    pub(crate) fn open(state_dir: &Path) -> Result<Self> {
        let dir = state_dir.join("outbox");
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        let mut items: Vec<Item> = match fs::read(dir.join("queue.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err.into()),
        };
        if items.iter().any(|item| {
            !valid_id(&item.id)
                || item
                    .blob_id
                    .as_deref()
                    .is_some_and(|blob| !valid_id(blob))
        }) {
            bail!("Invalid phone outbox manifest");
        }
        items.sort_by_key(|item| item.created);
        let mut garbage = Vec::new();
        let live: HashSet<_> = items
            .iter()
            .filter(|item| item.uses_blob_copy())
            .map(Item::payload_stem)
            .collect();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".data")) else {
                continue;
            };
            // A crash during enqueue or after terminal state was committed can leave a copy.
            if valid_id(id) && !live.contains(id) {
                garbage.push(entry.path());
            }
        }
        let state = State {
            pending: items.into_iter().map(Pending::new).collect(),
            staging: Vec::new(),
            failed: VecDeque::new(),
            jobs: VecDeque::new(),
            active_jobs: 0,
            worker_running: false,
            staging_memory: 0,
            batches: VecDeque::new(),
            garbage,
            known_phone: dir.join("phone-seen").is_file(),
            last_seen: None,
            waiters: 0,
            waiter_devices: HashMap::new(),
            generation_seed: OsRng.next_u64(),
            device_generations: HashMap::new(),
            last_outbox_change: HashMap::new(),
            shelf_generation: 0,
            shelf_cursor: None,
            last_shelf_change: None,
            revoked_epoch: 0,
            event_devices: HashMap::new(),
            last_event_poll: 0,
            max_items_per_device: MAX_ITEMS_PER_DEVICE,
            max_bytes_per_device: MAX_BYTES_PER_DEVICE,
        };
        let inner = Arc::new(Inner {
            dir,
            state: Mutex::new(state),
            ready: Condvar::new(),
            worker_cv: Condvar::new(),
            stop: AtomicBool::new(false),
            reference_threshold: AtomicU64::new(DEFAULT_REFERENCE_THRESHOLD),
            worker_idle_exit_ms: AtomicU64::new(WORKER_IDLE_EXIT.as_millis() as u64),
            ready_hook: Mutex::new(None),
            #[cfg(feature = "shelf")]
            peer_ready_hook: Mutex::new(None),
        });
        let outbox = Self {
            inner,
            worker: Mutex::new(None),
        };
        outbox.sweep(now_secs())?;
        Ok(outbox)
    }

    fn run_worker(worker_inner: Arc<Inner>) {
        let _exit_guard = WorkerExitGuard {
            inner: worker_inner.clone(),
        };
        let mut buf = vec![0u8; STAGE_BUF_SIZE];
        loop {
            let job = {
                let mut state = worker_inner.lock();
                let mut idle_since: Option<Instant> = None;
                loop {
                    if worker_inner.stop.load(Ordering::Acquire) {
                        state.worker_running = false;
                        worker_inner.worker_cv.notify_all();
                        return;
                    }
                    if let Some(job) = state.jobs.pop_front() {
                        state.active_jobs += 1;
                        break job;
                    }
                    let idle_limit = Duration::from_millis(
                        worker_inner.worker_idle_exit_ms.load(Ordering::Relaxed),
                    );
                    let start = *idle_since.get_or_insert_with(Instant::now);
                    let Some(remaining) = idle_limit.checked_sub(start.elapsed()) else {
                        state.worker_running = false;
                        worker_inner.worker_cv.notify_all();
                        return;
                    };
                    let (next_state, _) = worker_inner
                        .worker_cv
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    state = next_state;
                }
            };
            let memory = job.memory;
            worker_inner.run_staging_job(job, &mut buf);
            let mut state = worker_inner.lock();
            state.staging_memory = state.staging_memory.saturating_sub(memory);
            state.active_jobs = state.active_jobs.saturating_sub(1);
            worker_inner.worker_cv.notify_all();
        }
    }

    /// Spawn the staging worker on demand once a file/bytes staging job is queued,
    /// joining any previous worker handle that exited after idling.
    fn ensure_worker_started(&self) -> Result<()> {
        let mut slot = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            {
                let mut state = self.inner.lock();
                if self.inner.stop.load(Ordering::Acquire)
                    || state.worker_running
                    || state.jobs.is_empty()
                {
                    return Ok(());
                }
                if slot.is_none() {
                    state.worker_running = true;
                    break;
                }
            }
            if let Some(prev) = slot.take() {
                let _ = prev.join();
            }
        }
        let worker_inner = self.inner.clone();
        match thread::Builder::new()
            .name("outbox-stage".into())
            .stack_size(256 * 1024)
            .spawn(move || Self::run_worker(worker_inner))
        {
            Ok(handle) => {
                *slot = Some(handle);
                Ok(())
            }
            Err(err) => {
                let mut state = self.inner.lock();
                state.worker_running = false;
                self.inner.worker_cv.notify_all();
                Err(err.into())
            }
        }
    }

    /// Stop the background staging worker promptly and join it cleanly (idempotent).
    pub(crate) fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::Release);
        {
            let mut state = self.inner.lock();
            for entry in state.staging.drain(..) {
                entry.cancelled.store(true, Ordering::Relaxed);
                let mut p = entry
                    .ticket
                    .progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                p.0 = Delivery::Cancelled;
            }
            let queued_memory = state.jobs.iter().map(|job| job.memory).sum::<u64>();
            state.staging_memory = state.staging_memory.saturating_sub(queued_memory);
            state.jobs.clear();
            state.revoked_epoch = state.revoked_epoch.wrapping_add(1);
        }
        self.inner.worker_cv.notify_all();
        self.inner.ready.notify_all();
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_staging_idle(&self) {
        let mut state = self.inner.lock();
        while !state.jobs.is_empty() || state.active_jobs > 0 {
            state = self
                .inner
                .worker_cv
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    pub(crate) fn set_reference_threshold(&self, bytes: u64) {
        self.inner.reference_threshold.store(bytes, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_caps(&self, max_items: usize, max_bytes: u64) {
        let mut state = self.inner.lock();
        state.max_items_per_device = max_items;
        state.max_bytes_per_device = max_bytes;
    }

    #[cfg(test)]
    fn worker_is_running(&self) -> bool {
        self.inner.lock().worker_running
    }

    #[cfg(test)]
    fn set_worker_idle_exit(&self, d: Duration) {
        self.inner
            .worker_idle_exit_ms
            .store(d.as_millis() as u64, Ordering::Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.lock()
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.inner.data_path(id)
    }

    pub(crate) fn record_seen(&self, now: u64) {
        let mut state = self.lock();
        if !state.known_phone {
            // Retry on the next request if the marker could not be written.
            state.known_phone = fs::write(self.inner.dir.join("phone-seen"), []).is_ok();
        }
        state.last_seen = Some(now);
    }

    /// Clear the remembered phone presence when the last paired phone is unpaired.
    pub(crate) fn clear_phone_seen(&self) {
        let mut state = self.lock();
        state.known_phone = false;
        state.last_seen = None;
        let _ = fs::remove_file(self.inner.dir.join("phone-seen"));
    }

    pub(crate) fn phone_at(&self, now: u64) -> Option<bool> {
        let state = self.lock();
        if !state.known_phone && state.last_seen.is_none() {
            return None;
        }
        Some(
            state
                .last_seen
                .is_some_and(|seen| now.saturating_sub(seen) < ONLINE_SECS),
        )
    }

    /// Register the callback run when queued items become visible to a phone (one per
    /// commit and phone). It runs under the outbox lock, so it must only signal.
    pub(crate) fn set_ready_hook(&self, hook: Option<ReadyHook>) {
        *self
            .inner
            .ready_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Register the callback run when queued items become visible to a computer peer.
    /// Runs under the outbox lock, so it must only signal.
    #[cfg(feature = "shelf")]
    pub(crate) fn set_peer_ready_hook(&self, hook: Option<ReadyHook>) {
        *self
            .inner
            .peer_ready_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Whether `device_id` still has items waiting (listed but not yet acknowledged counts).
    pub(crate) fn has_pending_for(&self, device_id: &str) -> bool {
        self.lock().has_pending_for(device_id)
    }

    /// Current per-device outbox generation while at least one item is waiting for `device_id`.
    #[cfg(feature = "shelf")]
    pub(crate) fn pending_generation_for(&self, device_id: &str) -> Option<u64> {
        let state = self.lock();
        state
            .has_pending_for(device_id)
            .then(|| state.outbox_generation_for(device_id))
    }

    /// Snapshot up to `LIST_LIMIT` ready items for one-way push delivery to a computer peer.
    #[cfg(feature = "shelf")]
    pub(crate) fn list_for_push(&self, device_id: &str) -> Result<Vec<PushItem>> {
        self.sweep(now_secs())?;
        let state = self.lock();
        Ok(state
            .pending
            .iter()
            .filter(|entry| entry.item.device_id == device_id)
            .take(LIST_LIMIT)
            .map(|entry| {
                let wire = entry.item.wire();
                PushItem {
                    id: wire.id,
                    is_file: wire.kind == Kind::File,
                    is_link: wire.kind == Kind::Link,
                    name: wire.name,
                    size: wire.size,
                    text: wire.text,
                    sha256: wire.sha256,
                    batch_id: wire.batch_id,
                    batch_total: wire.batch_total,
                    batch_bytes: wire.batch_bytes,
                    ticket: entry.ticket.clone(),
                }
            })
            .collect())
    }

    /// Whether `device_id` has an active Instant Receive (`/events`) or open-app (`/outbox?wait=`)
    /// listener parked right now.
    pub(crate) fn has_event_listener(&self, device_id: &str) -> bool {
        let state = self.lock();
        state.event_devices.contains_key(device_id)
            || state.waiter_devices.get(device_id).copied().unwrap_or(0) > 0
    }

    pub(crate) fn last_seen(&self) -> Option<u64> {
        self.lock().last_seen
    }

    /// Paired phone display name when reported by the phone (hook for WP-S2 `X-Cloudwind-Device-Name`).
    pub(crate) fn phone_name(&self) -> Option<String> {
        None
    }

    /// Migrate pre-upgrade unassigned items (`device_id == ""`) into per-device queues:
    /// - 0 paired phones: delete unassigned items & their `.data` copies so they cannot leak to a newly paired phone.
    /// - 1 paired phone: assign all unassigned items in place to that phone.
    /// - 2+ paired phones: fan out each unassigned item to all paired phones, sharing its `.data` blob.
    pub(crate) fn migrate_legacy_items(&self, paired_device_ids: &[String]) -> Result<usize> {
        let mut state = self.lock();
        if !state
            .pending
            .iter()
            .any(|entry| entry.item.device_id.is_empty())
        {
            return Ok(0);
        }

        let mut targets: Vec<String> = Vec::new();
        for id in paired_device_ids {
            if !id.is_empty() && !targets.contains(id) {
                targets.push(id.clone());
            }
        }

        if targets.is_empty() {
            let count = state
                .pending
                .iter()
                .filter(|entry| entry.item.device_id.is_empty())
                .count();
            self.inner.remove(&mut state, Delivery::Cancelled, |item| {
                item.device_id.is_empty()
            })?;
            return Ok(count);
        }

        let mut migrated = 0usize;
        let mut next_pending = Vec::with_capacity(state.pending.len() + targets.len());
        for entry in state.pending.iter() {
            if !entry.item.device_id.is_empty() {
                next_pending.push(entry.clone());
                continue;
            }
            migrated += 1;
            if targets.len() == 1 {
                let mut item = entry.item.clone();
                item.device_id = targets[0].clone();
                next_pending.push(Pending::new(item));
            } else {
                let shared_blob = entry
                    .item
                    .uses_blob_copy()
                    .then(|| entry.item.payload_stem().to_owned());
                for (idx, dev_id) in targets.iter().enumerate() {
                    let mut item = entry.item.clone();
                    if idx > 0 {
                        item.id = new_id();
                    }
                    item.device_id = dev_id.clone();
                    item.blob_id = shared_blob.clone();
                    next_pending.push(Pending::new(item));
                }
            }
        }
        next_pending.sort_by_key(|entry| entry.item.created);
        self.inner
            .persist(next_pending.iter().map(|entry| &entry.item))?;
        state.pending = next_pending;
        for dev_id in &targets {
            state.bump_generation(dev_id);
        }
        self.inner.ready.notify_all();
        Ok(migrated)
    }

    pub(crate) fn migrate_device(&self, old_id: &str, new_id: &str) -> Result<()> {
        let mut state = self.lock();
        if state.pending.iter().any(|entry| entry.item.device_id == old_id) {
            let mut pending = state.pending.clone();
            for entry in pending.iter_mut().filter(|entry| entry.item.device_id == old_id) {
                entry.item.device_id = new_id.into();
            }
            self.inner.persist(pending.iter().map(|entry| &entry.item))?;
            state.pending = pending;
            self.inner.notify_ready(new_id);
        }
        for entry in state.staging.iter_mut().filter(|entry| entry.device_id == old_id) {
            entry.device_id = new_id.into();
        }
        state.bump_generation(old_id);
        state.bump_generation(new_id);
        self.inner.ready.notify_all();
        Ok(())
    }

    /// Delete all pending and staging outbox items (and unreferenced staged files) for a
    /// revoked/unpaired phone, abort any in-flight downloads, and wake parked long-polls at once.
    pub(crate) fn purge_device(&self, device_id: &str) -> Result<usize> {
        let mut state = self.lock();
        let mut count = 0usize;
        state.staging.retain(|entry| {
            if entry.device_id != device_id {
                return true;
            }
            count += 1;
            entry.cancelled.store(true, Ordering::Relaxed);
            let mut p = entry
                .ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.0 = Delivery::Cancelled;
            false
        });
        count += state
            .pending
            .iter()
            .filter(|entry| entry.item.device_id == device_id)
            .count();
        for entry in state.pending.iter().filter(|entry| entry.item.device_id == device_id) {
            entry.ticket.progress.lock().unwrap_or_else(|e| e.into_inner()).0 = Delivery::Cancelled;
        }
        let result = self.inner.remove(&mut state, Delivery::Cancelled, |item| {
            item.device_id == device_id
        });
        state.device_generations.remove(device_id);
        state.last_outbox_change.remove(device_id);
        state.revoked_epoch = state.revoked_epoch.wrapping_add(1);
        self.inner.ready.notify_all();
        result.map(|_| count)
    }

    /// Seed the initial shared-category cursor when ShelfSync is attached (does not wake listeners).
    pub(crate) fn set_shelf_cursor(&self, cursor: String) {
        let mut state = self.lock();
        if state.shelf_cursor.is_none() {
            state.shelf_cursor = Some(cursor);
        }
    }

    /// Record a change of shared categories or All from `ShelfSync` and wake parked Instant Receive listeners.
    pub(crate) fn notify_shelf_changed(&self, cursor: String) {
        let mut state = self.lock();
        if state.shelf_cursor.as_deref() == Some(cursor.as_str()) {
            return;
        }
        // The generation belongs to the older protocol, which knows nothing of what is only in All.
        let before = state.shelf_cursor.as_deref().and_then(|c| c.split('/').next());
        if before != cursor.split('/').next() {
            state.shelf_generation = state.shelf_generation.wrapping_add(1);
        }
        state.shelf_cursor = Some(cursor);
        state.last_shelf_change = Some(Instant::now());
        self.inner.ready.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn event_waiters(&self) -> usize {
        self.lock().event_devices.len()
    }

    /// Combined Instant Receive long-poll covering both per-device outbox enqueues and PC shared
    /// category changes, with trailing burst coalescing (150 ms trailing, 1 s max).
    /// A device listens once. A newer poll ends the older one, which can stay parked here long
    /// after the phone has changed its network or closed the app.
    pub(crate) fn event(
        &self,
        device: &str,
        after: Option<u64>,
        after_outbox: Option<u64>,
        since_shelf: Option<&str>,
        wait: Duration,
        is_active: impl Fn() -> bool,
    ) -> Option<EventReply> {
        let mut state = self.lock();
        if state.event_devices.len() >= EVENT_LIMIT && !state.event_devices.contains_key(device) {
            return None;
        }
        state.last_event_poll += 1;
        let poll = state.last_event_poll;
        if state.event_devices.insert(device.to_owned(), poll).is_some() {
            self.inner.ready.notify_all();
        }
        let replaced = |s: &State| s.event_devices.get(device) != Some(&poll);
        let start_revoked = state.revoked_epoch;
        let start_outbox_gen = state.outbox_generation_for(device);
        let start_shelf_gen = state.shelf_generation;
        let is_snapshot = after.is_none() && after_outbox.is_none() && since_shelf.is_none();

        let has_changed = |s: &State| -> bool {
            let outbox_changed = after_outbox.map_or_else(
                || after.is_some_and(|a| s.generation_for(device) != a),
                |a| s.generation_seed.wrapping_add(s.outbox_generation_for(device)) != a,
            );
            outbox_changed
                || since_shelf.is_some_and(|c| s.shelf_moved_since(c))
        };

        let already_changed = !is_snapshot && has_changed(&state);
        if !is_snapshot && !already_changed && !wait.is_zero() {
            let (s, _) = self
                .inner
                .ready
                .wait_timeout_while(state, wait, |s| {
                    !has_changed(s)
                        && !replaced(s)
                        && is_active()
                        && s.revoked_epoch == start_revoked
                        && !self.inner.stop.load(Ordering::Acquire)
                })
                .unwrap_or_else(|e| e.into_inner());
            state = s;
        }

        let changed_now = !is_snapshot
            && state.revoked_epoch == start_revoked
            && !self.inner.stop.load(Ordering::Acquire)
            && has_changed(&state);

        // Coalesce bursts (150 ms trailing quiet window, capped at 1 s from first wake)
        // so 50 rapid adds produce a single wake without extra threads.
        if changed_now && !wait.is_zero() {
            let hard_deadline = Instant::now() + COALESCE_MAX;
            loop {
                if replaced(&state)
                    || state.revoked_epoch != start_revoked
                    || self.inner.stop.load(Ordering::Acquire)
                {
                    break;
                }
                let Some(latest) = state.latest_change_at(device) else {
                    break;
                };
                let target = (latest + COALESCE_TRAILING).min(hard_deadline);
                let now = Instant::now();
                if now >= target {
                    break;
                }
                let (s, _) = self
                    .inner
                    .ready
                    .wait_timeout(state, target - now)
                    .unwrap_or_else(|e| e.into_inner());
                state = s;
            }
        }

        if replaced(&state) {
            return None;
        }
        state.event_devices.remove(device);

        let generation = state.generation_for(device);
        let outbox_generation = state.outbox_generation_for(device);
        let outbox_token = state.generation_seed.wrapping_add(outbox_generation);
        let shelf_cursor = state.shelf_cursor.clone();

        let (kind, kinds) = if !changed_now {
            ("none", Vec::new())
        } else {
            let mut outbox_changed = after_outbox
                .map_or(outbox_generation != start_outbox_gen, |a| a != outbox_token);
            let mut shelf_changed = since_shelf.map_or(
                state.shelf_generation != start_shelf_gen,
                |c| state.shelf_moved_since(c),
            );
            // If the change already occurred before we entered `event()` and `since_shelf` wasn't
            // supplied, attribute using the most recent plane timestamps / pending queue state.
            if !outbox_changed && !shelf_changed {
                match (
                    state.last_outbox_change.get(device).copied(),
                    state.last_shelf_change,
                ) {
                    (Some(oa), Some(sa)) => {
                        if oa >= sa {
                            outbox_changed = true;
                        }
                        if sa >= oa {
                            shelf_changed = true;
                        }
                    }
                    (Some(_), None) => outbox_changed = true,
                    (None, Some(_)) => shelf_changed = true,
                    (None, None) => {
                        if state.has_pending_for(device) {
                            outbox_changed = true;
                        } else if shelf_cursor.is_some() {
                            shelf_changed = true;
                        } else {
                            outbox_changed = true;
                        }
                    }
                }
            }
            match (outbox_changed, shelf_changed) {
                (true, true) => ("both", vec!["outbox", "shelf"]),
                (true, false) => ("outbox", vec!["outbox"]),
                (false, true) => ("shelf", vec!["shelf"]),
                (false, false) => ("none", Vec::new()),
            }
        };

        Some(EventReply {
            v: 1,
            generation: generation.to_string(),
            kind,
            kinds,
            outbox_generation: outbox_token.to_string(),
            shelf_cursor,
        })
    }

    pub(crate) fn enqueue_for(&self, device_ids: &[String], items: Vec<Outgoing>) -> Result<String> {
        self.enqueue_for_at(device_ids, items, now_secs())
    }

    fn enqueue_for_at(
        &self,
        device_ids: &[String],
        items: Vec<Outgoing>,
        created: u64,
    ) -> Result<String> {
        if items.is_empty() {
            bail!("Nothing to send");
        }
        let mut targets: Vec<String> = Vec::with_capacity(device_ids.len());
        for dev in device_ids {
            if !dev.is_empty() && !targets.contains(dev) {
                targets.push(dev.clone());
            }
        }
        if targets.is_empty() {
            bail!("Choose a device first");
        }

        // Expire stale items before enforcing per-device caps.
        let _ = self.sweep(now_secs());

        // Validate inputs and measure sizes synchronously (metadata only, zero file copies).
        let ref_threshold = self.inner.reference_threshold.load(Ordering::Relaxed);
        let mut needs_worker = false;
        #[cfg(feature = "shelf")]
        let mut private_bytes = 0u64;
        let mut added_bytes = 0u64;
        let added_count = items.len();

        struct Validated {
            payload: StagedPayload,
            kind: Kind,
            name: Option<String>,
            mime: Option<String>,
            size: u64,
        }

        let mut validated = Vec::with_capacity(items.len());
        for outgoing in items {
            match outgoing {
                #[cfg(feature = "shelf")]
                Outgoing::Private { bytes, file, link } => {
                    let size = bytes.len() as u64;
                    let file = file.or_else(|| {
                        (bytes.len() > INLINE_LIMIT).then(|| ("message.txt".into(), "text/plain".into()))
                    });
                    let (kind, name, mime) = match file {
                        Some((name, mime)) => (Kind::File, Some(crate::files::safe_name(&name)), Some(clean_mime(mime))),
                        None => (if link { Kind::Link } else { Kind::Text }, None, None),
                    };
                    needs_worker = true;
                    added_bytes = added_bytes.saturating_add(size);
                    private_bytes = private_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload: StagedPayload::Private {
                            kind,
                            data: PrivatePayload(Arc::new(bytes)),
                        },
                        kind,
                        name,
                        mime,
                        size,
                    });
                }
                Outgoing::File { path, name, mime } => {
                    let meta = fs::metadata(&path)?;
                    if !meta.is_file() {
                        bail!("This file can't be opened. Check that it's still there");
                    }
                    let size = meta.len();
                    let name = crate::files::safe_name(&name);
                    let mime = clean_mime(mime);
                    let payload = if size > ref_threshold && !is_temp_path(&path) {
                        StagedPayload::FileRef {
                            path,
                            mtime: mtime_secs(&meta),
                        }
                    } else {
                        StagedPayload::FileCopy { path }
                    };
                    needs_worker = true;
                    added_bytes = added_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload,
                        kind: Kind::File,
                        name: Some(name),
                        mime: Some(mime),
                        size,
                    });
                }
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                Outgoing::Png(bytes) => {
                    let size = bytes.len() as u64;
                    needs_worker = true;
                    added_bytes = added_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload: StagedPayload::Bytes(bytes),
                        kind: Kind::File,
                        name: Some("image.png".into()),
                        mime: Some("image/png".into()),
                        size,
                    });
                }
                Outgoing::Text(text) | Outgoing::Link(text) if text.len() > INLINE_LIMIT => {
                    let bytes = text.into_bytes();
                    let size = bytes.len() as u64;
                    needs_worker = true;
                    added_bytes = added_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload: StagedPayload::Bytes(bytes),
                        kind: Kind::File,
                        name: Some("message.txt".into()),
                        mime: Some("text/plain".into()),
                        size,
                    });
                }
                Outgoing::Text(text) => {
                    let size = text.len() as u64;
                    added_bytes = added_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload: StagedPayload::InlineText {
                            kind: Kind::Text,
                            text,
                        },
                        kind: Kind::Text,
                        name: None,
                        mime: None,
                        size,
                    });
                }
                Outgoing::Link(text) => {
                    let size = text.len() as u64;
                    added_bytes = added_bytes.saturating_add(size);
                    validated.push(Validated {
                        payload: StagedPayload::InlineText {
                            kind: Kind::Link,
                            text,
                        },
                        kind: Kind::Link,
                        name: None,
                        mime: None,
                        size,
                    });
                }
            }
        }

        let mut state = self.lock();
        if self.inner.stop.load(Ordering::Acquire) {
            bail!("Perch is closing. Send it again after the next start");
        }
        #[cfg(feature = "shelf")]
        if private_bytes > 0 {
            let pending_bytes = state.pending.iter().filter(|entry| entry.item.private.is_some())
                .map(|entry| entry.item.size).sum::<u64>();
            if pending_bytes.saturating_add(state.staging_memory).saturating_add(private_bytes)
                > MAX_PRIVATE_SEND_BYTES
            {
                bail!("More than 64 MB of protected items are waiting to be sent. Try again when some have arrived");
            }
        }
        let max_items = state.max_items_per_device;
        let max_bytes = state.max_bytes_per_device;
        for dev_id in &targets {
            let (cur_items, cur_bytes) = state.device_usage(dev_id);
            if cur_items.saturating_add(added_count) > max_items {
                bail!(
                    "{max_items} items are already waiting for this device. Try again when some have arrived"
                );
            }
            if added_bytes > max_bytes {
                bail!(
                    "This is too large. At most {} can be sent at once",
                    format_cap_bytes(max_bytes)
                );
            }
            if cur_bytes.saturating_add(added_bytes) > max_bytes {
                bail!(
                    "{} are already waiting for this device. Try again when some has arrived",
                    format_cap_bytes(max_bytes)
                );
            }
        }

        // Don't let inline sends overtake files still being prepared for the same phone.
        let follows_staging = state
            .staging
            .iter()
            .any(|entry| targets.contains(&entry.device_id));
        let batch_id = new_id();
        let batch_meta = (added_count > 1).then(|| {
            (batch_id.clone(), added_count as u32, added_bytes)
        });
        if !needs_worker && !follows_staging {
            let (item_batch_id, item_batch_total, item_batch_bytes) = match &batch_meta {
                Some((id, total, bytes)) => (Some(id.clone()), Some(*total), Some(*bytes)),
                None => (None, None, None),
            };
            let mut prepared = Vec::with_capacity(validated.len() * targets.len());
            for v in validated {
                let StagedPayload::InlineText { kind, text } = v.payload else {
                    unreachable!()
                };
                for dev_id in &targets {
                    prepared.push(Pending::new(Item {
                        id: new_id(),
                        device_id: dev_id.clone(),
                        blob_id: None,
                        source_path: None,
                        source_mtime: None,
                        sha256: None,
                        batch_id: item_batch_id.clone(),
                        batch_total: item_batch_total,
                        batch_bytes: item_batch_bytes,
                        kind,
                        name: None,
                        size: text.len() as u64,
                        mime: None,
                        text: Some(text.clone()),
                        private: None,
                        created,
                    }));
                }
            }
            let mut ordered: Vec<_> = state
                .pending
                .iter()
                .chain(&prepared)
                .map(|entry| &entry.item)
                .collect();
            ordered.sort_by_key(|item| item.created);
            self.inner.persist(ordered.into_iter())?;
            let tickets = prepared.iter().map(|entry| entry.ticket.clone()).collect();
            state.pending.append(&mut prepared);
            state.pending.sort_by_key(|entry| entry.item.created);
            Inner::trim_finished_batches(&mut state);
            state.batches.push_back(Batch {
                id: batch_id.clone(),
                tickets,
            });
            for dev_id in &targets {
                state.bump_generation(dev_id);
                self.inner.notify_ready(dev_id);
            }
            self.inner.ready.notify_all();
            return Ok(batch_id);
        }

        let memory = validated.iter()
            .filter(|v| match v.payload {
                StagedPayload::Bytes(_) | StagedPayload::InlineText { .. } => true,
                #[cfg(feature = "shelf")]
                StagedPayload::Private { .. } => true,
                _ => false,
            })
            .map(|v| v.size)
            .sum::<u64>();
        if state.staging_memory.saturating_add(memory) > MAX_STAGING_MEMORY {
            bail!("Perch is still preparing other items. Try again in a moment");
        }
        if state.jobs.len() >= MAX_STAGING_JOBS {
            bail!("Perch is still preparing other items. Try again in a moment");
        }

        let mut all_tickets = Vec::with_capacity(validated.len() * targets.len());
        let mut specs = Vec::with_capacity(validated.len());
        for v in validated {
            let mut spec_targets = Vec::with_capacity(targets.len());
            for dev_id in &targets {
                let id = new_id();
                let ticket = Ticket::new(id.clone(), v.size, Delivery::Staging);
                let cancelled = Arc::new(AtomicBool::new(false));
                state.staging.push(StagingEntry {
                    id: id.clone(),
                    device_id: dev_id.clone(),
                    kind: v.kind,
                    name: v.name.clone(),
                    size: v.size,
                    created,
                    ticket: ticket.clone(),
                    cancelled: cancelled.clone(),
                });
                all_tickets.push(ticket.clone());
                spec_targets.push((id, dev_id.clone(), ticket, cancelled));
            }
            specs.push(StagedSourceSpec {
                payload: v.payload,
                name: v.name,
                mime: v.mime,
                size: v.size,
                targets: spec_targets,
            });
        }
        Inner::trim_finished_batches(&mut state);
        state.batches.push_back(Batch {
            id: batch_id.clone(),
            tickets: all_tickets,
        });
        state.staging_memory += memory;
        state.jobs.push_back(StagingJob { memory, created, batch_meta, specs });
        let need_spawn = !state.worker_running;
        self.inner.worker_cv.notify_one();
        drop(state);
        if need_spawn {
            if let Err(err) = self.ensure_worker_started() {
                let mut state = self.lock();
                if let Some(job) = state.jobs.pop_back() {
                    state.staging_memory = state.staging_memory.saturating_sub(job.memory);
                    for spec in job.specs {
                        for (id, _, ticket, cancelled) in spec.targets {
                            cancelled.store(true, Ordering::Relaxed);
                            let mut p = ticket
                                .progress
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            p.0 = Delivery::Failed(cloudwind_shelf_core::plain_message(&err));
                            state.staging.retain(|entry| entry.id != id);
                        }
                    }
                }
                return Err(err);
            }
        }
        Ok(batch_id)
    }

    pub(crate) fn sweep(&self, now: u64) -> Result<()> {
        let mut state = self.lock();
        state.garbage.retain(|path| !delete_copy(path));
        self.inner.remove(&mut state, Delivery::Expired, |item| {
            now >= item.created.saturating_add(TTL)
        })?;
        Ok(())
    }

    pub(crate) fn ack(&self, device_id: &str, id: &str) -> Result<()> {
        self.sweep(now_secs())?;
        self.inner
            .remove(&mut self.lock(), Delivery::Delivered, |item| {
                item.id == id && item.device_id == device_id
            })?;
        Ok(())
    }

    pub(crate) fn cancel_item(&self, id: &str) -> Result<()> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        state.failed.retain(|failed| failed.id != id);
        state.staging.retain(|entry| {
            if entry.id != id {
                return true;
            }
            entry.cancelled.store(true, Ordering::Relaxed);
            let mut p = entry
                .ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.0 = Delivery::Cancelled;
            false
        });
        self.inner
            .remove(&mut state, Delivery::Cancelled, |item| item.id == id)?;
        Ok(())
    }

    pub(crate) fn progress(&self, id: &str) -> Option<SendProgress> {
        self.lock()
            .batches
            .iter()
            .find(|batch| batch.id == id)
            .map(Batch::progress)
    }

    pub(crate) fn cancel_batch(&self, id: &str) -> Result<bool> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        let Some(batch) = state.batches.iter().find(|batch| batch.id == id) else {
            return Ok(false);
        };
        let ids: HashSet<_> = batch
            .tickets
            .iter()
            .map(|ticket| ticket.id.clone())
            .collect();
        let mut cancelled_any = false;
        state.staging.retain(|entry| {
            if !ids.contains(&entry.id) {
                return true;
            }
            cancelled_any = true;
            entry.cancelled.store(true, Ordering::Relaxed);
            let mut p = entry
                .ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.0 = Delivery::Cancelled;
            false
        });
        let removed_pending = self
            .inner
            .remove(&mut state, Delivery::Cancelled, |item| {
                ids.contains(&item.id)
            })?;
        Ok(cancelled_any || removed_pending)
    }

    #[cfg(test)]
    pub(crate) fn list(&self, device_id: &str, wait: Duration) -> Result<Listing> {
        self.list_while_active(device_id, wait, || true)
    }

    pub(crate) fn list_while_active(
        &self,
        device_id: &str,
        wait: Duration,
        is_active: impl Fn() -> bool,
    ) -> Result<Listing> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        let start_revoked = state.revoked_epoch;
        if !wait.is_zero() && !state.has_pending_for(device_id) && state.waiters < POLL_LIMIT {
            state.waiters += 1;
            *state.waiter_devices.entry(device_id.to_owned()).or_insert(0) += 1;
            (state, _) = self
                .inner
                .ready
                .wait_timeout_while(state, wait, |s| {
                    !s.has_pending_for(device_id)
                        && is_active()
                        && s.revoked_epoch == start_revoked
                        && !self.inner.stop.load(Ordering::Acquire)
                })
                .unwrap_or_else(|e| e.into_inner());
            state.waiters -= 1;
            if let Some(count) = state.waiter_devices.get_mut(device_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.waiter_devices.remove(device_id);
                }
            }
        }
        let mut items = Vec::new();
        let mut tickets = Vec::new();
        for entry in state
            .pending
            .iter()
            .filter(|entry| entry.item.device_id == device_id)
            .take(LIST_LIMIT)
        {
            items.push(entry.item.wire());
            tickets.push((entry.item.kind, entry.item.size, entry.ticket.clone()));
        }
        Ok(Listing {
            v: 1,
            items,
            tickets,
        })
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        self.lock().waiters
    }

    pub(crate) fn summaries(&self) -> Result<Vec<Summary>> {
        self.sweep(now_secs())?;
        let state = self.lock();
        let mut out: Vec<Summary> = state
            .pending
            .iter()
            .map(|entry| {
                let (delivery, bytes) = entry
                    .ticket
                    .progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let is_sending = delivery == Delivery::Sending;
                Summary {
                    id: entry.item.id.clone(),
                    device_id: entry.item.device_id.clone(),
                    kind: entry.item.kind,
                    name: entry.item.name.clone(),
                    size: entry.item.size,
                    bytes_served: is_sending.then_some(bytes),
                    bytes_staged: None,
                    state: if is_sending { "sending" } else { "queued" },
                    error: None,
                    created: entry.item.created,
                }
            })
            .collect();
        for entry in &state.staging {
            if entry.cancelled.load(Ordering::Relaxed) {
                continue;
            }
            let (_, bytes) = entry
                .ticket
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            out.push(Summary {
                id: entry.id.clone(),
                device_id: entry.device_id.clone(),
                kind: entry.kind,
                name: entry.name.clone(),
                size: entry.size,
                bytes_served: None,
                bytes_staged: Some(bytes),
                state: "staging",
                error: None,
                created: entry.created,
            });
        }
        out.extend(state.failed.iter().cloned());
        Ok(out)
    }

    pub(crate) fn download(
        &self,
        device_id: &str,
        id: &str,
        range: Option<&str>,
    ) -> Result<Download> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        let Some(entry) = state
            .pending
            .iter()
            .find(|entry| entry.item.id == id && entry.item.device_id == device_id)
            .cloned()
        else {
            return Ok(Download::Missing);
        };
        let size = entry.item.size;
        let offset = match range {
            None => 0,
            Some(header) => match header
                .strip_prefix("bytes=")
                .and_then(|s| s.strip_suffix('-'))
            {
                Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                    match n.parse::<u64>() {
                        Ok(n) if n < size => n,
                        _ => return Ok(Download::Unsatisfiable(size)),
                    }
                }
                _ => return Ok(Download::Unsatisfiable(size)),
            },
        };
        let reader: Box<dyn Read + Send> = if let Some(payload) = &entry.item.private {
            let mut cursor = Cursor::new(payload.clone());
            cursor.set_position(offset);
            Box::new(cursor)
        } else if entry.item.kind == Kind::File {
            let file_path = match &entry.item.source_path {
                Some(src) => src.clone(),
                None => self.data_path(entry.item.payload_stem()),
            };
            let mut file = match File::open(&file_path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if entry.item.source_path.is_some() {
                        let _ = self.inner.remove(
                            &mut state,
                            Delivery::Failed("The file was moved or deleted before it could be sent".into()),
                            |item| item.id == id && item.device_id == device_id,
                        );
                    }
                    return Ok(Download::Missing);
                }
                Err(err) => return Err(err.into()),
            };
            if entry.item.source_path.is_some() {
                let meta = file.metadata()?;
                if meta.len() != size || mtime_secs(&meta) != entry.item.source_mtime {
                    let _ = self.inner.remove(
                        &mut state,
                        Delivery::Failed("The file changed while it was being sent. Send it again".into()),
                        |item| item.id == id && item.device_id == device_id,
                    );
                    return Ok(Download::Missing);
                }
            }
            file.seek(SeekFrom::Start(offset))?;
            Box::new(file.take(size - offset))
        } else {
            let mut text = Cursor::new(entry.item.text.clone().unwrap_or_default().into_bytes());
            text.set_position(offset);
            Box::new(text)
        };
        let ticket = entry.ticket.clone();
        let mime = entry
            .item
            .mime
            .clone()
            .unwrap_or_else(|| "text/plain; charset=utf-8".into());
        let sha256 = entry.item.sha256.clone();
        drop(state);
        ticket.served(offset);
        let ready = self
            .inner
            .ready_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let body = DownloadReader {
            reader,
            ticket,
            offset,
            ready: ready.map(|hook| (hook, device_id.to_owned())),
        };
        Ok(Download::Body {
            body,
            size,
            offset,
            mime,
            sha256,
        })
    }
}

fn format_cap_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) struct DownloadReader {
    reader: Box<dyn Read + Send>,
    ticket: Arc<Ticket>,
    offset: u64,
    /// Wakes the phone again if it lost the connection halfway and has gone to sleep.
    ready: Option<(ReadyHook, String)>,
}

impl Drop for DownloadReader {
    fn drop(&mut self) {
        if let Some((hook, device)) = self.ready.take() {
            if self.ticket.broke_off(self.offset) {
                hook(&device);
            }
        }
    }
}

impl Read for DownloadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let delivery = self
            .ticket
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone();
        if matches!(
            delivery,
            Delivery::Cancelled | Delivery::Expired | Delivery::Failed(_)
        ) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Phone send ended",
            ));
        }
        let n = self.reader.read(buf)?;
        self.offset += n as u64;
        self.ticket.served(self.offset);
        Ok(n)
    }
}

pub(crate) enum Download {
    Missing,
    Unsatisfiable(u64),
    Body {
        body: DownloadReader,
        size: u64,
        offset: u64,
        mime: String,
        sha256: Option<String>,
    },
}

#[cfg(feature = "shelf")]
pub(crate) struct PushItem {
    pub(crate) id: String,
    pub(crate) is_file: bool,
    pub(crate) is_link: bool,
    pub(crate) name: Option<String>,
    pub(crate) size: u64,
    pub(crate) text: Option<String>,
    pub(crate) sha256: Option<String>,
    pub(crate) batch_id: Option<String>,
    pub(crate) batch_total: Option<u32>,
    pub(crate) batch_bytes: Option<u64>,
    ticket: Arc<Ticket>,
}

#[cfg(feature = "shelf")]
impl PushItem {
    pub(crate) fn mark_inline_served(&self) {
        if !self.is_file {
            self.ticket.served(self.size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{thread, time::Instant};

    fn file(path: &Path, name: &str) -> Outgoing {
        Outgoing::File {
            path: path.to_owned(),
            name: name.into(),
            mime: "image/jpeg".into(),
        }
    }

    fn dev(id: &str) -> Vec<String> {
        vec![id.to_owned()]
    }

    fn sha_hex(bytes: &[u8]) -> String {
        hex_lower(&Sha256::digest(bytes))
    }

    #[test]
    fn copies_survive_source_deletion_and_restart_and_expire_at_seven_days() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let created = now_secs();
        let outbox = Outbox::open(dir.path()).unwrap();
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![file(&path, "photo.jpg")], created)
            .unwrap();
        outbox.wait_staging_idle();
        let id = outbox.list("dev-a", Duration::ZERO).unwrap().items[0]
            .id
            .clone();
        let copy = outbox.data_path(&id);
        fs::remove_file(path).unwrap();
        drop(outbox);

        // Simulate a crash after a payload copy but before its manifest commit.
        let orphan = copy.with_file_name(format!("{}.data", "0".repeat(32)));
        fs::write(&orphan, b"orphan").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert!(!orphan.exists());
        outbox.sweep(created + TTL - 1).unwrap();
        let Download::Body { mut body, sha256, .. } = outbox.download("dev-a", &id, None).unwrap()
        else {
            panic!("queued copy should survive");
        };
        assert_eq!(sha256.as_deref(), Some(sha_hex(b"photo").as_str()));
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"photo");
        drop(body);
        outbox.sweep(created + TTL).unwrap();
        assert!(!copy.exists());
        assert!(matches!(
            outbox.download("dev-a", &id, None).unwrap(),
            Download::Missing
        ));
        assert!(Outbox::open(dir.path())
            .unwrap()
            .list("dev-a", Duration::ZERO)
            .unwrap()
            .items
            .is_empty());
    }

    #[test]
    fn a_download_that_breaks_off_wakes_the_phone_while_it_gets_further() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"a long photo").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        outbox.enqueue_for(&dev("dev-a"), vec![file(&path, "a.jpg")]).unwrap();
        outbox.wait_staging_idle();
        let id = outbox.list("dev-a", Duration::ZERO).unwrap().items[0].id.clone();
        let woken = Arc::new(Mutex::new(Vec::new()));
        let sink = woken.clone();
        outbox.set_ready_hook(Some(Arc::new(move |dev: &str| sink.lock().unwrap().push(dev.to_owned()))));
        let read = |range: Option<&str>, bytes: usize| {
            let Download::Body { mut body, .. } = outbox.download("dev-a", &id, range).unwrap() else {
                panic!("queued copy should be readable");
            };
            body.read_exact(&mut vec![0; bytes]).unwrap();
        };
        read(None, 4);
        assert_eq!(*woken.lock().unwrap(), ["dev-a"]);
        read(None, 4);
        assert_eq!(woken.lock().unwrap().len(), 1, "no further than before");
        read(Some("bytes=4-"), 3);
        assert_eq!(woken.lock().unwrap().len(), 2);
        read(Some("bytes=7-"), 5);
        assert_eq!(woken.lock().unwrap().len(), 2, "complete");
    }

    #[test]
    fn cancellation_ack_and_expiry_are_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let batch = outbox
            .enqueue_for(&dev("dev-a"), vec![file(&path, "a.jpg"), file(&path, "b.jpg")])
            .unwrap();
        outbox.wait_staging_idle();
        let list = outbox.list("dev-a", Duration::ZERO).unwrap();
        let [a, b] = list.items.as_slice() else {
            panic!("two items expected")
        };
        outbox.ack("dev-a", &a.id).unwrap();
        outbox.ack("dev-a", &a.id).unwrap();
        assert!(!outbox.data_path(&a.id).exists());
        assert_eq!(outbox.progress(&batch).unwrap().items_done, 1);
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Queued);
        let Download::Body { mut body, .. } = outbox.download("dev-a", &b.id, None).unwrap() else {
            panic!("queued copy should be readable");
        };
        let mut first_byte = [0; 1];
        body.read_exact(&mut first_byte).unwrap();
        assert!(outbox.cancel_batch(&batch).unwrap());
        assert!(!outbox.cancel_batch(&batch).unwrap());
        assert_eq!(
            body.read(&mut first_byte).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        drop(body);
        outbox.sweep(now_secs()).unwrap();
        assert!(!outbox.data_path(&b.id).exists());
        outbox.ack("dev-a", &b.id).unwrap();
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Cancelled);
        assert!(matches!(
            outbox.download("dev-a", &b.id, None).unwrap(),
            Download::Missing
        ));

        let now = now_secs();
        let batch = outbox
            .enqueue_for_at(&dev("dev-a"), vec![Outgoing::Text("test".into())], now)
            .unwrap();
        outbox.sweep(now + TTL).unwrap();
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Expired);
    }

    #[test]
    fn enqueue_is_all_or_nothing_if_a_file_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert!(outbox
            .enqueue_for(
                &dev("dev-a"),
                vec![
                    file(&path, "ok.jpg"),
                    file(&dir.path().join("missing"), "gone.jpg")
                ],
            )
            .is_err());
        outbox.wait_staging_idle();
        assert_eq!(fs::read_dir(&outbox.inner.dir).unwrap().count(), 0);
        assert!(outbox.list("dev-a", Duration::ZERO).unwrap().items.is_empty());
    }

    #[test]
    fn offline_queue_keeps_file_and_inline_order_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::write(&source, b"first").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let device = dev("dev-a");
        let now = now_secs();
        let first = outbox
            .enqueue_for_at(&device, vec![file(&source, "first.txt")], now)
            .unwrap();
        let second = outbox
            .enqueue_for_at(&device, vec![Outgoing::Text("second".into())], now)
            .unwrap();
        outbox.wait_staging_idle();
        assert_eq!(outbox.progress(&first).unwrap().state, SendState::Queued);
        assert_eq!(outbox.progress(&second).unwrap().state, SendState::Queued);
        // An interrupted fetch without an acknowledgement remains retryable.
        let listing = outbox.list("dev-a", Duration::ZERO).unwrap();
        let [first, second] = listing.items.as_slice() else {
            panic!("two queued items")
        };
        assert_eq!(first.name.as_deref(), Some("first.txt"));
        assert_eq!(second.text.as_deref(), Some("second"));
        let ids = [first.id.clone(), second.id.clone()];
        drop(outbox);
        let outbox = Outbox::open(dir.path()).unwrap();
        let retry = outbox.list("dev-a", Duration::ZERO).unwrap();
        assert_eq!(
            retry.items.iter().map(|item| &item.id).collect::<Vec<_>>(),
            ids.iter().collect::<Vec<_>>()
        );
        for id in ids {
            outbox.ack("dev-a", &id).unwrap();
        }
        assert!(outbox
            .list("dev-a", Duration::ZERO)
            .unwrap()
            .items
            .is_empty());
    }

    #[test]
    fn wire_shape_order_limit_and_utf8_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        fs::write(&path, b"123").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let now = now_secs();
        let batch_id = outbox
            .enqueue_for_at(
                &dev("dev-a"),
                vec![
                    Outgoing::Text("å🙂".into()),
                    Outgoing::Link("https://example.com".into()),
                ],
                now,
            )
            .unwrap();
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![file(&path, "a/with\\bad\tname.jpg")], now - 1)
            .unwrap();
        let large = "å".repeat(INLINE_LIMIT / 2 + 1);
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![Outgoing::Text(large.clone())], now)
            .unwrap();
        outbox.wait_staging_idle();
        let listing = outbox.list("dev-a", Duration::ZERO).unwrap();
        let [photo, text, link, message] = listing.items.as_slice() else {
            panic!("four items expected")
        };
        assert!(listing.items.iter().all(|p| valid_id(&p.id)));
        assert_eq!(
            serde_json::to_value(&listing).unwrap(),
            json!({
                "v": 1, "items": [
                    {"id": photo.id, "kind": "file", "name": "bad_name.jpg", "size": 3, "mime": "image/jpeg", "text": null, "sha256": sha_hex(b"123"), "created": now - 1},
                    {"id": text.id, "kind": "text", "name": null, "size": 6, "mime": null, "text": "å🙂", "created": now, "batch_id": batch_id, "batch_total": 2, "batch_bytes": 25},
                    {"id": link.id, "kind": "link", "name": null, "size": 19, "mime": null, "text": "https://example.com", "created": now, "batch_id": batch_id, "batch_total": 2, "batch_bytes": 25},
                    {"id": message.id, "kind": "file", "name": "message.txt", "size": large.len(), "mime": "text/plain", "text": null, "sha256": sha_hex(large.as_bytes()), "created": now}
                ]
            })
        );
        assert_eq!(
            fs::read(outbox.data_path(&message.id)).unwrap(),
            large.as_bytes()
        );
        outbox
            .enqueue_for_at(
                &dev("dev-a"),
                (0..100).map(|i| Outgoing::Text(i.to_string())).collect(),
                now,
            )
            .unwrap();
        let listing = outbox.list("dev-a", Duration::ZERO).unwrap();
        assert_eq!(listing.items.len(), 100);
        assert_eq!(
            listing.items.last().unwrap().text.as_deref(),
            Some("95")
        );
    }

    #[test]
    fn phone_presence_uses_last_authenticated_checkin() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert_eq!(outbox.phone_at(100), None);
        outbox.record_seen(100);
        assert_eq!(outbox.phone_at(189), Some(true));
        assert_eq!(outbox.phone_at(190), Some(false));
        outbox.record_seen(220);
        assert_eq!(outbox.phone_at(220), Some(true));
        assert_eq!(Outbox::open(dir.path()).unwrap().phone_at(220), Some(false));
    }

    #[test]
    fn empty_poll_times_out_and_enqueue_wakes_a_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Arc::new(Outbox::open(dir.path()).unwrap());
        let wait = Duration::from_millis(45);
        let start = Instant::now();
        assert!(outbox.list("dev-a", wait).unwrap().items.is_empty());
        assert!(start.elapsed() >= wait);

        let thread = {
            let outbox = outbox.clone();
            thread::spawn(move || outbox.list("dev-a", Duration::from_secs(5)).unwrap())
        };
        let start = Instant::now();
        while outbox.waiters() != 1 {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        // Enqueue for another device must NOT wake dev-a's list or give it dev-b's item.
        outbox
            .enqueue_for(&dev("dev-b"), vec![Outgoing::Text("for-b".into())])
            .unwrap();
        outbox
            .enqueue_for(&dev("dev-a"), vec![Outgoing::Text("wake".into())])
            .unwrap();
        let listing = thread.join().unwrap();
        assert_eq!(listing.items.len(), 1);
        assert_eq!(listing.items[0].text.as_deref(), Some("wake"));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(outbox.waiters(), 0);
    }

    #[test]
    fn per_device_isolation_fanout_and_purge_on_unpair() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.bin");
        fs::write(&path, b"fanout-bytes").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();

        let targets = vec!["dev-a".to_string(), "dev-b".to_string()];
        let batch = outbox
            .enqueue_for(&targets, vec![file(&path, "shared.bin")])
            .unwrap();
        outbox.wait_staging_idle();

        let list_a = outbox.list("dev-a", Duration::ZERO).unwrap();
        let list_b = outbox.list("dev-b", Duration::ZERO).unwrap();
        assert_eq!(list_a.items.len(), 1);
        assert_eq!(list_b.items.len(), 1);
        let id_a = list_a.items[0].id.clone();
        let id_b = list_b.items[0].id.clone();
        assert_ne!(id_a, id_b);

        // Only ONE .data blob should exist on disk for both phones.
        let data_files: Vec<_> = fs::read_dir(&outbox.inner.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
            .collect();
        assert_eq!(data_files.len(), 1);

        // Phone A cannot download or ack Phone B's item.
        assert!(matches!(
            outbox.download("dev-a", &id_b, None).unwrap(),
            Download::Missing
        ));
        outbox.ack("dev-a", &id_b).unwrap();
        assert_eq!(outbox.list("dev-b", Duration::ZERO).unwrap().items.len(), 1);

        // Phone A acks its own item: blob must STAY on disk for Phone B.
        outbox.ack("dev-a", &id_a).unwrap();
        assert!(outbox.list("dev-a", Duration::ZERO).unwrap().items.is_empty());
        assert_eq!(outbox.progress(&batch).unwrap().items_done, 1);
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Queued);

        let Download::Body { mut body, .. } = outbox.download("dev-b", &id_b, None).unwrap() else {
            panic!("Phone B should still be able to download shared blob after Phone A acks");
        };
        let mut got = Vec::new();
        body.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"fanout-bytes");
        drop(body);

        // Unpairing/purging Phone B deletes its item and removes the shared .data blob.
        assert_eq!(outbox.purge_device("dev-b").unwrap(), 1);
        assert!(outbox.list("dev-b", Duration::ZERO).unwrap().items.is_empty());
        let data_files_after: Vec<_> = fs::read_dir(&outbox.inner.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
            .collect();
        assert!(data_files_after.is_empty());
    }

    #[test]
    fn migrates_legacy_unassigned_items_for_zero_one_and_multiple_phones() {
        let now = now_secs();
        let legacy_id = "1".repeat(32);
        let write_legacy = |root: &Path| {
            let dir = root.join("outbox");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{legacy_id}.data")), b"legacy-payload").unwrap();
            let manifest = json!([{
                "id": legacy_id,
                "kind": "file",
                "name": "old.bin",
                "size": 14,
                "mime": "application/octet-stream",
                "text": null,
                "created": now
            }]);
            fs::write(dir.join("queue.json"), manifest.to_string()).unwrap();
        };

        // Case 0: zero paired phones -> deletes legacy item and staged file so nothing leaks.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            assert_eq!(outbox.migrate_legacy_items(&[]).unwrap(), 1);
            assert!(outbox.summaries().unwrap().is_empty());
            assert!(!outbox.data_path(&legacy_id).exists());
        }

        // Case 1: one paired phone -> assigns in place keeping original ID and blob.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            assert_eq!(outbox.migrate_legacy_items(&dev("dev-only")).unwrap(), 1);
            let list = outbox.list("dev-only", Duration::ZERO).unwrap();
            assert_eq!(list.items.len(), 1);
            assert_eq!(list.items[0].id, legacy_id);
            let Download::Body { mut body, .. } =
                outbox.download("dev-only", &legacy_id, None).unwrap()
            else {
                panic!("migrated item should be downloadable");
            };
            let mut got = Vec::new();
            body.read_to_end(&mut got).unwrap();
            assert_eq!(got, b"legacy-payload");
        }

        // Case 2: multiple paired phones -> fans out to all phones sharing the original blob.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            let ids = vec!["dev-1".to_string(), "dev-2".to_string()];
            assert_eq!(outbox.migrate_legacy_items(&ids).unwrap(), 1);
            let l1 = outbox.list("dev-1", Duration::ZERO).unwrap();
            let l2 = outbox.list("dev-2", Duration::ZERO).unwrap();
            assert_eq!(l1.items.len(), 1);
            assert_eq!(l2.items.len(), 1);
            assert_ne!(l1.items[0].id, l2.items[0].id);
            outbox.ack("dev-1", &l1.items[0].id).unwrap();
            let Download::Body { mut body, .. } =
                outbox.download("dev-2", &l2.items[0].id, None).unwrap()
            else {
                panic!("second phone should still download after first acks");
            };
            let mut got = Vec::new();
            body.read_to_end(&mut got).unwrap();
            assert_eq!(got, b"legacy-payload");
            drop(body);
            outbox.ack("dev-2", &l2.items[0].id).unwrap();
            assert!(!outbox.data_path(&legacy_id).exists());
        }
    }

    #[test]
    fn enforces_per_device_item_and_byte_caps_with_clear_errors() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();

        // 1. Item cap (200 items per device): 200 succeed, 201st fails with clear message,
        //    while another device still has its own 200-item quota.
        let batch_200: Vec<Outgoing> = (0..MAX_ITEMS_PER_DEVICE)
            .map(|i| Outgoing::Text(format!("m{i}")))
            .collect();
        outbox.enqueue_for(&dev("dev-a"), batch_200).unwrap();
        let err = outbox
            .enqueue_for(&dev("dev-a"), vec![Outgoing::Text("overflow".into())])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("200 items are already waiting"),
            "unexpected cap error: {err}"
        );
        // Independent per-device cap: dev-b can still enqueue.
        outbox
            .enqueue_for(&dev("dev-b"), vec![Outgoing::Text("ok-for-b".into())])
            .unwrap();

        // 2. Byte cap enforcement (using a lowered test cap to avoid writing 2 GiB on disk).
        outbox.set_caps(MAX_ITEMS_PER_DEVICE, 1024);
        let big = dir.path().join("big.bin");
        fs::write(&big, vec![1u8; 600]).unwrap();
        outbox
            .enqueue_for(&dev("dev-c"), vec![file(&big, "big1.bin")])
            .unwrap();
        // Even while big1 is staging or queued, adding another 600 bytes exceeds 1024 B!
        let err = outbox
            .enqueue_for(&dev("dev-c"), vec![file(&big, "big2.bin")])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("1024 B are already waiting"),
            "unexpected byte cap error: {err}"
        );
        outbox.wait_staging_idle();
    }

    #[test]
    fn references_large_non_temp_files_without_copying_and_detects_source_mutation() {
        // Place the source outside std::env::temp_dir() so is_temp_path() returns false.
        let cwd_tmp = std::env::current_dir().unwrap().join("target").join("outbox-ref-test");
        let _ = fs::remove_dir_all(&cwd_tmp);
        fs::create_dir_all(&cwd_tmp).unwrap();
        struct CleanDir(PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _clean = CleanDir(cwd_tmp.clone());

        let state_dir = cwd_tmp.join("state");
        let source = cwd_tmp.join("movie.bin");
        let payload: Vec<u8> = (0..128_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &payload).unwrap();

        let outbox = Outbox::open(&state_dir).unwrap();
        outbox.set_reference_threshold(1024); // lower threshold for unit test
        let batch = outbox
            .enqueue_for(&dev("dev-a"), vec![file(&source, "movie.bin")])
            .unwrap();
        outbox.wait_staging_idle();

        // Zero .data copies created in state/outbox/!
        let data_files: Vec<_> = fs::read_dir(&outbox.inner.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
            .collect();
        assert!(data_files.is_empty(), "large non-temp file should be referenced, not copied");

        let list = outbox.list("dev-a", Duration::ZERO).unwrap();
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].sha256.as_deref(), Some(sha_hex(&payload).as_str()));
        let id = list.items[0].id.clone();

        // Downloads cleanly directly from source path.
        let Download::Body { mut body, .. } = outbox.download("dev-a", &id, None).unwrap() else {
            panic!("referenced file should be downloadable");
        };
        let mut got = Vec::new();
        body.read_to_end(&mut got).unwrap();
        assert_eq!(got, payload);
        drop(body);

        // If the original file changes size before a subsequent download, refuse to serve corrupted bytes.
        fs::write(&source, b"mutated").unwrap();
        assert!(matches!(
            outbox.download("dev-a", &id, None).unwrap(),
            Download::Missing
        ));
        assert!(matches!(
            outbox.progress(&batch).unwrap().state,
            SendState::Failed(_)
        ));
        // The desktop app still lists it, with the reason, until it is dismissed.
        let listed = outbox.summaries().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, "failed");
        assert!(listed[0].error.as_ref().unwrap().contains("changed"));
        outbox.cancel_item(&id).unwrap();
        assert!(outbox.summaries().unwrap().is_empty());
    }

    #[test]
    fn shutdown_joins_worker_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        outbox.shutdown();
        // Enqueue after shutdown fails cleanly without hanging.
        assert!(outbox
            .enqueue_for(&dev("dev-a"), vec![Outgoing::Text("after".into())])
            .is_err());
    }

    #[test]
    fn lazy_worker_spawns_on_demand_exits_when_idle_and_respawns() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        outbox.set_worker_idle_exit(Duration::from_millis(40));

        assert!(!outbox.worker_is_running());

        // Inline text bypasses the staging worker completely.
        outbox
            .enqueue_for(&dev("dev-a"), vec![Outgoing::Text("hello".into())])
            .unwrap();
        assert!(!outbox.worker_is_running());

        // Staging a file spawns the worker and completes the job.
        let f1 = dir.path().join("first.bin");
        fs::write(&f1, b"first payload").unwrap();
        outbox
            .enqueue_for(
                &dev("dev-a"),
                vec![Outgoing::File {
                    path: f1,
                    name: "first.bin".into(),
                    mime: "application/octet-stream".into(),
                }],
            )
            .unwrap();
        outbox.wait_staging_idle();
        assert_eq!(outbox.list("dev-a", Duration::ZERO).unwrap().items.len(), 2);

        // Once idle past worker_idle_exit, the worker exits and frees its buffer/stack.
        let deadline = Instant::now() + Duration::from_secs(2);
        while outbox.worker_is_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !outbox.worker_is_running(),
            "staging worker should exit after idle timeout"
        );

        // A subsequent file cleanly joins the old handle and respawns the worker.
        let f2 = dir.path().join("second.bin");
        fs::write(&f2, b"second payload").unwrap();
        outbox
            .enqueue_for(
                &dev("dev-a"),
                vec![Outgoing::File {
                    path: f2,
                    name: "second.bin".into(),
                    mime: "application/octet-stream".into(),
                }],
            )
            .unwrap();
        outbox.wait_staging_idle();
        assert_eq!(outbox.list("dev-a", Duration::ZERO).unwrap().items.len(), 3);
        outbox.shutdown();
    }

    #[test]
    fn event_does_not_spin_when_since_shelf_sent_without_shelf_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let snap = outbox
            .event("dev-a", None, None, None, Duration::ZERO, || true)
            .unwrap();
        assert!(snap.shelf_cursor.is_none());
        let outbox_gen: u64 = snap.outbox_generation.parse().unwrap();

        let started = Instant::now();
        let reply = outbox
            .event(
                "dev-a",
                None,
                Some(outbox_gen),
                Some("stale.42"),
                Duration::from_millis(80),
                || true,
            )
            .unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(60),
            "should wait until timeout instead of spinning when shelf_cursor is unavailable"
        );
        assert_eq!(reply.kind, "none");
        assert!(reply.kinds.is_empty());
        assert!(reply.shelf_cursor.is_none());
    }
}
