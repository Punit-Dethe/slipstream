use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use cloudwind_shelf_core::DeviceSyncSettings;
use rand::Rng;
use serde::{Deserialize, Serialize};

use super::{
    client::{read_json, Client, Stop},
    discovery::Discovery,
    members::{Kind, LocalKey, Member, Members},
    pairing::{Device, MAX_CONTROL_BODY},
    sessions::{MemberList, Sessions},
    store::{Record, Store},
    Peer, PeerBody, PeerConn, PeerError, PeerFeed, PeerOs, PeerResponse, PeerState, RemoteStatus,
    PROTOCOL,
};

const HEARTBEAT: Duration = Duration::from_secs(60);
const NETWORK_TICK: Duration = Duration::from_secs(5);
const CONTROL_IDLE: Duration = Duration::from_secs(3);
/// A link that lasted this long was good. What ended it says nothing about the next one.
const STEADY: Duration = Duration::from_secs(5);
const MAX_ADDRESSES: usize = 8;

type ChangeHook = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct PeerManager {
    pub(super) store: Store,
    pub(crate) members: Members,
    pub(super) sessions: Sessions,
    phone_seen: Mutex<BTreeMap<String, u64>>,
    pub(crate) add: super::add::AddDevices,
    pub(super) discovery: Mutex<Discovery>,
    pub(super) feed: Arc<dyn PeerFeed>,
    local: Mutex<Local>,
    entries: Mutex<BTreeMap<String, Entry>>,
    polls: Mutex<BTreeMap<String, Arc<()>>>,
    outbox: OnceLock<Weak<crate::outbox::Outbox>>,
    quick_send: OnceLock<Arc<super::quick_send::PeerQuickSend>>,
    change_hook: Mutex<Option<ChangeHook>>,
    discovery_task: Mutex<Option<flume::Sender<()>>>,
    stopping: AtomicBool,
    cloud_departed: AtomicBool,
    #[cfg(feature = "shelf")]
    cloud_leaving: AtomicBool,
    #[cfg(feature = "shelf")]
    cloud_hooks: OnceLock<(ChangeHook, ChangeHook)>,
    #[cfg(feature = "shelf")]
    collection_links_epoch: AtomicU64,
    addresses: Box<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>,
}

/// A device was removed, but the key it knows is still in use.
#[derive(Debug)]
pub(crate) struct KeyKept;

impl std::fmt::Display for KeyKept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "The device was removed, but it can still connect to your other devices over the \
             internet. Slipstream will try again to change the connection key.",
        )
    }
}

impl std::error::Error for KeyKept {}

struct Local {
    device: Device,
    port: u16,
    addrs: Vec<Ipv4Addr>,
    settings: DeviceSyncSettings,
}

struct Entry {
    state: PeerState,
    remote: RemoteStatus,
    inbound: Option<Instant>,
    dial_ok: bool,
    seen: u64,
    bye: bool,
    worker: Option<Worker>,
    connection: Weak<Connection>,
}

struct Worker {
    control: Arc<Control>,
    handle: JoinHandle<()>,
}

impl Entry {
    fn new(enabled: bool) -> Self {
        Self {
            state: if enabled {
                PeerState::Connecting
            } else {
                PeerState::Paused
            },
            remote: RemoteStatus::default(),
            inbound: None,
            dial_ok: false,
            seen: 0,
            bye: false,
            worker: None,
            connection: Weak::new(),
        }
    }

    fn inbound_recent(&self) -> bool {
        self.inbound.is_some_and(|last| last.elapsed() < HEARTBEAT)
    }

    fn current_state(&self) -> PeerState {
        if self.state == PeerState::Connected && !self.dial_ok && !self.inbound_recent() {
            PeerState::Offline
        } else {
            self.state
        }
    }
}

#[derive(Default)]
struct Signal {
    ending: bool,
    wake: bool,
    /// This computer changed something, as opposed to the other one merely calling.
    urgent: bool,
    attempt: Option<Arc<Stop>>,
}

#[derive(Default)]
struct Control {
    signal: Mutex<Signal>,
    changed: Condvar,
}

impl Control {
    fn next_attempt(&self) -> Option<Arc<Stop>> {
        let mut signal = self.signal.lock().unwrap();
        if signal.ending {
            return None;
        }
        signal.wake = false;
        signal.urgent = false;
        let stop = Arc::new(Stop::default());
        signal.attempt = Some(stop.clone());
        Some(stop)
    }

    fn wake(&self, interrupt: bool, ending: bool) {
        let mut signal = self.signal.lock().unwrap();
        signal.wake = true;
        signal.urgent |= interrupt || ending;
        signal.ending |= ending;
        if interrupt {
            if let Some(attempt) = signal.attempt.take() {
                attempt.stop();
            }
        }
        self.changed.notify_all();
    }

    fn wait(&self, duration: Duration) -> bool {
        let signal = self.signal.lock().unwrap();
        self.changed
            .wait_timeout_while(signal, duration, |signal| !signal.wake)
            .unwrap()
            .0
            .wake
    }

