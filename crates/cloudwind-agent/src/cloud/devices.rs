//! Device introductions share the library change feed. Their bodies and publication
//! journal are kept separately from library inventory and coverage.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Cursor, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Result};
use cloudwind_shelf_core::sqlite::SqliteStore;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{
    paired_devices::clean_device_name,
    peer::{
        members::{read_members, valid_introduction, ReaderCase, LIMIT},
        Member, PeerManager,
    },
};

use super::{Change, ObjectStore, Upload};

const PREFIX: &str = "slipstream/v1/device/";
const MAX_BYTES: u64 = 256 * 1024;
const MAX_OBJECTS: usize = 2 * LIMIT;
const CLOCK_SKEW_MS: u64 = 24 * 60 * 60 * 1_000;

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn path_id(key: &str) -> Option<&str> {
    let (id, write) = key.strip_prefix(PREFIX)?.split_once('/')?;
    (hex(id, 64) && hex(write.strip_suffix(".json")?, 32)).then_some(id)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn signed_input(id: &str, since: u64, at: u64, digest: &str) -> String {
    format!("slipstream-device/1\n{id}\n{since}\n{at}\n{digest}")
}

fn check_number(a: &str, b: &str) -> String {
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    let digest = Sha256::digest(format!("slipstream-check/1\n{low}\n{high}"));
    let digits = u32::from_be_bytes(digest[..4].try_into().unwrap()) % 1_000_000;
    format!("{:03} {:03}", digits / 1000, digits % 1000)
}

#[derive(Deserialize, Serialize)]
struct Envelope<'a> {
    v: u32,
    id: &'a str,
    since: u64,
    at: u64,
    #[serde(borrow)]
    members: &'a RawValue,
    sig: &'a str,
}

struct Introduction {
    id: String,
    since: u64,
    at: u64,
    digest: String,
    records: BTreeMap<String, Member>,
}

impl Introduction {
    fn revision(&self) -> String {
        hash(signed_input(&self.id, self.since, self.at, &self.digest).as_bytes())
    }

    fn writer(&self) -> &Member {
        &self.records[&self.id]
    }

    fn decode(key: &str, bytes: &[u8], now: u64) -> Option<Self> {
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let envelope: Envelope<'_> = serde_json::from_slice(bytes).ok()?;
        if envelope.v != 1
            || envelope.id != path_id(key)?
            || envelope.since == 0
            || envelope.at < envelope.since
            || envelope.at > now.saturating_add(CLOCK_SKEW_MS)
        {
            return None;
        }
        let members = read_members(envelope.members).ok()?;
        let count = members.len();
        let records: BTreeMap<_, _> = members.into_iter().map(|m| (m.id.clone(), m)).collect();
        let writer = records.get(envelope.id)?;
        let digest = hash(envelope.members.get().as_bytes());
        if count != records.len()
            || !valid_introduction(writer, &records)
            || !writer.verify(
                signed_input(envelope.id, envelope.since, envelope.at, &digest).as_bytes(),
                envelope.sig,
            )
        {
            return None;
        }
        Some(Self {
            id: envelope.id.into(),
            since: envelope.since,
            at: envelope.at,
            digest,
            records,
        })
    }
}

