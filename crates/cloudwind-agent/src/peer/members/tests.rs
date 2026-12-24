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
    let future = now_ms() + MAX_FUTURE_MS / 2;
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
    assert!(tombstone.t > removed.added.t);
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
    assert!(left.removed.as_ref().unwrap().t > *before_leave.membership_floor());
    a.clear_departed().unwrap();
    connect(&a, &b);
    assert!(a.own().live());
    assert!(b.get(&a.key.id).unwrap().live());
    assert!(a.data.lock().unwrap().clock_ms <= now_ms() + MAX_FUTURE_MS);
}

fn set_time(members: &Members, offset: i64) {
    let mut data = members.data.lock().unwrap();
    data.clock_offset = offset;
}

const YEAR: i64 = 365 * 24 * 60 * 60 * 1000;

#[cfg(feature = "shelf")]
#[test]
fn a_computer_whose_clock_was_ahead_signs_its_changes_again_with_the_right_time() {
    let (_a, a) = computer("A");
    let (_b, b) = computer("B");
    connect(&a, &b);
    let add = |to: &Members| {
        to.join_phone(phone().1, "ios".into(), "Phone".into(), None, &[], None)
            .unwrap()
            .id
    };
    let gone = add(&a);
    b.merge(&a.key.id, &a.list()).unwrap();

    set_time(&a, 4 * YEAR);
    let added = add(&a);
    assert!(a.remove(&gone).unwrap());
    a.set_account(Some("a".repeat(64))).unwrap();
    a.update_local("Renamed".into(), Vec::new(), 1).unwrap();
    // Nothing of that counts on the other computer.
    let before = b.digest();
    b.merge(&a.key.id, &a.list()).unwrap();
    assert!(!b.merge_accounts(a.accounts()).unwrap());
    assert_eq!(b.digest(), before);
    assert!(b.get(&added).is_none() && b.get(&gone).unwrap().live());

    a.set_clock_offset(0).unwrap();
    assert!(!a.get(&gone).unwrap().live() && a.get(&added).unwrap().live());
    b.merge(&a.key.id, &a.list()).unwrap();
    assert!(b.merge_accounts(a.accounts()).unwrap());
    assert!(!b.get(&gone).unwrap().live() && b.get(&added).unwrap().live());
    assert_eq!(b.get(&a.key.id).unwrap().name.v, "Renamed");
    assert_eq!(a.digest(), b.digest());
    assert_eq!(a.accounts_digest(), b.accounts_digest());
}

#[cfg(feature = "shelf")]
#[test]
fn a_computer_whose_clock_falls_back_keeps_its_devices() {
    let (dir, a) = computer("A");
    let (_b, b) = computer("B");
    connect(&a, &b);
    let before = a.digest();
    set_time(&a, -20 * YEAR);
    a.update_local("A".into(), Vec::new(), 1).unwrap();
    let digest = a.digest();
    let key = a.key.clone();
    drop(a);
    let a = Members::open(dir.path(), key, "A".into(), "windows".into(), vec![], 1).unwrap();
    assert_eq!(a.digest(), digest);
    assert_ne!(a.digest(), before);
    // Signing out of Google forgets the hub's time, not the devices.
    a.clear_clock_offset().unwrap();
    set_time(&a, -20 * YEAR);
    assert!(a.get(&b.key.id).unwrap().live());
    a.set_clock_offset(0).unwrap();
    assert_eq!(a.digest(), digest);
    b.merge(&a.key.id, &a.list()).unwrap();
    assert_eq!(b.digest(), digest);
}

