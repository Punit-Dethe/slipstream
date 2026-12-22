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
use std::{path::Path, thread, time::Duration};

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
        publication.publish_observed(
            self.engine.store(),
            &self.shelf,
            "test",
            &self.devices.peers.members,
            Some(&self.devices),
            now_ms(),
            |_| {},
        )
    }

    /// Returns the devices that this check announces.
    fn check(&mut self) -> Vec<String> {
        self.engine.wake();
        self.engine.tick(Tick::default()).unwrap();
        let since = Publication::load(&self.shelf, "test").unwrap().since.max(1);
        self.devices.resolve(now_ms(), since).unwrap()
    }

    /// Checks and tells the others, as the service does after each sign-in.
    fn sync(&mut self) -> Vec<String> {
        let joined = self.check();
        self.publish(None).unwrap();
        joined
    }

    fn sign_in(&self) {
        let since = self.devices.peers.members.cloud_sign_in(now_ms()).unwrap();
        self.publish(Some(since)).unwrap();
    }

    fn removes(&self, id: &str) {
        thread::sleep(Duration::from_millis(2));
        self.devices.peers.remove_member(id).unwrap();
        thread::sleep(Duration::from_millis(2));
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

#[test]
fn signing_in_is_enough_in_either_order_and_at_once() {
    for order in [Some(false), Some(true), None] {
        let cloud = Fake::default();
        let mut a = Computer::new(&cloud, "Studio");
        let mut b = Computer::new(&cloud, "Laptop");
        a.sign_in();
        assert!(a.check().is_empty());
        thread::sleep(Duration::from_millis(2));
        b.sign_in();
        cloud.disorder(0, true, true);

        // Only the device that was there already announces the new one.
        match order {
            Some(false) => {
                assert_eq!(a.sync(), ["Laptop"]);
                assert!(b.sync().is_empty());
            }
            Some(true) => {
                assert!(b.sync().is_empty());
                assert_eq!(a.sync(), ["Laptop"]);
            }
            None => {
                assert_eq!(a.check(), ["Laptop"]);
                assert!(b.check().is_empty());
            }
        }
        assert!(a.known(b.id()) && b.known(a.id()));
        for _ in 0..3 {
            assert!(a.sync().is_empty() && b.sync().is_empty());
        }
        assert_eq!(
            a.devices.peers.members.digest(),
            b.devices.peers.members.digest()
        );
        assert!(!a.shelf.cloud_unreadable().unwrap());
        assert!(a.shelf.cloud_inventory_marks().unwrap().is_empty());
        let uploads = cloud.uploads();
        a.sync();
        b.sync();
        assert_eq!(cloud.uploads(), uploads);
    }
}

#[test]
fn a_failed_introduction_download_retries_without_a_new_publication() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    let b = Computer::new(&cloud, "B");
    a.sign_in();
    a.check();
    b.sign_in();
    let key = cloud
        .keys()
        .into_iter()
        .find(|key| path_id(key) == Some(b.id()))
        .unwrap();
    for fault in [Fault::Fail, Fault::Cut(20)] {
        cloud.file_fault(&key, false, fault);
        a.engine.wake();
        assert!(a.engine.tick(Tick::default()).is_err());
        assert!(!a.known(b.id()));
    }
    assert_eq!(a.check(), ["B"]);
    assert!(a.known(b.id()));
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
fn a_group_grows_and_shrinks_only_through_the_cloud() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    let mut b = Computer::new(&cloud, "B");
    let c = Computer::new(&cloud, "C");
    let mut d = Computer::new(&cloud, "D");
    // C is on the local network of B only and never signs in.
    paired(&b, &c);
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    thread::sleep(Duration::from_millis(2));
    d.sign_in();
    assert!(d.sync().is_empty());
    assert!(d.known(a.id()) && d.known(b.id()) && d.known(c.id()));
    assert_eq!(a.sync(), ["D"]);
    assert_eq!(b.sync(), ["D"]);

    a.removes(d.id());
    a.publish(None).unwrap();
    assert!(b.check().is_empty());
    assert!(!b.known(d.id()));
    // A change of its name is not a new sign-in.
    d.devices
        .peers
        .members
        .update_local("New name".into(), Vec::new(), 49731)
        .unwrap();
    d.publish(None).unwrap();
    assert!(a.sync().is_empty() && b.sync().is_empty());
    assert!(!a.known(d.id()) && !b.known(d.id()));
    d.check();
    assert!(d.devices.peers.take_cloud_departure());
    assert!(!d.devices.peers.members.own().live());

    d.sign_in();
    assert_eq!(a.sync(), ["New name"]);
    assert_eq!(b.sync(), ["New name"]);
    d.sync();
    assert!(d.known(a.id()) && d.known(b.id()));
}

