//! Shared-category sync support for [`SqliteStore`] (schema v3, `docs/SHELF_SYNC.md`).
//!
//! Kept apart from the rest of the store on purpose: everything here is driven by SQLite
//! triggers, so the regular write paths (`insert`, `set_favorite`, `update_item`, `sweep`, ...)
//! need no changes and cannot forget to record a change.
//!
//! # Design
//! - One global, monotonic change counter `sync_state.rev`. Every write that the phone can see
//!   bumps it and stamps the written row (`items.rev` / `categories.rev`) with the new value, so
//!   every row carries the revision of its **latest** visible change and revisions are unique.
//! - Deletes of visible rows leave a tombstone (`sync_tombstones`, keyed by its own revision).
//! - "Visible" = a shared category, or an item whose category is shared. A change that moves an
//!   item out of view (into a private category or back to History) also
//!   bumps the row; `sync_changes` then reports it under `deleted`.
//! - Cursor = `"<epoch>.<rev>"`. The epoch is random per database, so a recreated database (or a
//!   cursor from another PC) is detected and answered with a full snapshot. Tombstones older than
//!   [`TOMBSTONE_RETENTION_MS`] are pruned; cursors older than the newest pruned tombstone (the
//!   `floor`) also get a full snapshot.
//! - All writes go through the store's single connection mutex and `sync_changes` reads under the
//!   same mutex, so a page never sees half of a transaction and no revision can appear "behind"
//!   a cursor that was already handed out.

use std::{
    io::{Read, Write},
    path::PathBuf,
};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::{collect_decoded, row_to_item_at, DbResult, SqliteStore, COLS, ITEM_COL_COUNT};
use crate::{
    error::{Result, ShelfError},
    model::{CategoryId, Item, ItemId},
    store::ShelfEvent,
};

/// Tombstones are kept this long (30 days). A phone that has not synced for longer gets a full
/// snapshot instead of a delta.
pub const TOMBSTONE_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Current time in Unix milliseconds as SQLite computes it inside the triggers.
const NOW_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

/// Visible-category predicate used by the triggers.
const SHARED: &str = "(SELECT id FROM categories WHERE shared = 1)";

/// Tombstones trigger DDL shared between fresh v3 migrations and in-place upgrades of
/// existing v3 databases created before hidden-then-deleted rows emitted tombstones.
fn delete_triggers_sql() -> String {
    delete_triggers("", "")
}

fn private_delete_triggers_sql() -> String {
    delete_triggers(
        &format!(" AND NOT ({})", has_frozen_membership("old")),
        " AND old.shared = 1",
    )
}

fn delete_triggers(item_guard: &str, category_guard: &str) -> String {
    let bump = "UPDATE sync_state SET rev = rev + 1 WHERE k = 1;";
    let cur = "(SELECT rev FROM sync_state WHERE k = 1)";
    format!(
        "
CREATE TRIGGER sync_items_ad AFTER DELETE ON items
WHEN old.rev > 0{item_guard}
BEGIN
    {bump}
    INSERT INTO sync_tombstones (rev, kind, id, deleted_ms) VALUES ({cur}, 'item', old.id, {NOW_MS});
END;

CREATE TRIGGER sync_categories_ad AFTER DELETE ON categories
WHEN old.rev > 0{category_guard}
BEGIN
    {bump}
    INSERT INTO sync_tombstones (rev, kind, id, deleted_ms)
        VALUES ({cur}, 'category', old.id, {NOW_MS});
END;
"
    )
}

/// v3 DDL: sync columns, change counter, tombstones and the triggers that maintain them.
fn v3_sql() -> String {
    let bump = "UPDATE sync_state SET rev = rev + 1 WHERE k = 1;";
    let cur = "(SELECT rev FROM sync_state WHERE k = 1)";
    let del_triggers = delete_triggers_sql();
    let item_update_trigger = item_update_trigger_sql("");
    format!(
        "
ALTER TABLE categories ADD COLUMN shared     INTEGER NOT NULL DEFAULT 1;
ALTER TABLE categories ADD COLUMN color      TEXT;
ALTER TABLE categories ADD COLUMN rev        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE categories ADD COLUMN updated_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE categories ADD COLUMN client_id  TEXT;
CREATE UNIQUE INDEX categories_client ON categories(client_id) WHERE client_id IS NOT NULL;

ALTER TABLE items ADD COLUMN rev        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE items ADD COLUMN updated_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE items ADD COLUMN sync_touch INTEGER NOT NULL DEFAULT 0;
CREATE INDEX items_rev ON items(rev);

CREATE TABLE sync_state (
    k     INTEGER PRIMARY KEY CHECK (k = 1),
    rev   INTEGER NOT NULL,
    epoch TEXT NOT NULL,
    floor INTEGER NOT NULL DEFAULT 0
);
INSERT INTO sync_state (k, rev, epoch, floor) VALUES (1, 0, lower(hex(randomblob(8))), 0);

CREATE TABLE sync_tombstones (
    rev        INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,          -- item | category
    id         TEXT NOT NULL,
    deleted_ms INTEGER NOT NULL
);

CREATE TRIGGER sync_items_ai AFTER INSERT ON items
WHEN new.category IN {SHARED}
BEGIN
    {bump}
    UPDATE items SET rev = {cur}, updated_ms = {NOW_MS} WHERE seq = new.seq;
END;

{item_update_trigger}

CREATE TRIGGER sync_categories_ai AFTER INSERT ON categories
WHEN new.shared = 1
BEGIN
    {bump}
    UPDATE categories SET rev = {cur}, updated_ms = {NOW_MS} WHERE id = new.id;
    DELETE FROM sync_tombstones WHERE kind = 'category' AND id = new.id;
END;

-- One trigger (not two) so the category's revision is always lower than the revisions of the
-- items it re-announces: a page boundary can never deliver items before their category.
CREATE TRIGGER sync_categories_au AFTER UPDATE ON categories
WHEN (old.shared = 1 OR new.shared = 1) AND (
        old.name IS NOT new.name OR old.position IS NOT new.position
     OR old.color IS NOT new.color OR old.shared IS NOT new.shared)
BEGIN
    {bump}
    UPDATE categories SET rev = {cur}, updated_ms = {NOW_MS} WHERE id = new.id;
    UPDATE items SET sync_touch = sync_touch + 1
        WHERE category = new.id AND old.shared IS NOT new.shared;
END;
{del_triggers}
"
    )
}

