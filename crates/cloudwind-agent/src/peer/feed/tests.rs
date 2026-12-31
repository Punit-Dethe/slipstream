use super::*;
use crate::{
    lan::{load_or_create_identity, pem_to_der},
    lan_http::Server,
    peer::{receive::ClipboardGroup, RemoteStatus},
};
use cloudwind_shelf_core::{
    capture::{execute_peer_capture, CaptureFile, CaptureImage, CaptureInput, CaptureOutcome},
    ItemStore, Lane, NewItem, Origin, Query, SourceApp,
};
use sha2::{Digest, Sha256};
use std::{fs, sync::atomic::AtomicU64, thread};

#[derive(Default)]
struct Clipboard {
    token: AtomicU64,
    writes: Mutex<Vec<ClipboardGroup>>,
}

impl ClipboardWriter for Clipboard {
    fn token(&self) -> Option<u64> {
        Some(self.token.load(Ordering::Acquire))
    }

    fn write(&self, expected: u64, contents: &ClipboardGroup) -> bool {
        if self
            .token
            .compare_exchange(expected, expected + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        lock(&self.writes).push(ClipboardGroup {
            text: contents.text.clone(),
            rich: contents.rich.clone(),
            files: contents.files.clone(),
            png: contents.png.clone(),
        });
        true
    }
}

struct Host {
    dir: tempfile::TempDir,
    id: Peer,
    known: Arc<Mutex<Peer>>,
    settings: Arc<Mutex<DeviceSyncSettings>>,
    clip: Arc<Clipboard>,
    progress: Arc<Mutex<Vec<BatchTransferUpdate>>>,
    store: Arc<SqliteStore>,
    feed: Arc<SyncFeed>,
}

fn peer(digit: char, name: &str) -> Peer {
    Peer {
        id: digit.to_string().repeat(64),
        name: name.into(),
        os: PeerOs::Windows,
        allow_send: true,
        allow_receive: true,
        sync_collections: true,
    }
}

impl Host {
    fn new(id: Peer, other: Peer) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            SqliteStore::open_in_state_dir(dir.path())
                .unwrap()
                .with_sealer(Arc::new(
                    cloudwind_shelf_core::secrets::TestSealer::default(),
                )),
        );
        let known = Arc::new(Mutex::new(other));
        let settings = Arc::new(Mutex::new(DeviceSyncSettings::default()));
        let clip = Arc::new(Clipboard::default());
        let progress = Arc::new(Mutex::new(Vec::new()));
        let feed = Self::make_feed(&store, &known, &settings, &clip, &progress, dir.path());
        Self {
            dir,
            id,
            known,
            settings,
            clip,
            progress,
            store,
            feed,
        }
    }

    fn make_feed(
        store: &Arc<SqliteStore>,
        known: &Arc<Mutex<Peer>>,
        settings: &Arc<Mutex<DeviceSyncSettings>>,
        clip: &Arc<Clipboard>,
        progress: &Arc<Mutex<Vec<BatchTransferUpdate>>>,
        dir: &Path,
    ) -> Arc<SyncFeed> {
        let known = known.clone();
        let settings = settings.clone();
        let progress = progress.clone();
        let received = dir.join("received");
        Arc::new(SyncFeed::new(
            store.clone(),
            move || FeedPolicy {
                settings: lock(&settings).clone(),
                capture: CapturePolicy::default(),
            },
            move |id| {
                let peer = lock(&known);
                (id == peer.id).then(|| peer.clone())
            },
            clip.clone(),
            move || received.clone(),
            move |update| lock(&progress).push(update),
            |_| false,
        ))
    }

    fn capture(&self, input: CaptureInput, policy: &CapturePolicy) {
        let now = now_ms();
        let remote = input.remote_clipboard;
        let bitmap = input.image.is_some() && input.files.is_empty();
        let (outcome, published) = execute_peer_capture(&self.store, input, policy, now).unwrap();
        if !published {
            if let CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } = outcome {
                publish_capture(&self.store, &items, remote, bitmap, now);
            }
        }
    }

    fn text(&self, value: &str) {
        self.capture(
            CaptureInput {
                text: Some(value.into()),
                ..Default::default()
            },
            &capture_policy(),
        );
    }

    fn file(&self, name: &str, bytes: &[u8], referenced: bool) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let mut policy = capture_policy();
        if referenced {
            policy.copy_files_up_to_bytes = 0;
        }
        self.capture(
            CaptureInput {
                files: vec![CaptureFile::from_disk(&path)],
                ..Default::default()
            },
            &policy,
        );
        path
    }

    fn history(&self) -> Vec<cloudwind_shelf_core::Item> {
        self.store.list(&Query::Lane(Lane::Clipboard), 200, 0)
    }
}

fn capture_policy() -> CapturePolicy {
    CapturePolicy {
        enabled: true,
        mixed_files: true,
        ..Default::default()
    }
}

fn pair() -> (Host, Host) {
    let a = peer('a', "Studio");
    let b = peer('b', "Laptop");
    (Host::new(a.clone(), b.clone()), Host::new(b, a))
}

