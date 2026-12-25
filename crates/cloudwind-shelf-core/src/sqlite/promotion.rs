use std::fs::File;

use rusqlite::{params, Connection};

use super::{check_category, dedupe_key, insert_row, now_ms_db, query_one, DbResult, SqliteStore};
use crate::{CategoryId, Item, ItemId, Lane, NewItem, Payload, Result, ShelfError, ShelfEvent};

impl SqliteStore {
    pub fn was_exported(&self, id: &ItemId) -> bool {
        self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM quick_send_exports WHERE item_id = ?1)",
            [&id.0],
            |row| row.get(0),
        ).unwrap_or(false)
    }

    pub fn mark_exported(&self, id: &ItemId) -> Result<()> {
        self.lock().execute(
            "INSERT OR IGNORE INTO quick_send_exports (item_id)
             SELECT id FROM items WHERE id = ?1",
            [&id.0],
        ).db()?;
        self.emit([ShelfEvent::Changed(id.clone())]);
        Ok(())
    }

    pub fn has_library_copy(&self, item: &Item) -> bool {
        self.ensure_healthy().is_ok()
            && find_copy(&self.lock(), item).is_ok_and(|copy| copy.is_some())
    }

    /// Save a Quick Send item in the library without changing its expiry or ownership.
    pub fn save_quick_send(
        &self,
        id: &ItemId,
        category: Option<CategoryId>,
        now: u64,
    ) -> Result<()> {
        self.ensure_healthy()?;
        let result = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let original = query_one(&tx, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            if original.lane != Lane::QuickSend || original.expires_at.is_none_or(|at| at <= now) {
                return Err(ShelfError::InvalidInput(
                    "Quick Send item is unavailable".into(),
                ));
            }
            check_category(&tx, &category)?;
            let permanent = find_copy(&tx, &original)?;
            let already_permanent = permanent.is_some();
            let reuse = match permanent {
                Some(copy) => Some(copy),
                None => find_content(&tx, &original, &category, false)?.filter(|item| match &item
                    .payload
                {
                    Payload::File { path, .. } => self.owned_file(path).is_some(),
                    _ => true,
                }),
            };
            if let Some(copy) = reuse {
                let already_in_cat = category.as_ref().is_none_or(|c| copy.has_category(c));
                if already_permanent && already_in_cat {
                    return Ok(None);
                }
                if let Some(ref cat) = category {
                    tx.execute(
                        "INSERT OR IGNORE INTO item_categories (item_id, category_id, added_at)
                         VALUES (?1, ?2, MAX(COALESCE((SELECT MAX(added_at) FROM item_categories WHERE category_id = ?2), 0) + 1, ?3))",
                        params![copy.id.0, cat.0, now_ms_db()],
                    )
                    .db()?;
                }
                let primary = copy.category.clone().or(category);
                tx.execute(
                    "UPDATE items SET category = ?1, saved_from = COALESCE(saved_from, ?3) WHERE id = ?2",
                    params![primary.as_ref().map(CategoryId::as_str), copy.id.0, id.0],
                ).db()?;
                tx.commit().db()?;
                self.emit([ShelfEvent::Changed(copy.id.clone()), ShelfEvent::CountsChanged]);
                return Ok(Some(copy.id));
            }

            let mut item = NewItem {
                kind: original.kind,
                lane: Lane::Clipboard,
                payload: original.payload,
                origin: original.origin,
                created_at: now,
                expires_at: None,
                favorite: false,
                category,
                thumb: None,
                custom_title: original.custom_title,
                secret_kind: None,
                secret_concealed: false,
            };
            if let Payload::File {
                path,
                name,
                size,
                sha256,
                ..
            } = &mut item.payload
            {
                let (copy, hash) =
                    self.write_owned_file_from(name, &mut File::open(&*path)?, *size)?;
                cloudwind_core::origin::copy_mark(path, &copy);
                *path = copy;
                *sha256 = Some(hash);
            }

            let owned = match &item.payload {
                Payload::File { path, .. } => Some(path.clone()),
                _ => None,
            };
            let result = (|| {
                let saved = insert_row(&tx, item, None)?;
                tx.execute(
                    "UPDATE items SET saved_from = ?1 WHERE id = ?2",
                    params![id.0, saved.id.0],
                )
                .db()?;
                tx.commit().db()?;
                self.emit([ShelfEvent::Added(saved.id.clone()), ShelfEvent::CountsChanged]);
                Ok(Some(saved.id))
            })();
            if result.is_err() {
                if let Some(path) = owned.as_deref() {
                    self.discard_blob(path);
                }
            }
            result
        })();
        let saved = self.observe(result, true)?;
        if let Some(copy) = saved {
            self.settle_added(&copy)?;
        }
        Ok(())
    }
}

fn find_copy(conn: &Connection, source: &Item) -> Result<Option<Item>> {
    if let Some(copy) = query_one(conn, "WHERE saved_from = ?1 AND lane != 'locked'", &[&source.id.0])? {
        return Ok(Some(copy));
    }
    find_content(conn, source, &None, true)
}

fn find_content(
    conn: &Connection,
    source: &Item,
    category: &Option<CategoryId>,
    permanent: bool,
) -> Result<Option<Item>> {
    let Some(key) = dedupe_key(&source.payload) else {
        return Ok(None);
    };
    let name = source.payload.file_name();
    query_one(
        conn,
        "WHERE lane = 'clipboard' AND dedupe_key = ?1 AND origin_device = ?2 AND file_name IS ?3
             AND grain_dictation_id IS NULL AND external_id IS NULL AND expires_at IS NULL
             AND ((?4 AND saved_from IS NOT NULL) OR (NOT ?4 AND category IS ?5))
         ORDER BY created_at DESC, seq DESC",
        &[
            &key,
            &source.origin.device,
            &name,
            &permanent,
            &category.as_ref().map(CategoryId::as_str),
        ],
    )
}
