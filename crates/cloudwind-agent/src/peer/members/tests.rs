use super::*;

#[test]
fn account_of_a_removed_device_does_not_change_the_summary() {
    let (_dir, members) = computer("Desk");
    members.set_account(Some("a".repeat(64))).unwrap();
    let before = members.accounts_digest();
    let gone = MemberAccount {
        v: Some("b".repeat(64)),
        t: Stamp("01a2922f879a-0002-0410946b9a231111".into()),
    };
    members
        .data
        .lock()
        .unwrap()
        .accounts
        .insert("0410946b9a231111".repeat(4), gone);
    assert_eq!(members.accounts_digest(), before);
    assert_eq!(members.accounts().len(), 1);
}

#[test]
fn shared_group_exchange_handles_account_stamps_and_older_messages() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/fixtures/device_group.json"
    ))
    .unwrap();
    let example = &fixture["group_exchange"];
    let exchange: crate::peer::sessions::MemberList =
        serde_json::from_value(example["exchange"].clone()).unwrap();
    let old: crate::peer::sessions::MemberList =
        serde_json::from_value(example["old_exchange"].clone()).unwrap();
    let account = account_id(example["permission"].as_str().unwrap());
    assert!(account == example["account"].as_str().unwrap());
    assert!(accounts_digest(&exchange.accounts) == example["accounts_digest"].as_str().unwrap());
    assert!(group_account(&exchange.accounts, |id| exchange
        .members
        .iter()
        .any(|record| record.id == id))
    .is_some_and(|selected| selected == account));
    assert!(exchange.hub.and_then(|hub| hub.open()).is_some());
    assert!(old.accounts.is_empty() && old.hub.is_none());
}
use rand::{seq::SliceRandom, SeedableRng};
use serde_json::{json, Value};
use tempfile::TempDir;

fn computer(name: &str) -> (TempDir, Members) {
    let dir = TempDir::new().unwrap();
    let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
    let key = LocalKey::from_identity(&identity).unwrap();
    let members = Members::open(
        dir.path(),
        key,
        name.into(),
        "windows".into(),
        vec![Ipv4Addr::new(192, 168, 1, 51)],
        47615,
    )
    .unwrap();
    (dir, members)
}

#[cfg(feature = "shelf")]
#[test]
fn disagreeing_accounts_refuse_pairing_and_set_aside_existing_devices_until_signout() {
    let (_a_dir, a) = computer("A");
    let (_b_dir, b) = computer("B");
    let account = |name| Some(account_id(name));
    a.set_account(account("first")).unwrap();
    // Observe A's clock before B acts, without passing A's account to B.
    b.join_computer(&a.own(), &a.list(), Ipv4Addr::LOCALHOST, 47615)
        .unwrap();
    b.set_account(account("second")).unwrap();
    assert!(a.pairing_conflicts(&b.accounts(), &b.list(), &b.key.id));
    assert!(b.pairing_conflicts(&a.accounts(), &a.list(), &a.key.id));

    a.join_computer(&b.own(), &b.list(), Ipv4Addr::LOCALHOST, 47615)
        .unwrap();
    a.merge_accounts(b.accounts()).unwrap();
    b.merge_accounts(a.accounts()).unwrap();
    assert!(a.group_account() == account("first"));
    assert!(b.group_account() == account("first"));
    assert!(a.set_aside(&b.key.id) && b.set_aside(&a.key.id));
    assert!(!a.set_aside(&a.key.id));
    assert!(!a.set_account(account("first")).unwrap());

    b.set_account(None).unwrap();
    assert!(a.merge_accounts(b.accounts()).unwrap());
    assert!(!a.set_aside(&b.key.id) && !b.set_aside(&a.key.id));
    assert!(!a.pairing_conflicts(&Accounts::new(), &b.list(), &b.key.id));
}

fn phone() -> (rcgen::KeyPair, String) {
    let keys = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let public = STANDARD.encode(crate::lan::pem_to_der(&keys.public_key_pem()).unwrap());
    (keys, public)
}

