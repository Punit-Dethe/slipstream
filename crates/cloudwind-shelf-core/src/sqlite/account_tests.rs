use super::*;
use crate::{
    model::{CategoryId, Item, Lane, NewItem, Origin, Payload},
    sqlite::{
        library_sync_schema::{CATEGORY, ITEM},
        CloudRecord, LibraryPage,
    },
    store::{ItemStore, Query},
};

fn open(dir: &Path, n: u8) -> SqliteStore {
    let root = dir.join(n.to_string());
    let store = SqliteStore::open(&root.join("shelf.db"), &root.join("shelf")).unwrap();
    store
        .library_set_device(&format!("{n:016x}{}", "0".repeat(48)))
        .unwrap();
    store
}

fn cat(s: &SqliteStore, name: &str) -> CategoryId {
    s.sync_create_category(name, name, None)
        .unwrap()
        .category
        .id
}

fn text(s: &SqliteStore, cat: Option<&CategoryId>, text: &str) -> Item {
    s.insert(
        NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), crate::now_secs())
            .in_category(cat.cloned()),
    )
    .unwrap()
}

fn file(s: &SqliteStore, cat: &CategoryId, name: &str, data: &[u8]) -> Item {
    let path = s.write_owned_file(name, data, false).unwrap();
    s.insert(
        NewItem::from_file(
            Lane::Clipboard,
            path,
            data.len() as u64,
            "application/octet-stream",
            None,
            Origin::pc(None),
            crate::now_secs(),
        )
        .in_category(Some(cat.clone())),
    )
    .unwrap()
}

fn all(s: &SqliteStore) -> Vec<Item> {
    s.list(&Query::All, 1000, 0)
}

fn page(s: &SqliteStore) -> LibraryPage {
    let page = s.library_changes(None, 500).unwrap();
    assert!(!page.more);
    page
}

fn uid_of(s: &SqliteStore, id: &CategoryId) -> String {
    s.lock()
        .query_row(
            "SELECT sync_uid FROM categories WHERE id = ?1",
            [&id.0],
            |r| r.get(0),
        )
        .unwrap()
}

fn item_uid(s: &SqliteStore, item: &Item) -> String {
    s.lock()
        .query_row(
            "SELECT sync_uid FROM items WHERE id = ?1",
            [&item.id.0],
            |r| r.get(0),
        )
        .unwrap()
}

fn count(s: &SqliteStore, table: &str) -> i64 {
    s.lock()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn remove_from_drive_strips_the_collection_and_its_kept_rows_on_every_device() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (open(dir.path(), 1), open(dir.path(), 2));
    let work = cat(&a, "Work");
    let only = text(&a, Some(&work), "only in work");
    let x = uid_of(&a, &work);
    let i = item_uid(&a, &only);
    let lan = |s: &SqliteStore, from: &SqliteStore, peer: &str| {
        s.apply_library_page(peer, &page(from)).unwrap();
    };

    // Keep what's in Drive: the record keeps its name and the item's old row stays.
    a.set_category_backup(&work, false, false).unwrap();
    let Some(CloudRecord::Collection(kept)) = a.cloud_record(CATEGORY, &x).unwrap() else {
        panic!("collection record");
    };
    assert_eq!(kept.name.as_ref().unwrap().v, "Work");
    assert!(a.cloud_preserves(ITEM, &i).unwrap());
    assert!(a.cloud_removed_collections().unwrap().is_empty());

    // Remove it from Drive, chosen at the next turn-off.
    a.set_category_backup(&work, true, false).unwrap();
    a.set_category_backup(&work, false, true).unwrap();
    let Some(CloudRecord::Collection(stub)) = a.cloud_record(CATEGORY, &x).unwrap() else {
        panic!("collection record");
    };
    assert!(stub.name.is_none() && stub.color.is_none() && stub.order.is_none());
    assert!(stub.keys.is_empty());
    assert!(!stub.cloud.as_ref().unwrap().v);
    assert!(stub.drive_removed.as_ref().unwrap().v);
    assert!(a.cloud_record(ITEM, &i).unwrap().is_none());
    assert!(!a.cloud_preserves(ITEM, &i).unwrap());
    assert!(a.cloud_removed_collections().unwrap().contains(&x));
    // The local network still carries the whole collection, and nothing is deleted here.
    let sent = page(&a);
    assert_eq!(sent.collections[0].name.as_ref().unwrap().v, "Work");
    assert_eq!(all(&a).len(), 1);

    // Another device learns it and drops its own rows too, and keeps the collection.
    lan(&b, &a, "a");
    let remote = b.sync_categories().remove(0);
    assert_eq!(remote.name, "Work");
    assert!(!remote.cloud);
    assert_eq!(all(&b).len(), 1);
    assert!(!b.cloud_preserves(ITEM, &i).unwrap());
    let Some(CloudRecord::Collection(b_stub)) = b.cloud_record(CATEGORY, &x).unwrap() else {
        panic!("collection record");
    };
    assert!(b_stub.name.is_none());

    // A device that only reads the stub from Drive never shows a nameless collection.
    let c = open(dir.path(), 3);
    c.apply_library_page(
        "drive",
        &LibraryPage {
            v: 1,
            cursor: "0000000000000000.0".into(),
            collections: vec![*stub.clone()],
            ..LibraryPage::default()
        },
    )
    .unwrap();
    assert!(c.sync_categories().is_empty());

    // Turning backup on again puts the record back in full.
    a.set_category_backup(&work, true, false).unwrap();
    let Some(CloudRecord::Collection(back)) = a.cloud_record(CATEGORY, &x).unwrap() else {
        panic!("collection record");
    };
    assert_eq!(back.name.as_ref().unwrap().v, "Work");
    assert!(a.cloud_removed_collections().unwrap().is_empty());
    // A later turn-off that keeps Drive is not a removal.
    a.set_category_backup(&work, false, false).unwrap();
    assert!(a.cloud_removed_collections().unwrap().is_empty());
    assert!(a.cloud_preserves(ITEM, &i).unwrap());
}

