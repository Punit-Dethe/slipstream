//! [`SqliteStore`]: the persistent [`ItemStore`] (SHELF_PLAN 4.3, WP-F). Cargo feature `sqlite`.
//!
//! Layout (see [`SqliteStore::open_in_state_dir`]):
//! - `<state_dir>/shelf.db`: the metadata database (bundled SQLite, rollback journal, FTS5).
//! - `<state_dir>/shelf/`: the app-owned folder for files the shelf itself stores (clipboard
//!   images, category copies), and `<state_dir>/shelf/thumbs/` for cached thumbnails.
//!
//! Semantics match [`crate::fake::FakeStore`] (the reference implementation) exactly, except that
//! `Query::Search` uses an FTS5 trigram index for needles of 3+ characters (same case-insensitive
//! substring semantics; Unicode case folding is SQLite's rather than Rust's `to_lowercase`).
//! De-duplication and retention call the shared pure helpers ([`crate::find_duplicate`],
//! [`crate::items_to_expire`]), so the rules live in one place.
//!
//! # Files and crash safety
//! The store never writes item files itself during `insert`; producers place the file first and
//! insert the row afterwards. Contract for callers storing a file in the shelf folder:
//! **write to an exclusive staging file -> flush -> publish -> insert**. The producer
//! discards its candidate when inserting fails or deduplicates. Startup and idle maintenance
//! reclaim old, unreferenced files in Store-owned publication directories.
//!
//! Deleting an item (via `delete` or `sweep`) removes its payload file, thumbnail and link preview
//! image **only if** they resolve (after following symlinks and `..`) to a file strictly inside the
//! shelf folder and no other item still references the same path. Files anywhere else (for
//! example Quick Send files in `<receive_dir>/Temp`, which `DropStore` owns) are never touched.
//!
//! # Errors
//! Trait methods without a `Result` (`list`, `counts`, `get`, `categories`, `sweep`) return an
//! empty value if the database fails; mutations return `ShelfError::Other`.

pub mod cloud_drive;
mod account;
mod cloud_sync;
mod grain;
mod library;
mod library_sync;
mod library_sync_schema;
mod locked;
mod locked_view;
pub use account::CopySummary;
pub use cloud_sync::*;
pub use library_sync::*;
pub use locked::LockedItem;
pub use locked_view::LockedShelf;
mod maintenance;
pub mod peer_feed;
mod promotion;
mod protect;
#[cfg(test)]
mod protect_tests;
mod recovery;
mod schema;
mod sync;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;

use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TrySendError},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{params, Connection, OptionalExtension, Row, ToSql};

pub use protect::{shred_file, SEALED_DIR_NAME};
pub use schema::SCHEMA_VERSION;
pub use sync::{CreatedCategory, SyncCategory, SyncChanges, SyncItem, TOMBSTONE_RETENTION_MS};

use crate::{
    dedupe::{dedupe_key, DEDUPE_WINDOW_SECS},
    error::{Result, ShelfError},
    health::{default_message, StorageHealth, StorageHealthKind},
    model::{
        Category, CategoryId, Item, ItemId, Kind, Lane, LinkMeta, NewItem, Origin, Payload,
        RichFormats, SourceApp,
    },
    retention::RetentionPolicy,
    store::{Counts, ItemStore, Query, ShelfEvent},
};

/// File name of the database inside the state directory.
pub const DB_FILE_NAME: &str = "shelf.db";
/// The app-owned folder (inside the state directory) for files the shelf stores itself.
pub const SHELF_DIR_NAME: &str = "shelf";
/// Thumbnail cache folder inside the shelf folder.
pub const THUMBS_DIR_NAME: &str = "thumbs";
/// Suffix of in-progress files written by [`SqliteStore::write_owned_file`].
pub const PART_SUFFIX: &str = ".part";

const BLOB_PREFIX: &str = ".cloudwind-blob-";
const GC_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);
const GC_BATCH: usize = 64;
const RETENTION_BATCH: usize = 64;
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

use crate::kind::{color_search_terms, SEARCH_SEP};
const FTS_MIN_CHARS: usize = 3;

macro_rules! item_columns {
    ($text:literal, $icon:literal) => {
        concat!(
            "id, kind, lane, ptype, ", $text, ", file_path, file_name, file_size, mime, sha256, ",
            "origin_device, app_name, ", $icon, ", created_at, expires_at, favorite, category, ",
            "thumb, link_present, link_title, link_image, link_fetched_at, app_key, ",
            "link_image_kind, link_description, grain_dictation_id, has_rich, custom_title, secret_kind, secret_concealed, link_favicon, last_used_at, hidden_from_history, ",
            "(SELECT group_concat(category_id, char(31)) FROM item_categories WHERE item_id = items.id), desktop_peer"
        )
    };
}
/// Number of columns selected by `COLS` / `CARD_COLS`.
const ITEM_COL_COUNT: usize = 35;
const COLS: &str = item_columns!(
    "text",
    "(SELECT png FROM source_icons WHERE id = items.source_icon_id)"
);
// Use the whitespace that Rust's str::trim removes. Select UTF-8 bytes to retain embedded NULs.
const CARD_COLS: &str = item_columns!(
    "CASE WHEN ptype = 'text' THEN substr(CAST(ltrim(text, char(9,10,11,12,13,32,133,160,5760,
        8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))
        AS BLOB), 1, 1024) ELSE text END",
    "source_icon_id"
);

const ORDER_NEWEST: &str = "ORDER BY created_at DESC, COALESCE(refreshed_order, seq) DESC";
const ORDER_FAVORITES: &str = "ORDER BY COALESCE(starred_at, created_at * 1000) DESC, COALESCE(refreshed_order, seq) DESC";

pub(super) fn now_ms_db() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// An event channel plus an optional hook run after events were sent on it.
type Subscriber = (EventSender, Option<Box<dyn Fn() + Send + Sync>>);

enum EventSender {
    All(Sender<ShelfEvent>),
    Bounded(SyncSender<ShelfEvent>, Arc<AtomicBool>),
}

impl EventSender {
    fn send(&self, event: ShelfEvent) -> bool {
        match self {
            Self::All(tx) => tx.send(event).is_ok(),
            Self::Bounded(tx, overflow) => match tx.try_send(event) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    overflow.store(true, Ordering::Release);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            },
        }
    }
}

/// Item identity, source path and kind needed to generate a thumbnail.
pub type ThumbnailJob = (ItemId, PathBuf, Kind);

struct HealthState {
    snapshot: StorageHealth,
    write_blocked: bool,
}

/// Persistent, thread-safe [`ItemStore`] backed by SQLite.
pub struct SqliteStore {
    conn: Mutex<Connection>,
    subscribers: Mutex<Vec<Subscriber>>,
    /// The shelf folder as given (for callers building paths).
    shelf_dir: PathBuf,
    /// Canonical shelf folder (for the "is this file ours?" check).
    shelf_dir_canon: PathBuf,
    /// Canonical database path (never deleted, even if it sits in the shelf folder).
    db_canon: Option<PathBuf>,
    /// Marker file beside `shelf.db` written on storage errors so the next open runs `quick_check`.
    check_marker: Option<PathBuf>,
    /// If this DB was recreated after corruption, orphan GC never deletes blobs modified at or
    /// before this time so previously owned payload files remain untouched on disk.
    recovered_at: Option<SystemTime>,
    health: Mutex<HealthState>,
    fts: bool,
    keep_grain_out_of_all: AtomicBool,
    peer_feed_wake: (Mutex<u64>, Condvar),
    /// When something was last copied on this computer.
    own_copy: Mutex<Option<std::time::Instant>>,
    gc_scan: Mutex<Option<(fs::ReadDir, fs::ReadDir)>>,
    /// Something readable was replaced by its encrypted form, and older versions of its row may
    /// still be in unused parts of the database file.
    purge_due: AtomicBool,
    /// Secrets from before they synced may still wait for [`SqliteStore::share_secrets`].
    old_secrets: AtomicBool,
    sealer: Mutex<Option<Arc<dyn crate::secrets::SecretSealer>>>,
}

pub(super) fn classify_rusqlite_error(err: &rusqlite::Error) -> Option<StorageHealthKind> {
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => match ffi.code {
            rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase => {
                Some(StorageHealthKind::Corrupt)
            }
            rusqlite::ErrorCode::DiskFull => Some(StorageHealthKind::DiskFull),
            rusqlite::ErrorCode::DatabaseBusy
            | rusqlite::ErrorCode::DatabaseLocked
            | rusqlite::ErrorCode::ReadOnly
            | rusqlite::ErrorCode::CannotOpen
            | rusqlite::ErrorCode::PermissionDenied => Some(StorageHealthKind::ReadOnlyOrLocked),
            rusqlite::ErrorCode::SystemIoFailure => {
                if ffi.extended_code == rusqlite::ffi::SQLITE_IOERR_CORRUPTFS {
                    Some(StorageHealthKind::Corrupt)
                } else {
                    Some(StorageHealthKind::ReadOnlyOrLocked)
                }
            }
            _ => None,
        },
        _ => None,
    }
}

pub(super) trait DbResult<T> {
    fn db(self) -> Result<T>;
}

impl<T> DbResult<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|e| match classify_rusqlite_error(&e) {
            Some(kind) => ShelfError::storage(kind, e.to_string()),
            None => ShelfError::Other(e.into()),
        })
    }
}

/// Collect decoded rows, skipping only unknown-value conversion errors (forward compat) while
/// surfacing every SQLite storage error instead of returning an empty result.
pub(super) fn collect_decoded<T>(
    rows: impl IntoIterator<Item = rusqlite::Result<T>>,
) -> rusqlite::Result<Vec<T>> {
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(item) => out.push(item),
            Err(rusqlite::Error::FromSqlConversionFailure(_, _, _)) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

/// `u64` <-> SQLite `INTEGER` by bit pattern (every value round-trips).
fn to_db(v: u64) -> i64 {
    v as i64
}

fn from_db(v: i64) -> u64 {
    v as u64
}

fn to_db_limit(v: usize) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str().ok_or_else(|| {
        ShelfError::InvalidInput(format!("path is not valid UTF-8: {}", p.display()))
    })
}

fn opt_path_str(p: Option<&PathBuf>) -> Result<Option<&str>> {
    p.map(|p| path_str(p)).transpose()
}

fn kind_from_str(s: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| k.as_str() == s)
}

fn lane_from_str(s: &str) -> Option<Lane> {
    [Lane::QuickSend, Lane::Clipboard, Lane::Locked]
        .into_iter()
        .find(|l| l.as_str() == s)
}

fn bad_column(idx: usize, what: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        format!("unknown {what}").into(),
    )
}

fn row_to_item(r: &Row<'_>) -> rusqlite::Result<Item> {
    row_to_item_at(r, 0)
}

/// Decode an item whose columns (`COLS` order) start at index `o`.
fn row_to_item_at(r: &Row<'_>, o: usize) -> rusqlite::Result<Item> {
    decode_item(r, o, r.get(o + 4)?, || {
        Ok(r.get::<_, Option<Vec<u8>>>(o + 12)?.map(Into::into))
    })
}

/// With the encrypted file of a protected item, for sync and for deleting it.
fn row_to_item_raw(r: &Row<'_>) -> rusqlite::Result<Item> {
    decode_row(r, 0, r.get(4)?, || {
        Ok(r.get::<_, Option<Vec<u8>>>(12)?.map(Into::into))
    })
}

fn decode_item(
    r: &Row<'_>,
    o: usize,
    text: Option<String>,
    icon: impl FnOnce() -> rusqlite::Result<Option<Arc<[u8]>>>,
) -> rusqlite::Result<Item> {
    let mut item = decode_row(r, o, text, icon)?;
    if item.secret_concealed {
        // Only the title and the kind of secret are for showing.
        item.kind = Kind::Text;
        item.payload = Payload::Text(String::new());
        item.thumb = None;
    }
    Ok(item)
}

