//! Mergeable shared collections. The replicated fields persist independently of the local shelf
//! rows, which are a projection and may be missing, private, or awaiting a verified blob.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::library_sync_schema::{CATEGORY, ITEM};
use super::*;
use crate::{secrets::SecretKind, SourceApp};

pub const LIBRARY_PAGE_LIMIT: usize = 500;
pub const LIBRARY_INLINE_LIMIT: usize = 64 * 1024;
const RETENTION: i64 = 365 * 24 * 60 * 60 * 1000;
const CLOCK_SKEW: i64 = 24 * 60 * 60 * 1000;
const CLOCK_OFFSET: &str =
    "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'library_clock_offset'), 0)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamped<T> {
    pub v: T,
    pub t: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryContent {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Kind of secret of a sealed item that is protected by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub formats: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCollection {
    pub uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Stamped<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Stamped<Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Stamped<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<Stamped<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<Stamped<bool>>,
    /// "Remove it from Drive" chosen with turning backup off (ACCOUNT_AND_ALL.md section 4). It
    /// counts while `cloud` is off and this stamp is not older than the `cloud` stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_removed: Option<Stamped<bool>>,
    /// What is in it is encrypted (LOCKED_COLLECTIONS.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<Stamped<bool>>,
    /// Only in the pseudo collection `vault`: the keys of locked collections.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vault: BTreeMap<String, Stamped<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// Local identities that have been kept distinct on a replica. A replica cannot vouch
    /// for two physical collections as the same identity.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryItem {
    pub uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Stamped<LibraryContent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Stamped<Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite: Option<Stamped<bool>>,
    #[serde(default, rename = "in", skip_serializing_if = "BTreeMap::is_empty")]
    pub memberships: BTreeMap<String, Stamped<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<Stamped<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<Stamped<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_t: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryPage {
    pub v: u32,
    pub cursor: String,
    pub full: bool,
    pub more: bool,
    pub collections: Vec<LibraryCollection>,
    pub items: Vec<LibraryItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryPending {
    pub uid: String,
    pub sha256: String,
    pub size: u64,
    pub kind: String,
    pub name: Option<String>,
}

pub const CLOUD_PENDING: &str = "cloud";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudRecord {
    Collection(Box<LibraryCollection>),
    Item(Box<LibraryItem>),
}

impl CloudRecord {
    pub fn uid(&self) -> &str {
        match self {
            Self::Collection(record) => &record.uid,
            Self::Item(record) => &record.uid,
        }
    }
}

pub struct CloudRow {
    pub uid: String,
    pub record: Option<CloudRecord>,
    pub local: bool,
}

fn cloud_wire_record(
    conn: &Connection,
    kind: i64,
    uid: String,
    outbound: bool,
    route: Route,
) -> Result<Option<CloudRecord>> {
    if !conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM library_objects WHERE kind = ?1 AND uid = ?2)",
            params![kind, uid],
            |row| row.get::<_, bool>(0),
        )
        .db()?
    {
        return Ok(None);
    }
    if kind == CATEGORY {
        let removed = removed_from_drive(&fields(conn, CATEGORY, &uid)?);
        Ok(read_category(conn, uid)?.map(|mut collection| {
            if removed {
                // Drive keeps only what tells other devices to drop their rows too: no name,
                // colour or order. A record without a name never shows as a collection.
                collection.name = None;
                collection.color = None;
                collection.order = None;
                collection.keys.clear();
            }
            CloudRecord::Collection(Box::new(collection))
        }))
    } else {
        Ok(read_item(conn, uid, route, outbound)?.map(|item| CloudRecord::Item(Box::new(item))))
    }
}

pub trait LibraryBlobReader: Read + Seek + Send {}
impl<T: Read + Seek + Send> LibraryBlobReader for T {}

pub struct LibraryBlob {
    pub body: Box<dyn LibraryBlobReader>,
    pub size: u64,
}

type Fields = BTreeMap<String, Stamped<String>>;

fn bad_page() -> ShelfError {
    ShelfError::InvalidInput("invalid library page".into())
}

fn json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| bad_page())
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|_| bad_page())
}

fn get<T: serde::de::DeserializeOwned>(fields: &Fields, field: &str) -> Result<Option<Stamped<T>>> {
    fields
        .get(field)
        .map(|s| {
            Ok(Stamped {
                v: decode(&s.v)?,
                t: s.t.clone(),
            })
        })
        .transpose()
}

fn put<T: Serialize>(fields: &mut Fields, name: &str, val: Option<&Stamped<T>>) -> Result<()> {
    if let Some(s) = val {
        stamp_parts(&s.t).ok_or_else(bad_page)?;
        fields.insert(
            name.into(),
            Stamped {
                v: json(&s.v)?,
                t: s.t.clone(),
            },
        );
    }
    Ok(())
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn item_uid(s: &str) -> bool {
    hex(s, 32)
        || s.strip_prefix("it-")
            .and_then(|s| s.split_once('-'))
            .is_some_and(|(seq, suffix)| {
                !seq.is_empty()
                    && seq.len() <= 20
                    && seq.bytes().all(|b| b.is_ascii_digit())
                    && suffix.len() == 12
                    && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            })
}

fn stamp_parts(stamp: &str) -> Option<(i64, i64)> {
    let (ms, rest) = stamp.split_once('-')?;
    let (counter, device) = rest.split_once('-')?;
    if !(hex(ms, 12) && hex(counter, 4) && hex(device, 16)) {
        return None;
    }
    Some((
        i64::from_str_radix(ms, 16).ok()?,
        i64::from_str_radix(counter, 16).ok()?,
    ))
}

fn advance_clock(conn: &Connection, fields: &Fields, now: i64) -> Result<()> {
    let max = fields
        .values()
        .filter_map(|s| stamp_parts(&s.t))
        .filter(|&(ms, _)| ms <= now + CLOCK_SKEW)
        .max();
    if let Some((ms, counter)) = max {
        conn.execute(
            "UPDATE library_state SET millis = ?1, counter = ?2
                      WHERE (millis, counter) < (?1, ?2)",
            params![ms, counter],
        )
        .db()?;
    }
    Ok(())
}

fn fields(conn: &Connection, kind: i64, uid: &str) -> Result<Fields> {
    let mut q = conn
        .prepare_cached(
            "SELECT field, value, stamp FROM library_fields WHERE kind = ?1 AND uid = ?2",
        )
        .db()?;
    let rows = q
        .query_map(params![kind, uid], |r| {
            Ok((
                r.get(0)?,
                Stamped {
                    v: r.get(1)?,
                    t: r.get(2)?,
                },
            ))
        })
        .db()?;
    rows.collect::<rusqlite::Result<_>>().db()
}

fn named_rows(conn: &Connection, sql: &str, kind: i64, uid: &str) -> Result<Vec<String>> {
    let mut q = conn.prepare_cached(sql).db()?;
    let rows = q.query_map(params![kind, uid], |r| r.get(0)).db()?;
    rows.collect::<rusqlite::Result<_>>().db()
}

fn aliases(conn: &Connection, kind: i64, uid: &str) -> Result<Vec<String>> {
    named_rows(
        conn,
        "SELECT alias FROM library_aliases WHERE kind = ?1 AND uid = ?2 ORDER BY alias",
        kind,
        uid,
    )
}

fn keys(conn: &Connection, kind: i64, uid: &str) -> Result<Vec<String>> {
    named_rows(
        conn,
        "SELECT key FROM library_keys WHERE kind = ?1 AND uid = ?2 ORDER BY key",
        kind,
        uid,
    )
}

fn canonical(conn: &Connection, kind: i64, uid: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT uid FROM library_aliases WHERE kind = ?1 AND alias = ?2",
            params![kind, uid],
            |r| r.get(0),
        )
        .optional()
        .db()?
        .unwrap_or_else(|| uid.to_owned()))
}

/// Clipboard copies use the library identity, but carry no stamped library action.
pub(super) fn live_clip_uid(conn: &Connection, uid: &str) -> Result<Option<String>> {
    let uid = canonical(conn, ITEM, uid)?;
    let current = fields(conn, ITEM, &uid)?;
    Ok((!deleted(&current) && !withdrawn(&current)).then_some(uid))
}

fn private(conn: &Connection, uid: &str) -> Result<bool> {
    if uid == "all" {
        return Ok(super::schema::get_meta(conn, "library_all_private")
            .db()?
            .is_some());
    }
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM categories WHERE sync_uid = ?1 AND shared = 0)
            OR EXISTS(SELECT 1 FROM library_fields WHERE kind = 0 AND uid = ?1 AND field = 'local:private')",
    )
    .db()?
    .query_row([uid], |r| r.get(0))
    .db()
}

fn local_id(conn: &Connection, kind: i64, uid: &str) -> Result<Option<String>> {
    let sql = if kind == CATEGORY {
        "SELECT id FROM categories WHERE sync_uid = ?1"
    } else {
        "SELECT id FROM items WHERE sync_uid = ?1"
    };
    conn.prepare_cached(sql)
        .db()?
        .query_row([uid], |r| r.get(0))
        .optional()
        .db()
}

fn object(conn: &Connection, kind: i64, uid: &str) -> Result<bool> {
    Ok(conn
        .execute(
            "INSERT OR IGNORE INTO library_objects(kind, uid, rev) VALUES (?1, ?2, 0)",
            params![kind, uid],
        )
        .db()?
        != 0)
}

fn merge_fields(conn: &Connection, kind: i64, uid: &str, incoming: &Fields) -> Result<bool> {
    let mut changed = false;
    let mut merge = conn
        .prepare_cached(
            "INSERT INTO library_fields(kind, uid, field, value, stamp) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value, stamp = excluded.stamp
         WHERE (excluded.stamp, excluded.value) > (stamp, value)",
        )
        .db()?;
    for (name, f) in incoming {
        changed |= merge.execute(params![kind, uid, name, f.v, f.t]).db()? != 0;
    }
    Ok(changed)
}

fn mark_revision(conn: &Connection, kind: i64, uid: &str, removed: bool) -> Result<()> {
    conn.execute_batch("UPDATE library_state SET rev = rev + 1;")
        .db()?;
    conn.execute(
        "UPDATE library_objects SET rev = (SELECT rev FROM library_state),
                  removed_at = CASE WHEN ?3 THEN COALESCE(removed_at, ?4) END
                  WHERE kind = ?1 AND uid = ?2",
        params![kind, uid, removed, now_ms_db()],
    )
    .db()?;
    Ok(())
}

fn deleted(fields: &Fields) -> bool {
    fields.get("deleted").is_some_and(|d| {
        d.v == "true"
            && fields.iter().all(|(name, value)| {
                matches!(
                    name.as_str(),
                    "deleted" | "origin" | "app" | "created" | "withdrawn"
                ) || value.t <= d.t
            })
    })
}

fn deleted_collection(fields: &Fields) -> bool {
    fields.get("deleted").is_some_and(|d| {
        d.v == "true"
            && ["name", "color"]
                .iter()
                .all(|name| fields.get(*name).is_none_or(|f| f.t <= d.t))
    })
}

fn backup_off(fields: &Fields) -> bool {
    fields.get("cloud").is_some_and(|field| field.v == "false")
}

/// Backup was turned off with "Remove it from Drive", and not turned on or off again since.
fn removed_from_drive(fields: &Fields) -> bool {
    match (fields.get("cloud"), fields.get("drive_removed")) {
        (Some(cloud), Some(removed)) => {
            cloud.v == "false" && removed.v == "true" && removed.t >= cloud.t
        }
        _ => false,
    }
}

fn withdrawn(fields: &Fields) -> bool {
    fields.get("withdrawn").is_some_and(|s| s.v == "true")
}

/// Not collections, but they travel like one.
fn pseudo(uid: &str) -> bool {
    matches!(uid, "all" | locked::VAULT)
}

fn is_member(field: &str) -> bool {
    field == "all" || hex(field, 32)
}

fn queue_category(conn: &Connection, uid: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO temp.library_project(uid)
         SELECT uid FROM library_fields WHERE kind = 1 AND field = ?1 AND value = 'true'",
        [uid],
    )
    .db()?;
    Ok(())
}

fn rekey_category(conn: &Connection, uid: &str, old: &str) -> Result<()> {
    queue_category(conn, old)?;
    conn.execute(
        "INSERT INTO library_fields(kind, uid, field, value, stamp)
         SELECT 1, uid, ?1, value, stamp FROM library_fields WHERE kind = 1 AND field = ?2
         ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value, stamp = excluded.stamp
         WHERE (excluded.stamp, excluded.value) > (stamp, value)",
        params![uid, old],
    )
    .db()?;
    conn.execute(
        "DELETE FROM library_fields WHERE kind = 1 AND field = ?1",
        [old],
    )
    .db()?;
    conn.execute(
        "INSERT OR IGNORE INTO library_keys(kind, key, uid)
         SELECT kind, ?1 || substr(key, 33), uid FROM library_keys
         WHERE kind = 1 AND key >= ?2 || '/' AND key < ?2 || '0'",
        params![uid, old],
    )
    .db()?;
    conn.execute(
        "DELETE FROM library_keys WHERE kind = 1 AND key >= ?1 || '/' AND key < ?1 || '0'",
        [old],
    )
    .db()?;
    conn.execute_batch(
        "UPDATE library_state SET rev = rev + 1;
        UPDATE library_objects SET rev = (SELECT rev FROM library_state)
        WHERE kind = 1 AND uid IN (SELECT uid FROM temp.library_project);",
    )
    .db()?;
    Ok(())
}

/// Grain keeps its items out of All.
fn is_grain(conn: &Connection, category: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM categories WHERE id = ?1 AND (lower(trim(name)) = 'grain'
             OR id = (SELECT value FROM meta WHERE key = 'grain_category')))",
        [category],
        |r| r.get(0),
    )
    .db()
}

/// What removing an item from the only place this device shows it in does.
pub(super) enum LastPlace {
    /// It is in no place any more: a delete that syncs.
    Delete,
    /// This device was not told whether it is in All. Only the removal syncs, and it is there.
    KeepInAll,
    /// It is in All elsewhere, which this device does not show: only the removal syncs.
    Forget,
}