fn item_update_trigger_sql(extra_changes: &str) -> String {
    format!(
        "CREATE TRIGGER sync_items_au AFTER UPDATE ON items
         WHEN old.sync_touch IS NOT new.sync_touch
           OR ((old.category IN {SHARED} OR new.category IN {SHARED}) AND (
                 old.category IS NOT new.category OR old.favorite IS NOT new.favorite
              OR old.kind IS NOT new.kind OR old.ptype IS NOT new.ptype OR old.text IS NOT new.text
              OR old.file_path IS NOT new.file_path OR old.file_name IS NOT new.file_name
              OR old.file_size IS NOT new.file_size OR old.mime IS NOT new.mime
              OR old.thumb IS NOT new.thumb OR old.link_image IS NOT new.link_image
              OR old.link_title IS NOT new.link_title OR old.app_name IS NOT new.app_name
              OR old.origin_device IS NOT new.origin_device OR old.created_at IS NOT new.created_at
              {extra_changes}))
         BEGIN
             UPDATE sync_state SET rev = rev + 1 WHERE k = 1;
             UPDATE items SET rev = (SELECT rev FROM sync_state WHERE k = 1),
                 updated_ms = {NOW_MS} WHERE seq = new.seq;
         END;"
    )
}

pub(super) fn sync_link_metadata(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("DROP TRIGGER sync_items_au;")?;
    tx.execute_batch(&item_update_trigger_sql(
        "OR old.link_description IS NOT new.link_description
         OR old.link_image_kind IS NOT new.link_image_kind",
    ))
}

pub(super) fn sync_custom_title(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("DROP TRIGGER IF EXISTS sync_items_au;")?;
    tx.execute_batch(&item_update_trigger_sql(
        "OR old.link_description IS NOT new.link_description
         OR old.link_image_kind IS NOT new.link_image_kind
         OR old.custom_title IS NOT new.custom_title",
    ))
}

/// Schema v16: keep concealed secrets strictly local-only so they never enter shared-category sync,
/// while preserving `custom_title` sync tracking from v15.
pub(super) fn sync_exclude_secrets(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let bump = "UPDATE sync_state SET rev = rev + 1 WHERE k = 1;";
    let cur = "(SELECT rev FROM sync_state WHERE k = 1)";
    tx.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS sync_items_ai;
         CREATE TRIGGER sync_items_ai AFTER INSERT ON items
         WHEN new.category IN {SHARED} AND new.secret_concealed = 0
         BEGIN
             {bump}
             UPDATE items SET rev = {cur}, updated_ms = {NOW_MS} WHERE seq = new.seq;
         END;
         DROP TRIGGER IF EXISTS sync_items_au;
         CREATE TRIGGER sync_items_au AFTER UPDATE ON items
         WHEN (old.secret_concealed = 0 OR new.secret_concealed = 0) AND (
               old.sync_touch IS NOT new.sync_touch
            OR ((old.category IN {SHARED} OR new.category IN {SHARED}) AND (
                  old.category IS NOT new.category OR old.favorite IS NOT new.favorite
               OR old.kind IS NOT new.kind OR old.ptype IS NOT new.ptype OR old.text IS NOT new.text
               OR old.file_path IS NOT new.file_path OR old.file_name IS NOT new.file_name
               OR old.file_size IS NOT new.file_size OR old.mime IS NOT new.mime
               OR old.thumb IS NOT new.thumb OR old.link_image IS NOT new.link_image
               OR old.link_title IS NOT new.link_title OR old.app_name IS NOT new.app_name
               OR old.origin_device IS NOT new.origin_device OR old.created_at IS NOT new.created_at
               OR old.link_description IS NOT new.link_description
               OR old.link_image_kind IS NOT new.link_image_kind
               OR old.custom_title IS NOT new.custom_title
               OR old.secret_concealed IS NOT new.secret_concealed)))
         BEGIN
             {bump}
             UPDATE items SET rev = {cur}, updated_ms = {NOW_MS} WHERE seq = new.seq;
         END;"
    ))
}

fn phone_categories(row: &str) -> String {
    // The triggers of older databases use this too; they see a lock through sync_touch.
    let open = if row == "items" { "AND items.lane != 'locked'" } else { "" };
    format!(
        "SELECT id FROM categories WHERE shared = 1 {open}
             AND NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1
                 AND uid = {row}.sync_uid AND field = 'local:private')
             AND (id = {row}.category OR id IN
                (SELECT category_id FROM item_categories WHERE item_id = {row}.id))
             ORDER BY id")
}

