use std::{collections::HashMap, fs, path::Path, sync::Arc, thread};

use super::*;
use crate::{fake::FakeStore, model::SourceApp, retention::DEFAULT_CLIPBOARD_MAX_AGE_SECS};

const DAY: u64 = 86_400;
const NOW: u64 = 100 * DAY;

fn mem(dir: &Path) -> SqliteStore {
    SqliteStore::open_in_memory(&dir.join("shelf")).unwrap()
}

fn on_disk(dir: &Path) -> SqliteStore {
    SqliteStore::open_in_state_dir(dir).unwrap()
}

#[test]
fn reopens_legacy_lan_items() {
    let temp = tempfile::tempdir().unwrap();
    let store = on_disk(temp.path());
    let id = store
        .insert(NewItem::from_text(
            Lane::QuickSend,
            "old transfer",
            Origin::device("localsend"),
            NOW,
        ))
        .unwrap()
        .id;
    drop(store);

    let item = on_disk(temp.path()).get(&id).unwrap();
    assert_eq!(item.origin.device, "LAN");
    assert_eq!(item.lane, Lane::QuickSend);
    assert_eq!(item.payload, Payload::Text("old transfer".into()));
}

fn clip(text: &str, at: u64) -> NewItem {
    NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), at)
}

fn quick(text: &str, at: u64, expires: Option<u64>) -> NewItem {
    NewItem::from_text(Lane::QuickSend, text, Origin::device("Pixel 8"), at).expiring_at(expires)
}

fn file_item(path: &Path, sha: Option<&str>, at: u64) -> NewItem {
    NewItem::from_file(
        Lane::Clipboard,
        path,
        3,
        "image/png",
        sha.map(str::to_owned),
        Origin::pc(None),
        at,
    )
}

fn cat(id: &str, name: &str, pos: u32) -> Category {
    Category {
        id: id.into(),
        name: name.into(),
        position: pos,
        color: None,
    }
}

fn drain(rx: &Receiver<ShelfEvent>) -> Vec<ShelfEvent> {
    rx.try_iter().collect()
}

fn texts(v: &[Item]) -> Vec<String> {
    v.iter()
        .map(|it| match &it.payload {
            Payload::File { name, .. } => name.clone(),
            p => p.as_text().unwrap().to_owned(),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Parity with FakeStore (the reference implementation)
// ---------------------------------------------------------------------------------------------

/// Runs one scenario against a store and returns a transcript in which store-specific ids are
/// replaced by insertion labels (`#0`, `#1`, ...), so two stores can be compared.
fn scenario(s: &dyn ItemStore) -> Vec<String> {
    let mut labels: HashMap<ItemId, String> = HashMap::new();
    let mut out = Vec::new();
    let rx = s.subscribe();
    macro_rules! label {
        ($id:expr) => {{
            let n = labels.len();
            labels
                .entry($id.clone())
                .or_insert_with(|| format!("#{n}"))
                .clone()
        }};
    }
    macro_rules! log {
        ($($t:tt)*) => { out.push(format!($($t)*)) };
    }
    let show = |labels: &HashMap<ItemId, String>, v: &[Item]| -> String {
        v.iter()
            .map(|it| {
                format!(
                    "{}:{}:{}:{}:{}:{:?}:{:?}:{:?}",
                    labels.get(&it.id).cloned().unwrap_or("?".into()),
                    it.kind.as_str(),
                    it.lane.as_str(),
                    it.favorite,
                    it.category.as_ref().map(|c| c.as_str()).unwrap_or("-"),
                    it.expires_at,
                    it.thumb,
                    it.payload,
                )
            })
            .collect::<Vec<_>>()
            .join(" | ")
    };

    s.upsert_category(cat("p", "Prompts", 1)).unwrap();
    s.upsert_category(cat("c", "Colors", 0)).unwrap();
    s.upsert_category(cat("a", "Assets", 2)).unwrap();
    log!(
        "upsert empty: {:?}",
        s.upsert_category(cat("x", "  ", 0))
            .map_err(|e| e.to_string())
    );
    s.upsert_category(cat("p", "Prompts!", 1)).unwrap();
    log!("cats: {:?}", s.categories());

    let mut ids = Vec::new();
    let inserts = vec![
        clip("hello world", NOW - 10),
        clip("#0080ff", NOW - 10),
        clip(" #0080FF ", NOW - 9), // duplicate (normalised colour, within window)
        clip("https://rust-lang.org", NOW - 8),
        quick("from phone", NOW - 7, Some(NOW + 3600)),
        quick("expired", NOW - 7, Some(NOW - 1)),
        clip("hello world", NOW - 7), // outside the 2s window: new item
        clip("same second a", NOW - 5),
        clip("same second b", NOW - 5),
        file_item(Path::new("/nowhere/a.png"), Some("ABCD"), NOW - 4),
        file_item(Path::new("/nowhere/b.png"), Some("abcd"), NOW - 3), // duplicate by hash
        file_item(Path::new("/nowhere/c.png"), None, NOW - 3),
        file_item(Path::new("/nowhere/c.png"), None, NOW - 3), // no hash: never deduped
        clip("old", NOW - 20 * DAY),
        clip("in cat", NOW - 30 * DAY).in_category(Some("p".into())),
        clip("fav", NOW - 30 * DAY).favorited(true),
    ];
    for n in inserts {
        let it = s.insert(n).unwrap();
        ids.push(it.id.clone());
        log!("insert -> {}", label!(it.id));
    }
    let bad = s.insert(clip("x", NOW).in_category(Some("nope".into())));
    log!(
        "insert bad cat: {:?}",
        bad.map(|_| ()).map_err(|e| e.to_string())
    );

    s.set_favorite(&ids[0], true).unwrap();
    s.set_category(&ids[3], Some("c".into())).unwrap();
    s.set_category(&ids[7], Some("a".into())).unwrap();
    s.set_category(&ids[7], None).unwrap();
    s.set_thumb(&ids[9], Some(Path::new("/thumbs/a.png")))
        .unwrap();
    log!(
        "thumb unknown: {:?}",
        s.set_thumb(&"nope".into(), Some(Path::new("/thumbs/x.png")))
            .map_err(|e| e.to_string())
    );
    log!(
        "fav unknown: {:?}",
        s.set_favorite(&"nope".into(), true)
            .map_err(|e| e.to_string())
    );
    log!(
        "cat unknown item: {:?}",
        s.set_category(&"nope".into(), None)
            .map_err(|e| e.to_string())
    );
    log!(
        "cat unknown cat: {:?}",
        s.set_category(&ids[0], Some("zz".into()))
            .map_err(|e| e.to_string())
    );
    log!(
        "delete unknown: {:?}",
        s.delete(&"nope".into()).map_err(|e| e.to_string())
    );

    for q in [
        Query::All,
        Query::Lane(Lane::Clipboard),
        Query::Lane(Lane::QuickSend),
        Query::Category("p".into()),
        Query::Category("c".into()),
        Query::Favorites,
        Query::Search("HELLO".into()),
        Query::Search("he".into()),
        Query::Search("png".into()),
        Query::Search("pixel".into()),
        Query::Search("  ".into()),
        Query::Search("zzz".into()),
        Query::Search("#0080".into()),
    ] {
        log!("{q:?}: {}", show(&labels, &s.list(&q, 100, 0)));
    }
    log!("page: {}", show(&labels, &s.list(&Query::All, 3, 2)));
    log!(
        "page past end: {}",
        show(&labels, &s.list(&Query::All, 3, 100))
    );
    log!("counts: {:?}", s.counts());
    log!(
        "get: {}",
        show(&labels, &s.get(&ids[4]).into_iter().collect::<Vec<_>>())
    );

    s.delete(&ids[1]).unwrap();
    let policy = RetentionPolicy {
        clipboard_max_items: 4,
        ..RetentionPolicy::default()
    };
    log!("sweep: {}", s.sweep(NOW, &policy));
    log!("sweep again: {}", s.sweep(NOW, &policy));
    log!(
        "after sweep: {}",
        show(&labels, &s.list(&Query::All, 100, 0))
    );
    log!("counts: {:?}", s.counts());

    let events: Vec<String> = drain(&rx)
        .into_iter()
        .map(|e| match e {
            ShelfEvent::Added(id) => format!("Added({})", label!(id)),
            ShelfEvent::Removed(id) => format!("Removed({})", label!(id)),
            ShelfEvent::Changed(id) => format!("Changed({})", label!(id)),
            other => format!("{other:?}"),
        })
        .collect();
    log!("events: {events:?}");
    out
}

#[test]
fn parity_with_fake_store() {
    let d = tempfile::tempdir().unwrap();
    let fake = scenario(&FakeStore::new());
    let sql = scenario(&mem(d.path()));
    for (i, (a, b)) in fake.iter().zip(&sql).enumerate() {
        assert_eq!(a, b, "transcript line {i} differs");
    }
    assert_eq!(fake.len(), sql.len());
    // Same scenario on disk.
    let d2 = tempfile::tempdir().unwrap();
    assert_eq!(scenario(&on_disk(d2.path())), fake);
}

#[test]
fn parity_on_sample_data() {
    // FakeShelfApi's ~30 sample items, inserted into both stores, then every query compared.
    let sample = crate::fake::FakeStore::new();
    crate::fake::seed(&sample, NOW);
    let mut all = sample.list(&Query::All, 1000, 0);
    all.reverse(); // oldest first
    let d = tempfile::tempdir().unwrap();
    let sql = mem(d.path());
    let fake = FakeStore::new();
    for c in sample.categories() {
        sql.upsert_category(c.clone()).unwrap();
        fake.upsert_category(c).unwrap();
    }
    for it in &all {
        let n = NewItem {
            kind: it.kind,
            lane: it.lane,
            payload: it.payload.clone(),
            origin: it.origin.clone(),
            created_at: it.created_at,
            expires_at: it.expires_at,
            favorite: it.favorite,
            category: it.category.clone(),
            thumb: it.thumb.clone(),
            custom_title: it.custom_title.clone(),
            secret_kind: it.secret_kind,
            secret_concealed: it.secret_concealed,
        };
        let a = fake.insert(n.clone()).unwrap();
        let b = sql.insert(n).unwrap();
        if let Some(m) = &it.link_meta {
            fake.set_link_meta(&a.id, Some(m.clone())).unwrap();
            sql.set_link_meta(&b.id, Some(m.clone())).unwrap();
        }
    }
    // Ids differ between stores (fake-0001 vs it-000000000001); compare everything else.
    let strip = |v: Vec<Item>| -> Vec<Item> {
        v.into_iter()
            .map(|mut i| {
                i.id = ItemId(String::new());
                i
            })
            .collect()
    };
    let mut queries = vec![
        Query::All,
        Query::Favorites,
        Query::Lane(Lane::QuickSend),
        Query::Lane(Lane::Clipboard),
    ];
    queries.extend(
        sample
            .categories()
            .into_iter()
            .map(|c| Query::Category(c.id)),
    );
    for needle in [
        "a", "png", "PIXEL", "#", "http", "rust", "fn main", "notion", "zzzz",
    ] {
        queries.push(Query::Search(needle.into()));
    }
    for q in &queries {
        assert_eq!(
            strip(fake.list(q, 1000, 0)),
            strip(sql.list(q, 1000, 0)),
            "{q:?}"
        );
    }
    assert_eq!(fake.counts(), sql.counts());
    for now in [NOW, NOW + DAY, NOW + 20 * DAY] {
        assert_eq!(
            fake.sweep(now, &RetentionPolicy::default()),
            sql.sweep(now, &RetentionPolicy::default()),
            "sweep at {now}"
        );
        assert_eq!(
            strip(fake.list(&Query::All, 1000, 0)),
            strip(sql.list(&Query::All, 1000, 0))
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Retention edge cases on the SQLite store
// ---------------------------------------------------------------------------------------------

fn fill_clipboard(s: &SqliteStore, n: usize) -> Vec<Item> {
    (0..n)
        .map(|i| {
            s.insert(clip(&format!("text {i}"), NOW - i as u64))
                .unwrap()
        })
        .collect()
}

#[test]
fn the_item_limit_evicts_the_oldest() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let limit = RetentionPolicy::default().clipboard_max_items;
    let items = fill_clipboard(&s, limit);
    assert_eq!(s.sweep(NOW, &RetentionPolicy::default()), 0);
    assert_eq!(s.len(), limit);

    let newest = s.insert(clip("newest", NOW + 1)).unwrap();
    let rx = s.subscribe();
    assert_eq!(s.sweep(NOW + 1, &RetentionPolicy::default()), 1);
    assert_eq!(
        drain(&rx),
        vec![
            ShelfEvent::Removed(items[limit - 1].id.clone()),
            ShelfEvent::CountsChanged
        ]
    );
    assert!(s.get(&items[limit - 1].id).is_none());
    assert!(s.get(&newest.id).is_some());
    assert_eq!(s.counts().clipboard as usize, limit);
}

#[test]
fn ten_thousand_history_rows_prune_in_bounded_batches() {
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let store = mem(dir.path());
    let text = "    let value = compute(); // repeated statement\n".repeat(76);
    for n in 0..10_000 {
        store
            .insert(clip(&format!("fn fixture_{n}() {{\n{text}}}"), NOW - n))
            .unwrap();
    }
    let code = crate::library::LibraryFilter {
        kind: Some(crate::library::TypeFilter::Code),
        ..Default::default()
    };
    let page = store.library_page(&code, 60, 0).unwrap();
    assert_eq!((page.total, page.items.len()), (10_000, 60));
    let policy = RetentionPolicy::default();
    let baseline = {
        let conn = store.lock();
        let start = Instant::now();
        let full = query_many(&conn, "WHERE favorite = 0 AND category IS NULL", &[]).unwrap();
        let ids = crate::retention::items_to_expire(&full, NOW, &policy);
        let removed = full
            .into_iter()
            .filter(|item| ids.contains(&item.id))
            .count();
        assert_eq!(removed, 9_000);
        start.elapsed()
    };
    let mut slowest = Duration::ZERO;
    let mut batches = 0;
    loop {
        let start = Instant::now();
        let removed = store.sweep_batch(NOW, &policy).unwrap();
        slowest = slowest.max(start.elapsed());
        batches += 1;
        if removed < RETENTION_BATCH {
            break;
        }
    }
    assert_eq!(store.len(), 1_000);
    assert_eq!(batches, 9_000_usize.div_ceil(RETENTION_BATCH));
    eprintln!("10k history: old lock-held selection and matching {baseline:?}; slowest new batch {slowest:?}");
}

#[test]
fn fifteen_day_boundary() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let max = DEFAULT_CLIPBOARD_MAX_AGE_SECS;
    let file = |name: &str, at| s.insert(file_item(Path::new(name), None, at)).unwrap();
    let young = file("/young.png", NOW - max + 1);
    let edge = file("/edge.png", NOW - max);
    let old = file("/old.png", NOW - max - 1);
    let text = s.insert(clip("text outlives files", NOW - 3 * max)).unwrap();
    assert_eq!(s.sweep(NOW, &RetentionPolicy::default()), 2);
    assert!(s.get(&young.id).is_some());
    assert!(s.get(&edge.id).is_none(), "age == max expires");
    assert!(s.get(&old.id).is_none());
    // One second later the young item reaches the boundary too.
    assert_eq!(s.sweep(NOW + 1, &RetentionPolicy::default()), 1);
    assert_eq!(s.len(), 1);
    // Somebody who asks for a shorter history gets that for text too.
    let short = RetentionPolicy {
        clipboard_max_age_secs: max - DAY,
        ..Default::default()
    };
    assert_eq!(s.sweep(NOW, &short), 1);
    assert!(s.get(&text.id).is_none());
}

#[test]
fn retention_keeps_favorites_and_category_files() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("p", "Prompts", 0)).unwrap();
    let fav = s
        .insert(clip("fav", NOW - 40 * DAY).favorited(true))
        .unwrap();
    let in_cat = s
        .insert(clip("cat", NOW - 40 * DAY).in_category(Some("p".into())))
        .unwrap();
    let later_fav = s.insert(clip("later fav", NOW - 40 * DAY)).unwrap();
    s.set_favorite(&later_fav.id, true).unwrap();
    let q_fav = s.insert(quick("qf", 0, Some(10)).favorited(true)).unwrap();
    let q_cat = s.insert(quick("qc", 0, Some(10))).unwrap();
    s.set_category(&q_cat.id, Some("p".into())).unwrap();
    // The old categorized item expires from All but stays in the category.
    fill_clipboard(&s, 500);
    let short = RetentionPolicy {
        clipboard_max_age_secs: 14 * DAY,
        ..Default::default()
    };
    assert_eq!(s.sweep(NOW, &short), 1);
    assert!(s.get(&in_cat.id).unwrap().hidden_from_history);
    for id in [&fav.id, &in_cat.id, &later_fav.id, &q_fav.id, &q_cat.id] {
        assert!(s.get(id).is_some());
    }
    // Un-favoriting makes it eligible again.
    s.set_favorite(&later_fav.id, false).unwrap();
    assert_eq!(s.sweep(NOW, &short), 1);
    assert!(s.get(&later_fav.id).is_none());
}

#[test]
fn quick_send_ttl() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let p = RetentionPolicy::default();
    let past = s.insert(quick("past", 0, Some(NOW - 1))).unwrap();
    let now = s.insert(quick("now", 0, Some(NOW))).unwrap();
    let future = s.insert(quick("future", 0, Some(NOW + 1))).unwrap();
    let saved = s.insert(quick("saved", 0, None)).unwrap();
    let max = s
        .insert(quick(
            "max",
            0,
            Some(crate::quick_send_expires_at(u64::MAX, &p)),
        ))
        .unwrap();
    assert_eq!(s.get(&max.id).unwrap().expires_at, Some(u64::MAX));
    assert_eq!(s.sweep(NOW, &p), 2);
    assert!(s.get(&past.id).is_none() && s.get(&now.id).is_none());
    assert!(s.get(&future.id).is_some() && s.get(&saved.id).is_some());
    // Quick Send items are not subject to the clipboard count/age rules.
    assert_eq!(
        s.sweep(
            NOW,
            &RetentionPolicy {
                clipboard_max_items: 0,
                clipboard_max_age_secs: 0,
                ..p
            }
        ),
        0
    );
    assert_eq!(s.sweep(u64::MAX - 1, &p), 1); // future
    assert!(s.get(&max.id).is_some() && s.get(&saved.id).is_some());
}

// ---------------------------------------------------------------------------------------------
// Search, dedupe, events
// ---------------------------------------------------------------------------------------------

#[test]
fn color_search_backfills_v8_and_combines_with_library_filters() {
    use crate::{LibraryFilter, TypeFilter};

    let dir = tempfile::tempdir().unwrap();
    let mut conn = Connection::open(dir.path().join(DB_FILE_NAME)).unwrap();
    schema::migrate_to(&mut conn, 8).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE samples(n) AS (
             SELECT 1 UNION ALL SELECT n+1 FROM samples WHERE n < 129
         )
         INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, created_at, search_body)
         SELECT n, 'legacy-' || n, 'color', 'clipboard', 'hex', '#D3D3D3', 'pc', 1000,
                '#d3d3d3' || char(31) || 'figma' FROM samples",
    ).unwrap();
    drop(conn);

    let s = on_disk(dir.path());
    assert_eq!(schema::user_version(&s.lock()).unwrap(), SCHEMA_VERSION);
    for text in ["#808080", "rgb(211, 211, 211)", "The light grey door"] {
        s.insert(clip(text, 1001)).unwrap();
    }
    for search in ["light grey", "LIGHT GRAY"] {
        let filter = LibraryFilter {
            kind: Some(TypeFilter::Color),
            search: search.into(),
            ..Default::default()
        };
        assert_eq!(s.library_page(&filter, 10, 0).unwrap().total, 130);
    }
    assert_eq!(s.list(&Query::Search("figma".into()), 200, 0).len(), 129);
}

