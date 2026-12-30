use super::{now_ms_db, sync, DbResult};
use crate::Result;
use rusqlite::{Connection, Transaction};

pub(super) const NOW: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
/// Set by `tick` at the start of every local change.
const STAMP: &str = "(SELECT stamp FROM library_state)";
const REV: &str = "(SELECT rev FROM library_state)";
pub(super) const CATEGORY: i64 = 0;
pub(super) const ITEM: i64 = 1;
/// A collection whose "Sync with your devices" was turned back on and that still waits for the
/// other devices to be read again before it is restamped. Local only (empty stamp).
pub(super) const RESHARE: &str = "local:reshare";
/// An All item created while All was private and never made eligible through All.
pub(super) const PRIVATE_ALL_CAPTURE: &str = "local:private_all_capture";
/// The `all` stamp an item had when the private collection that was its last place was deleted.
/// It is in All again on this device, although nobody tells the others.
pub(super) const ALL_KEPT: &str = "local:all_kept";
/// Restamp anyway after this long, so an unreachable device cannot hold a re-share back.
const RESHARE_WAIT_MS: i64 = 120_000;

const TABLES: &str = "
ALTER TABLE categories ADD COLUMN sync_uid TEXT;
CREATE UNIQUE INDEX categories_sync_uid ON categories(sync_uid);
CREATE INDEX categories_library_name ON categories(lower(trim(name))) WHERE shared = 1;
CREATE INDEX categories_library_unicode ON categories(name, sync_uid)
    WHERE shared = 1 AND name GLOB '*[^ -~]*';
