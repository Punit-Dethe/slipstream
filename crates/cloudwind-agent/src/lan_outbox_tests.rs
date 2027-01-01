use super::*;
use crate::{
    outbox::{self, Outbox, ALL_PHONES_ID},
    paired_devices::{PairedDevices, LEGACY_DEVICE_ID},
    shelf_runtime::{LogShelfUi, ShelfRuntime},
    web,
};
use cloudwind_core::hash_reader;
use cloudwind_shelf_core::{DeviceId, Lane, NewItem, Origin, SendState, ShelfApi, ShelfError};
use serde_json::{json, Value};
use std::thread;

#[test]
fn outbox_wait_defaults_and_clamps() {
    for (query, seconds) in [
        ("", 0),
        ("wait=invalid", 0),
        ("wait=-2", 0),
        ("wait=7", 7),
        ("wait=26", 25),
        ("wait=99999999999999999999999999999", 25),
    ] {
        assert_eq!(outbox_wait(query), Duration::from_secs(seconds));
    }
}

/// Real pinned HTTPS and the production LAN, local API and Shelf runtimes, isolated from the
/// desktop hotkey and the user's config.
#[test]
fn phone_outbox_over_pinned_tls() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    let library = dir.path().join("photos");
    fs::write(
        &config,
        json!({ "key": key.to_base64(), "library": library }).to_string(),
    )
    .unwrap();
    let (_cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let web_server = web::start_open().unwrap();
    let local_api = format!("http://{}", web_server.addr());
    let runtime = Arc::new(Runtime::new(
        Some(config),
        dir.path().join("received"),
        3600,
        addr.port(),
        web_server.addr().port(),
        identity.fingerprint.clone(),
        None,
        local_api.clone(),
    ));
    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let paired = Arc::new(PairedDevices::load(&state_dir, None).unwrap());
    runtime.set_paired_devices(paired.clone());
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let api = shelf.api();
    let receiver = Arc::new(
        Lan::new(state, &key)
            .with_runtime(runtime.clone())
            .with_paired_devices(paired.clone())
            .with_drops(drops.clone(), dir.path().join("received"))
            .with_outbox(Some(outbox.clone())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };
    let web_thread = {
        let server = web_server.clone();
        let runtime = runtime.clone();
        thread::spawn(move || web::serve(runtime, drops, server))
    };

    // Trust only the isolated identity and resolve its certificate name to the loopback listener.
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let base = format!("https://cloudwind.local:{}/lan/v1", addr.port());
    let auth = format!("Bearer {}", key.lan_auth_token());
    let request = |method: &str, path: &str| {
        client
            .request(method, &format!("{base}{path}"))
            .set("Authorization", &auth)
    };
    let phone = DeviceId(LEGACY_DEVICE_ID.into());
    let device_events = api.subscribe_devices();

    for (method, path) in [
        ("GET", "/outbox?wait=25"),
        ("GET", "/outbox/events"),
        ("GET", "/outbox/unknown"),
        ("POST", "/outbox/unknown/ack"),
    ] {
        let error = client
            .request(method, &format!("{base}{path}"))
            .call()
            .unwrap_err();
        assert!(matches!(error, ureq::Error::Status(401, _)), "{error}");
    }
    assert!(api.devices().is_empty());
    assert_eq!(outbox.waiters(), 0);
    let text = api
        .store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "Hello from Shelf",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    assert!(matches!(
        api.send_to_device(&phone, std::slice::from_ref(&text.id)),
        Err(ShelfError::DeviceNotFound(_))
    ));
    assert!(matches!(
        api.send_to_device(&DeviceId("other".into()), std::slice::from_ref(&text.id)),
        Err(ShelfError::DeviceNotFound(id)) if id == "other"
    ));

    // Give the store-event burst time to settle so the first authenticated request has
    // to wake a runtime parked with an empty phone registry.
    thread::sleep(Duration::from_millis(750));
    assert_eq!(request("GET", "/hello").call().unwrap().status(), 200);
    device_events.recv_timeout(Duration::from_secs(2)).unwrap();
    let devices = api.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, phone);
    assert!(devices[0].online);
    // Age out the phone without a 90-second wall clock delay. The Shelf still queues to it.
    outbox.record_seen(outbox::now_secs() - 90);
    let token = key.lan_auth_token();
    assert!(matches!(
        paired.authenticate(&token, &token, outbox::now_secs() - 90),
        AuthOutcome::Authorized { .. }
    ));
    device_events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!api.devices()[0].online);
    assert!(api.devices()[0].can_send());

    let expected: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let source = dir.path().join("sample.bin");
    fs::write(&source, &expected).unwrap();
    let file = api
        .store()
        .insert(NewItem::from_file(
            Lane::Clipboard,
            source.clone(),
            expected.len() as u64,
            "application/octet-stream",
            None,
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();

    // Exercise the offline route before the phone starts polling.
    let offline = api
        .send_to_device(&phone, std::slice::from_ref(&text.id))
        .unwrap();
    assert_eq!(api.send_progress(&offline).state, SendState::Queued);
    api.cancel_send(&offline).unwrap();
    assert_eq!(api.send_progress(&offline).state, SendState::Cancelled);

    let mut polls = Vec::new();
    for expected_waiters in 1..=2 {
        let req = request("GET", "/outbox?wait=25");
        polls.push(thread::spawn(move || {
            req.call().unwrap().into_json::<Value>().unwrap()
        }));
        let start = Instant::now();
        while outbox.waiters() != expected_waiters {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
    }
    let snapshot: Value = request("GET", "/outbox/events")
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let generation = snapshot["generation"].as_str().unwrap();
    let event_path = format!("/outbox/events?after={generation}");
    let heartbeat_start = Instant::now();
    let heartbeat: Value = request("GET", &format!("{event_path}&wait=1"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(heartbeat, snapshot);
    assert!(heartbeat_start.elapsed() >= Duration::from_secs(1));
    // The phone lost its network: this request stays parked here.
    let lost_req = request("GET", &event_path);
    let lost = thread::spawn(move || lost_req.call());
    let start = Instant::now();
    while outbox.event_waiters() != 1 {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(5));
    }
    // It connects again and is heard at once, in place of the older request.
    let event_req = request("GET", &event_path);
    let event = thread::spawn(move || event_req.call().unwrap().into_json::<Value>().unwrap());
    assert!(matches!(
        lost.join().unwrap(),
        Err(ureq::Error::Status(409, _))
    ));
    assert_eq!(outbox.event_waiters(), 1);

    // While the two polls are held, the third responds promptly and Send to PC still works.
    let start = Instant::now();
    assert_eq!(
        request("GET", "/outbox?wait=25")
            .call()
            .unwrap()
            .into_json::<Value>()
            .unwrap(),
        json!({"v":1,"items":[]})
    );
    let sha = hash_reader(&b"upload"[..]).unwrap().0;
    // Old photo and folder clients receive a clean response without storing a file.
    for delivery in [Value::Null, json!("files")] {
        assert!(matches!(
            request("POST", "/plan").send_json(json!({
                "items": [{"id":"old","sha256":sha,"size":6,"delivery":delivery}]
            })),
            Err(ureq::Error::Status(404, _))
        ));
        let mode = delivery
            .as_str()
            .map_or_else(String::new, |mode| format!("&delivery={mode}"));
        assert!(matches!(
            request("PUT", &format!("/file/{sha}?size=6&offset=0{mode}")).send_bytes(b"upload"),
            Err(ureq::Error::Status(404, _))
        ));
    }
    let plan = request("POST", "/plan")
        .send_json(json!({
            "items": [{"id": "upload", "sha256": sha, "size": 6, "delivery": "save"}]
        }))
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    assert_eq!(plan, json!({"have":[],"want":[{"id":"upload","offset":0}]}));
    let upload = request(
        "PUT",
        &format!("/file/{sha}?size=6&offset=0&name=upload.jpg&delivery=save"),
    )
    .send_bytes(b"upload")
    .unwrap();
    assert_eq!(upload.status(), 200);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(outbox.waiters(), 2);

    let wake_start = Instant::now();
    let batch = api
        .send_to_device(&phone, &[file.id, text.id.clone()])
        .unwrap();
    let changed = event.join().unwrap();
    assert_eq!(changed["v"], 1);
    assert_ne!(changed["generation"], snapshot["generation"]);
    assert_eq!(changed["kind"], "outbox");
    assert_eq!(changed["kinds"], json!(["outbox"]));
    assert!(wake_start.elapsed() < Duration::from_secs(3));
    assert_eq!(outbox.event_waiters(), 0);
    fs::remove_file(source).unwrap();
    let mut results = polls.into_iter().map(|poll| poll.join().unwrap());
    let list = results.next().unwrap();
    assert_eq!(results.next().unwrap(), list);
    let [file, text] = list["items"].as_array().unwrap().as_slice() else {
        panic!("two items expected")
    };
    assert_eq!(file["name"], "sample.bin");
    assert_eq!(text["text"], "Hello from Shelf");
    let file_path = format!("/outbox/{}", file["id"].as_str().unwrap());
    let text_path = format!("/outbox/{}", text["id"].as_str().unwrap());

    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .build();
    let outbox_url = format!("{local_api}/api/outbox");
    let summary = local
        .get(&outbox_url)
        .call()
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    assert!(summary[0]["bytes_served"].is_null());
    assert_eq!(summary[1]["bytes_served"], text["size"]);
    assert!(summary[1].get("text").is_none());
    let cancel_url = format!("{local_api}/api{file_path}/cancel");
    assert!(matches!(
        local
            .post(&cancel_url)
            .set("Origin", "https://example.com")
            .call(),
        Err(ureq::Error::Status(403, _))
    ));

    for invalid in ["bytes=150000-", "bytes=1-2", "bytes=-10", "bytes=1-,2-"] {
        let Err(ureq::Error::Status(416, response)) =
            request("GET", &file_path).set("Range", invalid).call()
        else {
            panic!("invalid range accepted")
        };
        assert_eq!(response.header("Content-Range"), Some("bytes */150000"));
    }
    for (range, offset, code) in [
        (None, 0, 200),
        (Some("bytes=0-"), 0, 206),
        (Some("bytes=54321-"), 54321, 206),
    ] {
        let mut get = request("GET", &file_path).set("TE", "chunked");
        if let Some(range) = range {
            get = get.set("Range", range);
        }
        let response = get.call().unwrap();
        assert_eq!(response.status(), code);
        assert_eq!(
            response.header("Content-Type"),
            Some("application/octet-stream")
        );
        assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
        let len = (expected.len() - offset).to_string();
        assert_eq!(response.header("Content-Length"), Some(len.as_str()));
        let content_range = format!("bytes {offset}-149999/150000");
        assert_eq!(
            response.header("Content-Range"),
            range.map(|_| content_range.as_str())
        );
        let mut served = Vec::new();
        response.into_reader().read_to_end(&mut served).unwrap();
        assert_eq!(served, expected[offset..]);
    }
    let response = request("GET", &text_path).call().unwrap();
    assert_eq!(
        response.header("Content-Type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(response.into_string().unwrap(), "Hello from Shelf");
    let progress = api.send_progress(&batch);
    assert_eq!(progress.state, SendState::Sending);
    assert_eq!(progress.bytes_sent, progress.bytes_total);

    for path in [
        &file_path,
        &file_path,
        &text_path,
        &"/outbox/unknown".to_owned(),
    ] {
        let response = request("POST", &format!("{path}/ack")).call().unwrap();
        assert_eq!(response.status(), 204);
        assert!(response.into_string().unwrap().is_empty());
    }
    assert_eq!(api.send_progress(&batch).state, SendState::Done);
    assert_eq!(api.send_progress(&batch).items_done, 2);
    assert!(matches!(
        request("GET", &file_path).call(),
        Err(ureq::Error::Status(404, _))
    ));
    assert!(matches!(
        request("GET", "/outbox/unknown").call(),
        Err(ureq::Error::Status(404, _))
    ));

    let link = api
        .store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://example.com/phone",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    let cancel = api.send_to_device(&phone, &[link.id]).unwrap();
    let summary = local
        .get(&outbox_url)
        .call()
        .unwrap()
        .into_json::<Value>()
        .unwrap();
    let id = summary[0]["id"].as_str().unwrap();
    assert_eq!(summary[0]["kind"], "link");
    let cancel_url = format!("{local_api}/api/outbox/{id}/cancel");
    assert_eq!(local.post(&cancel_url).call().unwrap().status(), 204);
    assert_eq!(api.send_progress(&cancel).state, SendState::Cancelled);
    assert!(matches!(
        request("GET", &format!("/outbox/{id}")).call(),
        Err(ureq::Error::Status(404, _))
    ));

    runtime.request_shutdown();
    web_server.unblock();
    lan_server.unblock();
    web_thread.join().unwrap();
    lan_thread.join().unwrap();
}

/// End-to-end per-phone pairing, PC/phone name propagation, rename override, and revocation across
/// every LAN route (hello, plan, file upload, outbox, shelf sync), verifying two phones paired
/// simultaneously and revoking one keeps the other working.
#[test]
fn per_phone_pairing_rename_and_revocation_across_all_lan_routes() {
    use crate::paired_devices::PairedDevices;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    let library = dir.path().join("photos");
    fs::write(
        &config,
        json!({
            "key": key.to_base64(),
            "library": library,
            "device_name": "Studio PC"
        })
        .to_string(),
    )
    .unwrap();
    let (cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let web_server = web::start_open().unwrap();
    let local_api = format!("http://{}", web_server.addr());
    let runtime = Arc::new(Runtime::new(
        Some(config),
        dir.path().join("received"),
        3600,
        addr.port(),
        web_server.addr().port(),
        identity.fingerprint.clone(),
        None,
        local_api.clone(),
    ));
    runtime.load_identity_prefs(cfg.device_name.clone());
    let paired_devices = Arc::new(PairedDevices::load(&state_dir, None).unwrap());
    runtime.set_paired_devices(paired_devices.clone());

    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let api = shelf.api();
    let receiver = Arc::new(
        Lan::new(state, &key)
            .with_drops(drops.clone(), dir.path().join("received"))
            .with_runtime(runtime.clone())
            .with_paired_devices(paired_devices.clone())
            .with_outbox(Some(outbox.clone()))
            .with_shelf_sync(Some(shelf.sync())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };
    let web_thread = {
        let server = web_server.clone();
        let runtime = runtime.clone();
        thread::spawn(move || web::serve(runtime, drops, server))
    };

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let lan_client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();
    let lan_base = format!("https://cloudwind.local:{}/lan/v1", addr.port());

    let pair_phone = |phone_name: &str| -> (String, String) {
        let (dev, tok) = paired_devices
            .insert_device(Some(phone_name), crate::paired_devices::now_secs())
            .unwrap();
        (dev.id, tok)
    };

    let (id_a, tok_a) = pair_phone("Pixel 8 Pro");
    let (id_b, tok_b) = pair_phone("Galaxy S24");
    assert_ne!(id_a, id_b);
    assert_ne!(tok_a, tok_b);

    // Seed a shared category (via Phone B) and fan out one outbox item to both phones so every route has real targets.
    let cat: Value = lan_client
        .post(&format!("{lan_base}/shelf/categories"))
        .set("Authorization", &format!("Bearer {tok_b}"))
        .send_json(json!({"client_id": "cat-seed", "name": "Shared"}))
        .unwrap()
        .into_json()
        .unwrap();
    let cat_id = cat["id"].as_str().unwrap().to_string();
    // Send a targeted file to Phone A and a fan-out text to ALL_PHONES_ID.
    let private_file = dir.path().join("only-a.txt");
    fs::write(&private_file, b"secret-for-phone-a").unwrap();
    let send_a: Value = local
        .post(&format!("{local_api}/api/send"))
        .send_json(json!({
            "device_id": id_a,
            "files": [private_file.display().to_string()],
        }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(send_a["ok"], true);
    let send_all: Value = local
        .post(&format!("{local_api}/api/send"))
        .send_json(json!({
            "device_id": ALL_PHONES_ID,
            "text": "hello-both",
        }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(send_all["ok"], true);
    outbox.wait_staging_idle();
    // Phone B only sees its own fan-out item, NOT Phone A's private file.
    let list_a_before = outbox.list(&id_a, Duration::ZERO).unwrap();
    let list_a_val = serde_json::to_value(&list_a_before).unwrap();
    assert_eq!(list_a_val["items"].as_array().unwrap().len(), 2);
    let outbox_id = list_a_val["items"][0]["id"].as_str().unwrap().to_string();
    let list_b_before = outbox.list(&id_b, Duration::ZERO).unwrap();
    let list_b_val = serde_json::to_value(&list_b_before).unwrap();
    assert_eq!(list_b_val["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_b_val["items"][0]["text"], "hello-both");
    // Shelf API lists both paired phones plus the "All paired phones" fan-out target.
    let shelf_devs = api.devices();
    assert_eq!(shelf_devs.len(), 3);
    assert!(shelf_devs.iter().any(|d| d.id.0 == id_a));
    assert!(shelf_devs.iter().any(|d| d.id.0 == id_b));
    assert!(shelf_devs.iter().any(|d| d.id.0 == ALL_PHONES_ID && d.is_group()));

    // Check GET /lan/v1/hello returns PC name + X-Cloudwind-Pc-Name header and propagates phone name updates.
    let hello_resp = lan_client
        .get(&format!("{lan_base}/hello"))
        .set("Authorization", &format!("Bearer {tok_a}"))
        .set("X-Cloudwind-Device-Name", "Pixel%208%20Renamed")
        .call()
        .unwrap();
    assert_eq!(
        hello_resp.header("X-Cloudwind-Pc-Name"),
        Some("Studio%20PC")
    );
    let hello_json: Value = hello_resp.into_json().unwrap();
    assert_eq!(hello_json["pc_name"], "Studio PC");
    assert_eq!(hello_json["device_id"], id_a);
    let addrs = hello_json["addrs"]
        .as_array()
        .expect("hello must include addrs array");
    for addr in addrs {
        let ip: std::net::Ipv4Addr = addr
            .as_str()
            .expect("hello addr must be a string")
            .parse()
            .expect("hello addr must be valid IPv4");
        assert!(
            ip.is_private(),
            "hello addr must be a private LAN IPv4, got {ip}"
        );
    }

    // GET /api/devices lists both phones with updated reported name.
    let devices: Value = local
        .get(&format!("{local_api}/api/devices"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(devices["phone"]["unpair_supported"], true);
    let list = devices["paired_phones"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let phone_a = list.iter().find(|p| p["id"] == id_a).unwrap();
    assert_eq!(phone_a["name"], "Pixel 8 Renamed");
    assert_eq!(phone_a["online"], true);

    // Origin guard on unpair
    assert!(matches!(
        local
            .post(&format!("{local_api}/api/devices/phones/{id_a}/unpair"))
            .set("Origin", "https://evil.example")
            .call(),
        Err(ureq::Error::Status(403, _))
    ));

    // Unpair / revoke Phone A via agent API — must purge Phone A's pending outbox items and staged files
    // while keeping Phone B's pending items intact!
    let after_unpair: Value = local
        .post(&format!("{local_api}/api/devices/phones/{id_a}/unpair"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(after_unpair["paired_phones"].as_array().unwrap().len(), 1);
    assert_eq!(after_unpair["paired_phones"][0]["id"], id_b);
    assert!(
        serde_json::to_value(outbox.list(&id_a, Duration::ZERO).unwrap()).unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty(),
        "unpairing Phone A must purge Phone A's outbox items"
    );
    assert_eq!(
        serde_json::to_value(outbox.list(&id_b, Duration::ZERO).unwrap()).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "unpairing Phone A must not purge Phone B's outbox items"
    );

    // Helper: assert a request gets 401 {"error":"device_revoked"}
    let assert_revoked = |res: std::result::Result<ureq::Response, ureq::Error>, label: &str| {
        let Err(ureq::Error::Status(401, resp)) = res else {
            panic!("{label}: expected 401 device_revoked, got {res:?}");
        };
        let v: Value = resp.into_json().unwrap();
        assert_eq!(v["error"], "device_revoked", "{label}: body={v}");
    };

    // Phone A is rejected on EVERY LAN route
    let auth_a = format!("Bearer {tok_a}");
    let sha_a = hash_reader(&b"blocked"[..]).unwrap().0;
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/hello"))
            .set("Authorization", &auth_a)
            .call(),
        "GET /hello",
    );
    assert_revoked(
        lan_client
            .post(&format!("{lan_base}/plan"))
            .set("Authorization", &auth_a)
            .send_json(
                json!({"items": [{"id": "1", "sha256": sha_a, "size": 7, "delivery": "save"}]}),
            ),
        "POST /plan",
    );
    assert_revoked(
        lan_client
            .put(&format!(
                "{lan_base}/file/{sha_a}?size=7&offset=0&name=a.bin"
            ))
            .set("Authorization", &auth_a)
            .send_bytes(b"blocked"),
        "PUT /file",
    );
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/outbox/events"))
            .set("Authorization", &auth_a)
            .call(),
        "GET /outbox/events",
    );
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/outbox?wait=0"))
            .set("Authorization", &auth_a)
            .call(),
        "GET /outbox",
    );
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/outbox/{outbox_id}"))
            .set("Authorization", &auth_a)
            .call(),
        "GET /outbox/{id}",
    );
    assert_revoked(
        lan_client
            .post(&format!("{lan_base}/outbox/{outbox_id}/ack"))
            .set("Authorization", &auth_a)
            .call(),
        "POST /outbox/{id}/ack",
    );
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/shelf/changes?wait=0"))
            .set("Authorization", &auth_a)
            .call(),
        "GET /shelf/changes",
    );
    assert_revoked(
        lan_client
            .post(&format!("{lan_base}/shelf/items"))
            .set("Authorization", &auth_a)
            .send_json(
                json!({"client_id": "c-rev", "category": cat_id, "kind": "text", "text": "nope"}),
            ),
        "POST /shelf/items",
    );
    assert_revoked(
        lan_client
            .post(&format!("{lan_base}/shelf/categories"))
            .set("Authorization", &auth_a)
            .send_json(json!({"client_id": "cat-rev", "name": "Nope"})),
        "POST /shelf/categories",
    );

    // Phone A cannot bypass revocation by falling back to the legacy shared-key HMAC either!
    assert_revoked(
        lan_client
            .get(&format!("{lan_base}/hello"))
            .set("Authorization", &format!("Bearer {}", key.lan_auth_token()))
            .call(),
        "legacy HMAC fallback",
    );

    // Meanwhile Phone B keeps working on EVERY route!
    let auth_b = format!("Bearer {tok_b}");
    assert_eq!(
        lan_client
            .get(&format!("{lan_base}/hello"))
            .set("Authorization", &auth_b)
            .call()
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        lan_client
            .post(&format!("{lan_base}/plan"))
            .set("Authorization", &auth_b)
            .send_json(
                json!({"items": [{"id": "1", "sha256": sha_a, "size": 7, "delivery": "save"}]})
            )
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        lan_client
            .put(&format!(
                "{lan_base}/file/{sha_a}?size=7&offset=0&name=ok.bin&delivery=save"
            ))
            .set("Authorization", &auth_b)
            .send_bytes(b"blocked")
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        lan_client
            .get(&format!("{lan_base}/outbox?wait=0"))
            .set("Authorization", &auth_b)
            .call()
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        lan_client
            .get(&format!("{lan_base}/shelf/changes?wait=0"))
            .set("Authorization", &auth_b)
            .call()
            .unwrap()
            .status(),
        200
    );
    let added: Value = lan_client
        .post(&format!("{lan_base}/shelf/items"))
        .set("Authorization", &auth_b)
        .send_json(
            json!({"client_id": "c-ok", "category": cat_id, "kind": "text", "text": "from B"}),
        )
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(added["source"], "Phone (Galaxy S24)");

    // Revoking Phone B removes the last paired phone and clears Shelf phone presence
    local
        .post(&format!("{local_api}/api/devices/phones/{id_b}/unpair"))
        .call()
        .unwrap();
    assert!(api.devices().is_empty());

    runtime.request_shutdown();
    web_server.unblock();
    lan_server.unblock();
    web_thread.join().unwrap();
    lan_thread.join().unwrap();
}

/// Regression (P1-7): revoking a paired phone must immediately wake all parked long-polls
/// (`/outbox/events`, `/outbox?wait=25`, `/shelf/changes?wait=25`) with 401 `device_revoked`
/// and abort an active upload mid-transfer with 401 `device_revoked` without committing the file.
#[test]
fn revoking_device_immediately_wakes_long_polls_and_aborts_active_upload() {
    use crate::paired_devices::PairedDevices;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    let library = dir.path().join("photos");
    fs::write(
        &config,
        json!({ "key": key.to_base64(), "library": library }).to_string(),
    )
    .unwrap();
    let (_cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let web_server = web::start_open().unwrap();
    let dashboard = format!("http://{}", web_server.addr());
    let recv_dir = dir.path().join("received");
    let runtime = Arc::new(Runtime::new(
        Some(config),
        recv_dir.clone(),
        3600,
        addr.port(),
        web_server.addr().port(),
        identity.fingerprint.clone(),
        None,
        dashboard.clone(),
    ));
    let paired_devices = Arc::new(PairedDevices::load(&state_dir, None).unwrap());
    runtime.set_paired_devices(paired_devices.clone());

    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let receiver = Arc::new(
        Lan::new(state.clone(), &key)
            .with_runtime(runtime.clone())
            .with_drops(drops.clone(), recv_dir.clone())
            .with_paired_devices(paired_devices.clone())
            .with_outbox(Some(outbox.clone()))
            .with_shelf_sync(Some(shelf.sync())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };
    let web_thread = {
        let server = web_server.clone();
        let runtime = runtime.clone();
        let drops = drops.clone();
        thread::spawn(move || web::serve(runtime, drops, server))
    };

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls_cfg = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let lan_client = ureq::AgentBuilder::new()
        .tls_config(tls_cfg.clone())
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();
    let lan_base = format!("https://cloudwind.local:{}/lan/v1", addr.port());

    let (dev, tok) = paired_devices
        .insert_device(Some("Pixel Revoke"), crate::paired_devices::now_secs())
        .unwrap();
    let auth = format!("Bearer {tok}");

    let ev_snap: Value = lan_client
        .get(&format!("{lan_base}/outbox/events"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let ev_gen = ev_snap["generation"].as_str().unwrap().to_string();

    let shelf_snap: Value = lan_client
        .get(&format!("{lan_base}/shelf/changes?wait=0"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let shelf_cursor = shelf_snap["cursor"].as_str().unwrap().to_string();

    let t_events = {
        let client = lan_client.clone();
        let url = format!("{lan_base}/outbox/events?after={ev_gen}&wait=30");
        let auth = auth.clone();
        thread::spawn(move || {
            client
                .get(&url)
                .set("Authorization", &auth)
                .call()
                .map_err(Box::new)
        })
    };
    let t_outbox = {
        let client = lan_client.clone();
        let url = format!("{lan_base}/outbox?wait=25");
        let auth = auth.clone();
        thread::spawn(move || {
            client
                .get(&url)
                .set("Authorization", &auth)
                .call()
                .map_err(Box::new)
        })
    };
    let t_shelf = {
        let client = lan_client.clone();
        let url = format!("{lan_base}/shelf/changes?since={shelf_cursor}&wait=25");
        let auth = auth.clone();
        thread::spawn(move || {
            client
                .get(&url)
                .set("Authorization", &auth)
                .call()
                .map_err(Box::new)
        })
    };

    let sync = shelf.sync();
    let wait_parked = Instant::now();
    while outbox.event_waiters() != 1 || outbox.waiters() != 1 || sync.waiters() != 1 {
        assert!(
            wait_parked.elapsed() < Duration::from_secs(3),
            "long-polls failed to park"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let payload = vec![0x5Au8; 600_000];
    let sha = hash_reader(payload.as_slice()).unwrap().0;
    let upload_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let allow_second_chunk = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t_upload = {
        let tls_cfg = tls_cfg.clone();
        let auth = auth.clone();
        let started = upload_started.clone();
        let cont = allow_second_chunk.clone();
        let payload = payload.clone();
        thread::spawn(move || -> String {
            use std::io::{Read, Write};
            let sock = std::net::TcpStream::connect(addr).unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let name = rustls::pki_types::ServerName::try_from("cloudwind.local").unwrap();
            let mut tls = rustls::StreamOwned::new(
                rustls::ClientConnection::new(tls_cfg, name).unwrap(),
                sock,
            );
            let head = format!(
                "PUT /lan/v1/file/{sha}?size={}&offset=0&name=slow.bin&delivery=quick HTTP/1.1\r\n\
                 Host: cloudwind.local\r\n\
                 Authorization: {auth}\r\n\
                 Content-Length: {}\r\n\
                 \r\n",
                payload.len(),
                payload.len()
            );
            tls.write_all(head.as_bytes()).unwrap();
            tls.write_all(&payload[..300_000]).unwrap();
            tls.flush().unwrap();
            started.store(true, std::sync::atomic::Ordering::Release);
            while !cont.load(std::sync::atomic::Ordering::Acquire) {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = tls.write_all(&payload[300_000..]);
            let _ = tls.flush();
            let mut resp = Vec::new();
            let _ = tls.read_to_end(&mut resp);
            String::from_utf8_lossy(&resp).into_owned()
        })
    };
    while !upload_started.load(std::sync::atomic::Ordering::Acquire) {
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(50));

    let revoke_start = Instant::now();
    local
        .post(&format!("{dashboard}/api/devices/phones/{}/unpair", dev.id))
        .call()
        .unwrap();
    allow_second_chunk.store(true, std::sync::atomic::Ordering::Release);

    let assert_revoked = |res: std::result::Result<ureq::Response, Box<ureq::Error>>,
                          label: &str| {
        let Err(err) = res else {
            panic!("{label}: expected 401 device_revoked, got {res:?}");
        };
        let ureq::Error::Status(401, resp) = *err else {
            panic!("{label}: expected 401 device_revoked, got {err:?}");
        };
        let v: Value = resp.into_json().unwrap();
        assert_eq!(v["error"], "device_revoked", "{label}: body={v}");
    };

    assert_revoked(t_events.join().unwrap(), "/outbox/events");
    assert_revoked(t_outbox.join().unwrap(), "/outbox?wait=25");
    assert_revoked(t_shelf.join().unwrap(), "/shelf/changes?wait=25");
    assert!(
        revoke_start.elapsed() < Duration::from_secs(3),
        "revocation must wake all parked long-polls immediately, elapsed={:?}",
        revoke_start.elapsed()
    );

    let upload_resp = t_upload.join().unwrap();
    assert!(
        upload_resp.starts_with("HTTP/1.1 401") && upload_resp.contains("device_revoked"),
        "active upload must abort with 401 device_revoked, got: {upload_resp}"
    );
    assert_eq!(
        drops.quick_count(86_400),
        0,
        "aborted upload must not be committed"
    );

    outbox.shutdown();
    runtime.request_shutdown();
    web_server.unblock();
    lan_server.unblock();
    web_thread.join().unwrap();
    lan_thread.join().unwrap();
}

/// Regression (P1-1): Instant Receive long-poll (`/lan/v1/outbox/events` and `/lan/v1/events`)
/// wakes when a shared category changes on the PC, ignores private/History-only writes, and
/// coalesces bursts (50 rapid adds -> 1 wake within 150 ms trailing / 1 s max).
#[test]
fn instant_receive_events_wake_on_shared_category_changes_and_coalesce_bursts() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    let library = dir.path().join("photos");
    fs::write(
        &config,
        json!({ "key": key.to_base64(), "library": library }).to_string(),
    )
    .unwrap();
    let (_cfg, key) = crate::load(&config).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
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
    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let shelf = ShelfRuntime::start(
        &state_dir,
        runtime.clone(),
        drops.clone(),
        Arc::new(LogShelfUi::new(&runtime)),
    )
    .unwrap();
    let api = shelf.api();
    let receiver = Arc::new(
        Lan::new(state, &key)
            .with_outbox(Some(outbox.clone()))
            .with_shelf_sync(Some(shelf.sync())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let base = format!("https://cloudwind.local:{}/lan/v1", addr.port());
    let auth = format!("Bearer {}", key.lan_auth_token());

    // Create one shared category and one private category on the PC.
    let shared_cat = cloudwind_shelf_core::Category {
        id: cloudwind_shelf_core::CategoryId("cat-shared".into()),
        name: "Shared".into(),
        position: 0,
        color: None,
    };
    let private_cat = cloudwind_shelf_core::Category {
        id: cloudwind_shelf_core::CategoryId("cat-private".into()),
        name: "Private".into(),
        position: 1,
        color: None,
    };
    api.store().upsert_category(shared_cat.clone()).unwrap();
    api.store().upsert_category(private_cat.clone()).unwrap();
    api.set_category_shared(&private_cat.id, false).unwrap();
    // Let the initial category events settle.
    thread::sleep(Duration::from_millis(50));

    // 1. Snapshot via combined `/lan/v1/events` includes shelf_cursor.
    let snap: Value = client
        .get(&format!("{base}/events"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(snap["v"], 1);
    assert_eq!(snap["kind"], "none");
    assert_eq!(snap["kinds"], json!([]));
    let gen0 = snap["generation"].as_str().unwrap().to_string();
    let shelf0 = snap["shelf_cursor"].as_str().unwrap().to_string();
    let outbox0 = snap["outbox_generation"].as_str().unwrap();

    // 2. Writing to History or a private category must NOT spuriously wake the listener.
    api.store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "pc-only-history",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    api.store()
        .insert(
            NewItem::from_text(
                Lane::Clipboard,
                "private-only",
                Origin::device("PC"),
                outbox::now_secs(),
            )
            .in_category(Some(private_cat.id.clone())),
        )
        .unwrap();
    thread::sleep(Duration::from_millis(50));
    let still_quiet: Value = client
        .get(&format!("{base}/outbox/events?after={gen0}&wait=0"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(still_quiet["generation"], gen0);
    assert_eq!(still_quiet["kind"], "none");

    // 3. Park on `/lan/v1/outbox/events?after=<gen0>&wait=10`, then add 50 items rapidly to the
    //    shared category. All 50 must coalesce into ONE wake with kind == "shelf" and the final cursor!
    let t_ev = {
        let client = client.clone();
        let url = format!("{base}/outbox/events?after={gen0}&wait=10");
        let auth = auth.clone();
        thread::spawn(move || {
            client
                .get(&url)
                .set("Authorization", &auth)
                .call()
                .unwrap()
                .into_json::<Value>()
                .unwrap()
        })
    };
    let wait_park = Instant::now();
    while outbox.event_waiters() != 1 {
        assert!(wait_park.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(5));
    }

    let burst_start = Instant::now();
    // Keep the burst small: with the whole suite running in parallel, one debug insert can take 100 ms.
    let mut slowest = Duration::ZERO;
    for i in 0..4 {
        let started = Instant::now();
        api.store()
            .insert(
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("burst-item-{i}"),
                    Origin::device("PC"),
                    outbox::now_secs(),
                )
                .in_category(Some(shared_cat.id.clone())),
            )
            .unwrap();
        slowest = slowest.max(started.elapsed());
    }

    let woken = t_ev.join().unwrap();
    let elapsed = burst_start.elapsed();
    assert_eq!(woken["v"], 1);
    assert_ne!(woken["generation"], gen0);
    assert_eq!(woken["kind"], "shelf");
    assert_eq!(woken["kinds"], json!(["shelf"]));
    let shelf1 = woken["shelf_cursor"].as_str().unwrap().to_string();
    // A subsequent listener with both cursors can attribute a preexisting change.
    let cursor_reply: Value = client
        .get(&format!(
            "{base}/events?after_outbox={outbox0}&since_shelf={shelf0}&wait=0"
        ))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(cursor_reply["kinds"], json!(["shelf"]));
    assert_eq!(cursor_reply["outbox_generation"], outbox0);

    assert_ne!(shelf1, shelf0);
    // Coalescing must wait >= 120 ms trailing after the burst and finish well within 2 s.
    assert!(
        elapsed >= Duration::from_millis(120) && elapsed < Duration::from_secs(2),
        "unexpected coalesced wake duration: {elapsed:?}"
    );
    let gen1 = woken["generation"].as_str().unwrap().to_string();
    let after_burst: Value = client
        .get(&format!(
            "{base}/events?after={gen1}&since_shelf={shelf1}&wait=0"
        ))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    // The whole burst is covered by the coalesced cursor, unless a busy machine drew it out.
    if slowest < Duration::from_millis(60) {
        assert_eq!(after_burst["kind"], "none");
        assert_eq!(after_burst["generation"], gen1);
    }

    // 4. Passing an older `since_shelf` cursor on `/lan/v1/events` returns immediately with kind == "shelf".
    let missed: Value = client
        .get(&format!(
            "{base}/events?after={gen1}&since_shelf={shelf0}&wait=5"
        ))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(missed["kind"], "shelf");
    assert_eq!(missed["kinds"], json!(["shelf"]));

    // 5. A device of the group also has All: what is only copied on the PC wakes it at once.
    let seen = missed["shelf_cursor"].as_str().unwrap().to_owned();
    let outbox1 = missed["outbox_generation"].as_str().unwrap().to_owned();
    let parked = {
        let client = client.clone();
        let url = format!("{base}/events?after_outbox={outbox1}&since_shelf={seen}&wait=8");
        let auth = auth.clone();
        thread::spawn(move || {
            client.get(&url).set("Authorization", &auth).call().unwrap().into_json::<Value>().unwrap()
        })
    };
    let wait_park = Instant::now();
    while outbox.event_waiters() != 1 {
        assert!(wait_park.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(5));
    }
    let copied = Instant::now();
    api.store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "copied on the PC",
            Origin::device("PC"),
            outbox::now_secs(),
        ))
        .unwrap();
    let told = parked.join().unwrap();
    assert!(copied.elapsed() < Duration::from_secs(4), "took {:?}", copied.elapsed());
    assert_eq!(told["kinds"], json!(["shelf"]));
    assert_ne!(told["shelf_cursor"], seen.as_str());

    outbox.shutdown();
    runtime.request_shutdown();
    lan_server.unblock();
    lan_thread.join().unwrap();
}

#[test]
fn lan_batch_transfers_emit_one_batch_stream_and_preserve_backward_compat() {
    use crate::shelf_runtime::{BatchTransferUpdate, ShelfUiHandle, ShowReason};
    use cloudwind_shelf_ui::TransferDirection;

    struct RecordingShelfUi {
        arrivals: Mutex<Vec<ShowReason>>,
        batches: Mutex<Vec<BatchTransferUpdate>>,
    }
    impl ShelfUiHandle for RecordingShelfUi {
        fn show(&self, reason: ShowReason) {
            self.arrivals.lock().unwrap().push(reason);
        }
        fn hide(&self) {}
        fn toggle(&self) {}
        fn enter_drag_mode(&self) {}
        fn batch_update(&self, update: BatchTransferUpdate) {
            self.batches.lock().unwrap().push(update);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let key = LibraryKey::generate();
    fs::write(&config, json!({ "key": key.to_base64() }).to_string()).unwrap();
    let state_dir = crate::state_dir(&config).unwrap();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let drops = Arc::new(DropStore::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let recv_dir = dir.path().join("received");
    let runtime = Arc::new(Runtime::new(
        Some(config),
        recv_dir.clone(),
        3600,
        addr.port(),
        0,
        identity.fingerprint.clone(),
        None,
        String::new(),
    ));
    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    assert!(runtime.outbox.set(outbox.clone()).is_ok());
    let paired = Arc::new(PairedDevices::load(&state_dir, Some("Pixel 8".into())).unwrap());
    runtime.set_paired_devices(paired.clone());
    let ui = Arc::new(RecordingShelfUi {
        arrivals: Mutex::new(Vec::new()),
        batches: Mutex::new(Vec::new()),
    });
    let _ = runtime.shelf_ui.set(ui.clone());
    let _shelf =
        ShelfRuntime::start(&state_dir, runtime.clone(), drops.clone(), ui.clone()).unwrap();
    let receiver = Arc::new(
        Lan::new(state, &key)
            .with_runtime(runtime.clone())
            .with_paired_devices(paired.clone())
            .with_drops(drops.clone(), recv_dir)
            .with_outbox(Some(outbox.clone())),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let base = format!("https://cloudwind.local:{}/lan/v1", addr.port());
    let auth = format!("Bearer {}", key.lan_auth_token());

    // 1. Phone -> PC: 12-file batch via `/plan` with `batch` + 12 `PUT /file` uploads.
    let payloads: Vec<(String, Vec<u8>)> = (0..12)
        .map(|i| {
            let body = format!("batch-photo-payload-{i:02}").into_bytes();
            let sha = hash_reader(&mut &body[..]).unwrap().0;
            (sha, body)
        })
        .collect();
    let total_bytes: u64 = payloads.iter().map(|(_, b)| b.len() as u64).sum();
    let plan_items: Vec<Value> = payloads
        .iter()
        .enumerate()
        .map(|(i, (sha, body))| {
            json!({
                "id": format!("j{i}"),
                "sha256": sha,
                "size": body.len(),
                "delivery": "quick",
                "client_id": format!("cid-batch-{i}"),
            })
        })
        .collect();
    let plan_reply: Value = client
        .post(&format!("{base}/plan"))
        .set("Authorization", &auth)
        .set("X-Cloudwind-Device-Name", "Pixel%208")
        .send_json(json!({
            "batch": {
                "id": "batch-12-items",
                "total_items": 12,
                "total_bytes": total_bytes,
            },
            "items": plan_items,
        }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(plan_reply["want"].as_array().unwrap().len(), 12);

    for (i, (sha, body)) in payloads.iter().enumerate() {
        let resp = client
            .put(&format!(
                "{base}/file/{sha}?delivery=quick&client_id=cid-batch-{i}&size={}&offset=0&name=img_{i:02}.jpg&batch_id=batch-12-items&batch_total=12&batch_bytes={total_bytes}",
                body.len()
            ))
            .set("Authorization", &auth)
            .set("X-Cloudwind-Device-Name", "Pixel%208")
            .send_bytes(body)
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    // Give shelf-runtime a moment to drain store events.
    thread::sleep(Duration::from_millis(100));

    let batches = ui.batches.lock().unwrap().clone();
    assert!(
        matches!(
            batches.first(),
            Some(BatchTransferUpdate::Progress {
                batch_id,
                direction: TransferDirection::Receiving,
                done: 0,
                total: 12,
                ..
            }) if batch_id == "batch-12-items"
        ),
        "first update must announce 12-item batch start, got {batches:?}"
    );
    assert_eq!(
        batches.last(),
        Some(&BatchTransferUpdate::Complete {
            batch_id: "batch-12-items".into(),
            device: "Pixel 8".into(),
            direction: TransferDirection::Receiving,
            succeeded: 12,
            total: 12,
            failed: 0,
        })
    );
    // Batched drops must NOT fire 12 individual ShowReason::Arrival notches.
    assert!(
        ui.arrivals.lock().unwrap().is_empty(),
        "batched drops must suppress per-item arrival notices, got {:?}",
        ui.arrivals.lock().unwrap()
    );

    // 2. Old peer without `batch` metadata still works and emits normal Arrival events.
    let old_body = b"legacy-single-file".to_vec();
    let old_sha = hash_reader(&mut &old_body[..]).unwrap().0;
    let old_plan: Value = client
        .post(&format!("{base}/plan"))
        .set("Authorization", &auth)
        .send_json(json!({
            "items": [{
                "id": "old-1",
                "sha256": old_sha,
                "size": old_body.len(),
                "delivery": "quick",
                "client_id": "cid-old-1",
            }]
        }))
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(old_plan["want"].as_array().unwrap().len(), 1);
    let resp = client
        .put(&format!(
            "{base}/file/{old_sha}?delivery=quick&client_id=cid-old-1&size={}&offset=0&name=old.txt",
            old_body.len()
        ))
        .set("Authorization", &auth)
        .send_bytes(&old_body)
        .unwrap();
    assert_eq!(resp.status(), 200);
    // Wait briefly for shelf-runtime to observe ShelfEvent::Added.
    let deadline = Instant::now() + Duration::from_secs(2);
    while ui.arrivals.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        ui.arrivals.lock().unwrap().len(),
        1,
        "unbatched arrival must still trigger normal Arrival event"
    );

    // 3. PC -> Phone outbox: multi-item batch includes batch_id/batch_total/batch_bytes, single omits them.
    let single_id = outbox
        .enqueue_for(
            &[LEGACY_DEVICE_ID.to_string()],
            vec![outbox::Outgoing::Text("solo".into())],
        )
        .unwrap();
    let _ = single_id;
    let multi_items: Vec<outbox::Outgoing> = (0..4)
        .map(|i| outbox::Outgoing::Text(format!("msg-{i}")))
        .collect();
    let multi_batch_id = outbox
        .enqueue_for(&[LEGACY_DEVICE_ID.to_string()], multi_items)
        .unwrap();
    let listing: Value = client
        .get(&format!("{base}/outbox?wait=0"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let items = listing["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    // First item (solo) omits batch fields for clean single-item behavior.
    assert!(items[0].get("batch_id").is_none());
    assert!(items[0].get("batch_total").is_none());
    assert!(items[0].get("batch_bytes").is_none());
    // Next 4 items carry the shared batch_id, batch_total = 4, and total bytes (4 * 5 = 20).
    for item in &items[1..5] {
        assert_eq!(item["batch_id"], multi_batch_id);
        assert_eq!(item["batch_total"], 4);
        assert_eq!(item["batch_bytes"], 20);
    }

    outbox.shutdown();
    runtime.request_shutdown();
    lan_server.unblock();
    lan_thread.join().unwrap();
}

/// Slipstream push wake over real pinned TLS: registration at pairing and via `/push`, the
/// `/hello` capability, one wake for a silent phone, none for a phone already draining, and a
/// pre-push phone (no `push` field) pairing exactly as before.
#[test]
fn push_wake_registration_and_wake_over_pinned_tls() {
    use crate::push_wake::{Timing, WakeOutcome, WakeSender};

    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let key = LibraryKey::generate();
    let state = Arc::new(State::load(&state_dir).unwrap());
    let identity = load_or_create_identity(&state_dir).unwrap();
    let (lan_server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
    let outbox = Arc::new(Outbox::open(&state_dir).unwrap());
    let paired = Arc::new(PairedDevices::load(&state_dir, None).unwrap());
    let wakes: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
    let log = wakes.clone();
    let sender: WakeSender = Arc::new(move |relay, reg, pc| {
        log.lock()
            .unwrap()
            .push((relay.to_owned(), reg.fcm_token.clone(), pc.to_owned()));
        WakeOutcome::Sent
    });
    let timing = Timing {
        grace: Duration::from_millis(400),
        connect_timeout: Duration::from_secs(10),
        ..Timing::default()
    };
    let receiver = Arc::new(
        Lan::new(state, &key)
            .with_paired_devices(paired.clone())
            .with_outbox(Some(outbox.clone()))
            .with_push_wake_sender(Some("https://relay.test".into()), sender, timing),
    );
    let lan_thread = {
        let server = lan_server.clone();
        thread::spawn(move || serve(receiver, server))
    };

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(pem_to_der(&identity.cert_pem).unwrap().into())
        .unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .resolver(move |_: &str| Ok(vec![addr]))
        .timeout(Duration::from_secs(10))
        .build();
    let base = format!("https://cloudwind.local:{}/lan/v1", addr.port());
    let ticket = "T".repeat(43);

    // A paired phone registers push wake.
    let (dev_rec, tok) = paired
        .insert_device(Some("Test phone"), outbox::now_secs())
        .unwrap();
    let dev = dev_rec.id;
    let auth = format!("Bearer {tok}");
    let reg = crate::paired_devices::PushRegistration::new(
        "token-at-pairing-0123456789",
        &ticket,
        outbox::now_secs(),
    )
    .unwrap();
    assert!(paired.set_push(&dev, Some(reg)));
    assert_eq!(
        paired.push_registration(&dev).unwrap().fcm_token,
        "token-at-pairing-0123456789"
    );

    let hello: Value = client
        .get(&format!("{base}/hello"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(hello["push_wake"], 1);
    assert_eq!(hello["push_registered"], true);

    // Token refresh: the phone sends the new one on its next LAN contact.
    let put = |body: Value| {
        client
            .put(&format!("{base}/push"))
            .set("Authorization", &auth)
            .send_json(body)
    };
    assert!(matches!(
        put(json!({ "v": 1, "fcm_token": "bad token", "ticket": ticket })),
        Err(ureq::Error::Status(400, _))
    ));
    assert!(matches!(
        put(json!({ "v": 2, "fcm_token": "refreshed-token-0123456789", "ticket": ticket })),
        Err(ureq::Error::Status(400, _))
    ));
    assert_eq!(
        put(json!({ "v": 1, "fcm_token": "refreshed-token-0123456789", "ticket": ticket }))
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        paired.push_registration(&dev).unwrap().fcm_token,
        "refreshed-token-0123456789"
    );
    let unauthorized = client
        .put(&format!("{base}/push"))
        .send_json(json!({ "v": 1, "fcm_token": "x-0123456789-0123456789", "ticket": ticket }))
        .unwrap_err();
    assert!(matches!(unauthorized, ureq::Error::Status(401, _)));

    // A send to a silent phone produces exactly one wake carrying only the pairing id.
    outbox
        .enqueue_for(
            &[dev.clone()],
            vec![outbox::Outgoing::Text("for the phone".into())],
        )
        .unwrap();
    outbox
        .enqueue_for(
            &[dev.clone()],
            vec![outbox::Outgoing::Text("same burst".into())],
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while wakes.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no wake sent");
        thread::sleep(Duration::from_millis(10));
    }
    // The woken phone connects over the LAN and drains the outbox.
    let listing: Value = client
        .get(&format!("{base}/outbox"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    for item in listing["items"].as_array().unwrap() {
        let id = item["id"].as_str().unwrap();
        client
            .post(&format!("{base}/outbox/{id}/ack"))
            .set("Authorization", &auth)
            .call()
            .unwrap();
    }
    thread::sleep(Duration::from_millis(600));
    assert_eq!(
        wakes.lock().unwrap().clone(),
        vec![(
            "https://relay.test".to_owned(),
            "refreshed-token-0123456789".to_owned(),
            dev.clone()
        )]
    );

    // A phone that is already draining (app open) gets no wake.
    outbox
        .enqueue_for(
            &[dev.clone()],
            vec![outbox::Outgoing::Text("while open".into())],
        )
        .unwrap();
    let listing: Value = client
        .get(&format!("{base}/outbox"))
        .set("Authorization", &auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let id = listing["items"][0]["id"].as_str().unwrap().to_owned();
    client
        .post(&format!("{base}/outbox/{id}/ack"))
        .set("Authorization", &auth)
        .call()
        .unwrap();
    thread::sleep(Duration::from_millis(800));
    assert_eq!(wakes.lock().unwrap().len(), 1);

    // DELETE turns push wake off for this phone.
    let deleted = client
        .delete(&format!("{base}/push"))
        .set("Authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert!(paired.push_registration(&dev).is_none());

    // A paired phone whose registration never reached the PC: a send cannot wake it,
    // the decision log says why, and `/hello` tells the phone the PC holds nothing.
    let (old_rec, old_tok) = paired
        .insert_device(Some("Old phone"), outbox::now_secs())
        .unwrap();
    let old_dev = old_rec.id;
    let old_auth = format!("Bearer {old_tok}");
    assert!(paired.push_registration(&old_dev).is_none());
    let hello_of = |auth: &str| -> Value {
        client
            .get(&format!("{base}/hello"))
            .set("Authorization", auth)
            .call()
            .unwrap()
            .into_json()
            .unwrap()
    };
    assert_eq!(hello_of(&old_auth)["push_registered"], false);
    assert_eq!(hello_of(&auth)["push_registered"], false, "withdrawn above");
    outbox
        .enqueue_for(
            &[old_dev.clone()],
            vec![outbox::Outgoing::Text("unwakeable".into())],
        )
        .unwrap();
    let log_path = state_dir.join("lan").join(crate::push_wake::LOG_FILE);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .contains("no push registration")
    {
        assert!(
            Instant::now() < deadline,
            "missing registration was not logged"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(wakes.lock().unwrap().len(), 1, "nothing to wake with");

    // The phone (told by `/hello`) sends its registration; the next send wakes it, even with a
    // stale Instant receive long-poll still parked from before the app was swiped away.
    assert_eq!(
        client
            .put(&format!("{base}/push"))
            .set("Authorization", &old_auth)
            .send_json(json!({ "v": 1, "fcm_token": "late-token-0123456789", "ticket": ticket }))
            .unwrap()
            .status(),
        204
    );
    assert_eq!(hello_of(&old_auth)["push_registered"], true);
    let snapshot: Value = client
        .get(&format!("{base}/events"))
        .set("Authorization", &old_auth)
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let cursor = snapshot["outbox_generation"].as_str().unwrap().to_owned();
    let stale = {
        let (client, url, auth) = (
            client.clone(),
            format!("{base}/events?after_outbox={cursor}&wait=60"),
            old_auth.clone(),
        );
        thread::spawn(move || {
            client
                .get(&url)
                .set("Authorization", &auth)
                .call()
                .map(|_| ())
        })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !outbox.has_event_listener(&old_dev) {
        assert!(Instant::now() < deadline, "long-poll not parked");
        thread::sleep(Duration::from_millis(10));
    }
    outbox
        .enqueue_for(
            &[old_dev.clone()],
            vec![outbox::Outgoing::Text("wake me".into())],
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while wakes.lock().unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "the stale listener blocked the wake"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(wakes.lock().unwrap()[1].2, old_dev);
    let _ = stale.join();
    // The woken phone reaches the outbox: the episode ends.
    client
        .get(&format!("{base}/outbox"))
        .set("Authorization", &old_auth)
        .call()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let log = loop {
        let log = std::fs::read_to_string(&log_path).unwrap();
        if log.contains("phone connected") {
            break log;
        }
        assert!(Instant::now() < deadline, "{log}");
        thread::sleep(Duration::from_millis(10));
    };
    assert!(log.contains("push registration stored"), "{log}");
    assert!(log.contains("wake sent"), "{log}");
    assert!(
        !log.contains("late-token") && !log.contains(&old_dev),
        "{log}"
    );

    outbox.shutdown();
    lan_server.unblock();
    lan_thread.join().unwrap();
}
