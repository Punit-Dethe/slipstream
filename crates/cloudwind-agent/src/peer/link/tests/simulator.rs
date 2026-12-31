//! Fault simulator for the headless PC sync stack.
//!
//! Run the default scenarios with a test filter of `peer::link::tests::simulator`.
//! Run `seeded_long_run -- --ignored --nocapture` for 200 seeds, or set
//! `CLOUDWIND_SIM_SEED` and optionally `CLOUDWIND_SIM_STEPS` to replay a run.

use super::*;
use crate::{
    drops::DropStore,
    outbox::{Outbox, Outgoing},
    peer::{
        feed::{now_ms, FeedPolicy, SyncFeed},
        library::LibrarySync,
        quick_send::PeerQuickSend,
        receive::{ClipboardGroup, ClipboardWriter},
    },
    shelf_bridge::ShelfBridge,
};
use cloudwind_shelf_core::{
    capture::{execute_peer_capture, CaptureInput, CapturePolicy},
    now_secs,
    sqlite::SqliteStore,
    CategoryId, Item, ItemStore, Lane, NewItem, Origin, Payload, Query, TestSealer,
};
use proxy::{Fault, Proxy};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{IpAddr, TcpListener, TcpStream},
    path::PathBuf,
};

mod proxy;

const SYNC_LIMIT: Duration = Duration::from_secs(9);