#[test]
fn unsent_changes_counts_only_local_changes_no_other_device_has() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (open(dir.path(), 1), open(dir.path(), 2));
    let ideas = cat(&a, "Ideas");
    let one = text(&a, Some(&ideas), "one");
    text(&a, Some(&ideas), "two");
    assert_eq!(a.unsent_changes().unwrap(), 3);

    // A computer took everything.
    let sent = page(&a);
    b.apply_library_push("a", &sent).unwrap();
    a.library_acknowledge_push("b", &sent.cursor).unwrap();
    assert_eq!(a.unsent_changes().unwrap(), 0);

    a.set_favorite(&one.id, true).unwrap();
    assert_eq!(a.unsent_changes().unwrap(), 1);

    // Changes that came from another device are there already.
    let remote = b.sync_categories().remove(0).id;
    text(&b, Some(&remote), "from b");
    a.apply_library_page("b", &page(&b)).unwrap();
    assert_eq!(a.unsent_changes().unwrap(), 1);
}

#[test]
fn wipe_removes_the_library_files_and_what_others_saw_but_keeps_settings() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let ideas = cat(&a, "Ideas");
    let private = cat(&a, "Private");
    a.set_category_shared(&private, false).unwrap();
    text(&a, Some(&ideas), "shared text");
    text(&a, Some(&private), "private text");
    text(&a, None, "only in All");
    let photo = file(&a, &ideas, "photo.bin", b"pixels");
    let Payload::File { path, .. } = &photo.payload else {
        panic!("file item");
    };
    let path = path.clone();
    a.set_meta("cloud_backup_preferences", "{\"enabled\":true}")
        .unwrap();
    a.set_meta("cloud_account", "old").unwrap();
    a.set_meta("cloud_hub_rotation_x", "1").unwrap();
    a.set_meta("library_clock_offset", "7200000").unwrap();
    a.set_meta("shortcut_hint", "kept").unwrap();
    let sent = page(&a);
    a.library_acknowledge_push("peer", &sent.cursor).unwrap();
    let epoch = a.library_tip().unwrap();
    let events = a.subscribe();

    a.clear_for_new_account(&[("cloud_backup_preferences", "{\"enabled\":false}")])
        .unwrap();

    assert!(all(&a).is_empty());
    assert!(a.sync_categories().is_empty());
    for table in [
        "library_objects",
        "library_fields",
        "library_sent",
        "item_categories",
    ] {
        assert_eq!(count(&a, table), 0, "{table}");
    }
    assert!(!path.exists());
    assert!(a.thumbs_dir().is_dir());
    assert_eq!(a.try_meta("cloud_account").unwrap(), None);
    assert_eq!(a.try_meta("cloud_hub_rotation_x").unwrap(), None);
    assert_eq!(a.try_meta("library_clock_offset").unwrap(), None);
    assert_eq!(
        a.try_meta("cloud_backup_preferences").unwrap().as_deref(),
        Some("{\"enabled\":false}")
    );
    assert_eq!(
        a.try_meta("shortcut_hint").unwrap().as_deref(),
        Some("kept")
    );
    assert_ne!(a.library_tip().unwrap(), epoch);
    assert_eq!(a.unsent_changes().unwrap(), 0);
    assert!(events.try_iter().any(|e| e == ShelfEvent::CountsChanged));
    // Nothing of the old library is sent any more, on any route.
    let after = page(&a);
    assert!(after.full && after.collections.is_empty() && after.items.is_empty());
    assert!(a.cloud_next_record(ITEM, "").unwrap().is_none());

    // A missing total would make every file upload fail.
    assert_eq!(a.cloud_file_bytes().unwrap(), 0);

    // The device carries on as a fresh one.
    let fresh = cat(&a, "Fresh");
    text(&a, Some(&fresh), "new");
    assert_eq!(page(&a).items.len(), 1);
}

