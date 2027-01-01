use std::{
    io::Cursor,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
};

use cloudwind_shelf_core::{CategoryId, Item, ItemStore, Lane, NewItem, Origin, TestSealer};

use super::{
    fake::{Fake, Fault},
    *,
};

pub(crate) use hub::tests::FakeHub;

type Computer = Engine<Fake, Box<dyn Fn() -> i64>>;

fn shelf(dir: &Path, device: u64) -> Arc<SqliteStore> {
    let store = SqliteStore::open_in_state_dir(dir)
        .unwrap()
        .with_sealer(Arc::new(TestSealer::default()));
    store
        .library_set_device(&format!("{device:016x}{}", "0".repeat(48)))
        .unwrap();
    Arc::new(store)
}

fn computer(shelf: Arc<SqliteStore>, cloud: &Fake, device: u64) -> Computer {
    let clock = cloud.clone();
    Engine::new(
        shelf,
        cloud.clone(),
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        format!("pc-{device}"),
        Limits {
            reserve_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap()
}

pub(super) fn cat(shelf: &SqliteStore, name: &str) -> CategoryId {
    shelf
        .sync_create_category(&format!("test-{:032x}", random::<u128>()), name, None)
        .unwrap()
        .category
        .id
}

pub(super) fn note(shelf: &SqliteStore, cat: &CategoryId, text: &str) -> Item {
    shelf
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
        .unwrap()
        .0
}

fn pdf(shelf: &SqliteStore, cat: &CategoryId, data: &[u8]) -> Item {
    owned_file(shelf, cat, data, "shelf.pdf", "application/pdf")
}

/// Unlike other files, a video has a picture.
fn video(shelf: &SqliteStore, cat: &CategoryId, data: &[u8]) -> Item {
    owned_file(shelf, cat, data, "shelf.mp4", "video/mp4")
}

fn owned_file(
    shelf: &SqliteStore,
    cat: &CategoryId,
    mut data: &[u8],
    name: &str,
    mime: &str,
) -> Item {
    let bytes = data.len() as u64;
    let (path, hash) = shelf.write_owned_file_from(name, &mut data, bytes).unwrap();
    shelf
        .insert_with_status(
            NewItem::from_file(
                Lane::Clipboard,
                path,
                bytes,
                mime,
                Some(hash),
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            )
            .in_category(Some(cat.clone())),
            false,
        )
        .unwrap()
        .0
}

fn lan(from: &SqliteStore, to: &SqliteStore, name: &str) {
    let mut cursor = to.library_cursor(name).unwrap();
    loop {
        let page = from.library_changes(cursor.as_deref(), 17).unwrap();
        to.apply_library_page(name, &page).unwrap();
        if !page.more {
            return;
        }
        cursor = Some(page.cursor);
    }
}

fn flush(computer: &mut Computer) -> Status {
    computer
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    computer.file_handle().wait_idle();
    computer.status()
}

fn remote_texts(shelf: &SqliteStore) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut after = String::new();
    while let Some(row) = shelf.cloud_next_record(1, &after).unwrap() {
        if let Some(cloudwind_shelf_core::sqlite::CloudRecord::Item(record)) = row.record {
            if let Some(text) = record.content.and_then(|content| content.v.text) {
                result.insert(text);
            }
        }
        after = row.uid;
    }
    result
}

/// The item rows in Drive by uid. Several writers' rows of one item keep the last one read.
fn drive_items(cloud: &Fake) -> BTreeMap<String, cloudwind_shelf_core::sqlite::LibraryItem> {
    let mut result = BTreeMap::new();
    for key in cloud.keys() {
        if let Some(state) = StateKey::parse(&key) {
            read_state(&state, cloud.get(&key, 0).unwrap(), |record| {
                if let CloudRecord::Item(item) = record {
                    result.insert(item.uid.clone(), *item);
                }
                Ok(())
            })
            .unwrap();
        }
    }
    result
}

fn one_file_per_shard(cloud: &Fake) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for key in cloud.keys() {
        if let Some(state) = StateKey::parse(&key) {
            if !seen.insert((state.writer.to_owned(), state.bucket)) {
                return Err(key);
            }
        }
    }
    Ok(())
}

fn cloud_text(cloud: &Fake) -> String {
    let mut result = String::new();
    for key in cloud.keys() {
        if let Some(key_info) = StateKey::parse(&key) {
            read_state(&key_info, cloud.get(&key, 0).unwrap(), |record| {
                result.push_str(&serde_json::to_string(&record)?);
                Ok(())
            })
            .unwrap();
        } else {
            cloud.get(&key, 0).unwrap().read_to_string(&mut result).ok();
        }
    }
    result
}

fn connect_hub(
    url: &url::Url,
    cloud: &Fake,
    scope: &str,
    device: &str,
    shelf: Arc<SqliteStore>,
) -> hub::Hub {
    let clock = shelf.clone();
    let connection = hub::Hub::start(
        url.clone(),
        shelf.clone(),
        true,
        || {},
        move |offset| {
            clock.set_library_clock_offset(offset).unwrap();
        },
    )
    .unwrap();
    let room = hub::KeySync::new(scope)
        .refresh(cloud, &shelf, device, true, |_| {})
        .unwrap();
    connection.socket().set_room(room);
    connection
}

pub(crate) struct TestHub(hub::Hub);

impl TestHub {
    pub(crate) fn online(&self, device: &str) -> bool {
        self.0.socket().online(device)
    }
}

pub(crate) fn attach_test_hub<S: ObjectStore, C: Fn() -> i64>(
    engine: &mut Engine<S, C>,
    server: &FakeHub,
    cloud: &Fake,
    device: &str,
    shelf: Arc<SqliteStore>,
) -> TestHub {
    let hub = connect_hub(&server.url, cloud, "simulator-account", device, shelf);
    engine.attach_hub(hub.socket().clone());
    TestHub(hub)
}

pub(crate) fn simulator_file_parts<S, C>(engine: &Engine<S, C>) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(engine.cache.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "part"))
        .collect()
}

#[test]
fn hub_edit_is_visible_before_drive_and_uploaded_once() {
    let server = hub::tests::FakeHub::start();
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let cat = cat(&a, "Shared notes");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);

    let ha = connect_hub(&server.url, &cloud, "account", "a-device", a.clone());
    let hb = connect_hub(&server.url, &cloud, "account", "b-device", b.clone());
    ca.attach_hub(ha.socket().clone());
    cb.attach_hub(hb.socket().clone());
    hub::tests::wait_for(|| ha.socket().online("b-device") && hb.socket().online("a-device"));
    let before = (cloud.operations(), cloud.uploads());
    note(&a, &cat, "Only inside sealed records");
    hub::tests::wait_for(|| remote_texts(&b).contains("Only inside sealed records"));
    cb.tick(Tick::default()).unwrap();
    assert_eq!((cloud.operations(), cloud.uploads()), before);
    assert!(server
        .frames()
        .iter()
        .all(|frame| !frame.contains("Only inside sealed records")
            && !frame.contains("a-device")
            && !frame.contains("b-device")));
    cloud.advance(61);
    flush(&mut ca);
    cloud.advance(301);
    cb.tick(Tick::default()).unwrap();
    assert_eq!(cloud.uploads(), before.1 + 1);
}

/// Two libraries in a new room of the hub in SLIPSTREAM_HUB_URL. Nothing of it stays there.
#[test]
#[ignore = "uses the hub on the internet"]
fn a_live_hub_carries_edits() {
    let url = hub::resolve_url(Some(&std::env::var("SLIPSTREAM_HUB_URL").unwrap())).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let cat = cat(&a, "Shared notes");
    flush(&mut computer(a.clone(), &cloud, 1));
    flush(&mut computer(b.clone(), &cloud, 2));
    let started = std::time::Instant::now();
    let ha = connect_hub(&url, &cloud, "account", "a-device", a.clone());
    let hb = connect_hub(&url, &cloud, "account", "b-device", b.clone());
    hub::tests::wait_for(|| ha.socket().online("b-device") && hb.socket().online("a-device"));
    println!("connected after {:?}", started.elapsed());
    for n in 0..5 {
        let text = format!("Live edit {n}");
        let started = std::time::Instant::now();
        note(&a, &cat, &text);
        hub::tests::wait_for(|| remote_texts(&b).contains(&text));
        println!("edit arrived after {:?}", started.elapsed());
    }
    let started = std::time::Instant::now();
    drop(ha);
    hub::tests::wait_for(|| !hb.socket().online("a-device"));
    println!("offline after {:?}", started.elapsed());
}

#[test]
fn hub_rooms_are_isolated_and_disconnects_can_recover_through_drive() {
    let server = hub::tests::FakeHub::start();
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let other_cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let other = shelf(&dir.path().join("unrelated"), 3);
    let category = cat(&a, "Shared notes");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    let ha = connect_hub(&server.url, &cloud, "account", "a", a.clone());
    let hb = connect_hub(&server.url, &cloud, "account", "b", b.clone());
    let unrelated = connect_hub(
        &server.url,
        &other_cloud,
        "another account",
        "other",
        other.clone(),
    );
    hub::tests::wait_for(|| {
        ha.socket().online("b") && hb.socket().online("a") && unrelated.socket().connected()
    });
    assert!(!ha.socket().online("other"));
    assert!(!unrelated.socket().online("a"));

    server.delivery(false);
    note(&a, &category, "Reordered first");
    hub::tests::wait_for(|| server.frames().len() == 1);
    note(&a, &category, "Reordered second");
    hub::tests::wait_for(|| remote_texts(&b).len() == 2);
    assert!(remote_texts(&other).is_empty());

    server.delivery(true);
    note(&a, &category, "Dropped");
    hub::tests::wait_for(|| server.frames().len() == 3);
    server.disconnect(false);
    hub::tests::wait_for(|| server.connects() >= 6 && ha.socket().online("b"));
    server.disconnect(true);
    hub::tests::wait_for(|| !ha.socket().connected() && !hb.socket().connected());
    std::thread::sleep(std::time::Duration::from_millis(1250));
    assert_eq!(server.connects(), 6);
    ha.socket().reconnect();
    hub::tests::wait_for(|| ha.socket().connected());
    drop(server);
    flush(&mut ca);
    flush(&mut cb);
    assert_eq!(remote_texts(&a), remote_texts(&b));
    assert_eq!(remote_texts(&b).len(), 3);
}

#[test]
fn hub_corrects_the_clock_before_a_local_edit() {
    let server = hub::tests::FakeHub::start();
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let category = cat(&a, "Before either edit");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    a.set_library_clock_offset(2 * 60 * 60 * 1000).unwrap();
    let ha = connect_hub(&server.url, &cloud, "account", "clock-a", a.clone());
    let hb = connect_hub(&server.url, &cloud, "account", "clock-b", b.clone());
    hub::tests::wait_for(|| ha.socket().online("clock-b") && hb.socket().online("clock-a"));
    a.update_category(&category, Some("First"), None).unwrap();
    let find = |shelf: &SqliteStore, name: &str| {
        shelf
            .library_changes(None, 500)
            .unwrap()
            .collections
            .into_iter()
            .any(|cat| cat.name.is_some_and(|n| n.v == name))
    };
    hub::tests::wait_for(|| find(&b, "First"));
    let b_category = b
        .categories()
        .into_iter()
        .find(|cat| cat.name == "First")
        .unwrap();
    b.update_category(&b_category.id, Some("Later"), None)
        .unwrap();
    hub::tests::wait_for(|| find(&a, "Later"));
}

#[test]
fn fresh_restore_joins_after_all_names_and_texts_are_current() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let first = cat(&a, "Ideas");
    let draft = note(&a, &first, "Draft");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut cb);
    let b_item = b.sync_changes(None, 100).unwrap().items.pop().unwrap().item;
    b.set_favorite(&b_item.id, true).unwrap();
    b.update_category(
        b_item.category.as_ref().unwrap(),
        None,
        Some(Some("#123456")),
    )
    .unwrap();
    flush(&mut cb);

    a.update_category(&first, Some("Work"), None).unwrap();
    a.update_item(&draft.id, Some("Final".into()), None)
        .unwrap();
    let second = cat(&a, "Ideas");
    note(&a, &first, "Draft");
    note(&a, &second, "Other collection");
    cloud.disorder(1, true, true);
    flush(&mut ca);

    let restored = shelf(&dir.path().join("restore"), 3);
    let mut cr = computer(restored.clone(), &cloud, 3);
    flush(&mut cr);
    let page = restored.library_changes(None, 100).unwrap();
    assert_eq!(page.collections.len(), 2);
    assert_eq!(page.items.len(), 3);
    assert_eq!(
        remote_texts(&restored),
        BTreeSet::from(["Draft".into(), "Final".into(), "Other collection".into()])
    );
}

#[test]
fn lan_echo_and_idle_do_not_upload() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let c = cat(&a, "Shared");
    note(&a, &c, "covered");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    lan(&a, &b, "lan-from-a");
    let cursor = b.library_cursor("lan-from-a").unwrap();
    let before = cloud.uploads();
    let prior_dump = cloud_text(&cloud);
    flush(&mut cb);
    cloud.advance(301);
    flush(&mut cb);
    flush(&mut ca);
    assert_eq!(
        cloud.uploads(),
        before,
        "before: {prior_dump} after: {}",
        cloud_text(&cloud)
    );
    assert_eq!(cursor, b.library_cursor("lan-from-a").unwrap());
}

#[test]
fn restored_database_rotates_writer_and_merges() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a_dir = dir.path().join("a");
    let a = shelf(&a_dir, 1);
    let c = cat(&a, "Shared");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    let before = a.cloud_identity().unwrap().0;
    drop(ca);
    drop(a);
    let restored_dir = dir.path().join("restored");
    std::fs::create_dir(&restored_dir).unwrap();
    std::fs::copy(a_dir.join("shelf.db"), restored_dir.join("shelf.db")).unwrap();
    let cloned_dir = dir.path().join("cloned");
    std::fs::create_dir(&cloned_dir).unwrap();
    std::fs::copy(a_dir.join("shelf.db"), cloned_dir.join("shelf.db")).unwrap();
    let cloned = shelf(&cloned_dir, 7);
    let before_clone = cloud.uploads();
    flush(&mut computer(cloned.clone(), &cloud, 7));
    assert_ne!(cloned.cloud_identity().unwrap().0, before);
    assert_eq!(cloud.uploads(), before_clone);

    let a = shelf(&a_dir, 1);
    note(&a, &c, "newer than the backup");
    flush(&mut computer(a, &cloud, 1));
    let restored = shelf(&restored_dir, 1);
    flush(&mut computer(restored.clone(), &cloud, 1));
    assert_ne!(restored.cloud_identity().unwrap().0, before);
    assert!(remote_texts(&restored).contains("newer than the backup"));
}

#[test]
fn crash_after_upload_before_local_commit_recovers_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let c = cat(&a, "Shared");
    note(&a, &c, "crash survivor");
    let mut ca = computer(a.clone(), &cloud, 1);
    let writer = a.cloud_identity().unwrap().0;
    cloud.next_put_fault(Fault::CrashAfter);
    assert!(catch_unwind(AssertUnwindSafe(|| flush(&mut ca))).is_err());
    // Two files go up side by side. The other one may be done before the crash.
    assert!((1..=2).contains(&cloud.uploads()));
    drop(ca);
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    assert_eq!(a.cloud_identity().unwrap().0, writer);
    assert_eq!(cloud.uploads(), 2);
    assert!(cloud_text(&cloud).contains("crash survivor"));
}

#[test]
fn concurrent_takeovers_leave_verified_replacements() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    note(&a, &cat(&a, "Shared"), "old writer's only copy");
    flush(&mut computer(a.clone(), &cloud, 1));
    let a_writer = a.cloud_identity().unwrap().0;
    cloud.advance(SILENT + 1);
    let b = shelf(&dir.path().join("b"), 2);
    let c = shelf(&dir.path().join("c"), 3);
    let mut cb = computer(b.clone(), &cloud, 2);
    let mut cc = computer(c.clone(), &cloud, 3);
    let now = cloud.now();
    for engine in [&mut cb, &mut cc] {
        let writer = engine.shelf.cloud_identity().unwrap().0;
        engine.refresh(&writer, now, None, true).unwrap();
        engine.scan(now).unwrap();
        for &bucket in &engine.work {
            engine
                .shelf
                .cloud_select_bucket(bucket, now, true, true)
                .unwrap();
        }
        assert!(!engine.takeover.is_empty());
        engine.publish(&writer, now, true).unwrap();
    }
    cb.finish_takeovers(None, now).unwrap();
    cc.finish_takeovers(None, now).unwrap();
    assert!(cloud.keys().iter().all(|key| !key.contains(&a_writer)));
    let fresh = shelf(&dir.path().join("fresh"), 4);
    flush(&mut computer(fresh.clone(), &cloud, 4));
    assert!(remote_texts(&fresh).contains("old writer's only copy"));
}

#[test]
fn a_failed_takeover_keeps_the_removed_devices_only_copy() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    cat(&b, "Already backed up");
    flush(&mut cb);
    cat(&a, "Only on the removed writer");
    flush(&mut computer(a.clone(), &cloud, 1));
    let departed = a.cloud_identity().unwrap().0;
    let source = cloud
        .keys()
        .into_iter()
        .find(|key| StateKey::parse(key).is_some_and(|state| state.writer == departed))
        .unwrap();
    let removed = BTreeSet::from(["pc-1".to_owned()]);
    let takeover = Tick {
        removed_devices: Some(&removed),
        flush: true,
        ..Tick::default()
    };
    cloud.next_put_fault(Fault::CorruptPut);
    cb.tick(takeover).unwrap();
    assert!(cloud.keys().contains(&source));

    cb.tick(takeover).unwrap();
    assert!(!cloud.keys().contains(&source));
    let fresh = shelf(&dir.path().join("fresh"), 3);
    flush(&mut computer(fresh.clone(), &cloud, 3));
    assert!(fresh
        .sync_categories()
        .iter()
        .any(|category| category.name == "Only on the removed writer"));
}

#[test]
fn old_deleted_and_protected_payloads_leave_every_cloud_object() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    let c = cat(&a, "Shared");
    let delete = note(&a, &c, "delete marker");
    let protected_text = "protect marker ".repeat(5000);
    let protect = note(&a, &c, &protected_text);
    flush(&mut ca);
    assert!(!cloud.keys().iter().any(|k| k.starts_with(BLOB)));
    flush(&mut cb);
    for item in b.sync_changes(None, 100).unwrap().items {
        b.set_favorite(&item.item.id, true).unwrap();
    }
    flush(&mut cb);
    flush(&mut ca);
    a.delete(&delete.id).unwrap();
    a.protect_existing_item(&protect.id).unwrap();
    flush(&mut ca);
    flush(&mut cb);
    flush(&mut ca);
    let dump = cloud_text(&cloud);
    assert!(!dump.contains("delete marker"));
    assert!(!dump.contains("protect marker"));
}

#[test]
fn deletions_are_not_counted_as_backed_up_items() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    let c = cat(&a, "Shared");
    let notes: Vec<_> = (0..5)
        .map(|n| note(&a, &c, &format!("note {n}")))
        .collect();
    let counts = |status: Status| (status.backed_up, status.waiting);
    assert_eq!(counts(flush(&mut ca)), (5, 0));
    assert_eq!(counts(flush(&mut cb)), (5, 0));
    for note in &notes[..3] {
        a.delete(&note.id).unwrap();
    }
    assert_eq!(counts(flush(&mut ca)), (2, 0));
    assert_eq!(counts(flush(&mut cb)), (2, 0));
    // A computer that starts with the backup counts the same.
    let d = shelf(&dir.path().join("d"), 3);
    assert_eq!(counts(flush(&mut computer(d, &cloud, 3))), (2, 0));
}

