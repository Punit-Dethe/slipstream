use std::{
    io::{self, Cursor, Read},
    sync::Arc,
};

use cloudwind_core::base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use cloudwind_shelf_core::sqlite::SqliteStore;
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{
    cloud::{wire::hex, ObjectStore, Upload},
    peer::members::GroupKey,
};

pub(in crate::cloud) const PREFIX: &str = "slipstream/v1/hub/";
const MAX_KEY_BYTES: u64 = 4096;

pub(crate) struct Room {
    key: hmac::Key,
    pub secret: Zeroizing<String>,
    seal: SealingKey,
    pub address: String,
}

impl Room {
    pub(crate) fn new(raw: &[u8; 32], device: &str) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, raw);
        let secret = Zeroizing::new(
            URL_SAFE_NO_PAD.encode(hmac::sign(&key, b"slipstream-hub/1 room").as_ref()),
        );
        let seal = hmac::sign(&key, b"slipstream-hub/1 seal");
        let seal = SealingKey::new(seal.as_ref());
        let address = Self::device_address(&key, device);
        Self {
            key,
            secret,
            seal,
            address,
        }
    }

    fn device_address(key: &hmac::Key, device: &str) -> String {
        hmac::sign(key, format!("slipstream-hub/1 device\n{device}").as_bytes()).as_ref()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn address_of(&self, device: &str) -> String {
        Self::device_address(&self.key, device)
    }

    fn aad(from: &str, to: Option<&str>) -> String {
        format!("slipstream-hub/1\n{from}\n{}", to.unwrap_or("*"))
    }

    pub fn seal(&self, plain: &[u8], to: Option<&str>) -> Option<String> {
        self.seal
            .seal(plain, &Self::aad(&self.address, to))
            .map(|body| STANDARD.encode(&*body))
    }

    #[cfg(test)]
    fn seal_with_nonce(
        &self,
        plain: &[u8],
        from: &str,
        to: Option<&str>,
        nonce: [u8; 12],
    ) -> Option<String> {
        self.seal
            .seal_at(plain, &Self::aad(from, to), nonce)
            .map(|body| STANDARD.encode(&*body))
    }

    pub fn open(&self, from: &str, to: Option<&str>, sealed: &str) -> Option<Zeroizing<Vec<u8>>> {
        if !hex(from, 32) || to.is_some_and(|to| !hex(to, 32)) {
            return None;
        }
        self.seal.open(
            Zeroizing::new(STANDARD.decode(sealed).ok()?),
            &Self::aad(from, to),
        )
    }
}

pub(crate) struct SealingKey(aead::LessSafeKey);

impl SealingKey {
    pub fn new(raw: &[u8]) -> Self {
        Self(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, raw).unwrap(),
        ))
    }

    pub fn seal(&self, plain: &[u8], aad: &str) -> Option<Zeroizing<Vec<u8>>> {
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok()?;
        self.seal_at(plain, aad, nonce)
    }

    pub(crate) fn seal_at(
        &self,
        plain: &[u8],
        aad: &str,
        nonce: [u8; 12],
    ) -> Option<Zeroizing<Vec<u8>>> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(plain.len() + 28));
        bytes.extend_from_slice(&nonce);
        bytes.extend_from_slice(plain);
        let tag = self
            .0
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut bytes[12..],
            )
            .ok()?;
        bytes.extend_from_slice(tag.as_ref());
        Some(bytes)
    }

    pub fn open(&self, mut bytes: Zeroizing<Vec<u8>>, aad: &str) -> Option<Zeroizing<Vec<u8>>> {
        let nonce = bytes.get(..12)?.try_into().ok()?;
        let len = self
            .0
            .open_within(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut bytes,
                12..,
            )
            .ok()?
            .len();
        bytes.truncate(len);
        Some(bytes)
    }
}

#[derive(Deserialize, Serialize)]
struct KeyBody<T> {
    v: u32,
    key: T,
}

fn decode(bytes: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
    let body: KeyBody<Zeroizing<String>> = serde_json::from_slice(bytes).ok()?;
    if body.v != 1 {
        return None;
    }
    let raw = Zeroizing::new(STANDARD.decode(body.key.as_str()).ok()?);
    Some(Zeroizing::new(raw.as_slice().try_into().ok()?))
}

fn name(path: &str) -> Option<&str> {
    path.strip_prefix(PREFIX)?.strip_suffix(".json")
}

