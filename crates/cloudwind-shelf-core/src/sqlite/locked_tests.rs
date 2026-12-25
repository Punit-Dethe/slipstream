use std::{path::Path, sync::Arc};

use super::*;
use crate::{
    model::{NewItem, Origin},
    sqlite::{CloudRecord, LibraryPage},
    LibraryFilter, LibraryTab, Query,
};

fn make(dir: &Path, n: usize) -> SqliteStore {
    let dir = dir.join(n.to_string());
    fs::create_dir_all(&dir).unwrap();
    let store = SqliteStore::open_in_state_dir(&dir)
        .unwrap()
        .with_sealer(Arc::new(crate::TestSealer::default()));
    store.library_set_device(&member(n)).unwrap();
    store
}

fn member(n: usize) -> String {
    format!("{n:016x}{}", "0".repeat(48))
}

fn join(store: &SqliteStore, n: usize) {
    store.vault_join(&member(n), |_| Ok("sig".into())).unwrap();
}

fn waiting(store: &SqliteStore) -> Vec<(String, Vec<u8>)> {
    let status = store.vault_status().unwrap();
    status
        .waiting
        .into_iter()
        .map(|(id, value)| {
            let public = value.split('.').next().unwrap();
            (id, STANDARD.decode(public).unwrap())
        })
        .collect()
}

/// Two devices that know each other; only the first can open locked collections.
fn pair(dir: &Path) -> (SqliteStore, SqliteStore) {
    let (a, b) = (make(dir, 1), make(dir, 2));
    join(&a, 1);
    b.vault_join(&member(2), |_| Ok("sig".into())).unwrap();
    both(&a, &b);
    (a, b)
}

/// Two devices that can both open them.
fn trusted(dir: &Path) -> (SqliteStore, SqliteStore) {
    let (a, b) = pair(dir);
    a.vault_create(&all_boxes(&a)).unwrap().unwrap();
    both(&a, &b);
    join(&b, 2);
    assert!(b.vault_status().unwrap().has_key);
    (a, b)
}

fn all_boxes(store: &SqliteStore) -> Vec<(String, Vec<u8>)> {
    store
        .vault_fields()
        .unwrap()
        .iter()
        .filter_map(|(name, value)| {
            let public = STANDARD.decode(value.split('.').next()?).ok()?;
            Some((name.strip_prefix("box:")?.to_owned(), public))
        })
        .collect()
}

fn pages(from: &SqliteStore, to: &SqliteStore, name: &str) -> Vec<LibraryPage> {
    let mut since = to.library_cursor(name).unwrap();
    let mut sent = Vec::new();
    loop {
        let page = from.library_changes(since.as_deref(), 3).unwrap();
        to.apply_library_page(name, &page).unwrap();
        sent.push(page.clone());
        if !page.more {
            return sent;
        }
        since = Some(page.cursor);
    }
}

fn files(from: &SqliteStore, to: &SqliteStore, name: &str) {
    for pending in to.library_pending(name, "", 500).unwrap() {
        if let Some(mut blob) = from
            .library_blob(&pending.uid, &pending.sha256, u64::MAX)
            .unwrap()
        {
            assert!(to.library_complete(&pending, &mut blob.body).unwrap());
        }
    }
}

fn both(a: &SqliteStore, b: &SqliteStore) {
    let (a_name, b_name) = (device(a), device(b));
    for _ in 0..2 {
        pages(a, b, &a_name);
        files(a, b, &a_name);
        pages(b, a, &b_name);
        files(b, a, &b_name);
    }
}

fn device(store: &SqliteStore) -> String {
    store
        .lock()
        .query_row("SELECT device FROM library_state", [], |r| r.get(0))
        .unwrap()
}

fn cat(store: &SqliteStore, name: &str) -> CategoryId {
    if let Some(found) = store
        .try_categories_list()
        .unwrap()
        .into_iter()
        .find(|category| category.name == name)
    {
        return found.id;
    }
    store
        .sync_create_category(name, name, None)
        .unwrap()
        .category
        .id
}