#[derive(Clone, Copy)]
enum Fault {
    None,
    Cut,
    Corrupt,
    /// The answer waits on the line for so long.
    Late(Duration),
}

/// A test transport over the production HTTP/TLS adapter. It can interrupt or corrupt a response
/// after the feed has authorized it, so the receiver has to exercise its journal and Range path.
struct Connection {
    server: Arc<Server>,
    thread: Option<thread::JoinHandle<()>>,
    agent: ureq::Agent,
    peer: Peer,
    fault: Mutex<Fault>,
    ranges: Mutex<Vec<u64>>,
}

impl Connection {
    fn new(caller: &Host, target: &Host) -> Self {
        let identity_dir = tempfile::tempdir().unwrap();
        let identity = load_or_create_identity(identity_dir.path()).unwrap();
        let server = Server::bind(&identity, "127.0.0.1", 0).unwrap();
        let feed = target.feed.clone();
        let principal = caller.id.clone();
        let worker = server.clone();
        let thread = thread::spawn(move || {
            worker.serve(
                Arc::new(move |req: &mut Request<'_>| {
                    let route = req.path.trim_start_matches("/lan/v1/peer/").to_owned();
                    if !feed.handle(&principal, &route, req) {
                        req.respond_empty(404, &[]);
                    }
                }),
                Arc::new(|| {}),
            )
        });
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(pem_to_der(&identity.cert_pem).unwrap().into())
            .unwrap();
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let addr = server.addr();
        let agent = ureq::AgentBuilder::new()
            .tls_config(Arc::new(tls))
            .resolver(move |_: &str| Ok(vec![addr]))
            .timeout(Duration::from_secs(8))
            .build();
        Self {
            server,
            thread: Some(thread),
            agent,
            peer: target.id.clone(),
            fault: Mutex::new(Fault::None),
            ranges: Mutex::default(),
        }
    }

    fn bytes(&self, path: &str) -> Vec<u8> {
        let response = self.request("GET", path, PeerBody::Empty, WAIT).unwrap();
        assert_eq!(response.status, 200);
        let mut body = Vec::new();
        response
            .body
            .take(JSON_LIMIT)
            .read_to_end(&mut body)
            .unwrap();
        body
    }

    fn page(&self, after: &Option<String>, live: bool) -> Page {
        let tail = after
            .as_ref()
            .map_or_else(String::new, |c| format!("&after={c}"));
        read_json(
            self.request(
                "GET",
                &format!("peer/feed?live={}{tail}", u8::from(live)),
                PeerBody::Empty,
                WAIT,
            )
            .unwrap(),
        )
        .unwrap()
    }

    fn transfer(
        &self,
        method: &str,
        path: &str,
        body: PeerBody<'_>,
        range: Option<u64>,
    ) -> Result<PeerResponse, PeerError> {
        let mut req = self.agent.request(
            method,
            &format!(
                "https://cloudwind.local:{}/lan/v1/{path}",
                self.server.addr().port()
            ),
        );
        if let Some(offset) = range {
            lock(&self.ranges).push(offset);
            req = req.set("Range", &format!("bytes={offset}-"));
        }
        let response = match body {
            PeerBody::Empty => req.call(),
            PeerBody::Json(bytes) => req
                .set("Content-Type", "application/json")
                .send_bytes(bytes),
            PeerBody::Stream { len, reader } => {
                req.set("Content-Length", &len.to_string()).send(reader)
            }
        };
        let response = match response {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(err) => return Err(local_error(err)),
        };
        let status = response.status();
        let content_length = response
            .header("Content-Length")
            .and_then(|n| n.parse().ok());
        let content_range = response.header("Content-Range").map(str::to_owned);
        let etag = response.header("ETag").map(str::to_owned);
        let mut body = response.into_reader();
        if status < 300 && method == "GET" && path.starts_with("peer/blob/") {
            match *lock(&self.fault) {
                Fault::None | Fault::Late(_) => {}
                Fault::Cut => body = Box::new(body.take(26_000)),
                Fault::Corrupt => {
                    let mut bytes = Vec::new();
                    body.read_to_end(&mut bytes).unwrap();
                    bytes[0] ^= 1;
                    body = Box::new(Cursor::new(bytes));
                }
            }
        }
        let fault = *lock(&self.fault);
        if let Fault::Late(time) = fault {
            thread::sleep(time);
        }
        Ok(PeerResponse {
            status,
            content_length,
            content_range,
            etag,
            body,
        })
    }
}

impl PeerConn for Connection {
    fn peer(&self) -> Peer {
        self.peer.clone()
    }
    fn remote(&self) -> RemoteStatus {
        RemoteStatus {
            accepts: true,
            sends: true,
            collections: true,
            feed_cursor: None,
        }
    }
    fn request(
        &self,
        method: &str,
        path: &str,
        body: PeerBody<'_>,
        _: Duration,
    ) -> Result<PeerResponse, PeerError> {
        self.transfer(method, path, body, None)
    }
    fn request_range(
        &self,
        path: &str,
        offset: u64,
        _: Duration,
    ) -> Result<PeerResponse, PeerError> {
        self.transfer("GET", path, PeerBody::Empty, (offset > 0).then_some(offset))
    }
    fn stopped(&self) -> bool {
        false
    }
    fn wait_stopped(&self, _: Duration) -> bool {
        false
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.server.unblock();
        self.thread.take().unwrap().join().unwrap();
    }
}