fn decode_row(
    r: &Row<'_>,
    o: usize,
    text: Option<String>,
    icon: impl FnOnce() -> rusqlite::Result<Option<Arc<[u8]>>>,
) -> rusqlite::Result<Item> {
    let kind: String = r.get(o + 1)?;
    let lane: String = r.get(o + 2)?;
    let ptype: String = r.get(o + 3)?;
    let payload = match ptype.as_str() {
        "file" => Payload::File {
            path: PathBuf::from(r.get::<_, Option<String>>(o + 5)?.unwrap_or_default()),
            name: r.get::<_, Option<String>>(o + 6)?.unwrap_or_default(),
            size: from_db(r.get::<_, Option<i64>>(o + 7)?.unwrap_or(0)),
            mime: r.get::<_, Option<String>>(o + 8)?.unwrap_or_default(),
            sha256: r.get(o + 9)?,
        },
        "pending_file" => Payload::PendingFile {
            name: r.get(o + 6)?,
            size: from_db(r.get(o + 7)?),
            mime: r.get(o + 8)?,
            sha256: r.get(o + 9)?,
        },
        "text" => Payload::Text(text.unwrap_or_default()),
        "url" => Payload::Url(text.unwrap_or_default()),
        "hex" => Payload::Hex(text.unwrap_or_default()),
        _ => return Err(bad_column(o + 3, "payload type")),
    };
    let origin_device: String = r.get(o + 10)?;
    let app_name: Option<String> = r.get(o + 11)?;
    let link_present: bool = r.get(o + 18)?;
    Ok(Item {
        id: ItemId(r.get(o)?),
        kind: kind_from_str(&kind).ok_or_else(|| bad_column(o + 1, "kind"))?,
        lane: lane_from_str(&lane).ok_or_else(|| bad_column(o + 2, "lane"))?,
        payload,
        origin: Origin {
            grain_dictation_id: r.get(o + 25)?,
            desktop_peer: r.get(o + 34)?,
            device: if origin_device == "localsend" && !r.get::<_, bool>(o + 34)? {
                "LAN".into()
            } else {
                origin_device
            },
            app: app_name
                .map(|name| -> rusqlite::Result<SourceApp> {
                    Ok(SourceApp {
                        name,
                        key: r.get(o + 22)?,
                        icon_png: icon()?,
                    })
                })
                .transpose()?,
        },
        created_at: from_db(r.get(o + 13)?),
        last_used_at: r.get::<_, Option<i64>>(o + 31)?.map(from_db),
        expires_at: r.get::<_, Option<i64>>(o + 14)?.map(from_db),
        favorite: r.get(o + 15)?,
        has_rich: r.get::<_, i64>(o + 26)? != 0,
        category: r.get::<_, Option<String>>(o + 16)?.map(CategoryId),
        categories: {
            let primary: Option<CategoryId> = r.get::<_, Option<String>>(o + 16)?.map(CategoryId);
            let mut cats: Vec<CategoryId> = r
                .get::<_, Option<String>>(o + 33)?
                .map(|raw| {
                    raw.split('\u{1f}')
                        .filter(|s| !s.is_empty())
                        .map(|s| CategoryId(s.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(p) = primary {
                if !cats.iter().any(|c| c == &p) {
                    cats.insert(0, p);
                }
            }
            cats
        },
        hidden_from_history: r.get::<_, bool>(o + 32)?,
        thumb: r.get::<_, Option<String>>(o + 17)?.map(PathBuf::from),
        link_meta: if link_present {
            Some(LinkMeta {
                title: r.get(o + 19)?,
                image: r.get::<_, Option<String>>(o + 20)?.map(PathBuf::from),
                fetched_at: from_db(r.get::<_, Option<i64>>(o + 21)?.unwrap_or(0)),
                image_kind: if r.get::<_, i64>(o + 23)? == 1 {
                    crate::LinkImageKind::Favicon
                } else {
                    crate::LinkImageKind::Preview
                },
                favicon: r.get::<_, Option<String>>(o + 30)?.map(PathBuf::from),
                description: r.get(o + 24)?,
            })
        } else {
            None
        },
        custom_title: r.get(o + 27)?,
        secret_kind: r
            .get::<_, Option<String>>(o + 28)?
            .and_then(|s| crate::secrets::SecretKind::parse(&s)),
        secret_concealed: r.get::<_, bool>(o + 29)?,
    })
}

/// Lowercased searchable text, mirroring `store::search_matches` field by field.
/// Concealed secrets index ONLY their detected type label and optional custom title — never
/// their secret value, source metadata, or link metadata.
fn search_body(it: &Item) -> String {
    if it.secret_concealed {
        let mut parts: Vec<&str> = Vec::with_capacity(2);
        parts.push(it.secret_kind.map(|k| k.label()).unwrap_or("Secret"));
        if let Some(title) = it.custom_title.as_deref() {
            parts.push(title);
        }
        return parts.join(&SEARCH_SEP.to_string()).to_lowercase();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    parts.push(match &it.payload {
        Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => s,
        Payload::File { name, .. } | Payload::PendingFile { name, .. } => name,
    });
    if let Some(title) = it.custom_title.as_deref() {
        parts.push(title);
    }
    if let Some(meta) = it.link_meta.as_ref() {
        if let Some(t) = meta.title.as_deref() {
            parts.push(t);
        }
        if let Some(d) = meta.description.as_deref() {
            parts.push(d);
        }
    }
    if let Some(a) = &it.origin.app {
        parts.push(&a.name);
    }
    parts.push(&it.origin.device);
    let mut body = parts.join(&SEARCH_SEP.to_string()).to_lowercase();
    if let Payload::Hex(hex) = &it.payload {
        if let Some(terms) = color_search_terms(hex) {
            body.push(SEARCH_SEP);
            body.push_str(&terms);
        }
    }
    body
}

/// An FTS5 phrase query matching `needle` literally.
fn fts_phrase(needle: &str) -> String {
    format!("\"{}\"", needle.replace('"', "\"\""))
}

/// The SQL values of an item's columns (everything except `seq`, `id`, `dedupe_key`,
/// `external_id`).
struct Cols<'a> {
    ptype: &'static str,
    text: Option<&'a str>,
    file_path: Option<&'a str>,
    file_name: Option<&'a str>,
    file_size: Option<i64>,
    mime: Option<&'a str>,
    sha256: Option<&'a str>,
    thumb: Option<&'a str>,
    link_image: Option<&'a str>,
    link_favicon: Option<&'a str>,
}

impl<'a> Cols<'a> {
    fn of(it: &'a Item) -> Result<Self> {
        let mut c = Cols {
            ptype: "text",
            text: None,
            file_path: None,
            file_name: None,
            file_size: None,
            mime: None,
            sha256: None,
            thumb: opt_path_str(it.thumb.as_ref())?,
            link_image: opt_path_str(it.link_meta.as_ref().and_then(|m| m.image.as_ref()))?,
            link_favicon: opt_path_str(it.link_meta.as_ref().and_then(|m| m.favicon.as_ref()))?,
        };
        match &it.payload {
            Payload::File {
                path,
                name,
                size,
                mime,
                sha256,
            } => {
                c.ptype = "file";
                c.file_path = Some(path_str(path)?);
                c.file_name = Some(name);
                c.file_size = Some(to_db(*size));
                c.mime = Some(mime);
                c.sha256 = sha256.as_deref();
            }
            Payload::PendingFile {
                name,
                size,
                mime,
                sha256,
            } => {
                c.ptype = "pending_file";
                c.file_name = Some(name);
                c.file_size = Some(to_db(*size));
                c.mime = Some(mime);
                c.sha256 = Some(sha256);
            }
            Payload::Text(s) => c.text = Some(s),
            Payload::Url(s) => {
                c.ptype = "url";
                c.text = Some(s);
            }
            Payload::Hex(s) => {
                c.ptype = "hex";
                c.text = Some(s);
            }
        }
        Ok(c)
    }
}

/// Whether the library in `state_dir` holds an item or a collection; `None` if there is no
/// library or it cannot be read. Changes nothing.
pub fn library_has_content(state_dir: &Path) -> Option<bool> {
    let conn = Connection::open_with_flags(
        state_dir.join(DB_FILE_NAME),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM items) OR EXISTS(SELECT 1 FROM categories)",
        [],
        |row| row.get(0),
    )
    .ok()
}

impl SqliteStore {
    /// Open (or create) `<state_dir>/shelf.db` with the shelf folder `<state_dir>/shelf/`.
    pub fn open_in_state_dir(state_dir: &Path) -> Result<Self> {
        Self::open(
            &state_dir.join(DB_FILE_NAME),
            &state_dir.join(SHELF_DIR_NAME),
        )
    }

    /// Open (or create) the database at `db_path`; `shelf_dir` is the app-owned file folder
    /// (created if missing, together with its `thumbs/` subfolder). Runs migrations.
    ///
    /// If the database is corrupt (detected at open or via `PRAGMA quick_check(1)` after an open
    /// error or a previous run's error marker), the database and its WAL/SHM files are moved aside
    /// to `shelf.corrupt-<timestamp>.db*`, a fresh database is created, and the
    /// recovery is recorded in [`Self::health`]. Owned payload files under `shelf_dir` are left
    /// untouched.
    pub fn open(db_path: &Path, shelf_dir: &Path) -> Result<Self> {
        Self::open_with_busy_timeout(db_path, shelf_dir, DEFAULT_BUSY_TIMEOUT)
    }

    /// Open with a custom SQLite busy timeout (useful for tests exercising locked databases).
    pub fn open_with_busy_timeout(
        db_path: &Path,
        shelf_dir: &Path,
        busy_timeout: Duration,
    ) -> Result<Self> {
        if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir_all(shelf_dir.join(THUMBS_DIR_NAME))?;
        let shelf_dir_canon = fs::canonicalize(shelf_dir)?;
        let marker = check_marker_path(db_path);
        let marker_exists = marker.exists();

        match try_open_file(db_path, busy_timeout, marker_exists) {
            Ok((conn, fts, wal_warning)) => {
                if marker_exists {
                    let _ = fs::remove_file(&marker);
                }
                let recovered_at = read_recovered_at(&conn);
                let db_canon = fs::canonicalize(db_path).ok();
                if let Some(warn) = &wal_warning {
                    eprintln!("warning: shelf WAL: {warn}");
                }
                let snapshot = StorageHealth {
                    kind: StorageHealthKind::Ok,
                    message: None,
                    recovered_backup: None,
                    wal_warning,
                };
                let store = Self {
                    conn: Mutex::new(conn),
                    subscribers: Mutex::new(Vec::new()),
                    shelf_dir: shelf_dir.to_path_buf(),
                    shelf_dir_canon,
                    db_canon,
                    check_marker: Some(marker),
                    recovered_at,
                    health: Mutex::new(HealthState {
                        snapshot,
                        write_blocked: false,
                    }),
                    fts,
                    keep_grain_out_of_all: AtomicBool::new(true),
                    peer_feed_wake: Default::default(),
                    own_copy: Default::default(),
                    gc_scan: Mutex::new(None),
            purge_due: AtomicBool::new(false),
            old_secrets: AtomicBool::new(true),
                    sealer: Mutex::new(None),
                };
                if let Err(err) = store.collect_orphan_blobs(GC_GRACE) {
                    eprintln!("warning: shelf blob cleanup deferred: {err}");
                }
                Ok(store)
            }
            Err(err) => {
                let is_corrupt = match err.storage_kind() {
                    Some(StorageHealthKind::Corrupt) => true,
                    Some(
                        StorageHealthKind::NewerSchema
                        | StorageHealthKind::ReadOnlyOrLocked
                        | StorageHealthKind::DiskFull,
                    ) => return Err(err),
                    Some(StorageHealthKind::Ok) | None => {
                        if db_path.is_file()
                            && fs::metadata(db_path).is_ok_and(|meta| meta.len() > 0)
                        {
                            match probe_quick_check(db_path, busy_timeout) {
                                Ok(()) => false,
                                Err(check_err) => match check_err.storage_kind() {
                                    Some(StorageHealthKind::Corrupt) => true,
                                    Some(
                                        StorageHealthKind::ReadOnlyOrLocked
                                        | StorageHealthKind::DiskFull
                                        | StorageHealthKind::NewerSchema,
                                    ) => return Err(check_err),
                                    _ => false,
                                },
                            }
                        } else {
                            false
                        }
                    }
                };
                if !is_corrupt || !db_path.exists() {
                    return Err(err);
                }

                let backup_name = move_corrupt_aside(db_path)?;
                let _ = fs::remove_file(&marker);
                let (conn, fts, wal_warning) = try_open_file(db_path, busy_timeout, false)?;
                let recovered_secs = crate::now_secs();
                let _ = schema::set_meta(&conn, schema::META_RECOVERED_AT, &recovered_secs.to_string());
                let db_canon = fs::canonicalize(db_path).ok();
                if let Some(warn) = &wal_warning {
                    eprintln!("warning: shelf WAL: {warn}");
                }
                eprintln!(
                    "warning: shelf database was corrupted and moved aside to {backup_name}; started a fresh database"
                );
                Ok(Self {
                    conn: Mutex::new(conn),
                    subscribers: Mutex::new(Vec::new()),
                    shelf_dir: shelf_dir.to_path_buf(),
                    shelf_dir_canon,
                    db_canon,
                    check_marker: Some(marker),
                    recovered_at: Some(SystemTime::now()),
                    health: Mutex::new(HealthState {
                        snapshot: StorageHealth::recovered(backup_name, wal_warning),
                        write_blocked: false,
                    }),
                    fts,
                    keep_grain_out_of_all: AtomicBool::new(true),
                    peer_feed_wake: Default::default(),
                    own_copy: Default::default(),
                    gc_scan: Mutex::new(None),
            purge_due: AtomicBool::new(false),
            old_secrets: AtomicBool::new(true),
                    sealer: Mutex::new(None),
                })
            }
        }
    }

    /// An in-memory database (tests, previews). Files are still owned under `shelf_dir`.
    pub fn open_in_memory(shelf_dir: &Path) -> Result<Self> {
        fs::create_dir_all(shelf_dir.join(THUMBS_DIR_NAME))?;
        let shelf_dir_canon = fs::canonicalize(shelf_dir)?;
        let mut conn = Connection::open_in_memory().db()?;
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT).db()?;
        conn.pragma_update(None, "foreign_keys", true).db()?;
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL").db()?;
        conn.pragma_update(None, "synchronous", "NORMAL").db()?;
        let fts = schema::migrate(&mut conn)?;
        sync::ensure_triggers(&mut conn).db()?;
    library_sync::begin_session(&mut conn)?;
        schema::ensure_shelf_indexes(&conn)?;
        let store = Self {
            conn: Mutex::new(conn),
            subscribers: Mutex::new(Vec::new()),
            shelf_dir: shelf_dir.to_path_buf(),
            shelf_dir_canon,
            db_canon: None,
            check_marker: None,
            recovered_at: None,
            health: Mutex::new(HealthState {
                snapshot: StorageHealth::ok(),
                write_blocked: false,
            }),
            fts,
            keep_grain_out_of_all: AtomicBool::new(true),
                    peer_feed_wake: Default::default(),
                    own_copy: Default::default(),
            gc_scan: Mutex::new(None),
            purge_due: AtomicBool::new(false),
            old_secrets: AtomicBool::new(true),
            sealer: Mutex::new(None),
        };
        if let Err(err) = store.collect_orphan_blobs(GC_GRACE) {
            eprintln!("warning: shelf blob cleanup deferred: {err}");
        }
        Ok(store)
    }

    /// Current typed storage health snapshot.
    pub fn health(&self) -> StorageHealth {
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone()
    }

    /// Configure the OS-backed (or test) sealer used to encrypt concealed secrets at rest.
    pub fn set_sealer(&self, sealer: Arc<dyn crate::secrets::SecretSealer>) {
        *self.sealer.lock().unwrap_or_else(|e| e.into_inner()) = Some(sealer);
    }

    /// Builder-style variant of [`Self::set_sealer`].
    pub fn with_sealer(self, sealer: Arc<dyn crate::secrets::SecretSealer>) -> Self {
        self.set_sealer(sealer);
        self
    }

    /// Keep secrets the same way as another store, for a store that stands in for it for a while.
    pub fn use_sealer_of(&self, other: &Self) {
        if let Ok(sealer) = other.current_sealer() {
            self.set_sealer(sealer);
        }
    }

    fn current_sealer(&self) -> Result<Arc<dyn crate::secrets::SecretSealer>> {
        self.sealer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| {
                ShelfError::Other(anyhow::anyhow!(
                    "secret sealer is not configured for this store"
                ))
            })
    }

    pub fn seal_local_metadata(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        self.current_sealer()?.seal(plaintext)
    }

    pub fn unseal_local_metadata(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        self.current_sealer()?.unseal(sealed)
    }

    /// Decrypt and return the plaintext of a concealed secret on demand (never cached in memory).
    /// Returns `Ok(None)` if the item does not exist or is not a secret.
    /// Protected files have no text value and return an error.
    pub fn unseal_secret(&self, id: &ItemId) -> Result<Option<String>> {
        let Some(mut payload) = self.unseal_protected_payload(id)? else {
            return Ok(None);
        };
        if payload.is_file() {
            return Err(ShelfError::InvalidInput(
                "Protected files open or copy as files".into(),
            ));
        }
        Ok(Some(std::mem::take(&mut payload.text)))
    }

    pub(super) fn ensure_healthy(&self) -> Result<()> {
        let snapshot = self.health();
        if snapshot.is_ok() {
            Ok(())
        } else {
            Err(ShelfError::storage(
                snapshot.kind,
                snapshot
                    .banner_text()
                    .unwrap_or_else(|| default_message(snapshot.kind)),
            ))
        }
    }

    pub(super) fn observe<T>(&self, res: Result<T>, is_write: bool) -> Result<T> {
        match res {
            Ok(val) => {
                self.note_success(is_write);
                Ok(val)
            }
            Err(err) => {
                if let Some(kind) = err.storage_kind() {
                    self.record_storage_error(kind, &err.to_string(), is_write);
                }
                Err(err)
            }
        }
    }

    pub(super) fn record_storage_error(&self, kind: StorageHealthKind, detail: &str, is_write: bool) {
        if kind.is_ok() {
            return;
        }
        let changed = {
            let mut state = self.health.lock().unwrap_or_else(|e| e.into_inner());
            let sticky = matches!(
                state.snapshot.kind,
                StorageHealthKind::Corrupt | StorageHealthKind::NewerSchema
            );
            let prev = state.snapshot.kind;
            if !sticky || matches!(kind, StorageHealthKind::Corrupt | StorageHealthKind::NewerSchema)
            {
                state.snapshot.kind = kind;
                state.snapshot.message = Some(default_message(kind));
            }
            if is_write
                || matches!(
                    kind,
                    StorageHealthKind::DiskFull
                        | StorageHealthKind::Corrupt
                        | StorageHealthKind::NewerSchema
                )
                || detail.to_ascii_lowercase().contains("readonly")
            {
                state.write_blocked = true;
            }
            state.snapshot.kind != prev
        };
        if matches!(kind, StorageHealthKind::Corrupt | StorageHealthKind::DiskFull) {
            if let Some(marker) = &self.check_marker {
                let _ = fs::write(marker, format!("{kind}\n"));
            }
        }
        if changed {
            self.emit([ShelfEvent::CountsChanged]);
        }
    }

    fn note_success(&self, is_write: bool) {
        let changed = {
            let mut state = self.health.lock().unwrap_or_else(|e| e.into_inner());
            match state.snapshot.kind {
                StorageHealthKind::ReadOnlyOrLocked | StorageHealthKind::DiskFull
                    if is_write || !state.write_blocked =>
                {
                    state.snapshot.kind = StorageHealthKind::Ok;
                    state.snapshot.message = state.snapshot.recovered_backup.as_ref().map(|b| {
                        StorageHealth::recovered(b.clone(), None)
                            .message
                            .unwrap_or_default()
                    });
                    state.write_blocked = false;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.emit([ShelfEvent::CountsChanged]);
        }
    }

    pub(super) fn record_wal_warning(&self, warning: Option<String>) {
        let changed = {
            let mut state = self.health.lock().unwrap_or_else(|e| e.into_inner());
            if state.snapshot.wal_warning == warning {
                false
            } else {
                state.snapshot.wal_warning = warning;
                true
            }
        };
        if changed {
            self.emit([ShelfEvent::CountsChanged]);
        }
    }

    /// Record a storage error marker explicitly (or adjust busy timeout in tests).
    #[cfg(test)]
    pub(crate) fn set_busy_timeout(&self, timeout: Duration) {
        let _ = self.lock().busy_timeout(timeout);
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Deliver events to every live subscriber. Called while the connection lock is held so
    /// events from concurrent mutations arrive in commit order.
    fn emit(&self, events: impl IntoIterator<Item = ShelfEvent>) {
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        let mut sent = false;
        for ev in events {
            subs.retain(|(tx, _)| tx.send(ev.clone()));
            sent = true;
        }
        if sent {
            subs.iter()
                .filter_map(|(_, wake)| wake.as_ref())
                .for_each(|wake| wake());
        }
    }

    /// Like [`ItemStore::subscribe`], and `wake` runs after each batch of events is sent, so a
    /// thread that blocks on something other than the channel (a condvar, a message queue) can
    /// sleep until there is work. `wake` runs under the store's locks: keep it short and
    /// non-blocking, and do not call back into the store.
    pub fn subscribe_with_wake(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Receiver<ShelfEvent> {
        let (tx, rx) = channel();
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((EventSender::All(tx), Some(Box::new(wake))));
        rx
    }

    /// A bounded stream for recoverable background work. A full stream sets the overflow flag
    /// so the consumer can reconstruct work from the database.
    pub fn subscribe_bounded_with_wake(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (Receiver<ShelfEvent>, Arc<AtomicBool>) {
        let (tx, rx) = sync_channel(256);
        let overflow = Arc::new(AtomicBool::new(false));
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                EventSender::Bounded(tx, overflow.clone()),
                Some(Box::new(wake)),
            ));
        (rx, overflow)
    }

    /// Page file metadata and return jobs whose cached PNG is absent. The cursor advances
    /// across cached entries as well, so recovery also reaches older missing thumbnails.
    pub fn pending_thumbnail_jobs(
        &self,
        after: i64,
    ) -> Result<(Option<i64>, Vec<ThumbnailJob>)> {
        let limit = 16;
        let page = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, file_path, kind, thumb FROM items
                     WHERE seq > ?1 AND file_path IS NOT NULL AND kind IN ('image', 'video')
                       AND length(CAST(file_path AS BLOB)) <= 131072
                       AND (thumb IS NULL OR length(CAST(thumb AS BLOB)) <= 131072)
                     ORDER BY seq LIMIT ?2",
                )
                .db()?;
            let rows = stmt
                .query_map(params![after, limit], |row| {
                    let kind: String = row.get(3)?;
                    Ok((
                        row.get(0)?,
                        ItemId(row.get(1)?),
                        PathBuf::from(row.get::<_, String>(2)?),
                        kind_from_str(&kind).unwrap_or(Kind::File),
                        row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                    ))
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        let next = page.last().filter(|_| page.len() == limit).map(|row| row.0);
        let jobs = page
            .into_iter()
            .filter(|(_, _, source, _, thumb)| match thumb {
                #[cfg(feature = "thumbnails")]
                Some(thumb) if thumb.is_file() => crate::thumbs::is_old_thumbnail(thumb, source),
                #[cfg(not(feature = "thumbnails"))]
                Some(thumb) if thumb.is_file() => false,
                _ => true,
            })
            .map(|(_, id, path, kind, _)| (id, path, kind))
            .collect();
        Ok((next, jobs))
    }

    /// The app-owned shelf folder (as passed to `open`).
    pub fn shelf_dir(&self) -> &Path {
        &self.shelf_dir
    }

    /// Where thumbnails are cached (`<shelf>/thumbs/`).
    pub fn thumbs_dir(&self) -> PathBuf {
        self.shelf_dir.join(THUMBS_DIR_NAME)
    }

    /// Whether `Query::Search` uses the FTS5 index (otherwise the `instr()` fallback).
    pub fn fts_enabled(&self) -> bool {
        self.fts
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.lock()
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Publish a file under an exclusive, unique directory, preserving its basename.
    pub fn write_owned_file(&self, file_name: &str, data: &[u8], thumb: bool) -> Result<PathBuf> {
        let dir = if thumb {
            self.thumbs_dir()
        } else {
            self.shelf_dir.clone()
        };
        self.publish_blob(&dir, file_name, |file| {
            file.write_all(data)?;
            Ok(())
        })
        .map(|(path, ())| path)
    }

    fn publish_blob<T>(
        &self,
        root: &Path,
        file_name: &str,
        write: impl FnOnce(&mut fs::File) -> Result<T>,
    ) -> Result<(PathBuf, T)> {
        let run = || -> Result<(PathBuf, T)> {
            let dir = tempfile::Builder::new()
                .prefix(BLOB_PREFIX)
                .tempdir_in(root)?;
            let mut staging = tempfile::Builder::new()
                .suffix(PART_SUFFIX)
                .tempfile_in(dir.path())?;
            let value = write(staging.as_file_mut())?;
            staging.as_file().sync_all()?;
            let path = dir.path().join(clean_file_name(file_name));
            staging.persist_noclobber(&path).map_err(|err| err.error)?;
            let _ = dir.keep();
            Ok((path, value))
        };
        let res = run();
        if let Err(err) = &res {
            if let Some(kind) = err.storage_kind() {
                self.record_storage_error(kind, &err.to_string(), true);
            }
        }
        res
    }

    /// Discard a candidate from a failed or deduplicated publication.
    pub fn discard_blob(&self, path: &Path) {
        remove_blob(path);
    }

    /// Scan a bounded number of entries per call. Retain the cursor so large stores
    /// progress across idle ticks without collecting a directory listing in memory.
    /// Skipped immediately when storage is unhealthy, and never deletes owned payload blobs
    /// that pre-date a corruption recovery.
    pub(super) fn collect_orphan_blobs(&self, grace: std::time::Duration) -> Result<()> {
        self.ensure_healthy()?;
        let mut scan = self.gc_scan.lock().unwrap_or_else(|err| err.into_inner());
        if scan.is_none() {
            // Start of a new GC cycle: also drop sealed blobs no protected file references.
            if let Err(err) = self.collect_orphan_sealed() {
                eprintln!("warning: sealed blob cleanup deferred: {err}");
            }
            *scan = Some((
                fs::read_dir(&self.shelf_dir)?,
                fs::read_dir(self.thumbs_dir())?,
            ));
        }
        let (payloads, previews) = scan.as_mut().expect("scan initialized");
        let conn = self.lock();
        // Resolve references before touching disk. The unique directory identity remains
        // the same when a row uses a relative path.
        let mut candidates = std::collections::HashMap::new();
        let mut flat = std::collections::HashMap::new();
        for _ in 0..GC_BATCH {
            let payload = payloads.next();
            let preview = payload.is_none();
            let Some(entry) = payload.or_else(|| previews.next()) else {
                *scan = None;
                break;
            };
            let entry = entry?;
            let file_type = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let blob = file_type.is_dir() && name.starts_with(BLOB_PREFIX);
            let flat_thumb = preview
                && file_type.is_file()
                && (name
                    .strip_suffix(".png")
                    .is_some_and(crate::model::valid_thumbnail_id)
                    || name
                        .strip_prefix("thumb-")
                        .and_then(|n| n.strip_suffix(".part"))
                        .is_some_and(crate::model::valid_thumbnail_id));
            if !blob && !flat_thumb {
                continue;
            }
            let modified = entry.metadata()?.modified()?;
            if self.recovered_at.is_some_and(|at| modified <= at) {
                continue;
            }
            if !modified.elapsed().is_ok_and(|age| age >= grace) {
                continue;
            }
            if blob {
                candidates.insert(name.to_ascii_lowercase(), entry.path());
            } else {
                let path = entry.path();
                flat.insert(fs::canonicalize(&path)?, path);
            }
        }
        if candidates.is_empty() && flat.is_empty() {
            return Ok(());
        }
        let query_res = Self::exclude_referenced(&conn, &mut candidates, &mut flat);
        self.observe(query_res, false)?;
        self.ensure_healthy()?;
        for path in candidates.into_values() {
            let _ = fs::remove_dir_all(path);
        }
        for path in flat.into_values() {
            // A worker can replace an old orphan with a fresh PNG before publishing its row.
            if fs::symlink_metadata(&path).is_ok_and(|meta| {
                meta.is_file()
                    && meta
                        .modified()
                        .ok()
                        .and_then(|time| time.elapsed().ok())
                        .is_some_and(|age| age >= grace)
            }) {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }

    /// One query for the entire candidate batch: drops every referenced blob dir from
    /// `candidates`. On a failed read, callers skip deletion.
    fn exclude_referenced_blobs(
        conn: &Connection,
        candidates: &mut std::collections::HashMap<String, PathBuf>,
    ) -> Result<()> {
        Self::exclude_referenced(conn, candidates, &mut std::collections::HashMap::new())
    }

    /// Like [`Self::exclude_referenced_blobs`], and also drops referenced flat thumbnail files
    /// (keyed by canonical path) from `flat`.
    fn exclude_referenced(
        conn: &Connection,
        candidates: &mut std::collections::HashMap<String, PathBuf>,
        flat: &mut std::collections::HashMap<PathBuf, PathBuf>,
    ) -> Result<()> {
        let mut stmt = conn
            .prepare(
                "SELECT file_path, thumb, link_image, link_favicon FROM items
                 WHERE file_path IS NOT NULL OR thumb IS NOT NULL OR link_image IS NOT NULL OR link_favicon IS NOT NULL",
            )
            .db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            if candidates.is_empty() && flat.is_empty() {
                return Ok(());
            }
            for idx in 0..4 {
                if let Some(path) = row.get::<_, Option<String>>(idx).db()? {
                    let path = Path::new(&path);
                    let protected =
                        path.ancestors()
                            .skip(1)
                            .filter_map(Path::file_name)
                            .any(|name| {
                                candidates
                                    .remove(&name.to_string_lossy().to_ascii_lowercase())
                                    .is_some()
                            });
                    if !protected || !flat.is_empty() {
                        if let Ok(resolved) = fs::canonicalize(path) {
                            flat.remove(&resolved);
                            for name in
                                resolved.ancestors().skip(1).filter_map(Path::file_name)
                            {
                                candidates
                                    .remove(&name.to_string_lossy().to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Read a `meta` value (integrators may keep small markers here, e.g. one-time imports).
    pub fn meta(&self, key: &str) -> Option<String> {
        self.try_meta(key).ok().flatten()
    }

    /// Fallible `meta` read that records and surfaces storage errors.
    pub fn try_meta(&self, key: &str) -> Result<Option<String>> {
        self.observe(schema::get_meta(&self.lock(), key).db(), false)
    }

    /// Write a `meta` value. Keys starting with `"shelf."` are reserved for the store itself.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.observe(schema::set_meta(&self.lock(), key, value).db(), true)
    }

    /// Insert an item linked to an outside record (`external_id`, unique). Idempotent: if the
    /// external id is already linked, returns the existing item and `false` without emitting.
    /// Unlike [`ItemStore::insert`] this does **not** de-duplicate by content (the outside record
    /// is the identity, e.g. one `DropStore` file = one item).
    pub fn insert_external(&self, external_id: &str, item: NewItem) -> Result<(Item, bool)> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            if let Some(existing) = query_one(&tx, "WHERE external_id = ?1", &[&external_id])? {
                return Ok((existing, false));
            }
            check_category(&tx, &item.category)?;
            let stored = insert_row(&tx, item, Some(external_id))?;
            tx.commit().db()?;
            self.emit([
                ShelfEvent::Added(stored.id.clone()),
                ShelfEvent::CountsChanged,
            ]);
            Ok((stored, true))
        })();
        self.observe(res, true)
    }

    /// The item linked to `external_id`, if any.
    pub fn find_external(&self, external_id: &str) -> Option<Item> {
        self.try_find_external(external_id).ok().flatten()
    }

    pub fn try_find_external(&self, external_id: &str) -> Result<Option<Item>> {
        self.observe(
            query_one(&self.lock(), "WHERE external_id = ?1", &[&external_id]),
            false,
        )
    }

    /// External identities only, with read errors surfaced to reconcilers.
    pub fn external_ids(&self, prefix: &str) -> Result<Vec<String>> {
        let res = (|| {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT external_id FROM items WHERE external_id IS NOT NULL
                 AND substr(external_id, 1, ?1) = ?2",
                )
                .db()?;
            let rows = stmt
                .query_map(params![prefix.chars().count(), prefix], |row| row.get(0))
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })();
        self.observe(res, false)
    }

    /// The external id linked to an item, if any.
    pub fn external_id_of(&self, id: &ItemId) -> Option<String> {
        let res = self
            .lock()
            .query_row(
                "SELECT external_id FROM items WHERE id = ?1",
                [&id.0],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .db();
        self.observe(res, false).ok().flatten().flatten()
    }

    /// All items whose external id starts with `prefix`, with their external ids.
    pub fn external_items(&self, prefix: &str) -> Vec<(String, Item)> {
        let res: Result<Vec<(String, Item)>> = (|| {
            let conn = self.lock();
            let sql = format!(
                "SELECT external_id, {COLS} FROM items WHERE substr(external_id, 1, ?1) = ?2 ORDER BY seq"
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params![prefix.chars().count() as i64, prefix], |r| {
                    let ext: String = r.get(0)?;
                    Ok((ext, row_to_item_at(r, 1)?))
                })
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false).unwrap_or_default()
    }

    /// Delete the item linked to `external_id` (same file rules as `delete`). Returns whether an
    /// item was removed.
    pub fn delete_external(&self, external_id: &str) -> Result<bool> {
        let Some(item) = self.try_find_external(external_id)? else {
            return Ok(false);
        };
        match self.delete(&item.id) {
            Ok(()) => Ok(true),
            Err(ShelfError::ItemNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Replace every stored field of an existing item (kind, lane, payload, origin, times,
    /// favorite, category, thumbnail, link preview, custom title) except its id. Emits `Changed`
    /// and `CountsChanged`.
    pub fn replace_item(&self, item: &Item) -> Result<()> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let cats = item.all_categories();
            for cat in &cats {
                check_category(&tx, &Some(cat.clone()))?;
            }
            let primary_cat = cats.first().cloned();
            let c = Cols::of(item)?;
            let link = item.link_meta.as_ref();
            let n = tx
                .execute(
                    "UPDATE items SET kind=?2, lane=?3, ptype=?4, text=?5, file_path=?6, file_name=?7,
                        file_size=?8, mime=?9, sha256=?10, origin_device=?11, app_name=?12, source_icon_id=?13,
                        created_at=?14, expires_at=?15, favorite=?16, category=?17, thumb=?18,
                        link_present=?19, link_title=?20, link_image=?21, link_fetched_at=?22,
                        dedupe_key=?23, search_body=?24, is_code=?25,
                        thumb_bytes=?26, link_image_bytes=?27, app_key=?28,
                        link_image_kind=?29, link_description=?30, grain_dictation_id=?31,
                        custom_title=?32, secret_kind=?33, secret_concealed=?34,
                        link_favicon=?35, last_used_at=?36, hidden_from_history=?37
                     WHERE id=?1",
                    params![
                        item.id.0,
                        item.kind.as_str(),
                        item.lane.as_str(),
                        c.ptype,
                        if item.secret_concealed { Some("") } else { c.text },
                        c.file_path,
                        c.file_name,
                        c.file_size,
                        c.mime,
                        c.sha256,
                        item.origin.device,
                        item.origin.app.as_ref().map(|a| &a.name),
                        source_icon_id(&tx, item.origin.app.as_ref())?,
                        to_db(item.created_at),
                        if item.secret_concealed { None } else { item.expires_at.map(to_db) },
                        item.favorite,
                        primary_cat.as_ref().map(|c| &c.0),
                        c.thumb,
                        link.is_some(),
                        link.and_then(|m| m.title.as_ref()),
                        c.link_image,
                        link.map(|m| to_db(m.fetched_at)),
                        if item.secret_concealed { None } else { dedupe_key(&item.payload) },
                        search_body(item),
                        if item.secret_concealed { false } else { library::payload_is_code(&item.payload) },
                        self.preview_size(item.thumb.as_deref()),
                        self.preview_size(link.and_then(|m| m.image.as_deref())),
                        item.origin.app.as_ref().and_then(|a| a.key.as_deref()),
                        link.is_some_and(|m| m.image_kind == crate::LinkImageKind::Favicon),
                        link.and_then(|m| m.description.as_deref()),
                        item.origin.grain_dictation_id,
                        item.custom_title,
                        item.secret_kind.map(|k| k.as_str()),
                        item.secret_concealed,
                        c.link_favicon,
                        item.last_used_at.map(to_db),
                        item.hidden_from_history,
                    ],
                )
                .db()?;
            if n == 0 {
                return Err(ShelfError::ItemNotFound(item.id.0.clone()));
            }
            tx.execute("DELETE FROM item_categories WHERE item_id = ?1", [&item.id.0])
                .db()?;
            for cat in &cats {
                tx.execute(
                    "INSERT OR IGNORE INTO item_categories (item_id, category_id) VALUES (?1, ?2)",
                    params![item.id.0, cat.0],
                )
                .db()?;
            }
            tx.commit().db()?;
            self.emit([
                ShelfEvent::Changed(item.id.clone()),
                ShelfEvent::CountsChanged,
            ]);
            Ok(())
        })();
        self.observe(res, true)
    }

    /// Insert or update an item linked to `external_id` atomically under one lock. On update,
    /// replaces only the externally-owned fields (`kind`, `lane`, `payload`, `origin`,
    /// `created_at`, `expires_at`) and preserves user/background fields (`favorite`, `category`,
    /// `thumb`, `link_meta`). Emits nothing if nothing changed.
    pub fn upsert_external(&self, external_id: &str, item: NewItem) -> Result<Item> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let Some(existing) = query_one(&tx, "WHERE external_id = ?1", &[&external_id])? else {
                check_category(&tx, &item.category)?;
                let stored = insert_row(&tx, item, Some(external_id))?;
                tx.commit().db()?;
                self.emit([
                    ShelfEvent::Added(stored.id.clone()),
                    ShelfEvent::CountsChanged,
                ]);
                return Ok(stored);
            };
            let updated = Item {
                kind: item.kind,
                lane: item.lane,
                payload: item.payload,
                origin: item.origin,
                created_at: item.created_at,
                expires_at: item.expires_at,
                ..existing.clone()
            };
            if updated == existing {
                return Ok(existing);
            }
            let c = Cols::of(&updated)?;
            tx.execute(
                "UPDATE items SET kind=?2, lane=?3, ptype=?4, text=?5, file_path=?6, file_name=?7,
                    file_size=?8, mime=?9, sha256=?10, origin_device=?11, app_name=?12, source_icon_id=?13,
                    created_at=?14, expires_at=?15, dedupe_key=?16, search_body=?17, is_code=?18,
                    app_key=?19, grain_dictation_id=?20
                 WHERE id=?1",
                params![
                    updated.id.0,
                    updated.kind.as_str(),
                    updated.lane.as_str(),
                    c.ptype,
                    c.text,
                    c.file_path,
                    c.file_name,
                    c.file_size,
                    c.mime,
                    c.sha256,
                    updated.origin.device,
                    updated.origin.app.as_ref().map(|a| &a.name),
                    source_icon_id(&tx, updated.origin.app.as_ref())?,
                    to_db(updated.created_at),
                    updated.expires_at.map(to_db),
                    dedupe_key(&updated.payload),
                    search_body(&updated),
                    library::payload_is_code(&updated.payload),
                    updated.origin.app.as_ref().and_then(|a| a.key.as_deref()),
                    updated.origin.grain_dictation_id,
                ],
            )
            .db()?;
            tx.commit().db()?;
            if updated.lane != existing.lane {
                self.emit([
                    ShelfEvent::Changed(updated.id.clone()),
                    ShelfEvent::CountsChanged,
                ]);
            } else {
                self.emit([ShelfEvent::Changed(updated.id.clone())]);
            }
            Ok(updated)
        })();
        self.observe(res, true)
    }

    /// Replace an item's link preview (WP-J). Updates only the link preview and search columns
    /// atomically under the store lock so concurrent changes to other fields are preserved.
    /// Emits `Changed`.
    pub fn set_link_meta(&self, id: &ItemId, meta: Option<LinkMeta>) -> Result<()> {
        let res = (|| {
            let _ = opt_path_str(meta.as_ref().and_then(|m| m.image.as_ref()))?;
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let mut item = query_one(&tx, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            item.link_meta = meta;
            let link = item.link_meta.as_ref();
            let link_image = opt_path_str(link.and_then(|m| m.image.as_ref()))?;
            let link_favicon = opt_path_str(link.and_then(|m| m.favicon.as_ref()))?;
            let body = search_body(&item);
            tx.execute(
                "UPDATE items SET link_present=?2, link_title=?3, link_image=?4,
                    link_fetched_at=?5, search_body=?6, link_image_bytes=?7,
                    link_image_kind=?8, link_description=?9, link_favicon=?10
                 WHERE id=?1",
                params![
                    id.0,
                    link.is_some(),
                    link.and_then(|m| m.title.as_ref()),
                    link_image,
                    link.map(|m| to_db(m.fetched_at)),
                    body,
                    self.preview_size(link.and_then(|m| m.image.as_deref())),
                    link.is_some_and(|m| m.image_kind == crate::LinkImageKind::Favicon),
                    link.and_then(|m| m.description.as_deref()),
                    link_favicon,
                ],
            )
            .db()?;
            tx.commit().db()?;
            self.emit([ShelfEvent::Changed(id.clone())]);
            Ok(())
        })();
        self.observe(res, true)
    }

    /// Update only an item's `expires_at` timestamp (for promoting Quick Send items without
    /// clobbering concurrent changes to other columns). Emits `Changed`.
    pub fn set_expires_at(&self, id: &ItemId, expires_at: Option<u64>) -> Result<()> {
        let res = (|| {
            let conn = self.lock();
            let n = conn
                .execute(
                    "UPDATE items SET expires_at = ?1 WHERE id = ?2",
                    params![expires_at.map(to_db), id.0],
                )
                .db()?;
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            self.emit([ShelfEvent::Changed(id.clone())]);
            Ok(())
        })();
        self.observe(res, true)
    }

    /// Recompute `expires_at` for every unsaved (`expires_at IS NOT NULL`) Quick Send item
    /// atomically in one transaction, touching only the `expires_at` column. Returns how many
    /// items changed and emits `Changed` for each.
    pub fn update_quick_send_expiry(&self, compute: impl Fn(u64) -> u64) -> Result<usize> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let rows: Vec<(String, i64, i64)> = {
                let mut st = tx
                    .prepare(
                        "SELECT id, created_at, expires_at FROM items
                         WHERE lane = ?1 AND expires_at IS NOT NULL",
                    )
                    .db()?;
                let mapped = st
                    .query_map([Lane::QuickSend.as_str()], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .db()?;
                mapped.collect::<rusqlite::Result<Vec<_>>>().db()?
            };
            let mut changed = Vec::new();
            {
                let mut st = tx
                    .prepare("UPDATE items SET expires_at = ?1 WHERE id = ?2")
                    .db()?;
                for (id, created_at, old_expires_at) in rows {
                    let new_expires_at = compute(from_db(created_at));
                    if from_db(old_expires_at) != new_expires_at {
                        st.execute(params![to_db(new_expires_at), &id]).db()?;
                        changed.push(ItemId(id));
                    }
                }
            }
            tx.commit().db()?;
            let count = changed.len();
            if count > 0 {
                self.emit(changed.into_iter().map(ShelfEvent::Changed));
            }
            Ok(count)
        })();
        self.observe(res, true)
    }

    /// Whether `path` resolves to a regular file strictly inside the shelf folder; returns the
    /// resolved path to delete.
    fn owned_file(&self, path: &Path) -> Option<PathBuf> {
        let canon = fs::canonicalize(path).ok()?;
        if canon == self.shelf_dir_canon || !canon.starts_with(&self.shelf_dir_canon) {
            return None;
        }
        if self.db_canon.as_ref() == Some(&canon) {
            return None;
        }
        fs::metadata(&canon).ok().filter(|m| m.is_file())?;
        Some(canon)
    }

    /// Classify shelf-local stored paths and in-place references, including missing files.
    pub fn file_provenance(&self, path: &Path) -> crate::model::FileProvenance {
        use crate::model::FileProvenance;
        if self.owned_file(path).is_some() || (!path.exists() && path.starts_with(&self.shelf_dir))
        {
            FileProvenance::Owned
        } else {
            FileProvenance::Referenced
        }
    }

    /// Remove the owned files of items that were just deleted (rows already gone), unless a
    /// remaining item still references the same path. Errors are ignored (best effort; a file
    /// open in a viewer on Windows stays behind).
    fn remove_owned_files(&self, conn: &Connection, removed: &[Item]) {
        for it in removed {
            if it.secret_kind == Some(crate::secrets::SecretKind::ProtectedFile) {
                self.remove_sealed_blob(&it.id);
            }
            let mut paths: Vec<&Path> = Vec::with_capacity(3);
            if let Payload::File { path, .. } = &it.payload {
                paths.push(path);
            }
            if let Some(t) = &it.thumb {
                paths.push(t);
            }
            if let Some(img) = it.link_meta.as_ref().and_then(|m| m.image.as_ref()) {
                paths.push(img);
            }
            if let Some(fav) = it.link_meta.as_ref().and_then(|m| m.favicon.as_ref()) {
                paths.push(fav);
            }
            self.remove_owned_paths(conn, paths);
        }
    }

    fn remove_owned_paths<'a>(&self, conn: &Connection, paths: impl IntoIterator<Item = &'a Path>) {
        for p in paths {
            let Some(s) = p.to_str() else { continue };
            let still_used = conn
                .query_row(
                    "SELECT 1 FROM items WHERE file_path = ?1 OR thumb = ?1 OR link_image = ?1 OR link_favicon = ?1 LIMIT 1",
                    [s],
                    |_| Ok(()),
                )
                .optional()
                .map(|o| o.is_some())
                .unwrap_or(true);
            if !still_used {
                if let Some(canon) = self.owned_file(p) {
                    remove_blob(&canon);
                }
            }
        }
    }

    pub fn try_list_items(&self, q: &Query, limit: usize, offset: usize) -> Result<Vec<Item>> {
        if let Query::TypedSearch { kind, search } = q {
            let filter = crate::LibraryFilter {
                kind: Some(*kind),
                search: search.clone(),
                ..Default::default()
            };
            return self.library_page(&filter, limit, offset).map(|page| page.items);
        }
        let res = (|| -> rusqlite::Result<Vec<Item>> {
            let conn = self.lock();
            let (filter, arg): (&str, Option<Box<dyn ToSql>>) = match q {
                Query::All => ("WHERE lane != 'locked'", None),
                Query::Lane(Lane::Clipboard) => (
                    "WHERE lane = 'clipboard' AND hidden_from_history = 0",
                    None,
                ),
                Query::Lane(l) => ("WHERE lane = ?3", Some(Box::new(l.as_str()))),
                Query::Category(c) => (
                    "WHERE EXISTS (SELECT 1 FROM item_categories ic WHERE ic.item_id = items.id AND ic.category_id = ?3) AND lane != 'locked'",
                    Some(Box::new(c.0.clone())),
                ),
                Query::Favorites => ("WHERE favorite = 1 AND lane = 'clipboard'", None),
                Query::TypedSearch { .. } => unreachable!("handled by library_page"),
                Query::Search(needle) => {
                    let n = needle.trim().to_lowercase();
                    if n.is_empty() {
                        ("WHERE lane != 'locked'", None)
                    } else if self.fts && n.chars().count() >= FTS_MIN_CHARS {
                        (
                            "WHERE seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?3) AND lane != 'locked'",
                            Some(Box::new(fts_phrase(&n))),
                        )
                    } else {
                        ("WHERE instr(search_body, ?3) > 0 AND lane != 'locked'", Some(Box::new(n)))
                    }
                }
            };
            let order = match q {
                Query::Category(_) => {
                    "ORDER BY (SELECT ic.added_at FROM item_categories ic WHERE ic.item_id = items.id AND ic.category_id = ?3) DESC, created_at DESC, COALESCE(refreshed_order, seq) DESC"
                }
                Query::Favorites => ORDER_FAVORITES,
                _ => ORDER_NEWEST,
            };
            let sql = format!("SELECT {COLS} FROM items {filter} {order} LIMIT ?1 OFFSET ?2");
            let mut st = conn.prepare(&sql)?;
            let limit = to_db_limit(limit);
            let offset = to_db_limit(offset);
            let rows = match &arg {
                Some(a) => st
                    .query_map(params![limit, offset, a], row_to_item)?
                    .collect::<Vec<_>>(),
                None => st
                    .query_map(params![limit, offset], row_to_item)?
                    .collect::<Vec<_>>(),
            };
            collect_decoded(rows)
        })()
        .db();
        self.observe(res, false)
    }

    pub fn try_counts_snapshot(&self) -> Result<Counts> {
        let res = (|| -> rusqlite::Result<Counts> {
            let conn = self.lock();
            let mut c = conn.query_row(
                "SELECT COUNT(*) FILTER (WHERE (?1 OR grain_dictation_id IS NULL) AND lane != 'locked'),
                        COUNT(*) FILTER (WHERE lane = 'quick_send'),
                        COUNT(*) FILTER (WHERE lane = 'clipboard' AND hidden_from_history = 0 AND (?1 OR grain_dictation_id IS NULL)),
                        COUNT(*) FILTER (WHERE favorite AND lane = 'clipboard')
                 FROM items",
                [!self.hide_grain_in(&crate::LibraryTab::All)],
                |r| {
                    Ok(Counts {
                        all: r.get::<_, i64>(0)? as u32,
                        quick_send: r.get::<_, i64>(1)? as u32,
                        clipboard: r.get::<_, i64>(2)? as u32,
                        favorites: r.get::<_, i64>(3)? as u32,
                        ..Default::default()
                    })
                },
            )?;
            let mut st = conn.prepare(
                "SELECT c.id, COUNT(ic.item_id) FROM categories c
                 LEFT JOIN item_categories ic ON ic.category_id = c.id GROUP BY c.id",
            )?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (id, n) = row?;
                c.by_category.insert(CategoryId(id), n as u32);
            }
            let mut st = conn.prepare(
                "SELECT ic.category_id, COUNT(*) FROM items i JOIN item_categories ic ON ic.item_id = i.id
                 WHERE i.lane = 'locked' GROUP BY 1",
            )?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (id, n) = row?;
                if let Some(count) = c.by_category.get_mut(&CategoryId(id)) {
                    *count = count.saturating_sub(n as u32);
                }
            }
            Ok(c)
        })()
        .db();
        self.observe(res, false)
    }

    pub fn try_get_item(&self, id: &ItemId) -> Result<Option<Item>> {
        self.observe(query_one(&self.lock(), "WHERE id = ?1", &[&id.0]), false)
    }

    pub fn try_categories_list(&self) -> Result<Vec<Category>> {
        let res = (|| -> rusqlite::Result<Vec<Category>> {
            let conn = self.lock();
            let mut st = conn.prepare(
                "SELECT id, name, position, color FROM categories ORDER BY position, sync_uid, id",
            )?;
            let rows = st.query_map([], |r| {
                Ok(Category {
                    id: CategoryId(r.get(0)?),
                    name: r.get(1)?,
                    position: r.get::<_, i64>(2)? as u32,
                    color: r.get(3)?,
                })
            })?;
            rows.collect()
        })()
        .db();
        self.observe(res, false)
    }

    /// Set or clear a category's pill background colour (`#RRGGBB` uppercase or `None`).
    /// Emits `CountsChanged`.
    pub fn set_category_color(&self, id: &CategoryId, color: Option<&str>) -> Result<()> {
        let normalized = match color {
            None => None,
            Some(raw) => Some(crate::normalize_category_color(raw).ok_or_else(|| {
                ShelfError::InvalidInput(format!("invalid category colour: {raw}"))
            })?),
        };
        let res = self
            .update_category(id, None, Some(normalized.as_deref()))
            .map(|_| ());
        self.observe(res, true)
    }

    pub fn try_sweep(&self, now: u64, policy: &RetentionPolicy) -> Result<usize> {
        self.ensure_healthy()?;
        let policy = &policy.normalized();
        let mut total = 0;
        loop {
            let n = self.observe(self.sweep_batch(now, policy), true)?;
            total += n;
            if n < RETENTION_BATCH {
                break;
            }
        }
        loop {
            let n = self.observe(self.sweep_payload_budget(policy.clipboard_max_bytes), true)?;
            total += n;
            if n < RETENTION_BATCH {
                return Ok(total);
            }
        }
    }

    fn sweep_batch(&self, now: u64, policy: &RetentionPolicy) -> Result<usize> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction().db()?;
        let age_cutoff = if policy.clipboard_max_age_secs == 0 {
            Some(i64::MAX)
        } else {
            now.checked_sub(policy.clipboard_max_age_secs)
                .map(|t| t.min(i64::MAX as u64) as i64)
        };
        let now = to_db(now);
        let gone = {
            let mut stmt = tx.prepare(
                "WITH cutoff AS (
                    SELECT created_at, id FROM items
                    WHERE lane = 'clipboard' AND favorite = 0 AND hidden_from_history = 0 AND saved_from IS NULL
                        AND secret_concealed = 0
                        AND (NOT ?8 OR grain_dictation_id IS NULL)
                        AND (expires_at IS NULL OR NOT ((expires_at BETWEEN 0 AND ?5)
                            OR (?1 < 0 AND expires_at BETWEEN ?6 AND ?1)))
                    ORDER BY created_at DESC, id DESC LIMIT 1 OFFSET ?2
                 ), evictions AS (
                    SELECT seq FROM items
                    WHERE favorite = 0 AND category IS NULL AND saved_from IS NULL
                        AND secret_concealed = 0
                        AND expires_at IS NOT NULL
                        AND ((expires_at BETWEEN 0 AND ?5) OR (?1 < 0 AND expires_at BETWEEN ?6 AND ?1))
                        AND (external_id IS NULL OR external_id NOT LIKE 'drop:%')
                    ORDER BY seq LIMIT ?4
                 ), history AS (
                    SELECT seq FROM items
                    WHERE lane = 'clipboard' AND favorite = 0 AND hidden_from_history = 0 AND saved_from IS NULL
                        AND secret_concealed = 0
                        AND (NOT ?8 OR grain_dictation_id IS NULL)
                        AND ((created_at <= ?3 AND (ptype IN ('file', 'pending_file') OR ?7))
                            OR (created_at, id) <= (SELECT created_at, id FROM cutoff))
                    ORDER BY created_at, id LIMIT ?4
                 )
                 SELECT id, file_path, thumb, link_image FROM (
                    SELECT id, file_path, thumb, link_image, seq AS sort_time, 0 AS phase
                    FROM items WHERE seq IN (SELECT seq FROM evictions)
                    UNION ALL
                    SELECT id, file_path, thumb, link_image, created_at, 1
                    FROM items WHERE seq IN (SELECT seq FROM history)
                        AND seq NOT IN (SELECT seq FROM evictions)
                 ) ORDER BY phase, sort_time, id LIMIT ?4"
            ).db()?;
            let rows = stmt
                .query_map(
                    params![
                        now,
                        to_db_limit(policy.clipboard_max_items),
                        age_cutoff,
                        RETENTION_BATCH,
                        if now < 0 { i64::MAX } else { now },
                        i64::MIN,
                        policy.text_ages(),
                        // Those that All does not show have no place in it to lose.
                        self.hide_grain_in(&crate::LibraryTab::All)
                    ],
                    read_eviction,
                )
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        self.expire_from_all(&conn, tx, gone)
    }

    fn expire_from_all(
        &self,
        conn: &Connection,
        tx: rusqlite::Transaction<'_>,
        gone: Vec<Eviction>,
    ) -> Result<usize> {
        if gone.is_empty() {
            return Ok(0);
        }
        let mut removed = Vec::new();
        let mut events = Vec::with_capacity(gone.len() + 1);
        tx.execute("UPDATE library_state SET applying = 1", [])
            .db()?;
        for eviction in gone {
            let id = &eviction.0;
            tx.execute(
                "INSERT INTO library_fields(kind, uid, field, value, stamp)
                 SELECT 1, f.uid, 'local:all_retained', f.stamp, ''
                 FROM library_fields f JOIN items i ON i.sync_uid = f.uid
                 WHERE i.id = ?1 AND f.kind = 1 AND f.field = 'all'
                 ON CONFLICT(kind, uid, field) DO UPDATE SET value = excluded.value",
                [&id.0],
            )
            .db()?;
            if tx.execute(
                "UPDATE items SET hidden_from_history = 1 WHERE id = ?1 AND category IS NOT NULL",
                [&id.0],
            ).db()? != 0 {
                events.push(ShelfEvent::Changed(id.clone()));
            } else {
                // Its file is not waited for any longer.
                tx.execute(
                    "DELETE FROM library_pending
                     WHERE uid = (SELECT sync_uid FROM items WHERE id = ?1)",
                    [&id.0],
                )
                .db()?;
                tx.execute("DELETE FROM items WHERE id = ?1", [&id.0]).db()?;
                events.push(ShelfEvent::Removed(id.clone()));
                removed.push(eviction);
            }
        }
        tx.execute("UPDATE library_state SET applying = 0", [])
            .db()?;
        tx.commit().db()?;
        let count = events.len();
        for (id, paths) in &removed {
            self.remove_sealed_blob(id);
            self.remove_owned_paths(conn, paths.iter().flatten().map(PathBuf::as_path));
        }
        events.push(ShelfEvent::CountsChanged);
        self.emit(events);
        Ok(count)
    }

    fn insert_with_history_visibility(
        &self,
        item: NewItem,
        refresh_history: bool,
        hidden_from_history: bool,
        local_only: bool,
    ) -> Result<(Item, bool)> {
        let res = (|| -> Result<(Item, bool)> {
            if let Some(category) = &item.category {
                self.check_can_lock(category)?;
            }
            // Seal outside the SQLite connection lock so OS keychain / DPAPI calls never block DB readers.
            let sealed = if item.secret_concealed {
                Some(self.seal_new_secret(&item)?)
            } else {
                None
            };
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let (stored, inserted, refreshed) = if local_only {
                tx.execute("UPDATE library_state SET applying = 1", [])
                    .db()?;
                let stored = insert_row_with_uid(
                    &tx,
                    item,
                    None,
                    sealed.as_deref(),
                    None,
                    hidden_from_history,
                )?;
                tx.execute(
                    "INSERT INTO library_objects(kind, uid, rev) VALUES (1, ?1, 0)",
                    [&stored.id.0],
                )
                .db()?;
                tx.execute(
                    "INSERT INTO library_fields VALUES (1, ?1, 'local:private', 'true', '')",
                    [&stored.id.0],
                )
                .db()?;
                tx.execute("UPDATE library_state SET applying = 0", [])
                    .db()?;
                (stored, true, false)
            } else {
                insert_or_refresh(
                    &tx,
                    item,
                    sealed.as_deref(),
                    refresh_history,
                    hidden_from_history,
                )?
            };
            tx.commit().db()?;
            drop(conn);
            self.emit(stored_events(&stored, inserted, refreshed));
            if stored.category.is_some() {
                self.settle_added(&stored.id)?;
            }
            Ok((stored, inserted))
        })();
        self.observe(res, true)
    }

    pub fn set_all_retention_age(&self, seconds: u64) -> Result<()> {
        schema::set_meta(&self.lock(), "library_all_max_age", &seconds.to_string()).db()
    }
}

type Eviction = (ItemId, [Option<PathBuf>; 3]);

fn read_eviction(row: &Row<'_>) -> rusqlite::Result<Eviction> {
    Ok((
        ItemId(row.get(0)?),
        [
            row.get::<_, Option<String>>(1)?.map(PathBuf::from),
            row.get::<_, Option<String>>(2)?.map(PathBuf::from),
            row.get::<_, Option<String>>(3)?.map(PathBuf::from),
        ],
    ))
}

fn check_category(conn: &Connection, c: &Option<CategoryId>) -> Result<()> {
    if let Some(c) = c {
        let known = conn
            .query_row("SELECT 1 FROM categories WHERE id = ?1", [&c.0], |_| Ok(()))
            .optional()
            .db()?
            .is_some();
        if !known {
            return Err(ShelfError::CategoryNotFound(c.0.clone()));
        }
    }
    Ok(())
}

fn query_many(conn: &Connection, filter_and_order: &str, args: &[&dyn ToSql]) -> Result<Vec<Item>> {
    let sql = format!("SELECT {COLS} FROM items {filter_and_order}");
    let mut st = conn.prepare(&sql).db()?;
    let rows = st.query_map(args, row_to_item).db()?;
    collect_decoded(rows).db()
}

/// [`query_one`] with [`row_to_item_raw`].
fn query_raw(conn: &Connection, filter: &str, args: &[&dyn ToSql]) -> Result<Option<Item>> {
    let sql = format!("SELECT {COLS} FROM items {filter} LIMIT 1");
    conn.prepare_cached(&sql)
        .db()?
        .query_row(args, row_to_item_raw)
        .optional()
        .db()
}

fn query_one(conn: &Connection, filter: &str, args: &[&dyn ToSql]) -> Result<Option<Item>> {
    Ok(query_many(conn, &format!("{filter} LIMIT 1"), args)?
        .into_iter()
        .next())
}

/// Allocate a monotonic order for insertions and History refreshes.
fn next_order(conn: &Connection) -> Result<i64> {
    let next: i64 = schema::get_meta(conn, schema::META_NEXT_SEQ)
        .db()?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .max(
            conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM items", [], |r| {
                r.get::<_, i64>(0)
            })
            .db()?,
        )
        + 1;
    schema::set_meta(conn, schema::META_NEXT_SEQ, &next.to_string()).db()?;
    Ok(next)
}

/// Allocate a globally unique item id, with the insertion order as its prefix.
fn next_id(conn: &Connection) -> Result<(i64, ItemId)> {
    let next = next_order(conn)?;
    let suffix = sync::id_suffix(conn).db()?;
    Ok((next, ItemId(format!("it-{next:012}-{suffix}"))))
}

/// Called in the same write transaction as the referencing item.
fn source_icon_id(conn: &Connection, app: Option<&SourceApp>) -> Result<Option<i64>> {
    let Some((name, png)) = app.and_then(|app| Some((&app.name, app.icon_png.as_deref()?))) else {
        return Ok(None);
    };
    if let Some(id) = conn.query_row(
        "SELECT id FROM source_icons WHERE app_name = ?1 AND png = ?2",
        params![name, png],
        |row| row.get(0),
    ).optional().db()? {
        return Ok(Some(id));
    }
    let id = conn.query_row(
        "INSERT INTO source_icons(app_name, png) VALUES (?1, ?2) RETURNING id",
        params![name, png],
        |row| row.get(0),
    ).db()?;
    Ok(Some(id))
}

fn insert_row(conn: &Connection, n: NewItem, external_id: Option<&str>) -> Result<Item> {
    insert_row_with_uid(conn, n, external_id, None, None, false)
}

fn insert_row_with_uid(
    conn: &Connection,
    mut n: NewItem,
    external_id: Option<&str>,
    sealed_secret: Option<&[u8]>,
    uid: Option<&str>,
    hidden_from_history: bool,
) -> Result<Item> {
    let (seq, id) = next_id(conn)?;
    if n.secret_concealed {
        // Never persist plaintext in `items.text` or return plaintext in card summaries.
        // Concealed secrets stay protected until manually deleted.
        n.kind = Kind::Text;
        n.payload = Payload::Text(String::new());
        n.expires_at = None;
    }
    let mut item = Item::from_new(id, n);
    item.hidden_from_history = hidden_from_history;
    let c = Cols::of(&item)?;
    let source_icon = source_icon_id(conn, item.origin.app.as_ref())?;
    let dedupe = if item.secret_concealed {
        None
    } else {
        dedupe_key(&item.payload)
    };
    let is_code = !item.secret_concealed && library::payload_is_code(&item.payload);
    // An insert compiles the index and trigger programs too, even for an ordinary
    // History capture that never enters the conditional sync triggers.
    let mut insert = conn.prepare_cached(
        "INSERT INTO items (seq, id, kind, lane, ptype, text, file_path, file_name, file_size, mime,
            sha256, origin_device, app_name, source_icon_id, created_at, expires_at, favorite, category,
            thumb, link_present, link_title, link_image, link_fetched_at, dedupe_key, search_body,
            external_id, is_code, app_key, grain_dictation_id, custom_title, secret_kind, secret_concealed, sync_uid, desktop_peer, hidden_from_history, sealed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, 0, NULL, NULL, NULL, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, coalesce(?29, ?2), ?30, ?31, ?32)",
    )
    .db()?;
    insert
        .execute(params![
            seq,
            item.id.0,
            item.kind.as_str(),
            item.lane.as_str(),
            c.ptype,
            c.text,
            c.file_path,
            c.file_name,
            c.file_size,
            c.mime,
            c.sha256,
            item.origin.device,
            item.origin.app.as_ref().map(|a| &a.name),
            source_icon,
            to_db(item.created_at),
            item.expires_at.map(to_db),
            item.favorite,
            item.category.as_ref().map(|c| &c.0),
            c.thumb,
            dedupe,
            search_body(&item),
            external_id,
            is_code,
            item.origin.app.as_ref().and_then(|a| a.key.as_deref()),
            item.origin.grain_dictation_id,
            item.custom_title,
            item.secret_kind.map(|k| k.as_str()),
            item.secret_concealed,
            uid,
            item.origin.desktop_peer,
            item.hidden_from_history,
            sealed_secret.is_some(),
        ])
        .db()?;
    if let Some(cat) = &item.category {
        let added_at = to_db(item.created_at.saturating_mul(1000));
        conn.execute(
            "INSERT OR IGNORE INTO item_categories (item_id, category_id, added_at) VALUES (?1, ?2, ?3)",
            params![item.id.0, cat.0, added_at],
        )
        .db()?;
    }
    if item.favorite {
        let starred_at = to_db(item.created_at.saturating_mul(1000));
        conn.execute(
            "UPDATE items SET starred_at = ?1 WHERE id = ?2",
            params![starred_at, item.id.0],
        )
        .db()?;
    }
    if let Some(sealed) = sealed_secret {
        conn.execute(
            "INSERT INTO item_formats (item_id, format, data) VALUES (?1, ?2, ?3)",
            params![item.id.0, locked::SEALED, sealed],
        )
        .db()?;
    }
    Ok(item)
}

/// Keep only the final path component and drop characters Windows rejects.
fn clean_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !cloudwind_core::origin::is_direction_control(*c))
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows strips trailing dots and spaces.
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        return "item".to_owned();
    }
    // Windows device names (`CON.png` would open the console device, not a file).
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let mut name = if RESERVED.contains(&stem.as_str()) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    };
    // Linux, macOS and Android take 255 bytes, Windows 255 characters: a name that came from there
    // can be three times too long here. The room left is for what copies of it add.
    const MAX_BYTES: usize = 200;
    if name.len() > MAX_BYTES {
        let (stem, ext) = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && ext.len() <= 16 => (stem, format!(".{ext}")),
            _ => (name.as_str(), String::new()),
        };
        let mut cut = (MAX_BYTES - ext.len()).min(stem.len());
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        name = format!("{}{ext}", &stem[..cut]);
        name.truncate(name.trim_end_matches(['.', ' ']).len());
    }
    name
}