    /// Like `wait`, but calls from the other computer do not cut it short.
    fn hold_off(&self, duration: Duration) -> bool {
        let signal = self.signal.lock().unwrap();
        self.changed
            .wait_timeout_while(signal, duration, |signal| !signal.urgent)
            .unwrap()
            .0
            .urgent
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Hello {
    pub v: u32,
    pub name: String,
    pub os: PeerOs,
    pub port: u16,
    pub addrs: Vec<Ipv4Addr>,
    pub accepts: bool,
    pub sends: bool,
    #[serde(default)]
    pub collections: bool,
    pub feed_cursor: Option<String>,
    #[serde(default)]
    pub members: Option<String>,
    pub accounts: Option<String>,
    pub hub: Option<String>,
}

impl Hello {
    fn status(&self) -> RemoteStatus {
        RemoteStatus {
            accepts: self.accepts,
            sends: self.sends,
            collections: self.collections,
            feed_cursor: self.feed_cursor.clone(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct View {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub kind: Kind,
    pub legacy: bool,
    state: PeerState,
    last_seen: u64,
    allow_send: bool,
    allow_receive: bool,
    peer_accepts: bool,
    peer_sends: bool,
    sync_collections: bool,
    peer_collections: bool,
}

pub(super) struct PollSlot<'a> {
    manager: &'a PeerManager,
    id: &'a str,
    owner: Arc<()>,
}

impl Drop for PollSlot<'_> {
    fn drop(&mut self) {
        let mut polls = self.manager.polls.lock().unwrap();
        if polls
            .get(self.id)
            .is_some_and(|owner| Arc::ptr_eq(owner, &self.owner))
        {
            polls.remove(self.id);
        }
    }
}

impl PeerManager {
    pub(crate) fn start(
        dir: &Path,
        identity: &crate::lan::Identity,
        name: String,
        addr: SocketAddr,
        settings: DeviceSyncSettings,
        feed: Arc<dyn PeerFeed>,
    ) -> anyhow::Result<Arc<Self>> {
        let known = Mutex::new(None::<(Ipv4Addr, Instant, Vec<Ipv4Addr>)>);
        let addresses = move || {
            if addr.ip().is_unspecified() {
                // Listing every adapter is expensive. The main route tells most changes at once.
                let route = crate::default_route_ipv4();
                let mut known = known.lock().unwrap();
                if let Some((_, _, addrs)) = known.as_ref().filter(|(old, at, addrs)| {
                    route == Some(*old) && at.elapsed() < HEARTBEAT && !addrs.is_empty()
                }) {
                    return addrs.clone();
                }
                let addrs: Vec<Ipv4Addr> = crate::local_addrs()
                    .into_iter()
                    .filter_map(|ip| ip.parse().ok())
                    .collect();
                *known = route.map(|route| (route, Instant::now(), addrs.clone()));
                addrs
            } else {
                match addr.ip() {
                    std::net::IpAddr::V4(ip) if ip.is_private() => vec![ip],
                    _ => Vec::new(),
                }
            }
        };
        Self::new(
            dir,
            identity,
            name,
            addr.port(),
            settings,
            feed,
            true,
            Box::new(addresses),
        )
    }

    pub(crate) fn new(
        dir: &Path,
        identity: &crate::lan::Identity,
        name: String,
        port: u16,
        settings: DeviceSyncSettings,
        feed: Arc<dyn PeerFeed>,
        multicast: bool,
        addresses: Box<dyn Fn() -> Vec<Ipv4Addr> + Send + Sync>,
    ) -> anyhow::Result<Arc<Self>> {
        let key = LocalKey::from_identity(identity)?;
        let id = key.id.clone();
        let store = Store::load(dir)?;
        let os = if cfg!(windows) {
            PeerOs::Windows
        } else if cfg!(target_os = "macos") {
            PeerOs::Macos
        } else {
            PeerOs::Linux
        };
        let addrs = addresses();
        let os_wire = match os {
            PeerOs::Windows => "windows",
            PeerOs::Macos => "macos",
            _ => "linux",
        };
        let members = Members::open(dir, key, name.clone(), os_wire.into(), addrs.clone(), port)?;
        let departed = !members.own().live();
        if departed {
            members.clear_departed()?;
        }
        store.reconcile(&id, &members.list())?;
        let entries = store
            .list()
            .into_iter()
            .map(|record| (record.id, Entry::new(settings.enabled)))
            .collect();
        let manager = Arc::new(Self {
            store,
            members,
            sessions: Sessions::default(),
            phone_seen: Mutex::default(),
            add: Default::default(),
            discovery: Mutex::new(Discovery::new(multicast)),
            feed,
            local: Mutex::new(Local {
                device: Device { id, name, os },
                port,
                addrs,
                settings,
            }),
            entries: Mutex::new(entries),
            polls: Mutex::default(),
            outbox: OnceLock::new(),
            quick_send: OnceLock::new(),
            change_hook: Mutex::default(),
            discovery_task: Mutex::default(),
            stopping: AtomicBool::new(false),
            cloud_departed: AtomicBool::new(departed),
            #[cfg(feature = "shelf")]
            cloud_leaving: AtomicBool::new(false),
            #[cfg(feature = "shelf")]
            cloud_hooks: OnceLock::new(),
            #[cfg(feature = "shelf")]
            collection_links_epoch: AtomicU64::new(0),
            addresses,
        });
        manager.refresh_network(false);
        manager.refresh_member_profile();
        manager.ensure_workers();
        manager.kick_discovery();
        Ok(manager)
    }

    pub(crate) fn set_changed_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.change_hook.lock().unwrap() = Some(Arc::new(hook));
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn set_cloud_hooks(
        &self,
        removed: impl Fn() + Send + Sync + 'static,
        network: impl Fn() + Send + Sync + 'static,
    ) {
        let _ = self.cloud_hooks.set((Arc::new(removed), Arc::new(network)));
    }

    fn notify(&self) {
        let hook = self.change_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(super) fn device(&self) -> Device {
        self.local.lock().unwrap().device.clone()
    }

    pub(super) fn port(&self) -> u16 {
        self.local.lock().unwrap().port
    }

    pub(super) fn settings(&self) -> DeviceSyncSettings {
        self.local.lock().unwrap().settings.clone()
    }

    fn links_enabled(&self) -> bool {
        let settings = self.settings();
        settings.enabled || settings.collections
    }

    pub(crate) fn feed_peer(&self, id: &str) -> Option<Peer> {
        if self.stopping.load(Ordering::Acquire) {
            return None;
        }
        // Phones are members too. They only take part in collections, never in the clipboard.
        if self.members.set_aside(id) {
            return None;
        }
        let record = match self.members.live_kind(id)? {
            Kind::Computer => self.store.get(id)?,
            Kind::Phone => Record::for_member(&self.group_phone(id)?),
        };
        let settings = self.settings();
        let mut peer = record.peer(settings.enabled);
        peer.sync_collections &= settings.collections;
        Some(peer)
    }

    /// Whether a connected computer takes this one's copies right now.
    #[cfg(feature = "shelf")]
    pub(crate) fn clipboard_reaches_computer(&self) -> bool {
        let connected: Vec<String> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, entry)| {
                entry.current_state() == PeerState::Connected && entry.remote.accepts
            })
            .map(|(id, _)| id.clone())
            .collect();
        connected.iter().any(|id| {
            self.feed_peer(id)
                .is_some_and(|peer| peer.is_computer() && peer.allow_send)
        })
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn collection_links_epoch(&self) -> u64 {
        self.collection_links_epoch.load(Ordering::Relaxed)
    }

    pub(crate) fn collection_connections(&self) -> Vec<Arc<dyn PeerConn>> {
        self.entries
            .lock()
            .unwrap()
            .values()
            .filter(|entry| entry.current_state() == PeerState::Connected && entry.remote.collections)
            .filter_map(|entry| {
                entry
                    .connection
                    .upgrade()
                    .map(|conn| conn as Arc<dyn PeerConn>)
            })
            .collect()
    }

    pub(crate) fn take_cloud_departure(&self) -> bool {
        self.cloud_departed.swap(false, Ordering::Relaxed)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn take_cloud_leave(&self) -> bool {
        self.cloud_leaving.swap(false, Ordering::Relaxed)
    }

    pub(crate) fn removed_devices(&self) -> std::collections::BTreeSet<String> {
        self.members
            .list()
            .into_iter()
            .filter(|record| !record.live())
            .map(|record| record.id)
            .collect()
    }

    pub(crate) fn quick_target(&self, target: &str) -> bool {
        match target.strip_prefix("peer:") {
            Some(id) => {
                !self.members.set_aside(id) && self.members.live_kind(id) == Some(Kind::Computer)
            }
            None => {
                !self.members.set_aside(target)
                    && self.members.live_kind(target) == Some(Kind::Phone)
            }
        }
    }

    pub(crate) fn set_outbox(&self, outbox: &Arc<crate::outbox::Outbox>) {
        let _ = self.outbox.set(Arc::downgrade(outbox));
    }

    pub(super) fn has_outbox(&self) -> bool {
        self.outbox.get().and_then(Weak::upgrade).is_some()
    }

    pub(crate) fn set_quick_send(&self, quick_send: Arc<super::quick_send::PeerQuickSend>) {
        let _ = self.quick_send.set(quick_send);
    }

    pub(crate) fn quick_targets(&self) -> Vec<cloudwind_shelf_core::Device> {
        let mut devices: Vec<_> = self
            .store
            .list()
            .iter()
            .filter(|record| !self.members.set_aside(&record.id))
            .map(|record| {
                let view = self.view(record);
                cloudwind_shelf_core::Device {
                    id: cloudwind_shelf_core::DeviceId(format!("peer:{}", view.id)),
                    alias: view.name,
                    device_type: cloudwind_shelf_core::DeviceType::Desktop,
                    online: view.state == PeerState::Connected,
                    queues_offline: true,
                }
            })
            .collect();
        for member in self.members.list().into_iter().filter(|member| {
            member.kind == Kind::Phone && member.live() && !self.members.set_aside(&member.id)
        }) {
            let seen = self.phone_seen(&member.id);
            devices.push(cloudwind_shelf_core::Device {
                id: cloudwind_shelf_core::DeviceId(member.id),
                alias: member.name.v,
                device_type: cloudwind_shelf_core::DeviceType::Mobile,
                online: crate::paired_devices::now_secs().saturating_sub(seen)
                    < crate::paired_devices::ONLINE_SECS,
                queues_offline: true,
            });
        }
        devices
    }

    pub(crate) fn phone_seen(&self, id: &str) -> u64 {
        self.phone_seen
            .lock()
            .unwrap()
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn note_phone(&self, id: &str) {
        let now = crate::paired_devices::now_secs();
        let previous = self.phone_seen.lock().unwrap().insert(id.into(), now);
        if previous
            .is_none_or(|seen| now.saturating_sub(seen) >= crate::paired_devices::ONLINE_SECS)
        {
            self.notify();
        }
    }

    pub(crate) fn group_phone(&self, id: &str) -> Option<Member> {
        self.members
            .get(id)
            .filter(|member| member.kind == Kind::Phone && member.live())
    }

    pub(crate) fn group_phones(&self) -> Vec<Member> {
        self.members
            .list()
            .into_iter()
            .filter(|member| member.kind == Kind::Phone && member.live())
            .collect()
    }

    pub(crate) fn legacy_phone_id(&self, id: &str) -> Option<String> {
        self.members.legacy_id(id)
    }

    pub(crate) fn upgraded_phone(&self, id: &str) -> Option<String> {
        self.members.upgrade(id)
    }

    pub(crate) fn removed_upgrade(&self, legacy_id: &str) -> bool {
        self.upgraded_phone(legacy_id)
            .and_then(|id| self.members.get(&id))
            .is_some_and(|phone| !phone.live())
    }

    pub(crate) fn preferences(self: &Arc<Self>, name: String, settings: DeviceSyncSettings) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let (renamed, changed, enabled) = {
            let mut local = self.local.lock().unwrap();
            let renamed = local.device.name != name;
            let changed = local.settings != settings;
            local.device.name = name;
            local.settings = settings;
            (
                renamed,
                changed,
                local.settings.enabled || local.settings.collections,
            )
        };
        if renamed {
            self.refresh_network(false);
            self.refresh_member_profile();
        }
        if changed || renamed {
            let mut entries = self.entries.lock().unwrap();
            for entry in entries.values_mut() {
                if !enabled {
                    entry.state = PeerState::Paused;
                }
                if let Some(worker) = &entry.worker {
                    worker.control.wake(true, !enabled);
                }
            }
            drop(entries);
            self.feed.settings_changed();
            self.ensure_workers();
            self.notify();
        }
    }

    pub(crate) fn maintenance(&self) {
        if !self.browsing() && !self.members.has_live_phone() {
            self.refresh_network(false);
        }
    }

    pub(crate) fn shutdown(&self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(qs) = self.quick_send.get() {
            qs.shutdown();
        }
        self.add.close(self);
        self.discovery.lock().unwrap().close();
        if let Some(sender) = self.discovery_task.lock().unwrap().as_ref() {
            let _ = sender.try_send(());
        }
        let workers: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .values_mut()
            .filter_map(|entry| entry.worker.take())
            .collect();
        for worker in &workers {
            worker.control.wake(true, true);
        }
        self.feed.settings_changed();
        for worker in workers {
            let _ = worker.handle.join();
        }
        self.notify();
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn group_metadata_changed(&self) {
        let mut entries = self.entries.lock().unwrap();
        for (id, entry) in entries.iter_mut() {
            if self.members.set_aside(id) {
                entry.state = PeerState::Offline;
            }
            if let Some(worker) = &entry.worker {
                worker.control.wake(true, false);
            }
        }
        drop(entries);
        self.feed.settings_changed();
    }

    pub(crate) fn membership_changed(self: &Arc<Self>, source: Option<&str>) -> anyhow::Result<()> {
        // A missing key must not keep a removed device connected. The next change tries again.
        #[cfg(feature = "shelf")]
        let _ = self.members.ensure_hub(false);
        let old = self.store.list();
        let dropped = !self.members.own().live();
        if dropped {
            self.cloud_departed.store(true, Ordering::Relaxed);
            self.members.clear_departed()?;
        }
        self.store
            .reconcile(&self.members.key.id, &self.members.list())?;
        let records = self.store.list();
        let current: HashSet<_> = records.iter().map(|record| record.id.as_str()).collect();
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|id, entry| {
            if current.contains(id.as_str()) {
                return true;
            }
            if let Some(worker) = &entry.worker {
                worker.control.wake(true, true);
            }
            false
        });
        let enabled = self.links_enabled();
        for record in &records {
            let interrupt = source != Some(&record.id) || self.members.set_aside(&record.id);
            let entry = entries
                .entry(record.id.clone())
                .or_insert_with(|| Entry::new(enabled));
            if let Some(worker) = &entry.worker {
                worker.control.wake(interrupt, false);
            }
        }
        drop(entries);
        for record in old
            .into_iter()
            .filter(|record| !current.contains(record.id.as_str()))
        {
            self.feed.forget(&record.id);
            if let Some(quick) = self.quick_send.get() {
                quick.forget(&record.id);
            }
            if let Some(outbox) = self.outbox.get().and_then(Weak::upgrade) {
                let _ = outbox.purge_device(&format!("peer:{}", record.id));
            }
        }
        self.ensure_workers();
        self.kick_discovery();
        self.notify();
        Ok(())
    }

    /// Fails with `KeyKept` when the device is removed but still knows the key of the others.
    pub(crate) fn remove_member(self: &Arc<Self>, id: &str) -> anyhow::Result<bool> {
        if !self.members.remove(id)? {
            return Ok(false);
        }
        // Send the signed removal before dropping the affected link or clearing our own list.
        // A subsequent exchange between any remaining computers also carries the tombstone.
        let leaving = id == self.members.key.id;
        #[cfg(feature = "shelf")]
        if let Some((removed, _)) = self.cloud_hooks.get() {
            removed();
        }
        let records = if leaving {
            self.store.list()
        } else {
            self.store.get(id).into_iter().collect()
        };
        if !leaving {
            self.membership_changed(None)?;
        }
        thread::scope(|scope| {
            for record in records {
                let _ = thread::Builder::new()
                    .name("peer-removal".into())
                    .stack_size(256 * 1024)
                    .spawn_scoped(scope, move || {
                        if let Ok(client) = dial(
                            &self.endpoints(&record),
                            &record.id,
                            &Arc::new(Stop::default()),
                        ) {
                            let _ = self.exchange_members(&client);
                        }
                    });
            }
        });
        if let Some(outbox) = self.outbox.get().and_then(Weak::upgrade) {
            let _ = outbox.purge_device(id);
        }
        if leaving {
            #[cfg(feature = "shelf")]
            self.cloud_leaving.store(true, Ordering::Relaxed);
            self.membership_changed(None)?;
        } else if self.members.awaits_key() {
            return Err(KeyKept.into());
        }
        Ok(true)
    }

    pub(super) fn permissions(
        &self,
        id: &str,
        send: Option<bool>,
        receive: Option<bool>,
        collections: Option<bool>,
    ) -> anyhow::Result<Option<View>> {
        let record = self.store.update(id, |peer| {
            let before = (peer.allow_send, peer.allow_receive, peer.sync_collections);
            peer.allow_send = send.unwrap_or(peer.allow_send);
            peer.allow_receive = receive.unwrap_or(peer.allow_receive);
            peer.sync_collections = collections.unwrap_or(peer.sync_collections);
            before != (peer.allow_send, peer.allow_receive, peer.sync_collections)
        })?;
        if let Some(peer) = &record {
            self.wake_link(&peer.id, true);
            self.feed.settings_changed();
            self.notify();
        }
        Ok(record.as_ref().map(|peer| self.view(peer)))
    }

    pub(super) fn view(&self, record: &Record) -> View {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(&record.id);
        View {
            id: record.id.clone(),
            name: record.name.clone(),
            os: record.os,
            kind: Kind::Computer,
            legacy: false,
            state: entry.map_or(PeerState::Offline, Entry::current_state),
            last_seen: entry.map_or(record.last_seen, |entry| entry.seen.max(record.last_seen)),
            allow_send: record.allow_send,
            allow_receive: record.allow_receive,
            peer_accepts: entry.is_some_and(|entry| entry.remote.accepts),
            peer_sends: entry.is_some_and(|entry| entry.remote.sends),
            sync_collections: record.sync_collections,
            peer_collections: entry.is_some_and(|entry| entry.remote.collections),
        }
    }

    pub(super) fn hello(&self, peer: &Record) -> Hello {
        let (device, port, addrs, settings) = {
            let local = self.local.lock().unwrap();
            (
                local.device.clone(),
                local.port,
                local.addrs.clone(),
                local.settings.clone(),
            )
        };
        let clips = settings.enabled && self.feed.live_clips();
        Hello {
            v: PROTOCOL,
            name: device.name,
            os: device.os,
            port,
            addrs,
            accepts: clips && peer.allow_receive,
            sends: clips && peer.allow_send,
            collections: settings.collections && peer.sync_collections,
            feed_cursor: self.feed.cursor_for(&peer.id),
            members: Some(self.members.digest()),
            accounts: Some(self.members.accounts_digest()),
            hub: self.members.hub_name(),
        }
    }

    pub(super) fn contact(
        &self,
        peer: &Record,
        hello: Option<&Hello>,
        address: Option<Ipv4Addr>,
        incoming: bool,
    ) {
        let now = crate::paired_devices::now_secs();
        let _ = self.store.update(&peer.id, |record| {
            let mut changed = now.saturating_sub(record.last_seen) >= HEARTBEAT.as_secs();
            if changed {
                record.last_seen = now;
            }
            if let Some(hello) = hello {
                let mut addresses = Vec::with_capacity(MAX_ADDRESSES);
                for ip in address
                    .into_iter()
                    .chain(hello.addrs.iter().copied().filter(Ipv4Addr::is_private))
                    .chain(record.addresses.iter().copied())
                {
                    if addresses.len() == MAX_ADDRESSES {
                        break;
                    }
                    if !addresses.contains(&ip) {
                        addresses.push(ip);
                    }
                }
                let name = crate::paired_devices::clean_device_name(&hello.name)
                    .unwrap_or_else(|| record.name.clone());
                changed |= record.addresses != addresses
                    || record.port != hello.port
                    || record.name != name
                    || record.os != hello.os;
                record.addresses = addresses;
                record.port = hello.port;
                record.name = name;
                record.os = hello.os;
            }
            changed
        });
        let enabled = self.links_enabled();
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&peer.id) else {
            return;
        };
        let before = entry.current_state();
        entry.seen = now;
        let mut remote_changed = false;
        if let Some(hello) = hello {
            let remote = hello.status();
            remote_changed = (remote.accepts, remote.sends, remote.collections)
                != (
                    entry.remote.accepts,
                    entry.remote.sends,
                    entry.remote.collections,
                );
            entry.remote = remote;
            if incoming || hello.accepts || hello.sends || hello.collections {
                entry.bye = false;
            }
        }
        if incoming {
            entry.inbound = Some(Instant::now());
            if !entry.bye
                && !matches!(
                    entry.state,
                    PeerState::NeedsPairing | PeerState::Incompatible
                )
            {
                entry.state = next_state(enabled, AttemptState::Offline, true);
            }
            if let Some(worker) = &entry.worker {
                // Do not tear down a healthy feed just because the other peer polls it.
                if !entry.dial_ok || remote_changed {
                    worker.control.wake(remote_changed, false);
                }
            }
        }
        let changed = before != entry.current_state() || remote_changed;
        drop(entries);
        if changed {
            self.notify();
        }
    }

    pub(super) fn bye(&self, id: &str) {
        let enabled = self.links_enabled();
        if let Some(entry) = self.entries.lock().unwrap().get_mut(id) {
            entry.inbound = None;
            entry.bye = true;
            entry.remote = RemoteStatus::default();
            entry.state = next_state(enabled, AttemptState::Offline, false);
            if let Some(worker) = &entry.worker {
                worker.control.wake(true, false);
            }
        }
        self.notify();
    }

    /// A device listens once. A newer poll means that it gave up the older one, which can stay
    /// parked here long after its connection has gone.
    pub(super) fn poll_slot<'a>(&'a self, id: &'a str) -> Option<PollSlot<'a>> {
        let mut polls = self.polls.lock().unwrap();
        if polls.len() >= super::PARKED_POLLS && !polls.contains_key(id) {
            return None;
        }
        let owner = Arc::new(());
        polls.insert(id.into(), owner.clone());
        Some(PollSlot {
            manager: self,
            id,
            owner,
        })
    }

    fn browsing(&self) -> bool {
        !self.store.is_empty() || self.add.searching()
    }

    pub(super) fn kick_discovery(self: &Arc<Self>) {
        let mut worker = self.discovery_task.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        if let Some(sender) = worker.as_ref() {
            if !matches!(
                sender.try_send(()),
                Err(flume::TrySendError::Disconnected(_))
            ) {
                return;
            }
        }
        if !self.browsing() && !self.members.has_live_phone() && self.add.next_deadline().is_none()
        {
            return;
        }
        // Start browsing before returning so LAN fallback finds cards immediately.
        self.discovery.lock().unwrap().browse(self.browsing());
        let (sender, receiver) = flume::bounded(1);
        let manager = Arc::downgrade(self);
        if thread::Builder::new()
            .name("peer-discovery".into())
            .stack_size(256 * 1024)
            .spawn(move || discovery_loop(manager, receiver))
            .is_ok()
        {
            *worker = Some(sender);
        }
    }

    pub(super) fn add_endpoints(self: &Arc<Self>, marker: &str, wait: Duration) -> Vec<SocketAddr> {
        let deadline = Instant::now() + wait;
        loop {
            let (endpoints, available) = {
                let discovery = self.discovery.lock().unwrap();
                let endpoints: Vec<_> = discovery
                    .nearby
                    .values()
                    .filter(|entry| entry.add.as_deref() == Some(marker))
                    .flat_map(|entry| entry.endpoints.iter().copied())
                    .collect();
                (endpoints, discovery.available())
            };
            if !endpoints.is_empty() || !available || Instant::now() >= deadline {
                return endpoints;
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    pub(super) fn refresh_add_discovery(&self) {
        self.refresh_network(false);
    }

    fn refresh_network(&self, wake: bool) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let addrs = (self.addresses)();
        let (changed, device, port) = {
            let mut local = self.local.lock().unwrap();
            let changed = local.addrs != addrs;
            local.addrs.clone_from(&addrs);
            (changed, local.device.clone(), local.port)
        };
        let add = self.add.marker();
        self.discovery
            .lock()
            .unwrap()
            .refresh(&device, port, &addrs, wake, add);
        if changed || wake {
            for entry in self.entries.lock().unwrap().values() {
                if let Some(worker) = &entry.worker {
                    worker.control.wake(true, false);
                }
            }
        }
        if changed {
            #[cfg(feature = "shelf")]
            if let Some((_, network)) = self.cloud_hooks.get() {
                network();
            }
            self.refresh_member_profile();
        }
    }

    fn refresh_member_profile(&self) {
        let (name, addrs, port) = {
            let local = self.local.lock().unwrap();
            (local.device.name.clone(), local.addrs.clone(), local.port)
        };
        if self
            .members
            .update_local(name, addrs, port)
            .unwrap_or(false)
        {
            for entry in self.entries.lock().unwrap().values() {
                if let Some(worker) = &entry.worker {
                    worker.control.wake(true, false);
                }
            }
            self.notify();
        }
    }

    fn wake_link(&self, id: &str, interrupt: bool) {
        if let Some(worker) = self
            .entries
            .lock()
            .unwrap()
            .get(id)
            .and_then(|entry| entry.worker.as_ref())
        {
            worker.control.wake(interrupt, false);
        }
    }

    fn ensure_workers(self: &Arc<Self>) {
        let mut entries = self.entries.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) || !self.links_enabled() {
            return;
        }
        for (id, entry) in entries.iter_mut() {
            if entry.worker.is_some() {
                continue;
            }
            let control = Arc::new(Control::default());
            let worker_control = control.clone();
            let manager = self.clone();
            let id = id.clone();
            match thread::Builder::new()
                .name("peer-link".into())
                .stack_size(256 * 1024)
                .spawn(move || manager.run_link(&id, &worker_control))
            {
                Ok(handle) => {
                    entry.state = PeerState::Connecting;
                    entry.worker = Some(Worker { control, handle });
                }
                Err(_) => entry.state = PeerState::Offline,
            }
        }
    }

    fn endpoints(&self, record: &Record) -> Vec<SocketAddr> {
        let (own, own_port) = {
            let local = self.local.lock().unwrap();
            (local.addrs.clone(), local.port)
        };
        let discovery = self.discovery.lock().unwrap();
        let fresh = discovery
            .nearby
            .get(&record.id)
            .map_or(&[][..], |peer| &peer.endpoints[..]);
        let mut order = address_order(fresh, &record.addresses, record.port);
        // The router may have given a remembered address to this computer or to another of our
        // devices since. Its answer says nothing about the device looked for.
        order.retain(|endpoint| {
            fresh.contains(endpoint)
                || !(endpoint.port() == own_port && own.iter().any(|ip| endpoint.ip() == *ip)
                    || discovery.nearby.values().any(|other| {
                        other.id != record.id
                            && other.endpoints.contains(endpoint)
                            && self.store.get(&other.id).is_some()
                    }))
        });
        order
    }

    fn send_final(&self, record: &Record, route: &str, preferred: Option<SocketAddr>) {
        let mut endpoints = self.endpoints(record);
        if let Some(address) = preferred {
            endpoints.retain(|endpoint| *endpoint != address);
            endpoints.insert(0, address);
        }
        if let Ok(client) = dial(&endpoints, &record.id, &Arc::new(Stop::default())) {
            let _ = client.mesh_request(
                &self.members,
                "POST",
                &format!("peer/{route}"),
                &[],
                PeerBody::Empty,
                Duration::from_millis(750),
            );
        }
    }

    /// Windows asks three times before it believes a refusal. That takes longer than a dial may, so
    /// a computer that still counts as connected is asked once more on the side.
    fn ask_again(self: &Arc<Self>, id: &str, address: SocketAddr) {
        let heard = |manager: &Self| {
            let entries = manager.entries.lock().unwrap();
            let entry = entries.get(id)?;
            entry.inbound.filter(|_| !entry.dial_ok && entry.inbound_recent())
        };
        let Some(before) = heard(self) else {
            return;
        };
        let (manager, id) = (Arc::downgrade(self), id.to_owned());
        let _ = thread::Builder::new()
            .name("peer-ask".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let asked = TcpStream::connect_timeout(&address, Duration::from_secs(4));
                if !asked.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused) {
                    return;
                }
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                let mut entries = manager.entries.lock().unwrap();
                let Some(entry) = entries.get_mut(&id) else {
                    return;
                };
                if entry.dial_ok || entry.inbound != Some(before) {
                    return;
                }
                entry.inbound = None;
                let changed = entry.state == PeerState::Connected;
                if changed {
                    entry.state = PeerState::Offline;
                }
                drop(entries);
                if changed {
                    manager.notify();
                }
            });
    }

    fn run_link(self: Arc<Self>, id: &str, control: &Arc<Control>) {
        let mut failures = 0;
        let mut last_dialed = None;
        while let Some(stop) = control.next_attempt() {
            let Some(record) = self.store.get(id) else {
                break;
            };
            self.publish_state(id, control, AttemptState::Connecting);
            let mut opened = None;
            let result = match dial(&self.endpoints(&record), id, &stop) {
                Ok(client) => {
                    opened = Some(Instant::now());
                    last_dialed = Some(client.address);
                    let conn = Arc::new(Connection {
                        manager: self.clone(),
                        client,
                        stop: stop.clone(),
                        id: id.into(),
                        self_ref: OnceLock::new(),
                    });
                    let _ = conn.self_ref.set(Arc::downgrade(&conn));
                    self.connected(control, &record, conn)
                }
                Err(error) => Err(LinkError::Peer(error)),
            };
            stop.stop();
            if !self.members.own().live() {
                // The other device refused us with proof that this computer was removed.
                let _ = self.membership_changed(Some(id));
                break;
            }
            let attempt = match result {
                Err(LinkError::Peer(PeerError::Stopped)) => continue,
                Err(LinkError::Peer(PeerError::NeedsPairing)) => AttemptState::NeedsPairing,
                Err(LinkError::Incompatible) => AttemptState::Incompatible,
                // Where the link worked before nobody listens any more: the program has ended, even
                // if it called here a moment ago and had no time to say goodbye.
                Err(LinkError::Peer(ref error)) if last_dialed.is_some() && nobody_listens(error) => {
                    AttemptState::Gone
                }
                _ => AttemptState::Offline,
            };
            self.publish_state(id, control, attempt);
            if let (true, AttemptState::Offline, Some(address)) = (cfg!(windows), attempt, last_dialed) {
                self.ask_again(id, address);
            }
            let refused = opened.is_some_and(|at| at.elapsed() < STEADY);
            if opened.is_some() && !refused {
                failures = 0;
            }
            let jitter = rand::thread_rng().gen_range(80..=120);
            let retry = if matches!(result, Err(LinkError::Peer(PeerError::AwaitingApproval))) {
                Duration::from_secs(60)
            } else {
                backoff(failures.min(if refused { 4 } else { u32::MAX }), jitter)
            };
            // Both computers retry. When each one's attempt cut the other's wait short, a link that
            // fails right after connecting would spin until the sign-in limit locked both out.
            let woken = if refused && matches!(attempt, AttemptState::Offline) {
                control.hold_off(retry)
            } else {
                control.wait(retry)
            };
            failures = if woken {
                0
            } else {
                failures.saturating_add(1)
            };
        }
        if let Some(record) = self.store.get(id) {
            if last_dialed.is_some() {
                self.send_final(&record, "bye", last_dialed);
            }
        }
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.get_mut(id) {
            if entry
                .worker
                .as_ref()
                .is_some_and(|worker| Arc::ptr_eq(&worker.control, control))
            {
                entry.worker = None;
            }
        }
        drop(entries);
        self.ensure_workers();
    }

    fn connected(
        self: &Arc<Self>,
        control: &Arc<Control>,
        record: &Record,
        conn: Arc<Connection>,
    ) -> Result<(), LinkError> {
        self.exchange_members(&conn.client)?;
        if self.members.set_aside(&record.id) {
            return Err(account_conflict().into());
        }
        loop {
            let current = self.store.get(&record.id).ok_or(PeerError::Stopped)?;
            let hello = serde_json::to_vec(&self.hello(&current))
                .map_err(io::Error::other)
                .map_err(PeerError::Offline)?;
            let response =
                conn.request("POST", "peer/hello", PeerBody::Json(&hello), CONTROL_IDLE)?;
            if matches!(response.status, 404 | 409) {
                return Err(LinkError::Incompatible);
            }
            if response.status != 200
                || response
                    .content_length
                    .is_some_and(|len| len > MAX_CONTROL_BODY)
            {
                return Err(PeerError::Offline(io::Error::other("peer hello refused")).into());
            }
            let remote: Hello = serde_json::from_reader(response.body.take(MAX_CONTROL_BODY + 1))
                .map_err(io::Error::other)
                .map_err(PeerError::Offline)?;
            if remote.v != PROTOCOL {
                return Err(LinkError::Incompatible);
            }
            if remote.port == 0 {
                return Err(PeerError::Offline(io::Error::other("invalid peer port")).into());
            }
            if remote
                .members
                .as_deref()
                .is_some_and(|digest| digest != self.members.digest())
                || remote
                    .accounts
                    .as_ref()
                    .is_some_and(|digest| *digest != self.members.accounts_digest())
                || remote.hub != self.members.hub_name()
            {
                self.exchange_members(&conn.client)?;
            }
            let ip = match conn.client.address {
                SocketAddr::V4(address) => Some(*address.ip()),
                _ => None,
            };
            self.contact(&current, Some(&remote), ip, false);
            if let Some(entry) = self.entries.lock().unwrap().get_mut(&record.id) {
                entry.connection = Arc::downgrade(&conn);
            }
            self.publish_state(&record.id, control, AttemptState::Connected);
            #[cfg(feature = "shelf")]
            if remote.collections {
                self.collection_links_epoch.fetch_add(1, Ordering::Relaxed);
            }
            let _qs_guard = self.quick_send.get().map(|qs| {
                let peer_conn: Arc<dyn PeerConn> = conn.clone();
                qs.on_connected(peer_conn.clone());
                QuickSendDisconnect {
                    qs: Arc::clone(qs),
                    id: record.id.clone(),
                    conn: peer_conn,
                }
            });
            let local = self.hello(&current);
            if (local.accepts && remote.sends)
                || (local.sends && remote.accepts)
                || (local.collections && remote.collections)
            {
                self.feed.run(conn.clone())?;
            }
            if conn.wait_stopped(HEARTBEAT) {
                return Err(PeerError::Stopped.into());
            }
        }
    }

    fn exchange_members(self: &Arc<Self>, client: &Client) -> Result<(), PeerError> {
        let body = zeroize::Zeroizing::new(
            serde_json::to_vec(&MemberList::for_device(
                &self.members,
                &client.id,
                self.members.list(),
            ))
            .map_err(io::Error::other)
            .map_err(PeerError::Offline)?,
        );
        let response = client.mesh_request(
            &self.members,
            "POST",
            "mesh/members",
            &[],
            PeerBody::Json(&body),
            CONTROL_IDLE,
        )?;
        if response.status != 200 {
            return Err(PeerError::Offline(io::Error::other(
                "device list exchange refused",
            )));
        }
        let list: MemberList = read_json(response)?;
        let changed = self
            .members
            .merge(&client.id, &list.members)
            .map_err(mesh_io)?;
        let accounts_changed = self
            .members
            .merge_accounts(list.accounts)
            .map_err(mesh_io)?;
        let key_changed = self
            .members
            .accept_hub(&client.id, list.hub)
            .map_err(mesh_io)?;
        if !changed.is_empty() || accounts_changed || key_changed {
            self.membership_changed(Some(&client.id)).map_err(mesh_io)?;
        }
        Ok(())
    }

    fn publish_state(&self, id: &str, control: &Arc<Control>, attempt: AttemptState) {
        let enabled = self.links_enabled() && !self.stopping.load(Ordering::Acquire);
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(id) else {
            return;
        };
        if !entry
            .worker
            .as_ref()
            .is_some_and(|worker| Arc::ptr_eq(&worker.control, control))
        {
            return;
        }
        if matches!(attempt, AttemptState::Gone) {
            entry.inbound = None;
        }
        let recent = entry.inbound_recent();
        let attempt =
            if entry.bye && matches!(attempt, AttemptState::Connecting | AttemptState::Connected) {
                AttemptState::Offline
            } else {
                attempt
            };
        let state = next_state(enabled, attempt, recent);
        entry.dial_ok = matches!(attempt, AttemptState::Connected);
        let changed = entry.state != state;
        entry.state = state;
        drop(entries);
        if changed {
            self.notify();
        }
    }
}

fn discovery_loop(manager: Weak<PeerManager>, commands: flume::Receiver<()>) {
    let mut last_tick = Instant::now();
    let mut last_wall = SystemTime::now();
    loop {
        let Some(manager) = manager.upgrade() else {
            break;
        };
        if manager.stopping.load(Ordering::Acquire) {
            break;
        }
        manager.add.tick(&manager);
        let browsing = manager.browsing();
        let now = Instant::now();
        let watch_network = browsing || manager.members.has_live_phone();
        if watch_network && now.saturating_duration_since(last_tick) >= NETWORK_TICK {
            let wall = SystemTime::now();
            let wake = wall.duration_since(last_wall).map_or(true, |elapsed| {
                elapsed > now.saturating_duration_since(last_tick) + Duration::from_secs(2)
                    || elapsed > NETWORK_TICK * 2
            });
            last_tick = now;
            last_wall = wall;
            manager.refresh_network(wake);
        }
        let add_deadline = manager.add.next_deadline();
        let events = {
            let mut discovery = manager.discovery.lock().unwrap();
            discovery.browse(browsing);
            discovery.events.clone()
        };
        if !watch_network && add_deadline.is_none() {
            let mut worker = manager.discovery_task.lock().unwrap();
            if commands.try_recv().is_err() {
                *worker = None;
                break;
            }
            continue;
        }
        let mut deadline = if watch_network {
            last_tick + NETWORK_TICK
        } else {
            now + HEARTBEAT
        };
        if let Some(time) = add_deadline {
            deadline = deadline.min(time);
        }
        let mut selector = flume::Selector::new().recv(&commands, |_| None);
        if let Some(events) = &events {
            selector = selector.recv(events, |event| event.ok());
        }
        let selected = selector.wait_deadline(deadline).ok().flatten();
        if let Some(event) = selected {
            let local_id = manager.device().id;
            let changed = manager.discovery.lock().unwrap().event(event, &local_id);
            if let Some((id, interrupt)) = changed {
                manager.wake_link(&id, interrupt);
                manager.notify();
            }
        } else if events
            .as_ref()
            .is_some_and(flume::Receiver::is_disconnected)
        {
            manager.discovery.lock().unwrap().close();
        }
    }
}

struct QuickSendDisconnect {
    qs: Arc<super::quick_send::PeerQuickSend>,
    id: String,
    conn: Arc<dyn PeerConn>,
}

impl Drop for QuickSendDisconnect {
    fn drop(&mut self) {
        self.qs.on_disconnected(&self.id, &self.conn);
    }
}

struct Connection {
    manager: Arc<PeerManager>,
    client: Client,
    stop: Arc<Stop>,
    id: String,
    self_ref: OnceLock<Weak<Self>>,
}

impl Connection {
    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: PeerBody<'_>,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        self.manager.store.get(&self.id).ok_or(PeerError::Stopped)?;
        if self.manager.members.set_aside(&self.id) {
            return Err(account_conflict());
        }
        self.client
            .mesh_request(&self.manager.members, method, path, headers, body, idle)
    }
}

fn account_conflict() -> PeerError {
    PeerError::Offline(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Uses another Google account",
    ))
}

fn mesh_io(error: anyhow::Error) -> PeerError {
    PeerError::Offline(io::Error::other(error))
}

impl PeerConn for Connection {
    fn peer(&self) -> Peer {
        self.manager.feed_peer(&self.id).unwrap_or_else(|| Peer {
            id: self.id.clone(),
            name: String::new(),
            os: PeerOs::Other,
            allow_send: false,
            allow_receive: false,
            sync_collections: false,
        })
    }

