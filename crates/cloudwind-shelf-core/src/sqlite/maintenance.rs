use std::{
    fs,
    path::{Path, PathBuf},
};

use rusqlite::{params, Connection};

use super::{read_eviction, schema, DbResult, SqliteStore, GC_GRACE, RETENTION_BATCH};
use crate::{error::Result, model::ItemId, retention::RetentionPolicy, store::ShelfEvent};

const RECLAIM_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;
const LEGACY_REBUILD_LIMIT_BYTES: u64 = 128 * 1024 * 1024;
const LEGACY_REBUILD_RETRY_SECS: u64 = 7 * 24 * 3600;
const LEGACY_REBUILD_ATTEMPT: &str = "shelf.last_auto_vacuum_upgrade";

fn reclaim_free_pages(conn: &Connection) -> Result<()> {
    let free: u64 = conn
        .pragma_query_value(None, "freelist_count", |row| row.get(0))
        .db()?;
    let page_size: u64 = conn
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .db()?;
    if free.saturating_mul(page_size) < RECLAIM_THRESHOLD_BYTES {
        return Ok(());
    }

    let mode: i64 = conn
        .pragma_query_value(None, "auto_vacuum", |row| row.get(0))
        .db()?;
    if mode == 2 {
        conn.execute_batch("PRAGMA incremental_vacuum(64)").db()?;
    } else if mode == 0 {
        // Enabling incremental reclaim on a pre-existing database requires a one-time
        // rebuild. Only do it on idle, with substantial free pages and bounded DB size.
        let pages: u64 = conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .db()?;
        if pages.saturating_mul(page_size) > LEGACY_REBUILD_LIMIT_BYTES || free < pages.div_ceil(4)
        {
            return Ok(());
        }
        let now = crate::now_secs();
        let last = schema::get_meta(conn, LEGACY_REBUILD_ATTEMPT)
            .db()?
            .and_then(|value| value.parse::<u64>().ok());
        if last.is_some_and(|last| now.saturating_sub(last) < LEGACY_REBUILD_RETRY_SECS) {
            return Ok(());
        }
        schema::set_meta(conn, LEGACY_REBUILD_ATTEMPT, &now.to_string()).db()?;
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .db()?;
        conn.execute_batch("VACUUM").db()?;
    }
    Ok(())
}

impl SqliteStore {
    pub(super) fn preview_size(&self, path: Option<&Path>) -> Option<i64> {
        path.map(|path| {
            self.owned_file(path)
                .and_then(|path| fs::metadata(path).ok())
                .map_or(0, |meta| meta.len().min(i64::MAX as u64) as i64)
        })
    }

    /// Whether this is a file that Slipstream keeps itself, rather than one it only points to.
    fn is_inside(&self, path: &Path) -> bool {
        path.starts_with(&self.shelf_dir) || path.starts_with(&self.shelf_dir_canon)
    }

