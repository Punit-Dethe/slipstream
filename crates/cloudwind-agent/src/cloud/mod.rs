//! Optional computer backup and sync. The caller owns scheduling and the account's store.
pub(crate) mod devices;
pub mod drive;
mod files;
pub(crate) mod hub;
pub(crate) mod service;
mod store;
mod wire;

pub use files::{
    BackupState, FetchProgress, FetchTicket, FileAvailability, FileHandle, FileState, ItemFiles,
    LanFiles,
};
pub use store::{
    Change, Changes, Listing, Object, ObjectStore, Upload, UploadReader, Usage, CHUNK_BYTES,
};

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::File,
    io::{self, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use cloudwind_shelf_core::sqlite::{CloudRecord, CloudSelection, CloudWrite, SqliteStore};
use rand::random;
use sha2::{Digest, Sha256};

use wire::*;

const SILENT: i64 = 180 * 24 * 60 * 60;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const STATE_WRITERS: usize = 4;
/// As many as Drive's connections that are kept open.
const STATE_READERS: usize = 6;
const REMOVAL_CHECKED: &str = "cloud_removal_checked";

fn poll_interval(quiet: bool) -> i64 {
    if quiet {
        900
    } else {
        60
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Limits {
    pub file_bytes: u64,
    pub total_bytes: u64,
    pub reserve_bytes: u64,
    pub automatic_download_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            file_bytes: 2 * GIB,
            total_bytes: 10 * GIB,
            reserve_bytes: GIB,
            automatic_download_bytes: 100 * MIB,
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub waiting: u64,
    pub backed_up: u64,
    pub over_limit: u64,
    pub error: bool,
    pub unreadable_state: bool,
    pub file_problem: Option<io::ErrorKind>,
}

#[derive(Default, Clone, Copy)]
pub struct Tick<'a> {
    pub all_devices_on_lan: bool,
    pub flush: bool,
    pub removed_devices: Option<&'a BTreeSet<String>>,
}

struct PreparedWrite {
    write: CloudWrite,
    aliases: i64,
    body: tempfile::NamedTempFile,
    bytes: u64,
    /// Files referenced by the rows kept from the previous write.
    kept_files: Vec<String>,
}

pub struct Engine<S, C> {
    shelf: Arc<SqliteStore>,
    store: Arc<S>,
    clock: C,
    device: String,
    limits: Limits,
    cache: Arc<tempfile::TempDir>,
    next_poll: i64,
    poll_seconds: Option<i64>,
    devices: Option<Arc<devices::Devices>>,
    library_enabled: bool,
    device_checkpoint: Option<String>,
    woken: bool,
    next_cleanup: i64,
    dirty: bool,
    full: bool,
    work: BTreeSet<u8>,
    file_work: BTreeSet<u8>,
    /// The collections taken out of Drive, and the shards whose last write is known to be without them.
    removal: Option<(String, BTreeSet<u8>)>,
    text_counts: [(u64, u64); 65],
    takeover: BTreeSet<String>,
    status: Status,
    files: FileHandle<S>,
    hub: Option<Arc<hub::Socket>>,
    hub_key_changed: bool,
    hub_looked: bool,
    hub_wanted: BTreeSet<String>,
    all_batch_due: Option<i64>,
    all_batch_buckets: Vec<u8>,
    /// Successful passes in a row that left due work behind.
    stalled: u32,
}

impl<S: ObjectStore, C: Fn() -> i64> Engine<S, C> {
    /// The clock and object modification times use Unix seconds.
    pub fn new(
        shelf: Arc<SqliteStore>,
        store: S,
        clock: C,
        device: String,
        limits: Limits,
    ) -> io::Result<Self> {
        let store = Arc::new(store);
        let cache = Arc::new(tempfile::tempdir()?);
        let files = FileHandle::new(shelf.clone(), store.clone(), cache.clone());
        Ok(Self {
            shelf,
            store,
            clock,
            device,
            limits,
            cache,
            next_poll: i64::MIN,
            poll_seconds: None,
            devices: None,
            library_enabled: true,
            device_checkpoint: None,
            woken: false,
            next_cleanup: i64::MIN,
            dirty: true,
            full: false,
            work: (0..=COLLECTIONS).collect(),
            file_work: BTreeSet::new(),
            removal: None,
            text_counts: [(0, 0); 65],
            takeover: BTreeSet::new(),
            status: Status::default(),
            files,
            hub: None,
            hub_key_changed: false,
            hub_looked: false,
            hub_wanted: BTreeSet::new(),
            all_batch_due: None,
            all_batch_buckets: Vec::new(),
            stalled: 0,
        })
    }

    fn attach_hub(&mut self, hub: Arc<hub::Socket>) {
        self.files.attach_hub(Arc::downgrade(&hub));
        self.hub = Some(hub);
    }

    fn observe_hub(&mut self, change: &Change) {
        if self.hub.is_none() {
            return;
        }
        let key = match change {
            Change::Put(object) => {
                self.hub_wanted.remove(&object.key);
                &object.key
            }
            Change::Delete(key) => key,
        };
        self.hub_key_changed |= key.starts_with(hub::KEY_PREFIX);
    }

    fn want_hub_keys(&mut self, keys: BTreeSet<String>) -> anyhow::Result<()> {
        for key in keys {
            if self.hub_wanted.len() >= 256 {
                break;
            }
            if self.shelf.cloud_object_size(&key)?.is_none()
                && !self
                    .devices
                    .as_ref()
                    .is_some_and(|devices| devices.observed(&key))
            {
                self.hub_wanted.insert(key);
            }
        }
        Ok(())
    }

    pub(super) fn store(&self) -> &S {
        &self.store
    }

    pub(super) fn poll_sooner(&mut self, due: i64) {
        self.next_poll = self.next_poll.min(due);
        self.wake();
    }

    pub(crate) fn set_devices(&mut self, devices: Arc<devices::Devices>) {
        self.full = devices.needs_inventory();
        self.devices = Some(devices);
    }

    fn pause_library(&mut self) {
        self.library_enabled = false;
    }

    pub(super) fn set_poll_interval(&mut self, seconds: i64) -> bool {
        if let Some(before) = self.poll_seconds.replace(seconds) {
            self.next_poll = self.next_poll.saturating_add(seconds - before);
            return seconds != before;
        }
        false
    }

    pub(super) fn next_due(&self, now: i64) -> anyhow::Result<i64> {
        if !self.library_enabled {
            return Ok(self.next_poll);
        }
        let due = self
            .next_poll
            .min(self.files.next_due(now))
            .min(self.all_batch_due.unwrap_or(i64::MAX));
        if self.shelf.cloud_dirty_pending()? {
            return Ok(now);
        }
        if self.dirty {
            return Ok(now.saturating_add(5));
        }
        let deferred = if self.all_batch_due.is_some_and(|batch| batch > now) {
            self.all_batch_buckets.as_slice()
        } else {
            &[]
        };
        let work = self
            .shelf
            .cloud_next_work(BLOB, deferred)?
            .unwrap_or(i64::MAX);
        // A deferred file pass already owns these retries. A due database row that
        // survived successful ticks waits longer each time, so it cannot keep the app busy.
        let wait = (1 << self.stalled.saturating_sub(1).min(9)).min(300);
        Ok(due.min(work.max(now.saturating_add(wait))))
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
        self.file_work.extend(0..COLLECTIONS);
        self.files.interrupt();
    }

    pub fn status(&self) -> Status {
        let background = self.files.status();
        let (backed, waiting) = self
            .text_counts
            .iter()
            .fold((0, 0), |(backed, waiting), current| {
                (backed + current.0, waiting + current.1)
            });
        Status {
            waiting: waiting + background.waiting,
            backed_up: backed + background.backed_up,
            over_limit: background.over_limit,
            error: self.status.error || background.error,
            unreadable_state: self.status.unreadable_state,
            file_problem: background.file_problem,
        }
    }

    pub fn file_handle(&self) -> FileHandle<S> {
        self.files.clone()
    }

    /// Check for remote changes on the next tick without forcing pending uploads.
    pub fn wake(&mut self) {
        self.woken = true;
    }

    pub fn tick(&mut self, options: Tick<'_>) -> anyhow::Result<Status> {
        let now = (self.clock)();
        self.files.set_time(now);
        let result = if self.library_enabled {
            if self.shelf.cloud_dirty_pending()? || options.flush {
                self.files.interrupt();
            }
            self.sync(options)
        } else {
            self.check_devices(now)
        };
        self.files.close_idle();
        self.status.error = result.is_err();
        result.map(|()| self.status())
    }

    fn check_devices(&mut self, now: i64) -> anyhow::Result<()> {
        if !self.woken && now < self.next_poll {
            return Ok(());
        }
        if self.devices.is_none() && self.hub.is_none() {
            return Ok(());
        }
        // Collection sync is paused. Keep its durable checkpoint for the next library pass.
        let checkpoint = self.device_checkpoint.as_deref();
        let store = self.store.clone();
        let Changes {
            token,
            full,
            entries,
        } = if self.woken {
            store.changed_now(checkpoint)?
        } else {
            store.changed(checkpoint)?
        };
        if full {
            if let Some(devices) = &self.devices {
                devices.reset()?;
            }
        }
        for change in entries {
            let change = change?;
            self.observe_hub(&change);
            if let Some(devices) = &self.devices {
                devices.observe(&*self.store, &change, devices.peers.members.now_ms())?;
            }
        }
        if let Some(devices) = &self.devices {
            devices.checkpoint()?;
        }
        self.hub_looked = true;
        self.device_checkpoint = Some(token);
        self.woken = false;
        self.next_poll = now.saturating_add(self.poll_seconds.unwrap_or(300));
        Ok(())
    }

    fn sync(&mut self, options: Tick<'_>) -> anyhow::Result<()> {
        let now = (self.clock)();
        let (mut writer, _) = self.shelf.cloud_identity()?;
        if self.shelf.cloud_bind_device(&self.device)? {
            writer = self.shelf.cloud_identity()?.0;
            for bucket in 0..=COLLECTIONS {
                self.shelf.cloud_mark_rebuild(bucket)?;
            }
            self.dirty = true;
        }
        if self.shelf.cloud_dirty_pending()? {
            self.stalled = 0;
        }
        let local = self.scan(now)?;
        let expect_changes = self.woken
            || self.dirty
            || options.flush
            || local
            || self.hub.is_none() && !self.work.is_empty()
            || self.shelf.cloud_relay_due(now)?;
        let checked = expect_changes
            || now >= self.next_poll
            || !self.shelf.cloud_rebuild_buckets()?.is_empty();
        if checked {
            writer = self.refresh(&writer, now, options.removed_devices, expect_changes)?;
            self.woken = false;
            self.scan(now)?;
            self.next_poll = now.saturating_add(
                self.poll_seconds
                    .unwrap_or_else(|| poll_interval(options.all_devices_on_lan)),
            );
        }
        self.recover_writes()?;
        self.work
            .extend(self.shelf.cloud_buckets_with_pending(now, options.flush)?);
        // Earlier builds kept whole superseded shards; fold their withheld rows into a new write.
        self.work.extend(
            self.shelf
                .cloud_writes()?
                .into_iter()
                .filter(|write| write.phase == 3)
                .map(|write| write.bucket),
        );
        let (batch, all_due) = self.shelf.cloud_all_batch(now)?;
        let all_buckets: Vec<u8> = batch.iter().map(|&(bucket, _)| bucket).collect();
        self.all_batch_due = all_due;
        let all_batch_ready = all_due.is_some_and(|due| due <= now);
        if all_batch_ready {
            self.work.extend(all_buckets.iter().copied());
        } else {
            for (bucket, _) in batch.iter().filter(|(_, mixed)| !mixed) {
                self.work.remove(bucket);
            }
        }
        for bucket in &self.work {
            self.shelf.cloud_select_bucket(
                *bucket,
                now,
                options.flush || (all_batch_ready && all_buckets.contains(bucket)),
                checked,
            )?;
        }
        if all_batch_ready {
            self.shelf.cloud_finish_all_batch(now)?;
        }
        if !self.work.is_empty() {
            // Files that only have to be downloaded do not wait until everything here is sent.
            let waiting = self
                .shelf
                .cloud_waiting_buckets(BLOB, self.limits.automatic_download_bytes)?;
            if !waiting.is_empty() {
                self.files.start_background(self.limits, waiting);
            }
        }
        let publication = self.publish(&writer, now, options.flush);
        if publication.is_ok() {
            self.finish_takeovers(options.removed_devices, now)?;
        }
        for &bucket in self.work.iter().chain(&all_buckets) {
            self.text_counts[bucket as usize] = self.shelf.cloud_refresh_counts(bucket)?;
        }
        self.all_batch_buckets = all_buckets;
        self.file_work.extend(
            self.work
                .iter()
                .copied()
                .filter(|&bucket| bucket < COLLECTIONS),
        );
        if publication.is_ok() {
            self.work.clear();
        }
        self.status.unreadable_state = self.shelf.cloud_unreadable()?;
        let published = publication.as_ref().is_ok_and(|changed| *changed);
        if all_batch_ready && publication.is_ok() {
            self.all_batch_due = None;
        }
        if !publication.as_ref().err().is_some_and(files::network_down) {
            self.file_work
                .extend(self.shelf.cloud_file_retry_buckets(now, BLOB)?);
            self.files
                .start_background(self.limits, std::mem::take(&mut self.file_work));
        }
        // Retire replaced state before aging blobs. Retained snapshots still
        // reference their files, while actual removals start aging in this pass.
        let cleanup = if publication.is_ok() {
            self.cleanup_writes()
        } else {
            Ok(())
        };
        if checked
            && (published || options.flush || now >= self.next_cleanup)
            && !self.dirty
            && !self.status.unreadable_state
        {
            self.clean_unused(now)?;
            self.next_cleanup = now.saturating_add(60 * 60);
        }
        publication?;
        self.status.unreadable_state = self.shelf.cloud_unreadable()?;
        self.stalled = if self
            .shelf
            .cloud_next_work(BLOB, &self.all_batch_buckets)?
            .is_some_and(|due| due <= now)
        {
            self.stalled.saturating_add(1)
        } else {
            0
        };
        cleanup
    }

    fn scan(&mut self, now: i64) -> anyhow::Result<bool> {
        let mut local = false;
        while let Some((kind, uid, version)) = self.shelf.cloud_take_dirty()? {
            let row = self.shelf.cloud_dirty_record(kind, &uid)?;
            let shard = if kind == 0 {
                COLLECTIONS
            } else {
                item_bucket(&uid)
            };
            self.work.insert(shard);
            if let Some(record) = row.record {
                local |= row.local;
                let digest = fingerprint(&record)?;
                self.shelf.cloud_track(
                    kind,
                    &CloudSelection {
                        uid: row.uid,
                        digest,
                    },
                    shard,
                    now,
                    row.local,
                    content_file(&record),
                )?;
            } else {
                self.shelf.cloud_forget_row(kind, &uid)?;
            }
            self.shelf.cloud_ack_dirty(kind, &uid, &version)?;
        }
        Ok(local)
    }

    fn refresh(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
        expect_changes: bool,
    ) -> anyhow::Result<String> {
        // Another device replaces its files with every change, also between the list and the
        // reading.
        for _ in 0..2 {
            match self.refresh_once(writer, now, removed, expect_changes) {
                Err(err) if missing(&err) => self.full = true,
                result => return result,
            }
        }
        self.refresh_once(writer, now, removed, expect_changes)
    }

    fn refresh_once(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
        expect_changes: bool,
    ) -> anyhow::Result<String> {
        let (_, token) = self.shelf.cloud_identity()?;
        let store = self.store.clone();
        let Changes {
            token: next,
            full,
            entries,
        } = {
            let token = if self.full { None } else { token.as_deref() };
            if expect_changes {
                store.changed_now(token)
            } else {
                store.changed(token)
            }?
        };
        self.dirty = true;
        // What was there and is not in the whole list.
        let mut gone = HashSet::new();
        if full {
            if let Some(devices) = &self.devices {
                devices.reset()?;
            }
            // Only what is new or different is read again, however often the whole list is needed.
            let (known, again) = self.shelf.cloud_inventory_known()?;
            for key in again {
                self.drop_cached(&key)?;
            }
            if known.is_empty() {
                for bucket in 0..=COLLECTIONS {
                    self.shelf.cloud_mark_rebuild(bucket)?;
                }
            }
            gone = known;
        }
        for change in entries {
            let change = change?;
            if let Change::Put(object) = &change {
                gone.remove(&object.key);
            }
            self.observe_hub(&change);
            if let Some(devices) = &self.devices {
                if devices.observe(&*self.store, &change, devices.peers.members.now_ms())? {
                    continue;
                }
            }
            match change {
                Change::Put(object) => {
                    let state = StateKey::parse(&object.key);
                    if state.is_some() || blob_key(&object.key) {
                        let previous = self.shelf.cloud_object_version(&object.key)?;
                        if let Some(key) = state.as_ref().filter(|_| {
                            previous != Some((object.bytes, object.modified, object.sha256.clone()))
                        }) {
                            self.drop_cached(&object.key)?;
                            self.shelf.cloud_mark_rebuild(key.bucket)?;
                            self.expand_deleted_aliases(
                                key.bucket,
                                self.shelf.cloud_object_aliases(&object.key)?,
                            )?;
                        }
                        self.shelf.cloud_object_put(
                            &object,
                            state.as_ref().map(|key| (key.writer, key.bucket)),
                        )?;
                        if let Some(hash) = object.key.strip_prefix(BLOB) {
                            self.shelf.cloud_mark_blob(
                                &object.key,
                                match object.sha256.as_deref() {
                                    Some(actual) if actual == hash => 1,
                                    Some(_) => -1,
                                    None => 0,
                                },
                            )?;
                            self.shelf.cloud_clear_file_error(hash, false)?;
                            self.file_work.extend(self.shelf.cloud_file_buckets(hash)?);
                        } else if let Some(hash) = object.key.strip_prefix(THUMB) {
                            self.file_work.extend(self.shelf.cloud_file_buckets(hash)?);
                        }
                    }
                }
                Change::Delete(key) => self.forget_object(&key)?,
            }
        }
        for key in gone {
            self.forget_object(&key)?;
        }
        // What is still to be read and merged is stored by now. The store has moved on to this
        // place too, and a program closed before the end of the merge would not find it again.
        if let Some(devices) = &self.devices {
            devices.checkpoint()?;
        }
        self.shelf.cloud_checkpoint(&next)?;
        self.full = false;
        let next_writer = self.rebuild(writer, now, removed)?;
        self.hub_looked = true;
        self.dirty = false;
        Ok(next_writer)
    }

    /// An object is no longer in the store.
    fn forget_object(&mut self, key: &str) -> anyhow::Result<()> {
        if let Some(state) = StateKey::parse(key) {
            if self.shelf.cloud_object_health(key)?.is_some() {
                self.shelf.cloud_mark_rebuild(state.bucket)?;
                self.expand_deleted_aliases(state.bucket, self.shelf.cloud_object_aliases(key)?)?;
            }
        } else if let Some(hash) = key.strip_prefix(BLOB) {
            self.shelf.cloud_clear_file_error(hash, false)?;
            self.file_work.extend(self.shelf.cloud_file_buckets(hash)?);
        } else if let Some(hash) = key.strip_prefix(THUMB) {
            self.file_work.extend(self.shelf.cloud_file_buckets(hash)?);
        }
        self.drop_cached(key)?;
        self.shelf.cloud_object_drop(key)?;
        Ok(())
    }

    fn expand_deleted_aliases(&self, bucket: u8, aliases: i64) -> anyhow::Result<()> {
        if aliases != 0 && bucket != COLLECTIONS {
            for shard in 0..COLLECTIONS {
                if (aliases as u64 >> shard) & 1 != 0 {
                    self.shelf.cloud_mark_rebuild(shard)?;
                }
            }
        }
        Ok(())
    }

    fn rebuild(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
    ) -> anyhow::Result<String> {
        let writes = self.shelf.cloud_writes()?;
        let mut next_writer = writer.to_owned();
        self.takeover.clear();
        let mut inventory = self.shelf.cloud_inventory_marks()?;
        self.prefetch_states(
            inventory
                .iter()
                .filter(|row| row.health == 0)
                .map(|row| Object {
                    key: row.key.clone(),
                    bytes: row.bytes,
                    modified: row.modified,
                    sha256: row.sha256.clone(),
                })
                .collect(),
        );
        for row in &mut inventory {
            if row.health != 0 {
                continue;
            }
            let object = Object {
                key: row.key.clone(),
                bytes: row.bytes,
                modified: row.modified,
                sha256: row.sha256.clone(),
            };
            let state = StateKey::parse(&row.key).ok_or_else(invalid)?;
            self.shelf.cloud_mark_rebuild(state.bucket)?;
            let mut aliases = 0;
            let outcome = (|| -> anyhow::Result<String> {
                let file = File::open(self.cached_state(&object)?)?;
                self.shelf.cloud_clear_refs(&row.key)?;
                read_state(&state, file, |record| {
                    self.shelf.cloud_validate(&record)?;
                    aliases |= alias_buckets(&record);
                    if let Some((hash, _)) = content_file(&record) {
                        self.shelf.cloud_reference(&row.key, hash)?;
                    }
                    Ok(())
                })
            })();
            match outcome {
                Ok(device) => {
                    self.shelf
                        .cloud_index_state(&row.key, Some(&device), aliases)?;
                    row.health = 1;
                    row.device = Some(device);
                    row.aliases = aliases;
                }
                Err(err) if invalid_state(&err) => {
                    self.shelf.cloud_clear_refs(&row.key)?;
                    self.shelf.cloud_index_state(&row.key, None, 0)?;
                    row.health = -1;
                }
                Err(err) if missing(&err) || files::network_down(&err) => return Err(err),
                Err(_) => {}
            }
        }

        if inventory.iter().any(|row| {
            row.health == 1
                && StateKey::parse(&row.key).is_some_and(|key| key.writer == writer)
                && !writes.iter().any(|write| write.key == row.key)
        }) {
            next_writer = self.shelf.cloud_rotate_writer()?;
            for bucket in 0..=COLLECTIONS {
                self.shelf.cloud_mark_rebuild(bucket)?;
            }
        }
        let mut buckets: BTreeSet<_> = self.shelf.cloud_rebuild_buckets()?.into_iter().collect();
        let mut mask = buckets
            .iter()
            .filter(|&&bucket| bucket < COLLECTIONS)
            .fold(0u64, |mask, bucket| mask | (1 << bucket));
        loop {
            let previous = mask;
            for row in inventory.iter().filter(|row| row.bucket != COLLECTIONS) {
                let aliases = row.aliases as u64;
                if mask & aliases != 0 {
                    mask |= aliases;
                }
            }
            if mask == previous {
                break;
            }
        }
        buckets.extend((0..COLLECTIONS).filter(|bucket| mask & (1 << bucket) != 0));
        self.merge_inventory(&mut buckets)?;

        self.shelf.cloud_clear_rescue()?;
        for row in inventory.into_iter().filter(|row| row.health == 1) {
            let key = StateKey::parse(&row.key).ok_or_else(invalid)?;
            let own = key.writer == next_writer;
            let current = writes
                .iter()
                .any(|write| write.key == row.key && write.phase < 2);
            let rescue = !own
                && (self
                    .shelf
                    .cloud_writer_modified(key.writer)?
                    .is_some_and(|modified| modified <= now.saturating_sub(SILENT))
                    || removed
                        .is_some_and(|ids| row.device.as_ref().is_some_and(|id| ids.contains(id))));
            if (own && current && buckets.contains(&key.bucket)) || rescue {
                let object = Object {
                    key: row.key.clone(),
                    bytes: row.bytes,
                    modified: row.modified,
                    sha256: row.sha256.clone(),
                };
                if rescue {
                    self.takeover.insert(row.key.clone());
                }
                read_state(&key, File::open(self.cached_state(&object)?)?, |record| {
                    let kind = kind(&record);
                    if let Some(local) = self.shelf.cloud_record(kind, record.uid())? {
                        let local_bucket = bucket(&local);
                        let digest = own.then(|| fingerprint(&record)).transpose()?;
                        self.shelf.cloud_mark_owner(
                            kind,
                            local.uid(),
                            local_bucket,
                            digest.as_deref(),
                        )?;
                        self.work.insert(local_bucket);
                    }
                    Ok(())
                })?;
            }
        }
        for bucket in buckets {
            self.shelf.cloud_clear_rebuild(bucket)?;
            self.work.insert(bucket);
        }
        Ok(next_writer)
    }

    fn merge_inventory(&self, buckets: &mut BTreeSet<u8>) -> anyhow::Result<()> {
        if buckets.is_empty() {
            return Ok(());
        }
        self.files.interrupt();
        self.prefetch_buckets(buckets)?;
        let stage = tempfile::tempdir_in(self.cache.path())?;
        let aggregate =
            SqliteStore::open(&stage.path().join("merge.db"), &stage.path().join("shelf"))?;
        // Keys of locked collections pass through it.
        aggregate.use_sealer_of(&self.shelf);
        let collections_changed = buckets.contains(&COLLECTIONS);
        let mut collection_alias_digest = None;
        if collections_changed {
            self.merge_bucket(&aggregate, COLLECTIONS, false)?;
            let mut digest = Sha256::new();
            let mut has_aliases = false;
            let mut after = String::new();
            while let Some(row) = aggregate.cloud_next_record(0, &after)? {
                if let Some(CloudRecord::Collection(collection)) = row.record {
                    if !collection.aliases.is_empty() {
                        has_aliases = true;
                        serde_json::to_writer(
                            &mut digest,
                            &(&collection.uid, &collection.aliases),
                        )?;
                    }
                }
                after = row.uid;
            }
            let digest = format!("{:x}", digest.finalize());
            let prior = self.shelf.cloud_collection_alias_digest()?;
            if prior
                .as_deref()
                .map_or(has_aliases, |prior| prior != digest)
            {
                // A changed collection alias can change memberships in any item shard.
                for bucket in 0..COLLECTIONS {
                    self.shelf.cloud_mark_rebuild(bucket)?;
                }
                buckets.extend(0..COLLECTIONS);
                self.prefetch_buckets(buckets)?;
            }
            collection_alias_digest = Some(digest);
        }
        for &bucket in buckets.iter().filter(|&&bucket| bucket != COLLECTIONS) {
            self.merge_bucket(&aggregate, bucket, !collections_changed)?;
        }
        // Record identities before applying any name matches against local collections.
        for kind in 0..=1 {
            let mut after = String::new();
            let withheld = if kind == 1 {
                self.shelf.cloud_withheld_collections()?
            } else {
                BTreeSet::new()
            };
            while let Some(row) = aggregate.cloud_next_record(kind, &after)? {
                if let Some(mut record) = row.record {
                    if let CloudRecord::Item(item) = &mut record {
                        let was_member = item.memberships.values().any(|field| field.v);
                        item.memberships.retain(|uid, _| !withheld.contains(uid));
                        if was_member && !item.memberships.values().any(|field| field.v) {
                            after = row.uid;
                            continue;
                        }
                        item.keys.retain(|key| {
                            key.split_once('/')
                                .is_some_and(|(uid, _)| item.memberships.contains_key(uid))
                        });
                    }
                    self.shelf.cloud_covered(
                        kind,
                        record.uid(),
                        bucket(&record),
                        &fingerprint(&record)?,
                    )?;
                }
                after = row.uid;
            }
            after.clear();
            let mut batch = Batch::new(&self.shelf, false);
            while let Some(row) = aggregate.cloud_next_record(kind, &after)? {
                if let Some(record) = row.record {
                    batch.push(record)?;
                }
                after = row.uid;
            }
            batch.flush()?;
        }
        if let Some(digest) = collection_alias_digest {
            self.shelf.cloud_set_collection_alias_digest(&digest)?;
        }
        Ok(())
    }

    fn merge_bucket(
        &self,
        aggregate: &SqliteStore,
        bucket: u8,
        reuse_collection_aliases: bool,
    ) -> anyhow::Result<()> {
        self.shelf.cloud_reset_coverage(bucket)?;
        let mut after = String::new();
        let mut batch = Batch::new(aggregate, true);
        while let Some(object) = self.shelf.cloud_bucket_objects(bucket, &after)? {
            let key = StateKey::parse(&object.key).ok_or_else(invalid)?;
            let path = self.cached_state(&object)?;
            read_state(&key, File::open(path)?, |mut record| {
                if reuse_collection_aliases {
                    if let CloudRecord::Item(item) = &mut record {
                        let mut members = std::collections::BTreeMap::new();
                        for (uid, member) in std::mem::take(&mut item.memberships) {
                            let uid = self.shelf.cloud_collection_uid(&uid)?;
                            let entry = members.entry(uid).or_insert_with(|| member.clone());
                            if (&member.t, member.v) > (&entry.t, entry.v) {
                                *entry = member;
                            }
                        }
                        item.memberships = members;
                    }
                }
                batch.push(record)
            })?;
            after = object.key;
        }
        batch.flush()
    }

    fn cache_path(&self, key: &str) -> PathBuf {
        cache_path(self.cache.path(), key)
    }

    fn cached_state(&self, object: &Object) -> anyhow::Result<PathBuf> {
        cached_state(self.store.as_ref(), self.cache.path(), object)
    }

    /// A first sign-in reads a small file per shard and device. Reading them one at a time would
    /// spend most of the restore waiting for round trips. Failures surface in the caller's read.
    fn prefetch_states(&self, mut wanted: Vec<Object>) {
        let (files, max) = (&self.files, self.limits.automatic_download_bytes);
        files.start_waiting(max);
        wanted.retain(|object| !self.cache_path(&object.key).is_file());
        if wanted.len() < 2 {
            return;
        }
        let (store, cache) = (self.store.as_ref(), self.cache.path());
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..wanted.len().min(STATE_READERS) {
                scope.spawn(|| {
                    while let Some(object) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if cached_state(store, cache, object)
                            .is_err_and(|err| files::network_down(&err))
                        {
                            next.store(wanted.len(), Ordering::Relaxed);
                        }
                        // A file whose entry came directly from another device does not wait.
                        files.start_waiting(max);
                    }
                });
            }
        });
    }

    /// A merge needs the files of every device, also those that did not change. After a start
    /// none of them is here.
    fn prefetch_buckets(&self, buckets: &BTreeSet<u8>) -> anyhow::Result<()> {
        let mut wanted = Vec::new();
        for &bucket in buckets {
            let mut after = String::new();
            while let Some(object) = self.shelf.cloud_bucket_objects(bucket, &after)? {
                after.clone_from(&object.key);
                wanted.push(object);
            }
        }
        self.prefetch_states(wanted);
        Ok(())
    }

    fn drop_cached(&self, key: &str) -> io::Result<()> {
        match std::fs::remove_file(self.cache_path(key)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn verify_write(&self, write: &CloudWrite) -> anyhow::Result<()> {
        let key = StateKey::parse(&write.key).ok_or_else(invalid)?;
        let mut body = DigestReader {
            source: self.store.get(&write.key, 0)?,
            digest: Sha256::new(),
        };
        read_state(&key, &mut body, |_| Ok(()))?;
        if format!("{:x}", body.digest.finalize()) != write.checksum {
            return Err(invalid().into());
        }
        Ok(())
    }

    fn recover_writes(&mut self) -> anyhow::Result<()> {
        for write in self.shelf.cloud_writes()? {
            match write.phase {
                0 => match self.verify_write(&write) {
                    Ok(()) => {
                        self.shelf.cloud_commit_write(&write.key)?;
                        if let Some(hub) = &self.hub {
                            hub.published(&write.key);
                        }
                        self.dirty = true;
                    }
                    Err(err) if missing(&err) => {}
                    Err(err) if invalid_state(&err) => {
                        self.invalidate_state(&write.key, write.bucket)?;
                        self.shelf.cloud_drop_write(&write.key)?;
                    }
                    Err(err) => return Err(err),
                },
                _ => {}
            }
        }
        Ok(())
    }

    /// Looking for removed collections in the previous writes reads each of them from Drive again,
    /// so it happens once, and once more when other collections are removed.
    fn check_removal(&mut self, removed: &BTreeSet<String>) -> anyhow::Result<()> {
        let mut digest = Sha256::new();
        for uid in removed {
            digest.update(uid);
            digest.update([0]);
        }
        let digest = format!("{:x}", digest.finalize());
        if self.removal.as_ref().is_some_and(|(prior, _)| *prior == digest) {
            return Ok(());
        }
        let done = self.shelf.try_meta(REMOVAL_CHECKED)?;
        let clean = if done.as_deref() == Some(digest.as_str()) {
            (0..=COLLECTIONS).collect()
        } else {
            // Not true any more, even if the same collections are removed again later.
            if done.is_some_and(|done| !done.is_empty()) {
                self.shelf.set_meta(REMOVAL_CHECKED, "")?;
            }
            BTreeSet::new()
        };
        self.removal = Some((digest, clean));
        Ok(())
    }

    fn removal_clean(&mut self, bucket: u8) -> anyhow::Result<()> {
        if let Some((digest, clean)) = &mut self.removal {
            if clean.insert(bucket) && clean.len() == usize::from(COLLECTIONS) + 1 {
                self.shelf.set_meta(REMOVAL_CHECKED, digest)?;
            }
        }
        Ok(())
    }

    fn publish(&mut self, writer: &str, now: i64, flush: bool) -> anyhow::Result<bool> {
        let writes = self.shelf.cloud_writes()?;
        let removed = self.shelf.cloud_removed_collections()?;
        self.check_removal(&removed)?;
        let mut changed = false;
        let mut failure = None;
        let buckets = self.work.iter().rev().copied().collect::<Vec<_>>();
        for batch in buckets.chunks(STATE_WRITERS) {
            let mut pending = Vec::new();
            for &bucket in batch {
                if let Some(write) =
                    self.prepare_write(&writes, writer, bucket, now, flush, &removed)?
                {
                    pending.push(write);
                }
            }
            let store = self.store.clone();
            let sent = parallel(pending, |mut pending| {
                let object = store.put_new(
                    &pending.write.key,
                    Upload {
                        bytes: pending.bytes,
                        reader: pending.body.as_file_mut(),
                    },
                );
                (pending, object)
            });
            for (pending, object) in sent {
                match object {
                    Ok(object) => changed |= self.install_write(writer, pending, &object)?,
                    Err(err) => {
                        if err.kind() != io::ErrorKind::StorageFull {
                            failure = Some(err);
                        } else if failure.is_none() {
                            failure = Some(err);
                        }
                    }
                }
            }
            if failure
                .as_ref()
                .is_some_and(|err| err.kind() != io::ErrorKind::StorageFull)
            {
                break;
            }
        }
        failure.map_or(Ok(changed), |err| Err(err.into()))
    }

    /// The digest of the rows selected for this shard, and whether there are any.
    fn selection_digest(&self, bucket: u8) -> anyhow::Result<(String, bool)> {
        let mut after = String::new();
        let mut any = false;
        let mut digest = Sha256::new();
        while let Some(row) = self.shelf.cloud_next_selected(bucket, &after)? {
            any = true;
            digest.update(row.digest);
            after = row.uid;
        }
        Ok((format!("{:x}", digest.finalize()), any))
    }

    /// Rows of this device's previous write that the next write keeps one by one: those of
    /// objects now withheld from Drive (a private collection, or an item only in private or
    /// not-backed-up collections). Deleted and protected items are not kept, and neither is any
    /// row the current record replaces, so a mixed item loses its old not-backed-up membership.
    /// A row withheld until now that may be published again is selected here, so it is not lost
    /// while it waits for other devices to cover it. Returns the kept rows by uid and whether the
    /// selection changed or a kept row was stripped for a Drive removal.
    fn kept_rows(
        &self,
        bucket: u8,
        writes: &[CloudWrite],
        removed: &BTreeSet<String>,
    ) -> anyhow::Result<(BTreeMap<String, CloudRecord>, bool, bool)> {
        let mut kept = BTreeMap::new();
        let mut reclaimed = false;
        let mut stripped = false;
        let sources = writes
            .iter()
            .filter(|write| write.bucket == bucket && write.phase == 1)
            .chain(
                writes
                    .iter()
                    .filter(|write| write.bucket == bucket && write.phase == 3),
            );
        for write in sources {
            let outcome = self.read_written_state(write, |mut record| {
                if kept.contains_key(record.uid()) {
                    return Ok(());
                }
                let kind = kind(&record);
                let mut emptied = false;
                if let CloudRecord::Item(item) = &mut record {
                    // "Remove it from Drive": a kept row loses its memberships there, and leaves
                    // when the row was in no other collection.
                    let before = item.memberships.len();
                    item.memberships.retain(|uid, _| !removed.contains(uid));
                    stripped |= item.memberships.len() < before;
                    emptied = item.memberships.len() < before
                        && !item.memberships.values().any(|member| member.v);
                    let before = item.keys.len();
                    item.keys.retain(|key| {
                        key.split_once('/')
                            .is_none_or(|(uid, _)| !removed.contains(uid))
                    });
                    stripped |= item.keys.len() < before;
                }
                if !emptied && self.shelf.cloud_preserves(kind, record.uid())? {
                    kept.insert(record.uid().to_owned(), record);
                } else if let Some(local) = self.shelf.cloud_record(kind, record.uid())? {
                    let digest = fingerprint(&local)?;
                    reclaimed |= wire::bucket(&local) == bucket
                        && !self.shelf.cloud_selected(kind, local.uid(), &digest)?
                        && self.shelf.cloud_claim_row(kind, local.uid(), &digest)?;
                } else {
                    // Kept so far, and now removed from Drive altogether.
                    stripped = true;
                }
                Ok(())
            });
            match outcome {
                Ok(()) => {}
                // A damaged write keeps its existing checksum-based handling.
                Err(err) if invalid_state(&err) => {}
                Err(err) => return Err(err),
            }
        }
        Ok((kept, reclaimed, stripped))
    }

    fn prepare_write(
        &mut self,
        writes: &[CloudWrite],
        writer: &str,
        bucket: u8,
        now: i64,
        flush: bool,
        removed: &BTreeSet<String>,
    ) -> anyhow::Result<Option<PreparedWrite>> {
        let active = writes
            .iter()
            .find(|write| write.bucket == bucket && write.phase == 1);
        let mut pending = writes
            .iter()
            .find(|write| write.bucket == bucket && write.phase == 0);
        if !flush && self.shelf.cloud_bucket_waiting(bucket, now)? && self.takeover.is_empty() {
            return Ok(None);
        }
        let retired = writes
            .iter()
            .any(|write| write.bucket == bucket && write.phase == 3);
        let (mut digest, any) = self.selection_digest(bucket)?;
        if !any && active.is_none() && !retired {
            if let Some(pending) = pending {
                self.abandon_write(pending)?;
            }
            self.removal_clean(bucket)?;
            return Ok(None);
        }
        let mut kept = None;
        if let Some(active) = active.filter(|write| write.digest == digest && !retired) {
            let clean = self
                .removal
                .as_ref()
                .is_some_and(|(_, clean)| clean.contains(&bucket));
            if !removed.is_empty() && !clean {
                kept = Some(self.kept_rows(bucket, writes, removed)?);
            }
            // A selection digest omits previously withheld rows. Their memberships
            // can still change when a collection is removed from Drive.
            if kept
                .as_ref()
                .is_none_or(|(_, reclaimed, stripped)| !reclaimed && !stripped)
            {
                if let Some(pending) = pending.take() {
                    self.abandon_write(pending)?;
                }
                self.removal_clean(bucket)?;
                if self.shelf.cloud_object_health(&active.key)? == Some(1) {
                    return Ok(None);
                }
                // A just-recovered write may precede the store's change feed.
                match self.verify_write(active) {
                    Ok(()) => return Ok(None),
                    Err(err) if missing(&err) || invalid_state(&err) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        let (mut kept, reclaimed, _) =
            kept.map_or_else(|| self.kept_rows(bucket, writes, removed), Ok)?;
        if reclaimed {
            digest = self.selection_digest(bucket)?.0;
        }
        let mut after = String::new();
        let mut records = BufWriter::new(tempfile::tempfile()?);
        let mut line = Vec::new();
        let mut aliases = 0;
        let mut kept_files = Vec::new();
        let mut write_line = |record: &CloudRecord, records: &mut BufWriter<File>| {
            aliases |= alias_buckets(record);
            line.clear();
            serde_json::to_writer(&mut line, record)?;
            if line.len() as u64 >= LINE_BYTES {
                return Err(anyhow::Error::from(invalid()));
            }
            records.write_all(&line)?;
            records.write_all(b"\n")?;
            Ok(())
        };
        loop {
            let row = self.shelf.cloud_next_selected(bucket, &after)?;
            // Rows kept from the previous write go in uid order between the selected ones.
            while let Some(entry) = kept.first_entry() {
                if row.as_ref().is_some_and(|row| entry.key() >= &row.uid) {
                    if entry.key() == &row.as_ref().unwrap().uid {
                        entry.remove();
                    }
                    break;
                }
                let record = entry.remove();
                if let Some((hash, _)) = content_file(&record) {
                    kept_files.push(hash.to_owned());
                }
                write_line(&record, &mut records)?;
            }
            let Some(row) = row else {
                break;
            };
            let kind = i64::from(bucket != COLLECTIONS);
            let record = self
                .shelf
                .cloud_record(kind, &row.uid)?
                .ok_or_else(invalid)?;
            if fingerprint(&record)? != row.digest {
                self.work.insert(bucket);
                anyhow::bail!("library changed while preparing cloud state");
            }
            write_line(&record, &mut records)?;
            after = row.uid;
        }
        let mut records = records.into_inner().map_err(|err| err.into_error())?;
        let mut key = pending.filter(|write| write.digest == digest).map_or_else(
            || StateKey::path(writer, bucket, &format!("{:032x}", random::<u128>())),
            |write| write.key.clone(),
        );
        let mut body = tempfile::NamedTempFile::new_in(self.cache.path())?;
        write_state_to(
            &StateKey::parse(&key).ok_or_else(invalid)?,
            &self.device,
            &mut records,
            body.as_file_mut(),
        )?;
        let mut checksum = file_checksum(body.as_file_mut())?;
        if let Some(pending) = pending {
            if pending.key != key || pending.checksum != checksum {
                self.abandon_write(pending)?;
                if pending.key == key {
                    key = StateKey::path(writer, bucket, &format!("{:032x}", random::<u128>()));
                    body.as_file().set_len(0)?;
                    write_state_to(
                        &StateKey::parse(&key).ok_or_else(invalid)?,
                        &self.device,
                        &mut records,
                        body.as_file_mut(),
                    )?;
                    checksum = file_checksum(body.as_file_mut())?;
                }
            }
        }
        let bytes = body.as_file().metadata()?.len();
        if pending.is_none_or(|write| write.key != key) {
            self.shelf
                .cloud_begin_write(&key, bucket, &digest, &checksum)?;
        }
        Ok(Some(PreparedWrite {
            write: CloudWrite {
                key,
                bucket,
                digest,
                checksum,
                phase: 0,
            },
            aliases,
            body,
            bytes,
            kept_files,
        }))
    }

    fn install_write(
        &mut self,
        writer: &str,
        pending: PreparedWrite,
        object: &Object,
    ) -> anyhow::Result<bool> {
        let PreparedWrite {
            write,
            aliases,
            body,
            kept_files,
            ..
        } = pending;
        let bucket = write.bucket;
        self.shelf
            .cloud_object_put(object, Some((writer, bucket)))?;
        match object.sha256.as_deref().map_or_else(
            || self.verify_write(&write),
            |hash| {
                if hash == write.checksum {
                    Ok(())
                } else {
                    Err(invalid().into())
                }
            },
        ) {
            Ok(()) => {}
            Err(err) if invalid_state(&err) => {
                self.invalidate_state(&write.key, write.bucket)?;
                self.shelf.cloud_drop_write(&write.key)?;
                return Ok(false);
            }
            Err(err) => return Err(err),
        }
        let _ = body.persist(self.cache_path(&write.key));
        self.shelf
            .cloud_index_state(&write.key, Some(&self.device), aliases)?;
        self.shelf.cloud_own_references(&write.key, bucket)?;
        for hash in &kept_files {
            self.shelf.cloud_reference(&write.key, hash)?;
        }
        self.shelf.cloud_commit_write(&write.key)?;
        self.removal_clean(bucket)?;
        if self.shelf.cloud_commit_coverage(bucket)? {
            self.shelf.cloud_mark_rebuild(bucket)?;
        }
        if let Some(hub) = &self.hub {
            hub.published(&write.key);
        }
        Ok(true)
    }

    fn read_written_state(
        &self,
        write: &CloudWrite,
        visit: impl FnMut(CloudRecord) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let state = StateKey::parse(&write.key).ok_or_else(invalid)?;
        let source: Box<dyn Read> = match File::open(self.cache_path(&write.key)) {
            Ok(file) => Box::new(file),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                match self.store.get(&write.key, 0) {
                    Ok(source) => source,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => return Err(err.into()),
                }
            }
            Err(err) => return Err(err.into()),
        };
        read_state(&state, source, visit)?;
        Ok(())
    }

    fn cleanup_writes(&mut self) -> anyhow::Result<()> {
        let mut pending = Vec::new();
        for write in self
            .shelf
            .cloud_writes()?
            .into_iter()
            .filter(|write| write.phase == 2)
        {
            if self.shelf.cloud_object_health(&write.key)? == Some(-1) {
                self.shelf.cloud_drop_write(&write.key)?;
            } else {
                pending.push(write);
            }
        }
        let mut pending = pending.into_iter();
        loop {
            let batch: Vec<_> = pending.by_ref().take(STATE_WRITERS).collect();
            if batch.is_empty() {
                return Ok(());
            }
            let store = self.store.clone();
            for (write, deleted) in parallel(batch, |write| {
                let result = store.delete_verified(&write.key, &write.checksum);
                (write, result)
            }) {
                self.finish_abandoned(&write, deleted?)?;
            }
        }
    }

    fn abandon_write(&mut self, write: &CloudWrite) -> anyhow::Result<()> {
        if self.shelf.cloud_object_health(&write.key)? == Some(-1) {
            self.shelf.cloud_drop_write(&write.key)?;
            return Ok(());
        }
        let deleted = self.store.delete_verified(&write.key, &write.checksum)?;
        self.finish_abandoned(write, deleted)
    }

    fn finish_abandoned(
        &mut self,
        write: &CloudWrite,
        deleted: Option<bool>,
    ) -> anyhow::Result<()> {
        match deleted {
            Some(true) => {
                self.shelf.cloud_object_drop(&write.key)?;
                self.drop_cached(&write.key)?;
            }
            Some(false) => self.invalidate_state(&write.key, write.bucket)?,
            // Inventory can lag a damaged or foreign replacement at the same key.
            None => match self.verify_write(write) {
                Ok(()) => self.remove_object(&write.key)?,
                Err(err) if missing(&err) => self.remove_object(&write.key)?,
                Err(err) if invalid_state(&err) => {
                    self.invalidate_state(&write.key, write.bucket)?
                }
                Err(err) => return Err(err),
            },
        }
        self.shelf.cloud_drop_write(&write.key)?;
        Ok(())
    }

    fn invalidate_state(&mut self, key: &str, bucket: u8) -> anyhow::Result<()> {
        // A checksum mismatch can also indicate a valid foreign replacement.
        // Exclude the object until its current contents are indexed.
        let aliases = self.shelf.cloud_object_aliases(key)?;
        self.expand_deleted_aliases(bucket, aliases)?;
        self.shelf.cloud_index_state(key, None, 0)?;
        self.shelf.cloud_mark_rebuild(bucket)?;
        self.full = true;
        self.dirty = true;
        Ok(())
    }

    fn finish_takeovers(
        &mut self,
        removed: Option<&BTreeSet<String>>,
        now: i64,
    ) -> anyhow::Result<()> {
        if self.takeover.is_empty() {
            return Ok(());
        }
        let writes = self.shelf.cloud_writes()?;
        let mut verified = [false; 65];
        for write in writes.iter().filter(|write| write.phase == 1) {
            // A rejected replacement can leave an older, healthy write for this
            // shard. It cannot cover rows selected for the replacement.
            if self.selection_digest(write.bucket)?.0 != write.digest {
                continue;
            }
            match self.verify_write(write) {
                Ok(()) => verified[usize::from(write.bucket)] = true,
                Err(err) if files::network_down(&err) => return Err(err),
                Err(_) => {}
            }
        }
        for key in std::mem::take(&mut self.takeover) {
            let state = StateKey::parse(&key).ok_or_else(invalid)?;
            let mut safe = true;
            let outcome = (|| {
                let cached = file_checksum(&mut File::open(self.cache_path(&key))?)?;
                let mut fresh = DigestReader {
                    source: self.store.get(&key, 0)?,
                    digest: Sha256::new(),
                };
                let device = read_state(&state, &mut fresh, |record| {
                    self.shelf.cloud_validate(&record)?;
                    let kind = kind(&record);
                    let current = self.shelf.cloud_record(kind, record.uid())?;
                    safe &= match current {
                        Some(local) => {
                            verified[usize::from(bucket(&local))]
                                && self.shelf.cloud_selected(
                                    kind,
                                    local.uid(),
                                    &fingerprint(&local)?,
                                )?
                        }
                        None => false,
                    };
                    Ok(())
                })?;
                if format!("{:x}", fresh.digest.finalize()) != cached {
                    return Err(invalid().into());
                }
                Ok(device)
            })();
            let device = match outcome {
                Ok(device) => device,
                Err(err) if files::network_down(&err) => return Err(err),
                Err(err) if invalid_state(&err) => {
                    self.invalidate_state(&key, state.bucket)?;
                    continue;
                }
                Err(err) if missing(&err) => {
                    self.full = true;
                    self.dirty = true;
                    continue;
                }
                Err(_) => continue,
            };
            if safe
                && (removed.is_some_and(|ids| ids.contains(&device))
                    || self
                        .shelf
                        .cloud_writer_modified(state.writer)?
                        .is_some_and(|modified| modified <= now.saturating_sub(SILENT)))
            {
                let aliases = self.shelf.cloud_object_aliases(&key)?;
                self.remove_object(&key)?;
                self.shelf.cloud_mark_rebuild(state.bucket)?;
                self.expand_deleted_aliases(state.bucket, aliases)?;
            }
        }
        Ok(())
    }

    fn remove_object(&mut self, key: &str) -> anyhow::Result<()> {
        ignore_missing(self.store.delete(key))?;
        self.shelf.cloud_object_drop(key)?;
        self.drop_cached(key)?;
        Ok(())
    }

    fn clean_unused(&mut self, now: i64) -> anyhow::Result<()> {
        for (start, end) in [(BLOB, BLOB_END), (THUMB, THUMB_END)] {
            self.shelf.cloud_age_blobs(start, end, now)?;
            let mut after = start.to_owned();
            while let Some(key) = self.shelf.cloud_next_unused(&after, end, now)? {
                self.remove_object(&key)?;
                after = key;
            }
        }
        Ok(())
    }
}

fn parallel<T: Send, R: Send>(mut inputs: Vec<T>, run: impl Fn(T) -> R + Sync) -> Vec<R> {
    if inputs.len() <= 1 {
        return inputs.pop().into_iter().map(run).collect();
    }
    std::thread::scope(|scope| {
        let run = &run;
        let jobs: Vec<_> = inputs
            .into_iter()
            .map(|input| scope.spawn(move || run(input)))
            .collect();
        jobs.into_iter()
            .map(|job| {
                job.join()
                    .unwrap_or_else(|err| std::panic::resume_unwind(err))
            })
            .collect()
    })
}

/// Groups merges into bounded transactions.
struct Batch<'a> {
    shelf: &'a SqliteStore,
    aggregate: bool,
    records: Vec<CloudRecord>,
    bytes: usize,
}

impl<'a> Batch<'a> {
    fn new(shelf: &'a SqliteStore, aggregate: bool) -> Self {
        Self {
            shelf,
            aggregate,
            records: Vec::new(),
            bytes: 0,
        }
    }

    fn push(&mut self, record: CloudRecord) -> anyhow::Result<()> {
        if let CloudRecord::Item(item) = &record {
            self.bytes += item
                .content
                .as_ref()
                .and_then(|content| content.v.text.as_ref())
                .map_or(0, String::len);
        }
        self.records.push(record);
        if self.records.len() >= 128 || self.bytes >= 256 * 1024 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        if !self.records.is_empty() {
            self.bytes = 0;
            self.shelf
                .cloud_apply(self.records.drain(..), self.aggregate)?;
        }
        Ok(())
    }
}

fn cache_path(cache: &Path, key: &str) -> PathBuf {
    cache.join(format!("{:x}", Sha256::digest(key.as_bytes())))
}

fn cached_state(
    store: &impl ObjectStore,
    cache: &Path,
    object: &Object,
) -> anyhow::Result<PathBuf> {
    let path = cache_path(cache, &object.key);
    if object.bytes > STATE_BYTES + 1024 * 1024 {
        return Err(invalid().into());
    }
    if !path.is_file() {
        let mut target = tempfile::NamedTempFile::new_in(cache)?;
        let source = store.get(&object.key, 0)?;
        if io::copy(
            &mut source.take(object.bytes.saturating_add(1)),
            &mut target,
        )? != object.bytes
        {
            // An incomplete transport read says nothing about the stored bytes.
            // Leave the inventory entry unverified so the next poll retries it.
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        target.persist(&path)?;
    }
    Ok(path)
}

struct DigestReader<R> {
    source: R,
    digest: Sha256,
}

impl<R: Read> Read for DigestReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        self.digest.update(&buffer[..count]);
        Ok(count)
    }
}

fn file_checksum(file: &mut File) -> io::Result<String> {
    let mut digest = Sha256::new();
    io::copy(file, &mut digest)?;
    file.rewind()?;
    Ok(format!("{:x}", digest.finalize()))
}

fn invalid_state(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|err| err.kind() == io::ErrorKind::InvalidData)
        || matches!(
            error.downcast_ref(),
            Some(cloudwind_shelf_core::ShelfError::InvalidInput(_))
        )
}

fn blob_key(key: &str) -> bool {
    key.strip_prefix(BLOB)
        .or_else(|| key.strip_prefix(THUMB))
        .is_some_and(|hash| hex(hash, 64))
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|err| err.kind() == io::ErrorKind::NotFound)
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
pub(crate) mod tests;
