//! "Protect" / "Unprotect" / secret edits: no plaintext survives in the database, its search
//! index or Slipstream's own storage. Fake values only (`sk-test-XXXX…`).

use std::{fs, path::Path, sync::Arc};

use super::*;
use crate::{secrets::SecretKind, ProtectedType};

fn store_in(dir: &Path) -> SqliteStore {
    SqliteStore::open_in_state_dir(dir)
        .unwrap()
        .with_sealer(Arc::new(crate::TestSealer::default()))
}

/// Every on-disk byte of the database (main file plus any WAL / journal left behind).
fn db_bytes(dir: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for name in [DB_FILE_NAME, "shelf.db-wal", "shelf.db-journal"] {
        if let Ok(bytes) = fs::read(dir.join(name)) {
            all.extend(bytes);
        }
    }
    all
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn fts_hits(store: &SqliteStore, needle: &str) -> i64 {
    store
        .lock()
        .query_row(
            "SELECT count(*) FROM items_fts WHERE items_fts MATCH ?1",
            [fts_phrase(needle)],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn protect_text_removes_plaintext_from_db_fts_and_formats_and_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let store = store_in(d.path());
    let marker = "sk-test-XXXXqzvmarker";
    let item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            format!("deploy note {marker} end"),
            Origin::pc(None),
            crate::now_secs(),
        ))
        .unwrap();
    store
        .set_rich_formats(&item.id, Some(format!("<b>{marker}</b>").as_bytes()), None)
        .unwrap();
    assert!(store.fts_enabled());
    assert_eq!(fts_hits(&store, "qzvmarker"), 1, "indexed before Protect");

    let protected = store.protect_item(&item.id).unwrap();
    assert!(protected.secret_concealed);
    assert_eq!(protected.secret_kind, Some(SecretKind::ProtectedNote));
    assert_eq!(protected.payload, Payload::Text(String::new()));

    {
        let conn = store.lock();
        let (text, body, dedupe, has_rich, formats): (String, String, Option<String>, i64, i64) =
            conn.query_row(
                "SELECT text, search_body, dedupe_key, has_rich,
                        (SELECT count(*) FROM item_formats WHERE item_id = items.id AND format != 'sealed')
                   FROM items WHERE id = ?1",
                [&item.id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(text, "");
        assert_eq!(body, "protected note");
        assert_eq!((dedupe, has_rich, formats), (None, 0, 0));
    }
    assert_eq!(fts_hits(&store, "qzvmarker"), 0, "gone from the FTS index");
    assert!(store.list(&Query::Search("qzvmarker".into()), 10, 0).is_empty());
    assert_eq!(store.list(&Query::Search("protected".into()), 10, 0).len(), 1);
    // The shelf's worker does this right after every change.
    store.settle_stragglers(&mut Default::default(), 0, 0).unwrap();
    let bytes = db_bytes(d.path());
    assert!(!bytes.is_empty());
    assert!(!contains(&bytes, "qzvmarker"), "no plaintext left anywhere in the db files");

    // Edit re-seals: the new value never reaches the db either.
    store
        .update_secret_value(&item.id, "sk-test-XXXXrotatedkey".into())
        .unwrap();
    assert_eq!(
        store.unseal_secret(&item.id).unwrap().as_deref(),
        Some("sk-test-XXXXrotatedkey")
    );
    assert!(!contains(&db_bytes(d.path()), "rotatedkey"));
    assert!(store.update_secret_value(&item.id, "  ".into()).is_err());

    // Unprotect restores a plain, searchable item.
    let plain = store.unprotect_item(&item.id).unwrap();
    assert!(!plain.secret_concealed && plain.secret_kind.is_none());
    assert_eq!(plain.payload, Payload::Text("sk-test-XXXXrotatedkey".into()));
    assert_eq!(fts_hits(&store, "rotatedkey"), 1);
    let none: i64 = store
        .lock()
        .query_row("SELECT count(*) FROM item_secrets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(none, 0);
}

#[test]
fn protect_link_keeps_rich_formats_sealed_and_restores_them() {
    let d = tempfile::tempdir().unwrap();
    let store = store_in(d.path());
    let item = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://example.test/reset?token=sk-test-XXXX",
            Origin::pc(None),
            crate::now_secs(),
        ))
        .unwrap();
    assert_eq!(item.kind, Kind::Link);
    store
        .set_rich_formats(&item.id, Some(b"<a>link</a>"), Some(b"{\\rtf1 link}"))
        .unwrap();
    let protected = store.protect_item(&item.id).unwrap();
    assert_eq!(protected.secret_kind, Some(SecretKind::ProtectedLink));
    let payload = store.unseal_protected_payload(&item.id).unwrap().unwrap();
    assert_eq!(payload.ptype, ProtectedType::Url);
    assert_eq!(payload.rtf.as_deref(), Some(&b"{\\rtf1 link}"[..]));
    drop(payload);
    assert!(store.protect_item(&item.id).is_err(), "already protected");
    let plain = store.unprotect_item(&item.id).unwrap();
    assert_eq!(plain.kind, Kind::Link);
    assert_eq!(
        plain.payload,
        Payload::Url("https://example.test/reset?token=sk-test-XXXX".into())
    );
    assert_eq!(store.rich_format_kinds(&item.id), (true, true));
}

#[test]
fn protect_owned_file_seals_bytes_and_shreds_original_and_thumbnail() {
    let d = tempfile::tempdir().unwrap();
    let store = store_in(d.path());
    let content = b"%PDF-1.7 sk-test-XXXX pdfsecretmarker body".repeat(40_000); // ~1.7 MB: >1 chunk
    let path = store.write_owned_file("report.pdf", &content, false).unwrap();
    let thumb = store.write_owned_file("report.png", b"thumbpixels", true).unwrap();
    let item = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            &path,
            content.len() as u64,
            "application/pdf",
            None,
            Origin::pc(None),
            crate::now_secs(),
        ))
        .unwrap();
    store.set_thumb(&item.id, Some(&thumb)).unwrap();

    let protected = store.protect_item(&item.id).unwrap();
    assert_eq!(protected.secret_kind, Some(SecretKind::ProtectedFile));
    assert!(!path.exists(), "owned original is deleted");
    assert!(!thumb.exists(), "thumbnail is deleted");
    let blob = || -> std::path::PathBuf {
        store
            .lock()
            .query_row("SELECT file_path FROM items WHERE id = ?1", [&item.id.0], |r| r.get::<_, String>(0))
            .unwrap()
            .into()
    };
    let sealed_file = blob();
    let sealed = fs::read(&sealed_file).unwrap();
    assert!(!contains(&sealed, "pdfsecretmarker"), "blob is ciphertext");
    let (file_name, mime): (Option<String>, Option<String>) = store
        .lock()
        .query_row(
            "SELECT file_name, mime FROM items WHERE id = ?1",
            [&item.id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(file_name.as_deref(), Some("Locked file"));
    assert_eq!(mime.as_deref(), Some("application/octet-stream"));
    assert!(!contains(&db_bytes(d.path()), "report.pdf"), "file name sealed too");
    assert!(store.unseal_secret(&item.id).is_err(), "no text value for files");

    // Decrypt to a temp copy for open / copy / drag.
    let tmp = tempfile::tempdir().unwrap();
    let out = store.decrypt_protected_file(&item.id, tmp.path()).unwrap();
    assert!(out.starts_with(tmp.path()));
    assert_eq!(out.file_name().unwrap(), "report.pdf");
    assert_eq!(fs::read(&out).unwrap(), content);

    // Unprotect restores an owned copy and drops the blob.
    let plain = store.unprotect_item(&item.id).unwrap();
    let Payload::File { path: restored, name, size, .. } = &plain.payload else {
        panic!("expected a file");
    };
    assert_eq!((name.as_str(), *size), ("report.pdf", content.len() as u64));
    assert_eq!(fs::read(restored).unwrap(), content);
    assert!(!sealed_file.exists());

    // Deleting a protected file removes its sealed blob.
    store.protect_item(&item.id).unwrap();
    let sealed_file = blob();
    assert!(sealed_file.exists());
    store.delete(&item.id).unwrap();
    assert!(!sealed_file.exists());
}

#[test]
fn protect_never_touches_files_outside_app_storage() {
    let d = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let store = store_in(d.path());
    let own = user.path().join("taxes.json");
    fs::write(&own, br#"{"key":"sk-test-XXXX"}"#).unwrap();
    let item = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            &own,
            22,
            "application/json",
            None,
            Origin::pc(None),
            crate::now_secs(),
        ))
        .unwrap();
    store.protect_item(&item.id).unwrap();
    assert_eq!(fs::read(&own).unwrap(), br#"{"key":"sk-test-XXXX"}"#);
}

#[test]
fn orphan_sealed_blobs_are_collected() {
    let d = tempfile::tempdir().unwrap();
    let store = store_in(d.path());
    fs::create_dir_all(store.sealed_dir()).unwrap();
    let orphan = store.sealed_dir().join("deadbeef.cws");
    fs::write(&orphan, b"x").unwrap();
    store.collect_orphan_sealed().unwrap();
    assert!(!orphan.exists());
}
