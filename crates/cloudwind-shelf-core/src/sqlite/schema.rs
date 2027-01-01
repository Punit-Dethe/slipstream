//! Schema and migrations for [`super::SqliteStore`]. The schema version lives in SQLite's
//! `PRAGMA user_version`; each step runs in its own transaction, so a crash mid-migration leaves
//! the database at the previous version.

use rusqlite::{Connection, OptionalExtension, Transaction};

use super::DbResult;
use crate::{
    error::{Result, ShelfError},
    health::StorageHealthKind,
};

/// The schema version this build writes. Databases with a higher version are refused (a newer
/// Cloudwind created them), lower versions are migrated step by step.
pub const SCHEMA_VERSION: i32 = 29;

/// `meta` key: `"1"` when the FTS5 index exists, `"0"` when this SQLite lacks FTS5 (search then
/// uses the `instr()` fallback).
pub(crate) const META_FTS: &str = "fts5";
/// `meta` key: next item sequence number (ids are never reused).
pub(crate) const META_NEXT_SEQ: &str = "next_seq";
/// `meta` key: Unix timestamp when the database was reset after corruption (orphan GC never
/// deletes owned payload files older than this timestamp).
pub(crate) const META_RECOVERED_AT: &str = "shelf.recovered_at";

/// v1: items, categories, meta. Timestamps are Unix seconds stored as the bit pattern of the
/// `u64` (`as i64`), so every `u64` round-trips; ordering in SQL is only meaningful below 2^63.
const V1: &str = "
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE categories (
    id       TEXT PRIMARY KEY,
    name     TEXT NOT NULL,
    position INTEGER NOT NULL
);
CREATE TABLE items (
    seq             INTEGER PRIMARY KEY,
    id              TEXT NOT NULL UNIQUE,
    kind            TEXT NOT NULL,
    lane            TEXT NOT NULL,
    ptype           TEXT NOT NULL,          -- file | text | url | hex
    text            TEXT,                   -- text / url / hex payloads
    file_path       TEXT,
    file_name       TEXT,
    file_size       INTEGER,
    mime            TEXT,
    sha256          TEXT,
    origin_device   TEXT NOT NULL,
    app_name        TEXT,
    app_icon        BLOB,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER,
    favorite        INTEGER NOT NULL DEFAULT 0,
    category        TEXT REFERENCES categories(id),
    thumb           TEXT,
    link_present    INTEGER NOT NULL DEFAULT 0,
    link_title      TEXT,
    link_image      TEXT,
    link_fetched_at INTEGER,
    dedupe_key      TEXT,
    search_body     TEXT NOT NULL DEFAULT ''  -- lowercased searchable text, fields joined by U+001F
);
CREATE INDEX items_newest   ON items(created_at DESC, id DESC);
CREATE INDEX items_lane     ON items(lane);
CREATE INDEX items_category ON items(category);
CREATE INDEX items_dedupe   ON items(dedupe_key) WHERE dedupe_key IS NOT NULL;
";

/// v2: link to an outside record (the DropStore bridge uses `drop:<id>`).
const V2: &str = "
ALTER TABLE items ADD COLUMN external_id TEXT;
CREATE UNIQUE INDEX items_external ON items(external_id) WHERE external_id IS NOT NULL;
";

/// v2 (optional part): FTS5 trigram index over `search_body`, kept in sync by triggers. Trigram
/// matching is case-insensitive substring matching, i.e. the same semantics as `Query::matches`
/// for needles of 3+ characters.
const V2_FTS: &str = "
CREATE VIRTUAL TABLE items_fts USING fts5(
    search_body, content='items', content_rowid='seq', tokenize='trigram'
);
CREATE TRIGGER items_fts_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, search_body) VALUES (new.seq, new.search_body);
END;
CREATE TRIGGER items_fts_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, search_body) VALUES ('delete', old.seq, old.search_body);
END;
CREATE TRIGGER items_fts_au AFTER UPDATE OF search_body ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, search_body) VALUES ('delete', old.seq, old.search_body);
    INSERT INTO items_fts(rowid, search_body) VALUES (new.seq, new.search_body);
END;
INSERT INTO items_fts(items_fts) VALUES ('rebuild');
";