pub(super) fn multi_category_triggers(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let sql: String = tx.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'sync_items_au'",
        [], |r| r.get(0),
    )?;
    let sql = sql
        .replace("old.category IN (SELECT id FROM categories WHERE shared = 1)",
                 &format!("EXISTS ({})", phone_categories("old")))
        .replace("new.category IN (SELECT id FROM categories WHERE shared = 1)",
                 &format!("EXISTS ({})", phone_categories("new")))
        .replace("OR old.custom_title IS NOT new.custom_title",
                 "OR old.custom_title IS NOT new.custom_title OR old.has_rich IS NOT new.has_rich");
    tx.execute_batch(&format!(
        "DROP TRIGGER sync_items_au;
         {sql};
         DROP TRIGGER sync_categories_au;
         CREATE TRIGGER sync_categories_au AFTER UPDATE OF name, position, color, shared ON categories
         WHEN (old.shared = 1 OR new.shared = 1) AND
              (old.name IS NOT new.name OR old.position IS NOT new.position
               OR old.color IS NOT new.color OR old.shared IS NOT new.shared)
         BEGIN
             UPDATE sync_state SET rev = rev + 1 WHERE k = 1;
             UPDATE categories SET rev = (SELECT rev FROM sync_state), updated_ms = {NOW_MS}
             WHERE id = new.id;
             UPDATE items SET sync_touch = sync_touch + 1
             WHERE old.shared IS NOT new.shared AND secret_concealed = 0 AND
                   (category = new.id OR id IN
                    (SELECT item_id FROM item_categories WHERE category_id = new.id));
         END;
         CREATE TRIGGER sync_membership_ai AFTER INSERT ON item_categories
         WHEN new.category_id IN {SHARED}
         BEGIN
             UPDATE items SET sync_touch = sync_touch + 1
             WHERE id = new.item_id AND secret_concealed = 0 AND
                   (category IS NOT new.category_id OR rev = 0);
         END;
         CREATE TRIGGER sync_membership_ad AFTER DELETE ON item_categories
         WHEN old.category_id IN {SHARED}
         BEGIN
             UPDATE items SET sync_touch = sync_touch + 1
             WHERE id = old.item_id AND secret_concealed = 0;
         END;
         UPDATE items SET sync_touch = sync_touch + 1
         WHERE secret_concealed = 0 AND EXISTS (
             SELECT 1 FROM item_categories JOIN categories ON categories.id = category_id
             WHERE item_id = items.id AND categories.shared = 1 AND category IS NOT category_id
         );"
    ))
}

/// Ensure existing v3 databases have the current delete triggers (`WHEN old.rev > 0`) so rows
/// hidden (moved to History/private or category privatized) and then deleted before a reader
/// catches up still leave a tombstone. No-op when triggers are already up to date.
pub(super) fn ensure_triggers(conn: &mut Connection) -> rusqlite::Result<()> {
    let trigger_sql = |name: &str| -> rusqlite::Result<Option<String>> {
        conn.query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
            [name],
            |r| r.get(0),
        )
        .optional()
    };
    let ok = |sql: Option<String>| sql.is_some_and(|s| s.contains("old.rev > 0"));
    if ok(trigger_sql("sync_items_ad")?) && ok(trigger_sql("sync_categories_ad")?) {
        return Ok(());
    }
    let tx = conn.transaction()?;
    tx.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS sync_items_ad;
         DROP TRIGGER IF EXISTS sync_categories_ad;
         {}",
        if super::schema::get_meta(&tx, "collection_switches_v1")?.is_some() {
            private_delete_triggers_sql()
        } else {
            delete_triggers_sql()
        }
    ))?;
    tx.commit()
}

// A visibility change is local. It must not produce legacy phone removals.
pub(super) fn migrate_private_visibility(tx: &Transaction<'_>) -> Result<()> {
    let category_update: String = tx
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'sync_categories_au'",
            [],
            |row| row.get(0),
        )
        .db()?;
    let category_update = category_update.replace(
        "WHERE old.shared IS NOT new.shared AND secret_concealed = 0",
        "WHERE old.shared = 0 AND new.shared = 1 AND secret_concealed = 0",
    );
    let delete_triggers = private_delete_triggers_sql();
    tx.execute_batch(&format!(
        "DROP TRIGGER sync_categories_au;
         DROP TRIGGER sync_items_ad;
         DROP TRIGGER sync_categories_ad;
         {category_update};
         {delete_triggers}"
    ))
    .db()
}

fn has_frozen_membership(row: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM library_fields f
                 LEFT JOIN categories c ON c.sync_uid = f.field
                 LEFT JOIN library_fields p ON p.kind = 0 AND p.uid = f.field AND p.field = 'local:private'
                 WHERE f.kind = 1 AND f.uid = {row}.sync_uid AND f.value = 'true'
                   AND (c.shared = 0 OR p.uid IS NOT NULL))"
    )
}

/// Schema step 3: add the sync columns and triggers, then give every existing category and every
/// item in a category its first revision (categories first, so a paged snapshot never delivers
/// an item before its category).
pub(super) fn migrate_v3(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(&v3_sql())?;
    tx.execute_batch(&format!(
        "
UPDATE categories SET
    rev = (SELECT n FROM (SELECT id AS cid, row_number() OVER (ORDER BY position, id) AS n
                          FROM categories) WHERE cid = categories.id),
    updated_ms = {NOW_MS};
UPDATE items SET
    rev = (SELECT COUNT(*) FROM categories)
        + (SELECT n FROM (SELECT seq AS s, row_number() OVER (ORDER BY seq) AS n
                          FROM items WHERE category IS NOT NULL) WHERE s = items.seq),
    updated_ms = created_at * 1000
WHERE category IS NOT NULL;
UPDATE sync_state SET rev = MAX(
    (SELECT COALESCE(MAX(rev), 0) FROM categories),
    (SELECT COALESCE(MAX(rev), 0) FROM items)) WHERE k = 1;
"
    ))
}

/// A category as the sync layer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCategory {
    pub id: CategoryId,
    pub name: String,
    /// `#RRGGBB` (uppercase) or `None`.
    pub color: Option<String>,
    pub position: u32,
    /// `false` = private (stays on this PC).
    pub shared: bool,
    pub cloud: bool,
    /// Last visible change, Unix milliseconds.
    pub updated_ms: u64,
}

/// An item plus its sync metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncItem {
    pub item: Item,
    pub categories: Vec<CategoryId>,
    pub primary_shared: Option<CategoryId>,
    /// Last visible change, Unix milliseconds (0 if the item never was visible).
    pub updated_ms: u64,
}