fn wait(label: &str, limit: Duration, mut check: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    loop {
        let ready = check();
        let elapsed = start.elapsed();
        assert!(
            elapsed < limit,
            "{label}: exceeded {limit:?} (took {elapsed:?})"
        );
        if ready {
            return elapsed;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn timed(label: &str, limit: Duration, check: impl FnMut() -> bool) -> Duration {
    let elapsed = wait(label, limit, check);
    eprintln!(
        "simulator {label}: {:.0} ms (limit {:.0} ms)",
        elapsed.as_secs_f64() * 1000.0,
        limit.as_secs_f64() * 1000.0
    );
    elapsed
}

#[derive(Default)]
struct Clipboard(Mutex<Vec<String>>);

impl ClipboardWriter for Clipboard {
    fn token(&self) -> Option<u64> {
        Some(self.0.lock().unwrap().len() as u64)
    }

    fn write(&self, expected: u64, group: &ClipboardGroup) -> bool {
        let mut writes = self.0.lock().unwrap();
        if expected != writes.len() as u64 {
            return false;
        }
        if let Some(text) = &group.text {
            writes.push(text.clone());
        }
        true
    }
}

/// The same wiring as the TLS peer integration tests, with an advertised proxy address and
/// the production Quick Send hook. Only the platform clipboard and the local vault sealer
/// are replaced. There is no shell, UI, OS discovery, Google sign-in or live relay.
struct Computer {
    agent: Agent,
    store: Arc<SqliteStore>,
    library: Arc<LibrarySync>,
    ranges: Arc<Mutex<Vec<u64>>>,
    feed: Arc<SyncFeed>,
    clipboard: Arc<Clipboard>,
}

impl Computer {
    fn open(dir: Arc<TempDir>, name: &str, advertised: SocketAddr) -> Self {
        Self::open_path(dir.path(), Some(dir.clone()), name, advertised)
    }

    fn open_path(
        path: &Path,
        owner: Option<Arc<TempDir>>,
        name: &str,
        advertised: SocketAddr,
    ) -> Self {
        let store = Arc::new(
            SqliteStore::open_in_state_dir(path)
                .unwrap()
                .with_sealer(Arc::new(TestSealer::default())),
        );
        let identity = lan::load_or_create_identity(path).unwrap();
        let devices = Arc::new(OnceLock::<Weak<PeerManager>>::new());
        let allowed = devices.clone();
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
        let received = path.join("received");
        fs::create_dir_all(&received).unwrap();
        let outbox = Arc::new(Outbox::open(path).unwrap());
        let lookup = devices.clone();
        let settings = devices.clone();
        let clipboard = Arc::new(Clipboard::default());
        let feed = Arc::new(
            SyncFeed::new(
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
                {
                    let received = received.clone();
                    move || received.clone()
                },
                |_| {},
                |_| false,
            )
            .with_library(library.clone())
            .with_outbox_signal({
                let outbox = outbox.clone();
                move |id| outbox.pending_generation_for(&format!("peer:{id}"))
            }),
        );
        let (server, addr) = lan::start(&identity, "127.0.0.1", 0).unwrap();
        let IpAddr::V4(ip) = advertised.ip() else {
            unreachable!()
        };
        let manager = PeerManager::new(
            path,
            &identity,
            name.into(),
            advertised.port(),
            DeviceSyncSettings {
                enabled: true,
                collections: true,
                ..Default::default()
            },
            feed.clone(),
            false,
            Box::new(move || vec![ip]),
        )
        .unwrap();
        assert!(devices.set(Arc::downgrade(&manager)).is_ok());
        let runtime = Arc::new(Runtime::new(
            None,
            received.clone(),
            3600,
            advertised.port(),
            0,
            identity.fingerprint.clone(),
            None,
            String::new(),
        ));
        runtime.load_identity_prefs(Some(name.into()));
        assert!(runtime.peers.set(manager.clone()).is_ok());
        let phones = Arc::new(PairedDevices::load(path, None).unwrap());
        runtime.set_paired_devices(phones.clone());
        manager.set_outbox(&outbox);
        assert!(runtime.outbox.set(outbox.clone()).is_ok());
        let drops = Arc::new(DropStore::load(path).unwrap());
        let bridge = Arc::new(ShelfBridge::new(
            store.clone(),
            runtime.quick_send_ttl_secs(),
        ));
        drops.set_observer(bridge.clone());
        assert!(runtime.shelf_bridge.set(bridge).is_ok());
        let lan = Arc::new(
            lan::Lan::new(
                Arc::new(State::load(path).unwrap()),
                &LibraryKey::generate(),
            )
            .with_runtime(runtime)
            .with_paired_devices(phones.clone())
            .with_outbox(Some(outbox.clone()))
            .with_drops(drops, received)
            .with_shelf_store(Some(store.clone())),
        );
        let listener = feed.clone();
        let quick = PeerQuickSend::new(lan.clone(), outbox.clone(), move |id| {
            listener.has_listener(id)
        });
        manager.set_quick_send(quick.clone());
        let wake_store = store.clone();
        let weak_quick = Arc::downgrade(&quick);
        outbox.set_peer_ready_hook(Some(Arc::new(move |id| {
            if id.starts_with("peer:") {
                wake_store.wake_peer_feed();
                if let Some(quick) = weak_quick.upgrade() {
                    quick.on_outbox_ready(id);
                }
            }
        })));
        let serving = server.clone();
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let observed = ranges.clone();
        let worker = thread::spawn(move || {
            serving.serve(
                Arc::new(move |req: &mut lan_http::Request<'_>| {
                    if req.path.starts_with("/lan/v1/peer/blob/") {
                        if let Some(offset) = req.header("Range").and_then(|value| {
                            value
                                .strip_prefix("bytes=")?
                                .strip_suffix('-')?
                                .parse()
                                .ok()
                        }) {
                            observed.lock().unwrap().push(offset);
                        }
                    }
                    lan.handle(req);
                }),
                Arc::new(|| {}),
            );
        });
        let agent = Agent {
            manager,
            identity,
            server,
            worker: Some(worker),
            phones,
            outbox,
            _dir: owner,
        };
        assert_eq!(agent.address(), addr);
        Self {
            agent,
            store,
            library,
            feed,
            clipboard,
            ranges,
        }
    }

    fn id(&self) -> &str {
        &self.agent.identity.fingerprint
    }

    fn connected(&self, other: &Self) -> bool {
        self.agent
            .manager
            .entries
            .lock()
            .unwrap()
            .get(other.id())
            .is_some_and(|entry| entry.dial_ok)
    }

    fn pair(&self, other: &Self, endpoint: SocketAddr) {
        let card = other.agent.open_card();
        self.agent.pair_at(card["code"].as_str().unwrap(), endpoint);
        other.agent.manager.add.close(&other.agent.manager);
    }

    fn category(&self, name: &str) -> Option<CategoryId> {
        self.store
            .categories()
            .into_iter()
            .find(|cat| cat.name == name)
            .map(|cat| cat.id)
    }

    fn create_category(&self, name: &str) -> CategoryId {
        self.store
            .sync_create_category(name, name, None)
            .unwrap()
            .category
            .id
    }

    fn note(&self, category: &str, text: &str) -> Item {
        self.store
            .insert(
                NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), now_secs())
                    .in_category(Some(self.category(category).unwrap())),
            )
            .unwrap()
    }

    fn file(&self, category: &str, name: &str, bytes: &[u8]) -> Item {
        let (path, hash) = self
            .store
            .write_owned_file_from(name, &mut &*bytes, bytes.len() as u64)
            .unwrap();
        self.store
            .insert(
                NewItem::from_file(
                    Lane::Clipboard,
                    path,
                    bytes.len() as u64,
                    "application/octet-stream",
                    Some(hash),
                    Origin::pc(None),
                    now_secs(),
                )
                .in_category(Some(self.category(category).unwrap())),
            )
            .unwrap()
    }

    fn capture(&self, text: &str) {
        execute_peer_capture(
            &self.store,
            CaptureInput {
                text: Some(text.into()),
                ..Default::default()
            },
            &CapturePolicy {
                enabled: true,
                ..Default::default()
            },
            now_ms(),
        )
        .unwrap();
    }
}