CREATE TABLE library_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    epoch TEXT NOT NULL,
    rev INTEGER NOT NULL DEFAULT 0,
    millis INTEGER NOT NULL DEFAULT 0,
    counter INTEGER NOT NULL DEFAULT 0,
    device TEXT NOT NULL,
    replica TEXT NOT NULL,
    applying INTEGER NOT NULL DEFAULT 0,
    stamp TEXT NOT NULL DEFAULT ''
);
INSERT INTO library_state(id, epoch, device, replica)
VALUES (1, lower(hex(randomblob(8))), lower(hex(randomblob(8))), lower(hex(randomblob(16))));
CREATE TABLE library_sessions (
    epoch TEXT PRIMARY KEY,
    started_rev INTEGER NOT NULL,
    ended_rev INTEGER,
    ended_at INTEGER
) WITHOUT ROWID;
INSERT INTO library_sessions(epoch, started_rev) SELECT epoch, rev FROM library_state;
CREATE TABLE library_objects (
    kind INTEGER NOT NULL,
    uid TEXT NOT NULL,
    rev INTEGER NOT NULL,
    removed_at INTEGER,
    PRIMARY KEY (kind, uid)
) WITHOUT ROWID;
CREATE INDEX library_revisions ON library_objects(kind, rev);
CREATE INDEX library_removed ON library_objects(removed_at) WHERE removed_at IS NOT NULL;
CREATE TABLE library_fields (
    kind INTEGER NOT NULL,
    uid TEXT NOT NULL,
    field TEXT NOT NULL,
    value TEXT NOT NULL,
    stamp TEXT NOT NULL,
    PRIMARY KEY (kind, uid, field),
    FOREIGN KEY (kind, uid) REFERENCES library_objects(kind, uid) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX library_memberships ON library_fields(field, value, uid) WHERE kind = 1;
CREATE TABLE library_aliases (
    kind INTEGER NOT NULL,
    alias TEXT NOT NULL,
    uid TEXT NOT NULL,
    PRIMARY KEY (kind, alias),
    FOREIGN KEY (kind, uid) REFERENCES library_objects(kind, uid) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX library_aliases_target ON library_aliases(kind, uid);
CREATE TABLE library_keys (
    kind INTEGER NOT NULL,
    key TEXT NOT NULL,
    uid TEXT NOT NULL,
    PRIMARY KEY (kind, key, uid),
    FOREIGN KEY (kind, uid) REFERENCES library_objects(kind, uid) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX library_keys_target ON library_keys(kind, uid);
CREATE TABLE library_source (
    peer TEXT PRIMARY KEY,
    cursor TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE library_sent (
    peer TEXT PRIMARY KEY,
    cursor TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE library_pending (
    peer TEXT NOT NULL,
    uid TEXT NOT NULL,
    PRIMARY KEY (peer, uid)
) WITHOUT ROWID;
CREATE INDEX library_pending_uid ON library_pending(uid);
";

/// Start a local change of one object: advance the revision and the clock, and choose the stamp.
/// The stamp normally is the clock, but always passes every stamp the object already has, so a
/// device whose clock ran far ahead cannot make the object uneditable or undeletable. The clock
/// itself is not moved forward by that.
fn tick(kind: impl std::fmt::Display, uid: &str) -> String {
    let now = format!(
        "({NOW} + COALESCE((SELECT CAST(value AS INTEGER) FROM meta
                           WHERE key = 'library_clock_offset'), 0))"
    );
    format!(
        "UPDATE library_state SET rev = rev + 1,
          millis = MAX({now}, millis + (counter = 65535)),
          counter = CASE WHEN {now} > millis OR counter = 65535 THEN 0 ELSE counter + 1 END;
         UPDATE library_state SET stamp = max(printf('%012x-%04x-%s', millis, counter, device), coalesce((
            SELECT printf('%012x-%04x-%s', next >> 16, next & 65535, device) FROM (
              SELECT ((('0x' || substr(last, 1, 12)) ->> '$') << 16)
                  + (('0x' || substr(last, 14, 4)) ->> '$') + 1 AS next
              FROM (SELECT max(stamp) AS last FROM library_fields
                    WHERE kind = {kind} AND uid = {uid}) WHERE last != '')), ''));"
    )
}

fn touch(kind: impl std::fmt::Display, uid: &str) -> String {
    format!(
        "INSERT INTO library_objects(kind, uid, rev) VALUES ({kind}, {uid}, {REV})
             ON CONFLICT(kind, uid) DO UPDATE SET rev = excluded.rev;"
    )
}

fn field(
    kind: impl std::fmt::Display,
    uid: &str,
    name: &str,
    value: &str,
    when: &str,
) -> String {
    format!("INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT {kind}, {uid}, {name}, {value}, {STAMP} WHERE {when}
             ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value, stamp = excluded.stamp;")
}

/// Steps many triggers share. SQLite keeps every trigger parsed in memory for as long as the
/// database is open, so each step exists once, as an INSTEAD OF trigger of a view, and the
/// triggers insert into the view. The views are never read, except for `library_content`.
fn steps() -> String {
    let content = content("i", &formats("i.id"));
    let tick = tick("new.kind", "new.uid");
    let touch = touch("new.kind", "new.uid");
    let set = field("new.kind", "new.uid", "new.field", "new.value", "1");
    let capture = capture_member("new.uid", "new.item", "new.place", "new.keyed");
    format!(
        "DROP VIEW IF EXISTS library_tick;
         DROP VIEW IF EXISTS library_edit;
         DROP VIEW IF EXISTS library_set;
         DROP VIEW IF EXISTS library_capture;
         DROP VIEW IF EXISTS library_content;
         CREATE VIEW library_content AS SELECT i.id AS id, {content} AS value FROM items i;
         CREATE VIEW library_tick AS SELECT NULL AS kind, NULL AS uid;
         CREATE VIEW library_edit AS SELECT NULL AS kind, NULL AS uid;
         CREATE VIEW library_set AS SELECT NULL AS kind, NULL AS uid, NULL AS field, NULL AS value;
         CREATE VIEW library_capture AS SELECT NULL AS uid, NULL AS item, NULL AS place, NULL AS keyed;
         CREATE TRIGGER library_tick_step INSTEAD OF INSERT ON library_tick BEGIN {tick} END;
         CREATE TRIGGER library_edit_step INSTEAD OF INSERT ON library_edit BEGIN
             INSERT INTO library_tick VALUES (new.kind, new.uid); {touch}
         END;
         CREATE TRIGGER library_set_step INSTEAD OF INSERT ON library_set BEGIN {set} END;
         CREATE TRIGGER library_capture_step INSTEAD OF INSERT ON library_capture BEGIN {capture} END;"
    )
}

/// [`tick`] inside a trigger.
fn tick_step(kind: i64, uid: &str) -> String {
    format!("INSERT INTO library_tick VALUES ({kind}, {uid});")
}

/// [`tick`] and [`touch`] inside a trigger.
fn edit_step(kind: i64, uid: &str) -> String {
    format!("INSERT INTO library_edit VALUES ({kind}, {uid});")
}

/// [`field`] inside a trigger.
fn set_step(kind: i64, uid: &str, name: &str, value: &str, when: &str) -> String {
    format!("INSERT INTO library_set SELECT {kind}, {uid}, {name}, {value} WHERE {when};")
}

/// [`capture_member`] inside a trigger.
fn capture_step(uid: &str, item: &str, place: &str, keyed: &str) -> String {
    format!("INSERT INTO library_capture VALUES ({uid}, {item}, {place}, {keyed});")
}

const CAT_UID: &str = "(SELECT sync_uid FROM categories WHERE id = new.id)";
const ITEM_UID: &str = "(SELECT sync_uid FROM items WHERE id = new.item_id)";
/// A secret that is still in the form only this computer can read, and so never leaves it.
fn unsynced(row: &str) -> String {
    format!("({row}.secret_concealed != 0 AND {row}.sealed = 0)")
}

/// Items that are or were in a shared collection. Edits of the latter are recorded with their
/// time, but the values stay on this device until the item is in a shared collection again.
const KNOWN: &str = "EXISTS (SELECT 1 FROM library_objects WHERE kind = 1 AND uid = new.sync_uid)";
const LOCAL: &str = "(SELECT applying = 0 FROM library_state)";
const CATEGORY_VALUES: [(&str, &str); 3] = [
    ("name", "new.name"),
    ("color", "new.color"),
    ("order", "new.position"),
];

fn category_fields(initial: bool) -> String {
    CATEGORY_VALUES
        .into_iter()
        .map(|(name, value)| {
            let when = if initial {
                "1".to_owned()
            } else {
                format!(
                    "old.shared = 0 OR old.{} IS NOT {value}",
                    value.trim_start_matches("new.")
                )
            };
            set_step(
                CATEGORY,
                CAT_UID,
                &format!("'{name}'"),
                &format!("json_quote({value})"),
                &when,
            )
        })
        .collect()
}

fn content(row: &str, formats: &str) -> String {
    format!(
        "json_object('kind', CASE WHEN {row}.sealed THEN 'locked' WHEN {row}.kind = 'video' THEN 'file' ELSE {row}.kind END,
             'text', {row}.text, 'name', iif({row}.sealed, NULL, {row}.file_name), 'size', {row}.file_size,
             'mime', iif({row}.sealed, NULL, {row}.mime), 'sha256', {row}.sha256,
             'secret', iif({row}.sealed, {row}.secret_kind, NULL), 'formats', json({formats}))"
    )
}

fn formats(id: &str) -> String {
    format!("(SELECT json_group_object(format, lower(hex(data))) FROM item_formats WHERE item_id = {id}
              AND (SELECT coalesce(sum(length(data)), 0) FROM item_formats WHERE item_id = {id}) <= 1048576)")
}

fn capture_member(uid: &str, item: &str, cat: &str, added: &str) -> String {
    // Only missing fields: they are complete from the first share on, also while the item is only
    // in History. Writing one again here would give a possibly outdated value a new time.
    let mut sql = format!(
        "INSERT INTO library_fields(kind, uid, field, value, stamp)
            SELECT 1, {uid}, f.column1, CASE f.column1
                WHEN 'content' THEN (SELECT value FROM library_content WHERE id = i.id)
                WHEN 'title' THEN json_quote(i.custom_title)
                WHEN 'favorite' THEN CASE i.favorite WHEN 1 THEN 'true' ELSE 'false' END
                WHEN 'origin' THEN json_quote(i.origin_device)
                WHEN 'app' THEN json_quote(i.app_name)
                ELSE json_quote(i.created_at * 1000) END, {STAMP}
            FROM (VALUES ('content'), ('title'), ('favorite'), ('origin'), ('app'), ('created')) f, items i
            WHERE i.id = {item} AND NOT EXISTS (
                SELECT 1 FROM library_fields WHERE kind = 1 AND uid = {uid} AND field = f.column1);"
    );
    sql.push_str(&field(ITEM, uid, "'withdrawn'", "'false'",
        &format!("(SELECT value FROM library_fields WHERE kind = 1 AND uid = {uid} AND field = 'withdrawn') IS 'true'")));
    sql.push_str(&field(ITEM, uid, "'deleted'", "'false'",
        &format!("NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = {uid} AND field = 'deleted')")));
    sql.push_str(&field(ITEM, uid, cat, "'true'", "1"));
    sql.push_str(&format!("INSERT OR IGNORE INTO library_keys(kind, key, uid)
        SELECT 1, {cat} || '/' || CASE i.kind WHEN 'video' THEN 'file' ELSE i.kind END || '/' || i.dedupe_key, {uid} FROM items i WHERE i.id = {item}
            AND i.dedupe_key IS NOT NULL AND {added} ON CONFLICT DO NOTHING;"));
    sql
}

fn triggers() -> String {
    let cat_start = edit_step(CATEGORY, CAT_UID);
    let cat_gone = tick_step(CATEGORY, "old.sync_uid");
    let item_start = edit_step(ITEM, "new.sync_uid");
    let item_gone = tick_step(ITEM, "old.sync_uid");
    let member_gone = tick_step(ITEM, "(SELECT sync_uid FROM items WHERE id = old.item_id)");
    let cat_init = category_fields(true);
    let cat_edit = category_fields(false);
    let cat_owner = set_step(
        CATEGORY,
        CAT_UID,
        "'owner:' || (SELECT replica FROM library_state)",
        &format!("json_quote({CAT_UID})"),
        "1",
    );
    let cat_live = set_step(CATEGORY, CAT_UID, "'deleted'", "'false'",
        &format!("NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 0 AND uid = {CAT_UID} AND field = 'deleted')"));
    let new_cat = "(SELECT sync_uid FROM categories WHERE id = new.category_id)";
    let make_member = capture_step(ITEM_UID, "new.item_id", new_cat, "1");
    let content_columns = "kind, ptype, text, file_name, file_size, mime, sha256, sealed, secret_kind";
    let (old_unsynced, new_unsynced) = (unsynced("old"), unsynced("new"));
    let content_changed = content_columns
        .split(", ")
        .map(|col| format!("old.{col} IS NOT new.{col}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let (items_unsynced, item_unsynced) = (unsynced("items"), unsynced("i"));
    let all_member = capture_step("new.sync_uid", "new.id", "'all'", "0");
    let all_remove = set_step(ITEM, "new.sync_uid", "'all'", "'false'", "1");
    let local_capture = "EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = new.sync_uid AND field = 'local:private')";
    let sendable = |row: &str| {
        format!("({row}.sealed != 0 OR ({row}.secret_kind IS NULL AND {row}.secret_concealed = 0))")
    };
    let (old_sendable, new_sendable) = (sendable("old"), sendable("new"));
    let eligible = format!("new.lane = 'clipboard' AND {new_sendable} AND new.grain_dictation_id IS NULL AND new.desktop_peer = 0 AND new.sync_uid IS NOT NULL");
    let all_init = format!("{item_start} {all_member}");
    let item_content = set_step(
        ITEM,
        "new.sync_uid",
        "'content'",
        "(SELECT value FROM library_content WHERE id = new.id)",
        &format!("{old_unsynced} OR {content_changed}"),
    );
    let title = set_step(
        ITEM,
        "new.sync_uid",
        "'title'",
        "json_quote(new.custom_title)",
        &format!("{old_unsynced} OR old.custom_title IS NOT new.custom_title"),
    );
    let favorite = set_step(
        ITEM,
        "new.sync_uid",
        "'favorite'",
        "CASE new.favorite WHEN 1 THEN 'true' ELSE 'false' END",
        &format!("{old_unsynced} OR old.favorite IS NOT new.favorite"),
    );
    let unprotect = set_step(
        ITEM,
        "new.sync_uid",
        "'withdrawn'",
        "'false'",
        &old_unsynced,
    );
    let withdraw = set_step(ITEM, "new.sync_uid", "'withdrawn'", "'true'", "1");
    let remove_member = set_step(
        ITEM,
        "(SELECT sync_uid FROM items WHERE id = old.item_id)",
        "(SELECT sync_uid FROM categories WHERE id = old.category_id)",
        "'false'",
        "1",
    );
    let cat_delete = set_step(CATEGORY, "old.sync_uid", "'deleted'", "'true'", "1");
    let item_delete = set_step(ITEM, "old.sync_uid", "'deleted'", "'true'", "1");
    let restore_origin = set_step(
        ITEM,
        "new.sync_uid",
        "'origin'",
        "json_quote(new.origin_device)",
        &old_unsynced,
    );
    let restore_app = set_step(
        ITEM,
        "new.sync_uid",
        "'app'",
        "json_quote(new.app_name)",
        &format!("{old_unsynced} OR (old.sealed != 0 AND (new.sealed = 0 OR old.app_name IS NOT new.app_name))"),
    );
    let restore_created = set_step(
        ITEM,
        "new.sync_uid",
        "'created'",
        "json_quote(new.created_at * 1000)",
        &old_unsynced,
    );
    let mut sql = steps();
    sql.push_str(&format!("
CREATE TRIGGER library_cat_ai AFTER INSERT ON categories WHEN {LOCAL} BEGIN
    UPDATE categories SET sync_uid = lower(hex(randomblob(16))) WHERE id = new.id AND sync_uid IS NULL;
    {cat_start} {cat_init} {cat_owner} {cat_live}
END;
CREATE TRIGGER library_cat_au AFTER UPDATE OF name, color, position, shared ON categories
WHEN {LOCAL} AND new.shared = 1 AND ((old.shared = 0 AND NOT EXISTS (SELECT 1 FROM library_fields
         WHERE kind = 0 AND uid = new.sync_uid AND field = '{RESHARE}'))
     OR (old.shared = 1 AND (old.name IS NOT new.name
         OR old.color IS NOT new.color OR old.position IS NOT new.position)))
BEGIN
    {cat_start} {cat_edit} {cat_live}
    UPDATE library_objects SET rev = {REV} WHERE kind = 1 AND old.shared = 0 AND uid IN
        (SELECT i.sync_uid FROM items i JOIN item_categories ic ON ic.item_id = i.id WHERE ic.category_id = new.id
         UNION SELECT uid FROM library_fields WHERE kind = 1 AND field = new.sync_uid);
    INSERT INTO item_categories(item_id, category_id, added_at)
        SELECT item_id, category_id, added_at FROM item_categories WHERE category_id = new.id AND old.shared = 0
        AND true ON CONFLICT(item_id, category_id) DO UPDATE SET added_at = excluded.added_at;
END;
CREATE TRIGGER library_cat_bd BEFORE DELETE ON categories
WHEN {LOCAL} AND old.shared = 1 BEGIN
    {cat_gone} {cat_delete}
    UPDATE library_objects SET rev = {REV}, removed_at = {NOW} WHERE kind = 0 AND uid = old.sync_uid;
END;
CREATE TRIGGER library_item_bd BEFORE DELETE ON items
WHEN {LOCAL} AND NOT {old_unsynced}
AND (old.lane = 'clipboard' OR EXISTS (SELECT 1 FROM item_categories WHERE item_id = old.id))
AND EXISTS (SELECT 1 FROM library_objects WHERE kind = 1 AND uid = old.sync_uid)
BEGIN
    {item_gone} {item_delete}
    UPDATE library_objects SET rev = {REV}, removed_at = {NOW} WHERE kind = 1 AND uid = old.sync_uid;
END;
CREATE TRIGGER library_item_local_ad AFTER DELETE ON items
WHEN EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = old.sync_uid AND field = 'local:private')
BEGIN
    DELETE FROM library_objects WHERE kind = 1 AND uid = old.sync_uid;
END;
CREATE TRIGGER library_item_all_ai AFTER INSERT ON items
WHEN {LOCAL} AND {eligible} AND new.hidden_from_history = 0
BEGIN
    {all_init}
END;
CREATE TRIGGER library_item_all_add AFTER UPDATE OF hidden_from_history, secret_kind, secret_concealed, sealed ON items
WHEN {LOCAL} AND {eligible} AND new.hidden_from_history = 0 AND NOT {local_capture}
AND (old.hidden_from_history != 0 OR NOT {old_sendable}
     OR NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = new.sync_uid AND field = 'all'))
BEGIN
    {all_init}
END;
CREATE TRIGGER library_item_all_remove AFTER UPDATE OF hidden_from_history ON items
WHEN {LOCAL} AND new.hidden_from_history != 0 AND old.hidden_from_history = 0
AND EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = new.sync_uid AND field = 'content')
AND NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = new.sync_uid AND field = 'all' AND value = 'false')
AND NOT {local_capture}
BEGIN
    {item_start} {all_remove}
END;
CREATE TRIGGER library_item_au AFTER UPDATE OF {content_columns}, custom_title, favorite, secret_concealed ON items
WHEN {LOCAL} AND NOT {new_unsynced} AND {KNOWN} AND NOT {local_capture} AND
    ({old_unsynced} OR old.custom_title IS NOT new.custom_title
     OR old.favorite IS NOT new.favorite OR {content_changed})
BEGIN
    {item_start} {item_content} {title} {favorite} {unprotect} {restore_origin} {restore_app} {restore_created}
    UPDATE library_objects SET removed_at = NULL WHERE kind = 1 AND uid = new.sync_uid;
END;
CREATE TRIGGER library_item_withdraw AFTER UPDATE OF secret_concealed ON items
WHEN {LOCAL} AND {new_unsynced} AND old.secret_concealed = 0
AND EXISTS (SELECT 1 FROM library_objects WHERE kind = 1 AND uid = new.sync_uid)
BEGIN
    {item_start} {withdraw}
    DELETE FROM library_fields WHERE kind = 1 AND uid = new.sync_uid AND field IN ('content', 'title', 'favorite', 'origin', 'app', 'created');
    DELETE FROM library_keys WHERE kind = 1 AND uid = new.sync_uid;
END;
CREATE TRIGGER library_member_ad AFTER DELETE ON item_categories
WHEN {LOCAL} AND EXISTS (SELECT 1 FROM categories WHERE id = old.category_id)
AND EXISTS (SELECT 1 FROM items JOIN library_objects o ON o.uid = items.sync_uid AND o.kind = 1
            WHERE items.id = old.item_id AND o.removed_at IS NULL AND NOT {items_unsynced})
BEGIN
    {member_gone}
    UPDATE library_objects SET rev = {REV} WHERE kind = 1 AND uid = (SELECT sync_uid FROM items WHERE id = old.item_id);
    {remove_member}
END;"));
    for (suffix, operation) in [("ai", "INSERT"), ("au", "UPDATE OF added_at")] {
        sql.push_str(&format!(
            "
CREATE TRIGGER library_member_{suffix} AFTER {operation} ON item_categories
WHEN {LOCAL} AND EXISTS (SELECT 1 FROM categories WHERE id = new.category_id AND shared = 1)
AND EXISTS (SELECT 1 FROM items i WHERE i.id = new.item_id AND NOT {item_unsynced}
    AND NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1 AND uid = i.sync_uid AND field = 'local:private'))
BEGIN
    {}
    {make_member}
END;",
            edit_step(ITEM, ITEM_UID)
        ));
    }
    for (suffix, operation, row) in [
        ("ai", "INSERT", "new"),
        ("ad", "DELETE", "old"),
        ("au", "UPDATE OF data", "new"),
    ] {
        let id = format!("{row}.item_id");
        let uid = format!("(SELECT sync_uid FROM items WHERE id = {id})");
        sql.push_str(&format!(
            "
CREATE TRIGGER library_format_{suffix} AFTER {operation} ON item_formats
WHEN {LOCAL} AND EXISTS (
    SELECT 1 FROM items i JOIN library_objects o ON o.kind = 1 AND o.uid = i.sync_uid
    WHERE i.id = {id} AND NOT {item_unsynced})
BEGIN
    {}
    INSERT INTO library_fields(kind, uid, field, value, stamp)
    SELECT 1, {uid}, 'content', value, {STAMP} FROM library_content WHERE id = {id}
    ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value, stamp = excluded.stamp
    WHERE value IS NOT excluded.value;
END;",
            edit_step(ITEM, &uid)
        ));
    }
    sql
}

/// The triggers read this column, so it has to be there from the first of them on.
pub(super) fn ensure_sealed(conn: &Connection) -> Result<()> {
    let there: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('items') WHERE name = 'sealed')",
            [],
            |r| r.get(0),
        )
        .db()?;
    if !there {
        conn.execute_batch("ALTER TABLE items ADD COLUMN sealed INTEGER NOT NULL DEFAULT 0;")
            .db()?;
    }
    Ok(())
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    ensure_sealed(tx)?;
    tx.execute_batch(TABLES).db()?;
    // Use the same triggers for migration and normal operation. Seed each collection once,
    // then backfill every membership including secondary ones.
    tx.execute_batch(&triggers()).db()?;
    tx.execute_batch("UPDATE categories SET sync_uid = lower(hex(randomblob(16)));")
        .db()?;
    tx.execute_batch(&format!(
        "{} INSERT INTO library_objects(kind, uid, rev) SELECT 0, sync_uid, {REV} FROM categories;
         INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT 0, sync_uid, 'name', json_quote(name), {STAMP} FROM categories
             UNION ALL SELECT 0, sync_uid, 'order', json_quote(position), {STAMP} FROM categories
             UNION ALL SELECT 0, sync_uid, 'color', json_quote(color), {STAMP} FROM categories
             UNION ALL SELECT 0, sync_uid, 'deleted', 'false', {STAMP} FROM categories
             UNION ALL SELECT 0, sync_uid, 'owner:' || (SELECT replica FROM library_state), json_quote(sync_uid), {STAMP}
                 FROM categories;
         UPDATE item_categories SET added_at = added_at;",
        tick(CATEGORY, "NULL")
    )).db()?;
    sync::multi_category_triggers(tx).db()
}

pub(super) fn migrate_clock(tx: &Transaction<'_>) -> Result<()> {
    ensure_sealed(tx)?;
    let mut query = tx
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type = 'trigger' AND
         (name GLOB 'library_cat_*' OR name GLOB 'library_item_*'
          OR name GLOB 'library_member_*' OR name GLOB 'library_format_*')",
        )
        .db()?;
    let names = query
        .query_map([], |row| row.get::<_, String>(0))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    drop(query);
    for name in names {
        tx.execute_batch(&format!("DROP TRIGGER \"{}\";", name.replace('"', "\"\"")))
            .db()?;
    }
    tx.execute_batch(&triggers()).db()
}

