//! Optional computer backup and sync. The caller owns scheduling and the account's store.
pub mod drive;
mod files;
mod store;
mod wire;

pub use files::{BackupState, FetchProgress, FetchTicket, FileAvailability, FileState, LanFiles};
pub use store::{
    Change, Changes, Listing, Object, ObjectStore, Upload, UploadReader, Usage, CHUNK_BYTES,
};

use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::Arc,
};

use cloudwind_shelf_core::sqlite::{CloudSelection, CloudWrite, SqliteStore};
use rand::random;
use sha2::{Digest, Sha256};

use wire::*;

const SILENT: i64 = 180 * 24 * 60 * 60;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[derive(Clone, Copy, Debug)]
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
}

#[derive(Default, Clone, Copy)]
pub struct Tick<'a> {
    pub all_devices_on_lan: bool,
    pub flush: bool,
    pub removed_devices: Option<&'a BTreeSet<String>>,
}

pub struct Engine<S, C> {
    shelf: Arc<SqliteStore>,
    store: S,
    clock: C,
    device: String,
    limits: Limits,
    cache: tempfile::TempDir,
    next_poll: i64,
    dirty: bool,
    full: bool,
    tip: Option<(String, i64)>,
    last_scan: Option<i64>,
    takeover: BTreeSet<String>,
    status: Status,
    requests: Vec<files::Request>,
    lan: Option<Arc<dyn LanFiles>>,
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
        Ok(Self {
            shelf,
            store,
            clock,
            device,
            limits,
            cache: tempfile::tempdir()?,
            next_poll: i64::MIN,
            dirty: true,
            full: false,
            tip: None,
            last_scan: None,
            takeover: BTreeSet::new(),
            status: Status::default(),
            requests: Vec::new(),
            lan: None,
        })
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn tick(&mut self, options: Tick<'_>) -> anyhow::Result<Status> {
        let result = self.sync(options);
        if result.is_err() {
            self.serve_requests();
        }
        self.status.error = result.is_err();
        result.map(|()| self.status)
    }

    fn sync(&mut self, options: Tick<'_>) -> anyhow::Result<()> {
        let now = (self.clock)();
        let (mut writer, _) = self.shelf.cloud_identity()?;
        if self.shelf.cloud_bind_device(&self.device)? {
            writer = self.shelf.cloud_identity()?.0;
            self.dirty = true;
        }
        self.scan(now)?;
        let checked = self.dirty
            || now >= self.next_poll
            || options.flush
            || self.shelf.cloud_relay_due(now)?;
        if checked {
            writer = self.refresh(&writer, now, options.removed_devices)?;
            self.tip = None;
            self.scan(now)?;
            self.next_poll = now.saturating_add(if options.all_devices_on_lan { 900 } else { 60 });
        }
        self.recover_writes()?;
        self.shelf.cloud_select(now, options.flush, checked)?;
        let changed = self.publish(&writer, now, options.flush)?;
        self.finish_takeovers(options.removed_devices, now)?;
        if changed || self.dirty {
            self.refresh(&writer, now, options.removed_devices)?;
            self.scan(now)?;
        }
        self.serve_requests();
        self.sync_files()?;
        if checked && !self.dirty {
            self.clean_unused(now)?;
        }
        Ok(())
    }

    fn scan(&mut self, now: i64) -> anyhow::Result<()> {
        let tip = (
            self.shelf.library_tip()?,
            self.shelf.cloud_visibility_revision()?,
        );
        if self.tip.as_ref() == Some(&tip) && self.last_scan.is_some_and(|last| last <= now) {
            return Ok(());
        }
        self.shelf.cloud_reset_scan()?;
        for kind in 0..=1 {
            let mut after = String::new();
            while let Some(row) = self.shelf.cloud_next_record(kind, &after)? {
                if let Some(record) = row.record {
                    let digest = fingerprint(&record)?;
                    self.shelf.cloud_track(
                        kind,
                        &CloudSelection {
                            uid: row.uid.clone(),
                            digest,
                        },
                        bucket(&record),
                        now,
                        row.local,
                        content_file(&record),
                    )?;
                }
                after = row.uid;
            }
        }
        self.tip = Some(tip);
        self.last_scan = Some(now);
        Ok(())
    }

