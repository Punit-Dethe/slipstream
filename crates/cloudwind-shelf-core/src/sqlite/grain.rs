use std::sync::atomic::Ordering;

use rusqlite::{params, OptionalExtension};

use super::{insert_row, schema, sync, DbResult, SqliteStore};
use crate::{CategoryId, Item, LibraryTab, NewItem, Result, ShelfError, ShelfEvent};

const CATEGORY_KEY: &str = "grain_category";
const DEDUPE_SECONDS: i64 = 600;

impl SqliteStore {
    /// The setting is applied at query time, including to existing clips.
    pub fn set_keep_grain_out_of_all(&self, keep_out: bool) {
        if self.keep_grain_out_of_all.swap(keep_out, Ordering::Relaxed) != keep_out {
            // Bump the Grain category's sync revision so paired phones receive the updated
            // `exclude_from_all` flag on the next delta sync.
            let conn = self.lock();
            if let Ok(Some(grain_id)) = schema::get_meta(&conn, CATEGORY_KEY) {
                let _ = conn.execute(
                    "UPDATE sync_state SET rev = rev + 1 WHERE k = 1",
                    [],
                );
                let _ = conn.execute(
                    "UPDATE categories SET rev = (SELECT rev FROM sync_state WHERE k = 1),
                         updated_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                     WHERE id = ?1",
                    [&grain_id],
                );
            }
            drop(conn);
            self.emit([ShelfEvent::CountsChanged]);
        }
    }

    /// Returns whether Grain dictations should be hidden from All / Type views.
    pub fn keep_grain_out_of_all(&self) -> bool {
        self.keep_grain_out_of_all.load(Ordering::Relaxed)
    }

    /// Returns the internal category ID of the built-in Grain collection, if created.
    pub fn grain_category_id(&self) -> Option<String> {
        let conn = self.lock();
        schema::get_meta(&conn, CATEGORY_KEY).ok().flatten()
    }

    pub(super) fn hide_grain_in(&self, tab: &LibraryTab) -> bool {
        matches!(tab, LibraryTab::All | LibraryTab::History)
            && self.keep_grain_out_of_all.load(Ordering::Relaxed)
    }

    pub(super) fn file_grain_dictation(&self, mut item: NewItem) -> Result<Option<Item>> {
        let res = (|| {
            let id = item
                .origin
                .grain_dictation_id
                .as_deref()
                .ok_or_else(|| ShelfError::InvalidInput("missing Grain dictation id".into()))?;
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            // The producer's clock and timestamp are independent of when Slipstream saw the clip.
            // Keep only the recent IDs, even if the captured clip is deleted.
            tx.execute(
                "DELETE FROM recent_grain_dictations WHERE captured_at <= ?1",
                [super::to_db(item.created_at).saturating_sub(DEDUPE_SECONDS)],
            )
            .db()?;
            let added = tx.execute(
                "INSERT OR IGNORE INTO recent_grain_dictations (id, captured_at) VALUES (?1, ?2)",
                params![id, super::to_db(item.created_at)],
            ).db()?;
            if added == 0 {
                tx.commit().db()?;
                return Ok(None);
            }

            let stored = schema::get_meta(&tx, CATEGORY_KEY).db()?;
            let category = tx
                .query_row("SELECT id FROM categories WHERE id = ?1", [stored], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .db()?;
            let category = match category {
                Some(id) => id,
                None => {
                    // A fresh sync ID keeps the deleted category's tombstone independent.
                    let id = format!("cat-{}", sync::random_hex(&tx, 8).db()?);
                    tx.execute(
                        "INSERT INTO categories (id, name, position, color, shared)
                         SELECT ?1, 'Grain', COALESCE(MAX(position) + 1, 0), '#24323C', 0
                         FROM categories",
                        [&id],
                    )
                    .db()?;
                    schema::set_meta(&tx, CATEGORY_KEY, &id).db()?;
                    id
                }
            };
            item.category = Some(CategoryId(category));
            let stored = insert_row(&tx, item, None)?;
            tx.commit().db()?;
            self.emit([
                ShelfEvent::Added(stored.id.clone()),
                ShelfEvent::CountsChanged,
            ]);
            Ok(Some(stored))
        })();
        self.observe(res, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ItemStore, Lane, LibraryFilter, Origin, Payload, TypeFilter};

    fn dictation(id: u8, at: u64) -> NewItem {
        let mut origin = Origin::pc(None);
        origin.grain_dictation_id = Some(format!("3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4c{id:02x}"));
        NewItem::from_text(Lane::Clipboard, "Morning notes", origin, at)
    }

    #[test]
    fn grain_category_identity_and_dedupe_survive_rename_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let first = store
            .insert_grain_dictation(dictation(1, 100))
            .unwrap()
            .unwrap();
        let category = first.category.unwrap();
        assert_eq!(store.categories()[0].color.as_deref(), Some("#24323C"));
        store
            .update_category(&category, Some("Voice notes"), Some(Some("#123456")))
            .unwrap();
        assert!(store
            .insert_grain_dictation(dictation(1, 699))
            .unwrap()
            .is_none());
        store.delete(&first.id).unwrap();
        assert!(store
            .insert_grain_dictation(dictation(1, 699))
            .unwrap()
            .is_none());
        let second = store
            .insert_grain_dictation(dictation(1, 700))
            .unwrap()
            .unwrap();
        assert_eq!(second.category.as_ref(), Some(&category));
        assert_eq!(store.categories()[0].name, "Voice notes");
        assert_eq!(store.categories()[0].color.as_deref(), Some("#123456"));
        store.delete_category(&category).unwrap();
        drop(store);

        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        assert!(store
            .insert_grain_dictation(dictation(1, 701))
            .unwrap()
            .is_none());
        let third = store
            .insert_grain_dictation(dictation(2, 701))
            .unwrap()
            .unwrap();
        assert_ne!(third.category, Some(category));
        assert_eq!(store.categories()[0].name, "Grain");
        assert_eq!(store.get(&third.id).unwrap().origin, third.origin);
    }

    #[test]
    fn grain_visibility_reacts_to_setting_and_keeps_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let clip = store
            .insert_grain_dictation(dictation(1, 100))
            .unwrap()
            .unwrap();
        assert_eq!(clip.payload, Payload::Text("Morning notes".into()));

        for tab in [LibraryTab::All, LibraryTab::History] {
            let all = LibraryFilter {
                tab: tab.clone(),
                ..Default::default()
            };
            let text = LibraryFilter {
                kind: Some(TypeFilter::Text),
                ..all.clone()
            };
            let search = LibraryFilter {
                search: "morning".into(),
                ..all.clone()
            };
            for keep_out in [true, false, true] {
                store.set_keep_grain_out_of_all(keep_out);
                assert_eq!(store.counts().clipboard, u32::from(!keep_out));
                for filter in [&all, &text] {
                    assert_eq!(store.library_cards(filter).unwrap().is_empty(), keep_out);
                    assert_eq!(
                        store.library_page(filter, 10, 0).unwrap().total,
                        usize::from(!keep_out)
                    );
                }
                assert_eq!(store.present_types(&tab).unwrap().is_empty(), keep_out);
                assert_eq!(store.library_items(&search, 10, 0).unwrap()[0].id, clip.id);
            }
        }
        let collection = LibraryFilter {
            tab: LibraryTab::Category(clip.category.unwrap()),
            ..Default::default()
        };
        assert_eq!(
            store.library_items(&collection, 10, 0).unwrap()[0].id,
            clip.id
        );
    }
}