fn remove_blob(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(dir) = path.parent().filter(|dir| {
        dir.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(BLOB_PREFIX))
    }) {
        let _ = fs::remove_dir(dir);
    }
}

fn check_marker_path(db_path: &Path) -> PathBuf {
    db_path.with_extension("needs-check")
}

fn append_os_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

fn read_recovered_at(conn: &Connection) -> Option<SystemTime> {
    let secs: u64 = schema::get_meta(conn, schema::META_RECOVERED_AT)
        .ok()
        .flatten()?
        .parse()
        .ok()?;
    // The marker has second precision. Preserve blobs from the whole recovery second.
    UNIX_EPOCH.checked_add(Duration::from_secs(secs.checked_add(1)?))
}

fn run_quick_check(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA quick_check(1)").db()?;
    let mut rows = stmt.query([]).db()?;
    let first: Option<String> = match rows.next().db()? {
        Some(row) => Some(row.get(0).db()?),
        None => None,
    };
    match first.as_deref() {
        Some("ok") => Ok(()),
        Some(reason) => Err(ShelfError::storage(
            StorageHealthKind::Corrupt,
            format!("shelf database failed quick_check: {reason}"),
        )),
        None => Err(ShelfError::storage(
            StorageHealthKind::Corrupt,
            "shelf database failed quick_check: empty result",
        )),
    }
}