fn generation(path: &str) -> Option<u32> {
    GroupKey::generation(name(path)?)
}

fn counts(path: &str, latest: u64) -> bool {
    name(path).is_some_and(|name| GroupKey::counts(name, latest))
}

fn fresh_path(gen: u32) -> String {
    format!("{PREFIX}{gen:08x}-{:032x}.json", rand::random::<u128>())
}

fn load(store: &impl ObjectStore, path: &str) -> io::Result<Option<Zeroizing<[u8; 32]>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    match store.get(path, 0) {
        Ok(body) => body.take(MAX_KEY_BYTES + 1).read_to_end(&mut bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok((bytes.len() as u64 <= MAX_KEY_BYTES)
        .then(|| decode(&bytes))
        .flatten())
}

fn create(store: &impl ObjectStore, path: &str, key: &[u8]) -> io::Result<Zeroizing<[u8; 32]>> {
    let encoded = Zeroizing::new(STANDARD.encode(key));
    let bytes = Zeroizing::new(serde_json::to_vec(&KeyBody {
        v: 1,
        key: encoded.as_str(),
    })?);
    store.put_new(
        path,
        Upload {
            bytes: bytes.len() as u64,
            reader: &mut Cursor::new(&*bytes),
        },
    )?;
    load(store, path)?.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
}

#[derive(Default, Deserialize, Serialize)]
struct Rotation {
    completed: String,
    pending: Option<(String, ProtectedKey)>,
    current: Option<ProtectedKey>,
}

#[derive(Deserialize, Serialize)]
struct ProtectedKey {
    path: String,
    sealed: String,
}

impl ProtectedKey {
    fn new(shelf: &SqliteStore, path: String, raw: &[u8]) -> anyhow::Result<Self> {
        let sealed = STANDARD.encode(shelf.seal_local_metadata(raw)?);
        Ok(Self { path, sealed })
    }

    fn open(&self, shelf: &SqliteStore) -> Option<Zeroizing<[u8; 32]>> {
        let raw = Zeroizing::new(
            shelf
                .unseal_local_metadata(&STANDARD.decode(&self.sealed).ok()?)
                .ok()?,
        );
        Some(Zeroizing::new(raw.as_slice().try_into().ok()?))
    }
}

pub(in crate::cloud) struct KeySync {
    request: String,
    journal: String,
    current: Option<(String, Arc<Room>)>,
    completed: String,
    cleanup: bool,
}

impl KeySync {
    pub fn new(scope: &str) -> Self {
        let hash = format!("{:x}", Sha256::digest(scope.as_bytes()));
        Self {
            request: format!("cloud_hub_rotation_request_{hash}"),
            journal: format!("cloud_hub_rotation_{hash}"),
            current: None,
            completed: String::new(),
            cleanup: false,
        }
    }

    #[cfg(test)]
    pub fn request_rotation(shelf: &SqliteStore, scope: &str) -> anyhow::Result<()> {
        let key = Self::new(scope).request;
        Ok(shelf.set_meta(&key, &format!("{:032x}", rand::random::<u128>()))?)
    }

    pub fn rotation_requested(&self, shelf: &SqliteStore) -> anyhow::Result<bool> {
        Ok(shelf.try_meta(&self.request)?.unwrap_or_default() != self.completed)
    }

    pub fn forget(shelf: &SqliteStore, scope: &str) -> anyhow::Result<()> {
        let sync = Self::new(scope);
        shelf.set_meta(&sync.request, "")?;
        shelf.set_meta(&sync.journal, &serde_json::to_string(&Rotation::default())?)?;
        Ok(())
    }

    pub fn selected_name(&self) -> Option<&str> {
        name(&self.current.as_ref()?.0)
    }

    pub fn selected_key(&self, shelf: &SqliteStore) -> Option<GroupKey> {
        let current = self.journal(shelf).ok()?.current?;
        let name = name(&current.path)?.to_string();
        let raw = current.open(shelf)?;
        Some(GroupKey {
            name,
            key: Zeroizing::new(STANDARD.encode(&*raw)),
        })
    }

    pub fn needs_cleanup(&self) -> bool {
        self.cleanup
    }

    fn journal(&self, shelf: &SqliteStore) -> anyhow::Result<Rotation> {
        Ok(shelf
            .try_meta(&self.journal)?
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?
            .unwrap_or_default())
    }

    /// The journal stores the intended path before putting it. On an ambiguous put we read the
    /// same object back, including after a restart. Local key material is sealed by the OS.
    #[cfg(test)]
    pub(in crate::cloud) fn refresh(
        &mut self,
        store: &impl ObjectStore,
        shelf: &SqliteStore,
        device: &str,
        rotate: bool,
        publish: impl Fn(&str),
    ) -> anyhow::Result<Arc<Room>> {
        self.refresh_with_local(store, shelf, device, rotate, None, latest(), publish)
    }

    /// `latest` is the latest time that counts, in milliseconds.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::cloud) fn refresh_with_local(
        &mut self,
        store: &impl ObjectStore,
        shelf: &SqliteStore,
        device: &str,
        rotate: bool,
        local: Option<GroupKey>,
        latest: u64,
        publish: impl Fn(&str),
    ) -> anyhow::Result<Arc<Room>> {
        let mut rotation = self.journal(shelf)?;
        rotation.current = rotation.current.filter(|key| counts(&key.path, latest));
        rotation.pending = rotation
            .pending
            .filter(|(_, key)| counts(&key.path, latest));
        self.current = self.current.take().filter(|(path, _)| counts(path, latest));
        // At most starts the newest key is the one in use here, which the last look at the changes
        // has shown already. Only if anything is different, everything there is listed.
        let quiet = rotation.pending.is_none()
            && (!rotate
                || shelf.try_meta(&self.request)?.unwrap_or_default() == rotation.completed);
        let own = local
            .as_ref()
            .filter(|_| quiet)
            .map(|local| format!("{PREFIX}{}.json", local.name));
        let mut known = match &own {
            Some(own) => store.known(PREFIX)?.filter(|known| {
                known.iter().filter(|path| counts(path, latest)).max() == Some(own)
            }),
            None => None,
        };
        let (paths, mut chosen, mut protect) = loop {
            let listed = known.is_none();
            let mut paths = match known.take() {
                Some(known) => known,
                None => store
                    .list(PREFIX)?
                    .map(|object| object.map(|object| object.key))
                    .collect::<io::Result<Vec<_>>>()?,
            };
            paths.sort_unstable();
            paths.dedup();
            let mut chosen = None;
            let mut protect = None;
            for path in paths.iter().rev().filter(|path| counts(path, latest)) {
                if let Some(key) = load(store, path)? {
                    let room = Room::new(&key, device);
                    if self.current.as_ref().is_none_or(|(current, old)| {
                        current != path || old.address != room.address
                    }) {
                        protect = Some(ProtectedKey::new(shelf, path.clone(), &*key)?);
                    }
                    chosen = Some((path.clone(), Arc::new(room)));
                    break;
                }
            }
            if listed || chosen.as_ref().map(|(path, _)| path) == own.as_ref() {
                break (paths, chosen, protect);
            }
        };
        if let Some(local) = local {
            let path = format!("{PREFIX}{}.json", local.name);
            if chosen.as_ref().is_none_or(|(current, _)| current < &path) {
                let raw = local
                    .open()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                let key = create(store, &path, &*raw)?;
                publish(&path);
                protect = Some(ProtectedKey::new(shelf, path.clone(), &*key)?);
                chosen = Some((path, Arc::new(Room::new(&key, device))));
            }
        }
        let requested = shelf.try_meta(&self.request)?.unwrap_or_default();
        if rotation.pending.is_none()
            && (rotate && rotation.completed != requested || chosen.is_none())
        {
            let gen = chosen
                .as_ref()
                .or(self.current.as_ref())
                .and_then(|(key, _)| generation(key))
                .unwrap_or(0);
            let path = fresh_path(gen.saturating_add(1));
            if !counts(&path, latest) {
                return Err(io::Error::from(io::ErrorKind::InvalidData).into());
            }
            let mut key = Zeroizing::new([0; 32]);
            SystemRandom::new()
                .fill(&mut *key)
                .map_err(|_| io::Error::other("Could not create hub key"))?;
            let request = if rotate {
                requested
            } else {
                rotation.completed.clone()
            };
            rotation.pending = Some((request, ProtectedKey::new(shelf, path, &*key)?));
            shelf.set_meta(&self.journal, &serde_json::to_string(&rotation)?)?;
        }
        if let Some((request, pending)) = rotation.pending.take() {
            if chosen
                .as_ref()
                .is_none_or(|(current, _)| &pending.path >= current)
            {
                let key = match load(store, &pending.path)? {
                    Some(key) => key,
                    None => {
                        let key = pending
                            .open(shelf)
                            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                        create(store, &pending.path, &*key)?
                    }
                };
                publish(&pending.path);
                chosen = Some((pending.path.clone(), Arc::new(Room::new(&key, device))));
                protect = Some(ProtectedKey::new(shelf, pending.path, &*key)?);
            }
            rotation.completed = request;
        }
        let (path, room) = chosen.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if let Some(protected) = protect {
            rotation.current = Some(protected);
        }
        shelf.set_meta(&self.journal, &serde_json::to_string(&rotation)?)?;
        self.completed = rotation.completed;
        self.cleanup = false;
        for other in paths.iter().filter(|other| **other != path) {
            if let Err(error) = store.delete(other) {
                self.cleanup |= error.kind() != io::ErrorKind::NotFound;
            }
        }
        self.current = Some((path, room.clone()));
        Ok(room)
    }
}

