//! Tracks active multi-item LAN uploads (phone -> PC) so the desktop status notch shows one
//! live progress notch per batch instead of firing a separate drop-down arrival per file.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{Item, Payload};
use cloudwind_shelf_ui::TransferDirection;

use crate::{
    lan::{PlanBatch, PlanItem, PlanReply},
    shelf_runtime::BatchTransferUpdate,
};

/// Minimum interval between byte-level UI progress updates for an active incoming batch.
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
/// Time after which an inactive incoming batch (e.g. phone lost Wi-Fi mid-transfer) is finalized
/// as a partial failure.
pub(crate) const INCOMING_BATCH_STALE_AFTER: Duration = Duration::from_secs(15);
/// Maximum age of a batched-arrival suppression marker before pruning.
const SUPPRESSION_TTL: Duration = Duration::from_secs(30);
/// Cap on simultaneously tracked incoming batches so memory stays strictly bounded.
const MAX_ACTIVE_BATCHES: usize = 16;

pub(crate) fn valid_batch_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic())
}

struct ActiveBatch {
    batch_id: String,
    device_name: String,
    total_items: u32,
    total_bytes: u64,
    completed_keys: HashSet<String>,
    failed_keys: HashSet<String>,
    completed_bytes: u64,
    in_flight_bytes: HashMap<String, u64>,
    last_activity: Instant,
    last_emit: Option<Instant>,
}

impl ActiveBatch {
    fn done_count(&self) -> u32 {
        self.completed_keys.len() as u32
    }

    fn failed_count(&self) -> u32 {
        self.failed_keys.len() as u32
    }

    fn bytes_done(&self) -> u64 {
        let in_flight: u64 = self.in_flight_bytes.values().copied().sum();
        let sum = self.completed_bytes.saturating_add(in_flight);
        if self.total_bytes > 0 {
            sum.min(self.total_bytes)
        } else {
            sum
        }
    }

    fn progress_update(&self) -> BatchTransferUpdate {
        BatchTransferUpdate::Progress {
            batch_id: self.batch_id.clone(),
            device: self.device_name.clone(),
            direction: TransferDirection::Receiving,
            done: self.done_count().min(self.total_items),
            total: self.total_items,
            bytes_done: self.bytes_done(),
            bytes_total: self.total_bytes,
        }
    }

    fn complete_update(&self, treat_missing_as_failed: bool) -> BatchTransferUpdate {
        let succeeded = self.done_count().min(self.total_items);
        let failed = if treat_missing_as_failed {
            self.total_items.saturating_sub(succeeded)
        } else {
            self.failed_count()
                .min(self.total_items.saturating_sub(succeeded))
        };
        BatchTransferUpdate::Complete {
            batch_id: self.batch_id.clone(),
            device: self.device_name.clone(),
            direction: TransferDirection::Receiving,
            succeeded,
            total: self.total_items,
            failed,
        }
    }
}

#[derive(Default)]
struct Inner {
    batches: HashMap<(String, String), ActiveBatch>,
    /// Markers (`sha:<hex>` or `ext:<external_id>`) registered right before placing a batched drop
    /// so `ShelfRuntime` suppresses the redundant per-item `ShowReason::Arrival` notch with no race.
    suppressed_arrivals: HashMap<String, (usize, Instant)>,
}

impl Inner {
    fn prune_suppressed(&mut self, now: Instant) {
        self.suppressed_arrivals
            .retain(|_, (count, at)| *count > 0 && now.saturating_duration_since(*at) < SUPPRESSION_TTL);
    }

    fn evict_oldest_if_full(&mut self) {
        while self.batches.len() >= MAX_ACTIVE_BATCHES {
            let Some(oldest_key) = self
                .batches
                .iter()
                .min_by_key(|(_, b)| b.last_activity)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.batches.remove(&oldest_key);
        }
    }
}

#[derive(Default)]
pub(crate) struct IncomingBatchTracker {
    inner: Mutex<Inner>,
}