#[test]
fn drive_withholds_new_payloads_and_preserves_old_objects_and_memberships() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let wifi = cat(&a, "Wi-Fi");
    let backup = cat(&a, "Backup");
    let mixed = note(&a, &wifi, "mixed");
    a.add_category(&mixed.id, &backup).unwrap();
    let old_file = video(&a, &wifi, b"existing Wi-Fi file");
    let thumb = a
        .write_owned_file("existing.png", b"existing thumbnail", true)
        .unwrap();
    a.set_thumb(&old_file.id, Some(&thumb)).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    let old_hash = format!("{:x}", Sha256::digest(b"existing Wi-Fi file"));
    let old_blob = format!("{BLOB}{old_hash}");
    let old_thumb = format!("{THUMB}{old_hash}");
    assert!(cloud.keys().contains(&old_blob));
    assert!(cloud.keys().contains(&old_thumb));
    let old_states: BTreeSet<_> = cloud
        .keys()
        .into_iter()
        .filter(|key| StateKey::parse(key).is_some_and(|state| state.bucket != COLLECTIONS))
        .collect();
    let wifi_uid = a
        .library_changes(None, 500)
        .unwrap()
        .collections
        .into_iter()
        .find(|c| c.name.as_ref().is_some_and(|n| n.v == "Wi-Fi"))
        .unwrap()
        .uid;
    a.set_category_cloud(&wifi, false).unwrap();
    let new_file = video(&a, &wifi, b"new Wi-Fi file");
    let thumb = a
        .write_owned_file("new.png", b"new thumbnail", true)
        .unwrap();
    a.set_thumb(&new_file.id, Some(&thumb)).unwrap();
    let new_hash = format!("{:x}", Sha256::digest(b"new Wi-Fi file"));
    let local = note(&a, &wifi, "direct only");
    a.set_favorite(&mixed.id, true).unwrap();
    flush(&mut ca);

    cloud.advance(31 * 24 * 60 * 60);
    flush(&mut ca);
    let keys = cloud.keys();
    // One current file per shard: the withheld row moved into the replacement on its own.
    assert!(old_states.iter().all(|key| !keys.contains(key)));
    assert_eq!(one_file_per_shard(&cloud), Ok(()));
    assert!(keys.contains(&old_blob));
    assert!(keys.contains(&old_thumb));
    assert!(!keys.contains(&format!("{BLOB}{new_hash}")));
    assert!(!keys.contains(&format!("{THUMB}{new_hash}")));
    assert!(!cloud_text(&cloud).contains("direct only"));
    let rows = drive_items(&cloud);
    assert!(!rows.contains_key(&local.id.0));
    // A republished mixed item keeps only its backed-up membership.
    assert_eq!(rows[&mixed.id.0].memberships.len(), 1);
    assert!(!rows[&mixed.id.0].memberships.contains_key(&wifi_uid));
    // The old row of an item only in the not-backed-up collection stays as it was.
    assert!(rows[&old_file.id.0].memberships[&wifi_uid].v);
    assert!(rows[&old_file.id.0].content.is_some());
    let current_states: BTreeSet<_> = cloud
        .keys()
        .into_iter()
        .filter(|key| StateKey::parse(key).is_some_and(|state| state.bucket != COLLECTIONS))
        .collect();

    // Simulate a writer whose later shard omits both an old item and a membership.
    // A receiver that already merged the old shard must keep both.
    let mut originals = Vec::new();
    for key in &current_states {
        let mut bytes = Vec::new();
        cloud.get(key, 0).unwrap().read_to_end(&mut bytes).unwrap();
        originals.push((key, bytes));
        cloud.delete(key).unwrap();
    }
    flush(&mut cb);
    let b_wifi = b
        .sync_categories()
        .into_iter()
        .find(|c| c.name == "Wi-Fi")
        .unwrap();
    assert!(!b_wifi.cloud);
    let page = b.library_changes(None, 500).unwrap();
    assert!(page.items.iter().any(|item| item.uid == old_file.id.0));
    assert!(page
        .items
        .iter()
        .any(|item| item.uid == mixed.id.0 && item.memberships.contains_key(&wifi_uid)));

    lan(&a, &b, "a");
    assert!(remote_texts(&b).contains("direct only"));
    for (key, bytes) in originals {
        cloud
            .put(
                key,
                Upload {
                    bytes: bytes.len() as u64,
                    reader: &mut Cursor::new(&bytes),
                },
            )
            .unwrap();
    }
    a.set_category_cloud(&wifi, true).unwrap();
    flush(&mut ca);
    let fresh = shelf(&dir.path().join("fresh"), 3);
    flush(&mut computer(fresh.clone(), &cloud, 3));
    assert!(fresh
        .library_changes(None, 500)
        .unwrap()
        .items
        .iter()
        .any(|item| item.uid == old_file.id.0));
    flush(&mut cb);
    assert!(cloud.keys().contains(&format!("{BLOB}{new_hash}")));
    assert!(cloud.keys().contains(&format!("{THUMB}{new_hash}")));
    assert!(cloud_text(&cloud).contains("direct only"));
}

#[test]
fn hub_sends_the_cloud_switch_and_filters_item_memberships() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    a.hub_capture(true).unwrap();
    let wifi = cat(&a, "Wi-Fi");
    let backup = cat(&a, "Backup");
    let old = note(&a, &wifi, "already synced");
    hub::tests::deliver_records(&a, &b, true);

    a.set_category_cloud(&wifi, false).unwrap();
    note(&a, &wifi, "direct only");
    let mixed = note(&a, &backup, "mixed");
    a.add_category(&mixed.id, &wifi).unwrap();
    hub::tests::deliver_records(&a, &b, true);
    let page = b.library_changes(None, 500).unwrap();
    assert!(page
        .collections
        .iter()
        .any(|c| c.cloud.as_ref().is_some_and(|f| !f.v)));
    assert!(page.items.iter().any(|item| item.uid == old.id.0));
    assert!(page
        .items
        .iter()
        .any(|item| item.uid == mixed.id.0 && item.memberships.len() == 1));
    assert!(!remote_texts(&b).contains("direct only"));

    a.set_category_cloud(&wifi, true).unwrap();
    hub::tests::deliver_records(&a, &b, true);
    assert!(remote_texts(&b).contains("direct only"));
    let page = b.library_changes(None, 500).unwrap();
    assert!(page
        .items
        .iter()
        .any(|item| item.uid == mixed.id.0 && item.memberships.len() == 2));
}

#[test]
fn initial_private_protected_and_concealed_values_never_reach_store() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let private = cat(&a, "Private only");
    a.set_category_shared(&private, false).unwrap();
    note(&a, &private, "this is private");
    let shared = cat(&a, "Shared");
    let secret = note(&a, &shared, "this is protected");
    a.protect_existing_item(&secret.id).unwrap();
    let mut concealed = NewItem::from_text(
        Lane::Clipboard,
        "this is concealed",
        Origin::pc(None),
        cloudwind_shelf_core::now_secs(),
    )
    .in_category(Some(shared));
    concealed.secret_concealed = true;
    a.insert_with_status(concealed, false).unwrap();
    flush(&mut computer(a, &cloud, 1));
    let dump = cloud_text(&cloud);
    for value in [
        "Private only",
        "this is private",
        "this is protected",
        "this is concealed",
    ] {
        assert!(!dump.contains(value));
    }
}

#[test]
fn thumbnail_generated_after_the_file_backup_is_uploaded() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let movie = video(&a, &cat(&a, "Shared"), b"movie data");
    let thumb_key = format!("{THUMB}{:x}", Sha256::digest(b"movie data"));
    let mut engine = computer(a.clone(), &cloud, 1);
    assert_eq!(flush(&mut engine).backed_up, 1);
    flush(&mut engine); // Consume the file publication's Drive change before the preview exists.
    assert!(!cloud.keys().contains(&thumb_key));

    let thumb = a
        .write_owned_file("preview.png", b"late preview", true)
        .unwrap();
    a.set_thumb(&movie.id, Some(&thumb)).unwrap();
    engine.tick(Tick::default()).unwrap();
    engine.file_handle().wait_idle();

    assert!(cloud.keys().contains(&thumb_key));
}

#[test]
fn blob_limits_thumbnail_and_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    cloud.quota(Some(2 * MIB));
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    pdf(&a, &shared, b"larger file data");
    let small = video(&a, &shared, b"smaller");
    let thumb = a
        .write_owned_file("thumb.png", b"verified preview", true)
        .unwrap();
    a.set_thumb(&small.id, Some(&thumb)).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    ca.set_limits(Limits {
        file_bytes: 32,
        total_bytes: 57,
        reserve_bytes: 0,
        automatic_download_bytes: 0,
    });
    let status = flush(&mut ca);
    assert_eq!(status.backed_up, 1);
    assert_eq!(status.over_limit, 1);
    assert_eq!(
        cloud
            .keys()
            .iter()
            .filter(|key| key.starts_with(BLOB))
            .count(),
        1
    );

    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    cb.set_limits(Limits {
        automatic_download_bytes: 0,
        ..Limits::default()
    });
    flush(&mut cb);
    let item = a
        .library_changes(None, 100)
        .unwrap()
        .items
        .into_iter()
        .find(|i| i.content.as_ref().is_some_and(|c| c.v.size == Some(7)))
        .unwrap();
    let uid = item.uid;
    assert_eq!(
        cb.fetch_thumbnail(&uid).unwrap().unwrap(),
        b"verified preview"
    );
    let pending = b.cloud_pending_item(&uid).unwrap().unwrap();
    assert!(!b.cloud_file_here(&pending).unwrap());
    cloud.fault(1, Fault::Cut(3));
    let ticket = cb.fetch_now([uid.clone()]);
    cb.file_handle().wait_idle();
    assert_eq!(ticket.progress()[0].state, FileState::Error);
    let ticket = cb.fetch_now([uid]);
    cb.file_handle().wait_idle();
    assert!(ticket.all_here());
    assert!(cloud.offsets().contains(&3));
    assert!(b.cloud_file_here(&pending).unwrap());
}

#[test]
fn unused_blob_is_removed_after_thirty_days() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let shared = cat(&a, "Shared");
    let file = pdf(&a, &shared, b"file to age out");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    a.delete(&file.id).unwrap();
    flush(&mut ca);
    cloud.advance(30 * 24 * 60 * 60 - 1);
    flush(&mut ca);
    assert!(cloud.keys().iter().any(|key| key.starts_with(BLOB)));
    cloud.advance(1);
    flush(&mut ca);
    assert!(!cloud.keys().iter().any(|key| key.starts_with(BLOB)));
}

#[test]
fn fake_cuts_resume_and_space_errors_do_not_publish_partial_objects() {
    let cloud = Fake::default();
    let bytes = b"upload eventually";
    let mut body = Cursor::new(bytes);
    let put = |body: &mut Cursor<&[u8; 17]>| {
        cloud.put(
            "test",
            Upload {
                bytes: 17,
                reader: body,
            },
        )
    };
    cloud.next_put_fault(Fault::Cut(4));
    assert!(put(&mut body).is_err());
    assert!(cloud.keys().is_empty());
    cloud.quota(Some(0));
    assert_eq!(
        put(&mut body).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    assert!(cloud.offsets().contains(&4));
    cloud.quota(None);
    cloud.next_put_fault(Fault::Fail);
    assert!(put(&mut body).is_err());
    put(&mut body).unwrap();
    let mut output = Vec::new();
    cloud
        .get("test", 4)
        .unwrap()
        .read_to_end(&mut output)
        .unwrap();
    assert_eq!(output, &bytes[4..]);
}

#[test]
fn randomized_partitions_converge_and_uploads_stop() {
    for seed in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        let devices: Vec<_> = (1..=4)
            .map(|i| shelf(&dir.path().join(i.to_string()), i))
            .collect();
        let mut engines: Vec<_> = devices
            .iter()
            .take(3)
            .enumerate()
            .map(|(i, shelf)| computer(shelf.clone(), &cloud, i as u64 + 1))
            .collect();
        let cats: Vec<_> = devices
            .iter()
            .enumerate()
            .map(|(i, shelf)| cat(shelf, &format!("Collection {i}")))
            .collect();
        for device in &devices {
            device.hub_capture(true).unwrap();
        }
        let mut state = seed;
        let mut expected = BTreeSet::new();
        for step in 0..36 {
            state = (state * 48271) % 2147483647i64;
            let i = (state as usize / 8) % 4;
            let text = format!("seed {seed}, step {step}");
            let item = note(&devices[i], &cats[i], &text);
            if step % 7 == 0 {
                devices[i].delete(&item.id).unwrap();
            } else {
                expected.insert(text);
            }
            cloud.advance((state % 200) + 11);
            match state % 5 {
                0 => (),
                1 => {
                    let j = (i + 1) % 4;
                    lan(&devices[i], &devices[j], &format!("lan {i}"));
                }
                2 => {
                    let j = (i + 2) % 4;
                    hub::tests::deliver_records(&devices[i], &devices[j], step % 3 == 0);
                }
                _ if i < 3 => {
                    cloud.disorder(step % 2, true, step % 3 == 0);
                    if step % 5 == 0 {
                        cloud.next_put_fault(Fault::Cut(5));
                    }
                    if step % 11 == 0 {
                        cloud.fault(1, Fault::CrashBefore);
                    }
                    let result =
                        catch_unwind(AssertUnwindSafe(|| engines[i].tick(Tick::default())));
                    if result.is_err() {
                        engines[i] = computer(devices[i].clone(), &cloud, i as u64 + 1);
                    }
                }
                _ => (),
            }
        }
        for device in &devices {
            device.hub_capture(false).unwrap();
        }
        cloud.disorder(0, true, true);
        cloud.next_put_fault(Fault::Fail);
        for _ in 0..5 {
            cloud.advance(310);
            for i in 0..4 {
                let j = (i + 1) % 4;
                lan(&devices[i], &devices[j], &format!("lan {i}"));
            }
            for engine in &mut engines {
                let _ = engine.tick(Tick::default());
            }
        }
        let fresh = shelf(&dir.path().join("fresh"), 7);
        let mut restore = computer(fresh.clone(), &cloud, 7);
        flush(&mut restore);
        for device in devices.iter().chain(std::iter::once(&fresh)) {
            assert_eq!(remote_texts(device), expected);
        }
        let count = cloud.uploads();
        cloud.advance(330);
        for engine in &mut engines {
            flush(engine);
        }
        flush(&mut restore);
        assert_eq!(cloud.uploads(), count);
    }
}

#[test]
fn an_interrupted_shard_batch_does_not_merge_two_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    let old = note(&a, &shared, "Draft");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);

    a.update_item(&old.id, Some("Final".into()), None).unwrap();
    note(&a, &shared, "Draft");
    let records = a.library_changes(None, 100).unwrap().items;
    let mut only_new_draft = records
        .iter()
        .find(|item| {
            item.content
                .as_ref()
                .is_some_and(|content| content.v.text.as_deref() == Some("Draft"))
        })
        .unwrap()
        .clone();
    let renamed = records
        .iter()
        .find(|item| {
            item.content
                .as_ref()
                .is_some_and(|content| content.v.text.as_deref() == Some("Final"))
        })
        .unwrap();
    // A distinct shard can become visible before the edited item's shard.
    while bucket(&cloudwind_shelf_core::sqlite::CloudRecord::Item(Box::new(
        only_new_draft.clone(),
    ))) == bucket(&cloudwind_shelf_core::sqlite::CloudRecord::Item(Box::new(
        renamed.clone(),
    ))) {
        only_new_draft.uid = format!("{:032x}", random::<u128>());
    }
    let writer = "1".repeat(32);
    let record = cloudwind_shelf_core::sqlite::CloudRecord::Item(Box::new(only_new_draft));
    put_state_record(&cloud, &writer, record);

    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut cb);
    assert_eq!(b.library_changes(None, 100).unwrap().items.len(), 2);
    put_state_record(
        &cloud,
        &"2".repeat(32),
        cloudwind_shelf_core::sqlite::CloudRecord::Item(Box::new(renamed.clone())),
    );
    flush(&mut cb);
    assert_eq!(
        remote_texts(&b),
        BTreeSet::from(["Draft".into(), "Final".into()])
    );
}

#[test]
fn cloud_identities_keep_their_current_representation_during_a_lan_relay_delay() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let c = shelf(&dir.path().join("c"), 3);
    let first = cat(&a, "Ideas");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    a.update_category(&first, Some("Work"), None).unwrap();
    lan(&a, &b, "a");
    cat(&b, "Ideas");
    flush(&mut computer(b.clone(), &cloud, 2));
    let mut cc = computer(c.clone(), &cloud, 3);
    flush(&mut cc);
    assert_eq!(c.library_changes(None, 100).unwrap().collections.len(), 2);
    flush(&mut ca);
    flush(&mut cc);
    let names: BTreeSet<_> = c
        .library_changes(None, 100)
        .unwrap()
        .collections
        .into_iter()
        .map(|record| record.name.unwrap().v)
        .collect();
    assert_eq!(names, BTreeSet::from(["Ideas".into(), "Work".into()]));
}

#[test]
fn unknown_cloud_collection_can_join_a_local_collection_by_current_name() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    cat(&a, "Shared");
    cat(&b, "shared");
    flush(&mut computer(a, &cloud, 1));
    flush(&mut computer(b.clone(), &cloud, 2));
    let records = b.library_changes(None, 100).unwrap().collections;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].aliases.len(), 1);
}

fn put_state_record(cloud: &Fake, writer: &str, record: cloudwind_shelf_core::sqlite::CloudRecord) {
    let key = StateKey::path(
        writer,
        bucket(&record),
        &format!("{:032x}", random::<u128>()),
    );
    let mut source = tempfile::tempfile().unwrap();
    serde_json::to_writer(&mut source, &record).unwrap();
    source.write_all(b"\n").unwrap();
    let mut state = write_state(
        &StateKey::parse(&key).unwrap(),
        "separate-writer",
        &mut source,
    )
    .unwrap();
    let bytes = state.metadata().unwrap().len();
    cloud
        .put(
            &key,
            Upload {
                bytes,
                reader: &mut state,
            },
        )
        .unwrap();
}

/// Another device names a collection the item left. This one withholds the rest of the item, so
/// its deletion is a bare record, and the two never become the same.
#[test]
fn a_deletion_another_device_describes_in_more_detail_is_finished_work() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let work = cat(&a, "Work");
    let offline = cat(&a, "Not backed up");
    a.set_category_cloud(&offline, false).unwrap();
    let item = note(&a, &work, "left, then deleted");
    let uid = a.cloud_item_uid(&item.id).unwrap().unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    a.set_category(&item.id, Some(offline)).unwrap();
    flush(&mut ca);
    let left = drive_items(&cloud).remove(&uid).unwrap();
    assert!(left.memberships.values().any(|field| !field.v));
    a.delete(&item.id).unwrap();
    flush(&mut ca);
    let bare = drive_items(&cloud).remove(&uid).unwrap();
    assert!(bare.deleted.as_ref().is_some_and(|field| field.v));
    assert!(bare.memberships.is_empty());
    put_state_record(
        &cloud,
        &"b".repeat(32),
        cloudwind_shelf_core::sqlite::CloudRecord::Item(Box::new(
            cloudwind_shelf_core::sqlite::LibraryItem {
                memberships: left.memberships,
                ..bare
            },
        )),
    );
    let status = flush(&mut ca);
    assert_eq!((status.waiting, status.error), (0, false));
    let now = cloud.now();
    assert!(
        ca.next_due(now).unwrap() >= now + 60,
        "nothing is left to do"
    );
    let writes = drive_items(&cloud);
    cloud.advance(120);
    ca.tick(Tick::default()).unwrap();
    assert_eq!(drive_items(&cloud), writes);
}

