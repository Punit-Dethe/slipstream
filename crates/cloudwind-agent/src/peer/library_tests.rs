use super::*;
use crate::peer::client::{Client, Stop};
use crate::peer::{PeerOs, PeerResponse, RemoteStatus};
use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin, Payload};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

struct FakeConn {
    source: Arc<SqliteStore>,
    interrupt: AtomicBool,
    resumed: AtomicBool,
}

impl PeerConn for FakeConn {
    fn peer(&self) -> Peer {
        Peer {
            id: "1".repeat(64),
            name: "PC".into(),
            os: PeerOs::Linux,
            allow_send: false,
            allow_receive: false,
            sync_collections: true,
        }
    }

    fn remote(&self) -> RemoteStatus {
        RemoteStatus {
            collections: true,
            ..RemoteStatus::default()
        }
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        _: PeerBody<'_>,
        _: Duration,
    ) -> Result<PeerResponse, PeerError> {
        assert_eq!(method, "GET");
        let (route, query) = path.split_once('?').unwrap_or((path, ""));
        let (status, content_range, data, len) = if route == "peer/library" {
            let page = self
                .source
                .library_changes(query_value(query, "since"), 500)
                .unwrap();
            let bytes = serde_json::to_vec(&page).unwrap();
            let len = bytes.len() as u64;
            (200, None, bytes, len)
        } else {
            let hash = route.strip_prefix("peer/blob/").unwrap();
            let uid = query_value(query, "item").unwrap();
            let offset = query_value(query, "offset").map_or(0, |n| n.parse::<u64>().unwrap());
            let mut blob = self
                .source
                .library_blob(uid, hash, u64::MAX)
                .unwrap()
                .unwrap();
            let mut bytes = Vec::new();
            blob.body.read_to_end(&mut bytes).unwrap();
            let mut bytes = bytes.split_off(offset as usize);
            let len = bytes.len() as u64;
            if self.interrupt.swap(false, Ordering::AcqRel) {
                bytes.truncate(bytes.len() / 2);
            }
            if offset != 0 {
                self.resumed.store(true, Ordering::Release);
                (
                    206,
                    Some(format!("bytes {offset}-{}/{}", blob.size - 1, blob.size)),
                    bytes,
                    len,
                )
            } else {
                (200, None, bytes, len)
            }
        };
        Ok(PeerResponse {
            status,
            content_length: Some(len),
            content_range,
            etag: None,
            body: Box::new(Cursor::new(data)),
        })
    }

    fn request_range(
        &self,
        resource: &str,
        offset: u64,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        self.request(
            "GET",
            &format!("{resource}&offset={offset}"),
            PeerBody::Empty,
            idle,
        )
    }

    fn stopped(&self) -> bool {
        false
    }
    fn wait_stopped(&self, _: Duration) -> bool {
        false
    }
}

#[test]
fn pulls_shared_library_with_clipboard_disabled_and_resumes() {
    let root = tempfile::tempdir().unwrap();
    let source = Arc::new(SqliteStore::open_in_memory(&root.path().join("source")).unwrap());
    let dest = Arc::new(SqliteStore::open_in_memory(&root.path().join("dest")).unwrap());
    let sync = LibrarySync::new(dest.clone(), &"2".repeat(64), |_| Some(2 * 1024 * 1024)).unwrap();
    let cat = source
        .sync_create_category("ideas", "Ideas", None)
        .unwrap()
        .category
        .id;
    let large = "V".repeat(100_000);
    for text in [&large, "small"] {
        source
            .insert_with_status(
                NewItem::from_text(
                    Lane::Clipboard,
                    text,
                    Origin::pc(None),
                    cloudwind_shelf_core::now_secs(),
                )
                .in_category(Some(cat.clone())),
                false,
            )
            .unwrap();
    }
    let conn = FakeConn {
        source: source.clone(),
        interrupt: true.into(),
        resumed: false.into(),
    };
    let tip = source.library_tip().unwrap();
    assert!(sync.pull(&conn, Some(&tip)).is_err());
    assert_eq!(dest.len(), 1);
    assert_eq!(
        dest.library_pending(&conn.peer().id, "", 8).unwrap().len(),
        1
    );
    sync.pull(&conn, Some(&tip)).unwrap();
    assert!(conn.resumed.load(Ordering::Acquire));
    assert!(dest
        .library_pending(&conn.peer().id, "", 8)
        .unwrap()
        .is_empty());
    assert!(dest
        .list(&cloudwind_shelf_core::Query::All, 10, 0)
        .iter()
        .any(|i| i.payload == Payload::Text(large.clone())));
}

