//! DropStore -> shelf bridge (SHELF_PLAN 4.3, WP-F; `shelf` feature).
//!
//! `DropStore` keeps owning Send-to-PC files: it moves them into place and sweeps Quick Send TTLs.
//! [`ShelfBridge`] observes it ([`DropObserver`]) and mirrors every drop into the shelf's
//! [`SqliteStore`], so `shelf.db` is the single index the UI reads:
//!
//! | DropStore | shelf item |
//! |---|---|
//! | `place` (Quick) | lane QuickSend, kind from the file name, `expires_at = received_at + TTL` |
//! | `place` (Save) / `promote` | lane QuickSend, `expires_at = None` (permanent), new path/name |
//! | delete / expiry / missing file / saved-history prune | item removed |
//!
//! Each drop is linked to its item through the store's external id `drop:<drop id>`. Bridged
//! items skip content de-duplication: one DropStore file is always exactly one item. The shelf
//! store never deletes these files (they live in `<receive_dir>`, outside the shelf folder); the
//! file side stays DropStore's job. WP-M: a UI delete of a bridged item should therefore go
//! through `DropStore::delete_from_shelf`, which removes the mirror via the observer.
//!
//! Startup (WP-M wiring): open the store, `import_drops_json(state_dir)` (one time, marker in the
//! DB), `reconcile(&drops)` (repairs anything missed by a crash between the two indexes), then
//! `drops.set_observer(bridge)`.