#[test]
fn uploads_debounce_and_lan_relay_waits_for_its_origin() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    let item = note(&a, &shared, "first version");
    let mut ca = computer(a.clone(), &cloud, 1);
    ca.tick(Tick::default()).unwrap();
    cloud.advance(9);
    ca.tick(Tick::default()).unwrap();
    assert_eq!(cloud.uploads(), 0);
    cloud.advance(1);
    ca.tick(Tick::default()).unwrap();
    assert_eq!(cloud.uploads(), 2);

    let temporary = note(&a, &shared, "discarded before backup");
    ca.tick(Tick::default()).unwrap();
    a.delete(&temporary.id).unwrap();
    cloud.advance(10);
    ca.tick(Tick::default()).unwrap();
    assert!(!cloud_text(&cloud).contains("discarded before backup"));

    a.update_item(&item.id, Some("needs a relay".into()), None)
        .unwrap();
    lan(&a, &b, "a");
    let mut cb = computer(b, &cloud, 2);
    cb.tick(Tick {
        all_devices_on_lan: true,
        ..Tick::default()
    })
    .unwrap();
    cloud.advance(299);
    cb.tick(Tick {
        all_devices_on_lan: true,
        ..Tick::default()
    })
    .unwrap();
    assert!(!cloud_text(&cloud).contains("needs a relay"));
    cloud.advance(1);
    cb.tick(Tick {
        all_devices_on_lan: true,
        ..Tick::default()
    })
    .unwrap();
    assert!(cloud_text(&cloud).contains("needs a relay"));
}

#[test]
fn state_upload_resumes_at_the_original_write_id() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let mut ca = computer(a.clone(), &cloud, 1);
    cat(&a, "Shared");
    cloud.next_put_fault(Fault::Cut(17));
    assert!(ca
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .is_err());
    let key = a.cloud_writes().unwrap().pop().unwrap().key;
    assert!(cloud.keys().is_empty());
    drop(ca);
    flush(&mut computer(a, &cloud, 1));
    assert_eq!(cloud.keys(), vec![key]);
    assert!(cloud.offsets().contains(&17));
}

#[test]
fn sha_checked_download_tries_lan_first_and_can_outlive_its_ticket() {
    struct Lan {
        shelf: Arc<SqliteStore>,
        attempts: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl LanFiles for Lan {
        fn fetch(
            &self,
            item: &cloudwind_shelf_core::sqlite::LibraryPending,
            _: &dyn Fn() -> bool,
        ) -> io::Result<bool> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut bytes = &b"verified on LAN"[..];
            self.shelf
                .library_complete(item, &mut bytes)
                .map_err(io::Error::other)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    pdf(&a, &cat(&a, "Files"), b"verified on LAN");
    flush(&mut computer(a, &cloud, 1));
    let mut cb = computer(b.clone(), &cloud, 2);
    cb.set_limits(Limits {
        automatic_download_bytes: 0,
        ..Limits::default()
    });
    flush(&mut cb);
    let uid = b.cloud_next_record(1, "").unwrap().unwrap().uid;
    let pending = b.cloud_pending_item(&uid).unwrap().unwrap();
    b.cloud_file_error(&pending.sha256, false, cloud.now(), false)
        .unwrap();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    cb.set_lan_files(Some(Arc::new(Lan {
        shelf: b.clone(),
        attempts: attempts.clone(),
    })));
    let ticket = cb.fetch_now([uid.clone()]);
    drop(ticket);
    cb.file_handle().wait_idle();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(cb.file_availability(&uid).unwrap().unwrap().here);
    assert_eq!(b.cloud_file_error_state(&pending.sha256, false).unwrap(), None);
    assert_eq!(
        cb.item_backup_state(&uid).unwrap(),
        Some(BackupState::BackedUp)
    );
}

#[test]
fn corrupt_cloud_file_is_never_installed_and_missing_file_is_reuploaded() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let mut ca = computer(a.clone(), &cloud, 1);
    pdf(&a, &cat(&a, "Files"), b"verified file");
    flush(&mut ca);
    let key = cloud
        .keys()
        .into_iter()
        .find(|key| key.starts_with(BLOB))
        .unwrap();
    cloud.damage(&key, b"corrupt  file");

    let mut cb = computer(b.clone(), &cloud, 2);
    cb.set_limits(Limits {
        automatic_download_bytes: 0,
        ..Limits::default()
    });
    flush(&mut cb);
    let uid = b.cloud_next_record(1, "").unwrap().unwrap().uid;
    let ticket = cb.fetch_now([uid.clone()]);
    cb.file_handle().wait_idle();
    assert_eq!(ticket.progress()[0].state, FileState::Error);
    assert!(!cb.file_availability(&uid).unwrap().unwrap().here);

    cloud.delete(&key).unwrap();
    flush(&mut ca);
    let ticket = cb.fetch_now([uid]);
    cb.file_handle().wait_idle();
    assert!(ticket.all_here());
}

#[test]
fn a_lan_relay_backs_up_verified_long_text_inline() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let text = "long LAN clip ".repeat(6000);
    note(&a, &cat(&a, "Shared"), &text);
    lan(&a, &b, "a");
    let pending = b.library_pending("a", "", 1).unwrap().pop().unwrap();
    assert!(b.library_complete(&pending, &mut text.as_bytes()).unwrap());
    let mut cb = computer(b, &cloud, 2);
    cb.tick(Tick::default()).unwrap();
    cloud.advance(301);
    cb.tick(Tick::default()).unwrap();
    assert!(cloud_text(&cloud).contains(&text));
    assert!(!cloud.keys().iter().any(|key| key.starts_with(BLOB)));
}

#[cfg(windows)]
#[test]
#[ignore = "20,000-item cloud timing and sampled working-set benchmark"]
fn cloud_cost_20k() {
    use cloudwind_shelf_core::sqlite::{
        CloudRecord, LibraryCollection, LibraryContent, LibraryItem, Stamped,
    };
    use std::{
        collections::BTreeMap,
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };

    fn resident() -> usize {
        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of_val(&counters) as u32;
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        counters.WorkingSetSize
    }

    fn measure(name: &str, run: impl FnOnce()) {
        let before = resident();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let sampler = scope.spawn(|| {
                let mut peak = before;
                while !stop.load(Ordering::Relaxed) {
                    peak = peak.max(resident());
                    std::thread::sleep(Duration::from_millis(1));
                }
                peak
            });
            let start = Instant::now();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            let elapsed = start.elapsed();
            stop.store(true, Ordering::Relaxed);
            let peak = sampler.join().unwrap().max(resident());
            eprintln!(
                "{name}: {:.1} ms, {:.2} MiB peak WS (+{:.2} MiB)",
                elapsed.as_secs_f64() * 1000.,
                peak as f64 / MIB as f64,
                peak.saturating_sub(before) as f64 / MIB as f64
            );
            if let Err(payload) = outcome {
                std::panic::resume_unwind(payload);
            }
        });
    }

    fn publish_seed(cloud: &Fake, writer: &str, bucket: u8, mut records: File) -> String {
        let key = StateKey::path(writer, bucket, &format!("{:032x}", random::<u128>()));
        let mut state = write_state(&StateKey::parse(&key).unwrap(), writer, &mut records).unwrap();
        let bytes = state.metadata().unwrap().len();
        cloud
            .put(
                &key,
                Upload {
                    bytes,
                    reader: &mut state,
                },
            )
            .unwrap();
        key
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let category = "c".repeat(32);
    let col = CloudRecord::Collection(Box::new(LibraryCollection {
        uid: category.clone(),
        name: Some(Stamped {
            v: "Benchmark".into(),
            t: "000000000001-0000-0000000000000001".into(),
        }),
        ..LibraryCollection::default()
    }));
    put_state_record(&cloud, &format!("{:032x}", 1), col);
    let mut shards: BTreeMap<(u32, u8), File> = BTreeMap::new();
    let mut remote = None;
    for i in 1..=20_000u32 {
        let device = i % 3 + 1;
        let uid = format!("{i:032x}");
        let stamp = format!("000000000001-0000-{device:016x}");
        let item = CloudRecord::Item(Box::new(LibraryItem {
            uid: uid.clone(),
            content: Some(Stamped {
                v: LibraryContent {
                    kind: "text".into(),
                    text: Some(format!("Benchmark text item {i}")),
                    ..LibraryContent::default()
                },
                t: stamp.clone(),
            }),
            memberships: BTreeMap::from([(category.clone(), Stamped { v: true, t: stamp })]),
            ..LibraryItem::default()
        }));
        let shard = bucket(&item);
        let file = shards
            .entry((device, shard))
            .or_insert_with(|| tempfile::tempfile().unwrap());
        serde_json::to_writer(&mut *file, &item).unwrap();
        file.write_all(b"\n").unwrap();
        if i == 2 {
            remote = Some((uid, device, shard));
        }
    }
    let (remote_uid, remote_writer, remote_bucket) = remote.unwrap();
    let mut remote_key = String::new();
    for ((device, shard), file) in shards {
        let key = publish_seed(&cloud, &format!("{device:032x}"), shard, file);
        if (device, shard) == (remote_writer, remote_bucket) {
            remote_key = key;
        }
    }

    let a = shelf(&dir.path().join("benchmark"), 4);
    let mut ca = computer(a.clone(), &cloud, 4);
    measure("fresh restore", || {
        let status = ca.tick(Tick::default()).unwrap();
        assert_eq!(status.backed_up, 20_000);
    });

    let mut revised = tempfile::tempfile().unwrap();
    read_state(
        &StateKey::parse(&remote_key).unwrap(),
        cloud.get(&remote_key, 0).unwrap(),
        |mut record| {
            if let CloudRecord::Item(item) = &mut record {
                if item.uid == remote_uid {
                    let content = item.content.as_mut().unwrap();
                    content.v.text = Some("Edited on cloud writer three".into());
                    content.t = "000000000002-0000-0000000000000003".into();
                }
            }
            serde_json::to_writer(&mut revised, &record)?;
            revised.write_all(b"\n")?;
            Ok(())
        },
    )
    .unwrap();
    publish_seed(
        &cloud,
        &format!("{remote_writer:032x}"),
        remote_bucket,
        revised,
    );
    cloud.delete(&remote_key).unwrap();
    cloud.advance(60);
    measure("one remote edit", || {
        ca.tick(Tick::default()).unwrap();
    });
    let CloudRecord::Item(remote) = a.cloud_record(1, &remote_uid).unwrap().unwrap() else {
        unreachable!();
    };
    assert_eq!(
        remote.content.unwrap().v.text.as_deref(),
        Some("Edited on cloud writer three")
    );

    let page = a.sync_changes(None, 1).unwrap();
    let local = page
        .items
        .first()
        .map(|item| item.item.clone())
        .unwrap_or_else(|| {
            a.list(&cloudwind_shelf_core::Query::All, 1, 0)
                .pop()
                .unwrap()
        });
    a.update_item(&local.id, Some("Edited on this computer".into()), None)
        .unwrap();
    // Let the change enter the debounce queue, then time publishing it.
    ca.tick(Tick::default()).unwrap();
    cloud.advance(10);
    let uploads = cloud.uploads();
    measure("one local edit (publish)", || {
        ca.tick(Tick::default()).unwrap();
    });
    assert_eq!(cloud.uploads(), uploads + 1);
    let reads = cloud.offsets().len();
    measure("idle tick", || {
        ca.tick(Tick::default()).unwrap();
    });
    assert_eq!(cloud.offsets().len(), reads);
}

#[test]
fn bad_state_objects_do_not_cover_records_or_block_good_shards() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    note(&a, &cat(&a, "Shared"), "good shard");
    flush(&mut computer(a, &cloud, 1));

    let bad_writer = "a".repeat(32);
    let mut bad_keys = Vec::new();
    for (index, version, enc) in [(1, 2, None), (2, 1, Some("unknown")), (3, 1, None)] {
        let write = format!("{index:032x}");
        let key = StateKey::path(&bad_writer, COLLECTIONS, &write);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writeln!(gzip, "{}", serde_json::json!({
            "v": version, "writer": &bad_writer, "write": write, "device": "removed-bad", "enc": enc,
        })).unwrap();
        let record = cloudwind_shelf_core::sqlite::CloudRecord::Collection(Box::new(
            cloudwind_shelf_core::sqlite::LibraryCollection {
                uid: format!("{index:032x}"),
                ..Default::default()
            },
        ));
        serde_json::to_writer(&mut gzip, &record).unwrap();
        if index == 3 {
            // This record is valid JSON even with the extra whitespace.
            io::copy(&mut io::repeat(b' ').take(LINE_BYTES), &mut gzip).unwrap();
        }
        gzip.write_all(b"\n").unwrap();
        let data = gzip.finish().unwrap();
        cloud
            .put(
                &key,
                Upload {
                    bytes: data.len() as u64,
                    reader: &mut Cursor::new(data),
                },
            )
            .unwrap();
        bad_keys.push(key);
    }
    let key = StateKey::path(&bad_writer, 4, &"4".repeat(32));
    cloud
        .put(
            &key,
            Upload {
                bytes: 5,
                reader: &mut Cursor::new(b"trash"),
            },
        )
        .unwrap();
    bad_keys.push(key);
    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    cloud.advance(SILENT + 1);
    let status = cb
        .tick(Tick {
            flush: true,
            removed_devices: Some(&BTreeSet::from(["removed-bad".into()])),
            ..Tick::default()
        })
        .unwrap();
    assert!(status.unreadable_state);
    assert!(remote_texts(&b).contains("good shard"));
    assert!(bad_keys.iter().all(|key| cloud.keys().contains(key)));
    for key in bad_keys {
        assert_eq!(b.cloud_object_health(&key).unwrap(), Some(-1));
    }
}

#[test]
fn replacement_keeps_a_damaged_previous_object_even_when_listing_lags() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let shelf = shelf(dir.path(), 1);
    let shared = cat(&shelf, "Shared");
    let item = note(&shelf, &shared, "original");
    let uid = shelf.cloud_item_uid(&item.id).unwrap().unwrap();
    let mut engine = computer(shelf.clone(), &cloud, 1);
    flush(&mut engine);
    let shard = item_bucket(&uid);
    let prior = cloud
        .keys()
        .into_iter()
        .find(|key| StateKey::parse(key).is_some_and(|key| key.bucket == shard))
        .unwrap();
    cloud.damage(&prior, b"trash");
    cloud.disorder(1, false, false);
    shelf
        .update_item(&item.id, Some("new title".into()), None)
        .unwrap();
    let uploads = cloud.uploads();
    assert!(flush(&mut engine).unreadable_state);
    assert!(cloud.keys().contains(&prior));
    assert_eq!(cloud.uploads(), uploads + 1);
}

#[test]
fn a_truncated_state_read_retries_without_a_store_change() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    note(&a, &shared, "eventually restored");
    flush(&mut computer(a, &cloud, 1));
    let key = cloud
        .keys()
        .into_iter()
        .find(|key| StateKey::parse(key).is_some_and(|key| key.bucket != COLLECTIONS))
        .unwrap();
    // The parallel read ahead and the read that needs the file both break off.
    cloud.file_fault(&key, false, Fault::Cut(12));
    cloud.file_fault(&key, false, Fault::Cut(12));

    let b = shelf(&dir.path().join("b"), 2);
    let mut engine = computer(b.clone(), &cloud, 2);
    assert!(flush(&mut engine).unreadable_state);
    assert!(!remote_texts(&b).contains("eventually restored"));
    cloud.advance(60);
    assert!(!engine.tick(Tick::default()).unwrap().unreadable_state);
    assert!(remote_texts(&b).contains("eventually restored"));
}

#[test]
fn compressed_state_limits_total_decoded_bytes_even_with_valid_lines() {
    use cloudwind_shelf_core::sqlite::{CloudRecord, LibraryCollection};
    let writer = "a".repeat(32);
    let write = "b".repeat(32);
    let path = StateKey::path(&writer, COLLECTIONS, &write);
    let key = StateKey::parse(&path).unwrap();
    let mut records = tempfile::tempfile().unwrap();
    for index in 0..8 {
        let record = CloudRecord::Collection(Box::new(LibraryCollection {
            uid: format!("{index:032x}"),
            ..Default::default()
        }));
        serde_json::to_writer(&mut records, &record).unwrap();
        records.write_all(b"\n").unwrap();
    }
    let mut body = write_state(&key, &writer, &mut records).unwrap();
    read_state(&key, &mut body, |_| Ok(())).unwrap();
    body.rewind().unwrap();
    assert!(invalid_state(
        &read_state_bounded(&key, body, 300, |_| Ok(())).unwrap_err()
    ));
}

#[test]
fn local_edits_replace_one_shard_and_idle_does_no_state_io() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let shelf = shelf(dir.path(), 1);
    let shared = cat(&shelf, "Shared");
    let item = note(&shelf, &shared, "edited");
    let uid = shelf.cloud_item_uid(&item.id).unwrap().unwrap();
    let shard = item_bucket(&uid);
    for index in 0..128 {
        let other = note(&shelf, &shared, &format!("unrelated {index}"));
        if item_bucket(&shelf.cloud_item_uid(&other.id).unwrap().unwrap()) != shard {
            break;
        }
    }
    let mut engine = computer(shelf.clone(), &cloud, 1);
    flush(&mut engine);
    let unrelated = |keys: Vec<String>| {
        keys.into_iter()
            .filter(|key| StateKey::parse(key).is_some_and(|key| key.bucket != shard))
            .collect::<Vec<_>>()
    };
    let before = unrelated(cloud.keys());
    assert!(before.len() >= 2);
    let uploads = cloud.uploads();
    shelf
        .update_item(&item.id, Some("new title".into()), None)
        .unwrap();
    flush(&mut engine);
    assert_eq!(cloud.uploads(), uploads + 1);
    assert_eq!(unrelated(cloud.keys()), before);
    let reads = cloud.offsets().len();
    engine.tick(Tick::default()).unwrap();
    assert_eq!(cloud.offsets().len(), reads);
    assert_eq!(cloud.uploads(), uploads + 1);
}

#[test]
fn a_cross_shard_alias_rebuilds_both_shards_without_opening_the_rest() {
    use cloudwind_shelf_core::sqlite::CloudRecord;

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    let first = note(&a, &shared, "first version");
    let second = note(&a, &shared, "independent version");
    let first_uid = a.cloud_item_uid(&first.id).unwrap().unwrap();
    let second_uid = a.cloud_item_uid(&second.id).unwrap().unwrap();
    let CloudRecord::Item(mut alias_base) = a.cloud_record(1, &first_uid).unwrap().unwrap() else {
        unreachable!();
    };
    let CloudRecord::Item(mut alias_target) = a.cloud_record(1, &second_uid).unwrap().unwrap()
    else {
        unreachable!();
    };
    alias_target.uid = "f".repeat(32);
    while item_bucket(&alias_target.uid) == item_bucket(&first_uid) {
        alias_target.uid = format!("{:032x}", random::<u128>());
    }
    alias_base.aliases.push(alias_target.uid.clone());
    alias_target.content.as_mut().unwrap().v.text = Some("newer from a different shard".into());
    alias_target.content.as_mut().unwrap().t = "ffffffffffff-ffff-ffffffffffffffff".into();

    let mut ca = computer(a, &cloud, 1);
    flush(&mut ca);
    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut cb);
    let base_bucket = item_bucket(&first_uid);
    let alias_bucket = item_bucket(&alias_target.uid);
    put_state_record(&cloud, &"1".repeat(32), CloudRecord::Item(alias_base));
    put_state_record(&cloud, &"2".repeat(32), CloudRecord::Item(alias_target));
    let writer = b.cloud_identity().unwrap().0;
    cb.refresh(&writer, cloud.now(), None, true).unwrap();
    assert_eq!(cb.work, BTreeSet::from([base_bucket, alias_bucket]));
    let values = remote_texts(&b);
    assert!(!values.contains("first version"));
    assert!(values.contains("newer from a different shard"));
}

#[test]
fn one_file_error_does_not_stop_the_pass_and_respects_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let shared = cat(&a, "Shared");
    let first = pdf(&a, &shared, b"small file");
    pdf(&a, &shared, b"larger file works");
    let bad = format!("{BLOB}{:x}", Sha256::digest(b"small file"));
    let good = format!("{BLOB}{:x}", Sha256::digest(b"larger file works"));
    cloud.file_fault(&bad, true, Fault::Fail);
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    assert!(cloud.keys().contains(&good));
    assert!(!cloud.keys().contains(&bad));
    let uid = a.cloud_item_uid(&first.id).unwrap().unwrap();
    assert_eq!(
        ca.item_backup_state(&uid).unwrap(),
        Some(BackupState::Error)
    );

    cloud.advance(4);
    flush(&mut ca);
    assert!(!cloud.keys().contains(&bad));
    cloud.advance(1);
    cloud.file_fault(&bad, true, Fault::Fail);
    flush(&mut ca);
    cloud.advance(5);
    flush(&mut ca);
    assert!(!cloud.keys().contains(&bad));
    cloud.advance(5);
    flush(&mut ca);
    assert!(cloud.keys().contains(&bad));
    assert_eq!(
        ca.item_backup_state(&uid).unwrap(),
        Some(BackupState::BackedUp)
    );
}