fn note(store: &SqliteStore, text: &str, category: Option<&CategoryId>) -> ItemId {
    store
        .insert_with_status(
            NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(Some(SourceApp {
                    name: "Zettelapp".into(),
                    icon_png: None,
                    key: Some("zettel".into()),
                })),
                crate::now_secs(),
            )
            .in_category(category.cloned()),
            false,
        )
        .unwrap()
        .0
        .id
}

fn lock(store: &SqliteStore, category: &CategoryId) -> usize {
    store.set_category_locked(category, true).unwrap();
    store.settle_collection(category).unwrap()
}

fn unlock(store: &SqliteStore, category: &CategoryId) -> usize {
    store.set_category_locked(category, false).unwrap();
    store.settle_collection(category).unwrap()
}

/// Every text shown anywhere without an unlock.
fn shown(store: &SqliteStore) -> Vec<String> {
    let mut all = Vec::new();
    let mut tabs = vec![LibraryTab::History, LibraryTab::All, LibraryTab::Favorites];
    let mut queries = vec![Query::All, Query::Lane(Lane::Clipboard), Query::Favorites];
    for category in store.try_categories_list().unwrap() {
        tabs.push(LibraryTab::Category(category.id.clone()));
        queries.push(Query::Category(category.id));
    }
    for query in &queries {
        all.extend(store.try_list_items(query, 500, 0).unwrap());
    }
    for tab in &tabs {
        let filter = LibraryFilter {
            tab: tab.clone(),
            ..Default::default()
        };
        all.extend(store.library_items(&filter, 500, 0).unwrap());
        all.extend(store.library_cards(&filter).unwrap());
    }
    let mut texts: Vec<String> = all
        .iter()
        .map(|item| {
            item.payload
                .as_text()
                .or(item.payload.file_name())
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    texts.sort();
    texts.dedup();
    texts
}

fn found(store: &SqliteStore, needle: &str) -> usize {
    let mut n = store
        .try_list_items(&Query::Search(needle.into()), 50, 0)
        .unwrap()
        .len();
    for tab in [LibraryTab::History, LibraryTab::All] {
        let filter = LibraryFilter {
            tab,
            search: needle.into(),
            ..Default::default()
        };
        n += store.library_items(&filter, 50, 0).unwrap().len();
        n += store.library_page(&filter, 50, 0).unwrap().items.len();
        n += store
            .library_cards_page(&filter, 50, 0, &[])
            .unwrap()
            .items
            .len();
    }
    n
}

/// What a person sees in locked collections after the unlock.
fn inside(store: &SqliteStore) -> Vec<String> {
    let (items, unreadable) = store.open_locked_items().unwrap();
    assert_eq!(unreadable, 0);
    let mut texts: Vec<String> = items
        .into_iter()
        .map(|entry| match &entry.envelope {
            Some(envelope) => envelope
                .text
                .clone()
                .or(envelope.name.clone())
                .unwrap_or_default(),
            None => entry.item.payload.as_text().unwrap_or("?").to_owned(),
        })
        .collect();
    texts.sort();
    texts
}

fn on_disk(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if fs::read(&path).is_ok_and(|bytes| {
                bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes())
            }) {
                hits.push(path);
            }
        }
    }
    hits
}

fn wire(store: &SqliteStore) -> String {
    let mut out = serde_json::to_string(&store.library_changes(None, 500).unwrap()).unwrap();
    for kind in 0..2 {
        let mut after = String::new();
        while let Some(row) = store.cloud_next_record(kind, &after).unwrap() {
            after.clone_from(&row.uid);
            let record: Option<CloudRecord> = row.record;
            out.push_str(&serde_json::to_string(&record).unwrap());
        }
    }
    out
}

fn drive(from: &SqliteStore, to: &SqliteStore) {
    let mut records = Vec::new();
    for kind in 0..2 {
        let mut after = String::new();
        while let Some(row) = from.cloud_next_record(kind, &after).unwrap() {
            after.clone_from(&row.uid);
            records.extend(row.record);
        }
    }
    to.cloud_apply(records, false).unwrap();
}