pub(super) fn last_place(conn: &Connection, id: &ItemId, category: &str) -> Result<LastPlace> {
    let uid: Option<String> = conn
        .query_row("SELECT sync_uid FROM items WHERE id = ?1", [&id.0], |r| {
            r.get(0)
        })
        .db()?;
    let f = match &uid {
        Some(uid) => fields(conn, ITEM, uid)?,
        None => Fields::new(),
    };
    if let Some(all) = f.get("all") {
        // Hidden while in All: old history was cleared here only.
        if all.v == "true" {
            return Ok(LastPlace::Forget);
        }
        let cat_uid: Option<String> = conn
            .query_row(
                "SELECT sync_uid FROM categories WHERE id = ?1",
                [category],
                |r| r.get(0),
            )
            .optional()
            .db()?
            .flatten();
        let kept_here = f
            .get(super::library_sync_schema::ALL_KEPT)
            .is_some_and(|kept| all.t <= kept.v);
        if kept_here || returned_to_all_by_deleted_collection(conn, &f, cat_uid.as_deref(), all)? {
            return Ok(if private(conn, "all")? {
                LastPlace::Forget
            } else {
                LastPlace::KeepInAll
            });
        }
        return Ok(LastPlace::Delete);
    }
    // The device an item was captured on knows that it never was in All. Any other is not told:
    // Drive does not carry it while All is not backed up.
    let Some(created) = f.get("created") else {
        return Ok(LastPlace::Delete);
    };
    let device: String = conn
        .query_row("SELECT device FROM library_state", [], |r| r.get(0))
        .db()?;
    Ok(
        if created.t.ends_with(&device) || is_grain(conn, category)? {
            LastPlace::Delete
        } else if private(conn, "all")? {
            LastPlace::Forget
        } else {
            LastPlace::KeepInAll
        },
    )
}

/// If an item is in All here without the others being told (a deleted collection returned it, or it
/// left the last collection this device knew of), record `all = true` before adding a collection
/// so it stays in All everywhere.
pub(super) fn materialize_all(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    target_category: &str,
) -> Result<()> {
    let uid: Option<String> = tx
        .query_row(
            "SELECT sync_uid FROM items
             WHERE id = ?1 AND lane = 'clipboard' AND hidden_from_history = 0
               AND (sealed != 0 OR (secret_kind IS NULL AND secret_concealed = 0))
               AND grain_dictation_id IS NULL AND desktop_peer = 0 AND sync_uid IS NOT NULL",
            [id],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    let Some(uid) = uid else {
        return Ok(());
    };
    let f = fields(tx, ITEM, &uid)?;
    let all = f.get("all");
    if all.is_some_and(|all| all.v == "true")
        || all.is_none() && (!f.contains_key("content") || private(tx, "all")?)
    {
        return Ok(());
    }
    if f.contains_key("local:private") || deleted(&f) || withdrawn(&f) {
        return Ok(());
    }
    let target_shared = tx
        .query_row(
            "SELECT shared FROM categories WHERE id = ?1",
            [target_category],
            |r| r.get::<_, bool>(0),
        )
        .optional()
        .db()?
        .unwrap_or(false);
    if !target_shared {
        let returned = match all {
            Some(all) => returned_to_all_by_deleted_collection(tx, &f, None, all)?,
            None => false,
        };
        if !returned {
            return Ok(());
        }
    }
    super::library_sync_schema::stamp_all_true(tx, &uid)
}

/// Split an item that another device deleted into an independent local copy holding only this
/// device's private places (private collections and/or private All), keeping its local row id.
fn split_private_copy(
    conn: &Connection,
    old_uid: &str,
    item: &Item,
    cats: &BTreeSet<String>,
    keep_all: bool,
) -> Result<()> {
    remove_memberships(conn, &item.id.0, cats)?;
    for cat_id in cats {
        if let Some(cat_uid) = conn
            .query_row(
                "SELECT sync_uid FROM categories WHERE id = ?1",
                [cat_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .db()?
            .flatten()
        {
            conn.execute(
                "DELETE FROM library_fields WHERE kind = 1 AND uid = ?1 AND field = ?2",
                params![old_uid, cat_uid],
            )
            .db()?;
        }
    }
    if keep_all {
        conn.execute(
            "DELETE FROM library_fields WHERE kind = 1 AND uid = ?1 AND field = 'all'",
            [old_uid],
        )
        .db()?;
    }
    let new_uid: String = conn
        .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
        .db()?;
    conn.execute(
        "UPDATE items SET sync_uid = ?1, hidden_from_history = ?2 WHERE id = ?3",
        params![new_uid, i64::from(!keep_all), item.id.0],
    )
    .db()?;
    if keep_all {
        super::library_sync_schema::seed_private_all_item(conn, &item.id.0, &new_uid)?;
    }
    Ok(())
}

fn returned_to_all_by_deleted_collection(
    conn: &Connection,
    fields: &Fields,
    exclude_category: Option<&str>,
    all: &Stamped<String>,
) -> Result<bool> {
    for (field, v) in fields {
        if field == "all" || !is_member(field) || v.v != "true" {
            continue;
        }
        let category = canonical(conn, CATEGORY, field)?;
        if exclude_category.is_some_and(|ex| ex == category) {
            continue;
        }
        if local_id(conn, CATEGORY, &category)?.is_some() {
            continue;
        }
        let tombstone: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM library_objects WHERE kind = 0 AND uid = ?1 AND removed_at IS NOT NULL)",
                [&category],
                |r| r.get(0),
            )
            .db()?;
        if tombstone
            && self::fields(conn, CATEGORY, &category)?
                .get("deleted")
                .is_some_and(|d| d.t > all.t)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remove_memberships(conn: &Connection, id: &str, kept: &BTreeSet<String>) -> Result<bool> {
    let mut changed = false;
    let current: Vec<String> = {
        let mut q = conn
            .prepare_cached("SELECT category_id FROM item_categories WHERE item_id = ?1")
            .db()?;
        let rows = q.query_map([id], |r| r.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()?
    };
    for cat in current {
        if !kept.contains(&cat) {
            changed |= conn
                .execute(
                    "DELETE FROM item_categories WHERE item_id = ?1 AND category_id = ?2",
                    params![id, cat],
                )
                .db()?
                != 0;
        }
    }
    changed |= conn.execute(
        "UPDATE items SET category = (SELECT min(category_id) FROM item_categories WHERE item_id = ?1),
         hidden_from_history = CASE WHEN EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1)
                                    THEN hidden_from_history ELSE 0 END
         WHERE id = ?1 AND (category IS NOT (SELECT min(category_id) FROM item_categories WHERE item_id = ?1))
           AND (category IS NULL OR NOT EXISTS (SELECT 1 FROM item_categories WHERE item_id = ?1 AND category_id = items.category))",
        [id],
    ).db()? != 0;
    Ok(changed)
}

fn detach_category(
    conn: &Connection,
    id: &str,
    replacement: Option<&str>,
    events: &mut Vec<ShelfEvent>,
) -> Result<()> {
    if let Some(target) = replacement {
        conn.execute(
            "INSERT OR IGNORE INTO item_categories(item_id, category_id, added_at)
                      SELECT item_id, ?2, added_at FROM item_categories WHERE category_id = ?1",
            params![id, target],
        )
        .db()?;
        conn.execute(
            "UPDATE meta SET value = ?2 WHERE key = 'grain_category' AND value = ?1",
            params![id, target],
        )
        .db()?;
    }
    {
        let mut q = conn
            .prepare_cached(
                "SELECT item_id FROM item_categories WHERE category_id = ?1
                                        UNION SELECT id FROM items WHERE category = ?1",
            )
            .db()?;
        for row in q.query_map([id], |r| r.get(0)).db()? {
            events.push(ShelfEvent::Changed(ItemId(row.db()?)));
        }
    }
    conn.execute("DELETE FROM item_categories WHERE category_id = ?1", [id])
        .db()?;
    conn.execute("UPDATE items SET category = (SELECT min(category_id) FROM item_categories WHERE item_id = items.id),
                    hidden_from_history = CASE WHEN EXISTS (SELECT 1 FROM item_categories WHERE item_id = items.id)
                                          THEN hidden_from_history ELSE 0 END WHERE category = ?1", [id]).db()?;
    conn.execute("DELETE FROM categories WHERE id = ?1", [id])
        .db()?;
    events.push(ShelfEvent::CountsChanged);
    Ok(())
}

fn owners(conn: &Connection, uid: &str) -> Result<BTreeMap<String, String>> {
    let mut q = conn.prepare_cached("SELECT substr(field, 7), value FROM library_fields
                                    WHERE kind = 0 AND uid = ?1 AND field >= 'owner:' AND field < 'owner;'").db()?;
    let mut rows = q.query([uid]).db()?;
    let mut owners = BTreeMap::new();
    while let Some(row) = rows.next().db()? {
        let value: String = row.get(1).db()?;
        owners.insert(row.get(0).db()?, decode(&value)?);
    }
    Ok(owners)
}

fn compatible(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> bool {
    a.iter()
        .all(|(device, uid)| b.get(device).is_none_or(|other| uid == other))
}

/// The greater uid wins, so that every device ends up with the same evidence in any order.
fn add_owners(evidence: &mut BTreeMap<String, String>, more: &BTreeMap<String, String>) {
    for (device, uid) in more {
        let known = evidence.entry(device.clone()).or_default();
        if *known < *uid {
            known.clone_from(uid);
        }
    }
}

fn category_matches(conn: &Connection, name: &str) -> Result<Vec<String>> {
    let key = normalize_key(name);
    let mut q = conn
        .prepare_cached(
            "SELECT sync_uid FROM categories WHERE shared = 1 AND lower(trim(name)) = ?1 LIMIT 2",
        )
        .db()?;
    let rows = q.query_map([&key], |r| r.get(0)).db()?;
    let mut matching = rows.collect::<rusqlite::Result<Vec<String>>>().db()?;
    if matching.len() < 2 {
        let mut q = conn
            .prepare_cached(
                "SELECT sync_uid, name FROM categories WHERE shared = 1 AND name GLOB '*[^ -~]*'
             AND lower(trim(name)) != ?1",
            )
            .db()?;
        let mut rows = q.query([&key]).db()?;
        while let Some(row) = rows.next().db()? {
            let name: String = row.get(1).db()?;
            if normalize_key(&name) == key {
                matching.push(row.get(0).db()?);
                if matching.len() > 1 {
                    break;
                }
            }
        }
    }
    Ok(matching)
}

/// What an item holds now, in the form its keys end with. Keys also remember earlier content, and
/// matching by that would replace an edited item when its original text is saved again.
fn content_key(fields: &Fields) -> Result<Option<String>> {
    Ok(get::<LibraryContent>(fields, "content")?
        .and_then(|c| membership_key(&c.v.kind, c.v.text.as_deref(), c.v.sha256.as_deref())))
}

fn locked_content(fields: &Fields) -> Result<bool> {
    Ok(get::<LibraryContent>(fields, "content")?.is_some_and(|c| c.v.kind == LOCKED))
}

fn join_identity(
    conn: &Connection,
    kind: i64,
    received: &str,
    old_uids: &[String],
    (match_keys, content): (&[String], Option<&str>),
    category: Option<&LibraryCollection>,
    cloud_local_only: bool,
    events: &mut Vec<ShelfEvent>,
) -> Result<Option<(String, bool)>> {
    let original = canonical(conn, kind, received)?;
    if kind == CATEGORY && private(conn, &original)? {
        return Ok(None);
    }
    let mut evidence = if kind == CATEGORY {
        owners(conn, &original)?
    } else {
        BTreeMap::new()
    };
    if let Some(collection) = category {
        add_owners(&mut evidence, &collection.sources);
    }
    let mut group = BTreeSet::from([original.clone()]);
    for alias in old_uids {
        let uid = canonical(conn, kind, alias)?;
        if kind == CATEGORY {
            if private(conn, &uid)? {
                return Ok(None);
            }
            // Another device has joined these. Refusing that here would leave the devices apart
            // for good, so only a match by name looks at what was kept side by side.
            add_owners(&mut evidence, &owners(conn, &uid)?);
        }
        group.insert(uid);
    }
    if let Some(collection) = category {
        // Match a previously unknown identity against one unambiguous current name.
        // An advertised empty key set means the sending replica also saw ambiguity.
        if local_id(conn, CATEGORY, &original)?.is_none()
            && (collection.sources.is_empty() || !collection.keys.is_empty())
        {
            if let Some(name) = &collection.name {
                let candidates = category_matches(conn, &name.v)?;
                if let [candidate] = candidates.as_slice() {
                    let other = owners(conn, candidate)?;
                    if compatible(&evidence, &other) {
                        group.insert(candidate.clone());
                    }
                }
            }
        }
    } else if !cloud_local_only || local_id(conn, ITEM, &original)?.is_none() {
        let mut q = conn
            .prepare_cached("SELECT uid FROM library_keys WHERE kind = ?1 AND key = ?2")
            .db()?;
        for key in match_keys {
            let Some(content) = content.filter(|c| key.split_once('/').is_some_and(|k| k.1 == *c))
            else {
                continue;
            };
            for row in q
                .query_map(params![kind, key], |r| r.get::<_, String>(0))
                .db()?
            {
                let uid = row.db()?;
                if cloud_local_only {
                    let already_in_cloud: bool = conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM cloud_coverage WHERE kind = 1 AND uid = ?1)",
                            [&uid],
                            |r| r.get(0),
                        )
                        .db()?;
                    if already_in_cloud {
                        continue;
                    }
                }
                let values = fields(conn, kind, &uid)?;
                if !deleted(&values)
                    && !withdrawn(&values)
                    && content_key(&values)?.as_deref() == Some(content)
                {
                    group.insert(uid);
                }
            }
        }
    }
    let uid = group.first().cloned().ok_or_else(bad_page)?;
    let mut changed = object(conn, kind, &uid)?;
    for other in group.iter().skip(1) {
        if let Some(old_id) = local_id(conn, kind, other)? {
            let table = if kind == CATEGORY {
                "categories"
            } else {
                "items"
            };
            match local_id(conn, kind, &uid)? {
                None => {
                    conn.execute(
                        &format!("UPDATE {table} SET sync_uid = ?1 WHERE id = ?2"),
                        params![uid, old_id],
                    )
                    .db()?;
                }
                Some(id) if kind == CATEGORY => detach_category(conn, &old_id, Some(&id), events)?,
                Some(_)
                    if conn
                        .query_row(
                            "SELECT ptype = 'pending_file' FROM items WHERE id = ?1",
                            [&old_id],
                            |r| r.get::<_, bool>(0),
                        )
                        .db()?
                        && private_memberships(conn, &old_id)?.is_empty() =>
                {
                    conn.execute("DELETE FROM items WHERE id = ?1", [&old_id])
                        .db()?;
                    events.push(ShelfEvent::Removed(ItemId(old_id)));
                }
                Some(_) => {
                    // The canonical row gets all replicated memberships. Private ones and the
                    // owned file stay with this one, which goes when it has nothing of its own
                    // and the canonical row is complete.
                    let retained = private_memberships(conn, &old_id)?;
                    remove_memberships(conn, &old_id, &retained)?;
                    conn.execute(
                        "UPDATE items SET sync_uid = lower(hex(randomblob(16))) WHERE id = ?1",
                        [&old_id],
                    )
                    .db()?;
                    conn.execute(
                        "INSERT OR IGNORE INTO temp.library_extra(id, uid) VALUES (?1, ?2)",
                        params![old_id, uid],
                    )
                    .db()?;
                    events.push(ShelfEvent::Changed(ItemId(old_id)));
                }
            }
        }
        merge_fields(conn, kind, &uid, &fields(conn, kind, other)?)?;
        conn.execute(
            "UPDATE library_aliases SET uid = ?1 WHERE kind = ?2 AND uid = ?3",
            params![uid, kind, other],
        )
        .db()?;
        conn.execute(
            "INSERT OR IGNORE INTO library_keys(kind, key, uid)
                      SELECT kind, key, ?1 FROM library_keys WHERE kind = ?2 AND uid = ?3",
            params![uid, kind, other],
        )
        .db()?;
        if kind == CATEGORY {
            rekey_category(conn, &uid, other)?;
        } else {
            conn.execute("INSERT OR IGNORE INTO library_pending(peer, uid) SELECT peer, ?1 FROM library_pending WHERE uid = ?2",
                         params![uid, other]).db()?;
            conn.execute("DELETE FROM library_pending WHERE uid = ?1", [other])
                .db()?;
        }
        conn.execute(
            "DELETE FROM library_objects WHERE kind = ?1 AND uid = ?2",
            params![kind, other],
        )
        .db()?;
        conn.execute(
            "INSERT INTO library_aliases(kind, alias, uid) VALUES (?1, ?2, ?3)",
            params![kind, other, uid],
        )
        .db()?;
        changed = true;
    }
    if kind == CATEGORY {
        if group.len() > 1 {
            // Items that came before their collection are shown once it is a local one.
            queue_category(conn, &uid)?;
        }
        for (device, member) in evidence {
            changed |= conn
                .execute(
                    "INSERT INTO library_fields(kind, uid, field, value, stamp)
                 VALUES (0, ?1, 'owner:' || ?2, ?3, '') ON CONFLICT DO UPDATE
                     SET value = excluded.value WHERE value < excluded.value",
                    params![uid, device, json(&member)?],
                )
                .db()?
                != 0;
        }
    }
    for key in match_keys {
        changed |= conn
            .execute(
                "INSERT OR IGNORE INTO library_keys(kind, key, uid) VALUES (?1, ?2, ?3)",
                params![kind, key, uid],
            )
            .db()?
            != 0;
    }
    Ok(Some((uid, changed)))
}

/// Whether the item `extra` can go because `kept` is the same one for every device. The kept item
/// takes its place in the order when it is the older of the two.
pub(super) fn fold_extra(conn: &Connection, extra: &str, kept: &str) -> Result<Option<Item>> {
    let foldable: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM items extra, items kept
                 WHERE extra.id = ?1 AND kept.id = ?2 AND kept.ptype != 'pending_file'
                   AND extra.lane = kept.lane AND extra.sealed = kept.sealed
                   AND extra.grain_dictation_id IS NULL AND extra.desktop_peer = 0
                   AND (extra.sealed != 0
                        OR (extra.secret_kind IS NULL AND extra.secret_concealed = 0))
                   AND NOT EXISTS (SELECT 1 FROM item_categories WHERE item_id = extra.id))",
            [extra, kept],
            |r| r.get(0),
        )
        .db()?;
    if !foldable {
        return Ok(None);
    }
    let Some(item) = query_one(conn, "WHERE id = ?1", &[&extra])? else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE items SET (created_at, refreshed_order) =
             (SELECT created_at, COALESCE(refreshed_order, seq) FROM items WHERE id = ?1)
         WHERE id = ?2 AND (created_at, COALESCE(refreshed_order, seq)) <
             (SELECT created_at, COALESCE(refreshed_order, seq) FROM items WHERE id = ?1)",
        [extra, kept],
    )
    .db()?;
    conn.execute("DELETE FROM items WHERE id = ?1", [extra])
        .db()?;
    Ok(Some(item))
}

/// Gives the item `uid` the verified file it waits for. `None` when it does not wait for this one.
pub(super) fn complete_waiting(
    conn: &Connection,
    uid: &str,
    hash: &str,
    path: &Path,
    events: &mut Vec<ShelfEvent>,
    removed: &mut Vec<PathBuf>,
) -> Result<Option<bool>> {
    let waits = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM library_pending WHERE uid = ?1)",
            [uid],
            |r| r.get::<_, bool>(0),
        )
        .db()?;
    if !waits {
        return Ok(None);
    }
    let current = fields(conn, ITEM, uid)?;
    let content = get::<LibraryContent>(&current, "content")?;
    if deleted(&current)
        || withdrawn(&current)
        || content.as_ref().and_then(|s| s.v.sha256.as_deref()) != Some(hash)
    {
        return Ok(None);
    }
    let before = events.len();
    conn.execute_batch("UPDATE library_state SET applying = 1;")
        .db()?;
    let still_pending = project_item(conn, uid, &current, Some((hash, path)), events, removed)?;
    if !still_pending {
        conn.execute("DELETE FROM library_pending WHERE uid = ?1", [uid])
            .db()?;
    }
    conn.execute_batch("UPDATE library_state SET applying = 0;")
        .db()?;
    if events.len() > before {
        mark_revision(conn, ITEM, uid, false)?;
    }
    Ok(Some(!still_pending))
}