#[cfg(test)]
fn latest() -> u64 {
    crate::cloud::devices::wall_ms() + 24 * 60 * 60 * 1000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::fake::{Fake, Fault};

    #[test]
    fn shared_fixture_matches_key_selection_and_sealing() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../../docs/fixtures/hub.json")).unwrap();
        let key = STANDARD.decode(fixture["key"].as_str().unwrap()).unwrap();
        let id = fixture["devices"][0]["id"].as_str().unwrap();
        let room = Room::new(&key.try_into().unwrap(), id);
        assert!(room.secret.as_str() == fixture["room_secret"].as_str().unwrap());
        assert_eq!(
            format!("{:x}", Sha256::digest(room.secret.as_bytes())),
            fixture["room"]
        );
        assert!(
            STANDARD.encode(hmac::sign(&room.key, b"slipstream-hub/1 seal").as_ref())
                == fixture["seal_key"].as_str().unwrap()
        );
        for device in fixture["devices"].as_array().unwrap() {
            assert_eq!(
                room.address_of(device["id"].as_str().unwrap()),
                device["address"]
            );
        }
        for (index, example) in fixture["sealed"].as_array().unwrap().iter().enumerate() {
            let plain = example["plain"].as_str().unwrap();
            let from = example["from"].as_str().unwrap();
            let to = example["to"].as_str();
            let sealed = example["b"].as_str().unwrap();
            assert!(
                room.seal_with_nonce(plain.as_bytes(), from, to, [index as u8 + 1; 12])
                    .unwrap()
                    == sealed
            );
            assert!(room.open(from, to, sealed).unwrap().as_slice() == plain.as_bytes());
            let wrong = "f".repeat(32);
            assert!(room.open(&wrong, to, sealed).is_none());
            assert!(room.open(from, Some(&wrong), sealed).is_none());
            assert!(Room::new(&[0; 32], id).open(from, to, sealed).is_none());
        }
        let members = &fixture["members"];
        let from = members["from"].as_str().unwrap();
        let sealed = members["b"].as_str().unwrap();
        let plain = room.open(from, None, sealed).unwrap();
        assert!(plain.as_slice() == members["plain"].as_str().unwrap().as_bytes());
        assert!(matches!(
            serde_json::from_slice::<super::super::Payload>(&plain).unwrap(),
            super::super::Payload::Members { backup: false, .. }
        ));
        // As Android phones up to 0.2.0 send it.
        let mut short: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        for member in short["members"].as_array_mut().unwrap() {
            let member = member.as_object_mut().unwrap();
            member.remove("addrs").unwrap();
            member.remove("port").unwrap();
        }
        assert!(matches!(
            serde_json::from_slice::<super::super::Payload>(&serde_json::to_vec(&short).unwrap()),
            Ok(super::super::Payload::Members { .. })
        ));
        let local: GroupKey = serde_json::from_value(fixture["local_key"].clone()).unwrap();
        assert!(local.open().is_some());
        let dir = tempfile::tempdir().unwrap();
        let shelf = SqliteStore::open_in_memory(dir.path())
            .unwrap()
            .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()));
        let drive = Fake::default();
        for object in fixture["keys"]["objects"].as_array().unwrap() {
            let key = object["path"].as_str().unwrap();
            let body = object["body"].as_str().unwrap();
            drive
                .put(
                    key,
                    Upload {
                        bytes: body.len() as u64,
                        reader: &mut Cursor::new(body),
                    },
                )
                .unwrap();
        }
        let winner = fixture["keys"]["chosen"].as_str().unwrap();
        let room = KeySync::new("account")
            .refresh(&drive, &shelf, id, true, |_| {})
            .unwrap();
        assert_eq!(drive.keys(), [winner]);
        assert_eq!(room.address, fixture["devices"][0]["address"]);
    }

    #[test]
    fn a_local_key_keeps_its_name_and_competes_with_an_existing_drive_key() {
        let dir = tempfile::tempdir().unwrap();
        let shelf = SqliteStore::open_in_memory(dir.path())
            .unwrap()
            .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()));
        let drive = Fake::default();
        let mut keys = KeySync::new("account");
        keys.refresh(&drive, &shelf, "first", false, |_| {})
            .unwrap();
        let competing = GroupKey::fresh(2);
        let expected = format!("{PREFIX}{}.json", competing.name);
        let from_local = keys
            .refresh_with_local(
                &drive,
                &shelf,
                "second",
                false,
                Some(competing),
                latest(),
                |_| {},
            )
            .unwrap();
        assert_eq!(drive.keys(), [expected]);
        let mut another = KeySync::new("account");
        let from_drive = another
            .refresh_with_local(
                &drive,
                &shelf,
                "second",
                false,
                Some(GroupKey::fresh(1)),
                latest(),
                |_| {},
            )
            .unwrap();
        assert_eq!(from_local.address, from_drive.address);
        assert_eq!(keys.selected_name(), another.selected_name());
    }

    #[test]
    fn a_key_with_an_implausible_number_is_removed_from_drive_and_from_this_computer() {
        let dir = tempfile::tempdir().unwrap();
        let shelf = SqliteStore::open_in_memory(dir.path())
            .unwrap()
            .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()));
        let drive = Fake::default();
        let ahead = fresh_path(u32::MAX);
        create(&drive, &ahead, &[7; 32]).unwrap();
        let mut keys = KeySync::new("account");
        let stored = Rotation {
            completed: String::new(),
            pending: Some((
                String::new(),
                ProtectedKey::new(&shelf, fresh_path(u32::MAX), &[8; 32]).unwrap(),
            )),
            current: Some(ProtectedKey::new(&shelf, ahead, &[7; 32]).unwrap()),
        };
        shelf
            .set_meta(&keys.journal, &serde_json::to_string(&stored).unwrap())
            .unwrap();
        keys.refresh(&drive, &shelf, "device", true, |_| {})
            .unwrap();
        let paths = drive.keys();
        assert_eq!(paths.len(), 1);
        assert_eq!(generation(&paths[0]), Some(1));
        assert_eq!(
            keys.selected_key(&shelf).unwrap().name,
            name(&paths[0]).unwrap()
        );
    }

    #[test]
    fn rotation_resumes_the_same_key_after_an_interrupted_put_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            SqliteStore::open_in_state_dir(dir.path())
                .unwrap()
                .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()))
        };
        let drive = Fake::default();
        let shelf = open();
        let mut sync = KeySync::new("account");
        let first = sync
            .refresh(&drive, &shelf, "computer", true, |_| {})
            .unwrap();
        let old_path = drive.keys().pop().unwrap();
        assert_eq!(generation(&old_path), Some(1));
        KeySync::request_rotation(&shelf, "account").unwrap();
        drive.next_put_fault(Fault::Cut(35));
        assert!(sync
            .refresh(&drive, &shelf, "computer", true, |_| {})
            .is_err());
        assert_eq!(drive.keys(), [old_path]);
        let pending = sync.journal(&shelf).unwrap().pending.unwrap().1;
        let key = pending.open(&shelf).unwrap();
        drop(shelf);
        let shelf = open();
        let mut sync = KeySync::new("account");
        let second = sync
            .refresh(&drive, &shelf, "computer", true, |_| {})
            .unwrap();
        assert_ne!(first.address, second.address);
        assert_eq!(second.address, Room::new(&key, "computer").address);
        assert_eq!(generation(&pending.path), Some(2));
        assert_eq!(drive.keys(), [pending.path]);
        assert!(!sync.rotation_requested(&shelf).unwrap());
    }
}
