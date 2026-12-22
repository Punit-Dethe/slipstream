use super::*;
use crate::{lan, lan_http, paired_devices::PairedDevices, runtime::Runtime, state::State};
use cloudwind_core::LibraryKey;
use serde_json::{json, Value};
use std::sync::atomic::AtomicUsize;
use tempfile::TempDir;
use zeroize::Zeroizing;

use crate::peer::{
    discovery::Nearby,
    pairing::{self, Confirm, Failure, Started, TTL},
};

struct Agent {
    manager: Arc<PeerManager>,
    identity: lan::Identity,
    server: Arc<lan_http::Server>,
    worker: Option<JoinHandle<()>>,
    lost_confirm: Arc<Mutex<Option<Confirm>>>,
    phones: Arc<PairedDevices>,
    outbox: Arc<crate::outbox::Outbox>,
    _dir: Arc<TempDir>,
}

impl Agent {
    fn new(name: &str, enabled: bool) -> Self {
        Self::with_dir(
            Arc::new(TempDir::new().unwrap()),
            "127.0.0.1",
            name,
            enabled,
            false,
            None,
        )
    }

    fn with_dir(
        dir: Arc<TempDir>,
        bind: &str,
        name: &str,
        enabled: bool,
        lose_reply: bool,
        presented_identity: Option<&lan::Identity>,
    ) -> Self {
        Self::with_feed(
            dir,
            bind,
            name,
            enabled,
            lose_reply,
            presented_identity,
            Arc::new(NoopFeed),
        )
    }

