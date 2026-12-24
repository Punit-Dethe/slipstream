use std::{
    collections::HashMap,
    io::Write,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cloudwind_core::{
    base64::{
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        Engine,
    },
    LibraryKey,
};
use cloudwind_shelf_core::{sqlite::SqliteStore, DeviceSyncSettings};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tungstenite::{
    handshake::server::{Request, Response},
    protocol::{frame::coding::CloseCode, CloseFrame},
    Message, WebSocket,
};
use url::Url;
use zeroize::Zeroizing;

use super::{
    transport::{Meeting, STEP},
    wire::{self, Clear, Frame},
    *,
};
use crate::{
    cloud::hub::{net::blocked, resolve_url, SealingKey},
    lan, lan_http,
    paired_devices::PairedDevices,
    peer::{
        client::{read_json, Client, Stop},
        discovery::Nearby,
        members::account_id,
        NoopFeed, PeerBody, PeerManager, PeerOs,
    },
    runtime::Runtime,
    state::State,
};

// ==================== Strict Hub Fake (exact hub/src/lib.js + room-state.js rules) ====================

struct HubClient {
    room: String,
    address: String,
    ws: WebSocket<TcpStream>,
}

#[derive(Default)]
struct HubState {
    stop: AtomicBool,
    connections: AtomicUsize,
    frames: Mutex<Vec<(String, Option<String>, String)>>,
    drop_kind: Mutex<HashMap<String, usize>>,
    cut_after_kind: Mutex<Option<String>>,
    /// Frames sent directly to a room by an attacker / hostile hub.
    inject: Mutex<Vec<(String, String, Option<String>, String)>>,
}

struct StrictHub {
    state: Arc<HubState>,
    url: Url,
    worker: Option<JoinHandle<()>>,
}

impl StrictHub {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = resolve_url(Some(&format!("ws://{}", listener.local_addr().unwrap()))).unwrap();
        let state = Arc::new(HubState::default());
        let shared = state.clone();
        let worker = thread::spawn(move || serve_hub(listener, shared));
        Self {
            state,
            url,
            worker: Some(worker),
        }
    }

    fn count(&self) -> usize {
        self.state.connections.load(Relaxed)
    }

    fn frames(&self) -> Vec<(String, Option<String>, String)> {
        self.state.frames.lock().unwrap().clone()
    }

    fn drop_once(&self, kind: &str) {
        *self
            .state
            .drop_kind
            .lock()
            .unwrap()
            .entry(kind.into())
            .or_default() += 1;
    }

    fn cut_after(&self, kind: &str) {
        *self.state.cut_after_kind.lock().unwrap() = Some(kind.into());
    }

    fn inject(&self, room_secret: &str, from: &str, to: Option<&str>, b: &str) {
        let room = format!("{:x}", Sha256::digest(room_secret.as_bytes()));
        self.state.inject.lock().unwrap().push((
            room,
            from.into(),
            to.map(str::to_owned),
            b.into(),
        ));
    }
}

