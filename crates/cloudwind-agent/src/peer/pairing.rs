use std::{
    collections::VecDeque,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use rand::Rng;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{
    client::{Client, Stop},
    members::{key_id, Kind, Member, Members, MAX_LIST_BODY},
    PeerBody, PeerError, PeerOs, PROTOCOL,
};

pub(super) const TTL: Duration = Duration::from_secs(120);
const RATE_WINDOW: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ATTEMPTS: u8 = 5;
const MAX_WRONG: u8 = 10;
const MAX_STARTS: usize = 5;
pub(super) const MAX_CONTROL_BODY: u64 = 8192;

#[derive(Clone, Serialize)]
pub(crate) struct IncomingPair {
    pub session: String,
    pub name: String,
    pub os: PeerOs,
    pub code: Zeroizing<String>,
    pub expires_in: u64,
}

#[derive(Clone, Serialize)]
pub(super) struct Device {
    pub id: String,
    pub name: String,
    pub os: PeerOs,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Start {
    pub v: u32,
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub port: u16,
    pub key: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Started {
    pub v: u32,
    pub session: String,
    pub name: String,
    pub os: PeerOs,
    pub expires_in: u64,
    pub key: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Session {
    pub session: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Exchange {
    pub session: String,
    pub msg: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Exchanged {
    pub msg: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Confirm {
    pub session: String,
    pub mac: Zeroizing<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Confirmed {
    pub mac: Zeroizing<String>,
    pub ticket: Zeroizing<String>,
    pub also_joining: Vec<Joining>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Joining {
    pub id: String,
    pub name: String,
    pub os: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Join {
    pub session: String,
    pub ticket: Zeroizing<String>,
    pub sig: String,
    pub member: Member,
    pub members: Vec<Member>,
    #[serde(default, skip_serializing_if = "super::members::Accounts::is_empty")]
    pub accounts: super::members::Accounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Failure {
    #[serde(skip)]
    pub status: u16,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempts_left: Option<u8>,
    /// With `removed`: the signed removal, so the caller need not take our word for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<super::members::Member>,
}

impl Failure {
    pub fn new(status: u16, error: &str) -> Self {
        Self {
            status,
            error: error.into(),
            attempts_left: None,
            members: Vec::new(),
        }
    }
}

pub(super) fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut dest = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(dest, "{byte:02x}");
    }
    dest
}

fn seconds(deadline: Instant) -> u64 {
    let left = deadline.saturating_duration_since(Instant::now());
    left.as_secs() + u64::from(left.subsec_nanos() != 0)
}

type Secret = Zeroizing<[u8; 32]>;

struct Keys {
    initiator_mac: Secret,
    acceptor_mac: Secret,
}

impl Keys {
    fn derive(
        key: Zeroizing<Vec<u8>>,
        session: &str,
        i: &str,
        a: &str,
        mi: &[u8],
        ma: &[u8],
    ) -> Self {
        let derive = |label: &[u8]| mac(&key, &[label, b"\0", session.as_bytes()]);
        let mut transcript = Sha256::new();
        for part in [i.as_bytes(), a.as_bytes(), mi, ma] {
            transcript.update(part);
        }
        let transcript = transcript.finalize();
        Self {
            initiator_mac: mac(derive(b"confirm-i").as_ref(), &[&transcript]),
            acceptor_mac: mac(derive(b"confirm-a").as_ref(), &[&transcript]),
        }
    }
}

fn mac(key: &[u8], parts: &[&[u8]]) -> Secret {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC supports arbitrary key sizes");
    for part in parts {
        hmac.update(part);
    }
    let mut result = hmac.finalize().into_bytes();
    let secret = Zeroizing::new(result.into());
    use zeroize::Zeroize as _;
    result.as_mut_slice().zeroize();
    secret
}

fn identities(i: &str, a: &str) -> (Identity, Identity) {
    (
        Identity::new(format!("slipstream-peer/1|i|{i}").as_bytes()),
        Identity::new(format!("slipstream-peer/1|a|{a}").as_bytes()),
    )
}

struct Attempt {
    msg_i: Vec<u8>,
    msg_a: String,
    keys: Keys,
}

struct Incoming {
    session: String,
    device: Device,
    key: String,
    address: Ipv4Addr,
    port: u16,
    code: Zeroizing<String>,
    deadline: Instant,
    attempts: u8,
    attempt: Option<Attempt>,
    rejected: Option<(Secret, u8)>,
}

struct Receipt {
    session: String,
    peer_id: String,
    deadline: Instant,
    initiator_mac: Secret,
    answer: Confirmed,
    key: String,
    address: Ipv4Addr,
    port: u16,
    joined: bool,
    members: Vec<Member>,
}

struct Outgoing {
    stop: Arc<Stop>,
    session: Option<Arc<OutboundSession>>,
    deadline: Instant,
}

struct OutboundSession {
    started: Started,
    device: Device,
    client: Client,
    // A transport failure can happen after the acceptor committed. Keep this exact attempt
    // until we get a definitive reply, so the user can retry with the same code.
    attempt: Mutex<Option<OutboundAttempt>>,
}

enum OutboundAttempt {
    Exchange {
        state: Spake2<Ed25519Group>,
        msg: Vec<u8>,
    },
    Confirm(Keys),
    Ready(Confirmed),
}

#[derive(Default)]
pub(super) struct Pairing {
    incoming: Option<Incoming>,
    outgoing: Option<Outgoing>,
    receipts: VecDeque<Receipt>,
    starts: VecDeque<Instant>,
    wrong: u8,
}

fn expired() -> Failure {
    Failure::new(410, "expired")
}

fn invalid() -> Failure {
    Failure::new(400, "bad_request")
}

fn unavailable() -> Failure {
    Failure::new(500, "peer_store_unavailable")
}

impl Pairing {
    pub fn active_until(&self) -> Option<Instant> {
        [
            self.incoming.as_ref().map(|session| session.deadline),
            self.outgoing.as_ref().map(|session| session.deadline),
            self.receipts.front().map(|receipt| receipt.deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn is_active(&self) -> bool {
        self.incoming.is_some() || self.outgoing.is_some()
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        let incoming_expired = self
            .incoming
            .as_ref()
            .is_some_and(|session| session.deadline <= now);
        if incoming_expired {
            self.incoming = None;
        }
        if self
            .outgoing
            .as_ref()
            .is_some_and(|session| session.deadline <= now)
        {
            self.outgoing.take().unwrap().stop.stop();
        }
        self.receipts.retain(|receipt| receipt.deadline > now);
        incoming_expired
    }

    pub fn open_devices(&mut self) {
        self.wrong = 0;
    }

    pub fn incoming(&self) -> Option<IncomingPair> {
        let incoming = self.incoming.as_ref()?;
        let expires_in = seconds(incoming.deadline);
        (expires_in > 0).then(|| IncomingPair {
            session: incoming.session.clone(),
            name: incoming.device.name.clone(),
            os: incoming.device.os,
            code: incoming.code.clone(),
            expires_in,
        })
    }

    pub fn start(
        &mut self,
        start: Start,
        address: Ipv4Addr,
        local: &Device,
        local_key: &str,
        now: Instant,
    ) -> Result<Started, Failure> {
        if start.v != PROTOCOL {
            return Err(Failure::new(409, "incompatible"));
        }
        if start.id == local.id {
            return Err(Failure::new(400, "self"));
        }
        if key_id(Kind::Computer, &start.key).as_deref() != Some(&start.id)
            || start.port == 0
            || start.os == PeerOs::Other
        {
            return Err(invalid());
        }
        let name = crate::paired_devices::clean_device_name(&start.name).ok_or_else(invalid)?;
        self.check_available()?;
        self.starts
            .retain(|start| now.saturating_duration_since(*start) < RATE_WINDOW);
        if self.starts.len() >= MAX_STARTS || self.wrong >= MAX_WRONG {
            return Err(Failure::new(429, "pairing_locked"));
        }
        self.starts.push_back(now);
        let mut id = [0; 16];
        cloudwind_core::fill_random(&mut id);
        let session = hex(&id);
        let code = Zeroizing::new(format!("{:06}", rand::thread_rng().gen_range(0..1_000_000)));
        self.incoming = Some(Incoming {
            session: session.clone(),
            device: Device {
                id: start.id,
                name,
                os: start.os,
            },
            key: start.key,
            address,
            port: start.port,
            code,
            deadline: now + TTL,
            attempts: MAX_ATTEMPTS,
            attempt: None,
            rejected: None,
        });
        Ok(Started {
            v: PROTOCOL,
            session,
            name: local.name.clone(),
            os: local.os,
            expires_in: TTL.as_secs(),
            key: local_key.into(),
        })
    }

    fn check_available(&self) -> Result<(), Failure> {
        if self.is_active() {
            Err(Failure::new(409, "pairing_busy"))
        } else {
            Ok(())
        }
    }

    fn accepted(&mut self, id: &str) -> Result<&mut Incoming, Failure> {
        self.incoming
            .as_mut()
            .filter(|session| session.session == id)
            .ok_or_else(expired)
    }

    pub fn exchange(&mut self, exchange: Exchange, local_id: &str) -> Result<Exchanged, Failure> {
        let incoming = self.accepted(&exchange.session)?;
        let msg = STANDARD.decode(exchange.msg).map_err(|_| invalid())?;
        if let Some(attempt) = &incoming.attempt {
            if attempt.msg_i == msg {
                return Ok(Exchanged {
                    msg: attempt.msg_a.clone(),
                });
            }
            return Err(Failure::new(409, "exchange_pending"));
        }
        let (i, a) = identities(&incoming.device.id, local_id);
        let (spake, reply) =
            Spake2::<Ed25519Group>::start_b(&Password::new(incoming.code.as_bytes()), &i, &a);
        let key = Zeroizing::new(spake.finish(&msg).map_err(|_| invalid())?);
        let keys = Keys::derive(
            key,
            &exchange.session,
            &incoming.device.id,
            local_id,
            &msg,
            &reply,
        );
        let msg_a = STANDARD.encode(reply);
        incoming.attempt = Some(Attempt {
            msg_i: msg,
            msg_a: msg_a.clone(),
            keys,
        });
        incoming.rejected = None;
        Ok(Exchanged { msg: msg_a })
    }

    pub fn confirm(&mut self, confirm: Confirm, members: &Members) -> Result<Confirmed, Failure> {
        let bytes = Zeroizing::new(
            STANDARD
                .decode(confirm.mac.as_bytes())
                .map_err(|_| invalid())?,
        );
        let supplied =
            Zeroizing::new(<[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| invalid())?);
        if let Some(receipt) = self
            .receipts
            .iter()
            .find(|receipt| receipt.session == confirm.session)
        {
            if bool::from(receipt.initiator_mac.as_ref().ct_eq(supplied.as_ref())) {
                return Ok(receipt.answer.clone());
            }
            return Err(expired());
        }
        let incoming = self.accepted(&confirm.session)?;
        if let Some((rejected, left)) = &incoming.rejected {
            if bool::from(rejected.as_ref().ct_eq(supplied.as_ref())) {
                return Err(wrong_code(*left));
            }
        }
        let attempt = incoming.attempt.as_ref().ok_or_else(invalid)?;
        if !bool::from(attempt.keys.initiator_mac.as_ref().ct_eq(supplied.as_ref())) {
            incoming.attempt = None;
            incoming.attempts -= 1;
            let left = incoming.attempts;
            incoming.rejected = Some((supplied, left));
            self.wrong = self.wrong.saturating_add(1);
            let attempts_left = if self.wrong >= MAX_WRONG { 0 } else { left };
            if attempts_left == 0 {
                self.incoming = None;
            }
            return Err(wrong_code(attempts_left));
        }
        let incoming = self.incoming.take().unwrap();
        let keys = incoming.attempt.unwrap().keys;
        let mut ticket = Zeroizing::new([0; 32]);
        cloudwind_core::fill_random(ticket.as_mut());
        let list = members.list();
        let reply = Confirmed {
            mac: Zeroizing::new(STANDARD.encode(keys.acceptor_mac.as_ref())),
            ticket: Zeroizing::new(hex(ticket.as_ref())),
            also_joining: list
                .iter()
                .filter(|member| member.live() && member.id != members.key.id)
                .map(|member| Joining {
                    id: member.id.clone(),
                    name: member.name.v.clone(),
                    os: member.os.clone(),
                })
                .collect(),
        };
        self.forget(&incoming.device.id);
        self.receipts.push_back(Receipt {
            session: incoming.session,
            peer_id: incoming.device.id,
            deadline: incoming.deadline,
            initiator_mac: keys.initiator_mac,
            answer: reply.clone(),
            key: incoming.key,
            address: incoming.address,
            port: incoming.port,
            joined: false,
            members: list,
        });
        Ok(reply)
    }

    pub fn join(&mut self, join: Join, members: &Members) -> Result<Vec<Member>, Failure> {
        let receipt = self
            .receipts
            .iter_mut()
            .find(|receipt| receipt.session == join.session)
            .ok_or_else(expired)?;
        if !bool::from(
            receipt
                .answer
                .ticket
                .as_bytes()
                .ct_eq(join.ticket.as_bytes()),
        ) || join.member.id != receipt.peer_id
            || join.member.key != receipt.key
            || !join.member.verify(
                join_input(&members.key.id, &receipt.peer_id, &join.session).as_bytes(),
                &join.sig,
            )
        {
            return Err(Failure::new(403, "bad_signature"));
        }
        if !receipt.joined {
            if members.pairing_conflicts(&join.accounts, &join.members, &join.member.id) {
                return Err(Failure::new(409, "account_conflict"));
            }
            members
                .join_computer(&join.member, &join.members, receipt.address, receipt.port)
                .map_err(|_| unavailable())?;
            members
                .merge_accounts(join.accounts)
                .map_err(|_| unavailable())?;
            receipt.joined = true;
        }
        Ok(receipt.members.clone())
    }

    pub fn cancel_incoming(&mut self, id: &str) {
        if self
            .incoming
            .as_ref()
            .is_some_and(|incoming| incoming.session == id)
        {
            self.incoming = None;
        }
        self.receipts
            .retain(|receipt| receipt.session != id || receipt.joined);
    }

    pub fn forget(&mut self, id: &str) {
        self.receipts.retain(|receipt| receipt.peer_id != id);
    }

    pub fn cancel_all(&mut self) {
        self.incoming = None;
        self.receipts.clear();
        if let Some(outgoing) = self.outgoing.take() {
            outgoing.stop.stop();
        }
    }

    pub fn reserve_outgoing(&mut self) -> Result<Arc<Stop>, Failure> {
        self.check_available()?;
        let stop = Arc::new(Stop::default());
        self.outgoing = Some(Outgoing {
            stop: stop.clone(),
            session: None,
            deadline: Instant::now() + TTL,
        });
        Ok(stop)
    }
}

fn wrong_code(left: u8) -> Failure {
    Failure {
        status: 403,
        error: "wrong_code".into(),
        attempts_left: Some(left),
        members: Vec::new(),
    }
}

fn join_input(server: &str, client: &str, session: &str) -> String {
    format!("slipstream-join/1\n{server}\n{client}\n{session}")
}

pub(super) fn start_outgoing(
    pairing: &Mutex<Pairing>,
    endpoints: &[SocketAddr],
    pin: Option<&str>,
    local: &Device,
    port: u16,
    local_key: &str,
) -> Result<Started, Failure> {
    let stop = pairing.lock().unwrap().reserve_outgoing()?;
    let established = (|| {
        let client = endpoints
            .iter()
            .find_map(|addr| Client::connect(*addr, pin, stop.clone()).ok())
            .ok_or_else(unreachable)?;
        if client.id == local.id {
            return Err(Failure::new(400, "self"));
        }
        let started: Started = call(
            &client,
            "start",
            &Start {
                v: PROTOCOL,
                id: local.id.clone(),
                name: local.name.clone(),
                os: local.os,
                port,
                key: local_key.into(),
            },
        )
        .map_err(|error| {
            if matches!(error.status, 401 | 404) {
                Failure::new(409, "incompatible")
            } else {
                error
            }
        })?;
        if started.v != PROTOCOL
            || !valid_hex(&started.session, 32)
            || started.expires_in == 0
            || started.expires_in > TTL.as_secs()
        {
            return Err(Failure::new(409, "incompatible"));
        }
        // The key carried in the response must be the TLS certificate. A PAKE failure
        // still surfaces as wrong_code on a manually entered address.
        let device = Device {
            id: client.id.clone(),
            name: crate::paired_devices::clean_device_name(&started.name)
                .unwrap_or_else(|| "Computer".into()),
            os: started.os,
        };
        Ok(Arc::new(OutboundSession {
            started,
            device,
            client,
            attempt: Mutex::new(None),
        }))
    })();
    let mut pairing = pairing.lock().unwrap();
    let outgoing = pairing
        .outgoing
        .as_mut()
        .filter(|outgoing| Arc::ptr_eq(&outgoing.stop, &stop))
        .ok_or_else(expired)?;
    match established {
        Ok(session) => {
            let response = session.started.clone();
            outgoing.deadline = Instant::now() + Duration::from_secs(response.expires_in);
            outgoing.session = Some(session);
            Ok(response)
        }
        Err(error) => {
            pairing.outgoing = None;
            Err(error)
        }
    }
}

pub(super) fn submit_code(
    pairing: &Mutex<Pairing>,
    members: &Members,
    session: &str,
    code: &str,
) -> Result<Vec<Joining>, Failure> {
    let local_id = members.key.id.as_str();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let outbound = pairing
        .lock()
        .unwrap()
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.session.clone())
        .filter(|outgoing| outgoing.started.session == session)
        .ok_or_else(expired)?;
    let mut attempt = outbound
        .attempt
        .try_lock()
        .map_err(|_| Failure::new(409, "pairing_busy"))?;
    if let Some(OutboundAttempt::Ready(answer)) = attempt.as_ref() {
        return Ok(answer.also_joining.clone());
    }
    let (i, a) = identities(local_id, &outbound.device.id);
    if attempt.is_none() {
        let (state, msg) = Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &i, &a);
        *attempt = Some(OutboundAttempt::Exchange { state, msg });
    }
    if let Some(OutboundAttempt::Exchange { msg, .. }) = attempt.as_ref() {
        let reply: Exchanged = match call(
            &outbound.client,
            "exchange",
            &Exchange {
                session: session.into(),
                msg: STANDARD.encode(msg),
            },
        ) {
            Ok(reply) => reply,
            Err(error) => {
                if error.error == "expired" {
                    clear_outgoing(&mut pairing.lock().unwrap(), &outbound);
                }
                return Err(error);
            }
        };
        let Some(OutboundAttempt::Exchange { state, msg }) = attempt.take() else {
            unreachable!()
        };
        let remote = STANDARD.decode(reply.msg).map_err(|_| unreachable())?;
        let key = Zeroizing::new(state.finish(&remote).map_err(|_| unreachable())?);
        *attempt = Some(OutboundAttempt::Confirm(Keys::derive(
            key,
            session,
            local_id,
            &outbound.device.id,
            &msg,
            &remote,
        )));
    }
    let Some(OutboundAttempt::Confirm(keys)) = attempt.as_ref() else {
        unreachable!()
    };
    let confirm = Confirm {
        session: session.into(),
        mac: Zeroizing::new(STANDARD.encode(keys.initiator_mac.as_ref())),
    };
    let answer: Confirmed = match call(&outbound.client, "confirm", &confirm) {
        Ok(answer) => answer,
        Err(error) => {
            if error.error == "wrong_code" {
                *attempt = None;
            }
            if error.error == "expired" || error.attempts_left == Some(0) {
                clear_outgoing(&mut pairing.lock().unwrap(), &outbound);
            }
            return Err(error);
        }
    };
    let supplied = Zeroizing::new(
        STANDARD
            .decode(answer.mac.as_bytes())
            .map_err(|_| unreachable())?,
    );
    if !bool::from(keys.acceptor_mac.as_ref().ct_eq(&supplied)) {
        clear_outgoing(&mut pairing.lock().unwrap(), &outbound);
        return Err(Failure::new(403, "wrong_code"));
    }
    if key_id(Kind::Computer, &outbound.started.key).as_deref() != Some(&outbound.device.id) {
        clear_outgoing(&mut pairing.lock().unwrap(), &outbound);
        return Err(Failure::new(403, "bad_signature"));
    }
    let preview = answer.also_joining.clone();
    *attempt = Some(OutboundAttempt::Ready(answer));
    Ok(preview)
}

pub(super) fn finish_join(
    pairing: &Mutex<Pairing>,
    members: &Members,
    session: &str,
) -> Result<String, Failure> {
    let outbound = pairing
        .lock()
        .unwrap()
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.session.clone())
        .filter(|outgoing| outgoing.started.session == session)
        .ok_or_else(expired)?;
    let attempt = outbound
        .attempt
        .try_lock()
        .map_err(|_| Failure::new(409, "pairing_busy"))?;
    let Some(OutboundAttempt::Ready(answer)) = attempt.as_ref() else {
        return Err(invalid());
    };
    let SocketAddr::V4(address) = outbound.client.address else {
        return Err(unreachable());
    };
    let response: super::sessions::MemberList = call(
        &outbound.client,
        "join",
        &Join {
            session: session.into(),
            ticket: answer.ticket.clone(),
            sig: members
                .key
                .sign(join_input(&outbound.device.id, &members.key.id, session).as_bytes())
                .map_err(|_| unavailable())?,
            member: members.own(),
            members: members.list(),
            accounts: members.accounts(),
        },
    )?;
    let remote = response
        .members
        .iter()
        .find(|member| member.id == outbound.device.id && member.key == outbound.started.key)
        .ok_or_else(invalid)?;
    let mut pairing = pairing.lock().unwrap();
    if !pairing
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.session.as_ref())
        .is_some_and(|active| Arc::ptr_eq(active, &outbound))
    {
        return Err(expired());
    }
    if members.pairing_conflicts(&response.accounts, &response.members, &remote.id) {
        return Err(Failure::new(409, "account_conflict"));
    }
    members
        .join_computer(remote, &response.members, *address.ip(), address.port())
        .map_err(|_| unavailable())?;
    members
        .merge_accounts(response.accounts)
        .map_err(|_| unavailable())?;
    members
        .accept_hub(&remote.id, response.hub)
        .map_err(|_| unavailable())?;
    clear_outgoing(&mut pairing, &outbound);
    Ok(remote.id.clone())
}

pub(super) fn outgoing_id(pairing: &Mutex<Pairing>, session: &str) -> Option<String> {
    pairing
        .lock()
        .unwrap()
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.session.as_ref())
        .filter(|outbound| outbound.started.session == session)
        .map(|outbound| outbound.device.id.clone())
}

fn clear_outgoing(pairing: &mut Pairing, session: &Arc<OutboundSession>) {
    if pairing
        .outgoing
        .as_ref()
        .and_then(|outgoing| outgoing.session.as_ref())
        .is_some_and(|active| Arc::ptr_eq(active, session))
    {
        pairing.outgoing.take().unwrap().stop.stop();
    }
}

pub(super) fn cancel(pairing: &Mutex<Pairing>, session: &str) {
    let outbound = {
        let mut guard = pairing.lock().unwrap();
        guard.cancel_incoming(session);
        let outbound = guard
            .outgoing
            .as_ref()
            .and_then(|outgoing| outgoing.session.clone())
            .filter(|outgoing| outgoing.started.session == session);
        if let Some(outbound) = &outbound {
            clear_outgoing(&mut guard, outbound);
        }
        outbound
    };
    if let Some(outbound) = outbound {
        if let Ok(client) = Client::connect(
            outbound.client.address,
            Some(&outbound.device.id),
            Arc::new(Stop::default()),
        ) {
            let _ = call::<_, serde_json::Value>(
                &client,
                "cancel",
                &Session {
                    session: session.into(),
                },
            );
        }
    }
}

pub(super) fn unreachable() -> Failure {
    Failure::new(503, "unreachable")
}

fn call<T: Serialize, R: DeserializeOwned>(
    client: &Client,
    route: &str,
    data: &T,
) -> Result<R, Failure> {
    let data = Zeroizing::new(serde_json::to_vec(data).map_err(|_| invalid())?);
    let response = client
        .request(
            "POST",
            &format!("peer/pair/{route}"),
            &[],
            None,
            PeerBody::Json(&data),
            REQUEST_TIMEOUT,
        )
        .map_err(|e| match e {
            PeerError::Stopped => expired(),
            _ => unreachable(),
        })?;
    let status = response.status;
    if status == 204 {
        return serde_json::from_str("null").map_err(|_| unreachable());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    response
        .body
        .take(MAX_LIST_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreachable())?;
    if bytes.len() as u64 > MAX_LIST_BODY {
        return Err(unreachable());
    }
    if status == 200 {
        serde_json::from_slice(&bytes).map_err(|_| unreachable())
    } else {
        let mut failure: Failure = serde_json::from_slice(&bytes).map_err(|_| unreachable())?;
        failure.status = status;
        Err(failure)
    }
}
