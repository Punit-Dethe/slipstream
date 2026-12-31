//! Computer-to-computer Quick Send receiver (`outbox_ready`) and one-way firewall push fallback.
//!
//! - Pull (normal path): at most one short-lived worker thread per peer lists `/lan/v1/outbox`,
//!   downloads files through `peer::receive::receive_blob_part` (resumable, size- and SHA-256-checked),
//!   stores items through the exact same `Lan` + `DropStore` + `SqliteStore` Quick Send path as phones,
//!   and acknowledges `/lan/v1/outbox/<id>/ack` only after durable storage.
//! - Push (one-way firewall): when the receiver cannot dial us (no parked feed listener) and we hold
//!   an outbound `PeerConn` to it, a short-lived worker pushes waiting outbox items via
//!   `POST /lan/v1/quick` and `PUT /lan/v1/file/<sha256>?delivery=quick` with `client_id = <outbox id>`,
//!   acknowledging each item locally only after `200`.
//! - Deduplication: both paths share `(device_id = "peer:<sender_id>", client_id = <outbox id>)`
//!   in `Lan`'s flight lock, `quick_ids.json` receipt store, and `IncomingBatchTracker`, so lost
//!   acknowledgements and racing pull/push paths always produce exactly one item.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use serde::Deserialize;
use serde_json::json;

use super::{
    feed::{local_error, lock, protocol_error, read_json, valid_hex, ReadFn, BLOB_IDLE, JSON_LIMIT},
    receive::{receive_blob_part, BlobPart},
    PeerBody, PeerConn, PeerError,
};
use crate::{
    incoming_batch::valid_batch_id,
    lan::{percent_encode_header, Lan, PutBatchMeta, QuickTextReceived, Received},
    outbox::{Download, Outbox, PushItem},
};

const LIST_IDLE: Duration = Duration::from_secs(15);
const ACK_IDLE: Duration = Duration::from_secs(10);
const PUSH_DELAY: Duration = Duration::from_secs(2);
const BUSY_BACKOFF: Duration = Duration::from_millis(60);
const MAX_BUSY_RETRIES: usize = 12;
const MAX_PUSH_ITEM_ATTEMPTS: usize = 8;
const MAX_PUSH_HASH_RETRIES: usize = 2;
const MAX_PUSH_OFFLINE_RETRIES: usize = 3;
const MAX_PULL_OFFLINE_RETRIES: usize = 2;
const MAX_INLINE_FALLBACK_BYTES: u64 = cloudwind_shelf_core::DEFAULT_MAX_TEXT_BYTES as u64;
const LIST_PAGE_LIMIT: usize = 100;

#[derive(Deserialize)]
struct OutboxListing {
    v: u8,
    #[serde(default)]
    items: Vec<OutboxWireItem>,
}

#[derive(Deserialize)]
struct OutboxWireItem {
    id: String,
    kind: String,
    #[serde(default)]
    name: Option<String>,
    size: u64,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    batch_id: Option<String>,
    #[serde(default)]
    batch_total: Option<u32>,
    #[serde(default)]
    batch_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct HaveReply {
    #[serde(default)]
    have: Option<u64>,
}

struct PullSlot {
    running: bool,
    dirty: bool,
    conn: Option<Arc<dyn PeerConn>>,
}

struct PushSlot {
    running: bool,
    dirty: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PullOutcome {
    /// Remote outbox is empty or every waiting item was handled cleanly.
    Done { stored_or_acked: usize },
    /// Local storage refused writes (for example disk full); nothing unstored was acknowledged.
    StorageError,
}

pub(crate) struct PeerQuickSend {
    lan: Arc<Lan>,
    outbox: Arc<Outbox>,
    has_listener: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    push_delay: Duration,
    stopping: AtomicBool,
    active_conns: Mutex<HashMap<String, Arc<dyn PeerConn>>>,
    pulls: Mutex<HashMap<String, PullSlot>>,
    pushes: Mutex<HashMap<String, PushSlot>>,
}

impl PeerQuickSend {
    #[cfg(test)]
    pub(crate) fn transfers_idle(&self) -> bool {
        let pulling = lock(&self.pulls).values().any(|slot| slot.running);
        let pushing = lock(&self.pushes).values().any(|slot| slot.running);
        !pulling && !pushing
    }

    pub(crate) fn new(
        lan: Arc<Lan>,
        outbox: Arc<Outbox>,
        has_listener: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_push_delay(lan, outbox, has_listener, PUSH_DELAY)
    }

    pub(crate) fn with_push_delay(
        lan: Arc<Lan>,
        outbox: Arc<Outbox>,
        has_listener: impl Fn(&str) -> bool + Send + Sync + 'static,
        push_delay: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            lan,
            outbox,
            has_listener: Arc::new(has_listener),
            push_delay,
            stopping: AtomicBool::new(false),
            active_conns: Mutex::default(),
            pulls: Mutex::default(),
            pushes: Mutex::default(),
        })
    }

    /// Wake the per-peer Quick Send pull worker (`PeerConn::outbox_ready()`).
    /// At most one short-lived worker thread runs at a time for each computer.
    pub(crate) fn wake_pull(self: &Arc<Self>, conn: Arc<dyn PeerConn>) {
        if self.stopping.load(Ordering::Acquire) || conn.stopped() {
            return;
        }
        let peer_id = conn.peer().id;
        if !valid_hex(&peer_id, 64) {
            return;
        }
        let spawn = {
            let mut pulls = lock(&self.pulls);
            let slot = pulls.entry(peer_id.clone()).or_insert_with(|| PullSlot {
                running: false,
                dirty: false,
                conn: None,
            });
            slot.conn = Some(conn);
            if slot.running {
                slot.dirty = true;
                false
            } else {
                slot.running = true;
                slot.dirty = false;
                true
            }
        };
        if !spawn {
            return;
        }
        let this = Arc::clone(self);
        let id = peer_id.clone();
        if thread::Builder::new()
            .name("peer-quick-pull".into())
            .stack_size(256 * 1024)
            .spawn(move || this.pull_worker(id))
            .is_err()
        {
            let mut pulls = lock(&self.pulls);
            pulls.remove(&peer_id);
        }
    }

    /// Called once after each outbound `(re)connect`: checks the remote outbox once and registers
    /// the connection for one-way push fallback if items wait locally for this peer.
    pub(crate) fn on_connected(self: &Arc<Self>, conn: Arc<dyn PeerConn>) {
        if self.stopping.load(Ordering::Acquire) || conn.stopped() {
            return;
        }
        let peer_id = conn.peer().id;
        if !valid_hex(&peer_id, 64) {
            return;
        }
        lock(&self.active_conns).insert(peer_id.clone(), Arc::clone(&conn));
        self.wake_pull(conn);
        if self.outbox.has_pending_for(&peer_device_id(&peer_id)) {
            self.wake_push(&peer_id);
        }
    }

    /// Remove `conn` from active push connections when the link attempt ends.
    pub(crate) fn on_disconnected(&self, peer_id: &str, conn: &Arc<dyn PeerConn>) {
        let mut active = lock(&self.active_conns);
        if active
            .get(peer_id)
            .is_some_and(|current| Arc::ptr_eq(current, conn))
        {
            active.remove(peer_id);
        }
    }