fn pull_clip(receiver: &Host, conn: &Connection, live: bool) {
    let page = conn.page(&receiver.feed.cursor_for(&conn.peer.id), live);
    receiver.feed.apply_page(&conn.peer.id, page).unwrap();
    receiver.feed.download_pending(conn).unwrap();
}

#[test]
fn text_rich_link_color_image_multi_file_and_mixed_round_trip() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    pull_clip(&b, &conn, false);
    a.capture(
        CaptureInput {
            text: Some("styled line".into()),
            html: Some("<b>styled line</b>".into()),
            rtf: Some(br"{\rtf1 styled line}".to_vec()),
            source: Some(SourceApp {
                name: "Writer".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        &capture_policy(),
    );
    pull_clip(&b, &conn, true);
    {
        let items = b.history();
        assert_eq!(items[0].origin.device, "Studio");
        assert_eq!(items[0].origin.app.as_ref().unwrap().name, "Writer");
        let writes = lock(&b.clip.writes);
        assert_eq!(writes[0].text.as_deref(), Some("styled line"));
        assert_eq!(
            writes[0].rich.html.as_deref(),
            Some(&b"<b>styled line</b>"[..])
        );
        assert_eq!(
            writes[0].rich.rtf.as_deref(),
            Some(&br"{\rtf1 styled line}"[..])
        );
    }

    for (text, kind) in [
        ("https://example.com/file", Kind::Link),
        ("#124567", Kind::Color),
    ] {
        a.text(text);
        pull_clip(&b, &conn, true);
        assert!(b.history().iter().any(|item| item.kind == kind));
    }
    a.text(&"t".repeat(INLINE_LIMIT + 1));
    pull_clip(&b, &conn, true);
    assert_eq!(
        lock(&b.clip.writes)
            .last()
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .len(),
        INLINE_LIMIT + 1
    );

    a.capture(
        CaptureInput {
            image: Some(CaptureImage {
                width: 1,
                height: 1,
                rgba: vec![16, 19, 25, 255],
            }),
            ..Default::default()
        },
        &capture_policy(),
    );
    pull_clip(&b, &conn, true);
    assert!(lock(&b.clip.writes)
        .last()
        .unwrap()
        .png
        .as_ref()
        .unwrap()
        .is_file());

    a.file("single.dat", b"one file", false);
    pull_clip(&b, &conn, true);
    assert_eq!(lock(&b.clip.writes).last().unwrap().files.len(), 1);

    let first = a.dir.path().join("one.txt");
    let second = a.dir.path().join("two.txt");
    fs::write(&first, b"one").unwrap();
    fs::write(&second, b"two").unwrap();
    for text in [None, Some("attachments".to_owned())] {
        a.capture(
            CaptureInput {
                files: vec![
                    CaptureFile::from_disk(&first),
                    CaptureFile::from_disk(&second),
                ],
                text: text.clone(),
                ..Default::default()
            },
            &capture_policy(),
        );
        pull_clip(&b, &conn, true);
        let writes = lock(&b.clip.writes);
        let last = writes.last().unwrap();
        assert_eq!(last.text, text);
        assert_eq!(last.files.len(), 2);
        assert_eq!(fs::read(&last.files[1]).unwrap(), b"two");
    }
    assert!(lock(&b.progress).is_empty());
}

#[test]
fn offline_catch_up_and_epoch_reset_do_not_write_clipboard() {
    for missed in [3, 50, 120] {
        let (a, b) = pair();
        let connection = Connection::new(&b, &a);
        pull_clip(&b, &connection, false);
        for index in 0..missed {
            a.text(&format!("offline clip {index}"));
        }
        pull_clip(&b, &connection, false);
        assert_eq!(b.history().len(), missed.min(50));
        assert!(lock(&b.clip.writes).is_empty());
        assert!(connection
            .page(&b.feed.cursor_for(&a.id.id), false)
            .entries
            .is_empty());

        let new_source = Host::new(a.id.clone(), b.id.clone());
        new_source.text("after database reset");
        let new_connection = Connection::new(&b, &new_source);
        assert!(
            new_connection
                .page(&b.feed.cursor_for(&a.id.id), true)
                .reset
        );
        pull_clip(&b, &new_connection, true);
        assert_eq!(b.history().len(), missed.min(50) + 1);
        assert!(lock(&b.clip.writes).is_empty());
    }
}

#[test]
fn push_and_pull_apply_each_sequence_once_and_do_not_echo() {
    let (a, b) = pair();
    let pull = Connection::new(&b, &a);
    let push = Connection::new(&a, &b);
    pull_clip(&b, &pull, false);
    a.text("echo guard sample");
    a.file("pushed.txt", b"pushed", false);
    let same = pull.page(&b.feed.cursor_for(&a.id.id), true);
    assert!(a.feed.push_step(&push, &mut None, false).unwrap());
    b.feed.apply_page(&a.id.id, same).unwrap();
    b.feed.download_pending(&pull).unwrap();
    assert_eq!(b.history().len(), 2);
    assert!(lock(&b.clip.writes).is_empty());
    b.text("echo guard sample");
    assert!(push.page(&None, false).entries.is_empty());
}

#[test]
fn copies_arrive_after_an_older_state_was_put_back() {
    for push in [false, true] {
        let (a, b) = pair();
        let pull = Connection::new(&b, &a);
        a.text("before");
        pull_clip(&b, &pull, false);
        // B has seen copies that A no longer knows of.
        let mut cursor = b.store.peer_receive_cursor(&a.id.id).unwrap().unwrap();
        cursor.seq += 5;
        b.store
            .commit_peer_feed(&a.id.id, &cursor, Vec::new(), &[])
            .unwrap();
        a.text("after");
        if push {
            let conn = Connection::new(&a, &b);
            assert!(!a.feed.push_step(&conn, &mut None, false).unwrap());
            assert!(a.feed.push_step(&conn, &mut None, false).unwrap());
        } else {
            pull_clip(&b, &pull, false);
        }
        assert_eq!(b.history().len(), 2, "push: {push}");
        lock(&b.clip.writes).clear();
        a.text("live again");
        pull_clip(&b, &pull, true);
        assert_eq!(lock(&b.clip.writes).len(), 1, "push: {push}");
    }
}

#[test]
fn the_same_thing_copied_again_after_something_else_goes_out() {
    let (a, b) = pair();
    let pull = Connection::new(&b, &a);
    let back = Connection::new(&a, &b);
    pull_clip(&b, &pull, false);
    a.text("first");
    pull_clip(&b, &pull, true);
    b.text("first");
    assert!(back.page(&None, false).entries.is_empty());
    std::thread::sleep(Duration::from_millis(2_100));
    a.text("second");
    pull_clip(&b, &pull, true);
    b.text("first");
    assert_eq!(back.page(&None, false).entries.len(), 1);
    // It is one card on both computers, moved to the top.
    lock(&a.clip.writes).clear();
    pull_clip(&a, &back, true);
    for host in [&a, &b] {
        let texts: Vec<_> = (host.history().iter())
            .map(|item| item.payload.as_text().unwrap().to_owned())
            .collect();
        assert_eq!(texts, ["first", "second"]);
    }
}

#[test]
fn a_received_file_keeps_its_name() {
    let (a, b) = pair();
    let pull = Connection::new(&b, &a);
    pull_clip(&b, &pull, false);
    let long = format!("{}.pdf", "Quarterly report ".repeat(5).trim());
    for name in ["Company plan.pdf", long.as_str()] {
        a.file(name, name.as_bytes(), false);
        pull_clip(&b, &pull, true);
        b.feed.download_pending(&pull).unwrap();
        let received = b.history().remove(0);
        assert!(matches!(&received.payload, Payload::File { name: got, .. } if got == name), "{:?}", received.payload);
    }
}

#[test]
fn push_finalizes_a_full_part_left_before_the_receiver_committed() {
    let (a, b) = pair();
    let pull = Connection::new(&b, &a);
    let push = Connection::new(&a, &b);
    let bytes = b"verified bytes retained before receiver restart";
    a.file("resume.dat", bytes, false);
    let page = pull.page(&None, false);
    let cursor = FeedCursor::parse(&page.cursor).unwrap();
    let seq = page.entries[0].seq;
    b.feed.apply_page(&a.id.id, page).unwrap();

    let dir = b.store.shelf_dir().join("peer-parts").join(&a.id.id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{}.{seq}.part", cursor.epoch)), bytes).unwrap();

    a.feed.push_step(&push, &mut None, false).unwrap();
    assert!(b.store.peer_pending(&a.id.id).unwrap().is_empty());
    assert_eq!(b.history().len(), 1);
}

#[test]
fn journal_resumes_after_restart_and_interruption_and_discards_corruption() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.text("committed first");
    a.file("big.dat", &vec![42; 100_000], false);
    let page = conn.page(&None, false);
    b.feed.apply_page(&a.id.id, page).unwrap();
    assert_eq!(b.history().len(), 1);
    assert_eq!(b.store.peer_pending(&a.id.id).unwrap().len(), 1);
    *lock(&conn.fault) = Fault::Cut;
    assert!(b.feed.download_pending(&conn).is_err());

    let reopened = Arc::new(SqliteStore::open_in_state_dir(b.dir.path()).unwrap());
    let restarted = Host::make_feed(
        &reopened,
        &b.known,
        &b.settings,
        &b.clip,
        &b.progress,
        b.dir.path(),
    );
    *lock(&conn.fault) = Fault::Corrupt;
    assert!(restarted.download_pending(&conn).is_err());
    assert_eq!(&*lock(&conn.ranges), &[26_000]);
    assert_eq!(reopened.peer_pending(&a.id.id).unwrap()[0].failures, 1);
    *lock(&conn.fault) = Fault::None;
    restarted.download_pending(&conn).unwrap();
    assert!(reopened.peer_pending(&a.id.id).unwrap().is_empty());
    assert_eq!(reopened.list(&Query::Lane(Lane::Clipboard), 20, 0).len(), 2);
    assert!(lock(&b.clip.writes).is_empty());
}

#[test]
fn a_journaled_clip_file_keeps_its_history_time_when_it_resumes() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.file("delayed.dat", b"clipboard file", false);
    let mut page = conn.page(&None, false);
    page.entries[0].age_ms = 0;
    b.feed.apply_page(&a.id.id, page).unwrap();
    let committed_before = now_ms() / 1_000;
    let wait = 1_000 - now_ms() % 1_000;
    thread::sleep(Duration::from_millis(wait + 5));

    let reopened = Arc::new(SqliteStore::open_in_state_dir(b.dir.path()).unwrap());
    let feed = Host::make_feed(
        &reopened, &b.known, &b.settings, &b.clip, &b.progress, b.dir.path(),
    );
    feed.download_pending(&conn).unwrap();

    let saved = reopened.list(&Query::Lane(Lane::Clipboard), 1, 0);
    assert!(saved[0].created_at <= committed_before);
}

#[test]
fn repeatedly_interrupted_clip_resumes_at_the_saved_offset() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.file("interrupted.dat", &vec![42; 200_000], false);
    b.feed.apply_page(&a.id.id, conn.page(&None, false)).unwrap();

    *lock(&conn.fault) = Fault::Cut;
    for _ in 0..5 {
        assert!(b.feed.download_pending(&conn).is_err());
    }
    assert_eq!(b.store.peer_pending(&a.id.id).unwrap().len(), 1);
    *lock(&conn.fault) = Fault::None;
    b.feed.download_pending(&conn).unwrap();
    assert_eq!(lock(&conn.ranges).last().copied(), Some(130_000));
    assert!(b.store.peer_pending(&a.id.id).unwrap().is_empty());
    assert_eq!(b.history().len(), 1);
}

