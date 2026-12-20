use std::{
    collections::BTreeMap,
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    members::{Kind, Member},
    Peer, PeerOs,
};

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Record {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub addresses: Vec<Ipv4Addr>,
    pub port: u16,
    pub allow_send: bool,
    pub allow_receive: bool,
    #[serde(default = "default_true")]
    pub sync_collections: bool,
    pub last_seen: u64,
    #[serde(default)]
    pub member_stamp: String,
}

fn default_true() -> bool {
    true
}

impl Record {
    pub fn for_member(member: &Member) -> Self {
        Self {
            id: member.id.clone(),
            name: member.name.v.clone(),
            os: match member.os.as_str() {
                "windows" => PeerOs::Windows,
                "macos" => PeerOs::Macos,
                "linux" => PeerOs::Linux,
                _ => PeerOs::Other,
            },
            addresses: member.addrs.clone(),
            port: member.port,
            allow_send: member.kind == Kind::Computer,
            allow_receive: member.kind == Kind::Computer,
            sync_collections: true,
            last_seen: 0,
            member_stamp: member
                .profile
                .as_ref()
                .map(|profile| profile.t.0.clone())
                .unwrap_or_default(),
        }
    }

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

#[derive(Clone, Default, Deserialize, Serialize)]
struct Data {
    peers: BTreeMap<String, Record>,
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
            Ok(bytes) => serde_json::from_slice::<Data>(&zeroize::Zeroizing::new(bytes))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e.into()),
        };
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

    pub fn reconcile(&self, local: &str, members: &[Member]) -> Result<()> {
        let mut data = self.data.lock().unwrap();
        let mut next = Data::default();
        let mut changed = false;
        for member in members
            .iter()
            .filter(|member| member.id != local && member.kind == Kind::Computer && member.live())
        {
            let mut record = Record::for_member(member);
            if let Some(existing) = data.peers.get(&member.id) {
                if record.member_stamp > existing.member_stamp {
                    record.allow_send = existing.allow_send;
                    record.allow_receive = existing.allow_receive;
                    record.sync_collections = existing.sync_collections;
                    record.last_seen = existing.last_seen;
                    if record.addresses.is_empty() {
                        record.addresses.clone_from(&existing.addresses);
                    }
                    changed = true;
                } else {
                    record = existing.clone();
                }
            } else {
                changed = true;
            }
            next.peers.insert(record.id.clone(), record);
        }
        if changed || next.peers.len() != data.peers.len() {
            self.commit(&mut data, next)?;
        }
        Ok(())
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