fn attach(store: &SqliteStore, name: &str, bytes: &[u8], category: &CategoryId) -> ItemId {
    let path = store.write_owned_file(name, bytes, false).unwrap();
    let hash = vault::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
    store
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
        .id
}

#[test]
fn locking_hides_and_encrypts_on_every_device_and_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    let work = cat(&a, "Work");
    let secret = note(&a, "marker-qzx-token", None);
    a.add_category(&secret, &keys).unwrap();
    a.add_category(&secret, &work).unwrap();
    a.set_favorite(&secret, true).unwrap();
    a.update_item(&secret, None, Some(Some("titleqzx".into())))
        .unwrap();
    a.set_rich_formats(&secret, Some(b"<b>marker-qzx-token</b>"), None)
        .unwrap();
    note(&a, "open note", Some(&work));
    both(&a, &b);
    assert_eq!(shown(&b), ["marker-qzx-token", "open note"]);

    assert_eq!(lock(&a, &keys), 0);
    assert!(a.category_locked(&keys));
    for text in ["marker-qzx", "titleqzx", "Zettelapp"] {
        assert!(!wire(&a).contains(text) || text == "Zettelapp");
    }
    both(&a, &b);
    b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap();
    for (store, n) in [(&a, 1), (&b, 2)] {
        assert_eq!(shown(store), ["open note"]);
        assert_eq!(
            found(store, "marker-qzx") + found(store, "titleqzx") + found(store, "ma"),
            0
        );
        assert_eq!(inside(store), ["marker-qzx-token"]);
        assert!(store.has_locked_categories());
        let counts = store.try_counts_snapshot().unwrap();
        assert_eq!((counts.all, counts.favorites), (1, 0));
        assert_eq!(counts.category(&cat(store, "Keys")), 0);
        for text in ["marker-qzx", "titleqzx"] {
            assert!(!wire(store).contains(text), "{n} sends {text}");
            assert_eq!(
                on_disk(&dir.path().join(n.to_string()), text),
                [""; 0].map(PathBuf::from)
            );
        }
    }

    // The other device removes the lock: everything is back where it was, everywhere.
    assert_eq!(unlock(&b, &cat(&b, "Keys")), 0);
    both(&a, &b);
    assert_eq!(shown(&a), ["marker-qzx-token", "open note"]);
    let back = a.try_get_item(&secret).unwrap().unwrap();
    assert_eq!(back.custom_title.as_deref(), Some("titleqzx"));
    assert_eq!(back.origin.app.unwrap().name, "Zettelapp");
    assert!(back.favorite && back.has_rich && !back.hidden_from_history);
    assert_eq!(back.categories.len(), 2);
    assert_eq!(
        ItemStore::get_rich_formats(&a, &secret)
            .unwrap()
            .html
            .unwrap(),
        b"<b>marker-qzx-token</b>"
    );
    assert_eq!(found(&a, "marker-qzx"), 7);
}