#[test]
fn history_catch_up_from_another_source_keeps_the_live_file_eligible() {
    let (a, b) = pair();
    let c = Host::new(peer('c', "Other PC"), b.id.clone());
    let sources = [a.id.clone(), c.id.clone()];
    let feed = SyncFeed::new(
        b.store.clone(),
        || FeedPolicy {
            settings: DeviceSyncSettings::default(),
            capture: CapturePolicy::default(),
        },
        move |id| sources.iter().find(|peer| peer.id == id).cloned(),
        b.clip.clone(),
        || panic!("small files are shelf-owned"),
        |_| {},
        |_| false,
    );
    let from_a = Connection::new(&b, &a);
    feed.apply_page(&a.id.id, from_a.page(&None, false)).unwrap();
    a.file("live.dat", b"live file", false);
    let live = from_a.page(&feed.cursor_for(&a.id.id), true);
    assert!(live.live_group.is_some());
    feed.apply_page(&a.id.id, live).unwrap();

    c.text("catch-up from the other computer");
    let from_c = Connection::new(&b, &c);
    feed.apply_page(&c.id.id, from_c.page(&None, false)).unwrap();
    feed.download_pending(&from_a).unwrap();
    let writes = lock(&b.clip.writes);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].files.len(), 1);
    assert_eq!(fs::read(&writes[0].files[0]).unwrap(), b"live file");
}