// The replicated field uses the existing field table. Keep this migration additive
// so a v26 build can still open the same database.
pub(super) fn migrate_category_switches(conn: &mut Connection) -> Result<()> {
    const MIGRATION: &str = "collection_switches_v1";
    if super::schema::get_meta(conn, MIGRATION).db()?.is_none() {
        migrate_category_switches_v1(conn, MIGRATION)?;
    }
    // Record removals and deletes in private collections, and wait for a re-read before a
    // re-share restamps. Only the library triggers change.
    const TRIGGERS: &str = "collection_switches_v2";
    if super::schema::get_meta(conn, TRIGGERS).db()?.is_none() {
        let tx = conn.transaction().db()?;
        migrate_clock(&tx)?;
        super::schema::set_meta(&tx, TRIGGERS, "1").db()?;
        tx.commit().db()?;
    }
    const ALL: &str = "library_all_v2";
    if super::schema::get_meta(conn, ALL).db()?.is_none() {
        let tx = conn.transaction().db()?;
        migrate_clock(&tx)?;
        tx.execute_batch(
            "UPDATE items SET hidden_from_history = 0 WHERE lane = 'clipboard'
             AND hidden_from_history = 0 AND secret_kind IS NULL AND secret_concealed = 0
             AND grain_dictation_id IS NULL AND desktop_peer = 0;",
        )
        .db()?;
        super::schema::set_meta(&tx, ALL, "1").db()?;
        tx.commit().db()?;
    }
    const EXTRAS: &str = "library_extras_v1";
    if super::schema::get_meta(conn, EXTRAS).db()?.is_none() {
        let tx = conn.transaction().db()?;
        settle_extras(&tx)?;
        super::schema::set_meta(&tx, EXTRAS, "1").db()?;
        tx.commit().db()?;
    }
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS library_all_first_private AFTER INSERT ON library_fields
         WHEN {LOCAL} AND new.kind = 1 AND new.field = 'all' AND new.value = 'true'
              AND EXISTS (SELECT 1 FROM meta WHERE key = 'library_all_private')
         BEGIN
             INSERT OR IGNORE INTO library_fields(kind, uid, field, value, stamp)
                 VALUES (1, new.uid, '{PRIVATE_ALL_CAPTURE}', 'true', '');
         END;
         CREATE TRIGGER IF NOT EXISTS library_all_now_shared AFTER UPDATE ON library_fields
         WHEN {LOCAL} AND new.kind = 1 AND new.field = 'all' AND new.value = 'true'
              AND NOT EXISTS (SELECT 1 FROM meta WHERE key = 'library_all_private')
         BEGIN
             DELETE FROM library_fields WHERE kind = 1 AND uid = new.uid
                 AND field = '{PRIVATE_ALL_CAPTURE}';
         END;"
    ))
    .db()
}

