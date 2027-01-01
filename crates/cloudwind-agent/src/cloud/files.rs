use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
};

use cloudwind_shelf_core::sqlite::{CloudFileRow, LibraryPending, SqliteStore};
use sha2::{Digest, Sha256};

use super::{parallel, wire::*, Engine, Limits, ObjectStore, Status, Upload, CHUNK_BYTES};
use crate::peer::{
    receive::{receive_blob_part, BlobPart},
    PeerError,
};

const SMALL_FILE: u64 = 5 * 1024 * 1024;
const FILE_WORKERS: usize = 4;
const THUMB_BYTES: u64 = 30 * 1024;

pub trait LanFiles: Send + Sync {
    /// Returns true after installing the verified file. Check `allowed` between chunks.
    fn fetch(&self, item: &LibraryPending, allowed: &dyn Fn() -> bool) -> io::Result<bool>;
    /// Moves whenever a collection-capable LAN peer becomes connected.
    fn epoch(&self) -> u64 {
        0
    }
    /// Release partial LAN copies once the same blob has arrived from the store.
    fn discard_completed_parts(&self, _hash: &str) {}
}

/// Files of shared items that may not be on this computer, whatever route brings them. The shelf
/// uses only this. The cloud service installs it in `Runtime`, also while signed out (LAN only).
pub trait ItemFiles: Send + Sync {
    /// Starts downloading at once and returns immediately.
    fn fetch(&self, uids: Vec<String>) -> FetchTicket;
    /// Downloads ahead of need. It never holds up what the user asks for.
    fn prefetch(&self, _uids: Vec<String>) {}
    fn availability(&self, uid: &str) -> anyhow::Result<Option<FileAvailability>>;
    fn automatic_download_bytes(&self) -> u64 {
        0
    }
    /// How far the copy of an item in Google Drive is. `None`: it does not go there.
    fn backup_state(&self, _uid: &str) -> Option<BackupState> {
        None
    }
    /// Blocks on the network. Call it from a worker thread.
    fn thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>>;
}

pub(super) fn lan_only(shelf: Arc<SqliteStore>, lan: Arc<dyn LanFiles>) -> Arc<dyn ItemFiles> {
    let files = FileHandle::with_cache(shelf, Arc::new(LanOnly), None);
    files.set_lan_files(Some(lan));
    Arc::new(files)
}

struct LanOnly;