#[test]
fn the_later_of_signing_in_and_removing_wins_whatever_is_read_first() {
    // Newcomers see the abandoned introduction of a removed device next to the list that removed it.
    for _ in 0..4 {
        let cloud = Fake::default();
        let mut a = Computer::new(&cloud, "A");
        let gone = Computer::new(&cloud, "Gone");
        a.sign_in();
        gone.sign_in();
        a.sync();
        a.removes(gone.id());
        a.publish(None).unwrap();
        let mut new = Computer::new(&cloud, "New");
        new.sign_in();
        new.sync();
        assert!(new.known(a.id()) && !new.known(gone.id()));
        assert_eq!(a.sync(), ["New"]);
        assert!(!a.known(gone.id()));
    }

    // Signing in again also undoes a removal that has not reached the device.
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    let mut b = Computer::new(&cloud, "B");
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    a.removes(b.id());
    a.publish(None).unwrap();
    b.sign_in();
    b.sync();
    assert!(b.devices.peers.members.own().live());
    assert_eq!(a.sync(), ["B"]);
    assert!(b.sync().is_empty());
    assert!(a.known(b.id()) && b.known(a.id()));
}

#[test]
fn a_sign_in_counts_even_when_the_removal_came_from_a_fast_clock() {
    let cloud = Fake::default();
    let a = Computer::new(&cloud, "A");
    let members = &a.devices.peers.members;
    members.remove(members.id()).unwrap();
    let removed = now_ms() - 60_000;
    let since = members.cloud_sign_in(removed).unwrap();
    assert!(since > removed && members.own().live());
}

#[test]
fn a_restarted_device_does_not_announce_the_others_again() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "A");
    a.sign_in();
    thread::sleep(Duration::from_millis(2));
    let b = Computer::new(&cloud, "B");
    b.sign_in();
    assert_eq!(a.sync(), ["B"]);
    let devices = Arc::new(Devices::new(a.devices.peers.clone(), Some("test")).unwrap());
    a.engine = Computer::engine(&cloud, a.shelf.clone(), &devices);
    a.engine.set_devices(devices.clone());
    a.devices = devices;
    assert!(a.check().is_empty());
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
    assert_eq!(
        pc.check().into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["Phone".to_owned()])
    );
    assert!(pc.known(introducer.id()));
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
    let name = a.devices.peers.members.get(b.id()).unwrap().name.v;
    assert_eq!(name, "Writer");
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
            "now": clock,
            "cases": [
                { "object": 0, "reader_members": unknown, "expected": "join" },
                { "object": 0, "reader_members": accepted, "expected": "merge" },
                { "object": 0, "reader_members": removed, "expected": "ignore" },
                { "object": 1, "reader_members": removed, "expected": "join" },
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
        let actual = crate::peer::members::fixture_case(records, intro.writer(), intro.since);
        assert_eq!(actual, case["expected"].as_str().unwrap());
    }
}

#[test]
fn self_removal_crosses_the_cloud_and_a_departed_device_does_not_join() {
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
    let mut unknown = Computer::new(&cloud, "Unrelated");
    unknown.check();
    assert!(unknown.known(b.id()) && !unknown.known(a.id()));
}