fn probe_quick_check(db_path: &Path, busy_timeout: Duration) -> Result<()> {
    let conn = Connection::open(db_path).db()?;
    conn.busy_timeout(busy_timeout).db()?;
    run_quick_check(&conn)
}

fn has_corrupt_header(db_path: &Path) -> Result<bool> {
    use std::io::Read;
    const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
    let mut file = match fs::File::open(db_path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut header = [0u8; 16];
    if len < 16 {
        return Ok(true);
    }
    file.read_exact(&mut header)?;
    Ok(&header != SQLITE_MAGIC)
}

fn try_open_file(
    db_path: &Path,
    busy_timeout: Duration,
    run_check: bool,
) -> Result<(Connection, bool, Option<String>)> {
    // Detect non-SQLite / truncated headers before SQLite opens the file, so SQLite cannot
    // delete or alter `-wal`/`-shm` sidecars before we move everything aside.
    if has_corrupt_header(db_path)? {
        return Err(ShelfError::storage(
            StorageHealthKind::Corrupt,
            "shelf database header is not a valid SQLite 3 database",
        ));
    }
    let mut conn = Connection::open(db_path).db()?;
    conn.busy_timeout(busy_timeout).db()?;
    conn.pragma_update(None, "foreign_keys", true).db()?;
    // Keep SQLite's private page cache modest (512 KiB instead of 2 MiB); the OS file cache
    // still keeps hot B-tree pages fast without adding private bytes during scroll/search.
    conn.pragma_update(None, "cache_size", -512i64).db()?;
    conn.set_prepared_statement_cache_capacity(8);
    let version = schema::user_version(&conn).db()?;
    if version > SCHEMA_VERSION {
        return Err(ShelfError::storage(
            StorageHealthKind::NewerSchema,
            format!(
                "shelf database schema version {version} is newer than this Cloudwind supports \
                 ({SCHEMA_VERSION}); update Cloudwind"
            ),
        ));
    }
    if run_check && version > 0 {
        run_quick_check(&conn)?;
    }
    // WAL with synchronous=NORMAL: a commit no longer fsyncs a rollback journal and the database
    // several times (about 4 ms per received file on Windows, docs/LAN_SPEED.md). Still crash-safe;
    // a power cut can lose only the last commits.
    if version == 0 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
            .db()?;
    }
    let wal_warning = match conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))
    {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => None,
        Ok(mode) => Some(format!(
            "SQLite stayed in '{mode}' journal mode instead of WAL"
        )),
        Err(err) => {
            if let Some(kind) = classify_rusqlite_error(&err) {
                return Err(ShelfError::storage(kind, err.to_string()));
            }
            Some(format!("Could not enable WAL journal mode: {err}"))
        }
    };
    conn.pragma_update(None, "synchronous", "NORMAL").db()?;
    let fts = schema::migrate(&mut conn)?;
    sync::ensure_triggers(&mut conn).db()?;
    library_sync::begin_session(&mut conn)?;
    schema::ensure_shelf_indexes(&conn)?;
    // Secrets never auto-expire: clear any legacy expiry timers on existing concealed rows.
    // Check with a read query first so opening an already-migrated or read-only database
    // never starts a write transaction.
    let has_expiring_secret: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE secret_concealed = 1 AND expires_at IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .db()?;
    if has_expiring_secret {
        conn.execute(
            "UPDATE items SET expires_at = NULL WHERE secret_concealed = 1 AND expires_at IS NOT NULL",
            [],
        )
        .db()?;
    }
    Ok((conn, fts, wal_warning))
}