#[test]
fn byte_limited_clip_feed_leaves_undelivered_groups_for_the_next_page() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    let initial = conn.page(&None, false);
    let body = "text ".repeat(12_000);
    for i in 0..26 {
        a.text(&format!("{i} {body}"));
    }
    let first = conn.page(&Some(initial.cursor), false);
    assert!(!first.entries.is_empty() && first.entries.len() < 26);
    let second = conn.page(&Some(first.cursor), false);
    assert_eq!(first.entries.len() + second.entries.len(), 26);
    assert_eq!(first.entries[0].seq, 1);
    assert_eq!(second.entries.last().unwrap().seq, 26);
}

#[test]
fn late_files_cannot_replace_newer_local_clipboard_and_groups_share_progress() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    pull_clip(&b, &conn, false);
    a.file("large.dat", &vec![12; (8 << 20) + 1], false);
    let page = conn.page(&b.feed.cursor_for(&a.id.id), true);
    b.feed.apply_page(&a.id.id, page).unwrap();
    b.clip.token.fetch_add(1, Ordering::AcqRel);
    b.feed.download_pending(&conn).unwrap();
    assert!(lock(&b.clip.writes).is_empty());
    let progress = lock(&b.progress);
    assert!(matches!(
        progress.first(),
        Some(BatchTransferUpdate::Progress { total: 1, .. })
    ));
    assert!(matches!(
        progress.last(),
        Some(BatchTransferUpdate::Complete {
            total: 1,
            succeeded: 1,
            ..
        })
    ));
}

#[test]
fn changing_or_removing_source_file_leaves_no_stale_blob() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    let changed = a.file("changed.txt", b"original", true);
    let removed = a.file("removed.txt", b"contents", true);
    let page = conn.page(&None, false);
    assert_eq!(page.entries.len(), 2);
    fs::write(changed, b"different length").unwrap();
    fs::remove_file(removed).unwrap();
    b.feed.apply_page(&a.id.id, page).unwrap();
    b.feed.download_pending(&conn).unwrap();
    assert!(b.history().is_empty());
    assert!(b.store.peer_pending(&a.id.id).unwrap().is_empty());
    assert!(conn.page(&None, false).entries.is_empty());
}