    fn refresh(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
    ) -> anyhow::Result<String> {
        match self.refresh_once(writer, now, removed) {
            Err(err) if missing(&err) => self.refresh_once(writer, now, removed),
            result => result,
        }
    }

    fn refresh_once(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
    ) -> anyhow::Result<String> {
        let (_, token) = self.shelf.cloud_identity()?;
        let Changes {
            token: next,
            full,
            entries,
        } = self
            .store
            .changed(if self.full { None } else { token.as_deref() })?;
        let mut rebuild = self.dirty || full;
        self.dirty = true;
        if full {
            self.shelf.cloud_inventory_reset()?;
        }
        for change in entries {
            match change? {
                Change::Put(object) => {
                    let state = StateKey::parse(&object.key);
                    if state.is_some() || blob_key(&object.key) {
                        rebuild |= state.is_some();
                        self.shelf
                            .cloud_object_put(&object, state.map(|key| key.writer))?;
                    }
                }
                Change::Delete(key) => {
                    self.drop_cached(&key)?;
                    self.shelf.cloud_object_drop(&key)?;
                    rebuild |= StateKey::parse(&key).is_some();
                }
            }
        }
        let result = self.rebuild(writer, now, removed, rebuild);
        match result {
            Ok(writer) => {
                self.shelf.cloud_checkpoint(&next)?;
                self.full = false;
                self.dirty = false;
                Ok(writer)
            }
            Err(err) => {
                // A replacement can disappear while a snapshot is being read. Start from a new cut.
                self.full = true;
                Err(err)
            }
        }
    }

    fn rebuild(
        &mut self,
        writer: &str,
        now: i64,
        removed: Option<&BTreeSet<String>>,
        rebuild: bool,
    ) -> anyhow::Result<String> {
        let writes = self.shelf.cloud_writes()?;
        let mut after = STATE.to_owned();
        let mut next_writer = writer.to_owned();
        self.takeover.clear();
        while let Some(object) = self.shelf.cloud_next_object(&after, STATE_END)? {
            let key = StateKey::parse(&object.key).ok_or_else(invalid)?;
            if key.writer == writer && !writes.iter().any(|write| write.key == object.key) {
                self.cached_state(&object)?;
                next_writer = self.shelf.cloud_rotate_writer()?;
                break;
            }
            after = object.key;
        }
        let rebuild = rebuild || writer != next_writer;
        let writer = next_writer.as_str();
        if rebuild {
            self.merge_inventory()?;
        }

        self.shelf.cloud_clear_rescue()?;
        let mut after = STATE.to_owned();
        while let Some(object) = self.shelf.cloud_next_object(&after, STATE_END)? {
            let key = StateKey::parse(&object.key).ok_or_else(invalid)?;
            let own = key.writer == writer;
            let silent = !own
                && self
                    .shelf
                    .cloud_writer_modified(key.writer)?
                    .is_some_and(|modified| modified <= now.saturating_sub(SILENT));
            if (own && rebuild) || silent || (!own && removed.is_some_and(|ids| !ids.is_empty())) {
                let path = self.cached_state(&object)?;
                let (device, _) = read_state(&key, File::open(&path)?, |_| Ok(()))?;
                let rescue = !own && (silent || removed.is_some_and(|ids| ids.contains(&device)));
                if own || rescue {
                    if rescue {
                        self.takeover.insert(object.key.clone());
                    }
                    read_state(&key, File::open(path)?, |record| {
                        let kind = kind(&record);
                        if let Some(local) = self.shelf.cloud_record(kind, record.uid())? {
                            let digest = own.then(|| fingerprint(&record)).transpose()?;
                            self.shelf
                                .cloud_mark_owner(kind, local.uid(), digest.as_deref())?;
                        }
                        Ok(())
                    })?;
                }
            }
            after = object.key;
        }
        Ok(next_writer)
    }