struct Node {
    computer: Option<Computer>,
    proxy: Proxy,
    dir: Arc<TempDir>,
    name: &'static str,
}

impl Node {
    fn new(name: &'static str) -> Self {
        let mut node = Self {
            computer: None,
            proxy: Proxy::bind(Ipv4Addr::LOCALHOST),
            dir: Arc::new(TempDir::new().unwrap()),
            name,
        };
        node.start();
        node
    }

    fn start(&mut self) {
        assert!(self.computer.is_none());
        let computer = Computer::open(self.dir.clone(), self.name, self.proxy.address());
        self.proxy.target(computer.agent.address());
        self.computer = Some(computer);
    }

    fn stop(&mut self) {
        self.proxy.set(Fault::Cut);
        self.computer.take();
    }

    fn pc(&self) -> &Computer {
        self.computer.as_ref().unwrap()
    }

    fn pair(&self, other: &Node) {
        self.pc().pair(other.pc(), other.proxy.address());
    }
}

fn pair() -> [Node; 2] {
    let a = Node::new("Simulator A");
    let b = Node::new("Simulator B");
    a.pair(&b);
    wait("both TLS feed polls parked", SYNC_LIMIT, || {
        a.pc().feed.has_listener(b.pc().id()) && b.pc().feed.has_listener(a.pc().id())
    });
    assert!(a.proxy.accepted() > 0 && b.proxy.accepted() > 0);
    [a, b]
}

fn fault_all(nodes: &[Node], fault: Fault) {
    for node in nodes {
        node.proxy.set(fault);
    }
}

fn items(store: &SqliteStore, query: Query) -> Vec<Item> {
    store.list(&query, 1000, 0)
}

fn find(store: &SqliteStore, text: &str) -> Option<Item> {
    items(store, Query::All)
        .into_iter()
        .find(|item| item.payload.as_text() == Some(text))
}

fn has_file(store: &SqliteStore, name: &str, bytes: &[u8]) -> bool {
    items(store, Query::All)
        .into_iter()
        .any(|item| match item.payload {
            Payload::File {
                path,
                name: found,
                size,
                ..
            } if found == name => {
                size == bytes.len() as u64 && fs::read(path).is_ok_and(|actual| actual == bytes)
            }
            _ => false,
        })
}

fn partials(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path.is_dir() {
            found.extend(partials(&path));
        } else if path
            .extension()
            .is_some_and(|ext| ext == "part" || ext == "tmp")
        {
            found.push(path);
        }
    }
    found
}

fn drained(nodes: &[Node]) -> bool {
    nodes.iter().all(|node| {
        partials(node.dir.path()).is_empty()
            && node.pc().library.transfers_idle()
            && nodes
                .iter()
                .filter(|other| !std::ptr::eq(node, *other))
                .all(|other| {
                    node.pc()
                        .store
                        .library_pending(other.pc().id(), "", 1)
                        .unwrap()
                        .is_empty()
                        && node
                            .pc()
                            .store
                            .peer_pending(other.pc().id())
                            .unwrap()
                            .is_empty()
                        && node
                            .pc()
                            .agent
                            .outbox
                            .pending_generation_for(&format!("peer:{}", other.pc().id()))
                            .is_none()
                })
    })
}

#[test]
fn live_and_away_clipboard_and_library_catch_up() {
    let [a, b] = pair();
    a.pc().capture("live text");
    timed("live clipboard and history", Duration::from_secs(3), || {
        find(&b.pc().store, "live text").is_some()
            && b.pc().clipboard.0.lock().unwrap().as_slice() == ["live text"]
    });
    let nodes = [a, b];
    fault_all(&nodes, Fault::Cut);
    let [a, b] = &nodes;
    a.pc().create_category("Notes");
    a.pc().note("Notes", "saved while away");
    a.pc().capture("copied while away");
    assert!(find(&b.pc().store, "saved while away").is_none());
    fault_all(&nodes, Fault::Healthy);
    timed("offline clipboard and library catch-up", SYNC_LIMIT, || {
        find(&b.pc().store, "copied while away").is_some()
            && find(&b.pc().store, "saved while away")
                .is_some_and(|item| item.category == b.pc().category("Notes"))
    });
    assert_eq!(*b.pc().clipboard.0.lock().unwrap(), ["live text"]);
    wait("idle after offline catch-up", SYNC_LIMIT, || {
        drained(&nodes)
    });
}