impl ObjectStore for LanOnly {
    fn put(&self, _: &str, _: Upload<'_>) -> io::Result<super::Object> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn get(&self, _: &str, _: u64) -> io::Result<Box<dyn Read + Send>> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn list(&self, _: &str) -> io::Result<super::Listing<'_, super::Object>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn changed(&self, _: Option<&str>) -> io::Result<super::Changes<'_>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn delete(&self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn usage(&self) -> io::Result<super::Usage> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl<S: ObjectStore> ItemFiles for FileHandle<S> {
    fn fetch(&self, uids: Vec<String>) -> FetchTicket {
        self.fetch_now(uids)
    }

    fn prefetch(&self, uids: Vec<String>) {
        self.fetch_later(uids);
    }

    fn automatic_download_bytes(&self) -> u64 {
        if self.inner.cache.is_none() {
            u64::MAX
        } else {
            Limits::default().automatic_download_bytes
        }
    }

    fn availability(&self, uid: &str) -> anyhow::Result<Option<FileAvailability>> {
        self.file_availability(uid)
    }

    fn backup_state(&self, uid: &str) -> Option<BackupState> {
        self.inner.cache.as_ref()?;
        self.item_backup_state(uid).ok().flatten()
    }

    fn thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.fetch_thumbnail(uid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupState {
    Waiting,
    BackedUp,
    OverLimit,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileAvailability {
    pub item: LibraryPending,
    pub here: bool,
    pub in_cloud: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Waiting,
    Transferring,
    Here,
    Unavailable,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchProgress {
    pub uid: String,
    pub bytes: u64,
    pub total: u64,
    pub state: FileState,
}

pub struct FetchTicket {
    items: Vec<Arc<Mutex<FetchProgress>>>,
}

impl FetchTicket {
    #[cfg(test)]
    pub(crate) fn from_test_progress(progress: Vec<FetchProgress>) -> Self {
        Self {
            items: progress
                .into_iter()
                .map(|item| Arc::new(Mutex::new(item)))
                .collect(),
        }
    }

    pub fn progress(&self) -> Vec<FetchProgress> {
        self.items
            .iter()
            .map(|item| item.lock().unwrap().clone())
            .collect()
    }

    pub fn all_here(&self) -> bool {
        self.items
            .iter()
            .all(|item| item.lock().unwrap().state == FileState::Here)
    }

    pub fn finished(&self) -> bool {
        self.items.iter().all(|item| {
            matches!(
                item.lock().unwrap().state,
                FileState::Here | FileState::Unavailable | FileState::Error
            )
        })
    }
}

type Request = Arc<Mutex<FetchProgress>>;

fn new_request(uid: String) -> Request {
    Arc::new(Mutex::new(FetchProgress {
        uid,
        bytes: 0,
        total: 0,
        state: FileState::Waiting,
    }))
}

#[derive(Default)]
struct UploadBudget {
    used: Option<u64>,
    free: Option<u64>,
}

struct Work {
    queue: VecDeque<Request>,
    later: VecDeque<String>,
    active: Vec<Request>,
    background: bool,
    pending: BTreeSet<u8>,
    retry_at: i64,
    pass_error: bool,
    network_error: Option<io::ErrorKind>,
    status: [Status; COLLECTIONS as usize],
}

impl Default for Work {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            later: VecDeque::new(),
            active: Vec::new(),
            background: false,
            pending: BTreeSet::new(),
            retry_at: i64::MIN,
            pass_error: false,
            network_error: None,
            status: [Status::default(); COLLECTIONS as usize],
        }
    }
}

struct Transfers<S> {
    shelf: Arc<SqliteStore>,
    store: Arc<S>,
    cache: Option<Arc<tempfile::TempDir>>,
    stopped: AtomicBool,
    done: Condvar,
    on_work: OnceLock<Box<dyn Fn() + Send + Sync>>,
    hub: OnceLock<std::sync::Weak<super::hub::Socket>>,
    lan: Mutex<Option<Arc<dyn LanFiles>>>,
    work: Mutex<Work>,
    now: AtomicI64,
    generation: AtomicU64,
}

/// A cloneable handle for immediate file requests. Workers exist only while work is queued.
pub struct FileHandle<S> {
    inner: Arc<Transfers<S>>,
}

impl<S> Clone for FileHandle<S> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<S: ObjectStore, C: Fn() -> i64> Engine<S, C> {
    pub fn set_lan_files(&self, lan: Option<Arc<dyn LanFiles>>) {
        self.file_handle().set_lan_files(lan);
    }

    pub fn fetch_now(&self, uids: impl IntoIterator<Item = String>) -> FetchTicket {
        self.file_handle().fetch_now(uids)
    }

    pub fn file_availability(&self, uid: &str) -> anyhow::Result<Option<FileAvailability>> {
        self.file_handle().file_availability(uid)
    }

    pub fn item_backup_state(&self, uid: &str) -> anyhow::Result<Option<BackupState>> {
        self.file_handle().item_backup_state(uid)
    }

    pub fn fetch_thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.file_handle().fetch_thumbnail(uid)
    }
}

impl<S: ObjectStore> FileHandle<S> {
    pub(super) fn new(
        shelf: Arc<SqliteStore>,
        store: Arc<S>,
        cache: Arc<tempfile::TempDir>,
    ) -> Self {
        Self::with_cache(shelf, store, Some(cache))
    }

    fn with_cache(
        shelf: Arc<SqliteStore>,
        store: Arc<S>,
        cache: Option<Arc<tempfile::TempDir>>,
    ) -> Self {
        Self {
            inner: Arc::new(Transfers {
                shelf,
                store,
                cache,
                stopped: AtomicBool::new(false),
                done: Condvar::new(),
                on_work: OnceLock::new(),
                hub: OnceLock::new(),
                lan: Mutex::new(None),
                work: Mutex::new(Work::default()),
                now: AtomicI64::new(0),
                generation: AtomicU64::new(0),
            }),
        }
    }

    pub fn set_lan_files(&self, lan: Option<Arc<dyn LanFiles>>) {
        *self.inner.lan.lock().unwrap() = lan;
    }

    pub(super) fn set_time(&self, now: i64) {
        self.inner.now.store(now, Ordering::Relaxed);
    }

    pub(super) fn interrupt(&self) {
        self.inner.generation.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn on_work(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.inner.on_work.set(Box::new(wake));
    }

    pub(super) fn attach_hub(&self, hub: std::sync::Weak<super::hub::Socket>) {
        let _ = self.inner.hub.set(hub);
    }

    fn published(&self, key: &str) {
        if let Some(hub) = self.inner.hub.get().and_then(std::sync::Weak::upgrade) {
            hub.published(key);
        }
    }

    fn wake(&self) {
        if let Some(wake) = self.inner.on_work.get() {
            wake();
        }
    }

    pub(super) fn next_due(&self, now: i64) -> i64 {
        let work = self.inner.work.lock().unwrap();
        if work.background || !work.active.is_empty() {
            now.saturating_add(1)
        } else if !work.pending.is_empty() {
            work.retry_at.max(now.saturating_add(1))
        } else {
            i64::MAX
        }
    }

    pub(super) fn take_error(&self) -> Option<io::ErrorKind> {
        self.inner.work.lock().unwrap().network_error.take()
    }

    pub(super) fn stop(&self) {
        self.inner.stopped.store(true, Ordering::Relaxed);
        self.interrupt();
        let mut work = self.inner.work.lock().unwrap();
        work.later.clear();
        for request in work.queue.drain(..) {
            request.lock().unwrap().state = FileState::Unavailable;
        }
        while work.background || !work.active.is_empty() {
            work = self.inner.done.wait(work).unwrap();
        }
    }

    pub(super) fn status(&self) -> Status {
        let work = self.inner.work.lock().unwrap();
        let mut total = Status {
            error: work.pass_error,
            ..Status::default()
        };
        for status in work.status {
            total.waiting += status.waiting;
            total.backed_up += status.backed_up;
            total.over_limit += status.over_limit;
            total.error |= status.error;
            total.file_problem = total.file_problem.or(status.file_problem);
        }
        total
    }

    /// Starts up to four downloads without waiting for a sync tick. The handle owns pending
    /// requests so dropping the ticket only cancels observation.
    pub fn fetch_now(&self, uids: impl IntoIterator<Item = String>) -> FetchTicket {
        let mut ticket = Vec::new();
        let mut work = self.inner.work.lock().unwrap();
        for uid in uids {
            if let Some(request) = work
                .active
                .iter()
                .chain(&work.queue)
                .find(|request| request.lock().unwrap().uid == uid)
            {
                ticket.push(request.clone());
                continue;
            }
            let request = new_request(uid);
            ticket.push(request.clone());
            if self.inner.stopped.load(Ordering::Relaxed) {
                request.lock().unwrap().state = FileState::Unavailable;
            } else {
                work.queue.push_back(request);
            }
        }
        self.interrupt();
        self.start_queued(&mut work);
        FetchTicket { items: ticket }
    }

    fn fetch_later(&self, uids: Vec<String>) {
        let mut work = self.inner.work.lock().unwrap();
        if !self.inner.stopped.load(Ordering::Relaxed) {
            work.later = uids.into();
            self.start_queued(&mut work);
        }
    }

    /// Downloads what can be downloaded already, while the engine is still busy with the rest.
    pub(super) fn start_waiting(&self, max: u64) {
        if !self.inner.work.lock().unwrap().active.is_empty() {
            return;
        }
        let Ok(uids) = self.inner.shelf.cloud_waiting_files(BLOB, max) else {
            return;
        };
        if uids.is_empty() {
            return;
        }
        let mut work = self.inner.work.lock().unwrap();
        if !self.inner.stopped.load(Ordering::Relaxed) {
            for uid in uids {
                if !work.later.contains(&uid) {
                    work.later.push_back(uid);
                }
            }
            self.start_queued(&mut work);
        }
    }

    fn start_queued(&self, work: &mut Work) {
        while work.active.len() < 4 {
            let request = work.queue.pop_front().or_else(|| {
                if work.active.len() >= 2 {
                    return None;
                }
                while let Some(uid) = work.later.pop_front() {
                    if !work.active.iter().any(|r| r.lock().unwrap().uid == uid) {
                        return Some(new_request(uid));
                    }
                }
                None
            });
            let Some(request) = request else {
                break;
            };
            work.active.push(request.clone());
            let handle = self.clone();
            std::thread::spawn(move || {
                handle.run_request(&request);
                let mut work = handle.inner.work.lock().unwrap();
                work.active.retain(|active| !Arc::ptr_eq(active, &request));
                work.pending
                    .insert(item_bucket(&request.lock().unwrap().uid));
                handle.start_queued(&mut work);
                handle.close_if_idle(&work);
                handle.inner.done.notify_all();
                handle.wake();
            });
        }
    }

    fn run_request(&self, request: &Request) {
        let uid = request.lock().unwrap().uid.clone();
        let result = (|| -> anyhow::Result<FileState> {
            let Some(item) = self.inner.shelf.cloud_pending_item(&uid)? else {
                return Ok(FileState::Unavailable);
            };
            {
                let mut progress = request.lock().unwrap();
                progress.total = item.size;
                progress.state = FileState::Transferring;
            }
            let fetched = self.fetch(
                &item,
                true,
                || !self.inner.stopped.load(Ordering::Relaxed),
                |bytes| {
                    request.lock().unwrap().bytes = bytes;
                },
            );
            if let Err(err) = &fetched {
                if self.inner.cache.is_none() || self.inner.stopped.load(Ordering::Relaxed) {
                    return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                }
                if network_down(err) {
                    self.inner.work.lock().unwrap().network_error = io_kind(err);
                }
                self.inner.shelf.cloud_file_error(
                    &item.sha256,
                    false,
                    self.inner.now.load(Ordering::Relaxed),
                    corrupt(err),
                )?;
            }
            Ok(if fetched? {
                FileState::Here
            } else {
                FileState::Unavailable
            })
        })();
        let mut progress = request.lock().unwrap();
        progress.state = result.unwrap_or(FileState::Error);
        if progress.state == FileState::Here {
            progress.bytes = progress.total;
        }
    }

    fn refresh_bucket_counts(&self, limits: Limits, buckets: &BTreeSet<u8>) -> bool {
        let mut updates = Vec::with_capacity(buckets.len());
        for &bucket in buckets {
            if let Ok(counts) =
                self.inner
                    .shelf
                    .cloud_refresh_file_counts(bucket, BLOB, limits.file_bytes)
            {
                updates.push((bucket, counts));
            }
        }
        let mut work = self.inner.work.lock().unwrap();
        let mut changed = false;
        for (bucket, (backed_up, waiting, over_limit)) in updates {
            let entry = &mut work.status[bucket as usize];
            if (entry.backed_up, entry.waiting, entry.over_limit)
                != (backed_up, waiting, over_limit)
            {
                entry.backed_up = backed_up;
                entry.waiting = waiting;
                entry.over_limit = over_limit;
                changed = true;
            }
        }
        changed
    }

    pub(super) fn start_background(&self, limits: Limits, buckets: BTreeSet<u8>) {
        if !buckets.is_empty() {
            self.refresh_bucket_counts(limits, &buckets);
        }
        let mut work = self.inner.work.lock().unwrap();
        work.pending.extend(buckets);
        let now = self.inner.now.load(Ordering::Relaxed);
        if self.inner.stopped.load(Ordering::Relaxed)
            || work.pending.is_empty()
            || work.background
            || !work.active.is_empty()
            || !work.queue.is_empty()
            || now < work.retry_at
        {
            return;
        }
        let buckets = std::mem::take(&mut work.pending);
        let generation = self.inner.generation.load(Ordering::Relaxed);
        let handle = self.clone();
        work.background = true;
        std::thread::spawn(move || {
            let result = handle.sync_files(limits, generation, &buckets);
            let mut work = handle.inner.work.lock().unwrap();
            if let Ok(status) = result {
                work.pass_error = false;
                for bucket in buckets {
                    work.status[bucket as usize] = status[bucket as usize];
                }
            } else {
                if !result.as_ref().err().is_some_and(paused) {
                    if let Err(err) = &result {
                        eprintln!(
                            "Cloud backup files: {}",
                            super::service::backup_error_detail(err)
                        );
                    }
                    work.pass_error = true;
                    if let Some(error) = result.as_ref().err().filter(|err| network_down(err)) {
                        work.network_error = io_kind(error);
                    }
                    work.retry_at = now.saturating_add(5);
                }
                work.pending.extend(buckets);
            }
            work.background = false;
            handle.close_if_idle(&work);
            handle.inner.done.notify_all();
            handle.wake();
        });
    }

    pub(super) fn close_idle(&self) {
        self.close_if_idle(&self.inner.work.lock().unwrap());
    }

    fn close_if_idle(&self, work: &Work) {
        if !work.background && work.active.is_empty() && work.queue.is_empty() {
            self.inner.store.close_idle();
        }
    }

    #[cfg(test)]
    pub(super) fn wait_idle(&self) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let work = self.inner.work.lock().unwrap();
            if !work.background && work.active.is_empty() && work.queue.is_empty() {
                return;
            }
            drop(work);
            assert!(
                std::time::Instant::now() < until,
                "file workers did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub fn file_availability(&self, uid: &str) -> anyhow::Result<Option<FileAvailability>> {
        let Some(item) = self.inner.shelf.cloud_pending_item(uid)? else {
            return Ok(None);
        };
        let here = self.inner.shelf.cloud_file_here(&item)?;
        let key = format!("{BLOB}{}", item.sha256);
        let in_cloud = self.inner.cache.is_some()
            && self.inner.shelf.cloud_object_size(&key)? == Some(item.size)
            && self.inner.shelf.cloud_object_health(&key)? != Some(-1);
        Ok(Some(FileAvailability {
            item,
            here,
            in_cloud,
        }))
    }

    pub fn item_backup_state(&self, uid: &str) -> anyhow::Result<Option<BackupState>> {
        let Some(record) = self.inner.shelf.cloud_record(1, uid)? else {
            return Ok(None);
        };
        let Some((record_backed_up, over)) = self.inner.shelf.cloud_backup_state(record.uid())?
        else {
            return Ok(Some(BackupState::Waiting));
        };
        let backed_up = record_backed_up
            && self
                .file_availability(record.uid())?
                .is_none_or(|file| file.in_cloud);
        let error = if let Some((hash, _)) = content_file(&record) {
            self.inner
                .shelf
                .cloud_file_error_state(hash, true)?
                .is_some()
                || self
                    .inner
                    .shelf
                    .cloud_file_error_state(hash, false)?
                    .is_some()
        } else {
            false
        };
        Ok(Some(if over {
            BackupState::OverLimit
        } else if error {
            BackupState::Error
        } else if backed_up {
            BackupState::BackedUp
        } else {
            BackupState::Waiting
        }))
    }

    fn sync_files(
        &self,
        limits: Limits,
        generation: u64,
        buckets: &BTreeSet<u8>,
    ) -> anyhow::Result<[Status; COLLECTIONS as usize]> {
        let allowed = || self.inner.generation.load(Ordering::Relaxed) == generation;
        let now = self.inner.now.load(Ordering::Relaxed);
        let shelf = &self.inner.shelf;
        let mut status = [Status::default(); COLLECTIONS as usize];
        let budget = Mutex::new(UploadBudget::default());
        let workers = self.inner.store.upload_parallelism().clamp(1, FILE_WORKERS);
        // One candidate per changed shard keeps small transfers first without a
        // library-sized sort or scan of file rows in other shards.
        let mut next = BTreeMap::new();
        for &bucket in buckets {
            if let Some(row) = shelf.cloud_next_file(bucket, 0, "")? {
                next.insert((row.bytes, row.uid.clone()), (bucket, row));
            }
        }
        while !next.is_empty() {
            if !allowed() {
                return Err(pause().into());
            }
            let mut batch = Vec::new();
            let mut hashes = BTreeSet::new();
            while let Some(((size, _), (_, row))) = next.first_key_value() {
                let local = row.record_backed_up
                    && shelf
                        .cloud_pending_item(&row.uid)?
                        .is_some_and(|item| shelf.cloud_file_here(&item).unwrap_or(false));
                if !batch.is_empty() && (!local || *size > SMALL_FILE || hashes.contains(&row.hash))
                {
                    break;
                }
                let ((size, uid), (bucket, row)) = next.pop_first().unwrap();
                hashes.insert(row.hash.clone());
                batch.push((bucket, row, local));
                if let Some(row) = shelf.cloud_next_file(bucket, size, &uid)? {
                    next.insert((row.bytes, row.uid.clone()), (bucket, row));
                }
                if !local || batch.len() == workers || size > SMALL_FILE {
                    break;
                }
            }
            let mut touched = BTreeSet::new();
            let mut batch_err = None;
            for (bucket, result) in parallel(batch, |(bucket, row, local)| {
                (
                    bucket,
                    self.sync_file(limits, now, row, local, &allowed, &budget),
                )
            }) {
                touched.insert(bucket);
                match result {
                    Ok(result) => {
                        let total = &mut status[bucket as usize];
                        total.backed_up += result.backed_up;
                        total.waiting += result.waiting;
                        total.over_limit += result.over_limit;
                        total.error |= result.error;
                        total.file_problem = total.file_problem.or(result.file_problem);
                    }
                    Err(err) => {
                        if batch_err.is_none() {
                            batch_err = Some(err);
                        }
                    }
                }
            }
            if !touched.is_empty() && self.refresh_bucket_counts(limits, &touched) {
                self.wake();
            }
            if let Some(err) = batch_err {
                return Err(err);
            }
        }
        Ok(status)
    }

    fn sync_file(
        &self,
        limits: Limits,
        now: i64,
        row: CloudFileRow,
        local: bool,
        allowed: &(impl Fn() -> bool + Sync),
        budget: &Mutex<UploadBudget>,
    ) -> anyhow::Result<Status> {
        let shelf = &self.inner.shelf;
        let mut status = Status::default();
        let key = format!("{BLOB}{}", row.hash);
        let cloud_size = shelf.cloud_object_size(&key)?;
        let health = shelf.cloud_object_health(&key)?;
        let mut backed = cloud_size == Some(row.bytes) && health != Some(-1);
        let mut over = !backed && row.bytes > limits.file_bytes;
        let retry = shelf.cloud_file_error_state(&row.hash, true)?;
        let eligible = shelf
            .cloud_record(1, &row.uid)?
            .is_some_and(|record| content_file(&record) == Some((row.hash.as_str(), row.bytes)));
        if eligible && row.record_backed_up && retry.is_none_or(|(retry, _)| now >= retry) {
            let upload = (|| -> anyhow::Result<()> {
                if backed && health == Some(0) && local {
                    backed = self.verify_blob(&key, &row, allowed)?;
                    shelf.cloud_mark_blob(&key, if backed { 1 } else { -1 })?;
                }
                if !backed {
                    over = row.bytes > limits.file_bytes;
                    if !over {
                        if let Some(blob) =
                            shelf.library_blob(&row.uid, &row.hash, limits.file_bytes)?
                        {
                            let added = blob.size.saturating_sub(cloud_size.unwrap_or(0));
                            if self.reserve_room(limits, budget, added, blob.size)? {
                                if cloud_size.is_some() {
                                    // This verified copy replaces a damaged one. Forget the
                                    // old object so a paused upload resumes next time.
                                    match self.inner.store.delete(&key) {
                                        Err(err) if err.kind() != io::ErrorKind::NotFound => {
                                            return Err(err.into())
                                        }
                                        _ => shelf.cloud_object_drop(&key)?,
                                    }
                                }
                                let mut reader = ChunkReader {
                                    source: blob.body,
                                    allowed,
                                };
                                let upload = Upload {
                                    bytes: blob.size,
                                    reader: &mut reader,
                                };
                                let object = if cloud_size.is_none() {
                                    self.inner.store.put_new(&key, upload)?
                                } else {
                                    self.inner.store.put(&key, upload)?
                                };
                                shelf.cloud_object_put(&object, None)?;
                                let valid = match object.sha256.as_deref() {
                                    Some(hash) => hash == row.hash,
                                    None => self.verify_blob(&key, &row, allowed)?,
                                };
                                shelf.cloud_mark_blob(&key, if valid { 1 } else { -1 })?;
                                if !valid {
                                    return Err(io::Error::from(io::ErrorKind::InvalidData).into());
                                }
                                self.published(&key);
                                shelf.cloud_clear_file_error(&row.hash, false)?;
                                backed = true;
                            } else {
                                over = true;
                                return Err(io::Error::from(io::ErrorKind::StorageFull).into());
                            }
                        }
                    }
                }
                if local {
                    self.upload_thumbnail(limits, &row.uid, &row.hash, budget)?;
                }
                Ok(())
            })();
            if let Err(err) = upload {
                if paused(&err) {
                    return Err(err);
                }
                shelf.cloud_file_error(&row.hash, true, now, false)?;
                if network_down(&err) {
                    return Err(err);
                }
                if !over {
                    status.file_problem = io_kind(&err);
                    if status.file_problem.is_none() {
                        return Err(err);
                    }
                }
                if !backed && io_kind(&err) == Some(io::ErrorKind::StorageFull) {
                    over = true;
                }
                status.error = true;
            } else {
                shelf.cloud_clear_file_error(&row.hash, true)?;
            }
        } else if retry.is_some() {
            over |= !backed && row.over_limit;
            status.error = true;
        }
        shelf.cloud_set_over_limit(&row.uid, over)?;
        if backed && row.record_backed_up {
            status.backed_up += 1;
        } else if over {
            status.over_limit += 1;
        } else {
            status.waiting += 1;
        }
        let retry_download = shelf.cloud_file_error_state(&row.hash, false)?;
        if backed
            && (row.bytes <= limits.automatic_download_bytes || retry_download.is_some())
            && retry_download.is_none_or(|(retry, _)| now >= retry)
        {
            if let Some(item) = shelf.cloud_pending_item(&row.uid)? {
                if let Err(err) = self.fetch(&item, false, allowed, |_| {}) {
                    if paused(&err) {
                        return Err(err);
                    }
                    shelf.cloud_file_error(&row.hash, false, now, corrupt(&err))?;
                    if network_down(&err) {
                        return Err(err);
                    }
                    status.file_problem = status.file_problem.or(io_kind(&err));
                    if io_kind(&err).is_none() {
                        return Err(err);
                    }
                    status.error = true;
                }
            }
        }
        status.error |= shelf.cloud_file_error_state(&row.hash, false)?.is_some();
        Ok(status)
    }

    fn verify_blob(
        &self,
        key: &str,
        row: &CloudFileRow,
        allowed: impl Fn() -> bool,
    ) -> anyhow::Result<bool> {
        let source = match self.inner.store.get(key, 0) {
            Ok(source) => source,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err.into()),
        };
        let reader = ChunkReader { source, allowed };
        let mut digest = Sha256::new();
        let count = io::copy(&mut reader.take(row.bytes.saturating_add(1)), &mut digest)?;
        Ok(count == row.bytes && format!("{:x}", digest.finalize()) == row.hash)
    }

    fn reserve_room(
        &self,
        limits: Limits,
        budget: &Mutex<UploadBudget>,
        added: u64,
        bytes: u64,
    ) -> anyhow::Result<bool> {
        let mut budget = budget.lock().unwrap();
        let UploadBudget { free, used } = &mut *budget;
        let total = match *used {
            Some(used) => used,
            None => {
                let total = self.inner.shelf.cloud_file_bytes()?;
                *used = Some(total);
                total
            }
        };
        if total.saturating_add(added) > limits.total_bytes {
            return Ok(false);
        }
        let available = match *free {
            Some(free) => free,
            None => {
                let value = self.inner.store.usage()?.available.unwrap_or(u64::MAX);
                *free = Some(value);
                value
            }
        };
        if available.saturating_sub(limits.reserve_bytes) < bytes {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "Google Drive has too little free space",
            )
            .into());
        }
        *used = Some(total.saturating_add(added));
        *free = Some(available.saturating_sub(bytes));
        Ok(true)
    }