fn fold_extras(
    conn: &Connection,
    events: &mut Vec<ShelfEvent>,
    removed: &mut Vec<PathBuf>,
) -> Result<()> {
    let extras: Vec<(String, String)> = {
        let mut q = conn
            .prepare_cached("SELECT id, uid FROM temp.library_extra")
            .db()?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).db()?;
        rows.collect::<rusqlite::Result<_>>().db()?
    };
    if extras.is_empty() {
        return Ok(());
    }
    for (extra, uid) in extras {
        let Some(kept) = local_id(conn, ITEM, &canonical(conn, ITEM, &uid)?)? else {
            continue;
        };
        if let Some(item) = fold_extra(conn, &extra, &kept)? {
            if let Payload::File { path, .. } = item.payload {
                removed.push(path);
            }
            removed.extend(item.thumb);
            if let Some(link) = item.link_meta {
                removed.extend(link.image.into_iter().chain(link.favicon));
            }
            events.push(ShelfEvent::Removed(item.id));
            events.push(ShelfEvent::Changed(ItemId(kept)));
        }
    }
    conn.execute("DELETE FROM temp.library_extra", []).db()?;
    Ok(())
}

fn private_memberships(conn: &Connection, id: &str) -> Result<BTreeSet<String>> {
    let mut q = conn
        .prepare_cached(
            "SELECT category_id FROM item_categories JOIN categories ON categories.id = category_id
         WHERE item_id = ?1 AND shared = 0",
        )
        .db()?;
    let rows = q.query_map([id], |r| r.get(0)).db()?;
    rows.collect::<rusqlite::Result<_>>().db()
}

fn project_category(
    conn: &Connection,
    uid: &str,
    fields: &Fields,
    remember_owner: bool,
    events: &mut Vec<ShelfEvent>,
) -> Result<()> {
    if pseudo(uid) {
        events.push(ShelfEvent::CountsChanged);
        return Ok(());
    }
    let id = local_id(conn, CATEGORY, uid)?;
    if deleted_collection(fields) {
        queue_category(conn, uid)?;
        if let Some(id) = id {
            detach_category(conn, &id, None, events)?;
        }
        return Ok(());
    }
    let Some(name) = get::<String>(fields, "name")? else {
        return Ok(());
    };
    let color = get::<Option<String>>(fields, "color")?.and_then(|c| c.v);
    let order = get::<u32>(fields, "order")?.map_or(0, |o| o.v);
    let changed = if let Some(id) = id {
        conn.execute(
            "UPDATE categories SET name = ?2, color = ?3, position = ?4
             WHERE id = ?1 AND shared = 1 AND (name, color, position) IS NOT (?2, ?3, ?4)",
            params![id, name.v, color, order],
        )
        .db()?
    } else {
        let id = format!("cat-{}", sync::random_hex(conn, 8).db()?);
        conn.execute("INSERT INTO categories(id, sync_uid, name, color, position) VALUES (?1, ?2, ?3, ?4, ?5)",
                     params![id, uid, name.v, color, order]).db()?;
        if remember_owner {
            conn.execute(
                "INSERT INTO library_fields(kind, uid, field, value, stamp)
             SELECT 0, ?1, 'owner:' || replica, json_quote(?1), '' FROM library_state WHERE true
             ON CONFLICT DO NOTHING",
                [uid],
            )
            .db()?;
        }
        queue_category(conn, uid)?;
        1
    };
    if changed != 0 {
        events.push(ShelfEvent::CountsChanged);
    }
    Ok(())
}

fn format_bytes(encoded: &str) -> Result<Vec<u8>> {
    STANDARD.decode(encoded).map_err(|_| bad_page())
}

fn hex_bytes(encoded: &str) -> Result<Vec<u8>> {
    if encoded.len() % 2 != 0 {
        return Err(bad_page());
    }
    encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let s = std::str::from_utf8(pair).map_err(|_| bad_page())?;
            u8::from_str_radix(s, 16).map_err(|_| bad_page())
        })
        .collect()
}

fn stored_content(content: &LibraryContent) -> Result<LibraryContent> {
    let mut c = content.clone();
    for value in c.formats.values_mut() {
        *value = format_bytes(value)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
    }
    Ok(c)
}

fn output_content(mut c: LibraryContent, cloud: bool) -> Result<LibraryContent> {
    for value in c.formats.values_mut() {
        *value = STANDARD.encode(hex_bytes(value)?);
    }
    if let Some(text) = &c.text {
        if !cloud && text.len() > LIBRARY_INLINE_LIMIT {
            c.size = Some(text.len() as u64);
            c.sha256 = Some(format!("{:x}", Sha256::digest(text.as_bytes())));
            c.text = None;
        }
    }
    Ok(c)
}

fn content_kind(s: &str) -> bool {
    matches!(s, "text" | "link" | "color" | "image" | "file" | LOCKED)
}

/// The kind of content that only a device with the key can read.
const LOCKED: &str = "locked";

/// Whether the content is a file, or was put into one.
fn is_file(c: &LibraryContent) -> bool {
    matches!(c.kind.as_str(), "image" | "file") || (c.kind == LOCKED && c.text.is_none())
}

fn validate_content(c: &LibraryContent, cloud: bool) -> Result<()> {
    if !content_kind(&c.kind)
        || !cloud
            && c.text
                .as_ref()
                .is_some_and(|s| s.len() > LIBRARY_INLINE_LIMIT)
        || c.sha256.as_ref().is_some_and(|h| !hex(h, 64))
        || c.name.as_ref().is_some_and(|s| s.len() > 4096)
        || c.mime.as_ref().is_some_and(|s| s.len() > 255)
        || c.formats.keys().any(|k| match k.as_str() {
            "html" | "rtf" => c.kind == LOCKED,
            _ => k != locked::SEALED || c.kind != LOCKED,
        })
        || c.secret
            .as_ref()
            .is_some_and(|secret| c.kind != LOCKED || secret.len() > 64)
        || (c.kind == LOCKED
            && (c.formats.is_empty()
                || c.text.as_ref().is_some_and(|text| !text.is_empty())
                || (c.text.is_none() && (c.sha256.is_none() || c.size.is_none()))))
        || c.formats.values().map(String::len).sum::<usize>() > 1_398_112
        || (matches!(c.kind.as_str(), "image" | "file") && c.text.is_some())
    {
        return Err(bad_page());
    }
    Ok(())
}

fn category_fields(page: &LibraryCollection) -> Result<Fields> {
    let mut result = Fields::new();
    if page.uid == "all" {
        put(&mut result, "cloud", page.cloud.as_ref())?;
        put(&mut result, "drive_removed", page.drive_removed.as_ref())?;
        return Ok(result);
    }
    if page.uid == locked::VAULT {
        for (name, value) in &page.vault {
            if locked::vault_key(name, &value.v).is_some() {
                let here = Stamped {
                    v: String::new(),
                    t: value.t.clone(),
                };
                put(&mut result, &format!("{}{name}", locked::FIELD), Some(&here))?;
            }
        }
        return Ok(result);
    }
    if !hex(&page.uid, 32)
        || page.aliases.iter().any(|a| !hex(a, 32))
        || page
            .sources
            .iter()
            .any(|(device, uid)| !hex(device, 32) || !hex(uid, 32))
        || page.keys.iter().any(|key| key.len() > 4096)
        || page
            .name
            .as_ref()
            .is_some_and(|n| n.v.trim().is_empty() || n.v.len() > 4096)
        || page
            .color
            .as_ref()
            .and_then(|c| c.v.as_deref())
            .is_some_and(|c| crate::normalize_category_color(c).is_none())
    {
        return Err(bad_page());
    }
    put(&mut result, "name", page.name.as_ref())?;
    put(&mut result, "color", page.color.as_ref())?;
    put(&mut result, "order", page.order.as_ref())?;
    put(&mut result, "deleted", page.deleted.as_ref())?;
    put(&mut result, "cloud", page.cloud.as_ref())?;
    put(&mut result, "drive_removed", page.drive_removed.as_ref())?;
    put(&mut result, "locked", page.locked.as_ref())?;
    Ok(result)
}

fn membership_key(kind: &str, text: Option<&str>, hash: Option<&str>) -> Option<String> {
    if kind == LOCKED {
        None
    } else if matches!(kind, "image" | "file") {
        hash.map(|hash| format!("{kind}/sha256:{hash}"))
    } else if let Some(text) = text {
        Some(format!("{kind}/text:{:x}", Sha256::digest(text.as_bytes())))
    } else {
        hash.map(|hash| format!("{kind}/text:{hash}"))
    }
}