/// Move `<db>`, `<db>-wal`, `<db>-shm`, and `<db>-journal` aside to
/// `<stem>.corrupt-<timestamp>.<ext>*` without deleting or overwriting anything.
fn move_corrupt_aside(db_path: &Path) -> Result<String> {
    let parent = db_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = db_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("shelf");
    let ext = db_path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("db");
    let ts = crate::now_secs();
    let mut backup_path = parent.join(format!("{stem}.corrupt-{ts}.{ext}"));
    let mut seq = 1u32;
    while backup_path.exists() {
        backup_path = parent.join(format!("{stem}.corrupt-{ts}-{seq}.{ext}"));
        seq += 1;
    }
    fs::rename(db_path, &backup_path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let src = append_os_suffix(db_path, suffix);
        if src.exists() {
            let dst = append_os_suffix(&backup_path, suffix);
            if let Err(err) = fs::rename(&src, &dst) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err.into());
                }
            }
        }
    }
    Ok(backup_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| backup_path.display().to_string()))
}

fn insert_or_refresh(
    tx: &Connection,
    item: NewItem,
    sealed: Option<&[u8]>,
    refresh_history: bool,
    hidden_from_history: bool,
) -> Result<(Item, bool, bool)> {
    check_category(tx, &item.category)?;
    let hidden_from_history = hidden_from_history
        || item.category.as_ref().is_some_and(|cid| {
            tx.query_row("SELECT shared FROM categories WHERE id = ?1", [&cid.0], |r| {
                r.get::<_, i64>(0)
            })
            .ok()
                == Some(0)
        });
    if !item.secret_concealed {
        if let Some(key) = dedupe_key(&item.payload) {
            let name = match &item.payload {
                Payload::File { name, .. } | Payload::PendingFile { name, .. } => {
                    Some(name.as_str())
                }
                _ => None,
            };
            let lo = to_db(item.created_at.saturating_sub(DEDUPE_WINDOW_SECS));
            let hi = to_db(item.created_at.saturating_add(DEDUPE_WINDOW_SECS));
            // Re-copying something already in uncategorized History moves it to the top at
            // any age (Ditto/CopyQ/Maccy behaviour); everything else only dedupes within the
            // window.
            let history =
                refresh_history && item.lane == Lane::Clipboard && item.category.is_none();
            // The same text from another device is the same card, wherever it is copied next.
            let anywhere = history && item.payload.as_text().is_some();
            // Signed storage wraps once within the u64 time domain.
            let time = if history {
                "?6 = ?6 AND ?7 = ?7 ORDER BY created_at DESC, seq DESC"
            } else if lo <= hi {
                "created_at BETWEEN ?6 AND ?7 ORDER BY seq"
            } else {
                "(created_at >= ?6 OR created_at <= ?7) ORDER BY seq"
            };
            if let Some(mut dup) = query_one(
                tx,
                &format!(
                    "WHERE dedupe_key = ?1 AND lane = ?2 AND category IS ?3
                          AND file_name IS ?5
                          AND (?9 OR (origin_device = ?4 AND desktop_peer = ?8))
                          AND grain_dictation_id IS NULL AND secret_concealed = 0
                          AND NOT EXISTS (SELECT 1 FROM library_fields WHERE kind = 1
                              AND uid = items.sync_uid AND field = 'local:private') AND {time}"
                ),
                &[
                    &key,
                    &item.lane.as_str(),
                    &item.category.as_ref().map(|c| &c.0),
                    &item.origin.device,
                    &name,
                    &lo,
                    &hi,
                    &item.origin.desktop_peer,
                    &anywhere,
                ],
            )? {
                if refresh_history
                    && item.lane == Lane::Clipboard
                    && item.category.is_none()
                    && item.created_at >= dup.created_at
                {
                    dup.created_at = item.created_at;
                    let order = next_order(&tx)?;
                    tx.execute(
                        "UPDATE items SET created_at = ?1, refreshed_order = ?2, hidden_from_history = 0 WHERE id = ?3",
                        params![to_db(dup.created_at), order, dup.id.0],
                    )
                    .db()?;
                    if dup.origin.app != item.origin.app {
                        dup.origin = item.origin;
                        tx.execute(
                            "UPDATE items SET app_name = ?1, app_key = ?2, source_icon_id = ?3,
                                search_body = ?4 WHERE id = ?5",
                            params![
                                dup.origin.app.as_ref().map(|app| &app.name),
                                dup.origin.app.as_ref().and_then(|app| app.key.as_deref()),
                                source_icon_id(tx, dup.origin.app.as_ref())?,
                                search_body(&dup),
                                dup.id.0,
                            ],
                        )
                        .db()?;
                    }
                    return Ok((dup, false, true));
                }
                return Ok((dup, false, false));
            }
        }
    }
    let stored = insert_row_with_uid(tx, item, None, sealed, None, hidden_from_history)?;
    Ok((stored, true, false))
}