#[test]
fn offline_edit_delete_move_and_star_with_clock_skew() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Inbox");
    a.pc().create_category("Done");
    let removed = a.pc().note("Inbox", "remove this");
    let moved = a.pc().note("Inbox", "move this");
    let edited = a.pc().note("Inbox", "edit this");
    wait("second PC knows Inbox", SYNC_LIMIT, || {
        b.pc().category("Inbox").is_some()
    });
    let b_removed = b.pc().note("Inbox", "remove on the second PC");
    wait("initial conflict fixtures", SYNC_LIMIT, || {
        find(&b.pc().store, "edit this").is_some()
            && find(&b.pc().store, "remove this").is_some()
            && find(&b.pc().store, "move this").is_some()
            && find(&a.pc().store, "remove on the second PC").is_some()
            && b.pc().category("Done").is_some()
    });
    let b_edited = find(&b.pc().store, "edit this").unwrap();
    let b_moved = find(&b.pc().store, "move this").unwrap();
    fault_all(&nodes, Fault::Cut);
    a.pc().store.delete(&removed.id).unwrap();
    a.pc().store.set_favorite(&edited.id, true).unwrap();
    a.pc()
        .store
        .set_category(&moved.id, a.pc().category("Done"))
        .unwrap();
    a.pc()
        .store
        .update_item(&edited.id, Some("earlier edit".into()), None)
        .unwrap();
    b.pc()
        .store
        .set_library_clock_offset(3 * 60 * 1000)
        .unwrap();
    b.pc().store.delete(&b_removed.id).unwrap();
    b.pc().store.set_favorite(&b_moved.id, true).unwrap();
    b.pc()
        .store
        .update_item(&b_edited.id, Some("later edit".into()), None)
        .unwrap();
    b.pc()
        .store
        .set_category(&b_edited.id, b.pc().category("Done"))
        .unwrap();
    fault_all(&nodes, Fault::Healthy);
    timed(
        "offline field merge with three-minute skew",
        SYNC_LIMIT,
        || {
            nodes.iter().all(|node| {
                let pc = node.pc();
                find(&pc.store, "remove this").is_none()
                    && find(&pc.store, "remove on the second PC").is_none()
                    && find(&pc.store, "earlier edit").is_none()
                    && find(&pc.store, "later edit")
                        .is_some_and(|item| item.favorite && item.category == pc.category("Done"))
                    && find(&pc.store, "move this")
                        .is_some_and(|item| item.favorite && item.category == pc.category("Done"))
            })
        },
    );
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

#[test]
fn concurrent_collection_rename_then_delete() {
    let nodes = pair();
    let [a, b] = &nodes;
    let retired = a.pc().create_category("Retired");
    a.pc().note("Retired", "kept in history");
    wait("initial collection fixtures", SYNC_LIMIT, || {
        find(&b.pc().store, "kept in history").is_some()
    });
    fault_all(&nodes, Fault::Cut);
    a.pc()
        .store
        .update_category(&retired, Some("Renamed"), None)
        .unwrap();
    b.pc().store.set_library_clock_offset(120_000).unwrap();
    b.pc()
        .store
        .delete_category(&b.pc().category("Retired").unwrap())
        .unwrap();
    fault_all(&nodes, Fault::Healthy);
    timed("collection rename versus delete", SYNC_LIMIT, || {
        nodes.iter().all(|node| {
            let pc = node.pc();
            pc.category("Renamed").is_none()
                && pc.category("Retired").is_none()
                && find(&pc.store, "kept in history").is_some_and(|item| item.category.is_none())
        })
    });
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

#[test]
fn same_clip_copied_while_apart() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Notes");
    wait("both PCs know Notes", SYNC_LIMIT, || {
        b.pc().category("Notes").is_some()
    });
    fault_all(&nodes, Fault::Cut);
    for pc in [a.pc(), b.pc()] {
        pc.capture("copied independently");
        let copy = find(&pc.store, "copied independently").unwrap();
        pc.store
            .set_category(&copy.id, pc.category("Notes"))
            .unwrap();
    }
    fault_all(&nodes, Fault::Healthy);
    let start = Instant::now();
    timed("same clipboard content deduplicates", SYNC_LIMIT, || {
        nodes.iter().all(|node| {
            let pc = node.pc();
            let copies: Vec<_> = items(&pc.store, Query::All)
                .into_iter()
                .filter(|item| item.payload.as_text() == Some("copied independently"))
                .collect();
            if start.elapsed() > SYNC_LIMIT - Duration::from_millis(15) {
                eprintln!(
                    "{} sees {} matching rows: {:?}",
                    node.name,
                    copies.len(),
                    copies
                        .iter()
                        .map(|item| (&item.id, &item.category))
                        .collect::<Vec<_>>()
                );
            }
            copies.len() == 1 && copies[0].category == pc.category("Notes")
        })
    });
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
    // Two unmerged local rows could already look identical. Require both to have learned an alias.
    timed(
        "both replicas learn the duplicate alias",
        SYNC_LIMIT,
        || {
            nodes.iter().all(|node| {
                node.pc()
                    .store
                    .library_changes(None, 500)
                    .unwrap()
                    .items
                    .iter()
                    .any(|item| !item.aliases.is_empty())
            })
        },
    );
}

