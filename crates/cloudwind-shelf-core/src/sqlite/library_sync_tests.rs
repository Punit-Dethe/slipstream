use super::*;
use crate::ItemStore;

pub(super) fn make(dir: &Path, n: usize) -> SqliteStore {
    let store = SqliteStore::open_in_memory(&dir.join(n.to_string())).unwrap();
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

fn text(s: &SqliteStore, cat: &CategoryId, text: &str) -> Item {
    s.insert_with_status(
        NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), crate::now_secs())
            .in_category(Some(cat.clone())),
        false,
    )
    .unwrap()
    .0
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
fn idle_reshare_check_resumes_for_new_work_and_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let a = SqliteStore::open_in_state_dir(&local).unwrap();
    let b = make(dir.path(), 2);
    let category = cat(&a, "Notes");
    a.set_category_shared(&category, false).unwrap();
    transfer(&b, &a, "b", 50);
    assert!(!a.library_finish_reshare().unwrap());
    assert_eq!(
        a.reshare_checked_at.load(Ordering::Relaxed),
        a.lock().total_changes()
    );

    a.set_category_shared(&category, true).unwrap();
    assert!(!a.library_finish_reshare().unwrap());
    assert_eq!(a.reshare_checked_at.load(Ordering::Relaxed), u64::MAX);
    drop(a);

    // The other device remains offline. The fallback should finish the persisted work.
    let a = SqliteStore::open_in_state_dir(&local).unwrap();
    a.lock()
        .execute(
            "UPDATE library_fields SET value = '0' WHERE kind = 0 AND field = ?1",
            [super::super::library_sync_schema::RESHARE],
        )
        .unwrap();
    assert!(a.library_finish_reshare().unwrap());
    assert_eq!(
        a.reshare_checked_at.load(Ordering::Relaxed),
        a.lock().total_changes()
    );
    assert!(!a.library_finish_reshare().unwrap());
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
    a.update_item(
        &original.id,
        Some("edited text".into()),
        Some(Some("title".into())),
    )
    .unwrap();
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

fn rows_and_unknown(s: &SqliteStore) -> (i64, i64) {
    s.lock()
        .query_row(
            "SELECT count(*), COALESCE(sum(sync_uid NOT IN (SELECT uid FROM library_objects)), 0)
             FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

/// Two devices that copied the same thing, then file both copies in the same collection.
#[test]
fn joining_two_copies_leaves_one_that_every_device_has() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let ideas = cat(&a, "Ideas");
    transfer(&a, &b, "a", 50);
    let there = b.categories()[0].id.clone();
    let copy = |s: &SqliteStore, at: u64| {
        s.insert_with_status(
            NewItem::from_text(Lane::Clipboard, "same", Origin::pc(None), at),
            false,
        )
        .unwrap()
        .0
    };
    let first = copy(&a, crate::now_secs() - 500);
    let second = copy(&b, crate::now_secs());
    transfer(&a, &b, "a", 50);
    assert_eq!(rows_and_unknown(&b), (2, 0));
    a.add_category(&first.id, &ideas).unwrap();
    b.add_category(&second.id, &there).unwrap();
    transfer(&a, &b, "a", 50);
    transfer(&b, &a, "b", 50);
    transfer(&a, &b, "a", 50);
    for s in [&a, &b] {
        assert_eq!(rows_and_unknown(s), (1, 0));
    }
    assert_eq!(visible(&b).created_at, second.created_at);
    assert_eq!(visible(&a).payload, visible(&b).payload);
}

/// What an earlier version left behind.
#[test]
fn copies_left_without_an_identity_are_settled_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shelf.db");
    let blobs = dir.path().join("blobs");
    {
        let s = SqliteStore::open(&path, &blobs).unwrap();
        for (text, at) in [("kept", 100), ("extra", 200), ("alone", 300)] {
            s.insert_with_status(
                NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), at),
                false,
            )
            .unwrap();
        }
        s.lock()
            .execute_batch(
                "UPDATE library_state SET applying = 1;
                 UPDATE items SET text = 'kept',
                     dedupe_key = (SELECT dedupe_key FROM items WHERE text = 'kept')
                     WHERE text = 'extra';
                 UPDATE items SET sync_uid = 'gone' || seq WHERE created_at IN (200, 300);
                 UPDATE library_state SET applying = 0;
                 DELETE FROM meta WHERE key = 'library_extras_v1';",
            )
            .unwrap();
        assert_eq!(rows_and_unknown(&s), (3, 2));
    }
    let s = SqliteStore::open(&path, &blobs).unwrap();
    assert_eq!(rows_and_unknown(&s), (2, 0));
    let sent = s.library_changes(None, 50).unwrap();
    assert!(sent.items.iter().any(|item| item
        .content
        .as_ref()
        .is_some_and(|c| c.v.text.as_deref() == Some("alone"))));
}

#[test]
fn first_merge_aliases_three_deep_with_reordered_pages() {
    let dir = tempfile::tempdir().unwrap();
    let stores = [
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    ];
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
fn late_clip_feed_cannot_restore_a_deleted_library_item() {
    use crate::sqlite::peer_feed::FeedCursor;

    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let original = text(&a, &cat(&a, "Ideas"), "deleted shared text");
    let uid = snap(&a).items[0].uid.clone();
    a.delete(&original.id).unwrap();
    transfer(&a, &b, "a", 500);

    let cursor = FeedCursor::parse("00000000000000000000000000000000.1").unwrap();
    let old_copy = NewItem::from_text(Lane::Clipboard, "deleted shared text", Origin::device("A"), 1);
    let received = b
        .commit_peer_feed("a", &cursor, vec![(1, uid, old_copy, Default::default())], &[])
        .unwrap();

    assert!(received.is_empty());
    assert!(b.is_empty());
    assert!(b.peer_receive_cursor("a").unwrap() == Some(cursor));
}

#[test]
fn clip_feed_refreshes_the_canonical_library_item_for_an_alias() {
    use crate::sqlite::peer_feed::FeedCursor;

    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    text(&a, &cat(&a, "Ideas"), "same shared text");
    text(&b, &cat(&b, "Ideas"), "same shared text");
    transfer(&a, &b, "a", 500);
    let saved = snap(&b).items.pop().unwrap();
    let alias = saved.aliases[0].clone();

    let cursor = FeedCursor::parse("00000000000000000000000000000000.1").unwrap();
    let copy = NewItem::from_text(Lane::Clipboard, "same shared text", Origin::device("A"), 1);
    let id = b.list(&Query::All, 1, 0)[0].id.clone();
    let received = b
        .commit_peer_feed("a", &cursor, vec![(1, alias, copy, Default::default())], &[])
        .unwrap();

    assert_eq!(received[0].1.id, id);
    assert_eq!(b.len(), 1);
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
    b.lock()
        .execute("UPDATE library_state SET millis = ?1", [newer])
        .unwrap();
    b.add_category(&remote.id, &y).unwrap();
    b.update_item(&remote.id, Some("edited body".into()), None)
        .unwrap();
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(
        snap(&a).items[0]
            .content
            .as_ref()
            .unwrap()
            .v
            .text
            .as_deref(),
        Some("edited body")
    );
    a.delete_category(&x).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(
        b.sync_changes(None, 500).unwrap().items[0].categories,
        vec![y]
    );
}

#[test]
fn received_history_uid_is_used_and_withdrawal_is_relayed() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    );
    let cat = cat(&a, "Ideas");
    let original = text(&a, &cat, "saved");
    let history = b
        .insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                "saved",
                Origin {
                    desktop_peer: true,
                    ..Origin::pc(None)
                },
                crate::now_secs(),
            ),
            false,
        )
        .unwrap()
        .0;
    b.lock()
        .execute(
            "UPDATE items SET sync_uid = ?1 WHERE id = ?2",
            params![original.id.0, history.id.0],
        )
        .unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(
        b.sync_changes(None, 500).unwrap().items[0].item.id,
        history.id
    );
    transfer(&b, &c, "b", 500);
    let before = a.library_tip().unwrap();
    a.lock()
        .execute(
            "UPDATE items SET text = '', secret_concealed = 1 WHERE id = ?1",
            [&original.id.0],
        )
        .unwrap();
    let withdrawal = a.library_changes(Some(&before), 500).unwrap();
    assert!(withdrawal.items[0].content.is_none());
    assert_eq!(
        withdrawal.items[0].withdrawn.as_ref().map(|s| s.v),
        Some(true)
    );
    transfer(&a, &b, "a", 500);
    transfer(&b, &c, "b", 500);
    assert!(b.is_empty() && c.is_empty());
    assert_eq!(snap(&a).items, snap(&b).items);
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
    assert!(page
        .items
        .iter()
        .any(|i| hex(&i.uid, 32) && i.memberships.len() == 3 && i.memberships["all"].v));
    let selected = CategoryId("a".into());
    let seed_start = std::time::Instant::now();
    for n in 0..4998 {
        text(&a, &selected, &format!("item {n}"));
    }
    let merge_start = std::time::Instant::now();
    transfer(&a, &b, "a", 500);
    eprintln!(
        "5000 fixtures: seed {:?}, merge {:?}",
        merge_start - seed_start,
        merge_start.elapsed()
    );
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
    b.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    a.update_item(&original.id, Some("other computer".into()), None)
        .unwrap();
    transfer(&a, &b, "a", 500);
    let local = b.list(&Query::All, 5, 0);
    assert!(local
        .iter()
        .any(|i| i.payload == Payload::Text("saved".into())));
    assert!(snap(&b).items.is_empty());
    let mut page = a.library_changes(None, 500).unwrap();
    page.collections[0].name.as_mut().unwrap().t = "fffffffffffe-0000-0000000000000001".into();
    let c = make(dir.path(), 3);
    c.apply_library_page("a", &page).unwrap();
    assert_eq!(c.categories()[0].name, "Ideas");
    let clock: i64 = c
        .lock()
        .query_row("SELECT millis FROM library_state", [], |r| r.get(0))
        .unwrap();
    assert!(clock < now_ms_db() + CLOCK_SKEW);
}