const V4: &str = "
ALTER TABLE items ADD COLUMN is_code INTEGER;
CREATE INDEX items_code ON items(created_at DESC, id DESC) WHERE is_code = 1;
CREATE INDEX items_code_pending ON items(seq) WHERE is_code IS NULL AND ptype = 'text';
CREATE INDEX items_history_retention ON items(created_at DESC, id DESC)
    WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL;
CREATE INDEX items_expiring ON items(expires_at)
    WHERE favorite = 0 AND category IS NULL AND expires_at IS NOT NULL;
CREATE INDEX items_file_path ON items(file_path) WHERE file_path IS NOT NULL;
CREATE INDEX items_thumb_path ON items(thumb) WHERE thumb IS NOT NULL;
CREATE INDEX items_link_image_path ON items(link_image) WHERE link_image IS NOT NULL;
";

const V5: &str = "
ALTER TABLE items ADD COLUMN payload_bytes INTEGER GENERATED ALWAYS AS (
    CASE WHEN ptype = 'file' THEN
        CASE WHEN file_size < 0 THEN 9223372036854775807 ELSE coalesce(file_size, 0) END
    ELSE coalesce(length(CAST(text AS BLOB)), 0) END
) VIRTUAL;
CREATE INDEX items_history_bytes ON items(created_at DESC, id DESC, payload_bytes)
    WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL;
ALTER TABLE items ADD COLUMN thumb_bytes INTEGER;
ALTER TABLE items ADD COLUMN link_image_bytes INTEGER;
CREATE INDEX items_preview_budget ON items(created_at, id, thumb_bytes, link_image_bytes)
    WHERE thumb IS NOT NULL OR link_image IS NOT NULL;
CREATE INDEX items_preview_pending ON items(seq)
    WHERE (thumb IS NOT NULL AND thumb_bytes IS NULL)
       OR (link_image IS NOT NULL AND link_image_bytes IS NULL);
";

const V6: &str = "
ALTER TABLE items ADD COLUMN refreshed_order INTEGER;
DROP INDEX items_newest;
CREATE INDEX items_newest ON items(created_at DESC, COALESCE(refreshed_order, seq) DESC);
DROP INDEX items_dedupe;
CREATE INDEX items_dedupe ON items(
    dedupe_key, lane, category, origin_device, file_name, created_at
) WHERE dedupe_key IS NOT NULL;
CREATE INDEX items_thumb_sources ON items(seq) WHERE file_path IS NOT NULL;
";

// Keep the old column for additive migration. Artwork lives in one row per distinct
// name/image pair, so applications sharing a display name can still have separate icons.
const V7: &str = "
CREATE TABLE source_icons (
    id INTEGER PRIMARY KEY,
    app_name TEXT NOT NULL,
    png BLOB NOT NULL
);
CREATE INDEX source_icons_name ON source_icons(app_name);
ALTER TABLE items ADD COLUMN source_icon_id INTEGER REFERENCES source_icons(id);
INSERT INTO source_icons(app_name, png)
    SELECT DISTINCT app_name, app_icon FROM items
    WHERE app_name IS NOT NULL AND app_icon IS NOT NULL;
UPDATE items SET source_icon_id = (
    SELECT id FROM source_icons WHERE source_icons.app_name = items.app_name AND png = app_icon
), app_icon = NULL WHERE app_icon IS NOT NULL;
CREATE INDEX items_source_icon ON items(source_icon_id) WHERE source_icon_id IS NOT NULL;
CREATE TRIGGER source_icon_delete AFTER DELETE ON items WHEN old.source_icon_id IS NOT NULL
BEGIN
    DELETE FROM source_icons WHERE id = old.source_icon_id
        AND NOT EXISTS (SELECT 1 FROM items WHERE source_icon_id = old.source_icon_id);
END;
CREATE TRIGGER source_icon_update AFTER UPDATE OF source_icon_id ON items
WHEN old.source_icon_id IS NOT NULL AND old.source_icon_id IS NOT new.source_icon_id
BEGIN
    DELETE FROM source_icons WHERE id = old.source_icon_id
        AND NOT EXISTS (SELECT 1 FROM items WHERE source_icon_id = old.source_icon_id);