    /// Keep the files that are here only for History within `budget`. Nothing else goes for its
    /// size: text is small, a file in a collection stays on the disk anyway, and a copied file that
    /// is still in its own folder takes no space here.
    pub(super) fn sweep_payload_budget(&self, budget: u64) -> Result<usize> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction().db()?;
        let gone = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, file_path, thumb, link_image, payload_bytes FROM items
                 WHERE lane = 'clipboard' AND favorite = 0 AND hidden_from_history = 0 AND saved_from IS NULL
                   AND secret_concealed = 0 AND category IS NULL AND ptype = 'file'
                 ORDER BY created_at DESC, id DESC",
                )
                .db()?;
            let mut rows = stmt.query([]).db()?;
            let mut left = budget;
            let mut newest = true;
            let mut gone = Vec::new();
            while let Some(row) = rows.next().db()? {
                let eviction = read_eviction(row).db()?;
                if !eviction.1[0].as_deref().is_some_and(|path| self.is_inside(path)) {
                    continue;
                }
                // What just arrived stays, however large it is, and does not cost the others their place.
                if std::mem::take(&mut newest) {
                    continue;
                }
                match left.checked_sub(row.get::<_, i64>(4).db()?.max(0) as u64) {
                    Some(rest) => left = rest,
                    None => gone.push(eviction),
                }
            }
            // The oldest first, should there be more than one round.
            gone.reverse();
            gone.truncate(RETENTION_BATCH);
            gone
        };
        self.expire_from_all(&conn, tx, gone)
    }

    /// Earliest Unix timestamp at which any unpinned, uncategorized item can expire under
    /// `policy` (either via `expires_at` or `created_at + clipboard_max_age_secs`). Used by the
    /// shelf runtime to sleep cleanly while idle instead of polling SQLite every minute.
    pub fn next_expiry_at(&self, policy: &RetentionPolicy) -> Option<u64> {
        if !self.health().is_ok() {
            return None;
        }
        let policy = policy.normalized();
        let conn = self.lock();
        let min_expires: Option<i64> = conn
            .query_row(
                "SELECT MIN(expires_at) FROM items
                 WHERE favorite = 0 AND category IS NULL AND saved_from IS NULL
                   AND secret_concealed = 0
                   AND expires_at IS NOT NULL AND expires_at >= 0
                   AND (external_id IS NULL OR external_id NOT LIKE 'drop:%')",
                [],
                |row| row.get(0),
            )
            .ok()
            .flatten();
        let min_created: Option<i64> = conn
            .query_row(
                "SELECT MIN(created_at) FROM items
                 WHERE lane = 'clipboard' AND favorite = 0 AND hidden_from_history = 0 AND saved_from IS NULL
                   AND secret_concealed = 0 AND created_at >= 0
                   AND (ptype IN ('file', 'pending_file') OR ?1)
                   AND (NOT ?2 OR grain_dictation_id IS NULL)",
                params![
                    policy.text_ages(),
                    self.hide_grain_in(&crate::LibraryTab::All)
                ],
                |row| row.get(0),
            )
            .ok()
            .flatten();
        let exp_at = min_expires.map(|v| v as u64);
        let age_at = min_created.map(|v| (v as u64).saturating_add(policy.clipboard_max_age_secs));
        match (exp_at, age_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Bound preview accounting, preview eviction and free-page reclaim per idle tick.
    /// Skips all destructive maintenance while storage is unhealthy and records WAL checkpoint
    /// failures instead of ignoring them.
    pub fn maintain_idle(&self, preview_budget: u64) -> Result<()> {
        self.ensure_healthy()?;
        self.observe(self.backfill_preview_sizes(), true)?;
        self.observe(self.sweep_preview_budget(preview_budget), true)?;
        self.collect_orphan_blobs(GC_GRACE)?;
        let checkpoint_res = {
            let conn = self.lock();
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
        };
        match checkpoint_res {
            Ok((busy, log, _checkpointed)) => {
                if busy == 0 && log >= 0 {
                    // Clear any previous transient checkpoint warning once a clean WAL checkpoint runs.
                    if self
                        .health()
                        .wal_warning
                        .as_deref()
                        .is_some_and(|w| w.starts_with("WAL checkpoint failed"))
                    {
                        self.record_wal_warning(None);
                    }
                }
            }
            Err(err) => {
                self.record_wal_warning(Some(format!("WAL checkpoint failed: {err}")));
                return self.observe(Err(err).db(), true);
            }
        }
        let reclaim_res = {
            let conn = self.lock();
            reclaim_free_pages(&conn)
        };
        self.observe(reclaim_res, true)
    }

    fn backfill_preview_sizes(&self) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        {
            let mut select = tx
                .prepare(
                    "SELECT seq, thumb, link_image FROM items
                 WHERE (thumb IS NOT NULL AND thumb_bytes IS NULL)
                    OR (link_image IS NOT NULL AND link_image_bytes IS NULL)
                 ORDER BY seq LIMIT ?1",
                )
                .db()?;
            let mut update = tx
                .prepare("UPDATE items SET thumb_bytes = ?2, link_image_bytes = ?3 WHERE seq = ?1")
                .db()?;
            let mut rows = select.query([RETENTION_BATCH]).db()?;
            while let Some(row) = rows.next().db()? {
                let seq: i64 = row.get(0).db()?;
                let thumb: Option<String> = row.get(1).db()?;
                let link: Option<String> = row.get(2).db()?;
                update
                    .execute(params![
                        seq,
                        self.preview_size(thumb.as_deref().map(Path::new)),
                        self.preview_size(link.as_deref().map(Path::new)),
                    ])
                    .db()?;
            }
        }
        tx.commit().db()?;
        Ok(())
    }

    fn sweep_preview_budget(&self, budget: u64) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let mut total: f64 = tx
            .query_row(
                "SELECT total(coalesce(thumb_bytes, 0) + coalesce(link_image_bytes, 0))
             FROM items WHERE thumb IS NOT NULL OR link_image IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .db()?;
        if total <= budget as f64 {
            return Ok(());
        }
        let gone = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, thumb, link_image,
                        coalesce(thumb_bytes, 0) + coalesce(link_image_bytes, 0)
                 FROM items WHERE (thumb IS NOT NULL OR link_image IS NOT NULL)
                   AND (thumb_bytes > 0 OR link_image_bytes > 0)
                 ORDER BY created_at, id LIMIT ?1",
                )
                .db()?;
            let mut rows = stmt.query([RETENTION_BATCH]).db()?;
            let mut gone = Vec::new();
            while total > budget as f64 {
                let Some(row) = rows.next().db()? else { break };
                let thumb: Option<String> = row.get(1).db()?;
                let link: Option<String> = row.get(2).db()?;
                gone.push((
                    ItemId(row.get(0).db()?),
                    [thumb.map(PathBuf::from), link.map(PathBuf::from)],
                ));
                total -= row.get::<_, i64>(3).db()? as f64;
            }
            gone
        };
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE items SET thumb = NULL, thumb_bytes = NULL, link_image = NULL,
                                  link_image_bytes = NULL WHERE id = ?1",
                )
                .db()?;
            for (id, _) in &gone {
                stmt.execute([&id.0]).db()?;
            }
        }
        tx.commit().db()?;
        for (id, paths) in gone {
            self.remove_owned_paths(&conn, paths.iter().flatten().map(PathBuf::as_path));
            self.emit([ShelfEvent::Changed(id)]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, ItemStore, Lane, LinkMeta, NewItem, Origin, RetentionPolicy};

    #[test]
    fn payload_and_preview_budgets_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        store
            .upsert_category(Category {
                id: "kept".into(),
                name: "Kept".into(),
                position: 0,
                color: None,
            })
            .unwrap();
        let origin = Origin::pc(None);
        let old_path = store
            .write_owned_file("original.pdf", b"123456", false)
            .unwrap();
        let old = store
            .insert(NewItem::from_file(
                Lane::Clipboard,
                old_path.clone(),
                6,
                "application/pdf",
                None,
                origin.clone(),
                1,
            ))
            .unwrap();
        let recent = store
            .insert(NewItem::from_text(Lane::Clipboard, "??", origin.clone(), 2))
            .unwrap();
        let newest_path = store.write_owned_file("new.pdf", b"1234567", false).unwrap();
        store
            .insert(NewItem::from_file(
                Lane::Clipboard,
                newest_path,
                7,
                "application/pdf",
                None,
                origin.clone(),
                2,
            ))
            .unwrap();
        let favorite = store
            .insert(
                NewItem::from_text(
                    Lane::Clipboard,
                    "long protected favorite",
                    origin.clone(),
                    3,
                )
                .favorited(true),
            )
            .unwrap();
        let kept = store
            .insert(
                NewItem::from_text(Lane::Clipboard, "long categorized item", origin, 4)
                    .in_category(Some("kept".into())),
            )
            .unwrap();

        let thumb = store.write_owned_file("fav.webp", b"123456", true).unwrap();
        let image = store
            .write_owned_file("link.webp", b"abcdef", true)
            .unwrap();
        // A legacy thumbnail has a path and no measured size.
        store
            .lock()
            .execute(
                "UPDATE items SET thumb = ?2 WHERE id = ?1",
                params![favorite.id.0, thumb.to_str().unwrap()],
            )
            .unwrap();
        store
            .set_link_meta(
                &kept.id,
                Some(LinkMeta {
                    title: Some("Title".into()),
                    image: Some(image.clone()),
                    fetched_at: 4,
                    ..Default::default()
                }),
            )
            .unwrap();
        let policy = RetentionPolicy {
            clipboard_max_bytes: 4,
            preview_max_bytes: 6,
            ..Default::default()
        };

        assert_eq!(store.sweep(5, &policy), 1);
        assert!(store.get(&old.id).is_none() && !old_path.exists());
        assert!(store.get(&recent.id).is_some());
        assert!(!store.get(&kept.id).unwrap().hidden_from_history);
        store.maintain_idle(policy.preview_max_bytes).unwrap();
        assert!(store.get(&favorite.id).unwrap().thumb.is_none() && !thumb.exists());
        assert_eq!(
            store.get(&kept.id).unwrap().link_meta.unwrap().image,
            Some(image.clone())
        );
        store.maintain_idle(0).unwrap();
        let link = store.get(&kept.id).unwrap().link_meta.unwrap();
        assert_eq!(link.title.as_deref(), Some("Title"));
        assert!(link.image.is_none() && !image.exists());
        assert_eq!(
            store
                .lock()
                .pragma_query_value(None, "auto_vacuum", |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn idle_reclaim_upgrades_a_legacy_db_once_it_has_substantial_free_pages() {
        use super::super::DB_FILE_NAME;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE_NAME);
        {
            let mut old = Connection::open(&path).unwrap();
            schema::migrate_to(&mut old, 4).unwrap();
        }
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        store.maintain_idle(u64::MAX).unwrap();
        assert_eq!(
            store
                .lock()
                .pragma_query_value(None, "auto_vacuum", |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );

        let item = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "retained",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        store
            .lock()
            .execute_batch(
                "CREATE TABLE scratch (data BLOB);
             INSERT INTO scratch VALUES (zeroblob(17825792));
             DROP TABLE scratch;",
            )
            .unwrap();
        store.maintain_idle(u64::MAX).unwrap();
        drop(store);

        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        assert_eq!(store.get(&item.id), Some(item));
        let db = store.lock();
        assert_eq!(
            db.pragma_query_value(None, "auto_vacuum", |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            db.pragma_query_value(None, "freelist_count", |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn large_files_do_not_push_out_the_rest_of_history() {
        const MB: u64 = 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        store
            .upsert_category(Category {
                id: "work".into(),
                name: "Work".into(),
                position: 0,
                color: None,
            })
            .unwrap();
        let text = store
            .insert(NewItem::from_text(Lane::Clipboard, "a note", Origin::pc(None), 1))
            .unwrap();
        let file = |path: std::path::PathBuf, size: u64, at: u64| {
            NewItem::from_file(
                Lane::Clipboard,
                path,
                size,
                "application/octet-stream",
                None,
                Origin::pc(None),
                at,
            )
        };
        let owned = |name: &str| store.write_owned_file(name, name.as_bytes(), false).unwrap();
        let old_video = store.insert(file(owned("old.mp4"), 400 * MB, 2)).unwrap();
        let picture = store.insert(file(owned("a.png"), MB, 3)).unwrap();
        // Files in a collection stay on the disk whether or not All shows them.
        let mut kept = Vec::new();
        for i in 0..20 {
            let new = file(owned(&format!("k{i}.bin")), 45 * MB, 4 + i);
            kept.push(store.insert(new.in_category(Some("work".into()))).unwrap());
        }
        // Copied in the file manager: still in its own folder, nothing is stored here.
        let copied = store
            .insert(file(dir.path().join("elsewhere.iso"), 4_000 * MB, 30))
            .unwrap();
        let video = store.insert(file(owned("new.mp4"), 300 * MB, 31)).unwrap();
        let policy = RetentionPolicy::default();
        assert_eq!(store.sweep(40, &policy), 0, "everything has its place");
        for item in kept.iter().chain([&text, &old_video, &picture, &copied, &video]) {
            assert!(!store.get(&item.id).unwrap().hidden_from_history);
        }

        let latest = store.insert(file(owned("latest.mp4"), 600 * MB, 32)).unwrap();
        assert_eq!(store.sweep(40, &policy), 1);
        assert!(store.get(&old_video.id).is_none(), "the oldest video makes room");
        for item in kept.iter().chain([&text, &picture, &copied, &video, &latest]) {
            assert!(!store.get(&item.id).unwrap().hidden_from_history);
        }
    }

    #[test]
    fn dictations_kept_out_of_all_do_not_use_up_its_places() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let old = store
            .insert(NewItem::from_text(Lane::Clipboard, "mine", Origin::pc(None), 1))
            .unwrap();
        for i in 0..5u64 {
            let mut said =
                NewItem::from_text(Lane::Clipboard, format!("said {i}"), Origin::pc(None), 2 + i);
            said.origin.grain_dictation_id = Some(format!("dictation-{i}"));
            store.insert_grain_dictation(said).unwrap().unwrap();
        }
        let policy = RetentionPolicy {
            clipboard_max_items: 3,
            ..Default::default()
        };
        assert_eq!(store.sweep(10, &policy), 0);
        assert!(store.get(&old.id).is_some());
        // A short history has nothing to wait for either once only dictations are left.
        let short = RetentionPolicy {
            clipboard_max_age_secs: 86_400,
            ..policy
        };
        assert_eq!(store.next_expiry_at(&short), Some(1 + 86_400));
        store.set_favorite(&old.id, true).unwrap();
        assert_eq!(store.next_expiry_at(&short), None);
        store.set_favorite(&old.id, false).unwrap();

        store.set_keep_grain_out_of_all(false);
        assert_eq!(store.sweep(10, &policy), 3, "now All shows them, and they count");
        assert!(store.get(&old.id).is_none());
    }

    #[test]
    fn legacy_retention_settings_get_both_byte_defaults() {
        let policy: RetentionPolicy =
            serde_json::from_str(r#"{"clipboard_max_items":42}"#).unwrap();
        assert_eq!(policy.clipboard_max_items, 42);
        assert_eq!(policy.clipboard_max_bytes, 512 * 1024 * 1024);
        assert_eq!(policy.preview_max_bytes, 512 * 1024 * 1024);
    }

    #[test]
    fn next_expiry_at_tracks_earliest_ttl_or_age_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let policy = RetentionPolicy {
            clipboard_max_age_secs: 86_400,
            ..Default::default()
        };
        assert_eq!(store.next_expiry_at(&policy), None);

        // Favorited items never expire.
        store
            .insert(
                NewItem::from_text(Lane::Clipboard, "fav", Origin::pc(None), 1_000).favorited(true),
            )
            .unwrap();
        assert_eq!(store.next_expiry_at(&policy), None);

        // Normal clipboard item ages out at created_at + clipboard_max_age_secs.
        store
            .insert(NewItem::from_text(Lane::Clipboard, "note", Origin::pc(None), 2_000))
            .unwrap();
        assert_eq!(store.next_expiry_at(&policy), Some(2_000 + 86_400));

        // Earlier explicit expires_at takes precedence.
        let mut quick = NewItem::from_text(Lane::QuickSend, "quick", Origin::pc(None), 3_000);
        quick.expires_at = Some(5_000);
        store.insert(quick).unwrap();
        assert_eq!(store.next_expiry_at(&policy), Some(5_000));
    }
}