#[test]
fn two_hundred_rapid_items() {
    let [a, b] = pair();
    a.pc().create_category("Burst");
    let start = Instant::now();
    let expected: BTreeSet<_> = (0..200).map(|n| format!("burst {n:03}")).collect();
    for text in &expected {
        a.pc().note("Burst", text);
        a.pc().capture(text);
    }
    // A busy computer may take long for all of them, but they never stop coming. What came in
    // together shows up together: seen 7 s for one such batch beside other tests.
    let limit = Duration::from_secs(30);
    let (mut arrived, mut last) = (0, Instant::now());
    loop {
        let received: BTreeSet<_> = b
            .pc()
            .category("Burst")
            .map(|cat| items(&b.pc().store, Query::Category(cat)))
            .unwrap_or_default()
            .iter()
            .filter_map(|item| item.payload.as_text().map(str::to_owned))
            .collect();
        if received == expected {
            break;
        }
        if received.len() > arrived {
            (arrived, last) = (received.len(), Instant::now());
        }
        assert!(
            last.elapsed() < limit,
            "nothing new for {limit:?} after {arrived} of 200 items"
        );
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "only {arrived} of 200 items after {:?}",
            start.elapsed()
        );
        thread::sleep(Duration::from_millis(10));
    }
    eprintln!(
        "simulator 200 items from first insertion: {} ms",
        start.elapsed().as_millis()
    );
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

#[test]
fn locked_collection_stays_hidden_and_opens_on_other_pc() {
    let [a, b] = pair();
    let hidden = a.pc().create_category("Locked");
    let note = a.pc().note("Locked", "a simulated private note");
    a.pc().store.make_vault().unwrap();
    a.pc().store.set_category_locked(&hidden, true).unwrap();
    a.pc().store.settle_collection(&hidden).unwrap();
    timed("locked note and vault sync", SYNC_LIMIT, || {
        let Some(cat) = b.pc().category("Locked") else {
            return false;
        };
        b.pc().store.category_locked(&cat)
            && b.pc().store.has_vault().unwrap()
            // It can come before it was locked, and a moment later as what is encrypted.
            && matches!(
                &b.pc().store.open_locked_items().unwrap().0[..],
                [item] if item.envelope.is_some()
            )
    });
    for pc in [a.pc(), b.pc()] {
        assert!(find(&pc.store, "a simulated private note").is_none());
        let (locked, missing) = pc.store.open_locked_items().unwrap();
        assert_eq!(missing, 0);
        assert_eq!(locked.len(), 1);
        assert_eq!(
            locked[0]
                .envelope
                .as_ref()
                .and_then(|envelope| envelope.text.as_deref()),
            Some("a simulated private note")
        );
    }
    assert!(a.pc().store.is_locked_item(&note.id));
}

#[test]
fn quick_send_queued_while_away() {
    let nodes = pair();
    let [a, b] = &nodes;
    fault_all(&nodes, Fault::Refuse);
    assert!(TcpStream::connect_timeout(&b.proxy.address(), Duration::from_millis(100)).is_err());
    let target = format!("peer:{}", b.pc().id());
    let file = a.dir.path().join("outgoing.bin");
    let bytes = file_bytes(4, 300_000);
    fs::write(&file, &bytes).unwrap();
    a.pc()
        .agent
        .outbox
        .enqueue_for(
            std::slice::from_ref(&target),
            vec![
                Outgoing::Text("queued while offline".into()),
                Outgoing::File {
                    path: file,
                    name: "outgoing.bin".into(),
                    mime: "application/octet-stream".into(),
                },
            ],
        )
        .unwrap();
    a.pc().agent.outbox.wait_staging_idle();
    assert_eq!(a.pc().agent.outbox.list_for_push(&target).unwrap().len(), 2);
    assert!(items(&b.pc().store, Query::Lane(Lane::QuickSend)).is_empty());
    fault_all(&nodes, Fault::Healthy);
    timed(
        "Quick Send text, file and receipt after refusal",
        SYNC_LIMIT,
        || {
            items(&b.pc().store, Query::Lane(Lane::QuickSend)).len() == 2
                && find(&b.pc().store, "queued while offline").is_some()
                && has_file(&b.pc().store, "outgoing.bin", &bytes)
                && drained(&nodes)
                && [a, b].iter().all(|node| {
                    node.pc()
                        .agent
                        .manager
                        .quick_send
                        .get()
                        .unwrap()
                        .transfers_idle()
                })
        },
    );
    assert!(items(&a.pc().store, Query::Lane(Lane::QuickSend)).is_empty());
}