    fn with_feed(
        dir: Arc<TempDir>,
        bind: &str,
        name: &str,
        enabled: bool,
        lose_reply: bool,
        presented_identity: Option<&lan::Identity>,
        feed: Arc<dyn PeerFeed>,
    ) -> Self {
        let identity = lan::load_or_create_identity(dir.path()).unwrap();
        let (server, addr) = lan::start(presented_identity.unwrap_or(&identity), bind, 0).unwrap();
        let manager = PeerManager::new(
            dir.path(),
            &identity,
            name.into(),
            addr.port(),
            DeviceSyncSettings {
                enabled,
                collections: enabled,
                ..Default::default()
            },
            feed.clone(),
            false,
            Box::new(move || match addr {
                SocketAddr::V4(addr) => vec![*addr.ip()],
                _ => Vec::new(),
            }),
        )
        .unwrap();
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
            .with_runtime(runtime.clone())
            .with_paired_devices(phones.clone())
            .with_outbox(Some(outbox.clone()));
        let serving = server.clone();
        let acceptor = manager.clone();
        let lost = AtomicBool::new(false);
        let lost_confirm = Arc::new(Mutex::new(None));
        let capture = lost_confirm.clone();
        let worker = thread::spawn(move || {
            serving.serve(
                Arc::new(move |req: &mut lan_http::Request<'_>| {
                    if lose_reply
                        && req.path.ends_with("/pair/confirm")
                        && !lost.swap(true, Ordering::AcqRel)
                    {
                        let confirm: Confirm = serde_json::from_reader(&mut *req).unwrap();
                        *capture.lock().unwrap() = Some(confirm.clone());
                        acceptor
                            .pairing
                            .lock()
                            .unwrap()
                            .confirm(confirm, &acceptor.members)
                            .unwrap();
                        req.close_after();
                        req.respond_empty(503, &[]);
                    } else {
                        lan.handle(req);
                    }
                }),
                Arc::new(|| {}),
            )
        });
        Self {
            manager,
            identity,
            server,
            worker: Some(worker),
            lost_confirm,
            phones,
            outbox,
            _dir: dir,
        }
    }

    fn address(&self) -> SocketAddr {
        self.server.addr()
    }

    fn start(&self, peer: &Self, pinned: bool) -> Result<Started, Failure> {
        pairing::start_outgoing(
            &self.manager.pairing,
            &[peer.address()],
            pinned.then_some(peer.identity.fingerprint.as_str()),
            &self.manager.device(),
            self.address().port(),
            &self.manager.members.key.key,
        )
    }

    fn code(&self) -> Zeroizing<String> {
        self.manager
            .pairing
            .lock()
            .unwrap()
            .incoming()
            .unwrap()
            .code
    }

    fn submit(&self, started: &Started, code: &str) -> Result<Record, Failure> {
        pairing::submit_code(
            &self.manager.pairing,
            &self.manager.members,
            &started.session,
            code,
        )?;
        let id = pairing::finish_join(
            &self.manager.pairing,
            &self.manager.members,
            &started.session,
        )?;
        self.manager.membership_changed(None).unwrap();
        Ok(self.manager.store.get(&id).unwrap())
    }

    fn pair(&self, peer: &Self) -> Record {
        let started = self.start(peer, true).unwrap();
        self.submit(&started, &peer.code())
            .unwrap_or_else(|err| panic!("{}", err.error))
    }

    fn client(&self) -> Client {
        Client::connect(
            self.address(),
            Some(&self.identity.fingerprint),
            Arc::new(Stop::default()),
        )
        .ok()
        .unwrap()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.manager.shutdown();
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

fn wait_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !condition() {
        assert!(Instant::now() < deadline, "peer condition timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn pairing_hello_permissions_and_revocation_over_tls() {
    let a = Agent::new("First", false);
    let b = Agent::new("Second", false);
    let callbacks = Arc::new(AtomicUsize::new(0));
    b.manager.set_incoming_pair_hook({
        let callbacks = callbacks.clone();
        move |_| {
            callbacks.fetch_add(1, Ordering::Relaxed);
        }
    });
    let peer = a.pair(&b);
    assert_eq!(callbacks.load(Ordering::Relaxed), 3);

    b.manager
        .preferences("Updated".into(), DeviceSyncSettings::default());
    b.manager
        .permissions(
            &a.identity.fingerprint,
            Some(false),
            Some(true),
            Some(false),
        )
        .unwrap();
    let client = b.client();
    let (token, _) = client.session(&a.manager.members).unwrap();
    let hello = serde_json::to_vec(&a.manager.hello(&peer)).unwrap();
    let reply = client
        .request(
            "POST",
            "peer/hello",
            &[],
            Some(&token),
            PeerBody::Json(&hello),
            CONTROL_IDLE,
        )
        .unwrap();
    let status: Hello = serde_json::from_reader(reply.body).unwrap();
    assert!(status.accepts);
    assert!(!status.sends);
    assert!(!status.collections);
    assert_eq!(status.name, "Updated");

    assert!(b.manager.remove_member(&a.identity.fingerprint).unwrap());
    let raw = client
        .request(
            "POST",
            "peer/hello",
            &[],
            Some(&token),
            PeerBody::Json(&hello),
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(raw.status, 401);
    let error: Value = serde_json::from_reader(raw.body).unwrap();
    assert_eq!(error["error"], "removed");
}

#[test]
fn pairing_wrong_code_exhaustion_lockout_and_expiry() {
    let a = Agent::new("First", false);
    let b = Agent::new("Second", false);
    for _ in 0..2 {
        let started = a.start(&b, true).unwrap();
        let code = b.code();
        let wrong = if code.as_str() == "111111" {
            "111112"
        } else {
            "111111"
        };
        for left in (0..5).rev() {
            let failure = a.submit(&started, wrong).err().unwrap();
            assert_eq!(failure.error, "wrong_code");
            assert_eq!(failure.attempts_left, Some(left));
        }
        assert_eq!(a.submit(&started, &code).err().unwrap().error, "expired");
        assert!(b.manager.store.is_empty());
    }
    assert_eq!(a.start(&b, true).err().unwrap().error, "pairing_locked");
    b.manager.keep_browsing();
    let started = a.start(&b, true).unwrap();
    b.manager
        .pairing
        .lock()
        .unwrap()
        .expire(Instant::now() + TTL);
    assert_eq!(a.submit(&started, "000000").err().unwrap().error, "expired");
}

#[test]
fn lost_confirm_is_idempotent_and_replay_cannot_pair_again() {
    let a = Agent::new("First", false);
    let b = Agent::with_dir(
        Arc::new(TempDir::new().unwrap()),
        "127.0.0.1",
        "Second",
        false,
        true,
        None,
    );
    let started = a.start(&b, false).unwrap();
    let code = b.code();
    assert_eq!(
        a.submit(&started, &code).err().unwrap().error,
        "unreachable"
    );
    assert!(b.manager.store.is_empty());
    assert!(a.manager.store.is_empty());
    a.submit(&started, &code).ok().unwrap();
    assert!(b
        .manager
        .members
        .get(&a.identity.fingerprint)
        .unwrap()
        .live());
    let request = Zeroizing::new(
        serde_json::to_vec(b.lost_confirm.lock().unwrap().as_ref().unwrap()).unwrap(),
    );
    let client = b.client();
    let result = client
        .request(
            "POST",
            "peer/pair/confirm",
            &[],
            None,
            PeerBody::Json(&request),
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(result.status, 200);
    drop(result);
    b.manager.remove_member(&a.identity.fingerprint).unwrap();
    let result = client
        .request(
            "POST",
            "peer/pair/confirm",
            &[],
            None,
            PeerBody::Json(&request),
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(result.status, 410);
    assert!(b.manager.store.is_empty());
    let wrong = json!({ "session": started.session, "mac": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" });
    let body = serde_json::to_vec(&wrong).unwrap();
    let result = client
        .request(
            "POST",
            "peer/pair/confirm",
            &[],
            None,
            PeerBody::Json(&body),
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(result.status, 410);
    assert!(b.manager.store.is_empty());
}

#[test]
fn tls_and_pake_reject_a_different_presented_certificate() {
    let a = Agent::new("First", false);
    let wrong_cert_dir = TempDir::new().unwrap();
    let wrong_cert = lan::load_or_create_identity(wrong_cert_dir.path()).unwrap();
    let b = Agent::with_dir(
        Arc::new(TempDir::new().unwrap()),
        "127.0.0.1",
        "Second",
        false,
        false,
        Some(&wrong_cert),
    );
    assert!(matches!(
        Client::connect(
            b.address(),
            Some(&b.identity.fingerprint),
            Arc::new(Stop::default())
        ),
        Err(PeerError::NeedsPairing)
    ));
    let started = a.start(&b, false).unwrap();
    let result = a.submit(&started, &b.code()).err().unwrap();
    assert_eq!(result.error, "wrong_code");
    assert!(a.manager.store.is_empty());
    assert!(b.manager.store.is_empty());
}

#[test]
fn reconnects_after_peer_restarts_at_new_endpoint() {
    let a = Agent::new("First", true);
    let b = Agent::new("Second", false);
    let peer = a.pair(&b);
    let old = b.address();
    let dir = b._dir.clone();
    wait_until(|| a.manager.entries.lock().unwrap()[&peer.id].state == PeerState::Connected);
    drop(b);

    // macOS has only 127.0.0.1 on loopback; there just the port changes.
    let ip = Ipv4Addr::new(127, 0, 0, if cfg!(target_os = "macos") { 1 } else { 2 });
    let restarted = Agent::with_dir(dir, &ip.to_string(), "Restarted", false, false, None);
    assert_ne!(restarted.address(), old);
    a.manager.discovery.lock().unwrap().nearby.insert(
        peer.id.clone(),
        Nearby {
            id: peer.id.clone(),
            fullname: "test".into(),
            name: "Restarted".into(),
            os: peer.os,
            endpoints: vec![restarted.address()],
        },
    );
    a.manager.wake_link(&peer.id, true);
    wait_until(|| {
        a.manager.store.get(&peer.id).is_some_and(|record| {
            record.port == restarted.address().port() && record.addresses.first() == Some(&ip)
        }) && a.manager.entries.lock().unwrap()[&peer.id].state == PeerState::Connected
    });
}

#[test]
fn local_routing_persists_settings_and_rejects_foreign_origin() {
    let agent = Agent::new("First", false);
    let config = agent._dir.path().join("agent.json");
    crate::ensure_default_config(&config).unwrap();
    let runtime = Arc::new(Runtime::new(
        Some(config.clone()),
        agent._dir.path().into(),
        3600,
        agent.address().port(),
        0,
        agent.identity.fingerprint.clone(),
        None,
        String::new(),
    ));
    assert!(runtime.peers.set(agent.manager.clone()).is_ok());
    let server = crate::web::start(0).unwrap();
    let address = server.addr();
    let drops = Arc::new(crate::drops::DropStore::load(agent._dir.path()).unwrap());
    let worker = {
        let rt = runtime.clone();
        let srv = server.clone();
        thread::spawn(move || crate::web::serve(rt, drops, srv))
    };
    let base = format!("http://{address}/api/peers");
    let json: Value = ureq::post(&format!("{base}/settings"))
        .send_json(json!({"enabled": false, "collections": false, "max_file_mb": 20}))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(json["enabled"], false);
    assert_eq!(json["collections"], false);
    let (loaded, _) = crate::load(&config).unwrap();
    assert_eq!(loaded.shelf.device_sync.max_file_mb, 20);
    assert!(!loaded.shelf.device_sync.collections);
    let status = ureq::get(&base)
        .set("Origin", "https://example.invalid")
        .call()
        .unwrap_err();
    assert!(matches!(status, ureq::Error::Status(403, _)));
    let status: Value = ureq::get(&base).call().unwrap().into_json().unwrap();
    assert_eq!(status["discovery"], "unavailable");
    runtime.request_shutdown();
    server.unblock();
    worker.join().unwrap();
}

#[test]
fn state_backoff_and_endpoint_order() {
    assert_eq!(
        next_state(false, AttemptState::Connected, true),
        PeerState::Paused
    );
    assert_eq!(
        next_state(true, AttemptState::Connecting, false),
        PeerState::Connecting
    );
    assert_eq!(
        next_state(true, AttemptState::Offline, false),
        PeerState::Offline
    );
    assert_eq!(
        next_state(true, AttemptState::Offline, true),
        PeerState::Connected
    );
    assert_eq!(
        next_state(true, AttemptState::NeedsPairing, true),
        PeerState::NeedsPairing
    );
    assert_eq!(
        next_state(true, AttemptState::Incompatible, false),
        PeerState::Incompatible
    );
    assert_eq!(backoff(0, 100), Duration::from_millis(500));
    assert_eq!(backoff(1, 80), Duration::from_millis(800));
    assert_eq!(backoff(u32::MAX, 120), Duration::from_secs(60));
    let stored = [Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2)];
    let fresh = [
        "10.0.0.1:20".parse().unwrap(),
        "10.0.0.2:10".parse().unwrap(),
    ];
    assert_eq!(
        address_order(&fresh, &stored, 10),
        [
            "10.0.0.1:20".parse::<SocketAddr>().unwrap(),
            "10.0.0.2:10".parse().unwrap(),
            "10.0.0.1:10".parse().unwrap(),
        ]
    );
}

#[test]
fn client_streams_resumes_and_cancels_without_waiting_for_poll_timeout() {
    let dir = TempDir::new().unwrap();
    let identity = lan::load_or_create_identity(dir.path()).unwrap();
    let (server, address) = lan::start(&identity, "127.0.0.1", 0).unwrap();
    let (parked, wait_parked) = flume::bounded(1);
    let (release, wait_release) = flume::bounded(1);
    let worker = {
        let server = server.clone();
        thread::spawn(move || {
            server.serve(
                Arc::new(
                    move |req: &mut lan_http::Request<'_>| match req.path.as_str() {
                        "/lan/v1/peer/blob/upload" => {
                            let received = io::copy(req, &mut io::sink()).unwrap();
                            assert_eq!(received, 2 << 20);
                            req.respond_empty(204, &[]);
                        }
                        "/lan/v1/peer/blob/download" => {
                            assert_eq!(req.header("Range"), Some("bytes=5-"));
                            req.respond_stream(
                                206,
                                &[("Content-Range", "bytes 5-8/9"), ("ETag", "\"example\"")],
                                4,
                                &mut b"blob".as_slice(),
                            );
                        }
                        "/lan/v1/peer/feed" => {
                            parked.send(()).unwrap();
                            let _ = wait_release.recv_timeout(Duration::from_secs(5));
                            req.respond_empty(204, &[]);
                        }
                        _ => req.respond_empty(404, &[]),
                    },
                ),
                Arc::new(|| {}),
            )
        })
    };
    let stop = Arc::new(Stop::default());
    let client = Client::connect(address, Some(&identity.fingerprint), stop.clone()).unwrap();
    let mut body = io::repeat(42);
    let sent = client
        .request(
            "PUT",
            "peer/blob/upload",
            &[],
            None,
            PeerBody::Stream {
                len: 2 << 20,
                reader: &mut body,
            },
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(sent.status, 204);
    let reply = client
        .request(
            "GET",
            "peer/blob/download",
            &[("Range", "bytes=5-")],
            None,
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(reply.content_range.as_deref(), Some("bytes 5-8/9"));
    assert_eq!(reply.etag.as_deref(), Some("\"example\""));
    let mut contents = Vec::new();
    reply.body.take(4).read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"blob");
    let (finished, result) = flume::bounded(1);
    let request = thread::spawn(move || {
        let stopped = matches!(
            client.request(
                "GET",
                "peer/feed?wait=45",
                &[],
                None,
                PeerBody::Empty,
                HEARTBEAT
            ),
            Err(PeerError::Stopped),
        );
        finished.send(stopped).unwrap();
    });
    wait_parked.recv_timeout(CONTROL_IDLE).unwrap();
    stop.stop();
    let stopped = result.recv_timeout(Duration::from_secs(1));
    release.send(()).unwrap();
    request.join().unwrap();
    server.unblock();
    worker.join().unwrap();
    assert_eq!(stopped.unwrap(), true);
}

#[test]
#[ignore = "requires a local IPv4 multicast interface"]
fn mdns_socket_can_start() {
    let dir = TempDir::new().unwrap();
    let identity = lan::load_or_create_identity(dir.path()).unwrap();
    let manager = PeerManager::new(
        dir.path(),
        &identity,
        "Discovery test".into(),
        47615,
        DeviceSyncSettings::default(),
        Arc::new(NoopFeed),
        true,
        Box::new(|| {
            crate::local_addrs()
                .iter()
                .filter_map(|ip| ip.parse().ok())
                .collect()
        }),
    )
    .unwrap();
    manager.keep_browsing();
    assert!(manager.discovery.lock().unwrap().available());
    manager.shutdown();
}

#[test]
fn paired_managers_deliver_live_history_and_clipboard_over_loopback() {
    use crate::peer::{
        feed::{now_ms, FeedPolicy, SyncFeed},
        receive::{ClipboardGroup, ClipboardWriter},
    };
    use cloudwind_shelf_core::{
        capture::{execute_peer_capture, CaptureInput, CapturePolicy},
        sqlite::SqliteStore,
        ItemStore, Lane, Query,
    };

    #[derive(Default)]
    struct Clipboard(Mutex<Vec<(String, Instant)>>);

    impl ClipboardWriter for Clipboard {
        fn token(&self) -> Option<u64> {
            Some(self.0.lock().unwrap().len() as u64)
        }

        fn write(&self, expected: u64, group: &ClipboardGroup) -> bool {
            let mut writes = self.0.lock().unwrap();
            if writes.len() as u64 != expected {
                return false;
            }
            if let Some(text) = &group.text {
                writes.push((text.clone(), Instant::now()));
            }
            true
        }
    }

    let computer = |name: &str| {
        let dir = Arc::new(TempDir::new().unwrap());
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let clipboard = Arc::new(Clipboard::default());
        let manager = Arc::new(OnceLock::<Weak<PeerManager>>::new());
        let lookup = manager.clone();
        let settings = manager.clone();
        let receive_dir = dir.path().join("received");
        let feed = Arc::new(SyncFeed::new(
            store.clone(),
            move || FeedPolicy {
                settings: settings
                    .get()
                    .and_then(Weak::upgrade)
                    .map_or_else(DeviceSyncSettings::default, |manager| manager.settings()),
                capture: CapturePolicy::default(),
            },
            move |id| lookup.get()?.upgrade()?.feed_peer(id),
            clipboard.clone(),
            move || receive_dir.clone(),
            |_| {},
            |_| false,
        ));
        let agent = Agent::with_feed(dir, "127.0.0.1", name, true, false, None, feed.clone());
        assert!(manager.set(Arc::downgrade(&agent.manager)).is_ok());
        (agent, store, feed, clipboard)
    };

    let (a, source, feed, _) = computer("Studio");
    let (b, target, receiver, clipboard) = computer("Laptop");
    a.pair(&b);
    wait_until(|| {
        receiver.cursor_for(&a.identity.fingerprint).is_some()
            && feed.has_listener(&b.identity.fingerprint)
    });

    let began = Instant::now();
    execute_peer_capture(
        &source,
        CaptureInput {
            text: Some("live loopback sample".into()),
            ..Default::default()
        },
        &CapturePolicy {
            enabled: true,
            ..Default::default()
        },
        now_ms(),
    )
    .unwrap();
    wait_until(|| !clipboard.0.lock().unwrap().is_empty());
    let writes = clipboard.0.lock().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, "live loopback sample");
    let latency = writes[0].1.duration_since(began);
    assert!(
        latency < Duration::from_secs(2),
        "loopback clipboard delivery took {latency:?}"
    );
    eprintln!(
        "Loopback copy-to-clipboard latency: {:.2} ms",
        latency.as_secs_f64() * 1000.0
    );

    let history = target.list(&Query::Lane(Lane::Clipboard), 10, 0);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].payload.as_text(), Some("live loopback sample"));
    assert_eq!(history[0].origin.device, "Studio");
    assert!(history[0].origin.desktop_peer);
}

struct Phone {
    id: String,
    key: String,
    signer: Box<dyn rustls::sign::Signer>,
    member: Option<crate::peer::Member>,
}

impl Phone {
    fn new() -> Self {
        use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let public = crate::lan::pem_to_der(&key.public_key_pem()).unwrap();
        let secret = key.serialize_der();
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(secret.as_slice()));
        let signer = rustls::crypto::ring::sign::any_supported_type(&der)
            .unwrap()
            .choose_scheme(&[rustls::SignatureScheme::ECDSA_NISTP256_SHA256])
            .unwrap();
        Self {
            id: crate::peer::store::hash(&public),
            key: STANDARD.encode(public),
            signer,
            member: None,
        }
    }

    fn join(&mut self, agent: &Agent, os: &str, name: &str) {
        let offer = agent
            .phones
            .create_offer(crate::paired_devices::now_secs())
            .unwrap();
        let push = json!({"v":1,"fcm_token":"fixture_phone registration".replace(' ', "_"),"ticket":"t".repeat(43)});
        let (status, response) = post(
            &agent.client(),
            "pair",
            None,
            json!({ "pair_token": offer, "device_name": name, "kind": "phone", "os": os, "key": self.key, "push": push }),
        );
        assert_eq!(status, 200);
        self.member = Some(serde_json::from_value(response["member"].clone()).unwrap());
        assert_eq!(response["member"]["id"], self.id);
    }

    fn login(&self, agent: &Agent, client: &Client) -> (u16, Value) {
        use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
        let (status, response) = post(client, "mesh/challenge", None, json!({ "id": self.id }));
        if status != 200 {
            return (status, response);
        }
        let nonce = response["nonce"].as_str().unwrap();
        let input =
            crate::peer::members::session_input(&agent.identity.fingerprint, &self.id, nonce);
        let sig = STANDARD.encode(self.signer.sign(input.as_bytes()).unwrap());
        post(
            client,
            "mesh/session",
            None,
            json!({ "id": self.id, "nonce": nonce, "sig": sig, "member": self.member }),
        )
    }
}

fn post(client: &Client, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
    let encoded = Zeroizing::new(serde_json::to_vec(&body).unwrap());
    let reply = client
        .request(
            "POST",
            path,
            &[],
            token,
            PeerBody::Json(&encoded),
            CONTROL_IDLE,
        )
        .unwrap();
    let status = reply.status;
    (status, read_json(reply).unwrap_or(Value::Null))
}

#[test]
fn phone_only_group_refreshes_its_address_without_opening_devices() {
    let dir = TempDir::new().unwrap();
    let identity = lan::load_or_create_identity(dir.path()).unwrap();
    let addresses = Arc::new(Mutex::new(vec![Ipv4Addr::new(192, 168, 1, 2)]));
    let manager = PeerManager::new(
        dir.path(),
        &identity,
        "Computer".into(),
        47615,
        DeviceSyncSettings::default(),
        Arc::new(NoopFeed),
        false,
        Box::new({
            let addresses = addresses.clone();
            move || addresses.lock().unwrap().clone()
        }),
    )
    .unwrap();
    let phone = Phone::new();
    manager
        .mesh_phone_join(
            phone.key,
            "ios".into(),
            "Phone".into(),
            None,
            &[],
            None,
            Default::default(),
        )
        .unwrap();
    assert!(!manager.browsing());

    let new_ip = Ipv4Addr::new(192, 168, 2, 3);
    *addresses.lock().unwrap() = vec![new_ip];
    let deadline = Instant::now() + NETWORK_TICK * 2;
    while manager.members.own().addrs != [new_ip] && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let advertised = manager.members.own().addrs;
    manager.shutdown();
    assert_eq!(advertised, [new_ip]);
}

#[test]
fn three_computers_and_two_phones_join_through_different_devices_and_converge() {
    let a = Agent::new("First", false);
    let b = Agent::new("Second", false);
    let c = Agent::new("Third", false);
    a.pair(&b);
    b.pair(&c);
    // A signed record from an already accepted issuer works before list propagation.
    let mut iphone = Phone::new();
    iphone.join(&a, "ios", "iPhone");
    assert!(b.manager.members.get(&iphone.id).is_none());
    assert_eq!(iphone.login(&b, &b.client()).0, 200);

    let mut android = Phone::new();
    android.join(&c, "android", "Android");
    for (agent, name) in [(&a, "First"), (&b, "Second"), (&c, "Third")] {
        agent
            .manager
            .preferences(name.into(), DeviceSyncSettings::default());
    }
    let all = [&a, &b, &c];
    wait_until(|| {
        all.iter().all(|agent| {
            agent
                .manager
                .members
                .list()
                .iter()
                .filter(|m| m.live())
                .count()
                == 5
        })
    });
    for agent in all {
        for phone in [&iphone, &android] {
            let client = agent.client();
            let (status, lease) = phone.login(agent, &client);
            assert_eq!(status, 200);
            let token = lease["token"].as_str().unwrap();
            let feed = client
                .request(
                    "GET",
                    "peer/feed",
                    &[],
                    Some(token),
                    PeerBody::Empty,
                    CONTROL_IDLE,
                )
                .unwrap();
            assert_eq!(feed.status, 403);
            let outbox = client
                .request(
                    "GET",
                    "outbox",
                    &[],
                    Some(token),
                    PeerBody::Empty,
                    CONTROL_IDLE,
                )
                .unwrap();
            assert_eq!(outbox.status, 200);
        }
    }
    wait_until(|| {
        all.iter().all(|agent| {
            let entries = agent.manager.entries.lock().unwrap();
            entries.len() == 2
                && entries
                    .values()
                    .all(|entry| entry.state == PeerState::Connected)
        })
    });
}

#[test]
fn computer_removed_while_away_leaves_when_any_device_refuses_it() {
    let a = Agent::new("First", false);
    let away = Agent::new("Away", false);
    a.pair(&away);
    // A device that joined later, which the one that was away has never heard of, removes it.
    let late = Agent::new("Late", false);
    a.pair(&late);
    let id = away.manager.members.key.id.clone();
    assert!(late.manager.remove_member(&id).unwrap());
    a.manager.exchange_members(&late.client()).unwrap();

    assert!(matches!(
        away.manager.exchange_members(&a.client()),
        Err(PeerError::NeedsPairing)
    ));
    assert!(!away.manager.members.own().live());
    away.manager.membership_changed(None).unwrap();
    assert!(!away.manager.members.joined());
    assert!(away.manager.store.list().is_empty());
}

#[test]
fn removed_phone_loses_sessions_after_the_tombstone_arrives() {
    let a = Agent::new("First", false);
    let b = Agent::new("Second", false);
    a.pair(&b);
    let mut phone = Phone::new();
    phone.join(&a, "ios", "Phone");
    let client = b.client();
    let (status, lease) = phone.login(&b, &client);
    assert_eq!(status, 200);
    let token = lease["token"].as_str().unwrap();
    assert!(a.manager.remove_member(&phone.id).unwrap());
    let response = client
        .request(
            "GET",
            "outbox",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(response.status, 200);
    b.manager.exchange_members(&a.client()).unwrap();
    let response = client
        .request(
            "GET",
            "outbox",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(response.status, 401);
    assert_eq!(read_json::<Value>(response).unwrap()["error"], "removed");
    assert_eq!(phone.login(&b, &client).0, 401);
    phone.join(&a, "ios", "Phone");
    assert_eq!(phone.login(&b, &client).0, 200);
    let old = client
        .request(
            "GET",
            "outbox",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(old.status, 401);
}

#[test]
fn legacy_phone_upgrade_retries_and_moves_queued_items_after_first_use() {
    let a = Agent::new("First", false);
    let ticket = a
        .phones
        .create_offer(crate::paired_devices::now_secs())
        .unwrap();
    let client = a.client();
    let (status, legacy) = post(
        &client,
        "pair",
        None,
        json!({"pair_token": ticket, "device_name":"Original"}),
    );
    assert_eq!(status, 200);
    let old = legacy["device_id"].as_str().unwrap();
    let token = legacy["lan_token"].as_str().unwrap();
    a.outbox
        .enqueue_for(
            &[old.into()],
            vec![crate::outbox::Outgoing::Text("queued".into())],
        )
        .unwrap();
    let mut phone = Phone::new();
    let packet = json!({"key": phone.key, "os":"android", "name":"New display name"});
    let (status, lost) = post(&client, "mesh/upgrade", Some(token), packet.clone());
    assert_eq!(status, 200);
    let (status, retried) = post(&client, "mesh/upgrade", Some(token), packet);
    assert_eq!(status, 200);
    assert_eq!(lost["member"], retried["member"]);
    assert_eq!(retried["member"]["name"]["v"], "Original");
    phone.member = Some(serde_json::from_value(retried["member"].clone()).unwrap());
    let (status, lease) = phone.login(&a, &client);
    assert_eq!(status, 200);
    let legacy_status = client
        .request(
            "GET",
            "hello",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(legacy_status.status, 200);
    let session = lease["token"].as_str().unwrap();
    let outbox = client
        .request(
            "GET",
            "outbox",
            &[],
            Some(session),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(outbox.status, 200);
    assert_eq!(
        read_json::<Value>(outbox).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!a.outbox.has_pending_for(old));
    assert!(a.outbox.has_pending_for(&phone.id));
    let legacy_status = client
        .request(
            "GET",
            "hello",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(legacy_status.status, 401);
}

#[test]
fn group_merge_preview_precedes_commit_and_restart_preserves_membership() {
    let a = Agent::new("First", false);
    let b = Agent::new("Second", false);
    let c = Agent::new("Third", false);
    let d = Agent::new("Fourth", false);
    a.pair(&b);
    c.pair(&d);
    let started = b.start(&c, true).unwrap();
    let preview = pairing::submit_code(
        &b.manager.pairing,
        &b.manager.members,
        &started.session,
        &c.code(),
    )
    .unwrap();
    assert!(preview.iter().any(|device| device.name == "Fourth"));
    assert!(b.manager.members.get(&d.identity.fingerprint).is_none());
    b.submit(&started, "000000").unwrap();
    assert_eq!(b.manager.members.list().len(), 4);
    assert_eq!(c.manager.members.list().len(), 4);
    let dir = c._dir.clone();
    let id = c.identity.fingerprint.clone();
    drop(c);
    let c = Agent::with_dir(dir, "127.0.0.1", "Third", false, false, None);
    assert_eq!(c.identity.fingerprint, id);
    assert_eq!(c.manager.members.list().len(), 4);
    assert!(c
        .manager
        .members
        .get(&a.identity.fingerprint)
        .unwrap()
        .live());
}

/// The whole chain with real stores, links and sessions: three computers, of which two were never
/// paired with each other, and a phone that joined through one of them.
#[test]
fn collections_reach_the_whole_group_and_survive_a_computer_being_away() {
    use crate::peer::{
        feed::{FeedPolicy, SyncFeed},
        library::LibrarySync,
        receive::{ClipboardGroup, ClipboardWriter},
    };
    use cloudwind_shelf_core::{
        capture::CapturePolicy, now_secs, sqlite::SqliteStore, Item, ItemStore, Lane, NewItem,
        Origin, Query,
    };

    struct NoClipboard;
    impl ClipboardWriter for NoClipboard {
        fn token(&self) -> Option<u64> {
            None
        }
        fn write(&self, _: u64, _: &ClipboardGroup) -> bool {
            false
        }
    }

    let computer = |name: &str, dir: Arc<TempDir>, store: Arc<SqliteStore>| {
        let identity = lan::load_or_create_identity(dir.path()).unwrap();
        let manager = Arc::new(OnceLock::<Weak<PeerManager>>::new());
        let (lookup, settings, allowed) = (manager.clone(), manager.clone(), manager.clone());
        let library = Arc::new(
            LibrarySync::new(store.clone(), &identity.fingerprint, move |peer| {
                let manager = allowed.get()?.upgrade()?;
                manager
                    .feed_peer(&peer.id)?
                    .sync_collections
                    .then(|| manager.settings().max_file_bytes())
            })
            .unwrap(),
        );
        let wake = Arc::downgrade(&store);
        library.on_change(move || {
            if let Some(store) = wake.upgrade() {
                store.wake_peer_feed();
            }
        });
        let received = dir.path().join("received");
        let feed = Arc::new(
            SyncFeed::new(
                store,
                move || FeedPolicy {
                    settings: settings
                        .get()
                        .and_then(Weak::upgrade)
                        .map_or_else(DeviceSyncSettings::default, |manager| manager.settings()),
                    capture: CapturePolicy::default(),
                },
                move |id| lookup.get()?.upgrade()?.feed_peer(id),
                Arc::new(NoClipboard),
                move || received.clone(),
                |_| {},
                |_| false,
            )
            .with_library(library),
        );
        let agent = Agent::with_feed(dir, "127.0.0.1", name, true, false, None, feed);
        assert!(manager.set(Arc::downgrade(&agent.manager)).is_ok());
        agent
    };
    let disk = || {
        let dir = Arc::new(TempDir::new().unwrap());
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        (dir, store)
    };
    let find = |store: &SqliteStore, text: &str| -> Option<Item> {
        store
            .list(&Query::All, 50, 0)
            .into_iter()
            .find(|item| item.payload.as_text() == Some(text) && item.category.is_some())
    };

    let ((dir_a, store_a), (dir_b, store_b), (dir_c, store_c)) = (disk(), disk(), disk());
    let ideas = store_a
        .sync_create_category("ideas", "Ideas", None)
        .unwrap()
        .category
        .id;
    let saved = store_a
        .insert(
            NewItem::from_text(Lane::Clipboard, "first idea", Origin::pc(None), now_secs())
                .in_category(Some(ideas)),
        )
        .unwrap();
    let a = computer("First", dir_a, store_a.clone());
    let b = computer("Second", dir_b, store_b.clone());
    let c = computer("Third", dir_c.clone(), store_c.clone());
    a.pair(&b);
    b.pair(&c);
    // What existed before joining arrives on every computer.
    wait_until(|| find(&store_b, "first idea").is_some() && find(&store_c, "first idea").is_some());

    // The phone joined through the first computer and uses the third, which it never met.
    let mut phone = Phone::new();
    phone.join(&a, "ios", "iPhone");
    let client = c.client();
    let (status, lease) = phone.login(&c, &client);
    assert_eq!(status, 200);
    let token = lease["token"].as_str().unwrap();
    let reply = client
        .request(
            "GET",
            "peer/library",
            &[],
            Some(token),
            PeerBody::Empty,
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(reply.status, 200);
    let page: Value = read_json(reply).unwrap();
    let collection = page["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"]["v"] == "Ideas")
        .unwrap()["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let stamp = page["items"][0]["title"]["t"].as_str().unwrap().to_owned();
    let mut members = serde_json::Map::new();
    members.insert(collection.clone(), json!({"v": true, "t": stamp}));
    let (status, answer) = post(
        &client,
        "peer/library",
        Some(token),
        json!({"v": 1, "cursor": "phone.1", "full": false, "more": false, "collections": [], "items": [{
            "uid": "0123456789abcdef0123456789abcdef",
            "content": {"v": {"kind": "text", "text": "from the phone"}, "t": stamp},
            "in": members, "origin": "iPhone", "app": null, "created": 1764849000000_u64
        }]}),
    );
    assert_eq!((status, &answer["want"]), (200, &json!([])));
    wait_until(|| find(&store_a, "from the phone").is_some());
    assert_eq!(
        find(&store_a, "from the phone").unwrap().origin.device,
        "iPhone"
    );

    // Files added on the phone: the computer asks for them, and one that has them can prove it.
    let files = |store: &SqliteStore| {
        let items = store.list(&Query::All, 50, 0);
        let mut sizes: Vec<_> = items
            .iter()
            .filter_map(|item| match &item.payload {
                cloudwind_shelf_core::Payload::File { path, .. } if item.category.is_some() => {
                    path.metadata().ok().map(|m| m.len())
                }
                _ => None,
            })
            .collect();
        sizes.sort_unstable();
        sizes
    };
    for (n, size, with_item) in [(1, 3_000_u64, false), (2, 5_000, true)] {
        let body = vec![n as u8; size as usize];
        let hash = crate::peer::store::hash(&body);
        let uid = format!("{n:032x}");
        let mut members = serde_json::Map::new();
        members.insert(collection.clone(), json!({"v": true, "t": stamp}));
        let file = json!({"kind": "file", "name": format!("{n}.bin"), "size": size,
            "mime": "application/octet-stream", "sha256": hash});
        let has = |status| {
            let path = format!("peer/blob/{hash}?item={uid}&offset={}", size - 1);
            let reply = client
                .request(
                    "GET",
                    &path,
                    &[],
                    Some(token),
                    PeerBody::Empty,
                    CONTROL_IDLE,
                )
                .unwrap();
            assert_eq!(reply.status, status);
            io::copy(&mut { reply.body }, &mut io::sink()).unwrap();
        };
        let (status, answer) = post(
            &client,
            "peer/library",
            Some(token),
            json!({"v": 1, "cursor": "phone.2", "full": false, "more": false, "collections": [], "items": [{
                "uid": uid, "content": {"v": file, "t": stamp}, "in": members,
                "origin": "iPhone", "created": 1764849000000_u64
            }]}),
        );
        assert_eq!((status, &answer["want"]), (200, &json!([hash])));
        has(404);
        for (from, to, expected) in [(0, 1_000, 202), (1_000, size, 200)] {
            let item = if with_item {
                format!("&item={uid}")
            } else {
                String::new()
            };
            let reply = client
                .request(
                    "PUT",
                    &format!("peer/blob/{hash}?size={size}&offset={from}{item}"),
                    &[],
                    Some(token),
                    PeerBody::Stream {
                        len: to - from,
                        reader: &mut &body[from as usize..to as usize],
                    },
                    CONTROL_IDLE,
                )
                .unwrap();
            assert_eq!(reply.status, expected);
            io::copy(&mut { reply.body }, &mut io::sink()).unwrap();
        }
        has(206);
    }
    wait_until(|| {
        [&store_a, &store_b, &store_c]
            .iter()
            .all(|store| files(store) == [3_000, 5_000])
    });

    // The third computer leaves. The item is deleted on the first, then edited on the third.
    drop(client);
    drop(c);
    store_a.delete(&saved.id).unwrap();
    wait_until(|| find(&store_b, "first idea").is_none());
    thread::sleep(Duration::from_millis(5));
    let offline = find(&store_c, "first idea").unwrap();
    store_c
        .update_item(&offline.id, None, Some(Some("kept".into())))
        .unwrap();
    let phone_item = find(&store_c, "from the phone").unwrap();
    store_c.delete(&phone_item.id).unwrap();
    let _c = computer("Third", dir_c, store_c.clone());
    for store in [&store_a, &store_b, &store_c] {
        wait_until(|| {
            find(store, "from the phone").is_none()
                && find(store, "first idea")
                    .is_some_and(|item| item.custom_title.as_deref() == Some("kept"))
        });
    }
}

#[cfg(feature = "shelf")]
#[test]
fn a_device_that_signed_in_connects_once_both_have_heard_of_each_other() {
    let a = Agent::new("A", false);
    let b = Agent::new("B", false);
    let members = &a.manager.members;
    let remote = b.manager.members.own();
    members.join_cloud(&remote, &[remote.clone()], 1).unwrap();
    let connect = |to: &Agent| {
        let address = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), to.manager.port());
        let id = to.manager.members.id();
        Client::connect(address, Some(id), Arc::new(Stop::default())).unwrap()
    };
    // B has not read the sign-in of A yet. A keeps it and tries again later.
    let client = connect(&b);
    assert!(matches!(
        client.session(members),
        Err(PeerError::AwaitingApproval)
    ));
    assert!(members.live_kind(&remote.id).is_some());
    assert!(b.manager.members.live_kind(members.id()).is_none());
    b.manager
        .members
        .join_cloud(&members.own(), &members.list(), 1)
        .unwrap();
    assert!(client.session(members).is_ok());
    assert!(connect(&a).session(&b.manager.members).is_ok());
}

#[cfg(feature = "shelf")]
#[test]
fn google_first_devices_transfer_files_live_clipboard_and_quick_send_directly_over_lan() {
    use crate::{
        cloud::{
            devices::{Devices, Publication},
            fake::Fake,
            Engine, LanFiles, Limits, ObjectStore, Tick,
        },
        outbox::Outgoing,
        peer::{
            feed::{FeedPolicy, SyncFeed},
            library::LibrarySync,
            quick_send::PeerQuickSend,
            receive::{ClipboardGroup, ClipboardWriter},
        },
    };
    use cloudwind_shelf_core::{
        capture::CapturePolicy, now_secs, sqlite::SqliteStore, ItemStore, Lane, NewItem, Origin,
        Payload, Query,
    };
    use std::sync::atomic::AtomicUsize;

    struct RecordingClipboard(Arc<Mutex<Vec<String>>>);
    impl ClipboardWriter for RecordingClipboard {
        fn token(&self) -> Option<u64> {
            Some(1)
        }
        fn write(&self, _: u64, group: &ClipboardGroup) -> bool {
            if let Some(text) = &group.text {
                self.0.lock().unwrap().push(text.clone());
            }
            true
        }
    }

    struct DirectLan {
        peers: Arc<PeerManager>,
        library: Arc<LibrarySync>,
    }
    impl LanFiles for DirectLan {
        fn fetch(
            &self,
            item: &cloudwind_shelf_core::sqlite::LibraryPending,
            allowed: &dyn Fn() -> bool,
        ) -> io::Result<bool> {
            self.library.fetch_from_lan(&self.peers, item, allowed)
        }
        fn epoch(&self) -> u64 {
            self.peers.collection_links_epoch()
        }
    }

    #[derive(Clone)]
    struct CountingDrive {
        inner: Fake,
        blob_gets: Arc<AtomicUsize>,
    }
    impl ObjectStore for CountingDrive {
        fn put(
            &self,
            key: &str,
            upload: crate::cloud::Upload<'_>,
        ) -> io::Result<crate::cloud::Object> {
            self.inner.put(key, upload)
        }
        fn put_new(
            &self,
            key: &str,
            upload: crate::cloud::Upload<'_>,
        ) -> io::Result<crate::cloud::Object> {
            self.inner.put_new(key, upload)
        }
        fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
            if key.starts_with("slipstream/v1/blobs/") {
                self.blob_gets.fetch_add(1, Ordering::AcqRel);
            }
            self.inner.get(key, offset)
        }
        fn list(
            &self,
            prefix: &str,
        ) -> io::Result<crate::cloud::Listing<'_, crate::cloud::Object>> {
            self.inner.list(prefix)
        }
        fn changed(&self, token: Option<&str>) -> io::Result<crate::cloud::Changes<'_>> {
            self.inner.changed(token)
        }
        fn delete(&self, key: &str) -> io::Result<()> {
            self.inner.delete(key)
        }
        fn usage(&self) -> io::Result<crate::cloud::Usage> {
            self.inner.usage()
        }
    }

    let make_agent = |name: &str| {
        let dir = Arc::new(TempDir::new().unwrap());
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let identity = lan::load_or_create_identity(dir.path()).unwrap();
        let manager_slot = Arc::new(OnceLock::<Weak<PeerManager>>::new());
        let (lookup, settings, allowed) = (
            manager_slot.clone(),
            manager_slot.clone(),
            manager_slot.clone(),
        );
        let library = Arc::new(
            LibrarySync::new(store.clone(), &identity.fingerprint, move |peer| {
                let manager = allowed.get()?.upgrade()?;
                manager
                    .feed_peer(&peer.id)?
                    .sync_collections
                    .then(|| manager.settings().max_file_bytes())
            })
            .unwrap(),
        );
        let wake = Arc::downgrade(&store);
        library.on_change(move || {
            if let Some(store) = wake.upgrade() {
                store.wake_peer_feed();
            }
        });
        let outbox = Arc::new(crate::outbox::Outbox::open(dir.path()).unwrap());
        let clips = Arc::new(Mutex::new(Vec::new()));
        let received = dir.path().join("received");
        std::fs::create_dir_all(&received).unwrap();
        let drops = Arc::new(crate::drops::DropStore::load(dir.path()).unwrap());
        let feed = Arc::new(
            SyncFeed::new(
                store.clone(),
                move || FeedPolicy {
                    settings: settings
                        .get()
                        .and_then(Weak::upgrade)
                        .map_or_else(DeviceSyncSettings::default, |m| m.settings()),
                    capture: CapturePolicy::default(),
                },
                move |id| lookup.get()?.upgrade()?.feed_peer(id),
                Arc::new(RecordingClipboard(clips.clone())),
                {
                    let recv = received.clone();
                    move || recv.clone()
                },
                |_| {},
                |_| false,
            )
            .with_outbox_signal({
                let outbox = outbox.clone();
                move |peer_id| outbox.pending_generation_for(&format!("peer:{peer_id}"))
            })
            .with_library(library.clone()),
        );
        let (server, addr) = lan::start(&identity, "127.0.0.1", 0).unwrap();
        let manager = PeerManager::new(
            dir.path(),
            &identity,
            name.into(),
            addr.port(),
            DeviceSyncSettings {
                enabled: true,
                collections: true,
                ..Default::default()
            },
            feed.clone(),
            false,
            Box::new(move || match addr {
                SocketAddr::V4(addr) => vec![*addr.ip()],
                _ => Vec::new(),
            }),
        )
        .unwrap();
        assert!(manager_slot.set(Arc::downgrade(&manager)).is_ok());
        let runtime = Arc::new(Runtime::new(
            None,
            received.clone(),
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
        manager.set_outbox(&outbox);
        assert!(runtime.outbox.set(outbox.clone()).is_ok());
        runtime.set_paired_devices(phones.clone());
        let lan = Arc::new(
            lan::Lan::new(state, &key)
                .with_runtime(runtime.clone())
                .with_paired_devices(phones.clone())
                .with_drops(drops, received)
                .with_outbox(Some(outbox.clone()))
                .with_shelf_store(Some(store.clone())),
        );
        let listener_feed = feed.clone();
        let quick = PeerQuickSend::with_push_delay(
            lan.clone(),
            outbox.clone(),
            move |id| listener_feed.has_listener(id),
            Duration::from_millis(50),
        );
        manager.set_quick_send(quick.clone());
        let wake_store = store.clone();
        let weak_qs = Arc::downgrade(&quick);
        outbox.set_peer_ready_hook(Some(Arc::new(move |device_id: &str| {
            if !device_id.starts_with("peer:") {
                return;
            }
            wake_store.wake_peer_feed();
            if let Some(qs) = weak_qs.upgrade() {
                qs.on_outbox_ready(device_id);
            }
        })));
        let serving = server.clone();
        let lan_srv = lan.clone();
        let worker = thread::spawn(move || {
            serving.serve(
                Arc::new(move |req: &mut lan_http::Request<'_>| lan_srv.handle(req)),
                Arc::new(|| {}),
            )
        });
        let agent = Agent {
            manager,
            identity,
            server,
            worker: Some(worker),
            lost_confirm: Arc::new(Mutex::new(None)),
            phones,
            outbox,
            _dir: dir,
        };
        (agent, store, library, clips, quick)
    };

    let (a, store_a, lib_a, _clips_a, qs_a) = make_agent("Studio");
    let (b, store_b, lib_b, clips_b, _qs_b) = make_agent("Laptop");

    // Google first ONLY: never use pairing codes. Discover each other via Drive introductions.
    let cloud = Fake::default();
    let b_blob_gets = Arc::new(AtomicUsize::new(0));
    let dev_a = Arc::new(Devices::new(a.manager.clone(), Some("acct")).unwrap());
    let dev_b = Arc::new(Devices::new(b.manager.clone(), Some("acct")).unwrap());
    let clock_a = cloud.clone();
    let mut eng_a = Engine::new(
        store_a.clone(),
        cloud.clone(),
        Box::new(move || clock_a.now()),
        a.identity.fingerprint.clone(),
        Limits {
            reserve_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    let clock_b = cloud.clone();
    let mut eng_b = Engine::new(
        store_b.clone(),
        CountingDrive {
            inner: cloud.clone(),
            blob_gets: b_blob_gets.clone(),
        },
        Box::new(move || clock_b.now()),
        b.identity.fingerprint.clone(),
        Limits {
            reserve_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    eng_a.set_devices(dev_a.clone());
    eng_b.set_devices(dev_b.clone());
    eng_a.set_lan_files(Some(Arc::new(DirectLan {
        peers: a.manager.clone(),
        library: lib_a.clone(),
    })));
    eng_b.set_lan_files(Some(Arc::new(DirectLan {
        peers: b.manager.clone(),
        library: lib_b.clone(),
    })));

    let now = a.manager.members.now_ms();
    let since_a = a.manager.members.cloud_sign_in(now).unwrap();
    let mut pub_a = Publication::load(&store_a, "acct").unwrap();
    pub_a.since = since_a;
    pub_a
        .publish_observed(
            &cloud,
            &store_a,
            "acct",
            &a.manager.members,
            Some(&dev_a),
            now,
            |_| {},
        )
        .unwrap();
    let since_b = b.manager.members.cloud_sign_in(now + 5).unwrap();
    let mut pub_b = Publication::load(&store_b, "acct").unwrap();
    pub_b.since = since_b;
    pub_b
        .publish_observed(
            &cloud,
            &store_b,
            "acct",
            &b.manager.members,
            Some(&dev_b),
            now + 5,
            |_| {},
        )
        .unwrap();

    // Resolve cloud device introductions on both computers -> triggers membership_changed -> LAN links start!
    eng_a.wake();
    eng_a.tick(Tick::default()).unwrap();
    dev_a.resolve(now + 10, since_a).unwrap();
    eng_b.wake();
    eng_b.tick(Tick::default()).unwrap();
    dev_b.resolve(now + 10, since_b).unwrap();

    // 1. Both computers automatically find and connect over LAN (never paired by code!).
    wait_until(|| {
        a.manager.collection_connections().len() == 1
            && b.manager.collection_connections().len() == 1
    });

    // 2. File transfer goes directly over LAN, NOT through Drive (0 Drive blob gets on B!).
    let work = store_a
        .sync_create_category("work", "Work", None)
        .unwrap()
        .category
        .id;
    let payload = vec![0x3d; 96 * 1024];
    let (file_path, hash) = store_a
        .write_owned_file_from("direct.pdf", &mut payload.as_slice(), payload.len() as u64)
        .unwrap();
    store_a
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                file_path,
                payload.len() as u64,
                "application/pdf",
                Some(hash.clone()),
                Origin::pc(None),
                now_secs(),
            )
            .in_category(Some(work)),
        )
        .unwrap();
    wait_until(|| {
        store_b.list(&Query::All, 20, 0).iter().any(|item| {
            matches!(&item.payload, Payload::File { path, size, .. } if *size == payload.len() as u64 && path.is_file())
        })
    });
    assert_eq!(
        b_blob_gets.load(Ordering::Acquire),
        0,
        "Google-first computers on the same network must transfer files directly over LAN, not via Drive"
    );

    // 3. Live clipboard travels directly over LAN.
    let live_clip = store_a
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "live clipboard over lan",
            Origin::pc(None),
            now_secs(),
        ))
        .unwrap();
    store_a
        .append_peer_capture(
            &[cloudwind_shelf_core::sqlite::peer_feed::FeedCapture {
                id: &live_clip.id,
                bitmap: false,
                file_modified: None,
            }],
            false,
            crate::peer::feed::now_ms(),
        )
        .unwrap();
    wait_until(|| {
        clips_b
            .lock()
            .unwrap()
            .iter()
            .any(|text| text == "live clipboard over lan")
    });

    // 4. Quick Send travels directly over LAN.
    let target = format!("peer:{}", b.identity.fingerprint);
    a.outbox
        .enqueue_for(
            std::slice::from_ref(&target),
            vec![Outgoing::Text("quick send direct".into())],
        )
        .unwrap();
    a.outbox.wait_staging_idle();
    store_a.wake_peer_feed();
    qs_a.on_outbox_ready(&target);
    wait_until(|| {
        store_b
            .list(&Query::All, 50, 0)
            .iter()
            .any(|item| item.payload.as_text() == Some("quick send direct"))
    });
}

#[cfg(feature = "shelf")]
#[test]
fn pairing_over_wifi_after_signing_in_to_same_account_keeps_one_group() {
    let a = Agent::new("Studio", true);
    let b = Agent::new("Laptop", true);
    let (id_a, id_b) = (
        a.identity.fingerprint.clone(),
        b.identity.fingerprint.clone(),
    );

    // Already in one group through Google Drive (never paired by code).
    let now = a.manager.members.now_ms();
    let since_a = a.manager.members.cloud_sign_in(now).unwrap();
    let since_b = b.manager.members.cloud_sign_in(now + 2).unwrap();
    a.manager
        .members
        .join_cloud(&b.manager.members.own(), &b.manager.members.list(), since_b)
        .unwrap();
    b.manager
        .members
        .join_cloud(&a.manager.members.own(), &a.manager.members.list(), since_a)
        .unwrap();
    a.manager.membership_changed(None).unwrap();
    b.manager.membership_changed(None).unwrap();
    assert_eq!(a.manager.members.live_ids().len(), 2);

    // Now explicitly pair over Wi-Fi with a 6-digit code even though already in one group.
    a.pair(&b);

    assert_eq!(a.identity.fingerprint, id_a);
    assert_eq!(b.identity.fingerprint, id_b);
    assert_eq!(a.manager.members.live_ids().len(), 2);
    assert_eq!(b.manager.members.live_ids().len(), 2);
    assert_eq!(a.manager.store.list().len(), 1);
    assert_eq!(b.manager.store.list().len(), 1);
    wait_until(|| {
        a.manager
            .store
            .get(&id_b)
            .is_some_and(|r| a.manager.view(&r).state == PeerState::Connected)
    });
}

#[cfg(feature = "shelf")]
#[test]
fn google_first_then_code_paired_unsigned_device_syncs_and_joins_google_later() {
    let a = Agent::new("Studio", true);
    let b = Agent::new("Remote", true);
    let c = Agent::new("Unsigned", true);

    // A and B join via Google first (never used a code).
    let now = a.manager.members.now_ms();
    let since_a = a.manager.members.cloud_sign_in(now).unwrap();
    let since_b = b.manager.members.cloud_sign_in(now + 2).unwrap();
    a.manager
        .members
        .join_cloud(&b.manager.members.own(), &b.manager.members.list(), since_b)
        .unwrap();
    b.manager
        .members
        .join_cloud(&a.manager.members.own(), &a.manager.members.list(), since_a)
        .unwrap();
    a.manager.membership_changed(None).unwrap();
    b.manager.membership_changed(None).unwrap();

    // C (NOT signed in to Google) pairs to A by code over Wi-Fi.
    let id_c = c.identity.fingerprint.clone();
    a.pair(&c);
    assert_eq!(a.manager.members.live_ids().len(), 3);
    assert_eq!(c.manager.members.live_ids().len(), 3);
    assert!(c
        .manager
        .members
        .live_kind(&b.identity.fingerprint)
        .is_some());

    // A publishes updated list to Drive -> B learns of C through A's cloud introduction.
    b.manager
        .members
        .merge_cloud(&a.manager.members.own(), &a.manager.members.list())
        .unwrap();
    b.manager.membership_changed(None).unwrap();
    assert_eq!(b.manager.members.live_ids().len(), 3);
    assert!(b.manager.members.live_kind(&id_c).is_some());

    // Later C signs in to Google itself -> same identity, each device listed once everywhere.
    let since_c = c.manager.members.cloud_sign_in(now + 5000).unwrap();
    a.manager
        .members
        .merge_cloud(&c.manager.members.own(), &c.manager.members.list())
        .unwrap();
    b.manager
        .members
        .merge_cloud(&c.manager.members.own(), &c.manager.members.list())
        .unwrap();
    assert_eq!(c.identity.fingerprint, id_c);
    assert!(since_c >= now + 5000);
    for agent in [&a, &b, &c] {
        assert_eq!(agent.manager.members.live_ids().len(), 3);
    }
}