#[test]
fn link_metadata_migrates_from_v9_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let mut conn = Connection::open(dir.path().join(DB_FILE_NAME)).unwrap();
    schema::migrate_to(&mut conn, 9).unwrap();
    conn.execute_batch(
        "INSERT INTO items (id, kind, lane, ptype, text, origin_device, created_at,
                            link_present, link_title, link_image, link_fetched_at)
         VALUES ('legacy', 'link', 'clipboard', 'url', 'https://example.org', 'pc', 1000,
                 1, 'Title', 'legacy.png', 1000)",
    ).unwrap();
    drop(conn);

    let store = on_disk(dir.path());
    let id = ItemId("legacy".into());
    let mut item = store.get(&id).unwrap();
    let mut meta = item.link_meta.take().unwrap();
    assert_eq!(meta.image_kind, crate::LinkImageKind::Preview);
    assert_eq!(meta.description, None);
    assert_eq!(meta.image, Some(PathBuf::from("legacy.png")));
    meta.image_kind = crate::LinkImageKind::Favicon;
    meta.description = Some("A short description".into());
    store.set_link_meta(&id, Some(meta.clone())).unwrap();
    assert_eq!(store.get(&id).unwrap().link_meta, Some(meta.clone()));
    meta.description = Some("Updated description".into());
    item.link_meta = Some(meta);
    store.replace_item(&item).unwrap();
    assert_eq!(store.get(&id).unwrap().link_meta, item.link_meta);
}

#[test]
fn migrates_v6_icons_and_deduplicates_new_writes() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join(DB_FILE_NAME);
    let mut conn = Connection::open(&db).unwrap();
    schema::migrate_to(&mut conn, 6).unwrap();
    conn.execute_batch(
        "INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, app_name, app_icon,
                            created_at, search_body)
         VALUES (1, 'first', 'text', 'clipboard', 'text', 'alpha', 'pc', 'Notepad', X'010203',
                 1000, 'alpha' || char(31) || 'notepad'),
                (2, 'second', 'text', 'clipboard', 'text', 'beta', 'pc', 'Notepad', X'010203',
                 1001, 'beta' || char(31) || 'notepad');",
    ).unwrap();
    drop(conn);

    let s = on_disk(d.path());
    assert_eq!(schema::user_version(&s.lock()).unwrap(), SCHEMA_VERSION);
    let mut clip = clip("https://example.org", 1002);
    let source = SourceApp {
        name: "Notepad".into(),
        key: None,
        icon_png: Some(vec![1, 2, 3].into()),
    };
    clip.origin.app = Some(source.clone());
    let new = s.insert(clip).unwrap();
    let found = s.list(&Query::Search("NOTEPAD".into()), 10, 0);
    assert_eq!(found.len(), 3);
    assert!(found.iter().all(|item| item.origin.app.as_ref() == Some(&source)));
    assert_eq!(
        s.list(&Query::shelf_search("type:link notepad"), 10, 0),
        vec![new.clone()],
    );
    assert_eq!(s.list(&Query::shelf_search("type:text notepad"), 10, 0).len(), 2);

    let icon_count = || s.lock().query_row("SELECT count(*) FROM source_icons", [], |r| {
        r.get::<_, i64>(0)
    }).unwrap();
    assert_eq!(icon_count(), 1);
    assert_eq!(s.lock().query_row(
        "SELECT count(*) FROM items WHERE app_icon IS NOT NULL", [], |r| r.get::<_, i64>(0),
    ).unwrap(), 0);

    let mut recopy = self::clip("https://example.org", 1003);
    recopy.origin.app = Some(SourceApp { name: "Clipboard".into(), key: None, icon_png: None });
    let (updated, inserted) = s.insert_with_status(recopy, true).unwrap();
    assert!(!inserted);
    assert_eq!(updated.id, new.id);
    assert_eq!(s.list(&Query::shelf_search("type:link clipboard"), 10, 0), [updated]);
    assert!(s.list(&Query::shelf_search("type:link notepad"), 10, 0).is_empty());

    for item in found {
        s.delete(&item.id).unwrap();
    }
    assert_eq!(icon_count(), 0);
}

#[test]
fn fts_search() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    assert!(s.fts_enabled(), "bundled SQLite ships FTS5");
    let mut app = clip("Summarise this \"quoted\" text", NOW);
    app.origin.app = Some(SourceApp {
        name: "Notepad".into(),
        key: None,
        icon_png: Some(vec![1, 2, 3].into()),
    });
    s.insert(app).unwrap();
    let link = s.insert(clip("https://example.com/page", NOW + 1)).unwrap();
    s.insert(clip("#AbCdEf", NOW + 2)).unwrap();
    s.insert(clip("Ünïcödé Straße", NOW + 3)).unwrap();
    s.insert(file_item(Path::new("/x/Holiday_Photo.JPG"), None, NOW + 4))
        .unwrap();
    s.set_link_meta(
        &link.id,
        Some(LinkMeta {
            title: Some("Example Domain Title".into()),
            image: None,
            fetched_at: 5,
            ..Default::default()
        }),
    )
    .unwrap();

    let find = |n: &str| texts(&s.list(&Query::Search(n.into()), 100, 0));
    assert_eq!(find("SUMMARISE"), ["Summarise this \"quoted\" text"]);
    assert_eq!(find("\"quoted\""), ["Summarise this \"quoted\" text"]); // quotes escaped
    assert_eq!(find("notepad"), ["Summarise this \"quoted\" text"]); // app name
    assert_eq!(find("domain tit"), ["https://example.com/page"]); // link title
    assert_eq!(find("example.com/pa"), ["https://example.com/page"]);
    assert_eq!(find("abcdef"), ["#ABCDEF"]); // hex (normalised)
    assert_eq!(find("holiday_photo"), ["Holiday_Photo.JPG"]); // file name
    assert_eq!(find("ünïcö"), ["Ünïcödé Straße"]);
    assert_eq!(find("  STRASSE ").len(), 0); // substring, not stemming
    assert_eq!(
        find("pc").len(),
        5,
        "origin device, 2-char needle uses instr fallback"
    );
    assert_eq!(find("ä").len(), 0);
    assert_eq!(find("e.").len(), 1);
    assert_eq!(find("***").len(), 0); // FTS syntax characters are literal
    assert_eq!(find("AND OR NOT").len(), 0);
    assert_eq!(find("").len(), 5);
    // Ordering and paging apply to search too.
    assert_eq!(s.list(&Query::Search("e".into()), 2, 0).len(), 2);
    assert_eq!(
        texts(&s.list(&Query::Search("f".into()), 1, 0)),
        ["#ABCDEF"]
    );

    // Updates and deletes keep the index in sync.
    s.set_link_meta(&link.id, None).unwrap();
    assert!(find("domain tit").is_empty());
    s.delete(&link.id).unwrap();
    assert!(find("example.com").is_empty());
}