fn item_fields(
    conn: &Connection,
    item: &LibraryItem,
    cloud: bool,
) -> Result<(Fields, Vec<String>)> {
    if !item_uid(&item.uid)
        || item.aliases.iter().any(|a| !item_uid(a))
        || item
            .title
            .as_ref()
            .and_then(|v| v.v.as_ref())
            .is_some_and(|s| s.len() > 4096)
        || item.keys.iter().any(|key| key.len() > 128)
    {
        return Err(bad_page());
    }
    let mut result = Fields::new();
    let mut match_keys = BTreeSet::new();
    for k in &item.keys {
        let (cat, key) = k.split_once('/').ok_or_else(bad_page)?;
        if !hex(cat, 32) {
            return Err(bad_page());
        }
        let cat = canonical(conn, CATEGORY, cat)?;
        if !private(conn, &cat)? {
            match_keys.insert(format!("{cat}/{key}"));
        }
    }
    let fingerprint = item
        .content
        .as_ref()
        .and_then(|c| membership_key(&c.v.kind, c.v.text.as_deref(), c.v.sha256.as_deref()));
    for (cat, member) in &item.memberships {
        if !is_member(cat) {
            return Err(bad_page());
        }
        let cat = canonical(conn, CATEGORY, cat)?;
        if !private(conn, &cat)? {
            if result
                .get(&cat)
                .is_none_or(|prev| (&prev.t, prev.v == "true") < (&member.t, member.v))
            {
                put(&mut result, &cat, Some(member))?;
            }
            if cat != "all" && item.keys.is_empty() && member.v {
                if let Some(key) = &fingerprint {
                    match_keys.insert(format!("{cat}/{key}"));
                }
            }
        }
    }
    if let Some(c) = &item.content {
        validate_content(&c.v, cloud)?;
        let content = Stamped {
            v: stored_content(&c.v)?,
            t: c.t.clone(),
        };
        put(&mut result, "content", Some(&content))?;
    }
    put(&mut result, "title", item.title.as_ref())?;
    put(&mut result, "favorite", item.favorite.as_ref())?;
    put(&mut result, "deleted", item.deleted.as_ref())?;
    put(&mut result, "withdrawn", item.withdrawn.as_ref())?;
    if let Some(t) = item
        .meta_t
        .as_ref()
        .or_else(|| item.content.as_ref().map(|c| &c.t))
    {
        put(
            &mut result,
            "origin",
            item.origin
                .as_ref()
                .map(|v| Stamped { v, t: t.clone() })
                .as_ref(),
        )?;
        put(
            &mut result,
            "app",
            item.app
                .as_ref()
                .map(|v| Stamped { v, t: t.clone() })
                .as_ref(),
        )?;
        put(
            &mut result,
            "created",
            item.created
                .as_ref()
                .map(|v| Stamped { v, t: t.clone() })
                .as_ref(),
        )?;
    }
    Ok((result, match_keys.into_iter().collect()))
}

fn available_payload(
    conn: &Connection,
    item: Option<&Item>,
    c: &LibraryContent,
    completed: Option<(&str, &Path)>,
) -> Result<Option<Payload>> {
    if let Some(text) = &c.text {
        return Ok(Some(match c.kind.as_str() {
            "text" | LOCKED => Payload::Text(text.clone()),
            "link" => Payload::Url(text.clone()),
            "color" => Payload::Hex(text.clone()),
            _ => return Err(bad_page()),
        }));
    }
    let (Some(hash), Some(size)) = (c.sha256.as_deref(), c.size) else {
        return Ok(None);
    };
    if !is_file(c) {
        let Some((_, path)) = completed.filter(|(digest, _)| *digest == hash) else {
            if let Some(item) = item {
                if let Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) = &item.payload
                {
                    if text.len() as u64 == size
                        && format!("{:x}", Sha256::digest(text.as_bytes())) == hash
                    {
                        return Ok(Some(item.payload.clone()));
                    }
                }
            }
            return Ok(None);
        };
        if size > crate::DEFAULT_MAX_TEXT_BYTES as u64 {
            return Err(bad_page());
        }
        let text = std::fs::read_to_string(path).map_err(ShelfError::from)?;
        return Ok(Some(match c.kind.as_str() {
            "text" => Payload::Text(text),
            "link" => Payload::Url(text),
            "color" => Payload::Hex(text),
            _ => return Err(bad_page()),
        }));
    }
    let path = if let Some((_, path)) = completed.filter(|(digest, _)| *digest == hash) {
        Some(path.to_owned())
    } else if let Some(Item {
        payload:
            Payload::File {
                path,
                sha256: Some(existing),
                ..
            },
        ..
    }) = item
    {
        (existing.eq_ignore_ascii_case(hash) && path.metadata().is_ok_and(|m| m.len() == size))
            .then(|| path.clone())
    } else {
        None
    };
    let path = match path {
        Some(path) => Some(path),
        None => {
            let mut q = conn
                .prepare_cached(
                    "SELECT file_path FROM items WHERE sha256 = ?1 AND file_size = ?2
                 AND (secret_concealed = 0 OR sealed != 0) AND file_path IS NOT NULL LIMIT 16",
                )
                .db()?;
            let mut rows = q.query(params![hash, to_db(size)]).db()?;
            let mut found = None;
            while let Some(row) = rows.next().db()? {
                let path = PathBuf::from(row.get::<_, String>(0).db()?);
                if path.metadata().is_ok_and(|m| m.len() == size) {
                    found = Some(path);
                    break;
                }
            }
            found
        }
    };
    Ok(path.map(|path| Payload::File {
        path,
        name: c.name.clone().unwrap_or_else(|| "file".into()),
        size,
        mime: c
            .mime
            .clone()
            .unwrap_or_else(|| "application/octet-stream".into()),
        sha256: Some(hash.into()),
    }))
}

fn apply_formats(conn: &Connection, id: &ItemId, c: &LibraryContent) -> Result<bool> {
    let current: BTreeMap<String, String> = {
        let mut q = conn
            .prepare_cached("SELECT format, lower(hex(data)) FROM item_formats WHERE item_id = ?1")
            .db()?;
        let rows = q.query_map([&id.0], |r| Ok((r.get(0)?, r.get(1)?))).db()?;
        rows.collect::<rusqlite::Result<_>>().db()?
    };
    if current == c.formats {
        return Ok(false);
    }
    conn.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
        .db()?;
    let mut q = conn
        .prepare_cached("INSERT INTO item_formats(item_id, format, data) VALUES (?1, ?2, ?3)")
        .db()?;
    for (name, value) in &c.formats {
        q.execute(params![id.0, name, hex_bytes(value)?]).db()?;
    }
    Ok(true)
}

fn project_item(
    conn: &Connection,
    uid: &str,
    fields: &Fields,
    completed: Option<(&str, &Path)>,
    events: &mut Vec<ShelfEvent>,
    removed: &mut Vec<PathBuf>,
) -> Result<bool> {
    let old = conn
        .prepare_cached(&format!("SELECT {COLS} FROM items WHERE sync_uid = ?1"))
        .db()?
        .query_row([uid], super::row_to_item_raw)
        .optional()
        .db()?;
    let was_sealed = match &old {
        Some(item) => locked::is_sealed(conn, &item.id.0)?,
        None => false,
    };
    if old.as_ref().is_some_and(|i| i.secret_concealed && !was_sealed) {
        return Ok(false);
    }
    let mut cats = match &old {
        Some(item) => private_memberships(conn, &item.id.0)?,
        None => BTreeSet::new(),
    };
    let all_private = private(conn, "all")?;
    let all_membership = fields.get("all");
    let mut in_all = if all_private || all_membership.is_none() {
        old.as_ref().is_some_and(|item| !item.hidden_from_history)
    } else {
        all_membership.is_some_and(|member| member.v == "true")
    };
    if deleted(fields) || withdrawn(fields) {
        if let Some(item) = old {
            let keep_all = all_private && in_all;
            if !withdrawn(fields) && !item.payload.is_pending() && (!cats.is_empty() || keep_all) {
                split_private_copy(conn, uid, &item, &cats, keep_all)?;
                events.push(ShelfEvent::Changed(item.id));
            } else {
                let Item {
                    payload,
                    thumb,
                    link_meta,
                    ..
                } = item;
                if let Payload::File { path, .. } = payload {
                    removed.push(path);
                }
                removed.extend(thumb);
                if let Some(link) = link_meta {
                    removed.extend(link.image);
                    removed.extend(link.favicon);
                }
                conn.prepare_cached("DELETE FROM items WHERE id = ?1")
                    .db()?
                    .execute([&item.id.0])
                    .db()?;
                events.push(ShelfEvent::Removed(item.id));
            }
        }
        return Ok(false);
    }
    let mut waiting_category = false;
    let mut collection_gone = false;
    let mut has_shared_cat = false;
    for (field, v) in fields {
        if field != "all" && is_member(field) && v.v == "true" {
            let category = canonical(conn, CATEGORY, field)?;
            if let Some(id) = local_id(conn, CATEGORY, &category)? {
                if !private(conn, &category)? {
                    cats.insert(id);
                    has_shared_cat = true;
                }
            } else {
                let tombstone = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM library_objects WHERE kind = 0 AND uid = ?1 AND removed_at IS NOT NULL)",
                    [&category], |r| r.get::<_, bool>(0),
                ).db()?;
                waiting_category |= !tombstone;
                collection_gone |= tombstone
                    && all_membership.is_none_or(|all| {
                        self::fields(conn, CATEGORY, &category)
                            .is_ok_and(|c| c.get("deleted").is_some_and(|d| d.t > all.t))
                    });
            }
        }
    }
    if !all_private {
        // Deleting a collection never deletes its items: one it was the last place of is in All
        // again, on every device by the same rule. Only this device knows of a private one.
        let kept_here = fields
            .get(super::library_sync_schema::ALL_KEPT)
            .is_some_and(|kept| all_membership.is_some_and(|all| all.t <= kept.v));
        in_all |= (cats.is_empty() && collection_gone) || (!has_shared_cat && kept_here);
    }
    // Clearing old history never takes a starred item, whatever its age.
    let starred = get::<bool>(fields, "favorite")?.is_some_and(|star| star.v);
    if !all_private && all_membership.is_some() && !starred {
        let local_cutoff = super::schema::get_meta(conn, "library_all_max_age")
            .db()?
            .and_then(|age| age.parse::<u64>().ok())
            .map(|age| {
                let cutoff = crate::now_secs().saturating_sub(age).saturating_mul(1000);
                (cutoff, crate::retention::text_ages(age))
            });
        let created = get::<u64>(fields, "created")?;
        let retained_out = fields.get("local:all_retained").is_some_and(|retained| {
            all_membership.is_some_and(|member| member.t.as_str() <= retained.v.as_str())
        });
        let aged = local_cutoff
            .zip(created)
            .is_some_and(|((cutoff, _), created)| created.v <= cutoff);
        let text_ages = local_cutoff.is_none_or(|(_, text_ages)| text_ages);
        // Like here, a protected item stays until somebody deletes it, and text until there is
        // too much of it.
        in_all &= !retained_out
            && !(aged
                && get::<LibraryContent>(fields, "content")?.is_none_or(|content| {
                    let is_text = matches!(content.v.kind.as_str(), "text" | "link" | "color");
                    content.v.secret.is_none() && (text_ages || !is_text)
                }));
    }
    let in_no_place = !in_all && cats.is_empty();
    if in_no_place && (all_membership.is_some() || all_private) && !waiting_category {
        if let Some(item) = old {
            conn.execute("DELETE FROM items WHERE id = ?1", [&item.id.0])
                .db()?;
            if let Payload::File { path, .. } = item.payload {
                removed.push(path);
            }
            removed.extend(item.thumb);
            if let Some(link) = item.link_meta {
                removed.extend(link.image);
                removed.extend(link.favicon);
            }
            events.push(ShelfEvent::Removed(item.id));
        }
        return Ok(false);
    }
    if in_no_place && !old.as_ref().is_some_and(|item| item.payload.is_pending()) {
        if let Some(item) = old {
            if remove_memberships(conn, &item.id.0, &cats)? {
                events.push(ShelfEvent::Changed(item.id));
            }
        }
        let blob = get::<LibraryContent>(fields, "content")?
            .is_some_and(|s| s.v.text.is_none() && s.v.sha256.is_some());
        return Ok(waiting_category && blob);
    }
    let Some(content) = get::<LibraryContent>(fields, "content")? else {
        return Ok(false);
    };
    let c = content.v;
    let sealed = c.kind == LOCKED;
    let secret = c.secret.as_deref().filter(|_| sealed).map(|name| {
        SecretKind::parse(name).unwrap_or(if is_file(&c) {
            SecretKind::ProtectedFile
        } else {
            SecretKind::ProtectedNote
        })
    });
    let payload = match available_payload(conn, old.as_ref(), &c, completed)? {
        Some(payload) => payload,
        None => match (&c.sha256, c.size) {
            (Some(sha256), Some(size))
                if is_file(&c)
                    && old.as_ref().is_none_or(|item| item.payload.is_pending()) =>
            {
                Payload::PendingFile {
                    name: c.name.clone().unwrap_or_else(|| "file".into()),
                    size,
                    mime: c
                        .mime
                        .clone()
                        .unwrap_or_else(|| "application/octet-stream".into()),
                    sha256: sha256.clone(),
                }
            }
            _ => {
                if let Some(item) = old.filter(|_| sealed) {
                    // What is here is hidden now, and replaced when the encrypted file arrives.
                    if locked::hide_item(conn, &item.id.0, &cats)? {
                        events.push(ShelfEvent::Removed(item.id));
                    }
                }
                return Ok(c.sha256.is_some() && c.size.is_some());
            }
        },
    };
    let pending = payload.is_pending();
    let title = get::<Option<String>>(fields, "title")?
        .and_then(|s| s.v)
        .filter(|_| !sealed || secret.is_some());
    let favorite = get::<bool>(fields, "favorite")?.is_some_and(|s| s.v);
    let kind = match (c.kind.as_str(), c.mime.as_deref()) {
        ("file", Some(mime)) if mime.starts_with("video/") => Kind::Video,
        (LOCKED, _) if is_file(&c) && secret.is_none() => Kind::File,
        (LOCKED, _) => Kind::Text,
        _ => kind_from_str(&c.kind).ok_or_else(bad_page)?,
    };
    let existed = old.is_some();
    if let Some(item) = old.as_ref().filter(|_| sealed != was_sealed) {
        if let Payload::File { path, .. } = &item.payload {
            removed.push(path.clone());
        }
        removed.extend(item.thumb.clone());
        if let Some(link) = &item.link_meta {
            removed.extend(link.image.iter().chain(&link.favicon).cloned());
        }
    }
    let (item, mut changed) = if let Some(mut item) = old {
        let content_changed = item.payload != payload
            || item.kind != kind
            || ((sealed || was_sealed) && item.secret_kind != secret);
        let keep_thumb = item.payload == payload
            || matches!(
                (&item.payload, &payload),
                (Payload::PendingFile { sha256: old, .. }, Payload::PendingFile { sha256: new, .. })
                    | (Payload::PendingFile { sha256: old, .. }, Payload::File { sha256: Some(new), .. })
                    if old == new
            );
        let rich_changed = apply_formats(conn, &item.id, &c)?;
        if content_changed
            || item.custom_title != title
            || item.favorite != favorite
            || rich_changed
        {
            item.payload = payload;
            item.kind = kind;
            item.custom_title = title;
            item.favorite = favorite;
            item.secret_kind = secret;
            item.secret_concealed = secret.is_some();
            let col = Cols::of(&item)?;
            conn.execute(
                "UPDATE items SET kind = ?2, ptype = ?3, text = ?4, file_path = ?5, file_name = ?6,
                    file_size = ?7, mime = ?8, sha256 = ?9, custom_title = ?10, favorite = ?11,
                    dedupe_key = ?12, search_body = ?13, is_code = ?14, has_rich = ?15,
                    starred_at = CASE WHEN ?11 THEN COALESCE(starred_at, ?16) END,
                    thumb = CASE WHEN ?19 THEN thumb END,
                    thumb_bytes = CASE WHEN ?19 THEN thumb_bytes END,
                    link_present = CASE WHEN ?17 THEN 0 ELSE link_present END,
                    sync_touch = sync_touch + ?18
                 WHERE id = ?1",
                params![
                    item.id.0,
                    kind.as_str(),
                    col.ptype,
                    col.text,
                    col.file_path,
                    col.file_name,
                    col.file_size,
                    col.mime,
                    col.sha256,
                    item.custom_title,
                    favorite,
                    dedupe_key(&item.payload),
                    search_body(&item),
                    library::payload_is_code(&item.payload),
                    !sealed && !c.formats.is_empty(),
                    now_ms_db(),
                    content_changed,
                    rich_changed,
                    keep_thumb,
                ],
            )
            .db()?;
            (item, true)
        } else {
            (item, false)
        }
    } else {
        let mut origin = Origin::device(
            get::<String>(fields, "origin")?.map_or_else(|| "Computer".into(), |s| s.v),
        );
        if let Some(app) = get::<Option<String>>(fields, "app")?.and_then(|s| s.v) {
            origin.app = Some(SourceApp {
                name: app,
                icon_png: None,
                key: None,
            });
        }
        let item = insert_row_with_uid(
            conn,
            NewItem {
                kind,
                lane: if sealed && secret.is_none() {
                    Lane::Locked
                } else {
                    Lane::Clipboard
                },
                payload,
                origin,
                created_at: get::<u64>(fields, "created")?
                    .map_or_else(crate::now_secs, |c| c.v / 1000),
                expires_at: None,
                favorite,
                category: cats.first().cloned().map(CategoryId),
                thumb: None,
                custom_title: title,
                secret_kind: None,
                secret_concealed: false,
            },
            None,
            None,
            Some(uid),
            !in_all,
        )?;
        if !c.formats.is_empty() {
            apply_formats(conn, &item.id, &c)?;
            conn.execute(
                "UPDATE items SET has_rich = ?2 WHERE id = ?1",
                params![item.id.0, !sealed],
            )
            .db()?;
        }
        (item, true)
    };
    if sealed != was_sealed || (sealed && changed) {
        let app = get::<Option<String>>(fields, "app")?.and_then(|s| s.v);
        match secret {
            Some(secret) => locked::mark_secret(conn, &item, secret, app.as_deref())?,
            None => locked::mark_sealed(conn, &item.id.0, sealed, app.as_deref())?,
        }
        changed = true;
    }
    let mut add = conn.prepare_cached(
        "INSERT OR IGNORE INTO item_categories(item_id, category_id, added_at) VALUES (?1, ?2, ?3)",
    ).db()?;
    for cat in &cats {
        if existed
            || item
                .category
                .as_ref()
                .is_none_or(|primary| primary.0 != *cat)
        {
            changed |= add.execute(params![item.id.0, cat, now_ms_db()]).db()? != 0;
        }
    }
    if existed {
        changed |= remove_memberships(conn, &item.id.0, &cats)?;
    }
    if item.hidden_from_history == in_all {
        conn.execute(
            "UPDATE items SET hidden_from_history = ?2 WHERE id = ?1",
            params![item.id.0, !in_all],
        )
        .db()?;
        changed = true;
    }
    if changed {
        events.push(if existed {
            ShelfEvent::Changed(item.id)
        } else {
            ShelfEvent::Added(item.id)
        });
    }
    Ok(pending)
}