struct TestServer {
    server: Arc<crate::lan_http::Server>,
    worker: Option<thread::JoinHandle<()>>,
    client: Client,
}

impl TestServer {
    fn start(
        dir: &std::path::Path,
        handler: impl Fn(&mut Request<'_>) + Send + Sync + 'static,
    ) -> Self {
        let identity = crate::lan::load_or_create_identity(dir).unwrap();
        let (server, addr) = crate::lan::start(&identity, "127.0.0.1", 0).unwrap();
        let worker = {
            let server = server.clone();
            thread::spawn(move || server.serve(Arc::new(handler), Arc::new(|| {})))
        };
        let client =
            Client::connect(addr, Some(&identity.fingerprint), Arc::new(Stop::default())).unwrap();
        Self {
            server,
            worker: Some(worker),
            client,
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.unblock();
        self.worker.take().unwrap().join().unwrap();
    }
}

fn shared_file(
    store: &SqliteStore,
    category: &cloudwind_shelf_core::CategoryId,
    path: PathBuf,
    bytes: &[u8],
) {
    fs::write(&path, bytes).unwrap();
    store
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                path,
                bytes.len() as u64,
                "application/octet-stream",
                None,
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            )
            .in_category(Some(category.clone())),
        )
        .unwrap();
}

#[test]
fn revocation_interrupts_collection_and_quick_send_downloads() {
    use crate::outbox::{Outbox, Outgoing};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("sample.bin");
    let bytes = vec![21; 3 * crate::lan_http::BUF];
    let store = Arc::new(SqliteStore::open_in_memory(&root.path().join("shelf")).unwrap());
    let checks = AtomicUsize::new(0);
    let sync = LibrarySync::new(store.clone(), &"2".repeat(64), move |_| {
        (checks.fetch_add(1, Ordering::Relaxed) < 2).then_some(u64::MAX)
    })
    .unwrap();
    let category = store
        .sync_create_category("files", "Files", None)
        .unwrap()
        .category
        .id;
    shared_file(&store, &category, path.clone(), &bytes);
    let page = store.library_changes(None, 10).unwrap();
    let item = &page.items[0];
    let hash = item.content.as_ref().unwrap().v.sha256.as_deref().unwrap();
    let library_route = format!("peer/blob/{hash}?item={}", item.uid);

    let conn = FakeConn {
        source: store,
        interrupt: false.into(),
        resumed: false.into(),
    };
    let peer = conn.peer();
    let target = format!("peer:{}", peer.id);
    let outbox = Outbox::open(root.path()).unwrap();
    outbox
        .enqueue_for(
            std::slice::from_ref(&target),
            vec![Outgoing::File {
                path,
                name: "sample.bin".into(),
                mime: "application/octet-stream".into(),
            }],
        )
        .unwrap();
    outbox.wait_staging_idle();
    let quick_route = format!("outbox/{}", outbox.list_for_push(&target).unwrap()[0].id);
    let state = Arc::new(crate::state::State::load(root.path()).unwrap());
    let checks = AtomicUsize::new(0);
    let lan = crate::lan::Lan::new(state, &cloudwind_core::LibraryKey::generate())
        .with_peer_active(Arc::new(move |_| {
            checks.fetch_add(1, Ordering::Relaxed) == 0
        }));
    let server = TestServer::start(root.path(), move |req| {
        if let Some(route) = req.path.strip_prefix("/lan/v1/peer/").map(str::to_owned) {
            assert!(sync.serve(&peer, &route, req));
        } else {
            let path = req.path.strip_prefix("/lan/v1/outbox").unwrap().to_owned();
            lan.handle_outbox(&outbox, &target, req, &path, "");
        }
    });

    let downloaded = [&library_route, &quick_route].map(|route| {
        let reply = server
            .client
            .request("GET", route, &[], None, PeerBody::Empty, IDLE)
            .unwrap();
        assert_eq!(reply.status, 200);
        let mut received = Vec::new();
        let result = { reply.body }.read_to_end(&mut received);
        (received.len(), result.is_err())
    });
    assert_eq!(downloaded, [(crate::lan_http::BUF, true); 2]);
}

