//! Short-lived device enrollment over the hub or the local network (docs/ADD_DEVICE.md).
mod transport;
mod wire;

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, HashSet},
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed},
        Arc, Mutex, OnceLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};

use cloudwind_core::base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use mio::Waker;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;
use zeroize::Zeroizing;

use super::{
    client::{Client, Stop},
    members::{Accounts, GroupKey, Member, Members},
    pairing::{join_input, Failure},
    PeerManager,
};
use transport::{Meeting, Reply, Transport, STEP};
use wire::{Clear, Frame, Keys};

const CARD_TTL: Duration = Duration::from_secs(600);
const REPLY_TTL: Duration = Duration::from_secs(15);
const LEASE_TTL: Duration = Duration::from_secs(15);
const LAN_PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const ATTEMPTS: u8 = 5;
/// Wrong codes in all, over the replaced cards too, before typed codes are refused until
/// "Add a device" is opened again. The QR code keeps working.
const ATTEMPTS_WHILE_OPEN: u32 = 15;
const MAX_EXCHANGES: usize = 4;

#[derive(Default)]
pub(crate) struct AddDevices {
    url: OnceLock<Url>,
    host: Mutex<Option<Card>>,
    open: AtomicBool,
    epoch: AtomicU64,
    joined_seq: AtomicU64,
    wrong_codes: AtomicU32,
    searching: AtomicUsize,
    threads: AtomicUsize,
    waker: Mutex<Option<(u64, Arc<Waker>)>>,
    joining: Mutex<Option<Joiner>>,
}

#[derive(Serialize)]
pub(super) struct CardView {
    code: Zeroizing<String>,
    qr: Zeroizing<String>,
    expires_in: u64,
    joined: Option<String>,
    joined_seq: u64,
    replacing: bool,
}

struct Card {
    code: Zeroizing<String>,
    offer: Zeroizing<String>,
    secret: Zeroizing<String>,
    address: String,
    deadline: Instant,
    lease_until: Instant,
    wrong: u8,
    trying: BTreeMap<String, Exchange>,
    receipt: Option<Receipt>,
    joined_seq: u64,
}

struct Exchange {
    opened: Instant,
    hello: String,
    answer: String,
    keys: Keys,
    confirmed: bool,
    rejected: Option<Zeroizing<String>>,
}

enum Receipt {
    Computer {
        from: String,
        request: String,
        reply: Frame,
        name: String,
    },
    Phone {
        request: String,
        reply: Value,
        name: String,
    },
}