#[test]
fn paused_collections_still_check_for_your_devices() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Reader");
    let b = Computer::new(&cloud, "Writer");
    b.publish(None).unwrap();
    a.engine.pause_library();
    a.check();
    assert!(a.known(b.id()));
    assert!(a.shelf.cloud_identity().unwrap().1.is_none());
}

#[test]
fn republishes_own_introduction_after_backup_deleted_from_drive() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Studio");
    let mut b = Computer::new(&cloud, "Laptop");
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    let a_prefix = format!("{PREFIX}{}/", a.id());
    assert!(cloud.keys().iter().any(|k| k.starts_with(&a_prefix)));

    // Another device deletes the entire backup from Google Drive (sign out + "delete it from Drive").
    for key in cloud.keys() {
        cloud.delete(&key).unwrap();
    }
    assert!(cloud.keys().is_empty());

    // A stays signed in, notices Drive was wiped, and republishes its introduction so new devices find it.
    a.sync();
    assert!(
        cloud.keys().iter().any(|k| k.starts_with(&a_prefix)),
        "signed-in computer must republish its own introduction after Drive backup is deleted"
    );
    let mut c = Computer::new(&cloud, "Fresh");
    c.sign_in();
    c.sync();
    assert!(c.known(a.id()));
}

#[test]
fn paired_group_device_identity_and_pre_signin_removal_across_signin() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Studio");
    let mut b = Computer::new(&cloud, "Laptop");
    let mut c = Computer::new(&cloud, "Travel");

    let (id_a, id_b, id_c) = (a.id().to_owned(), b.id().to_owned(), c.id().to_owned());
    // Pair A, B, C over Wi-Fi only (before any Google sign-in).
    paired(&a, &b);
    paired(&a, &c);
    // Sync A->B so B also knows C before going offline.
    b.devices
        .peers
        .members
        .merge(a.id(), &a.devices.peers.members.list())
        .unwrap();
    assert!(a.known(&id_b) && a.known(&id_c));
    assert!(b.known(&id_a) && b.known(&id_c));

    // A removes C while paired-only; B is offline and still has C in its list.
    a.removes(&id_c);
    assert!(!a.known(&id_c));
    assert!(b.known(&id_c));

    // Hardest order: offline B signs in FIRST (carrying stale live C), then A signs in (carrying C's removal).
    b.sign_in();
    b.sync();
    a.sign_in();
    a.sync();
    b.sync();

    // Same identity before and after sign-in; each device appears once; C stays removed.
    assert_eq!(a.id(), id_a);
    assert_eq!(b.id(), id_b);
    assert_eq!(c.id(), id_c);
    assert!(a.known(&id_a) && a.known(&id_b) && !a.known(&id_c));
    assert!(b.known(&id_a) && b.known(&id_b) && !b.known(&id_c));
    assert_eq!(a.devices.peers.members.live_ids().len(), 2);
    assert_eq!(b.devices.peers.members.live_ids().len(), 2);

    // Now C signs in on its OWN -> C comes back with its exact same identity on all devices.
    thread::sleep(Duration::from_millis(5));
    c.sign_in();
    c.sync();
    a.sync();
    b.sync();
    c.sync();
    assert_eq!(c.id(), id_c);
    for device in [&a, &b, &c] {
        assert_eq!(device.devices.peers.members.live_ids().len(), 3);
        assert!(device.known(&id_a) && device.known(&id_b) && device.known(&id_c));
    }
}