#[test]
fn a_network_down_error_ends_the_file_pass_and_the_owner_repairs_bad_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(dir.path(), 1);
    let shared = cat(&a, "Shared");
    pdf(&a, &shared, b"one file");
    pdf(&a, &shared, b"the other file");
    let first = format!("{BLOB}{:x}", Sha256::digest(b"one file"));
    let second = format!("{BLOB}{:x}", Sha256::digest(b"the other file"));
    cloud.file_fault(&first, true, Fault::NetworkDown);
    let mut ca = computer(a, &cloud, 1);
    assert!(flush(&mut ca).error);
    assert!(!cloud.keys().contains(&second));

    cloud.advance(5);
    assert!(!flush(&mut ca).error);
    assert!(cloud.keys().contains(&second));
    cloud.damage(&first, b"bad byte");
    flush(&mut ca);
    let mut good = Vec::new();
    cloud
        .get(&first, 0)
        .unwrap()
        .read_to_end(&mut good)
        .unwrap();
    assert_eq!(good, b"one file");
}

#[test]
fn a_file_handle_can_fetch_and_publish_state_during_a_blocked_upload() {
    use std::{
        sync::{mpsc, Mutex},
        time::Duration,
    };

    struct BlockUpload {
        cloud: Fake,
        blocked_key: String,
        gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    }

    impl ObjectStore for BlockUpload {
        fn put(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            if key == self.blocked_key {
                let gate = self.gate.lock().unwrap().take();
                if let Some((started, release)) = gate {
                    started.send(()).unwrap();
                    release.recv_timeout(Duration::from_secs(8)).unwrap();
                }
            }
            self.cloud.put(key, upload)
        }

        fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
            self.cloud.get(key, offset)
        }

        fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
            self.cloud.list(prefix)
        }

        fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
            self.cloud.changed(token)
        }

        fn delete(&self, key: &str) -> io::Result<()> {
            self.cloud.delete(key)
        }
        fn usage(&self) -> io::Result<Usage> {
            self.cloud.usage()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let remote = pdf(&a, &cat(&a, "Files"), b"download from cloud");
    let uid = a.cloud_item_uid(&remote.id).unwrap().unwrap();
    flush(&mut computer(a, &cloud, 1));

    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&b, "Local changes");
    pdf(&b, &shared, b"slow upload");
    let (started, wait_started) = mpsc::channel();
    let (release, wait_release) = mpsc::channel();
    let store = BlockUpload {
        cloud: cloud.clone(),
        blocked_key: format!("{BLOB}{:x}", Sha256::digest(b"slow upload")),
        gate: Mutex::new(Some((started, wait_release))),
    };
    let clock = cloud.clone();
    let mut cb = Engine::new(
        b.clone(),
        store,
        move || clock.now(),
        "pc-2".into(),
        Limits {
            reserve_bytes: 0,
            automatic_download_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    cb.tick(flush).unwrap();
    wait_started.recv_timeout(Duration::from_secs(8)).unwrap();
    let handle = cb.file_handle().clone();
    let ticket = handle.fetch_now([uid]);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !ticket.finished() {
        assert!(
            std::time::Instant::now() < until,
            "fetch waited for the upload"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(ticket.all_here());
    note(&b, &shared, "state while upload is blocked");
    cb.tick(flush).unwrap();
    assert!(cloud_text(&cloud).contains("state while upload is blocked"));
    release.send(()).unwrap();
    handle.wait_idle();
    assert!(!cloud
        .keys()
        .iter()
        .any(|key| key == &format!("{BLOB}{:x}", Sha256::digest(b"slow upload"))));
    cb.tick(flush).unwrap();
    handle.wait_idle();
    assert!(cloud
        .keys()
        .iter()
        .any(|key| key == &format!("{BLOB}{:x}", Sha256::digest(b"slow upload"))));
}

#[test]
fn a_collection_rename_with_unchanged_aliases_leaves_item_shards_alone() {
    use cloudwind_shelf_core::sqlite::CloudRecord;

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Before");
    note(&a, &shared, "belongs to the renamed collection");
    let page = a.library_changes(None, 200).unwrap();
    let mut collection = page.collections.into_iter().next().unwrap();
    collection.aliases.push("e".repeat(32));
    let writer = "1".repeat(32);
    put_state_record(
        &cloud,
        &writer,
        CloudRecord::Collection(Box::new(collection.clone())),
    );
    for item in page.items {
        put_state_record(&cloud, &writer, CloudRecord::Item(Box::new(item)));
    }
    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut cb);
    let name = collection.name.as_mut().unwrap();
    name.t = "ffffffffffff-ffff-ffffffffffffffff".into();
    name.v = "After".into();
    put_state_record(
        &cloud,
        &writer,
        CloudRecord::Collection(Box::new(collection)),
    );
    let b_writer = b.cloud_identity().unwrap().0;
    cb.refresh(&b_writer, cloud.now(), None, true).unwrap();
    assert_eq!(cb.work, BTreeSet::from([COLLECTIONS]));
    assert!(remote_texts(&b).contains("belongs to the renamed collection"));
}

#[test]
fn a_failed_automatic_download_does_not_block_the_next_item() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    let first = pdf(&a, &shared, b"short");
    let second = pdf(&a, &shared, b"a larger download");
    let first = a.cloud_item_uid(&first.id).unwrap().unwrap();
    let second = a.cloud_item_uid(&second.id).unwrap().unwrap();
    flush(&mut computer(a, &cloud, 1));

    let b = shelf(&dir.path().join("b"), 2);
    let mut cb = computer(b, &cloud, 2);
    cloud.file_fault(
        &format!("{BLOB}{:x}", Sha256::digest(b"short")),
        false,
        Fault::Fail,
    );
    flush(&mut cb);
    assert!(!cb.file_availability(&first).unwrap().unwrap().here);
    assert!(cb.file_availability(&second).unwrap().unwrap().here);
    assert_eq!(
        cb.item_backup_state(&first).unwrap(),
        Some(BackupState::Error)
    );
    cloud.advance(5);
    flush(&mut cb);
    assert!(cb.file_availability(&first).unwrap().unwrap().here);
    assert_eq!(
        cb.item_backup_state(&first).unwrap(),
        Some(BackupState::BackedUp)
    );
}

#[test]
fn disconnect_during_a_download_stops_the_pass_until_retry() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    let small = pdf(&a, &shared, b"short");
    let large = pdf(&a, &shared, b"longer download");
    let first = a.cloud_item_uid(&small.id).unwrap().unwrap();
    let second = a.cloud_item_uid(&large.id).unwrap().unwrap();
    flush(&mut computer(a, &cloud, 1));
    let b = shelf(&dir.path().join("b"), 2);
    let mut engine = computer(b, &cloud, 2);
    cloud.file_fault(
        &format!("{BLOB}{:x}", Sha256::digest(b"short")),
        false,
        Fault::ReadNetworkDown,
    );
    assert!(flush(&mut engine).error);
    for uid in [&first, &second] {
        assert!(!engine.file_availability(uid).unwrap().unwrap().here);
    }
    cloud.advance(5);
    engine.tick(Tick::default()).unwrap();
    engine.file_handle().wait_idle();
    assert!(!engine.status().error);
    for uid in [&first, &second] {
        assert!(engine.file_availability(uid).unwrap().unwrap().here);
    }
}

#[test]
fn file_quota_reserves_space_for_state_and_retries_when_space_returns() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    cloud.quota(Some(GIB));
    let shelf = shelf(dir.path(), 1);
    let cat = cat(&shelf, "Shared");
    let file = pdf(&shelf, &cat, b"blocked by the reserve");
    let uid = shelf.cloud_item_uid(&file.id).unwrap().unwrap();
    let mut engine = computer(shelf.clone(), &cloud, 1);
    engine.set_limits(Limits::default());
    let blocked = flush(&mut engine);
    assert_eq!(blocked.over_limit, 1);
    assert_eq!(blocked.file_problem, Some(io::ErrorKind::StorageFull));
    assert_eq!(
        engine.item_backup_state(&uid).unwrap(),
        Some(BackupState::OverLimit)
    );
    assert!(cloud.keys().iter().all(|key| !key.starts_with(BLOB)));
    note(&shelf, &cat, "text fits in the reserve");
    flush(&mut engine);
    assert!(cloud_text(&cloud).contains("text fits in the reserve"));

    cloud.quota(Some(GIB + MIB));
    cloud.advance(5);
    engine.tick(Tick::default()).unwrap();
    engine.file_handle().wait_idle();
    assert_eq!(
        engine.item_backup_state(&uid).unwrap(),
        Some(BackupState::BackedUp)
    );
}

#[test]
fn four_foreground_downloads_start_while_a_background_download_is_blocked() {
    use std::{
        sync::{mpsc, Condvar, Mutex},
        time::Duration,
    };

    struct HoldDownloads {
        background: String,
        started: mpsc::Sender<String>,
        released: Mutex<(bool, bool)>,
        gate: Condvar,
    }

    impl LanFiles for HoldDownloads {
        fn fetch(
            &self,
            item: &cloudwind_shelf_core::sqlite::LibraryPending,
            _: &dyn Fn() -> bool,
        ) -> io::Result<bool> {
            let background = item.uid == self.background;
            self.started.send(item.uid.clone()).unwrap();
            let (_released, timeout) = self
                .gate
                .wait_timeout_while(
                    self.released.lock().unwrap(),
                    Duration::from_secs(10),
                    |(foreground, background_released)| {
                        if background {
                            !*background_released
                        } else {
                            !*foreground
                        }
                    },
                )
                .unwrap();
            assert!(!timeout.timed_out(), "download gate timed out");
            Ok(false)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let shared = cat(&a, "Shared");
    let background = pdf(&a, &shared, b"1");
    let background = a.cloud_item_uid(&background.id).unwrap().unwrap();
    let foreground: Vec<_> = (0..5)
        .map(|i| {
            let file = pdf(&a, &shared, format!("foreground {i}").as_bytes());
            a.cloud_item_uid(&file.id).unwrap().unwrap()
        })
        .collect();
    flush(&mut computer(a, &cloud, 1));
    let b = shelf(&dir.path().join("b"), 2);
    let mut engine = computer(b, &cloud, 2);
    let handle = engine.file_handle();
    let (started, waiting) = mpsc::channel();
    let lan = Arc::new(HoldDownloads {
        background: background.clone(),
        started,
        released: Mutex::new((false, false)),
        gate: Condvar::new(),
    });
    handle.set_lan_files(Some(lan.clone()));
    engine.tick(Tick::default()).unwrap();
    let timeout = Duration::from_secs(5);
    assert_eq!(waiting.recv_timeout(timeout).unwrap(), background);
    let ticket = handle.fetch_now(foreground.clone());
    // Thread arrival order is independent of queue order.
    let started = (0..4)
        .map(|_| waiting.recv_timeout(timeout).unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(started, foreground[..4].iter().cloned().collect());
    assert!(waiting.try_recv().is_err());
    lan.released.lock().unwrap().0 = true;
    lan.gate.notify_all();
    assert_eq!(waiting.recv_timeout(timeout).unwrap(), foreground[4]);
    let until = std::time::Instant::now() + timeout;
    while !ticket.finished() {
        assert!(
            std::time::Instant::now() < until,
            "foreground waited for background"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(ticket.all_here());
    lan.released.lock().unwrap().1 = true;
    lan.gate.notify_all();
    handle.wait_idle();
}

#[test]
fn a_selected_file_does_not_wait_for_downloads_ahead_of_need() {
    use cloudwind_shelf_core::sqlite::LibraryPending;
    use std::sync::Mutex;

    struct Lan {
        wanted: Mutex<String>,
        open: std::sync::atomic::AtomicBool,
        started: std::sync::atomic::AtomicUsize,
    }
    impl LanFiles for Lan {
        fn fetch(&self, item: &LibraryPending, _: &dyn Fn() -> bool) -> io::Result<bool> {
            use std::sync::atomic::Ordering::Relaxed;
            if *self.wanted.lock().unwrap() != item.uid {
                self.started.fetch_add(1, Relaxed);
                while !self.open.load(Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            Ok(false)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let files = cat(&a, "Files");
    for n in 0..6 {
        pdf(&a, &files, format!("file {n}").as_bytes());
    }
    flush(&mut computer(a, &cloud, 1));
    let mut cb = computer(b.clone(), &cloud, 2);
    cb.set_limits(Limits {
        automatic_download_bytes: 0,
        ..Limits::default()
    });
    flush(&mut cb);
    let mut uids = Vec::new();
    while let Some(row) = b
        .cloud_next_record(1, uids.last().map_or("", String::as_str))
        .unwrap()
    {
        uids.push(row.uid);
    }
    let wanted = uids.last().unwrap().clone();
    let lan = Arc::new(Lan {
        wanted: Mutex::new(wanted.clone()),
        open: Default::default(),
        started: Default::default(),
    });
    cb.set_lan_files(Some(lan.clone()));
    let handle = cb.file_handle();
    ItemFiles::prefetch(&handle, uids);
    let ticket = handle.fetch_now([wanted]);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !ticket.finished() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let started = lan.started.load(std::sync::atomic::Ordering::Relaxed);
    lan.open.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(ticket.all_here());
    assert!(started <= 2);
    handle.wait_idle();
}

// What the computers send when collection switches are in play (send cases a-e). LAN is
// `library_changes`, the hub is `hub_take_records`, Drive is the published shards.

fn hub_sent(store: &SqliteStore) -> BTreeMap<String, cloudwind_shelf_core::sqlite::LibraryItem> {
    let mut result = BTreeMap::new();
    store
        .hub_take_records(|record| {
            if let CloudRecord::Item(item) = record {
                result.insert(item.uid.clone(), *item);
            }
            true
        })
        .unwrap();
    result
}

fn lan_sent(
    store: &SqliteStore,
    since: Option<&str>,
) -> BTreeMap<String, cloudwind_shelf_core::sqlite::LibraryItem> {
    let page = store.library_changes(since, 500).unwrap();
    assert!(!page.more);
    page.items
        .into_iter()
        .map(|item| (item.uid.clone(), item))
        .collect()
}

fn bare(item: &cloudwind_shelf_core::sqlite::LibraryItem) -> bool {
    item.content.is_none()
        && item.title.is_none()
        && item.memberships.is_empty()
        && item.keys.is_empty()
}

fn texts_in(store: &SqliteStore, name: &str) -> BTreeSet<String> {
    let category = store
        .categories()
        .into_iter()
        .find(|category| category.name == name)
        .unwrap()
        .id;
    store
        .list(&cloudwind_shelf_core::Query::Category(category), 100, 0)
        .into_iter()
        .filter_map(|item| match item.payload {
            cloudwind_shelf_core::Payload::Text(text) => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn send_a_deletes_and_protections_in_a_collection_backed_up_nowhere_reach_drive_and_the_hub() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let recipes = cat(&a, "Recipes");
    let deleted = note(&a, &recipes, "delete marker");
    let protected = note(&a, &recipes, "protect marker");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    assert!(remote_texts(&b).contains("delete marker"));
    a.set_category_cloud(&recipes, false).unwrap();
    flush(&mut ca);
    a.hub_capture(true).unwrap();

    a.delete(&deleted.id).unwrap();
    a.protect_existing_item(&protected.id).unwrap();
    let later = note(&a, &recipes, "added later");
    a.protect_existing_item(&later.id).unwrap();
    let hub = hub_sent(&a);
    assert!(bare(&hub[&deleted.id.0]) && hub[&deleted.id.0].deleted.as_ref().unwrap().v);
    assert!(!hub.contains_key(&protected.id.0));

    flush(&mut ca);
    cloud.advance(31 * 24 * 60 * 60);
    flush(&mut ca);
    let rows = drive_items(&cloud);
    assert!(bare(&rows[&deleted.id.0]) && rows[&deleted.id.0].deleted.as_ref().unwrap().v);
    // It was backed up before, so the encrypted form replaces what Drive has of it.
    let there = rows[&protected.id.0].content.as_ref().unwrap();
    assert_eq!(there.v.kind, "locked");
    assert!(!rows.contains_key(&later.id.0));
    let dump = cloud_text(&cloud);
    assert!(!dump.contains("delete marker") && !dump.contains("protect marker"));
    assert_eq!(one_file_per_shard(&cloud), Ok(()));
    flush(&mut cb);
    assert!(!remote_texts(&b).contains("delete marker"));
    assert!(!remote_texts(&b).contains("protect marker"));
    let there = b
        .list(&cloudwind_shelf_core::Query::All, 100, 0)
        .into_iter()
        .find(|item| item.secret_concealed)
        .unwrap();
    assert_eq!(
        b.unseal_secret(&there.id).unwrap().as_deref(),
        Some("protect marker")
    );
}

#[test]
fn secrets_and_locked_collections_open_on_a_device_that_only_has_drive() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let (work, keys) = (cat(&a, "Work"), cat(&a, "Keys"));
    let secret = note(&a, &work, "secret marker");
    let file = pdf(&a, &work, b"file marker");
    for id in [&secret.id, &file.id] {
        a.protect_existing_item(id).unwrap();
    }
    note(&a, &keys, "locked marker");
    a.set_category_locked(&keys, true).unwrap();
    a.settle_collection(&keys).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    flush(&mut cb);
    assert!(!cloud_text(&cloud).contains("marker"));
    let items = b.list(&cloudwind_shelf_core::Query::All, 100, 0);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item.secret_concealed));
    let mut open: Vec<_> = items
        .iter()
        .map(|item| {
            let open = b.unseal_protected_payload(&item.id).unwrap().unwrap();
            if open.is_file() {
                let copy = b.decrypt_protected_file(&item.id, dir.path()).unwrap();
                std::fs::read_to_string(copy).unwrap()
            } else {
                open.text.clone()
            }
        })
        .collect();
    open.sort();
    assert_eq!(open, ["file marker", "secret marker"]);
    let (locked, unreadable) = b.open_locked_items().unwrap();
    assert_eq!((locked.len(), unreadable), (1, 0));
    let envelope = locked[0].envelope.as_ref().unwrap();
    assert_eq!(envelope.text.as_deref(), Some("locked marker"));
}

#[test]
fn send_b_a_delete_in_a_private_collection_that_was_shared_reaches_drive_and_the_hub_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let work = cat(&a, "Work");
    let gone = note(&a, &work, "deleted while private");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    lan(&a, &b, "a");
    a.set_category_shared(&work, false).unwrap();
    a.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    flush(&mut ca);
    a.hub_capture(true).unwrap();
    let since = b.library_cursor("a").unwrap();

    a.delete(&gone.id).unwrap();
    let hub = hub_sent(&a);
    assert!(bare(&hub[&gone.id.0]) && hub[&gone.id.0].deleted.as_ref().unwrap().v);
    // The network keeps the private rule until sync is turned back on.
    assert!(!lan_sent(&a, since.as_deref()).contains_key(&gone.id.0));
    flush(&mut ca);
    let rows = drive_items(&cloud);
    assert!(bare(&rows[&gone.id.0]) && rows[&gone.id.0].deleted.as_ref().unwrap().v);
    assert!(!cloud_text(&cloud).contains("deleted while private"));

    a.set_category_shared(&work, true).unwrap();
    flush(&mut ca);
    lan(&a, &b, "a");
    assert!(!texts_in(&b, "Work").contains("deleted while private"));
}

#[test]
fn send_c_leaving_the_last_backed_up_collection_sends_only_the_removal() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let kept = cat(&a, "Backed up");
    let offline = cat(&a, "Not backed up");
    let private = cat(&a, "Private");
    let to_offline = note(&a, &kept, "moves to not backed up");
    let to_private = note(&a, &kept, "moves to private");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    let kept_uid = drive_items(&cloud)[&to_offline.id.0]
        .memberships
        .keys()
        .next()
        .unwrap()
        .clone();
    a.set_category_cloud(&offline, false).unwrap();
    a.set_category_shared(&private, false).unwrap();
    flush(&mut ca);
    a.hub_capture(true).unwrap();
    let since = a.library_tip().unwrap();

    a.set_category(&to_offline.id, Some(offline.clone()))
        .unwrap();
    a.set_category(&to_private.id, Some(private.clone()))
        .unwrap();
    let hub = hub_sent(&a);
    flush(&mut ca);
    let rows = drive_items(&cloud);
    for sent in [&hub, &rows] {
        for item in [&to_offline, &to_private] {
            let record = &sent[&item.id.0];
            assert!(record.content.is_none() && record.title.is_none());
            assert_eq!(record.memberships.len(), 1);
            assert!(!record.memberships[&kept_uid].v);
        }
    }
    assert!(!cloud_text(&cloud).contains("moves to"));
    // On the network a not-backed-up collection is still shared; a private one is not.
    let lan = lan_sent(&a, Some(&since));
    assert_eq!(lan[&to_offline.id.0].memberships.len(), 3);
    assert!(lan[&to_offline.id.0].content.is_some());
    let record = &lan[&to_private.id.0];
    assert!(record.content.is_some());
    assert_eq!(record.memberships.len(), 2);
    assert!(record.memberships["all"].v);
    assert!(!record.memberships[&kept_uid].v);
}

#[test]
fn send_d_a_republished_mixed_item_drops_its_old_membership_from_drive() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let on = cat(&a, "On");
    let off = cat(&a, "Off");
    let mixed = note(&a, &on, "mixed item");
    a.add_category(&mixed.id, &off).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    assert_eq!(drive_items(&cloud)[&mixed.id.0].memberships.len(), 2);
    a.hub_capture(true).unwrap();
    a.set_category_cloud(&off, false).unwrap();
    a.set_favorite(&mixed.id, true).unwrap();
    let hub = hub_sent(&a);
    assert_eq!(hub[&mixed.id.0].memberships.len(), 1);
    flush(&mut ca);
    cloud.advance(31 * 24 * 60 * 60);
    flush(&mut ca);
    assert_eq!(one_file_per_shard(&cloud), Ok(()));
    let row = &drive_items(&cloud)[&mixed.id.0];
    assert_eq!(row.memberships.len(), 1);
    assert!(row.favorite.as_ref().unwrap().v);
    let fresh = shelf(&dir.path().join("fresh"), 3);
    flush(&mut computer(fresh.clone(), &cloud, 3));
    assert_eq!(
        texts_in(&fresh, "On"),
        BTreeSet::from(["mixed item".to_owned()])
    );
    assert!(texts_in(&fresh, "Off").is_empty());
}

#[test]
fn send_e_a_private_collection_edited_then_shared_again_reads_again_before_it_restamps() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let work = cat(&a, "Work");
    let deleted = note(&a, &work, "deleted while private");
    let moved = note(&a, &work, "moved out while private");
    note(&a, &work, "removed elsewhere");
    note(&a, &work, "stays");
    lan(&a, &b, "a");
    lan(&b, &a, "b");
    a.set_category_shared(&work, false).unwrap();
    a.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    b.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    let since = b.library_cursor("a").unwrap();
    a.delete(&deleted.id).unwrap();
    a.set_category(&moved.id, None).unwrap();
    a.update_category(&work, Some("Work (renamed here)"), None)
        .unwrap();
    // Elsewhere, meanwhile: one item leaves, one arrives, and the collection is renamed.
    let b_work = b
        .categories()
        .into_iter()
        .find(|category| category.name == "Work")
        .unwrap()
        .id;
    let removed = b
        .list(
            &cloudwind_shelf_core::Query::Category(b_work.clone()),
            100,
            0,
        )
        .into_iter()
        .find(|item| {
            item.payload == cloudwind_shelf_core::Payload::Text("removed elsewhere".into())
        })
        .unwrap();
    b.remove_category(&removed.id, &b_work).unwrap();
    note(&b, &b_work, "added elsewhere");
    b.update_category(&b_work, Some("Work (renamed elsewhere)"), None)
        .unwrap();
    // Nothing of the private collection went out on the network.
    assert!(lan_sent(&a, since.as_deref()).is_empty());

    a.set_category_shared(&work, true).unwrap();
    // The restamp waits for the full read from the other computer.
    lan(&b, &a, "b");
    lan(&a, &b, "a");
    for store in [&a, &b] {
        assert_eq!(
            texts_in(store, "Work (renamed elsewhere)"),
            BTreeSet::from(["stays".to_owned(), "added elsewhere".to_owned()])
        );
    }
}

#[test]
fn all_only_drive_state_waits_for_five_minute_batches() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let cloud = Fake::default();
    let mut engine = computer(a.clone(), &cloud, 1);
    let add = |text: &str| {
        a.insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            ),
            false,
        )
        .unwrap()
        .0
        .id
    };
    let first = add("first");
    flush(&mut engine);
    assert!(drive_items(&cloud).is_empty());
    a.set_category_cloud(&CategoryId("all".into()), true)
        .unwrap();
    flush(&mut engine);
    add("second");
    cloud.advance(299);
    flush(&mut engine);
    assert!(drive_items(&cloud).is_empty());
    cloud.advance(1);
    flush(&mut engine);
    assert_eq!(drive_items(&cloud).len(), 2);
    add("third");
    flush(&mut engine);
    cloud.advance(299);
    flush(&mut engine);
    assert_eq!(drive_items(&cloud).len(), 2);
    cloud.advance(1);
    flush(&mut engine);
    assert_eq!(drive_items(&cloud).len(), 3);
    a.delete(&first).unwrap();
    flush(&mut engine);
    cloud.advance(299);
    flush(&mut engine);
    assert!(drive_items(&cloud)[&first.0].content.is_some());
    cloud.advance(1);
    flush(&mut engine);
    let deleted = &drive_items(&cloud)[&first.0];
    assert!(deleted.content.is_none());
    assert!(deleted.deleted.as_ref().unwrap().v);
}

#[test]
fn remove_it_from_drive_takes_the_collection_out_of_drive_and_the_hub_but_not_devices() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    a.hub_capture(true).unwrap();
    let wifi = cat(&a, "Wi-Fi");
    let backup = cat(&a, "Backup");
    let only = note(&a, &wifi, "only in wifi");
    let mixed = note(&a, &backup, "mixed");
    a.add_category(&mixed.id, &wifi).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    hub::tests::deliver_records(&a, &b, true);
    assert!(cloud_text(&cloud).contains("Wi-Fi"));
    assert!(drive_items(&cloud).contains_key(&only.id.0));

    a.set_category_backup(&wifi, false, true).unwrap();
    flush(&mut ca);
    cloud.advance(31 * 24 * 60 * 60);
    flush(&mut ca);
    // Drive keeps no name, no item only in it and no membership in it.
    assert_eq!(one_file_per_shard(&cloud), Ok(()));
    let text = cloud_text(&cloud);
    assert!(!text.contains("Wi-Fi"));
    assert!(!text.contains("only in wifi"));
    let rows = drive_items(&cloud);
    assert!(!rows.contains_key(&only.id.0));
    assert_eq!(rows[&mixed.id.0].memberships.len(), 1);

    // The hub carries the change; the other device keeps the collection and its items.
    hub::tests::deliver_records(&a, &b, true);
    let b_wifi = b
        .sync_categories()
        .into_iter()
        .find(|c| c.name == "Wi-Fi")
        .unwrap();
    assert!(!b_wifi.cloud);
    assert!(!b.cloud_removed_collections().unwrap().is_empty());
    assert!(remote_texts(&b).contains("only in wifi"));
    // This device keeps everything too.
    assert!(a.sync_categories().iter().any(|c| c.name == "Wi-Fi"));
}