#[test]
fn privacy_filters_remove_payloads_on_the_wire() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    let mut policy = capture_policy();
    policy.detect_secrets = false;
    a.capture(
        CaptureInput {
            text: Some("ghp_123456789012345678901234567890123456".into()),
            ..Default::default()
        },
        &policy,
    );
    a.text("protected sample value");
    let protected = a
        .history()
        .into_iter()
        .find(|item| item.payload.as_text() == Some("protected sample value"))
        .unwrap();
    a.store.protect_existing_item(&protected.id).unwrap();
    a.capture(
        CaptureInput {
            text: Some("excluded sample value".into()),
            excluded: true,
            ..Default::default()
        },
        &policy,
    );
    a.capture(
        CaptureInput {
            text: Some("password manager sample".into()),
            source: Some(SourceApp {
                name: "KeePass".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        &policy,
    );
    policy.paused = true;
    a.capture(
        CaptureInput {
            text: Some("paused sample value".into()),
            ..Default::default()
        },
        &policy,
    );
    a.store
        .insert(NewItem::from_text(
            Lane::QuickSend,
            "phone sample value",
            Origin::device("Phone"),
            now_ms() / 1000,
        ))
        .unwrap();
    a.text("shareable sample value");
    let bytes = conn.bytes("peer/feed");
    assert!(bytes
        .windows("shareable sample value".len())
        .any(|part| part == b"shareable sample value"));
    for private in [
        "ghp_",
        "protected sample",
        "excluded sample",
        "password manager",
        "paused sample",
        "phone sample",
    ] {
        assert!(!bytes
            .windows(private.len())
            .any(|part| part == private.as_bytes()));
    }
}

#[test]
fn parked_poll_rechecks_settings_and_permission_and_never_leaks_filtered_types() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    for toggle in [true, false] {
        let cursor = conn.page(&None, false).cursor;
        thread::scope(|scope| {
            let path = format!("peer/feed?after={cursor}&wait=5");
            let connection = &conn;
            let handle = scope.spawn(move || connection.bytes(&path));
            let start = Instant::now();
            while lock(&a.feed.listeners).is_empty() {
                assert!(start.elapsed() < Duration::from_secs(3));
                thread::yield_now();
            }
            if toggle {
                lock(&a.settings).text = false;
            } else {
                lock(&a.known).allow_send = false;
            }
            a.feed.settings_changed();
            a.text("never serialized under new policy");
            let bytes = handle.join().unwrap();
            assert!(!bytes
                .windows(b"never serialized".len())
                .any(|part| part == b"never serialized"));
        });
        lock(&a.settings).text = true;
        a.feed.settings_changed();
    }
}

#[test]
fn send_and_receive_size_and_type_limits_advance_the_cursor() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.text("text type switched off at receiver");
    a.file("too-large.dat", &vec![15; (1 << 20) + 1], false);
    lock(&a.settings).max_file_mb = 1;
    lock(&b.settings).text = false;
    let page = conn.page(&None, false);
    assert_eq!(page.entries.len(), 1);
    b.feed.apply_page(&a.id.id, page).unwrap();
    lock(&b.settings).text = true;
    pull_clip(&b, &conn, true);
    assert!(b.history().is_empty());
}

#[test]
fn macos_remote_marker_filters_mac_peers_and_forget_drops_partials() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.capture(
        CaptureInput {
            text: Some("Universal Clipboard sample".into()),
            remote_clipboard: true,
            ..Default::default()
        },
        &capture_policy(),
    );
    lock(&a.known).os = PeerOs::Macos;
    assert!(conn.page(&None, false).entries.is_empty());
    lock(&a.known).os = PeerOs::Linux;
    assert_eq!(conn.page(&None, false).entries.len(), 1);

    a.file("pending.dat", &vec![22; 100_000], false);
    b.feed
        .apply_page(&a.id.id, conn.page(&None, false))
        .unwrap();
    *lock(&conn.fault) = Fault::Cut;
    assert!(b.feed.download_pending(&conn).is_err());
    b.feed.forget(&a.id.id);
    assert!(b.feed.cursor_for(&a.id.id).is_none());
    assert!(b.store.peer_pending(&a.id.id).unwrap().is_empty());
    assert!(!b
        .store
        .shelf_dir()
        .join("peer-parts")
        .join(&a.id.id)
        .exists());
}

struct Library(Mutex<String>);

impl LibraryFeed for Library {
    fn tip(&self, _: &Peer) -> Option<String> {
        Some(lock(&self.0).clone())
    }

    fn pull(&self, _: &dyn PeerConn, _: &str) -> Result<(), PeerError> {
        Ok(())
    }

    fn handle(&self, _: &Peer, _: &str, req: &mut Request<'_>) -> bool {
        req.respond_empty(204, &[]);
        true
    }
}