#[test]
fn local_write_paths_stamp_library_fields_and_retention_stays_local() {
    let dir = tempfile::tempdir().unwrap();
    let s = make(dir.path(), 1);
    let a = cat(&s, "Work");
    let b = cat(&s, "Personal");
    let original = text(&s, &a, "one");
    let initial = snap(&s).items.pop().unwrap();
    s.add_category(&original.id, &b).unwrap();
    let added = snap(&s).items.pop().unwrap();
    assert_eq!(added.memberships.len(), 3);
    assert_eq!(initial.content, added.content);
    s.remove_category(&original.id, &b).unwrap();
    assert!(snap(&s).items[0].memberships.values().any(|f| !f.v));
    s.set_category(&original.id, Some(b.clone())).unwrap();
    s.set_favorite(&original.id, true).unwrap();
    s.update_item(&original.id, Some("two".into()), Some(Some("title".into())))
        .unwrap();
    s.set_rich_formats(&original.id, Some(b"<b>two</b>"), None)
        .unwrap();
    let edited = snap(&s).items.pop().unwrap();
    assert!(edited.favorite.as_ref().unwrap().v);
    assert!(edited.favorite.unwrap().t > initial.favorite.unwrap().t);
    assert_eq!(edited.title.unwrap().v.as_deref(), Some("title"));
    assert_eq!(
        edited.content.unwrap().v.formats["html"],
        STANDARD.encode(b"<b>two</b>")
    );
    let tip = s.library_tip().unwrap();
    s.touch_used(&original.id, 1).unwrap();
    assert_eq!(tip, s.library_tip().unwrap());
    s.set_hidden_from_history(&original.id, true).unwrap();
    assert_ne!(tip, s.library_tip().unwrap());
    assert!(!snap(&s).items[0].memberships["all"].v);
    let tip = s.library_tip().unwrap();

    let now = crate::now_secs();
    let mut quick = NewItem::from_text(Lane::QuickSend, "temporary", Origin::pc(None), now);
    quick.expires_at = Some(now + 60);
    let quick = s.insert_with_status(quick, false).unwrap().0;
    assert_eq!(tip, s.library_tip().unwrap());
    s.save_quick_send(&quick.id, Some(a.clone()), now).unwrap();
    assert!(snap(&s)
        .items
        .iter()
        .any(
            |i| i.content.as_ref().and_then(|c| c.v.text.as_deref()) == Some("temporary")
                && i.uid != quick.id.0
        ));
    s.save_quick_send(&quick.id, Some(b.clone()), now).unwrap();
    assert!(snap(&s)
        .items
        .iter()
        .any(
            |i| i.content.as_ref().and_then(|c| c.v.text.as_deref()) == Some("temporary")
                && i.memberships.len() == 3
        ));

    let mut dictation = NewItem::from_text(Lane::Clipboard, "dictation", Origin::pc(None), now);
    dictation.origin.grain_dictation_id = Some("unique-dictation".into());
    let dictation = s.insert_grain_dictation(dictation).unwrap().unwrap();
    let grain = s.grain_category_id().unwrap();
    s.update_category(&CategoryId(grain.clone()), Some("Dictations"), None)
        .unwrap();
    assert_eq!(s.grain_category_id().as_deref(), Some(grain.as_str()));
    assert_eq!(s.category_shared(&CategoryId(grain)), Some(false));
    assert!(!snap(&s).items.iter().any(|i| i.uid == dictation.id.0));

    s.set_category(&original.id, None).unwrap();
    s.set_favorite(&original.id, false).unwrap();
    let tip = s.library_tip().unwrap();
    s.delete(&original.id).unwrap();
    assert_ne!(tip, s.library_tip().unwrap());
    let tip = s.library_tip().unwrap();
    let policy = RetentionPolicy {
        clipboard_max_age_secs: 0,
        ..RetentionPolicy::default()
    };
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
    assert_eq!(
        b.categories().iter().filter(|c| c.name == "Second").count(),
        2
    );
    assert_eq!(b.len(), 2);
}

#[test]
fn selection_from_a_restored_backup_merges_and_expired_tombstones_can_revive() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restored.db");
    let blobs = dir.path().join("restored");
    let a = SqliteStore::open(&db, &blobs).unwrap();
    let b = make(dir.path(), 2);
    let category = cat(&a, "Backed up");
    let original = text(&a, &category, "saved");
    transfer(&a, &b, "a", 500);
    let backup = dir.path().join("backup.db");
    let original_tip = a.library_tip().unwrap();
    a.lock()
        .execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
        .unwrap();
    a.update_item(&original.id, None, Some(Some("later edit".into())))
        .unwrap();
    let lost_cursor = a.library_tip().unwrap();
    drop(a);
    let a = SqliteStore::open(&db, &blobs).unwrap();
    assert!(!a.library_changes(Some(&original_tip), 500).unwrap().full);
    assert!(!a.library_changes(Some(&lost_cursor), 500).unwrap().full);
    a.delete(&original.id).unwrap();
    let tombstone_tip = a.library_tip().unwrap();
    let past = now_ms_db() - RETENTION - 1;
    a.lock()
        .execute(
            "UPDATE library_objects SET removed_at = ?1 WHERE kind = 1",
            [past],
        )
        .unwrap();
    assert!(a.library_changes(Some(&tombstone_tip), 500).unwrap().full);
    assert!(snap(&a).items.is_empty());
    transfer(&b, &a, "b", 500);
    assert_eq!(a.len(), 1);
    drop(a);
    std::fs::copy(&backup, &db).unwrap();
    let restored = SqliteStore::open(&db, &blobs).unwrap();
    for name in ["After restore A", "After restore B", "After restore C"] {
        cat(&restored, name);
    }
    assert!(
        restored
            .library_changes(Some(&lost_cursor), 500)
            .unwrap()
            .full
    );
    assert!(
        !restored
            .library_changes(Some(&original_tip), 500)
            .unwrap()
            .full
    );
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
    let original = a
        .insert_with_status(
            NewItem::from_file(
                Lane::Clipboard,
                path.clone(),
                bytes.len() as u64,
                "text/plain",
                None,
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(category)),
            false,
        )
        .unwrap()
        .0;
    transfer(&a, &b, "a", 500);
    let pending = b.library_pending("a", "", 20).unwrap().pop().unwrap();
    assert!(b.library_complete(&pending, &mut &bytes[..]).unwrap());
    std::fs::remove_file(path).unwrap();
    assert!(a
        .library_blob(&original.id.0, &pending.sha256, 100)
        .unwrap()
        .is_none());
    transfer(&a, &b, "a-new-session", 500);
    assert_eq!(b.len(), 1);
    assert!(b
        .library_blob(&original.id.0, &pending.sha256, 100)
        .unwrap()
        .is_some());
}

#[test]
fn pending_file_is_searchable_and_keeps_its_place_and_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let first = cat(&a, "First");
    cat(&a, "Second");
    let original = owned_clip(&a, &first, true);
    text(&a, &first, "nearby");
    transfer(&a, &b, "a", 500);

    let find = || b.list(&Query::Search("saved.pdf".into()), 10, 0).remove(0);
    let pending = find();
    assert!(pending.payload.is_pending());
    assert_eq!(pending.payload.size(), 19);
    assert_eq!(pending.payload.file_name(), Some("saved.pdf"));
    let second = b
        .categories()
        .into_iter()
        .find(|cat| cat.name == "Second")
        .unwrap()
        .id;
    b.set_category(&pending.id, Some(second.clone())).unwrap();
    b.update_item(&pending.id, None, Some(Some("My PDF".into())))
        .unwrap();
    transfer(&b, &a, "b", 500);
    let edited = a.get(&original.id).unwrap();
    assert_eq!(edited.custom_title.as_deref(), Some("My PDF"));
    assert!(edited.has_category(
        &a.categories()
            .into_iter()
            .find(|cat| cat.name == "Second")
            .unwrap()
            .id
    ));

    let order = || {
        b.list(&Query::All, 10, 0)
            .into_iter()
            .map(|item| item.id)
            .collect::<Vec<_>>()
    };
    let before = order();
    assert_eq!(fetch_from(&a, &b, "a"), 1);
    assert_eq!(find().id, pending.id);
    assert_eq!(order(), before);
    assert_eq!(find().custom_title.as_deref(), Some("My PDF"));
    assert!(!find().payload.is_pending());
    assert_eq!(b.list(&Query::Category(second), 10, 0)[0].id, pending.id);
}

#[test]
fn live_clip_body_completes_a_matching_pending_library_card() {
    use crate::sqlite::peer_feed::{FeedCursor, PendingClip};

    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    owned_clip(&a, &cat(&a, "Files"), true);
    transfer(&a, &b, "a", 500);
    let card = visible(&b);
    let pending = b.library_pending("a", "", 1).unwrap().pop().unwrap();
    assert!(card.payload.is_pending());
    b.update_item(&card.id, None, Some(Some("Keep this title".into())))
        .unwrap();

    let cursor = FeedCursor::parse("00000000000000000000000000000000.1").unwrap();
    let clip = PendingClip { seq: 1, sha: pending.sha256.clone(), entry: Vec::new(), failures: 0 };
    b.commit_peer_feed("a", &cursor, Vec::new(), &[clip]).unwrap();
    let (path, hash) = b
        .write_owned_file_from("saved.pdf", &mut &b"verified file bytes"[..], pending.size)
        .unwrap();
    let received = NewItem::from_file(
        Lane::Clipboard, path, pending.size, "application/pdf", Some(hash), Origin::device("A"), 1,
    );
    b.finish_peer_blob("a", 1, &pending.uid, received, Default::default()).unwrap();

    let card = b.get(&card.id).unwrap();
    assert!(!card.payload.is_pending());
    assert_eq!(card.custom_title.as_deref(), Some("Keep this title"));
    assert!(b.library_pending("a", "", 1).unwrap().is_empty());
}

#[test]
fn deleting_a_pending_file_is_synced_and_late_bytes_do_not_restore_it() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let category = cat(&a, "Files");
    let original = owned_clip(&a, &category, true);
    transfer(&a, &b, "a", 500);
    let item = visible(&b);
    let pending = b.library_pending("a", "", 1).unwrap().pop().unwrap();
    assert!(b
        .library_blob(&pending.uid, &pending.sha256, 100)
        .unwrap()
        .is_none());
    assert!(b.pending_thumbnail_jobs(0).unwrap().1.is_empty());
    b.delete(&item.id).unwrap();
    transfer(&b, &a, "b", 500);
    assert!(a.get(&original.id).is_none());
    let _ = b
        .library_complete(&pending, &mut &b"verified file bytes"[..])
        .unwrap();
    assert!(b.get(&item.id).is_none());
}

#[test]
fn a_file_that_history_let_go_is_not_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let path = dir.path().join("large.bin");
    std::fs::write(&path, b"data").unwrap();
    let origin = Origin::pc(None);
    let now = crate::now_secs();
    a.insert(NewItem::from_file(
        Lane::Clipboard,
        path,
        4,
        "application/octet-stream",
        None,
        origin,
        now,
    ))
    .unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(b.library_pending("a", "", 20).unwrap().len(), 1);
    // Files stay in History for a number of days.
    assert_eq!(b.sweep(now + 400 * 86_400, &Default::default()), 1);
    assert_eq!(b.len(), 0);
    let waiting: i64 = b
        .lock()
        .query_row("SELECT count(*) FROM library_pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(waiting, 0);
}

fn owned_clip(source: &SqliteStore, category: &CategoryId, as_file: bool) -> Item {
    if !as_file {
        return text(source, category, "old body");
    }
    let bytes = b"verified file bytes";
    let (path, hash) = source
        .write_owned_file_from("saved.pdf", &mut &bytes[..], bytes.len() as u64)
        .unwrap();
    source
        .insert_with_status(
            NewItem::from_file(
                Lane::Clipboard,
                path,
                bytes.len() as u64,
                "application/pdf",
                Some(hash),
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(category.clone())),
            false,
        )
        .unwrap()
        .0
}

fn fetch_from(source: &SqliteStore, dest: &SqliteStore, source_name: &str) -> usize {
    dest.library_pending(source_name, "", 500)
        .unwrap()
        .into_iter()
        .map(|pending| {
            let Some(mut blob) = source
                .library_blob(&pending.uid, &pending.sha256, 1 << 20)
                .unwrap()
            else {
                return 0;
            };
            usize::from(dest.library_complete(&pending, &mut blob.body).unwrap())
        })
        .sum()
}

fn moment(s: &SqliteStore, offset: i64) {
    s.lock()
        .execute(
            "UPDATE library_state SET millis = ?1, counter = 0",
            [now_ms_db() + offset],
        )
        .unwrap();
}

fn visible(store: &SqliteStore) -> Item {
    let mut items = store.sync_changes(None, 500).unwrap().items;
    assert_eq!(items.len(), 1);
    items.pop().unwrap().item
}

