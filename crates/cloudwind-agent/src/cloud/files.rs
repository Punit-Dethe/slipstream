use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    sync::{Arc, Mutex},
};

use cloudwind_shelf_core::sqlite::{LibraryPending, SqliteStore};
use sha2::{Digest, Sha256};

use super::{wire::*, Engine, ObjectStore, Upload};
use crate::peer::receive::{receive_blob_part, BlobPart};

const THUMB_BYTES: u64 = 30 * 1024;

pub trait LanFiles: Send + Sync {
    /// Returns true after installing the verified file into the shelf.
    fn fetch(&self, item: &LibraryPending) -> io::Result<bool>;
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

pub(super) type Request = Arc<Mutex<FetchProgress>>;

impl<S: ObjectStore, C: Fn() -> i64> Engine<S, C> {
    pub fn set_lan_files(&mut self, lan: Option<Arc<dyn LanFiles>>) {
        self.lan = lan;
    }

    /// Requests run ahead of automatic downloads on the next tick. Dropping the ticket
    /// releases the observer. The engine still owns the requests.
    pub fn fetch_now(&mut self, uids: impl IntoIterator<Item = String>) -> FetchTicket {
        let mut items = Vec::new();
        for uid in uids {
            let uid = self
                .shelf
                .cloud_pending_item(&uid)
                .ok()
                .flatten()
                .map_or(uid, |item| item.uid);
            if let Some(active) = self
                .requests
                .iter()
                .find(|request| request.lock().unwrap().uid == uid)
            {
                items.push(active.clone());
                continue;
            }
            let request = Arc::new(Mutex::new(FetchProgress {
                uid,
                bytes: 0,
                total: 0,
                state: FileState::Waiting,
            }));
            self.requests.push(request.clone());
            items.push(request);
        }
        FetchTicket { items }
    }

    pub fn file_availability(&self, uid: &str) -> anyhow::Result<Option<FileAvailability>> {
        let Some(item) = self.shelf.cloud_pending_item(uid)? else {
            return Ok(None);
        };
        let here = self.shelf.cloud_file_here(&item)?;
        let in_cloud = self
            .shelf
            .cloud_object_size(&format!("{BLOB}{}", item.sha256))?
            == Some(item.size);
        Ok(Some(FileAvailability {
            item,
            here,
            in_cloud,
        }))
    }

    pub fn item_backup_state(&self, uid: &str) -> anyhow::Result<Option<BackupState>> {
        let Some(record) = self.shelf.cloud_record(1, uid)? else {
            return Ok(None);
        };
        let Some((record_backed_up, over)) = self.shelf.cloud_backup_state(record.uid())? else {
            return Ok(Some(BackupState::Waiting));
        };
        let backed_up = record_backed_up
            && self
                .file_availability(record.uid())?
                .is_none_or(|file| file.in_cloud);
        Ok(Some(if backed_up {
            BackupState::BackedUp
        } else if over {
            BackupState::OverLimit
        } else if self.status.error {
            BackupState::Error
        } else {
            BackupState::Waiting
        }))
    }

    pub(super) fn serve_requests(&mut self) {
        let requests = std::mem::take(&mut self.requests);
        for batch in requests.chunks(4) {
            std::thread::scope(|scope| {
                for request in batch {
                    let store = &self.store;
                    let shelf = &self.shelf;
                    let lan = self.lan.as_deref();
                    let temp = self.cache.path();
                    scope.spawn(move || {
                        let uid = request.lock().unwrap().uid.clone();
                        let download = || -> anyhow::Result<FileState> {
                            let Some(item) = shelf.cloud_pending_item(&uid)? else {
                                return Ok(FileState::Unavailable);
                            };
                            {
                                let mut view = request.lock().unwrap();
                                view.total = item.size;
                                view.state = FileState::Transferring;
                            }
                            let done = fetch(shelf, store, temp, lan, &item, |bytes| {
                                request.lock().unwrap().bytes = bytes;
                            })?;
                            Ok(if done {
                                FileState::Here
                            } else {
                                FileState::Unavailable
                            })
                        };
                        let state = download().unwrap_or(FileState::Error);
                        let mut view = request.lock().unwrap();
                        if state == FileState::Here {
                            view.bytes = view.total;
                        }
                        view.state = state;
                    });
                }
            });
        }
    }