use std::{
    collections::HashSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use anyhow::{Context, Result};
use cloudwind_shelf_core::{
    kind_for_file, now_secs, quick_send_expires_at, sqlite::SqliteStore, Item, ItemId, Lane,
    NewItem, Origin, Payload, RetentionPolicy,
};

use crate::drops::{read_json, DropItem, DropMode, DropObserver, DropStore};

/// External-id namespace for bridged drops.
pub const DROP_PREFIX: &str = "drop:";
/// `meta` key set once `drops.json` was imported (value: Unix seconds of the import).
pub const IMPORT_MARKER: &str = "agent.drops_json_imported_at";

/// Mirrors [`DropStore`] changes into the shelf store.
pub struct ShelfBridge {
    store: Arc<SqliteStore>,
    quick_ttl_secs: Mutex<u64>,
    observer_failed: AtomicBool,
}

fn external_id(drop_id: &str) -> String {
    format!("{DROP_PREFIX}{drop_id}")
}

/// A best-effort MIME type from the file extension (the kind is derived from it too).
pub(crate) fn mime_for_name(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "3gp" => "video/3gpp",
        "wmv" => "video/x-ms-wmv",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Sender label for incoming files, including legacy drops.
fn origin_for(source: &str) -> Origin {
    match source {
        "direct" | "cloud" | "" => Origin::device("Phone"),
        "localsend" => Origin::device("LAN"),
        other => Origin::device(other),
    }
}

impl ShelfBridge {
    pub fn new(store: Arc<SqliteStore>, quick_ttl_secs: u64) -> Self {
        Self {
            store,
            quick_ttl_secs: Mutex::new(quick_ttl_secs),
            observer_failed: AtomicBool::new(false),
        }
    }

    pub fn store(&self) -> &Arc<SqliteStore> {
        &self.store
    }

    fn expires_at(d: &DropItem, quick_ttl_secs: u64) -> Option<u64> {
        match d.mode {
            DropMode::Save => None,
            DropMode::Quick => {
                let policy = RetentionPolicy {
                    quick_send_ttl_secs: quick_ttl_secs,
                    ..RetentionPolicy::default()
                };
                Some(quick_send_expires_at(d.received_at, &policy))
            }
        }
    }

    /// The shelf item a drop maps to (before it is stored).
    fn new_item_for(d: &DropItem, quick_ttl_secs: u64) -> NewItem {
        let mime = mime_for_name(&d.name);
        let sha = Some(d.sha256.to_ascii_lowercase()).filter(|s| !s.is_empty());
        let mut n = NewItem::from_file(
            Lane::QuickSend,
            d.path.clone(),
            d.size,
            mime,
            sha,
            origin_for(&d.source),
            d.received_at,
        )
        .expiring_at(Self::expires_at(d, quick_ttl_secs));
        // Keep DropStore's final (collision-safe) name even if the path were unusual.
        if let Payload::File { name, .. } = &mut n.payload {
            name.clone_from(&d.name);
        }
        n.kind = kind_for_file(mime, &d.name);
        n
    }

    /// Insert or update the item for a drop. Updates keep the user's favorite / category /
    /// thumbnail / link data and only emit an event when something changed.
    pub fn upsert(&self, d: &DropItem) -> Result<Item> {
        let ttl = self
            .quick_ttl_secs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ext = external_id(&d.id);
        let n = Self::new_item_for(d, *ttl);
        Ok(self.store.upsert_external(&ext, n)?)
    }

    /// Remove the item for a drop. Returns whether one existed.
    pub fn remove(&self, drop_id: &str) -> Result<bool> {
        let _ttl = self
            .quick_ttl_secs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Ok(self.store.delete_external(&external_id(drop_id))?)
    }

    /// The shelf item mirroring a drop.
    #[cfg(test)]
    pub fn item_for_drop(&self, drop_id: &str) -> Option<Item> {
        self.store.find_external(&external_id(drop_id))
    }

    /// The drop behind a shelf item (for Save / delete / open through `DropStore`).
    pub fn drop_id_for(&self, item: &ItemId) -> Option<String> {
        self.store
            .external_id_of(item)?
            .strip_prefix(DROP_PREFIX)
            .map(str::to_owned)
    }

    /// Apply a new TTL to unsaved Quick Send items. DropStore reads the current TTL when it
    /// sweeps files, so the Shelf's absolute expiry must follow the same setting.
    pub fn set_quick_ttl(&self, ttl_secs: u64) -> Result<usize> {
        let mut ttl = self
            .quick_ttl_secs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *ttl = ttl_secs;
        let policy = RetentionPolicy {
            quick_send_ttl_secs: ttl_secs,
            ..RetentionPolicy::default()
        };
        Ok(self
            .store
            .update_quick_send_expiry(|created_at| quick_send_expires_at(created_at, &policy))?)
    }

    /// One-time import of `<state_dir>/drops.json` (first run with the shelf). Idempotent: a
    /// marker in the database makes later calls no-ops, and drops already linked are skipped.
    /// Entries whose file no longer exists are skipped (DropStore drops them on its next sweep).
    /// Returns how many items were added.
    pub fn import_drops_json(&self, state_dir: &Path) -> Result<usize> {
        if !self.store.health().is_ok() {
            anyhow::bail!("shelf storage is unhealthy; skipping drops.json import");
        }
        if self.store.try_meta(IMPORT_MARKER)?.is_some() {
            return Ok(0);
        }
        let path = state_dir.join("drops.json");
        let drops: Vec<DropItem> = read_json(&path)?.unwrap_or_default();
        let mut added = 0;
        for d in drops.iter().filter(|d| d.path.exists()) {
            if self.store.try_find_external(&external_id(&d.id))?.is_none() {
                self.upsert(d)
                    .with_context(|| format!("importing drop {}", d.id))?;
                added += 1;
            }
        }
        self.store
            .set_meta(IMPORT_MARKER, &now_secs().to_string())?;
        Ok(added)
    }

    /// Make the shelf match `drops` exactly: add/update every tracked drop, remove bridged items
    /// whose drop is gone. Safe to run on every startup.
    pub fn reconcile(&self, drops: &DropStore) -> Result<()> {
        if !self.store.health().is_ok() {
            self.observer_failed.store(true, Ordering::Release);
            anyhow::bail!("shelf storage is unhealthy; skipping drop reconciliation");
        }
        drops
            .with_verified_items(|current| {
                let ids: HashSet<&str> = current.iter().map(|d| d.id.as_str()).collect();
                for ext in self.store.external_ids(DROP_PREFIX)? {
                    let drop_id = &ext[DROP_PREFIX.len()..];
                    if !ids.contains(drop_id) {
                        self.remove(drop_id)?;
                    }
                }
                for d in current {
                    self.upsert(d)?;
                }
                self.observer_failed.store(false, Ordering::Release);
                Ok(())
            })
            .inspect_err(|_| self.observer_failed.store(true, Ordering::Release))
    }

    pub fn retry_observer(&self, drops: &DropStore) -> Result<()> {
        if self.observer_failed.load(Ordering::Acquire) {
            self.reconcile(drops)?;
        }
        Ok(())
    }

    /// Older agents only set the Shelf flag when favoriting a received file.
    pub fn recover_protected_drops(&self, drops: &DropStore, receive_dir: &Path) -> Result<()> {
        if !self.store.health().is_ok() {
            anyhow::bail!("shelf storage is unhealthy; skipping protected drop recovery");
        }
        for drop in drops
            .items()
            .into_iter()
            .filter(|drop| drop.mode == DropMode::Quick)
        {
            let Some(item) = self.store.try_find_external(&external_id(&drop.id))? else {
                continue;
            };
            if !drop.path.try_exists()? {
                continue;
            }
            let saved = if item.category.is_some() {
                drops.promote(&drop.id, receive_dir)?
            } else if item.favorite {
                drops.promote_for_favorite(&drop.id, receive_dir)?
            } else {
                continue;
            };
            self.upsert(&saved)?;
        }
        Ok(())
    }
}

impl DropObserver for ShelfBridge {
    fn placed(&self, item: &DropItem) {
        if let Err(e) = self.upsert(item) {
            self.observer_failed.store(true, Ordering::Release);
            eprintln!("warning: shelf could not index {}: {e:#}", item.name);
        }
    }

    fn exported(&self, drop_id: &str) {
        if let Some(item) = self.store.find_external(&external_id(drop_id)) {
            let _ = self.store.mark_exported(&item.id);
        }
    }

    fn promoted(&self, item: &DropItem) {
        if let Err(e) = self.upsert(item) {
            self.observer_failed.store(true, Ordering::Release);
            eprintln!("warning: shelf could not update {}: {e:#}", item.name);
        }
    }

    fn removed(&self, id: &str) {
        if let Err(e) = self.remove(id) {
            self.observer_failed.store(true, Ordering::Release);
            eprintln!("warning: shelf could not remove drop {id}: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use cloudwind_shelf_core::{ItemStore, Kind, Query, ShelfEvent};

    use super::*;

    const TTL: u64 = 3600;

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        state: PathBuf,
        recv: PathBuf,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        Env {
            state: root.join("state"),
            recv: root.join("Downloads").join("Cloudwind"),
            root,
            _dir: dir,
        }
    }

    impl Env {
        fn tmp(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.root.join(format!("incoming-{name}"));
            fs::write(&p, bytes).unwrap();
            p
        }

        fn bridge(&self) -> Arc<ShelfBridge> {
            let store = Arc::new(SqliteStore::open_in_state_dir(&self.state).unwrap());
            Arc::new(ShelfBridge::new(store, TTL))
        }
    }

    #[test]
    fn place_promote_delete_flow() {
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        drops.set_observer(bridge.clone());
        let rx = bridge.store().subscribe();

        let q = drops
            .place_at(&e.recv, &e.tmp("a", b"img"), "IMG_1.JPG", DropMode::Quick, "direct", None, "ABCD", 1000)
            .unwrap();
        let item = bridge.item_for_drop(&q.id).expect("placed -> item");
        assert_eq!(item.lane, Lane::QuickSend);
        assert_eq!(item.kind, Kind::Image);
        assert_eq!(item.created_at, 1000);
        assert_eq!(item.expires_at, Some(1000 + TTL));
        assert_eq!(item.origin.device, "Phone");
        assert_eq!(
            item.payload,
            Payload::File {
                path: q.path.clone(),
                name: "IMG_1.JPG".into(),
                size: 3,
                mime: "image/jpeg".into(),
                sha256: Some("abcd".into()),
            }
        );
        assert_eq!(bridge.drop_id_for(&item.id).as_deref(), Some(q.id.as_str()));
        assert_eq!(rx.try_iter().next(), Some(ShelfEvent::Added(item.id.clone())));

        // An older agent could persist the favorite without protecting the file.
        bridge.store().set_favorite(&item.id, true).unwrap();
        bridge.recover_protected_drops(&drops, &e.recv).unwrap();
        let p = drops.items().remove(0);
        let after = bridge.item_for_drop(&q.id).unwrap();
        assert_eq!(after.id, item.id);
        assert_eq!(after.expires_at, None);
        assert!(after.favorite);
        assert_eq!(after.payload.file_name(), Some(p.name.as_str()));
        assert!(matches!(&after.payload, Payload::File { path, .. } if *path == p.path));

        // Save mode from the start is permanent too; a video and a generic file get their kinds.
        let s = drops
            .place_at(&e.recv, &e.tmp("b", b"vid"), "clip.mp4", DropMode::Save, "cloud", None, "", 1200)
            .unwrap();
        let si = bridge.item_for_drop(&s.id).unwrap();
        assert_eq!((si.kind, si.expires_at), (Kind::Video, None));
        assert_eq!(si.payload, Payload::File {
            path: s.path.clone(),
            name: "clip.mp4".into(),
            size: 3,
            mime: "video/mp4".into(),
            sha256: None,
        });
        let f = drops
            .place_at(&e.recv, &e.tmp("c", b"doc"), "notes.txt", DropMode::Quick, "localsend", None, "ff", 1300)
            .unwrap();
        let fi = bridge.item_for_drop(&f.id).unwrap();
        assert_eq!((fi.kind, fi.origin.device.as_str()), (Kind::File, "LAN"));

        // Delete removes the item; the shelf store never touched the receive dir file itself.
        assert!(drops.delete_quick(&f.id).unwrap());
        assert!(bridge.item_for_drop(&f.id).is_none());
        assert_eq!(bridge.store().len(), 2);

        // DropStore expiry removes the item.
        let g = drops
            .place_at(&e.recv, &e.tmp("d", b"gone"), "g.png", DropMode::Quick, "direct", None, "aa", 2000)
            .unwrap();
        assert!(bridge.item_for_drop(&g.id).is_some());
        assert_eq!(drops.sweep_expired(TTL, 2000 + TTL), 1);
        assert!(bridge.item_for_drop(&g.id).is_none());

        // Deleting a bridged item from the shelf never deletes the receive-dir file.
        bridge.store().delete(&si.id).unwrap();
        assert!(s.path.exists());
        assert_eq!(
            bridge.store().list(&Query::All, 10, 0).len(),
            1,
            "only the promoted item remains"
        );
    }

    #[test]
    fn same_content_twice_is_two_items() {
        // DropStore keeps two files, so the shelf keeps two cards (no content dedupe for drops).
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        drops.set_observer(bridge.clone());
        let a = drops
            .place_at(&e.recv, &e.tmp("a", b"x"), "x.png", DropMode::Quick, "direct", None, "same", 1)
            .unwrap();
        let b = drops
            .place_at(&e.recv, &e.tmp("b", b"x"), "x.png", DropMode::Quick, "direct", None, "same", 1)
            .unwrap();
        assert_ne!(
            bridge.item_for_drop(&a.id).unwrap().id,
            bridge.item_for_drop(&b.id).unwrap().id
        );
        assert_eq!(bridge.store().len(), 2);
    }

    #[test]
    fn ttl_change_updates_unsaved_items() {
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        drops.set_observer(bridge.clone());
        let q = drops
            .place_at(&e.recv, &e.tmp("a", b"x"), "a.png", DropMode::Quick, "direct", None, "1", 100)
            .unwrap();
        let s = drops
            .place_at(&e.recv, &e.tmp("b", b"y"), "b.png", DropMode::Save, "direct", None, "2", 100)
            .unwrap();
        let text = bridge.store().insert(
            NewItem::from_text(Lane::QuickSend, "message", Origin::device("Phone"), 100)
                .expiring_at(Some(100 + TTL))
        ).unwrap();
        assert_eq!(bridge.set_quick_ttl(600).unwrap(), 2);
        assert_eq!(bridge.item_for_drop(&q.id).unwrap().expires_at, Some(700));
        assert_eq!(bridge.item_for_drop(&s.id).unwrap().expires_at, None);
        assert_eq!(bridge.store().get(&text.id).unwrap().expires_at, Some(700));
        assert_eq!(bridge.set_quick_ttl(600).unwrap(), 0);
        // New drops use the new TTL.
        let q2 = drops
            .place_at(&e.recv, &e.tmp("c", b"z"), "c.png", DropMode::Quick, "direct", None, "3", 200)
            .unwrap();
        assert_eq!(bridge.item_for_drop(&q2.id).unwrap().expires_at, Some(800));
    }

    /// Builds `drops.json` through DropStore's own serialization (no observer), like an install
    /// that ran before the shelf existed.
    fn legacy_install(e: &Env) -> Vec<DropItem> {
        let drops = DropStore::load(&e.state).unwrap();
        let q = drops
            .place_at(&e.recv, &e.tmp("q", b"quick"), "receipt.jpg", DropMode::Quick, "cloud", Some(1_700_000_000), "AA11", 5000)
            .unwrap();
        let s = drops
            .place_at(&e.recv, &e.tmp("s", b"saved"), "report.pdf", DropMode::Save, "direct", None, "bb22", 4000)
            .unwrap();
        let p = drops
            .place_at(&e.recv, &e.tmp("p", b"promo"), "song.mp4", DropMode::Quick, "direct", None, "cc33", 3000)
            .unwrap();
        let p = drops.promote_at(&p.id, &e.recv, 3500).unwrap();
        let gone = drops
            .place_at(&e.recv, &e.tmp("g", b"gone"), "gone.png", DropMode::Quick, "direct", None, "dd44", 2000)
            .unwrap();
        fs::remove_file(&gone.path).unwrap();
        vec![q, s, p]
    }

    #[test]
    fn imports_real_drops_json_once() {
        let e = env();
        let expected = legacy_install(&e);
        let json = fs::read_to_string(e.state.join("drops.json")).unwrap();
        // The fixture really is DropStore's format (pretty JSON with saved_at).
        assert!(json.contains("\"saved_at\": 3500"));

        let bridge = e.bridge();
        assert_eq!(bridge.import_drops_json(&e.state).unwrap(), 3, "missing file skipped");
        assert!(bridge.store().meta(IMPORT_MARKER).is_some());
        let [q, s, p] = &expected[..] else { unreachable!() };
        let qi = bridge.item_for_drop(&q.id).unwrap();
        assert_eq!((qi.kind, qi.created_at, qi.expires_at), (Kind::Image, 5000, Some(5000 + TTL)));
        assert_eq!(bridge.item_for_drop(&s.id).unwrap().expires_at, None);
        let pi = bridge.item_for_drop(&p.id).unwrap();
        assert_eq!((pi.kind, pi.expires_at, pi.created_at), (Kind::Video, None, 3000));
        // Newest first, like the desktop app.
        let names: Vec<_> = bridge
            .store()
            .list(&Query::Lane(Lane::QuickSend), 10, 0)
            .into_iter()
            .map(|i| i.payload.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["receipt.jpg", "report.pdf", "song.mp4"]);

        // Second run (even after the store was reopened) is a no-op.
        drop(bridge);
        let bridge = e.bridge();
        assert_eq!(bridge.import_drops_json(&e.state).unwrap(), 0);
        assert_eq!(bridge.store().len(), 3);
    }

    #[test]
    fn import_handles_static_fixture_and_missing_manifest() {
        let e = env();
        fs::create_dir_all(&e.state).unwrap();
        let file = e.recv.join("Temp").join("a.png");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"x").unwrap();
        // Hand-written manifest in the format drops.json had at v0.1.1 (minimal fields).
        let fixture = format!(
            r#"[
  {{ "id": "d1", "name": "a.png", "path": {path}, "size": 1, "sha256": "ab",
     "mode": "quick", "source": "direct", "received_at": 10 }},
  {{ "id": "d2", "name": "missing.png", "path": "/definitely/not/here.png", "size": 1,
     "sha256": "cd", "mode": "save", "source": "cloud", "received_at": 9, "saved_at": 9,
     "cloud_id": "c" }}
]"#,
            path = serde_json::to_string(&file).unwrap()
        );
        fs::write(e.state.join("drops.json"), fixture).unwrap();
        let bridge = e.bridge();
        assert_eq!(bridge.import_drops_json(&e.state).unwrap(), 1);
        assert_eq!(bridge.item_for_drop("d1").unwrap().expires_at, Some(10 + TTL));

        let e2 = env();
        let b2 = e2.bridge();
        assert_eq!(b2.import_drops_json(&e2.state).unwrap(), 0);
        assert!(b2.store().meta(IMPORT_MARKER).is_some());
    }

    #[test]
    fn corrupt_manifest_never_removes_existing_mirrors() {
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        let item = drops
            .place(
                &e.recv,
                &e.tmp("q", b"quick"),
                "q.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
            )
            .unwrap();
        let mirror = bridge.upsert(&item).unwrap();
        let manifest = e.state.join("drops.json");
        fs::write(&manifest, b"broken").unwrap();
        assert!(DropStore::load(&e.state).is_err());
        assert!(bridge.import_drops_json(&e.state).is_err());
        assert!(bridge.store().get(&mirror.id).is_some());
        assert_eq!(fs::read(&item.path).unwrap(), b"quick");
        assert_eq!(fs::read(&manifest).unwrap(), b"broken");
    }

    #[test]
    fn reconcile_repairs_drift() {
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        drops.set_observer(bridge.clone());
        let keep = drops
            .place_at(&e.recv, &e.tmp("a", b"a"), "a.png", DropMode::Quick, "direct", None, "1", 1)
            .unwrap();
        let stale = drops
            .place_at(&e.recv, &e.tmp("b", b"b"), "b.png", DropMode::Quick, "direct", None, "2", 1)
            .unwrap();
        // Changes the observer missed (e.g. a crash between the two writes).
        drops.clear_observer();
        let missed = drops
            .place_at(&e.recv, &e.tmp("c", b"c"), "c.png", DropMode::Quick, "direct", None, "3", 2)
            .unwrap();
        drops.delete_quick(&stale.id).unwrap();
        let promoted = drops.promote_at(&keep.id, &e.recv, 3).unwrap();

        bridge.reconcile(&drops).unwrap();
        assert!(bridge.item_for_drop(&missed.id).is_some());
        assert!(bridge.item_for_drop(&stale.id).is_none());
        let k = bridge.item_for_drop(&keep.id).unwrap();
        assert_eq!(k.expires_at, None);
        assert!(matches!(&k.payload, Payload::File { path, .. } if *path == promoted.path));

        // A second reconcile changes nothing and emits nothing.
        let rx = bridge.store().subscribe();
        bridge.reconcile(&drops).unwrap();
        assert!(rx.try_iter().next().is_none());
        assert_eq!(bridge.store().len(), 2);
    }

    #[test]
    fn unhealthy_store_skips_reconcile_without_removing_mirrors() {
        let e = env();
        let drops = DropStore::load(&e.state).unwrap();
        let bridge = e.bridge();
        let item = drops
            .place(
                &e.recv,
                &e.tmp("keep", b"payload"),
                "keep.txt",
                DropMode::Quick,
                "direct",
                None,
                "",
            )
            .unwrap();
        let mirror = bridge.upsert(&item).unwrap();

        // Corrupt the DB file on disk so a read fails with a storage error, marking the store
        // unhealthy, OR lock via a read-only file. Here we make the DB read-only and trigger a write
        // error, which marks the store ReadOnlyOrLocked.
        let db_path = e.state.join(cloudwind_shelf_core::sqlite::DB_FILE_NAME);
        let mut perms = fs::metadata(&db_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&db_path, perms).unwrap();
        // Force a new store pointing at the read-only DB? Even simpler: drop `bridge` and open
        // directly? No, on Windows read-only prevents writes on a reopened connection.
        drop(bridge);
        // Remove the drop from DropStore while shelf is unhealthy; reconcile must be refused.
        assert!(drops.delete_quick(&item.id).unwrap());

        let reopen = SqliteStore::open_in_state_dir(&e.state);
        match reopen {
            Err(err) => {
                assert_eq!(
                    err.storage_kind(),
                    Some(cloudwind_shelf_core::StorageHealthKind::ReadOnlyOrLocked)
                );
            }
            Ok(ro_store) => {
                let ro_bridge = ShelfBridge::new(Arc::new(ro_store), TTL);
                let write_err = ro_bridge.store().set_meta("probe", "1").unwrap_err();
                assert_eq!(
                    write_err.storage_kind(),
                    Some(cloudwind_shelf_core::StorageHealthKind::ReadOnlyOrLocked)
                );
                assert!(!ro_bridge.store().health().is_ok());
                assert!(ro_bridge.reconcile(&drops).is_err());
            }
        }
        // Restore writable permissions on the DB and any SQLite WAL/SHM sidecars so cleanup
        // and verification succeed on both Windows and Unix (on Unix, SQLite creates `-shm`
        // inheriting `shelf.db`'s read-only mode during the read-only reopen above).
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut path = db_path.as_os_str().to_os_string();
            path.push(suffix);
            let path = PathBuf::from(path);
            if let Ok(meta) = fs::metadata(&path) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                fs::set_permissions(&path, perms).unwrap();
            }
        }

        // Reopen writable: mirror row must still exist because no destructive reconcile ran.
        let verify = e.bridge();
        assert!(verify.store().get(&mirror.id).is_some());
    }

    #[test]
    fn helpers() {
        assert_eq!(mime_for_name("A.JPEG"), "image/jpeg");
        assert_eq!(mime_for_name("noext"), "application/octet-stream");
        assert_eq!(origin_for("cloud").device, "Phone");
        assert_eq!(external_id("x"), "drop:x");
    }
}