fn get_bytes(store: &impl ObjectStore, key: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    store
        .get(key, 0)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Card {
    pub id: String,
    pub revision: String,
    pub name: String,
    pub os: String,
    pub brings: Vec<String>,
    pub check: String,
    pub already_added: bool,
    pub waiting: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Add,
    NotNow,
    Ignore,
}

#[derive(Default)]
struct Inbox {
    // Only path and ordering metadata are held in memory.
    objects: BTreeMap<String, u64>,
    dirty: bool,
    review_at: u64,
    initialized: bool,
    index_changed: bool,
    cards: Vec<Card>,
}

pub(super) struct Devices {
    pub peers: Arc<PeerManager>,
    cache: PathBuf,
    _temporary: Option<tempfile::TempDir>,
    inbox: Mutex<Inbox>,
}

impl Devices {
    pub fn new(peers: Arc<PeerManager>, scope: Option<&str>) -> io::Result<Self> {
        let (cache, temporary) = match scope {
            Some(scope) => {
                let cache = peers
                    .members
                    .state_dir()
                    .join(format!("cloud-devices-{}", hash(scope.as_bytes())));
                fs::create_dir_all(&cache)?;
                (cache, None)
            }
            None => {
                let temp = tempfile::tempdir()?;
                (temp.path().to_path_buf(), Some(temp))
            }
        };
        let mut devices = Self {
            peers,
            cache,
            _temporary: temporary,
            inbox: Mutex::default(),
        };
        if scope.is_some() {
            devices.load_index()?;
        }
        Ok(devices)
    }

    fn path(&self, key: &str) -> PathBuf {
        self.cache.join(hash(key.as_bytes()))
    }

    fn load_index(&mut self) -> io::Result<()> {
        let file = match fs::File::open(self.cache.join("index.json")) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut index = None;
        if let Some(file) = file {
            let mut bytes = Vec::new();
            file.take(64 * 1024).read_to_end(&mut bytes)?;
            index = serde_json::from_slice::<BTreeMap<String, u64>>(&bytes)
                .ok()
                .filter(|index| {
                    index.len() <= MAX_OBJECTS
                        && index
                            .keys()
                            .all(|key| path_id(key).is_some() && self.path(key).is_file())
                });
        }
        let expected: BTreeSet<_> = index
            .iter()
            .flat_map(|index| index.keys().map(|key| hash(key.as_bytes())))
            .collect();
        for entry in fs::read_dir(&self.cache)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|name| hex(name, 64) && !expected.contains(name))
            {
                fs::remove_file(entry.path())?;
            }
        }
        if let Some(index) = index {
            let inbox = self.inbox.get_mut().unwrap();
            inbox.objects = index;
            inbox.initialized = true;
            inbox.dirty = true;
        }
        Ok(())
    }

    pub fn needs_inventory(&self) -> bool {
        !self.inbox.lock().unwrap().initialized
    }

    pub fn checkpoint(&self) -> anyhow::Result<()> {
        let mut inbox = self.inbox.lock().unwrap();
        if self._temporary.is_none() && (inbox.index_changed || !inbox.initialized) {
            let mut file = tempfile::NamedTempFile::new_in(&self.cache)?;
            serde_json::to_writer(file.as_file_mut(), &inbox.objects)?;
            file.as_file().sync_all()?;
            file.persist(self.cache.join("index.json"))
                .map_err(|err| err.error)?;
        }
        inbox.index_changed = false;
        inbox.initialized = true;
        Ok(())
    }

    pub fn reset(&self) -> io::Result<()> {
        let mut inbox = self.inbox.lock().unwrap();
        for key in inbox.objects.keys() {
            self.unlink(key)?;
        }
        inbox.objects.clear();
        inbox.index_changed = true;
        inbox.dirty = true;
        Ok(())
    }

    fn unlink(&self, key: &str) -> io::Result<()> {
        match fs::remove_file(self.path(key)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Return whether the key belongs to the device feed, even when we ignore its contents.
    pub fn observe(&self, store: &impl ObjectStore, change: &Change, now: u64) -> Result<bool> {
        let key = match change {
            Change::Put(object) => &object.key,
            Change::Delete(key) => key,
        };
        let Some(id) = path_id(key) else {
            return Ok(key.starts_with(PREFIX));
        };
        if id == self.peers.members.id() {
            return Ok(true);
        }

        let read = match change {
            Change::Put(object) if object.bytes <= MAX_BYTES => match get_bytes(store, key) {
                Ok(bytes) => Introduction::decode(key, &bytes, now).map(|intro| (intro.at, bytes)),
                Err(error) => {
                    let error = anyhow::Error::new(error);
                    if super::files::network_down(&error) {
                        return Err(error);
                    }
                    None
                }
            },
            _ => None,
        };
        let mut inbox = self.inbox.lock().unwrap();
        if let Some((at, bytes)) = read {
            if inbox.objects.len() >= MAX_OBJECTS && !inbox.objects.contains_key(key) {
                let (oldest, oldest_at) =
                    inbox.objects.iter().min_by_key(|entry| *entry.1).unwrap();
                if at <= *oldest_at {
                    return Ok(true);
                }
                let oldest = oldest.clone();
                self.unlink(&oldest)?;
                inbox.objects.remove(&oldest);
            }
            fs::write(self.path(key), &*bytes)?;
            inbox.objects.insert(key.clone(), at);
            inbox.index_changed = true;
            inbox.dirty = true;
        } else if inbox.objects.contains_key(key) {
            self.unlink(key)?;
            inbox.objects.remove(key);
            inbox.index_changed = true;
            inbox.dirty = true;
        }
        Ok(true)
    }

    fn load(&self, key: &str, now: u64) -> Result<Introduction> {
        let bytes = Zeroizing::new(fs::read(self.path(key))?);
        Introduction::decode(key, &bytes, now)
            .ok_or_else(|| anyhow::anyhow!("Device request expired."))
    }

    fn latest(inbox: &Inbox) -> BTreeMap<String, (u64, String)> {
        let mut newest = BTreeMap::<String, (u64, String)>::new();
        for (key, &at) in &inbox.objects {
            let entry = newest.entry(path_id(key).unwrap().into()).or_default();
            if (at, key) > (entry.0, &entry.1) {
                *entry = (at, key.clone());
            }
        }
        newest
    }

    pub fn dirty(&self) {
        self.inbox.lock().unwrap().dirty = true;
    }

    pub fn cards(&self) -> Vec<Card> {
        self.inbox.lock().unwrap().cards.clone()
    }

    pub fn decide(&self, id: &str, revision: &str, decision: Decision, now: u64) -> Result<()> {
        let members = &self.peers.members;
        let intro = {
            let inbox = self.inbox.lock().unwrap();
            let (_, key) = Self::latest(&inbox)
                .remove(id)
                .ok_or_else(|| anyhow::anyhow!("This device request changed. Try again."))?;
            self.load(&key, now)?
        };
        ensure!(intro.revision() == revision, "This device request changed. Try again.");
        ensure!(
            members.reader_case(intro.writer(), intro.since, intro.at, now) == ReaderCase::Offer,
            "This device can no longer be added."
        );
        match decision {
            Decision::Add => {
                let records = intro.records.values().cloned().collect::<Vec<_>>();
                members.join_cloud(intro.writer(), &records, intro.since)?;
                self.peers.membership_changed(None)?;
            }
            Decision::NotNow | Decision::Ignore => {
                members.dismiss_cloud(
                    id,
                    intro.since,
                    matches!(decision, Decision::Ignore),
                    now,
                )?;
            }
        }
        let mut inbox = self.inbox.lock().unwrap();
        inbox.cards.retain(|card| card.id != id);
        inbox.dirty = true;
        Ok(())
    }

    /// Apply just the newest valid object per writer. A merge can make another writer
    /// acceptable, so revisit the batch after an admission. Never hold the inbox during hooks.
    pub fn resolve(&self, now: u64) -> Result<Vec<Card>> {
        let newest = {
            let mut inbox = self.inbox.lock().unwrap();
            if !std::mem::take(&mut inbox.dirty) && now < inbox.review_at {
                return Ok(Vec::new());
            }
            Self::latest(&inbox)
        };
        let members = &self.peers.members;
        let mut merged = false;
        let mut processed = BTreeSet::new();
        for _ in 0..=LIMIT {
            let mut changed = false;
            for (id, (_, key)) in &newest {
                if processed.contains(id) {
                    continue;
                }
                let Ok(intro) = self.load(key, now) else {
                    continue;
                };
                if members.reader_case(intro.writer(), intro.since, intro.at, now)
                    == ReaderCase::Merge
                {
                    let records = intro.records.values().cloned().collect::<Vec<_>>();
                    changed |= members.merge_cloud(intro.writer(), &records)?;
                    processed.insert(id.clone());
                }
                if !members.own().live() {
                    self.peers.membership_changed(Some(id))?;
                    return Ok(Vec::new());
                }
            }
            merged |= changed;
            if !changed {
                break;
            }
        }
        if merged {
            self.peers.membership_changed(None)?;
        }

        let waiting = members.cloud_waiting();
        let mut confirmed = Vec::new();
        let mut cards = Vec::new();
        let mut review_at = u64::MAX;
        for (id, (_, key)) in newest {
            let Ok(intro) = self.load(&key, now) else {
                continue;
            };
            let writer = intro.writer();
            let deadline = members.cloud_review_at(&id, intro.at, now);
            review_at = review_at.min(deadline);
            let accepted_here = members.live_kind(&id).is_some();
            let accepted_there = intro.records.get(members.id()).is_some_and(Member::live);
            if accepted_here && accepted_there && writer.live() {
                if waiting.iter().any(|member| member.id == id) {
                    confirmed.push(id.clone());
                }
            } else if members.reader_case(writer, intro.since, intro.at, now) == ReaderCase::Offer {
                cards.push(Card {
                    check: check_number(members.id(), &id),
                    name: clean_device_name(&writer.name.v).unwrap_or_else(|| "Device".into()),
                    os: writer.os.clone(),
                    brings: members.cloud_brings(&id, &intro.records),
                    id,
                    revision: intro.revision(),
                    already_added: accepted_there && writer.live(),
                    waiting: false,
                });
            }
        }
        members.cloud_confirmed(&confirmed)?;
        if !confirmed.is_empty() {
            self.peers.membership_changed(None)?;
        }
        for member in waiting.into_iter().filter(|m| !confirmed.contains(&m.id)) {
            cards.push(Card {
                id: member.id.clone(),
                revision: String::new(),
                check: check_number(members.id(), &member.id),
                name: member.name.v,
                os: member.os,
                brings: Vec::new(),
                already_added: false,
                waiting: true,
            });
        }
        let mut inbox = self.inbox.lock().unwrap();
        let notices = cards
            .iter()
            .filter(|card| {
                !card.waiting
                    && !inbox
                        .cards
                        .iter()
                        .any(|old| !old.waiting && old.id == card.id)
            })
            .cloned()
            .collect();
        inbox.cards = cards;
        inbox.review_at = review_at;
        Ok(notices)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Publication {
    pub since: u64,
    current: Option<Published>,
    pending: Option<Published>,
    obsolete: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Published {
    key: String,
    since: u64,
    at: u64,
    digest: String,
}

impl Publication {
    fn meta(scope: &str) -> String {
        format!("cloud_device_publication_{}", hash(scope.as_bytes()))
    }

    pub fn load(shelf: &SqliteStore, scope: &str) -> Result<Self> {
        Ok(shelf
            .try_meta(&Self::meta(scope))?
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?
            .unwrap_or_default())
    }

    pub fn save(&self, shelf: &SqliteStore, scope: &str) -> Result<()> {
        Ok(shelf.set_meta(&Self::meta(scope), &serde_json::to_string(self)?)?)
    }

    fn cleanup(
        &mut self,
        store: &impl ObjectStore,
        shelf: &SqliteStore,
        scope: &str,
    ) -> Result<()> {
        if let Some(key) = &self.obsolete {
            delete(store, key)?;
            self.obsolete = None;
            self.save(shelf, scope)?;
        }
        Ok(())
    }

    pub fn remove(
        &mut self,
        store: &impl ObjectStore,
        shelf: &SqliteStore,
        scope: &str,
    ) -> Result<()> {
        for key in self
            .current
            .iter()
            .chain(&self.pending)
            .map(|item| &item.key)
            .chain(&self.obsolete)
        {
            delete(store, key)?;
        }
        *self = Self::default();
        self.save(shelf, scope)
    }

    pub fn publish(
        &mut self,
        store: &impl ObjectStore,
        shelf: &SqliteStore,
        scope: &str,
        members: &crate::peer::members::Members,
        now: u64,
    ) -> Result<()> {
        self.cleanup(store, shelf, scope)?;
        if self.since == 0 {
            self.since = 1;
        }
        let raw = Zeroizing::new(serde_json::to_string(&members.list())?);
        if raw.len() as u64 >= MAX_BYTES {
            return Ok(());
        }
        let digest = hash(raw.as_bytes());
        let id = members.id();

        // A previous put may have succeeded before the service could commit its journal.
        if let Some(pending) = self.pending.take() {
            match get_bytes(store, &pending.key) {
                Ok(bytes)
                    if Introduction::decode(&pending.key, &bytes, now).is_some_and(|intro| {
                        intro.at == pending.at && intro.digest == pending.digest
                    }) =>
                {
                    self.obsolete = self.current.replace(pending).map(|old| old.key);
                    self.save(shelf, scope)?;
                    self.cleanup(store, shelf, scope)?;
                }
                Ok(_) => {
                    self.obsolete = Some(pending.key);
                    self.save(shelf, scope)?;
                    self.cleanup(store, shelf, scope)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    delete(store, &pending.key)?
                }
                Err(error) => {
                    self.pending = Some(pending);
                    return Err(error.into());
                }
            }
        }
        if self.current.as_ref().is_some_and(|old| {
            old.since == self.since && old.digest == digest && path_id(&old.key) == Some(id)
        }) {
            return Ok(());
        }
        let at = now.max(self.since).max(
            self.current
                .as_ref()
                .map_or(0, |old| old.at.saturating_add(1)),
        );
        let key = format!("{PREFIX}{id}/{:032x}.json", rand::random::<u128>());
        let sig =
            members.sign_introduction(signed_input(id, self.since, at, &digest).as_bytes())?;
        let bytes = Zeroizing::new(serde_json::to_vec(&Envelope {
            v: 1,
            id,
            since: self.since,
            at,
            members: serde_json::from_str(&raw)?,
            sig: &sig,
        })?);
        if bytes.len() as u64 > MAX_BYTES {
            return Ok(());
        }
        self.pending = Some(Published {
            key: key.clone(),
            since: self.since,
            at,
            digest,
        });
        self.save(shelf, scope)?;
        let uploaded = store.put_new(
            &key,
            Upload {
                bytes: bytes.len() as u64,
                reader: &mut Cursor::new(&*bytes),
            },
        )?;
        let expected = hash(&bytes);
        let verified = match uploaded.sha256 {
            Some(sha256) => sha256 == expected,
            None => hash(&get_bytes(store, &key)?) == expected,
        };
        ensure!(verified, "Could not verify device publication.");
        self.obsolete = self.current.take().map(|old| old.key);
        self.current = self.pending.take();
        self.save(shelf, scope)?;
        self.cleanup(store, shelf, scope)
    }
}

fn delete(store: &impl ObjectStore, key: &str) -> io::Result<()> {
    match store.delete(key) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests;