#[test]
fn a_database_that_lost_its_backup_total_gets_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    a.lock()
        .execute_batch(
            "INSERT INTO cloud_inventory(key, bytes, modified) VALUES ('blob', 40, 1), ('thumb', 2, 1);
             DELETE FROM cloud_file_usage;",
        )
        .unwrap();
    drop(a);
    let a = open(dir.path(), 1);
    assert_eq!(a.cloud_file_bytes().unwrap(), 42);
    assert_eq!(count(&a, "cloud_file_usage"), 1);
    drop(a);
    assert_eq!(count(&open(dir.path(), 1), "cloud_file_usage"), 1);
}

#[test]
fn a_copy_brings_back_all_collections_and_files_on_this_or_another_computer() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let ideas = cat(&a, "Ideas");
    let private = cat(&a, "Private");
    a.set_category_shared(&private, false).unwrap();
    let starred = text(&a, Some(&ideas), "starred");
    a.set_favorite(&starred.id, true).unwrap();
    text(&a, Some(&private), "private text");
    text(&a, None, "only in All");
    file(&a, &ideas, "photo.bin", b"pixels");
    let copy = dir.path().join("Slipstream copy.tar");
    let saved = a.write_copy(&copy, "Desk").unwrap();
    assert_eq!((saved.items, saved.collections, saved.files), (4, 2, 1));

    a.clear_for_new_account(&[]).unwrap();
    assert!(all(&a).is_empty());
    text(&a, None, "made after the wipe");

    for store in [&a, &open(dir.path(), 2)] {
        let restored = store.restore_copy(&copy, &[]).unwrap();
        assert_eq!(
            (restored.items, restored.collections, restored.files),
            (4, 2, 1)
        );
        assert_eq!(store.cloud_file_bytes().unwrap(), 0);
        let items = all(store);
        let mut texts: Vec<_> = items
            .iter()
            .map(|item| match &item.payload {
                Payload::File { path, name, .. } => {
                    assert!(path.starts_with(store.shelf_dir()), "{path:?}");
                    assert_eq!(fs::read(path).unwrap(), b"pixels");
                    name.clone()
                }
                payload => payload.as_text().unwrap().to_owned(),
            })
            .collect();
        texts.sort();
        assert_eq!(
            texts,
            ["only in All", "photo.bin", "private text", "starred"]
        );
        assert!(items.iter().any(|item| item.favorite));
        let mut categories = store.sync_categories();
        categories.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(
            categories
                .iter()
                .map(|c| (c.name.as_str(), c.shared))
                .collect::<Vec<_>>(),
            [("Ideas", true), ("Private", false)]
        );
        // Other devices take the restored library afresh, private collection excluded.
        let sent = page(store);
        assert!(sent.full);
        assert_eq!(sent.collections.len(), 1);
        // New changes still win over the restored stamps.
        let ideas = categories[0].id.clone();
        store
            .update_category(&ideas, Some("Renamed"), None)
            .unwrap();
        assert_eq!(
            page(store).collections[0].name.as_ref().unwrap().v,
            "Renamed"
        );
    }
}