    pub(super) fn sync_files(&mut self) -> anyhow::Result<()> {
        let (text_total, text_backed) = self.shelf.cloud_counts()?;
        self.status.waiting = text_total - text_backed;
        self.status.backed_up = text_backed;
        self.status.over_limit = 0;
        let mut bytes = self
            .shelf
            .cloud_blob_bytes(BLOB, BLOB_END)?
            .saturating_add(self.shelf.cloud_blob_bytes(THUMB, THUMB_END)?);
        let mut available = None;
        let mut cursor = (0, String::new());
        while let Some(row) = self.shelf.cloud_next_file(cursor.0, &cursor.1)? {
            cursor = (row.bytes, row.uid.clone());
            let key = format!("{BLOB}{}", row.hash);
            let mut backed = self.shelf.cloud_object_size(&key)? == Some(row.bytes);
            let mut over = !backed && row.bytes > self.limits.file_bytes;
            if !backed && !over && row.record_backed_up {
                if let Some(mut blob) =
                    self.shelf
                        .library_blob(&row.uid, &row.hash, self.limits.file_bytes)?
                {
                    let room = self.upload_room(&mut available, bytes, blob.size)?;
                    if room {
                        let object = self.store.put(
                            &key,
                            Upload {
                                bytes: blob.size,
                                reader: &mut blob.body,
                            },
                        )?;
                        self.shelf.cloud_object_put(&object, None)?;
                        debit(&mut available, &mut bytes, blob.size);
                        backed = true;
                    } else {
                        over = true;
                    }
                }
            }
            if row.record_backed_up {
                self.upload_thumbnail(&row.uid, &row.hash, &mut available, &mut bytes)?;
            }
            self.shelf.cloud_set_over_limit(&row.uid, over)?;
            if backed && row.record_backed_up {
                self.status.backed_up += 1;
            } else if over {
                self.status.over_limit += 1;
            } else {
                self.status.waiting += 1;
            }
            if backed && row.bytes <= self.limits.automatic_download_bytes {
                if let Some(item) = self.shelf.cloud_pending_item(&row.uid)? {
                    fetch(
                        &self.shelf,
                        &self.store,
                        self.cache.path(),
                        self.lan.as_deref(),
                        &item,
                        |_| {},
                    )?;
                }
            }
        }
        Ok(())
    }

    fn upload_room(&self, free: &mut Option<u64>, used: u64, bytes: u64) -> io::Result<bool> {
        if used.saturating_add(bytes) > self.limits.total_bytes {
            return Ok(false);
        }
        let free = match *free {
            Some(free) => free,
            None => {
                let value = self.store.usage()?.available.unwrap_or(u64::MAX);
                *free = Some(value);
                value
            }
        };
        Ok(free.saturating_sub(self.limits.reserve_bytes) >= bytes)
    }

    fn upload_thumbnail(
        &self,
        uid: &str,
        hash: &str,
        free: &mut Option<u64>,
        used: &mut u64,
    ) -> anyhow::Result<()> {
        let key = format!("{THUMB}{hash}");
        if self.shelf.cloud_object_size(&key)?.is_some() {
            return Ok(());
        }
        let Some((_, Some(path))) = self.shelf.cloud_thumbnail(uid, hash)? else {
            return Ok(());
        };
        let Ok(file) = File::open(path) else {
            return Ok(());
        };
        let len = file.metadata()?.len();
        if len > THUMB_BYTES || !self.upload_room(free, *used, len + 32)? {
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
        let object = self.store.put(
            &key,
            Upload {
                bytes: len + 32,
                reader: &mut stream,
            },
        )?;
        self.shelf.cloud_object_put(&object, None)?;
        debit(free, used, len + 32);
        Ok(())
    }

    /// Returns verified thumbnail bytes for a shared item, including one whose file is pending.
    pub fn fetch_thumbnail(&self, uid: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(item) = self.shelf.cloud_pending_item(uid)? else {
            return Ok(None);
        };
        let key = format!("{THUMB}{}", item.sha256);
        let mut stream = match self.store.get(&key, 0) {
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

fn fetch(
    shelf: &SqliteStore,
    store: &dyn ObjectStore,
    parts: &std::path::Path,
    lan: Option<&dyn LanFiles>,
    item: &LibraryPending,
    mut progress: impl FnMut(u64),
) -> anyhow::Result<bool> {
    if shelf.cloud_file_here(item)? || lan.is_some_and(|lan| lan.fetch(item).unwrap_or(false)) {
        return Ok(true);
    }
    // A separate part per UID prevents overlapping requests for the same hash from sharing a writer.
    let part = parts.join(format!(
        "{:x}.part",
        Sha256::digest(format!("{}:{}", item.uid, item.sha256).as_bytes())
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
        match store.get(&key, offset) {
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
        || true,
        progress,
    )
    .map_err(|_| io::Error::other("cloud download interrupted"))?;
    match result {
        BlobPart::Complete(mut file) => {
            let complete = shelf.library_complete(item, &mut file)?;
            drop(file);
            fs::remove_file(part)?;
            Ok(complete)
        }
        BlobPart::Corrupt => Err(invalid().into()),
        _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
    }
}
