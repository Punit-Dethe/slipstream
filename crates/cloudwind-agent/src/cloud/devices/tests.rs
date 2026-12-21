use super::*;
use crate::{
    cloud::{
        fake::{Fake, Fault},
        Engine, Limits, Tick,
    },
    peer::{MemberKind, NoopFeed},
};
use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine as _};
use cloudwind_shelf_core::DeviceSyncSettings;
use rustls::{
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    SignatureScheme,
};
use serde_json::{json, Value};
use std::path::Path;

type TestEngine = Engine<Fake, Box<dyn Fn() -> i64>>;

struct Computer {
    engine: TestEngine,
    devices: Arc<Devices>,
    shelf: Arc<SqliteStore>,
    _dir: tempfile::TempDir,
}

impl Computer {
    fn new(cloud: &Fake, name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
        let peers = PeerManager::new(
            dir.path(),
            &identity,
            name.into(),
            49731,
            DeviceSyncSettings {
                enabled: false,
                collections: false,
                ..Default::default()
            },
            Arc::new(NoopFeed),
            false,
            Box::new(Vec::new),
        )
        .unwrap();
        let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let devices = Arc::new(Devices::new(peers, Some("test")).unwrap());
        let mut engine = Self::engine(cloud, shelf.clone(), &devices);
        engine.set_devices(devices.clone());
        Self {
            engine,
            devices,
            shelf,
            _dir: dir,
        }
    }

    fn engine(cloud: &Fake, shelf: Arc<SqliteStore>, devices: &Devices) -> TestEngine {
        let clock = cloud.clone();
        Engine::new(
            shelf,
            cloud.clone(),
            Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
            devices.peers.members.id().into(),
            Limits::default(),
        )
        .unwrap()
    }

    fn publish(&self, since: Option<u64>) -> Result<()> {
        let mut publication = Publication::load(&self.shelf, "test")?;
        if let Some(since) = since {
            publication.since = since;
        }
        publication.publish(
            self.engine.store(),
            &self.shelf,
            "test",
            &self.devices.peers.members,
            now_ms(),
        )
    }

    fn check(&mut self) {
        self.engine.wake();
        self.engine.tick(Tick::default()).unwrap();
        self.devices.resolve(now_ms()).unwrap();
    }

    fn decides(&self, id: &str, decision: Decision) {
        let card = self
            .devices
            .cards()
            .into_iter()
            .find(|card| card.id == id && !card.waiting)
            .unwrap();
        self.devices
            .decide(id, &card.revision, decision, now_ms())
            .unwrap();
    }

    fn id(&self) -> &str {
        self.devices.peers.members.id()
    }

    fn known(&self, id: &str) -> bool {
        self.devices.peers.members.live_kind(id).is_some()
    }