#[test]
fn a_profile_that_is_newer_than_a_removal_does_not_split_the_group() {
    let (_a, a) = computer("A");
    let (_b, b) = computer("B");
    let (_c, c) = computer("C");
    connect(&a, &b);
    connect(&a, &c);
    b.merge(&a.key.id, &a.list()).unwrap();
    c.data.lock().unwrap().clock_ms = now_ms() + MAX_FUTURE_MS / 2;
    c.update_local("Renamed".into(), Vec::new(), 1).unwrap();
    b.merge(&c.key.id, &c.list()).unwrap();
    a.remove(&c.key.id).unwrap();
    b.merge(&a.key.id, &a.list()).unwrap();
    a.merge(&b.key.id, &b.list()).unwrap();
    let gone = b.get(&c.key.id).unwrap();
    assert!(!gone.live() && gone.removed.as_ref().unwrap().t < gone.name.t);
    assert_eq!(a.digest(), b.digest());
}

#[cfg(feature = "shelf")]
fn with_keys(dir: &TempDir, members: &Members) {
    let shelf = cloudwind_shelf_core::sqlite::SqliteStore::open_in_memory(dir.path())
        .unwrap()
        .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default()));
    members.enable_hub(Arc::new(shelf));
}

#[cfg(feature = "shelf")]
#[test]
fn a_key_with_an_implausible_number_is_refused_and_a_stored_one_is_replaced() {
    let (a_dir, a) = computer("A");
    let (_b, b) = computer("B");
    connect(&a, &b);
    with_keys(&a_dir, &a);
    a.ensure_hub(false).unwrap();
    let first = a.hub_name().unwrap();
    for generation in [u32::MAX, (a.latest_ms() / 1000) as u32 + 60] {
        let offered = GroupKey::fresh(generation);
        assert!(!a.accept_hub(&b.key.id, Some(offered)).unwrap());
    }
    assert_eq!(a.hub_name(), Some(first));

    // A key at the limit is taken, and there is room for the next one a moment later.
    let limit = (a.latest_ms() / 1000) as u32;
    assert!(a
        .accept_hub(&b.key.id, Some(GroupKey::fresh(limit)))
        .unwrap());
    std::thread::sleep(std::time::Duration::from_millis(1_050));
    a.remove(&b.key.id).unwrap();
    a.ensure_hub(true).unwrap();
    assert_eq!(
        GroupKey::generation(&a.hub_name().unwrap()),
        Some(limit + 1)
    );

    connect(&a, &b);
    a.data.lock().unwrap().hub.as_mut().unwrap().name = GroupKey::fresh(u32::MAX).name;
    a.update_local("A".into(), Vec::new(), 1).unwrap();
    let key = a.key.clone();
    drop(a);
    let a = Members::open(a_dir.path(), key, "A".into(), "windows".into(), vec![], 1).unwrap();
    with_keys(&a_dir, &a);
    assert!(a.hub_name().is_none());
    a.ensure_hub(false).unwrap();
    assert!(a.hub_name().unwrap().starts_with("00000001-"));
}

#[cfg(feature = "shelf")]
#[test]
fn after_a_removal_the_old_key_is_kept_back_until_a_newer_one_arrives() {
    let (a_dir, a) = computer("A");
    let (b_dir, b) = computer("B");
    let (_c, c) = computer("C");
    connect(&a, &b);
    connect(&a, &c);
    b.merge(&a.key.id, &a.list()).unwrap();
    with_keys(&a_dir, &a);
    with_keys(&b_dir, &b);
    a.ensure_hub(false).unwrap();
    assert!(b.accept_hub(&a.key.id, a.hub_for(&b.key.id)).unwrap());

    a.remove(&c.key.id).unwrap();
    assert!(a.awaits_key() && a.key_overdue());
    a.ensure_hub(false).unwrap();
    assert!(!a.awaits_key());

    b.merge(&a.key.id, &a.list()).unwrap();
    assert!(b.awaits_key() && !b.key_overdue());
    assert!(b.hub_for(&a.key.id).is_none() && b.own_hub().is_some());
    b.ensure_hub(false).unwrap();
    assert!(b.awaits_key());
    // Also after a restart.
    let key = b.key.clone();
    drop(b);
    let b = Members::open(b_dir.path(), key, "B".into(), "windows".into(), vec![], 1).unwrap();
    with_keys(&b_dir, &b);
    assert!(b.awaits_key());
    assert!(b.accept_hub(&a.key.id, a.hub_for(&b.key.id)).unwrap());
    assert!(!b.awaits_key() && b.hub_name() == a.hub_name());

    // A device that leaves by itself keeps the key in use.
    let (_, public) = phone();
    let left = a
        .join_phone(public, "ios".into(), "Phone".into(), None, &[], None)
        .unwrap();
    b.merge(&a.key.id, &a.list()).unwrap();
    // If the new key never comes, this computer makes it.
    a.remove(&left.id).unwrap();
    b.merge(&a.key.id, &a.list()).unwrap();
    let old = b.hub_name().unwrap();
    b.data.lock().unwrap().retired.as_mut().unwrap().since -= KEY_WAIT_MS;
    b.ensure_hub(false).unwrap();
    assert!(!b.awaits_key() && b.hub_name().unwrap() > old);
}