fn normalize_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn read_category(conn: &Connection, uid: String) -> Result<Option<LibraryCollection>> {
    if private(conn, &uid)? {
        return Ok(None);
    }
    let f = fields(conn, CATEGORY, &uid)?;
    let name = get::<String>(&f, "name")?;
    let mut keys = Vec::new();
    if let Some(name) = &name {
        if !deleted_collection(&f) && category_matches(conn, &name.v)?.as_slice() == [uid.as_str()]
        {
            keys.push(normalize_key(&name.v));
        }
    }
    Ok(Some(LibraryCollection {
        name,
        color: get(&f, "color")?,
        order: get(&f, "order")?,
        deleted: get(&f, "deleted")?,
        cloud: get(&f, "cloud")?,
        drive_removed: get(&f, "drive_removed")?,
        locked: get(&f, "locked")?,
        vault: if uid == locked::VAULT {
            f.keys()
                .filter_map(|field| field.strip_prefix(locked::FIELD))
                .filter_map(|name| {
                    let value = get(&f, &format!("{}{name}", locked::FIELD)).transpose()?;
                    Some(value.map(|value| (name.to_owned(), value)))
                })
                .collect::<Result<_>>()?
        } else {
            BTreeMap::new()
        },
        aliases: aliases(conn, CATEGORY, &uid)?,
        keys,
        sources: owners(conn, &uid)?,
        uid,
    }))
}

fn backup_membership(uid: &str, category: &Fields) -> bool {
    if uid == "all" {
        category.get("cloud").is_some_and(|field| field.v == "true")
    } else {
        !backup_off(category) && category.contains_key("name")
    }
}

/// Whether Drive may still have a member of a collection from before its backup was turned off. If
/// that was readable, the encrypted form has to replace it.
fn kept_in_drive(member: &Stamped<String>, category: &Fields) -> bool {
    !removed_from_drive(category)
        && category
            .get("cloud")
            .is_some_and(|switched| member.t < switched.t)
}

#[derive(Clone, Copy)]
enum Route {
    Lan,
    Drive,
    Hub,
}

impl Route {
    fn follows_backup(self) -> bool {
        matches!(self, Self::Drive | Self::Hub)
    }
}

fn read_item(
    conn: &Connection,
    uid: String,
    route: Route,
    outbound: bool,
) -> Result<Option<LibraryItem>> {
    let cloud = !matches!(route, Route::Lan);
    let f = fields(conn, ITEM, &uid)?;
    if f.contains_key("local:private") {
        return Ok(None);
    }
    if cloud
        && !withdrawn(&f)
        && conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE sync_uid = ?1 AND secret_concealed = 1 AND sealed = 0)",
                [&uid],
                |row| row.get::<_, bool>(0),
            )
            .db()?
    {
        return Ok(None);
    }
    let private_all_capture = f.contains_key(super::library_sync_schema::PRIVATE_ALL_CAPTURE);
    let mut memberships = BTreeMap::new();
    let mut any_shared = false;
    let mut any_removed = false;
    let mut any_non_private = false;
    let mut withheld = false;
    let mut only_all = f.contains_key("all");
    let encrypted = matches!(route, Route::Drive) && locked_content(&f)?;
    for (field, s) in &f {
        if is_member(field) {
            only_all &= field == "all";
            let present = s.v == "true";
            let category = if route.follows_backup() {
                fields(conn, CATEGORY, field)?
            } else {
                Fields::new()
            };
            let is_private = private(conn, field)? || (field == "all" && private_all_capture);
            if !is_private {
                any_non_private = true;
            }
            if is_private
                || (outbound
                    && route.follows_backup()
                    && !backup_membership(field, &category)
                    && !(encrypted && kept_in_drive(s, &category)))
            {
                withheld |= present;
                continue;
            }
            let live = present && (!cloud || !deleted_collection(&category));
            any_shared |= live;
            any_removed |= !live;
            memberships.insert(
                field.clone(),
                Stamped {
                    v: present,
                    t: s.t.clone(),
                },
            );
        }
    }
    let redacted = withdrawn(&f) || deleted(&f);
    if !any_non_private && private_all_capture {
        return Ok(None);
    }
    if only_all && memberships.is_empty() {
        let was_backed_up = cloud && fields(conn, CATEGORY, "all")?.contains_key("cloud");
        if !redacted || !was_backed_up {
            return Ok(None);
        }
    }
    if cloud && redacted && withheld && !any_shared {
        // A delete or protection always reaches Drive and the hub, even from collections that
        // are private or backed up nowhere: a bare record without content or memberships.
        return Ok(Some(LibraryItem {
            uid: uid.clone(),
            deleted: get(&f, "deleted")?,
            withdrawn: get(&f, "withdrawn")?,
            aliases: aliases(conn, ITEM, &uid)?,
            ..LibraryItem::default()
        }));
    }
    // Leaving the last collection this route may carry still sends those removals, without
    // content. Only an item with nothing left to send on this route is withheld entirely.
    if !any_shared && ((withheld && memberships.is_empty()) || (!any_removed && !redacted)) {
        return Ok(None);
    }
    // An item that is only in History tells the others no more than where it was removed.
    let hidden = redacted || !any_shared;
    let mut content = None;
    if !hidden {
        if let Some(mut s) = get::<LibraryContent>(&f, "content")? {
            if (s.v.kind != LOCKED || s.v.secret.is_some()) && locked::withheld(conn, &uid)? {
                // This device is about to encrypt it.
                return Ok(None);
            }
            if matches!(s.v.kind.as_str(), "file" | "image") && s.v.sha256.is_none() {
                // A file originally stored by reference may never have had a digest. Only
                // announce it if we can read it. Its absence cannot become a delete.
                if let Some(item) = query_one(conn, "WHERE sync_uid = ?1", &[&uid])? {
                    if let Payload::File { path, size, .. } = item.payload {
                        if let Ok(mut file) = File::open(path) {
                            let mut digest = Sha256::new();
                            if io::copy(&mut file, &mut digest).is_ok_and(|read| read == size) {
                                s.v.sha256 = Some(format!("{:x}", digest.finalize()));
                            }
                        }
                    }
                }
                if s.v.sha256.is_none() {
                    return Ok(None);
                }
            }
            if cloud && !is_file(&s.v) && s.v.text.is_none() {
                // A large text received on the LAN initially has only its file-style digest.
                // Publish the verified text inline so replacing state also erases the old text.
                let Some(item) = query_one(
                    conn,
                    "WHERE sync_uid = ?1 AND secret_concealed = 0",
                    &[&uid],
                )?
                else {
                    return Ok(None);
                };
                let text = match item.payload {
                    Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => text,
                    Payload::File { .. } | Payload::PendingFile { .. } => return Ok(None),
                };
                if s.v.size != Some(text.len() as u64)
                    || s.v.sha256.as_deref()
                        != Some(format!("{:x}", Sha256::digest(text.as_bytes())).as_str())
                {
                    return Ok(None);
                }
                s.v.sha256 = None;
                s.v.size = None;
                s.v.text = Some(text);
            }
            s.v = output_content(s.v, cloud)?;
            content = Some(s);
        }
    }
    let keys = if redacted || (cloud && hidden) {
        Vec::new()
    } else {
        keys(conn, ITEM, &uid)?
            .into_iter()
            .filter(|key| {
                key.split_once('/')
                    .is_some_and(|(cat, _)| memberships.contains_key(cat))
            })
            .collect()
    };
    Ok(Some(LibraryItem {
        content,
        title: if hidden { None } else { get(&f, "title")? },
        favorite: if hidden { None } else { get(&f, "favorite")? },
        memberships,
        deleted: get(&f, "deleted")?,
        withdrawn: get(&f, "withdrawn")?,
        origin: if hidden {
            None
        } else {
            get::<String>(&f, "origin")?.map(|s| s.v)
        },
        app: if hidden {
            None
        } else {
            get::<Option<String>>(&f, "app")?.and_then(|s| s.v)
        },
        created: if hidden {
            None
        } else {
            get::<u64>(&f, "created")?.map(|s| s.v)
        },
        meta_t: if hidden {
            None
        } else {
            f.get("origin").map(|s| s.t.clone())
        },
        aliases: aliases(conn, ITEM, &uid)?,
        keys,
        uid,
    }))
}

pub(super) fn begin_session(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction().db()?;
    rotate_session(&tx, now_ms_db(), false)?;
    tx.commit().db()
}