#[test]
fn removing_a_previously_kept_collection_cleans_unchanged_shards() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let cloud = Fake::default();
    let category = cat(&a, "Saved");
    let item = note(&a, &category, "keep on this computer");
    let mut engine = computer(a.clone(), &cloud, 1);
    flush(&mut engine);

    a.set_category_backup(&category, false, false).unwrap();
    flush(&mut engine);
    assert!(drive_items(&cloud).contains_key(&item.id.0));

    // Both actions happen between Drive passes. The item is withheld at both
    // passes, but the second choice must remove its previously kept payload.
    a.set_category_backup(&category, true, false).unwrap();
    a.set_category_backup(&category, false, true).unwrap();
    flush(&mut engine);
    assert!(!drive_items(&cloud).contains_key(&item.id.0));
    assert!(a.get(&item.id).is_some());

    let uploads = cloud.uploads();
    flush(&mut engine);
    assert_eq!(cloud.uploads(), uploads);
}

#[test]
fn a_finished_removal_is_not_looked_for_at_every_start() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let cloud = Fake::default();
    let (kept, removed) = (cat(&a, "Kept"), cat(&a, "Removed"));
    for i in 0..10 {
        note(&a, &kept, &format!("stays {i}"));
    }
    let item = note(&a, &removed, "leaves");
    let in_drive = || drive_items(&cloud).contains_key(&item.id.0);
    // The first pass after a start.
    let start = || {
        let reads = cloud.offsets().len();
        flush(&mut computer(a.clone(), &cloud, 1));
        cloud.offsets().len() - reads
    };
    start();
    a.set_category_backup(&removed, false, true).unwrap();
    assert!(start() > 0);
    assert!(!in_drive());
    // It may read its own new files once.
    start();
    assert_eq!(start(), 0);
    // Removed once more after it was back, and after what was there had been kept.
    a.set_category_backup(&removed, true, false).unwrap();
    start();
    assert!(in_drive());
    a.set_category_backup(&removed, false, false).unwrap();
    start();
    assert!(in_drive());
    a.set_category_backup(&removed, true, false).unwrap();
    a.set_category_backup(&removed, false, true).unwrap();
    start();
    assert!(!in_drive());
    start();
    assert_eq!(start(), 0);
}

#[test]
fn the_whole_list_does_not_read_everything_again() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    for i in 0..60 {
        note(&a, &shared, &format!("note {i}"));
    }
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    // How much B reads when the file with this text is away the first times, or when its place
    // in the changes is lost, as after a program was killed in the middle.
    let mut reads = |text: &str, away: usize, lost: bool| {
        let before = cloud.keys();
        note(&a, &shared, text);
        flush(&mut ca);
        let new = cloud
            .keys()
            .into_iter()
            .find(|key| StateKey::parse(key).is_some() && !before.contains(key))
            .unwrap();
        for _ in 0..away {
            cloud.file_fault(&new, false, Fault::Missing);
        }
        if lost {
            b.cloud_checkpoint("lost").unwrap();
        }
        let before = cloud.offsets().len();
        flush(&mut cb);
        assert!(remote_texts(&b).contains(text));
        cloud.offsets().len() - before
    };
    assert!(reads("replaced meanwhile", 1, false) < 5);
    assert!(reads("replaced twice", 2, false) < 5);
    assert!(reads("place lost", 0, true) < 5);

    // What is gone from the list is still noticed.
    let last = a.list(&cloudwind_shelf_core::Query::Category(shared.clone()), 1, 0).remove(0);
    let text = last.payload.as_text().unwrap().to_owned();
    assert!(remote_texts(&b).contains(&text));
    a.delete(&last.id).unwrap();
    flush(&mut ca);
    b.cloud_checkpoint("lost").unwrap();
    flush(&mut cb);
    assert!(!remote_texts(&b).contains(&text));
    let known = b.cloud_inventory_known().unwrap().0;
    assert_eq!(known, cloud.keys().into_iter().filter(|key| StateKey::parse(key).is_some() || blob_key(key)).collect());
}

#[test]
fn a_start_with_much_to_merge_reads_the_files_together() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    for i in 0..60 {
        note(&a, &shared, &format!("note {i}"));
    }
    flush(&mut computer(a, &cloud, 1));
    flush(&mut computer(b.clone(), &cloud, 2));
    // The program was closed before it had merged what it knew of.
    for bucket in 0..=COLLECTIONS {
        b.cloud_mark_rebuild(bucket).unwrap();
    }
    let mut again = computer(b, &cloud, 2);
    let before = cloud.offsets().len();
    cloud.slow_downloads(std::time::Duration::from_millis(20));
    flush(&mut again);
    let reads = cloud.offsets().len() - before;
    let alone = cloud.downloads_alone();
    assert!(reads > 12, "{reads}");
    assert!(alone * 4 < reads, "{alone} of {reads} one at a time");
}

#[test]
fn a_merge_cut_off_goes_on_after_a_start_from_the_same_place() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    let gone = note(&a, &shared, "deleted meanwhile");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    flush(&mut computer(b.clone(), &cloud, 2));
    let before = b.cloud_identity().unwrap().1.unwrap();

    a.delete(&gone.id).unwrap();
    for i in 0..20 {
        note(&a, &shared, &format!("note {i}"));
    }
    flush(&mut ca);
    for key in cloud.keys() {
        if StateKey::parse(&key).is_some() {
            cloud.file_fault(&key, false, Fault::NetworkDown);
            cloud.file_fault(&key, false, Fault::NetworkDown);
        }
    }
    let mut engine = computer(b.clone(), &cloud, 2);
    assert!(engine.tick(Tick::default()).is_err());
    drop(engine);
    let place = b.cloud_identity().unwrap().1.unwrap();
    assert_ne!(place, before);
    assert!(!b.cloud_rebuild_buckets().unwrap().is_empty());

    let mut again = computer(b.clone(), &cloud, 2);
    while again.tick(Tick::default()).is_err() {}
    let here = remote_texts(&b);
    assert!((0..20).all(|i| here.contains(&format!("note {i}"))), "{here:?}");
    assert!(!here.contains("deleted meanwhile"));
    assert!(b.cloud_rebuild_buckets().unwrap().is_empty());
}

#[test]
fn a_file_known_from_a_device_nearby_does_not_wait_for_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    note(&a, &shared, "first");
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);
    flush(&mut computer(b.clone(), &cloud, 2));
    let file = pdf(&a, &shared, b"made while B was off");
    let uid = a.cloud_item_uid(&file.id).unwrap().unwrap();
    flush(&mut ca);
    let page = a.library_changes(None, 500).unwrap();
    b.apply_library_page("pc-1", &page).unwrap();
    let item = b.cloud_pending_item(&uid).unwrap().unwrap();
    assert!(!b.cloud_file_here(&item).unwrap());

    // Nothing that has to be merged can be read at the moment.
    for key in cloud.keys() {
        if StateKey::parse(&key).is_some() {
            for _ in 0..20 {
                cloud.file_fault(&key, false, Fault::Fail);
            }
        }
    }
    for bucket in 0..=COLLECTIONS {
        b.cloud_mark_rebuild(bucket).unwrap();
    }
    let mut engine = computer(b.clone(), &cloud, 2);
    assert!(engine.tick(Tick::default()).is_err());
    engine.file_handle().wait_idle();
    assert!(b.cloud_file_here(&item).unwrap());
}

#[test]
fn a_waiting_file_does_not_wait_for_changes_to_be_sent() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let shared = cat(&a, "Shared");
    let file = pdf(&a, &shared, b"made while B was off");
    let uid = a.cloud_item_uid(&file.id).unwrap().unwrap();
    flush(&mut computer(a, &cloud, 1));
    note(&b, &cat(&b, "Own"), "made on B");
    let mut engine = computer(b.clone(), &cloud, 2);
    cloud.next_put_fault(Fault::NetworkDown);
    assert!(engine
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .is_err());
    engine.file_handle().wait_idle();
    let item = b.cloud_pending_item(&uid).unwrap().unwrap();
    assert!(b.cloud_file_here(&item).unwrap());
}

#[test]
fn removing_all_from_drive_keeps_items_that_other_collections_back_up() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let all = CategoryId("all".into());
    let add = |text: &str| {
        a.insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(None),
                cloudwind_shelf_core::now_secs(),
            ),
            false,
        )
        .unwrap()
        .0
        .id
    };
    let loose = add("only in all");
    let wifi = cat(&a, "Wi-Fi");
    let filed = note(&a, &wifi, "filed");
    a.set_category_cloud(&all, true).unwrap();
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    cloud.advance(301);
    flush(&mut ca);
    flush(&mut cb);
    assert!(drive_items(&cloud).contains_key(&loose.0));
    assert!(remote_texts(&b).contains("only in all"));

    a.set_category_backup(&all, false, true).unwrap();
    for _ in 0..3 {
        flush(&mut ca);
        cloud.advance(301);
        flush(&mut cb);
        cloud.advance(301);
    }
    cloud.advance(31 * 24 * 60 * 60);
    flush(&mut ca);
    flush(&mut cb);
    let rows = drive_items(&cloud);
    assert!(!rows.contains_key(&loose.0));
    assert_eq!(rows[&filed.id.0].memberships.len(), 1);
    assert!(!cloud_text(&cloud).contains("only in all"));
    assert_eq!(b.category_cloud(&all), Some(false));
    // Nothing is deleted on either device.
    assert!(a.get(&loose).is_some());
    assert!(remote_texts(&b).contains("only in all"));
}

#[test]
fn removing_a_collection_from_drive_reaches_a_device_that_keeps_it_private() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let wifi = cat(&a, "Wi-Fi");
    note(&a, &wifi, "guest password");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    a.set_category_shared(&wifi, false).unwrap();
    a.update_category(&wifi, Some("Only here"), None).unwrap();
    flush(&mut ca);
    assert!(cloud_text(&cloud).contains("guest password"));

    let on_b = b.sync_categories()[0].id.clone();
    b.set_category_backup(&on_b, false, true).unwrap();
    for _ in 0..3 {
        flush(&mut cb);
        cloud.advance(301);
        flush(&mut ca);
        cloud.advance(301);
    }
    let text = cloud_text(&cloud);
    assert!(!text.contains("guest password") && !text.contains("Wi-Fi"));
    // The collection stays private, whole and under its own name here.
    assert_eq!(a.category_shared(&wifi), Some(false));
    assert_eq!(a.sync_category(&wifi).unwrap().name, "Only here");
    assert!(remote_texts(&a).contains("guest password"));
    assert_eq!(b.sync_categories()[0].name, "Wi-Fi");
}

#[test]
fn a_collection_edit_does_not_wait_for_the_batch_of_all() {
    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let cloud = Fake::default();
    a.set_category_cloud(&CategoryId("all".into()), true)
        .unwrap();
    let wifi = cat(&a, "Wi-Fi");
    let filed = note(&a, &wifi, "filed");
    let mut engine = computer(a.clone(), &cloud, 1);
    flush(&mut engine);
    // Something only in All, in the same shard as the filed item.
    for n in 0.. {
        let id = a
            .insert_with_status(
                NewItem::from_text(
                    Lane::Clipboard,
                    format!("only in all {n}"),
                    Origin::pc(None),
                    cloudwind_shelf_core::now_secs(),
                ),
                false,
            )
            .unwrap()
            .0
            .id;
        if item_bucket(&id.0) == item_bucket(&filed.id.0) {
            break;
        }
        a.delete(&id).unwrap();
    }
    flush(&mut engine);
    a.set_favorite(&filed.id, true).unwrap();
    flush(&mut engine);
    assert!(
        drive_items(&cloud)[&filed.id.0]
            .favorite
            .as_ref()
            .unwrap()
            .v
    );
}