#[test]
fn slow_upload_does_not_block_another_hash_or_peer_removal() {
    let root = tempfile::tempdir().unwrap();
    let source = Arc::new(SqliteStore::open_in_memory(&root.path().join("source")).unwrap());
    source.library_set_device(&"2".repeat(64)).unwrap();
    let category = source
        .sync_create_category("files", "Files", None)
        .unwrap()
        .category
        .id;
    let first = vec![1; 128 * 1024];
    let second = vec![2; 4096];
    for (name, contents) in [("slow.bin", &first), ("fast.bin", &second)] {
        shared_file(&source, &category, root.path().join(name), contents);
    }
    let page = source.library_changes(None, 10).unwrap();
    let peer = FakeConn {
        source,
        interrupt: false.into(),
        resumed: false.into(),
    }
    .peer();
    let dest = Arc::new(SqliteStore::open_in_memory(&root.path().join("dest")).unwrap());
    let sync =
        Arc::new(LibrarySync::new(dest.clone(), &"3".repeat(64), |_| Some(u64::MAX)).unwrap());
    let first_hash = format!("{:x}", Sha256::digest(&first));
    let second_hash = format!("{:x}", Sha256::digest(&second));
    let want = dest.apply_library_push(&peer.id, &page).unwrap();
    assert!(want.contains(&first_hash) && want.contains(&second_hash));
    let part = sync.parts(&peer.id).join(format!("{first_hash}-push.part"));
    let server = {
        let sync = sync.clone();
        let peer = peer.clone();
        TestServer::start(root.path(), move |req| {
            let hash = req
                .path
                .strip_prefix("/lan/v1/peer/blob/")
                .unwrap()
                .to_owned();
            assert!(sync.upload(&peer, &hash, req));
        })
    };
    let upload = |hash: &str, len: u64, reader: &mut dyn Read| {
        server
            .client
            .request(
                "PUT",
                &format!("peer/blob/{hash}?size={len}&offset=0"),
                &[],
                None,
                PeerBody::Stream { len, reader },
                IDLE,
            )
            .map(|reply| reply.status)
    };
    thread::scope(|scope| {
        let (release, wait) = flume::bounded(1);
        let slow = scope.spawn(|| {
            let (prefix, mut rest) = first.split_at(64 * 1024);
            let mut wait = Some(wait);
            let mut blocked = |buf: &mut [u8]| {
                if let Some(wait) = wait.take() {
                    wait.recv_timeout(Duration::from_secs(8)).unwrap();
                }
                rest.read(buf)
            };
            upload(
                &first_hash,
                first.len() as u64,
                &mut prefix.chain(ReadFn(&mut blocked)),
            )
        });
        let start = std::time::Instant::now();
        while part.metadata().map_or(0, |m| m.len()) < 64 * 1024 {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
        let (fast_done, fast_result) = flume::bounded(1);
        let (hash, mut bytes) = (&second_hash, second.as_slice());
        scope.spawn(move || {
            let _ = fast_done.send(upload(hash, bytes.len() as u64, &mut bytes));
        });
        let fast = fast_result.recv_timeout(Duration::from_secs(2));
        let (forgot, forgotten) = flume::bounded(1);
        let (sync, id) = (&sync, &peer.id);
        scope.spawn(move || {
            sync.forget(id);
            let _ = forgot.send(());
        });
        let removed = forgotten.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        let slow = slow.join().unwrap();

        assert_eq!(fast.expect("independent hash stalled").unwrap(), 200);
        removed.expect("peer removal stalled");
        assert_eq!(slow.unwrap(), 403);
        assert!(!part.exists());
    });
}

/// The phone lost its network in the middle of a file. Its first connection stays open here, and
/// the file that it sends again must not wait for that one to time out.
#[test]
fn a_file_sent_again_takes_over_from_a_dead_connection() {
    let root = tempfile::tempdir().unwrap();
    let source = Arc::new(SqliteStore::open_in_memory(&root.path().join("source")).unwrap());
    source.library_set_device(&"2".repeat(64)).unwrap();
    let category = source
        .sync_create_category("files", "Files", None)
        .unwrap()
        .category
        .id;
    let bytes: Vec<u8> = (0..192 * 1024u32).map(|i| (i / 7) as u8).collect();
    shared_file(&source, &category, root.path().join("photo.bin"), &bytes);
    let page = source.library_changes(None, 10).unwrap();
    let peer = FakeConn {
        source,
        interrupt: false.into(),
        resumed: false.into(),
    }
    .peer();
    let dest = Arc::new(SqliteStore::open_in_memory(&root.path().join("dest")).unwrap());
    let sync =
        Arc::new(LibrarySync::new(dest.clone(), &"3".repeat(64), |_| Some(u64::MAX)).unwrap());
    let hash = format!("{:x}", Sha256::digest(&bytes));
    dest.apply_library_push(&peer.id, &page).unwrap();
    let part = sync.parts(&peer.id).join(format!("{hash}-push.part"));
    let server = {
        let (sync, peer) = (sync.clone(), peer.clone());
        TestServer::start(root.path(), move |req| {
            let hash = req
                .path
                .strip_prefix("/lan/v1/peer/blob/")
                .unwrap()
                .to_owned();
            assert!(sync.upload(&peer, &hash, req));
        })
    };
    let upload = |offset: usize, reader: &mut dyn Read| {
        let (size, len) = (bytes.len(), (bytes.len() - offset) as u64);
        let path = format!("peer/blob/{hash}?size={size}&offset={offset}");
        server
            .client
            .request("PUT", &path, &[], None, PeerBody::Stream { len, reader }, IDLE)
            .map(|reply| reply.status)
    };
    thread::scope(|scope| {
        let (release, wait) = flume::bounded::<()>(1);
        let lost = scope.spawn(|| {
            let (prefix, mut rest) = bytes.split_at(64 * 1024);
            let mut wait = Some(wait);
            let mut blocked = |buf: &mut [u8]| {
                if let Some(wait) = wait.take() {
                    let _ = wait.recv_timeout(Duration::from_secs(12));
                }
                rest.read(buf)
            };
            upload(0, &mut prefix.chain(ReadFn(&mut blocked)))
        });
        let start = Instant::now();
        while part.metadata().map_or(0, |m| m.len()) < 64 * 1024 {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
        let start = Instant::now();
        let again = upload(64 * 1024, &mut &bytes[64 * 1024..]);
        let took = start.elapsed();
        let _ = release.send(());
        let lost = lost.join().unwrap();

        assert_eq!(again.unwrap(), 200);
        assert!(took < Duration::from_secs(4), "waited {took:?} for the dead connection");
        assert!(!matches!(lost, Ok(200)));
        assert!(!part.exists());
        assert!(!dest.library_blob_is_pending(&hash).unwrap());
        assert!(sync.transfers_idle());
    });
}

#[test]
fn concurrent_lan_fetch_waits_for_active_pull_instead_of_falling_back_to_drive() {
    let root = tempfile::tempdir().unwrap();
    let source = Arc::new(SqliteStore::open_in_memory(&root.path().join("source")).unwrap());
    let dest = Arc::new(SqliteStore::open_in_memory(&root.path().join("dest")).unwrap());
    let sync = Arc::new(
        LibrarySync::new(dest.clone(), &"2".repeat(64), |_| Some(2 * 1024 * 1024)).unwrap(),
    );
    let cat = source
        .sync_create_category("files", "Files", None)
        .unwrap()
        .category
        .id;
    let payload = vec![0x5a; 128 * 1024];
    shared_file(&source, &cat, root.path().join("big.bin"), &payload);
    let tip = source.library_tip().unwrap();

    // Seed dest with the metadata page so the file is pending before pull starts.
    let page = source.library_changes(None, 500).unwrap();
    let peer_id = "1".repeat(64);
    dest.apply_library_page(&peer_id, &page).unwrap();
    let pending = dest.library_pending(&peer_id, "", 8).unwrap().remove(0);

    let (started_tx, started_rx) = flume::bounded(1);
    let (release_tx, release_rx) = flume::bounded(1);

    struct SlowConn {
        source: Arc<SqliteStore>,
        started: flume::Sender<()>,
        release: flume::Receiver<()>,
        blocked_once: AtomicBool,
    }

    impl PeerConn for SlowConn {
        fn peer(&self) -> Peer {
            Peer {
                id: "1".repeat(64),
                name: "PC".into(),
                os: PeerOs::Linux,
                allow_send: false,
                allow_receive: false,
                sync_collections: true,
            }
        }
        fn remote(&self) -> RemoteStatus {
            RemoteStatus {
                collections: true,
                ..RemoteStatus::default()
            }
        }
        fn request(
            &self,
            _method: &str,
            path: &str,
            _: PeerBody<'_>,
            _: Duration,
        ) -> Result<PeerResponse, PeerError> {
            let (route, query) = path.split_once('?').unwrap_or((path, ""));
            let hash = route.strip_prefix("peer/blob/").unwrap();
            let uid = query_value(query, "item").unwrap();
            let mut blob = self
                .source
                .library_blob(uid, hash, u64::MAX)
                .unwrap()
                .unwrap();
            let mut bytes = Vec::new();
            blob.body.read_to_end(&mut bytes).unwrap();
            let len = bytes.len() as u64;
            let body: Box<dyn Read + Send> = if !self.blocked_once.swap(true, Ordering::AcqRel) {
                struct GatedReader {
                    data: Cursor<Vec<u8>>,
                    started: Option<flume::Sender<()>>,
                    release: Option<flume::Receiver<()>>,
                }
                impl Read for GatedReader {
                    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                        if let Some(tx) = self.started.take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = self.release.take() {
                            let _ = rx.recv_timeout(Duration::from_secs(5));
                        }
                        self.data.read(buf)
                    }
                }
                Box::new(GatedReader {
                    data: Cursor::new(bytes),
                    started: Some(self.started.clone()),
                    release: Some(self.release.clone()),
                })
            } else {
                Box::new(Cursor::new(bytes))
            };
            Ok(PeerResponse {
                status: 200,
                content_length: Some(len),
                content_range: None,
                etag: None,
                body,
            })
        }
        fn request_range(
            &self,
            resource: &str,
            offset: u64,
            idle: Duration,
        ) -> Result<PeerResponse, PeerError> {
            self.request(
                "GET",
                &format!("{resource}&offset={offset}"),
                PeerBody::Empty,
                idle,
            )
        }
        fn stopped(&self) -> bool {
            false
        }
        fn wait_stopped(&self, _: Duration) -> bool {
            false
        }
    }

    let conn: Arc<dyn PeerConn> = Arc::new(SlowConn {
        source: source.clone(),
        started: started_tx,
        release: release_rx,
        blocked_once: AtomicBool::new(false),
    });

    thread::scope(|scope| {
        let sync_pull = sync.clone();
        let conn_pull = conn.clone();
        let pull_handle = scope.spawn(move || sync_pull.pull(conn_pull.as_ref(), Some(&tip)));

        // Wait until pull holds the transfer lock on the .part file.
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        let sync_fetch = sync.clone();
        let conn_fetch = conn.clone();
        let item = pending.clone();
        let fetch_handle =
            scope.spawn(move || sync_fetch.fetch_from_connections(&[conn_fetch], &item, &|| true));

        // Give fetch_from_connections a moment to hit the active transfer; it must wait, not return false.
        thread::sleep(Duration::from_millis(50));
        release_tx.send(()).unwrap();

        pull_handle.join().unwrap().unwrap();
        let fetched = fetch_handle.join().unwrap().unwrap();
        assert!(
            fetched,
            "concurrent LAN fetch must wait for active pull and report true instead of falling through to Drive"
        );
        assert!(dest.cloud_file_here(&pending).unwrap());
    });
}