    fn stop(&self) {
        self.devices.peers.shutdown();
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn add_both(a: &mut Computer, b: &mut Computer) {
    a.check();
    b.check();
    a.decides(b.id(), Decision::Add);
    b.decides(a.id(), Decision::Add);
    a.publish(None).unwrap();
    b.publish(None).unwrap();
    a.check();
    b.check();
}

#[test]
fn two_single_computers_add_in_either_order_and_at_once() {
    for order in [Some(false), Some(true), None] {
        let cloud = Fake::default();
        let mut a = Computer::new(&cloud, "Studio");
        let mut b = Computer::new(&cloud, "Laptop");
        a.publish(None).unwrap();
        a.check();
        assert!(a.devices.cards().is_empty());
        b.publish(None).unwrap();
        cloud.disorder(0, true, true);

        if let Some(reverse) = order {
            let (first, second) = if reverse {
                (&mut b, &mut a)
            } else {
                (&mut a, &mut b)
            };
            first.check();
            first.decides(second.id(), Decision::Add);
            first.publish(None).unwrap();
            first.check();
            assert!(first.devices.cards()[0].waiting);
            second.check();
            assert!(!second.known(first.id()));
            assert!(second.devices.cards()[0].already_added);
            assert_eq!(
                first.devices.cards()[0].check,
                second.devices.cards()[0].check
            );
            second.decides(first.id(), Decision::Add);
            second.publish(None).unwrap();
            first.check();
            second.check();
        } else {
            add_both(&mut a, &mut b);
        }
        assert!(a.known(b.id()) && b.known(a.id()));
        assert!(a.devices.cards().is_empty() && b.devices.cards().is_empty());
        assert!(!a.devices.peers.members.awaiting_confirmation(b.id()));
        assert!(!b.devices.peers.members.awaiting_confirmation(a.id()));
        assert!(!a.shelf.cloud_unreadable().unwrap());
        assert!(a.shelf.cloud_inventory_marks().unwrap().is_empty());
        a.publish(None).unwrap();
        b.publish(None).unwrap();
        a.check();
        b.check();
        let uploads = cloud.uploads();
        a.publish(None).unwrap();
        b.publish(None).unwrap();
        assert_eq!(cloud.uploads(), uploads);
    }
}

fn paired(a: &Computer, b: &Computer) {
    let a_members = &a.devices.peers.members;
    let b_members = &b.devices.peers.members;
    let (a_list, b_list) = (a_members.list(), b_members.list());
    a_members
        .join_computer(
            &b_members.own(),
            &b_list,
            std::net::Ipv4Addr::LOCALHOST,
            49731,
        )
        .unwrap();
    b_members
        .join_computer(
            &a_members.own(),
            &a_list,
            std::net::Ipv4Addr::LOCALHOST,
            49731,
        )
        .unwrap();
    a_members.merge(b.id(), &b_members.list()).unwrap();
    b_members.merge(a.id(), &a_members.list()).unwrap();
}

#[test]
fn group_of_three_learns_addition_and_removal_only_from_cloud() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    let mut b = Computer::new(&cloud, "B");
    let mut c = Computer::new(&cloud, "C");
    let mut d = Computer::new(&cloud, "D");
    paired(&a, &b);
    paired(&b, &c);
    a.devices
        .peers
        .members
        .merge(b.id(), &b.devices.peers.members.list())
        .unwrap();
    c.devices
        .peers
        .members
        .merge(b.id(), &b.devices.peers.members.list())
        .unwrap();
    for pc in [&a, &b, &c, &d] {
        pc.publish(Some(now_ms() - 5_000)).unwrap();
    }
    d.check();
    let offered = d
        .devices
        .cards()
        .into_iter()
        .find(|card| card.id == a.id())
        .unwrap();
    assert_eq!(
        offered
            .brings
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["B", "C"])
    );
    add_both(&mut a, &mut d);
    b.check();
    c.check();
    assert!(b.known(d.id()) && c.known(d.id()));
    assert!(d.known(b.id()) && d.known(c.id()));

    a.devices.peers.remove_member(d.id()).unwrap();
    // Offline networks: the tombstone is delivered by A's introduction.
    a.publish(None).unwrap();
    b.check();
    c.check();
    assert!(!b.known(d.id()) && !c.known(d.id()));
    // A member change alone is insufficient to ask again.
    d.devices
        .peers
        .members
        .update_local("New name".into(), Vec::new(), 49731)
        .unwrap();
    d.publish(None).unwrap();
    a.check();
    assert!(a.devices.cards().iter().all(|card| card.id != d.id()));
    d.check();
    assert!(d.devices.peers.take_cloud_departure());
    assert!(!d.devices.peers.members.own().live());
    d.devices.peers.members.cloud_sign_in().unwrap();
    d.publish(Some(now_ms() + 100)).unwrap();
    a.check();
    assert!(a.devices.cards().iter().any(|card| card.id == d.id()));
    a.decides(d.id(), Decision::Add);
    assert!(a.known(d.id()));
}

#[test]
fn decisions_survive_restart_until_their_deadline_or_a_new_sign_in() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    let b = Computer::new(&cloud, "B");
    b.publish(None).unwrap();
    a.check();
    a.decides(b.id(), Decision::NotNow);
    a.check();
    assert!(a.devices.cards().is_empty());

    let devices = Arc::new(Devices::new(a.devices.peers.clone(), Some("test")).unwrap());
    a.engine = Computer::engine(&cloud, a.shelf.clone(), &devices);
    a.engine.set_devices(devices.clone());
    a.devices = devices;
    a.check();
    assert!(a.devices.cards().is_empty());
    a.devices.resolve(now_ms() + 86_400_001).unwrap();
    assert_eq!(a.devices.cards().len(), 1);
    let card = a.devices.cards().remove(0);
    a.devices
        .decide(b.id(), &card.revision, Decision::Ignore, now_ms() + 86_400_001)
        .unwrap();
    a.check();
    assert!(a.devices.cards().is_empty());
    b.publish(Some(now_ms() + 100)).unwrap();
    a.check();
    assert_eq!(a.devices.cards().len(), 1);
}

fn sign_body(
    id: &str,
    since: u64,
    at: u64,
    raw: &str,
    sign: impl FnOnce(&[u8]) -> String,
) -> Vec<u8> {
    let sig = sign(signed_input(id, since, at, &hash(raw.as_bytes())).as_bytes());
    serde_json::to_vec(&Envelope {
        v: 1,
        id,
        since,
        at,
        members: serde_json::from_str(raw).unwrap(),
        sig: &sig,
    })
    .unwrap()
}