#[test]
fn search_fallback_without_fts() {
    let d = tempfile::tempdir().unwrap();
    let mut s = mem(d.path());
    s.insert(clip("Hello World", NOW)).unwrap();
    s.fts = false;
    assert_eq!(
        texts(&s.list(&Query::Search("LO WO".into()), 10, 0)),
        ["Hello World"]
    );
    assert_eq!(
        texts(&s.list(&Query::Search("100%".into()), 10, 0)).len(),
        0
    );
}

#[test]
fn dedupe_window() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let a = s.insert(clip("hello", 100)).unwrap();
    let rx = s.subscribe();
    for at in [98, 100, 102] {
        assert_eq!(s.insert(clip("hello", at)).unwrap(), a, "at {at}");
    }
    assert!(drain(&rx).is_empty(), "duplicates emit nothing");
    let b = s.insert(clip("hello", 103)).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(
        drain(&rx),
        vec![ShelfEvent::Added(b.id.clone()), ShelfEvent::CountsChanged]
    );
    // 104 is within 2s of b (103) but 4s from a, so it duplicates b.
    assert_eq!(s.insert(clip("hello", 104)).unwrap().id, b.id);
    // Files match by hash (case-insensitive) and name; hashless files are never deduped.
    let f = s
        .insert(file_item(Path::new("/a.png"), Some("ABC"), 200))
        .unwrap();
    assert_eq!(
        s.insert(file_item(Path::new("/another/a.png"), Some("abc"), 201))
            .unwrap()
            .id,
        f.id
    );
    let g = s.insert(file_item(Path::new("/c.png"), None, 200)).unwrap();
    assert_ne!(
        s.insert(file_item(Path::new("/c.png"), None, 200))
            .unwrap()
            .id,
        g.id
    );
    // Text and a file can never collide.
    assert_ne!(s.insert(clip("abc", 200)).unwrap().id, f.id);
    assert_eq!(s.len(), 6);
}

#[test]
fn history_refresh_respects_lane_collection_origin_and_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = mem(dir.path());
    let category = CategoryId("notes".into());
    store
        .upsert_category(Category {
            id: category.clone(),
            name: "Notes".into(),
            position: 0,
            color: None,
        })
        .unwrap();
    let quick = store
        .insert(NewItem::from_text(
            Lane::QuickSend,
            "same",
            Origin::pc(None),
            100,
        ))
        .unwrap();
    let categorized = store
        .insert(clip("same", 100).in_category(Some(category)))
        .unwrap();
    let phone = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "same",
            Origin::device("phone"),
            100,
        ))
        .unwrap();
    // The same text from another device is the same card. Quick Send and collections keep theirs.
    let (history, inserted) = store.insert_with_status(clip("same", 101), true).unwrap();
    assert!(!inserted);
    assert_eq!(history.id, phone.id);
    assert_ne!(history.id, quick.id);
    assert_ne!(history.id, categorized.id);
    let (bumped, inserted) = store.insert_with_status(clip("same", 102), true).unwrap();
    assert!(!inserted);
    assert_eq!(bumped.id, history.id);
    assert_eq!(bumped.created_at, 102);
    store.insert(clip("another clip", 102)).unwrap();
    store.insert_with_status(clip("same", 102), true).unwrap();
    assert_eq!(store.list(&Query::All, 1, 0)[0].id, history.id);
    // Copied again much later: still the same History item, moved to the top, no second entry.
    store.insert(clip("newer clip", 5_000)).unwrap();
    let (recopied, inserted) = store.insert_with_status(clip("same", 90_000), true).unwrap();
    assert!(!inserted);
    assert_eq!(recopied.id, history.id);
    assert_eq!(store.list(&Query::All, 1, 0)[0].id, history.id);
    // Without the History refresh flag (e.g. a non-capture insert) the 2 s window still applies.
    let (_, inserted) = store.insert_with_status(clip("same", 200_000), false).unwrap();
    assert!(inserted);
    let first = store
        .insert(file_item(Path::new("/a.png"), Some("ABC"), 200))
        .unwrap();
    let renamed = store
        .insert(file_item(Path::new("/b.png"), Some("ABC"), 201))
        .unwrap();
    assert_ne!(first.id, renamed.id);
}

#[test]
fn pending_thumbnail_jobs_find_old_files_past_recent_text() {
    let dir = tempfile::tempdir().unwrap();
    let store = mem(dir.path());
    let file = store
        .insert(file_item(Path::new("/old.png"), None, 100))
        .unwrap();
    for i in 0..280 {
        store.insert(clip(&format!("text {i}"), 101 + i)).unwrap();
    }
    store
        .set_thumb(&file.id, Some(&dir.path().join("deleted.png")))
        .unwrap();
    let cached = store
        .insert(file_item(Path::new("/cached.png"), None, 100))
        .unwrap();
    let cache_path = dir.path().join("cached.png");
    std::fs::write(&cache_path, b"cached thumbnail").unwrap();
    store.set_thumb(&cached.id, Some(&cache_path)).unwrap();
    let (next, jobs) = store.pending_thumbnail_jobs(0).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].0, file.id);
    assert!(next.is_none());

    #[cfg(feature = "thumbnails")]
    {
        // Thumbnails of the old size are made again, unless the picture itself is that small.
        let picture = |name: &str, width: u32, height: u32| {
            let path = dir.path().join(name);
            image::RgbImage::new(width, height).save(&path).unwrap();
            path
        };
        let old_thumb = picture("old-thumb.png", 256, 144);
        let large = store
            .insert(file_item(&picture("large.png", 640, 360), None, 100))
            .unwrap();
        let small = store
            .insert(file_item(&picture("small.png", 256, 145), None, 100))
            .unwrap();
        for item in [&large, &small] {
            store.set_thumb(&item.id, Some(&old_thumb)).unwrap();
        }
        let due = |store: &SqliteStore| -> Vec<ItemId> {
            let (_, jobs) = store.pending_thumbnail_jobs(0).unwrap();
            jobs.into_iter().map(|job| job.0).filter(|id| *id != file.id).collect()
        };
        assert_eq!(due(&store), [large.id.clone()]);
        store
            .set_thumb(&large.id, Some(&picture("new-thumb.png", 512, 288)))
            .unwrap();
        assert!(due(&store).is_empty());
    }
}

#[test]
fn subscribe_fans_out_and_forgets_dropped_receivers() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let a = s.subscribe();
    let b = s.subscribe();
    let it = s.insert(clip("x", 1)).unwrap();
    let want = vec![ShelfEvent::Added(it.id.clone()), ShelfEvent::CountsChanged];
    assert_eq!(drain(&a), want);
    assert_eq!(drain(&b), want);
    drop(b);
    s.set_favorite(&it.id, true).unwrap();
    assert_eq!(s.subscribers.lock().unwrap().len(), 1);
    assert_eq!(
        drain(&a),
        vec![
            ShelfEvent::Changed(it.id.clone()),
            ShelfEvent::CountsChanged
        ]
    );
}

#[test]
fn subscribe_with_wake_runs_the_hook_once_per_batch_after_sending() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(mem(d.path()));
    let wakes = Arc::new(AtomicUsize::new(0));
    let rx = s.subscribe_with_wake({
        let wakes = wakes.clone();
        move || {
            wakes.fetch_add(1, Ordering::SeqCst);
        }
    });
    let it = s.insert(clip("x", 1)).unwrap();
    // Added + CountsChanged arrive as one batch: one wake, and the events are already queued.
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(
        drain(&rx),
        vec![ShelfEvent::Added(it.id.clone()), ShelfEvent::CountsChanged]
    );
    drop(rx);
    s.set_favorite(&it.id, true).unwrap();
    assert!(
        s.subscribers.lock().unwrap().is_empty(),
        "hook dropped with its receiver"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------------------------
// Persistence, migrations, concurrency
// ---------------------------------------------------------------------------------------------

#[test]
fn persists_and_never_reuses_ids() {
    let d = tempfile::tempdir().unwrap();
    let (a, b);
    {
        let s = on_disk(d.path());
        s.upsert_category(cat("p", "Prompts", 0)).unwrap();
        a = s
            .insert(clip("a", 1).in_category(Some("p".into())).favorited(true))
            .unwrap();
        b = s.insert(clip("b", 2)).unwrap();
        s.delete(&b.id).unwrap();
    }
    assert!(d.path().join(DB_FILE_NAME).is_file());
    assert!(d.path().join(SHELF_DIR_NAME).join(THUMBS_DIR_NAME).is_dir());
    let s = on_disk(d.path());
    assert_eq!(s.get(&a.id), Some(a.clone()));
    assert_eq!(s.categories(), vec![cat("p", "Prompts", 0)]);
    let c = s.insert(clip("c", 3)).unwrap();
    assert!(c.id > b.id, "{} must sort after deleted {}", c.id, b.id);
}

#[test]
fn migrates_v1_database() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join(DB_FILE_NAME);
    {
        let mut conn = Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 1).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 1);
        conn.execute_batch(
            "INSERT INTO categories VALUES ('p', 'Prompts', 0);
             INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, created_at,
                                favorite, category, search_body)
             VALUES (7, 'it-000000000007', 'text', 'clipboard', 'text', 'Legacy Prompt', 'pc',
                     1000, 0, 'p', 'legacy prompt' || char(31) || 'pc');",
        )
        .unwrap();
    }
    let s = SqliteStore::open(&db, &d.path().join(SHELF_DIR_NAME)).unwrap();
    assert_eq!(schema::user_version(&s.lock()).unwrap(), SCHEMA_VERSION);
    assert!(s.fts_enabled());
    let found = s.list(&Query::Search("legacy".into()), 10, 0);
    assert_eq!(
        texts(&found),
        ["Legacy Prompt"],
        "FTS index rebuilt from old rows"
    );
    assert_eq!(found[0].category, Some("p".into()));
    assert_eq!(s.counts().category(&"p".into()), 1);
    // New ids continue after the old max seq.
    let new_id = s.insert(clip("new", 2000)).unwrap().id.0;
    assert!(new_id.starts_with("it-000000000008-"), "{new_id}");
    // External ids (added in v2) work on the migrated table.
    let (e, new) = s.insert_external("drop:x", clip("ext", 3000)).unwrap();
    assert!(new);
    assert_eq!(s.find_external("drop:x"), Some(e));
}

#[test]
fn refuses_newer_schema() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join(DB_FILE_NAME);
    {
        let conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
    }
    let err = SqliteStore::open(&db, &d.path().join("shelf"))
        .err()
        .expect("must refuse");
    assert!(err.to_string().contains("newer"), "{err}");
}

#[test]
fn concurrent_inserts_while_sweeping() {
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(on_disk(d.path()));
    let rx = s.subscribe();
    let policy = RetentionPolicy {
        clipboard_max_items: 50,
        ..RetentionPolicy::default()
    };
    let writers: Vec<_> = (0..4)
        .map(|t| {
            let s = s.clone();
            thread::spawn(move || {
                for i in 0..60u64 {
                    s.insert(clip(&format!("t{t} i{i}"), NOW + i)).unwrap();
                }
            })
        })
        .collect();
    let sweeper = {
        let s = s.clone();
        thread::spawn(move || {
            let mut removed = 0;
            for _ in 0..40 {
                removed += s.sweep(NOW + 100, &policy);
                let _ = s.list(&Query::All, 20, 0);
                let _ = s.counts();
            }
            removed
        })
    };
    for w in writers {
        w.join().unwrap();
    }
    let mut removed = sweeper.join().unwrap();
    removed += s.sweep(NOW + 100, &policy);
    assert_eq!(s.len(), 50);
    assert_eq!(removed, 240 - 50);
    let events = drain(&rx);
    let added = events
        .iter()
        .filter(|e| matches!(e, ShelfEvent::Added(_)))
        .count();
    let gone = events
        .iter()
        .filter(|e| matches!(e, ShelfEvent::Removed(_)))
        .count();
    assert_eq!((added, gone), (240, 190));
    // Survivors are exactly the newest 50 (ties by id).
    let all = s.list(&Query::All, 1000, 0);
    assert!(all.iter().all(|it| it.created_at >= NOW + 47));
}