#[test]
fn files_and_long_texts_travel_encrypted() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    let bytes = [b"pdfmarkerqzx ".repeat(30_000), b"end".to_vec()].concat();
    let file = attach(&a, "contract-qzx.pdf", &bytes, &keys);
    let long = "longmarkerqzx ".repeat(70_000);
    note(&a, &long, Some(&keys));
    both(&a, &b);
    assert_eq!(lock(&a, &keys), 0);
    both(&a, &b);
    b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap();
    for (store, n) in [(&a, 1), (&b, 2)] {
        assert!(shown(store).is_empty());
        assert_eq!(store.open_locked_items().unwrap().0.len(), 2);
        for text in [
            "pdfmarkerqzx",
            "longmarkerqzx",
            "contract-qzx",
            "application/pdf",
        ] {
            assert!(!wire(store).contains(text));
            assert_eq!(
                on_disk(&dir.path().join(n.to_string()), text).len(),
                0,
                "{text} on {n}"
            );
        }
        for entry in store.open_locked_items().unwrap().0 {
            let envelope = entry.envelope.unwrap();
            let mut out = Vec::new();
            store
                .read_locked_file(&entry.item.id, &envelope, &mut out)
                .unwrap();
            if let Some(name) = &envelope.name {
                assert_eq!((name.as_str(), out == bytes), ("contract-qzx.pdf", true));
            } else {
                assert_eq!(out, long.as_bytes());
            }
        }
    }
    // An edit of something in a locked collection stays inside.
    a.update_item(&file, None, Some(Some("renamed-qzx".into())))
        .unwrap();
    both(&a, &b);
    assert!(!wire(&b).contains("renamed-qzx"));
    let titles: Vec<_> = b
        .open_locked_items()
        .unwrap()
        .0
        .iter()
        .filter_map(|entry| entry.envelope.as_ref()?.title.clone())
        .collect();
    assert_eq!(titles, ["renamed-qzx"]);

    assert_eq!(unlock(&b, &cat(&b, "Keys")), 0);
    both(&a, &b);
    for store in [&a, &b] {
        let items = store.try_list_items(&Query::All, 10, 0).unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            match &item.payload {
                Payload::File { path, name, .. } => {
                    assert_eq!(fs::read(path).unwrap(), bytes);
                    assert_eq!(name, "contract-qzx.pdf");
                    assert_eq!(item.custom_title.as_deref(), Some("renamed-qzx"));
                }
                payload => assert_eq!(payload.as_text(), Some(long.as_str())),
            }
        }
    }
}

#[test]
fn a_new_device_reads_nothing_until_it_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = pair(dir.path());
    let keys = cat(&a, "Keys");
    note(&a, "marker one", Some(&keys));
    assert!(a.set_category_locked(&keys, true).is_err(), "no key yet");
    // Only this device gets the vault: the other one joined later.
    let mine: Vec<_> = all_boxes(&a)
        .into_iter()
        .filter(|(id, _)| *id == member(1))
        .collect();
    let code = a.vault_create(&mine).unwrap().unwrap();
    assert!(a.vault_create(&mine).unwrap().is_none());
    lock(&a, &keys);
    both(&a, &b);
    join(&b, 2);
    let status = b.vault_status().unwrap();
    assert!(status.exists && !status.has_key && status.has_code && status.waiting.is_empty());
    assert!(b.open_locked_items().is_err());
    assert!(b.vault_create(&[]).is_err(), "a second vault helps nobody");
    let b_keys = cat(&b, "Keys");
    let loose = note(&b, "loose", None);
    assert!(b.add_category(&loose, &b_keys).is_err());
    assert!(b.set_category_locked(&b_keys, false).is_err());
    assert_eq!(shown(&b), ["loose"]);

    let who = waiting(&a);
    assert_eq!(who.len(), 1);
    assert_eq!(who[0].0, member(2));
    a.vault_allow(&who).unwrap();
    assert!(waiting(&a).is_empty());
    both(&a, &b);
    join(&b, 2);
    assert_eq!(inside(&b), ["marker one"]);
    b.add_category(&loose, &b_keys).unwrap();
    both(&a, &b);
    assert_eq!(inside(&a), ["loose", "marker one"]);

    // The code opens it on a device nobody can allow.
    let c = make(dir.path(), 3);
    join(&c, 3);
    drive(&a, &c);
    assert!(!c
        .vault_recover("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", Some(me(&c)))
        .unwrap());
    assert!(c.vault_recover(&code.to_lowercase(), Some(me(&c))).unwrap());
    assert_eq!(inside(&c), ["loose", "marker one"]);
    assert_ne!(*a.vault_new_code().unwrap(), *code);
    let d = make(dir.path(), 4);
    join(&d, 4);
    drive(&a, &d);
    assert!(
        !d.vault_recover(&code, Some(me(&d))).unwrap(),
        "the old code is void"
    );
}

fn me(store: &SqliteStore) -> (String, Vec<u8>) {
    all_boxes(store)
        .into_iter()
        .find(|(id, _)| id.starts_with(&device(store)))
        .unwrap()
}