#[test]
fn restore_refuses_other_files_and_copies_from_newer_versions() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    text(&a, None, "keep me");
    let other = dir.path().join("notes.txt");
    fs::write(&other, b"just some text").unwrap();
    let err = a.restore_copy(&other, &[]).unwrap_err().to_string();
    assert!(err.contains("not a Slipstream copy"), "{err}");

    let newer = dir.path().join("newer.tar");
    let json = br#"{"format":"slipstream-copy","v":2,"created":0,"device":"x","items":0,"collections":0,"files":[]}"#;
    let mut out = File::create(&newer).unwrap();
    tar_entry(&mut out, MANIFEST, json.len() as u64, &mut &json[..]).unwrap();
    out.write_all(&[0; 1024]).unwrap();
    drop(out);
    let err = a.restore_copy(&newer, &[]).unwrap_err().to_string();
    assert!(err.contains("newer Slipstream"), "{err}");
    assert_eq!(all(&a).len(), 1);
}

#[test]
fn a_device_with_a_new_library_is_told_everything_again() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (open(dir.path(), 1), open(dir.path(), 2));
    let ideas = cat(&a, "Ideas");
    text(&a, Some(&ideas), "one");
    b.apply_library_push("a", &page(&a)).unwrap();
    a.library_acknowledge_push("b", &page(&a).cursor).unwrap();
    a.apply_library_page("b", &page(&b)).unwrap();
    // A normal restart keeps what was sent.
    let next = b
        .library_changes(a.library_cursor("b").unwrap().as_deref(), 100)
        .unwrap();
    assert!(!next.full);
    a.apply_library_page("b", &next).unwrap();
    assert!(a.library_sent_cursor("b").unwrap().is_some());

    b.clear_for_new_account(&[]).unwrap();
    let fresh = b
        .library_changes(a.library_cursor("b").unwrap().as_deref(), 100)
        .unwrap();
    assert!(fresh.full);
    a.apply_library_page("b", &fresh).unwrap();
    assert_eq!(a.library_sent_cursor("b").unwrap(), None);
}

#[test]
fn truncated_copy_does_not_replace_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let b = open(dir.path(), 2);
    let saved = cat(&a, "Saved");
    file(
        &a,
        &saved,
        "attachment.bin",
        b"missing from the damaged archive",
    );
    text(&b, None, "keep me");
    let copy = dir.path().join("copy.tar");
    a.write_copy(&copy, "Desk").unwrap();

    let bytes = fs::read(&copy).unwrap();
    let mut tar = TarReader(io::Cursor::new(&bytes));
    let manifest_size = tar.expect(MANIFEST).unwrap();
    tar.skip(manifest_size).unwrap();
    let library_size = tar.expect(LIBRARY).unwrap();
    tar.skip(library_size).unwrap();
    let after_library = tar.0.position() as usize;

    let damage = dir.path().join("damaged.tar");
    // Both an unexpected EOF and a complete tar missing a promised entry are damaged copies.
    let mut missing_file = bytes[..after_library].to_vec();
    missing_file.extend([0; 1024]);
    for damaged in [
        &bytes[..after_library],
        &missing_file,
        &bytes[..bytes.len() - 512],
    ] {
        fs::write(&damage, damaged).unwrap();
        assert!(b.restore_copy(&damage, &[]).is_err());
        assert_eq!(all(&b)[0].payload.as_text(), Some("keep me"));
    }
}

#[test]
fn restore_that_runs_out_of_database_space_keeps_the_library_and_discards_new_files() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let b = open(dir.path(), 2);
    let saved = cat(&a, "Saved");
    file(
        &a,
        &saved,
        "attachment.bin",
        b"should not leak into the shelf directory",
    );
    text(&a, Some(&saved), &"large note ".repeat(200_000));
    text(&b, None, "keep me");
    {
        let conn = b.lock();
        let pages: u32 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
    }
    let before = b.stored_entries(None).unwrap();
    let copy = dir.path().join("copy.tar");
    a.write_copy(&copy, "Desk").unwrap();

    let error = b.restore_copy(&copy, &[]).unwrap_err();
    assert_eq!(
        error.storage_kind(),
        Some(StorageHealthKind::DiskFull),
        "{error}"
    );
    assert_eq!(all(&b)[0].payload.as_text(), Some("keep me"));
    assert_eq!(b.stored_entries(None).unwrap(), before);
}