fn stored_events(item: &Item, inserted: bool, refreshed: bool) -> impl Iterator<Item = ShelfEvent> {
    [
        if inserted { Some(ShelfEvent::Added(item.id.clone())) }
        else if refreshed { Some(ShelfEvent::Changed(item.id.clone())) }
        else { None },
        inserted.then_some(ShelfEvent::CountsChanged),
    ].into_iter().flatten()
}

impl ItemStore for SqliteStore {
    fn health(&self) -> StorageHealth {
        SqliteStore::health(self)
    }

    fn release_memory(&self) {
        // Flush cached prepared statements first (compiled VDBE programs + pinned schema/pages),
        // then release SQLite's clean page-cache pages back to the allocator.
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        conn.flush_prepared_statement_cache();
        let _ = conn.release_memory();
    }

    fn unseal_protected(&self, id: &ItemId) -> Result<Option<crate::ProtectedPayload>> {
        self.unseal_protected_payload(id)
    }

    fn protect_item(&self, id: &ItemId) -> Result<Item> {
        self.protect_existing_item(id)
    }

    fn unprotect_item(&self, id: &ItemId) -> Result<Item> {
        self.unprotect_existing_item(id)
    }

    fn update_secret_value(&self, id: &ItemId, value: String) -> Result<Item> {
        self.update_concealed_value(id, value)
    }