fn assert_revival(store: &SqliteStore, as_file: bool) {
    let item = visible(store);
    assert_eq!(item.custom_title.as_deref(), Some("title after delete"));
    assert!(item.favorite);
    assert_eq!(store.sync_item(&item.id).unwrap().categories.len(), 2);
    if as_file {
        let Payload::File { path, .. } = item.payload else {
            panic!("expected file payload")
        };
        assert_eq!(std::fs::read(path).unwrap(), b"verified file bytes");
    } else {
        assert_eq!(item.payload, Payload::Text("new body".into()));
    }
}

fn fire_delete_edit(as_file: bool, offline_after_edit: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, phone, c) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
        make(dir.path(), 4),
    );
    let slot = cat(&a, "First");
    let extra = cat(&a, "Second");
    let original = owned_clip(&a, &slot, as_file);
    a.add_category(&original.id, &extra).unwrap();
    a.set_favorite(&original.id, true).unwrap();
    let old_path = match &original.payload {
        Payload::File { path, .. } => Some(path.clone()),
        _ => None,
    };
    for store in [&b, &phone, &c] {
        transfer(&a, store, "pc1", 500);
        fetch_from(&a, store, "pc1");
    }
    let on_b = visible(&b);
    moment(&phone, 10_000);
    phone.delete(&visible(&phone).id).unwrap();
    moment(&b, 20_000);
    b.update_item(
        &on_b.id,
        (!as_file).then(|| "new body".into()),
        Some(Some("title after delete".into())),
    )
    .unwrap();
    transfer(&phone, &a, "phone", 500);
    transfer(&phone, &c, "phone", 500);
    assert!(a.is_empty() && c.is_empty());
    if let Some(path) = old_path {
        assert!(!path.exists(), "the first computer removed the owned file");
    }
    transfer(&b, &a, "pc2", 500);
    transfer(&a, &c, "pc1", 500);
    if as_file {
        assert!(
            visible(&a).payload.is_pending() && visible(&c).payload.is_pending(),
            "metadata is visible before the file arrives"
        );
        assert_eq!(fetch_from(&a, &c, "pc1"), 0);
        if offline_after_edit {
            let pending = a.library_pending("pc2", "", 500).unwrap()[0].clone();
            assert!(a
                .library_blob(&pending.uid, &pending.sha256, 1 << 20)
                .unwrap()
                .is_none());
            assert!(a
                .library_pending("pc2", "", 500)
                .unwrap()
                .contains(&pending));
        }
        assert_eq!(fetch_from(&b, &a, "pc2"), 1);
        assert_eq!(fetch_from(&a, &c, "pc1"), 1);
    }
    transfer(&c, &phone, "pc3", 500);
    fetch_from(&c, &phone, "pc3");
    for s in [&a, &b, &phone, &c] {
        assert_revival(s, as_file);
    }
}

#[test]
fn phone_delete_then_offline_pc_edit_revives_text_everywhere() {
    fire_delete_edit(false, false);
}

#[test]
fn phone_delete_then_offline_pc_edit_revives_file_everywhere() {
    fire_delete_edit(true, false);
}

#[test]
fn reviving_pc_goes_offline_before_the_file_can_be_fetched() {
    fire_delete_edit(true, true);
}

fn late_delete_both_delivery_orders(as_file: bool, delete_again: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c, d) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
        make(dir.path(), 4),
    );
    let category = cat(&a, "Saved");
    let original = owned_clip(&a, &category, as_file);
    for store in [&b, &c, &d] {
        transfer(&a, store, "pc1", 500);
        fetch_from(&a, store, "pc1");
    }
    let initial = a.library_tip().unwrap();
    moment(&b, 10_000);
    b.update_item(&visible(&b).id, None, Some(Some("earlier edit".into())))
        .unwrap();
    moment(&a, 20_000);
    a.delete(&original.id).unwrap();
    let edit = b.library_changes(None, 500).unwrap();
    let delete = a.library_changes(Some(&initial), 500).unwrap();
    for (store, order) in [(&c, [&edit, &delete]), (&d, [&delete, &edit])] {
        for page in order {
            store.apply_library_push("source", page).unwrap();
        }
        assert!(store.is_empty());
    }
    if delete_again {
        moment(&b, 30_000);
        b.set_favorite(&visible(&b).id, true).unwrap();
        let revival = b.library_changes(None, 500).unwrap();
        transfer(&b, &c, "pc2", 500);
        fetch_from(&b, &c, "pc2");
        moment(&c, 40_000);
        c.delete(&visible(&c).id).unwrap();
        transfer(&c, &a, "pc3", 500);
        transfer(&c, &b, "pc3", 500);
        transfer(&c, &d, "pc3", 500);
        a.apply_library_push("late older source", &edit).unwrap();
        d.apply_library_push("late receiver", &revival).unwrap();
        assert!(a.is_empty() && b.is_empty() && c.is_empty() && d.is_empty());
    }
}

#[test]
fn later_pc_delete_beats_earlier_edit_in_both_orders() {
    late_delete_both_delivery_orders(false, false);
    late_delete_both_delivery_orders(true, false);
}

#[test]
fn delete_revive_and_delete_again_across_three_devices() {
    late_delete_both_delivery_orders(false, true);
    late_delete_both_delivery_orders(true, true);
}

#[test]
fn rename_before_first_group_contact_matches_current_name() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let category = cat(&a, "Ideas");
    a.update_category(&category, Some("Work"), None).unwrap();
    let other = cat(&b, "Work");
    text(&b, &other, "arrived from the other device");
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(a.categories().len(), 1);
    assert_eq!(b.categories().len(), 1);
    assert_eq!(visible(&a).category.as_ref(), Some(&category));
}

#[test]
fn new_ideas_matches_current_ideas_and_not_the_renamed_collection() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    );
    let work = cat(&a, "Ideas");
    let old_item = text(&a, &work, "from the original collection");
    a.update_category(&work, Some("Work"), None).unwrap();
    let new_ideas = cat(&a, "Ideas");
    let other_ideas = cat(&b, "Ideas");
    text(&b, &other_ideas, "arrived under Ideas");
    transfer(&a, &c, "a", 1);
    transfer(&c, &b, "c", 1);
    transfer(&b, &a, "b", 1);
    transfer(&a, &c, "a", 1);
    for device in [&a, &b, &c] {
        assert_eq!(device.categories().len(), 2);
        let ideas = device
            .categories()
            .into_iter()
            .find(|cat| cat.name == "Ideas")
            .unwrap();
        let items = device.list(&Query::Category(ideas.id), 10, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].payload,
            Payload::Text("arrived under Ideas".into())
        );
    }
    assert_eq!(a.get(&old_item.id).unwrap().category.as_ref(), Some(&work));
    assert_eq!(a.list(&Query::Category(new_ideas), 10, 0).len(), 1);
}

#[test]
fn collections_kept_side_by_side_never_automatically_merge() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    );
    let first = cat(&a, "First");
    let second = cat(&a, "Second");
    text(&a, &first, "first saved item");
    text(&a, &second, "second saved item");
    a.update_category(&first, Some("Ideas"), None).unwrap();
    a.update_category(&second, Some("Ideas"), None).unwrap();
    let independent = cat(&b, "Ideas");
    text(&b, &independent, "third saved item");
    transfer(&a, &b, "a", 1);
    transfer(&b, &c, "b", 1);
    transfer(&c, &a, "c", 1);
    for device in [&a, &b, &c] {
        assert_eq!(device.categories().len(), 3);
        assert_eq!(device.sync_changes(None, 500).unwrap().items.len(), 3);
    }
}

#[test]
fn objects_stamped_by_a_broken_clock_stay_editable_and_deletable() {
    let dir = tempfile::tempdir().unwrap();
    let (broken, a, b) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    );
    let years = 10 * 365 * 24 * 60 * 60 * 1000;
    moment(&broken, years);
    let slot = cat(&broken, "Ideas");
    for body in ["edited", "deleted"] {
        text(&broken, &slot, body);
    }
    transfer(&broken, &a, "broken", 500);
    transfer(&broken, &b, "broken", 500);

    let find = |s: &SqliteStore, body: &str| {
        s.sync_changes(None, 500)
            .unwrap()
            .items
            .into_iter()
            .map(|i| i.item)
            .find(|i| i.payload == Payload::Text(body.into()))
    };
    a.update_item(
        &find(&a, "edited").unwrap().id,
        None,
        Some(Some("new".into())),
    )
    .unwrap();
    a.delete(&find(&a, "deleted").unwrap().id).unwrap();
    let category = a.sync_categories()[0].id.clone();
    a.update_category(&category, Some("Renamed"), None).unwrap();
    for (from, to, name) in [(&a, &b, "a"), (&b, &broken, "b"), (&broken, &a, "broken")] {
        transfer(from, to, name, 500);
    }
    for s in [&broken, &a, &b] {
        assert_eq!(
            find(s, "edited").unwrap().custom_title.as_deref(),
            Some("new")
        );
        assert!(find(s, "deleted").is_none());
        assert_eq!(s.sync_categories()[0].name, "Renamed");
    }
    // One broken clock must not move the clocks of the others.
    let clock: i64 = a
        .lock()
        .query_row("SELECT millis FROM library_state", [], |r| r.get(0))
        .unwrap();
    assert!(clock < now_ms_db() + CLOCK_SKEW);
    a.delete_category(&category).unwrap();
    transfer(&a, &b, "a", 500);
    assert!(b.sync_categories().is_empty());
}

/// What every device must show if all of them had been online and all actions had happened in
/// the order of their times. Any action on a deleted object brings it back.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct TimelineItem {
    text: String,
    title: Option<String>,
    favorite: bool,
    deleted: bool,
    ever_deleted: bool,
    within: BTreeMap<String, bool>,
}

#[derive(Default)]
struct Timeline {
    collections: BTreeMap<String, (String, bool)>,
    items: BTreeMap<String, TimelineItem>,
}

type Shown = (
    BTreeMap<String, String>,
    BTreeMap<String, (String, Option<String>, bool, BTreeSet<String>)>,
);

impl Timeline {
    fn shown(&self) -> Shown {
        let live: BTreeMap<_, _> = self
            .collections
            .iter()
            .filter(|(_, (_, deleted))| !deleted)
            .map(|(uid, (name, _))| (uid.clone(), name.clone()))
            .collect();
        let items = self
            .items
            .iter()
            .filter(|(_, i)| !i.deleted)
            .map(|(uid, i)| {
                let within: BTreeSet<_> = i
                    .within
                    .iter()
                    .filter(|(cat, present)| **present && live.contains_key(*cat))
                    .map(|(cat, _)| cat.clone())
                    .collect();
                (
                    uid.clone(),
                    (i.text.clone(), i.title.clone(), i.favorite, within),
                )
            })
            .filter(|(_, (.., within))| !within.is_empty())
            .collect();
        (live, items)
    }
}