#[test]
fn what_another_device_adds_meanwhile_is_hidden_at_once_and_sealed_later() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    let work = cat(&a, "Work");
    let shared = note(&a, "in both", Some(&keys));
    both(&a, &b);
    let (b_keys, b_work) = (cat(&b, "Keys"), cat(&b, "Work"));
    // Apart: one locks, the other adds to it and puts a locked item somewhere else.
    lock(&a, &keys);
    note(&b, "late marker", Some(&b_keys));
    let there = b
        .try_list_items(&Query::Category(b_keys.clone()), 9, 0)
        .unwrap()
        .into_iter()
        .find(|item| item.payload.as_text() == Some("in both"))
        .unwrap()
        .id;
    b.add_category(&there, &b_work).unwrap();
    pages(&b, &a, &device(&b));
    both(&a, &b);
    assert!(shown(&a).is_empty() && shown(&b).is_empty());
    assert_eq!(inside(&b), ["in both", "late marker"]);

    // Each waits a minute for the other before it does the work.
    let (mut seen_a, mut seen_b) = (BTreeMap::new(), BTreeMap::new());
    assert_eq!(a.settle_stragglers(&mut seen_a, 1_000, 60_000).unwrap(), 1);
    assert_eq!(b.settle_stragglers(&mut seen_b, 30_000, 60_000).unwrap(), 1);
    assert_eq!(a.settle_stragglers(&mut seen_a, 60_999, 60_000).unwrap(), 1);
    assert_eq!(a.settle_stragglers(&mut seen_a, 61_000, 60_000).unwrap(), 0);
    both(&a, &b);
    assert_eq!(
        b.settle_stragglers(&mut seen_b, 100_000, 60_000).unwrap(),
        0
    );
    assert!(!wire(&a).contains("late marker") && !wire(&b).contains("late marker"));
    assert_eq!(inside(&a), ["in both", "late marker"]);

    // Moving it out opens it, for both.
    a.set_category(&shared, Some(work)).unwrap();
    both(&a, &b);
    assert_eq!(shown(&b), ["in both"]);
    assert_eq!(inside(&b), ["late marker"]);
    // And back to All.
    a.add_category(&shared, &keys).unwrap();
    both(&a, &b);
    assert!(shown(&b).is_empty());
    a.set_category(&shared, None).unwrap();
    both(&a, &b);
    for store in [&a, &b] {
        assert_eq!(shown(store), ["in both"]);
        assert!(found(store, "in both") > 0);
    }
}

#[test]
fn the_lock_of_another_device_is_finished_by_this_one() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    note(&a, "first marker", Some(&keys));
    both(&a, &b);
    // It stopped right after the flag.
    a.set_category_locked(&keys, true).unwrap();
    assert!(shown(&a).is_empty());
    assert!(!wire(&a).contains("first marker"), "about to be encrypted");
    pages(&a, &b, "a");
    assert!(shown(&b).is_empty());
    b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap();
    both(&a, &b);
    assert_eq!(
        (inside(&a), inside(&b)),
        (
            vec!["first marker".to_owned()],
            vec!["first marker".to_owned()]
        )
    );
    // The same with removing it.
    a.set_category_locked(&keys, false).unwrap();
    pages(&a, &b, "a");
    assert!(shown(&b).is_empty());
    b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap();
    both(&a, &b);
    assert_eq!(
        (shown(&a), shown(&b)),
        (
            vec!["first marker".to_owned()],
            vec!["first marker".to_owned()]
        )
    );
}

#[test]
fn deleting_works_for_items_and_for_an_opened_collection_only() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    let gone = note(&a, "gone", Some(&keys));
    note(&a, "stays", Some(&keys));
    lock(&a, &keys);
    both(&a, &b);
    let there = b.open_locked_items().unwrap().0;
    let there = there
        .iter()
        .find(|entry| entry.envelope.as_ref().unwrap().text.as_deref() == Some("gone"))
        .unwrap();
    b.remove_category(&there.item.id, &cat(&b, "Keys")).unwrap();
    both(&a, &b);
    assert!(a.try_get_item(&gone).unwrap().is_none());
    assert_eq!(inside(&a), ["stays"]);
    assert!(a.delete_category(&keys).is_err());
    assert!(a.set_category_shared(&keys, false).is_err());
    unlock(&a, &keys);
    a.delete_category(&keys).unwrap();
    both(&a, &b);
    assert_eq!(
        (shown(&a), shown(&b)),
        (vec!["stays".to_owned()], vec!["stays".to_owned()])
    );
    let private = cat(&a, "Private");
    a.set_category_shared(&private, false).unwrap();
    assert!(a.set_category_locked(&private, true).is_err());
}