/// One page of `changes`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncChanges {
    /// Opaque cursor for the next call.
    pub cursor: String,
    /// The receiver must replace its mirror with this page (and the pages that follow).
    pub full: bool,
    /// Call again immediately with `cursor`.
    pub more: bool,
    /// Shared categories (created or changed).
    pub categories: Vec<SyncCategory>,
    /// Items in shared categories (created or changed).
    pub items: Vec<SyncItem>,
    pub deleted_categories: Vec<CategoryId>,
    pub deleted_items: Vec<ItemId>,
}

impl SyncChanges {
    /// Nothing to report (the cursor may still have moved).
    pub fn is_empty(&self) -> bool {
        !self.full
            && !self.more
            && self.categories.is_empty()
            && self.items.is_empty()
            && self.deleted_categories.is_empty()
            && self.deleted_items.is_empty()
    }
}

/// Result of [`SqliteStore::sync_create_category`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedCategory {
    pub category: SyncCategory,
    /// `false` when `client_id` was already used (idempotent retry).
    pub created: bool,
}

struct SyncState {
    rev: u64,
    epoch: String,
    floor: u64,
}

fn read_state(conn: &Connection) -> rusqlite::Result<SyncState> {
    conn.query_row(
        "SELECT rev, epoch, floor FROM sync_state WHERE k = 1",
        [],
        |r| {
            Ok(SyncState {
                rev: r.get::<_, i64>(0)?.max(0) as u64,
                epoch: r.get(1)?,
                floor: r.get::<_, i64>(2)?.max(0) as u64,
            })
        },
    )
}

fn cursor(epoch: &str, rev: u64) -> String {
    format!("{epoch}.{rev}")
}

fn snapshot_cursor(epoch: &str, last: u64, snap_rev: u64) -> String {
    format!("{epoch}.f.{last}.{snap_rev}")
}

enum ParsedCursor {
    Delta(u64),
    Snapshot { last: u64, snap_rev: u64 },
}

/// The cursor if it belongs to this database and is still answerable.
fn parse_cursor(cursor: &str, st: &SyncState) -> Option<ParsedCursor> {
    let (epoch, rest) = cursor.split_once('.')?;
    if epoch != st.epoch {
        return None;
    }
    if let Some(snap) = rest.strip_prefix("f.") {
        let (last, snap_rev) = snap.split_once('.')?;
        let last: u64 = last.parse().ok()?;
        let snap_rev: u64 = snap_rev.parse().ok()?;
        return (snap_rev >= st.floor && snap_rev <= st.rev && last < snap_rev)
            .then_some(ParsedCursor::Snapshot { last, snap_rev });
    }
    let rev: u64 = rest.parse().ok()?;
    (rev >= st.floor && rev <= st.rev).then_some(ParsedCursor::Delta(rev))
}

const CAT_COLS: &str = "id, name, color, position, shared, updated_ms,
    NOT EXISTS (SELECT 1 FROM library_fields
        WHERE kind = 0 AND uid = categories.sync_uid AND field = 'cloud' AND value = 'false')";