/// Vectors for docs/fixtures/time_limit.json, which the phones read as well.
fn write_time_limit_fixtures(path: &Path) {
    const NOW: u64 = 1_800_000_000_000;
    const HOUR: u64 = 60 * 60 * 1000;
    let latest = NOW + MAX_FUTURE_MS;
    let (_dir, issuer) = computer("Fixture computer");
    let key = issuer.key.clone();
    let stamp = |ms: u64, counter: u16| Stamp(format!("{ms:012x}-{counter:04x}-{}", &key.id[..16]));
    let mut own = issuer.own();
    own.added = sign_admission(&key, &own, stamp(NOW - 2 * HOUR, 0)).unwrap();
    let describe = |member: &mut Member, ms: u64| {
        let t = stamp(ms, 0);
        member.name.t = t.clone();
        let sig = key.sign(&profile_input(member, &t)).unwrap();
        let by = key.id.clone();
        member.profile = Some(Attestation { by, t, sig });
    };
    describe(&mut own, NOW - 2 * HOUR);
    let device = |added: Stamp, named: u64, removed: Option<Stamp>| {
        let public = phone().1;
        let mut member = Member {
            id: key_id(Kind::Phone, &public).unwrap(),
            kind: Kind::Phone,
            os: "ios".into(),
            key: public,
            name: Name {
                v: "Fixture phone".into(),
                t: added.clone(),
            },
            addrs: Vec::new(),
            port: 0,
            push: None,
            added: Attestation {
                by: String::new(),
                t: Stamp(String::new()),
                sig: String::new(),
            },
            removed: None,
            profile: None,
            grants: Vec::new(),
        };
        member.added = sign_admission(&key, &member, added).unwrap();
        describe(&mut member, named);
        member.removed = removed.map(|t| sign_removal(&key, &member.id, t).unwrap());
        member
    };
    let (past, late) = (stamp(NOW - HOUR, 0), stamp(latest + 1, 0));
    let case = |name: &str, record: Member, admitted: bool, live: bool, device_name: &str| {
        json!({"name": name, "record": record, "admitted": admitted, "live": live,
            "device_name": device_name})
    };
    let account = |ms: u64, counts: bool| json!({"id": key.id, "account": {"v": "a".repeat(64), "t": stamp(ms, 0)}, "counts": counts});
    let limit = (latest / 1000) as u32;
    let named = "Fixture phone";
    let keys: Vec<_> = [
        (0, false),
        (1, true),
        (1001, true),
        (limit, true),
        (limit + 1, false),
        (u32::MAX, false),
    ]
    .into_iter()
    .map(|(generation, counts)| {
        json!({"name": format!("{generation:08x}-{}", "0123456789abcdef".repeat(2)),
            "counts": counts})
    })
    .collect();
    let skewed = device(stamp(NOW + HOUR, 5), NOW + 2 * HOUR, None);
    let mut removed = skewed.clone();
    removed.removed = Some(sign_removal(&key, &removed.id, stamp(NOW + HOUR, 6)).unwrap());
    let members: BTreeMap<_, _> = [own.clone(), removed]
        .into_iter()
        .map(|member| (member.id.clone(), member))
        .collect();
    let data = json!({
        "v": 1,
        "now": NOW,
        "latest": latest,
        "trusted": [own],
        "members": [
            case("everything at the latest time that counts",
                device(stamp(latest, 0), latest, None), true, true, named),
            case("a removal at the latest time that counts",
                device(past.clone(), NOW, Some(stamp(latest, 0))), true, false, named),
            case("an admission after it", device(late.clone(), NOW, None), false, false, ""),
            case("a removal after it",
                device(past.clone(), NOW, Some(late.clone())), true, true, named),
            case("a removal at the end of the range",
                device(past.clone(), NOW, Some(stamp((1 << 48) - 1, u16::MAX))), true, true, named),
            case("a profile after it", device(past, latest + 1, None), true, true, "Phone"),
        ],
        "accounts": [account(latest, true), account(latest + 1, false)],
        "keys": keys,
        "removal": {"record": skewed, "after": format!("{:012x}-0006", NOW + HOUR)},
        "digest": {"sha256": digest(&members), "members": members.values().collect::<Vec<_>>()},
    });
    fs::write(path, serde_json::to_string_pretty(&data).unwrap() + "\n").unwrap();
}