fn migrate_category_switches_v1(conn: &mut Connection, migration: &str) -> Result<()> {
    let tx = conn.transaction().db()?;
    super::sync::migrate_private_visibility(&tx)?;
    for (trigger, operation, fields) in [
        ("cloud_category_insert", "INSERT", "'cloud', 'name'"),
        ("cloud_category_update", "UPDATE", "'cloud'"),
    ] {
        tx.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS {trigger} AFTER {operation} ON library_fields
             WHEN new.kind = 0 AND new.field IN ({fields})
                  AND EXISTS (SELECT 1 FROM cloud_state)
             BEGIN
                 INSERT INTO cloud_dirty
                     SELECT kind, uid, hex(randomblob(8)) FROM library_fields
                     WHERE kind = 1 AND field = new.uid
                     ON CONFLICT(kind, uid) DO UPDATE SET version = excluded.version;
             END;"
        ))
        .db()?;
    }
    tx.execute(
        "UPDATE categories SET shared = 0 WHERE id = (SELECT value FROM meta WHERE key = 'grain_category')",
        [],
    ).db()?;
    super::schema::set_meta(&tx, migration, "1").db()?;
    tx.commit().db()
}

/// Turning "Sync with your devices" back on first reads again from every route: a full pull from
/// each computer on the network and a re-merge of Drive. The restamp waits for that, see
/// [`finish_reshare`]. Call before the `shared` column changes.
pub(super) fn begin_reshare(tx: &Transaction<'_>, id: &str) -> Result<()> {
    let marked = tx
        .execute(
            "INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT 0, c.sync_uid, ?2, ?3, '' FROM categories c
             JOIN library_objects o ON o.kind = 0 AND o.uid = c.sync_uid
             WHERE c.id = ?1 AND c.shared = 0
             ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value",
            rusqlite::params![id, RESHARE, now_ms_db().to_string()],
        )
        .db()?;
    if marked == 0 {
        return Ok(());
    }
    tx.execute_batch(
        "INSERT OR IGNORE INTO meta(key, value)
             SELECT 'library_reread:' || peer, '1' FROM library_source;
         DELETE FROM library_source;
         INSERT OR IGNORE INTO cloud_rebuild(bucket)
             WITH RECURSIVE b(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM b WHERE n < 64)
             SELECT n FROM b WHERE EXISTS (SELECT 1 FROM cloud_state);",
    )
    .db()
}