#[test]
fn library_tip_wakes_library_only_poll_and_routes_collection_blobs() {
    let (mut a, b) = pair();
    let tip = Arc::new(Library(Mutex::new("epoch.1".into())));
    let Some(feed) = Arc::get_mut(&mut a.feed) else {
        panic!("fixture feed already shared");
    };
    feed.library = Some(tip.clone());
    lock(&a.settings).enabled = false;
    a.text("clip feed excluded from this request");
    let conn = Connection::new(&b, &a);
    thread::scope(|scope| {
        let poll = scope.spawn(|| conn.bytes("peer/feed?clips=0&library=epoch.1&wait=5"));
        let start = Instant::now();
        while lock(&a.feed.listeners).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::yield_now();
        }
        *lock(&tip.0) = "epoch.2".into();
        a.store.wake_peer_feed();
        let bytes = poll.join().unwrap();
        let page: Page = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page.library.as_deref(), Some("epoch.2"));
        assert!(page.entries.is_empty());
    });
    let blob = conn
        .request("GET", "peer/blob/key?item=uid", PeerBody::Empty, WAIT)
        .unwrap();
    assert_eq!(blob.status, 204);
}

#[test]
fn a_new_copy_does_not_wait_for_the_collections() {
    /// Notes what was on the clipboard whenever the collections were read.
    struct Slow(Arc<Clipboard>, Mutex<Vec<usize>>);
    impl LibraryFeed for Slow {
        fn tip(&self, _: &Peer) -> Option<String> {
            None
        }
        fn pull(&self, _: &dyn PeerConn, tip: &str) -> Result<(), PeerError> {
            lock(&self.1).push(lock(&self.0.writes).len());
            if tip == "epoch.2" {
                return Err(PeerError::Stopped);
            }
            Ok(())
        }
        fn handle(&self, _: &Peer, _: &str, _: &mut Request<'_>) -> bool {
            unreachable!()
        }
    }

    let (mut a, mut b) = pair();
    let tip = Arc::new(Library(Mutex::new("epoch.1".into())));
    Arc::get_mut(&mut a.feed).unwrap().library = Some(tip.clone());
    let library = Arc::new(Slow(b.clip.clone(), Mutex::default()));
    Arc::get_mut(&mut b.feed).unwrap().library = Some(library.clone());
    for host in [&a, &b] {
        lock(&host.settings).collections = true;
        lock(&host.known).sync_collections = true;
    }
    let conn = Connection::new(&b, &a);
    thread::scope(|scope| {
        let pull = scope.spawn(|| b.feed.pull(&conn));
        let start = Instant::now();
        while lock(&library.1).is_empty() || lock(&a.feed.listeners).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(100));
        *lock(&tip.0) = "epoch.2".into();
        a.file("report.bin", &[7; 90_000], false);
        assert!(matches!(pull.join().unwrap(), Err(PeerError::Stopped)));
    });
    assert_eq!(*lock(&library.1), [0, 1]);
    assert_eq!(lock(&b.clip.writes)[0].files.len(), 1);
}

#[test]
fn a_copy_made_here_meanwhile_is_newer_than_late_news() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.text("before");
    b.feed.apply_page(&a.id.id, conn.page(&None, false)).unwrap();
    let news = || conn.page(&b.feed.cursor_for(&a.id.id), true);

    b.store.note_own_copy();
    thread::sleep(Duration::from_millis(50));
    a.text("copied there after ours");
    b.feed.apply_page(&a.id.id, news()).unwrap();
    assert_eq!(lock(&b.clip.writes).len(), 1);

    a.text("copied there before ours");
    thread::sleep(Duration::from_millis(50));
    b.store.note_own_copy();
    b.feed.apply_page(&a.id.id, news()).unwrap();
    assert_eq!(lock(&b.clip.writes).len(), 1, "ours stays on the clipboard");
    assert_eq!(b.history().len(), 3);
}

#[test]
fn a_copy_made_here_while_the_answer_is_on_the_way_is_newer() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    a.text("before");
    b.feed.apply_page(&a.id.id, conn.page(&None, false)).unwrap();
    let copies = |there: u64, here: u64| {
        let after = b.feed.cursor_for(&a.id.id).unwrap();
        let path = format!("peer/feed?wait=5&live=1&after={after}");
        let page = thread::scope(|scope| {
            let page = scope.spawn(|| b.feed.ask(&conn, &path).unwrap().unwrap());
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(here));
                b.store.note_own_copy();
            });
            thread::sleep(Duration::from_millis(there));
            a.text(&format!("copied after {there} ms"));
            page.join().unwrap()
        });
        assert!(page.live_group.is_some());
        b.feed.apply_page(&a.id.id, page).unwrap();
        lock(&b.clip.writes).len()
    };
    *lock(&conn.fault) = Fault::Late(Duration::from_millis(600));
    assert_eq!(copies(100, 400), 0, "ours came later");
    *lock(&conn.fault) = Fault::None;
    assert_eq!(copies(601, 100), 1, "waiting for a copy does not make it old");
}