// ---------------------------------------------------------------------------------------------
// Files: ownership, deletion safety, crash-safe writes
// ---------------------------------------------------------------------------------------------

#[test]
fn deletes_only_owned_files() {
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    let shelf = s.shelf_dir().to_path_buf();

    // Inside the shelf folder: deleted with the item, together with its thumbnail.
    let owned = s.write_owned_file("clip.png", b"png", false).unwrap();
    let thumb = s.write_owned_file("clip.webp", b"thumb", true).unwrap();
    assert!(thumb.starts_with(s.thumbs_dir()));
    let mut n = file_item(&owned, None, 1);
    n.thumb = Some(thumb.clone());
    let it = s.insert(n).unwrap();
    s.delete(&it.id).unwrap();
    assert!(!owned.exists() && !thumb.exists());

    // Outside: a Quick Send file in <receive_dir>/Temp, and the state dir itself.
    let temp = d.path().join("Downloads").join("Cloudwind").join("Temp");
    fs::create_dir_all(&temp).unwrap();
    let qs = temp.join("photo.jpg");
    fs::write(&qs, b"keep").unwrap();
    let outside_thumb = d.path().join("thumb.png");
    fs::write(&outside_thumb, b"keep").unwrap();
    let mut n = file_item(&qs, None, 2);
    n.thumb = Some(outside_thumb.clone());
    let it = s.insert(n).unwrap();
    s.delete(&it.id).unwrap();
    assert!(qs.exists() && outside_thumb.exists());

    // `..` escaping the shelf folder, the shelf folder itself, a directory inside it, and the
    // database file are never deleted.
    let sneaky = shelf.join("..").join("thumb.png");
    let dir_inside = shelf.join("sub");
    fs::create_dir_all(&dir_inside).unwrap();
    for p in [
        sneaky,
        shelf.clone(),
        dir_inside.clone(),
        d.path().join(DB_FILE_NAME),
    ] {
        let it = s.insert(file_item(&p, None, 3)).unwrap();
        s.delete(&it.id).unwrap();
    }
    assert!(outside_thumb.exists() && shelf.is_dir() && dir_inside.is_dir());
    assert!(d.path().join(DB_FILE_NAME).is_file());

    // A file still referenced by another item survives until the last reference goes.
    let shared = s.write_owned_file("shared.png", b"x", false).unwrap();
    let a = s.insert(file_item(&shared, None, 4)).unwrap();
    let b = s.insert(file_item(&shared, None, 4)).unwrap();
    s.delete(&a.id).unwrap();
    assert!(shared.exists());
    s.delete(&b.id).unwrap();
    assert!(!shared.exists());

    // Sweep removes owned files too, and still never touches outside files.
    let swept = s.write_owned_file("old.png", b"x", false).unwrap();
    s.insert(file_item(&swept, None, NOW - 30 * DAY)).unwrap();
    s.insert(file_item(&qs, None, NOW - 30 * DAY)).unwrap();
    assert_eq!(s.sweep(NOW, &RetentionPolicy::default()), 2);
    assert!(!swept.exists());
    assert!(qs.exists());
}

#[cfg(unix)]
#[test]
fn symlink_pointing_outside_is_not_followed() {
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    let target = d.path().join("precious.txt");
    fs::write(&target, b"keep").unwrap();
    let link = s.shelf_dir().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let it = s.insert(file_item(&link, None, 1)).unwrap();
    s.delete(&it.id).unwrap();
    assert!(target.exists());
}

#[test]
fn owned_writes_are_exclusive_and_gc_requires_verified_references() {
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    let a = s.write_owned_file("keep.png", b"first", false).unwrap();
    let b = s.write_owned_file("keep.png", b"second", false).unwrap();
    assert_ne!(a, b);
    assert_eq!(a.file_name(), b.file_name());
    assert_eq!(fs::read(&a).unwrap(), b"first");
    assert_eq!(fs::read(&b).unwrap(), b"second");
    s.insert(NewItem::from_file(
        Lane::Clipboard,
        a.clone(),
        5,
        "image/png",
        None,
        Origin::pc(None),
        NOW,
    ))
    .unwrap();

    s.collect_orphan_blobs(GC_GRACE).unwrap();
    assert!(b.exists());
    s.lock()
        .execute_batch("ALTER TABLE items RENAME TO broken")
        .unwrap();
    assert!(s.collect_orphan_blobs(std::time::Duration::ZERO).is_err());
    assert!(b.exists());
    s.lock()
        .execute_batch("ALTER TABLE broken RENAME TO items")
        .unwrap();
    s.collect_orphan_blobs(std::time::Duration::ZERO).unwrap();
    assert!(a.exists());
    assert!(!b.exists());
}

#[test]
fn card_projection_limits_text_and_shares_icons_while_searching_full_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let store = mem(dir.path());
    let app = SourceApp {
        name: "Editor".into(),
        key: None,
        icon_png: Some(vec![1, 2, 3].into()),
    };
    let full = format!("\u{2003}{}\u{e9} hiddenneedle", "x".repeat(1023));
    let mut long = clip(&full, NOW);
    long.origin.app = Some(app.clone());
    let long = store.insert(long).unwrap();
    let mut short = clip("short hiddenneedle", NOW);
    short.origin.app = Some(app);
    let short = store.insert(short).unwrap();

    let filter = crate::LibraryFilter {
        search: "hiddenneedle".into(),
        ..Default::default()
    };
    let cards = store.try_list_cards(&filter).unwrap();
    assert_eq!(cards.len(), 2);
    let long_card = cards.iter().find(|item| item.id == long.id).unwrap();
    let short_card = cards.iter().find(|item| item.id == short.id).unwrap();
    assert_eq!(long_card.payload, Payload::Text("x".repeat(1023)));
    assert_eq!(short_card.payload, short.payload);
    assert!(Arc::ptr_eq(
        long_card
            .origin
            .app
            .as_ref()
            .unwrap()
            .icon_png
            .as_ref()
            .unwrap(),
        short_card
            .origin
            .app
            .as_ref()
            .unwrap()
            .icon_png
            .as_ref()
            .unwrap(),
    ));
    assert_eq!(store.get(&long.id).unwrap().payload, Payload::Text(full));
}

#[test]
fn orphan_gc_removes_only_aged_unreferenced_thumbnail_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = on_disk(dir.path());
    let thumbs = store.thumbs_dir();
    let referenced = thumbs.join("referenced.png");
    let orphan = thumbs.join("orphan.png");
    let partial = thumbs.join("thumb-abandoned.part");
    let fresh = thumbs.join("fresh.png");
    let fresh_partial = thumbs.join("thumb-active.part");
    let cutoff = std::time::SystemTime::now() - GC_GRACE * 2;
    for path in [&referenced, &orphan, &partial] {
        fs::File::create(path)
            .unwrap()
            .set_modified(cutoff)
            .unwrap();
    }
    fs::write(&fresh, []).unwrap();
    fs::write(&fresh_partial, []).unwrap();
    let item = store.insert(clip("keep", NOW)).unwrap();
    store.set_thumb(&item.id, Some(&referenced)).unwrap();

    store.record_storage_error(crate::StorageHealthKind::DiskFull, "disk full", true);
    assert!(store.collect_orphan_blobs(GC_GRACE).is_err());
    assert!(orphan.exists());
    assert!(partial.exists());
    store.note_success(true);

    store.collect_orphan_blobs(GC_GRACE).unwrap();
    assert!(referenced.exists());
    assert!(fresh.exists());
    assert!(fresh_partial.exists());
    assert!(!orphan.exists());
    assert!(!partial.exists());
}

#[test]
fn full_disk_after_partial_write_discards_staging() {
    let dir = tempfile::tempdir().unwrap();
    let store = mem(dir.path());
    let result = store.publish_blob(store.shelf_dir(), "write.bin", |f| -> Result<()> {
        f.write_all(b"first chunk")?;
        Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(store.shelf_dir()).unwrap().count(), 1);
}

#[test]
fn capture_rejected_or_locked_insert_discards_owned_blob() {
    use crate::capture::{execute_capture, CaptureImage, CaptureInput, CapturePolicy};
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    s.lock()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON items
                            BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
        )
        .unwrap();
    let input = CaptureInput {
        image: Some(CaptureImage {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
        }),
        ..Default::default()
    };
    let policy = CapturePolicy {
        enabled: true,
        ..Default::default()
    };
    assert!(execute_capture(&s, &s, &input, &policy, NOW).is_err());
    assert_eq!(fs::read_dir(s.shelf_dir()).unwrap().count(), 1);

    s.lock().execute_batch("DROP TRIGGER fail").unwrap();
    s.lock().busy_timeout(std::time::Duration::ZERO).unwrap();
    let writer = Connection::open(d.path().join(DB_FILE_NAME)).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(execute_capture(&s, &s, &input, &policy, NOW).is_err());
    assert_eq!(fs::read_dir(s.shelf_dir()).unwrap().count(), 1);
    assert!(s.is_empty());
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn external_links() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let rx = s.subscribe();
    let (a, new) = s.insert_external("drop:1", clip("same", 5)).unwrap();
    assert!(new);
    // Idempotent per external id, and content dedupe is bypassed for linked items.
    let (again, new) = s.insert_external("drop:1", clip("other", 6)).unwrap();
    assert!(!new);
    assert_eq!(again, a);
    let (b, _) = s.insert_external("drop:2", clip("same", 5)).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(s.external_id_of(&b.id).as_deref(), Some("drop:2"));
    assert_eq!(s.external_id_of(&ItemId("nope".into())), None);
    s.insert(clip("unlinked", 7)).unwrap();
    s.insert_external("other:1", clip("o", 8)).unwrap();
    let linked: Vec<String> = s
        .external_items("drop:")
        .into_iter()
        .map(|(e, _)| e)
        .collect();
    assert_eq!(linked, ["drop:1", "drop:2"]);

    let mut upd = b.clone();
    upd.expires_at = Some(99);
    upd.payload = Payload::Text("changed".into());
    s.replace_item(&upd).unwrap();
    assert_eq!(s.get(&b.id), Some(upd.clone()));
    assert_eq!(
        texts(&s.list(&Query::Search("chang".into()), 10, 0)),
        ["changed"]
    );
    upd.id = ItemId("missing".into());
    assert!(matches!(
        s.replace_item(&upd),
        Err(ShelfError::ItemNotFound(_))
    ));

    assert!(s.delete_external("drop:1").unwrap());
    assert!(!s.delete_external("drop:1").unwrap());
    assert!(s.find_external("drop:1").is_none());
    let ev = drain(&rx);
    assert!(ev.contains(&ShelfEvent::Removed(a.id.clone())));
    assert_eq!(s.meta("k"), None);
    s.set_meta("k", "v").unwrap();
    assert_eq!(s.meta("k").as_deref(), Some("v"));
}

#[test]
fn set_thumb_preserves_concurrent_edits_and_never_resurrects() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("assets", "Assets", 0)).unwrap();
    let item = s
        .insert(
            NewItem::from_file(
                Lane::QuickSend,
                Path::new("/tmp/photo.png"),
                128,
                "image/png",
                None,
                Origin::device("Pixel 8"),
                NOW,
            )
            .expiring_at(Some(NOW + 3600)),
        )
        .unwrap();
    // Stale snapshot taken before the user edits the item.
    let stale = s.get(&item.id).unwrap();

    // User favorites, moves to a category, promotes (Save), and link meta is attached.
    s.set_favorite(&item.id, true).unwrap();
    s.set_category(&item.id, Some("assets".into())).unwrap();
    s.set_expires_at(&item.id, None).unwrap();
    let meta = LinkMeta {
        title: Some("Saved photo".into()),
        image: None,
        fetched_at: NOW + 1,
        ..Default::default()
    };
    s.set_link_meta(&item.id, Some(meta.clone())).unwrap();

    // Background thumbnail worker writes only the thumb column.
    let rx = s.subscribe();
    let thumb = s.thumbs_dir().join("photo.png");
    s.set_thumb(&stale.id, Some(&thumb)).unwrap();
    assert_eq!(drain(&rx), vec![ShelfEvent::Changed(item.id.clone())]);

    let after = s.get(&item.id).unwrap();
    assert_eq!(after.thumb, Some(thumb.clone()));
    assert!(after.favorite);
    assert_eq!(after.category, Some("assets".into()));
    assert_eq!(after.expires_at, None);
    assert_eq!(after.link_meta, Some(meta));

    // Clearing the thumb keeps all other columns intact.
    s.set_thumb(&stale.id, None).unwrap();
    let cleared = s.get(&item.id).unwrap();
    assert_eq!(cleared.thumb, None);
    assert!(cleared.favorite);
    assert_eq!(cleared.category, Some("assets".into()));
    assert_eq!(cleared.expires_at, None);

    // Item deleted meanwhile: set_thumb returns ItemNotFound and never resurrects it.
    s.delete(&item.id).unwrap();
    assert!(matches!(
        s.set_thumb(&stale.id, Some(&thumb)),
        Err(ShelfError::ItemNotFound(_))
    ));
    assert!(s.get(&item.id).is_none());
    assert!(s.is_empty());
}