impl Drop for StrictHub {
    fn drop(&mut self) {
        self.state.stop.store(true, Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn valid_hub_b64(b: &str) -> bool {
    if b.len() < 40 || b.len() % 4 != 0 {
        return false;
    }
    let body = b
        .strip_suffix("==")
        .or_else(|| b.strip_suffix('='))
        .unwrap_or(b);
    body.bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
}

fn clear_kind(b: &str) -> Option<String> {
    let bytes = STANDARD.decode(b).ok()?;
    if *bytes.first()? != 0 {
        return None;
    }
    let value: Value = serde_json::from_slice(&bytes[1..]).ok()?;
    value.get("k")?.as_str().map(str::to_owned)
}

fn serve_hub(listener: TcpListener, state: Arc<HubState>) {
    let mut clients: Vec<HubClient> = Vec::new();
    while !state.stop.load(Relaxed) {
        if let Ok((tcp, _)) = listener.accept() {
            let _ = tcp.set_nonblocking(false);
            let _ = tcp.set_read_timeout(Some(Duration::from_secs(1)));
            let mut room = String::new();
            let mut address = String::new();
            let accepted = tungstenite::accept_hdr(tcp, |req: &Request, res: Response| {
                assert_eq!(req.uri().path(), "/v1/connect");
                let secret = req.headers()["authorization"]
                    .to_str()
                    .unwrap()
                    .strip_prefix("Bearer ")
                    .unwrap();
                assert_eq!(secret.len(), 43);
                assert!(secret
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
                room = format!("{:x}", Sha256::digest(secret.as_bytes()));
                address = req.headers()["x-slipstream-address"]
                    .to_str()
                    .unwrap()
                    .to_owned();
                assert!(crate::peer::pairing::valid_hex(&address, 32));
                Ok(res)
            });
            if let Ok(mut ws) = accepted {
                let _ = ws.get_ref().set_nonblocking(true);
                // Replace duplicate address in same room (4001)
                clients.retain_mut(|existing| {
                    if existing.room == room && existing.address == address {
                        let _ = existing.ws.close(Some(CloseFrame {
                            code: CloseCode::Library(4001),
                            reason: "replaced".into(),
                        }));
                        false
                    } else {
                        true
                    }
                });
                let online: Vec<_> = clients
                    .iter()
                    .filter(|c| c.room == room)
                    .map(|c| c.address.clone())
                    .collect();
                let hello =
                    json!({ "t": "hello", "v": 1, "now": 1_770_000_000_000i64, "online": online });
                let _ = ws.send(Message::Text(hello.to_string().into()));
                let notice = json!({ "t": "on", "id": address }).to_string();
                for other in clients.iter_mut().filter(|c| c.room == room) {
                    let _ = other.ws.send(Message::Text(notice.clone().into()));
                }
                clients.push(HubClient { room, address, ws });
            }
        }

        let mut dropped = Vec::new();
        let mut outbound: Vec<(String, String, Option<String>, String)> = Vec::new();
        let mut cut_now = false;

        for (idx, client) in clients.iter_mut().enumerate() {
            loop {
                match client.ws.read() {
                    Ok(Message::Text(text)) => {
                        assert!(text.len() <= 262_144, "exceeded hub 256 KiB frame limit");
                        let msg: Value = serde_json::from_str(&text).unwrap();
                        if msg["t"] != "msg" {
                            continue;
                        }
                        let b = msg["b"].as_str().unwrap().to_owned();
                        assert!(
                            valid_hub_b64(&b),
                            "hub rejected invalid base64 payload: {b}"
                        );
                        let to = msg.get("to").and_then(Value::as_str).map(str::to_owned);
                        if let Some(target) = &to {
                            assert!(crate::peer::pairing::valid_hex(target, 32));
                        }
                        state.frames.lock().unwrap().push((
                            client.address.clone(),
                            to.clone(),
                            b.clone(),
                        ));

                        let tag = clear_kind(&b).unwrap_or_else(|| {
                            let bytes = STANDARD.decode(&b).unwrap();
                            format!("type:{}", bytes[0])
                        });
                        let mut drops = state.drop_kind.lock().unwrap();
                        if let Some(count) = drops.get_mut(&tag) {
                            if *count > 0 {
                                *count -= 1;
                                continue;
                            }
                        }
                        drop(drops);
                        if state.cut_after_kind.lock().unwrap().as_deref() == Some(tag.as_str()) {
                            *state.cut_after_kind.lock().unwrap() = None;
                            cut_now = true;
                        }
                        outbound.push((client.room.clone(), client.address.clone(), to, b));
                    }
                    Ok(Message::Ping(data)) => {
                        let _ = client.ws.send(Message::Pong(data));
                    }
                    Ok(Message::Close(_)) => {
                        dropped.push(idx);
                        break;
                    }
                    Ok(_) => {}
                    Err(err) if blocked(&err) => break,
                    Err(_) => {
                        dropped.push(idx);
                        break;
                    }
                }
            }
        }

        for idx in dropped.into_iter().rev() {
            let gone = clients.remove(idx);
            let off = json!({ "t": "off", "id": gone.address }).to_string();
            for other in clients.iter_mut().filter(|c| c.room == gone.room) {
                let _ = other.ws.send(Message::Text(off.clone().into()));
            }
        }

        {
            let mut injected = state.inject.lock().unwrap();
            outbound.extend(injected.drain(..));
        }

        for (room, from, to, b) in outbound {
            let mut packet = json!({ "t": "msg", "from": from, "b": b });
            if let Some(target) = &to {
                packet["to"] = target.as_str().into();
            }
            let text = packet.to_string();
            if let Some(target) = to {
                if let Some(dest) = clients
                    .iter_mut()
                    .find(|c| c.room == room && c.address == target)
                {
                    let _ = dest.ws.send(Message::Text(text.into()));
                } else if let Some(src) = clients
                    .iter_mut()
                    .find(|c| c.room == room && c.address == from)
                {
                    let off = json!({ "t": "off", "id": target }).to_string();
                    let _ = src.ws.send(Message::Text(off.into()));
                }
            } else {
                for dest in clients
                    .iter_mut()
                    .filter(|c| c.room == room && c.address != from)
                {
                    let _ = dest.ws.send(Message::Text(text.clone().into()));
                }
            }
        }

        if cut_now {
            clients.clear();
        }
        state.connections.store(clients.len(), Relaxed);
        thread::sleep(Duration::from_millis(2));
    }
}

// ==================== Test Node / Phone Harness ====================

struct Node {
    manager: Arc<PeerManager>,
    identity: lan::Identity,
    server: Arc<lan_http::Server>,
    worker: Option<JoinHandle<()>>,
    lan_enabled: Arc<AtomicBool>,
    _dir: TempDir,
}

impl Node {
    fn new(name: &str, hub: Option<Url>, advertise_loopback: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let identity = lan::load_or_create_identity(dir.path()).unwrap();
        let (server, addr) = lan::start(&identity, "127.0.0.1", 0).unwrap();
        let advertised = if advertise_loopback {
            vec![Ipv4Addr::LOCALHOST]
        } else {
            Vec::new()
        };
        let manager = PeerManager::new(
            dir.path(),
            &identity,
            name.into(),
            addr.port(),
            DeviceSyncSettings {
                enabled: false,
                collections: false,
                ..Default::default()
            },
            Arc::new(NoopFeed),
            false,
            Box::new(move || advertised.clone()),
        )
        .unwrap();
        let store = Arc::new(
            SqliteStore::open_in_state_dir(dir.path())
                .unwrap()
                .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
        );
        manager.members.enable_hub(store);
        manager.add.set_url(hub);

        let runtime = Arc::new(Runtime::new(
            None,
            dir.path().into(),
            3600,
            addr.port(),
            0,
            identity.fingerprint.clone(),
            None,
            String::new(),
        ));
        runtime.load_identity_prefs(Some(name.into()));
        assert!(runtime.peers.set(manager.clone()).is_ok());
        let state = Arc::new(State::load(dir.path()).unwrap());
        let key = LibraryKey::generate();
        let phones = Arc::new(PairedDevices::load(dir.path(), None).unwrap());
        let outbox = Arc::new(crate::outbox::Outbox::open(dir.path()).unwrap());
        manager.set_outbox(&outbox);
        assert!(runtime.outbox.set(outbox.clone()).is_ok());
        runtime.set_paired_devices(phones.clone());
        let lan = lan::Lan::new(state, &key)
            .with_runtime(runtime)
            .with_paired_devices(phones)
            .with_outbox(Some(outbox));
        let lan_enabled = Arc::new(AtomicBool::new(true));
        let enabled_flag = lan_enabled.clone();
        let serving = server.clone();
        let worker = thread::spawn(move || {
            serving.serve(
                Arc::new(move |req: &mut lan_http::Request<'_>| {
                    if !enabled_flag.load(Relaxed) {
                        req.close_after();
                        req.respond_empty(503, &[]);
                        return;
                    }
                    lan.handle(req);
                }),
                Arc::new(|| {}),
            )
        });
        Self {
            manager,
            identity,
            server,
            worker: Some(worker),
            lan_enabled,
            _dir: dir,
        }
    }

    fn addr(&self) -> SocketAddr {
        self.server.addr()
    }

    fn open_card(&self) -> Value {
        serde_json::to_value(self.manager.add.open(&self.manager, true).unwrap()).unwrap()
    }

    fn qr_payload(&self, qr: &str) -> Value {
        let encoded = qr.strip_prefix("cloudwind://pair/").unwrap();
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap()
    }

    fn register_mdns_on(&self, observer: &Node) {
        let marker = self.manager.add.marker();
        observer.manager.discovery.lock().unwrap().nearby.insert(
            self.identity.fingerprint.clone(),
            Nearby {
                id: self.identity.fingerprint.clone(),
                fullname: format!("slipstream-{}.local.", &self.identity.fingerprint[..12]),
                name: self.manager.device().name,
                os: PeerOs::Windows,
                endpoints: vec![self.addr()],
                add: marker,
            },
        );
    }

    fn set_account(&self, permission_id: &str) {
        self.manager
            .members
            .set_account(Some(account_id(permission_id)))
            .unwrap();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.manager.shutdown();
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct FakePhone {
    id: String,
    key: String,
}

impl FakePhone {
    fn new() -> Self {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let public = crate::lan::pem_to_der(&key.public_key_pem()).unwrap();
        Self {
            id: crate::peer::store::hash(&public),
            key: STANDARD.encode(public),
        }
    }

    fn pair_body(&self, offer: &str, name: &str, members: Value, accounts: Value) -> Value {
        json!({
            "pair_token": offer,
            "device_name": name,
            "kind": "phone",
            "os": "android",
            "key": self.key,
            "push": { "v": 1, "fcm_token": "fcm-token-0123456789abcdef", "ticket": "T".repeat(43) },
            "members": members,
            "accounts": accounts,
        })
    }

    fn pair_via_lan(&self, target: &Node, body: &Value) -> (u16, Value) {
        let client = Client::connect(
            target.addr(),
            Some(&target.identity.fingerprint),
            Arc::new(Stop::default()),
        )
        .ok()
        .unwrap();
        let raw = Zeroizing::new(serde_json::to_vec(body).unwrap());
        let reply = client
            .request("POST", "pair", &[], None, PeerBody::Json(&raw), STEP)
            .unwrap();
        let status = reply.status;
        (status, read_json(reply).unwrap_or(Value::Null))
    }

    fn pair_via_hub(
        &self,
        hub_url: &Url,
        meeting: &str,
        offer: &str,
        body: &Value,
    ) -> (u16, Value) {
        let secret = wire::room(meeting);
        let addr = wire::address();
        let scan_key = wire::scan_key(offer);
        let mut meeting_sock = Meeting::open(hub_url, &secret, &addr, || false, None).unwrap();
        let frame = Frame::sealed(
            &addr,
            None,
            2,
            &scan_key,
            &ScanFrame::Pair { body: body.clone() },
        )
        .unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            meeting_sock.send(&frame, end).unwrap();
            let until = end.min(Instant::now() + Duration::from_millis(250));
            while let Ok(Some(reply)) = meeting_sock.receive(until) {
                if reply.to.as_deref() == Some(addr.as_str()) {
                    if let Some(ScanFrame::Paired { status, body }) =
                        reply.read::<ScanFrame>(2, Some(&scan_key))
                    {
                        return (status, body);
                    }
                }
            }
        }
        panic!("phone did not receive paired reply over hub");
    }
}

fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        thread::sleep(Duration::from_millis(15));
    }
}

// ==================== 1. Shared Fixture Verification ====================

#[test]
fn shared_fixture_matches_code_room_payloads_and_qr() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/add_device.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(fixture["v"], 1);

    for case in fixture["codes"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let expected = case["normalized"].as_str();
        let got = wire::code(input);
        assert_eq!(
            got.as_deref().map(String::as_str),
            expected,
            "input={input:?}"
        );
    }

    let meeting = fixture["meeting"].as_str().unwrap();
    let secret = wire::room(meeting);
    assert_eq!(secret.as_str(), fixture["room_secret"].as_str().unwrap());
    assert_eq!(
        format!("{:x}", Sha256::digest(secret.as_bytes())),
        fixture["room"].as_str().unwrap()
    );
    assert_eq!(wire::marker(&secret), fixture["mdns_add"].as_str().unwrap());

    let offer = fixture["offer"].as_str().unwrap();
    let expected_scan_key = STANDARD
        .decode(fixture["scan_seal_key"].as_str().unwrap())
        .unwrap();
    let computed_scan_key =
        crate::peer::pairing::mac(offer.as_bytes(), &[b"slipstream-add/1 seal"]);
    assert_eq!(computed_scan_key.as_slice(), expected_scan_key.as_slice());

    // Type 0: clear JSON padded with spaces to >= 40 bytes
    let clear = &fixture["payloads"]["clear"];
    let clear_frame = Frame::clear("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", None, &Clear::Find).unwrap();
    assert_eq!(clear_frame.b.as_str(), clear["b"].as_str().unwrap());
    assert!(matches!(
        clear_frame.read::<Clear>(0, None),
        Some(Clear::Find)
    ));
    assert!(clear_frame.read::<Clear>(1, None).is_none());

    // Type 1: code-exchange sealed payload
    let c1 = &fixture["payloads"]["code_sealed"];
    let key1 = SealingKey::new(&STANDARD.decode(c1["key"].as_str().unwrap()).unwrap());
    let nonce1: [u8; 12] = STANDARD
        .decode(c1["nonce"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let f1 = Frame::sealed_at(
        c1["from"].as_str().unwrap(),
        c1["to"].as_str(),
        1,
        &key1,
        c1["plain"].as_str().unwrap().as_bytes(),
        nonce1,
    )
    .unwrap();
    assert_eq!(f1.b.as_str(), c1["b"].as_str().unwrap());
    assert!(matches!(
        f1.read::<Secure>(1, Some(&key1)),
        Some(Secure::Refused { error }) if error == "account_conflict"
    ));
    // Tampered recipient / sender / type byte must fail to open.
    let bad_to = Frame {
        from: f1.from.clone(),
        to: Some("dddddddddddddddddddddddddddddddd".into()),
        b: f1.b.clone(),
    };
    assert!(bad_to.read::<Secure>(1, Some(&key1)).is_none());
    assert!(f1.read::<Secure>(2, Some(&key1)).is_none());

    // Type 2: scanned QR broadcast (to = null -> "*") and directed reply
    let scan_key = wire::scan_key(offer);
    for (name, expected_k) in [("scan_broadcast", "pair"), ("scan_reply", "paired")] {
        let c = &fixture["payloads"][name];
        let nonce: [u8; 12] = STANDARD
            .decode(c["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let frame = Frame::sealed_at(
            c["from"].as_str().unwrap(),
            c["to"].as_str(),
            2,
            &scan_key,
            c["plain"].as_str().unwrap().as_bytes(),
            nonce,
        )
        .unwrap();
        assert_eq!(frame.b.as_str(), c["b"].as_str().unwrap());
        let decoded: Value = frame.read(2, Some(&scan_key)).unwrap();
        assert_eq!(decoded["k"], expected_k);
        // Changing `to` from null to a specific address (or vice versa) must fail AAD check.
        let swapped = Frame {
            from: frame.from.clone(),
            to: if frame.to.is_some() {
                None
            } else {
                Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into())
            },
            b: frame.b.clone(),
        };
        assert!(swapped.read::<Value>(2, Some(&scan_key)).is_none());
    }

    // v3 QR encoding matches fixture fields
    let qr = &fixture["qr"];
    let fp_hex = qr["fingerprint"].as_str().unwrap();
    let mut fp = [0u8; 32];
    for i in 0..32 {
        fp[i] = u8::from_str_radix(&fp_hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    let addrs: Vec<String> = qr["addrs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let default_src = crate::runtime::PairingSource {
        lan_port: qr["port"].as_u64().unwrap() as u16,
        fingerprint: fp,
    };
    let generated = default_src.encode_add(
        qr["offer"].as_str().unwrap(),
        qr["name"].as_str().unwrap(),
        &addrs,
        qr["meeting"].as_str().unwrap(),
    );
    let parse_qr = |uri: &str| -> Value {
        let raw = URL_SAFE_NO_PAD
            .decode(uri.strip_prefix("cloudwind://pair/").unwrap())
            .unwrap();
        serde_json::from_slice(&raw).unwrap()
    };
    assert_eq!(parse_qr(&generated), parse_qr(qr["uri"].as_str().unwrap()));

    let custom_src = crate::runtime::PairingSource {
        lan_port: qr["custom_port"].as_u64().unwrap() as u16,
        fingerprint: fp,
    };
    let generated_custom = custom_src.encode_add(
        qr["offer"].as_str().unwrap(),
        qr["name"].as_str().unwrap(),
        &addrs,
        qr["meeting"].as_str().unwrap(),
    );
    assert_eq!(
        parse_qr(&generated_custom),
        parse_qr(qr["custom_port_uri"].as_str().unwrap())
    );
}

// ==================== 2. Computer + Computer (Hub alone, LAN alone, mDNS blocked) ====================

#[test]
fn computer_joins_computer_over_hub_alone_and_over_lan_alone() {
    // A: Hub alone (LAN unreachable: S has no LAN addresses and LAN disabled)
    let hub = StrictHub::start();
    let s = Node::new("Studio PC", Some(hub.url.clone()), false);
    s.lan_enabled.store(false, Relaxed);
    let n = Node::new("Travel Laptop", Some(hub.url.clone()), false);

    let card = s.open_card();
    let code = card["code"].as_str().unwrap();
    wait_for(|| hub.count() == 1);

    // Normalize lowercase + spaces + O/I/L visual lookalikes work too.
    let preview = serde_json::to_value(
        n.manager
            .add
            .enter(&n.manager, &code.to_lowercase(), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(preview["name"], "Studio PC");
    assert_eq!(preview["confirm"], false);
    let (id, off_network) = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s.identity.fingerprint);
    assert!(
        off_network,
        "hub-only join with LAN unreachable must report off_network"
    );

    // One device entry each, one hub key, one group.
    assert_eq!(s.manager.members.list().len(), 2);
    assert_eq!(n.manager.members.list().len(), 2);
    let s_key = s.manager.members.hub_for(&s.identity.fingerprint).unwrap();
    let n_key = n.manager.members.hub_for(&n.identity.fingerprint).unwrap();
    assert_eq!(s_key.name, n_key.name);
    assert_eq!(s_key.key.as_str(), n_key.key.as_str());

    // Hostile-hub privacy check: no clear payload or raw wire frame reveals names, ids, keys, or library text.
    for (_, _, b) in hub.frames() {
        let bytes = STANDARD.decode(&b).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for secret_str in [
            "Studio PC",
            "Travel Laptop",
            s.identity.fingerprint.as_str(),
            n.identity.fingerprint.as_str(),
            s_key.name.as_str(),
            s_key.key.as_str(),
            "collections",
            "items",
        ] {
            assert!(
                !text.contains(secret_str),
                "leaked {secret_str:?} on hub wire"
            );
        }
    }

    s.manager.add.close(&s.manager);
    wait_for(|| hub.count() == 0 && s.manager.add.threads.load(Relaxed) == 0);

    // B: LAN alone (computer build with NO hub address configured!)
    let s_lan = Node::new("Offline PC", None, true);
    let n_lan = Node::new("Offline Laptop", None, true);
    let card = s_lan.open_card();
    assert_eq!(s_lan.manager.add.threads.load(Relaxed), 0);
    assert!(s_lan.manager.add.marker().is_some());
    // Simulate mDNS delivering S's add=<marker> TXT record to N.
    s_lan.register_mdns_on(&n_lan);
    let preview = serde_json::to_value(
        n_lan
            .manager
            .add
            .enter(&n_lan.manager, card["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    let (id, off_network) = n_lan
        .manager
        .add
        .finish(&n_lan.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s_lan.identity.fingerprint);
    assert!(!off_network);
    assert_eq!(
        s_lan.manager.members.hub_name(),
        n_lan.manager.members.hub_name()
    );
    s_lan.manager.add.close(&s_lan.manager);

    // C: mDNS blocked + no hub -> unreachable without address, succeeds with manual address!
    let s_manual = Node::new("Blocked PC", None, true);
    let n_manual = Node::new("Blocked Laptop", None, true);
    let card = s_manual.open_card();
    let err = n_manual
        .manager
        .add
        .enter(&n_manual.manager, card["code"].as_str().unwrap(), None)
        .err()
        .unwrap();
    assert_eq!(err.error, "unreachable");
    let preview = serde_json::to_value(
        n_manual
            .manager
            .add
            .enter(
                &n_manual.manager,
                card["code"].as_str().unwrap(),
                Some(s_manual.addr()),
            )
            .unwrap(),
    )
    .unwrap();
    n_manual
        .manager
        .add
        .finish(&n_manual.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(s_manual.manager.members.list().len(), 2);
    assert_eq!(n_manual.manager.members.list().len(), 2);
}

// ==================== 3. Computer + Phone (Hub alone, LAN alone, lost-reply cross-route) ====================

#[test]
fn phone_joins_through_hub_and_lan_and_cross_route_retry_is_idempotent() {
    let hub = StrictHub::start();
    let s = Node::new("Studio PC", Some(hub.url.clone()), true);
    let card = s.open_card();
    wait_for(|| hub.count() == 1);
    let qr = s.qr_payload(card["qr"].as_str().unwrap());
    let offer = qr["t"].as_str().unwrap();
    let meeting = qr["m"].as_str().unwrap();
    assert_eq!(qr["v"], 3);

    // Phone 1 joins via Hub alone; retrying the exact same scan via LAN returns the identical reply!
    let p1 = FakePhone::new();
    let body1 = p1.pair_body(offer, "Pixel 9", json!([]), json!({}));
    let (status_hub, reply_hub) = p1.pair_via_hub(&hub.url, meeting, offer, &body1);
    assert_eq!(status_hub, 200);
    assert_eq!(reply_hub["member"]["id"], p1.id);
    assert_eq!(reply_hub["push_wake"], 1);
    assert_eq!(reply_hub["push_registered"], true);
    assert!(reply_hub["hub"]["name"].is_string());
    assert_eq!(
        reply_hub["hub"]["name"].as_str(),
        s.manager.members.hub_name().as_deref()
    );

    // Simulate lost Hub reply -> phone retries same request over LAN: gets identical reply, 1 entry!
    let (status_lan, reply_lan) = p1.pair_via_lan(&s, &body1);
    assert_eq!(status_lan, 200);
    assert_eq!(reply_lan["member"]["id"], reply_hub["member"]["id"]);
    assert_eq!(s.manager.members.list().len(), 2);

    // A SECOND phone trying the same QR offer is refused immediately!
    let p2 = FakePhone::new();
    let body2 = p2.pair_body(offer, "Other Phone", json!([]), json!({}));
    let (status_refused_lan, err_lan) = p2.pair_via_lan(&s, &body2);
    assert_eq!(status_refused_lan, 410);
    assert_eq!(err_lan["error"], "offer_closed");
    let (status_refused_hub, err_hub) = p2.pair_via_hub(&hub.url, meeting, offer, &body2);
    assert_eq!(status_refused_hub, 410);
    assert_eq!(err_hub["error"], "offer_closed");

    // Verify no phone details or keys leaked in clear on Hub!
    for (_, _, b) in hub.frames() {
        let bytes = STANDARD.decode(&b).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("Pixel 9"));
        assert!(!text.contains(&p1.id));
        assert!(!text.contains("fcm-token"));
        assert!(!text.contains("collections"));
    }

    // Fresh card -> Phone 2 joins via LAN alone (no Hub), retrying via Hub returns exact same reply!
    let card2 = s.open_card();
    let qr2 = s.qr_payload(card2["qr"].as_str().unwrap());
    let offer2 = qr2["t"].as_str().unwrap();
    let meeting2 = qr2["m"].as_str().unwrap();
    let body2_fresh = p2.pair_body(offer2, "Pixel 8", json!([]), json!({}));
    let (st_lan, r_lan) = p2.pair_via_lan(&s, &body2_fresh);
    assert_eq!(st_lan, 200);
    assert_eq!(r_lan["member"]["id"], p2.id);
    wait_for(|| hub.count() == 1);
    let (st_hub, r_hub) = p2.pair_via_hub(&hub.url, meeting2, offer2, &body2_fresh);
    assert_eq!(st_hub, 200);
    assert_eq!(r_hub["member"]["id"], p2.id);
    assert_eq!(s.manager.members.list().len(), 3);
    s.manager.add.close(&s.manager);
}

// ==================== 4. Lost Answers & Route Dying at Every Step ====================

#[test]
fn lost_answers_at_every_step_and_route_failover_both_ways() {
    // A: Hub drops one reply at find, hi, ok (type:1), and join (type:1) -> retries recover cleanly!
    let hub = StrictHub::start();
    let s = Node::new("Host PC", Some(hub.url.clone()), false);
    let n = Node::new("Joiner PC", Some(hub.url.clone()), false);
    let card = s.open_card();
    wait_for(|| hub.count() == 1);
    hub.drop_once("ready");
    hub.drop_once("hi");
    hub.drop_once("type:1"); // drops first Who

    let preview = serde_json::to_value(
        n.manager
            .add
            .enter(&n.manager, card["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    hub.drop_once("type:1"); // drops first Joined -> N retries Join -> S replays Receipt::Computer!
    let (id, _) = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s.identity.fingerprint);
    assert_eq!(s.manager.members.list().len(), 2);
    assert_eq!(n.manager.members.list().len(), 2);
    s.manager.add.close(&s.manager);

    // B: Hub dies right after Who -> Step 4 (Join) seamlessly fails over to LAN!
    let hub2 = StrictHub::start();
    let s2 = Node::new("Dual PC", Some(hub2.url.clone()), true);
    let n2 = Node::new("Dual Laptop", Some(hub2.url.clone()), true);
    let card2 = s2.open_card();
    wait_for(|| hub2.count() == 1);
    let preview2 = serde_json::to_value(
        n2.manager
            .add
            .enter(&n2.manager, card2["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    // Kill the hub completely before finish()!
    drop(hub2);
    let (id2, off_network2) = n2
        .manager
        .add
        .finish(&n2.manager, preview2["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id2, s2.identity.fingerprint);
    assert!(!off_network2);
    assert_eq!(s2.manager.members.list().len(), 2);
    assert_eq!(n2.manager.members.list().len(), 2);
    s2.manager.add.close(&s2.manager);

    // C: LAN dies right after Who -> Step 4 (Join) seamlessly fails over to Hub!
    let hub3 = StrictHub::start();
    let s3 = Node::new("Failover PC", Some(hub3.url.clone()), true);
    let n3 = Node::new("Failover Laptop", Some(hub3.url.clone()), true);
    let card3 = s3.open_card();
    wait_for(|| hub3.count() == 1);
    // Start explicitly on LAN (manual address), then kill LAN before finish()!
    let preview3 = serde_json::to_value(
        n3.manager
            .add
            .enter(
                &n3.manager,
                card3["code"].as_str().unwrap(),
                Some(s3.addr()),
            )
            .unwrap(),
    )
    .unwrap();
    s3.lan_enabled.store(false, Relaxed);
    let (id3, _) = n3
        .manager
        .add
        .finish(&n3.manager, preview3["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id3, s3.identity.fingerprint);
    assert_eq!(s3.manager.members.list().len(), 2);
    assert_eq!(n3.manager.members.list().len(), 2);
    s3.manager.add.close(&s3.manager);

    // D: Hub dies mid-exchange (after hi) -> enter() falls back to LAN automatically!
    let hub4 = StrictHub::start();
    let s4 = Node::new("MidCut PC", Some(hub4.url.clone()), true);
    let n4 = Node::new("MidCut Laptop", Some(hub4.url.clone()), true);
    let card4 = s4.open_card();
    wait_for(|| hub4.count() == 1);
    s4.register_mdns_on(&n4);
    hub4.cut_after("hi");
    let preview4 = serde_json::to_value(
        n4.manager
            .add
            .enter(&n4.manager, card4["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    let (id4, off_network4) = n4
        .manager
        .add
        .finish(&n4.manager, preview4["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id4, s4.identity.fingerprint);
    assert!(!off_network4);
    s4.manager.add.close(&s4.manager);
}

// ==================== 5. Two Groups Merge, Accounts Conflict, One Signed In ====================

#[test]
fn two_groups_join_different_accounts_refused_and_mixed_sign_in_allowed() {
    let hub = StrictHub::start();
    // Group 1: a + b
    let a = Node::new("Alpha", Some(hub.url.clone()), false);
    let b = Node::new("Beta", Some(hub.url.clone()), false);
    let card_a = a.open_card();
    wait_for(|| hub.count() == 1);
    let p = serde_json::to_value(
        b.manager
            .add
            .enter(&b.manager, card_a["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    b.manager
        .add
        .finish(&b.manager, p["session"].as_str().unwrap())
        .unwrap();
    a.manager.add.close(&a.manager);

    // Group 2: c + d (rotate hub key on c so group 2 has generation 2 > group 1's generation 1!)
    let c = Node::new("Gamma", Some(hub.url.clone()), false);
    let d = Node::new("Delta", Some(hub.url.clone()), false);
    let card_c = c.open_card();
    wait_for(|| hub.count() == 1);
    let p2 = serde_json::to_value(
        d.manager
            .add
            .enter(&d.manager, card_c["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    d.manager
        .add
        .finish(&d.manager, p2["session"].as_str().unwrap())
        .unwrap();
    c.manager.add.close(&c.manager);
    c.manager.members.ensure_hub(true).unwrap();
    let gen2_key = c.manager.members.hub_for(&c.identity.fingerprint).unwrap();
    assert!(gen2_key.name.starts_with("00000002-"));

    // Merge Group 1 (b) into Group 2 (c): must ask confirm with Delta in also_joining!
    let card_c2 = c.open_card();
    wait_for(|| hub.count() == 1);
    let preview = serde_json::to_value(
        b.manager
            .add
            .enter(&b.manager, card_c2["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(preview["confirm"], true);
    assert_eq!(preview["name"], "Gamma");
    assert!(preview["also_joining"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["name"] == "Delta"));
    // Nothing merged before finish()!
    assert_eq!(b.manager.members.list().len(), 2);
    assert_eq!(c.manager.members.list().len(), 2);

    b.manager
        .add
        .finish(&b.manager, preview["session"].as_str().unwrap())
        .unwrap();
    c.manager.add.close(&c.manager);
    assert_eq!(b.manager.members.list().len(), 4);
    assert_eq!(c.manager.members.list().len(), 4);
    assert_eq!(b.manager.members.hub_name(), Some(gen2_key.name.clone()));
    assert_eq!(c.manager.members.hub_name(), Some(gen2_key.name.clone()));

    // Different Google accounts: refused before anything is merged!
    let acc1 = Node::new("Work PC", Some(hub.url.clone()), false);
    let acc2 = Node::new("Personal PC", Some(hub.url.clone()), false);
    acc1.set_account("google-account-work");
    acc2.set_account("google-account-personal");
    let card_w = acc1.open_card();
    wait_for(|| hub.count() == 1);
    let err = acc2
        .manager
        .add
        .enter(&acc2.manager, card_w["code"].as_str().unwrap(), None)
        .err()
        .unwrap();
    assert_eq!(err.error, "account_conflict");
    assert_eq!(acc1.manager.members.list().len(), 1);
    assert_eq!(acc2.manager.members.list().len(), 1);

    // Phone with different Google account is also refused on both LAN and Hub, nothing merged!
    let phone = FakePhone::new();
    let qr_w = acc1.qr_payload(card_w["qr"].as_str().unwrap());
    let conflict_accounts = json!({
        phone.id.clone(): {
            "v": account_id("google-account-personal"),
            "t": format!("01a2922f879a-0001-{}", &phone.id[..16])
        }
    });
    let conflict_body = phone.pair_body(
        qr_w["t"].as_str().unwrap(),
        "Personal Phone",
        json!([]),
        conflict_accounts,
    );
    let (st_hub, err_hub) = phone.pair_via_hub(
        &hub.url,
        qr_w["m"].as_str().unwrap(),
        qr_w["t"].as_str().unwrap(),
        &conflict_body,
    );
    assert_eq!(st_hub, 409);
    assert_eq!(err_hub["error"], "account_conflict");
    let (st_lan, err_lan) = phone.pair_via_lan(&acc1, &conflict_body);
    assert_eq!(st_lan, 409);
    assert_eq!(err_lan["error"], "account_conflict");
    assert_eq!(acc1.manager.members.list().len(), 1);

    // One signed in to Google (acc1) and one signed out (guest): allowed!
    let guest = Node::new("Guest PC", Some(hub.url.clone()), false);
    let preview_g = serde_json::to_value(
        guest
            .manager
            .add
            .enter(&guest.manager, card_w["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    let (id_g, off_net_g) = guest
        .manager
        .add
        .finish(&guest.manager, preview_g["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id_g, acc1.identity.fingerprint);
    assert!(off_net_g);
    assert!(!guest.manager.members.cloud_with(&acc1.identity.fingerprint));
    assert_eq!(
        guest.manager.members.group_account(),
        Some(account_id("google-account-work"))
    );
    acc1.manager.add.close(&acc1.manager);

    // Signed-out computer in a group on Account 1 vs computer on Account 2: still refused!
    let card_g = guest.open_card();
    wait_for(|| hub.count() == 1);
    let err2 = acc2
        .manager
        .add
        .enter(&acc2.manager, card_g["code"].as_str().unwrap(), None)
        .err()
        .unwrap();
    assert_eq!(err2.error, "account_conflict");
    assert_eq!(guest.manager.members.list().len(), 2);
    assert_eq!(acc2.manager.members.list().len(), 1);
    guest.manager.add.close(&guest.manager);
}

// ==================== 6. Five Wrong Tries, Closed Card, Old Code/QR, Hostile Hub ====================

#[test]
fn five_wrong_tries_replace_code_and_closed_card_or_hostile_attacker_refused() {
    let hub = StrictHub::start();
    let s = Node::new("Studio PC", Some(hub.url.clone()), true);
    let n = Node::new("Laptop", Some(hub.url.clone()), true);
    let card1 = s.open_card();
    let code1 = card1["code"].as_str().unwrap().to_owned();
    let qr1 = s.qr_payload(card1["qr"].as_str().unwrap());
    wait_for(|| hub.count() == 1);

    // Construct a wrong code with the SAME meeting point M (first 4 chars) so it reaches S.
    let wrong_code = format!(
        "{}-{}",
        &code1[..4],
        if &code1[5..] == "AAAA" {
            "BBBB"
        } else {
            "AAAA"
        }
    );

    // Single typo on a card reachable on BOTH Hub and LAN must count as ONLY 1 wrong try!
    s.register_mdns_on(&n);
    let err = n
        .manager
        .add
        .enter(&n.manager, &wrong_code, None)
        .err()
        .unwrap();
    assert_eq!(err.error, "wrong_code");
    assert_eq!(
        s.manager.add.host.lock().unwrap().as_ref().unwrap().wrong,
        1
    );

    // 4 more wrong tries (total 5) must replace the code, QR offer, and meeting point!
    for _ in 0..4 {
        let err = n
            .manager
            .add
            .enter(&n.manager, &wrong_code, Some(s.addr()))
            .err()
            .unwrap();
        assert_eq!(err.error, "wrong_code");
    }
    let card2 = serde_json::to_value(s.manager.add.status(&s.manager).unwrap()).unwrap();
    let code2 = card2["code"].as_str().unwrap().to_owned();
    assert_ne!(code1, code2, "five wrong tries must replace the code");

    // Old code and old QR are refused!
    let old_err = n
        .manager
        .add
        .enter(&n.manager, &code1, Some(s.addr()))
        .err()
        .unwrap();
    assert_eq!(old_err.error, "wrong_code");
    let phone = FakePhone::new();
    let old_body = phone.pair_body(
        qr1["t"].as_str().unwrap(),
        "Old Phone",
        json!([]),
        json!({}),
    );
    let (old_st, old_qr_err) = phone.pair_via_lan(&s, &old_body);
    assert_eq!(old_st, 410);
    assert_eq!(old_qr_err["error"], "offer_closed");

    // Hostile attacker knowing M injects bogus frames, forged type-1/type-2, unknown k: all ignored!
    let m2 = &code2[..4];
    let secret2 = wire::room(m2);
    let s_addr = s
        .manager
        .add
        .host
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .address
        .clone();
    let bogus_key = SealingKey::new(&[0x55; 32]);
    let attacker = wire::address();
    let unknown_clear =
        Frame::clear(&attacker, Some(&s_addr), &json!({"k":"unknown_future"})).unwrap();
    let forged_type1 = Frame::sealed(
        &attacker,
        Some(&s_addr),
        1,
        &bogus_key,
        &json!({"k":"join"}),
    )
    .unwrap();
    let forged_type2 = Frame::sealed(
        &attacker,
        None,
        2,
        &bogus_key,
        &json!({"k":"pair","body":{}}),
    )
    .unwrap();
    hub.inject(&secret2, &attacker, Some(&s_addr), &unknown_clear.b);
    hub.inject(&secret2, &attacker, Some(&s_addr), &forged_type1.b);
    hub.inject(&secret2, &attacker, None, &forged_type2.b);
    thread::sleep(Duration::from_millis(80));
    assert_eq!(s.manager.members.list().len(), 1);

    // Card closing in the middle (after Who, before Join) returns offer_closed!
    wait_for(|| hub.count() == 1);
    let preview =
        serde_json::to_value(n.manager.add.enter(&n.manager, &code2, None).unwrap()).unwrap();
    s.manager.add.close(&s.manager);
    let mid_err = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .err()
        .unwrap();
    assert_eq!(mid_err.error, "offer_closed");
    assert_eq!(s.manager.members.list().len(), 1);
    assert_eq!(n.manager.members.list().len(), 1);

    // Closed card refuses LAN /add and /pair with 410 offer_closed!
    let closed_lan = n
        .manager
        .add
        .enter(&n.manager, &code2, Some(s.addr()))
        .err()
        .unwrap();
    assert_eq!(closed_lan.error, "offer_closed");
    let qr2 = s.qr_payload(card2["qr"].as_str().unwrap());
    let (closed_st, closed_body) = phone.pair_via_lan(
        &s,
        &phone.pair_body(
            qr2["t"].as_str().unwrap(),
            "Late Phone",
            json!([]),
            json!({}),
        ),
    );
    assert_eq!(closed_st, 410);
    assert_eq!(closed_body["error"], "offer_closed");
}

// ==================== 7. Two Cards Open With the Same First 4 Characters (M) ====================

#[test]
fn two_cards_open_with_same_meeting_point_m_pick_the_matching_one() {
    let hub = StrictHub::start();
    let s1 = Node::new("Card One", Some(hub.url.clone()), false);
    let s2 = Node::new("Card Two", Some(hub.url.clone()), false);
    let n = Node::new("Joiner", Some(hub.url.clone()), false);

    // Open both, then pin both to the exact same M ("K7MP") with distinct second halves!
    let _ = s1.open_card();
    let _ = s2.open_card();
    wait_for(|| hub.count() == 2);
    {
        let mut h1 = s1.manager.add.host.lock().unwrap();
        let c1 = h1.as_mut().unwrap();
        c1.code = Zeroizing::new("K7MP4XQ2".into());
        c1.secret = wire::room("K7MP");
        c1.address = wire::address();
    }
    s1.manager.add.wake_host();
    {
        let mut h2 = s2.manager.add.host.lock().unwrap();
        let c2 = h2.as_mut().unwrap();
        c2.code = Zeroizing::new("K7MP9ABC".into());
        c2.secret = wire::room("K7MP");
        c2.address = wire::address();
    }
    s2.manager.add.wake_host();
    // Wait for both host_loops to reconnect into the K7MP room.
    thread::sleep(Duration::from_millis(120));
    wait_for(|| hub.count() == 2);

    let preview =
        serde_json::to_value(n.manager.add.enter(&n.manager, "K7MP-9ABC", None).unwrap()).unwrap();
    assert_eq!(preview["name"], "Card Two");
    let (id, _) = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s2.identity.fingerprint);
    assert_eq!(s2.manager.members.list().len(), 2);
    assert_eq!(s1.manager.members.list().len(), 1);
    s1.manager.add.close(&s1.manager);
    s2.manager.add.close(&s2.manager);
}

// ==================== 8. Wrong Clocks ====================

#[test]
fn wrong_clocks_still_join_cleanly() {
    let hub = StrictHub::start();
    let s = Node::new("Fast Clock PC", Some(hub.url.clone()), false);
    let n = Node::new("Slow Clock PC", Some(hub.url.clone()), false);
    // Simulate a future-dated HLC stamp (+2 hours) and skewed hub `hello.now` (2026 vs local).
    // Even with wrong wall clocks on both computers, SPAKE2 + HLC join cleanly.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let ahead_stamp = format!(
        "{:012x}-0001-{}",
        now_ms + 7_200_000,
        &s.identity.fingerprint[..16]
    );
    let skewed_accounts: crate::peer::members::Accounts = serde_json::from_value(json!({
        &s.identity.fingerprint: {
            "v": account_id("same-acct"),
            "t": ahead_stamp,
        }
    }))
    .unwrap();
    assert!(s.manager.members.merge_accounts(skewed_accounts).is_ok());
    s.set_account("same-acct");
    n.set_account("same-acct");
    let card = s.open_card();
    wait_for(|| hub.count() == 1);
    let preview = serde_json::to_value(
        n.manager
            .add
            .enter(&n.manager, card["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    let (id, off_network) = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s.identity.fingerprint);
    assert!(
        !off_network,
        "both signed in to same Google account -> no Wi-Fi-only warning"
    );
    assert_eq!(s.manager.members.list().len(), 2);
    assert_eq!(n.manager.members.list().len(), 2);
    s.manager.add.close(&s.manager);
}

#[test]
fn typed_codes_stop_after_fifteen_wrong_tries_until_reopened() {
    let s = Node::new("Studio PC", None, true);
    let n = Node::new("Laptop", None, true);
    let mut card = s.open_card();
    let enter = |code: &str| n.manager.add.enter(&n.manager, code, Some(s.addr()));
    for _ in 0..ATTEMPTS_WHILE_OPEN {
        let code = card["code"].as_str().unwrap();
        let last = if &code[5..] == "AAAA" { "BBBB" } else { "AAAA" };
        let error = enter(&format!("{}-{last}", &code[..4])).err().unwrap();
        assert_eq!(error.error, "wrong_code");
        card = serde_json::to_value(s.manager.add.open(&s.manager, false).unwrap()).unwrap();
    }
    // Now even the right code is refused, as if the card were closed. Its QR code still works.
    let error = enter(card["code"].as_str().unwrap()).err().unwrap();
    assert_eq!(error.error, "offer_closed");
    let phone = FakePhone::new();
    let qr = s.qr_payload(card["qr"].as_str().unwrap());
    let body = phone.pair_body(qr["t"].as_str().unwrap(), "Phone", json!([]), json!({}));
    assert_eq!(phone.pair_via_lan(&s, &body).0, 200);

    let card = s.open_card();
    assert!(enter(card["code"].as_str().unwrap()).is_ok());
}

// ==================== 9. Closed Card Leaves Zero Resources & 15s Lease Auto-Closes ====================

#[test]
fn closed_card_leaves_no_connection_thread_timer_or_mdns_field() {
    let hub = StrictHub::start();
    let s = Node::new("Quiet PC", Some(hub.url.clone()), true);

    // Before opening: zero resources!
    assert!(!s.manager.add.active());
    assert!(s.manager.add.marker().is_none());
    assert!(s.manager.add.next_deadline().is_none());
    assert_eq!(s.manager.add.threads.load(Relaxed), 0);
    assert_eq!(hub.count(), 0);

    // Open card -> thread, hub connection, mDNS marker, deadline all active.
    let card = s.open_card();
    assert!(s.manager.add.active());
    assert!(s.manager.add.marker().is_some());
    assert!(s.manager.add.next_deadline().is_some());
    wait_for(|| hub.count() == 1 && s.manager.add.threads.load(Relaxed) == 1);
    // Debug formatting of Frame never leaks secrets.
    let f = Frame::clear(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        None,
        &Clear::Hi {
            msg: card["code"].as_str().unwrap().into(),
        },
    )
    .unwrap();
    assert!(!format!("{f:?}").contains(card["code"].as_str().unwrap()));

    // Close card -> all resources gone immediately!
    s.manager.add.close(&s.manager);
    assert!(!s.manager.add.active());
    assert!(s.manager.add.marker().is_none());
    assert!(s.manager.add.next_deadline().is_none());
    wait_for(|| hub.count() == 0 && s.manager.add.threads.load(Relaxed) == 0);

    // Reopen and expire the 15-second poll lease (simulating window closed without /close).
    let _ = s.open_card();
    wait_for(|| hub.count() == 1 && s.manager.add.threads.load(Relaxed) == 1);
    {
        let mut host = s.manager.add.host.lock().unwrap();
        host.as_mut().unwrap().lease_until = Instant::now() - Duration::from_secs(1);
    }
    s.manager.add.tick(&s.manager);
    assert!(!s.manager.add.active());
    assert!(s.manager.add.marker().is_none());
    assert!(s.manager.add.next_deadline().is_none());
    wait_for(|| hub.count() == 0 && s.manager.add.threads.load(Relaxed) == 0);
}

// ==================== 10. Real hub/src/ Worker Integration Test (via Node) ====================

/// Zero-dependency RFC 6455 WebSocket adapter running the real `hub/src/handler.js` +
/// `hub/src/room-state.js` directly in Node so we verify wire compatibility against the
/// unmodified Cloudflare Worker source.
const REAL_HUB_BRIDGE: &str = r#"
import http from "node:http";
import crypto from "node:crypto";
import { createHandler } from "./src/handler.js";
import { RoomState } from "./src/room-state.js";

class WsAdapter {
  constructor(socket) {
    this.socket = socket;
    this.attachment = null;
    this.closed = false;
  }
  serializeAttachment(v) { this.attachment = JSON.parse(JSON.stringify(v)); }
  deserializeAttachment() { return this.attachment ? JSON.parse(JSON.stringify(this.attachment)) : null; }
  send(data) {
    if (this.closed) throw new Error("closed");
    const isStr = typeof data === "string";
    const payload = isStr ? Buffer.from(data, "utf8") : Buffer.from(data);
    this._writeFrame(isStr ? 0x1 : 0x2, payload);
  }
  close(code = 1000, reason = "") {
    if (this.closed) return;
    this.closed = true;
    const r = Buffer.from(reason, "utf8");
    const payload = Buffer.alloc(2 + r.length);
    payload.writeUInt16BE(code, 0);
    r.copy(payload, 2);
    try { this._writeFrame(0x8, payload); } catch {}
    try { this.socket.end(); } catch {}
  }
  pong(payload) {
    if (!this.closed) try { this._writeFrame(0xA, payload); } catch {}
  }
  _writeFrame(opcode, payload) {
    const len = payload.length;
    let hdr;
    if (len < 126) {
      hdr = Buffer.from([0x80 | opcode, len]);
    } else if (len < 65536) {
      hdr = Buffer.alloc(4);
      hdr[0] = 0x80 | opcode; hdr[1] = 126; hdr.writeUInt16BE(len, 2);
    } else {
      hdr = Buffer.alloc(10);
      hdr[0] = 0x80 | opcode; hdr[1] = 127; hdr.writeBigUInt64BE(BigInt(len), 2);
    }
    this.socket.write(Buffer.concat([hdr, payload]));
  }
}

class LocalRoom {
  constructor() {
    this.sockets = new Map();
    const ctx = {
      acceptWebSocket: (ws, tags = []) => this.sockets.set(ws, new Set(tags)),
      getWebSockets: (tag) => {
        const out = [];
        for (const [ws, tags] of this.sockets) if (!tag || tags.has(tag)) out.push(ws);
        return out;
      },
    };
    this.state = new RoomState(ctx, {
      createPair: () => [null, this._pendingServer],
      upgradeResponse: () => new Response(null, { status: 200 }),
    });
  }
  async attach(req, ws) {
    this._pendingServer = ws;
    const res = await this.state.fetch(req);
    this._pendingServer = null;
    return res;
  }
}

const rooms = new Map();
const env = {
  ROOM: {
    idFromName: (name) => name,
    get: (id) => {
      if (!rooms.has(id)) rooms.set(id, new LocalRoom());
      const room = rooms.get(id);
      return { fetch: (req) => room.attach(req, env._pendingWs) };
    },
  },
};
const handle = createHandler();

const server = http.createServer(async (req, res) => {
  const url = `http://127.0.0.1:${server.address().port}${req.url}`;
  const response = await handle(new Request(url, { method: req.method, headers: req.headers }), env);
  res.writeHead(response.status, Object.fromEntries(response.headers));
  res.end(Buffer.from(await response.arrayBuffer()));
});

server.on("upgrade", async (req, socket) => {
  const key = req.headers["sec-websocket-key"];
  const accept = crypto.createHash("sha1").update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  const ws = new WsAdapter(socket);
  env._pendingWs = ws;
  const url = `http://localhost:${server.address().port}${req.url}`;
  let response;
  try {
    // Write 101 headers right before RoomState.fetch sends hello!
    const headers = new Headers();
    for (const [k, v] of Object.entries(req.headers)) if (typeof v === "string") headers.set(k, v);
    const queued = [];
    const origSend = ws.send.bind(ws);
    ws.send = (d) => queued.push(d);
    response = await handle(new Request(url, { method: "GET", headers }), env);
    ws.send = origSend;
    if (response.status !== 200) {
      socket.write(`HTTP/1.1 ${response.status} Error\r\nConnection: close\r\n\r\n`);
      socket.destroy();
      return;
    }
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`
    );
    for (const msg of queued) ws.send(msg);
  } finally {
    env._pendingWs = null;
  }

  let room = null;
  for (const r of rooms.values()) if (r.sockets.has(ws)) { room = r; break; }
  let buf = Buffer.alloc(0);
  socket.on("data", async (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length >= 2) {
      const opcode = buf[0] & 0x0f;
      const masked = (buf[1] & 0x80) !== 0;
      let len = buf[1] & 0x7f;
      let off = 2;
      if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
      else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
      const maskLen = masked ? 4 : 0;
      if (buf.length < off + maskLen + len) return;
      const mask = masked ? buf.subarray(off, off + 4) : null;
      const payload = Buffer.from(buf.subarray(off + maskLen, off + maskLen + len));
      buf = buf.subarray(off + maskLen + len);
      if (mask) for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
      if (opcode === 0x1) await room.state.webSocketMessage(ws, payload.toString("utf8"));
      else if (opcode === 0x2) await room.state.webSocketMessage(ws, payload);
      else if (opcode === 0x9) ws.pong(payload);
      else if (opcode === 0x8) {
        const code = payload.length >= 2 ? payload.readUInt16BE(0) : 1000;
        await room.state.webSocketClose(ws, code, "");
        room.sockets.delete(ws);
        socket.end();
      }
    }
  });
  socket.on("close", async () => {
    if (room && room.sockets.has(ws)) {
      await room.state.webSocketClose(ws, 1006, "");
      room.sockets.delete(ws);
    }
  });
});

server.listen(0, "127.0.0.1", () => {
  console.log(`READY ${server.address().port}`);
});
"#;

struct RealHubProc(Child);
impl Drop for RealHubProc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_hub_worker_code_runs_computer_and_phone_enrollment() {
    let hub_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hub");
    let Ok(mut child) = Command::new("node")
        .arg("--input-type=module")
        .current_dir(&hub_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    else {
        return; // Node not installed in this environment.
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(REAL_HUB_BRIDGE.as_bytes())
        .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    use std::io::BufRead as _;
    stdout.read_line(&mut line).unwrap();
    let port: u16 = line
        .trim()
        .strip_prefix("READY ")
        .expect("hub bridge did not print READY")
        .parse()
        .unwrap();
    let _guard = RealHubProc(child);
    let url = resolve_url(Some(&format!("http://localhost:{port}"))).unwrap();

    // Computer + computer through real hub/src/handler.js + room-state.js!
    let s = Node::new("RealHub PC", Some(url.clone()), false);
    let n = Node::new("RealHub Laptop", Some(url.clone()), false);
    let card = s.open_card();
    thread::sleep(Duration::from_millis(120));
    let preview = serde_json::to_value(
        n.manager
            .add
            .enter(&n.manager, card["code"].as_str().unwrap(), None)
            .unwrap(),
    )
    .unwrap();
    let (id, _) = n
        .manager
        .add
        .finish(&n.manager, preview["session"].as_str().unwrap())
        .unwrap();
    assert_eq!(id, s.identity.fingerprint);
    assert_eq!(s.manager.members.list().len(), 2);
    assert_eq!(n.manager.members.list().len(), 2);
    assert_eq!(s.manager.members.hub_name(), n.manager.members.hub_name());

    // Phone + computer through real hub/src/handler.js + room-state.js!
    let card2 = s.open_card();
    thread::sleep(Duration::from_millis(120));
    let qr2 = s.qr_payload(card2["qr"].as_str().unwrap());
    let phone = FakePhone::new();
    let body = phone.pair_body(
        qr2["t"].as_str().unwrap(),
        "RealHub Phone",
        json!([]),
        json!({}),
    );
    let (status, reply) = phone.pair_via_hub(
        &url,
        qr2["m"].as_str().unwrap(),
        qr2["t"].as_str().unwrap(),
        &body,
    );
    assert_eq!(status, 200);
    assert_eq!(reply["member"]["id"], phone.id);
    assert_eq!(s.manager.members.list().len(), 3);
    s.manager.add.close(&s.manager);
}