fn put(cloud: &Fake, key: &str, bytes: &[u8]) {
    cloud
        .put(
            key,
            Upload {
                bytes: bytes.len() as u64,
                reader: &mut Cursor::new(bytes),
            },
        )
        .unwrap();
}

#[test]
fn phone_object_uses_the_existing_phone_join() {
    let cloud = Fake::default();
    let mut pc = Computer::new(&cloud, "Reader");
    let introducer = Computer::new(&cloud, "Phone's computer");
    let keys = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let public = STANDARD.encode(crate::lan::pem_to_der(&keys.public_key_pem()).unwrap());
    let phone = introducer
        .devices
        .peers
        .members
        .join_phone(public, "ios".into(), "Phone".into(), None, &[], None)
        .unwrap();
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(keys.serialized_der()));
    let key = rustls::crypto::ring::sign::any_supported_type(&der).unwrap();
    let signer = key
        .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
        .unwrap();
    let now = now_ms();
    let body = sign_body(
        &phone.id,
        now,
        now,
        &serde_json::to_string(&introducer.devices.peers.members.list()).unwrap(),
        |bytes| STANDARD.encode(signer.sign(bytes).unwrap()),
    );
    put(
        &cloud,
        &format!("{PREFIX}{}/{:032x}.json", phone.id, 1),
        &body,
    );
    pc.check();
    assert_eq!(pc.devices.cards()[0].os, "ios");
    assert_eq!(pc.devices.cards()[0].brings, ["Phone's computer"]);
    pc.decides(&phone.id, Decision::Add);
    assert_eq!(
        pc.devices.peers.members.live_kind(&phone.id),
        Some(MemberKind::Phone)
    );
}

#[test]
fn invalid_introductions_cannot_replace_a_valid_request() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Reader");
    let b = Computer::new(&cloud, "Writer");
    b.publish(None).unwrap();
    let valid_key = cloud.keys().remove(0);
    let valid = get_bytes(&cloud, &valid_key).unwrap();
    let envelope: Value = serde_json::from_slice(&valid).unwrap();
    let mut wrong_id = envelope.clone();
    wrong_id["id"] = json!("9".repeat(64));
    let mut bad_signature = envelope.clone();
    bad_signature["sig"] = json!("AAAA");
    let mut forged = envelope.clone();
    forged["members"][0]["name"]["v"] = json!("Forged");
    let mut future_version = envelope.clone();
    future_version["v"] = json!(2);
    let mut future_time = envelope;
    future_time["at"] = json!(now_ms() + CLOCK_SKEW_MS + 1000);
    let corrupt = [wrong_id, bad_signature, forged, future_version, future_time];
    for (n, object) in corrupt.iter().enumerate() {
        let key = format!("{PREFIX}{}/{:032x}.json", b.id(), n);
        let bytes = serde_json::to_vec(object).unwrap();
        assert!(Introduction::decode(&key, &bytes, now_ms()).is_none());
        put(&cloud, &key, &bytes);
    }
    let key = format!("{PREFIX}{}/{:032x}.json", b.id(), 20);
    put(&cloud, &key, &vec![b'x'; MAX_BYTES as usize + 1]);
    let now = now_ms();
    let own = b.devices.peers.members.own();
    let records = vec![own; LIMIT + 1];
    let too_many = sign_body(
        b.id(),
        now,
        now,
        &serde_json::to_string(&records).unwrap(),
        |bytes| b.devices.peers.members.sign_introduction(bytes).unwrap(),
    );
    assert!(Introduction::decode(&key, &too_many, now).is_none());
    a.check();
    assert_eq!(a.devices.cards().len(), 1);
    assert_eq!(a.devices.cards()[0].name, "Writer");
}

#[test]
fn restart_recovers_publication_before_deleting_and_stops_uploading() {
    let cloud = Fake::default();
    let writer = Computer::new(&cloud, "Writer");
    writer.publish(None).unwrap();
    let old = cloud.keys().remove(0);
    writer
        .devices
        .peers
        .members
        .update_local("Renamed".into(), Vec::new(), 49731)
        .unwrap();
    cloud.fault(2, Fault::Fail);
    assert!(writer.publish(None).is_err());
    assert_eq!(cloud.keys().len(), 2);
    assert!(cloud.keys().contains(&old));
    writer.publish(None).unwrap();
    assert_eq!(cloud.keys().len(), 1);
    assert!(!cloud.keys().contains(&old));

    writer
        .devices
        .peers
        .members
        .update_local("Again".into(), Vec::new(), 49731)
        .unwrap();
    cloud.next_put_fault(Fault::CrashAfter);
    let interrupted =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| writer.publish(None)));
    assert!(interrupted.is_err());
    writer.publish(None).unwrap();
    assert_eq!(cloud.keys().len(), 1);
    let uploads = cloud.uploads();
    let operations = cloud.operations();
    for _ in 0..3 {
        writer.publish(None).unwrap();
    }
    assert_eq!(cloud.uploads(), uploads);
    assert_eq!(cloud.operations(), operations);
    Publication::load(&writer.shelf, "test")
        .unwrap()
        .remove(&cloud, &writer.shelf, "test")
        .unwrap();
    assert!(cloud.keys().is_empty());
}