    fn decrypt_protected_file(&self, id: &ItemId, dst_dir: &Path) -> Result<PathBuf> {
        self.decrypt_protected_file_to(id, dst_dir)
    }

    fn unseal_secret(&self, id: &ItemId) -> Result<Option<String>> {
        SqliteStore::unseal_secret(self, id)
    }

    fn try_list(&self, q: &Query, limit: usize, offset: usize) -> Result<Vec<Item>> {
        self.try_list_items(q, limit, offset)
    }

    fn try_counts(&self) -> Result<Counts> {
        self.try_counts_snapshot()
    }

    fn try_get(&self, id: &ItemId) -> Result<Option<Item>> {
        self.try_get_item(id)
    }

    fn try_categories(&self) -> Result<Vec<Category>> {
        self.try_categories_list()
    }

    fn try_list_filtered(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Item>> {
        self.library_items(filter, limit, offset)
    }

    fn try_list_cards(&self, filter: &crate::LibraryFilter) -> Result<Vec<Item>> {
        self.library_cards(filter)
    }

    fn try_list_cards_page(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<crate::LibraryPage> {
        self.library_cards_page(filter, limit, offset, exclude_ids)
    }

    fn try_list_cards_window(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<Item>> {
        self.library_cards_window(filter, limit, offset, exclude_ids)
    }

    fn try_get_card(&self, id: &ItemId) -> Result<Option<Item>> {
        self.get_card(id)
    }

    fn try_list_card_ids(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<ItemId>> {
        self.library_card_ids(filter, limit, offset, exclude_ids)
    }

    fn try_card_index(
        &self,
        filter: &crate::LibraryFilter,
        id: &ItemId,
        exclude_ids: &[ItemId],
    ) -> Result<Option<usize>> {
        self.card_index(filter, id, exclude_ids)
    }

    fn try_present_types(&self, tab: &crate::LibraryTab) -> Result<Vec<crate::TypeFilter>> {
        self.present_types(tab)
    }

    fn try_search_facets(&self, filter: &crate::LibraryFilter) -> Result<crate::SearchFacets> {
        self.search_facets(filter)
    }

    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item> {
        self.try_list_items(q, limit, offset).unwrap_or_default()
    }

    fn counts(&self) -> Counts {
        self.try_counts_snapshot().unwrap_or_default()
    }

    fn get(&self, id: &ItemId) -> Option<Item> {
        self.try_get_item(id).ok().flatten()
    }

    fn insert_grain_dictation(&self, item: NewItem) -> Result<Option<Item>> {
        self.file_grain_dictation(item)
    }

    fn insert_with_status(&self, item: NewItem, refresh_history: bool) -> Result<(Item, bool)> {
        self.insert_with_history_visibility(item, refresh_history, false, false)
    }

    fn insert_for_capture(
        &self,
        item: NewItem,
        hidden_from_history: bool,
        local_only: bool,
    ) -> Result<(Item, bool)> {
        self.insert_with_history_visibility(item, true, hidden_from_history, local_only)
    }

    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()> {
        let res = (|| {
            if self.move_out_of_lock(id, c.as_ref())? {
                return Ok(());
            }
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            check_category(&tx, &c)?;
            let n = if let Some(ref cat) = c {
                tx.execute("DELETE FROM item_categories WHERE item_id = ?1", [&id.0])
                    .db()?;
                let n = tx
                    .execute(
                        "UPDATE items SET category = ?1 WHERE id = ?2",
                        params![cat.0, id.0],
                    )
                    .db()?;
                if n > 0 {
                    library_sync::materialize_all(&tx, &id.0, &cat.0)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO item_categories (item_id, category_id, added_at)
                         VALUES (?1, ?2, MAX(COALESCE((SELECT MAX(added_at) FROM item_categories WHERE category_id = ?2), 0) + 1, ?3))",
                        params![id.0, cat.0, now_ms_db()],
                    )
                    .db()?;
                }
                n
            } else {
                // Moving an item back out of all categories always restores it to All/History.
                tx.execute("DELETE FROM item_categories WHERE item_id = ?1", [&id.0])
                    .db()?;
                tx.execute(
                    "UPDATE items SET category = NULL, hidden_from_history = 0 WHERE id = ?1",
                    params![id.0],
                )
                .db()?
            };
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            tx.commit().db()?;
            drop(conn);
            self.settle_added(id)?;
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn add_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        let res = (|| {
            if self.move_out_of_lock(id, Some(c))? {
                return Ok(());
            }
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            check_category(&tx, &Some(c.clone()))?;
            let exists = tx
                .query_row("SELECT 1 FROM items WHERE id = ?1", [&id.0], |_| Ok(()))
                .optional()
                .db()?
                .is_some();
            if !exists {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            library_sync::materialize_all(&tx, &id.0, &c.0)?;
            tx.execute(
                "INSERT OR IGNORE INTO item_categories (item_id, category_id, added_at)
                 VALUES (?1, ?2, MAX(COALESCE((SELECT MAX(added_at) FROM item_categories WHERE category_id = ?2), 0) + 1, ?3))",
                params![id.0, c.0, now_ms_db()],
            )
            .db()?;
            tx.execute(
                "UPDATE items SET category = COALESCE(category, ?1) WHERE id = ?2",
                params![c.0, id.0],
            )
            .db()?;
            tx.commit().db()?;
            drop(conn);
            self.settle_added(id)?;
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn remove_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let exists = tx
                .query_row("SELECT 1 FROM items WHERE id = ?1", [&id.0], |_| Ok(()))
                .optional()
                .db()?
                .is_some();
            if !exists {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            let item = query_raw(&tx, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            if item.lane != Lane::QuickSend
                && item.hidden_from_history
                && item.all_categories().as_slice() == [c.clone()]
            {
                let last = if item.lane == Lane::Locked {
                    library_sync::LastPlace::Delete
                } else {
                    library_sync::last_place(&tx, id, &c.0)?
                };
                if !matches!(last, library_sync::LastPlace::Delete) {
                    tx.execute(
                        "DELETE FROM item_categories WHERE item_id = ?1 AND category_id = ?2",
                        params![id.0, c.0],
                    )
                    .db()?;
                    // What follows is how it looks here, and nothing to tell the others.
                    tx.execute("UPDATE library_state SET applying = 1", [])
                        .db()?;
                }
                if matches!(last, library_sync::LastPlace::KeepInAll) {
                    tx.execute(
                        "UPDATE items SET category = NULL, hidden_from_history = 0 WHERE id = ?1",
                        [&id.0],
                    )
                    .db()?;
                    tx.execute("UPDATE library_state SET applying = 0", [])
                        .db()?;
                    tx.commit().db()?;
                    self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
                    return Ok(());
                }
                tx.execute("DELETE FROM items WHERE id = ?1", [&id.0])
                    .db()?;
                tx.execute("UPDATE library_state SET applying = 0", [])
                    .db()?;
                tx.commit().db()?;
                self.remove_owned_files(&conn, std::slice::from_ref(&item));
                self.emit([ShelfEvent::Removed(id.clone()), ShelfEvent::CountsChanged]);
                return Ok(());
            }
            tx.execute(
                "DELETE FROM item_categories WHERE item_id = ?1 AND category_id = ?2",
                params![id.0, c.0],
            )
            .db()?;
            let next_cat: Option<String> = tx
                .query_row(
                    "SELECT category_id FROM item_categories WHERE item_id = ?1 LIMIT 1",
                    [&id.0],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            if let Some(next) = next_cat {
                tx.execute(
                    "UPDATE items SET category = ?1 WHERE id = ?2",
                    params![next, id.0],
                )
                .db()?;
            } else {
                tx.execute(
                    "UPDATE items SET category = NULL WHERE id = ?1",
                    params![id.0],
                )
                .db()?;
            }
            tx.commit().db()?;
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn set_hidden_from_history(&self, id: &ItemId, hidden: bool) -> Result<()> {
        let res = (|| {
            let conn = self.lock();
            let n = conn
                .execute(
                    "UPDATE items SET hidden_from_history = (?1 OR lane = 'locked') WHERE id = ?2",
                    params![hidden, id.0],
                )
                .db()?;
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()> {
        let res = (|| {
            let conn = self.lock();
            let n = if fav {
                conn.execute(
                    "UPDATE items
                     SET favorite = 1,
                         starred_at = MAX(COALESCE((SELECT MAX(starred_at) FROM items WHERE favorite = 1), 0) + 1, ?2)
                     WHERE id = ?1",
                    params![id.0, now_ms_db()],
                )
                .db()?
            } else {
                conn.execute(
                    "UPDATE items SET favorite = 0, starred_at = NULL WHERE id = ?1",
                    params![id.0],
                )
                .db()?
            };
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<Item> {
        let res = (|| {
            if self.locked_box(id)?.is_some() {
                self.update_locked(id, text, custom_title)?;
                return self
                    .try_get_item(id)?
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()));
            }
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let mut item = query_one(&tx, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            if let Some(new_text) = text {
                if item.secret_concealed {
                    return Err(ShelfError::InvalidInput(
                        "Concealed secrets cannot be edited".into(),
                    ));
                }
                match item.payload {
                    Payload::Text(_) => {
                        if new_text.trim().is_empty() {
                            return Err(ShelfError::InvalidInput(
                                "Clip text cannot be empty".into(),
                            ));
                        }
                        item.payload = Payload::Text(new_text);
                    }
                    Payload::Url(_) => {
                        let trimmed = new_text.trim();
                        if trimmed.is_empty() {
                            return Err(ShelfError::InvalidInput(
                                "Link URL cannot be empty".into(),
                            ));
                        }
                        item.payload = Payload::Url(trimmed.to_owned());
                    }
                    _ => {
                        return Err(ShelfError::InvalidInput(
                            "Only text and link clips can edit their body".into(),
                        ));
                    }
                }
                if item.has_rich {
                    tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&item.id.0])
                        .db()?;
                    item.has_rich = false;
                }
            }
            if let Some(title) = custom_title {
                item.custom_title = crate::model::normalize_custom_title(title);
            }
            let c = Cols::of(&item)?;
            tx.execute(
                "UPDATE items
                    SET text = iif(sealed, text, ?2),
                        custom_title = ?3,
                        dedupe_key = ?4,
                        search_body = ?5,
                        is_code = ?6,
                        has_rich = ?7
                  WHERE id = ?1",
                params![
                    item.id.0,
                    if item.secret_concealed { Some("") } else { c.text },
                    item.custom_title,
                    if item.secret_concealed { None } else { dedupe_key(&item.payload) },
                    search_body(&item),
                    if item.secret_concealed { false } else { library::payload_is_code(&item.payload) },
                    i64::from(item.has_rich),
                ],
            )
            .db()?;
            tx.commit().db()?;
            self.emit([ShelfEvent::Changed(item.id.clone())]);
            Ok(item)
        })();
        self.observe(res, true)
    }

    fn set_thumb(&self, id: &ItemId, thumb: Option<&Path>) -> Result<()> {
        let res = (|| {
            let bytes = self.preview_size(thumb);
            let thumb = thumb.map(path_str).transpose()?;
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let n = tx
                .execute(
                    "UPDATE items SET thumb = ?1, thumb_bytes = ?3 WHERE id = ?2",
                    params![thumb, id.0, bytes],
                )
                .db()?;
            if n == 0 {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            }
            if thumb.is_some() {
                cloud_sync::queue_thumbnail(&tx, &id.0)?;
            }
            tx.commit().db()?;
            self.emit([ShelfEvent::Changed(id.clone())]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn set_rich_formats(
        &self,
        id: &ItemId,
        html: Option<&[u8]>,
        rtf: Option<&[u8]>,
    ) -> Result<()> {
        let html = html.filter(|b| !b.is_empty());
        let rtf = rtf.filter(|b| !b.is_empty());
        let has_rich = i64::from(html.is_some() || rtf.is_some());
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let prev: Option<i64> = tx
                .query_row("SELECT has_rich FROM items WHERE id = ?1", [&id.0], |r| {
                    r.get(0)
                })
                .optional()
                .db()?;
            let Some(prev_has_rich) = prev else {
                return Err(ShelfError::ItemNotFound(id.0.clone()));
            };
            if locked::is_sealed(&tx, &id.0)? {
                // They would lie next to the encrypted content, readable.
                return Ok(());
            }
            let mut changed = false;
            for (format, new) in [("html", html), ("rtf", rtf)] {
                let current: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT data FROM item_formats WHERE item_id = ?1 AND format = ?2",
                        params![id.0, format],
                        |r| r.get(0),
                    )
                    .optional().db()?;
                changed |= current.as_deref() != new;
            }
            if !changed && prev_has_rich == has_rich {
                return Ok(());
            }
            tx.execute("DELETE FROM item_formats WHERE item_id = ?1", [&id.0])
                .db()?;
            if let Some(bytes) = html {
                tx.execute(
                    "INSERT INTO item_formats (item_id, format, data) VALUES (?1, 'html', ?2)",
                    params![id.0, bytes],
                )
                .db()?;
            }
            if let Some(bytes) = rtf {
                tx.execute(
                    "INSERT INTO item_formats (item_id, format, data) VALUES (?1, 'rtf', ?2)",
                    params![id.0, bytes],
                )
                .db()?;
            }
            tx.execute(
                "UPDATE items SET has_rich = ?1, sync_touch = sync_touch + (secret_concealed = 0 AND (
                     COALESCE(category IN (SELECT id FROM categories WHERE shared = 1), 0)
                     OR EXISTS (SELECT 1 FROM item_categories JOIN categories ON categories.id = category_id
                                WHERE item_id = ?2 AND categories.shared = 1))) WHERE id = ?2",
                params![has_rich, id.0],
            ).db()?;
            tx.commit().db()?;
            self.emit([ShelfEvent::Changed(id.clone())]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn get_rich_formats(&self, id: &ItemId) -> Result<RichFormats> {
        let res = (|| -> rusqlite::Result<RichFormats> {
            let conn = self.lock();
            let mut stmt = conn.prepare_cached(
                "SELECT format, data FROM item_formats WHERE item_id = ?1",
            )?;
            let mut rich = RichFormats::default();
            let mut rows = stmt.query([&id.0])?;
            while let Some(row) = rows.next()? {
                let format: String = row.get(0)?;
                let data: Vec<u8> = row.get(1)?;
                match format.as_str() {
                    "html" => rich.html = Some(data),
                    "rtf" => rich.rtf = Some(data),
                    _ => {}
                }
            }
            Ok(rich)
        })()
        .db();
        self.observe(res, false)
    }

    fn rich_format_kinds(&self, id: &ItemId) -> (bool, bool) {
        let conn = self.lock();
        let Ok(mut stmt) =
            conn.prepare_cached("SELECT format FROM item_formats WHERE item_id = ?1")
        else {
            return (false, false);
        };
        let Ok(mut rows) = stmt.query([&id.0]) else {
            return (false, false);
        };
        let (mut has_html, mut has_rtf) = (false, false);
        while let Ok(Some(row)) = rows.next() {
            if let Ok(format) = row.get::<_, String>(0) {
                match format.as_str() {
                    "html" => has_html = true,
                    "rtf" => has_rtf = true,
                    _ => {}
                }
            }
        }
        (has_html, has_rtf)
    }

    fn touch_used(&self, id: &ItemId, now: u64) -> Result<()> {
        let res = (|| {
            let conn = self.lock();
            conn.execute(
                "UPDATE items SET last_used_at = ?1 WHERE id = ?2",
                params![to_db(now), id.0],
            )
            .db()?;
            Ok(())
        })();
        self.observe(res, true)
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        let res = (|| {
            let conn = self.lock();
            let item = query_raw(&conn, "WHERE id = ?1", &[&id.0])?
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            conn.execute("DELETE FROM items WHERE id = ?1", [&id.0])
                .db()?;
            self.remove_owned_files(&conn, std::slice::from_ref(&item));
            self.emit([ShelfEvent::Removed(id.clone()), ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn categories(&self) -> Vec<Category> {
        self.try_categories_list().unwrap_or_default()
    }

    fn reorder_category(&self, id: &CategoryId, anchor: &CategoryId) -> Result<()> {
        let res = (|| {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let ids = {
                let mut stmt = tx
                    .prepare("SELECT id FROM categories ORDER BY position, sync_uid, id")
                    .db()?;
                let rows = stmt.query_map([], |row| row.get(0).map(CategoryId)).db()?;
                rows.collect::<rusqlite::Result<Vec<_>>>().db()?
            };
            let order = crate::store::move_category(ids, id, anchor)?;
            for (position, id) in order.iter().enumerate() {
                tx.execute(
                    "UPDATE categories SET position = ?1 WHERE id = ?2 AND position != ?1",
                    params![position, id.0],
                )
                .db()?;
            }
            tx.commit().db()?;
            self.emit([ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn upsert_category(&self, c: Category) -> Result<()> {
        let res = (|| {
            if c.name.trim().is_empty() {
                return Err(ShelfError::InvalidInput("category name is empty".into()));
            }
            let color = match c.color.as_deref() {
                None => None,
                Some(raw) => Some(crate::normalize_category_color(raw).ok_or_else(|| {
                    ShelfError::InvalidInput(format!("invalid category colour: {raw}"))
                })?),
            };
            let conn = self.lock();
            conn.execute(
                "INSERT INTO categories (id, name, position, color) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, position = excluded.position, color = excluded.color",
                params![c.id.0, c.name, i64::from(c.position), color],
            )
            .db()?;
            self.emit([ShelfEvent::CountsChanged]);
            Ok(())
        })();
        self.observe(res, true)
    }

    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize {
        match self.try_sweep(now, policy) {
            Ok(removed) => removed,
            Err(err) => {
                eprintln!("warning: shelf retention deferred: {err}");
                0
            }
        }
    }

    fn set_expires_at(&self, id: &ItemId, expires_at: Option<u64>) -> Result<()> {
        SqliteStore::set_expires_at(self, id, expires_at)
    }

    fn subscribe_with_wake(&self, wake: crate::EventWake) -> Receiver<ShelfEvent> {
        SqliteStore::subscribe_with_wake(self, move || wake())
    }

    fn subscribe(&self) -> Receiver<ShelfEvent> {
        let (tx, rx) = channel();
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((EventSender::All(tx), None));
        rx
    }
}
