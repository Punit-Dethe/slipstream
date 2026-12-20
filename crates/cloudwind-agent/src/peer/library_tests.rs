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
