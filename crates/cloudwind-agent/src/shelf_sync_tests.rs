//! Shared-category sync over the real pinned-TLS LAN server (`/lan/v1/shelf/*`).

use std::{fs, thread};

use cloudwind_core::LibraryKey;
use cloudwind_shelf_core::ItemStore;
use serde_json::{json, Value};

use super::*;
use crate::{
    drops::DropStore,
    lan::{self, Lan},
    runtime::Runtime,
    shelf_runtime::{LogShelfUi, ShelfRuntime},
    state::State,
};

struct Env {
    _dir: tempfile::TempDir,
    runtime: Arc<Runtime>,
    shelf: ShelfRuntime,
    server: Arc<crate::lan_http::Server>,
    thread: Option<thread::JoinHandle<()>>,
    client: ureq::Agent,
    base: String,
    auth: String,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.runtime.request_shutdown();
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Env {
    fn req(&self, method: &str, path: &str) -> ureq::Request {
        self.client
            .request(method, &format!("{}{path}", self.base))
            .set("Authorization", &self.auth)
    }

    fn json(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        match self.req(method, path).send_json(body) {
            Ok(r) => (r.status(), r.into_json().unwrap_or(Value::Null)),
            Err(ureq::Error::Status(s, r)) => (s, r.into_json().unwrap_or(Value::Null)),
            Err(e) => panic!("{e}"),
        }
    }

    fn status(&self, r: Result<ureq::Response, ureq::Error>) -> u16 {
        match r {
            Ok(r) => r.status(),
            Err(ureq::Error::Status(s, _)) => s,
            Err(e) => panic!("{e}"),
        }
    }

    fn changes(&self, query: &str) -> Value {
        self.req("GET", &format!("/shelf/changes{query}"))
            .call()
            .unwrap()
            .into_json()
            .unwrap()
    }

    fn dir(&self) -> &std::path::Path {
        self._dir.path()
    }

    fn store(&self) -> Arc<SqliteStore> {
        self.runtime.shelf_bridge.get().unwrap().store().clone()
    }
}

#[test]
fn pending_file_has_no_phone_asset_and_fake_download_starts_by_uid() {
    use crate::cloud::{FetchProgress, FetchTicket, FileAvailability, FileState, ItemFiles};
    use cloudwind_shelf_core::sqlite::{
        LibraryCollection, LibraryContent, LibraryItem, LibraryPage, Stamped,
    };
    use cloudwind_shelf_core::{DownloadState, Query};

    struct Files;
    impl ItemFiles for Files {
        fn fetch(&self, uids: Vec<String>) -> FetchTicket {
            assert_eq!(uids, vec!["20000000000000000000000000000000"]);
            FetchTicket::from_test_progress(
                uids.into_iter()
                    .map(|uid| FetchProgress {
                        uid,
                        bytes: 1,
                        total: 4,
                        state: FileState::Transferring,
                    })
                    .collect(),
            )
        }
        fn availability(&self, _: &str) -> anyhow::Result<Option<FileAvailability>> {
            Ok(None)
        }
        fn thumbnail(&self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }

    let env = env();
    let store = env.store();
    let category = "10000000000000000000000000000000".to_string();
    let t = "000000000001-0000-1000000000000000".to_string();
    let uid = "20000000000000000000000000000000".to_string();
    store
        .apply_library_page(
            "fixture",
            &LibraryPage {
                v: 1,
                cursor: "0000000000000000.0".into(),
                collections: vec![LibraryCollection {
                    uid: category.clone(),
                    name: Some(Stamped {
                        v: "Remote files".into(),
                        t: t.clone(),
                    }),
                    ..Default::default()
                }],
                items: vec![LibraryItem {
                    uid,
                    content: Some(Stamped {
                        v: LibraryContent {
                            kind: "file".into(),
                            name: Some("pending.pdf".into()),
                            mime: Some("application/pdf".into()),
                            size: Some(4),
                            sha256: Some("a".repeat(64)),
                            ..Default::default()
                        },
                        t: t.clone(),
                    }),
                    memberships: [(category, Stamped { v: true, t })].into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .unwrap();
    let item = store
        .list(&Query::Search("pending.pdf".into()), 1, 0)
        .remove(0);
    assert!(item.payload.is_pending());
    let changes = env.changes("");
    let row = changes["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == item.id.0)
        .unwrap();
    assert_eq!(row["has_file"], false);
    let file = env
        .req("GET", &format!("/shelf/items/{}/file", item.id.0))
        .call();
    assert_eq!(env.status(file), 404);
    let api = env.runtime.shelf_api().unwrap();
    assert!(api.item_file_path(&item.id).is_none());
    assert!(api.copy_to_clipboard(&item.id).is_err());
    assert!(api.copy_as_plain_text(&item.id).is_err());
    assert!(api.save_to_device(&item.id).is_err());
    let _ = api.open(&item.id);
    api.reveal(&item.id);
    *env.runtime.item_files.write().unwrap() = Some(Arc::new(Files));
    let ticket = api.download_files(&[item.id]).unwrap();
    assert_eq!(ticket(), vec![DownloadState::Transferring(250)]);
    *env.runtime.item_files.write().unwrap() = None;
    assert_eq!(ticket(), vec![DownloadState::Unavailable]);
}

fn pem_der(pem: &str) -> Vec<u8> {
    use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    STANDARD.decode(body.trim()).unwrap()
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    fs::write(
        &config,
        json!({ "key": key.to_base64(), "library": dir.path().join("photos") }).to_string(),
    )
    .unwrap();
    let (_cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = lan::load_or_create_identity(&state_dir).unwrap();
    let (server, addr) = lan::start(&identity, "127.0.0.1", 0).unwrap();
    let runtime = Arc::new(Runtime::new(
        Some(config),
        dir.path().join("received"),
        3600,
        addr.port(),
        0,
        identity.fingerprint.clone(),
        None,
        String::new(),
    ));
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let lan = Arc::new(
        Lan::new(state, &key)
            .with_shelf_sync(Some(shelf.sync()))
            .with_drops(drops, dir.path().join("received")),
    );
    let thread = {
        let server = server.clone();
        thread::spawn(move || lan::serve(lan, server))
    };
    let mut roots = rustls::RootCertStore::empty();
    roots.add(pem_der(&identity.cert_pem).into()).unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(40))
        .build();
    Env {
        _dir: dir,
        runtime,
        shelf,
        server,
        thread: Some(thread),
        client,
        base: format!("https://cloudwind.local:{}/lan/v1", addr.port()),
        auth: format!("Bearer {}", key.lan_auth_token()),
    }
}

#[test]
fn every_shelf_route_requires_the_token() {
    let e = env();
    for (m, p) in [
        ("GET", "/shelf/changes"),
        ("GET", "/shelf/items/x/file"),
        ("GET", "/shelf/items/x/thumb"),
        ("POST", "/shelf/items"),
        ("POST", "/shelf/items/x/update"),
        ("POST", "/shelf/items/x/delete"),
        ("POST", "/shelf/categories"),
        ("POST", "/shelf/categories/x/delete"),
    ] {
        let r = e
            .client
            .request(m, &format!("{}{p}", e.base))
            .set("X-Cloudwind-Device-Name", "Evil")
            .call();
        assert_eq!(e.status(r), 401, "{m} {p}");
    }
    assert_eq!(e.shelf.sync().device_name(), None, "unauthenticated name ignored");
}

#[test]
fn phone_edits_round_trip_through_the_pc_store() {
    let e = env();
    let store = e.store();
    // Device name is recorded from any authenticated request.
    let r = e
        .req("GET", "/hello")
        .set("X-Cloudwind-Device-Name", "Pixel%208%20%F0%9F%93%B1")
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(e.shelf.sync().device_name().as_deref(), Some("Pixel 8 📱"));
    assert_eq!(store.meta(DEVICE_NAME_META).as_deref(), Some("Pixel 8 📱"));

    // Empty shelf: full snapshot.
    let snap = e.changes("");
    assert_eq!((snap["v"].clone(), snap["full"].clone(), snap["more"].clone()), (json!(1), json!(true), json!(false)));
    let cursor = snap["cursor"].as_str().unwrap().to_owned();

    // Create a category (idempotent by client_id).
    let body = json!({"client_id": "c-1", "name": "Ideas", "color": "#a1b2c3"});
    let (s, cat) = e.json("POST", "/shelf/categories", body.clone());
    assert_eq!(s, 200, "{cat}");
    assert_eq!(cat["color"], "#A1B2C3");
    let cid = cat["id"].as_str().unwrap().to_owned();
    assert_eq!(e.json("POST", "/shelf/categories", body).1["id"], cid);
    assert_eq!(
        e.json("POST", "/shelf/categories", json!({"client_id": "c-2", "name": "x", "color": "red"})).0,
        400
    );

    // Add text (idempotent), link and color.
    let add = json!({"client_id": "i-1", "category": cid, "kind": "text", "text": "hello"});
    let (s, item) = e.json("POST", "/shelf/items", add.clone());
    assert_eq!(s, 200, "{item}");
    assert_eq!(item["source"], "Phone (Pixel 8 📱)");
    assert_eq!((item["kind"].clone(), item["text"].clone()), (json!("text"), json!("hello")));
    let iid = item["id"].as_str().unwrap().to_owned();
    assert_eq!(e.json("POST", "/shelf/items", add).1["id"], iid);
    let (_, link) = e.json("POST", "/shelf/items", json!({"client_id": "i-2", "category": cid, "kind": "link", "text": " https://example.com "}));
    assert_eq!(link["url"], "https://example.com");
    let (_, color) = e.json("POST", "/shelf/items", json!({"client_id": "i-3", "category": cid, "kind": "color", "text": "#0f0"}));
    assert_eq!(color["color"], "#00FF00");
    let (_, code) = e.json("POST", "/shelf/items", json!({"client_id": "i-4", "category": cid, "kind": "code", "text": "fn x() {}"}));
    assert_eq!(code["kind"], "text");
    assert_eq!(e.json("POST", "/shelf/items", json!({"client_id": "i-5", "category": "nope", "kind": "text", "text": "x"})).0, 404);
    // Landed on the PC immediately.
    let pc = store.get(&ItemId(iid.clone())).unwrap();
    assert_eq!(pc.category, Some(CategoryId(cid.clone())));
    assert_eq!(pc.origin.device, "Phone (Pixel 8 📱)");

    // Raw file upload, then Range download.
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let path = format!("/shelf/items?client_id=f-1&category={cid}&kind=file&name=My%20Doc.pdf");
    let r = e
        .req("POST", &path)
        .set("Content-Type", "application/pdf")
        .send_bytes(&data)
        .unwrap();
    let file: Value = r.into_json().unwrap();
    assert_eq!((file["name"].clone(), file["size"].clone(), file["has_file"].clone()), (json!("My Doc.pdf"), json!(200_000), json!(true)));
    assert_eq!(file["mime"], "application/pdf");
    let fid = file["id"].as_str().unwrap().to_owned();
    // Retry with the same client_id: same item, body not stored twice.
    let again: Value = e.req("POST", &path).send_bytes(&data).unwrap().into_json().unwrap();
    assert_eq!(again["id"], fid);
    let full = e.req("GET", &format!("/shelf/items/{fid}/file")).call().unwrap();
    assert_eq!(full.status(), 200);
    let mut got = Vec::new();
    full.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
    let part = e
        .req("GET", &format!("/shelf/items/{fid}/file"))
        .set("Range", "bytes=150000-")
        .call()
        .unwrap();
    assert_eq!(part.status(), 206);
    assert_eq!(part.header("Content-Range"), Some("bytes 150000-199999/200000"));
    assert_eq!(part.header("Content-Length"), Some("50000"));
    let mut got = Vec::new();
    part.into_reader().read_to_end(&mut got).unwrap();
    assert_eq!(got, &data[150_000..]);
    let bad = e.req("GET", &format!("/shelf/items/{fid}/file")).set("Range", "bytes=200000-").call();
    assert_eq!(e.status(bad), 416);
    assert_eq!(e.status(e.req("GET", &format!("/shelf/items/{fid}/thumb")).call()), 404);
    // Text items serve their text, with Range too.
    let t = e.req("GET", &format!("/shelf/items/{iid}/file")).set("Range", "bytes=1-").call().unwrap();
    assert_eq!(t.into_string().unwrap(), "ello");
    // A body shorter than Content-Length (phone dropped mid-upload) is refused, nothing stored;
    // missing Content-Length = 411; over the cap = 413 before reading anything.
    let sync = e.shelf.sync();
    let query = format!("client_id=f-2&category={cid}&kind=file&name=a.bin");
    let upload = |len: Option<u64>, body: &[u8]| {
        sync.handle(SyncRequest {
            method: "POST",
            path: "/items",
            query: &query,
            content_type: None,
            content_length: len,
            range: None,
            device_name: None,
            is_active: None,
            body: &mut &body[..],
        })
        .status()
    };
    let before = fs::read_dir(store.shelf_dir()).unwrap().count();
    assert_eq!(upload(Some(10), b"abc"), 400);
    assert_eq!(upload(None, b"abc"), 411);
    assert_eq!(upload(Some(DEFAULT_COPY_FILES_UP_TO_BYTES + 1), b""), 413);
    assert_eq!(fs::read_dir(store.shelf_dir()).unwrap().count(), before);
    assert!(store.find_external("phone:f-2").is_none());

    // Delta since the first cursor: one category, five items, nothing deleted.
    let d = e.changes(&format!("?since={cursor}"));
    assert_eq!(d["full"], false);
    assert_eq!(d["categories"].as_array().unwrap().len(), 1);
    assert_eq!(d["items"].as_array().unwrap().len(), 5);
    let cursor = d["cursor"].as_str().unwrap().to_owned();

    // Update: favorite + move; private targets are refused.
    let (s, up) = e.json("POST", &format!("/shelf/items/{iid}/update"), json!({"favorite": true}));
    assert_eq!((s, up["favorite"].clone()), (200, json!(true)));
    store.upsert_category(cloudwind_shelf_core::Category { id: "priv".into(), name: "Private".into(), position: 9, color: None }).unwrap();
    store.set_category_shared(&"priv".into(), false).unwrap();
    assert_eq!(e.json("POST", &format!("/shelf/items/{iid}/update"), json!({"category": "priv"})).0, 403);
    assert_eq!(e.json("POST", "/shelf/items", json!({"client_id": "p", "category": "priv", "kind": "text", "text": "x"})).0, 403);
    assert_eq!(e.json("POST", "/shelf/categories/priv/update", json!({"name": "x"})).0, 404);

    // The PC moves an item into the private category: it disappears for the phone.
    store.set_category(&ItemId(fid.clone()), Some("priv".into())).unwrap();
    assert_eq!(e.status(e.req("GET", &format!("/shelf/items/{fid}/file")).call()), 404);
    let d = e.changes(&format!("?since={cursor}"));
    assert_eq!(d["deleted"]["items"], json!([fid]));
    assert_eq!(d["items"].as_array().unwrap().len(), 1, "the favorite change");
    assert!(d["categories"].as_array().unwrap().is_empty(), "private category never sent");

    // Deletes are idempotent; deleting a private item from the phone is a no-op.
    assert_eq!(e.status(e.req("POST", &format!("/shelf/items/{iid}/delete")).call()), 204);
    assert_eq!(e.status(e.req("POST", &format!("/shelf/items/{iid}/delete")).call()), 204);
    assert!(store.get(&ItemId(iid.clone())).is_none());
    assert_eq!(e.status(e.req("POST", &format!("/shelf/items/{fid}/delete")).call()), 204);
    assert!(store.get(&ItemId(fid.clone())).is_some());

    // Rename, then delete the category: items are kept on the PC, uncategorized.
    let (s, renamed) = e.json("POST", &format!("/shelf/categories/{cid}/update"), json!({"name": "Notes", "color": null}));
    assert_eq!((s, renamed["name"].clone(), renamed["color"].clone()), (200, json!("Notes"), Value::Null));
    let link_id = ItemId(link["id"].as_str().unwrap().into());
    assert_eq!(e.status(e.req("POST", &format!("/shelf/categories/{cid}/delete")).call()), 204);
    assert_eq!(e.status(e.req("POST", &format!("/shelf/categories/{cid}/delete")).call()), 204);
    assert_eq!(store.get(&link_id).unwrap().category, None);
    let snap = e.changes("?since=bogus");
    assert_eq!(snap["full"], true);
    assert!(snap["items"].as_array().unwrap().is_empty());

    // Local API helpers.
    let list: Value = serde_json::from_str(&web_categories(&store)).unwrap();
    assert_eq!(list["categories"][0]["shared"], false);
    assert_eq!(web_set_shared(&store, "priv", br#"{"shared":true}"#).0, 200);
    assert_eq!(web_set_shared(&store, "nope", br#"{"shared":true}"#).0, 404);
    assert_eq!(web_set_shared(&store, "priv", b"{}").0, 400);
    assert_eq!(e.changes("")["categories"][0]["id"], "priv");
}

#[test]
fn long_text_is_truncated_inline_and_complete_via_file() {
    let e = env();
    let store = e.store();
    let c = store.sync_create_category("k", "Long", None).unwrap().category;
    let text: String = "é".repeat(40_000); // 80 000 bytes
    let (s, item) = e.json(
        "POST",
        "/shelf/items",
        json!({"client_id": "t", "category": c.id.0, "kind": "text", "text": text}),
    );
    assert_eq!(s, 200);
    assert_eq!(item["has_file"], true);
    let inline = item["text"].as_str().unwrap();
    assert!(inline.len() <= INLINE_TEXT_LIMIT && text.starts_with(inline));
    let full = e
        .req("GET", &format!("/shelf/items/{}/file", item["id"].as_str().unwrap()))
        .call()
        .unwrap()
        .into_string()
        .unwrap();
    assert_eq!(full, text);
}

#[test]
fn long_poll_wakes_on_change_times_out_and_is_capped() {
    let e = env();
    let store = e.store();
    let sync = e.shelf.sync();
    let cur = e.changes("")["cursor"].as_str().unwrap().to_owned();

    // Times out with an empty delta and the same cursor.
    let t = Instant::now();
    let d = e.changes(&format!("?since={cur}&wait=1"));
    assert!(t.elapsed() >= Duration::from_millis(900));
    assert!(d["items"].as_array().unwrap().is_empty() && d["full"] == false);
    assert_eq!(d["cursor"], cur.as_str());

    // Wakes as soon as the PC changes a shared category.
    let path = format!("/shelf/changes?since={cur}&wait=25");
    let poll = {
        let r = e.req("GET", &path);
        thread::spawn(move || r.call().unwrap().into_json::<Value>().unwrap())
    };
    let start = Instant::now();
    while sync.waiters() != 1 {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    // Unrelated History noise does not end the poll.
    store
        .insert(NewItem::from_text(Lane::Clipboard, "noise", Origin::pc(None), 1))
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(sync.waiters(), 1);
    let t = Instant::now();
    store.sync_create_category("w", "Woke", None).unwrap();
    let d = poll.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(3));
    assert_eq!(d["categories"][0]["name"], "Woke");
    let cur = d["cursor"].as_str().unwrap().to_owned();

    // Only MAX_WAITERS may wait; the next one answers at once.
    let path = format!("/shelf/changes?since={cur}&wait=25");
    let polls: Vec<_> = (0..MAX_WAITERS)
        .map(|_| {
            let r = e.req("GET", &path);
            thread::spawn(move || r.call().unwrap().into_json::<Value>().unwrap())
        })
        .collect();
    let start = Instant::now();
    while sync.waiters() != MAX_WAITERS {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    let t = Instant::now();
    e.changes(&format!("?since={cur}&wait=25"));
    assert!(t.elapsed() < Duration::from_secs(2), "over the cap: immediate answer");
    store.sync_create_category("w2", "Again", None).unwrap();
    for p in polls {
        assert_eq!(p.join().unwrap()["categories"][0]["name"], "Again");
    }
    assert_eq!(sync.waiters(), 0);
}

/// Regression: "Add to category" from the phone must not land in the Quick Send lane (tab, badge,
/// auto-reveal, Temp folder, TTL); a phone Quick Send (`PUT /lan/v1/file?delivery=quick`) still must.
#[test]
fn category_add_is_not_quick_send_and_quick_send_still_is() {
    use cloudwind_shelf_core::Query;
    use sha2::{Digest, Sha256};

    let e = env();
    let store = e.store();
    let temp_dir = e.dir().join("received").join("Temp");
    let (_, cat) = e.json("POST", "/shelf/categories", json!({"client_id": "c-q", "name": "Inbox"}));
    let cid = cat["id"].as_str().unwrap().to_owned();

    // Text and file shared with "Add to category".
    let (s, text) = e.json("POST", "/shelf/items", json!({"client_id": "t-q", "category": cid, "kind": "text", "text": "note"}));
    assert_eq!(s, 200, "{text}");
    let data = b"%PDF-1.4 category share".to_vec();
    let file: Value = e
        .req("POST", &format!("/shelf/items?client_id=f-q&category={cid}&kind=file&name=Plan.pdf"))
        .set("Content-Type", "application/pdf")
        .send_bytes(&data)
        .unwrap()
        .into_json()
        .unwrap();
    for id in [&text["id"], &file["id"]] {
        let it = store.get(&ItemId(id.as_str().unwrap().to_owned())).unwrap();
        assert_ne!(it.lane, Lane::QuickSend, "category add must not be a Quick Send item");
        assert_eq!(it.category, Some(CategoryId(cid.clone())));
        assert_eq!(it.expires_at, None, "category items never expire");
    }
    let fpath = store.get(&ItemId(file["id"].as_str().unwrap().to_owned())).unwrap();
    let Payload::File { path, .. } = &fpath.payload else { panic!("file payload") };
    assert!(!path.starts_with(&temp_dir), "category file stored in the Quick Send temp dir: {path:?}");
    assert_eq!(fs::read(path).unwrap(), data);
    assert!(store.list(&Query::Lane(Lane::QuickSend), 50, 0).is_empty());
    assert_eq!(store.counts().quick_send, 0, "Quick Send badge must not count category adds");

    // A phone Quick Send still lands in Quick Send (Temp folder, with a TTL).
    let qs = b"quick send bytes".to_vec();
    let sha: String = Sha256::digest(&qs).iter().map(|b| format!("{b:02x}")).collect();
    let r = e
        .req("PUT", &format!("/file/{sha}?size={}&offset=0&name=quick.txt&delivery=quick", qs.len()))
        .send_bytes(&qs)
        .unwrap();
    assert_eq!(r.status(), 200);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let quick = loop {
        let q = store.list(&Query::Lane(Lane::QuickSend), 50, 0);
        if !q.is_empty() || std::time::Instant::now() > deadline {
            break q;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(quick.len(), 1, "Quick Send must land in the Quick Send lane");
    assert_eq!(quick[0].category, None);
    assert!(quick[0].expires_at.is_some());
    let Payload::File { path, .. } = &quick[0].payload else { panic!("file payload") };
    assert_eq!(path.parent(), Some(e.dir().join("received").as_path()), "{path:?}");
}

#[test]
fn wire_helpers() {
    assert_eq!(range_start(None, 10), Ok(None));
    assert_eq!(range_start(Some("bytes=3-"), 10), Ok(Some(3)));
    assert_eq!(range_start(Some("bytes=10-"), 10), Err(()));
    assert_eq!(range_start(Some("bytes=1-2"), 10), Err(()));
    assert_eq!(wait_of("wait=99"), Duration::from_secs(25));
    assert_eq!(wait_of("since=a&wait=-1"), Duration::ZERO);
    assert_eq!(query_get("since=ab.12&wait=3", "since").as_deref(), Some("ab.12"));
    assert_eq!(clean_device_name("%20%0A%20"), None);
    assert_eq!(clean_device_name(&"a".repeat(100)).unwrap().len(), MAX_NAME_CHARS);
    assert_eq!(parse_color("#abcdef").as_deref(), Some("#ABCDEF"));
    assert_eq!(parse_color("#abc"), None);
    assert_eq!(truncate_utf8("aé", 2), "a");
    assert_eq!(wire_kind(Kind::Video), "file");
}

/// A shared-category drop can be removed after promotion.
#[test]
fn audit_deleting_promoted_quick_send_in_shared_category_returns_204() {
    use cloudwind_shelf_core::Query;
    use sha2::{Digest, Sha256};

    let e = env();
    let store = e.store();
    let (_, cat) = e.json("POST", "/shelf/categories", json!({"client_id": "c-qs", "name": "Shared"}));
    let cid = cat["id"].as_str().unwrap().to_owned();

    // 1. Phone sends a Quick Send file.
    let qs = b"promoted quick send payload".to_vec();
    let sha: String = Sha256::digest(&qs).iter().map(|b| format!("{b:02x}")).collect();
    let r = e
        .req("PUT", &format!("/file/{sha}?size={}&offset=0&name=doc.txt&delivery=quick", qs.len()))
        .send_bytes(&qs)
        .unwrap();
    assert_eq!(r.status(), 200);

    let deadline = Instant::now() + Duration::from_secs(5);
    let item_id = loop {
        let q = store.list(&Query::Lane(Lane::QuickSend), 50, 0);
        if let Some(first) = q.first() {
            break first.id.clone();
        }
        assert!(Instant::now() < deadline, "Quick Send item never appeared in shelf");
        thread::sleep(Duration::from_millis(20));
    };

    // 2. The PC saves a library copy in a shared category.
    let category = CategoryId(cid);
    e.runtime.shelf_api().unwrap().set_category(&item_id, Some(category.clone())).unwrap();
    let copy = store.list(&Query::Category(category), 10, 0).remove(0);
    let original = store.get(&item_id).unwrap();
    assert!(original.expires_at.is_some());
    assert_ne!(copy.id, original.id);

    // 3. The phone deletes the shared copy. The temporary original is still available.
    let status = e.status(
        e.req("POST", &format!("/shelf/items/{}/delete", copy.id.0)).call(),
    );
    assert_eq!(status, 204);
    assert!(store.get(&copy.id).is_none());
    let mut remaining = store.get(&item_id).unwrap();
    // Thumbnail generation can finish during the phone request.
    remaining.thumb = original.thumb.clone();
    assert_eq!(remaining, original);
}

/// Regression (audit P0-4): when an authenticated request is rejected without reading its body
/// (e.g., `413 too_large` on a >50 MiB upload to `/lan/v1/shelf/items`), `lan_http.rs` must close
/// the connection promptly via `lingering_close` instead of draining unbounded gigabytes.
#[test]
fn audit_trusted_413_closes_connection_instead_of_draining_oversized_body() {
    use std::io::{Read, Write};

    let e = env();
    let (_, cat) = e.json("POST", "/shelf/categories", json!({"client_id": "c-413", "name": "Big"}));
    let cid = cat["id"].as_str().unwrap().to_owned();

    // Build a raw TLS client against the test server so we can send headers with a 100 MiB
    // Content-Length without writing the body and observe whether the server closes after 413.
    let pem = fs::read_to_string(e.dir().join("state").join("lan-cert.pem")).unwrap();
    let der = rustls::pki_types::CertificateDer::from(pem_der(&pem));
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der).unwrap();
    let cfg = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let port = e.runtime.lan_port;
    let sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let name = rustls::pki_types::ServerName::try_from("cloudwind.local").unwrap();
    let mut tls = rustls::StreamOwned::new(rustls::ClientConnection::new(cfg, name).unwrap(), sock);

    let req = format!(
        "POST /lan/v1/shelf/items?client_id=huge-1&category={cid}&kind=file&name=huge.bin HTTP/1.1\r\n\
         Host: cloudwind.local\r\n\
         Authorization: {}\r\n\
         Content-Length: 104857600\r\n\
         \r\n",
        e.auth
    );
    tls.write_all(req.as_bytes()).unwrap();
    tls.flush().unwrap();

    // Read the 413 response headers + body.
    let mut resp = Vec::new();
    let mut buf = [0u8; 1024];
    let n = tls.read(&mut buf).unwrap();
    resp.extend_from_slice(&buf[..n]);
    let head = String::from_utf8_lossy(&resp);
    assert!(head.starts_with("HTTP/1.1 413"), "expected 413 response, got: {head}");

    // Server should close promptly (EOF or close_notify) rather than blocking in drain() for 100 MiB.
    let next = tls.read(&mut buf);
    assert!(
        matches!(next, Ok(0)),
        "expected server to close connection immediately after rejecting >DRAIN_LIMIT body, got: {next:?}"
    );
}

#[test]
fn category_link_item_extracts_url_from_browser_share_shape() {
    let e = env();
    let (s, cat) = e.json(
        "POST",
        "/shelf/categories",
        json!({"client_id": "cat-links", "name": "Reading"}),
    );
    assert_eq!(s, 200);
    let cid = cat["id"].as_str().unwrap().to_owned();

    let (s, link) = e.json(
        "POST",
        "/shelf/items",
        json!({
            "client_id": "cat-link-1",
            "category": cid,
            "kind": "link",
            "text": "Page Title\nhttps://example.com/guide"
        }),
    );
    assert_eq!(s, 200, "{link}");
    assert_eq!(link["kind"], "link");
    assert_eq!(link["url"], "https://example.com/guide");
}

#[test]
fn concealed_secrets_never_sync_to_phone_even_in_shared_category() {
    let e = env();
    let store = e.store();
    store.set_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()));
    let (s, cat) = e.json(
        "POST",
        "/shelf/categories",
        json!({"client_id": "cat-sec", "name": "Shared"}),
    );
    assert_eq!(s, 200);
    let cid = cat["id"].as_str().unwrap().to_owned();

    let mut secret_item = NewItem::from_text(
        Lane::Clipboard,
        "ghp_1234567890abcdef1234567890abcdef1234",
        Origin::pc(None),
        cloudwind_shelf_core::now_secs(),
    )
    .in_category(Some(CategoryId(cid.clone())));
    secret_item.secret_kind = Some(cloudwind_shelf_core::SecretKind::ApiKey);
    secret_item.secret_concealed = true;
    secret_item.expires_at = Some(cloudwind_shelf_core::now_secs() + 3600);
    let inserted = store.insert(secret_item).unwrap();

    // Also insert a normal item in the same category so we prove sync works for non-secrets.
    let normal = store
        .insert(
            NewItem::from_text(
                Lane::Clipboard,
                "normal shared note",
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            )
            .in_category(Some(CategoryId(cid))),
        )
        .unwrap();

    let changes = e.changes("?since=0&limit=50");
    let items = changes["items"].as_array().unwrap();
    assert!(
        items.iter().any(|it| it["id"].as_str() == Some(normal.id.0.as_str())),
        "normal item should sync"
    );
    assert!(
        items
            .iter()
            .all(|it| it["id"].as_str() != Some(inserted.id.0.as_str())),
        "concealed secret must never sync in /shelf/changes: {changes}"
    );

    // Direct item file fetch must also return 404 for concealed secrets.
    let status = e.status(
        e.req("GET", &format!("/shelf/items/{}/file", inserted.id.0))
            .call(),
    );
    assert_eq!(status, 404);
}

#[test]
fn computer_collections_converge_with_phone_edits_over_seeded_runs() {
    const RUNS: usize = 24;
    use std::collections::BTreeSet;
    use cloudwind_shelf_core::sqlite::LibraryPage;

    #[derive(Default)]
    struct Timeline {
        body: String,
        title: Option<String>,
        favorite: bool,
        memberships: BTreeSet<String>,
        name: String,
        color: Option<String>,
        deleted: bool,
    }
    enum Action {
        Body(String), Title(Option<String>), Favorite(bool), Membership(String, bool),
        Name(String), Color(Option<String>), Delete(bool),
    }
    fn replay(uid: &str, category_uid: &str, pages: impl Iterator<Item = LibraryPage>) -> Timeline {
        let mut actions = Vec::new();
        for page in pages {
            for category in page.collections.into_iter().filter(|c| c.uid == category_uid) {
                actions.extend(category.name.map(|f| (f.t, Action::Name(f.v))));
                actions.extend(category.color.map(|f| (f.t, Action::Color(f.v))));
            }
            for item in page.items.into_iter().filter(|i| i.uid == uid) {
                if let Some(content) = item.content {
                    if let Some(text) = content.v.text {
                        actions.push((content.t, Action::Body(text)));
                    }
                }
                actions.extend(item.title.map(|f| (f.t, Action::Title(f.v))));
                actions.extend(item.favorite.map(|f| (f.t, Action::Favorite(f.v))));
                actions.extend(item.deleted.map(|f| (f.t, Action::Delete(f.v))));
                actions.extend(item.memberships.into_iter().map(|(cat,f)| (f.t, Action::Membership(cat,f.v))));
            }
        }
        actions.sort_by(|(ta,a),(tb,b)| ta.cmp(tb).then_with(|| matches!(a,Action::Delete(true)).cmp(&matches!(b,Action::Delete(true)))));
        let mut timeline = Timeline::default();
        for (_, action) in actions {
            // Deletes hide the item but retain what the other offline editors knew.
            // An add after a collection delete cannot revive that collection. These runs
            // edit names and colors only, leaving the collection delete rule to the named trace.
            let revive = !matches!(&action, Action::Name(_) | Action::Color(_) | Action::Delete(_));
            if revive {
                timeline.deleted = false;
            }
            match action {
                Action::Body(body) => timeline.body = body,
                Action::Title(title) => timeline.title = title,
                Action::Favorite(favorite) => timeline.favorite = favorite,
                Action::Membership(cat, true) => { timeline.memberships.insert(cat); }
                Action::Membership(cat, false) => { timeline.memberships.remove(&cat); }
                Action::Name(name) => timeline.name = name,
                Action::Color(color) => timeline.color = color,
                Action::Delete(deleted) => timeline.deleted = deleted,
            }
        }
        timeline
    }

    let env = env();
    let a = env.store();
    let phone = env.shelf.sync();
    let scratch = tempfile::tempdir().unwrap();
    let open = |name: &str| {
        Arc::new(SqliteStore::open(&scratch.path().join(format!("{name}.db")),
                                   &scratch.path().join(name)).unwrap())
    };
    let mut b = open("b");
    let memory = |name: &str| Arc::new(SqliteStore::open_in_memory(&scratch.path().join(name)).unwrap());
    let c = memory("c");
    let phones = [memory("phone-dev-1"), memory("phone-dev-2")];
    let mut phone_push_baselines = [phones[0].library_tip().unwrap(), phones[1].library_tip().unwrap()];
    let inbox = a.sync_create_category("group-inbox", "Group inbox", None).unwrap().category.id;
    let initial = a.library_changes(None, 500).unwrap();
    for device in [&b, &c, &phones[0], &phones[1]] {
        device.apply_library_page("a", &initial).unwrap();
    }
    let phone_inboxes = phones.each_ref().map(|store|
        store.categories().into_iter().find(|cat| cat.name == "Group inbox").unwrap().id);
    let mut expected_phone_items = BTreeSet::new();
    let mut oracle_runs = Vec::new();
    let mut rng = 0x1544_bc19_d3e2_5401_u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let request = |method: &str, path: &str, query: &str, value: Value| {
        let mut body = std::io::Cursor::new(value.to_string().into_bytes());
        let reply = phone.handle(SyncRequest {
            method, path, query, content_type: Some("application/json"), content_length: None,
            range: None, device_name: Some("Test phone"), is_active: None, body: &mut body,
        });
        match reply {
            SyncReply::Json(200, json) => serde_json::from_str::<Value>(&json).unwrap(),
            _ => panic!("phone request returned {}", reply.status()),
        }
    };

    for run in 0..RUNS {
        let name = format!("Collection {run:03}");
        let secondary = format!("Other {run:03}");
        let start_a = a.library_tip().unwrap();
        let first = request("POST", "/categories", "", json!({"client_id":name, "name":name}));
        let other = request("POST", "/categories", "", json!({"client_id":secondary, "name":secondary}));
        let item = request("POST", "/items", "", json!({
            "client_id": name, "category": first["id"], "kind":"text", "text":format!("item {run:03}")
        }));
        let base = a.library_changes(Some(&start_a), 500).unwrap();
        let item_uid = base.items[0].uid.clone();
        b.apply_library_page("a", &base).unwrap();
        c.apply_library_page("a", &base).unwrap();

        let start = [a.library_tip().unwrap(), b.library_tip().unwrap(), c.library_tip().unwrap()];
        let phone_id = item["id"].as_str().unwrap();
        let phone_cursor = a.sync_cursor();
        let updated = request("POST", &format!("/items/{phone_id}/update"), "", json!({
            "favorite": true, "add_category":other["id"]
        }));
        assert_eq!(updated["categories"].as_array().unwrap().len(), 2);
        let content = format!("edited item {run:03}");
        let old = format!("item {run:03}");
        let edit = b.list(&cloudwind_shelf_core::Query::Search(old.clone()), 10, 0)
            .into_iter().find(|i| i.payload == Payload::Text(old.clone())).unwrap();
        b.update_item(&edit.id, Some(content.clone()), Some(Some("title".into()))).unwrap();
        let renamed = format!("Renamed {run:03}");
        let local = c.categories().into_iter().find(|cat| cat.name == name).unwrap();
        c.update_category(&local.id, Some(&renamed), Some(Some("#123456"))).unwrap();

        if next() & 1 != 0 {
            let replica = c.list(&cloudwind_shelf_core::Query::Search(old.clone()), 10, 0)
                .into_iter().find(|i| i.payload == Payload::Text(old.clone())).unwrap();
            c.set_favorite(&replica.id, true).unwrap();
            c.set_favorite(&replica.id, false).unwrap();
        }

        for (i, group_phone) in phones.iter().enumerate() {
            let body = format!("Phone {i} saved {run:03}");
            let added = group_phone.insert_with_status(
                NewItem::from_text(Lane::Clipboard, &body,
                    Origin::device(format!("Phone {i}")), cloudwind_shelf_core::now_secs())
                    .in_category(Some(phone_inboxes[i].clone())), false,
            ).unwrap().0;
            if next() % 7 == 0 {
                group_phone.delete(&added.id).unwrap();
            } else {
                expected_phone_items.insert(body);
            }
        }
        // Each phone spends a different interval disconnected, then posts to an arbitrary
        // answering computer. The computer can serve it further before the other phone returns.
        for i in 0..phones.len() {
            if run % (11 + i * 7) == i || run == RUNS - 1 {
                let destination = [&a, &b, &c][next() as usize % 3];
                loop {
                    let from_phone = phones[i].library_changes(Some(&phone_push_baselines[i]), 500).unwrap();
                    destination.apply_library_push(&format!("phone-{i}"), &from_phone).unwrap();
                    phone_push_baselines[i] = from_phone.cursor;
                    if !from_phone.more { break }
                }
            }
        }

        let mut pages = [
            a.library_changes(Some(&start[0]), 500).unwrap(),
            b.library_changes(Some(&start[1]), 500).unwrap(),
            c.library_changes(Some(&start[2]), 500).unwrap(),
        ];
        // Simulate a writer with a far-future clock on selected runs. The field is still
        // merged, but the next locally written field can use the normal HLC range.
        if next() % 11 == 0 {
            let edited = pages[2].collections.iter_mut().find(|cat|
                cat.name.as_ref().is_some_and(|name| name.v == renamed)).unwrap();
            edited.color.as_mut().unwrap().t = format!("ffffffffff00-{:04x}-0000000000000003", run);
        }
        for left in (1..pages.len()).rev() {
            let right = next() as usize % (left + 1);
            pages.swap(left, right);
        }
        let category_uid = base.collections.iter()
            .find(|cat| cat.name.as_ref().is_some_and(|f| f.v == name)).unwrap().uid.clone();
        let oracle = replay(&item_uid, &category_uid, std::iter::once(base).chain(pages.iter().cloned()));
        assert!(!oracle.deleted);
        let peers = [&a, &b, &c];
        for (i, store) in peers.iter().enumerate() {
            for j in 0..pages.len() {
                let page = &pages[(i + j) % pages.len()];
                store.apply_library_page("offline-peer", page).unwrap();
                if next() & 1 != 0 {
                    store.apply_library_page("offline-peer", page).unwrap();
                }
            }
        }

        let phone_delta = request("GET", "/changes", &format!("since={phone_cursor}"), Value::Null);
        let phone_row = phone_delta["items"].as_array().unwrap().iter().find(|i| i["id"] == phone_id).unwrap();
        assert_eq!(phone_row["text"], oracle.body, "run {run}");
        assert_eq!(phone_row["favorite"], oracle.favorite, "run {run}");
        let category_count = oracle
            .memberships
            .iter()
            .filter(|uid| uid.as_str() != "all")
            .count();
        assert_eq!(
            phone_row["categories"].as_array().unwrap().len(),
            category_count,
            "run {run}"
        );
        for store in peers {
            let merged = store.list(&cloudwind_shelf_core::Query::Search(content.clone()), 10, 0);
            assert!(merged.iter().any(|i| i.payload == Payload::Text(oracle.body.clone()) && i.favorite == oracle.favorite
                                      && i.custom_title == oracle.title), "run {run}");
            assert!(store.categories().iter().any(|cat| cat.name == oracle.name && cat.color == oracle.color));
            let tip = store.library_tip().unwrap();
            for page in &pages {
                store.apply_library_page("offline-peer", page).unwrap();
            }
            assert_eq!(tip, store.library_tip().unwrap(), "run {run}, uid {item_uid}");
        }
        for (i, group_phone) in phones.iter().enumerate() {
            if run % (11 + i * 7) == i || run == RUNS - 1 {
                let source = next() as usize % 3;
                let source_id = format!("computer-{source}");
                let mut since = group_phone.library_cursor(&source_id).unwrap();
                loop {
                    let page = [&a, &b, &c][source].library_changes(since.as_deref(), 500).unwrap();
                    group_phone.apply_library_page(&source_id, &page).unwrap();
                    if !page.more { break }
                    since = Some(page.cursor);
                }
            }
        }
        oracle_runs.push(oracle);
        if run % 32 == 31 {
            let old_epoch = b.library_tip().unwrap();
            drop(b);
            b = open("b");
            assert!(!b.library_changes(Some(&old_epoch), 1).unwrap().full);
        }
    }
    for store in [&a, &b, &c, &phones[0], &phones[1]] {
        let local_inbox = store.categories().into_iter().find(|cat| cat.name == "Group inbox").unwrap();
        let kept = store.list(&cloudwind_shelf_core::Query::Category(local_inbox.id), 700, 0)
            .into_iter().map(|item| match item.payload {
                Payload::Text(s) => s,
                _ => panic!("expected text in the group inbox"),
            }).collect::<BTreeSet<_>>();
        assert_eq!(kept, expected_phone_items);
        for oracle in &oracle_runs {
            let items = store.list(
                &cloudwind_shelf_core::Query::Search(oracle.body.clone()),
                10,
                0,
            );
            assert!(items
                .iter()
                .any(|item| item.payload == Payload::Text(oracle.body.clone())
                    && item.favorite == oracle.favorite
                    && item.custom_title == oracle.title
                    && item.categories.len()
                        == oracle
                            .memberships
                            .iter()
                            .filter(|uid| uid.as_str() != "all")
                            .count()));
        }
    }
    assert_eq!(a.list(&cloudwind_shelf_core::Query::Category(inbox), 700, 0).len(), expected_phone_items.len());
}