/// Restamp re-shared collections once every route was read again (or after a bound): name,
/// colour, order and current memberships. `cloud` is never restamped. Returns whether any
/// collection was restamped. Run with `applying = 0`.
pub(super) fn finish_reshare(conn: &Connection) -> Result<bool> {
    let mut query = conn
        .prepare_cached(
            "SELECT uid FROM library_fields WHERE kind = 0 AND field = ?1 AND (
                CAST(value AS INTEGER) <= ?2
                OR (NOT EXISTS (SELECT 1 FROM meta WHERE key GLOB 'library_reread:*')
                    AND NOT (EXISTS (SELECT 1 FROM cloud_state) AND EXISTS (SELECT 1 FROM cloud_rebuild))))",
        )
        .db()?;
    let due = query
        .query_map(
            rusqlite::params![RESHARE, now_ms_db() - RESHARE_WAIT_MS],
            |row| row.get::<_, String>(0),
        )
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    drop(query);
    for uid in &due {
        // Flip the column back and forth so `library_cat_au` does exactly what an immediate
        // re-share does. The first flip is not a local change.
        conn.execute(
            "DELETE FROM library_fields WHERE kind = 0 AND uid = ?1 AND field = ?2",
            rusqlite::params![uid, RESHARE],
        )
        .db()?;
        conn.execute_batch("UPDATE library_state SET applying = 1;")
            .db()?;
        let flipped = conn
            .execute(
                "UPDATE categories SET shared = 0 WHERE sync_uid = ?1 AND shared = 1",
                [uid],
            )
            .db()?;
        conn.execute_batch("UPDATE library_state SET applying = 0;")
            .db()?;
        if flipped != 0 {
            conn.execute(
                "UPDATE categories SET shared = 1 WHERE sync_uid = ?1",
                [uid],
            )
            .db()?;
        }
    }
    conn.execute(
        "DELETE FROM meta WHERE key GLOB 'library_reread:*'
         AND NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 0 AND field = ?1)",
        [RESHARE],
    )
    .db()?;
    Ok(!due.is_empty())
}