#[test]
fn both_restart_in_either_order() {
    for order in [[0, 1], [1, 0]] {
        let mut nodes = pair();
        let ids = nodes.each_ref().map(|node| node.pc().id().to_owned());
        fault_all(&nodes, Fault::Cut);
        for (index, node) in nodes.iter().enumerate() {
            node.pc().create_category(&format!("Folder {index}"));
            node.pc().note(
                &format!("Folder {index}"),
                &format!("before both restart {index}"),
            );
        }
        for node in &mut nodes {
            node.stop();
        }
        let began = Instant::now();
        for index in order {
            nodes[index].start();
            assert_eq!(nodes[index].pc().id(), ids[index]);
            nodes[index].proxy.set(Fault::Healthy);
        }
        timed(&format!("both restart {order:?}"), SYNC_LIMIT, || {
            nodes.iter().all(|node| {
                (0..2).all(|index| {
                    find(&node.pc().store, &format!("before both restart {index}")).is_some()
                })
            })
        });
        assert!(began.elapsed() < SYNC_LIMIT);
        assert_eq!(snapshot(nodes[0].pc()), snapshot(nodes[1].pc()));
    }
}

#[test]
fn changes_ip_and_learns_new_endpoint() {
    let [a, mut b] = pair();
    let old = b.proxy.address();
    let id = b.pc().id().to_owned();
    b.stop();
    // macOS doesn't route the entire 127/8 block without configuring the host.
    let ip = if cfg!(target_os = "macos") {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::new(127, 0, 0, 2)
    };
    b.proxy = Proxy::bind(ip);
    b.start();
    assert_ne!(old, b.proxy.address());
    assert_eq!(id, b.pc().id());
    b.pc().create_category("After address change");
    b.pc().note("After address change", "new route");
    a.pc()
        .agent
        .manager
        .discovery
        .lock()
        .unwrap()
        .nearby
        .insert(
            id.clone(),
            Nearby {
                id: id.clone(),
                fullname: "simulator".into(),
                name: b.name.into(),
                os: b.pc().agent.manager.device().os,
                endpoints: vec![b.proxy.address()],
                add: None,
            },
        );
    a.pc().agent.manager.wake_link(&id, true);
    timed(
        "discovery hint to new address and catch-up",
        SYNC_LIMIT,
        || {
            let active_address = a.pc().agent.manager.entries.lock().unwrap()[&id]
                .connection
                .upgrade()
                .map(|conn| conn.client.address);
            active_address == Some(b.proxy.address())
                && a.pc().connected(b.pc())
                && find(&a.pc().store, "new route").is_some()
                && a.pc()
                    .agent
                    .manager
                    .store
                    .get(&id)
                    .is_some_and(|peer| peer.port == b.proxy.address().port())
        },
    );
    assert!(b.proxy.accepted() > 0);
}

#[test]
fn third_pc_gets_changes_relayed_by_second_while_first_is_absent() {
    let [mut a, b] = pair();
    a.pc().create_category("Relay");
    let bytes = file_bytes(9, 180_000);
    a.pc().note("Relay", "relay this");
    a.pc().file("Relay", "relayed.bin", &bytes);
    wait("middle node has origin bytes", SYNC_LIMIT, || {
        has_file(&b.pc().store, "relayed.bin", &bytes)
    });
    a.stop();
    let c = Node::new("Simulator C");
    b.pair(&c);
    timed(
        "relayed note and file while origin is down",
        SYNC_LIMIT,
        || {
            find(&c.pc().store, "relay this").is_some()
                && has_file(&c.pc().store, "relayed.bin", &bytes)
        },
    );
    assert_eq!(snapshot(b.pc()), snapshot(c.pc()));
    assert!(a.computer.is_none());
}