fn uid_of(s: &SqliteStore, table: &str, id: &str) -> String {
    s.lock()
        .query_row(
            &format!("SELECT sync_uid FROM {table} WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn shown(s: &SqliteStore) -> Shown {
    let conn = s.lock();
    let mut q = conn
        .prepare("SELECT sync_uid, name FROM categories WHERE shared = 1")
        .unwrap();
    let live = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let mut q = conn
        .prepare(
            "SELECT i.sync_uid, i.text, i.custom_title, i.favorite, c.sync_uid FROM items i
             JOIN item_categories ic ON ic.item_id = i.id JOIN categories c ON c.id = ic.category_id
             WHERE c.shared = 1",
        )
        .unwrap();
    let mut items = BTreeMap::new();
    let mut rows = q.query([]).unwrap();
    while let Some(r) = rows.next().unwrap() {
        items
            .entry(r.get(0).unwrap())
            .or_insert_with(|| {
                (
                    r.get(1).unwrap(),
                    r.get(2).unwrap(),
                    r.get(3).unwrap(),
                    BTreeSet::new(),
                )
            })
            .3
            .insert(r.get(4).unwrap());
    }
    (live, items)
}

fn local(s: &SqliteStore, table: &str, uid: &str) -> String {
    s.lock()
        .query_row(
            &format!("SELECT id FROM {table} WHERE sync_uid = ?1"),
            [uid],
            |r| r.get(0),
        )
        .unwrap()
}

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % sides
    }
    fn pick<T: Clone>(&mut self, all: impl IntoIterator<Item = T>) -> Option<T> {
        let all: Vec<T> = all.into_iter().collect();
        (!all.is_empty()).then(|| all[self.roll(all.len())].clone())
    }
}

/// One user action on one device, at the next moment of the shared timeline.
fn act(s: &SqliteStore, ideal: &mut Timeline, dice: &mut Dice, step: usize) {
    let (collections, items) = shown(s);
    let choice = dice.roll(16);
    if collections.is_empty() || choice == 0 {
        let name = format!("collection {step}");
        let id = cat(s, &name);
        ideal
            .collections
            .insert(uid_of(s, "categories", &id.0), (name, false));
        return;
    }
    let mut collection_ids: Vec<_> = collections.keys().cloned().collect();
    collection_ids.sort_by(|a, b| collections[a].cmp(&collections[b]));
    let collection = dice.pick(collection_ids).unwrap();
    let cat_id = CategoryId(local(s, "categories", &collection));
    if items.is_empty() || choice < 4 {
        let body = format!("text {step}");
        let item = text(s, &cat_id, &body);
        ideal.items.insert(
            uid_of(s, "items", &item.id.0),
            TimelineItem {
                text: body,
                within: BTreeMap::from([(collection, true)]),
                ..TimelineItem::default()
            },
        );
        return;
    }
    if choice == 4 {
        s.delete_category(&cat_id).unwrap();
        ideal.collections.get_mut(&collection).unwrap().1 = true;
        return;
    }
    if choice == 5 {
        let name = format!("renamed {step}");
        s.update_category(&cat_id, Some(&name), None).unwrap();
        ideal.collections.insert(collection, (name, false));
        return;
    }
    let mut item_ids: Vec<_> = items.keys().cloned().collect();
    item_ids.sort_by(|a, b| items[a].0.cmp(&items[b].0));
    let uid = dice.pick(item_ids).unwrap();
    let id = ItemId(local(s, "items", &uid));
    let (_, _, favorite, within) = &items[&uid];
    let target = ideal.items.get_mut(&uid).unwrap();
    target.deleted = false;
    match choice {
        6 | 7 => {
            s.delete(&id).unwrap();
            target.deleted = true;
            target.ever_deleted = true;
        }
        8 | 9 => {
            let title = format!("title {step}");
            s.update_item(&id, None, Some(Some(title.clone()))).unwrap();
            target.title = Some(title);
        }
        10 | 11 => {
            let body = format!("changed {step}");
            s.update_item(&id, Some(body.clone()), None).unwrap();
            target.text = body;
        }
        12 | 13 => {
            s.set_favorite(&id, !favorite).unwrap();
            target.favorite = !favorite;
        }
        _ => {
            let present = !within.contains(&collection);
            if present {
                s.add_category(&id, &cat_id).unwrap();
            } else {
                let item = s.get(&id).unwrap();
                s.remove_category(&id, &cat_id).unwrap();
                // A replica may know only one place, even if another route has a second.
                target.deleted = item.hidden_from_history && item.all_categories().len() == 1;
                target.ever_deleted |= target.deleted;
            }
            target.within.insert(collection, present);
        }
    }
}

#[test]
fn offline_devices_end_up_as_if_all_had_been_online_on_one_timeline() {
    for seed in 1..=10_u64 {
        let dir = tempfile::tempdir().unwrap();
        let devices: Vec<_> = (0..4).map(|n| make(dir.path(), n)).collect();
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut ideal = Timeline::default();
        let mut late: Vec<(String, LibraryPage)> = Vec::new();
        let start = now_ms_db() + 60 * 60 * 1000;
        for step in 0..160 {
            let who = dice.roll(devices.len());
            devices[who]
                .lock()
                .execute(
                    "UPDATE library_state SET millis = ?1, counter = 0",
                    [start + step as i64 * 1000],
                )
                .unwrap();
            act(&devices[who], &mut ideal, &mut dice, step);
            // Some devices meet; most stay apart for a while.
            if dice.roll(3) == 0 {
                let (from, to) = (dice.roll(devices.len()), dice.roll(devices.len()));
                if from != to {
                    let limit = [1, 3, 500][dice.roll(3)];
                    transfer(&devices[from], &devices[to], &format!("d{from}"), limit);
                }
            }
            match dice.roll(12) {
                // A page that is delivered much later, possibly twice.
                0 => late.push((
                    format!("d{who}"),
                    devices[who].library_changes(None, 500).unwrap(),
                )),
                1 if !late.is_empty() => {
                    let (from, page) = &late[dice.roll(late.len())];
                    devices[who].apply_library_push(from, page).unwrap();
                }
                2 => begin_session(&mut devices[who].lock()).unwrap(),
                _ => {}
            }
        }
        let exchange = || {
            for (from, source) in devices.iter().enumerate() {
                for (to, target) in devices.iter().enumerate() {
                    if from != to {
                        transfer(source, target, &format!("d{from}"), 500);
                    }
                }
            }
        };
        let tips = || -> Vec<_> { devices.iter().map(|d| d.library_tip().unwrap()).collect() };
        let expected = ideal.shown();
        let settled = || {
            for _ in 0..3 {
                exchange();
            }
            for (n, device) in devices.iter().enumerate() {
                assert_eq!(shown(device), expected, "seed {seed}, device {n}");
            }
            let before = tips();
            exchange();
            assert_eq!(before, tips(), "seed {seed}: traffic did not stop");
        };
        settled();
        // Every old page arriving once more, on every device, changes nothing.
        for target in &devices {
            for (name, page) in &late {
                target.apply_library_push(name, page).unwrap();
            }
        }
        settled();
    }
}

fn drive_snapshot(store: &SqliteStore) -> Vec<CloudRecord> {
    let mut snapshot = Vec::new();
    for kind in [CATEGORY, ITEM] {
        let mut after = String::new();
        while let Some(row) = store.cloud_next_record(kind, &after).unwrap() {
            after = row.uid;
            if let Some(record) = store.cloud_record(kind, &after).unwrap() {
                snapshot.push(record);
            }
        }
    }
    snapshot
}

#[test]
fn mixed_routes_converge_after_switch_changes_and_restores() {
    for seed in [17, 31, 59, 97] {
        let dir = tempfile::tempdir().unwrap();
        let devices: Vec<_> = (1..=4).map(|n| make(dir.path(), n)).collect();
        let mut dice = Dice(seed);
        let mut ideal = Timeline::default();
        let mut in_flight = Vec::new();
        let mut private_items = Vec::new();
        let mut private_categories = Vec::new();
        let mut hub_deliveries = 0;
        let mut drive_deliveries = 0;

        for (n, device) in devices.iter().enumerate() {
            device.hub_capture(true).unwrap();
            let private = cat(device, &format!("private folder {n}"));
            device.set_category_shared(&private, false).unwrap();
            private_categories.push(uid_of(device, "categories", &private.0));
            let private_clip = NewItem::from_text(
                Lane::Clipboard,
                &format!("private clip {n}"),
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(private));
            let (item, _) = device
                .insert_for_capture(private_clip, true, false)
                .unwrap();
            private_items.push(uid_of(device, "items", &item.id.0));
        }
        let privacy = |collection: bool, uid: &str| {
            let private = if collection {
                &private_categories
            } else {
                &private_items
            };
            assert!(
                !private.iter().any(|p| p == uid),
                "seed {seed}: private uid {uid} left its device"
            );
        };
        let start = now_ms_db() + 60 * 60 * 1000;
        let copy = dir.path().join("last-saved-copy.tar");
        let all = CategoryId("all".into());

        for step in 0..95 {
            let from = dice.roll(devices.len());
            let source = &devices[from];
            source
                .lock()
                .execute(
                    "UPDATE library_state SET millis = ?1, counter = 0",
                    [start + step as i64 * 1000],
                )
                .unwrap();
            match dice.roll(12) {
                0 => {
                    source.write_copy(&copy, "test replica").unwrap();
                    source.restore_copy(&copy, &[]).unwrap();
                }
                1 => {
                    let categories = source.sync_categories();
                    if let Some(category) = dice.pick(categories.into_iter().filter(|c| c.shared)) {
                        source
                            .set_category_cloud(&category.id, !category.cloud)
                            .unwrap();
                    }
                }
                2 => {
                    let shared = source.category_shared(&all).unwrap();
                    source.set_category_shared(&all, !shared).unwrap();
                }
                _ => act(source, &mut ideal, &mut dice, step),
            }
            let to = (from + 1 + dice.roll(devices.len() - 1)) % devices.len();
            match dice.roll(3) {
                0 => {
                    let page = source.library_changes(None, 500).unwrap();
                    assert!(!page.more);
                    for collection in &page.collections {
                        privacy(true, &collection.uid);
                    }
                    for item in &page.items {
                        privacy(false, &item.uid);
                        for uid in item.memberships.keys() {
                            privacy(true, uid);
                        }
                    }
                    devices[to]
                        .apply_library_push(&format!("device {from}"), &page)
                        .unwrap();
                }
                1 => {
                    let mut records = Vec::new();
                    source
                        .hub_take_records(|record| {
                            records.push(record);
                            true
                        })
                        .unwrap();
                    hub_deliveries += usize::from(!records.is_empty());
                    in_flight.push((to, records));
                }
                _ => {
                    let records = drive_snapshot(source);
                    drive_deliveries += usize::from(!records.is_empty());
                    in_flight.push((to, records));
                }
            }
            if !in_flight.is_empty() && dice.roll(2) == 0 {
                let (to, records) = &in_flight[dice.roll(in_flight.len())];
                devices[*to]
                    .cloud_apply(records.iter().cloned(), false)
                    .unwrap();
            }
        }

        assert!(hub_deliveries > 0 && drive_deliveries > 0, "seed {seed}");
        for (to, records) in in_flight {
            for record in &records {
                match record {
                    CloudRecord::Collection(c) => privacy(true, &c.uid),
                    CloudRecord::Item(i) => {
                        privacy(false, &i.uid);
                        for uid in i.memberships.keys() {
                            privacy(true, uid);
                        }
                    }
                }
            }
            // Snapshots and hub messages may arrive late, after a later LAN change.
            devices[to].cloud_apply(records, false).unwrap();
        }

        for device in &devices {
            if device.category_shared(&all) == Some(false) {
                device.set_category_shared(&all, true).unwrap();
            }
        }
        let exchange_all = || {
            for (from, source) in devices.iter().enumerate() {
                for (to, target) in devices.iter().enumerate() {
                    if from != to {
                        transfer(source, target, &format!("device {from}"), 500);
                    }
                }
            }
        };
        for _ in 0..3 {
            exchange_all();
        }
        let expected = shown(&devices[0]);
        let converged = snap(&devices[0]);
        for (n, device) in devices.iter().enumerate() {
            assert_eq!(
                snap(device),
                converged,
                "seed {seed}, device {n}: stamped state"
            );
            assert_eq!(
                shown(device),
                expected,
                "seed {seed}, device {n}: visible collections"
            );
            let conn = device.lock();
            for (uid, item) in &ideal.items {
                let record = converged.items.iter().find(|record| record.uid == *uid);
                let deleted = record.is_some_and(|record| {
                    record.deleted.as_ref().is_some_and(|d| d.v) && record.content.is_none()
                });
                let visible: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM items WHERE sync_uid = ?1)",
                        [uid],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    visible, !deleted,
                    "seed {seed}, device {n}, uid {uid}: {record:?}"
                );
                assert!(
                    visible || item.ever_deleted,
                    "seed {seed}, device {n}: {item:?} vanished"
                );
            }
            for (owner, uid) in private_items.iter().enumerate() {
                let visible: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM items WHERE sync_uid = ?1)",
                        [uid],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    visible,
                    n == owner,
                    "seed {seed}, device {n}: private capture"
                );
            }
        }
        let tips: Vec<_> = devices.iter().map(|d| d.library_tip().unwrap()).collect();
        exchange_all();
        assert_eq!(
            tips,
            devices
                .iter()
                .map(|d| d.library_tip().unwrap())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn syncing_an_older_saved_copy_keeps_remote_edits_and_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let removed = text(&a, &work, "removed");
    let edited = text(&a, &work, "editable");
    transfer(&a, &b, "a", 500);
    let old = b.library_cursor("a").unwrap().unwrap();
    let copy = dir.path().join("old.tar");
    a.write_copy(&copy, "Desk").unwrap();

    let edited_uid = uid_of(&a, "items", &edited.id.0);
    let removed_uid = uid_of(&a, "items", &removed.id.0);
    let remote_note = ItemId(local(&b, "items", &edited_uid));
    b.update_item(&remote_note, None, Some(Some("new title".into())))
        .unwrap();
    b.delete(&ItemId(local(&b, "items", &removed_uid))).unwrap();
    transfer(&b, &a, "b", 500);
    assert!(a.get(&removed.id).is_none());
    assert_eq!(
        a.get(&edited.id).unwrap().custom_title.as_deref(),
        Some("new title")
    );

    a.restore_copy(&copy, &[]).unwrap();
    assert!(a.get(&removed.id).is_some());
    assert!(a.library_changes(Some(&old), 500).unwrap().full);
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);

    assert!(a.get(&removed.id).is_none());
    assert!(b.get(&ItemId(local(&b, "items", &edited_uid))).is_some());
    assert_eq!(
        a.get(&edited.id).unwrap().custom_title.as_deref(),
        Some("new title")
    );
    assert_eq!(snap(&a), snap(&b));
}