#[test]
fn remove_it_from_drive_drops_rows_that_were_previously_kept() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let work = cat(&a, "Work");
    let item = note(&a, &work, "kept then removed");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    assert!(drive_items(&cloud).contains_key(&item.id.0));

    // Turn backup off with "Keep what's in Drive" first: item stays as a kept row in A's shard.
    a.set_category_backup(&work, false, false).unwrap();
    flush(&mut ca);
    flush(&mut cb);
    assert!(drive_items(&cloud).contains_key(&item.id.0));
    assert!(cloud_text(&cloud).contains("kept then removed"));

    // Later, another device turns backup on and then off with "Remove it from Drive" before A syncs.
    let b_work = b
        .categories()
        .into_iter()
        .find(|c| c.name == "Work")
        .unwrap()
        .id;
    b.set_category_backup(&b_work, true, false).unwrap();
    b.set_category_backup(&b_work, false, true).unwrap();
    flush(&mut cb);
    flush(&mut ca);

    assert_eq!(one_file_per_shard(&cloud), Ok(()));
    assert!(
        !drive_items(&cloud).contains_key(&item.id.0),
        "previously kept row must leave A's Drive shard once Remove it from Drive arrives"
    );
    assert!(!cloud_text(&cloud).contains("kept then removed"));
    assert!(a.get(&item.id).is_some());
}

#[test]
fn large_initial_file_upload_reports_live_progress_and_survives_interruption() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    #[derive(Clone)]
    struct GatedStore {
        inner: Fake,
        fail_after: usize,
        blob_puts: Arc<AtomicUsize>,
        allow_continue: Arc<AtomicBool>,
        blocked_tx: Arc<std::sync::Mutex<Option<mpsc::Sender<()>>>>,
        release_rx: Arc<std::sync::Mutex<Option<mpsc::Receiver<()>>>>,
        fail_next: Arc<AtomicBool>,
    }

    impl ObjectStore for GatedStore {
        fn put(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            self.inner.put(key, upload)
        }
        fn put_new(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            if key.starts_with(BLOB) {
                let n = self.blob_puts.fetch_add(1, Ordering::AcqRel);
                if n >= self.fail_after && !self.allow_continue.load(Ordering::Acquire) {
                    if let Some(tx) = self.blocked_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.release_rx.lock().unwrap().take() {
                        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                    }
                    if self.fail_next.load(Ordering::Acquire) {
                        self.blob_puts.fetch_sub(1, Ordering::AcqRel);
                        return Err(io::Error::from(io::ErrorKind::NetworkDown));
                    }
                }
            }
            self.inner.put_new(key, upload)
        }
        fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
            self.inner.get(key, offset)
        }
        fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
            self.inner.list(prefix)
        }
        fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
            self.inner.changed(token)
        }
        fn delete(&self, key: &str) -> io::Result<()> {
            self.inner.delete(key)
        }
        fn usage(&self) -> io::Result<Usage> {
            self.inner.usage()
        }
        fn upload_parallelism(&self) -> usize {
            1
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let work = cat(&a, "Work");
    for i in 0..12u8 {
        let data = vec![i + 1; 4096 + (i as usize) * 512];
        pdf(&a, &work, &data);
    }

    let inner = Fake::default();
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let blob_puts = Arc::new(AtomicUsize::new(0));
    let allow_continue = Arc::new(AtomicBool::new(false));
    let fail_next = Arc::new(AtomicBool::new(true));
    let store = GatedStore {
        inner: inner.clone(),
        fail_after: 5,
        blob_puts: blob_puts.clone(),
        allow_continue: allow_continue.clone(),
        blocked_tx: Arc::new(std::sync::Mutex::new(Some(blocked_tx))),
        release_rx: Arc::new(std::sync::Mutex::new(Some(release_rx))),
        fail_next: fail_next.clone(),
    };
    let clock = inner.clone();
    let mut engine = Engine::new(
        a.clone(),
        store,
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        "pc-1".into(),
        Limits {
            reserve_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();

    engine
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    blocked_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();

    // While upload is actively in progress (5 files uploaded, 7 waiting), status must show live progress.
    let mid = engine.status();
    assert!(
        mid.backed_up >= 5 && mid.waiting >= 7,
        "expected live progress during initial file upload, got {mid:?}"
    );

    // Network drops halfway through. Status must still reflect the 5 uploaded and 7 remaining, not 0/0.
    release_tx.send(()).unwrap();
    engine.file_handle().wait_idle();
    let after_drop = engine.status();
    assert!(
        after_drop.backed_up >= 5 && after_drop.waiting >= 7,
        "expected preserved progress after mid-pass network loss, got {after_drop:?}"
    );

    // Network returns: resumes without re-uploading the 5 already-uploaded blobs.
    allow_continue.store(true, Ordering::Release);
    fail_next.store(false, Ordering::Release);
    inner.advance(10);
    engine
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    engine.file_handle().wait_idle();
    let done = engine.status();
    assert_eq!(done.backed_up, 12);
    assert_eq!(done.waiting, 0);
    assert_eq!(
        blob_puts.load(Ordering::Acquire),
        12,
        "each of the 12 blobs must be uploaded once across interruption"
    );
}

#[test]
fn mid_transfer_network_change_switches_between_lan_and_drive() {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct SwitchingLan {
        shelf: Arc<SqliteStore>,
        data: Arc<Vec<u8>>,
        available: Arc<AtomicBool>,
        epoch: Arc<AtomicU64>,
        attempts: Arc<AtomicUsize>,
        completed: Arc<AtomicBool>,
    }

    impl LanFiles for SwitchingLan {
        fn fetch(
            &self,
            item: &cloudwind_shelf_core::sqlite::LibraryPending,
            _allowed: &dyn Fn() -> bool,
        ) -> io::Result<bool> {
            self.attempts.fetch_add(1, Ordering::AcqRel);
            if !self.available.load(Ordering::Acquire) {
                return Ok(false);
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            let ok = self
                .shelf
                .library_complete(item, &mut cursor)
                .map_err(io::Error::other)?;
            if ok {
                self.completed.store(true, Ordering::Release);
            }
            Ok(ok)
        }

        fn epoch(&self) -> u64 {
            self.epoch.load(Ordering::Acquire)
        }
    }

    #[derive(Clone)]
    struct TrackingStore {
        inner: Fake,
        bytes_read: Arc<AtomicUsize>,
        offsets: Arc<std::sync::Mutex<Vec<u64>>>,
        trigger_after: usize,
        triggered: Arc<AtomicBool>,
        on_trigger: Arc<dyn Fn() + Send + Sync>,
    }

    impl ObjectStore for TrackingStore {
        fn put(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            self.inner.put(key, upload)
        }
        fn put_new(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            self.inner.put_new(key, upload)
        }
        fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
            let body = self.inner.get(key, offset)?;
            if !key.starts_with(BLOB) {
                return Ok(body);
            }
            self.offsets.lock().unwrap().push(offset);
            struct CountingReader {
                body: Box<dyn Read + Send>,
                bytes_read: Arc<AtomicUsize>,
                trigger_after: usize,
                triggered: Arc<AtomicBool>,
                on_trigger: Arc<dyn Fn() + Send + Sync>,
            }
            impl Read for CountingReader {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    if self.bytes_read.load(Ordering::Acquire) >= self.trigger_after
                        && !self.triggered.swap(true, Ordering::AcqRel)
                    {
                        (self.on_trigger)();
                        return Ok(0);
                    }
                    let n = self.body.read(buf)?;
                    if n > 0 {
                        self.bytes_read.fetch_add(n, Ordering::AcqRel);
                    }
                    Ok(n)
                }
            }
            Ok(Box::new(CountingReader {
                body,
                bytes_read: self.bytes_read.clone(),
                trigger_after: self.trigger_after,
                triggered: self.triggered.clone(),
                on_trigger: self.on_trigger.clone(),
            }))
        }
        fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
            self.inner.list(prefix)
        }
        fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
            self.inner.changed(token)
        }
        fn delete(&self, key: &str) -> io::Result<()> {
            self.inner.delete(key)
        }
        fn usage(&self) -> io::Result<Usage> {
            self.inner.usage()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let work = cat(&a, "Work");
    let data = Arc::new(vec![0x7c; 256 * 1024]);
    let item = pdf(&a, &work, &data);
    let mut ca = computer(a.clone(), &cloud, 1);
    flush(&mut ca);

    // Part 1: Drive -> LAN switch when a LAN peer joins mid-Drive-download.
    let b = shelf(&dir.path().join("b"), 2);
    let b_lan = Arc::new(SwitchingLan {
        shelf: b.clone(),
        data: data.clone(),
        available: Arc::new(AtomicBool::new(false)),
        epoch: Arc::new(AtomicU64::new(1)),
        attempts: Arc::new(AtomicUsize::new(0)),
        completed: Arc::new(AtomicBool::new(false)),
    });
    let b_drive_bytes = Arc::new(AtomicUsize::new(0));
    let on_trigger = {
        let lan = b_lan.clone();
        Arc::new(move || {
            lan.available.store(true, Ordering::Release);
            lan.epoch.fetch_add(1, Ordering::AcqRel);
        })
    };
    let b_store = TrackingStore {
        inner: cloud.clone(),
        bytes_read: b_drive_bytes.clone(),
        offsets: Arc::new(std::sync::Mutex::new(Vec::new())),
        trigger_after: 64 * 1024,
        triggered: Arc::new(AtomicBool::new(false)),
        on_trigger,
    };
    let clock = cloud.clone();
    let mut cb = Engine::new(
        b.clone(),
        b_store,
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        "pc-2".into(),
        Limits {
            reserve_bytes: 0,
            automatic_download_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    cb.set_lan_files(Some(b_lan.clone()));
    cb.tick(Tick {
        flush: true,
        ..Tick::default()
    })
    .unwrap();
    cb.file_handle().wait_idle();

    let ticket = cb.fetch_now([item.id.0.clone()]);
    cb.file_handle().wait_idle();
    assert!(ticket.all_here());
    assert!(
        b_lan.completed.load(Ordering::Acquire),
        "Drive download must switch to LAN once a LAN peer connects mid-transfer"
    );
    assert_eq!(
        b_drive_bytes.load(Ordering::Acquire),
        64 * 1024,
        "Drive download must stop right after the first 64 KiB chunk once LAN connects"
    );

    // Part 2: LAN peer appears mid-Drive-download without the file -> Drive resumes from .part offset without re-reading.
    let c = shelf(&dir.path().join("c"), 3);
    let c_lan = Arc::new(SwitchingLan {
        shelf: c.clone(),
        data: data.clone(),
        available: Arc::new(AtomicBool::new(false)),
        epoch: Arc::new(AtomicU64::new(1)),
        attempts: Arc::new(AtomicUsize::new(0)),
        completed: Arc::new(AtomicBool::new(false)),
    });
    let c_drive_bytes = Arc::new(AtomicUsize::new(0));
    let c_offsets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let on_trigger_c = {
        let lan = c_lan.clone();
        Arc::new(move || {
            // Peer joined without the file (available stays false), bumping epoch.
            lan.epoch.fetch_add(1, Ordering::AcqRel);
        })
    };
    let c_store = TrackingStore {
        inner: cloud.clone(),
        bytes_read: c_drive_bytes.clone(),
        offsets: c_offsets.clone(),
        trigger_after: 64 * 1024,
        triggered: Arc::new(AtomicBool::new(false)),
        on_trigger: on_trigger_c,
    };
    let clock = cloud.clone();
    let mut cc = Engine::new(
        c.clone(),
        c_store,
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        "pc-3".into(),
        Limits {
            reserve_bytes: 0,
            automatic_download_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    cc.set_lan_files(Some(c_lan.clone()));
    cc.tick(Tick {
        flush: true,
        ..Tick::default()
    })
    .unwrap();
    cc.file_handle().wait_idle();
    let ticket_c = cc.fetch_now([item.id.0.clone()]);
    cc.file_handle().wait_idle();
    assert!(ticket_c.all_here());
    assert!(c_lan.attempts.load(Ordering::Acquire) >= 2);
    assert_eq!(*c_offsets.lock().unwrap(), vec![0, 64 * 1024]);
    assert_eq!(
        c_drive_bytes.load(Ordering::Acquire),
        data.len(),
        "resumed Drive download must continue from partial offset without re-reading earlier bytes"
    );
}

fn lan_with_files(from: &SqliteStore, to: &SqliteStore, peer: &str) {
    lan(from, to, peer);
    let mut after = String::new();
    loop {
        let pending = to.library_pending(peer, &after, 64).unwrap();
        if pending.is_empty() {
            break;
        }
        for item in pending {
            if let Some(mut blob) = from
                .library_blob(&item.uid, &item.sha256, u64::MAX)
                .unwrap()
            {
                let _ = to.library_complete(&item, &mut blob.body).unwrap();
            }
            after = item.uid;
        }
    }
}

fn visible_library(
    store: &SqliteStore,
) -> (
    BTreeMap<String, bool>,
    BTreeMap<String, (BTreeSet<String>, bool, Option<String>, Option<String>)>,
) {
    let cats: BTreeMap<String, String> = store
        .sync_categories()
        .into_iter()
        .filter(|c| c.shared)
        .map(|c| (c.id.0.clone(), c.name))
        .collect();
    let cat_cloud: BTreeMap<String, bool> = store
        .sync_categories()
        .into_iter()
        .filter(|c| c.shared)
        .map(|c| (c.name, c.cloud))
        .collect();
    let mut items = BTreeMap::new();
    for item in store.list(&cloudwind_shelf_core::Query::All, 5000, 0) {
        let places: BTreeSet<String> = item
            .categories
            .iter()
            .filter_map(|id| cats.get(&id.0).cloned())
            .collect();
        let in_all = !item.hidden_from_history;
        if places.is_empty() && !in_all {
            continue;
        }
        if item.secret_concealed {
            continue;
        }
        let key = match &item.payload {
            cloudwind_shelf_core::Payload::Text(t)
            | cloudwind_shelf_core::Payload::Url(t)
            | cloudwind_shelf_core::Payload::Hex(t) => format!("text:{t}"),
            cloudwind_shelf_core::Payload::File { sha256, size, .. } => {
                format!("file:{}:{size}", sha256.as_deref().unwrap_or(""))
            }
            cloudwind_shelf_core::Payload::PendingFile { sha256, size, .. } => {
                format!("pending:{sha256}:{size}")
            }
        };
        let mut all_places = places;
        if in_all {
            all_places.insert("All".into());
        }
        items.insert(
            key,
            (
                all_places,
                item.favorite,
                item.custom_title.clone(),
                item.origin.device.clone().into(),
            ),
        );
    }
    (cat_cloud, items)
}

fn drive_blobs(cloud: &Fake) -> BTreeSet<String> {
    cloud
        .keys()
        .into_iter()
        .filter_map(|k| k.strip_prefix(BLOB).map(str::to_owned))
        .collect()
}

#[test]
fn wifi_paired_library_migration_to_google_converges_in_all_orders() {
    for (all_backup_on, simultaneous) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        let a = shelf(&dir.path().join("a"), 1);
        let b = shelf(&dir.path().join("b"), 2);
        let c = shelf(&dir.path().join("c"), 3);

        // Build a rich Wi-Fi-only library BEFORE anyone signs in to Google.
        let work = cat(&a, "Work");
        let recipes = cat(&a, "Recipes");
        let grain = cat(&a, "Grain");
        let private_a = cat(&a, "Secret Local");
        a.set_category_shared(&private_a, false).unwrap();
        let wifi_only = cat(&a, "Local Only Switch");
        a.set_category_cloud(&wifi_only, false).unwrap();
        let all_cat = CategoryId("all".into());
        a.set_category_cloud(&all_cat, all_backup_on).unwrap();

        let multi = note(&a, &work, "multi-place note");
        a.add_category(&multi.id, &recipes).unwrap();
        a.set_favorite(&multi.id, true).unwrap();
        a.update_item(&multi.id, None, Some(Some("Edited Title".into())))
            .unwrap();

        let to_delete = note(&a, &work, "deleted before signin");
        let file_data = b"shared pdf payload from wifi era";
        let file_item = pdf(&a, &work, file_data);
        let file_hash = match &file_item.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        let _priv_item = note(&a, &private_a, "private never in drive");
        let _wifi_item = note(&a, &wifi_only, "backup off before signin");
        let wifi_only_no_all = note(&a, &wifi_only, "only in backup-off never in all");
        a.set_hidden_from_history(&wifi_only_no_all.id, true)
            .unwrap();
        let _grain_item = note(&a, &grain, "grain dictation entry");
        let to_protect = note(&a, &work, "protected secret value");
        a.protect_existing_item(&to_protect.id).unwrap();
        let _all_only = a
            .insert_with_status(
                NewItem::from_text(
                    Lane::Clipboard,
                    "all-only clipboard clip",
                    Origin::pc(None),
                    cloudwind_shelf_core::now_secs(),
                ),
                false,
            )
            .unwrap()
            .0;

        // Sync over Wi-Fi across A, B, C before signing in.
        for _ in 0..2 {
            lan_with_files(&a, &b, "pc-1");
            lan_with_files(&b, &c, "pc-2");
            lan_with_files(&a, &c, "pc-1");
        }
        // Delete an item on B over Wi-Fi before anyone signs in.
        let b_del = b
            .list(&cloudwind_shelf_core::Query::All, 100, 0)
            .into_iter()
            .find(|i| i.payload.as_text() == Some("deleted before signin"))
            .unwrap();
        b.delete(&b_del.id).unwrap();
        lan_with_files(&b, &a, "pc-2");
        assert!(a.get(&to_delete.id).is_none());

        // C goes offline and keeps editing & adding while A and B sign in!
        let c_work = c
            .sync_categories()
            .into_iter()
            .find(|cat| cat.name == "Work")
            .unwrap()
            .id;
        let _c_offline_note = note(&c, &c_work, "added offline on C during signin");
        let c_multi = c
            .list(&cloudwind_shelf_core::Query::All, 100, 0)
            .into_iter()
            .find(|i| i.payload.as_text() == Some("multi-place note"))
            .unwrap();
        c.update_item(&c_multi.id, None, Some(Some("Offline C Title".into())))
            .unwrap();

        let mut ca = computer(a.clone(), &cloud, 1);
        let mut cb = computer(b.clone(), &cloud, 2);
        let mut cc = computer(c.clone(), &cloud, 3);

        if simultaneous {
            // A and B sign in at once on different networks (no LAN between them during sign-in).
            flush(&mut ca);
            flush(&mut cb);
            cloud.advance(310);
            flush(&mut ca);
            flush(&mut cb);
        } else {
            // A signs in first; hours later B signs in on a different network.
            flush(&mut ca);
            cloud.advance(310);
            flush(&mut ca);
            cloud.advance(4 * 3600);
            flush(&mut cb);
            cloud.advance(310);
            flush(&mut ca);
            flush(&mut cb);
        }

        // Now offline C signs in too (and reconnects over LAN for Wi-Fi-only items).
        cloud.advance(310);
        flush(&mut cc);
        cloud.advance(310);
        for _ in 0..3 {
            flush(&mut ca);
            flush(&mut cb);
            flush(&mut cc);
            cloud.advance(310);
        }
        // Exchange LAN so Wi-Fi-only collections (and All if backup off) also converge across the paired group.
        for _ in 0..2 {
            lan_with_files(&a, &b, "pc-1");
            lan_with_files(&b, &c, "pc-2");
            lan_with_files(&c, &a, "pc-3");
        }

        // End state assertions:
        let drive_dump = cloud_text(&cloud);
        assert!(!drive_dump.contains("private never in drive"));
        assert!(!drive_dump.contains("Secret Local"));
        assert!(!drive_dump.contains("protected secret value"));
        assert!(!drive_dump.contains("only in backup-off never in all"));
        assert_eq!(
            drive_dump.contains("backup off before signin"),
            all_backup_on,
            "item in backup-off collection + All reaches Drive iff All backup is on"
        );
        if all_backup_on {
            let wifi_uid = a.sync_category(&wifi_only).unwrap().id.0;
            let row = drive_items(&cloud)
                .into_values()
                .find(|i| {
                    i.content.as_ref().and_then(|c| c.v.text.as_deref())
                        == Some("backup off before signin")
                })
                .unwrap();
            assert!(row.memberships.contains_key("all"));
            assert!(!row.memberships.contains_key(&wifi_uid));
        }
        assert!(!drive_dump.contains("deleted before signin"));
        assert_eq!(
            drive_dump.contains("all-only clipboard clip"),
            all_backup_on,
            "All-only item Drive presence must match All backup switch ({all_backup_on})"
        );
        assert_eq!(drive_blobs(&cloud), BTreeSet::from([file_hash.clone()]));
        assert_eq!(one_file_per_shard(&cloud), Ok(()));

        // Identical shared libraries on A, B, C (excluding A's private local collection).
        let (cats_b, items_b) = visible_library(&b);
        let (cats_c, items_c) = visible_library(&c);
        assert_eq!(cats_b, cats_c);
        assert_eq!(items_b, items_c);
        assert!(items_b.contains_key("text:multi-place note"));
        assert!(items_b.contains_key("text:added offline on C during signin"));
        assert!(items_b.contains_key("text:grain dictation entry"));
        assert!(items_b.contains_key("text:backup off before signin"));
        assert!(!items_b.contains_key("text:deleted before signin"));
        assert!(!items_b.contains_key("text:private never in drive"));
        assert_eq!(
            items_b["text:multi-place note"].2.as_deref(),
            Some("Offline C Title")
        );
        assert!(items_b["text:multi-place note"].1);
        assert!(items_b["text:multi-place note"].0.contains("Work"));
        assert!(items_b["text:multi-place note"].0.contains("Recipes"));
        assert_eq!(
            b.list(&cloudwind_shelf_core::Query::All, 200, 0)
                .into_iter()
                .filter(|i| i.payload.as_text() == Some("multi-place note"))
                .count(),
            1
        );

        // Steady state: no more Drive uploads.
        let uploads = cloud.uploads();
        cloud.advance(310);
        flush(&mut ca);
        flush(&mut cb);
        flush(&mut cc);
        assert_eq!(cloud.uploads(), uploads);
    }
}

#[test]
fn single_signed_in_computer_relays_paired_only_computer_and_phone_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1); // ONLY device in paired group signed in
    let b = shelf(&dir.path().join("b"), 2); // paired-only computer, never signs in
    let d = shelf(&dir.path().join("d"), 4); // remote computer on Drive only

    let work_b = cat(&b, "Work");
    let _b_note = note(&b, &work_b, "from paired-only computer");
    let b_file_bytes = b"file created on paired-only computer";
    let b_file = pdf(&b, &work_b, b_file_bytes);
    let b_hash = match &b_file.payload {
        cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
        _ => panic!("expected file"),
    };

    // B syncs over LAN to A.
    lan_with_files(&b, &a, "pc-2");

    // Simulated paired-only phone P pushes a text item and file item over LAN to A.
    let a_work_uid = a
        .library_changes(None, 50)
        .unwrap()
        .collections
        .into_iter()
        .find(|c| c.name.as_ref().is_some_and(|n| n.v == "Work"))
        .unwrap()
        .uid;
    let phone_bytes = b"photo taken on paired-only phone";
    let phone_hash = format!("{:x}", Sha256::digest(phone_bytes));
    let phone_stamp = format!(
        "{:012x}-0001-{}",
        cloudwind_shelf_core::now_secs() * 1000,
        "9".repeat(16)
    );
    let phone_file_uid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
    let phone_text_uid = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned();
    let mut mem = BTreeMap::new();
    mem.insert(
        a_work_uid.clone(),
        cloudwind_shelf_core::sqlite::Stamped {
            v: true,
            t: phone_stamp.clone(),
        },
    );
    let phone_page = cloudwind_shelf_core::sqlite::LibraryPage {
        v: 1,
        cursor: "phone.1".into(),
        full: false,
        more: false,
        collections: vec![],
        items: vec![
            cloudwind_shelf_core::sqlite::LibraryItem {
                uid: phone_text_uid.clone(),
                content: Some(cloudwind_shelf_core::sqlite::Stamped {
                    v: cloudwind_shelf_core::sqlite::LibraryContent {
                        kind: "text".into(),
                        text: Some("from paired-only phone".into()),
                        ..Default::default()
                    },
                    t: phone_stamp.clone(),
                }),
                memberships: mem.clone(),
                origin: Some("Phone".into()),
                created: Some(1_764_849_000_000),
                meta_t: Some(phone_stamp.clone()),
                ..Default::default()
            },
            cloudwind_shelf_core::sqlite::LibraryItem {
                uid: phone_file_uid.clone(),
                content: Some(cloudwind_shelf_core::sqlite::Stamped {
                    v: cloudwind_shelf_core::sqlite::LibraryContent {
                        kind: "file".into(),
                        name: Some("phone.pdf".into()),
                        mime: Some("application/pdf".into()),
                        size: Some(phone_bytes.len() as u64),
                        sha256: Some(phone_hash.clone()),
                        ..Default::default()
                    },
                    t: phone_stamp.clone(),
                }),
                memberships: mem,
                origin: Some("Phone".into()),
                created: Some(1_764_849_000_000),
                meta_t: Some(phone_stamp),
                ..Default::default()
            },
        ],
    };
    let want = a.apply_library_push("phone-peer", &phone_page).unwrap();
    assert_eq!(want, vec![phone_hash.clone()]);
    let pending = a.library_pending("phone-peer", "", 8).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(a
        .library_complete(&pending[0], &mut Cursor::new(phone_bytes.as_slice()))
        .unwrap());

    // A signs in (only signed-in device in A+B+P) -> relays B's and P's items & files to Drive after relay wait.
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cd = computer(d.clone(), &cloud, 4);
    ca.tick(Tick::default()).unwrap();
    cloud.advance(310);
    flush(&mut ca);
    flush(&mut cd);

    // Remote Drive-only computer D received BOTH B's and P's text items AND file blobs!
    assert!(remote_texts(&d).contains("from paired-only computer"));
    assert!(remote_texts(&d).contains("from paired-only phone"));
    assert_eq!(
        drive_blobs(&cloud),
        BTreeSet::from([b_hash, phone_hash.clone()])
    );
    let d_phone_file = d
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .find(|i| matches!(&i.payload, cloudwind_shelf_core::Payload::File { sha256, .. } if sha256.as_deref() == Some(phone_hash.as_str())));
    assert!(
        d_phone_file.is_some(),
        "remote computer must download phone's file relayed through A"
    );

    // Reverse direction: D adds a new text + file, edits B's item, deletes P's text item -> reaches B and P via A!
    let d_work = d
        .sync_categories()
        .into_iter()
        .find(|c| c.name == "Work")
        .unwrap()
        .id;
    note(&d, &d_work, "from remote drive computer");
    let d_pdf_bytes = b"pdf created remotely on drive";
    let d_pdf = pdf(&d, &d_work, d_pdf_bytes);
    let d_hash = match &d_pdf.payload {
        cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
        _ => panic!("expected file"),
    };
    let d_phone_text = d
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .find(|i| i.payload.as_text() == Some("from paired-only phone"))
        .unwrap();
    d.delete(&d_phone_text.id).unwrap();

    flush(&mut cd);
    flush(&mut ca);
    lan_with_files(&a, &b, "pc-1");

    assert!(remote_texts(&b).contains("from remote drive computer"));
    assert!(!remote_texts(&b).contains("from paired-only phone"));
    assert!(b.list(&cloudwind_shelf_core::Query::All, 50, 0).iter().any(|i| {
        matches!(&i.payload, cloudwind_shelf_core::Payload::File { sha256, .. } if sha256.as_deref() == Some(d_hash.as_str()))
    }));
    // Phone pulling from A sees the Drive addition and deletion too.
    let phone_pull = a.library_changes(None, 500).unwrap();
    assert!(phone_pull.items.iter().any(|i| {
        i.content.as_ref().and_then(|c| c.v.text.as_deref()) == Some("from remote drive computer")
    }));
    assert!(phone_pull
        .items
        .iter()
        .any(|i| { i.uid == phone_text_uid && i.deleted.as_ref().is_some_and(|d| d.v) }));
}

#[test]
fn pre_signin_deletes_place_removals_and_collection_deletes_survive_first_signin() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let c = shelf(&dir.path().join("c"), 3);

    let work = cat(&a, "Work");
    let recipes = cat(&a, "Recipes");
    let temp = cat(&a, "Temp");
    let del_on_a = note(&a, &work, "deleted on A before signin");
    let multi = note(&a, &work, "removed from Work on B");
    a.add_category(&multi.id, &recipes).unwrap();
    let _in_temp = note(&a, &temp, "returns to All when Temp deleted");
    let _del_on_c = note(&a, &recipes, "deleted on away C");

    lan(&a, &b, "pc-1");
    lan(&a, &c, "pc-1");

    // Pre-sign-in actions while paired-only:
    // 1. A deletes del_on_a.
    a.delete(&del_on_a.id).unwrap();
    // 2. B removes multi from Work (keeping it in Recipes).
    let b_work = b
        .sync_categories()
        .into_iter()
        .find(|x| x.name == "Work")
        .unwrap()
        .id;
    let b_multi = b
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .find(|i| i.payload.as_text() == Some("removed from Work on B"))
        .unwrap();
    b.remove_category(&b_multi.id, &b_work).unwrap();
    // 3. C goes away BEFORE anyone signs in, deletes Temp collection and deletes _del_on_c.
    let c_temp = c
        .sync_categories()
        .into_iter()
        .find(|x| x.name == "Temp")
        .unwrap()
        .id;
    c.delete_category(&c_temp).unwrap();
    let c_del = c
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .find(|i| i.payload.as_text() == Some("deleted on away C"))
        .unwrap();
    c.delete(&c_del.id).unwrap();

    // A and B sync over Wi-Fi and sign in to Google (C is still away!).
    lan(&a, &b, "pc-1");
    lan(&b, &a, "pc-2");
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);
    cloud.advance(310);
    flush(&mut ca);
    flush(&mut cb);

    // Later C returns and signs in (or syncs over LAN).
    let mut cc = computer(c.clone(), &cloud, 3);
    flush(&mut cc);
    cloud.advance(310);
    for _ in 0..2 {
        flush(&mut ca);
        flush(&mut cb);
        flush(&mut cc);
        cloud.advance(310);
    }

    for store in [&a, &b, &c] {
        let names: BTreeSet<_> = store
            .sync_categories()
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(names, BTreeSet::from(["Recipes".into(), "Work".into()]));
        let items = store.list(&cloudwind_shelf_core::Query::All, 100, 0);
        assert!(items
            .iter()
            .all(|i| i.payload.as_text() != Some("deleted on A before signin")));
        assert!(items
            .iter()
            .all(|i| i.payload.as_text() != Some("deleted on away C")));
        let moved = items
            .iter()
            .find(|i| i.payload.as_text() == Some("removed from Work on B"))
            .unwrap();
        let rec_id = store
            .sync_categories()
            .into_iter()
            .find(|x| x.name == "Recipes")
            .unwrap()
            .id;
        assert_eq!(moved.categories, vec![rec_id]);
    }
}