END;
";

const V8: &str = "
ALTER TABLE items ADD COLUMN app_key TEXT;
ALTER TABLE items ADD COLUMN hidden_from_history INTEGER NOT NULL DEFAULT 0;
CREATE INDEX items_app_key ON items(app_key, created_at DESC) WHERE app_key IS NOT NULL;
";

pub(crate) fn user_version(conn: &Connection) -> rusqlite::Result<i32> {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
}

/// Migrate to [`SCHEMA_VERSION`]. Returns whether the FTS5 index is available.
pub(crate) fn migrate(conn: &mut Connection) -> Result<bool> {
    migrate_to(conn, SCHEMA_VERSION)?;
    super::library_sync_schema::migrate_category_switches(conn)?;
    backfill_secret_search_titles(conn)?;
    super::cloud_sync::ensure_file_usage(conn)?;
    fts_enabled(conn).db()
}

/// Populate `search_body` with detected type label + custom title (never plaintext) for any
/// concealed secrets inserted by earlier v16 builds that left `search_body` blank.
fn backfill_secret_search_titles(conn: &mut Connection) -> Result<()> {
    use crate::kind::SEARCH_SEP;

    let has_pending: bool = conn
        .query_row(
            "SELECT 1 FROM items WHERE secret_concealed = 1 AND search_body = '' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .map_or_else(
            |e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(false),
                other => Err(other),
            },
            Ok,
        )
        .db()?;
    if !has_pending {
        return Ok(());
    }
    let tx = conn.transaction().db()?;
    let rows: Vec<(i64, Option<String>, Option<String>)> = {
        let mut st = tx
            .prepare(
                "SELECT seq, secret_kind, custom_title FROM items
                 WHERE secret_concealed = 1 AND search_body = ''",
            )
            .db()?;
        let mapped = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .db()?;
        mapped.collect::<rusqlite::Result<Vec<_>>>().db()?
    };
    {
        let mut upd = tx
            .prepare("UPDATE items SET search_body = ?1 WHERE seq = ?2")
            .db()?;
        for (seq, kind_str, custom_title) in rows {
            let label = kind_str
                .as_deref()
                .and_then(crate::secrets::SecretKind::parse)
                .map(|k| k.label())
                .unwrap_or("Secret");
            let mut parts: Vec<&str> = Vec::with_capacity(2);
            parts.push(label);
            if let Some(title) = custom_title.as_deref() {
                if !title.trim().is_empty() {
                    parts.push(title);
                }
            }
            let body = parts.join(&SEARCH_SEP.to_string()).to_lowercase();
            upd.execute(rusqlite::params![body, seq]).db()?;
        }
    }
    tx.commit().db()?;
    Ok(())
}

/// Additive covering and ordered indexes for paged shelf queries and counts.
/// Created idempotently without bumping `SCHEMA_VERSION` so older builds remain compatible.
pub(crate) fn ensure_shelf_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS items_lane_newest
            ON items(lane, created_at DESC, COALESCE(refreshed_order, seq) DESC, grain_dictation_id);
         CREATE INDEX IF NOT EXISTS items_lane_kind_newest
            ON items(lane, kind, created_at DESC, COALESCE(refreshed_order, seq) DESC, grain_dictation_id);
         CREATE INDEX IF NOT EXISTS items_cat_newest
            ON items(category, created_at DESC, COALESCE(refreshed_order, seq) DESC)
            WHERE category IS NOT NULL;
         CREATE INDEX IF NOT EXISTS items_fav_newest
            ON items(created_at DESC, COALESCE(refreshed_order, seq) DESC)
            WHERE favorite = 1;
         CREATE INDEX IF NOT EXISTS items_counts_cover
            ON items(lane, grain_dictation_id, favorite, category, kind, is_code);
         CREATE INDEX IF NOT EXISTS items_app_name
            ON items(app_name COLLATE NOCASE, created_at DESC)
            WHERE app_name IS NOT NULL;
         CREATE INDEX IF NOT EXISTS items_search_prefix
            ON items(
                lane,
                created_at DESC,
                COALESCE(refreshed_order, seq) DESC,
                kind,
                is_code,
                substr(CAST(search_body AS BLOB), 1, 128),
                length(CAST(search_body AS BLOB))
            );",
    )
    .db()
}