#[test]
fn items_that_arrive_before_their_collection_show_up_when_it_joins_a_local_one() {
    // Whichever of the two collections keeps its uid.
    for (local, remote) in [("2", "1"), ("1", "2")].map(|(a, b)| (a.repeat(32), b.repeat(32))) {
        let dir = tempfile::tempdir().unwrap();
        let store = make(dir.path(), 1);
        let t = "018f00000000-0001-0000000000000002";
        let mut pages = [
            serde_json::json!({"collections":[{"uid":local,"name":{"v":"Ideas","t":t}}]}),
            serde_json::json!({"items":[{"uid":"3".repeat(32),"in":{&remote:{"v":true,"t":t}},
                "content":{"v":{"kind":"text","text":"body"},"t":t}}]}),
            serde_json::json!({"collections":[{"uid":remote,"name":{"v":"Ideas","t":t}}]}),
        ];
        for page in &mut pages {
            for (key, value) in [
                ("v", 1.into()),
                ("cursor", "a.1".into()),
                ("full", false.into()),
                ("more", false.into()),
            ] {
                page[key] = value;
            }
            for key in ["collections", "items"] {
                if page[key].is_null() {
                    page[key] = serde_json::json!([]);
                }
            }
            let page: LibraryPage = serde_json::from_value(page.clone()).unwrap();
            store.apply_library_push("a", &page).unwrap();
        }
        assert_eq!(shown(&store).1.len(), 1, "local {local}");
    }
}

/// Devices make collections of the same name while apart, also several on one device.
#[test]
fn same_names_made_while_apart_end_up_the_same_everywhere() {
    for seed in 1..=10_u64 {
        let dir = tempfile::tempdir().unwrap();
        let devices: Vec<_> = (0..4).map(|n| make(dir.path(), n)).collect();
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for _ in 0..40 {
            let who = dice.roll(devices.len());
            let cats = devices[who].sync_changes(None, 500).unwrap().categories;
            if cats.is_empty() || dice.roll(3) == 0 {
                cat(&devices[who], ["Ideas", "Work"][dice.roll(2)]);
            } else {
                let cat = cats[dice.roll(cats.len())].id.clone();
                text(&devices[who], &cat, &format!("text {}", dice.roll(12)));
            }
            let (from, to) = (dice.roll(devices.len()), dice.roll(devices.len()));
            if dice.roll(3) == 0 && from != to {
                transfer(
                    &devices[from],
                    &devices[to],
                    &format!("d{from}"),
                    [1, 3, 500][dice.roll(3)],
                );
            }
        }
        for _ in 0..6 {
            for from in 0..devices.len() {
                for to in 0..devices.len() {
                    if from != to {
                        transfer(&devices[from], &devices[to], &format!("d{from}"), 500);
                    }
                }
            }
        }
        for device in &devices[1..] {
            assert_eq!(shown(device), shown(&devices[0]), "seed {seed}");
            assert_eq!(snap(device), snap(&devices[0]), "seed {seed}");
        }
    }
}

#[test]
fn text_saved_again_after_an_edit_stays_an_item_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        make(dir.path(), 1),
        make(dir.path(), 2),
        make(dir.path(), 3),
    );
    let ideas = cat(&a, "Ideas");
    let texts = |s: &SqliteStore| -> Vec<String> {
        shown(s)
            .1
            .into_values()
            .map(|item| item.0)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let first = text(&a, &ideas, "draft");
    transfer(&a, &b, "a", 500);
    a.update_item(&first.id, Some("final".into()), None)
        .unwrap();
    // On the same device, and on one that has already seen the edit.
    text(&a, &ideas, "draft");
    transfer(&a, &b, "a", 1);
    transfer(&b, &a, "b", 1);
    for device in [&a, &b] {
        assert_eq!(texts(device), ["draft", "final"]);
    }
    let second = text(&a, &ideas, "note");
    transfer(&a, &b, "a", 500);
    a.update_item(&second.id, Some("note 2".into()), None)
        .unwrap();
    transfer(&a, &b, "a", 500);
    let there = local(&b, "categories", &uid_of(&a, "categories", &ideas.0));
    text(&b, &CategoryId(there), "note");
    for (from, to, name) in [
        (&b, &a, "b"),
        (&a, &c, "a"),
        (&b, &c, "b"),
        (&c, &a, "c"),
        (&a, &b, "a"),
    ] {
        transfer(from, to, name, 1);
    }
    for device in [&a, &b, &c] {
        assert_eq!(texts(device), ["draft", "final", "note", "note 2"]);
    }
}

#[test]
fn grain_upgrade_makes_existing_collection_private_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.db");
    let files = dir.path().join("files");
    let mut conn = Connection::open(&db).unwrap();
    crate::sqlite::schema::migrate_to(&mut conn, 26).unwrap();
    conn.execute(
        "INSERT INTO categories(id, name, position) VALUES ('dictation', 'Renamed Grain', 0)",
        [],
    )
    .unwrap();
    crate::sqlite::schema::set_meta(&conn, "grain_category", "dictation").unwrap();
    drop(conn);

    let id = CategoryId("dictation".into());
    {
        let store = SqliteStore::open(&db, &files).unwrap();
        assert_eq!(store.category_shared(&id), Some(false));
        assert!(snap(&store)
            .collections
            .iter()
            .all(|c| c.name.as_ref().unwrap().v != "Renamed Grain"));
        store.set_category_shared(&id, true).unwrap();
    }
    let store = SqliteStore::open(&db, &files).unwrap();
    assert_eq!(store.category_shared(&id), Some(true));
    assert_eq!(
        snap(&store).collections[0].name.as_ref().unwrap().v,
        "Renamed Grain"
    );
}

#[test]
fn cloud_switch_stamps_only_its_own_field_and_cannot_revive_a_collection() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let id = cat(&a, "Ideas");
    assert_eq!(a.category_cloud(&id), Some(true));
    let original = snap(&a).collections.remove(0);
    assert!(original.cloud.is_none());
    transfer(&a, &b, "a", 1);
    let remote = b.sync_categories().remove(0).id;
    a.set_category_cloud(&id, false).unwrap();
    let mut toggled = snap(&a).collections.remove(0);
    let cloud = toggled.cloud.take().unwrap();
    assert!(!cloud.v);
    assert_eq!(toggled, original);
    let tip = a.library_tip().unwrap();
    a.set_category_cloud(&id, false).unwrap();
    assert_eq!(a.library_tip().unwrap(), tip);
    transfer(&a, &b, "a", 1);
    assert_eq!(b.category_cloud(&remote), Some(false));
    b.set_category_shared(&remote, false).unwrap();
    b.set_category_cloud(&remote, true).unwrap();
    assert_eq!(b.category_cloud(&remote), Some(false));
    b.set_category_shared(&remote, true).unwrap();
    transfer(&b, &a, "b", 1);
    a.delete_category(&id).unwrap();
    transfer(&a, &b, "a", 1);
    b.apply_library_push(
        "late",
        &LibraryPage {
            v: 1,
            cursor: "0000000000000000.0".into(),
            collections: vec![LibraryCollection {
                uid: original.uid,
                cloud: Some(Stamped {
                    v: true,
                    t: "ffffffffff00-0000-0000000000000002".into(),
                }),
                ..LibraryCollection::default()
            }],
            ..LibraryPage::default()
        },
    )
    .unwrap();
    assert!(b.sync_categories().is_empty());
}

#[test]
fn all_membership_follows_folder_actions_and_route_switches() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let all = CategoryId("all".into());
    assert_eq!(a.category_shared(&all), Some(true));
    assert_eq!(a.category_cloud(&all), Some(false));
    assert!(a.categories().is_empty());
    a.hub_capture(true).unwrap();
    let note = a
        .insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                "Just in All",
                Origin::pc(None),
                crate::now_secs(),
            ),
            false,
        )
        .unwrap()
        .0;
    let uid = a.cloud_item_uid(&note.id).unwrap().unwrap();
    assert!(snap(&a).items[0].memberships["all"].v);
    assert!(a.cloud_record(1, &uid).unwrap().is_none());
    a.hub_take_records(|_| panic!("backup-off All must never send hub records"))
        .unwrap();
    b.set_category_shared(&all, false).unwrap();
    transfer(&a, &b, "a", 500);
    assert!(b.list(&crate::Query::All, 100, 0).is_empty());
    b.set_category_shared(&all, true).unwrap();
    transfer(&a, &b, "a", 500);
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    assert!(!received.hidden_from_history);

    a.set_category_cloud(&all, true).unwrap();
    let mut hub = Vec::new();
    a.hub_take_records(|record| {
        hub.push(record);
        true
    })
    .unwrap();
    assert!(hub.iter().any(|record| record.uid() == uid));
    assert!(a.cloud_record(1, &uid).unwrap().is_some());

    let work = cat(&a, "Work");
    a.add_category(&note.id, &work).unwrap();
    a.remove_category(&note.id, &work).unwrap();
    assert!(!a.get(&note.id).unwrap().hidden_from_history);
    a.add_category(&note.id, &work).unwrap();
    a.set_hidden_from_history(&note.id, true).unwrap();
    let page = snap(&a);
    assert!(!page.items[0].memberships["all"].v);
    transfer(&a, &b, "a", 500);
    assert!(b.get(&received.id).unwrap().hidden_from_history);

    a.remove_category(&note.id, &work).unwrap();
    assert!(a.get(&note.id).is_none());
    assert!(snap(&a).items[0].deleted.as_ref().unwrap().v);
    transfer(&a, &b, "a", 500);
    assert!(b.get(&received.id).is_none());
}