#[test]
fn keeps_an_existing_ed25519_lan_certificate() {
    let dir = TempDir::new().unwrap();
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    let cert = rcgen::CertificateParams::new(vec!["cloudwind.local".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    fs::write(dir.path().join("lan-cert.pem"), cert.pem()).unwrap();
    fs::write(dir.path().join("lan-key.pem"), key.serialize_pem()).unwrap();
    let identity = crate::lan::load_or_create_identity(dir.path()).unwrap();
    assert_eq!(identity.cert_pem, cert.pem());
    let key = LocalKey::from_identity(&identity).unwrap();
    let signature = key.sign(b"test existing LAN key").unwrap();
    assert_eq!(key.id, identity.fingerprint);
    assert!(verify(
        Kind::Computer,
        &key.key,
        b"test existing LAN key",
        &signature
    ));
}

fn connect(a: &Members, b: &Members) {
    let ip = Ipv4Addr::new(192, 168, 1, 51);
    let (la, lb) = (a.list(), b.list());
    a.join_computer(&b.own(), &lb, ip, 47615).unwrap();
    b.join_computer(&a.own(), &la, ip, 47615).unwrap();
    a.merge(&b.key.id, &b.list()).unwrap();
    b.merge(&a.key.id, &a.list()).unwrap();
}

#[test]
fn group_merges_in_seeded_random_order_and_removed_issuers_keep_their_devices() {
    let (_a, a) = computer("A");
    let (_b, b) = computer("B");
    let (_c, c) = computer("C");
    connect(&a, &b);
    connect(&b, &c);
    a.merge(&b.key.id, &b.list()).unwrap();
    let (_, p1) = phone();
    let (_, p2) = phone();
    let p1 = a
        .join_phone(p1, "ios".into(), "iPhone".into(), None, &[], None)
        .unwrap();
    let p2 = b
        .join_phone(p2, "android".into(), "Android".into(), None, &[], None)
        .unwrap();
    a.merge(&b.key.id, &b.list()).unwrap();
    b.merge(&a.key.id, &a.list()).unwrap();
    c.merge(&b.key.id, &b.list()).unwrap();

    let mut shuffled = a.list();
    let snapshot: BTreeMap<_, _> = shuffled
        .iter()
        .map(|record| (record.id.clone(), record.clone()))
        .collect();
    let mut rng = rand::rngs::StdRng::seed_from_u64(93481);
    for _ in 0..32 {
        shuffled.shuffle(&mut rng);
        let mut data = Data::default();
        data.records.insert(a.key.id.clone(), a.own());
        // Ordered batches can contain a grant before the grant author.
        merge_records(&mut data, &shuffled, now_ms());
        assert_eq!(digest(&data.records), digest(&snapshot));
    }

    a.remove(&b.key.id).unwrap();
    c.merge(&a.key.id, &a.list()).unwrap();
    assert!(!c.get(&b.key.id).unwrap().live());
    assert!(c.get(&p1.id).unwrap().live());
    let kept = c.get(&p2.id).unwrap();
    assert!(kept.live());
    assert_eq!(kept.added.by, a.key.id);
    b.merge(&a.key.id, &a.list()).unwrap();
    assert!(!b.own().live());
    b.clear_departed().unwrap();
    assert_eq!(b.list().len(), 1);
    connect(&a, &b);
    assert!(b.own().live());
    assert!(a.get(&b.key.id).unwrap().live());
    assert!(b.get(&p2.id).unwrap().live());
}

#[test]
fn transferring_or_importing_an_admission_cannot_undo_a_removal() {
    let (_a, a) = computer("A");
    let (_b, b) = computer("B");
    let (_c, c) = computer("C");
    let (_d, d) = computer("D");
    for other in [&a, &c, &d] {
        connect(other, &b);
    }
    let (_, public) = phone();
    let admitted = b
        .join_phone(public, "ios".into(), "Phone".into(), None, &[], None)
        .unwrap();
    for other in [&a, &c, &d] {
        other.merge(&b.key.id, &b.list()).unwrap();
    }
    let before = a.data.lock().unwrap().clone();
    a.remove(&admitted.id).unwrap();

    let (_e, e) = computer("E");
    connect(&e, &b);
    let imported = e.get(&admitted.id).unwrap();
    a.merge(&b.key.id, &e.list()).unwrap();
    assert!(!a.get(&admitted.id).unwrap().live());
    assert_eq!(imported.added.t, admitted.added.t);

    c.remove(&b.key.id).unwrap();
    d.remove(&b.key.id).unwrap();
    let from_c = c.get(&admitted.id).unwrap();
    let from_d = d.get(&admitted.id).unwrap();
    assert_eq!(from_c.added.t, admitted.added.t);
    assert_eq!(from_d.added.t, admitted.added.t);
    a.merge(&c.key.id, &c.list()).unwrap();
    assert!(!a.get(&admitted.id).unwrap().live());

    let mut cd = before.clone();
    let mut dc = before;
    for (data, first, second) in [(&mut cd, &from_c, &from_d), (&mut dc, &from_d, &from_c)] {
        merge_records(data, std::slice::from_ref(first), now_ms());
        merge_records(data, std::slice::from_ref(second), now_ms());
    }
    assert!(cd.records[&admitted.id] == dc.records[&admitted.id]);
    assert_eq!(cd.records[&admitted.id].admissions().count(), 3);
}

#[test]
fn legacy_upgrade_and_profile_attestation_do_not_readmit_a_phone() {
    let (_a, a) = computer("A");
    let (_, public) = phone();
    let admitted = a
        .join_phone(
            public.clone(),
            "ios".into(),
            "Phone".into(),
            None,
            &[],
            None,
        )
        .unwrap();
    a.update_phone(&admitted.id, Some("Renamed".into()), None)
        .unwrap();
    assert_eq!(a.get(&admitted.id).unwrap().added.t, admitted.added.t);
    a.remove(&admitted.id).unwrap();
    assert!(a
        .join_phone(
            public.clone(),
            "ios".into(),
            "Phone".into(),
            None,
            &[],
            Some("legacy")
        )
        .is_err());
    assert!(!a.get(&admitted.id).unwrap().live());
    assert!(a
        .join_phone(public, "ios".into(), "Phone".into(), None, &[], None)
        .unwrap()
        .live());
}

#[test]
fn removing_and_rejoining_beat_skewed_membership_stamps() {
    let (_a, a) = computer("A");
    let (_b, b) = computer("B");
    connect(&a, &b);
    let future = now_ms() + 2 * MAX_FUTURE_MS;
    {
        let mut data = b.data.lock().unwrap();
        data.clock_ms = future;
        data.clock_counter = u16::MAX - 2;
    }
    let (_, public) = phone();
    let phone = b
        .join_phone(
            public.clone(),
            "ios".into(),
            "Phone".into(),
            None,
            &[],
            None,
        )
        .unwrap();
    assert_eq!(phone.newest().clock(), future);
    a.merge(&b.key.id, &b.list()).unwrap();

    assert!(a.remove(&phone.id).unwrap());
    let removed = a.get(&phone.id).unwrap();
    let tombstone = removed.removed.as_ref().unwrap();
    assert!(!removed.live());
    assert_eq!(tombstone.t.clock(), future + 1);
    let joined = a
        .join_phone(public, "ios".into(), "Phone".into(), None, &[], None)
        .unwrap();
    assert!(joined.added.t > tombstone.t);
    b.merge(&a.key.id, &a.list()).unwrap();
    assert!(b.get(&phone.id).unwrap().live());

    b.join_computer(&a.own(), &[], Ipv4Addr::LOCALHOST, 47615)
        .unwrap();
    a.merge(&b.key.id, &b.list()).unwrap();
    let before_leave = a.own();
    assert!(a.remove(&a.key.id).unwrap());
    let left = a.own();
    assert!(!left.live());
    assert!(left.removed.unwrap().t > *before_leave.newest());
    a.clear_departed().unwrap();
    connect(&a, &b);
    assert!(a.own().live());
    assert!(b.get(&a.key.id).unwrap().live());
    assert!(a.data.lock().unwrap().clock_ms <= now_ms() + MAX_FUTURE_MS);
}

#[test]
fn fixture_records_digests_and_session_signatures() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/device_group.json");
    if std::env::var_os("SLIPSTREAM_WRITE_DEVICE_GROUP_FIXTURES").is_some() {
        let (_dir, issuer) = computer("Fixture computer");
        let (phone_key, phone_pub) = phone();
        let phone = issuer
            .join_phone(
                phone_pub,
                "ios".into(),
                "Fixture phone".into(),
                None,
                &[],
                None,
            )
            .unwrap();
        let mut altered = phone.clone();
        altered.kind = Kind::Computer;
        altered.os = "macos".into();
        let mut wrong_id = phone.clone();
        wrong_id.id = "0".repeat(64);
        let mut wrong_sig = phone.clone();
        wrong_sig.added.sig = "AAAA".into();
        let mut self_signed = phone.clone();
        self_signed.added.by = phone.id.clone();
        self_signed.added.t = Stamp(format!("000000000001-0000-{}", &phone.id[..16]));
        let secret = phone_key.serialize_der();
        let pkcs8 = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(secret.as_slice()));
        let signer = rustls::crypto::ring::sign::any_supported_type(&pkcs8)
            .unwrap()
            .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
            .unwrap();
        self_signed.added.sig = STANDARD.encode(
            signer
                .sign(addition_input(&phone.id, Kind::Phone, &self_signed.added.t).as_bytes())
                .unwrap(),
        );
        let (_unknown_dir, unknown) = computer("Unknown computer");
        let mut phone_grant = unknown.own();
        phone_grant.added.by = phone.id.clone();
        phone_grant.added.t = self_signed.added.t.clone();
        phone_grant.added.sig = STANDARD.encode(
            signer
                .sign(
                    addition_input(&phone_grant.id, Kind::Computer, &phone_grant.added.t)
                        .as_bytes(),
                )
                .unwrap(),
        );
        let nonce = STANDARD.encode([5; 32]);
        let input = session_input(&issuer.key.id, &phone.id, &nonce);
        let signature = STANDARD.encode(signer.sign(input.as_bytes()).unwrap());
        let records = issuer.list();
        let data = json!({
            "v": 1,
            "trusted": [issuer.own(), phone],
            "cases": [
                {"name": "phone admitted by an accepted computer", "record": phone, "accepted": true},
                {"name": "altered kind", "record": altered, "accepted": false},
                {"name": "fingerprint mismatch", "record": wrong_id, "accepted": false},
                {"name": "altered signature", "record": wrong_sig, "accepted": false},
                {"name": "self-signed phone", "record": self_signed, "accepted": false},
                {"name": "phone-signed computer admission", "record": phone_grant, "accepted": false}
            ],
            "digest": {"members": records, "sha256": issuer.digest()},
            "session": {"server_id": issuer.key.id, "client_id": phone.id, "nonce": nonce,
                "input": input, "sig": signature, "key": phone.key}
        });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string_pretty(&data).unwrap() + "\n").unwrap();
    }
    let data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let trusted: Vec<Member> = serde_json::from_value(data["trusted"].clone()).unwrap();
    let trusted: BTreeMap<_, _> = trusted
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    for case in data["cases"].as_array().unwrap() {
        let record: Member = serde_json::from_value(case["record"].clone()).unwrap();
        assert_eq!(
            authorize_add(&trusted, &record),
            case["accepted"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
    }
    let members: Vec<Member> = serde_json::from_value(data["digest"]["members"].clone()).unwrap();
    let members: BTreeMap<_, _> = members
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    assert_eq!(digest(&members), data["digest"]["sha256"].as_str().unwrap());
    let session = &data["session"];
    let field = |key: &str| session[key].as_str().unwrap();
    let input = session_input(field("server_id"), field("client_id"), field("nonce"));
    assert_eq!(input, field("input"));
    assert!(verify(
        Kind::Phone,
        field("key"),
        input.as_bytes(),
        field("sig")
    ));
    assert!(!verify(
        Kind::Phone,
        field("key"),
        b"changed session",
        field("sig")
    ));
}