    fn upload_thumbnail(
        &self,
        limits: Limits,
        uid: &str,
        hash: &str,
        budget: &Mutex<UploadBudget>,
    ) -> anyhow::Result<()> {
        let key = format!("{THUMB}{hash}");
        if self.inner.shelf.cloud_object_size(&key)?.is_some() {
            return Ok(());
        }
        let Some((_, Some(path))) = self.inner.shelf.cloud_thumbnail(uid, hash)? else {
            return Ok(());
        };
        // Shelf thumbnails are PNGs, often larger than the backup keeps.
        let Ok(data) = cloudwind_shelf_core::thumbs::compact_thumbnail(&path, THUMB_BYTES as usize)
        else {
            return Ok(());
        };
        let len = data.len() as u64;
        if !self.reserve_room(limits, budget, len + 32, len + 32)? {
            return Err(io::Error::from(io::ErrorKind::StorageFull).into());
        }
        let mut stream = tempfile::tempfile()?;
        stream.write_all(&Sha256::digest(&data))?;
        stream.write_all(&data)?;
        stream.rewind()?;
        let object = self.inner.store.put_new(
            &key,
            Upload {
                bytes: len + 32,
                reader: &mut stream,
            },
        )?;
        self.inner.shelf.cloud_object_put(&object, None)?;
        self.published(&key);
        Ok(())
    }