#[test]
fn set_link_meta_preserves_concurrent_edits_and_never_resurrects() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("links", "Links", 0)).unwrap();
    let item = s
        .insert(quick("https://example.com/article", NOW, Some(NOW + 3600)))
        .unwrap();

    // Concurrent user and thumbnail edits before link preview finishes.
    s.set_favorite(&item.id, true).unwrap();
    s.set_category(&item.id, Some("links".into())).unwrap();
    s.set_expires_at(&item.id, None).unwrap();
    let thumb = s.thumbs_dir().join("link.png");
    s.set_thumb(&item.id, Some(&thumb)).unwrap();

    let rx = s.subscribe();
    let meta = LinkMeta {
        title: Some("Interesting Article".into()),
        image: Some(s.thumbs_dir().join("og.png")),
        fetched_at: NOW + 5,
        ..Default::default()
    };
    s.set_link_meta(&item.id, Some(meta.clone())).unwrap();
    assert_eq!(drain(&rx), vec![ShelfEvent::Changed(item.id.clone())]);

    let after = s.get(&item.id).unwrap();
    assert!(after.favorite);
    assert_eq!(after.category, Some("links".into()));
    assert_eq!(after.expires_at, None);
    assert_eq!(after.thumb, Some(thumb));
    assert_eq!(after.link_meta, Some(meta.clone()));
    assert_eq!(
        texts(&s.list(&Query::Search("interesting".into()), 10, 0)),
        ["https://example.com/article"]
    );

    // Deleted meanwhile: returns ItemNotFound without resurrecting.
    s.delete(&item.id).unwrap();
    assert!(matches!(
        s.set_link_meta(&item.id, Some(meta)),
        Err(ShelfError::ItemNotFound(_))
    ));
    assert!(s.is_empty());
}

#[test]
fn expiry_and_external_upsert_preserve_other_columns() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("assets", "Assets", 0)).unwrap();

    let (ext_item, created) = s
        .insert_external(
            "drop:1",
            NewItem::from_file(
                Lane::QuickSend,
                Path::new("/tmp/Temp/pic.jpg"),
                42,
                "image/jpeg",
                Some("aa".into()),
                Origin::device("Phone"),
                NOW,
            )
            .expiring_at(Some(NOW + 3600)),
        )
        .unwrap();
    assert!(created);

    // User edits + thumbnail + link meta on the bridged item.
    s.set_favorite(&ext_item.id, true).unwrap();
    s.set_category(&ext_item.id, Some("assets".into())).unwrap();
    let thumb = s.thumbs_dir().join("pic.png");
    s.set_thumb(&ext_item.id, Some(&thumb)).unwrap();
    let meta = LinkMeta {
        title: Some("Meta".into()),
        image: None,
        fetched_at: NOW + 2,
        ..Default::default()
    };
    s.set_link_meta(&ext_item.id, Some(meta.clone())).unwrap();

    // TTL change updates only expires_at and keeps every other column intact.
    assert_eq!(s.update_quick_send_expiry(|t| t + 600).unwrap(), 1);
    let after_ttl = s.get(&ext_item.id).unwrap();
    assert_eq!(after_ttl.expires_at, Some(NOW + 600));
    assert!(after_ttl.favorite);
    assert_eq!(after_ttl.category, Some("assets".into()));
    assert_eq!(after_ttl.thumb, Some(thumb.clone()));
    assert_eq!(after_ttl.link_meta, Some(meta.clone()));

    // Promoting via upsert_external updates payload/expires_at without losing user/thumb/link fields.
    let promoted = s
        .upsert_external(
            "drop:1",
            NewItem::from_file(
                Lane::QuickSend,
                Path::new("/tmp/pic.jpg"),
                42,
                "image/jpeg",
                Some("aa".into()),
                Origin::device("Phone"),
                NOW,
            )
            .expiring_at(None),
        )
        .unwrap();
    assert_eq!(promoted.id, ext_item.id);
    assert_eq!(promoted.expires_at, None);
    assert!(promoted.favorite);
    assert_eq!(promoted.category, Some("assets".into()));
    assert_eq!(promoted.thumb, Some(thumb));
    assert_eq!(promoted.link_meta, Some(meta));
    // Saved item is not re-expired by a later TTL change.
    assert_eq!(s.update_quick_send_expiry(|t| t + 900).unwrap(), 0);
    assert_eq!(s.get(&ext_item.id).unwrap().expires_at, None);
}

#[test]
fn rejects_non_utf8_paths() {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let s = mem(d.path());
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff.png"));
        assert!(matches!(
            s.insert(file_item(p, None, 1)),
            Err(ShelfError::InvalidInput(_))
        ));
        let ok = s.insert(clip("utf8", 2)).unwrap();
        assert!(matches!(
            s.set_thumb(&ok.id, Some(p)),
            Err(ShelfError::InvalidInput(_))
        ));
    }
}

#[test]
fn locked_db_reports_read_only_or_locked_without_moving_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    let shelf = dir.path().join(SHELF_DIR_NAME);
    {
        let store = SqliteStore::open(&db, &shelf).unwrap();
        store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "existing",
                Origin::pc(None),
                1,
            ))
            .unwrap();
    }

    let locker = Connection::open(&db).unwrap();
    locker
        .execute_batch(
            "PRAGMA locking_mode = EXCLUSIVE;
             BEGIN EXCLUSIVE;
             INSERT INTO meta(key, value) VALUES ('lock_test', '1');",
        )
        .unwrap();

    let err = SqliteStore::open_with_busy_timeout(&db, &shelf, std::time::Duration::from_millis(50))
        .err()
        .expect("opening exclusively locked DB must fail");
    assert_eq!(err.storage_kind(), Some(crate::StorageHealthKind::ReadOnlyOrLocked));
    assert!(db.exists(), "locked DB must not be moved aside");
    let corrupt_files: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert!(corrupt_files.is_empty(), "locked DB must not create corrupt backups");

    drop(locker);
    let reopened = SqliteStore::open(&db, &shelf).unwrap();
    assert!(reopened.health().is_ok());
    assert_eq!(reopened.len(), 1);
}

#[test]
fn corrupt_db_at_open_is_moved_aside_with_wal_and_preserves_owned_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    let owned_file;
    {
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        owned_file = store
            .write_owned_file("kept.txt", b"precious-payload", false)
            .unwrap();
        store
            .insert(NewItem::from_file(
                Lane::Clipboard,
                owned_file.clone(),
                16,
                "text/plain",
                None,
                Origin::pc(None),
                10,
            ))
            .unwrap();
    }

    // Overwrite shelf.db with garbage and place WAL/SHM sidecars alongside it.
    fs::write(&db, b"definitely-not-a-sqlite-database").unwrap();
    let wal = append_os_suffix(&db, "-wal");
    let shm = append_os_suffix(&db, "-shm");
    fs::write(&wal, b"stale-wal-bytes").unwrap();
    fs::write(&shm, b"stale-shm-bytes").unwrap();

    let recovered = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let health = recovered.health();
    assert!(health.is_ok(), "fresh recovered DB should be usable");
    let backup_name = health
        .recovered_backup
        .as_deref()
        .expect("recovery must record moved-aside filename");
    assert!(
        backup_name.starts_with("shelf.corrupt-") && backup_name.ends_with(".db"),
        "unexpected backup name: {backup_name}"
    );
    let backup_db = dir.path().join(backup_name);
    assert_eq!(
        fs::read(&backup_db).unwrap(),
        b"definitely-not-a-sqlite-database"
    );
    assert_eq!(
        fs::read(append_os_suffix(&backup_db, "-wal")).unwrap(),
        b"stale-wal-bytes"
    );
    assert_eq!(
        fs::read(append_os_suffix(&backup_db, "-shm")).unwrap(),
        b"stale-shm-bytes"
    );

    // Fresh DB accepts new items normally.
    let fresh = recovered
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "works after recovery",
            Origin::pc(None),
            20,
        ))
        .unwrap();
    assert_eq!(recovered.try_get_item(&fresh.id).unwrap(), Some(fresh));

    // Owned payload files from before corruption must stay untouched even after idle GC.
    recovered.collect_orphan_blobs(std::time::Duration::ZERO).unwrap();
    recovered.maintain_idle(u64::MAX).unwrap();
    assert_eq!(fs::read(&owned_file).unwrap(), b"precious-payload");
}

#[test]
fn corrupt_db_with_prior_error_marker_caught_by_quick_check() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    {
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        for i in 0..40 {
            store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    format!("entry-{i:02}-{}", "x".repeat(512)),
                    Origin::pc(None),
                    100 + i,
                ))
                .unwrap();
        }
        // Checkpoint WAL into the main DB file so interior pages live in shelf.db.
        store
            .lock()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    // Corrupt page 3 (past the SQLite header on page 1 so user_version stays 6).
    let mut bytes = fs::read(&db).unwrap();
    assert!(bytes.len() > 4096 * 3, "expected multi-page DB");
    for byte in &mut bytes[4096 * 2..4096 * 3] {
        *byte = 0xFF;
    }
    fs::write(&db, &bytes).unwrap();
    // Simulate a previous run recording a storage error marker.
    let marker = check_marker_path(&db);
    fs::write(&marker, "corrupt\n").unwrap();

    let recovered = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    assert!(
        recovered.health().recovered_backup.is_some(),
        "quick_check triggered by prior-error marker must detect interior corruption and recover"
    );
    assert!(!marker.exists(), "marker should be cleared after recovery");
    assert!(recovered
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "fresh",
            Origin::pc(None),
            200,
        ))
        .is_ok());
}

#[test]
fn read_error_is_never_treated_as_empty_and_records_typed_health() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    store.set_busy_timeout(std::time::Duration::from_millis(40));
    let item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "do not hide me",
            Origin::pc(None),
            10,
        ))
        .unwrap();
    // Switch to rollback journal mode so another connection can hold an exclusive lock
    // that blocks reads (in WAL mode readers aren't blocked by a writer).
    store
        .lock()
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();

    let locker = Connection::open(&db).unwrap();
    locker
        .execute_batch(
            "BEGIN EXCLUSIVE;
             INSERT INTO meta(key, value) VALUES ('blocked', '1');",
        )
        .unwrap();

    let list_err = store.try_list_items(&Query::All, 10, 0).unwrap_err();
    assert_eq!(
        list_err.storage_kind(),
        Some(crate::StorageHealthKind::ReadOnlyOrLocked)
    );
    assert_eq!(
        store.try_counts_snapshot().unwrap_err().storage_kind(),
        Some(crate::StorageHealthKind::ReadOnlyOrLocked)
    );
    assert_eq!(
        store.try_get_item(&item.id).unwrap_err().storage_kind(),
        Some(crate::StorageHealthKind::ReadOnlyOrLocked)
    );
    assert_eq!(
        store.try_categories_list().unwrap_err().storage_kind(),
        Some(crate::StorageHealthKind::ReadOnlyOrLocked)
    );
    assert_eq!(
        store
            .library_page(&crate::LibraryFilter::default(), 10, 0)
            .unwrap_err()
            .storage_kind(),
        Some(crate::StorageHealthKind::ReadOnlyOrLocked)
    );
    assert_eq!(
        store.health().kind,
        crate::StorageHealthKind::ReadOnlyOrLocked
    );

    // Releasing the lock allows reads to succeed and clears the transient lock state.
    drop(locker);
    let items = store.try_list_items(&Query::All, 10, 0).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, item.id);
    assert!(store.health().is_ok());
}

#[test]
fn gc_and_retention_are_skipped_while_unhealthy() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let owned = store.write_owned_file("item.bin", b"data", false).unwrap();
    let orphan = store.write_owned_file("orphan.bin", b"unreferenced", false).unwrap();
    let item = store
        .insert(
            NewItem::from_file(
                Lane::Clipboard,
                owned.clone(),
                4,
                "application/octet-stream",
                None,
                Origin::pc(None),
                1,
            )
            .expiring_at(Some(2)),
        )
        .unwrap();

    // Mark the store unhealthy (e.g. disk full or corrupt detected on a prior operation).
    store.record_storage_error(crate::StorageHealthKind::DiskFull, "disk full", true);
    assert_eq!(store.health().kind, crate::StorageHealthKind::DiskFull);

    let policy = RetentionPolicy {
        clipboard_max_items: 0,
        clipboard_max_age_secs: 1,
        clipboard_max_bytes: 0,
        preview_max_bytes: 0,
        quick_send_ttl_secs: 1,
    };
    assert_eq!(
        store.try_sweep(100, &policy).unwrap_err().storage_kind(),
        Some(crate::StorageHealthKind::DiskFull)
    );
    assert_eq!(store.sweep(100, &policy), 0);
    assert_eq!(
        store
            .collect_orphan_blobs(std::time::Duration::ZERO)
            .unwrap_err()
            .storage_kind(),
        Some(crate::StorageHealthKind::DiskFull)
    );
    assert_eq!(
        store.maintain_idle(0).unwrap_err().storage_kind(),
        Some(crate::StorageHealthKind::DiskFull)
    );

    // Neither the expired item nor its owned file nor the orphan blob were deleted while unhealthy.
    assert_eq!(store.try_get_item(&item.id).unwrap(), Some(item));
    assert!(owned.is_file());
    assert!(orphan.is_file());
}