impl IncomingBatchTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn has_active(&self) -> bool {
        !self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .batches
            .is_empty()
    }

    /// Register a planned multi-item batch from `POST /lan/v1/plan`.
    /// Returns an initial progress update when `total_items > 1` and at least one item is wanted.
    pub(crate) fn register_plan(
        &self,
        device_id: &str,
        device_name: &str,
        batch: &PlanBatch,
        items: &[PlanItem],
        reply: &PlanReply,
        now: Instant,
    ) -> Option<BatchTransferUpdate> {
        let batch_id = batch.id.trim();
        if !valid_batch_id(batch_id) || batch.total_items <= 1 || reply.want.is_empty() {
            return None;
        }
        let total_items = batch.total_items.max(items.len() as u32);
        let summed_bytes: u64 = items.iter().map(|i| i.size).sum();
        let total_bytes = if batch.total_bytes > 0 {
            batch.total_bytes
        } else {
            summed_bytes
        };

        let key = (device_id.to_owned(), batch_id.to_owned());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.batches.contains_key(&key) {
            inner.evict_oldest_if_full();
        }
        let entry = inner.batches.entry(key).or_insert_with(|| ActiveBatch {
            batch_id: batch_id.to_owned(),
            device_name: device_name.to_owned(),
            total_items,
            total_bytes,
            completed_keys: HashSet::new(),
            failed_keys: HashSet::new(),
            completed_bytes: 0,
            in_flight_bytes: HashMap::new(),
            last_activity: now,
            last_emit: None,
        });
        entry.total_items = entry.total_items.max(total_items);
        entry.total_bytes = entry.total_bytes.max(total_bytes);
        if !device_name.is_empty() {
            entry.device_name = device_name.to_owned();
        }
        entry.last_activity = now;

        // Credit items already confirmed via receipts (`have`) and partial offsets (`want`).
        let by_id: HashMap<&str, &PlanItem> = items.iter().map(|i| (i.id.as_str(), i)).collect();
        for have_id in &reply.have {
            if let Some(it) = by_id.get(have_id.as_str()) {
                let item_key = plan_item_key(it);
                if entry.completed_keys.insert(item_key) {
                    entry.completed_bytes = entry.completed_bytes.saturating_add(it.size);
                }
            }
        }
        for want in &reply.want {
            if want.offset > 0 {
                if let Some(it) = by_id.get(want.id.as_str()) {
                    let item_key = plan_item_key(it);
                    if !entry.completed_keys.contains(&item_key) {
                        let slot = entry.in_flight_bytes.entry(item_key).or_insert(0);
                        *slot = (*slot).max(want.offset.min(it.size));
                    }
                }
            }
        }

        entry.last_emit = Some(now);
        Some(entry.progress_update())
    }

    /// Lazily register a batch when `PUT /file` or `POST /quick` arrives with `batch_id` and
    /// `batch_total > 1` (e.g. if `/plan` was skipped or failed, or for inline Quick Send batches).
    pub(crate) fn ensure_batch(
        &self,
        device_id: &str,
        device_name: &str,
        batch_id: &str,
        total_items: Option<u32>,
        total_bytes: Option<u64>,
        now: Instant,
    ) -> Option<BatchTransferUpdate> {
        let batch_id = batch_id.trim();
        if !valid_batch_id(batch_id) {
            return None;
        }
        let key = (device_id.to_owned(), batch_id.to_owned());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inner.batches.get_mut(&key) {
            existing.last_activity = now;
            if let Some(t) = total_items {
                existing.total_items = existing.total_items.max(t);
            }
            if let Some(b) = total_bytes {
                existing.total_bytes = existing.total_bytes.max(b);
            }
            return None;
        }
        let total = total_items.filter(|&t| t > 1)?;
        inner.evict_oldest_if_full();
        let entry = ActiveBatch {
            batch_id: batch_id.to_owned(),
            device_name: device_name.to_owned(),
            total_items: total,
            total_bytes: total_bytes.unwrap_or(0),
            completed_keys: HashSet::new(),
            failed_keys: HashSet::new(),
            completed_bytes: 0,
            in_flight_bytes: HashMap::new(),
            last_activity: now,
            last_emit: Some(now),
        };
        let update = entry.progress_update();
        inner.batches.insert(key, entry);
        Some(update)
    }

    /// Record streamed byte progress for an in-flight item. Throttled to avoid UI spam.
    pub(crate) fn on_bytes(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
        received_bytes: u64,
        now: Instant,
    ) -> Option<BatchTransferUpdate> {
        let key = (device_id.to_owned(), batch_id.to_owned());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.batches.get_mut(&key)?;
        entry.last_activity = now;
        if !entry.completed_keys.contains(item_key) {
            let slot = entry.in_flight_bytes.entry(item_key.to_owned()).or_insert(0);
            *slot = (*slot).max(received_bytes);
        }
        let should_emit = entry
            .last_emit
            .is_none_or(|prev| now.saturating_duration_since(prev) >= PROGRESS_EMIT_INTERVAL);
        if should_emit {
            entry.last_emit = Some(now);
            Some(entry.progress_update())
        } else {
            None
        }
    }

    /// Mark one item in the batch as completed. Emits either updated progress or final completion.
    pub(crate) fn on_item_done(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
        item_size: u64,
        now: Instant,
    ) -> Option<BatchTransferUpdate> {
        let key = (device_id.to_owned(), batch_id.to_owned());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.batches.get_mut(&key)?;
        entry.last_activity = now;
        entry.in_flight_bytes.remove(item_key);
        entry.failed_keys.remove(item_key);
        if entry.completed_keys.insert(item_key.to_owned()) {
            entry.completed_bytes = entry.completed_bytes.saturating_add(item_size);
        }
        let finished = entry.done_count().saturating_add(entry.failed_count()) >= entry.total_items;
        if finished {
            let done = inner.batches.remove(&key)?;
            Some(done.complete_update(false))
        } else {
            entry.last_emit = Some(now);
            Some(entry.progress_update())
        }
    }

    /// Mark one item in the batch as permanently failed (e.g. disk error or revocation).
    pub(crate) fn on_item_failed(
        &self,
        device_id: &str,
        batch_id: &str,
        item_key: &str,
        now: Instant,
    ) -> Option<BatchTransferUpdate> {
        let key = (device_id.to_owned(), batch_id.to_owned());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.batches.get_mut(&key)?;
        entry.last_activity = now;
        entry.in_flight_bytes.remove(item_key);
        if !entry.completed_keys.contains(item_key) {
            entry.failed_keys.insert(item_key.to_owned());
        }
        let finished = entry.done_count().saturating_add(entry.failed_count()) >= entry.total_items;
        if finished {
            let done = inner.batches.remove(&key)?;
            Some(done.complete_update(false))
        } else {
            None
        }
    }

    /// Finalize all active batches for a revoked device, counting remaining items as failed.
    pub(crate) fn revoke_device(&self, device_id: &str) -> Vec<BatchTransferUpdate> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<_> = inner
            .batches
            .keys()
            .filter(|(dev, _)| dev == device_id)
            .cloned()
            .collect();
        let mut updates = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(batch) = inner.batches.remove(&key) {
                updates.push(batch.complete_update(true));
            }
        }
        updates
    }

    /// Finalize any active batches that have gone quiet longer than `stale_after`.
    pub(crate) fn sweep_stale(
        &self,
        now: Instant,
        stale_after: Duration,
    ) -> Vec<BatchTransferUpdate> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.prune_suppressed(now);
        let stale_keys: Vec<_> = inner
            .batches
            .iter()
            .filter(|(_, batch)| now.saturating_duration_since(batch.last_activity) >= stale_after)
            .map(|(k, _)| k.clone())
            .collect();
        let mut updates = Vec::with_capacity(stale_keys.len());
        for key in stale_keys {
            if let Some(batch) = inner.batches.remove(&key) {
                updates.push(batch.complete_update(true));
            }
        }
        updates
    }

    /// Register a suppression marker right before placing a batched drop or shelf item so the
    /// shelf runtime's `ShelfEvent::Added` listener skips the per-item arrival notch cleanly.
    pub(crate) fn begin_batched_place(&self, marker: String, now: Instant) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.prune_suppressed(now);
        let entry = inner.suppressed_arrivals.entry(marker).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now;
    }

    /// Roll back a suppression marker if placing the drop failed before inserting into the store.
    pub(crate) fn cancel_batched_place(&self, marker: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((count, _)) = inner.suppressed_arrivals.get_mut(marker) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.suppressed_arrivals.remove(marker);
            }
        }
    }

    /// Returns `true` if `item` (or its `external_id`) matches a pending batched arrival marker,
    /// consuming one count so normal single arrivals are never affected.
    pub(crate) fn consume_batched_arrival(
        &self,
        item: &Item,
        external_id: Option<&str>,
        now: Instant,
    ) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.prune_suppressed(now);
        if let Some(ext) = external_id {
            let key = ext_marker(ext);
            if Self::take_marker(&mut inner.suppressed_arrivals, &key) {
                return true;
            }
        }
        if let Payload::File {
            sha256: Some(sha), ..
        } = &item.payload
        {
            let key = sha_marker(sha);
            if Self::take_marker(&mut inner.suppressed_arrivals, &key) {
                return true;
            }
        }
        false
    }

    fn take_marker(map: &mut HashMap<String, (usize, Instant)>, key: &str) -> bool {
        let Some((count, _)) = map.get_mut(key) else {
            return false;
        };
        if *count == 0 {
            map.remove(key);
            return false;
        }
        *count -= 1;
        if *count == 0 {
            map.remove(key);
        }
        true
    }
}