    fn remote(&self) -> RemoteStatus {
        self.manager
            .entries
            .lock()
            .unwrap()
            .get(&self.id)
            .map(|entry| entry.remote.clone())
            .unwrap_or_default()
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: PeerBody<'_>,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        self.send(method, path, &[], body, idle)
    }

    fn request_range(
        &self,
        path: &str,
        offset: u64,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        let value = format!("bytes={offset}-");
        let header = [("Range", value.as_str())];
        self.send(
            "GET",
            path,
            if offset == 0 { &[] } else { &header },
            PeerBody::Empty,
            idle,
        )
    }

    fn outbox_ready(&self) {
        if let (Some(conn), Some(qs)) = (
            self.self_ref.get().and_then(Weak::upgrade),
            self.manager.quick_send.get(),
        ) {
            qs.wake_pull(conn);
        }
    }

    fn stopped(&self) -> bool {
        self.stop.stopped()
    }

    fn wait_stopped(&self, duration: Duration) -> bool {
        self.stop.wait(duration)
    }
}

fn address_order(fresh: &[SocketAddr], stored: &[Ipv4Addr], port: u16) -> Vec<SocketAddr> {
    let mut order = Vec::new();
    for endpoint in fresh
        .iter()
        .copied()
        .chain(stored.iter().map(|ip| SocketAddrV4::new(*ip, port).into()))
    {
        if !order.contains(&endpoint) {
            order.push(endpoint);
        }
    }
    order
}

fn dial(addresses: &[SocketAddr], id: &str, stop: &Arc<Stop>) -> Result<Client, PeerError> {
    let Some((first, rest)) = addresses.split_first() else {
        return Err(PeerError::Offline(io::ErrorKind::AddrNotAvailable.into()));
    };
    let mut error = match Client::connect(*first, Some(id), stop.clone()) {
        Ok(client) => return Ok(client),
        Err(error) => error,
    };
    if stop.stopped() {
        return Err(PeerError::Stopped);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut candidates = Vec::with_capacity(rest.len());
    for &address in rest {
        let sender = sender.clone();
        let candidate = stop.child();
        candidates.push(candidate.clone());
        let index = candidates.len() - 1;
        let id = id.to_owned();
        if thread::Builder::new()
            .name("peer-dial".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _ = sender.send((index, Client::connect(address, Some(&id), candidate)));
            })
            .is_err()
        {
            error = PeerError::Offline(io::Error::other("could not start peer dial"));
        }
    }
    drop(sender);
    for (winner, result) in receiver {
        match result {
            Ok(client) => {
                for (index, candidate) in candidates.into_iter().enumerate() {
                    if index != winner {
                        candidate.stop();
                    }
                }
                return Ok(client);
            }
            Err(PeerError::NeedsPairing) => (),
            Err(_) if nobody_listens(&error) => (),
            Err(other) => error = other,
        }
    }
    Err(error)
}

fn nobody_listens(error: &PeerError) -> bool {
    matches!(error, PeerError::Offline(error) if error.kind() == io::ErrorKind::ConnectionRefused)
}

enum LinkError {
    Peer(PeerError),
    Incompatible,
}

impl From<PeerError> for LinkError {
    fn from(error: PeerError) -> Self {
        Self::Peer(error)
    }
}

#[derive(Clone, Copy)]
enum AttemptState {
    Connecting,
    Connected,
    Offline,
    Gone,
    NeedsPairing,
    Incompatible,
}

fn next_state(enabled: bool, attempt: AttemptState, inbound_recent: bool) -> PeerState {
    if !enabled {
        return PeerState::Paused;
    }
    match attempt {
        AttemptState::NeedsPairing => PeerState::NeedsPairing,
        AttemptState::Incompatible => PeerState::Incompatible,
        AttemptState::Connected => PeerState::Connected,
        _ if inbound_recent => PeerState::Connected,
        AttemptState::Connecting => PeerState::Connecting,
        AttemptState::Offline | AttemptState::Gone => PeerState::Offline,
    }
}

fn backoff(failures: u32, jitter_percent: u64) -> Duration {
    Duration::from_millis(((500u64 << failures.min(7)) * jitter_percent / 100).min(60_000))
}

pub(crate) struct NoopFeed;

impl PeerFeed for NoopFeed {
    fn run(&self, _: Arc<dyn PeerConn>) -> Result<(), PeerError> {
        Ok(())
    }
    fn handle(&self, _: &Peer, _: &str, _: &mut crate::lan_http::Request<'_>) -> bool {
        false
    }
    fn cursor_for(&self, _: &str) -> Option<String> {
        None
    }
    fn forget(&self, _: &str) {}
    fn settings_changed(&self) {}
}

#[cfg(test)]
mod tests;
