use super::*;
use crate::ItemStore;

pub(super) fn make(dir: &Path, n: usize) -> SqliteStore {
    let store = SqliteStore::open_in_memory(&dir.join(n.to_string())).unwrap();
    store.library_set_device(&format!("{n:016x}{}", "0".repeat(48))).unwrap();
    store
}

fn cat(s: &SqliteStore, name: &str) -> CategoryId {
    s.sync_create_category(name, name, None).unwrap().category.id
}

fn text(s: &SqliteStore, cat: &CategoryId, text: &str) -> Item {
    s.insert_with_status(
        NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), crate::now_secs())
            .in_category(Some(cat.clone())), false,
    ).unwrap().0
}

fn transfer(a: &SqliteStore, b: &SqliteStore, peer: &str, limit: usize) {
    let mut since = b.library_cursor(peer).unwrap();
    loop {
        let page = a.library_changes(since.as_deref(), limit).unwrap();
        b.apply_library_page(peer, &page).unwrap();
        if !page.more {
            break;
        }
        since = Some(page.cursor);
    }
}

pub(super) fn snap(s: &SqliteStore) -> LibraryPage {
    let mut page = s.library_changes(None, 500).unwrap();
    assert!(!page.more);
    page.cursor.clear();
    page
}

#[test]
fn merges_fields_and_memberships_without_echo() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let x = cat(&a, "Ideas");
    let y = cat(&a, "Snippets");
    let original = text(&a, &x, "saved text");
    transfer(&a, &b, "a", 1);
    let remote = b.sync_changes(None, 500).unwrap().items.pop().unwrap().item;
    let bx = remote.category.unwrap();
    a.update_category(&x, Some("Renamed"), None).unwrap();
    b.update_category(&bx, None, Some(Some("#112233"))).unwrap();
    b.set_favorite(&remote.id, true).unwrap();
    a.update_item(&original.id, Some("edited text".into()), Some(Some("title".into()))).unwrap();
    a.add_category(&original.id, &y).unwrap();
    transfer(&b, &a, "b", 1);
    transfer(&a, &b, "a", 1);
    transfer(&b, &a, "b", 1);
    assert_eq!(snap(&a), snap(&b));
    let after = b.library_tip().unwrap();
    let phone = b.sync_cursor();
    transfer(&a, &b, "a-again", 1);
    assert_eq!(after, b.library_tip().unwrap());
    assert_eq!(phone, b.sync_cursor());
    assert_eq!(b.sync_item(&remote.id).unwrap().categories.len(), 2);
}

#[test]
fn first_merge_aliases_three_deep_with_reordered_pages() {
    let dir = tempfile::tempdir().unwrap();
    let stores = [make(dir.path(), 1), make(dir.path(), 2), make(dir.path(), 3)];
    for (s, name) in stores.iter().zip(["Ideas", " ideas ", "IDEAS"]) {
        let c = cat(s, name);
        text(s, &c, "same content");
    }
    for (src, dst) in [(0, 1), (1, 2), (2, 0), (0, 1), (2, 1), (1, 0)] {
        let s = &stores[src];
        let d = &stores[dst];
        let cat = s.library_changes(None, 1).unwrap();
        let item = s.library_changes(Some(&cat.cursor), 1).unwrap();
        d.apply_library_page("reordered", &item).unwrap();
        d.apply_library_page("reordered", &cat).unwrap();
    }
    for (src, dst) in [(1, 2), (2, 0), (0, 1), (1, 2)] {
        transfer(&stores[src], &stores[dst], &format!("s{src}"), 500);
    }
    let expected = snap(&stores[0]);
    assert_eq!(expected.collections.len(), 1);
    assert_eq!(expected.collections[0].aliases.len(), 2);
    assert_eq!(expected.items.len(), 1);
    assert_eq!(expected.items[0].aliases.len(), 2);
    for s in &stores[1..] {
        assert_eq!(snap(s), expected);
        assert_eq!(s.sync_changes(None, 500).unwrap().items.len(), 1);
    }
}