    /// Returns verified thumbnail bytes for a shared item, including one whose file is pending.
    pub fn fetch_thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if self.inner.cache.is_none() || self.inner.stopped.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let result = self.read_thumbnail(uid);
        self.close_idle();
        result
    }

    fn read_thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(item) = self.inner.shelf.cloud_pending_item(uid)? else {
            return Ok(None);
        };
        let key = format!("{THUMB}{}", item.sha256);
        let mut stream = match self.inner.store.get(&key, 0) {
            Ok(stream) => stream.take(THUMB_BYTES + 33),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let mut digest = [0; 32];
        stream.read_exact(&mut digest)?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > THUMB_BYTES || Sha256::digest(&bytes)[..] != digest {
            return Err(invalid().into());
        }
        Ok(Some(bytes))
    }
}

impl<S: ObjectStore> FileHandle<S> {
    fn fetch(
        &self,
        item: &LibraryPending,
        foreground: bool,
        allowed: impl Fn() -> bool,
        mut progress: impl FnMut(u64),
    ) -> anyhow::Result<bool> {
        let shelf = &self.inner.shelf;
        let part = self.inner.cache.as_ref().map(|cache| {
            cache.path().join(format!(
                "{:x}.part",
                Sha256::digest(format!("{foreground}:{}:{}", item.uid, item.sha256).as_bytes())
            ))
        });
        loop {
            if shelf.cloud_file_here(item)? {
                if let Some(part) = &part {
                    let _ = fs::remove_file(part);
                }
                shelf.cloud_clear_file_error(&item.sha256, false)?;
                return Ok(true);
            }
            let lan = self.inner.lan.lock().unwrap().clone();
            let lan_epoch = lan.as_ref().map_or(0, |lan| lan.epoch());
            if lan
                .as_ref()
                .is_some_and(|lan| lan.fetch(item, &allowed).unwrap_or(false))
            {
                if let Some(part) = &part {
                    let _ = fs::remove_file(part);
                }
                shelf.cloud_clear_file_error(&item.sha256, false)?;
                return Ok(true);
            }
            if !allowed() {
                return Err(pause().into());
            }
            let Some(part) = &part else {
                return Ok(false);
            };
            let mut offset = part.metadata().map_or(0, |meta| meta.len());
            if offset > item.size {
                fs::remove_file(part)?;
                offset = 0;
            }
            let key = format!("{BLOB}{}", item.sha256);
            let mut body: Box<dyn Read + Send> = if offset == item.size && part.is_file() {
                Box::new(io::empty())
            } else {
                match self.inner.store.get(&key, offset) {
                    Ok(body) => body,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        shelf.cloud_mark_blob(&key, -1)?;
                        return Ok(false);
                    }
                    Err(err) => return Err(err.into()),
                }
            };
            progress(offset);
            let mut reader = DownloadReader {
                body: &mut body,
                error: None,
            };
            let drive_allowed =
                || allowed() && lan.as_ref().is_none_or(|lan| lan.epoch() == lan_epoch);
            let result = receive_blob_part(
                part,
                offset,
                item.size,
                &item.sha256,
                &mut reader,
                drive_allowed,
                &mut progress,
            )
            .map_err(|err| match (reader.error, err) {
                (Some(err), _) | (None, PeerError::Offline(err)) => err,
                _ => io::Error::other("cloud download interrupted"),
            })?;
            match result {
                BlobPart::Complete(mut file) => {
                    let complete = shelf.library_complete(item, &mut file)?;
                    drop(file);
                    fs::remove_file(part)?;
                    if let Some(lan) = &lan {
                        lan.discard_completed_parts(&item.sha256);
                    }
                    shelf.cloud_mark_blob(&key, 1)?;
                    shelf.cloud_clear_file_error(&item.sha256, false)?;
                    return Ok(complete || shelf.cloud_file_here(item)?);
                }
                BlobPart::Corrupt => {
                    shelf.cloud_mark_blob(&key, -1)?;
                    return Err(invalid().into());
                }
                BlobPart::Paused => {
                    if allowed() && lan.as_ref().is_some_and(|lan| lan.epoch() != lan_epoch) {
                        continue;
                    }
                    return Err(pause().into());
                }
                _ => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            }
        }
    }
}