/// `remove_from_drive` stamps `drive_removed` with the same stamp as `cloud` = false, which
/// takes the collection and the rows only it kept out of Drive on every device.
pub(super) fn set_category_cloud(
    tx: &Transaction<'_>,
    uid: &str,
    cloud: bool,
    remove_from_drive: bool,
) -> Result<()> {
    let target: String = tx.query_row("SELECT quote(?1)", [uid], |r| r.get(0)).db()?;
    let removed = if remove_from_drive && !cloud {
        field(CATEGORY, &target, "'drive_removed'", "'true'", "1")
    } else {
        String::new()
    };
    tx.execute_batch(&format!(
        "{} {} {} {removed}",
        tick(CATEGORY, &target),
        touch(CATEGORY, &target),
        field(
            CATEGORY,
            &target,
            "'cloud'",
            if cloud { "'true'" } else { "'false'" },
            "1"
        )
    ))
    .db()
}

/// Stamp one field of a collection. `value` is JSON.
pub(super) fn stamp_category_field(
    conn: &Connection,
    uid: &str,
    name: &str,
    value: &str,
) -> Result<()> {
    let quote = |text: &str| -> Result<String> {
        conn.query_row("SELECT quote(?1)", [text], |r| r.get(0)).db()
    };
    let target = quote(uid)?;
    conn.execute_batch(&format!(
        "{} {} {}",
        tick(CATEGORY, &target),
        touch(CATEGORY, &target),
        field(CATEGORY, &target, &quote(name)?, &quote(value)?, "1")
    ))
    .db()
}