    /// Called when the local `Outbox` commits ready items for `device_id`.
    /// Must stay cheap and non-blocking (called under the outbox lock).
    pub(crate) fn on_outbox_ready(self: &Arc<Self>, device_id: &str) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let Some(peer_id) = device_id.strip_prefix("peer:") else {
            return;
        };
        if !valid_hex(peer_id, 64) {
            return;
        }
        if !lock(&self.active_conns).contains_key(peer_id) {
            return;
        }
        self.wake_push(peer_id);
    }

    /// Forget all Quick Send receiver state for an unpaired or removed computer.
    pub(crate) fn forget(&self, peer_id: &str) {
        if !valid_hex(peer_id, 64) {
            return;
        }
        lock(&self.active_conns).remove(peer_id);
        let dir = self.part_dir(peer_id);
        let _ = fs::remove_dir_all(&dir);
        self.lan.revoke_incoming_batches(&peer_device_id(peer_id));
    }

    /// Stop spawning workers and drop cached connections during agent shutdown.
    pub(crate) fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        lock(&self.active_conns).clear();
    }

    fn wake_push(self: &Arc<Self>, peer_id: &str) {
        let spawn = {
            let mut pushes = lock(&self.pushes);
            let slot = pushes.entry(peer_id.to_owned()).or_insert_with(|| PushSlot {
                running: false,
                dirty: false,
            });
            if slot.running {
                slot.dirty = true;
                false
            } else {
                slot.running = true;
                slot.dirty = false;
                true
            }
        };
        if !spawn {
            return;
        }
        let this = Arc::clone(self);
        let id = peer_id.to_owned();
        if thread::Builder::new()
            .name("peer-quick-push".into())
            .stack_size(256 * 1024)
            .spawn(move || this.push_worker(id))
            .is_err()
        {
            lock(&self.pushes).remove(peer_id);
        }
    }

    fn part_dir(&self, peer_id: &str) -> PathBuf {
        self.lan.lan_dir().join("peer-quick-parts").join(peer_id)
    }

    fn part_path(&self, peer_id: &str, item_id: &str) -> PathBuf {
        self.part_dir(peer_id).join(format!("{item_id}.part"))
    }

    fn prune_parts(&self, peer_id: &str, keep_ids: &HashSet<&str>) {
        let dir = self.part_dir(peer_id);
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                    continue;
                }
                let name = entry.file_name();
                let keep = name
                    .to_str()
                    .and_then(|s| s.strip_suffix(".part"))
                    .is_some_and(|stem| keep_ids.contains(stem));
                if !keep {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        if keep_ids.is_empty() {
            let _ = fs::remove_dir(&dir);
        }
    }

    fn pull_worker(self: Arc<Self>, peer_id: String) {
        let mut offline_retries = 0usize;
        loop {
            let conn = lock(&self.pulls).get_mut(&peer_id).and_then(|slot| {
                slot.dirty = false;
                slot.conn.clone()
            });
            let Some(conn) = conn else { return };
            match self.pull_once(&*conn) {
                Ok(PullOutcome::Done { .. }) => offline_retries = 0,
                Err(PeerError::NeedsPairing) => self.forget(&peer_id),
                Err(PeerError::Offline(_))
                    if offline_retries < MAX_PULL_OFFLINE_RETRIES
                        && !self.stopping.load(Ordering::Acquire)
                        && !conn.wait_stopped(Duration::from_millis(300 << offline_retries)) =>
                {
                    offline_retries += 1;
                    continue;
                }
                Ok(PullOutcome::StorageError)
                | Err(PeerError::Offline(_) | PeerError::Stopped | PeerError::AwaitingApproval) => {
                }
            }
            // A wake that came meanwhile may belong to a newer connection, so it counts however
            // this attempt ended. Checking and removing under one lock cannot lose it.
            let mut pulls = lock(&self.pulls);
            if self.stopping.load(Ordering::Acquire)
                || !pulls.get(&peer_id).is_some_and(|slot| slot.dirty)
            {
                pulls.remove(&peer_id);
                return;
            }
        }
    }

    /// List and drain waiting Quick Send items from one peer over `conn`.
    pub(crate) fn pull_once(&self, conn: &dyn PeerConn) -> Result<PullOutcome, PeerError> {
        let peer = conn.peer();
        if !valid_hex(&peer.id, 64) {
            return Err(protocol_error());
        }
        let device_id = peer_device_id(&peer.id);
        let mut total_done = 0usize;

        loop {
            if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                return Err(PeerError::Stopped);
            }
            if !self.lan.is_peer_active(&device_id) {
                self.forget(&peer.id);
                return Err(PeerError::Stopped);
            }

            let response = conn.request("GET", "outbox", PeerBody::Empty, LIST_IDLE)?;
            if response.status == 401 {
                self.forget(&peer.id);
                return Err(PeerError::NeedsPairing);
            }
            if response.status == 404 || response.status == 503 {
                return Ok(PullOutcome::Done {
                    stored_or_acked: total_done,
                });
            }
            let listing: OutboxListing = read_json(response)?;
            if listing.v != 1 {
                return Err(protocol_error());
            }
            if listing.items.is_empty() {
                self.prune_parts(&peer.id, &HashSet::new());
                return Ok(PullOutcome::Done {
                    stored_or_acked: total_done,
                });
            }
            if listing.items.len() < LIST_PAGE_LIMIT {
                let live: HashSet<&str> = listing.items.iter().map(|i| i.id.as_str()).collect();
                self.prune_parts(&peer.id, &live);
            }

            let peer_name = if peer.name.trim().is_empty() {
                "Device".to_owned()
            } else {
                peer.name.clone()
            };

            // If multiple unbatched items accumulated (e.g. while offline), group them into one
            // synthetic batch so the UI renders one progress notch instead of stacked arrivals.
            let unbatched: Vec<&OutboxWireItem> = listing
                .items
                .iter()
                .filter(|item| explicit_batch(item).is_none())
                .collect();
            let synthetic_batch = (unbatched.len() > 1).then(|| {
                let first_id = &unbatched[0].id;
                let suffix = &first_id[..first_id.len().min(16)];
                let total = unbatched.len() as u32;
                let bytes: u64 = unbatched.iter().map(|i| i.size).sum();
                (format!("pull-{suffix}"), total, bytes)
            });

            // Pre-register every multi-item batch on this page so progress starts at 0/N.
            let mut announced_batches: HashSet<&str> = HashSet::new();
            for item in &listing.items {
                if let Some(meta) = explicit_batch(item) {
                    if announced_batches.insert(meta.id) {
                        self.lan
                            .ensure_incoming_batch(&device_id, &peer_name, meta);
                    }
                }
            }
            if let Some((ref id, total, bytes)) = synthetic_batch {
                self.lan.ensure_incoming_batch(
                    &device_id,
                    &peer_name,
                    PutBatchMeta {
                        id,
                        total: Some(total),
                        bytes: Some(bytes),
                    },
                );
            }

            let mut page_acked = 0usize;
            for item in &listing.items {
                if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                    return Err(PeerError::Stopped);
                }
                if !self.lan.is_peer_active(&device_id) {
                    self.forget(&peer.id);
                    return Err(PeerError::Stopped);
                }
                if !valid_hex(&item.id, 32) {
                    continue;
                }

                let batch = explicit_batch(item).or_else(|| {
                    synthetic_batch.as_ref().map(|(id, total, bytes)| PutBatchMeta {
                        id,
                        total: Some(*total),
                        bytes: Some(*bytes),
                    })
                });
                let item_key = format!("cid:{}", item.id);

                // Already durably stored (e.g. lost ack or push won the race): just ack.
                if self.lan.has_quick_receipt(&device_id, &item.id) {
                    let _ = fs::remove_file(self.part_path(&peer.id, &item.id));
                    if let Some(b) = batch {
                        self.lan
                            .incoming_batch_item_done(&device_id, b.id, &item_key, item.size);
                    }
                    self.ack_item(conn, &item.id)?;
                    page_acked += 1;
                    total_done += 1;
                    continue;
                }

                let stored = if item.kind == "file" {
                    self.pull_file_item(conn, &peer.id, &device_id, &peer_name, item, batch)?
                } else {
                    self.pull_text_item(conn, &device_id, &peer_name, item, batch)?
                };
                match stored {
                    ItemOutcome::Stored => {
                        self.ack_item(conn, &item.id)?;
                        page_acked += 1;
                        total_done += 1;
                    }
                    ItemOutcome::Skipped => {
                        let _ = fs::remove_file(self.part_path(&peer.id, &item.id));
                        if let Some(b) = batch {
                            self.lan
                                .incoming_batch_item_failed(&device_id, b.id, &item_key);
                        }
                    }
                    ItemOutcome::StorageError => {
                        return Ok(PullOutcome::StorageError);
                    }
                }
            }

            if listing.items.len() < LIST_PAGE_LIMIT || page_acked == 0 {
                return Ok(PullOutcome::Done {
                    stored_or_acked: total_done,
                });
            }
        }
    }

    fn pull_text_item(
        &self,
        conn: &dyn PeerConn,
        device_id: &str,
        peer_name: &str,
        item: &OutboxWireItem,
        batch: Option<PutBatchMeta<'_>>,
    ) -> Result<ItemOutcome, PeerError> {
        let text = match &item.text {
            Some(text) => text.clone(),
            None => {
                if item.size > MAX_INLINE_FALLBACK_BYTES {
                    return Ok(ItemOutcome::Skipped);
                }
                let resp =
                    conn.request("GET", &format!("outbox/{}", item.id), PeerBody::Empty, BLOB_IDLE)?;
                match resp.status {
                    404 => return Ok(ItemOutcome::Skipped),
                    401 => return Err(PeerError::NeedsPairing),
                    200 => {}
                    _ => return Err(protocol_error()),
                }
                let mut bytes = Vec::new();
                resp.body
                    .take(MAX_INLINE_FALLBACK_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(local_error)?;
                if bytes.len() as u64 > MAX_INLINE_FALLBACK_BYTES {
                    return Ok(ItemOutcome::Skipped);
                }
                match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(_) => return Ok(ItemOutcome::Skipped),
                }
            }
        };

        let requested_kind = match item.kind.as_str() {
            "link" => Some("link"),
            "text" => Some("text"),
            _ => None,
        };
        for _ in 0..MAX_BUSY_RETRIES {
            match self.lan.commit_pulled_quick_text(
                device_id,
                peer_name,
                requested_kind,
                &text,
                &item.id,
                batch,
            ) {
                Ok(QuickTextReceived::Stored { .. }) => return Ok(ItemOutcome::Stored),
                Ok(QuickTextReceived::Busy) => {
                    if self.stopping.load(Ordering::Acquire) || conn.wait_stopped(BUSY_BACKOFF) {
                        return Err(PeerError::Stopped);
                    }
                }
                Ok(QuickTextReceived::Revoked) => {
                    self.forget(&conn.peer().id);
                    return Err(PeerError::Stopped);
                }
                Ok(QuickTextReceived::BadRequest(_) | QuickTextReceived::ShelfUnavailable) => {
                    return Ok(ItemOutcome::Skipped);
                }
                Err(_) => return Ok(ItemOutcome::StorageError),
            }
        }
        Err(PeerError::Offline(io::ErrorKind::WouldBlock.into()))
    }

    fn pull_file_item(
        &self,
        conn: &dyn PeerConn,
        peer_id: &str,
        device_id: &str,
        peer_name: &str,
        item: &OutboxWireItem,
        batch: Option<PutBatchMeta<'_>>,
    ) -> Result<ItemOutcome, PeerError> {
        let Some(sha) = item.sha256.as_deref().filter(|s| valid_hex(s, 64)) else {
            return Ok(ItemOutcome::Skipped);
        };
        let name = item.name.as_deref().unwrap_or("file");
        let part_dir = self.part_dir(peer_id);
        if fs::create_dir_all(&part_dir).is_err() {
            return Ok(ItemOutcome::StorageError);
        }
        let part = self.part_path(peer_id, &item.id);
        let item_key = format!("cid:{}", item.id);

        // Reuse the feed's resumable, size- and SHA-256-checked blob downloader.
        let mut attempts = 0usize;
        loop {
            attempts += 1;
            if attempts > 4 {
                return Err(PeerError::Offline(io::ErrorKind::InvalidData.into()));
            }
            if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                return Err(PeerError::Stopped);
            }
            if !self.lan.is_peer_active(device_id) {
                self.forget(peer_id);
                return Err(PeerError::Stopped);
            }

            let mut offset = part.metadata().map_or(0, |m| m.len());
            if offset > item.size {
                let _ = fs::remove_file(&part);
                offset = 0;
            }

            let allowed = || {
                !self.stopping.load(Ordering::Acquire)
                    && !conn.stopped()
                    && self.lan.is_peer_active(device_id)
            };
            let report_bytes = |have: u64| {
                if let Some(b) = batch {
                    self.lan
                        .incoming_batch_bytes(device_id, b.id, &item_key, have);
                }
            };

            let part_result = if item.size != 0 && offset == item.size {
                receive_blob_part(
                    &part,
                    offset,
                    item.size,
                    sha,
                    &mut io::empty(),
                    allowed,
                    report_bytes,
                )
            } else {
                let route = format!("outbox/{}", item.id);
                let response = conn.request_range(&route, offset, BLOB_IDLE)?;
                match response.status {
                    404 => return Ok(ItemOutcome::Skipped),
                    401 => {
                        self.forget(peer_id);
                        return Err(PeerError::NeedsPairing);
                    }
                    416 => {
                        let _ = fs::remove_file(&part);
                        continue;
                    }
                    200 if offset == 0 => {}
                    206 if offset != 0
                        && response.content_range.as_deref()
                            == Some(&format!("bytes {offset}-{}/{}", item.size - 1, item.size)) => {}
                    _ => return Err(protocol_error()),
                }
                if response.content_length != Some(item.size - offset)
                    || response
                        .etag
                        .as_deref()
                        .is_some_and(|tag| tag.trim_matches('"') != sha)
                {
                    return Err(protocol_error());
                }
                let mut body = response.body;
                let mut checked = |buf: &mut [u8]| {
                    if self.stopping.load(Ordering::Acquire)
                        || conn.stopped()
                        || !self.lan.is_peer_active(device_id)
                    {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    body.read(buf)
                };
                receive_blob_part(
                    &part,
                    offset,
                    item.size,
                    sha,
                    &mut ReadFn(&mut checked),
                    allowed,
                    report_bytes,
                )
            };

            match part_result? {
                BlobPart::Complete(file) => {
                    // Close the handle before DropStore moves the file (required on Windows).
                    drop(file);
                    break;
                }
                BlobPart::Partial(_) => {
                    return Err(PeerError::Offline(io::ErrorKind::UnexpectedEof.into()));
                }
                BlobPart::Offset(_) => {
                    continue;
                }
                BlobPart::Corrupt => {
                    // `receive_blob_part` already removed the corrupt partial; refuse without acking.
                    return Err(PeerError::Offline(io::ErrorKind::InvalidData.into()));
                }
                BlobPart::Paused => {
                    if !self.lan.is_peer_active(device_id) {
                        self.forget(peer_id);
                    }
                    return Err(PeerError::Stopped);
                }
            }
        }

        for _ in 0..MAX_BUSY_RETRIES {
            match self.lan.commit_pulled_quick_file(
                device_id,
                peer_name,
                &part,
                sha,
                item.size,
                name,
                &item.id,
                batch,
            ) {
                Ok(Received::DropStored { .. }) => return Ok(ItemOutcome::Stored),
                Ok(Received::Busy) => {
                    if self.stopping.load(Ordering::Acquire) || conn.wait_stopped(BUSY_BACKOFF) {
                        return Err(PeerError::Stopped);
                    }
                }
                Ok(Received::Revoked) => {
                    self.forget(peer_id);
                    return Err(PeerError::Stopped);
                }
                Ok(_) => return Ok(ItemOutcome::Skipped),
                Err(_) => return Ok(ItemOutcome::StorageError),
            }
        }
        Err(PeerError::Offline(io::ErrorKind::WouldBlock.into()))
    }

    fn ack_item(&self, conn: &dyn PeerConn, id: &str) -> Result<(), PeerError> {
        let resp = conn.request(
            "POST",
            &format!("outbox/{id}/ack"),
            PeerBody::Empty,
            ACK_IDLE,
        )?;
        match resp.status {
            200 | 204 => Ok(()),
            401 => Err(PeerError::NeedsPairing),
            _ => Err(protocol_error()),
        }
    }

    // ---- One-way firewall push fallback -----------------------------------------------------

    fn push_worker(self: Arc<Self>, peer_id: String) {
        let device_id = peer_device_id(&peer_id);
        let mut offline_retries = 0usize;
        loop {
            let conn = lock(&self.active_conns).get(&peer_id).cloned();
            if let Some(slot) = lock(&self.pushes).get_mut(&peer_id) {
                slot.dirty = false;
            }
            let usable = |conn: &Arc<dyn PeerConn>| {
                !self.stopping.load(Ordering::Acquire)
                    && !conn.stopped()
                    && self.outbox.has_pending_for(&device_id)
            };
            // Give the receiver a moment to pull. With a parked feed listener it can dial us.
            let conn = conn.filter(|conn| {
                usable(conn)
                    && (self.push_delay.is_zero() || !conn.wait_stopped(self.push_delay))
                    && usable(conn)
                    && !(self.has_listener)(&peer_id)
            });
            if let Some(conn) = conn {
                match self.push_once(&*conn) {
                    Ok(true) => {
                        offline_retries = 0;
                        if usable(&conn) && !(self.has_listener)(&peer_id) {
                            continue;
                        }
                    }
                    Err(PeerError::Offline(_))
                        if offline_retries < MAX_PUSH_OFFLINE_RETRIES
                            && !self.stopping.load(Ordering::Acquire)
                            && !conn.wait_stopped(Duration::from_millis(300 << offline_retries)) =>
                    {
                        offline_retries += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            // As for pulls: a wake during this attempt may belong to a newer connection.
            let mut pushes = lock(&self.pushes);
            if self.stopping.load(Ordering::Acquire)
                || !pushes.get(&peer_id).is_some_and(|slot| slot.dirty)
            {
                pushes.remove(&peer_id);
                return;
            }
        }
    }

    /// Push one page of waiting local outbox items to `conn` via `POST /lan/v1/quick` and
    /// `PUT /lan/v1/file/<sha256>?delivery=quick`, using each item's outbox ID as `client_id`.
    /// Returns `Ok(true)` if at least one item was delivered/acknowledged.
    pub(crate) fn push_once(&self, conn: &dyn PeerConn) -> Result<bool, PeerError> {
        let peer_id = conn.peer().id;
        if !valid_hex(&peer_id, 64) {
            return Err(protocol_error());
        }
        let device_id = peer_device_id(&peer_id);
        let items = self.outbox.list_for_push(&device_id).map_err(local_error)?;
        if items.is_empty() {
            return Ok(false);
        }
        let mut delivered = false;
        for item in items {
            if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                return Err(PeerError::Stopped);
            }
            if !self.outbox.has_pending_for(&device_id) {
                break;
            }
            let ok = if item.is_file {
                self.push_file_item(conn, &device_id, &item)?
            } else {
                self.push_text_item(conn, &device_id, &item)?
            };
            if ok {
                self.outbox.ack(&device_id, &item.id).map_err(local_error)?;
                delivered = true;
            }
        }
        Ok(delivered)
    }

    fn push_text_item(
        &self,
        conn: &dyn PeerConn,
        device_id: &str,
        item: &PushItem,
    ) -> Result<bool, PeerError> {
        let Some(text) = item.text.as_deref() else {
            return Ok(false);
        };
        let mut payload = json!({
            "client_id": item.id,
            "kind": if item.is_link { "link" } else { "text" },
            "text": text,
        });
        if let Some(batch_id) = item.batch_id.as_deref() {
            payload["batch_id"] = json!(batch_id);
            if let Some(total) = item.batch_total {
                payload["batch_total"] = json!(total);
            }
            if let Some(bytes) = item.batch_bytes {
                payload["batch_bytes"] = json!(bytes);
            }
        }
        let body = serde_json::to_vec(&payload).map_err(local_error)?;
        item.mark_inline_served();
        for _ in 0..MAX_BUSY_RETRIES {
            if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                return Err(PeerError::Stopped);
            }
            if !self.outbox.has_pending_for(device_id) {
                return Ok(false);
            }
            let resp = conn.request("POST", "quick", PeerBody::Json(&body), BLOB_IDLE)?;
            match resp.status {
                200 => return Ok(true),
                401 => return Err(PeerError::NeedsPairing),
                423 => {
                    if conn.wait_stopped(BUSY_BACKOFF) {
                        return Err(PeerError::Stopped);
                    }
                }
                400 | 404 | 413 => return Ok(false),
                _ => return Err(PeerError::Offline(io::Error::other("quick push failed"))),
            }
        }
        Err(PeerError::Offline(io::ErrorKind::WouldBlock.into()))
    }

    fn push_file_item(
        &self,
        conn: &dyn PeerConn,
        device_id: &str,
        item: &PushItem,
    ) -> Result<bool, PeerError> {
        let Some(sha) = item.sha256.as_deref().filter(|s| valid_hex(s, 64)) else {
            return Ok(false);
        };
        let encoded_name = percent_encode_header(item.name.as_deref().unwrap_or("file"));
        let mut offset = 0u64;
        let mut hash_retries = 0usize;

        for _ in 0..MAX_PUSH_ITEM_ATTEMPTS {
            if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                return Err(PeerError::Stopped);
            }
            let range = (offset > 0).then(|| format!("bytes={offset}-"));
            let download = self
                .outbox
                .download(device_id, &item.id, range.as_deref())
                .map_err(local_error)?;
            let (mut reader, size, actual_offset) = match download {
                Download::Body {
                    body,
                    size,
                    offset: actual,
                    ..
                } => (body, size, actual),
                Download::Missing => return Ok(false),
                Download::Unsatisfiable(_) if offset > 0 => {
                    offset = 0;
                    continue;
                }
                Download::Unsatisfiable(_) => return Ok(false),
            };

            let mut route = format!(
                "file/{sha}?delivery=quick&client_id={}&size={size}&offset={actual_offset}&name={encoded_name}",
                item.id
            );
            if let Some(batch_id) = item.batch_id.as_deref() {
                route.push_str(&format!("&batch_id={}", percent_encode_header(batch_id)));
                if let Some(total) = item.batch_total {
                    route.push_str(&format!("&batch_total={total}"));
                }
                if let Some(bytes) = item.batch_bytes {
                    route.push_str(&format!("&batch_bytes={bytes}"));
                }
            }

            let mut checked = |buf: &mut [u8]| {
                if self.stopping.load(Ordering::Acquire) || conn.stopped() {
                    // Not `Interrupted`: the copy to the socket would try that again for ever.
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                reader.read(buf)
            };
            let resp = conn.request(
                "PUT",
                &route,
                PeerBody::Stream {
                    len: size - actual_offset,
                    reader: &mut ReadFn(&mut checked),
                },
                BLOB_IDLE,
            )?;

            match resp.status {
                200 => return Ok(true),
                401 => return Err(PeerError::NeedsPairing),
                202 | 409 => {
                    let have = read_have(resp.body).unwrap_or(0);
                    if resp.status == 202 && have <= actual_offset {
                        return Err(PeerError::Offline(io::ErrorKind::UnexpectedEof.into()));
                    }
                    offset = if have <= size { have } else { 0 };
                }
                422 => {
                    hash_retries += 1;
                    if hash_retries > MAX_PUSH_HASH_RETRIES {
                        return Err(PeerError::Offline(io::ErrorKind::InvalidData.into()));
                    }
                    offset = 0;
                }
                423 => {
                    if conn.wait_stopped(BUSY_BACKOFF) {
                        return Err(PeerError::Stopped);
                    }
                }
                400 | 404 | 413 => return Ok(false),
                _ => return Err(PeerError::Offline(io::Error::other("quick file push failed"))),
            }
        }
        Err(PeerError::Offline(io::ErrorKind::WouldBlock.into()))
    }
}