#[test]
fn newer_edit_or_add_resurrects_and_category_delete_keeps_content() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let x = cat(&a, "Ideas");
    let original = text(&a, &x, "body");
    transfer(&a, &b, "a", 500);
    let remote = b.sync_changes(None, 500).unwrap().items.pop().unwrap().item;
    let y = cat(&b, "Other");
    a.delete(&original.id).unwrap();
    // Simulate a strictly newer remote edit independently of wall-clock speed.
    let newer = now_ms_db() + 1000;
    b.lock().execute("UPDATE library_state SET millis = ?1", [newer]).unwrap();
    b.add_category(&remote.id, &y).unwrap();
    b.update_item(&remote.id, Some("edited body".into()), None).unwrap();
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(snap(&a).items[0].content.as_ref().unwrap().v.text.as_deref(), Some("edited body"));
    a.delete_category(&x).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(b.sync_changes(None, 500).unwrap().items[0].categories, vec![y]);
}

#[test]
fn received_history_uid_is_used_and_withdrawal_is_relayed() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (make(dir.path(), 1), make(dir.path(), 2), make(dir.path(), 3));
    let cat = cat(&a, "Ideas");
    let original = text(&a, &cat, "saved");
    let history = b.insert_with_status(
        NewItem::from_text(Lane::Clipboard, "saved", Origin::pc(None), crate::now_secs()), false
    ).unwrap().0;
    b.lock().execute("UPDATE items SET sync_uid = ?1 WHERE id = ?2",
                     params![original.id.0, history.id.0]).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(b.sync_changes(None, 500).unwrap().items[0].item.id, history.id);
    transfer(&b, &c, "b", 500);
    let before = a.library_tip().unwrap();
    a.lock().execute("UPDATE items SET text = '', secret_concealed = 1 WHERE id = ?1", [&original.id.0]).unwrap();
    let withdrawal = a.library_changes(Some(&before), 500).unwrap();
    assert!(withdrawal.items[0].content.is_none());
    assert_eq!(withdrawal.items[0].withdrawn.as_ref().map(|s| s.v), Some(true));
    transfer(&a, &b, "a", 500);
    transfer(&b, &c, "b", 500);
    assert!(b.is_empty() && c.is_empty());
    assert_eq!(snap(&a), snap(&b));
}

#[test]
fn legacy_migration_and_large_first_merge() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("old.db");
    {
        let mut conn = Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 19).unwrap();
        conn.execute_batch(
            "INSERT INTO categories(id, name, position) VALUES ('a', 'Ideas', 0), ('b', 'Other', 1);
             INSERT INTO items(seq,id,kind,lane,ptype,text,origin_device,created_at,category) VALUES
                    (1,'legacy','text','clipboard','text','old','PC',1,'a'),
                    (2,'it-22-a1b2c3d4e5f6','text','clipboard','text','unique','PC',2,'a');
             INSERT INTO item_categories(item_id,category_id) VALUES
                    ('legacy','a'),('legacy','b'),('it-22-a1b2c3d4e5f6','a');",
        ).unwrap();
    }
    let a = SqliteStore::open(&db, &dir.path().join("1")).unwrap();
    let b = make(dir.path(), 2);
    let page = snap(&a);
    assert!(page.items.iter().any(|i| i.uid == "it-22-a1b2c3d4e5f6"));
    assert!(page.items.iter().any(|i| hex(&i.uid, 32) && i.memberships.len() == 2));
    let selected = CategoryId("a".into());
    let seed_start = std::time::Instant::now();
    for n in 0..4998 {
        text(&a, &selected, &format!("item {n}"));
    }
    let merge_start = std::time::Instant::now();
    transfer(&a, &b, "a", 500);
    eprintln!("5000 fixtures: seed {:?}, merge {:?}", merge_start - seed_start, merge_start.elapsed());
    assert_eq!(b.len(), 5000);
}