pub(super) fn seed_private_all_item(conn: &Connection, item_id: &str, uid: &str) -> Result<()> {
    let target: String = conn
        .query_row("SELECT quote(?1)", [uid], |r| r.get(0))
        .db()?;
    let id: String = conn
        .query_row("SELECT quote(?1)", [item_id], |r| r.get(0))
        .db()?;
    conn.execute_batch(&format!(
        "{} {} {} INSERT OR IGNORE INTO library_fields(kind, uid, field, value, stamp)
         VALUES (1, {target}, '{PRIVATE_ALL_CAPTURE}', 'true', '');",
        tick(ITEM, &target),
        touch(ITEM, &target),
        capture_member(&target, &id, "'all'", "0")
    ))
    .db()
}

/// Joining two items used to leave one of the rows behind without an identity the others know: a
/// second copy that never synced. One like that goes into the item it equals, or becomes an item.
fn settle_extras(tx: &Transaction<'_>) -> Result<()> {
    let extras: Vec<(String, Option<String>)> = {
        let mut q = tx
            .prepare(
                "SELECT id, (SELECT kept.id FROM items kept
                             JOIN library_objects o ON o.kind = 1 AND o.uid = kept.sync_uid
                             WHERE kept.dedupe_key = items.dedupe_key AND kept.id != items.id
                               AND kept.lane = 'clipboard' AND kept.hidden_from_history = 0
                             ORDER BY kept.seq LIMIT 1)
                 FROM items WHERE lane = 'clipboard' AND hidden_from_history = 0
                   AND secret_kind IS NULL AND secret_concealed = 0
                   AND grain_dictation_id IS NULL AND desktop_peer = 0 AND sync_uid IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM library_objects
                                   WHERE kind = 1 AND uid = items.sync_uid)",
            )
            .db()?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).db()?;
        rows.collect::<rusqlite::Result<_>>().db()?
    };
    for (extra, kept) in extras {
        let folded = match kept {
            Some(kept) => super::library_sync::fold_extra(tx, &extra, &kept)?.is_some(),
            None => false,
        };
        if !folded {
            tx.execute(
                "UPDATE items SET hidden_from_history = 0 WHERE id = ?1",
                [&extra],
            )
            .db()?;
        }
    }
    Ok(())
}

