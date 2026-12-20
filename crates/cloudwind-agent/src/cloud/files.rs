use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicI64, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use cloudwind_shelf_core::sqlite::{LibraryPending, SqliteStore};
use sha2::{Digest, Sha256};

use super::{wire::*, Engine, Limits, ObjectStore, Status, Upload, CHUNK_BYTES};
use crate::peer::{
    receive::{receive_blob_part, BlobPart},
    PeerError,
};

const THUMB_BYTES: u64 = 30 * 1024;

pub trait LanFiles: Send + Sync {
    /// Returns true after installing the verified file. Check `allowed` between chunks.
    fn fetch(&self, item: &LibraryPending, allowed: &dyn Fn() -> bool) -> io::Result<bool>;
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

#[derive(Default)]
struct Work {
    queue: VecDeque<Request>,
    active: Vec<Request>,
    background: bool,
    resume: bool,
    status: Status,
}

struct Transfers<S> {
    shelf: Arc<SqliteStore>,
    store: Arc<S>,
    cache: Arc<tempfile::TempDir>,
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
        Self {
            inner: Arc::new(Transfers {
                shelf,
                store,
                cache,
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

    pub(super) fn status(&self) -> Status {
        self.inner.work.lock().unwrap().status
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
            let request = Arc::new(Mutex::new(FetchProgress {
                uid,
                bytes: 0,
                total: 0,
                state: FileState::Waiting,
            }));
            ticket.push(request.clone());
            work.queue.push_back(request);
        }
        self.interrupt();
        self.start_queued(&mut work);
        FetchTicket { items: ticket }
    }

    fn start_queued(&self, work: &mut Work) {
        while work.active.len() < 4 {
            let Some(request) = work.queue.pop_front() else {
                break;
            };
            work.active.push(request.clone());
            let handle = self.clone();
            std::thread::spawn(move || {
                handle.run_request(&request);
                let mut work = handle.inner.work.lock().unwrap();
                work.active.retain(|active| !Arc::ptr_eq(active, &request));
                work.resume = true;
                handle.start_queued(&mut work);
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
                || true,
                |bytes| {
                    request.lock().unwrap().bytes = bytes;
                },
            );
            if let Err(err) = &fetched {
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

    pub(super) fn start_background(&self, limits: Limits, due: bool) -> anyhow::Result<()> {
        let mut work = self.inner.work.lock().unwrap();
        work.resume |= due;
        if !work.resume || work.background || !work.active.is_empty() || !work.queue.is_empty() {
            return Ok(());
        }
        work.resume = false;
        if !self.inner.shelf.cloud_has_files()? {
            work.status = Status::default();
            return Ok(());
        }
        let generation = self.inner.generation.load(Ordering::Relaxed);
        let handle = self.clone();
        work.background = true;
        std::thread::spawn(move || {
            let result = handle.sync_files(limits, generation);
            let mut work = handle.inner.work.lock().unwrap();
            if let Ok(status) = result {
                work.status = status;
            } else if result.as_ref().err().is_some_and(paused) {
                work.resume = true;
            } else {
                work.status.error = true;
            }
            work.background = false;
        });
        Ok(())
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
        let in_cloud = self.inner.shelf.cloud_object_size(&key)? == Some(item.size)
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

    fn sync_files(&self, limits: Limits, generation: u64) -> anyhow::Result<Status> {
        let allowed = || {
            self.inner.generation.load(Ordering::Relaxed) == generation
                && self
                    .inner
                    .shelf
                    .cloud_dirty_pending()
                    .is_ok_and(|pending| !pending)
        };
        let now = self.inner.now.load(Ordering::Relaxed);
        let shelf = &self.inner.shelf;
        let mut status = Status::default();
        let mut bytes = shelf
            .cloud_blob_bytes(BLOB, BLOB_END)?
            .saturating_add(shelf.cloud_blob_bytes(THUMB, THUMB_END)?);
        let mut available = None;
        let mut cursor = (0, String::new());
        while let Some(row) = shelf.cloud_next_file(cursor.0, &cursor.1)? {
            if !allowed() {
                return Err(pause().into());
            }
            cursor = (row.bytes, row.uid.clone());
            let key = format!("{BLOB}{}", row.hash);
            let cloud_size = shelf.cloud_object_size(&key)?;
            let health = shelf.cloud_object_health(&key)?;
            let mut backed = cloud_size == Some(row.bytes) && health != Some(-1);
            let mut over = !backed && row.bytes > limits.file_bytes;
            let retry = shelf.cloud_file_error_state(&row.hash, true)?;
            if row.record_backed_up && retry.is_none_or(|(retry, _)| now >= retry) {
                let upload = (|| -> anyhow::Result<()> {
                    let local = shelf
                        .cloud_pending_item(&row.uid)?
                        .is_some_and(|item| shelf.cloud_file_here(&item).unwrap_or(false));
                    if backed && health == Some(0) && local {
                        let mut reader = ChunkReader {
                            source: self.inner.store.get(&key, 0)?,
                            allowed: &allowed,
                        };
                        let mut digest = Sha256::new();
                        let count = io::copy(
                            &mut reader.by_ref().take(row.bytes.saturating_add(1)),
                            &mut digest,
                        )?;
                        backed =
                            count == row.bytes && format!("{:x}", digest.finalize()) == row.hash;
                        shelf.cloud_mark_blob(&key, if backed { 1 } else { -1 })?;
                    }
                    if !backed {
                        over = row.bytes > limits.file_bytes;
                        if !over {
                            if let Some(blob) =
                                shelf.library_blob(&row.uid, &row.hash, limits.file_bytes)?
                            {
                                let added = blob.size.saturating_sub(cloud_size.unwrap_or(0));
                                if self.upload_room(limits, &mut available, bytes, added)? {
                                    let mut reader = ChunkReader {
                                        source: blob.body,
                                        allowed: &allowed,
                                    };
                                    let object = self.inner.store.put(
                                        &key,
                                        Upload {
                                            bytes: blob.size,
                                            reader: &mut reader,
                                        },
                                    )?;
                                    shelf.cloud_object_put(&object, None)?;
                                    shelf.cloud_mark_blob(&key, 1)?;
                                    shelf.cloud_clear_file_error(&row.hash, false)?;
                                    debit(&mut available, &mut bytes, added);
                                    backed = true;
                                } else {
                                    over = true;
                                }
                            }
                        }
                    }
                    if local {
                        self.upload_thumbnail(
                            limits,
                            &row.uid,
                            &row.hash,
                            &mut available,
                            &mut bytes,
                        )?;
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
                    if io_kind(&err) == Some(io::ErrorKind::StorageFull) {
                        over = true;
                    }
                } else {
                    shelf.cloud_clear_file_error(&row.hash, true)?;
                }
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
                    if let Err(err) = self.fetch(&item, false, &allowed, |_| {}) {
                        if paused(&err) {
                            return Err(err);
                        }
                        shelf.cloud_file_error(&row.hash, false, now, corrupt(&err))?;
                        if network_down(&err) {
                            return Err(err);
                        }
                    }
                }
            }
        }
        Ok(status)
    }

    fn upload_room(
        &self,
        limits: Limits,
        free: &mut Option<u64>,
        used: u64,
        bytes: u64,
    ) -> io::Result<bool> {
        if used.saturating_add(bytes) > limits.total_bytes {
            return Ok(false);
        }
        let free = match *free {
            Some(free) => free,
            None => {
                let value = self.inner.store.usage()?.available.unwrap_or(u64::MAX);
                *free = Some(value);
                value
            }
        };
        Ok(free.saturating_sub(limits.reserve_bytes) >= bytes)
    }

    fn upload_thumbnail(
        &self,
        limits: Limits,
        uid: &str,
        hash: &str,
        free: &mut Option<u64>,
        used: &mut u64,
    ) -> anyhow::Result<()> {
        let key = format!("{THUMB}{hash}");
        if self.inner.shelf.cloud_object_size(&key)?.is_some() {
            return Ok(());
        }
        let Some((_, Some(path))) = self.inner.shelf.cloud_thumbnail(uid, hash)? else {
            return Ok(());
        };
        let Ok(file) = File::open(path) else {
            return Ok(());
        };
        let len = file.metadata()?.len();
        if len > THUMB_BYTES || !self.upload_room(limits, free, *used, len + 32)? {
            return Ok(());
        }
        let mut data = Vec::new();
        file.take(THUMB_BYTES + 1).read_to_end(&mut data)?;
        if data.len() as u64 != len {
            return Ok(());
        }
        let mut stream = tempfile::tempfile()?;
        stream.write_all(&Sha256::digest(&data))?;
        stream.write_all(&data)?;
        stream.rewind()?;
        let object = self.inner.store.put(
            &key,
            Upload {
                bytes: len + 32,
                reader: &mut stream,
            },
        )?;
        self.inner.shelf.cloud_object_put(&object, None)?;
        debit(free, used, len + 32);
        Ok(())
    }

    /// Returns verified thumbnail bytes for a shared item, including one whose file is pending.
    pub fn fetch_thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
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

fn debit(free: &mut Option<u64>, used: &mut u64, size: u64) {
    *used = used.saturating_add(size);
    *free = free.map(|free| free.saturating_sub(size));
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
        if shelf.cloud_file_here(item)? {
            return Ok(true);
        }
        let lan = self.inner.lan.lock().unwrap().clone();
        if lan.is_some_and(|lan| lan.fetch(item, &allowed).unwrap_or(false)) {
            return Ok(true);
        }
        if !allowed() {
            return Err(pause().into());
        }
        let part = self.inner.cache.path().join(format!(
            "{:x}.part",
            Sha256::digest(format!("{foreground}:{}:{}", item.uid, item.sha256).as_bytes())
        ));
        let mut offset = part.metadata().map_or(0, |meta| meta.len());
        if offset > item.size {
            fs::remove_file(&part)?;
            offset = 0;
        }
        let key = format!("{BLOB}{}", item.sha256);
        let mut body: Box<dyn Read + Send> = if offset == item.size && part.is_file() {
            Box::new(io::empty())
        } else {
            match self.inner.store.get(&key, offset) {
                Ok(body) => body,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(err.into()),
            }
        };
        progress(offset);
        let result = receive_blob_part(
            &part,
            offset,
            item.size,
            &item.sha256,
            &mut body,
            allowed,
            progress,
        )
        .map_err(|err| match err {
            PeerError::Offline(err) => err,
            _ => io::Error::other("cloud download interrupted"),
        })?;
        match result {
            BlobPart::Complete(mut file) => {
                let complete = shelf.library_complete(item, &mut file)?;
                drop(file);
                fs::remove_file(part)?;
                shelf.cloud_mark_blob(&key, 1)?;
                shelf.cloud_clear_file_error(&item.sha256, false)?;
                Ok(complete || shelf.cloud_file_here(item)?)
            }
            BlobPart::Corrupt => {
                shelf.cloud_mark_blob(&key, -1)?;
                Err(invalid().into())
            }
            BlobPart::Paused => Err(pause().into()),
            _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
        }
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

pub(super) fn network_down(error: &anyhow::Error) -> bool {
    matches!(
        io_kind(error),
        Some(
            io::ErrorKind::NotConnected
                | io::ErrorKind::NetworkDown
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::ConnectionRefused
        )
    )
}