#[test]
fn private_memberships_and_far_future_clock_are_local() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let x = cat(&a, "Ideas");
    let original = text(&a, &x, "saved");
    transfer(&a, &b, "a", 500);
    let bx = b.sync_changes(None, 500).unwrap().categories[0].id.clone();
    b.set_category_shared(&bx, false).unwrap();
    a.update_item(&original.id, Some("other computer".into()), None).unwrap();
    transfer(&a, &b, "a", 500);
    let local = b.list(&Query::All, 5, 0);
    assert!(local.iter().any(|i| i.payload == Payload::Text("saved".into())));
    assert!(snap(&b).items.is_empty());
    let mut page = a.library_changes(None, 500).unwrap();
    page.collections[0].name.as_mut().unwrap().t = "fffffffffffe-0000-0000000000000001".into();
    let c = make(dir.path(), 3);
    c.apply_library_page("a", &page).unwrap();
    assert_eq!(c.categories()[0].name, "Ideas");
    let clock: i64 = c.lock().query_row("SELECT millis FROM library_state", [], |r| r.get(0)).unwrap();
    assert!(clock < now_ms_db() + CLOCK_SKEW);
}


#[test]
fn local_write_paths_stamp_library_fields_and_leave_history_local() {
    let dir = tempfile::tempdir().unwrap();
    let s = make(dir.path(), 1);
    let a = cat(&s, "Work");
    let b = cat(&s, "Personal");
    let original = text(&s, &a, "one");
    let initial = snap(&s).items.pop().unwrap();
    s.add_category(&original.id, &b).unwrap();
    let added = snap(&s).items.pop().unwrap();
    assert_eq!(added.memberships.len(), 2);
    assert_eq!(initial.content, added.content);
    s.remove_category(&original.id, &b).unwrap();
    assert!(snap(&s).items[0].memberships.values().any(|f| !f.v));
    s.set_category(&original.id, Some(b.clone())).unwrap();
    s.set_favorite(&original.id, true).unwrap();
    s.update_item(&original.id, Some("two".into()), Some(Some("title".into()))).unwrap();
    s.set_rich_formats(&original.id, Some(b"<b>two</b>"), None).unwrap();
    let edited = snap(&s).items.pop().unwrap();
    assert!(edited.favorite.as_ref().unwrap().v);
    assert!(edited.favorite.unwrap().t > initial.favorite.unwrap().t);
    assert_eq!(edited.title.unwrap().v.as_deref(), Some("title"));
    assert_eq!(edited.content.unwrap().v.formats["html"], STANDARD.encode(b"<b>two</b>"));
    let tip = s.library_tip().unwrap();
    s.touch_used(&original.id, 1).unwrap();
    s.set_hidden_from_history(&original.id, true).unwrap();
    assert_eq!(tip, s.library_tip().unwrap());

    let now = crate::now_secs();
    let mut quick = NewItem::from_text(Lane::QuickSend, "temporary", Origin::pc(None), now);
    quick.expires_at = Some(now + 60);
    let quick = s.insert_with_status(quick, false).unwrap().0;
    assert_eq!(tip, s.library_tip().unwrap());
    s.save_quick_send(&quick.id, Some(a.clone()), now).unwrap();
    assert!(snap(&s).items.iter().any(|i| i.content.as_ref().and_then(|c| c.v.text.as_deref()) == Some("temporary")
                                     && i.uid != quick.id.0));
    s.save_quick_send(&quick.id, Some(b.clone()), now).unwrap();
    assert!(snap(&s).items.iter().any(|i| i.content.as_ref().and_then(|c| c.v.text.as_deref()) == Some("temporary")
                                     && i.memberships.len() == 2));

    let mut dictation = NewItem::from_text(Lane::Clipboard, "dictation", Origin::pc(None), now);
    dictation.origin.grain_dictation_id = Some("unique-dictation".into());
    let dictation = s.insert_grain_dictation(dictation).unwrap().unwrap();
    let grain = s.grain_category_id().unwrap();
    s.update_category(&CategoryId(grain.clone()), Some("Dictations"), None).unwrap();
    assert_eq!(s.grain_category_id().as_deref(), Some(grain.as_str()));
    assert!(snap(&s).items.iter().any(|i| i.uid == dictation.id.0));

    s.set_category(&original.id, None).unwrap();
    s.set_favorite(&original.id, false).unwrap();
    let tip = s.library_tip().unwrap();
    s.delete(&original.id).unwrap();
    let policy = RetentionPolicy { clipboard_max_age_secs: 0, ..RetentionPolicy::default() };
    s.try_sweep(now + 600, &policy).unwrap();
    assert_eq!(tip, s.library_tip().unwrap());
}