impl Receipt {
    fn name(&self) -> &str {
        match self {
            Self::Computer { name, .. } | Self::Phone { name, .. } => name,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Scan {
    pub(crate) pair_token: Zeroizing<String>,
    pub(crate) device_name: Option<String>,
    pub(crate) key: String,
    pub(crate) kind: Option<String>,
    pub(crate) os: String,
    pub(crate) push: Option<Value>,
    #[serde(default)]
    pub(crate) members: Vec<Member>,
    #[serde(default)]
    pub(crate) accounts: Accounts,
}

impl Scan {
    fn matches(&self, card: &Card) -> bool {
        bool::from(self.pair_token.as_bytes().ct_eq(card.offer.as_bytes()))
    }

    fn digest(&self) -> String {
        let mut digest = Sha256::new();
        let mut field = |bytes: &[u8]| {
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
        };
        field(self.device_name.as_deref().unwrap_or("").as_bytes());
        field(self.key.as_bytes());
        field(self.kind.as_deref().unwrap_or("").as_bytes());
        field(self.os.as_bytes());
        field(&serde_json::to_vec(&self.push).unwrap());
        field(&serde_json::to_vec(&self.members).unwrap());
        field(&serde_json::to_vec(&self.accounts).unwrap());
        format!("{:x}", digest.finalize())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
enum ScanFrame {
    Pair { body: Value },
    Paired { status: u16, body: Value },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
enum Secure {
    Who {
        mac: Zeroizing<String>,
        member: Member,
        members: Vec<Member>,
        accounts: Accounts,
    },
    Join {
        sig: String,
        member: Member,
        members: Vec<Member>,
        accounts: Accounts,
        hub: Option<GroupKey>,
    },
    Joined {
        members: Vec<Member>,
        accounts: Accounts,
        hub: Option<GroupKey>,
    },
    Refused {
        error: String,
    },
}

#[derive(Serialize)]
struct Name {
    name: String,
    os: String,
}

#[derive(Serialize)]
pub(super) struct Preview {
    session: String,
    name: String,
    also_joining: Vec<Name>,
    confirm: bool,
}

struct Joiner {
    deadline: Instant,
    address: String,
    remote: String,
    peer: Member,
    keys: Keys,
    transport: Transport,
    request: Option<Frame>,
    off_network: bool,
    secret: Zeroizing<String>,
}

fn closed() -> Failure {
    Failure::new(410, "offer_closed")
}
fn unreachable() -> Failure {
    Failure::new(503, "unreachable")
}
fn unavailable() -> Failure {
    Failure::new(500, "member_store_unavailable")
}
fn conflict() -> Failure {
    Failure::new(409, "account_conflict")
}
fn invalid() -> Failure {
    Failure::new(400, "bad_request")
}

impl Card {
    fn new(lease_until: Instant) -> Self {
        let code = wire::new_code();
        let secret = wire::room(&code[..4]);
        let mut token = Zeroizing::new([0u8; 24]);
        cloudwind_core::fill_random(&mut *token);
        Self {
            code,
            offer: Zeroizing::new(URL_SAFE_NO_PAD.encode(&*token)),
            secret,
            address: wire::address(),
            deadline: Instant::now() + CARD_TTL,
            lease_until,
            wrong: 0,
            trying: BTreeMap::new(),
            receipt: None,
            joined_seq: 0,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        self.deadline <= now || self.wrong >= ATTEMPTS
    }

    fn lease_expired(&self, now: Instant) -> bool {
        self.lease_until <= now
    }

    fn view(&self, manager: &PeerManager) -> CardView {
        let own = manager.members.own();
        let fingerprint = Sha256::digest(STANDARD.decode(&own.key).unwrap_or_default());
        let source = crate::runtime::PairingSource {
            lan_port: manager.port(),
            fingerprint: fingerprint.into(),
        };
        let addresses = own
            .addrs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let qr = source.encode_add(
            self.offer.as_str(),
            &own.name.v,
            &addresses,
            &self.code[..4],
        );
        CardView {
            code: Zeroizing::new(format!("{}-{}", &self.code[..4], &self.code[4..])),
            qr: Zeroizing::new(qr),
            expires_in: self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs(),
            joined: self
                .receipt
                .as_ref()
                .map(|receipt| receipt.name().to_owned()),
            joined_seq: self.joined_seq,
            replacing: self.receipt.is_some(),
        }
    }

    fn reply(
        &mut self,
        manager: &Arc<PeerManager>,
        joined_seq: &AtomicU64,
        frame: Frame,
    ) -> Option<Frame> {
        let now = Instant::now();
        if self.expired(now)
            || self.lease_expired(now)
            || frame.from == self.address
            || frame.to.as_ref().is_some_and(|to| to != &self.address)
        {
            return None;
        }

        if let Some(clear) = frame.read::<Clear>(0, None) {
            return self.reply_clear(manager, clear, &frame.from, frame.to.is_some());
        }
        if frame.to.is_none() {
            let scan = wire::scan_key(self.offer.as_str());
            let ScanFrame::Pair { body } = frame.read(2, Some(&scan))? else {
                return None;
            };
            let request: Scan = serde_json::from_value(body).ok()?;
            let (status, body) = match self.phone(manager, joined_seq, request) {
                Ok(value) => (200, value),
                Err(error) => (error.status, json!({ "error": error.error })),
            };
            return Frame::sealed(
                &self.address,
                Some(&frame.from),
                2,
                &scan,
                &ScanFrame::Paired { status, body },
            );
        }
        if let Some(Receipt::Computer {
            from,
            request,
            reply,
            ..
        }) = &self.receipt
        {
            if *from == frame.from && *request == super::store::hash(frame.b.as_bytes()) {
                return Some(Frame {
                    from: reply.from.clone(),
                    to: reply.to.clone(),
                    b: reply.b.clone(),
                });
            }
            return None;
        }
        if self.receipt.is_some() {
            return None;
        }
        let exchange = self
            .trying
            .get(&frame.from)
            .filter(|exchange| exchange.confirmed)?;
        let Secure::Join {
            sig,
            member,
            members,
            accounts,
            hub,
        } = frame.read::<Secure>(1, Some(&exchange.keys.seal))?
        else {
            return None;
        };
        let name = member.name.v.clone();
        let answer = grant_computer(
            manager,
            &member,
            members,
            accounts,
            hub,
            &sig,
            &exchange.keys.session,
        );
        let output = match answer {
            Ok(()) => Secure::Joined {
                members: manager.members.list(),
                accounts: manager.members.accounts(),
                hub: manager.members.hub_for(&member.id),
            },
            Err(error) => Secure::Refused { error: error.error },
        };
        let answer = Frame::sealed(
            &self.address,
            Some(&frame.from),
            1,
            &exchange.keys.seal,
            &output,
        )?;
        if matches!(output, Secure::Joined { .. }) {
            self.deadline = self.deadline.min(Instant::now() + REPLY_TTL);
            self.joined_seq = joined_seq.fetch_add(1, Relaxed) + 1;
            self.receipt = Some(Receipt::Computer {
                from: frame.from,
                request: super::store::hash(frame.b.as_bytes()),
                name,
                reply: Frame {
                    from: answer.from.clone(),
                    to: answer.to.clone(),
                    b: answer.b.clone(),
                },
            });
        }
        Some(answer)
    }

    fn reply_clear(
        &mut self,
        manager: &Arc<PeerManager>,
        msg: Clear,
        from: &str,
        directed: bool,
    ) -> Option<Frame> {
        match msg {
            Clear::Find if self.receipt.is_none() => {
                Frame::clear(&self.address, Some(from), &Clear::Ready)
            }
            Clear::Hi { .. }
                if directed && manager.add.wrong_codes.load(Relaxed) >= ATTEMPTS_WHILE_OPEN =>
            {
                Frame::clear(&self.address, Some(from), &Clear::Closed)
            }
            Clear::Hi { msg } if directed && self.receipt.is_none() => {
                self.trying
                    .retain(|_, exchange| exchange.opened.elapsed() < CARD_TTL);
                let answer = if let Some(exchange) = self.trying.get(from) {
                    if exchange.hello != msg {
                        return None;
                    }
                    exchange.answer.clone()
                } else {
                    if self.trying.len() >= MAX_EXCHANGES {
                        let cancel = self
                            .trying
                            .iter()
                            .filter(|(_, exchange)| !exchange.confirmed)
                            .min_by_key(|(_, exchange)| exchange.opened)
                            .map(|(address, _)| address.clone())?;
                        self.trying.remove(&cancel);
                    }
                    let hello = STANDARD.decode(&msg).ok()?;
                    let (state, response) = Keys::start(false, &self.code, from, &self.address);
                    let keys = Keys::finish(state, from, &self.address, &hello, &response, false)?;
                    let answer = STANDARD.encode(response);
                    self.trying.insert(
                        from.into(),
                        Exchange {
                            opened: Instant::now(),
                            hello: msg,
                            answer: answer.clone(),
                            keys,
                            confirmed: false,
                            rejected: None,
                        },
                    );
                    answer
                };
                Frame::clear(&self.address, Some(from), &Clear::Hi { msg: answer })
            }
            Clear::Ok { mac } if directed && self.receipt.is_none() => {
                let exchange = self.trying.get_mut(from)?;
                if let Some(previous) = &exchange.rejected {
                    return bool::from(previous.as_bytes().ct_eq(mac.as_bytes()))
                        .then(|| Frame::clear(&self.address, Some(from), &Clear::No))
                        .flatten();
                }
                if exchange.keys.accepts(&mac, true) {
                    exchange.confirmed = true;
                    let who = Secure::Who {
                        mac: exchange.keys.confirmation(false),
                        member: manager.members.own(),
                        members: manager.members.list(),
                        accounts: manager.members.accounts(),
                    };
                    Frame::sealed(&self.address, Some(from), 1, &exchange.keys.seal, &who)
                } else {
                    self.wrong += 1;
                    manager.add.wrong_codes.fetch_add(1, Relaxed);
                    exchange.rejected = Some(mac);
                    Frame::clear(&self.address, Some(from), &Clear::No)
                }
            }
            _ => None,
        }
    }

    fn phone(
        &mut self,
        manager: &Arc<PeerManager>,
        joined_seq: &AtomicU64,
        request: Scan,
    ) -> Result<Value, Failure> {
        let now = Instant::now();
        if self.expired(now) || self.lease_expired(now) || !request.matches(self) {
            return Err(closed());
        }
        let digest = request.digest();
        if let Some(Receipt::Phone { request, reply, .. }) = &self.receipt {
            if *request == digest {
                return Ok(reply.clone());
            }
        }
        if self.receipt.is_some() {
            return Err(closed());
        }
        if request.kind.as_deref() != Some("phone") || request.members.len() > super::members::LIMIT
        {
            return Err(invalid());
        }
        let name = request
            .device_name
            .as_deref()
            .and_then(crate::paired_devices::clean_device_name)
            .unwrap_or_else(|| "Phone".to_owned());
        let push = request.push.as_ref().and_then(|value| {
            crate::lan::push_registration_from_json(value, crate::paired_devices::now_secs())
        });
        let mut reply = manager.mesh_phone_join(
            request.key,
            request.os,
            name.clone(),
            push,
            &request.members,
            None,
            request.accounts,
        )?;
        let own = manager.members.own();
        reply["device_id"] = reply["member"]["id"].clone();
        reply["pc_name"] = own.name.v.into();
        reply["addrs"] = json!(own.addrs);
        if manager.has_outbox() {
            reply["push_wake"] = 1.into();
            reply["push_registered"] = (!reply["member"]["push"].is_null()).into();
        }
        self.deadline = self.deadline.min(Instant::now() + REPLY_TTL);
        self.joined_seq = joined_seq.fetch_add(1, Relaxed) + 1;
        self.receipt = Some(Receipt::Phone {
            request: digest,
            reply: reply.clone(),
            name,
        });
        Ok(reply)
    }
}

fn account_check(
    members: &Members,
    remote: &Member,
    records: &[Member],
    accounts: &Accounts,
) -> Result<(), Failure> {
    if records.len() > super::members::LIMIT
        || remote.kind != super::members::Kind::Computer
        || !remote.valid()
    {
        return Err(invalid());
    }
    if remote.id == members.key.id {
        return Err(Failure::new(400, "self"));
    }
    if members.pairing_conflicts(accounts, records, &remote.id) {
        return Err(conflict());
    }
    Ok(())
}

fn grant_computer(
    manager: &Arc<PeerManager>,
    remote: &Member,
    records: Vec<Member>,
    accounts: Accounts,
    hub: Option<GroupKey>,
    sig: &str,
    session: &str,
) -> Result<(), Failure> {
    account_check(&manager.members, remote, &records, &accounts)?;
    if !remote.verify(
        join_input(&manager.members.key.id, &remote.id, session).as_bytes(),
        sig,
    ) {
        return Err(Failure::new(403, "bad_signature"));
    }
    import_computer(manager, remote, records, accounts, hub)
}

fn import_computer(
    manager: &Arc<PeerManager>,
    remote: &Member,
    records: Vec<Member>,
    accounts: Accounts,
    hub: Option<GroupKey>,
) -> Result<(), Failure> {
    manager
        .members
        .join_computer(remote, &records, Ipv4Addr::UNSPECIFIED, remote.port)
        .map_err(|_| unavailable())?;
    manager
        .members
        .merge_accounts(accounts)
        .map_err(|_| unavailable())?;
    manager
        .members
        .accept_hub(&remote.id, hub)
        .map_err(|_| unavailable())?;
    manager.membership_changed(None).map_err(|_| unavailable())
}

struct SearchGuard<'a> {
    manager: &'a Arc<PeerManager>,
}

impl<'a> SearchGuard<'a> {
    fn start(manager: &'a Arc<PeerManager>) -> Self {
        manager.add.searching.fetch_add(1, Relaxed);
        manager.kick_discovery();
        Self { manager }
    }
}

impl Drop for SearchGuard<'_> {
    fn drop(&mut self) {
        self.manager.add.searching.fetch_sub(1, Relaxed);
        self.manager.kick_discovery();
    }
}

impl AddDevices {
    pub fn set_url(&self, url: Option<Url>) {
        if let Some(url) = url {
            let _ = self.url.set(url);
        }
    }

    pub fn marker(&self) -> Option<String> {
        let now = Instant::now();
        self.host
            .lock()
            .unwrap()
            .as_ref()
            .filter(|card| !card.expired(now) && !card.lease_expired(now) && card.receipt.is_none())
            .map(|card| wire::marker(&card.secret))
    }

    #[cfg(test)]
    pub fn active(&self) -> bool {
        self.open.load(Relaxed)
    }

    pub fn searching(&self) -> bool {
        self.searching.load(Relaxed) > 0
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.host
            .lock()
            .unwrap()
            .as_ref()
            .map(|card| card.deadline.min(card.lease_until))
    }

    fn wake_host(&self) {
        if let Some((_, waker)) = self.waker.lock().unwrap().as_ref() {
            let _ = waker.wake();
        }
    }

    pub(super) fn open(
        &self,
        manager: &Arc<PeerManager>,
        fresh: bool,
    ) -> Result<CardView, Failure> {
        let now = Instant::now();
        let lease_until = now + LEASE_TTL;
        let mut host = self.host.lock().unwrap();
        let mut rotated = false;
        let reopened = host.as_ref().is_none_or(|card| card.lease_expired(now));
        if fresh || reopened {
            self.wrong_codes.store(0, Relaxed);
        }
        let spawn = if let Some(card) = host.as_mut() {
            if fresh || card.expired(now) || reopened {
                *card = Card::new(lease_until);
                rotated = true;
            } else {
                card.lease_until = lease_until;
            }
            false
        } else {
            *host = Some(Card::new(lease_until));
            true
        };
        let view = host.as_ref().unwrap().view(manager);
        self.open.store(true, Relaxed);
        if spawn {
            let epoch = self.epoch.fetch_add(1, Relaxed) + 1;
            if let Some(url) = self.url.get().cloned() {
                let weak = Arc::downgrade(manager);
                self.threads.fetch_add(1, Relaxed);
                if thread::Builder::new()
                    .name("add-device".into())
                    .stack_size(256 * 1024)
                    .spawn(move || host_loop(weak, url, epoch))
                    .is_err()
                {
                    *host = None;
                    self.open.store(false, Relaxed);
                    self.threads.fetch_sub(1, Relaxed);
                    return Err(unavailable());
                }
            }
        }
        drop(host);
        if rotated {
            self.wake_host();
        }
        manager.refresh_add_discovery();
        manager.kick_discovery();
        Ok(view)
    }

    pub(super) fn status(&self, manager: &Arc<PeerManager>) -> Option<CardView> {
        let now = Instant::now();
        let mut changed = false;
        let view = {
            let mut host = self.host.lock().unwrap();
            let card = host.as_mut()?;
            card.lease_until = now + LEASE_TTL;
            if card.expired(now) {
                *card = Card::new(now + LEASE_TTL);
                changed = true;
            }
            Some(card.view(manager))
        };
        if changed {
            self.wake_host();
            manager.refresh_add_discovery();
            manager.kick_discovery();
        }
        view
    }

    pub(super) fn tick(&self, manager: &Arc<PeerManager>) {
        let now = Instant::now();
        let mut closed_now = false;
        let mut rotated = false;
        {
            let mut host = self.host.lock().unwrap();
            if let Some(card) = host.as_ref() {
                if card.lease_expired(now) {
                    host.take();
                    self.open.store(false, Relaxed);
                    self.epoch.fetch_add(1, Relaxed);
                    closed_now = true;
                } else if card.expired(now) {
                    let lease = card.lease_until;
                    *host = Some(Card::new(lease));
                    rotated = true;
                }
            }
        }
        if closed_now || rotated {
            self.wake_host();
            manager.refresh_add_discovery();
            manager.kick_discovery();
        }
    }

    pub fn close(&self, manager: &PeerManager) {
        let mut host = self.host.lock().unwrap();
        let had = host.take().is_some();
        self.open.store(false, Relaxed);
        self.epoch.fetch_add(1, Relaxed);
        drop(host);
        self.wake_host();
        if had {
            manager.refresh_add_discovery();
        }
    }

    pub(crate) fn handle_lan(
        &self,
        manager: &Arc<PeerManager>,
        request: &mut crate::lan_http::Request<'_>,
    ) {
        if request.method != "POST" {
            request.respond_empty(405, &[]);
            return;
        }
        let reply = super::routes::bounded_json::<Frame>(request, 262_144)
            .and_then(|frame| self.exchange(manager, frame).ok_or_else(closed));
        self.tick(manager);
        match reply {
            Ok(frame) => {
                request.respond_json(200, &Zeroizing::new(serde_json::to_string(&frame).unwrap()))
            }
            Err(error) => {
                request.respond_json(error.status, &serde_json::to_string(&error).unwrap())
            }
        }
    }

    pub fn scan(&self, manager: &Arc<PeerManager>, request: Scan) -> Result<Value, Failure> {
        let result = self
            .host
            .lock()
            .unwrap()
            .as_mut()
            .ok_or_else(closed)?
            .phone(manager, &self.joined_seq, request);
        self.tick(manager);
        if result.is_ok() {
            manager.refresh_add_discovery();
            manager.kick_discovery();
        }
        result
    }

    fn exchange(&self, manager: &Arc<PeerManager>, request: Frame) -> Option<Frame> {
        let mut host = self.host.lock().unwrap();
        let card = host.as_mut()?;
        let had_receipt = card.receipt.is_some();
        let old_address = card.address.clone();
        let reply = card.reply(manager, &self.joined_seq, request);
        let joined_now = !had_receipt && card.receipt.is_some();
        let rotated = card.address != old_address;
        drop(host);
        if rotated {
            self.wake_host();
        }
        if joined_now || rotated {
            manager.refresh_add_discovery();
            manager.kick_discovery();
        }
        reply
    }

    pub(super) fn enter(
        &self,
        manager: &Arc<PeerManager>,
        raw_code: &str,
        address: Option<SocketAddr>,
    ) -> Result<Preview, Failure> {
        let code = wire::code(raw_code).ok_or_else(|| Failure::new(400, "wrong_code"))?;
        let mut slot = self
            .joining
            .try_lock()
            .map_err(|_| Failure::new(409, "pairing_busy"))?;
        *slot = None;
        let own = wire::address();
        let secret = wire::room(&code[..4]);
        let marker = wire::marker(&secret);
        let mut wrong = false;
        let mut closed_seen = false;
        let mut tried = HashSet::new();
        if address.is_none() {
            if let Some(mut transport) = self
                .url
                .get()
                .and_then(|url| Meeting::open(url, &secret, &own, || false, None))
                .map(|meeting| Transport::Hub(Box::new(meeting)))
            {
                match begin_join(manager, &mut transport, &own, &code, &mut tried) {
                    Ok(Some(reply)) => {
                        return Ok(remember_join(
                            manager, &mut slot, own, secret, transport, reply, true,
                        ))
                    }
                    Ok(None) => {}
                    Err(error) if error.error == "wrong_code" => wrong = true,
                    Err(error) if error.error == "offer_closed" => closed_seen = true,
                    Err(error) => return Err(error),
                }
            }
        }
        let endpoints = if let Some(address) = address {
            vec![address]
        } else {
            let _search = SearchGuard::start(manager);
            let wait = if wrong {
                Duration::from_millis(400)
            } else {
                STEP
            };
            manager.add_endpoints(&marker, wait)
        };
        let own = wire::address();
        for endpoint in endpoints.into_iter().take(MAX_EXCHANGES) {
            if let Some(mut transport) = Transport::lan(endpoint, Arc::new(Stop::default())) {
                match begin_join(manager, &mut transport, &own, &code, &mut tried) {
                    Ok(Some(reply)) => {
                        return Ok(remember_join(
                            manager, &mut slot, own, secret, transport, reply, false,
                        ))
                    }
                    Ok(None) => {}
                    Err(error) if error.error == "wrong_code" => wrong = true,
                    Err(error) if error.error == "offer_closed" => closed_seen = true,
                    Err(error) => return Err(error),
                }
            }
        }
        if wrong {
            Err(Failure::new(403, "wrong_code"))
        } else if closed_seen {
            Err(closed())
        } else {
            Err(unreachable())
        }
    }

    pub fn finish(
        &self,
        manager: &Arc<PeerManager>,
        session: &str,
    ) -> Result<(String, bool), Failure> {
        let mut slot = self
            .joining
            .try_lock()
            .map_err(|_| Failure::new(409, "pairing_busy"))?;
        let joiner = slot
            .as_mut()
            .filter(|joiner| joiner.deadline > Instant::now() && joiner.keys.session == session)
            .ok_or_else(closed)?;
        if joiner.request.is_none() {
            let signature = manager
                .members
                .key
                .sign(join_input(&joiner.peer.id, &manager.members.key.id, session).as_bytes())
                .map_err(|_| unavailable())?;
            let join = Secure::Join {
                sig: signature,
                member: manager.members.own(),
                members: manager.members.list(),
                accounts: manager.members.accounts(),
                hub: manager.members.hub_for(&manager.members.key.id),
            };
            joiner.request = Frame::sealed(
                &joiner.address,
                Some(&joiner.remote),
                1,
                &joiner.keys.seal,
                &join,
            );
        }
        let frame = joiner.request.as_ref().ok_or_else(invalid)?;
        let matches = |reply: &Frame| {
            reply.from == joiner.remote
                && matches!(
                    reply.read::<Secure>(1, Some(&joiner.keys.seal)),
                    Some(Secure::Joined { .. } | Secure::Refused { .. })
                )
        };
        let mut closed_seen = false;
        let mut gone_seen = false;
        let mut reply = match joiner.transport.request(frame, matches) {
            Reply::Frame(frame) => Some(frame),
            Reply::Closed => {
                closed_seen = true;
                None
            }
            Reply::Gone => {
                gone_seen = true;
                None
            }
            Reply::Timeout => None,
        };
        if reply.is_none() && !closed_seen && joiner.off_network {
            for ip in joiner.peer.addrs.iter().copied().take(MAX_EXCHANGES) {
                let address = SocketAddr::from((ip, joiner.peer.port));
                let Some(mut transport) = Transport::lan(address, Arc::new(Stop::default())) else {
                    continue;
                };
                match transport.request(frame, matches) {
                    Reply::Frame(answer) => {
                        reply = Some(answer);
                        joiner.off_network = false;
                        break;
                    }
                    Reply::Closed => {
                        closed_seen = true;
                        break;
                    }
                    Reply::Gone | Reply::Timeout => {}
                }
            }
        }
        if reply.is_none() && !closed_seen && !gone_seen {
            if let Some(mut transport) = self
                .url
                .get()
                .and_then(|url| Meeting::open(url, &joiner.secret, &joiner.address, || false, None))
                .map(|meeting| Transport::Hub(Box::new(meeting)))
            {
                match transport.request(frame, matches) {
                    Reply::Frame(answer) => {
                        reply = Some(answer);
                        joiner.transport = transport;
                        joiner.off_network = true;
                    }
                    Reply::Closed => closed_seen = true,
                    Reply::Gone => gone_seen = true,
                    Reply::Timeout => {}
                }
            }
        }
        let Some(reply) = reply else {
            if closed_seen || gone_seen {
                slot.take();
                return Err(closed());
            }
            return Err(unreachable());
        };
        match reply
            .read::<Secure>(1, Some(&joiner.keys.seal))
            .ok_or_else(invalid)?
        {
            Secure::Joined {
                members,
                accounts,
                hub,
            } => {
                account_check(&manager.members, &joiner.peer, &members, &accounts)?;
                let peer = joiner.peer.clone();
                let mut off_network = joiner.off_network;
                import_computer(manager, &peer, members, accounts, hub)?;
                slot.take();
                drop(slot);
                if off_network {
                    off_network = !manager.members.cloud_with(&peer.id) && !can_reach_lan(&peer);
                }
                Ok((peer.id, off_network))
            }
            Secure::Refused { error } => {
                slot.take();
                Err(Failure::new(409, &error))
            }
            _ => Err(invalid()),
        }
    }

    pub fn cancel(&self) {
        if let Ok(mut joining) = self.joining.try_lock() {
            joining.take();
        }
    }
}

fn can_reach_lan(peer: &Member) -> bool {
    if peer.port == 0 || peer.addrs.is_empty() {
        return false;
    }
    let stop = Arc::new(Stop::default());
    let stopper = stop.clone();
    let probe_stop = Arc::new(AtomicBool::new(false));
    let done = probe_stop.clone();
    thread::spawn(move || {
        let end = Instant::now() + LAN_PROBE_TIMEOUT;
        while !done.load(Relaxed) && Instant::now() < end {
            thread::sleep(Duration::from_millis(25));
        }
        stopper.stop();
    });
    let reachable = peer.addrs.iter().copied().take(MAX_EXCHANGES).any(|ip| {
        Client::connect(
            SocketAddr::from((ip, peer.port)),
            Some(&peer.id),
            stop.clone(),
        )
        .is_ok()
    });
    probe_stop.store(true, Relaxed);
    reachable
}

struct Answer {
    remote: String,
    peer: Member,
    records: Vec<Member>,
    keys: Keys,
}

fn begin_join(
    manager: &PeerManager,
    transport: &mut Transport,
    own: &str,
    code: &str,
    tried: &mut HashSet<String>,
) -> Result<Option<Answer>, Failure> {
    let find = Frame::clear(own, None, &Clear::Find).ok_or_else(invalid)?;
    let candidates = match transport {
        Transport::Lan(_) => match transport.request(&find, |frame| {
            matches!(frame.read::<Clear>(0, None), Some(Clear::Ready))
        }) {
            Reply::Frame(frame) => vec![frame.from],
            Reply::Closed => return Err(closed()),
            Reply::Gone | Reply::Timeout => Vec::new(),
        },
        Transport::Hub(_) => transport.find(&find, |frame| {
            matches!(frame.read::<Clear>(0, None), Some(Clear::Ready))
        }),
    };
    let mut wrong = false;
    let mut closed_seen = false;
    for remote in candidates {
        if tried.contains(&remote) {
            continue;
        }
        let (state, hello) = Keys::start(true, code, own, &remote);
        let request = Frame::clear(
            own,
            Some(&remote),
            &Clear::Hi {
                msg: STANDARD.encode(&hello),
            },
        )
        .ok_or_else(invalid)?;
        let reply = match transport.request(&request, |reply| {
            reply.from == remote && matches!(reply.read::<Clear>(0, None), Some(Clear::Hi { .. }))
        }) {
            Reply::Frame(reply) => reply,
            Reply::Closed => {
                closed_seen = true;
                continue;
            }
            Reply::Gone | Reply::Timeout => continue,
        };
        let Some(Clear::Hi { msg }) = reply.read(0, None) else {
            continue;
        };
        let Some(keys) = STANDARD
            .decode(msg)
            .ok()
            .and_then(|response| Keys::finish(state, own, &remote, &hello, &response, true))
        else {
            continue;
        };
        let request = Frame::clear(
            own,
            Some(&remote),
            &Clear::Ok {
                mac: keys.confirmation(true),
            },
        )
        .ok_or_else(invalid)?;
        let reply = match transport.request(&request, |reply| {
            reply.from == remote
                && (matches!(reply.read::<Clear>(0, None), Some(Clear::No))
                    || matches!(
                        reply.read::<Secure>(1, Some(&keys.seal)),
                        Some(Secure::Who { ref mac, .. }) if keys.accepts(mac, false)
                    ))
        }) {
            Reply::Frame(reply) => reply,
            Reply::Closed => {
                closed_seen = true;
                continue;
            }
            Reply::Gone | Reply::Timeout => continue,
        };
        let Some(Secure::Who {
            mac,
            member,
            members,
            accounts,
        }) = reply.read::<Secure>(1, Some(&keys.seal))
        else {
            tried.insert(remote);
            wrong = true;
            continue;
        };
        if !keys.accepts(&mac, false) {
            tried.insert(remote);
            wrong = true;
            continue;
        }
        account_check(&manager.members, &member, &members, &accounts)?;
        return Ok(Some(Answer {
            remote,
            peer: member,
            records: members,
            keys,
        }));
    }
    if wrong {
        Err(Failure::new(403, "wrong_code"))
    } else if closed_seen {
        Err(closed())
    } else {
        Ok(None)
    }
}

fn remember_join(
    manager: &PeerManager,
    slot: &mut Option<Joiner>,
    address: String,
    secret: Zeroizing<String>,
    transport: Transport,
    answer: Answer,
    off_network: bool,
) -> Preview {
    let existing = manager.members.list();
    let confirm = existing
        .iter()
        .any(|member| member.live() && member.id != manager.members.key.id);
    let also_joining = answer
        .records
        .into_iter()
        .filter(|member| {
            member.live()
                && member.id != answer.peer.id
                && !existing
                    .iter()
                    .any(|ours| ours.id == member.id && ours.live())
        })
        .map(|member| Name {
            name: member.name.v,
            os: member.os,
        })
        .collect();
    let preview = Preview {
        session: answer.keys.session.clone(),
        name: answer.peer.name.v.clone(),
        also_joining,
        confirm,
    };
    *slot = Some(Joiner {
        deadline: Instant::now() + CARD_TTL,
        address,
        remote: answer.remote,
        peer: answer.peer,
        keys: answer.keys,
        transport,
        request: None,
        off_network,
        secret,
    });
    preview
}

struct AliveGuard(Weak<PeerManager>, u64);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        if let Some(peers) = self.0.upgrade() {
            peers.add.threads.fetch_sub(1, Relaxed);
            let mut slot = peers.add.waker.lock().unwrap();
            if slot.as_ref().is_some_and(|(epoch, _)| *epoch == self.1) {
                *slot = None;
            }
        }
    }
}

fn host_loop(manager: Weak<PeerManager>, url: Url, epoch: u64) {
    let _alive = AliveGuard(manager.clone(), epoch);
    let mut backoff = Duration::from_secs(1);
    loop {
        let Some(peers) = manager.upgrade() else {
            return;
        };
        if peers.add.epoch.load(Relaxed) != epoch {
            return;
        }
        peers.add.tick(&peers);
        let (address, secret) = {
            let host = peers.add.host.lock().unwrap();
            let Some(card) = host.as_ref() else {
                return;
            };
            (card.address.clone(), card.secret.clone())
        };
        let current = || {
            manager.upgrade().is_some_and(|peers| {
                peers.add.epoch.load(Relaxed) == epoch
                    && peers
                        .add
                        .host
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|card| card.address == address)
            })
        };
        let opened = Meeting::open(
            &url,
            &secret,
            &address,
            || !current(),
            Some((&peers.add.waker, epoch)),
        );
        drop(peers);
        if let Some(mut meeting) = opened {
            backoff = Duration::from_secs(1);
            let mut ping = Instant::now() + Duration::from_secs(60);
            let mut active_peers: Vec<String> = Vec::new();
            while current() {
                let next_tick = manager
                    .upgrade()
                    .and_then(|peers| peers.add.next_deadline())
                    .unwrap_or_else(Instant::now);
                let deadline = (Instant::now() + Duration::from_secs(5))
                    .min(ping)
                    .min(next_tick);
                match meeting.receive(deadline) {
                    Ok(Some(request)) => {
                        if let Some(peers) = manager.upgrade() {
                            if let Some(reply) = peers.add.exchange(&peers, request) {
                                if let Some(to) = &reply.to {
                                    if !active_peers.contains(to)
                                        && active_peers.len() < MAX_EXCHANGES * 2
                                    {
                                        active_peers.push(to.clone());
                                    }
                                }
                                if meeting.send(&reply, Instant::now() + STEP).is_err() {
                                    break;
                                }
                            }
                            peers.add.tick(&peers);
                        }
                    }
                    Ok(None) => {
                        if let Some(peers) = manager.upgrade() {
                            peers.add.tick(&peers);
                        }
                    }
                    Err(_) => break,
                }
                if Instant::now() >= ping {
                    if meeting.ping(Instant::now() + STEP).is_err() {
                        break;
                    }
                    ping = Instant::now() + Duration::from_secs(60);
                }
            }
            let explicitly_closed = manager
                .upgrade()
                .is_some_and(|peers| peers.add.epoch.load(Relaxed) != epoch);
            if explicitly_closed {
                for to in active_peers {
                    if let Some(frame) = Frame::clear(&address, Some(&to), &Clear::Closed) {
                        let _ = meeting.send(&frame, Instant::now() + Duration::from_millis(250));
                    }
                }
            }
        }
        if current() {
            let until = Instant::now() + backoff;
            while current() && Instant::now() < until {
                thread::sleep(Duration::from_millis(100));
            }
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }
}