#[test]
fn newer_schema_reports_typed_newer_schema_without_moving_db() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    {
        let conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
    }
    let err = SqliteStore::open_in_state_dir(dir.path())
        .err()
        .expect("newer schema must be refused");
    assert_eq!(err.storage_kind(), Some(crate::StorageHealthKind::NewerSchema));
    assert!(db.exists(), "newer-schema DB must never be moved aside");
}

#[test]
fn wal_maintenance_failure_is_recorded_in_health() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE_NAME);
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    assert!(store.health().wal_warning.is_none());
    store.set_busy_timeout(std::time::Duration::from_millis(30));

    // Seed an unmeasured preview so maintain_idle attempts a write transaction, then block writes.
    let item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "preview item",
            Origin::pc(None),
            1,
        ))
        .unwrap();
    let thumb = store.write_owned_file("t.webp", b"1234", true).unwrap();
    store
        .lock()
        .execute(
            "UPDATE items SET thumb = ?2, thumb_bytes = NULL WHERE id = ?1",
            params![item.id.0, thumb.to_str().unwrap()],
        )
        .unwrap();

    let locker = Connection::open(&db).unwrap();
    locker
        .execute_batch(
            "BEGIN IMMEDIATE;
             INSERT INTO meta(key, value) VALUES ('wal_block', '1');",
        )
        .unwrap();
    assert!(store.maintain_idle(u64::MAX).is_err());
    assert_eq!(
        store.health().kind,
        crate::StorageHealthKind::ReadOnlyOrLocked
    );

    // Releasing the writer lock lets writes and WAL checkpoint recover; a WAL warning is
    // kept for the log, says nothing to people and clears after a clean checkpoint.
    drop(locker);
    store.set_meta("unlock", "1").unwrap();
    assert!(store.health().is_ok());
    store.record_wal_warning(Some("WAL checkpoint failed: simulated".into()));
    assert!(store.health().wal_warning.is_some());
    assert_eq!(store.health().banner_text(), None);
    store.maintain_idle(u64::MAX).unwrap();
    assert!(store.health().wal_warning.is_none());
}

#[test]
fn source_app_key_persists_and_legacy_hidden_rows_remain_visible() {
    use crate::{LibraryFilter, LibraryTab};

    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    s.upsert_category(Category {
        id: "cat-notes".into(),
        name: "Notes".into(),
        position: 0,
        color: None,
    })
    .unwrap();

    let mut zen = clip("copied from zen", 200);
    zen.origin.app = Some(SourceApp {
        name: "Zen".into(),
        key: Some(r"exe:c:\program files\zen browser\zen.exe".into()),
        icon_png: Some(vec![1, 2, 3, 4].into()),
    });
    let zen = s.insert(zen.in_category(Some("cat-notes".into()))).unwrap();

    // Categorized rows with hidden_from_history = 1 stay hidden from All/History while
    // remaining intact inside their category.
    s.set_hidden_from_history(&zen.id, true).unwrap();

    let loaded = s.get(&zen.id).unwrap();
    assert_eq!(
        loaded.origin.app.as_ref().and_then(|a| a.key.as_deref()),
        Some(r"exe:c:\program files\zen browser\zen.exe")
    );
    assert_eq!(s.counts().clipboard, 0);
    assert_eq!(s.counts().category(&"cat-notes".into()), 1);
    assert_eq!(s.list(&Query::Lane(Lane::Clipboard), 10, 0).len(), 0);
    assert_eq!(
        s.library_page(&LibraryFilter { tab: LibraryTab::History, ..Default::default() }, 10, 0)
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        s.library_page(
            &LibraryFilter {
                tab: LibraryTab::Category("cat-notes".into()),
                ..Default::default()
            },
            10,
            0
        )
        .unwrap()
        .total,
        1
    );
}

#[test]
fn category_color_persists_normalizes_clears_and_validates() {
    use std::collections::HashSet;
    use crate::{CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL};

    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("shelf.sqlite3");
    let media = d.path().join("shelf");

    // Verify the built-in 5x2 palette has 10 distinct valid #RRGGBB hex values.
    let mut seen = HashSet::new();
    for preset in CATEGORY_COLORS_MUTED.iter().chain(CATEGORY_COLORS_TONAL.iter()) {
        assert_eq!(
            crate::normalize_category_color(preset.hex).as_deref(),
            Some(preset.hex),
            "preset {} hex must already be canonical #RRGGBB",
            preset.name
        );
        assert!(seen.insert(preset.hex), "duplicate preset hex {}", preset.hex);
    }
    assert_eq!(seen.len(), 10);

    {
        let s = SqliteStore::open(&db, &media).unwrap();
        s.upsert_category(Category {
            id: "cat-colors".into(),
            name: "Colors".into(),
            position: 0,
            color: Some("#1a2b45".into()),
        })
        .unwrap();
        s.upsert_category(Category {
            id: "cat-plain".into(),
            name: "Plain".into(),
            position: 1,
            color: None,
        })
        .unwrap();

        // Short #RGB expands on set_category_color; invalid inputs are rejected.
        assert!(s
            .set_category_color(&"cat-plain".into(), Some("not-a-color"))
            .is_err());
        assert!(s
            .set_category_color(&"cat-plain".into(), Some("#12345"))
            .is_err());
        assert!(s
            .set_category_color(&"cat-plain".into(), Some("#11223344"))
            .is_err());
        assert!(s
            .set_category_color(&"cat-missing".into(), Some("#1E56A0"))
            .is_err());

        // Round-trip every preset through set_category_color.
        for preset in CATEGORY_COLORS_MUTED.iter().chain(CATEGORY_COLORS_TONAL.iter()) {
            s.set_category_color(&"cat-plain".into(), Some(preset.hex))
                .unwrap();
            let got = s
                .categories()
                .into_iter()
                .find(|c| c.id == CategoryId::from("cat-plain"))
                .unwrap();
            assert_eq!(got.color.as_deref(), Some(preset.hex));
        }

        // Update cat-plain to shorthand #abc -> #AABBCC, then clear to None.
        s.set_category_color(&"cat-plain".into(), Some("#abc"))
            .unwrap();
        assert_eq!(
            s.categories()
                .into_iter()
                .find(|c| c.id == CategoryId::from("cat-plain"))
                .unwrap()
                .color
                .as_deref(),
            Some("#AABBCC")
        );
        s.set_category_color(&"cat-plain".into(), None).unwrap();
    }

    // Reopen from disk and verify persisted values.
    let s = SqliteStore::open(&db, &media).unwrap();
    let cats = s.categories();
    assert_eq!(cats.len(), 2);
    assert_eq!(cats[0].id, CategoryId::from("cat-colors"));
    assert_eq!(cats[0].color.as_deref(), Some("#1A2B45"));
    assert_eq!(cats[1].id, CategoryId::from("cat-plain"));
    assert_eq!(cats[1].color, None);
}

#[test]
fn category_color_backward_compatibility_json_and_legacy_sqlite() {
    // 1. Legacy JSON without `color` deserializes cleanly to `color: None`.
    let legacy_json = r#"{"id":"cat-work","name":"Work","position":0}"#;
    let parsed: Category = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.id, CategoryId::from("cat-work"));
    assert_eq!(parsed.name, "Work");
    assert_eq!(parsed.position, 0);
    assert_eq!(parsed.color, None);

    // Serializing `color: None` omits the field so older parsers stay compatible.
    let reserialized = serde_json::to_string(&parsed).unwrap();
    assert!(!reserialized.contains("color"));

    // 2. Legacy SQLite schema v1 (categories table had no `color` or `shared` column)
    // migrates cleanly and loads existing categories with `color: None`.
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("legacy.sqlite3");
    let media = d.path().join("shelf");
    {
        let mut conn = Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 1).unwrap();
        conn.execute(
            "INSERT INTO categories(id, name, position) VALUES ('cat-old', 'Assets', 0)",
            [],
        )
        .unwrap();
    }

    let s = SqliteStore::open(&db, &media).unwrap();
    let cats = s.categories();
    assert_eq!(cats.len(), 1);
    assert_eq!(cats[0].id, CategoryId::from("cat-old"));
    assert_eq!(cats[0].name, "Assets");
    assert_eq!(cats[0].color, None);

    // Setting a colour on a migrated legacy category works and persists.
    s.set_category_color(&"cat-old".into(), Some("#1B3526"))
        .unwrap();
    assert_eq!(s.categories()[0].color.as_deref(), Some("#1B3526"));
}

#[test]
fn category_color_changes_propagate_to_sync_without_breaking() {
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    s.upsert_category(Category {
        id: "cat-sync".into(),
        name: "Email templates".into(),
        position: 0,
        color: None,
    })
    .unwrap();

    // Initial full snapshot contains the category with no colour.
    let p0 = s.sync_changes(None, 50).unwrap();
    assert!(p0.full);
    assert_eq!(p0.categories.len(), 1);
    assert_eq!(p0.categories[0].color, None);

    // Setting a colour emits an incremental sync update with normalized #RRGGBB.
    s.set_category_color(&"cat-sync".into(), Some("#3e1d24"))
        .unwrap();
    let p1 = s.sync_changes(Some(&p0.cursor), 50).unwrap();
    assert!(!p1.full);
    assert_eq!(p1.categories.len(), 1);
    assert_eq!(p1.categories[0].color.as_deref(), Some("#3E1D24"));

    // Clearing the colour emits an incremental sync update with color = None.
    s.set_category_color(&"cat-sync".into(), None).unwrap();
    let p2 = s.sync_changes(Some(&p1.cursor), 50).unwrap();
    assert!(!p2.full);
    assert_eq!(p2.categories.len(), 1);
    assert_eq!(p2.categories[0].color, None);
}

#[test]
fn delete_category_preserves_items_as_uncategorized() {
    use crate::fake::FakeStore;

    // 1. SqliteStore
    let d = tempfile::tempdir().unwrap();
    let s = on_disk(d.path());
    s.upsert_category(Category {
        id: "cat-keep-items".into(),
        name: "Temp".into(),
        position: 0,
        color: Some("#1A2B45".into()),
    })
    .unwrap();
    let i1 = s
        .insert(clip("first clip", 100).in_category(Some("cat-keep-items".into())))
        .unwrap();
    let i2 = s
        .insert(
            NewItem::from_text(Lane::QuickSend, "sent note", Origin::pc(None), 101)
                .in_category(Some("cat-keep-items".into())),
        )
        .unwrap();
    s.set_favorite(&i1.id, true).unwrap();

    s.delete_category(&"cat-keep-items".into()).unwrap();

    assert!(s.categories().is_empty());
    let loaded1 = s.get(&i1.id).expect("clipboard item must survive category delete");
    assert_eq!(loaded1.category, None);
    assert!(loaded1.favorite);
    let loaded2 = s.get(&i2.id).expect("quick-send item must survive category delete");
    assert_eq!(loaded2.category, None);
    assert_eq!(s.counts().clipboard, 1);
    assert_eq!(s.counts().quick_send, 1);
    assert_eq!(s.counts().favorites, 1);

    // 2. FakeStore
    let fake = FakeStore::new();
    fake.upsert_category(Category {
        id: "cat-fake".into(),
        name: "Fake".into(),
        position: 0,
        color: Some("#1E6B42".into()),
    })
    .unwrap();
    let f1 = fake
        .insert(clip("fake item", 200).in_category(Some("cat-fake".into())))
        .unwrap();
    fake.delete_category(&"cat-fake".into()).unwrap();
    assert!(fake.categories().is_empty());
    let loaded_f1 = fake.get(&f1.id).expect("fake item must survive category delete");
    assert_eq!(loaded_f1.category, None);
    assert_eq!(fake.counts().clipboard, 1);
}

#[test]
fn quick_send_promotion_preserves_expiry_and_library_favorite() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("shelf.db"), &dir.path().join("files")).unwrap();
    let item = store.insert(NewItem::from_text(Lane::QuickSend, "note", Origin::device("Phone"), 100)
        .expiring_at(Some(200))).unwrap();
    store.save_quick_send(&item.id, None, 101).unwrap();
    let copy = store.list(&Query::Lane(Lane::Clipboard), 10, 0).pop().unwrap();
    assert!(!copy.favorite);
    store.set_favorite(&copy.id, true).unwrap();
    store.save_quick_send(&item.id, None, 102).unwrap();
    assert!(store.get(&copy.id).unwrap().favorite);
    assert_eq!(store.get(&item.id).unwrap().expires_at, Some(200));
    assert!(store.has_library_copy(&item));
}