#[test]
fn first_signin_merges_same_name_collections_shared_items_and_existing_account_data() {
    for wifi_cloud_off in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        // Outside computer D already uses this Google account.
        let d = shelf(&dir.path().join("d"), 4);
        let d_work = cat(&d, "Work");
        let d_archive = cat(&d, "Archive");
        note(&d, &d_work, "shared note on both sides");
        note(&d, &d_work, "only from outside D");
        note(&d, &d_archive, "archive item");
        let shared_pdf = b"identical pdf present on both sides before signin";
        let d_pdf = pdf(&d, &d_work, shared_pdf);
        let shared_hash = match &d_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        let mut cd = computer(d.clone(), &cloud, 4);
        flush(&mut cd);

        // Paired Wi-Fi group (A, B) separately made "Work" and the same note + same PDF!
        let a = shelf(&dir.path().join("a"), 1);
        let b = shelf(&dir.path().join("b"), 2);
        let a_work = cat(&a, "work");
        if wifi_cloud_off {
            a.set_category_cloud(&a_work, false).unwrap();
        }
        note(&a, &a_work, "shared note on both sides");
        note(&a, &a_work, "only from wifi group");
        pdf(&a, &a_work, shared_pdf);
        lan_with_files(&a, &b, "pc-1");

        let mut ca = computer(a.clone(), &cloud, 1);
        let mut cb = computer(b.clone(), &cloud, 2);
        flush(&mut ca);
        flush(&mut cb);
        flush(&mut cd);
        cloud.advance(310);
        for _ in 0..2 {
            flush(&mut ca);
            flush(&mut cb);
            flush(&mut cd);
            lan_with_files(&a, &b, "pc-1");
            lan_with_files(&b, &a, "pc-2");
            cloud.advance(310);
        }

        // Exactly ONE Work collection (no duplicate!) and ONE Archive collection.
        for store in [&a, &b, &d] {
            let works: Vec<_> = store
                .sync_categories()
                .into_iter()
                .filter(|c| c.name.eq_ignore_ascii_case("Work"))
                .collect();
            assert_eq!(
                works.len(),
                1,
                "same-name Work collections must merge into one"
            );
            assert_eq!(
                works[0].cloud, !wifi_cloud_off,
                "stricter cloud switch must win"
            );
            assert!(store.sync_categories().iter().any(|c| c.name == "Archive"));
            assert!(remote_texts(store).contains("archive item"));
            // Identical text item must NOT be duplicated.
            let shared_count = store
                .list(&cloudwind_shelf_core::Query::All, 100, 0)
                .into_iter()
                .filter(|i| i.payload.as_text() == Some("shared note on both sides"))
                .count();
            assert_eq!(
                shared_count, 1,
                "identical item on both sides must not duplicate"
            );
        }
        // Identical file stored ONCE in Drive.
        assert_eq!(drive_blobs(&cloud), BTreeSet::from([shared_hash]));
        if wifi_cloud_off {
            assert!(!cloud_text(&cloud).contains("only from wifi group"));
        } else {
            assert!(remote_texts(&d).contains("only from wifi group"));
        }
    }
}

#[test]
fn extreme_wifi_stamps_cursors_and_wrong_clock_before_signin() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);

    // A's clock is 30 days BEHIND during Wi-Fi era; B's clock is 48 hours AHEAD (> 24h skew cap!).
    let day_ms = 24 * 60 * 60 * 1_000_i64;
    a.set_library_clock_offset(-30 * day_ms).unwrap();
    b.set_library_clock_offset(2 * day_ms).unwrap();

    let a_work = cat(&a, "Work");
    let old_item = note(&a, &a_work, "ancient wifi clip");
    lan(&a, &b, "pc-1");
    let b_work = b
        .sync_categories()
        .into_iter()
        .find(|c| c.name == "Work")
        .unwrap()
        .id;
    let future_item = note(&b, &b_work, "48h future wifi clip");
    lan(&b, &a, "pc-2");

    // Clocks are corrected before signing in to Google!
    a.set_library_clock_offset(0).unwrap();
    b.set_library_clock_offset(0).unwrap();

    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    flush(&mut ca);
    flush(&mut cb);

    // Now A (with corrected normal clock) edits the 48h-future item AND deletes the 30-day-old item!
    let a_future = a
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .find(|i| i.payload.as_text() == Some("48h future wifi clip"))
        .unwrap();
    a.update_item(&a_future.id, None, Some(Some("Beat Future Stamp".into())))
        .unwrap();
    a.delete(&old_item.id).unwrap();
    // And B edits after clock correction too.
    b.set_favorite(&future_item.id, true).unwrap();

    // Sync via both Drive and existing Wi-Fi cursors.
    for _ in 0..2 {
        flush(&mut ca);
        flush(&mut cb);
        lan(&a, &b, "pc-1");
        lan(&b, &a, "pc-2");
        cloud.advance(310);
    }

    for store in [&a, &b] {
        assert!(!remote_texts(store).contains("ancient wifi clip"));
        let item = store
            .list(&cloudwind_shelf_core::Query::All, 50, 0)
            .into_iter()
            .find(|i| i.payload.as_text() == Some("48h future wifi clip"))
            .unwrap();
        assert_eq!(item.custom_title.as_deref(), Some("Beat Future Stamp"));
        assert!(item.favorite);
    }
}

#[test]
fn large_library_first_signin_order_quota_restart_and_network_loss() {
    use std::sync::Mutex;

    #[derive(Clone)]
    struct OrderStore {
        inner: Fake,
        put_order: Arc<Mutex<Vec<String>>>,
    }
    impl ObjectStore for OrderStore {
        fn put(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            self.put_order.lock().unwrap().push(key.to_owned());
            self.inner.put(key, upload)
        }
        fn put_new(&self, key: &str, upload: Upload<'_>) -> io::Result<Object> {
            self.put_order.lock().unwrap().push(key.to_owned());
            self.inner.put_new(key, upload)
        }
        fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
            self.inner.get(key, offset)
        }
        fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
            self.inner.list(prefix)
        }
        fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
            self.inner.changed(token)
        }
        fn delete(&self, key: &str) -> io::Result<()> {
            self.inner.delete(key)
        }
        fn usage(&self) -> io::Result<Usage> {
            self.inner.usage()
        }
        fn upload_parallelism(&self) -> usize {
            1
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let a = shelf(dir.path(), 1);
    let work = cat(&a, "Work");
    let refs = cat(&a, "Reference");
    // 1,200 text items + 8 files of different sizes (2 KiB .. 64 KiB) built before first sign-in.
    for i in 0..1200 {
        note(
            &a,
            if i % 2 == 0 { &work } else { &refs },
            &format!("item-{i:04}"),
        );
    }
    let mut file_sizes: Vec<(u64, String)> = Vec::new();
    for (idx, kb) in [48u64, 4, 32, 2, 64, 8, 16, 24].into_iter().enumerate() {
        let data = vec![(idx + 1) as u8; (kb * 1024) as usize];
        let item = pdf(&a, &work, &data);
        let hash = match &item.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        file_sizes.push((kb * 1024, hash));
    }

    // Nearly full Drive: enough space for all state shards + smaller files (~100 KiB), NOT the 64 KiB file.
    let inner = Fake::default();
    inner.quota(Some(1_300_000));
    let put_order = Arc::new(Mutex::new(Vec::new()));
    let store = OrderStore {
        inner: inner.clone(),
        put_order: put_order.clone(),
    };
    let clock = inner.clone();
    let mut engine = Engine::new(
        a.clone(),
        store.clone(),
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        "pc-1".into(),
        Limits {
            reserve_bytes: 1_100_000,
            ..Limits::default()
        },
    )
    .unwrap();
    engine
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    engine.file_handle().wait_idle();
    let partial = engine.status();
    assert!(
        partial.over_limit > 0,
        "largest files must be marked over_limit on nearly full Drive: {partial:?}"
    );
    assert!(
        partial.backed_up >= 1200 + 3,
        "collections, all 1200 text items, and small files must back up first: {partial:?}"
    );

    // Verify upload order: collections shard (bucket 64) goes in the very first state batch
    // (before blobs), and small blobs upload before larger blobs.
    let order = put_order.lock().unwrap().clone();
    let first_col = order
        .iter()
        .position(|k| StateKey::parse(k).is_some_and(|s| s.bucket == COLLECTIONS))
        .unwrap();
    let first_blob = order.iter().position(|k| k.starts_with(BLOB)).unwrap();
    assert!(
        first_col < 4 && first_col < first_blob,
        "collections shard must upload in the first state batch before blobs (pos={first_col}, first_blob={first_blob})"
    );
    let uploaded_blob_sizes: Vec<u64> = order
        .iter()
        .filter_map(|k| k.strip_prefix(BLOB))
        .filter_map(|h| file_sizes.iter().find(|(_, fh)| fh == h).map(|(sz, _)| *sz))
        .collect();
    assert!(uploaded_blob_sizes.len() >= 3);
    assert!(
        uploaded_blob_sizes.windows(2).all(|w| w[0] <= w[1]),
        "files must upload smallest first, got {uploaded_blob_sizes:?}"
    );

    // Simulate app closed halfway: drop Engine, reopen on the same DB, free up Drive space -> finishes without re-uploading earlier objects!
    drop(engine);
    let puts_before_restart = put_order.lock().unwrap().len();
    inner.quota(Some(10 * MIB));
    inner.advance(10);
    let a_reopened = shelf(dir.path(), 1);
    let clock = inner.clone();
    let mut engine2 = Engine::new(
        a_reopened.clone(),
        store,
        Box::new(move || clock.now()) as Box<dyn Fn() -> i64>,
        "pc-1".into(),
        Limits {
            reserve_bytes: 920_000,
            ..Limits::default()
        },
    )
    .unwrap();
    engine2
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    engine2.file_handle().wait_idle();
    let done = engine2.status();
    assert_eq!(done.over_limit, 0);
    assert_eq!(done.waiting, 0);
    assert_eq!(done.backed_up, 1200 + 8);
    assert_eq!(drive_blobs(&inner).len(), 8);
    // Only the remaining blobs were uploaded after restart (no state shards or earlier blobs re-uploaded!).
    let new_puts = &put_order.lock().unwrap()[puts_before_restart..];
    assert!(new_puts.iter().all(|k| k.starts_with(BLOB)));
    assert_eq!(new_puts.len(), 8 - uploaded_blob_sizes.len());
}