#[test]
fn wrong_clock_before_signin_device_list_converges_after_clock_correction() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "FastClock");
    let mut b = Computer::new(&cloud, "NormalClock");

    // A's clock ran 48 hours ahead during Wi-Fi paired-only usage.
    let ahead = 48 * 60 * 60 * 1_000_i64;
    a.devices.peers.members.set_clock_offset(ahead).unwrap();
    a.devices
        .peers
        .members
        .update_local("FastClock Renamed".into(), Vec::new(), 49731)
        .unwrap();
    paired(&a, &b);

    // Clock is corrected back to real time before signing in (e.g. OS sync or hub time sample).
    a.devices.peers.members.set_clock_offset(0).unwrap();
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    a.sync();

    assert!(a.known(b.id()) && b.known(a.id()));
    assert_eq!(
        a.devices.peers.members.digest(),
        b.devices.peers.members.digest()
    );
}

#[test]
fn google_first_all_sign_out_wifi_and_sign_in_again_keeps_identities() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Desk");
    let mut b = Computer::new(&cloud, "Book");
    let (id_a, id_b) = (a.id().to_owned(), b.id().to_owned());

    // Google first: never paired by code.
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    a.sync();
    assert!(a.known(&id_b) && b.known(&id_a));

    // Everyone signs out (withdrawing introductions from Drive) and continues over Wi-Fi only.
    Publication::load(&a.shelf, "test")
        .unwrap()
        .remove(&cloud, &a.shelf, "test")
        .unwrap();
    Publication::load(&b.shelf, "test")
        .unwrap()
        .remove(&cloud, &b.shelf, "test")
        .unwrap();
    assert!(cloud.keys().is_empty());

    // Continue over Wi-Fi: rename on A and exchange device lists directly over LAN.
    a.devices
        .peers
        .members
        .update_local("Desk Renamed".into(), Vec::new(), 49731)
        .unwrap();
    b.devices
        .peers
        .members
        .merge(a.id(), &a.devices.peers.members.list())
        .unwrap();
    assert_eq!(
        b.devices.peers.members.get(&id_a).unwrap().name.v,
        "Desk Renamed"
    );

    // Sign in again -> same identities, each device once, Wi-Fi rename preserved.
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    a.sync();
    assert_eq!(a.id(), id_a);
    assert_eq!(b.id(), id_b);
    assert_eq!(a.devices.peers.members.live_ids().len(), 2);
    assert_eq!(b.devices.peers.members.live_ids().len(), 2);
    assert_eq!(
        b.devices.peers.members.get(&id_a).unwrap().name.v,
        "Desk Renamed"
    );
}

#[test]
fn long_absent_paired_only_device_rejoins_group_that_moved_to_google() {
    let cloud = Fake::default();
    let mut a = Computer::new(&cloud, "Studio");
    let mut b = Computer::new(&cloud, "Laptop");
    let c = Computer::new(&cloud, "LongAbsent");
    paired(&a, &b);
    paired(&a, &c);
    b.devices
        .peers
        .members
        .merge(a.id(), &a.devices.peers.members.list())
        .unwrap();
    c.devices
        .peers
        .members
        .merge(a.id(), &a.devices.peers.members.list())
        .unwrap();

    // C goes silent. Meanwhile A and B move to Google, and a brand-new cloud-only Computer D joins.
    a.sign_in();
    b.sign_in();
    a.sync();
    b.sync();
    let mut d = Computer::new(&cloud, "NewCloud");
    d.sign_in();
    d.sync();
    a.sync();
    b.sync();
    assert_eq!(a.devices.peers.members.live_ids().len(), 4);
    assert!(d.known(c.id()));

    // Long-absent paired-only C reconnects over Wi-Fi to A: learns about D, keeps same identity, no duplicates.
    c.devices
        .peers
        .members
        .merge(a.id(), &a.devices.peers.members.list())
        .unwrap();
    a.devices
        .peers
        .members
        .merge(c.id(), &c.devices.peers.members.list())
        .unwrap();
    assert_eq!(c.devices.peers.members.live_ids().len(), 4);
    assert!(c.known(a.id()) && c.known(b.id()) && c.known(d.id()));
    assert_eq!(
        a.devices.peers.members.digest(),
        c.devices.peers.members.digest()
    );
}