#[test]
fn old_all_records_are_kept_only_by_devices_whose_retention_allows_them() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    b.set_all_retention_age(7 * 86400).unwrap();
    let note = a
        .insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                "old",
                Origin::pc(None),
                crate::now_secs() - 8 * 86400,
            ),
            false,
        )
        .unwrap()
        .0;
    transfer(&a, &b, "a", 500);
    assert!(b.list(&crate::Query::All, 100, 0).is_empty());
    let work = cat(&a, "Work");
    a.add_category(&note.id, &work).unwrap();
    transfer(&a, &b, "a", 500);
    assert!(b.list(&crate::Query::All, 100, 0)[0].hidden_from_history);
    let before = snap(&a);
    a.try_sweep(
        crate::now_secs(),
        &crate::RetentionPolicy {
            clipboard_max_age_secs: 7 * 86400,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(a.get(&note.id).unwrap().hidden_from_history);
    assert_eq!(snap(&a), before);
}

/// Clearing old history never takes a starred item, so its age never keeps it off a computer, and
/// an edit from another device never removes it.
#[test]
fn starred_items_outlive_the_history_limit_on_every_computer() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let policy = crate::RetentionPolicy {
        clipboard_max_age_secs: 7 * 86400,
        ..Default::default()
    };
    b.set_all_retention_age(policy.clipboard_max_age_secs)
        .unwrap();
    let old = |text: &str| {
        a.insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(None),
                crate::now_secs() - 8 * 86400,
            ),
            false,
        )
        .unwrap()
        .0
    };
    let starred = old("starred");
    old("plain");
    a.set_favorite(&starred.id, true).unwrap();
    transfer(&a, &b, "a", 500);
    let here = b.list(&crate::Query::All, 100, 0);
    assert_eq!(here.len(), 1);
    assert!(here[0].favorite && !here[0].hidden_from_history);

    b.try_sweep(crate::now_secs(), &policy).unwrap();
    a.update_item(&starred.id, None, Some(Some("Renamed".into())))
        .unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(
        b.get(&here[0].id).unwrap().custom_title.as_deref(),
        Some("Renamed")
    );

    // Without its star it is old history again.
    a.set_favorite(&starred.id, false).unwrap();
    transfer(&a, &b, "a", 500);
    assert!(b.get(&here[0].id).is_none());
    assert!(a.get(&starred.id).is_some());
}

#[test]
fn first_cloud_name_join_stamps_stricter_backup_after_both_versions() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let local = cat(&a, "Work");
    a.set_category_cloud(&local, false).unwrap();
    let remote = cat(&b, "work");
    b.set_category_cloud(&remote, false).unwrap();
    b.set_category_cloud(&remote, true).unwrap();
    let incoming = snap(&b).collections.pop().unwrap();
    let prior = incoming.cloud.as_ref().unwrap().t.clone();
    a.cloud_apply([CloudRecord::Collection(Box::new(incoming))], false)
        .unwrap();
    let result = snap(&a).collections.pop().unwrap().cloud.unwrap();
    assert!(!result.v);
    assert!(result.t > prior);
    assert_eq!(a.categories().len(), 1);
}

#[test]
fn a_shortcut_capture_while_paused_stays_local_even_in_a_shared_category() {
    let dir = tempfile::tempdir().unwrap();
    let a = make(dir.path(), 1);
    let work = cat(&a, "Work");
    let all = CategoryId("all".into());
    a.set_category_cloud(&all, true).unwrap();
    a.hub_capture(true).unwrap();
    let clip = NewItem::from_text(
        Lane::Clipboard,
        "private capture",
        Origin::pc(None),
        crate::now_secs(),
    )
    .in_category(Some(work.clone()));
    let (local, _) = a.insert_for_capture(clip.clone(), false, true).unwrap();
    assert!(!a.get(&local.id).unwrap().hidden_from_history);
    a.update_item(&local.id, None, Some(Some("Still local".into())))
        .unwrap();
    assert!(snap(&a).items.is_empty());
    assert!(a.sync_changes(None, 500).unwrap().items.is_empty());
    assert!(a.cloud_record(1, &local.id.0).unwrap().is_none());
    a.hub_take_records(|_| panic!("paused captures are local"))
        .unwrap();

    let (later, inserted) = a.insert_for_capture(clip, false, false).unwrap();
    assert!(inserted && later.id != local.id);
    assert_eq!(snap(&a).items[0].uid, later.id.0);
}

#[test]
fn deleting_an_item_that_was_always_private_in_all_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = make(dir.path(), 1);
    let all = CategoryId("all".into());
    a.set_category_cloud(&all, true).unwrap();
    let capture = |text| {
        a.insert_with_status(
            NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), crate::now_secs()),
            false,
        )
        .unwrap()
        .0
    };
    let earlier = capture("can be backed up");
    let earlier_uid = uid_of(&a, "items", &earlier.id.0);
    assert!(a.cloud_record(ITEM, &earlier_uid).unwrap().is_some());

    a.set_category_shared(&all, false).unwrap();
    a.hub_capture(true).unwrap();
    let private = capture("always private");
    let private_uid = uid_of(&a, "items", &private.id.0);
    a.delete(&private.id).unwrap();
    a.delete(&earlier.id).unwrap();

    assert!(snap(&a).items.is_empty());
    assert!(a.cloud_record(ITEM, &private_uid).unwrap().is_none());
    assert!(a.cloud_record(ITEM, &earlier_uid).unwrap().is_some());
    let mut sent = Vec::new();
    a.hub_take_records(|record| {
        sent.push(record.uid().to_owned());
        true
    })
    .unwrap();
    assert_eq!(sent, [earlier_uid]);

    let becomes_public = capture("later shared");
    let public_uid = uid_of(&a, "items", &becomes_public.id.0);
    a.set_category_shared(&all, true).unwrap();
    assert!(a.cloud_record(ITEM, &public_uid).unwrap().is_some());
    a.set_category_shared(&all, false).unwrap();
    a.delete(&becomes_public.id).unwrap();
    assert!(a.cloud_record(ITEM, &public_uid).unwrap().is_some());
}

/// Drive: only what a device with All not backed up tells another through its state files.
fn over_drive(a: &SqliteStore, b: &SqliteStore) {
    b.cloud_apply(drive_snapshot(a), false).unwrap();
}

fn in_place(s: &SqliteStore, text: &str) -> Option<(bool, usize)> {
    s.list(&crate::Query::All, 100, 0)
        .into_iter()
        .chain(
            s.categories()
                .into_iter()
                .flat_map(|c| s.list(&crate::Query::Category(c.id), 100, 0)),
        )
        .find(|item| item.payload.as_text() == Some(text))
        .map(|item| (!item.hidden_from_history, item.all_categories().len()))
}

#[test]
fn leaving_the_only_collection_known_here_keeps_the_item_in_all_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let note = text(&a, &work, "in All and Work");
    over_drive(&a, &b);
    assert_eq!(in_place(&b, "in All and Work"), Some((false, 1)));
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    let b_work = received.all_categories()[0].clone();
    b.remove_category(&received.id, &b_work).unwrap();
    assert_eq!(in_place(&b, "in All and Work"), Some((true, 0)));
    over_drive(&b, &a);
    assert_eq!(in_place(&a, "in All and Work"), Some((true, 0)));
    transfer(&b, &a, "b", 500);
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&a, "in All and Work"), Some((true, 0)));
    assert!(a.get(&note.id).is_some());

    // The same after this device's own clean-up took the item out of All here.
    let old = a
        .insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                "old",
                Origin::pc(None),
                crate::now_secs() - 8 * 86400,
            )
            .in_category(Some(work.clone())),
            false,
        )
        .unwrap()
        .0;
    transfer(&a, &b, "a", 500);
    a.try_sweep(
        crate::now_secs(),
        &crate::RetentionPolicy {
            clipboard_max_age_secs: 7 * 86400,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(in_place(&a, "old"), Some((false, 1)));
    a.remove_category(&old.id, &work).unwrap();
    assert!(a.get(&old.id).is_none());
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&b, "old"), Some((true, 0)));
}

#[test]
fn an_item_that_never_was_in_all_is_deleted_with_its_last_collection_membership() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let note = a
        .insert_for_capture(
            NewItem::from_text(
                Lane::Clipboard,
                "only Work",
                Origin::pc(None),
                crate::now_secs(),
            )
            .in_category(Some(work.clone())),
            true,
            false,
        )
        .unwrap()
        .0;
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "only Work"), Some((false, 1)));
    // Adding what was received to another collection says nothing about All.
    let ideas = cat(&b, "Ideas");
    let received = b
        .list(&crate::Query::Category(b.categories()[0].id.clone()), 10, 0)
        .pop()
        .unwrap();
    b.add_category(&received.id, &ideas).unwrap();
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&a, "only Work"), Some((false, 2)));
    b.remove_category(&received.id, &ideas).unwrap();
    transfer(&b, &a, "b", 500);
    a.remove_category(&note.id, &work).unwrap();
    assert!(a.get(&note.id).is_none());
    assert!(snap(&a).items[0].deleted.as_ref().unwrap().v);
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "only Work"), None);
}

#[test]
fn deleting_a_collection_returns_its_items_to_all_on_every_device() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let note = text(&a, &work, "taken out of All");
    transfer(&a, &b, "a", 500);
    a.set_hidden_from_history(&note.id, true).unwrap();
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&b, "taken out of All"), Some((false, 1)));
    a.delete_category(&work).unwrap();
    assert_eq!(in_place(&a, "taken out of All"), Some((true, 0)));
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "taken out of All"), Some((true, 0)));
    // Read everything again, and change the item, on both.
    b.apply_library_page("again", &a.library_changes(None, 500).unwrap())
        .unwrap();
    a.apply_library_page("again", &b.library_changes(None, 500).unwrap())
        .unwrap();
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    b.set_favorite(&received.id, true).unwrap();
    transfer(&b, &a, "b", 500);
    transfer(&a, &b, "a", 500);
    assert!(a.get(&note.id).unwrap().favorite);
    assert_eq!(in_place(&a, "taken out of All"), Some((true, 0)));
    assert_eq!(in_place(&b, "taken out of All"), Some((true, 0)));
}