#[test]
fn v13_to_v14_migration_item_formats_lazy_load_and_cascade_delete() {
    use crate::{LibraryFilter, LibraryTab, RichFormats};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join(DB_FILE_NAME);
    let shelf_dir = dir.path().join(SHELF_DIR_NAME);

    // 1. Build a v13 database with an existing plain item and migrate it to current schema.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        schema::migrate_to(&mut conn, 13).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 13);
        conn.execute(
            "INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, created_at, favorite, link_present, search_body)
             VALUES (1, 'legacy-1', 'text', 'clipboard', 'text', 'legacy plain', 'pc', 100, 0, 0, 'legacy plain')",
            [],
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db_path, &shelf_dir).unwrap();
    assert_eq!(schema::user_version(&store.lock()).unwrap(), SCHEMA_VERSION);

    let legacy = store.get(&ItemId("legacy-1".into())).unwrap();
    assert!(!legacy.has_rich);
    assert_eq!(
        store.get_rich_formats(&legacy.id).unwrap(),
        RichFormats::default()
    );

    // 2. Store rich HTML + RTF lazily and verify has_rich flag updates.
    let rich_item = store.insert(clip("Bold heading", 200)).unwrap();
    assert!(!rich_item.has_rich);
    let html_blob = b"<b>Bold heading</b>";
    let rtf_blob = b"{\\rtf1\\ansi {\\b Bold heading}}";
    store
        .set_rich_formats(&rich_item.id, Some(html_blob), Some(rtf_blob))
        .unwrap();

    let fetched = store.get(&rich_item.id).unwrap();
    assert!(fetched.has_rich);
    assert_eq!(fetched.payload, Payload::Text("Bold heading".into()));

    let rich = store.get_rich_formats(&rich_item.id).unwrap();
    assert_eq!(rich.html.as_deref(), Some(&html_blob[..]));
    assert_eq!(rich.rtf.as_deref(), Some(&rtf_blob[..]));

    // 3. Verify list() and try_list_cards() carry has_rich flag WITHOUT touching item_formats.
    let listed = store.list(&Query::Lane(Lane::Clipboard), 10, 0);
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().find(|i| i.id == rich_item.id).unwrap().has_rich);
    assert!(!listed.iter().find(|i| i.id == legacy.id).unwrap().has_rich);

    let filter = LibraryFilter {
        tab: LibraryTab::History,
        kind: None,
        search: String::new(),
        ..Default::default()
    };
    let cards = store.try_list_cards(&filter).unwrap();
    assert!(cards.iter().find(|i| i.id == rich_item.id).unwrap().has_rich);
    assert!(
        !COLS.contains("item_formats") && !CARD_COLS.contains("item_formats"),
        "list and card projections must never query item_formats blobs"
    );

    // Confirm SQLite query plan for card list never references item_formats.
    {
        let conn = store.lock();
        let mut st = conn
            .prepare(&format!("EXPLAIN QUERY PLAN SELECT {CARD_COLS} FROM items WHERE lane = 'clipboard'"))
            .unwrap();
        let plan: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            plan.iter().all(|line| !line.contains("item_formats")),
            "card list query plan must never touch item_formats: {plan:?}"
        );
    }

    // 4. Clearing rich formats removes rows and clears has_rich.
    store.set_rich_formats(&rich_item.id, None, None).unwrap();
    assert!(!store.get(&rich_item.id).unwrap().has_rich);
    assert!(store.get_rich_formats(&rich_item.id).unwrap().is_empty());

    // 5. Re-attach rich formats and verify ON DELETE CASCADE cleans item_formats on delete().
    store
        .set_rich_formats(&rich_item.id, Some(html_blob), Some(rtf_blob))
        .unwrap();
    let count_rows = || -> i64 {
        store
            .lock()
            .query_row("SELECT COUNT(*) FROM item_formats", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count_rows(), 2);
    store.delete(&rich_item.id).unwrap();
    assert_eq!(count_rows(), 0, "ON DELETE CASCADE must remove item_formats rows");

    // 6. Verify ON DELETE CASCADE also cleans item_formats on retention sweep().
    let expiring = store.insert(clip("old rich clip", 50)).unwrap();
    store
        .set_rich_formats(&expiring.id, Some(b"<i>old</i>"), None)
        .unwrap();
    assert_eq!(count_rows(), 1);
    let policy = RetentionPolicy {
        clipboard_max_items: 1,
        ..Default::default()
    };
    let removed = store.sweep(300, &policy);
    assert_eq!(removed, 1);
    assert_eq!(count_rows(), 0, "retention sweep must cascade-delete item_formats");

    // 7. Unknown item id returns ItemNotFound.
    assert!(matches!(
        store.set_rich_formats(&ItemId("missing".into()), Some(b"<p>x</p>"), None),
        Err(ShelfError::ItemNotFound(_))
    ));
}

#[test]
fn migration_v13_to_v15_update_item_fts_search_and_sync_rev_bump() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shelf.db");
    let files = dir.path().join("files");

    // 1. Build a v13 database with a shared category and an existing item.
    {
        let mut conn = rusqlite::Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 13).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 13);
        conn.execute(
            "INSERT INTO categories(id, name, position, shared) VALUES ('shared-cat', 'Snippets', 0, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO items(seq, id, kind, lane, ptype, text, origin_device, created_at, category, search_body)
             VALUES (1, 'it-legacy', 'text', 'clipboard', 'text', 'ssh root@10.0.0.1', 'pc', 1000, 'shared-cat', 'ssh root@10.0.0.1')",
            [],
        )
        .unwrap();
    }

    // 2. Reopen via SqliteStore: migrates v13 -> current schema cleanly.
    let store = SqliteStore::open(&db, &files).unwrap();
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), schema::SCHEMA_VERSION);
        assert!(schema::SCHEMA_VERSION >= 15);
    }

    let legacy = store.get(&ItemId("it-legacy".into())).unwrap();
    assert_eq!(legacy.custom_title, None);

    let p0 = store.sync_changes(None, 50).unwrap();

    // 3. Rename custom_title only -> searchable via FTS5 & bumps sync rev.
    let updated = store
        .update_item(
            &ItemId("it-legacy".into()),
            None,
            Some(Some("  Prod SSH Bastion  ".into())),
        )
        .unwrap();
    assert_eq!(updated.custom_title.as_deref(), Some("Prod SSH Bastion"));
    assert_eq!(updated.payload, Payload::Text("ssh root@10.0.0.1".into()));

    let hits = store.list(&Query::Search("bastion".into()), 10, 0);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, ItemId("it-legacy".into()));

    let p1 = store.sync_changes(Some(&p0.cursor), 50).unwrap();
    assert!(!p1.full);
    assert_eq!(p1.items.len(), 1);
    assert_eq!(
        p1.items[0].item.custom_title.as_deref(),
        Some("Prod SSH Bastion")
    );

    // 4. Edit text body + keep title unchanged (custom_title = None) -> bumps sync rev & updates FTS5.
    let updated2 = store
        .update_item(
            &ItemId("it-legacy".into()),
            Some("ssh admin@prod.internal".into()),
            None,
        )
        .unwrap();
    assert_eq!(updated2.custom_title.as_deref(), Some("Prod SSH Bastion"));
    assert_eq!(
        updated2.payload,
        Payload::Text("ssh admin@prod.internal".into())
    );
    assert_eq!(store.list(&Query::Search("10.0.0.1".into()), 10, 0).len(), 0);
    assert_eq!(
        store.list(&Query::Search("prod.internal".into()), 10, 0).len(),
        1
    );
    let p2 = store.sync_changes(Some(&p1.cursor), 50).unwrap();
    assert_eq!(p2.items.len(), 1);
    assert_eq!(
        p2.items[0].item.payload,
        Payload::Text("ssh admin@prod.internal".into())
    );

    // 5. Clear custom_title explicitly with Some(None).
    let cleared = store
        .update_item(&ItemId("it-legacy".into()), None, Some(None))
        .unwrap();
    assert_eq!(cleared.custom_title, None);
    assert_eq!(store.list(&Query::Search("bastion".into()), 10, 0).len(), 0);
    let p3 = store.sync_changes(Some(&p2.cursor), 50).unwrap();
    assert_eq!(p3.items.len(), 1);
    assert_eq!(p3.items[0].item.custom_title, None);

    // 6. Links can edit both body URL and custom_title; file/color items can rename but reject body edits.
    let link = store
        .insert(
            NewItem::from_text(
                Lane::Clipboard,
                "https://slipstream.example.com",
                Origin::pc(None),
                2000,
            )
            .with_custom_title(Some("Docs Home".into())),
        )
        .unwrap();
    assert_eq!(link.custom_title.as_deref(), Some("Docs Home"));
    assert_eq!(store.list(&Query::Search("docs home".into()), 10, 0).len(), 1);
    let edited_link = store
        .update_item(
            &link.id,
            Some("  https://slipstream.example.com/api  ".into()),
            Some(Some("API Reference".into())),
        )
        .unwrap();
    assert_eq!(
        edited_link.payload,
        Payload::Url("https://slipstream.example.com/api".into())
    );
    assert_eq!(edited_link.custom_title.as_deref(), Some("API Reference"));
    assert!(matches!(
        store.update_item(&link.id, Some("   ".into()), None),
        Err(ShelfError::InvalidInput(_))
    ));

    let color = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "#336699",
            Origin::pc(None),
            2001,
        ))
        .unwrap();
    assert!(matches!(
        store.update_item(&color.id, Some("#112233".into()), None),
        Err(ShelfError::InvalidInput(_))
    ));
    let renamed_color = store
        .update_item(&color.id, None, Some(Some("Brand Blue".into())))
        .unwrap();
    assert_eq!(renamed_color.custom_title.as_deref(), Some("Brand Blue"));

    // 7. Rich format kinds query and preservation on rename-only vs clearing on body edit.
    store
        .set_rich_formats(&ItemId("it-legacy".into()), Some(b"<b>hi</b>"), None)
        .unwrap();
    assert_eq!(
        store.rich_format_kinds(&ItemId("it-legacy".into())),
        (true, false)
    );
    let renamed_rich = store
        .update_item(&ItemId("it-legacy".into()), None, Some(Some("Rich Note".into())))
        .unwrap();
    assert!(renamed_rich.has_rich);
    assert_eq!(
        store.rich_format_kinds(&ItemId("it-legacy".into())),
        (true, false)
    );
    let edited_rich = store
        .update_item(&ItemId("it-legacy".into()), Some("plain now".into()), None)
        .unwrap();
    assert!(!edited_rich.has_rich);
    assert_eq!(
        store.rich_format_kinds(&ItemId("it-legacy".into())),
        (false, false)
    );

    // 8. Reject empty text body and missing item ids.
    assert!(matches!(
        store.update_item(&ItemId("it-legacy".into()), Some("   ".into()), None),
        Err(ShelfError::InvalidInput(_))
    ));
    assert!(matches!(
        store.update_item(&ItemId("missing".into()), None, Some(Some("x".into()))),
        Err(ShelfError::ItemNotFound(_))
    ));
}

#[test]
fn migrates_v13_to_v16_and_preserves_existing_items() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join(DB_FILE_NAME);
    {
        let mut conn = Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 13).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 13);
        conn.execute_batch(
            "INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, created_at,
                                favorite, search_body)
             VALUES (1, 'it-000000000001-aaaa', 'text', 'clipboard', 'text', 'pre-migration note',
                     'pc', 1000, 0, 'pre-migration note');",
        )
        .unwrap();
    }
    let store = SqliteStore::open(&db, &d.path().join(SHELF_DIR_NAME))
        .unwrap()
        .with_sealer(Arc::new(crate::TestSealer::default()));
    assert_eq!(schema::user_version(&store.lock()).unwrap(), SCHEMA_VERSION);

    let existing = store.get(&ItemId("it-000000000001-aaaa".into())).unwrap();
    assert_eq!(existing.payload, Payload::Text("pre-migration note".into()));
    assert!(!existing.secret_concealed);
    assert_eq!(existing.secret_kind, None);

    // Concealed secret works right after migration.
    let now = crate::now_secs();
    let mut secret_item = clip("sk-proj-secret1234567890abcdef", now);
    secret_item.secret_kind = Some(crate::SecretKind::ApiKey);
    secret_item.secret_concealed = true;
    secret_item.expires_at = Some(now + 3600);
    let inserted = store.insert(secret_item).unwrap();
    assert!(inserted.secret_concealed);
    assert_eq!(
        store.unseal_secret(&inserted.id).unwrap().as_deref(),
        Some("sk-proj-secret1234567890abcdef")
    );
}