    fn merge_inventory(&self) -> anyhow::Result<()> {
        let stage = tempfile::tempdir_in(self.cache.path())?;
        let aggregate =
            SqliteStore::open(&stage.path().join("merge.db"), &stage.path().join("shelf"))?;
        self.shelf.cloud_reset_coverage()?;
        for phase in [COLLECTIONS, 0] {
            let mut after = STATE.to_owned();
            while let Some(object) = self.shelf.cloud_next_object(&after, STATE_END)? {
                let key = StateKey::parse(&object.key).ok_or_else(invalid)?;
                if (key.bucket == COLLECTIONS) == (phase == COLLECTIONS) {
                    let path = self.cached_state(&object)?;
                    read_state(&key, File::open(path)?, |record| {
                        if let Some((hash, _)) = content_file(&record) {
                            self.shelf.cloud_reference(hash)?;
                        }
                        aggregate.cloud_apply(record, true)?;
                        Ok(())
                    })?;
                }
                after = object.key;
            }
        }
        // Record the cloud identities before applying any name matches against local collections.
        for kind in 0..=1 {
            let mut after = String::new();
            while let Some(row) = aggregate.cloud_next_record(kind, &after)? {
                if let Some(record) = row.record {
                    self.shelf
                        .cloud_covered(kind, record.uid(), &fingerprint(&record)?)?;
                }
                after = row.uid;
            }
            after.clear();
            while let Some(row) = aggregate.cloud_next_record(kind, &after)? {
                if let Some(record) = row.record {
                    self.shelf.cloud_apply(record, false)?;
                }
                after = row.uid;
            }
        }
        Ok(())
    }

    fn cache_path(&self, key: &str) -> std::path::PathBuf {
        self.cache
            .path()
            .join(format!("{:x}", Sha256::digest(key.as_bytes())))
    }