#[test]
fn sign_out_keep_or_delete_backup_continue_over_wifi_and_sign_in_again() {
    for delete_backup in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        let a = shelf(&dir.path().join("a"), 1);
        let b = shelf(&dir.path().join("b"), 2);

        let work = cat(&a, "Work");
        let doomed_col = cat(&a, "OldCol");
        let edited = note(&a, &work, "original text");
        let deleted_wifi = note(&a, &work, "will delete while signed out");
        let _in_doomed = note(&a, &doomed_col, "in doomed collection");
        let keep_pdf = pdf(&a, &work, b"pdf kept across sign out");
        let keep_hash = match &keep_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };

        let mut ca = computer(a.clone(), &cloud, 1);
        let mut cb = computer(b.clone(), &cloud, 2);
        flush(&mut ca);
        flush(&mut cb);

        // Both sign out: either keeping the Drive backup OR deleting everything from Drive.
        drop(ca);
        drop(cb);
        if delete_backup {
            for key in cloud.keys() {
                cloud.delete(&key).unwrap();
            }
            a.cloud_bind_account("").unwrap();
            b.cloud_bind_account("").unwrap();
            assert!(cloud.keys().is_empty());
        }

        // Go on over Wi-Fi ONLY while signed out: edit, delete item, delete collection, add new item + file.
        a.update_item(&edited.id, None, Some(Some("Edited Over Wi-Fi".into())))
            .unwrap();
        a.delete(&deleted_wifi.id).unwrap();
        let new_wifi = note(&a, &work, "added while signed out");
        let new_pdf = pdf(&a, &work, b"new pdf while signed out");
        let new_hash = match &new_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        let b_doomed = b
            .sync_categories()
            .into_iter()
            .find(|c| c.name == "OldCol")
            .unwrap()
            .id;
        b.delete_category(&b_doomed).unwrap();
        lan_with_files(&a, &b, "pc-1");
        lan_with_files(&b, &a, "pc-2");

        // Both sign in again to the same Google account.
        a.cloud_bind_account("same-account").unwrap();
        b.cloud_bind_account("same-account").unwrap();
        let mut ca = computer(a.clone(), &cloud, 1);
        let mut cb = computer(b.clone(), &cloud, 2);
        for _ in 0..3 {
            flush(&mut ca);
            flush(&mut cb);
            cloud.advance(310);
        }

        // Verify no duplicates, Wi-Fi edits win over old Drive state, Wi-Fi deletes stay deleted!
        for store in [&a, &b] {
            let names: BTreeSet<_> = store
                .sync_categories()
                .into_iter()
                .map(|c| c.name)
                .collect();
            assert_eq!(names, BTreeSet::from(["Work".into()]));
            assert!(store.get(&deleted_wifi.id).is_none());
            assert!(!remote_texts(store).contains("will delete while signed out"));
            assert!(remote_texts(store).contains("added while signed out"));
            let e = store
                .list(&cloudwind_shelf_core::Query::All, 100, 0)
                .into_iter()
                .filter(|i| i.payload.as_text() == Some("original text"))
                .collect::<Vec<_>>();
            assert_eq!(e.len(), 1);
            assert_eq!(e[0].custom_title.as_deref(), Some("Edited Over Wi-Fi"));
            assert_eq!(
                store
                    .list(&cloudwind_shelf_core::Query::All, 100, 0)
                    .into_iter()
                    .filter(|i| i.payload.as_text()
                        == Some(&new_wifi.payload.as_text().unwrap().to_owned()))
                    .count(),
                1
            );
        }
        assert_eq!(drive_blobs(&cloud), BTreeSet::from([keep_hash, new_hash]));
        assert_eq!(one_file_per_shard(&cloud), Ok(()));
    }
}

#[test]
fn long_absent_paired_only_device_meets_group_that_moved_to_google() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let c = shelf(&dir.path().join("c"), 3);

    let work = cat(&a, "Work");
    let shared = note(&a, &work, "shared before absence");
    let doomed = note(&a, &work, "deleted while C absent");
    lan(&a, &b, "pc-1");
    lan(&a, &c, "pc-1");

    // C goes offline for > 180 days (past SILENT takeover window) and makes an offline addition.
    let c_work = c
        .sync_categories()
        .into_iter()
        .find(|x| x.name == "Work")
        .unwrap()
        .id;
    note(&c, &c_work, "added offline on long-absent C");

    // Meanwhile A and B move to Google, edit `shared`, delete `doomed`, and add a cloud-era item.
    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    a.update_item(&shared.id, None, Some(Some("Updated In Cloud Era".into())))
        .unwrap();
    a.delete(&doomed.id).unwrap();
    let b_work = b
        .sync_categories()
        .into_iter()
        .find(|x| x.name == "Work")
        .unwrap()
        .id;
    note(&b, &b_work, "born in google era");
    flush(&mut ca);
    flush(&mut cb);
    cloud.advance(200 * 24 * 3600); // > 180 days pass
    flush(&mut ca);
    flush(&mut cb);

    // Long-absent paired-only C reconnects over Wi-Fi to A!
    lan(&a, &c, "pc-1");
    lan(&c, &a, "pc-3");
    flush(&mut ca);
    cloud.advance(310);
    flush(&mut ca);
    flush(&mut cb);

    for store in [&a, &b, &c] {
        let texts = remote_texts(store);
        assert!(texts.contains("shared before absence"));
        assert!(texts.contains("born in google era"));
        assert!(texts.contains("added offline on long-absent C"));
        assert!(!texts.contains("deleted while C absent"));
        let item = store
            .list(&cloudwind_shelf_core::Query::All, 50, 0)
            .into_iter()
            .find(|i| i.payload.as_text() == Some("shared before absence"))
            .unwrap();
        assert_eq!(item.custom_title.as_deref(), Some("Updated In Cloud Era"));
    }
}

#[test]
fn mixed_topology_two_on_lan_one_remote_all_signed_in_and_one_unsigned() {
    for b_signed_in in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        let a = shelf(&dir.path().join("a"), 1); // LAN + Drive
        let b = shelf(&dir.path().join("b"), 2); // LAN (+ Drive iff b_signed_in)
        let c = shelf(&dir.path().join("c"), 3); // Remote (Drive only)

        let work = cat(&a, "Work");
        note(&a, &work, "initial note");
        let a_pdf = pdf(&a, &work, b"initial pdf");
        let a_hash = match &a_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };

        let mut ca = computer(a.clone(), &cloud, 1);
        let mut cb = b_signed_in.then(|| computer(b.clone(), &cloud, 2));
        let mut cc = computer(c.clone(), &cloud, 3);

        // Initial sync: A<->B over LAN, A<->C (and B if signed in) over Drive.
        lan_with_files(&a, &b, "pc-1");
        flush(&mut ca);
        if let Some(cb) = &mut cb {
            flush(cb);
        }
        flush(&mut cc);

        // Concurrent activity across all 3 devices:
        let b_work = b
            .sync_categories()
            .into_iter()
            .find(|x| x.name == "Work")
            .unwrap()
            .id;
        let c_work = c
            .sync_categories()
            .into_iter()
            .find(|x| x.name == "Work")
            .unwrap()
            .id;
        note(&b, &b_work, "from lan peer B");
        let b_pdf = pdf(&b, &b_work, b"pdf from lan peer B");
        let b_hash = match &b_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        note(&c, &c_work, "from remote C");
        let c_pdf = pdf(&c, &c_work, b"pdf from remote C");
        let c_hash = match &c_pdf.payload {
            cloudwind_shelf_core::Payload::File { sha256, .. } => sha256.clone().unwrap(),
            _ => panic!("expected file"),
        };
        let c_init = c
            .list(&cloudwind_shelf_core::Query::All, 50, 0)
            .into_iter()
            .find(|i| i.payload.as_text() == Some("initial note"))
            .unwrap();
        c.delete(&c_init.id).unwrap();

        // Converge: A<->B on LAN, signed-in devices on Drive.
        for _ in 0..3 {
            lan_with_files(&b, &a, "pc-2");
            lan_with_files(&a, &b, "pc-1");
            cloud.advance(310);
            flush(&mut ca);
            if let Some(cb) = &mut cb {
                flush(cb);
            }
            flush(&mut cc);
            lan_with_files(&a, &b, "pc-1");
        }

        let expected = BTreeSet::from(["from lan peer B".into(), "from remote C".into()]);
        for store in [&a, &b, &c] {
            assert_eq!(remote_texts(store), expected);
            let hashes: BTreeSet<_> = store
                .list(&cloudwind_shelf_core::Query::All, 50, 0)
                .into_iter()
                .filter_map(|i| match i.payload {
                    cloudwind_shelf_core::Payload::File { sha256, .. } => sha256,
                    _ => None,
                })
                .collect();
            assert_eq!(
                hashes,
                BTreeSet::from([a_hash.clone(), b_hash.clone(), c_hash.clone()])
            );
        }
        assert_eq!(
            drive_blobs(&cloud),
            BTreeSet::from([a_hash, b_hash, c_hash])
        );
        assert_eq!(one_file_per_shard(&cloud), Ok(()));
    }
}

#[test]
fn lan_to_drive_fallback_and_concurrent_edit_deduplication_during_network_change() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DroppingLan {
        allow_lan: Arc<AtomicBool>,
    }
    impl LanFiles for DroppingLan {
        fn fetch(
            &self,
            _item: &cloudwind_shelf_core::sqlite::LibraryPending,
            _allowed: &dyn Fn() -> bool,
        ) -> io::Result<bool> {
            // Simulates LAN peer leaving mid-transfer before finishing -> returns false so Drive takes over.
            Ok(self.allow_lan.load(Ordering::Acquire))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cloud = Fake::default();
    let a = shelf(&dir.path().join("a"), 1);
    let b = shelf(&dir.path().join("b"), 2);
    let work = cat(&a, "Work");
    let data = vec![0x99; 128 * 1024];
    let file_item = pdf(&a, &work, &data);
    let edited = note(&a, &work, "edit during network switch");

    let mut ca = computer(a.clone(), &cloud, 1);
    let mut cb = computer(b.clone(), &cloud, 2);
    cb.set_lan_files(Some(Arc::new(DroppingLan {
        allow_lan: Arc::new(AtomicBool::new(false)),
    })));
    flush(&mut ca);

    // Edit happens right during network change, arriving on B via BOTH LAN and Drive!
    a.update_item(&edited.id, None, Some(Some("Arrives Once".into())))
        .unwrap();
    lan(&a, &b, "pc-1"); // LAN delivered metadata (and cut before file bytes)
    flush(&mut ca);
    flush(&mut cb); // Drive delivers the same edit AND completes the file via Drive fallback!

    let ticket = cb.fetch_now([file_item.id.0.clone()]);
    cb.file_handle().wait_idle();
    assert!(ticket.all_here());
    let matches: Vec<_> = b
        .list(&cloudwind_shelf_core::Query::All, 50, 0)
        .into_iter()
        .filter(|i| i.payload.as_text() == Some("edit during network switch"))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "edit arriving across network switch must appear exactly once"
    );
    assert_eq!(matches[0].custom_title.as_deref(), Some("Arrives Once"));
}

#[test]
fn randomized_multi_order_lifecycle_computers_and_phones() {
    // 6 seeds mixing starting orders:
    // seeds 1-2: Wi-Fi paired first, then sign in to Google
    // seeds 3-4: Google first, then code-paired unsigned device + sign out/in
    // seeds 5-6: mixed simultaneous LAN + Drive + sign-out (keep & delete) + simulated phone pushes
    for seed in 1..=6_i64 {
        let dir = tempfile::tempdir().unwrap();
        let cloud = Fake::default();
        let devices: Vec<_> = (1..=4)
            .map(|i| shelf(&dir.path().join(i.to_string()), i))
            .collect();
        // Device 3 acts as a phone (only syncs over LAN or Drive, never captures desktop clipboard).
        let mut signed_in = match seed {
            1 | 2 => [false, false, false, false], // Wi-Fi first
            3 | 4 => [true, true, false, true],    // Google first (+ 1 unsigned code-paired device)
            _ => [true, false, true, false],       // Mixed
        };
        let mut engines: Vec<Option<Computer>> = (0..4)
            .map(|i| signed_in[i].then(|| computer(devices[i].clone(), &cloud, i as u64 + 1)))
            .collect();
        // Track per-device network partition: 0 = LAN A, 1 = LAN B, 2 = Offline.
        let mut net = [0usize, 0, 1, 0];
        let mut rng = seed * 1_000_003 + 17;
        let mut next = || -> usize {
            rng = (rng.wrapping_mul(48271)) % 2_147_483_647;
            rng as usize
        };

        // Shared starting collection names (sometimes created independently on separate devices!).
        let mut created_cats: [Vec<CategoryId>; 4] = Default::default();
        for i in 0..4 {
            let name = if i % 2 == 0 { "Work" } else { "Ideas" };
            created_cats[i].push(cat(&devices[i], name));
        }
        // Device 0 also keeps a private local collection that must NEVER appear in Drive.
        let priv_cat = cat(&devices[0], "PrivateLocal");
        devices[0].set_category_shared(&priv_cat, false).unwrap();
        note(&devices[0], &priv_cat, "never-in-drive-secret");

        let mut deleted_texts = BTreeSet::new();
        let mut live_texts = BTreeSet::new();
        let mut live_hashes = BTreeSet::new();

        for step in 0..48 {
            let i = next() % 4;
            let action = next() % 12;
            cloud.advance(((next() % 180) + 15) as i64);

            match action {
                0..=2 => {
                    // Add a text item to a shared collection.
                    let cats = devices[i].sync_categories();
                    if let Some(c) = cats.iter().find(|c| c.shared) {
                        let text = format!("s{seed}-step{step}-d{i}");
                        note(&devices[i], &c.id, &text);
                        live_texts.insert(text);
                    }
                }
                3 => {
                    // Add a file item (small PDF) to a shared collection.
                    let cats = devices[i].sync_categories();
                    if let Some(c) = cats.iter().find(|c| c.shared) {
                        let payload = vec![((step + i) % 251 + 1) as u8; 2048 + (step % 5) * 512];
                        let item = pdf(&devices[i], &c.id, &payload);
                        if let cloudwind_shelf_core::Payload::File {
                            sha256: Some(h), ..
                        } = item.payload
                        {
                            live_hashes.insert(h);
                        }
                    }
                }
                4 => {
                    // Edit or star an existing non-private item.
                    let list = devices[i].list(&cloudwind_shelf_core::Query::All, 100, 0);
                    if let Some(item) = list.iter().find(|it| {
                        it.payload
                            .as_text()
                            .is_some_and(|t| t != "never-in-drive-secret")
                            && !it.categories.is_empty()
                    }) {
                        let _ = devices[i].set_favorite(&item.id, step % 2 == 0);
                        let _ =
                            devices[i].update_item(&item.id, None, Some(Some(format!("t{step}"))));
                    }
                }
                5 => {
                    // Delete an existing non-private text item.
                    let list = devices[i].list(&cloudwind_shelf_core::Query::All, 100, 0);
                    if let Some(item) = list.iter().find(|it| {
                        it.payload
                            .as_text()
                            .is_some_and(|t| t != "never-in-drive-secret" && live_texts.contains(t))
                    }) {
                        let text = item.payload.as_text().unwrap().to_owned();
                        devices[i].delete(&item.id).unwrap();
                        live_texts.remove(&text);
                        deleted_texts.insert(text);
                    }
                }
                6 => {
                    // Change network partition (LAN A / LAN B / Offline).
                    net[i] = next() % 3;
                }
                7 => {
                    // Sign in or sign out (sometimes keeping backup, sometimes deleting backup).
                    if !signed_in[i] {
                        signed_in[i] = true;
                        devices[i].cloud_bind_account("same").unwrap();
                        engines[i] = Some(computer(devices[i].clone(), &cloud, i as u64 + 1));
                    } else if step % 6 == 0 {
                        signed_in[i] = false;
                        engines[i] = None;
                        if step % 12 == 0 && signed_in.iter().all(|&s| !s) {
                            // Everyone signed out with delete backup!
                            for key in cloud.keys() {
                                cloud.delete(&key).unwrap();
                            }
                            for d in &devices {
                                d.cloud_bind_account("").unwrap();
                            }
                        }
                    }
                }
                8..=9 => {
                    // LAN exchange between two devices currently on the same local network.
                    let j = (i + 1 + (next() % 3)) % 4;
                    if net[i] != 2 && net[i] == net[j] {
                        lan_with_files(&devices[i], &devices[j], &format!("pc-{}", i + 1));
                    }
                }
                _ => {
                    // Drive sync for a signed-in online device.
                    if net[i] != 2 {
                        if let Some(engine) = engines[i].as_mut() {
                            cloud.disorder(step % 2, true, step % 3 == 0);
                            let _ = engine.tick(Tick::default());
                            engine.file_handle().wait_idle();
                        }
                    }
                }
            }
        }

        // End phase: bring everyone online, ensure everyone has signed in (or syncs over LAN with signed-in devices), and converge!
        for i in 0..4 {
            if !signed_in[i] {
                signed_in[i] = true;
                devices[i].cloud_bind_account("same").unwrap();
                engines[i] = Some(computer(devices[i].clone(), &cloud, i as u64 + 1));
            }
        }
        cloud.disorder(0, true, true);
        for _ in 0..4 {
            cloud.advance(310);
            for i in 0..4 {
                let j = (i + 1) % 4;
                lan_with_files(&devices[i], &devices[j], &format!("pc-{}", i + 1));
            }
            for engine in engines.iter_mut().flatten() {
                flush(engine);
            }
        }

        // Verify global invariants across all 4 devices + Drive!
        assert!(!cloud_text(&cloud).contains("never-in-drive-secret"));
        assert!(!cloud_text(&cloud).contains("PrivateLocal"));
        assert_eq!(one_file_per_shard(&cloud), Ok(()));
        for hash in &live_hashes {
            assert!(
                drive_blobs(&cloud).contains(hash),
                "seed {seed}: every live file must be backed up in Drive"
            );
        }
        for i in 0..4 {
            let texts = remote_texts(&devices[i]);
            assert_eq!(
                texts, live_texts,
                "seed {seed}, device {i}: must converge to exact live text set without losses or resurrections"
            );
            for gone in &deleted_texts {
                assert!(!texts.contains(gone));
            }
            // No duplicate Work or Ideas collections.
            assert_eq!(
                devices[i]
                    .sync_categories()
                    .iter()
                    .filter(|c| c.name == "Work")
                    .count(),
                1
            );
            assert_eq!(
                devices[i]
                    .sync_categories()
                    .iter()
                    .filter(|c| c.name == "Ideas")
                    .count(),
                1
            );
        }
        // Steady-state idle produces zero further Drive uploads.
        let uploads = cloud.uploads();
        cloud.advance(310);
        for engine in engines.iter_mut().flatten() {
            flush(engine);
        }
        assert_eq!(
            cloud.uploads(),
            uploads,
            "seed {seed}: idle must not upload"
        );
    }
}