#[test]
fn taking_an_item_out_of_all_is_told_also_when_nobody_said_it_was_in_all() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    text(&a, &work, "note");
    over_drive(&a, &b);
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    let b_work = received.all_categories()[0].clone();
    b.remove_category(&received.id, &b_work).unwrap();
    b.add_category(&received.id, &cat(&b, "Ideas")).unwrap();
    assert_eq!(in_place(&b, "note"), Some((true, 1)));
    b.set_hidden_from_history(&received.id, true).unwrap();
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&a, "note"), Some((false, 1)));
}

#[test]
fn cross_platform_all_only_page_vectors_agree_and_reject_all_match_keys() {
    let dir = tempfile::tempdir().unwrap();
    let store = make(dir.path(), 1);
    let page: LibraryPage = serde_json::from_str(
        r#"{"v":1,"cursor":"phone.2","full":true,"more":false,"collections":[
            {"uid":"all","cloud":{"v":false,"t":"019000000003-0000-aaaaaaaaaaaaaaaa"},"drive_removed":{"v":true,"t":"019000000003-0000-aaaaaaaaaaaaaaaa"}}
        ],"items":[
            {"uid":"11111111111111111111111111111111","content":{"v":{"kind":"text","text":"copied twice"},"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"title":{"v":null,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"favorite":{"v":false,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"in":{"all":{"v":true,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"}},"deleted":{"v":false,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"},"origin":"Desktop","created":1717986918401,"meta_t":"019000000001-0000-aaaaaaaaaaaaaaaa"},
            {"uid":"22222222222222222222222222222222","content":{"v":{"kind":"text","text":"copied twice"},"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"title":{"v":null,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"favorite":{"v":false,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"in":{"all":{"v":true,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"}},"deleted":{"v":false,"t":"019000000002-0000-bbbbbbbbbbbbbbbb"},"origin":"Laptop","created":1717986918402,"meta_t":"019000000002-0000-bbbbbbbbbbbbbbbb"}
        ]}"#,
    )
    .unwrap();
    store.apply_library_push("phone", &page).unwrap();
    assert_eq!(store.list(&crate::Query::All, 100, 0).len(), 2);
    assert!(store.cloud_removed_collections().unwrap().contains("all"));
    let exported = snap(&store);
    assert!(exported
        .items
        .iter()
        .all(|item| item.keys.iter().all(|k| !k.starts_with("all/"))));

    let bad: LibraryPage = serde_json::from_str(
        r#"{"v":1,"cursor":"phone.3","full":false,"more":false,"collections":[],"items":[
            {"uid":"33333333333333333333333333333333","in":{"all":{"v":true,"t":"019000000001-0000-aaaaaaaaaaaaaaaa"}},"keys":["all/text:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}
        ]}"#,
    )
    .unwrap();
    assert!(store.apply_library_push("phone", &bad).is_err());
}

#[test]
fn cloud_withheld_collections_includes_all_while_its_backup_is_default_off() {
    let dir = tempfile::tempdir().unwrap();
    let store = make(dir.path(), 1);
    let all = CategoryId("all".into());
    assert!(
        store.cloud_withheld_collections().unwrap().contains("all"),
        "All defaults to backup-off and must be withheld in cloud coverage checks"
    );
    store.set_category_cloud(&all, true).unwrap();
    assert!(!store.cloud_withheld_collections().unwrap().contains("all"));
    store.set_category_shared(&all, false).unwrap();
    assert!(store.cloud_withheld_collections().unwrap().contains("all"));
    store.set_category_shared(&all, true).unwrap();
    assert!(!store.cloud_withheld_collections().unwrap().contains("all"));
    store.set_category_cloud(&all, false).unwrap();
    assert!(store.cloud_withheld_collections().unwrap().contains("all"));
}

#[test]
fn a_backup_switch_for_all_does_not_break_a_device_that_keeps_all_private() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let all = CategoryId("all".into());
    b.set_category_shared(&all, false).unwrap();
    a.set_category_backup(&all, true, false).unwrap();
    let work = cat(&a, "Work");
    text(&a, &work, "note");
    transfer(&a, &b, "a", 500);
    assert_eq!(b.categories().len(), 1);
    assert_eq!(in_place(&b, "note"), Some((false, 1)));
}

#[test]
fn a_backup_switch_reaches_a_private_collection_under_the_id_the_others_joined_it_to() {
    let dir = tempfile::tempdir().unwrap();
    let mut stores = [make(dir.path(), 1), make(dir.path(), 2)];
    for s in &stores {
        cat(s, "Work");
    }
    let uid = |s: &SqliteStore| uid_of(s, "categories", &s.categories()[0].id.0);
    if uid(&stores[0]) > uid(&stores[1]) {
        stores.reverse();
    }
    // `a` has the smaller id, so the joined collection takes that one.
    let [a, b] = stores;
    let c = make(dir.path(), 3);
    transfer(&b, &c, "b", 500);
    let b_work = b.categories()[0].id.clone();
    b.set_category_shared(&b_work, false).unwrap();
    transfer(&a, &c, "a", 500);
    let c_work = c.categories()[0].id.clone();
    assert_eq!(c.categories().len(), 1);
    c.set_category_backup(&c_work, false, true).unwrap();
    transfer(&c, &b, "c", 500);
    assert_eq!(b.category_cloud(&b_work), Some(false));
    assert!(b.cloud_removed_collections().unwrap().contains(&uid(&b)));
}

#[test]
fn items_of_a_deleted_private_collection_stay_in_all_here() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let note = a
        .insert_with_status(
            NewItem::from_text(Lane::Clipboard, "note", Origin::pc(None), crate::now_secs()),
            false,
        )
        .unwrap()
        .0;
    transfer(&a, &b, "a", 500);
    let personal = cat(&a, "Personal");
    a.set_category_shared(&personal, false).unwrap();
    a.add_category(&note.id, &personal).unwrap();
    a.set_hidden_from_history(&note.id, true).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "note"), None);
    a.delete_category(&personal).unwrap();
    assert_eq!(in_place(&a, "note"), Some((true, 0)));
    a.apply_library_page("again", &b.library_changes(None, 500).unwrap())
        .unwrap();
    assert_eq!(in_place(&a, "note"), Some((true, 0)));
}

#[test]
fn no_item_is_left_without_a_place_when_its_collection_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let rows = |s: &SqliteStore| {
        s.lock()
            .query_row(
                "SELECT count(*) FROM items WHERE hidden_from_history = 1 AND category IS NULL",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    let work = cat(&a, "Work");
    a.insert_with_status(
        NewItem::from_text(
            Lane::Clipboard,
            "old",
            Origin::pc(None),
            crate::now_secs() - 8 * 86400,
        )
        .in_category(Some(work.clone())),
        false,
    )
    .unwrap();
    transfer(&a, &b, "a", 500);
    b.try_sweep(
        crate::now_secs(),
        &crate::RetentionPolicy {
            clipboard_max_age_secs: 7 * 86400,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(in_place(&b, "old"), Some((false, 1)));
    a.delete_category(&work).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(rows(&b), 0, "cleaned out of All here");
    // A device that keeps All private and never saw the collection.
    let c = make(dir.path(), 3);
    c.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    transfer(&a, &c, "a", 500);
    assert_eq!(rows(&c), 0, "All is private here");
    let left: i64 = c
        .lock()
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn an_item_deleted_everywhere_does_not_enter_all_from_a_private_collection() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let note = text(&a, &work, "note");
    // Drive does not say that it is in All.
    over_drive(&a, &b);
    let personal = cat(&b, "Personal");
    b.set_category_shared(&personal, false).unwrap();
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    b.add_category(&received.id, &personal).unwrap();
    a.delete(&note.id).unwrap();
    over_drive(&a, &b);
    assert_eq!(in_place(&b, "note"), Some((false, 1)));
    b.remove_category(&received.id, &personal).unwrap();
    assert_eq!(in_place(&b, "note"), None);
}

#[test]
fn creating_an_item_in_a_private_collection_keeps_it_out_of_all_and_private() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let personal = cat(&a, "Personal");
    a.set_category_shared(&personal, false).unwrap();
    a.set_category_backup(&CategoryId("all".into()), true, false)
        .unwrap();

    let created = text(&a, &personal, "private note");
    assert!(created.hidden_from_history);
    assert_eq!(in_place(&a, "private note"), Some((false, 1)));

    transfer(&a, &b, "a", 500);
    over_drive(&a, &b);
    assert_eq!(in_place(&b, "private note"), None);
    let wire = serde_json::to_string(&a.library_changes(None, 500).unwrap()).unwrap();
    assert!(!wire.contains("private note"));
    let drive = serde_json::to_string(&drive_snapshot(&a)).unwrap();
    assert!(!drive.contains("private note"));

    a.remove_category(&created.id, &personal).unwrap();
    assert_eq!(in_place(&a, "private note"), None);
}

#[test]
fn adding_a_collection_after_the_previous_one_was_deleted_keeps_the_item_in_all() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let ideas = cat(&a, "Ideas");
    let note = text(&a, &work, "returned to all");
    a.set_hidden_from_history(&note.id, true).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&a, "returned to all"), Some((false, 1)));
    assert_eq!(in_place(&b, "returned to all"), Some((false, 1)));

    // Deleting Work puts the item back in All on every device.
    a.delete_category(&work).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&a, "returned to all"), Some((true, 0)));
    assert_eq!(in_place(&b, "returned to all"), Some((true, 0)));

    // Adding it to Ideas must keep it in All on both devices.
    a.add_category(&note.id, &ideas).unwrap();
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&a, "returned to all"), Some((true, 1)));
    assert_eq!(in_place(&b, "returned to all"), Some((true, 1)));
}

#[test]
fn leaving_the_last_collection_after_another_collection_was_deleted_returns_to_all() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let note = text(&a, &work, "saved");
    a.set_hidden_from_history(&note.id, true).unwrap();
    transfer(&a, &b, "a", 500);
    let personal = cat(&b, "Personal");
    b.set_category_shared(&personal, false).unwrap();
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    b.add_category(&received.id, &personal).unwrap();

    // Deleting Work puts the item back in All on A, while B still holds it in Personal.
    a.delete_category(&work).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&a, "saved"), Some((true, 0)));
    assert_eq!(in_place(&b, "saved"), Some((false, 1)));

    // Removing it from Personal on B must return it to All instead of deleting it everywhere.
    b.remove_category(&received.id, &personal).unwrap();
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&b, "saved"), Some((true, 0)));
    assert_eq!(in_place(&a, "saved"), Some((true, 0)));
}

#[test]
fn leaving_a_shared_collection_over_drive_does_not_enter_private_all() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    b.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    let work = cat(&a, "Work");
    let note = text(&a, &work, "work note");
    over_drive(&a, &b);
    assert_eq!(in_place(&b, "work note"), Some((false, 1)));

    // A removes the item from Work while keeping it in A's All; Drive sends Work = false only.
    a.remove_category(&note.id, &work).unwrap();
    over_drive(&a, &b);
    assert_eq!(in_place(&a, "work note"), Some((true, 0)));
    assert_eq!(in_place(&b, "work note"), None);
}

#[test]
fn protecting_an_item_withdraws_it_even_from_a_private_collection_or_private_all() {
    let dir = tempfile::tempdir().unwrap();
    let a = make(dir.path(), 1).with_sealer(std::sync::Arc::new(crate::TestSealer::default()));
    let b = make(dir.path(), 2);
    let work = cat(&a, "Work");
    let secret = text(&a, &work, "secret value");
    transfer(&a, &b, "a", 500);
    let personal = cat(&b, "Personal");
    b.set_category_shared(&personal, false).unwrap();
    b.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();
    let received = b.list(&crate::Query::All, 100, 0).pop().unwrap();
    b.add_category(&received.id, &personal).unwrap();
    assert_eq!(in_place(&b, "secret value"), Some((true, 2)));

    a.protect_existing_item(&secret.id).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "secret value"), None);
}