pub(super) fn rotate_session(conn: &Connection, now: i64, reset: bool) -> Result<()> {
    if reset {
        conn.execute("DELETE FROM library_sessions", []).db()?;
    } else {
        conn.execute(
            "UPDATE library_sessions SET ended_rev = (SELECT rev FROM library_state), ended_at = ?1
                      WHERE epoch = (SELECT epoch FROM library_state)",
            [now],
        )
        .db()?;
        conn.execute(
            "DELETE FROM library_sessions WHERE ended_at < ?1",
            [now - RETENTION],
        )
        .db()?;
    }
    conn.execute_batch("UPDATE library_state SET epoch = lower(hex(randomblob(8)));
                        INSERT INTO library_sessions(epoch, started_rev) SELECT epoch, rev FROM library_state;").db()
}

fn prune(conn: &Connection, now: i64) -> Result<bool> {
    let removed = conn
        .execute(
            "DELETE FROM library_objects WHERE removed_at < ?1",
            [now - RETENTION],
        )
        .db()?;
    if removed != 0 {
        rotate_session(conn, now, true)?;
    }
    Ok(removed != 0)
}

fn state(conn: &Connection) -> Result<(String, i64)> {
    conn.query_row("SELECT epoch, rev FROM library_state", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .db()
}

fn cursor_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[derive(Clone, Copy)]
struct Scan {
    base: i64,
    high: i64,
    phase: i64,
    uid: bool,
}

fn parse_since(
    conn: &Connection,
    since: Option<&str>,
    rev: i64,
) -> Result<Option<(Scan, String, String)>> {
    let Some(since) = since else { return Ok(None) };
    let mut parts = since.split('.');
    let session = parts.next().unwrap_or_default();
    if !hex(session, 16) {
        return Ok(None);
    }
    let bounds = conn
        .query_row(
            "SELECT started_rev, COALESCE(ended_rev, ?2) FROM library_sessions WHERE epoch = ?1",
            params![session, rev],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .db()?;
    Ok(bounds
        .and_then(|(start, end)| parse_session(parts, start, end, rev))
        .map(|(scan, last)| (scan, last, session.to_owned())))
}

fn parse_session(
    mut tokens: std::str::Split<'_, char>,
    start: i64,
    end: i64,
    rev: i64,
) -> Option<(Scan, String)> {
    let base = tokens.next()?.parse::<i64>().ok()?;
    if !(0..=rev).contains(&base) {
        return None;
    }
    let Some(high) = tokens.next() else {
        if !(start..=end).contains(&base) {
            return None;
        }
        return Some((
            Scan {
                base,
                high: rev,
                phase: CATEGORY,
                uid: false,
            },
            String::new(),
        ));
    };
    let high = high.parse().ok()?;
    let phase = tokens.next()?.parse().ok()?;
    let uid = tokens.next()?.to_owned();
    if tokens.next().is_some()
        || !(base.max(start)..=end).contains(&high)
        || !matches!(phase, CATEGORY | ITEM)
        || !(uid.is_empty() || item_uid(&uid) || pseudo(&uid))
    {
        return None;
    }
    Some((
        Scan {
            base,
            high,
            phase,
            uid: true,
        },
        uid,
    ))
}

pub(super) fn migrate_pending_files(conn: &Connection) -> Result<()> {
    super::library_sync_schema::ensure_sealed(conn)?;
    conn.execute_batch(
        "CREATE INDEX items_file_hash ON items(sha256, file_size) WHERE file_path IS NOT NULL;
         CREATE TRIGGER library_pending_delete AFTER DELETE ON items
         WHEN old.ptype = 'pending_file' AND (SELECT applying = 0 FROM library_state)
         BEGIN
             DELETE FROM library_pending WHERE uid = old.sync_uid;
         END;
         UPDATE library_state SET applying = 1;",
    )
    .db()?;
    let mut after = String::new();
    let mut next = conn
        .prepare_cached("SELECT uid FROM library_pending WHERE uid > ?1 ORDER BY uid LIMIT 1")
        .db()?;
    while let Some(uid) = next
        .query_row([&after], |r| r.get::<_, String>(0))
        .optional()
        .db()?
    {
        let merged = fields(conn, ITEM, &uid)?;
        if !deleted(&merged) && !withdrawn(&merged) {
            project_item(conn, &uid, &merged, None, &mut Vec::new(), &mut Vec::new())?;
        }
        after = uid;
    }
    conn.execute_batch("UPDATE library_state SET applying = 0;")
        .db()?;
    Ok(())
}

impl SqliteStore {
    /// Use the stable certificate fingerprint as the local HLC writer identity.
    pub fn library_set_device(&self, id: &str) -> Result<()> {
        if !hex(id, 64) {
            return Err(bad_page());
        }
        self.lock()
            .execute("UPDATE library_state SET device = ?1", [&id[..16]])
            .db()?;
        Ok(())
    }

    pub fn library_tip(&self) -> Result<String> {
        let (epoch, rev) = state(&self.lock())?;
        Ok(format!("{epoch}.{rev}"))
    }

    pub fn library_changes(&self, since: Option<&str>, limit: usize) -> Result<LibraryPage> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let (mut epoch, mut rev) = state(&tx)?;
        if prune(&tx, now_ms_db())? {
            (epoch, rev) = state(&tx)?;
        }
        let parsed = parse_since(&tx, since, rev)?;
        let full = parsed.is_none();
        let (scan, last, supplied_session) = parsed.unwrap_or((
            Scan {
                base: 0,
                high: rev,
                phase: CATEGORY,
                uid: false,
            },
            String::new(),
            epoch.clone(),
        ));
        let limit = limit.clamp(1, LIBRARY_PAGE_LIMIT);
        let mut page = LibraryPage {
            v: 1,
            full,
            ..LibraryPage::default()
        };
        let mut count = 0;
        let mut bytes = 0;
        let mut last_key = (scan.phase, last);
        for kind in scan.phase..=ITEM {
            let start = if kind == scan.phase && scan.uid {
                last_key.1.as_str()
            } else {
                ""
            };
            let mut q = tx.prepare_cached(
                "SELECT uid FROM library_objects WHERE kind = ?1 AND uid > ?2 AND rev > ?3 AND rev <= ?4
                 ORDER BY uid",
            ).db()?;
            let mut rows = q.query(params![kind, start, scan.base, scan.high]).db()?;
            while let Some(row) = rows.next().db()? {
                let uid: String = row.get(0).db()?;
                if count == limit {
                    page.more = true;
                    break;
                }
                if kind == CATEGORY {
                    if let Some(mut category) = read_category(&tx, uid.clone())? {
                        self.add_keys(&tx, &mut category);
                        bytes += json(&category)?.len();
                        if bytes > 4 * 1024 * 1024 && count > 0 {
                            page.more = true;
                            break;
                        }
                        page.collections.push(category);
                    }
                } else if let Some(item) = read_item(&tx, uid.clone(), Route::Lan, true)? {
                    bytes += json(&item)?.len();
                    if bytes > 4 * 1024 * 1024 && count > 0 {
                        page.more = true;
                        break;
                    }
                    page.items.push(item);
                }
                last_key = (kind, uid);
                count += 1;
            }
            if page.more {
                break;
            }
        }
        let result_epoch = if scan.uid { &supplied_session } else { &epoch };
        page.cursor = if page.more {
            format!(
                "{result_epoch}.{}.{}.{}.{}",
                scan.base, scan.high, last_key.0, last_key.1
            )
        } else {
            page.more = scan.high < rev;
            format!("{result_epoch}.{}", scan.high)
        };
        tx.commit().db()?;
        Ok(page)
    }

    pub fn library_cursor(&self, peer: &str) -> Result<Option<String>> {
        self.lock()
            .query_row(
                "SELECT cursor FROM library_source WHERE peer = ?1",
                [peer],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    pub fn library_sent_cursor(&self, peer: &str) -> Result<Option<String>> {
        self.lock()
            .query_row(
                "SELECT cursor FROM library_sent WHERE peer = ?1",
                [peer],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    pub fn library_acknowledge_push(&self, peer: &str, cursor: &str) -> Result<()> {
        if !cursor_token(cursor) {
            return Err(bad_page());
        }
        self.lock()
            .execute(
                "INSERT INTO library_sent(peer, cursor) VALUES (?1, ?2)
                             ON CONFLICT(peer) DO UPDATE SET cursor = excluded.cursor",
                params![peer, cursor],
            )
            .db()?;
        // A computer that took everything up to the tip has every local change stamped so far.
        self.lock()
            .execute(
                "INSERT INTO meta(key, value)
                 SELECT 'library_sent_stamp', stamp FROM library_state
                 WHERE epoch || '.' || rev = ?1 AND stamp != ''
                 ON CONFLICT(key) DO UPDATE SET value = max(value, excluded.value)",
                [cursor],
            )
            .db()?;
        Ok(())
    }

    pub fn library_forget(&self, peer: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute("DELETE FROM library_source WHERE peer = ?1", [peer])
            .db()?;
        tx.execute("DELETE FROM library_pending WHERE peer = ?1", [peer])
            .db()?;
        tx.execute("DELETE FROM library_sent WHERE peer = ?1", [peer])
            .db()?;
        tx.execute(
            "DELETE FROM meta WHERE key = 'library_reread:' || ?1",
            [peer],
        )
        .db()?;
        super::library_sync_schema::finish_reshare(&tx)?;
        tx.commit().db()
    }

    /// Restamp collections whose sync was turned back on once the other devices were read again,
    /// or once that took too long. Called periodically.
    pub fn library_finish_reshare(&self) -> Result<bool> {
        let mut conn = self.lock();
        if self.reshare_checked_at.load(Ordering::Relaxed) == conn.total_changes() {
            return Ok(false);
        }
        let tx = conn.transaction().db()?;
        let restamped = super::library_sync_schema::finish_reshare(&tx)?;
        let pending = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM library_fields WHERE kind = 0 AND field = ?1)",
                [super::library_sync_schema::RESHARE],
                |row| row.get(0),
            )
            .db()?;
        tx.commit().db()?;
        let checked_at = if pending {
            u64::MAX
        } else {
            conn.total_changes()
        };
        self.reshare_checked_at.store(checked_at, Ordering::Relaxed);
        Ok(restamped)
    }

    pub fn apply_library_page(&self, peer: &str, page: &LibraryPage) -> Result<Vec<String>> {
        self.merge_library_page(peer, page, Some(true))
    }

    /// A dial-only member owns push progress. Reordered POSTs merge normally and do not
    /// replace the independent pull cursor for that member.
    pub fn apply_library_push(&self, peer: &str, page: &LibraryPage) -> Result<Vec<String>> {
        self.merge_library_page(peer, page, Some(false))
    }

    /// Merges records in one transaction. Collections apply before the items in the same call.
    pub fn cloud_apply(
        &self,
        records: impl IntoIterator<Item = CloudRecord>,
        aggregate: bool,
    ) -> Result<()> {
        let mut page = LibraryPage {
            v: 1,
            cursor: "0000000000000000.0".into(),
            ..LibraryPage::default()
        };
        for record in records {
            match record {
                CloudRecord::Collection(record) => page.collections.push(*record),
                CloudRecord::Item(record) => page.items.push(*record),
            }
        }
        self.merge_library_page(if aggregate { "" } else { CLOUD_PENDING }, &page, None)?;
        Ok(())
    }

    /// Track only local field writes. The queue is transactional and exists only while there
    /// are other devices on the hub. Upload selection and acknowledgement are independent.
    pub fn hub_capture(&self, enable: bool) -> Result<()> {
        let conn = self.lock();
        if !enable {
            return conn
                .execute_batch(
                    "DROP TRIGGER IF EXISTS temp.hub_insert;
                 DROP TRIGGER IF EXISTS temp.hub_update;
                 DROP TABLE IF EXISTS temp.hub_changes;",
                )
                .db();
        }
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS hub_changes (
                kind INTEGER NOT NULL, uid TEXT NOT NULL, stamp TEXT NOT NULL, PRIMARY KEY (kind, uid)
             ) WITHOUT ROWID;",
        ).db()?;
        for (trigger, operation) in [("hub_insert", "INSERT"), ("hub_update", "UPDATE")] {
            conn.execute_batch(&format!(
                "CREATE TEMP TRIGGER IF NOT EXISTS {trigger} AFTER {operation} ON main.library_fields
                 WHEN (SELECT applying = 0 AND stamp = new.stamp FROM main.library_state)
                 BEGIN
                    INSERT INTO hub_changes SELECT new.kind, new.uid, new.stamp
                    WHERE (SELECT count(*) FROM hub_changes) < 1024
                    ON CONFLICT(kind, uid) DO UPDATE SET stamp = excluded.stamp;
                 END;"
            )).db()?;
        }
        Ok(())
    }

    pub fn hub_has_changes(&self) -> Result<bool> {
        self.lock()
            .query_row("SELECT EXISTS(SELECT 1 FROM temp.hub_changes)", [], |row| {
                row.get(0)
            })
            .db()
    }

    pub fn hub_take_records(&self, mut send: impl FnMut(CloudRecord) -> bool) -> Result<()> {
        let conn = self.lock();
        let mut query = conn.prepare(
            "WITH changed AS (
                SELECT kind, uid, stamp FROM temp.hub_changes h WHERE EXISTS (
                    SELECT 1 FROM library_fields f WHERE f.kind = h.kind AND f.uid = h.uid AND f.stamp = h.stamp
                )
             )
             SELECT kind, uid FROM changed
             UNION
             SELECT 1, m.uid FROM changed h
             JOIN library_fields c ON c.kind = 0 AND c.uid = h.uid AND c.field = 'cloud'
                 AND c.value = 'true' AND c.stamp = h.stamp
             JOIN library_fields m ON m.kind = 1 AND m.field = h.uid AND m.value = 'true'
             WHERE h.kind = 0
             ORDER BY 1, 2",
        ).db()?;
        let mut rows = query.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            if let Some(record) =
                self.wire_record(&conn, row.get(0).db()?, row.get(1).db()?, true, Route::Hub)?
            {
                if !send(record) {
                    break;
                }
            }
        }
        drop(rows);
        conn.execute("DELETE FROM temp.hub_changes", []).db()?;
        Ok(())
    }

    pub fn set_library_clock_offset(&self, offset_ms: i64) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let previous = tx
            .query_row(CLOCK_OFFSET, [], |row| row.get::<_, i64>(0))
            .db()?;
        if previous != offset_ms {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES ('library_clock_offset', ?1)",
                [offset_ms.to_string()],
            )
            .db()?;
            let corrected = now_ms_db().saturating_add(offset_ms);
            tx.execute(
                "UPDATE library_state SET millis = ?1, counter = 0 WHERE millis > ?1 + 2000",
                [corrected],
            )
            .db()?;
        }
        tx.commit().db()
    }

    pub fn cloud_validate(&self, record: &CloudRecord) -> Result<()> {
        match record {
            CloudRecord::Collection(record) => {
                category_fields(record)?;
            }
            CloudRecord::Item(record) => {
                item_fields(&self.lock(), record, true)?;
            }
        }
        Ok(())
    }

    pub fn cloud_dirty_record(&self, kind: i64, uid: &str) -> Result<CloudRow> {
        let conn = self.lock();
        let local = conn
            .query_row(
                "SELECT COALESCE((SELECT substr(f.stamp, 19) = library_state.device
               FROM library_fields f, library_state WHERE f.kind = ?1 AND f.uid = ?2
               AND f.stamp != '' ORDER BY f.stamp DESC LIMIT 1), 0)",
                params![kind, uid],
                |r| r.get(0),
            )
            .db()?;
        Ok(CloudRow {
            uid: uid.into(),
            record: self.wire_record(&conn, kind, uid.into(), true, Route::Drive)?,
            local,
        })
    }

    pub fn cloud_collection_uid(&self, uid: &str) -> Result<String> {
        canonical(&self.lock(), CATEGORY, uid)
    }

    pub fn cloud_collection_is_private(&self, uid: &str) -> Result<bool> {
        let conn = self.lock();
        private(&conn, &canonical(&conn, CATEGORY, uid)?)
    }

    /// Include aliases so previous Drive objects can be checked against today's switches.
    pub fn cloud_withheld_collections(&self) -> Result<BTreeSet<String>> {
        let conn = self.lock();
        let mut query = conn
            .prepare_cached(
                "WITH withheld(uid) AS (
                 SELECT uid FROM library_fields WHERE kind = 0
                   AND (field = 'local:private' OR (field = 'cloud' AND value = 'false'))
                 UNION
                 SELECT sync_uid FROM categories WHERE shared = 0 AND sync_uid IS NOT NULL
                 UNION
                 SELECT 'all' FROM meta WHERE key = 'library_all_private'
                 UNION
                 SELECT 'all' WHERE NOT EXISTS (
                     SELECT 1 FROM library_fields
                     WHERE kind = 0 AND uid = 'all' AND field = 'cloud' AND value = 'true'
                 )
             )
             SELECT uid FROM withheld
             UNION
             SELECT alias FROM library_aliases WHERE kind = 0 AND uid IN withheld",
            )
            .db()?;
        let rows = query.query_map([], |row| row.get(0)).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    /// Collections whose backup was turned off with "Remove it from Drive", with their aliases.
    /// Rows this device keeps from its previous Drive write lose their memberships in them.
    pub fn cloud_removed_collections(&self) -> Result<BTreeSet<String>> {
        let conn = self.lock();
        let uids = conn
            .prepare_cached(
                "SELECT c.uid FROM library_fields c JOIN library_fields r
                   ON r.kind = 0 AND r.uid = c.uid AND r.field = 'drive_removed'
                 WHERE c.kind = 0 AND c.field = 'cloud' AND c.value = 'false'
                   AND r.value = 'true' AND r.stamp >= c.stamp",
            )
            .db()?
            .query_map([], |row| row.get::<_, String>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        let mut removed = BTreeSet::new();
        for uid in uids {
            removed.extend(aliases(&conn, CATEGORY, &uid)?);
            removed.insert(uid);
        }
        Ok(removed)
    }

    pub fn cloud_record(&self, kind: i64, uid: &str) -> Result<Option<CloudRecord>> {
        let conn = self.lock();
        let uid = canonical(&conn, kind, uid)?;
        self.wire_record(&conn, kind, uid, true, Route::Drive)
    }

    fn wire_record(
        &self,
        conn: &Connection,
        kind: i64,
        uid: String,
        outbound: bool,
        route: Route,
    ) -> Result<Option<CloudRecord>> {
        let mut record = cloud_wire_record(conn, kind, uid, outbound, route)?;
        if let Some(CloudRecord::Collection(collection)) = &mut record {
            self.add_keys(conn, collection);
        }
        Ok(record)
    }

    /// Whether this device keeps its previous Drive row of the object unchanged: the object is
    /// still here but withheld from cloud routes, as a private collection or as an item whose
    /// remaining collections are all private or not backed up. Deleted and protected items are
    /// never kept: they publish a bare record instead.
    pub fn cloud_preserves(&self, kind: i64, uid: &str) -> Result<bool> {
        let conn = self.lock();
        let uid = canonical(&conn, kind, uid)?;
        let exists = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM library_objects WHERE kind = ?1 AND uid = ?2)",
                params![kind, uid],
                |row| row.get::<_, bool>(0),
            )
            .db()?;
        if !exists || cloud_wire_record(&conn, kind, uid.clone(), true, Route::Drive)?.is_some() {
            return Ok(false);
        }
        if kind == CATEGORY {
            return Ok(
                private(&conn, &uid)? && !removed_from_drive(&fields(&conn, CATEGORY, &uid)?)
            );
        }
        let f = fields(&conn, ITEM, &uid)?;
        if withdrawn(&f) || deleted(&f) {
            return Ok(false);
        }
        if locked::withheld(&conn, &uid)? {
            return Ok(true);
        }
        for (field, s) in &f {
            if is_member(field) && s.v == "true" {
                let category = fields(&conn, CATEGORY, field)?;
                // A collection removed from Drive keeps nothing there, and All has nothing there
                // until its backup is first turned on.
                if removed_from_drive(&category)
                    || (field == "all" && !category.contains_key("cloud"))
                {
                    continue;
                }
                if private(&conn, field)? || !backup_membership(field, &category) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn cloud_next_record(&self, kind: i64, after: &str) -> Result<Option<CloudRow>> {
        let conn = self.lock();
        let row: Option<(String, bool)> = conn
            .query_row(
                "SELECT uid, COALESCE((SELECT substr(f.stamp, 19) = library_state.device
                FROM library_fields f, library_state WHERE f.kind = ?1 AND f.uid = o.uid
                AND f.stamp != '' ORDER BY f.stamp DESC LIMIT 1), 0)
             FROM library_objects o WHERE kind = ?1 AND uid > ?2 ORDER BY uid LIMIT 1",
                params![kind, after],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .db()?;
        row.map(|(uid, local)| {
            let record = self.wire_record(&conn, kind, uid.clone(), false, Route::Drive)?;
            Ok(CloudRow { uid, record, local })
        })
        .transpose()
    }

    pub fn pending_collection_uids(
        &self,
        category: &CategoryId,
        limit: u64,
    ) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut query = conn
            .prepare_cached(
                "SELECT i.sync_uid
             FROM (SELECT item_id FROM item_categories
                   WHERE category_id = ?1 ORDER BY added_at DESC, item_id DESC LIMIT 128) m
             JOIN items i ON i.id = m.item_id
             WHERE i.ptype = 'pending_file' AND i.file_size BETWEEN 0 AND ?2 LIMIT 16",
            )
            .db()?;
        let rows = query
            .query_map(
                params![category.0, to_db(limit.min(i64::MAX as u64))],
                |r| r.get(0),
            )
            .db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    pub fn cloud_item_uid(&self, id: &ItemId) -> Result<Option<String>> {
        self.lock()
            .query_row("SELECT sync_uid FROM items WHERE id = ?1", [&id.0], |row| {
                row.get(0)
            })
            .optional()
            .db()
            .map(Option::flatten)
    }

    pub fn set_pending_thumbnail(&self, id: &ItemId, hash: &str, path: &Path) -> Result<bool> {
        let bytes = to_db(path.metadata()?.len());
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE items SET thumb = ?3, thumb_bytes = ?4
             WHERE id = ?1 AND sha256 = ?2 AND thumb IS NULL AND secret_concealed = 0
               AND kind IN ('image', 'video')",
                params![id.0, hash, path_str(path)?, bytes],
            )
            .db()?
            != 0;
        drop(conn);
        if changed {
            self.emit(vec![ShelfEvent::Changed(id.clone())]);
        }
        Ok(changed)
    }

    pub fn cloud_pending_item(&self, uid: &str) -> Result<Option<LibraryPending>> {
        let record = {
            let conn = self.lock();
            cloud_wire_record(
                &conn,
                ITEM,
                canonical(&conn, ITEM, uid)?,
                false,
                Route::Drive,
            )?
        };
        let Some(CloudRecord::Item(item)) = record else {
            let conn = self.lock();
            let uid = canonical(&conn, ITEM, uid)?;
            return conn
                .query_row(
                    "SELECT kind, sha256, file_size, file_name FROM items
                 WHERE sync_uid = ?1 AND ptype = 'pending_file' AND (secret_concealed = 0 OR sealed != 0)",
                    [&uid],
                    |r| {
                        Ok(LibraryPending {
                            uid: uid.clone(),
                            kind: r.get(0)?,
                            sha256: r.get(1)?,
                            size: from_db(r.get(2)?),
                            name: r.get(3)?,
                        })
                    },
                )
                .optional()
                .db();
        };
        let Some(c) = item.content.map(|c| c.v) else {
            return Ok(None);
        };
        let (Some(sha256), Some(size)) = (c.sha256, c.size) else {
            return Ok(None);
        };
        Ok(Some(LibraryPending {
            uid: item.uid,
            sha256,
            size,
            kind: c.kind,
            name: c.name,
        }))
    }

    pub fn cloud_file_here(&self, pending: &LibraryPending) -> Result<bool> {
        let conn = self.lock();
        let uid = canonical(&conn, ITEM, &pending.uid)?;
        let path: Option<String> = conn.query_row(
            "SELECT file_path FROM items WHERE sync_uid = ?1 AND (sha256 = ?2 OR sha256 IS NULL)
               AND (secret_concealed = 0 OR sealed != 0)", params![uid, pending.sha256], |r| r.get(0),
        ).optional().db()?.flatten();
        Ok(path.is_some_and(|path| {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == pending.size)
        }))
    }

    pub fn cloud_thumbnail(
        &self,
        uid: &str,
        hash: &str,
    ) -> Result<Option<(ItemId, Option<PathBuf>)>> {
        let conn = self.lock();
        let uid = canonical(&conn, ITEM, uid)?;
        conn.query_row(
            "SELECT id, thumb FROM items WHERE sync_uid = ?1 AND sha256 = ?2
               AND secret_concealed = 0 AND kind IN ('image', 'video')
               AND NOT EXISTS (SELECT 1 FROM library_fields
                               WHERE kind = 1 AND uid = items.sync_uid AND field = 'local:private')
               AND (EXISTS (SELECT 1 FROM item_categories JOIN categories ON categories.id = category_id
                            WHERE item_id = items.id AND shared = 1)
                    OR EXISTS (SELECT 1 FROM library_fields
                               WHERE kind = 1 AND uid = items.sync_uid AND field = 'all' AND value = 'true'
                               AND NOT EXISTS (SELECT 1 FROM meta WHERE key = 'library_all_private')
                               AND EXISTS (SELECT 1 FROM library_fields WHERE kind = 0 AND uid = 'all'
                                           AND field = 'cloud' AND value = 'true')))",
            params![uid, hash], |row| Ok((ItemId(row.get(0)?), row.get::<_, Option<String>>(1)?.map(PathBuf::from))),
        ).optional().db()
    }

    fn merge_library_page(
        &self,
        peer: &str,
        page: &LibraryPage,
        lan: Option<bool>,
    ) -> Result<Vec<String>> {
        if page.v != 1
            || !cursor_token(&page.cursor)
            || page.collections.len() + page.items.len() > LIBRARY_PAGE_LIMIT
        {
            return Err(bad_page());
        }
        let cloud = lan.is_none();
        let by_uid = cloud && peer.is_empty();
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS library_project (uid TEXT PRIMARY KEY) WITHOUT ROWID;
             CREATE TEMP TABLE IF NOT EXISTS library_extra (id TEXT PRIMARY KEY, uid TEXT) WITHOUT ROWID;
             DELETE FROM temp.library_extra;
             UPDATE library_state SET applying = 1;",
        )
        .db()?;
        let mut events = Vec::new();
        let mut removed = Vec::new();
        let now = now_ms_db().saturating_add(
            tx.query_row(CLOCK_OFFSET, [], |row| row.get::<_, i64>(0))
                .db()?,
        );
        let prior_rev = state(&tx)?.1;
        for c in &page.collections {
            let mut incoming = category_fields(c)?;
            advance_clock(&tx, &incoming, now)?;
            if c.uid == locked::VAULT {
                for failed in self.take_keys(&tx, c)? {
                    incoming.remove(&failed);
                }
            }
            // The others may have joined a collection that is private here to another one.
            let mut here = None;
            for uid in std::iter::once(&c.uid).chain(&c.aliases) {
                let uid = canonical(&tx, CATEGORY, uid)?;
                if private(&tx, &uid)? {
                    here = Some(uid);
                    break;
                }
            }
            if let Some(known) = here {
                // It stays as it is on this device. Only the backup switch counts, so that
                // "Remove it from Drive" also reaches what this device wrote there earlier.
                incoming.retain(|field, _| matches!(field.as_str(), "cloud" | "drive_removed"));
                if incoming.is_empty() {
                    continue;
                }
                object(&tx, CATEGORY, &known)?;
                if merge_fields(&tx, CATEGORY, &known, &incoming)? {
                    mark_revision(&tx, CATEGORY, &known, false)?;
                }
                continue;
            }
            let mut uid_only_match = by_uid;
            if cloud && !by_uid {
                if let Some(name) = &c.name {
                    let candidates = category_matches(&tx, &name.v)?;
                    if let [candidate] = candidates.as_slice() {
                        uid_only_match = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM cloud_coverage WHERE kind = 0 AND uid = ?1)",
                            [candidate], |row| row.get(0),
                        ).db()?;
                    }
                }
            }
            let uid_only;
            let matchable = if uid_only_match {
                uid_only = LibraryCollection {
                    name: None,
                    ..c.clone()
                };
                &uid_only
            } else {
                c
            };
            let join_backup = if !pseudo(&c.uid)
                && !uid_only_match
                && local_id(&tx, CATEGORY, &canonical(&tx, CATEGORY, &c.uid)?)?.is_none()
            {
                if let Some(name) = &c.name {
                    let candidates = category_matches(&tx, &name.v)?;
                    if let [candidate] = candidates.as_slice() {
                        Some((
                            candidate.clone(),
                            backup_off(&fields(&tx, CATEGORY, candidate)?),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let Some((uid, identity)) = join_identity(
                &tx,
                CATEGORY,
                &c.uid,
                if pseudo(&c.uid) { &[] } else { &c.aliases },
                (&[], None),
                (!pseudo(&c.uid)).then_some(matchable),
                false,
                &mut events,
            )?
            else {
                continue;
            };
            let stricter_join = if let Some((candidate, local_off)) = join_backup {
                canonical(&tx, CATEGORY, &candidate)? == uid && local_off != backup_off(&incoming)
            } else {
                false
            };
            if merge_fields(&tx, CATEGORY, &uid, &incoming)? || identity {
                if stricter_join {
                    super::library_sync_schema::set_category_cloud(&tx, &uid, false, false)?;
                }
                let merged = fields(&tx, CATEGORY, &uid)?;
                let projected = events.len();
                project_category(&tx, &uid, &merged, !by_uid, &mut events)?;
                if events.len() == projected
                    && (uid == locked::VAULT
                        || (c.cloud.is_some() || c.locked.is_some())
                            && local_id(&tx, CATEGORY, &uid)?.is_some())
                {
                    // With a key, what is locked can be opened from now on.
                    events.push(ShelfEvent::CountsChanged);
                }
                mark_revision(&tx, CATEGORY, &uid, deleted_collection(&merged))?;
            }
        }
        let mut want = BTreeSet::new();
        let mut sealing = false;
        let mut replaced = false;
        for item in &page.items {
            let (mut incoming, mut keys) = item_fields(&tx, item, lan.is_none())?;
            advance_clock(&tx, &incoming, now)?;
            if item.memberships.len() == 1
                && item.memberships.contains_key("all")
                && private(&tx, "all")?
            {
                continue;
            }
            let old_uid = canonical(&tx, ITEM, &item.uid)?;
            let previous = fields(&tx, ITEM, &old_uid)?;
            if incoming.keys().all(|k| !is_member(k)) {
                let mut has_private_membership = false;
                let mut has_shared_membership = false;
                for (uid, membership) in &previous {
                    if is_member(uid) && membership.v == "true" {
                        if private(&tx, uid)? {
                            has_private_membership = true;
                        } else {
                            has_shared_membership = true;
                        }
                    }
                }
                if !has_shared_membership
                    && (has_private_membership || !item.memberships.is_empty())
                {
                    continue;
                }
            }
            let withdrawal = previous
                .get("withdrawn")
                .into_iter()
                .chain(incoming.get("withdrawn"))
                .max_by(|a, b| (&a.t, &a.v).cmp(&(&b.t, &b.v)));
            if withdrawal.is_some_and(|s| s.v == "true") {
                incoming.retain(|key, _| {
                    is_member(key) || matches!(key.as_str(), "deleted" | "withdrawn")
                });
                keys.clear();
            }
            let newest = [&previous, &incoming]
                .into_iter()
                .max_by_key(|f| f.get("content").map(|c| (&c.t, &c.v)));
            let content = newest.map(content_key).transpose()?.flatten();
            let Some((uid, identity)) = join_identity(
                &tx,
                ITEM,
                &item.uid,
                &item.aliases,
                (&keys, if by_uid { None } else { content.as_deref() }),
                None,
                cloud && !by_uid,
                &mut events,
            )?
            else {
                continue;
            };
            let changed = merge_fields(&tx, ITEM, &uid, &incoming)? || identity;
            let mut merged = fields(&tx, ITEM, &uid)?;
            if locked_content(&merged)? {
                if !sealing {
                    sealing = true;
                    let _ = tx.pragma_update(None, "secure_delete", true);
                }
                replaced |= previous.contains_key("content") && !locked_content(&previous)?;
                if get::<LibraryContent>(&merged, "content")?.is_some_and(|c| c.v.secret.is_some())
                {
                    locked::forget_keys(&tx, &uid)?;
                } else {
                    locked::forget_plain(&tx, &uid)?;
                }
                merged = fields(&tx, ITEM, &uid)?;
            }
            if withdrawn(&merged) {
                if previous.contains_key("content") {
                    self.purge_due.store(true, Ordering::Relaxed);
                }
                // Keep the withdrawal and membership stamps. Do not preserve data or
                // fingerprints for a withdrawn clip, including stale payloads from a relay.
                tx.execute("DELETE FROM library_fields WHERE kind = 1 AND uid = ?1
                            AND field IN ('content', 'title', 'favorite', 'origin', 'app', 'created')", [&uid]).db()?;
                tx.execute(
                    "DELETE FROM library_keys WHERE kind = 1 AND uid = ?1",
                    [&uid],
                )
                .db()?;
            }
            if changed {
                mark_revision(&tx, ITEM, &uid, deleted(&merged))?;
            }
            let pending =
                !by_uid && project_item(&tx, &uid, &merged, None, &mut events, &mut removed)?;
            if pending {
                tx.execute(
                    "INSERT OR IGNORE INTO library_pending(peer, uid) VALUES (?1, ?2)",
                    params![peer, uid],
                )
                .db()?;
                if let Some(hash) =
                    get::<LibraryContent>(&merged, "content")?.and_then(|c| c.v.sha256)
                {
                    want.insert(hash);
                }
            } else {
                tx.execute("DELETE FROM library_pending WHERE uid = ?1", [&uid])
                    .db()?;
            }
            tx.execute("DELETE FROM temp.library_project WHERE uid = ?1", [&uid])
                .db()?;
        }
        loop {
            let uid: Option<String> = tx
                .query_row(
                    "SELECT uid FROM temp.library_project ORDER BY uid LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let Some(queued) = uid else { break };
            let mut uid = queued.clone();
            let mut merged = fields(&tx, ITEM, &uid)?;
            if !cloud && !merged.is_empty() && !deleted(&merged) && !withdrawn(&merged) {
                // The same content in two collections that became one is one item.
                let same = keys(&tx, ITEM, &uid)?;
                let content = content_key(&merged)?;
                let same = (same.as_slice(), content.as_deref());
                if let Some((joined, true)) =
                    join_identity(&tx, ITEM, &uid, &[], same, None, false, &mut events)?
                {
                    uid = joined;
                    merged = fields(&tx, ITEM, &uid)?;
                    mark_revision(&tx, ITEM, &uid, deleted(&merged))?;
                }
            }
            if !by_uid && project_item(&tx, &uid, &merged, None, &mut events, &mut removed)? {
                tx.execute(
                    "INSERT OR IGNORE INTO library_pending(peer, uid) VALUES (?1, ?2)",
                    params![peer, uid],
                )
                .db()?;
            }
            tx.execute(
                "DELETE FROM temp.library_project WHERE uid IN (?1, ?2)",
                [&queued, &uid],
            )
            .db()?;
        }
        fold_extras(&tx, &mut events, &mut removed)?;
        tx.execute_batch("UPDATE library_state SET applying = 0;")
            .db()?;
        if lan == Some(true) {
            if page.full {
                // A device that no longer knows our cursor has a new library: tell it everything
                // again, also what it had taken before.
                tx.execute(
                    "DELETE FROM library_sent WHERE peer = ?1
                     AND EXISTS (SELECT 1 FROM library_source WHERE peer = ?1)",
                    [peer],
                )
                .db()?;
            }
            tx.execute(
                "INSERT INTO library_source(peer, cursor) VALUES (?1, ?2)
                    ON CONFLICT(peer) DO UPDATE SET cursor = excluded.cursor",
                params![peer, page.cursor],
            )
            .db()?;
            if !page.more {
                tx.execute(
                    "DELETE FROM meta WHERE key = 'library_reread:' || ?1",
                    [peer],
                )
                .db()?;
                super::library_sync_schema::finish_reshare(&tx)?;
            }
        }
        let changed = state(&tx)?.1 != prior_rev;
        tx.commit().db()?;
        if sealing {
            self.shred_owned_paths(&conn, &removed);
            self.forget_freed(&conn, replaced);
            if replaced {
                self.purge_due.store(true, Ordering::Relaxed);
            }
        } else {
            self.remove_owned_paths(&conn, removed.iter().map(PathBuf::as_path));
        }
        if changed || !events.is_empty() {
            events.push(ShelfEvent::CountsChanged);
            self.emit(events);
        }
        Ok(want.into_iter().collect())
    }

    /// Returns pending records in canonical UID order so failed blobs do not block their neighbors.
    pub fn library_pending(
        &self,
        peer: &str,
        after: &str,
        limit: usize,
    ) -> Result<Vec<LibraryPending>> {
        let conn = self.lock();
        let mut q = conn
            .prepare_cached(
                "SELECT p.uid, f.value FROM library_pending p JOIN library_fields f
             ON f.kind = 1 AND f.uid = p.uid AND f.field = 'content'
             WHERE p.peer = ?1 AND p.uid > ?2 ORDER BY p.uid LIMIT ?3",
            )
            .db()?;
        let mut rows = q
            .query(params![
                peer,
                after,
                to_db_limit(limit.clamp(1, LIBRARY_PAGE_LIMIT))
            ])
            .db()?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next().db()? {
            let c: LibraryContent = decode(&row.get::<_, String>(1).db()?)?;
            if let (Some(sha256), Some(size)) = (c.sha256, c.size) {
                pending.push(LibraryPending {
                    uid: row.get(0).db()?,
                    sha256,
                    size,
                    kind: c.kind,
                    name: c.name,
                });
            }
        }
        Ok(pending)
    }

    pub fn library_pending_for_hash(
        &self,
        peer: &str,
        hash: &str,
        size: u64,
    ) -> Result<Vec<LibraryPending>> {
        let conn = self.lock();
        let mut q = conn
            .prepare_cached(
                "SELECT p.uid, f.value FROM library_pending p JOIN library_fields f
             ON f.kind = 1 AND f.uid = p.uid AND f.field = 'content'
             WHERE p.peer = ?1 AND json_extract(f.value, '$.sha256') = ?2
               AND json_extract(f.value, '$.size') = ?3 ORDER BY p.uid LIMIT 500",
            )
            .db()?;
        let mut rows = q.query(params![peer, hash, to_db(size)]).db()?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next().db()? {
            let c: LibraryContent = decode(&row.get::<_, String>(1).db()?)?;
            pending.push(LibraryPending {
                uid: row.get(0).db()?,
                sha256: hash.to_owned(),
                size,
                kind: c.kind,
                name: c.name,
            });
        }
        Ok(pending)
    }

    /// Whether any sender still owes us a copy of this content.
    pub fn library_blob_is_pending(&self, hash: &str) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM library_pending p JOIN library_fields f
                 ON f.kind = 1 AND f.uid = p.uid AND f.field = 'content'
                 WHERE json_extract(f.value, '$.sha256') = ?1)",
                [hash],
                |row| row.get(0),
            )
            .db()
    }

    /// Writes and verifies an owned payload before projecting it. A concurrent edit can make
    /// the download obsolete while it is being streamed.
    pub fn library_complete(
        &self,
        pending: &LibraryPending,
        reader: &mut dyn Read,
    ) -> Result<bool> {
        let (path, hash) = self.write_owned_file_from(
            pending.name.as_deref().unwrap_or("library"),
            reader,
            pending.size,
        )?;
        if hash != pending.sha256 {
            self.discard_blob(&path);
            return Ok(false);
        }
        cloudwind_core::origin::mark_received(&path);
        let result = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let uid = canonical(&tx, ITEM, &pending.uid)?;
            let mut events = Vec::new();
            let mut removed = Vec::new();
            let Some(complete) =
                complete_waiting(&tx, &uid, &hash, &path, &mut events, &mut removed)?
            else {
                return Ok((false, false));
            };
            let keep_path = tx
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM items WHERE file_path = ?1)",
                    [path_str(&path)?],
                    |r| r.get(0),
                )
                .db()?;
            tx.commit().db()?;
            self.remove_owned_paths(&conn, removed.iter().map(PathBuf::as_path));
            if events
                .iter()
                .any(|event| !matches!(event, ShelfEvent::Changed(_)))
            {
                events.push(ShelfEvent::CountsChanged);
            }
            if !events.is_empty() {
                self.emit(events);
            }
            Ok((complete, keep_path))
        })();
        if !matches!(result, Ok((_, true))) {
            self.discard_blob(&path);
        }
        result.map(|(complete, _)| complete)
    }

    pub fn library_blob(&self, uid: &str, hash: &str, max: u64) -> Result<Option<LibraryBlob>> {
        if !item_uid(uid) || !hex(hash, 64) {
            return Ok(None);
        }
        let conn = self.lock();
        let uid = canonical(&conn, ITEM, uid)?;
        let Some(item) = super::query_raw(
            &conn,
            "WHERE sync_uid = ?1 AND (sealed != 0 OR (secret_concealed = 0 AND secret_kind IS NULL))
             AND NOT EXISTS (SELECT 1 FROM library_fields
                             WHERE kind = 1 AND uid = items.sync_uid AND field = 'local:private')
             AND (
                EXISTS (SELECT 1 FROM item_categories JOIN categories ON categories.id = category_id
                        WHERE item_id = items.id AND shared = 1)
                OR EXISTS (SELECT 1 FROM library_fields
                           WHERE kind = 1 AND uid = items.sync_uid AND field = 'all' AND value = 'true'
                           AND NOT EXISTS (SELECT 1 FROM meta WHERE key = 'library_all_private')))",
            &[&uid],
        )?
        else {
            return Ok(None);
        };
        drop(conn);
        match item.payload {
            Payload::PendingFile { .. } => Ok(None),
            Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => {
                if s.len() <= LIBRARY_INLINE_LIMIT
                    || s.len() as u64 > max
                    || format!("{:x}", Sha256::digest(s.as_bytes())) != hash
                {
                    return Ok(None);
                }
                Ok(Some(LibraryBlob {
                    size: s.len() as u64,
                    body: Box::new(Cursor::new(s.into_bytes())),
                }))
            }
            Payload::File { path, size, .. } => {
                if size > max {
                    return Ok(None);
                }
                let Ok(mut file) = File::open(path) else {
                    return Ok(None);
                };
                let mut digest = Sha256::new();
                if !io::copy(&mut file, &mut digest).is_ok_and(|read| read == size)
                    || format!("{:x}", digest.finalize()) != hash
                {
                    return Ok(None);
                }
                file.seek(SeekFrom::Start(0))?;
                Ok(Some(LibraryBlob {
                    size,
                    body: Box::new(file),
                }))
            }
        }
    }
}

#[cfg(test)]
#[path = "library_sync_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "library_sync_fixtures.rs"]
mod fixtures;
