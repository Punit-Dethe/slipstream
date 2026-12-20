use std::{
    collections::BTreeMap,
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{Peer, PeerOs};

const MAX_REVOKED: usize = 64;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Record {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub addresses: Vec<Ipv4Addr>,
    pub port: u16,
    pub inbound_hash: String,
    pub outbound: Zeroizing<String>,
    pub allow_send: bool,
    pub allow_receive: bool,
    #[serde(default = "default_true")]
    pub sync_collections: bool,
    pub paired_at: u64,
    pub last_seen: u64,
}

fn default_true() -> bool {
    true
}

impl Record {
    pub fn peer(&self, enabled: bool) -> Peer {
        Peer {
            id: self.id.clone(),
            name: self.name.clone(),
            os: self.os,
            allow_send: enabled && self.allow_send,
            allow_receive: enabled && self.allow_receive,
            sync_collections: enabled && self.sync_collections,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Data {
    v: u32,
    peers: BTreeMap<String, Record>,
    revoked: Vec<String>,
}

pub(super) enum Auth {
    Peer(Record),
    Revoked,
    Denied,
}

pub(super) struct Store {
    path: PathBuf,
    data: Mutex<Data>,
}

pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Store {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("peers.json");
        let data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Data>(&Zeroizing::new(bytes))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Data {
                v: 1,
                peers: BTreeMap::new(),
                revoked: Vec::new(),
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(data.v == 1, "unsupported peer store version");
        Ok(Self {
            path,
            data: Mutex::new(data),
        })
    }

    pub fn list(&self) -> Vec<Record> {
        self.data.lock().unwrap().peers.values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<Record> {
        self.data.lock().unwrap().peers.get(id).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.data.lock().unwrap().peers.is_empty()
    }

    pub fn authenticate(&self, bearer: &str) -> Auth {
        if bearer.len() != 64 {
            return Auth::Denied;
        }
        let digest = hash(bearer.as_bytes());
        let data = self.data.lock().unwrap();
        let matches = |value: &str| bool::from(value.as_bytes().ct_eq(digest.as_bytes()));
        if let Some(peer) = data.peers.values().find(|peer| matches(&peer.inbound_hash)) {
            Auth::Peer(peer.clone())
        } else if data.revoked.iter().any(|revoked| matches(revoked)) {
            Auth::Revoked
        } else {
            Auth::Denied
        }
    }

    fn commit(&self, current: &mut Data, updated: Data) -> Result<()> {
        let dir = self.path.parent().expect("peer store parent");
        fs::create_dir_all(dir)?;
        let temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(temp.as_file(), &updated)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|e| e.error)?;
        *current = updated;
        Ok(())
    }

    pub fn insert(&self, peer: Record) -> Result<()> {
        let mut data = self.data.lock().unwrap();
        let mut updated = data.clone();
        if let Some(previous) = updated.peers.insert(peer.id.clone(), peer) {
            revoke(&mut updated, previous.inbound_hash);
        }
        self.commit(&mut data, updated)
    }

    pub fn remove(&self, id: &str, inbound_hash: &str) -> Result<bool> {
        let mut data = self.data.lock().unwrap();
        if !data
            .peers
            .get(id)
            .is_some_and(|peer| peer.inbound_hash == inbound_hash)
        {
            return Ok(false);
        }
        let mut updated = data.clone();
        let previous = updated.peers.remove(id).unwrap();
        revoke(&mut updated, previous.inbound_hash);
        self.commit(&mut data, updated)?;
        Ok(true)
    }

    pub fn update(
        &self,
        id: &str,
        change: impl FnOnce(&mut Record) -> bool,
    ) -> Result<Option<Record>> {
        let mut data = self.data.lock().unwrap();
        let Some(mut peer) = data.peers.get(id).cloned() else {
            return Ok(None);
        };
        if change(&mut peer) {
            let mut updated = data.clone();
            updated.peers.insert(id.into(), peer.clone());
            self.commit(&mut data, updated)?;
        }
        Ok(Some(peer))
    }
}

fn revoke(data: &mut Data, hash: String) {
    data.revoked.push(hash);
    if data.revoked.len() > MAX_REVOKED {
        data.revoked.remove(0);
    }
}