#[test]
fn remote_delete_splits_private_copies_for_all_actions_and_duplicate_routes() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    let ideas = cat(&a, "Ideas");
    let names = [
        "edit_star",
        "move_out",
        "add_shared",
        "reshare_col",
        "remove_last",
        "delete_col",
        "private_all",
    ];
    let mut a_items = std::collections::BTreeMap::new();
    for name in names {
        a_items.insert(name, text(&a, &work, name));
    }
    transfer(&a, &b, "a", 500);

    let personal = cat(&b, "Personal");
    b.set_category_shared(&personal, false).unwrap();
    let personal2 = cat(&b, "Personal2");
    b.set_category_shared(&personal2, false).unwrap();
    let find_b = |t: &str| {
        b.list(&crate::Query::All, 100, 0)
            .into_iter()
            .chain(
                b.categories()
                    .into_iter()
                    .flat_map(|c| b.list(&crate::Query::Category(c.id), 100, 0)),
            )
            .find(|i| i.payload.as_text() == Some(t))
    };
    let find_a = |t: &str| {
        a.list(&crate::Query::All, 100, 0)
            .into_iter()
            .chain(
                a.categories()
                    .into_iter()
                    .flat_map(|c| a.list(&crate::Query::Category(c.id), 100, 0)),
            )
            .find(|i| i.payload.as_text() == Some(t))
    };

    let mut old_uids = std::collections::BTreeMap::new();
    let mut b_ids = std::collections::BTreeMap::new();
    for name in names {
        let item = find_b(name).unwrap();
        old_uids.insert(name, uid_of(&b, "items", &item.id.0));
        b_ids.insert(name, item.id.clone());
    }
    // Put most items in Personal (out of All), `delete_col` in Personal2, and `private_all` in private All.
    for name in [
        "edit_star",
        "move_out",
        "add_shared",
        "reshare_col",
        "remove_last",
    ] {
        b.add_category(&b_ids[name], &personal).unwrap();
        b.set_hidden_from_history(&b_ids[name], true).unwrap();
    }
    b.add_category(&b_ids["delete_col"], &personal2).unwrap();
    b.set_hidden_from_history(&b_ids["delete_col"], true)
        .unwrap();
    b.set_category_shared(&CategoryId("all".into()), false)
        .unwrap();

    // Device A deletes all of them everywhere.
    for item in a_items.values() {
        a.delete(&item.id).unwrap();
    }
    // Deliver the delete twice over LAN and once over Drive.
    transfer(&a, &b, "a", 500);
    b.apply_library_page("a", &a.library_changes(None, 500).unwrap())
        .unwrap();
    over_drive(&a, &b);

    // Every split copy kept its local row id, got a fresh sync_uid, and the old uid is a normal tombstone.
    for name in names {
        let copy = find_b(name).expect(name);
        assert_eq!(copy.id, b_ids[name], "{name} keeps its local row id");
        let new_uid = uid_of(&b, "items", &copy.id.0);
        assert_ne!(new_uid, old_uids[name], "{name} gets a fresh sync_uid");
        let removed_at: Option<i64> = b
            .lock()
            .query_row(
                "SELECT removed_at FROM library_objects WHERE kind = 1 AND uid = ?1",
                [&old_uids[name]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            removed_at.is_some(),
            "old uid for {name} is an ordinary deleted tombstone"
        );
    }
    assert_eq!(in_place(&b, "private_all"), Some((true, 0)));
    assert_eq!(in_place(&b, "edit_star"), Some((false, 1)));
    assert_eq!(
        b.list(&crate::Query::Category(personal.clone()), 100, 0)
            .len(),
        5
    );

    // 1. Edit text, title and star while private: stays private, old item on A stays deleted.
    b.update_item(
        &b_ids["edit_star"],
        Some("edit_star edited".into()),
        Some(Some("Private title".into())),
    )
    .unwrap();
    b.set_favorite(&b_ids["edit_star"], true).unwrap();
    transfer(&b, &a, "b", 500);
    assert_eq!(find_a("edit_star"), None);
    assert_eq!(find_a("edit_star edited"), None);

    // 2. Remove from last private place: disappears locally, sends nothing to A.
    b.remove_category(&b_ids["remove_last"], &personal).unwrap();
    assert_eq!(in_place(&b, "remove_last"), None);
    transfer(&b, &a, "b", 500);
    assert_eq!(find_a("remove_last"), None);

    // 3. Delete private collection Personal2: copy returns to All locally, never revives on A.
    b.delete_category(&personal2).unwrap();
    assert_eq!(in_place(&b, "delete_col"), Some((true, 0)));
    transfer(&b, &a, "b", 500);
    assert_eq!(find_a("delete_col"), None);

    // 4. Move to shared Ideas: arrives on A ONLY in Ideas (not Work or All), with the new uid.
    let b_ideas = b
        .categories()
        .into_iter()
        .find(|c| c.name == "Ideas")
        .unwrap()
        .id;
    b.set_category(&b_ids["move_out"], Some(b_ideas.clone()))
        .unwrap();
    transfer(&b, &a, "b", 500);
    let a_moved = find_a("move_out").expect("moved copy arrives on A");
    assert_eq!(a_moved.all_categories(), vec![ideas.clone()]);
    assert!(a_moved.hidden_from_history);
    assert_ne!(uid_of(&a, "items", &a_moved.id.0), old_uids["move_out"]);

    // 5. Add to shared Ideas while keeping Personal: arrives on A ONLY in Ideas (not Work or All).
    b.add_category(&b_ids["add_shared"], &b_ideas).unwrap();
    transfer(&b, &a, "b", 500);
    let a_added = find_a("add_shared").expect("added copy arrives on A");
    assert_eq!(a_added.all_categories(), vec![ideas.clone()]);
    assert!(a_added.hidden_from_history);
    assert_ne!(uid_of(&a, "items", &a_added.id.0), old_uids["add_shared"]);

    // 6. Share Personal again: computer re-reads peers first (Rule 6), then sends only the
    // remaining Personal copies in Personal (never Work or All).
    b.set_category_shared(&personal, true).unwrap();
    transfer(&a, &b, "a", 500);
    transfer(&b, &a, "b", 500);
    let a_personal = a
        .categories()
        .into_iter()
        .find(|c| c.name == "Personal")
        .unwrap()
        .id;
    let a_reshared = find_a("reshare_col").expect("reshared copy arrives on A");
    assert_eq!(a_reshared.all_categories(), vec![a_personal.clone()]);
    assert!(a_reshared.hidden_from_history);
    assert_ne!(
        uid_of(&a, "items", &a_reshared.id.0),
        old_uids["reshare_col"]
    );
    let a_edited = find_a("edit_star edited").expect("edited copy arrives with Personal");
    assert_eq!(a_edited.custom_title.as_deref(), Some("Private title"));
    assert!(a_edited.favorite);
    assert_eq!(a_edited.all_categories(), vec![a_personal]);
    assert!(a_edited.hidden_from_history);
    assert_eq!(find_a("edit_star"), None);

    // 7. Share All again: private_all arrives on A ONLY in All (not Work), while removed/private items stay off A.
    b.set_category_shared(&CategoryId("all".into()), true)
        .unwrap();
    transfer(&b, &a, "b", 500);
    let a_all = find_a("private_all").expect("private_all arrives when All is shared");
    assert!(a_all.all_categories().is_empty());
    assert!(!a_all.hidden_from_history);
    assert_ne!(uid_of(&a, "items", &a_all.id.0), old_uids["private_all"]);
    assert_eq!(find_a("remove_last"), None);
    assert_eq!(find_a("delete_col"), None);
    assert!(a
        .list(&crate::Query::Category(work.clone()), 100, 0)
        .is_empty());

    // 8. A pending file whose bytes have not arrived yet is dropped on remote delete (not split),
    // and a local delete everywhere still removes private places too.
    let private_files = cat(&b, "PrivateFiles");
    b.set_category_shared(&private_files, false).unwrap();
    let remote_file = owned_clip(&a, &work, true);
    transfer(&a, &b, "a", 500);
    let pending_item = b
        .list(&crate::Query::All, 100, 0)
        .into_iter()
        .find(|i| i.payload.is_pending())
        .unwrap();
    b.add_category(&pending_item.id, &private_files).unwrap();
    a.delete(&remote_file.id).unwrap();
    transfer(&a, &b, "a", 500);
    assert!(b.get(&pending_item.id).is_none());
    assert!(b.library_pending("a", "", 10).unwrap().is_empty());

    let local_note = text(&b, &b_ideas, "delete locally");
    b.add_category(&local_note.id, &private_files).unwrap();
    b.delete(&local_note.id).unwrap();
    assert!(b.get(&local_note.id).is_none());
    assert!(b
        .list(&crate::Query::Category(private_files), 100, 0)
        .is_empty());
}

#[test]
fn leaving_a_collection_made_private_here_never_deletes_another_devices_item() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let work = cat(&a, "Work");
    text(&a, &work, "from the other computer");
    over_drive(&a, &b);

    // Drive does not say that A has it in All too, and being only in a private collection here
    // does not prove otherwise.
    let here = b
        .categories()
        .into_iter()
        .find(|c| c.name == "Work")
        .unwrap()
        .id;
    b.set_category_shared(&here, false).unwrap();
    let received = b
        .list(&crate::Query::Category(here.clone()), 100, 0)
        .pop()
        .unwrap();
    b.remove_category(&received.id, &here).unwrap();
    over_drive(&b, &a);
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&a, "from the other computer"), Some((true, 1)));
    assert_eq!(in_place(&b, "from the other computer"), Some((true, 0)));
}

#[test]
fn an_item_shown_in_all_here_is_in_all_everywhere_once_it_gets_a_new_collection() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (make(dir.path(), 1), make(dir.path(), 2));
    let (work, ideas) = (cat(&a, "Work"), cat(&a, "Ideas"));
    a.set_category_shared(&work, false).unwrap();
    a.insert_for_capture(
        NewItem::from_text(Lane::Clipboard, "note", Origin::pc(None), 1)
            .in_category(Some(work.clone())),
        true,
        false,
    )
    .unwrap();
    // Nobody was told whether it is in All.
    a.set_category_shared(&work, true).unwrap();
    transfer(&a, &b, "a", 500);
    assert_eq!(in_place(&b, "note"), Some((false, 1)));

    // It leaves the only collection B knows of, is in All there, and then gets another one.
    let named = |name: &str| {
        b.categories()
            .into_iter()
            .find(|c| c.name == name)
            .unwrap()
            .id
    };
    let received = b
        .list(&crate::Query::Category(named("Work")), 100, 0)
        .pop()
        .unwrap();
    b.remove_category(&received.id, &named("Work")).unwrap();
    assert_eq!(in_place(&b, "note"), Some((true, 0)));
    b.add_category(&received.id, &named("Ideas")).unwrap();
    transfer(&b, &a, "b", 500);
    assert_eq!(in_place(&b, "note"), Some((true, 1)));
    assert_eq!(in_place(&a, "note"), Some((true, 1)));
    let here = a.list(&crate::Query::Category(ideas), 100, 0);
    assert_eq!(here.len(), 1);
}