fn file_bytes(seed: u64, size: usize) -> Vec<u8> {
    use rand::{rngs::StdRng, RngCore, SeedableRng};
    let mut bytes = vec![0; size];
    StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
    bytes
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Visible {
    value: String,
    title: Option<String>,
    favorite: bool,
    collections: Vec<String>,
}

fn snapshot(pc: &Computer) -> (Vec<(String, Option<String>, bool)>, Vec<Visible>) {
    let categories: BTreeMap<_, _> = pc
        .store
        .categories()
        .into_iter()
        .map(|cat| {
            let locked = pc.store.category_locked(&cat.id);
            (cat.id, (cat.name, cat.color, locked))
        })
        .collect();
    let mut labels: Vec<_> = categories.values().cloned().collect();
    labels.sort();
    let mut visible = Vec::new();
    for item in items(&pc.store, Query::All) {
        if item.category.is_none() {
            continue;
        }
        let mut collections: Vec<_> = item
            .all_categories()
            .iter()
            .filter_map(|cat| categories.get(cat).map(|v| v.0.clone()))
            .collect();
        collections.sort();
        let value = match &item.payload {
            Payload::File {
                path, name, size, ..
            } => match fs::read(path) {
                Ok(bytes) => format!(
                    "file:{name}:{size}:{}:{:x}",
                    bytes.len(),
                    Sha256::digest(bytes)
                ),
                Err(_) => format!("missing:{name}"),
            },
            Payload::PendingFile { name, .. } => format!("pending:{name}"),
            payload => format!("text:{}", payload.as_text().unwrap()),
        };
        visible.push(Visible {
            value,
            title: item.custom_title,
            favorite: item.favorite,
            collections,
        });
    }
    visible.sort();
    (labels, visible)
}

fn download_only(a: &Node, b: &Node) {
    b.proxy.set(Fault::Refuse);
    wait("only receiver can dial", SYNC_LIMIT, || {
        !a.pc().connected(b.pc())
            && b.pc().connected(a.pc())
            && a.pc().feed.has_listener(b.pc().id())
    });
}

fn partial_size(path: &Path) -> u64 {
    partials(path)
        .into_iter()
        .filter_map(|path| fs::metadata(path).ok().map(|m| m.len()))
        .max()
        .unwrap_or(0)
}

#[test]
fn large_file_cuts_at_10_50_and_99_percent() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Files");
    wait("file category ready", SYNC_LIMIT, || {
        b.pc().category("Files").is_some()
    });
    download_only(a, b);
    let size = 4 * 1024 * 1024;
    for percent in [10, 50, 99] {
        let name = format!("cut-{percent}.bin");
        let bytes = file_bytes(percent as u64, size);
        let budget = size * percent / 100;
        a.proxy.set(Fault::CutAfter(budget));
        a.pc().file("Files", &name, &bytes);
        timed(&format!("cut at {percent}%"), SYNC_LIMIT, || {
            a.proxy.cut_finished()
        });
        let mut saved = 0;
        wait("receiver saved a resumable file prefix", SYNC_LIMIT, || {
            saved = partial_size(b.dir.path());
            !b.pc().connected(a.pc()) && saved > 0
        });
        // The cut counts ciphertext including HTTP, TLS framing and feed replies. Cross-check
        // the actual saved plaintext prefix to ensure this was a file cut, not a metadata cut.
        assert!(
            saved.abs_diff(budget as u64) < 96 * 1024,
            "{percent}%: expected {budget} wire bytes, saved {saved} file bytes"
        );
        assert!(!has_file(&b.pc().store, &name, &bytes));
        a.proxy.set(Fault::Healthy);
        let diagnostic = Instant::now();
        timed(&format!("resume at {percent}%"), SYNC_LIMIT, || {
            let have = has_file(&b.pc().store, &name, &bytes);
            let clean = drained(&nodes);
            if diagnostic.elapsed() > SYNC_LIMIT - Duration::from_millis(30) {
                eprintln!("resume have {have} clean {clean}, partial {} saved {saved}, ranges {:?}, connected {}, snapshot {:?}",
                    partial_size(b.dir.path()), a.pc().ranges.lock().unwrap(), b.pc().connected(a.pc()), snapshot(b.pc()));
            }
            have && clean
        });
        assert!(
            a.pc().ranges.lock().unwrap().contains(&saved),
            "missing Range request for {saved}"
        );
    }
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

#[test]
fn short_black_hole_heals_on_the_parked_link() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Black hole");
    wait("black-hole category ready", SYNC_LIMIT, || {
        b.pc().category("Black hole").is_some()
    });
    // The last of the usual connections may open a moment after the first sync.
    let accepted = || [a.proxy.accepted(), b.proxy.accepted()];
    let (mut accepts, mut settled) = (accepted(), Instant::now());
    wait("connections settled", SYNC_LIMIT, || {
        if accepted() != accepts {
            (accepts, settled) = (accepted(), Instant::now());
        }
        settled.elapsed() > Duration::from_millis(500)
    });
    fault_all(&nodes, Fault::BlackHole);
    a.pc().note("Black hole", "short interruption");
    thread::sleep(Duration::from_millis(120));
    assert!(find(&b.pc().store, "short interruption").is_none());
    assert!(a.pc().connected(b.pc()) && b.pc().connected(a.pc()));
    fault_all(&nodes, Fault::Healthy);
    timed("short black-hole catch-up", SYNC_LIMIT, || {
        find(&b.pc().store, "short interruption").is_some()
    });
    assert_eq!(accepted(), accepts);
}