pub(super) fn stamp_all_true(tx: &Transaction<'_>, uid: &str) -> Result<()> {
    let target: String = tx.query_row("SELECT quote(?1)", [uid], |r| r.get(0)).db()?;
    tx.execute_batch(&format!(
        "{} {} {}",
        tick(ITEM, &target),
        touch(ITEM, &target),
        field(ITEM, &target, "'all'", "'true'", "1")
    ))
    .db()
}

pub(super) fn mark_category_deleted(tx: &Transaction<'_>, id: &str) -> Result<()> {
    let shared = tx
        .query_row("SELECT shared FROM categories WHERE id = ?1", [id], |r| {
            r.get::<_, bool>(0)
        })
        .db()?;
    if shared {
        // Physical membership removal is projection of the category delete, not independent edits.
        let uid: String = tx
            .query_row("SELECT sync_uid FROM categories WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .db()?;
        tx.execute_batch(&tick(CATEGORY, &format!("'{uid}'")))
            .db()?;
        tx.execute(
            "INSERT INTO library_fields(kind, uid, field, value, stamp)
                SELECT 0, sync_uid, 'deleted', 'true', (SELECT stamp FROM library_state)
                FROM categories WHERE id = ?1 AND shared = 1
                ON CONFLICT(kind, uid, field) DO UPDATE SET value = 'true', stamp = excluded.stamp",
            [id],
        )
        .db()?;
        tx.execute("UPDATE library_objects SET rev = (SELECT rev FROM library_state), removed_at = ?2
                WHERE kind = 0 AND uid = (SELECT sync_uid FROM categories WHERE id = ?1 AND shared = 1)",
               rusqlite::params![id, now_ms_db()]).db()?;
    } else {
        tx.execute(
            "INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT 1, f.uid, ?2, f.stamp, ''
             FROM item_categories ic JOIN items i ON i.id = ic.item_id
             JOIN library_fields f ON f.kind = 1 AND f.uid = i.sync_uid AND f.field = 'all'
             WHERE ic.category_id = ?1 AND f.value = 'false' AND NOT EXISTS (
                 SELECT 1 FROM item_categories o WHERE o.item_id = i.id AND o.category_id != ?1)
             ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value",
            rusqlite::params![id, ALL_KEPT],
        )
        .db()?;
        // A private UID stays private even after its local row is gone.
        tx.execute(
            "INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT 0, sync_uid, 'local:private', 'true', '' FROM categories WHERE id = ?1
             ON CONFLICT DO NOTHING",
            [id],
        )
        .db()?;
    }
    tx.execute_batch("UPDATE library_state SET applying = 1;")
        .db()
}
