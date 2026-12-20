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
            identity.fingerprint.clone(),
            name.into(),
            addr.port(),
            DeviceSyncSettings {
                enabled,
                collections: enabled,
                ..Default::default()
            },
            feed,
            false,
            Box::new(Vec::new),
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
        let lan = lan::Lan::new(state, &key)
            .with_runtime(runtime.clone())
            .with_paired_devices(phones);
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
                        let (_, record) = acceptor
                            .pairing
                            .lock()
                            .unwrap()
                            .confirm(confirm, &acceptor.store)
                            .unwrap();
                        acceptor.paired(&record.unwrap());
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
        let record = pairing::submit_code(
            &self.manager.pairing,
            &self.manager.store,
            &self.manager.device().id,
            &started.session,
            code,
        )?;
        self.manager.paired(&record);
        Ok(record)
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
    assert!(matches!(
        b.manager.store.authenticate(&peer.outbound),
        crate::peer::store::Auth::Peer(_)
    ));
    assert!(!bool::from(subtle::ConstantTimeEq::ct_eq(
        peer.outbound.as_bytes(),
        b.manager
            .store
            .get(&a.identity.fingerprint)
            .unwrap()
            .outbound
            .as_bytes(),
    )));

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
    let hello = serde_json::to_vec(&a.manager.hello(&peer)).unwrap();
    let reply = client
        .request(
            "POST",
            "peer/hello",
            &[],
            Some(&peer.outbound),
            PeerBody::Json(&hello),
            CONTROL_IDLE,
        )
        .unwrap();
    let status: Hello = serde_json::from_reader(reply.body).unwrap();
    assert!(status.accepts);
    assert!(!status.sends);
    assert!(!status.collections);
    assert_eq!(status.name, "Updated");

    let stored = b.manager.store.get(&a.identity.fingerprint).unwrap();
    b.manager.unpair(&stored, false).unwrap();
    let revoked = Store::load(b._dir.path()).unwrap();
    assert!(matches!(
        revoked.authenticate(&peer.outbound),
        crate::peer::store::Auth::Revoked
    ));
    let raw = client
        .request(
            "POST",
            "peer/hello",
            &[],
            Some(&peer.outbound),
            PeerBody::Json(&hello),
            CONTROL_IDLE,
        )
        .unwrap();
    assert_eq!(raw.status, 401);
    let error: Value = serde_json::from_reader(raw.body).unwrap();
    assert_eq!(error["error"], "device_revoked");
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
    let stored = b.manager.store.get(&a.identity.fingerprint).unwrap();
    assert!(a.manager.store.is_empty());
    let record = a.submit(&started, &code).ok().unwrap();
    assert!(matches!(
        b.manager.store.authenticate(&record.outbound),
        crate::peer::store::Auth::Peer(_)
    ));
    assert_eq!(
        b.manager.store.get(&stored.id).unwrap().inbound_hash,
        stored.inbound_hash
    );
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
    b.manager.unpair(&stored, false).unwrap();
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

    let restarted = Agent::with_dir(dir, "127.0.0.2", "Restarted", false, false, None);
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
        a.manager
            .store
            .get(&peer.id)
            .is_some_and(|record| record.port == restarted.address().port())
    });
    assert_eq!(
        a.manager.store.get(&peer.id).unwrap().addresses[0],
        Ipv4Addr::new(127, 0, 0, 2)
    );
    assert_eq!(
        a.manager.entries.lock().unwrap()[&peer.id].state,
        PeerState::Connected
    );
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
    let manager = PeerManager::new(
        dir.path(),
        "0".repeat(64),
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