pub(crate) fn sha_marker(sha256: &str) -> String {
    format!("sha:{}", sha256.to_ascii_lowercase())
}

pub(crate) fn ext_marker(external_id: &str) -> String {
    format!("ext:{external_id}")
}

fn plan_item_key(it: &PlanItem) -> String {
    it.client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|cid| format!("cid:{cid}"))
        .unwrap_or_else(|| format!("sha:{}", it.sha256.to_ascii_lowercase()))
}

pub(crate) fn upload_item_key(client_id: Option<&str>, sha256: &str) -> String {
    client_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|cid| format!("cid:{cid}"))
        .unwrap_or_else(|| format!("sha:{}", sha256.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::Want;

    #[test]
    fn planned_12_item_batch_tracks_bytes_items_and_completes() {
        let tracker = IncomingBatchTracker::new();
        let t0 = Instant::now();
        let items: Vec<PlanItem> = (0..12)
            .map(|i| PlanItem {
                id: format!("job-{i}"),
                sha256: format!("{i:064x}"),
                size: 1_000_000,
                delivery: Some("quick".into()),
                client_id: Some(format!("cid-{i}")),
            })
            .collect();
        let reply = PlanReply {
            have: vec![],
            want: items
                .iter()
                .map(|i| Want {
                    id: i.id.clone(),
                    offset: 0,
                })
                .collect(),
        };
        let batch = PlanBatch {
            id: "batch-12".into(),
            total_items: 12,
            total_bytes: 12_000_000,
        };

        let start = tracker
            .register_plan("dev-1", "Pixel 8", &batch, &items, &reply, t0)
            .expect("initial progress update");
        assert_eq!(
            start,
            BatchTransferUpdate::Progress {
                batch_id: "batch-12".into(),
                device: "Pixel 8".into(),
                direction: TransferDirection::Receiving,
                done: 0,
                total: 12,
                bytes_done: 0,
                bytes_total: 12_000_000,
            }
        );

        // Throttled byte updates: 10 ms after start is suppressed, 150 ms emits smoothed bytes.
        assert!(tracker
            .on_bytes("dev-1", "batch-12", "cid:cid-0", 250_000, t0 + Duration::from_millis(10))
            .is_none());
        let mid = tracker
            .on_bytes("dev-1", "batch-12", "cid:cid-0", 500_000, t0 + Duration::from_millis(150))
            .expect("throttled progress update");
        assert_eq!(
            mid,
            BatchTransferUpdate::Progress {
                batch_id: "batch-12".into(),
                device: "Pixel 8".into(),
                direction: TransferDirection::Receiving,
                done: 0,
                total: 12,
                bytes_done: 500_000,
                bytes_total: 12_000_000,
            }
        );

        // Complete all 12 items -> final item emits Complete.
        for i in 0..11u32 {
            let upd = tracker
                .on_item_done(
                    "dev-1",
                    "batch-12",
                    &format!("cid:cid-{i}"),
                    1_000_000,
                    t0 + Duration::from_millis(200 + u64::from(i) * 50),
                )
                .expect("item progress");
            assert!(matches!(
                upd,
                BatchTransferUpdate::Progress { done, total: 12, .. } if done == i + 1
            ));
        }
        let done = tracker
            .on_item_done(
                "dev-1",
                "batch-12",
                "cid:cid-11",
                1_000_000,
                t0 + Duration::from_millis(900),
            )
            .expect("batch complete");
        assert_eq!(
            done,
            BatchTransferUpdate::Complete {
                batch_id: "batch-12".into(),
                device: "Pixel 8".into(),
                direction: TransferDirection::Receiving,
                succeeded: 12,
                total: 12,
                failed: 0,
            }
        );
        assert!(!tracker.has_active());
    }

    #[test]
    fn stale_abandoned_batch_finalizes_as_partial_failure() {
        let tracker = IncomingBatchTracker::new();
        let t0 = Instant::now();
        let _ = tracker.ensure_batch("dev-1", "Pixel 8", "b-stale", Some(12), Some(12_000), t0);
        for i in 0..10u32 {
            let _ = tracker.on_item_done("dev-1", "b-stale", &format!("k-{i}"), 1_000, t0);
        }
        assert!(tracker.sweep_stale(t0 + Duration::from_secs(5), INCOMING_BATCH_STALE_AFTER).is_empty());
        let swept = tracker.sweep_stale(t0 + INCOMING_BATCH_STALE_AFTER, INCOMING_BATCH_STALE_AFTER);
        assert_eq!(
            swept,
            vec![BatchTransferUpdate::Complete {
                batch_id: "b-stale".into(),
                device: "Pixel 8".into(),
                direction: TransferDirection::Receiving,
                succeeded: 10,
                total: 12,
                failed: 2,
            }]
        );
        assert!(!tracker.has_active());
    }
}