#[test]
fn a_file_that_came_with_the_clipboard_leaves_no_half_from_the_collections() {
    let (a, mut b) = pair();
    let library = crate::peer::library::LibrarySync::new(b.store.clone(), &b.id.id, |_| Some(u64::MAX));
    Arc::get_mut(&mut b.feed).unwrap().library = Some(Arc::new(library.unwrap()));
    let bytes = [7; 90_000];
    a.file("report.bin", &bytes, false);
    // The collections had begun with the same file when their connection was replaced.
    let hash = format!("{:x}", Sha256::digest(bytes));
    let parts = b.store.shelf_dir().join("library-parts").join("other");
    fs::create_dir_all(&parts).unwrap();
    let (half, unrelated) = (parts.join(format!("{hash}.part")), parts.join("0.part"));
    fs::write(&half, &bytes[..50_000]).unwrap();
    fs::write(&unrelated, "x").unwrap();
    let conn = Connection::new(&b, &a);
    pull_clip(&b, &conn, false);
    b.feed.download_pending(&conn).unwrap();
    assert_eq!(b.history().len(), 1);
    assert!(!half.exists());
    assert!(unrelated.exists());
}

#[test]
fn what_is_copied_while_a_page_waits_its_turn_stays() {
    let (a, b) = pair();
    let conn = Connection::new(&b, &a);
    pull_clip(&b, &conn, true);
    let after = b.store.peer_receive_cursor(&a.id.id).unwrap();
    a.text("from the other computer");
    let page = conn.page(&after.map(|c| c.to_string()), true);
    assert!(page.live_group.is_some());
    let busy = b.feed.receive.source(&a.id.id);
    thread::scope(|scope| {
        let guard = lock(&busy);
        let apply = scope.spawn(|| b.feed.apply_page(&a.id.id, page));
        thread::sleep(Duration::from_millis(200));
        b.clip.token.fetch_add(1, Ordering::AcqRel);
        drop(guard);
        apply.join().unwrap().unwrap();
    });
    assert_eq!(b.history().len(), 1);
    assert!(lock(&b.clip.writes).is_empty());
}

#[test]
fn a_failed_library_push_retries_while_the_incoming_poll_stays_open() {
    use std::sync::mpsc;

    struct LibraryPush {
        done: mpsc::SyncSender<()>,
        attempted: AtomicBool,
    }
    impl LibraryFeed for LibraryPush {
        fn tip(&self, _: &Peer) -> Option<String> {
            None
        }

        fn pull(&self, _: &dyn PeerConn, _: &str) -> Result<(), PeerError> {
            unreachable!()
        }

        fn handle(&self, _: &Peer, _: &str, _: &mut Request<'_>) -> bool {
            unreachable!()
        }

        fn push(&self, _: &dyn PeerConn) -> Result<(), PeerError> {
            if !self.attempted.swap(true, Ordering::AcqRel) {
                return Err(local_error("interrupted upload"));
            }
            let _ = self.done.try_send(());
            Ok(())
        }
    }

    struct OneWay(Peer, Mutex<mpsc::Receiver<()>>);
    impl PeerConn for OneWay {
        fn peer(&self) -> Peer {
            self.0.clone()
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
            assert!(path.starts_with("peer/feed?"));
            lock(&self.1)
                .recv_timeout(PUSH_DELAY * 4)
                .map_err(local_error)?;
            Ok(PeerResponse {
                status: 403,
                content_length: Some(0),
                content_range: None,
                etag: None,
                body: Box::new(io::empty()),
            })
        }

        fn stopped(&self) -> bool {
            false
        }

        fn wait_stopped(&self, duration: Duration) -> bool {
            thread::sleep(duration);
            false
        }
    }

    let (mut a, b) = pair();
    let (done, poll) = mpsc::sync_channel(1);
    let feed = Arc::get_mut(&mut a.feed).unwrap();
    feed.library = Some(Arc::new(LibraryPush {
        done,
        attempted: false.into(),
    }));
    assert!(feed.run(Arc::new(OneWay(b.id, Mutex::new(poll)))).is_ok());
}

#[test]
fn principals_without_a_desktop_os_cannot_access_the_clip_feed() {
    let (a, mut b) = pair();
    a.text("desktop-only sample");
    b.id.os = PeerOs::Other;
    lock(&a.known).os = PeerOs::Other;
    let conn = Connection::new(&b, &a);
    let response = conn
        .request("GET", "peer/feed", PeerBody::Empty, WAIT)
        .unwrap();
    assert_eq!(response.status, 403);
}

#[test]
fn the_live_clipboard_stops_in_both_directions_while_all_stays_on_this_device() {
    let (a, b) = pair();
    let all = cloudwind_shelf_core::CategoryId("all".into());
    a.text("before");
    a.store.set_category_shared(&all, false).unwrap();
    assert!(!a.feed.live_clips());
    let conn = Connection::new(&b, &a);
    assert!(a.feed.current_sender(&b.id.id).is_none());
    assert!(conn.page(&None, false).entries.is_empty());

    // Nor does it take what others copy.
    b.text("from the other computer");
    let page = Connection::new(&a, &b).page(&None, false);
    a.feed.apply_page(&b.id.id, page).unwrap();
    assert_eq!(a.history().len(), 1);

    a.store.set_category_shared(&all, true).unwrap();
    pull_clip(&b, &conn, false);
    assert_eq!(b.history().len(), 2);
}