struct DownloadReader<R> {
    body: R,
    error: Option<io::Error>,
}

impl<R: Read> Read for DownloadReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.body.read(buffer).map_err(|err| {
            let kind = err.kind();
            self.error = Some(err);
            io::Error::from(kind)
        })
    }
}

struct ChunkReader<R, F> {
    source: R,
    allowed: F,
}

impl<R: Read, F: Fn() -> bool> Read for ChunkReader<R, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !(self.allowed)() {
            return Err(pause());
        }
        let count = buffer.len().min(CHUNK_BYTES);
        self.source.read(&mut buffer[..count])
    }
}

impl<R: Seek, F> Seek for ChunkReader<R, F> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        self.source.seek(offset)
    }
}

fn pause() -> io::Error {
    io::Error::from(io::ErrorKind::WouldBlock)
}

fn io_kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error.downcast_ref::<io::Error>().map(io::Error::kind)
}

fn paused(error: &anyhow::Error) -> bool {
    io_kind(error) == Some(io::ErrorKind::WouldBlock)
}

fn corrupt(error: &anyhow::Error) -> bool {
    io_kind(error) == Some(io::ErrorKind::InvalidData)
}

/// Offline, signed out or rate limited: trying the next object now would fail as well.
pub(super) fn network_down(error: &anyhow::Error) -> bool {
    matches!(
        io_kind(error),
        Some(
            io::ErrorKind::NotConnected
                | io::ErrorKind::NetworkDown
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ResourceBusy
        )
    )
}