/// Migrate up to `target` (tests use this to build old-version databases).
pub(crate) fn migrate_to(conn: &mut Connection, target: i32) -> Result<()> {
    let current = user_version(conn).db()?;
    if current > SCHEMA_VERSION {
        return Err(ShelfError::storage(
            StorageHealthKind::NewerSchema,
            format!(
                "shelf database schema version {current} is newer than this Cloudwind supports \
                 ({SCHEMA_VERSION}); update Cloudwind"
            ),
        ));
    }
    for step in (current + 1)..=target {
        let tx = conn.transaction().db()?;
        apply(step, &tx)?;
        tx.pragma_update(None, "user_version", step).db()?;
        tx.commit().db()?;
    }
    Ok(())
}

fn apply(step: i32, tx: &Transaction<'_>) -> Result<()> {
    match step {
        1 => tx.execute_batch(V1).db()?,
        2 => {
            tx.execute_batch(V2).db()?;
            // FTS5 is optional: if this SQLite was built without it, fall back to instr().
            tx.execute_batch("SAVEPOINT shelf_fts").db()?;
            let fts = tx.execute_batch(V2_FTS).is_ok();
            if !fts {
                tx.execute_batch("ROLLBACK TO shelf_fts").db()?;
            }
            tx.execute_batch("RELEASE shelf_fts").db()?;
            set_meta(tx, META_FTS, if fts { "1" } else { "0" }).db()?;
        }
        // v3: shared-category sync (rev counter, tombstones, triggers); see `super::sync`.
        3 => super::sync::migrate_v3(tx).db()?,
        4 => tx.execute_batch(V4).db()?,
        5 => tx.execute_batch(V5).db()?,
        // v6: capture refresh ordering, lane/collection-scoped dedupe, thumbnail sources (WP-C2).
        6 => tx.execute_batch(V6).db()?,
        7 => tx.execute_batch(V7).db()?,
        8 => tx.execute_batch(V8).db()?,
        9 => backfill_color_search(tx)?,
        10 => {
            tx.execute_batch(
                "ALTER TABLE items ADD COLUMN link_image_kind INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE items ADD COLUMN link_description TEXT;",
            ).db()?;
            super::sync::sync_link_metadata(tx).db()?;
        }
        11 => tx.execute_batch(
            "ALTER TABLE items ADD COLUMN grain_dictation_id TEXT;
             CREATE TABLE recent_grain_dictations (
                 id TEXT PRIMARY KEY NOT NULL,
                 captured_at INTEGER NOT NULL
             ) WITHOUT ROWID;",
        ).db()?,
        12 => tx.execute_batch(
            "ALTER TABLE items ADD COLUMN saved_from TEXT;
             CREATE INDEX items_saved_from ON items(saved_from) WHERE saved_from IS NOT NULL;
             DROP INDEX items_history_retention;
             CREATE INDEX items_history_retention ON items(created_at DESC, id DESC)
                 WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL AND saved_from IS NULL;
             DROP INDEX items_history_bytes;
             CREATE INDEX items_history_bytes ON items(created_at DESC, id DESC, payload_bytes)
                 WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL AND saved_from IS NULL;",
        ).db()?,
        13 => tx.execute_batch(
            "CREATE TABLE quick_send_exports (
                 item_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE
             ) WITHOUT ROWID;",
        ).db()?,
        14 => tx.execute_batch(
            "CREATE TABLE item_formats (
                 item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                 format  TEXT NOT NULL,
                 data    BLOB NOT NULL,
                 PRIMARY KEY (item_id, format)
             ) WITHOUT ROWID;
             ALTER TABLE items ADD COLUMN has_rich INTEGER NOT NULL DEFAULT 0;",
        ).db()?,
        15 => {
            tx.execute_batch("ALTER TABLE items ADD COLUMN custom_title TEXT;").db()?;
            super::sync::sync_custom_title(tx).db()?;
        }
        16 => {
            tx.execute_batch(
                "ALTER TABLE items ADD COLUMN secret_kind TEXT;
                 ALTER TABLE items ADD COLUMN secret_concealed INTEGER NOT NULL DEFAULT 0;
                 CREATE TABLE item_secrets (
                     item_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
                     sealed  BLOB NOT NULL
                 ) WITHOUT ROWID;
                 CREATE INDEX items_secret_expiring ON items(expires_at)
                     WHERE secret_concealed = 1 AND expires_at IS NOT NULL;",
            )
            .db()?;
            super::sync::sync_exclude_secrets(tx).db()?;
        }
        17 => {
            tx.execute_batch(
                "ALTER TABLE items ADD COLUMN link_favicon TEXT;
                 ALTER TABLE items ADD COLUMN last_used_at INTEGER;",
            )
            .db()?;
            backfill_color_search(tx)?;
        }
        18 => {
            tx.execute_batch(
                "CREATE TABLE item_categories (
                     item_id     TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                     category_id TEXT NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
                     PRIMARY KEY (item_id, category_id)
                 ) WITHOUT ROWID;
                 CREATE INDEX item_categories_by_cat ON item_categories(category_id, item_id);
                 INSERT OR IGNORE INTO item_categories (item_id, category_id)
                 SELECT id, category FROM items WHERE category IS NOT NULL;",
            )
            .db()?;
        }
        19 => {
            tx.execute_batch(
                "ALTER TABLE item_categories ADD COLUMN added_at INTEGER NOT NULL DEFAULT 0;
                 UPDATE item_categories
                 SET added_at = COALESCE((SELECT created_at * 1000 FROM items WHERE items.id = item_categories.item_id), 0);
                 CREATE INDEX item_categories_order ON item_categories(category_id, added_at DESC, item_id DESC);
                 ALTER TABLE items ADD COLUMN starred_at INTEGER;
                 UPDATE items SET starred_at = created_at * 1000 WHERE favorite = 1;",
            )
            .db()?;
        }
        20 => super::peer_feed::migrate(tx).db()?,
        21 => super::library_sync_schema::migrate(tx)?,
        22 => super::cloud_sync::migrate_v22(tx)?,
        23 => super::cloud_sync::migrate_v23(tx)?,
        24 => super::library_sync::migrate_pending_files(tx)?,
        25 => super::cloud_sync::migrate_v25(tx)?,
        26 => {
            super::library_sync_schema::migrate_clock(tx)?;
            super::cloud_sync::migrate_dirty_triggers(tx)?;
        }
        27 => {
            // Files used to keep the icon Explorer draws for their type as their picture. The
            // interface draws its own; the orphan sweep removes the pictures.
            tx.execute_batch(
                "UPDATE items SET thumb = NULL, thumb_bytes = NULL
                 WHERE kind = 'file' AND thumb IS NOT NULL;",
            )
            .db()?;
        }
        28 => super::locked::migrate(tx)?,
        29 => super::cloud_sync::migrate_own_coverage(tx)?,
        _ => {
            return Err(ShelfError::Other(anyhow::anyhow!(
                "unknown shelf schema step {step}"
            )))
        }
    }
    Ok(())
}

fn backfill_color_search(tx: &Transaction<'_>) -> Result<()> {
    use crate::kind::{color_search_terms, SEARCH_SEP};

    let mut select = tx
        .prepare(
            "SELECT seq, text FROM items
         WHERE seq > ?1 AND kind = 'color' AND ptype = 'hex' AND text IS NOT NULL
         ORDER BY seq LIMIT 128",
        )
        .db()?;
    let mut update = tx
        .prepare("UPDATE items SET search_body = search_body || ?1 || ?2 WHERE seq = ?3")
        .db()?;
    let mut after = i64::MIN;
    loop {
        let batch = select
            .query_map([after], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        if batch.is_empty() {
            break;
        }
        for (seq, value) in batch {
            if let Some(terms) = color_search_terms(&value) {
                update
                    .execute(rusqlite::params![SEARCH_SEP.to_string(), terms, seq])
                    .db()?;
            }
            after = seq;
        }
    }
    Ok(())
}

pub(crate) fn fts_enabled(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(get_meta(conn, META_FTS)?.as_deref() == Some("1"))
}

pub(crate) fn get_meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}