#[test]
#[ignore = "uses the unmodified 50-second HTTP poll deadline and 60-second inbound presence window"]
fn persistent_black_hole_reports_offline_and_recovers() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Black hole");
    wait("black-hole category ready", SYNC_LIMIT, || {
        b.pc().category("Black hole").is_some()
    });
    fault_all(&nodes, Fault::BlackHole);
    let began = Instant::now();
    a.pc().note("Black hole", "long interruption");
    timed(
        "black-hole detection on both outgoing links",
        Duration::from_secs(55),
        || !a.pc().connected(b.pc()) && !b.pc().connected(a.pc()),
    );
    timed(
        "black-hole offline state after detection",
        Duration::from_secs(30),
        || {
            [a, b].iter().all(|node| {
                node.pc()
                    .agent
                    .manager
                    .entries
                    .lock()
                    .unwrap()
                    .values()
                    .all(|entry| entry.state == PeerState::Offline)
            })
        },
    );
    eprintln!(
        "simulator black-hole start to offline on both PCs: {} ms",
        began.elapsed().as_millis()
    );
    assert!(find(&b.pc().store, "long interruption").is_none());
    fault_all(&nodes, Fault::Healthy);
    timed(
        "long black-hole reconnect and catch-up",
        Duration::from_secs(35),
        || {
            a.pc().connected(b.pc())
                && b.pc().connected(a.pc())
                && find(&b.pc().store, "long interruption").is_some()
        },
    );
    assert_eq!(snapshot(a.pc()), snapshot(b.pc()));
}

mod cloud_routes;
mod process;
mod random;

#[test]
fn partial_from_first_source_is_removed_when_a_second_source_finishes() {
    let [a, b] = pair();
    a.pc().create_category("Files");
    let bytes = file_bytes(8, 1024 * 1024);
    a.pc().file("Files", "alternate.bin", &bytes);
    wait("alternate source has verified bytes", SYNC_LIMIT, || {
        has_file(&b.pc().store, "alternate.bin", &bytes)
    });
    b.proxy.set(Fault::Cut);
    let c = Node::new("Simulator C");
    c.proxy.set(Fault::Cut);
    a.proxy.set(Fault::CutAfter(256 * 1024));
    c.pair(&a);
    timed("first source interrupted", SYNC_LIMIT, || {
        a.proxy.cut_finished() && partial_size(c.dir.path()) > 0
    });
    b.proxy.set(Fault::Healthy);
    timed("alternate source completed the file", SYNC_LIMIT, || {
        has_file(&c.pc().store, "alternate.bin", &bytes)
            && c.pc().library.transfers_idle()
            && partials(c.dir.path()).is_empty()
    });
    assert_eq!(snapshot(a.pc()), snapshot(c.pc()));
}

#[test]
fn file_deleted_during_interruption_releases_partial() {
    let nodes = pair();
    let [a, b] = &nodes;
    a.pc().create_category("Files");
    wait("delete fixture category", SYNC_LIMIT, || {
        b.pc().category("Files").is_some()
    });
    download_only(a, b);
    a.proxy.set(Fault::CutAfter(256 * 1024));
    let file = a.pc().file(
        "Files",
        "delete-during-transfer.bin",
        &file_bytes(81, 1024 * 1024),
    );
    wait("a partial exists before the deletion", SYNC_LIMIT, || {
        a.proxy.cut_finished() && partial_size(b.dir.path()) > 0
    });
    a.pc().store.delete(&file.id).unwrap();
    a.proxy.set(Fault::Healthy);
    timed(
        "deleted file is gone from both libraries",
        SYNC_LIMIT,
        || {
            snapshot(a.pc()) == snapshot(b.pc())
                && b.pc()
                    .store
                    .library_pending(a.pc().id(), "", 1)
                    .unwrap()
                    .is_empty()
        },
    );
    // The part goes a moment after the entry.
    timed("no part is left of the deleted file", SYNC_LIMIT, || {
        partials(b.dir.path()).is_empty()
    });
}