#[test]
fn concealed_secret_is_encrypted_redacted_unsearchable_and_excluded_from_sync() {
    let d = tempfile::tempdir().unwrap();
    let store = on_disk(d.path()).with_sealer(Arc::new(crate::TestSealer::default()));
    store.upsert_category(cat("work", "Work", 0)).unwrap();

    let now = crate::now_secs();
    let plaintext = "ghp_1234567890abcdef1234567890abcdef1234";
    let mut n = clip(plaintext, now).in_category(Some("work".into()));
    n.secret_kind = Some(crate::SecretKind::ApiKey);
    n.secret_concealed = true;
    n.expires_at = Some(now + 3600);
    let item = store.insert(n).unwrap();

    // 1. Returned Item and store.get() never contain plaintext.
    assert!(item.secret_concealed);
    assert_eq!(item.secret_kind, Some(crate::SecretKind::ApiKey));
    assert_eq!(item.payload, Payload::Text(String::new()));
    let fetched = store.get(&item.id).unwrap();
    assert_eq!(fetched.payload, Payload::Text(String::new()));

    // 2. Raw SQLite columns contain ZERO plaintext (items.text, search_body, dedupe_key, the box).
    {
        let conn = store.lock();
        let (text, search_body, dedupe_key): (String, String, Option<String>) = conn
            .query_row(
                "SELECT text, search_body, dedupe_key FROM items WHERE id = ?1",
                rusqlite::params![item.id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(text, "");
        assert_eq!(search_body, "api key");
        assert_eq!(dedupe_key, None);

        let sealed: Vec<u8> = conn
            .query_row(
                "SELECT data FROM item_formats WHERE item_id = ?1 AND format = 'sealed'",
                rusqlite::params![item.id.0],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!sealed.is_empty());
        assert!(
            !sealed.windows(8).any(|w| w == &plaintext.as_bytes()[..8]),
            "sealed blob must not contain plaintext bytes"
        );
    }

    // 3. FTS5 & card search never match concealed secret plaintext, but DO match default
    //    type title ("API key") and renamed custom titles ("Google API key").
    assert!(store.list(&Query::Search("ghp_1234".into()), 10, 0).is_empty());
    assert!(store
        .try_list_cards_window(
            &crate::LibraryFilter {
                search: "ghp_1234".into(),
                ..Default::default()
            },
            10,
            0,
            &[],
        )
        .unwrap()
        .is_empty());
    assert_eq!(store.list(&Query::Search("api key".into()), 10, 0).len(), 1);
    assert_eq!(
        store
            .try_list_cards_window(
                &crate::LibraryFilter {
                    search: "api key".into(),
                    ..Default::default()
                },
                10,
                0,
                &[],
            )
            .unwrap()
            .len(),
        1
    );
    // Renaming works for concealed secrets and updates search index; body edit stays rejected.
    assert!(store
        .update_item(&item.id, Some("replaced".into()), None)
        .is_err());
    let renamed = store
        .update_item(&item.id, None, Some(Some("Google API key".into())))
        .unwrap();
    assert_eq!(renamed.custom_title.as_deref(), Some("Google API key"));
    assert_eq!(store.list(&Query::Search("google".into()), 10, 0).len(), 1);
    assert_eq!(store.list(&Query::Search("api key".into()), 10, 0).len(), 1);
    assert!(store.list(&Query::Search("ghp_1234".into()), 10, 0).is_empty());

    // 4. Sync changes never emit concealed secrets even inside a shared category.
    let sync = store.sync_changes(None, 100).unwrap();
    assert!(
        sync.items.iter().all(|it| it.item.id != item.id),
        "concealed secret must never appear in sync_changes"
    );

    // 5. Explicit unseal recovers the exact plaintext.
    assert_eq!(
        store.unseal_secret(&item.id).unwrap().as_deref(),
        Some(plaintext)
    );

    // 6. Concealed secrets ignore any legacy expires_at on insert and stay unsealable forever.
    let mut legacy = clip(concat!("sk_live_", "legacy1234567890abcdef1234567890"), 1000);
    legacy.secret_kind = Some(crate::SecretKind::ApiKey);
    legacy.secret_concealed = true;
    legacy.expires_at = Some(2000);
    let legacy_item = store.insert(legacy).unwrap();
    assert_eq!(store.get(&legacy_item.id).unwrap().expires_at, None);
    assert!(store.unseal_secret(&legacy_item.id).unwrap().is_some());
}

#[test]
fn concealed_secret_never_sweeps_and_manual_delete_cascades() {
    let d = tempfile::tempdir().unwrap();
    let store = on_disk(d.path()).with_sealer(Arc::new(crate::TestSealer::default()));
    store.upsert_category(cat("vault", "Vault", 0)).unwrap();

    let mut n = clip(concat!("sk_live_", "51abcdef1234567890abcdef1234567890"), 1000)
        .in_category(Some("vault".into()))
        .expiring_at(Some(2000));
    n.favorite = true;
    n.secret_kind = Some(crate::SecretKind::ApiKey);
    n.secret_concealed = true;
    let item = store.insert(n).unwrap();

    // Sweeping far into the future never deletes a concealed secret.
    assert_eq!(store.sweep(10_000_000, &RetentionPolicy::default()), 0);
    assert!(store.get(&item.id).is_some());

    // Explicit manual delete removes the item and its box.
    store.delete(&item.id).unwrap();
    assert!(store.get(&item.id).is_none());
    let secret_rows: i64 = store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM item_formats WHERE item_id = ?1",
            rusqlite::params![item.id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(secret_rows, 0);
}

#[test]
fn concealed_secret_survives_history_eviction_and_password_is_searchable() {
    let d = tempfile::tempdir().unwrap();
    let store = on_disk(d.path()).with_sealer(Arc::new(crate::TestSealer::default()));

    let mut pw = clip("Tr0ub4dor&3!fake-pw-test", 1_000);
    pw.secret_kind = Some(crate::SecretKind::Password);
    pw.secret_concealed = true;
    let pw = store.insert(pw).unwrap();

    // Default type title "Password" is searchable; value is never indexed.
    assert_eq!(store.list(&Query::Search("password".into()), 10, 0).len(), 1);
    assert!(store.list(&Query::Search("tr0ub4dor".into()), 10, 0).is_empty());

    // Concealed secrets are permanently exempt from TTL expiry and 15-day/max-item eviction.
    let stored = store.get(&pw.id).unwrap();
    assert!(stored.is_exempt());
    assert_eq!(stored.effective_expires_at(), None);

    // Insert more normal items than clipboard_max_items and advance time past 15 days.
    let policy = RetentionPolicy {
        clipboard_max_items: 2,
        clipboard_max_age_secs: 86_400,
        ..RetentionPolicy::default()
    };
    for i in 0..4 {
        store.insert(clip(&format!("normal-{i}"), 190_000 + i)).unwrap();
    }
    let swept = store.sweep(200_000, &policy);
    assert_eq!(swept, 2, "only the excess normal history items should be evicted");
    assert!(store.get(&pw.id).is_some(), "secret must survive until manually deleted");

    // Reopening a database with a legacy secret expires_at clears it to NULL automatically.
    store.set_expires_at(&pw.id, Some(200_500)).unwrap();
    drop(store);
    let reopened = on_disk(d.path()).with_sealer(Arc::new(crate::TestSealer::default()));
    assert_eq!(reopened.get(&pw.id).unwrap().expires_at, None);
    let _ = reopened.sweep(300_000, &policy);
    assert!(reopened.get(&pw.id).is_some(), "secret survives reopen + sweep");
}

#[test]
fn multi_category_membership_adds_removes_and_survives_category_delete() {
    use crate::{LibraryFilter, LibraryTab};

    let d = tempfile::tempdir().unwrap();
    let store = on_disk(d.path());
    for (pos, (id, name)) in [("cat-a", "Colors"), ("cat-b", "Assets")].into_iter().enumerate() {
        store
            .upsert_category(Category {
                id: id.into(),
                name: name.into(),
                position: pos as u32,
                color: None,
            })
            .unwrap();
    }
    let item = store.insert(clip("shared snippet", 100)).unwrap();

    // Adding to cat-a and then cat-b keeps the item in BOTH categories (never moves it out).
    store.add_category(&item.id, &"cat-a".into()).unwrap();
    store.add_category(&item.id, &"cat-b".into()).unwrap();
    let loaded = store.get(&item.id).unwrap();
    assert!(loaded.has_category(&"cat-a".into()));
    assert!(loaded.has_category(&"cat-b".into()));
    assert_eq!(loaded.all_categories().len(), 2);

    let counts = store.counts();
    assert_eq!(counts.category(&"cat-a".into()), 1);
    assert_eq!(counts.category(&"cat-b".into()), 1);
    assert_eq!(store.list(&Query::Category("cat-a".into()), 10, 0).len(), 1);
    assert_eq!(store.list(&Query::Category("cat-b".into()), 10, 0).len(), 1);
    assert_eq!(
        store
            .library_page(
                &LibraryFilter {
                    tab: LibraryTab::Category("cat-b".into()),
                    ..Default::default()
                },
                10,
                0
            )
            .unwrap()
            .total,
        1
    );

    // Removing from cat-a keeps it in cat-b and updates primary category cleanly.
    store.remove_category(&item.id, &"cat-a".into()).unwrap();
    let after_rm = store.get(&item.id).unwrap();
    assert!(!after_rm.has_category(&"cat-a".into()));
    assert!(after_rm.has_category(&"cat-b".into()));
    assert_eq!(after_rm.category, Some("cat-b".into()));
    assert_eq!(store.counts().category(&"cat-a".into()), 0);
    assert_eq!(store.counts().category(&"cat-b".into()), 1);

    // Re-add cat-a, then delete cat-a -> item stays categorized in cat-b.
    store.add_category(&item.id, &"cat-a".into()).unwrap();
    store.delete_category(&"cat-a".into()).unwrap();
    let after_del = store.get(&item.id).unwrap();
    assert!(!after_del.has_category(&"cat-a".into()));
    assert!(after_del.has_category(&"cat-b".into()));
    assert_eq!(after_del.category, Some("cat-b".into()));
    assert_eq!(store.counts().category(&"cat-b".into()), 1);

    // Ordering: adding an older item to a category (or starring an older item) puts it FIRST.
    let older = store.insert(clip("from yesterday", 50)).unwrap();
    store.add_category(&older.id, &"cat-b".into()).unwrap();
    let cat_items = store.list(&Query::Category("cat-b".into()), 10, 0);
    assert_eq!(cat_items[0].id, older.id, "newly added older item should appear first in category");
    assert_eq!(cat_items[1].id, item.id);

    store.set_favorite(&item.id, true).unwrap();
    store.set_favorite(&older.id, true).unwrap();
    let fav_items = store.list(&Query::Favorites, 10, 0);
    assert_eq!(fav_items[0].id, older.id, "most recently starred item should appear first in Favorites");
    assert_eq!(fav_items[1].id, item.id);
}

/// SQLite keeps the parsed schema in memory while the database is open. Triggers that repeat the
/// same long steps once made it 657 KB; see `library_sync_schema::steps`.
#[test]
fn the_schema_takes_little_memory() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let conn = store.lock();
    conn.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))
        .unwrap();
    let (mut now, mut high) = (0, 0);
    let result = unsafe {
        rusqlite::ffi::sqlite3_db_status(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBSTATUS_SCHEMA_USED,
            &mut now,
            &mut high,
            0,
        )
    };
    assert_eq!(result, 0);
    assert!((1..400 * 1024).contains(&now), "{now} bytes");
}

#[test]
#[ignore = "the orphan scan must skip blob directories with an active writer"]
fn orphan_scan_preserves_an_active_blob_publication_past_the_grace_period() {
    let dir = tempfile::tempdir().unwrap();
    let store = on_disk(dir.path());
    // Treat the unpublished directory as old without actually blocking a writer for an hour.
    let (path, ()) = store
        .publish_blob(store.shelf_dir(), "active.bin", |file| {
            store.collect_orphan_blobs(Duration::ZERO)?;
            file.write_all(b"still active")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(path).unwrap(), b"still active");
}

#[test]
#[ignore = "owned file deletion must wait until its SQLite change is durable"]
fn losing_an_uncheckpointed_delete_does_not_restore_a_row_without_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let bytes = b"saved before the power loss";
    let path = store.write_owned_file("saved.bin", bytes, false).unwrap();
    let item = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            &path,
            bytes.len() as u64,
            "application/octet-stream",
            None,
            Origin::pc(None),
            1,
        ))
        .unwrap();
    store
        .lock()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let durable_db = dir.path().join("durable.db");
    std::fs::copy(dir.path().join(super::DB_FILE_NAME), &durable_db).unwrap();

    store.delete(&item.id).unwrap();
    let recovered = SqliteStore::open(&durable_db, store.shelf_dir()).unwrap();
    let item = recovered.get(&item.id).unwrap();
    let Payload::File { path, .. } = item.payload else {
        panic!("expected a saved file");
    };
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

/// Windows counts a name in characters, Linux, macOS and Android in bytes (255). A name that is fine
/// where it was made must still be writable here.
#[test]
fn a_file_name_that_is_long_in_bytes_is_still_stored() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
    let name = format!("{}.pdf", "\u{5831}".repeat(120));
    let path = store.write_owned_file(&name, b"x", false).unwrap();
    let kept = path.file_name().unwrap().to_str().unwrap();
    assert!(kept.len() <= 255 && kept.ends_with(".pdf"), "{kept}");
}