    fn cached_state(&self, object: &Object) -> anyhow::Result<std::path::PathBuf> {
        let path = self.cache_path(&object.key);
        if !path.is_file() {
            let mut target = tempfile::NamedTempFile::new_in(self.cache.path())?;
            let source = self.store.get(&object.key, 0)?;
            if io::copy(
                &mut source.take(object.bytes.saturating_add(1)),
                &mut target,
            )? != object.bytes
            {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            // Check the full object before reusing it on later passes.
            let key = StateKey::parse(&object.key).ok_or_else(invalid)?;
            target.as_file_mut().seek(SeekFrom::Start(0))?;
            read_state(&key, target.as_file_mut(), |_| Ok(()))?;
            target.persist(&path)?;
        }
        Ok(path)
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
        let (_, actual) = read_state(&key, &mut body, |_| Ok(()))?;
        anyhow::ensure!(
            actual == write.digest && format!("{:x}", body.digest.finalize()) == write.checksum,
            "cloud state failed read-back verification"
        );
        Ok(())
    }

    fn recover_writes(&mut self) -> anyhow::Result<()> {
        for write in self.shelf.cloud_writes()? {
            match write.phase {
                0 => match self.verify_write(&write) {
                    Ok(()) => {
                        self.shelf.cloud_commit_write(&write.key)?;
                        self.dirty = true;
                    }
                    Err(err) if missing(&err) => {}
                    Err(err) => return Err(err),
                },
                2 => {
                    self.remove_object(&write.key)?;
                    self.shelf.cloud_drop_write(&write.key)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn publish(&mut self, writer: &str, now: i64, flush: bool) -> anyhow::Result<bool> {
        let writes = self.shelf.cloud_writes()?;
        let mut changed = false;
        for bucket in std::iter::once(COLLECTIONS).chain(0..COLLECTIONS) {
            let active = writes
                .iter()
                .find(|write| write.bucket == bucket && write.phase == 1);
            let mut pending = writes
                .iter()
                .find(|write| write.bucket == bucket && write.phase == 0);
            if !flush && self.shelf.cloud_bucket_waiting(bucket, now)? && self.takeover.is_empty() {
                continue;
            }
            let mut after = String::new();
            let mut next = self.shelf.cloud_next_selected(bucket, &after)?;
            if next.is_none() && active.is_none() {
                if let Some(pending) = pending {
                    self.abandon_write(pending)?;
                }
                continue;
            }
            let mut digest = Sha256::new();
            while let Some(row) = next {
                digest.update(row.digest);
                after = row.uid;
                next = self.shelf.cloud_next_selected(bucket, &after)?;
            }
            let digest = format!("{:x}", digest.finalize());
            if let Some(active) = active.filter(|write| write.digest == digest) {
                if let Some(pending) = pending.take() {
                    self.abandon_write(pending)?;
                }
                if self.shelf.cloud_object_size(&active.key)?.is_some() {
                    continue;
                }
                // A just-recovered write may precede the store's change feed.
                match self.verify_write(active) {
                    Ok(()) => continue,
                    Err(err) if missing(&err) => {}
                    Err(err) => return Err(err),
                }
            }
            after.clear();
            let mut records = tempfile::tempfile()?;
            while let Some(row) = self.shelf.cloud_next_selected(bucket, &after)? {
                let kind = i64::from(bucket != COLLECTIONS);
                let record = self
                    .shelf
                    .cloud_record(kind, &row.uid)?
                    .ok_or_else(invalid)?;
                if fingerprint(&record)? != row.digest {
                    self.tip = None;
                    anyhow::bail!("library changed while preparing cloud state");
                }
                serde_json::to_writer(&mut records, &record)?;
                records.write_all(b"\n")?;
                after = row.uid;
            }
            let mut key = pending.filter(|write| write.digest == digest).map_or_else(
                || StateKey::path(writer, bucket, &format!("{:032x}", random::<u128>())),
                |write| write.key.clone(),
            );
            let mut body = write_state(
                &StateKey::parse(&key).ok_or_else(invalid)?,
                &self.device,
                &mut records,
            )?;
            let mut checksum = file_checksum(&mut body)?;
            if let Some(pending) = pending {
                if pending.key != key || pending.checksum != checksum {
                    self.abandon_write(pending)?;
                    if pending.key == key {
                        key = StateKey::path(writer, bucket, &format!("{:032x}", random::<u128>()));
                        body = write_state(
                            &StateKey::parse(&key).ok_or_else(invalid)?,
                            &self.device,
                            &mut records,
                        )?;
                        checksum = file_checksum(&mut body)?;
                    }
                }
            }
            let bytes = body.metadata()?.len();
            if pending.is_none_or(|write| write.key != key) {
                self.shelf
                    .cloud_begin_write(&key, bucket, &digest, &checksum)?;
            }
            self.dirty = true;
            let object = self.store.put(
                &key,
                Upload {
                    bytes,
                    reader: &mut body,
                },
            )?;
            let write = CloudWrite {
                key,
                bucket,
                digest,
                checksum,
                phase: 0,
            };
            self.verify_write(&write)?;
            self.shelf.cloud_object_put(&object, Some(writer))?;
            self.shelf.cloud_commit_write(&write.key)?;
            changed = true;
        }
        self.recover_writes()?;
        Ok(changed)
    }

    fn abandon_write(&mut self, write: &CloudWrite) -> anyhow::Result<()> {
        self.remove_object(&write.key)?;
        self.shelf.cloud_drop_write(&write.key)?;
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
            self.verify_write(write)?;
            verified[usize::from(write.bucket)] = true;
        }
        for key in std::mem::take(&mut self.takeover) {
            let state = StateKey::parse(&key).ok_or_else(invalid)?;
            let mut safe = true;
            let (device, _) = read_state(&state, File::open(self.cache_path(&key))?, |record| {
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
            if safe
                && (removed.is_some_and(|ids| ids.contains(&device))
                    || self
                        .shelf
                        .cloud_writer_modified(state.writer)?
                        .is_some_and(|modified| modified <= now.saturating_sub(SILENT)))
            {
                self.remove_object(&key)?;
            }
        }
        Ok(())
    }

    fn remove_object(&mut self, key: &str) -> anyhow::Result<()> {
        self.dirty = true;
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
mod fake;
#[cfg(test)]
mod tests;