#[test]
fn everything_stamped_too_far_ahead_is_absent() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/fixtures/time_limit.json");
    if std::env::var_os("SLIPSTREAM_WRITE_TIME_LIMIT_FIXTURES").is_some() {
        write_time_limit_fixtures(&path);
    }
    let fixture: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let now = fixture["now"].as_u64().unwrap();
    let latest = fixture["latest"].as_u64().unwrap();
    let list = |value: &Value| -> Vec<Member> { serde_json::from_value(value.clone()).unwrap() };
    let (_dir, local) = computer("Local");
    let known = || {
        let mut data = Data::default();
        for member in list(&fixture["trusted"]) {
            data.records.insert(member.id.clone(), member);
        }
        data
    };
    assert_eq!(known().latest(now), latest);
    for case in fixture["members"].as_array().unwrap() {
        let record: Member = serde_json::from_value(case["record"].clone()).unwrap();
        let mut received = known();
        merge_records(&mut received, std::slice::from_ref(&record), now);
        let mut stored = known();
        stored.records.insert(record.id.clone(), record.clone());
        stored.settle(&local.key, now).unwrap();
        for data in [received, stored] {
            let kept = data.records.get(&record.id);
            assert_eq!(kept.is_some(), case["admitted"], "{}", case["name"]);
            if let Some(kept) = kept {
                assert_eq!(kept.live(), case["live"], "{}", case["name"]);
                assert_eq!(kept.name.v, case["device_name"], "{}", case["name"]);
            }
        }
    }
    for case in fixture["accounts"].as_array().unwrap() {
        let account: MemberAccount = serde_json::from_value(case["account"].clone()).unwrap();
        let mut data = known();
        data.accounts
            .insert(case["id"].as_str().unwrap().into(), account);
        data.settle(&local.key, now).unwrap();
        assert_eq!(data.accounts.len() == 1, case["counts"]);
    }
    for case in fixture["keys"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        assert_eq!(GroupKey::counts(name, latest), case["counts"], "{name}");
    }
    let record: Member = serde_json::from_value(fixture["removal"]["record"].clone()).unwrap();
    let removal = known().stamp_after(&local.key.id, now, Some(record.membership_floor()));
    assert_eq!(
        removal.0[..17],
        *fixture["removal"]["after"].as_str().unwrap()
    );
    let members = list(&fixture["digest"]["members"])
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    assert_eq!(digest(&members), fixture["digest"]["sha256"]);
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