fn row_to_category(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncCategory> {
    Ok(SyncCategory {
        id: CategoryId(r.get(0)?),
        name: r.get(1)?,
        color: r.get(2)?,
        position: r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32,
        shared: r.get(4)?,
        updated_ms: r.get::<_, i64>(5)?.max(0) as u64,
        cloud: r.get(6)?,
    })
}

fn category_row(conn: &Connection, id: &str) -> rusqlite::Result<Option<SyncCategory>> {
    conn.query_row(
        &format!("SELECT {CAT_COLS} FROM categories WHERE id = ?1"),
        [id],
        row_to_category,
    )
    .optional()
}

fn category_row_after(
    conn: &Connection,
    id: &str,
    after_rev: u64,
) -> rusqlite::Result<Option<SyncCategory>> {
    conn.query_row(
        &format!("SELECT {CAT_COLS} FROM categories WHERE id = ?1 AND rev > ?2"),
        params![id, after_rev as i64],
        row_to_category,
    )
    .optional()
}

/// `(item, updated_ms, visible)` for items with `lo < rev <= hi` (or every visible item when
/// `visible_only`), oldest revision first.
fn items_in_range(
    conn: &Connection,
    lo: u64,
    hi: u64,
    visible_only: bool,
    limit: usize,
) -> rusqlite::Result<Vec<(SyncItem, bool, u64)>> {
    let filter = if visible_only { "AND visible" } else { "" };
    let categories = phone_categories("items");
    let sql = format!(
        "SELECT {COLS}, updated_ms, (secret_concealed = 0 AND EXISTS ({categories})) AS visible,
                rev, (SELECT json_group_array(id) FROM ({categories})) FROM items
         WHERE rev > ?1 AND rev <= ?2 {filter} ORDER BY rev LIMIT ?3"
    );
    let mut st = conn.prepare(&sql)?;
    let n = ITEM_COL_COUNT;
    let rows = st.query_map(
        params![lo as i64, hi as i64, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| Ok((phone_item(r, n, n + 3)?, r.get(n + 1)?, r.get::<_, i64>(n + 2)?.max(0) as u64)),
    )?;
    collect_decoded(rows)
}

fn phone_item(row: &rusqlite::Row<'_>, updated: usize, cats: usize) -> rusqlite::Result<SyncItem> {
    let item = row_to_item_at(row, 0)?;
    let encoded: String = row.get(cats)?;
    let categories = serde_json::from_str::<Vec<String>>(&encoded)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(cats, rusqlite::types::Type::Text, Box::new(e)))?
        .into_iter().map(CategoryId).collect::<Vec<_>>();
    let primary_shared = item.category.as_ref()
        .filter(|id| categories.contains(id))
        .or_else(|| categories.first())
        .cloned();
    Ok(SyncItem { item, categories, primary_shared, updated_ms: row.get::<_, i64>(updated)?.max(0) as u64 })
}

pub(super) fn random_hex(conn: &Connection, bytes: u32) -> rusqlite::Result<String> {
    conn.query_row("SELECT lower(hex(randomblob(?1)))", [bytes], |r| r.get(0))
}

/// Random suffix for new item ids (keeps ids unique across databases and devices).
pub(super) fn id_suffix(conn: &Connection) -> rusqlite::Result<String> {
    random_hex(conn, 6)
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl SqliteStore {
    /// The cursor for "now" (what a phone holding the current state would send).
    pub fn sync_cursor(&self) -> String {
        read_state(&self.lock())
            .map(|s| cursor(&s.epoch, s.rev))
            .unwrap_or_default()
    }

    /// Changes after `since` (`None` or an unknown / too old cursor = full snapshot), at most
    /// `limit` entries (items + categories + deletes; a full snapshot's first page carries every
    /// shared category in addition). Prunes old tombstones first.
    pub fn sync_changes(&self, since: Option<&str>, limit: usize) -> Result<SyncChanges> {
        let limit = limit.max(1);
        let conn = self.lock();
        prune(&conn, now_ms().saturating_sub(TOMBSTONE_RETENTION_MS)).db()?;
        let st = read_state(&conn).db()?;
        match since.and_then(|c| parse_cursor(c, &st)) {
            None => full_page(&conn, &st, limit),
            Some(ParsedCursor::Snapshot { last, snap_rev }) => {
                snapshot_page(&conn, &st, last, snap_rev, limit)
            }
            Some(ParsedCursor::Delta(rev)) => delta_page(&conn, &st, rev, limit),
        }
        .db()
    }

    /// Drop tombstones deleted before `before_ms` (Unix ms); cursors older than the newest
    /// dropped tombstone will get a full snapshot. Returns how many were dropped.
    pub fn sync_prune_tombstones(&self, before_ms: u64) -> Result<usize> {
        prune(&self.lock(), before_ms).db()
    }

    /// Every category with its sync fields (sorted like [`crate::ItemStore::categories`]).
    pub fn sync_categories(&self) -> Vec<SyncCategory> {
        self.try_sync_categories().unwrap_or_default()
    }

    /// Fallible version of [`Self::sync_categories`] that surfaces and records storage errors.
    pub fn try_sync_categories(&self) -> Result<Vec<SyncCategory>> {
        let res = (|| -> rusqlite::Result<Vec<SyncCategory>> {
            let conn = self.lock();
            let mut st = conn.prepare(&format!(
                "SELECT {CAT_COLS} FROM categories ORDER BY position, name"
            ))?;
            let rows = st.query_map([], row_to_category)?;
            rows.collect()
        })()
        .db();
        self.observe(res, false)
    }

    /// One category with its sync fields.
    pub fn sync_category(&self, id: &CategoryId) -> Option<SyncCategory> {
        category_row(&self.lock(), &id.0).ok().flatten()
    }

    /// Whether the category exists and is shared with the phone.
    pub fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        if id.0 == "all" {
            return Some(
                super::schema::get_meta(&self.lock(), "library_all_private")
                    .ok()
                    .flatten()
                    .is_none(),
            );
        }
        self.sync_category(id).map(|c| c.shared)
    }

    /// Mark a category shared (the default) or private on this device. Emits `CountsChanged`.
    pub fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if id.0 == "all" {
            if shared {
                tx.execute("DELETE FROM meta WHERE key = 'library_all_private'", [])
                    .db()?;
                tx.execute(
                    "DELETE FROM library_fields WHERE field = ?1 AND kind = 1 AND uid IN (
                         SELECT sync_uid FROM items WHERE hidden_from_history = 0 AND secret_concealed = 0
                     )",
                    [super::library_sync_schema::PRIVATE_ALL_CAPTURE],
                ).db()?;
                tx.execute_batch(
                    "UPDATE library_state SET rev = rev + 1;
                     UPDATE library_objects SET rev = (SELECT rev FROM library_state)
                     WHERE (kind = 0 AND uid = 'all') OR (kind = 1 AND uid IN (
                        SELECT uid FROM library_fields WHERE kind = 1 AND field = 'all'));
                     DELETE FROM library_source;
                     INSERT OR IGNORE INTO cloud_rebuild(bucket)
                        SELECT bucket FROM cloud_inventory WHERE bucket IS NOT NULL;",
                )
                .db()?;
            } else {
                super::schema::set_meta(&tx, "library_all_private", "1").db()?;
            }
            tx.commit().db()?;
            drop(conn);
            self.emit([ShelfEvent::CountsChanged]);
            return Ok(());
        }
        if !shared && super::locked::is_locked(&tx, &id.0)? {
            return Err(ShelfError::InvalidInput(
                "A locked collection always syncs with your devices. Remove the lock first.".into(),
            ));
        }
        if shared {
            super::library_sync_schema::begin_reshare(&tx, &id.0)?;
        } else {
            tx.execute(
                "DELETE FROM library_fields WHERE kind = 0 AND field = ?2
                 AND uid = (SELECT sync_uid FROM categories WHERE id = ?1)",
                params![id.0, super::library_sync_schema::RESHARE],
            )
            .db()?;
        }
        let n = tx
            .execute(
                "UPDATE categories SET shared = ?1 WHERE id = ?2",
                params![shared, id.0],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        super::library_sync_schema::finish_reshare(&tx)?;
        tx.commit().db()?;
        drop(conn);
        self.emit([ShelfEvent::CountsChanged]);
        Ok(())
    }

    pub fn category_cloud(&self, id: &CategoryId) -> Option<bool> {
        if id.0 == "all" {
            return self
                .lock()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM library_fields WHERE kind = 0 AND uid = 'all'
                 AND field = 'cloud' AND value = 'true')",
                    [],
                    |row| row.get(0),
                )
                .ok();
        }
        self.sync_category(id).map(|c| c.cloud)
    }

    pub fn set_category_cloud(&self, id: &CategoryId, cloud: bool) -> Result<()> {
        self.set_category_backup(id, cloud, false)
    }

    /// Turn "Back up to Google Drive" on or off. Off with `remove_from_drive` is the "Remove it
    /// from Drive" answer: the collection record and the memberships of its items leave Drive
    /// state on every device, and nothing is deleted on any device. Off without it keeps what is
    /// in Drive.
    pub fn set_category_backup(
        &self,
        id: &CategoryId,
        cloud: bool,
        remove_from_drive: bool,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if id.0 == "all" {
            let (shared, enabled): (bool, bool) = tx
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM meta WHERE key = 'library_all_private'),
                        EXISTS(SELECT 1 FROM library_fields WHERE kind = 0 AND uid = 'all'
                          AND field = 'cloud' AND value = 'true')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .db()?;
            if shared && enabled != cloud {
                super::library_sync_schema::set_category_cloud(&tx, "all", cloud, remove_from_drive)?;
                tx.commit().db()?;
                drop(conn);
                self.emit([ShelfEvent::CountsChanged]);
            }
            return Ok(());
        }
        let category = category_row(&tx, &id.0)
            .db()?
            .ok_or_else(|| ShelfError::CategoryNotFound(id.0.clone()))?;
        if !category.shared || category.cloud == cloud {
            return Ok(());
        }
        let uid: String = tx
            .query_row(
                "SELECT sync_uid FROM categories WHERE id = ?1",
                [&id.0],
                |r| r.get(0),
            )
            .db()?;
        super::library_sync_schema::set_category_cloud(&tx, &uid, cloud, remove_from_drive)?;
        tx.commit().db()?;
        drop(conn);
        self.emit([ShelfEvent::CountsChanged]);
        Ok(())
    }

    /// Rename and/or recolor a category. `color`: `None` = unchanged, `Some(None)` = clear.
    /// The name must not be empty; the color must already be normalized by the caller.
    pub fn update_category(
        &self,
        id: &CategoryId,
        name: Option<&str>,
        color: Option<Option<&str>>,
    ) -> Result<SyncCategory> {
        if name.is_some_and(|n| n.trim().is_empty()) {
            return Err(ShelfError::InvalidInput("category name is empty".into()));
        }
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if category_row(&tx, &id.0).db()?.is_none() {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        if let Some(name) = name {
            tx.execute(
                "UPDATE categories SET name = ?1 WHERE id = ?2",
                params![name.trim(), id.0],
            )
            .db()?;
        }
        if let Some(color) = color {
            tx.execute(
                "UPDATE categories SET color = ?1 WHERE id = ?2",
                params![color, id.0],
            )
            .db()?;
        }
        let out = category_row(&tx, &id.0)
            .db()?
            .ok_or_else(|| ShelfError::CategoryNotFound(id.0.clone()))?;
        tx.commit().db()?;
        self.emit([ShelfEvent::CountsChanged]);
        Ok(out)
    }

    /// Create a shared category for a remote request, idempotent by `client_id`: a retry with
    /// the same `client_id` returns the category created the first time (`created: false`), even
    /// if it was renamed since. Fails with `CategoryNotFound` if that category was deleted.
    /// The new category gets a random id (`cat-<16 hex>`) and goes last.
    pub fn sync_create_category(
        &self,
        client_id: &str,
        name: &str,
        color: Option<&str>,
    ) -> Result<CreatedCategory> {
        let name = name.trim();
        if name.is_empty() {
            return Err(ShelfError::InvalidInput("category name is empty".into()));
        }
        if client_id.is_empty() {
            return Err(ShelfError::InvalidInput("client_id is empty".into()));
        }
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM categories WHERE client_id = ?1",
                [client_id],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        if let Some(id) = existing {
            let category = category_row(&tx, &id)
                .db()?
                .ok_or_else(|| ShelfError::CategoryNotFound(id.clone()))?;
            return Ok(CreatedCategory {
                category,
                created: false,
            });
        }
        let id = format!("cat-{}", random_hex(&tx, 8).db()?);
        let position: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(position) + 1, 0) FROM categories",
                [],
                |r| r.get(0),
            )
            .db()?;
        tx.execute(
            "INSERT INTO categories (id, name, position, color, client_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, name, position, color, client_id],
        )
        .db()?;
        let category = category_row(&tx, &id)
            .db()?
            .ok_or_else(|| ShelfError::CategoryNotFound(id.clone()))?;
        tx.commit().db()?;
        self.emit([ShelfEvent::CountsChanged]);
        Ok(CreatedCategory {
            category,
            created: true,
        })
    }

    /// Delete a category. Its items are **kept** and become uncategorized (they go back to their
    /// lane, History or Quick Send, and follow its retention rules again). Returns `false` if the
    /// category did not exist. Emits `Changed` for each moved item and `CountsChanged`.
    pub fn delete_category(&self, id: &CategoryId) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if category_row(&tx, &id.0).db()?.is_none() {
            return Ok(false);
        }
        if super::locked::is_locked(&tx, &id.0)? {
            return Err(ShelfError::InvalidInput(
                "Remove the lock of this collection before you delete it".into(),
            ));
        }
        let moved: Vec<String> = {
            let mut st = tx
                .prepare(
                    "SELECT id FROM items WHERE category = ?1
                     UNION
                     SELECT item_id FROM item_categories WHERE category_id = ?1",
                )
                .db()?;
            let rows = st.query_map([&id.0], |r| r.get(0)).db()?;
            rows.collect::<rusqlite::Result<_>>().db()?
        };
        super::library_sync_schema::mark_category_deleted(&tx, &id.0)?;
        tx.execute("DELETE FROM item_categories WHERE category_id = ?1", [&id.0])
            .db()?;
        tx.execute(
            "UPDATE items
             SET category = (SELECT ic.category_id FROM item_categories ic WHERE ic.item_id = items.id LIMIT 1),
                 hidden_from_history = CASE
                     WHEN EXISTS (SELECT 1 FROM item_categories ic WHERE ic.item_id = items.id)
                     THEN hidden_from_history
                     ELSE 0
                 END
             WHERE category = ?1",
            [&id.0],
        )
        .db()?;
        tx.execute("DELETE FROM categories WHERE id = ?1", [&id.0]).db()?;
        tx.execute_batch("UPDATE library_state SET applying = 0;").db()?;
        tx.commit().db()?;
        self.emit(
            moved
                .into_iter()
                .map(|i| ShelfEvent::Changed(ItemId(i)))
                .chain([ShelfEvent::CountsChanged]),
        );
        Ok(true)
    }

    /// Apply a legacy phone's edit atomically. The phone owns only its visible memberships;
    /// a move or a membership removal cannot alter a private collection on this computer.
    pub fn sync_update_item(
        &self,
        id: &ItemId,
        category: Option<&CategoryId>,
        add: Option<&CategoryId>,
        remove: Option<&CategoryId>,
        favorite: Option<bool>,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let visible = phone_categories("items");
        if !tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM items WHERE id = ?1 AND secret_concealed = 0 AND EXISTS ({visible}))"),
            [&id.0], |r| r.get::<_, bool>(0),
        ).db()? {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        for target in [category, add, remove].into_iter().flatten() {
            if !tx.query_row("SELECT shared FROM categories WHERE id = ?1", [&target.0], |r| r.get::<_, bool>(0))
                .optional().db()?.unwrap_or(false) {
                return Err(ShelfError::CategoryNotFound(target.0.clone()));
            }
        }
        let mut changed = false;
        if let Some(target) = category {
            changed |= tx.execute(
                "DELETE FROM item_categories WHERE item_id = ?1 AND category_id != ?2 AND
                 category_id IN (SELECT id FROM categories WHERE shared = 1)",
                params![id.0, target.0],
            ).db()? != 0;
        }
        for target in [category, add].into_iter().flatten() {
            changed |= tx.execute(
                "INSERT OR IGNORE INTO item_categories(item_id, category_id, added_at)
                 VALUES (?1, ?2, MAX(COALESCE((SELECT MAX(added_at) FROM item_categories WHERE category_id = ?2), 0) + 1, ?3))",
                params![id.0, target.0, super::now_ms_db()],
            ).db()? != 0;
        }
        if let Some(target) = remove {
            changed |= tx.execute(
                "DELETE FROM item_categories WHERE item_id = ?1 AND category_id = ?2",
                params![id.0, target.0],
            ).db()? != 0;
        }
        let primary = category.filter(|target| Some(*target) != remove).map(CategoryId::as_str);
        changed |= tx.execute(
            "UPDATE items SET category = COALESCE(?2, (SELECT min(category_id) FROM item_categories WHERE item_id = ?1)),
                 hidden_from_history = CASE WHEN EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1)
                                            THEN hidden_from_history ELSE 0 END
             WHERE id = ?1 AND ((?2 IS NOT NULL AND category IS NOT ?2)
                 OR (category IS NULL AND EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1))
                 OR (category IS NOT NULL AND NOT EXISTS (
                     SELECT 1 FROM item_categories WHERE item_id = ?1 AND category_id = items.category))
                 OR (hidden_from_history = 1 AND NOT EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1)))",
            params![id.0, primary],
        ).db()? != 0;
        if let Some(favorite) = favorite {
            changed |= tx.execute(
                "UPDATE items SET favorite = ?2,
                 starred_at = CASE WHEN ?2 THEN MAX(COALESCE((SELECT MAX(starred_at) FROM items WHERE favorite = 1), 0) + 1, ?3) END
                 WHERE id = ?1 AND favorite != ?2",
                params![id.0, favorite, super::now_ms_db()],
            ).db()? != 0;
        }
        tx.commit().db()?;
        if changed {
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
        }
        Ok(())
    }

    /// The item with its last-visible-change time (Unix ms; 0 if never visible to the phone).
    pub fn sync_item(&self, id: &ItemId) -> Option<SyncItem> {
        let conn = self.lock();
        let n = ITEM_COL_COUNT;
        let categories = phone_categories("items");
        conn.query_row(
            &format!("SELECT {COLS}, updated_ms,
                     (SELECT json_group_array(id) FROM ({categories})) FROM items WHERE id = ?1"),
            [&id.0], |r| phone_item(r, n, n + 1),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Stream exactly `expected_len` bytes from `reader` into a new file in the shelf folder
    /// (same crash-safe temp-file + rename contract as [`SqliteStore::write_owned_file`]).
    /// Fails (and leaves nothing behind) if the body is shorter or longer than announced.
    /// Returns the final path and the lowercase hex SHA-256.
    pub fn write_owned_file_from(
        &self,
        file_name: &str,
        reader: &mut dyn Read,
        expected_len: u64,
    ) -> Result<(PathBuf, String)> {
        self.publish_blob(&self.shelf_dir, file_name, |f| {
            let mut hasher = Sha256::new();
            let mut limited = reader.take(expected_len.saturating_add(1));
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = limited.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > expected_len {
                    break;
                }
                hasher.update(&buf[..n]);
                f.write_all(&buf[..n])?;
            }
            if total != expected_len {
                return Err(ShelfError::InvalidInput(format!(
                    "body length {total} does not match Content-Length {expected_len}"
                )));
            }
            Ok(to_hex(&hasher.finalize()))
        })
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn prune(conn: &Connection, before_ms: u64) -> rusqlite::Result<usize> {
    let before = i64::try_from(before_ms).unwrap_or(i64::MAX);
    let newest: Option<i64> = conn.query_row(
        "SELECT MAX(rev) FROM sync_tombstones WHERE deleted_ms < ?1",
        [before],
        |r| r.get(0),
    )?;
    let Some(newest) = newest else { return Ok(0) };
    conn.execute(
        "UPDATE sync_state SET floor = MAX(floor, ?1) WHERE k = 1",
        [newest],
    )?;
    conn.execute(
        "DELETE FROM sync_tombstones WHERE deleted_ms < ?1",
        [before],
    )
}

fn full_page(conn: &Connection, st: &SyncState, limit: usize) -> rusqlite::Result<SyncChanges> {
    let categories = {
        let mut q = conn.prepare(&format!(
            "SELECT {CAT_COLS} FROM categories WHERE shared = 1 ORDER BY position, name"
        ))?;
        let rows = q.query_map([], row_to_category)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut rows = items_in_range(conn, 0, st.rev, true, limit + 1)?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next_cursor = if more {
        let last = rows.last().map_or(st.rev, |r| r.2);
        snapshot_cursor(&st.epoch, last, st.rev)
    } else {
        cursor(&st.epoch, st.rev)
    };
    Ok(SyncChanges {
        cursor: next_cursor,
        full: true,
        more,
        categories,
        items: rows
            .into_iter()
            .map(|(item, _, _)| item)
            .collect(),
        deleted_categories: Vec::new(),
        deleted_items: Vec::new(),
    })
}

fn snapshot_page(
    conn: &Connection,
    st: &SyncState,
    last: u64,
    snap_rev: u64,
    limit: usize,
) -> rusqlite::Result<SyncChanges> {
    let mut rows = items_in_range(conn, last, snap_rev, true, limit + 1)?;
    if rows.is_empty() && st.rev > snap_rev {
        return delta_page(conn, st, snap_rev, limit);
    }
    let more_items = rows.len() > limit;
    rows.truncate(limit);
    let (next_cursor, more) = if more_items {
        let new_last = rows.last().map_or(snap_rev, |r| r.2);
        (snapshot_cursor(&st.epoch, new_last, snap_rev), true)
    } else {
        (cursor(&st.epoch, snap_rev), st.rev > snap_rev)
    };
    Ok(SyncChanges {
        cursor: next_cursor,
        full: false,
        more,
        categories: Vec::new(),
        items: rows
            .into_iter()
            .map(|(item, _, _)| item)
            .collect(),
        deleted_categories: Vec::new(),
        deleted_items: Vec::new(),
    })
}

fn delta_page(
    conn: &Connection,
    st: &SyncState,
    since: u64,
    limit: usize,
) -> rusqlite::Result<SyncChanges> {
    // Find the page's last revision: the `limit`-th changed row after `since`.
    let revs: Vec<u64> = {
        let mut q = conn.prepare(
            "SELECT rev FROM categories WHERE rev > ?1
             UNION ALL SELECT rev FROM items WHERE rev > ?1
             UNION ALL SELECT rev FROM sync_tombstones WHERE rev > ?1
             ORDER BY rev LIMIT ?2",
        )?;
        let rows = q.query_map(
            params![since as i64, i64::try_from(limit + 1).unwrap_or(i64::MAX)],
            |r| r.get::<_, i64>(0),
        )?;
        rows.map(|r| r.map(|v| v.max(0) as u64))
            .collect::<rusqlite::Result<_>>()?
    };
    let more = revs.len() > limit;
    let end = if more { revs[limit - 1] } else { st.rev };
    let mut out = SyncChanges {
        cursor: cursor(&st.epoch, end),
        ..Default::default()
    };
    {
        let mut q = conn.prepare(&format!(
            "SELECT {CAT_COLS} FROM categories WHERE rev > ?1 AND rev <= ?2 ORDER BY rev"
        ))?;
        for c in q.query_map(params![since as i64, end as i64], row_to_category)? {
            let c = c?;
            if c.shared {
                out.categories.push(c);
            }
        }
    }
    for (item, visible, _) in items_in_range(conn, since, end, false, usize::MAX)? {
        // The old wire replaces the whole membership list for each item. Sending a
        // partial list would remove the private membership from the phone's copy.
        if conn.query_row(
            &format!(
                "SELECT {} FROM items AS i WHERE i.id = ?1",
                has_frozen_membership("i")
            ),
            [&item.item.id.0],
            |row| row.get::<_, bool>(0),
        )? {
            continue;
        }
        if visible {
            out.items.push(item);
        } else {
            out.deleted_items.push(item.item.id);
        }
    }
    // Guarantee the contract invariant: within a sync, a category never arrives on a later page
    // than its items. A category created or re-shared before its items can have its `rev` pushed
    // past `end` by a later rename/recolor/reorder; pull it forward onto this page.
    let mut needed_cats: Vec<CategoryId> = Vec::new();
    for si in &out.items {
        for cid in &si.categories {
            if !out.categories.iter().any(|c| &c.id == cid) && !needed_cats.contains(cid) {
                needed_cats.push(cid.clone());
            }
        }
    }
    for cid in needed_cats {
        if let Some(c) = category_row_after(conn, &cid.0, end)? {
            if c.shared {
                out.categories.push(c);
            }
        }
    }
    {
        let mut q = conn.prepare(
            "SELECT kind, id FROM sync_tombstones WHERE rev > ?1 AND rev <= ?2 ORDER BY rev",
        )?;
        let rows = q.query_map(params![since as i64, end as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (kind, id) = row?;
            if kind == "category" {
                // A re-created category with the same id wins over its older tombstone.
                let id = CategoryId(id);
                let live = out.categories.iter().any(|c| c.id == id);
                if !live && !out.deleted_categories.contains(&id) {
                    out.deleted_categories.push(id);
                }
            } else {
                let id = ItemId(id);
                let live = out.items.iter().any(|i| i.item.id == id);
                if !live && !out.deleted_items.contains(&id) {
                    out.deleted_items.push(id);
                }
            }
        }
    }
    out.more = more;
    Ok(out)
}