#[test]
fn protected_items_join_the_locked_collection_and_leave_it_protected() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    let text = note(&a, "protectedqzx", Some(&keys));
    let file = attach(&a, "safe-qzx.pdf", b"filebytesqzx", &keys);
    both(&a, &b);
    a.protect_item(&text).unwrap();
    a.protect_item(&file).unwrap();
    both(&a, &b);
    assert!(
        shown(&b).is_empty(),
        "protected items stay on their computer"
    );
    lock(&a, &keys);
    assert!(!wire(&a).contains("qzx"));
    both(&a, &b);
    assert_eq!(inside(&b), ["protectedqzx", "safe-qzx.pdf"]);
    b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap();
    assert_eq!(on_disk(dir.path(), "protectedqzx").len(), 0);
    assert_eq!(on_disk(dir.path(), "filebytesqzx").len(), 0);
    assert!(a.protect_item(&text).is_err());

    unlock(&a, &keys);
    assert!(!wire(&a).contains("qzx"), "readable for nobody on the way");
    both(&a, &b);
    assert_eq!(on_disk(dir.path(), "protectedqzx").len(), 0);
    for (id, name) in [(&text, "protectedqzx"), (&file, "safe-qzx.pdf")] {
        let item = a.try_get_item(id).unwrap().unwrap();
        assert!(item.secret_concealed && item.lane == Lane::Clipboard);
        let payload = a.unseal_protected(id).unwrap().unwrap();
        assert!(payload.text == name || payload.file_name == name);
    }
    let copy = a.decrypt_protected_file(&file, dir.path()).unwrap();
    assert_eq!(fs::read(copy).unwrap(), b"filebytesqzx");
}

#[test]
fn an_encrypted_file_that_is_late_never_costs_the_readable_one() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    attach(&a, "late.pdf", b"some bytes", &keys);
    both(&a, &b);
    lock(&a, &keys);
    pages(&a, &b, "a");
    assert!(shown(&b).is_empty());
    let hidden = b.open_locked_items().unwrap().0;
    assert_eq!(hidden.len(), 1);
    assert!(hidden[0].envelope.is_none());
    let Payload::File { path, .. } = &hidden[0].item.payload else {
        panic!("the file went away")
    };
    assert_eq!(fs::read(path).unwrap(), b"some bytes");
    // It waits for the file instead of encrypting it a second time.
    assert_eq!(b.settle_stragglers(&mut BTreeMap::new(), 0, 0).unwrap(), 0);
    files(&a, &b, "a");
    assert!(!path.exists());
    assert_eq!(inside(&b), ["late.pdf"]);
}

#[test]
fn two_vaults_made_apart_both_open() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = pair(dir.path());
    let (x, y) = (cat(&a, "X"), cat(&b, "Y"));
    a.vault_create(&all_boxes(&a)).unwrap().unwrap();
    b.vault_create(&all_boxes(&b)).unwrap().unwrap();
    note(&a, "from a", Some(&x));
    note(&b, "from b", Some(&y));
    lock(&a, &x);
    lock(&b, &y);
    both(&a, &b);
    join(&a, 1);
    join(&b, 2);
    both(&a, &b);
    assert_eq!(a.vaults().unwrap().len(), 2);
    assert_eq!(inside(&a), ["from a", "from b"]);
    assert_eq!(inside(&b), ["from a", "from b"]);
}