enum ItemOutcome {
    Stored,
    Skipped,
    StorageError,
}

fn peer_device_id(peer_id: &str) -> String {
    format!("peer:{peer_id}")
}

fn explicit_batch(item: &OutboxWireItem) -> Option<PutBatchMeta<'_>> {
    let id = item.batch_id.as_deref()?.trim();
    let total = item.batch_total.filter(|&t| t > 1)?;
    if !valid_batch_id(id) {
        return None;
    }
    Some(PutBatchMeta {
        id,
        total: Some(total),
        bytes: item.batch_bytes,
    })
}

fn read_have(body: Box<dyn Read + Send>) -> Option<u64> {
    let reply: HaveReply =
        serde_json::from_reader(io::BufReader::new(body.take(JSON_LIMIT.min(8192)))).ok()?;
    reply.have
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        drops::{DropMode, DropStore},
        incoming_batch::IncomingBatchTracker,
        lan::{load_or_create_identity, pem_to_der},
        lan_http::{Request, Server},
        outbox::Outgoing,
        peer::{Peer, PeerOs, PeerResponse, RemoteStatus},
        shelf_bridge::ShelfBridge,
        shelf_runtime::BatchTransferUpdate,
        state::State,
    };
    use cloudwind_core::LibraryKey;
    use cloudwind_shelf_core::{sqlite::SqliteStore, ItemStore, Kind, Lane, Payload, Query};
    use cloudwind_shelf_ui::TransferDirection;
    use std::{
        io::Cursor,
        sync::atomic::{AtomicBool, AtomicUsize},
        time::Instant,
    };

    const LARGE_FILE_BYTES: usize = 160 * 1024; // > 64 KiB inline limit

    fn peer_info(digit: char, name: &str) -> Peer {
        Peer {
            id: digit.to_string().repeat(64),
            name: name.into(),
            os: PeerOs::Windows,
            allow_send: true,
            allow_receive: true,
            sync_collections: true,
        }
    }

    struct Agent {
        dir: tempfile::TempDir,
        receive_dir: PathBuf,
        peer: Peer,
        other_active: Arc<AtomicBool>,
        has_listener: Arc<AtomicBool>,
        outbox: Arc<Outbox>,
        drops: Arc<DropStore>,
        store: Arc<SqliteStore>,
        _bridge: Arc<ShelfBridge>,
        lan: Arc<Lan>,
        batch_updates: Arc<Mutex<Vec<BatchTransferUpdate>>>,
        quick_send: Arc<PeerQuickSend>,
    }

    impl Agent {
        fn new(self_peer: Peer, other_peer: Peer) -> Self {
            Self::with_custom_receive_dir(self_peer, other_peer, None)
        }

        fn with_custom_receive_dir(
            self_peer: Peer,
            other_peer: Peer,
            custom_receive: Option<PathBuf>,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let state_dir = dir.path().join("state");
            let receive_dir = custom_receive.unwrap_or_else(|| dir.path().join("received"));
            fs::create_dir_all(&state_dir).unwrap();
            let state = Arc::new(State::load(&state_dir).unwrap());
            let key = LibraryKey::generate();
            let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
            let drops = Arc::new(DropStore::load(&state_dir).unwrap());
            let store = Arc::new(SqliteStore::open_in_state_dir(&state_dir).unwrap());
            let bridge = Arc::new(ShelfBridge::new(Arc::clone(&store), 3600));
            drops.set_observer(bridge.clone());

            let other_active = Arc::new(AtomicBool::new(true));
            let active_flag = Arc::clone(&other_active);
            let expected_other_dev = peer_device_id(&other_peer.id);
            let tracker = Arc::new(IncomingBatchTracker::new());
            let batch_updates = Arc::new(Mutex::new(Vec::new()));
            let sink_updates = Arc::clone(&batch_updates);

            let lan = Arc::new(
                Lan::new(state, &key)
                    .with_drops(Arc::clone(&drops), receive_dir.clone())
                    .with_shelf_store(Some(Arc::clone(&store)))
                    .with_outbox(Some(Arc::clone(&outbox)))
                    .with_peer_active(Arc::new(move |dev_id| {
                        dev_id == expected_other_dev && active_flag.load(Ordering::Acquire)
                    }))
                    .with_local_batches(
                        tracker,
                        Arc::new(move |update| lock(&sink_updates).push(update)),
                    ),
            );

            let has_listener = Arc::new(AtomicBool::new(false));
            let listener_flag = Arc::clone(&has_listener);
            let quick_send = PeerQuickSend::with_push_delay(
                Arc::clone(&lan),
                Arc::clone(&outbox),
                move |_| listener_flag.load(Ordering::Acquire),
                Duration::from_millis(40),
            );
            let qs_hook = Arc::downgrade(&quick_send);
            outbox.set_peer_ready_hook(Some(Arc::new(move |dev_id| {
                if let Some(qs) = qs_hook.upgrade() {
                    qs.on_outbox_ready(dev_id);
                }
            })));

            Self {
                dir,
                receive_dir,
                peer: self_peer,
                other_active,
                has_listener,
                outbox,
                drops,
                store,
                _bridge: bridge,
                lan,
                batch_updates,
                quick_send,
            }
        }

        fn quick_items(&self) -> Vec<cloudwind_shelf_core::Item> {
            self.store.list(&Query::Lane(Lane::QuickSend), 200, 0)
        }

        fn write_source(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn enqueue(&self, target: &Agent, items: Vec<Outgoing>) -> String {
            let id = self
                .outbox
                .enqueue_for(&[peer_device_id(&target.peer.id)], items)
                .unwrap();
            self.outbox.wait_staging_idle();
            id
        }
    }

    #[derive(Clone, Copy)]
    enum Fault {
        None,
        CutDownload(u64),
        CorruptDownload,
        DropAck,
        TruncatePutOnce(usize),
        /// A part of the upload arrives, then the connection is gone.
        CutPut(usize),
        /// The connection ends while the upload is being read.
        StopInPut,
    }

    struct LoopbackConn {
        server: Arc<Server>,
        thread: Option<thread::JoinHandle<()>>,
        agent: ureq::Agent,
        target: Peer,
        stopped: AtomicBool,
        fault: Mutex<Fault>,
        ranges: Mutex<Vec<u64>>,
        put_offsets: Mutex<Vec<u64>>,
        download_calls: AtomicUsize,
        put_calls: AtomicUsize,
    }

    impl LoopbackConn {
        fn new(caller: &Agent, target: &Agent) -> Arc<Self> {
            let id_dir = tempfile::tempdir().unwrap();
            let identity = load_or_create_identity(id_dir.path()).unwrap();
            let server = Server::bind(&identity, "127.0.0.1", 0).unwrap();
            let lan = Arc::clone(&target.lan);
            let outbox = Arc::clone(&target.outbox);
            let principal = caller.peer.clone();
            let active = Arc::clone(&target.other_active);
            let worker = Arc::clone(&server);
            let thread = thread::spawn(move || {
                worker.serve(
                    Arc::new(move |req: &mut Request<'_>| {
                        if !active.load(Ordering::Acquire) {
                            req.close_after();
                            req.respond_json(401, r#"{"error":"device_revoked"}"#);
                            return;
                        }
                        let dev_id = peer_device_id(&principal.id);
                        let (path, query) = (req.path.clone(), req.query.clone());
                        if let Some(suffix) = path
                            .strip_prefix("/lan/v1/outbox")
                            .filter(|s| s.is_empty() || s.starts_with('/'))
                        {
                            lan.handle_outbox(&outbox, &dev_id, req, suffix, "");
                        } else if req.method == "POST" && path == "/lan/v1/quick" {
                            let (status, body) =
                                lan.handle_quick(&dev_id, Some(&principal.name), req);
                            req.respond_json(status, &body);
                        } else if req.method == "PUT" && path.starts_with("/lan/v1/file/") {
                            let sha = path.trim_start_matches("/lan/v1/file/");
                            let (status, body) =
                                lan.handle_put(&dev_id, Some(&principal.name), req, sha, &query);
                            req.respond_json(status, &body);
                        } else {
                            req.respond_empty(404, &[]);
                        }
                    }),
                    Arc::new(|| {}),
                );
            });

            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(pem_to_der(&identity.cert_pem).unwrap().into())
                .unwrap();
            let tls = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let addr = server.addr();
            let agent = ureq::AgentBuilder::new()
                .tls_config(Arc::new(tls))
                .resolver(move |_: &str| Ok(vec![addr]))
                .timeout(Duration::from_secs(8))
                .build();

            Arc::new(Self {
                server,
                thread: Some(thread),
                agent,
                target: target.peer.clone(),
                stopped: AtomicBool::new(false),
                fault: Mutex::new(Fault::None),
                ranges: Mutex::default(),
                put_offsets: Mutex::default(),
                download_calls: AtomicUsize::new(0),
                put_calls: AtomicUsize::new(0),
            })
        }

        fn transfer(
            &self,
            method: &str,
            path: &str,
            body: PeerBody<'_>,
            range: Option<u64>,
        ) -> Result<PeerResponse, PeerError> {
            if self.stopped.load(Ordering::Acquire) {
                return Err(PeerError::Stopped);
            }
            let fault = {
                let mut f = lock(&self.fault);
                let current = *f;
                if matches!(current, Fault::TruncatePutOnce(_))
                    && method == "PUT"
                    && path.starts_with("file/")
                {
                    *f = Fault::None;
                }
                current
            };
            if matches!(fault, Fault::DropAck) && method == "POST" && path.ends_with("/ack") {
                return Err(PeerError::Offline(io::ErrorKind::ConnectionReset.into()));
            }
            if method == "GET" && path.starts_with("outbox/") {
                self.download_calls.fetch_add(1, Ordering::Relaxed);
            }
            if method == "PUT" && path.starts_with("file/") {
                self.put_calls.fetch_add(1, Ordering::Relaxed);
                if let Some((_, q)) = path.split_once('?') {
                    if let Some(off) = super::super::feed::query(q, "offset")
                        .and_then(|v| v.parse::<u64>().ok())
                    {
                        lock(&self.put_offsets).push(off);
                    }
                }
            }

            let mut req = self.agent.request(
                method,
                &format!(
                    "https://cloudwind.local:{}/lan/v1/{path}",
                    self.server.addr().port()
                ),
            );
            if let Some(offset) = range {
                lock(&self.ranges).push(offset);
                req = req.set("Range", &format!("bytes={offset}-"));
            }
            let response = match body {
                PeerBody::Empty => req.call(),
                PeerBody::Json(bytes) => req
                    .set("Content-Type", "application/json")
                    .send_bytes(bytes),
                PeerBody::Stream { len, reader } => {
                    if let Fault::StopInPut = fault {
                        self.stopped.store(true, Ordering::Release);
                        let error = reader.read(&mut [0; 16]).unwrap_err();
                        // `io::copy`, which the real connection uses, never gives up on this one.
                        assert_ne!(error.kind(), io::ErrorKind::Interrupted);
                        return Err(PeerError::Stopped);
                    }
                    if let Fault::TruncatePutOnce(limit) | Fault::CutPut(limit) = fault {
                        let mut partial = Vec::new();
                        reader.take(limit as u64).read_to_end(&mut partial).unwrap();
                        if matches!(fault, Fault::CutPut(_)) {
                            self.stopped.store(true, Ordering::Release);
                        }
                        req.set("Content-Length", &partial.len().to_string())
                            .send_bytes(&partial)
                    } else {
                        req.set("Content-Length", &len.to_string()).send(reader)
                    }
                }
            };
            let response = match response {
                Ok(r) | Err(ureq::Error::Status(_, r)) => r,
                Err(err) => return Err(local_error(err)),
            };
            let status = response.status();
            let content_length = response
                .header("Content-Length")
                .and_then(|n| n.parse().ok());
            let content_range = response.header("Content-Range").map(str::to_owned);
            let etag = response.header("ETag").map(str::to_owned);
            let mut reader: Box<dyn Read + Send> = response.into_reader();
            if status < 300 && method == "GET" && path.starts_with("outbox/") {
                match fault {
                    Fault::CutDownload(cut) => reader = Box::new(reader.take(cut)),
                    Fault::CorruptDownload => {
                        let mut bytes = Vec::new();
                        reader.read_to_end(&mut bytes).unwrap();
                        if !bytes.is_empty() {
                            bytes[0] ^= 0xFF;
                        }
                        reader = Box::new(Cursor::new(bytes));
                    }
                    _ => {}
                }
            }
            Ok(PeerResponse {
                status,
                content_length,
                content_range,
                etag,
                body: reader,
            })
        }
    }

    impl PeerConn for LoopbackConn {
        fn peer(&self) -> Peer {
            self.target.clone()
        }
        fn remote(&self) -> RemoteStatus {
            RemoteStatus {
                accepts: true,
                sends: true,
                collections: true,
                feed_cursor: None,
            }
        }
        fn request(
            &self,
            method: &str,
            path: &str,
            body: PeerBody<'_>,
            _: Duration,
        ) -> Result<PeerResponse, PeerError> {
            self.transfer(method, path, body, None)
        }
        fn request_range(
            &self,
            path: &str,
            offset: u64,
            _: Duration,
        ) -> Result<PeerResponse, PeerError> {
            self.transfer("GET", path, PeerBody::Empty, (offset > 0).then_some(offset))
        }
        fn stopped(&self) -> bool {
            self.stopped.load(Ordering::Acquire)
        }
        fn wait_stopped(&self, dur: Duration) -> bool {
            let start = Instant::now();
            while start.elapsed() < dur {
                if self.stopped() {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.stopped()
        }
    }

    impl Drop for LoopbackConn {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Release);
            self.server.unblock();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn pair() -> (Agent, Agent) {
        let a = peer_info('a', "Studio");
        let b = peer_info('b', "Laptop");
        (Agent::new(a.clone(), b.clone()), Agent::new(b, a))
    }

    fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(start.elapsed() < timeout, "timed out waiting for condition");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn text_link_and_file_larger_than_inline_limit_round_trip() {
        let (a, b) = pair();
        let conn_b_to_a = LoopbackConn::new(&b, &a);

        // Text + Link
        a.enqueue(&b, vec![Outgoing::Text("hello from Studio".into())]);
        a.enqueue(&b, vec![Outgoing::Link("https://example.com/slipstream".into())]);

        // File bigger than 64 KiB inline limit
        let payload = vec![0x5Au8; LARGE_FILE_BYTES];
        let src = a.write_source("design.bin", &payload);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "design.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        let outcome = b.quick_send.pull_once(&*conn_b_to_a).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 3 });
        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));

        let items = b.quick_items();
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|it| it.origin.device == "Studio"));
        assert!(items.iter().all(|it| it.expires_at.is_some()));
        assert!(items
            .iter()
            .any(|it| it.kind == Kind::Text && it.payload.as_text() == Some("hello from Studio")));
        assert!(items.iter().any(|it| {
            it.kind == Kind::Link && it.payload.as_text() == Some("https://example.com/slipstream")
        }));
        let file_item = items.iter().find(|it| it.kind == Kind::File).unwrap();
        let Payload::File { path, name, size, .. } = &file_item.payload else {
            panic!("expected file payload");
        };
        assert_eq!(name, "design.bin");
        assert_eq!(*size, LARGE_FILE_BYTES as u64);
        assert_eq!(path.parent(), Some(b.receive_dir.as_path()));
        assert_eq!(fs::read(path).unwrap(), payload);

        let drops = b.drops.items();
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].mode, DropMode::Quick);
        assert_eq!(drops[0].source, "Studio");
    }

    #[test]
    fn batch_emits_single_progress_and_complete_notification() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let f1 = a.write_source("one.bin", &vec![1u8; 80_000]);
        let f2 = a.write_source("two.bin", &vec![2u8; 90_000]);
        a.enqueue(
            &b,
            vec![
                Outgoing::File {
                    path: f1,
                    name: "one.bin".into(),
                    mime: "application/octet-stream".into(),
                },
                Outgoing::File {
                    path: f2,
                    name: "two.bin".into(),
                    mime: "application/octet-stream".into(),
                },
                Outgoing::Text("batch note".into()),
            ],
        );

        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 3 });
        assert_eq!(b.quick_items().len(), 3);

        let updates = lock(&b.batch_updates);
        assert!(updates.iter().any(|u| matches!(
            u,
            BatchTransferUpdate::Progress {
                device,
                direction: TransferDirection::Receiving,
                total: 3,
                ..
            } if device == "Studio"
        )));
        let completes: Vec<_> = updates
            .iter()
            .filter(|u| matches!(u, BatchTransferUpdate::Complete { .. }))
            .collect();
        assert_eq!(completes.len(), 1, "must emit exactly one batch completion");
        assert!(matches!(
            completes[0],
            BatchTransferUpdate::Complete {
                device,
                direction: TransferDirection::Receiving,
                succeeded: 3,
                total: 3,
                failed: 0,
                ..
            } if device == "Studio"
        ));
    }

    #[test]
    fn interrupted_download_resumes_from_partial_offset() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let payload: Vec<u8> = (0..LARGE_FILE_BYTES).map(|i| (i % 251) as u8).collect();
        let src = a.write_source("resume.bin", &payload);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "resume.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        *lock(&conn.fault) = Fault::CutDownload(26_000);
        assert!(b.quick_send.pull_once(&*conn).is_err());
        assert!(b.quick_items().is_empty());
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));

        *lock(&conn.fault) = Fault::None;
        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 1 });
        assert_eq!(&*lock(&conn.ranges), &[26_000]);
        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        let drops = b.drops.items();
        assert_eq!(drops.len(), 1);
        assert_eq!(fs::read(&drops[0].path).unwrap(), payload);
    }

    #[test]
    fn lost_acknowledgement_does_not_create_duplicate() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let payload = vec![0x33u8; LARGE_FILE_BYTES];
        let src = a.write_source("once.bin", &payload);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "once.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        *lock(&conn.fault) = Fault::DropAck;
        assert!(b.quick_send.pull_once(&*conn).is_err());
        // Stored durably despite lost ack, still queued on sender.
        assert_eq!(b.drops.items().len(), 1);
        assert_eq!(b.quick_items().len(), 1);
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(conn.download_calls.load(Ordering::Relaxed), 1);

        // Retry after reconnect: receipt skips re-download and acks without duplicating.
        *lock(&conn.fault) = Fault::None;
        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 1 });
        assert_eq!(conn.download_calls.load(Ordering::Relaxed), 1);
        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(b.drops.items().len(), 1);
        assert_eq!(b.quick_items().len(), 1);
    }

    #[test]
    fn both_paths_racing_produce_one_item() {
        let (a, b) = pair();
        let pull_conn = LoopbackConn::new(&b, &a);
        let push_conn = LoopbackConn::new(&a, &b);

        let payload = vec![0x77u8; LARGE_FILE_BYTES];
        let src = a.write_source("race.bin", &payload);
        a.enqueue(
            &b,
            vec![
                Outgoing::File {
                    path: src,
                    name: "race.bin".into(),
                    mime: "application/octet-stream".into(),
                },
                Outgoing::Text("race note".into()),
            ],
        );

        thread::scope(|scope| {
            let pull_qs = Arc::clone(&b.quick_send);
            let pull_c = Arc::clone(&pull_conn);
            let push_qs = Arc::clone(&a.quick_send);
            let push_c = Arc::clone(&push_conn);
            let h_pull = scope.spawn(move || pull_qs.pull_once(&*pull_c));
            let h_push = scope.spawn(move || push_qs.push_once(&*push_c));
            let _ = h_pull.join().unwrap();
            let _ = h_push.join().unwrap();
        });
        // Drain any remaining unacked item if one path hit a race abort mid-flight.
        let _ = b.quick_send.pull_once(&*pull_conn);

        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(b.drops.items().len(), 1);
        assert_eq!(b.quick_items().len(), 2);
        assert_eq!(fs::read(&b.drops.items()[0].path).unwrap(), payload);
    }

    #[test]
    fn one_way_firewall_pushes_items_and_resumes_interrupted_upload() {
        let (a, b) = pair();
        // B cannot dial A: only A -> B exists, and A has no inbound listener from B.
        a.has_listener.store(false, Ordering::Release);
        let push_conn = LoopbackConn::new(&a, &b);

        let payload: Vec<u8> = (0..LARGE_FILE_BYTES).map(|i| (i % 199) as u8).collect();
        let src = a.write_source("firewall.bin", &payload);
        a.enqueue(
            &b,
            vec![
                Outgoing::Text("pushed text".into()),
                Outgoing::File {
                    path: src,
                    name: "firewall.bin".into(),
                    mime: "application/octet-stream".into(),
                },
            ],
        );

        // First PUT truncates after 32 KiB -> 202 {"have": 32768}, then resumes at offset 32768.
        *lock(&push_conn.fault) = Fault::TruncatePutOnce(32_768);
        assert!(a.quick_send.push_once(&*push_conn).unwrap());
        assert_eq!(push_conn.put_calls.load(Ordering::Relaxed), 2);
        assert_eq!(&*lock(&push_conn.put_offsets), &[0, 32_768]);
        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(b.drops.items().len(), 1);
        assert_eq!(b.drops.items()[0].source, "Studio");
        assert_eq!(fs::read(&b.drops.items()[0].path).unwrap(), payload);
        assert_eq!(b.quick_items().len(), 2);
        assert!(b.quick_items().iter().all(|it| it.origin.device == "Studio"));
    }

    #[test]
    fn a_broken_off_push_leaves_nothing_once_the_file_was_fetched() {
        let (a, b) = pair();
        let push_conn = LoopbackConn::new(&a, &b);
        let src = a.write_source("half.bin", &vec![0x5Au8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "half.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );
        let pushed_parts = || {
            fs::read_dir(b.lan.lan_dir())
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("drop-"))
                .count()
        };

        *lock(&push_conn.fault) = Fault::CutPut(16_384);
        assert!(a.quick_send.push_once(&*push_conn).is_err());
        assert_eq!(pushed_parts(), 1);

        let pull_conn = LoopbackConn::new(&b, &a);
        b.quick_send.pull_once(&*pull_conn).unwrap();
        assert_eq!(b.drops.items().len(), 1);
        assert_eq!(pushed_parts(), 0);
    }

    #[test]
    fn a_push_ends_when_the_connection_ends_in_the_middle() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&a, &b);
        let src = a.write_source("large.bin", &vec![0x5Au8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "large.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );
        *lock(&conn.fault) = Fault::StopInPut;
        assert!(a.quick_send.push_once(&*conn).is_err());
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
    }

    #[test]
    fn failed_push_ack_leaves_the_outbox_retryable_without_reporting_progress() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&a, &b);
        a.enqueue(&b, vec![Outgoing::Text("sent once".into())]);
        let blocked = a.dir.path().join("state").join("outbox").join("queue.tmp");
        fs::create_dir(&blocked).unwrap();

        assert!(a.quick_send.push_once(&*conn).is_err());
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(b.quick_items().len(), 1);

        fs::remove_dir(blocked).unwrap();
        assert!(a.quick_send.push_once(&*conn).unwrap());
        assert!(!a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert_eq!(b.quick_items().len(), 1);
    }

    #[test]
    fn offline_queues_and_delivers_on_reconnect() {
        let (a, b) = pair();
        // Enqueue while offline (no connection established yet).
        let src = a.write_source("offline.bin", &vec![9u8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![
                Outgoing::Text("sent while offline".into()),
                Outgoing::File {
                    path: src,
                    name: "offline.bin".into(),
                    mime: "application/octet-stream".into(),
                },
            ],
        );
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        assert!(b.quick_items().is_empty());

        // Reconnect: B's `on_connected` automatically checks A's outbox and delivers everything.
        let conn_b_to_a = LoopbackConn::new(&b, &a);
        b.quick_send.on_connected(conn_b_to_a.clone());
        wait_until(Duration::from_secs(5), || {
            !a.outbox.has_pending_for(&peer_device_id(&b.peer.id)) && b.quick_items().len() == 2
        });
        assert_eq!(b.drops.items().len(), 1);

        // Also test one-way firewall reconnect push: enqueue while offline, then A connects to B.
        a.has_listener.store(false, Ordering::Release);
        a.enqueue(&b, vec![Outgoing::Text("pushed after reconnect".into())]);
        let conn_a_to_b = LoopbackConn::new(&a, &b);
        a.quick_send.on_connected(conn_a_to_b.clone());
        wait_until(Duration::from_secs(5), || {
            !a.outbox.has_pending_for(&peer_device_id(&b.peer.id)) && b.quick_items().len() == 3
        });
    }

    #[test]
    fn cancel_by_sender_and_expiry_clean_up_partial() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let src = a.write_source("cancel-me.bin", &vec![0xABu8; LARGE_FILE_BYTES]);
        let batch_handle = a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "cancel-me.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        // Interrupt mid-download so a partial exists on B.
        *lock(&conn.fault) = Fault::CutDownload(16_384);
        assert!(b.quick_send.pull_once(&*conn).is_err());
        let part_dir = b.quick_send.part_dir(&a.peer.id);
        assert!(part_dir.exists());

        // Sender cancels the batch; next pull cleans up the partial and stores nothing.
        assert!(a.outbox.cancel_batch(&batch_handle).unwrap());
        *lock(&conn.fault) = Fault::None;
        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 0 });
        assert!(b.quick_items().is_empty());
        assert!(!part_dir.exists());

        // Expiry: sweep with a far-future timestamp expires queued items before pull.
        a.enqueue(&b, vec![Outgoing::Text("will expire".into())]);
        a.outbox
            .sweep(crate::outbox::now_secs() + 8 * 24 * 3600)
            .unwrap();
        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 0 });
        assert!(b.quick_items().is_empty());
    }

    #[test]
    fn removed_computer_aborts_and_forgets_parts() {
        let (a, b) = pair();
        let conn_b_to_a = LoopbackConn::new(&b, &a);
        let conn_a_to_b = LoopbackConn::new(&a, &b);

        let src = a.write_source("removed.bin", &vec![0xCDu8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "removed.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );
        *lock(&conn_b_to_a.fault) = Fault::CutDownload(16_384);
        assert!(b.quick_send.pull_once(&*conn_b_to_a).is_err());
        assert!(b.quick_send.part_dir(&a.peer.id).exists());

        // Remove A from B: pull aborts cleanly and deletes partials; push gets NeedsPairing (401).
        b.other_active.store(false, Ordering::Release);
        b.quick_send.forget(&a.peer.id);
        assert!(!b.quick_send.part_dir(&a.peer.id).exists());
        *lock(&conn_b_to_a.fault) = Fault::None;
        assert!(matches!(
            b.quick_send.pull_once(&*conn_b_to_a),
            Err(PeerError::Stopped)
        ));
        assert!(matches!(
            a.quick_send.push_once(&*conn_a_to_b),
            Err(PeerError::NeedsPairing)
        ));
        assert!(b.quick_items().is_empty());
    }

    #[test]
    fn name_collision_keeps_both_files_with_unique_names() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let s1 = a.write_source("v1.pdf", b"first version payload");
        let s2 = a.write_source("v2.pdf", b"second version payload");
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: s1,
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
            }],
        );
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: s2,
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
            }],
        );

        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::Done { stored_or_acked: 2 });
        let drops = b.drops.items();
        assert_eq!(drops.len(), 2);
        let names: HashSet<_> = drops.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains("report.pdf"));
        assert!(names.contains("report (1).pdf"));
        assert_eq!(b.quick_items().len(), 2);
    }

    #[test]
    fn wrong_hash_is_refused_and_never_stored_or_acked() {
        let (a, b) = pair();
        let conn = LoopbackConn::new(&b, &a);

        let src = a.write_source("tampered.bin", &vec![0x42u8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "tampered.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        *lock(&conn.fault) = Fault::CorruptDownload;
        assert!(b.quick_send.pull_once(&*conn).is_err());
        assert!(b.drops.items().is_empty());
        assert!(b.quick_items().is_empty());
        // Item must stay unacked in sender's outbox and corrupt partial must be gone.
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
        let remaining_parts = fs::read_dir(b.quick_send.part_dir(&a.peer.id))
            .map(|rd| rd.count())
            .unwrap_or(0);
        assert_eq!(remaining_parts, 0);
    }

    #[test]
    fn storage_failure_does_not_ack_sender() {
        let a_peer = peer_info('a', "Studio");
        let b_peer = peer_info('b', "Laptop");
        let a = Agent::new(a_peer.clone(), b_peer.clone());

        // Point B's receive_dir at a regular file so placing into it fails (simulates disk full / unwritable).
        let blocker_dir = tempfile::tempdir().unwrap();
        let blocker_file = blocker_dir.path().join("not-a-dir");
        fs::write(&blocker_file, b"full").unwrap();
        let b = Agent::with_custom_receive_dir(b_peer, a_peer, Some(blocker_file));
        let conn = LoopbackConn::new(&b, &a);

        let src = a.write_source("diskfull.bin", &vec![0x11u8; LARGE_FILE_BYTES]);
        a.enqueue(
            &b,
            vec![Outgoing::File {
                path: src,
                name: "diskfull.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        );

        let outcome = b.quick_send.pull_once(&*conn).unwrap();
        assert_eq!(outcome, PullOutcome::StorageError);
        assert!(b.drops.items().is_empty());
        assert!(a.outbox.has_pending_for(&peer_device_id(&b.peer.id)));
    }
}