#[test]
fn failing_to_record_the_new_account_rolls_back_the_wipe() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let saved = cat(&a, "Saved");
    let clip = file(&a, &saved, "attachment.bin", b"keep these bytes");
    let Payload::File { path, .. } = clip.payload else {
        panic!("file item");
    };
    a.set_meta("cloud_backup_preferences", "old-account")
        .unwrap();
    let tip = a.library_tip().unwrap();
    a.lock()
        .execute_batch(
            "CREATE TRIGGER fail_switch BEFORE INSERT ON meta
         WHEN new.key = 'cloud_backup_preferences' AND new.value = 'new-account'
         BEGIN SELECT RAISE(ABORT, 'could not write new preferences'); END;",
        )
        .unwrap();
    assert!(a
        .clear_for_new_account(&[("cloud_backup_preferences", "new-account")])
        .is_err());
    assert_eq!(
        a.try_meta("cloud_backup_preferences").unwrap().as_deref(),
        Some("old-account")
    );
    assert_eq!(a.library_tip().unwrap(), tip);
    assert!(a.get(&clip.id).is_some());
    assert_eq!(fs::read(&path).unwrap(), b"keep these bytes");
}

#[test]
fn restoring_on_another_computer_preserves_the_privacy_of_all() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let b = open(dir.path(), 2);
    let all = CategoryId("all".into());
    a.set_category_cloud(&all, true).unwrap();
    a.set_category_shared(&all, false).unwrap();
    let note = text(&a, None, "private All item");
    let uid = item_uid(&a, &note);
    let copy = dir.path().join("private.tar");
    a.write_copy(&copy, "Desk").unwrap();

    b.restore_copy(&copy, &[]).unwrap();

    assert!(b.get(&note.id).is_some());
    assert_eq!(b.category_shared(&all), Some(false));
    assert!(page(&b).items.is_empty());
    assert!(b.cloud_record(ITEM, &uid).unwrap().is_none());
}

#[test]
fn restoring_a_missing_attachment_never_opens_the_original_path() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let b = open(dir.path(), 2);
    let saved = cat(&a, "Saved");
    let original = dir.path().join("attachment.bin");
    let bytes = b"original";
    fs::write(&original, bytes).unwrap();
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    let clip = a
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                &original,
                bytes.len() as u64,
                "application/octet-stream",
                Some(sha256.clone()),
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(saved)),
        )
        .unwrap();
    fs::remove_file(&original).unwrap();
    let copy = dir.path().join("copy.tar");
    assert_eq!(a.write_copy(&copy, "Desk").unwrap().files, 0);
    // An unrelated file occupies the old path by the time another library restores the copy.
    fs::write(&original, b"unwanted").unwrap();
    b.restore_copy(&copy, &[]).unwrap();

    let item = b.get(&clip.id).unwrap();
    assert!(
        matches!(item.payload, Payload::PendingFile { sha256: ref hash, .. } if hash == &sha256),
        "restored item should look for its original bytes on a peer"
    );
    let uid = item_uid(&b, &item);
    assert!(b.cloud_pending_item(&uid).unwrap().is_some());
}

#[test]
fn copy_detects_an_attachment_that_grows_after_its_size_was_read() {
    let mut archive = Vec::new();
    let mut data = b"grew since metadata was read".as_slice();
    let error = tar_entry(&mut archive, "files/0", 4, &mut data).unwrap_err();
    assert!(error.to_string().contains("file changed"));
}

#[test]
fn copy_streams_a_large_attachment_and_restores_its_bytes() {
    use std::io::{Seek, SeekFrom};

    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), 1);
    let b = open(dir.path(), 2);
    let saved = cat(&a, "Saved");
    let original = dir.path().join("large.bin");
    let mut out = File::create(&original).unwrap();
    let size = 24 * 1024 * 1024 + 1;
    out.write_all(b"first").unwrap();
    out.seek(SeekFrom::Start(size - 4)).unwrap();
    out.write_all(b"last").unwrap();
    drop(out);
    let clip = a
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                &original,
                size,
                "application/octet-stream",
                None,
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(saved)),
        )
        .unwrap();

    let copy = dir.path().join("large.tar");
    assert_eq!(a.write_copy(&copy, "Desk").unwrap().files, 1);
    assert_eq!(b.restore_copy(&copy, &[]).unwrap().files, 1);
    let Payload::File { path, .. } = b.get(&clip.id).unwrap().payload else {
        panic!("file item");
    };
    let mut restored = File::open(&path).unwrap();
    assert_eq!(restored.metadata().unwrap().len(), size);
    let mut first = [0; 5];
    restored.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first");
    restored.seek(SeekFrom::End(-4)).unwrap();
    let mut last = [0; 4];
    restored.read_exact(&mut last).unwrap();
    assert_eq!(&last, b"last");
}