#[test]
fn a_new_account_forgets_the_keys_and_a_copy_brings_them_back() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _) = trusted(dir.path());
    let keys = cat(&a, "Keys");
    note(&a, "kept marker", Some(&keys));
    lock(&a, &keys);
    let copy = dir.path().join("copy.tar");
    a.write_copy(&copy, "PC").unwrap();
    assert!(on_disk(dir.path(), "kept marker").is_empty());
    a.clear_for_new_account(&[]).unwrap();
    assert_eq!(a.vault_status().unwrap(), VaultStatus::default());
    a.restore_copy(&copy, &[]).unwrap();
    assert!(shown(&a).is_empty());
    assert_eq!(inside(&a), ["kept marker"]);
}

#[test]
fn the_shelf_shows_locked_items_only_while_open() {
    use crate::{locked_picture, sqlite::LockedShelf};

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(make(dir.path(), 1));
    join(&store, 1);
    store.vault_create(&all_boxes(&store)).unwrap();
    let keys = cat(&store, "Keys");
    let other = cat(&store, "Other");
    let first = note(&store, "sesame-one phrase", Some(&keys));
    note(&store, "in the open sesame", None);
    let file = attach(&store, "plan.pdf", b"contents of the plan", &keys);
    lock(&store, &keys);

    let shelf = LockedShelf::new(Arc::clone(&store));
    let filter = |category: &CategoryId, search: &str| LibraryFilter {
        tab: LibraryTab::Category(category.clone()),
        search: search.into(),
        ..Default::default()
    };
    let names = |filter: &LibraryFilter| {
        let page = shelf.try_list_cards_page(filter, 10, 0, &[]).unwrap();
        assert_eq!(page.total, page.items.len());
        let locked = matches!(filter.tab, LibraryTab::Category(_));
        assert!(page
            .items
            .iter()
            .all(|item| locked == (item.lane == Lane::Locked)));
        let mut names: Vec<_> = page
            .items
            .iter()
            .map(|item| {
                let payload = &item.payload;
                payload
                    .as_text()
                    .or(payload.file_name())
                    .unwrap()
                    .to_owned()
            })
            .collect();
        names.sort();
        names
    };
    assert!(names(&filter(&keys, "")).is_empty());
    assert!(shelf.get(&first).is_none());
    assert!(shelf.try_get_card(&first).unwrap().is_none());
    assert!(shelf.file(&file, dir.path()).is_err());
    assert!(shelf.update_item(&first, Some("x".into()), None).is_err());

    assert_eq!(shelf.open().unwrap(), 0);
    assert_eq!(names(&filter(&keys, "")), ["plan.pdf", "sesame-one phrase"]);
    assert_eq!(names(&filter(&keys, "sesame")), ["sesame-one phrase"]);
    assert_eq!(names(&filter(&keys, "plan")), ["plan.pdf"]);
    // All and the other collections stay as they are, also in search.
    let everywhere = LibraryFilter {
        search: "sesame".into(),
        ..Default::default()
    };
    assert_eq!(names(&everywhere), ["in the open sesame"]);
    assert!(names(&filter(&other, "")).is_empty());
    let types = shelf.try_present_types(&LibraryTab::Category(keys.clone()));
    assert_eq!(types.unwrap().len(), 2);

    let copy = shelf.file(&file, &dir.path().join("unsealed")).unwrap();
    assert_eq!(copy.file_name().unwrap(), "plan.pdf");
    assert_eq!(fs::read(copy).unwrap(), b"contents of the plan");

    // What changes while it is open shows up.
    let edited = shelf
        .update_item(&first, Some("sesame-two".into()), Some(Some("Door".into())))
        .unwrap();
    assert_eq!(edited.payload, Payload::Text("sesame-two".into()));
    assert_eq!(edited.custom_title.as_deref(), Some("Door"));
    note(&store, "added later", Some(&keys));
    assert_eq!(
        names(&filter(&keys, "")),
        ["added later", "plan.pdf", "sesame-two"]
    );
    shelf.set_category(&first, Some(other.clone())).unwrap();
    assert_eq!(names(&filter(&keys, "")), ["added later", "plan.pdf"]);

    shelf.close();
    assert!(names(&filter(&keys, "")).is_empty());
    assert!(shelf.get(&file).is_none());
    assert!(locked_picture(&PathBuf::from("locked-picture").join(&file.0)).is_none());
}