#[test]
fn fixtures_cloud_devices() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/cloud_devices.json");
    if std::env::var_os("SLIPSTREAM_WRITE_CLOUD_DEVICE_FIXTURES").is_some() {
        let cloud = Fake::default();
        let reader = Computer::new(&cloud, "Fixture reader");
        let writer = Computer::new(&cloud, "Fixture writer");
        writer.publish(Some(now_ms() - 1000)).unwrap();
        let key = cloud.keys().remove(0);
        let body = String::from_utf8(get_bytes(&cloud, &key).unwrap().to_vec()).unwrap();
        let writer_id = writer.id();
        let reader_id = reader.id();
        let unknown = reader.devices.peers.members.list();
        paired(&reader, &writer);
        let accepted = reader.devices.peers.members.list();
        reader.devices.peers.members.remove(writer_id).unwrap();
        let removed = reader.devices.peers.members.list();
        let clock = now_ms() + 100;
        writer.publish(Some(clock)).unwrap();
        let new_key = cloud.keys().remove(0);
        let new_body = String::from_utf8(get_bytes(&cloud, &new_key).unwrap().to_vec()).unwrap();
        paired(&reader, &writer);
        writer.publish(None).unwrap();
        let rejoin_key = cloud.keys().remove(0);
        let rejoin_body =
            String::from_utf8(get_bytes(&cloud, &rejoin_key).unwrap().to_vec()).unwrap();
        let fixture = json!({
            "v": 1,
            "objects": [
                { "key": key, "body": body },
                { "key": new_key, "body": new_body },
                { "key": rejoin_key, "body": rejoin_body }
            ],
            "check_number": { "ids": [reader_id, writer_id], "digits": check_number(reader_id, writer_id) },
            "now": clock,
            "cases": [
                { "object": 0, "reader_members": unknown, "expected": "offer" },
                { "object": 0, "reader_members": accepted, "expected": "merge" },
                { "object": 0, "reader_members": removed, "expected": "ignore" },
                { "object": 1, "reader_members": removed, "expected": "offer" },
                { "object": 2, "reader_members": removed, "expected": "merge" }
            ]
        });
        fs::write(
            &path,
            serde_json::to_string_pretty(&fixture)
                .unwrap()
                .replace('\n', "\r\n")
                + "\r\n",
        )
        .unwrap();
    }
    let fixture: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let check = &fixture["check_number"];
    let (a, b) = (
        check["ids"][0].as_str().unwrap(),
        check["ids"][1].as_str().unwrap(),
    );
    assert_eq!(check_number(a, b), check["digits"].as_str().unwrap());
    assert_eq!(check_number(b, a), check["digits"].as_str().unwrap());
    let now = fixture["now"].as_u64().unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let object = &fixture["objects"][case["object"].as_u64().unwrap() as usize];
        let intro = Introduction::decode(
            object["key"].as_str().unwrap(),
            object["body"].as_str().unwrap().as_bytes(),
            now,
        )
        .unwrap();
        let records: Vec<Member> = serde_json::from_value(case["reader_members"].clone()).unwrap();
        let actual =
            crate::peer::members::fixture_case(records, intro.writer(), intro.since, intro.at, now);
        assert_eq!(actual, case["expected"].as_str().unwrap());
    }
}

#[test]
fn self_removal_crosses_the_cloud_and_does_not_offer_a_departed_device() {
    let cloud = Fake::default();
    let a = Computer::new(&cloud, "A");
    let mut b = Computer::new(&cloud, "B");
    paired(&a, &b);
    a.publish(None).unwrap();
    b.publish(None).unwrap();
    a.devices.peers.remove_member(a.id()).unwrap();
    a.publish(None).unwrap();
    b.check();
    assert!(!b.known(a.id()));
    assert!(b.devices.cards().is_empty());
    let mut unknown = Computer::new(&cloud, "Unrelated");
    unknown.check();
    assert!(unknown.devices.cards().iter().all(|card| card.id != a.id()));
}

#[test]
fn paused_collections_still_check_for_your_devices() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Reader");
    let b = Computer::new(&cloud, "Writer");
    b.publish(None).unwrap();
    a.engine.pause_library();
    a.check();
    assert_eq!(a.devices.cards()[0].id, b.id());
    assert!(a.shelf.cloud_identity().unwrap().1.is_none());
}