#[test]
fn rename_to_existing_name_keeps_both_collections() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let first = cat(&a, "First");
    let second = cat(&a, "Second");
    text(&a, &first, "first");
    text(&a, &second, "second");
    a.update_category(&first, Some("Second"), None).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(b.categories().iter().filter(|c| c.name == "Second").count(), 2);
    assert_eq!(b.len(), 2);
}

#[test]
fn selection_from_a_restored_backup_merges_and_expired_tombstones_can_revive() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restored.db");
    let blobs = dir.path().join("restored");
    let a = SqliteStore::open(&db, &blobs).unwrap();
    let b = make(dir.path(), 2);
    let cat = cat(&a, "Backed up");
    let original = text(&a, &cat, "saved");
    transfer(&a, &b, "a", 500);
    let backup = dir.path().join("backup.db");
    let original_tip = a.library_tip().unwrap();
    drop(a);
    std::fs::copy(&db, &backup).unwrap();
    let a = SqliteStore::open(&db, &blobs).unwrap();
    assert!(a.library_changes(Some(&original_tip), 500).unwrap().full);
    a.delete(&original.id).unwrap();
    let tombstone_tip = a.library_tip().unwrap();
    let past = now_ms_db() - RETENTION - 1;
    a.lock().execute("UPDATE library_objects SET removed_at = ?1 WHERE kind = 1", [past]).unwrap();
    assert!(a.library_changes(Some(&tombstone_tip), 500).unwrap().full);
    assert!(snap(&a).items.is_empty());
    transfer(&b, &a, "b", 500);
    assert_eq!(a.len(), 1);
    drop(a);
    std::fs::copy(&backup, &db).unwrap();
    let restored = SqliteStore::open(&db, &blobs).unwrap();
    assert!(restored.library_changes(Some(&original_tip), 500).unwrap().full);
    assert_eq!(restored.len(), 1);
}

#[test]
fn unavailable_reference_cannot_delete_another_computers_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let category = cat(&a, "Files");
    let path = dir.path().join("reference.txt");
    let bytes = b"data";
    std::fs::write(&path, bytes).unwrap();
    let original = a.insert_with_status(NewItem::from_file(
        Lane::Clipboard, path.clone(), bytes.len() as u64, "text/plain".into(), None,
        Origin::pc(None), crate::now_secs()).in_category(Some(category)), false).unwrap().0;
    transfer(&a, &b, "a", 500);
    let pending = b.library_pending("a", "", 20).unwrap().pop().unwrap();
    assert!(b.library_complete(&pending, &mut &bytes[..]).unwrap());
    std::fs::remove_file(path).unwrap();
    assert!(a.library_blob(&original.id.0, &pending.sha256, 100).unwrap().is_none());
    transfer(&a, &b, "a-new-session", 500);
    assert_eq!(b.len(), 1);
    assert!(b.library_blob(&original.id.0, &pending.sha256, 100).unwrap().is_some());
}

