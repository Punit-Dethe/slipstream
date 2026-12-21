//! Shared-category sync with the paired Cloudwind phone (`docs/SHELF_SYNC.md`, contract v1).
//!
//! Transport-agnostic: [`ShelfSync::handle`] takes a parsed [`SyncRequest`] and returns a
//! [`SyncReply`]; the LAN server only adapts its HTTP types ([`serve_lan`]). The PC is the
//! single source of truth: phone edits are requests the PC applies in arrival order, through the
//! same store / `ShelfApi` paths the PC shelf uses, so they show up on the PC immediately.

use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{
    normalize_hex,
    sqlite::{SqliteStore, SyncCategory, SyncItem},
    CategoryId, Item, ItemId, Kind, Lane, NewItem, Origin, Payload, ShelfApi,
    ShelfError, DEFAULT_COPY_FILES_UP_TO_BYTES, DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_TEXT_BYTES,
};
use serde::Serialize;
use serde_json::Value;

use crate::shelf_api::AgentShelfApi;

/// Entries per `changes` page.
pub(crate) const PAGE_LIMIT: usize = 500;
/// Text longer than this is truncated in `changes` (`has_file: true`, full text via `/file`).
pub(crate) const INLINE_TEXT_LIMIT: usize = 64 * 1024;
/// Longest long-poll (`wait`), seconds.
pub(crate) const MAX_WAIT_SECS: u64 = 25;
/// Concurrent long-polls; more requests answer immediately (like the outbox).
pub(crate) const MAX_WAITERS: usize = 4;
/// Largest JSON request body.
const MAX_JSON_BODY: u64 = DEFAULT_MAX_TEXT_BYTES as u64 + 64 * 1024;
/// `meta` key holding the phone's display name.
pub(crate) const DEVICE_NAME_META: &str = "phone.device_name";
/// Prefix of the store's `external_id` for phone-added items (idempotency by `client_id`).
const CLIENT_PREFIX: &str = "phone:";
/// Lane for items the phone adds straight into a category ("Add to category" share). Never
/// [`Lane::QuickSend`]: that lane is the phone's Quick Send stream (Quick Send tab and badge,
/// arrival auto-reveal, TTL). It is the lane the PC shelf uses when something is dropped onto a
/// category, so a later category delete leaves these items under History's normal retention.
pub(crate) const PHONE_CATEGORY_LANE: Lane = Lane::Clipboard;
const MAX_NAME_CHARS: usize = 64;

/// One request, independent of the HTTP server.
pub(crate) struct SyncRequest<'a> {
    /// `GET` / `POST` (uppercase).
    pub method: &'a str,
    /// Path after `/lan/v1/shelf` (e.g. `/changes`, `/items/<id>/file`).
    pub path: &'a str,
    /// Raw query string (without `?`).
    pub query: &'a str,
    pub content_type: Option<&'a str>,
    pub content_length: Option<u64>,
    pub range: Option<&'a str>,
    /// Optional authenticated device display name override for `Origin`.
    pub device_name: Option<&'a str>,
    /// Optional liveness check returning `false` once the authenticated device is revoked.
    pub is_active: Option<&'a (dyn Fn() -> bool + Sync)>,
    pub body: &'a mut dyn Read,
}

/// One response, independent of the HTTP server.
pub(crate) enum SyncReply {
    Json(u16, String),
    NoContent,
    Bytes {
        /// 200, or 206 with `content_range`.
        status: u16,
        mime: String,
        len: u64,
        content_range: Option<String>,
        body: Box<dyn Read + Send>,
    },
    /// 416 with `Content-Range: bytes */<size>`.
    Unsatisfiable(u64),
}

impl SyncReply {
    fn error(status: u16, code: &str) -> Self {
        Self::Json(status, format!(r#"{{"error":"{code}"}}"#))
    }

    fn json(value: &impl Serialize) -> Self {
        Self::Json(200, serde_json::to_string(value).unwrap_or_else(|_| "{}".into()))
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> u16 {
        match self {
            Self::Json(s, _) => *s,
            Self::NoContent => 204,
            Self::Bytes { status, .. } => *status,
            Self::Unsatisfiable(_) => 416,
        }
    }
}

// ---- wire types ------------------------------------------------------------------------------

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Debug, PartialEq)]
pub(crate) struct WireCategory {
    id: String,
    name: String,
    color: Option<String>,
    order: u32,
    updated: u64,
    #[serde(skip_serializing_if = "is_false")]
    exclude_from_all: bool,
}

impl WireCategory {
    fn from_sync(c: SyncCategory, exclude_from_all: bool) -> Self {
        Self {
            id: c.id.0,
            name: c.name,
            color: c.color,
            order: c.position,
            updated: c.updated_ms,
            exclude_from_all,
        }
    }
}

impl From<SyncCategory> for WireCategory {
    fn from(c: SyncCategory) -> Self {
        Self::from_sync(c, false)
    }
}

#[derive(Serialize, Debug, PartialEq)]
pub(crate) struct WireItem {
    id: String,
    category: String,
    categories: Vec<String>,
    kind: &'static str,
    text: Option<String>,
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_title: Option<String>,
    description: Option<String>,
    image_kind: Option<cloudwind_shelf_core::LinkImageKind>,
    url: Option<String>,
    color: Option<String>,
    name: Option<String>,
    mime: Option<String>,
    size: u64,
    favorite: bool,
    source: Option<String>,
    created: u64,
    updated: u64,
    has_file: bool,
    has_thumb: bool,
    #[serde(skip_serializing_if = "is_false")]
    has_rich: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rich_html: Option<String>,
}

/// Contract kinds: video items are sent as `file` (the `mime` says `video/...`).
fn wire_kind(k: Kind) -> &'static str {
    match k {
        Kind::Image => "image",
        Kind::Video | Kind::File => "file",
        Kind::Text => "text",
        Kind::Link => "link",
        Kind::Color => "color",
    }
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn thumb_path(item: &Item) -> Option<&PathBuf> {
    item.thumb
        .as_ref()
        .or_else(|| item.link_meta.as_ref().and_then(|m| m.image.as_ref()))
}

const MAX_RICH_HTML_WIRE_BYTES: usize = 3072;

fn compact_rich_html(store: &SqliteStore, id: &ItemId) -> Option<String> {
    let formats = cloudwind_shelf_core::ItemStore::get_rich_formats(store, id).ok()?;
    let bytes = formats.html.as_deref()?;
    let raw = String::from_utf8_lossy(bytes);
    let lower = raw.to_ascii_lowercase();
    let frag = if let Some(start) = lower.find("<!--startfragment-->") {
        let after = &raw[start + "<!--startfragment-->".len()..];
        let after_lower = &lower[start + "<!--startfragment-->".len()..];
        if let Some(end) = after_lower.find("<!--endfragment-->") {
            &after[..end]
        } else {
            after
        }
    } else if raw.starts_with("Version:") {
        raw.find('<').map_or(raw.as_ref(), |lt| &raw[lt..])
    } else {
        raw.as_ref()
    };
    let trimmed = frag.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf8(trimmed, MAX_RICH_HTML_WIRE_BYTES).to_owned())
}

impl WireItem {
    fn new(s: SyncItem) -> Self {
        Self::with_rich(s, None)
    }

    fn with_rich(s: SyncItem, rich_html: Option<String>) -> Self {
        let it = s.item;
        let created = it.created_at.saturating_mul(1000);
        let has_rich = it.has_rich;
        let mut w = WireItem {
            id: it.id.0.clone(),
            category: s.primary_shared.map(|c| c.0).unwrap_or_default(),
            categories: s.categories.into_iter().map(|c| c.0).collect(),
            kind: wire_kind(it.kind),
            text: None,
            title: it.link_meta.as_ref().and_then(|m| m.title.clone()),
            custom_title: it.custom_title.clone(),
            description: it.link_meta.as_ref().and_then(|m| m.description.clone()),
            image_kind: it.link_meta.as_ref().map(|m| m.image_kind),
            url: None,
            color: None,
            name: None,
            mime: None,
            size: it.payload.size(),
            favorite: it.favorite,
            source: it
                .origin
                .app
                .as_ref()
                .map(|a| a.name.clone())
                .or_else(|| (it.origin.device != Origin::THIS_PC).then(|| it.origin.device.clone())),
            created,
            updated: if s.updated_ms == 0 { created } else { s.updated_ms },
            has_file: false,
            has_thumb: thumb_path(&it).is_some_and(|p| p.is_file()),
            has_rich,
            rich_html: if has_rich { rich_html } else { None },
        };
        match &it.payload {
            Payload::PendingFile { name, mime, .. } => {
                w.name = Some(name.clone());
                w.mime = Some(mime.clone());
            }
            Payload::File { name, mime, .. } => {
                w.name = Some(name.clone());
                w.mime = Some(mime.clone());
                w.has_file = true;
            }
            Payload::Text(t) => {
                let inline = truncate_utf8(t, INLINE_TEXT_LIMIT);
                w.has_file = inline.len() < t.len();
                w.text = Some(inline.to_owned());
                w.mime = Some("text/plain".into());
            }
            Payload::Url(u) => {
                w.url = Some(u.clone());
                w.text = Some(u.clone());
            }
            Payload::Hex(h) => {
                w.color = Some(h.clone());
                w.text = Some(h.clone());
            }
        }
        w
    }
}

#[derive(Serialize)]
struct WireDeleted {
    categories: Vec<String>,
    items: Vec<String>,
}

#[derive(Serialize)]
struct WireChanges {
    v: u8,
    cursor: String,
    full: bool,
    more: bool,
    categories: Vec<WireCategory>,
    items: Vec<WireItem>,
    deleted: WireDeleted,
}

// ---- the service -----------------------------------------------------------------------------

/// Wakes long-polls on any store change (one pump thread per process, not one subscriber per
/// poll, so idle polls leave nothing behind in the store's subscriber list).
type SharedChangeHook = Box<dyn Fn(String) + Send + Sync>;

struct Wake {
    generation: Mutex<u64>,
    cv: Condvar,
    /// Optional listener notified only when `store.sync_cursor()` advances (a shared category
    /// or item in a shared category changed — never for private categories or clipboard History).
    shared_change_hook: Mutex<Option<SharedChangeHook>>,
}

pub(crate) struct ShelfSync {
    api: Arc<AgentShelfApi>,
    store: Arc<SqliteStore>,
    wake: Arc<Wake>,
    waiters: AtomicUsize,
    device_name: Mutex<Option<String>>,
}

struct WaiterSlot<'a>(&'a AtomicUsize);
impl Drop for WaiterSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/png",
    }
}

/// `bytes=N-` -> N; `Err(())` = unsatisfiable / unsupported form.
fn range_start(range: Option<&str>, size: u64) -> Result<Option<u64>, ()> {
    let Some(h) = range else { return Ok(None) };
    let n = h
        .trim()
        .strip_prefix("bytes=")
        .and_then(|s| s.strip_suffix('-'))
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(())?;
    match n.parse::<u64>() {
        Ok(n) if n < size => Ok(Some(n)),
        _ => Err(()),
    }
}

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if b.len() >= i + 3 => match std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(v) => {
                    out.push(v);
                    i += 3;
                }
                None => {
                    out.push(b'%');
                    i += 1;
                }
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_get(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|p| p.split_once('=').or(Some((p, ""))))
        .find(|(k, _)| percent_decode(k) == key)
        .map(|(_, v)| percent_decode(v))
}

fn wait_of(query: &str) -> Duration {
    let secs = query_get(query, "wait")
        .map(|v| match v.parse::<i64>() {
            Ok(n) => n.clamp(0, MAX_WAIT_SECS as i64) as u64,
            Err(e) if e.kind() == &std::num::IntErrorKind::PosOverflow => MAX_WAIT_SECS,
            Err(_) => 0,
        })
        .unwrap_or(0);
    Duration::from_secs(secs)
}

/// Display name from the `X-Cloudwind-Device-Name` header: decoded, single line, short.
fn clean_device_name(raw: &str) -> Option<String> {
    let decoded = percent_decode(raw);
    let name: String = decoded
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// `#RRGGBB` (uppercase) or an error.
fn parse_color(v: &str) -> Option<String> {
    let v = v.trim();
    let hex = v.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_uppercase()))
}

fn read_json(req: &mut SyncRequest<'_>) -> Result<Value, SyncReply> {
    let mut buf = Vec::new();
    req.body
        .take(MAX_JSON_BODY + 1)
        .read_to_end(&mut buf)
        .map_err(|_| SyncReply::error(400, "bad_request"))?;
    if buf.len() as u64 > MAX_JSON_BODY {
        return Err(SyncReply::error(413, "too_large"));
    }
    serde_json::from_slice::<Value>(&buf)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| SyncReply::error(400, "bad_request"))
}

fn store_error(e: ShelfError) -> SyncReply {
    match e {
        ShelfError::ItemNotFound(_) => SyncReply::error(404, "not_found"),
        ShelfError::CategoryNotFound(_) => SyncReply::error(404, "unknown_category"),
        ShelfError::InvalidInput(_) => SyncReply::error(400, "bad_request"),
        _ => SyncReply::error(500, "internal"),
    }
}

impl ShelfSync {
    pub(crate) fn new(api: Arc<AgentShelfApi>, store: Arc<SqliteStore>) -> Arc<Self> {
        let wake = Arc::new(Wake {
            generation: Mutex::new(0),
            cv: Condvar::new(),
            shared_change_hook: Mutex::new(None),
        });
        let (events, _overflow) = store.subscribe_bounded_with_wake(|| {});
        let pump = Arc::downgrade(&wake);
        let pump_store = Arc::downgrade(&store);
        let initial_cursor = store.sync_cursor();
        let _ = std::thread::Builder::new()
            .name("shelf-sync-wake".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let mut last_cursor = initial_cursor;
                for _ in events {
                    let Some(w) = pump.upgrade() else { return };
                    *w.generation.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                    w.cv.notify_all();
                    if let Some(st) = pump_store.upgrade() {
                        let cur = st.sync_cursor();
                        if cur != last_cursor {
                            last_cursor = cur.clone();
                            let hook = w
                                .shared_change_hook
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if let Some(ref f) = *hook {
                                f(cur);
                            }
                        }
                    }
                }
            });
        let device_name = store.meta(DEVICE_NAME_META);
        Arc::new(Self {
            api,
            store,
            wake,
            waiters: AtomicUsize::new(0),
            device_name: Mutex::new(device_name),
        })
    }

    pub(crate) fn store(&self) -> &Arc<SqliteStore> {
        &self.store
    }

    /// Remember the phone's display name (`X-Cloudwind-Device-Name`, URL-encoded). Persisted in
    /// `shelf.db` and shown on the shelf device chip.
    pub(crate) fn record_device_name(&self, raw: &str) {
        let Some(name) = clean_device_name(raw) else { return };
        let mut cur = self.device_name.lock().unwrap_or_else(|e| e.into_inner());
        if cur.as_deref() == Some(name.as_str()) {
            return;
        }
        if self.store.set_meta(DEVICE_NAME_META, &name).is_ok() {
            *cur = Some(name);
            drop(cur);
            self.api.notify_devices();
        }
    }

    pub(crate) fn device_name(&self) -> Option<String> {
        self.device_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Current shared-category sync cursor (`<epoch>.<rev>`).
    pub(crate) fn current_cursor(&self) -> String {
        self.store.sync_cursor()
    }

    /// Register a callback invoked by the existing `shelf-sync-wake` pump thread whenever a
    /// shared category (or an item in a shared category) changes. Zero extra threads.
    pub(crate) fn on_shared_change(&self, hook: impl Fn(String) + Send + Sync + 'static) {
        *self
            .wake
            .shared_change_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
    }

    /// Immediately wake all parked `/lan/v1/shelf/changes` long-polls (e.g. after device revocation).
    pub(crate) fn wake_all(&self) {
        *self
            .wake
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner()) += 1;
        self.wake.cv.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        self.waiters.load(Ordering::Acquire)
    }

    pub(crate) fn handle(&self, mut req: SyncRequest<'_>) -> SyncReply {
        let segs: Vec<&str> = req
            .path
            .trim_start_matches('/')
            .split('/')
            .collect();
        match (req.method, segs.as_slice()) {
            ("GET", ["changes"]) => self.changes(req.query, req.is_active),
            ("GET", ["items", id, "file"]) => self.file(&percent_decode(id), req.range),
            ("GET", ["items", id, "thumb"]) => self.thumb(&percent_decode(id)),
            ("POST", ["items"]) => self.add_item(&mut req),
            ("POST", ["items", id, "update"]) => {
                let id = percent_decode(id);
                match read_json(&mut req) {
                    Ok(v) => self.update_item(&id, &v),
                    Err(r) => r,
                }
            }
            ("POST", ["items", id, "delete"]) => self.delete_item(&percent_decode(id)),
            ("POST", ["categories"]) => match read_json(&mut req) {
                Ok(v) => self.create_category(&v),
                Err(r) => r,
            },
            ("POST", ["categories", id, "update"]) => {
                let id = percent_decode(id);
                match read_json(&mut req) {
                    Ok(v) => self.update_category(&id, &v),
                    Err(r) => r,
                }
            }
            ("POST", ["categories", id, "delete"]) => self.delete_category(&percent_decode(id)),
            _ => SyncReply::error(404, "not_found"),
        }
    }

    // ---- reads -------------------------------------------------------------------------------

    fn changes(&self, query: &str, is_active: Option<&(dyn Fn() -> bool + Sync)>) -> SyncReply {
        let since = query_get(query, "since").filter(|s| !s.is_empty());
        let wait = wait_of(query);
        let deadline = Instant::now() + wait;
        let slot = (!wait.is_zero())
            .then(|| {
                let n = self.waiters.fetch_add(1, Ordering::AcqRel);
                let slot = WaiterSlot(&self.waiters);
                (n < MAX_WAITERS).then_some(slot)
            })
            .flatten();
        loop {
            if is_active.is_some_and(|check| !check()) {
                return SyncReply::error(401, "device_revoked");
            }
            let seen = *self
                .wake
                .generation
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let page = match self.store.sync_changes(since.as_deref(), PAGE_LIMIT) {
                Ok(p) => p,
                Err(_) => return SyncReply::error(500, "internal"),
            };
            let now = Instant::now();
            if !page.is_empty() || slot.is_none() || now >= deadline {
                if is_active.is_some_and(|check| !check()) {
                    return SyncReply::error(401, "device_revoked");
                }
                let excluded_grain_id = self
                    .store
                    .keep_grain_out_of_all()
                    .then(|| self.store.grain_category_id())
                    .flatten();
                return SyncReply::json(&WireChanges {
                    v: 1,
                    cursor: page.cursor,
                    full: page.full,
                    more: page.more,
                    categories: page
                        .categories
                        .into_iter()
                        .map(|c| {
                            let exclude = excluded_grain_id
                                .as_deref()
                                .is_some_and(|gid| gid == c.id.0);
                            WireCategory::from_sync(c, exclude)
                        })
                        .collect(),
                    items: page
                        .items
                        .into_iter()
                        .filter(|s| !s.item.secret_concealed)
                        .map(|s| {
                            let rich = s
                                .item
                                .has_rich
                                .then(|| compact_rich_html(&self.store, &s.item.id))
                                .flatten();
                            WireItem::with_rich(s, rich)
                        })
                        .collect(),
                    deleted: WireDeleted {
                        categories: page.deleted_categories.into_iter().map(|c| c.0).collect(),
                        items: page.deleted_items.into_iter().map(|i| i.0).collect(),
                    },
                });
            }
            let guard = self
                .wake
                .generation
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _ = self
                .wake
                .cv
                .wait_timeout_while(guard, deadline - now, |g| *g == seen);
        }
    }

    /// The item if the phone may see it (it is in a shared category and not a concealed secret).
    fn visible(&self, id: &str) -> Option<SyncItem> {
        let s = self.store.sync_item(&ItemId(id.to_owned()))?;
        if s.item.secret_concealed {
            return None;
        }
        (!s.categories.is_empty()).then_some(s)
    }

    fn file(&self, id: &str, range: Option<&str>) -> SyncReply {
        let Some(s) = self.visible(id) else {
            return SyncReply::error(404, "not_found");
        };
        let item = s.item;
        match &item.payload {
            Payload::PendingFile { .. } => SyncReply::error(404, "not_found"),
            Payload::File { path, mime, .. } => match self.api.file_path(&item.id, path.clone()) {
                Some(path) => file_reply(&path, mime.clone(), range),
                None => SyncReply::error(404, "not_found"),
            },
            other => {
                let bytes = other.as_text().unwrap_or_default().as_bytes().to_vec();
                let size = bytes.len() as u64;
                let start = match range_start(range, size) {
                    Ok(s) => s,
                    Err(()) => return SyncReply::Unsatisfiable(size),
                };
                let mut cur = Cursor::new(bytes);
                cur.set_position(start.unwrap_or(0));
                SyncReply::Bytes {
                    status: if start.is_some() { 206 } else { 200 },
                    mime: "text/plain; charset=utf-8".into(),
                    len: size - start.unwrap_or(0),
                    content_range: start.map(|s| format!("bytes {s}-{}/{size}", size - 1)),
                    body: Box::new(cur),
                }
            }
        }
    }

    fn thumb(&self, id: &str) -> SyncReply {
        let Some(s) = self.visible(id) else {
            return SyncReply::error(404, "not_found");
        };
        let Some(path) = thumb_path(&s.item) else {
            return SyncReply::error(404, "not_found");
        };
        match File::open(path).and_then(|f| f.metadata().map(|m| (f, m.len()))) {
            Ok((f, len)) => SyncReply::Bytes {
                status: 200,
                mime: mime_for(path).into(),
                len,
                content_range: None,
                body: Box::new(f),
            },
            Err(_) => SyncReply::error(404, "not_found"),
        }
    }

    fn item_reply(&self, id: &ItemId) -> SyncReply {
        match self.visible(&id.0) {
            Some(s) => SyncReply::json(&WireItem::new(s)),
            None => SyncReply::error(404, "not_found"),
        }
    }

    // ---- writes ------------------------------------------------------------------------------

    /// 404 unknown, 403 private, otherwise the category id.
    fn writable_category(&self, id: &str) -> Result<CategoryId, SyncReply> {
        let id = CategoryId(id.to_owned());
        match self.store.category_shared(&id) {
            None => Err(SyncReply::error(404, "unknown_category")),
            Some(false) => Err(SyncReply::error(403, "private_category")),
            Some(true) => Ok(id),
        }
    }

    fn origin(&self, override_name: Option<&str>) -> Origin {
        let name = override_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| self.device_name());
        Origin::device(match name {
            Some(n) => format!("Phone ({n})"),
            None => "Phone".to_owned(),
        })
    }

    /// An existing item for this `client_id` (idempotent retry).
    fn existing(&self, client_id: &str) -> Option<SyncReply> {
        let item = self.store.find_external(&format!("{CLIENT_PREFIX}{client_id}"))?;
        Some(self.item_reply(&item.id))
    }

    fn add_item(&self, req: &mut SyncRequest<'_>) -> SyncReply {
        let is_json = req
            .content_type
            .is_some_and(|c| c.trim().to_ascii_lowercase().starts_with("application/json"));
        let device_name = req.device_name;
        if is_json {
            match read_json(req) {
                Ok(v) => self.add_text_item(&v, device_name),
                Err(r) => r,
            }
        } else {
            self.add_file_item(req)
        }
    }

    fn insert_new(&self, client_id: &str, n: NewItem) -> SyncReply {
        match self
            .store
            .insert_external(&format!("{CLIENT_PREFIX}{client_id}"), n)
        {
            Ok((item, _)) => self.item_reply(&item.id),
            Err(e) => store_error(e),
        }
    }

    fn add_text_item(&self, v: &Value, device_name: Option<&str>) -> SyncReply {
        let str_of = |k: &str| v.get(k).and_then(Value::as_str);
        let (Some(client_id), Some(category), Some(kind)) =
            (str_of("client_id"), str_of("category"), str_of("kind"))
        else {
            return SyncReply::error(400, "bad_request");
        };
        if client_id.is_empty() || client_id.len() > 128 {
            return SyncReply::error(400, "bad_request");
        }
        if let Some(r) = self.existing(client_id) {
            return r;
        }
        let category = match self.writable_category(category) {
            Ok(c) => c,
            Err(r) => return r,
        };
        let text = str_of("text").unwrap_or_default();
        if text.len() > DEFAULT_MAX_TEXT_BYTES {
            return SyncReply::error(413, "too_large");
        }
        if text.trim().is_empty() {
            return SyncReply::error(400, "bad_request");
        }
        let (kind, payload) = match kind {
            // The PC shelf has no separate code kind: code is stored as text.
            "text" | "code" => (Kind::Text, Payload::Text(text.to_owned())),
            "link" => match cloudwind_shelf_core::extract_shared_url(text) {
                Some(url) => (Kind::Link, Payload::Url(url)),
                None => (Kind::Text, Payload::Text(text.to_owned())),
            },
            "color" => match normalize_hex(text) {
                Some(h) => (Kind::Color, Payload::Hex(h)),
                None => return SyncReply::error(400, "bad_color"),
            },
            _ => return SyncReply::error(400, "bad_kind"),
        };
        let n = NewItem {
            kind,
            lane: PHONE_CATEGORY_LANE,
            payload,
            origin: self.origin(device_name),
            created_at: cloudwind_shelf_core::now_secs(),
            expires_at: None,
            favorite: false,
            category: Some(category),
            thumb: None,
            custom_title: None,
            secret_kind: None,
            secret_concealed: false,
        };
        self.insert_new(client_id, n)
    }

    fn add_file_item(&self, req: &mut SyncRequest<'_>) -> SyncReply {
        let q = |k: &str| query_get(req.query, k).filter(|v| !v.is_empty());
        let (Some(client_id), Some(category), Some(kind)) = (q("client_id"), q("category"), q("kind"))
        else {
            return SyncReply::error(400, "bad_request");
        };
        if client_id.len() > 128 || !matches!(kind.as_str(), "file" | "image") {
            return SyncReply::error(400, "bad_request");
        }
        if let Some(r) = self.existing(&client_id) {
            return r;
        }
        let category = match self.writable_category(&category) {
            Ok(c) => c,
            Err(r) => return r,
        };
        let Some(len) = req.content_length else {
            return SyncReply::error(411, "length_required");
        };
        let cap = if kind == "image" {
            DEFAULT_MAX_IMAGE_BYTES as u64
        } else {
            DEFAULT_COPY_FILES_UP_TO_BYTES
        };
        if len > cap {
            return SyncReply::error(413, "too_large");
        }
        let name = q("name").unwrap_or_else(|| "file".into());
        let mime = req
            .content_type
            .map(|c| c.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty() && c != "application/octet-stream" && c.contains('/'))
            .unwrap_or_else(|| crate::shelf_bridge::mime_for_name(&name).to_owned());
        let (path, sha) = match self.store.write_owned_file_from(&name, req.body, len) {
            Ok(r) => r,
            Err(ShelfError::InvalidInput(_)) => return SyncReply::error(400, "length_mismatch"),
            Err(_) => return SyncReply::error(500, "internal"),
        };
        let mut n = NewItem::from_file(
            PHONE_CATEGORY_LANE,
            path.clone(),
            len,
            mime,
            Some(sha),
            self.origin(req.device_name),
            cloudwind_shelf_core::now_secs(),
        )
        .in_category(Some(category));
        if let Payload::File { name: n_name, .. } = &mut n.payload {
            // Keep the phone's name (cleaned), not the collision-safe disk name.
            if let Some(clean) = Path::new(&name.replace('\\', "/"))
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
            {
                *n_name = clean;
            }
        }
        match self
            .store
            .insert_external(&format!("{CLIENT_PREFIX}{client_id}"), n)
        {
            Ok((item, created)) => {
                if !created {
                    // A concurrent retry won the race: drop our copy.
                    self.store.discard_blob(&path);
                }
                self.item_reply(&item.id)
            }
            Err(e) => {
                self.store.discard_blob(&path);
                store_error(e)
            }
        }
    }

    fn update_item(&self, id: &str, v: &Value) -> SyncReply {
        if self.visible(id).is_none() {
            return SyncReply::error(404, "not_found");
        }
        let item_id = ItemId(id.to_owned());
        let category = match v.get("category") {
            None | Some(Value::Null) => None,
            Some(Value::String(c)) => match self.writable_category(c) {
                Ok(c) => Some(c),
                Err(r) => return r,
            },
            Some(_) => return SyncReply::error(400, "bad_request"),
        };
        let favorite = match v.get("favorite") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return SyncReply::error(400, "bad_request"),
        };
        let membership = |field| match v.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(id)) => self.writable_category(id).map(Some),
            _ => Err(SyncReply::error(400, "bad_request")),
        };
        let (add, remove) = match (membership("add_category"), membership("remove_category")) {
            (Ok(add), Ok(remove)) => (add, remove),
            (Err(reply), _) | (_, Err(reply)) => return reply,
        };
        if let Err(e) = self.store.sync_update_item(
            &item_id, category.as_ref(), add.as_ref(), remove.as_ref(), favorite,
        ) {
            return store_error(e);
        }
        match self.store.sync_item(&item_id) {
            Some(s) if !s.item.secret_concealed => SyncReply::json(&WireItem::new(s)),
            _ => SyncReply::error(404, "not_found"),
        }
    }

    fn delete_item(&self, id: &str) -> SyncReply {
        // Unknown, private or History items: nothing the phone may delete; 204 either way.
        if self.visible(id).is_some() {
            match self.api.delete(&ItemId(id.to_owned())) {
                Ok(()) | Err(ShelfError::ItemNotFound(_)) => {}
                Err(_) => return SyncReply::error(500, "internal"),
            }
        }
        SyncReply::NoContent
    }

    fn create_category(&self, v: &Value) -> SyncReply {
        let str_of = |k: &str| v.get(k).and_then(Value::as_str);
        let (Some(client_id), Some(name)) = (str_of("client_id"), str_of("name")) else {
            return SyncReply::error(400, "bad_request");
        };
        if client_id.is_empty() || client_id.len() > 128 || name.trim().is_empty() {
            return SyncReply::error(400, "bad_request");
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        let color = match v.get("color") {
            None | Some(Value::Null) => None,
            Some(Value::String(c)) => match parse_color(c) {
                Some(c) => Some(c),
                None => return SyncReply::error(400, "bad_color"),
            },
            Some(_) => return SyncReply::error(400, "bad_color"),
        };
        match self
            .store
            .sync_create_category(client_id, &name, color.as_deref())
        {
            Ok(c) if c.category.shared => SyncReply::json(&WireCategory::from(c.category)),
            Ok(_) => SyncReply::error(403, "private_category"),
            Err(e) => store_error(e),
        }
    }

    fn update_category(&self, id: &str, v: &Value) -> SyncReply {
        let id = match self.writable_category(id) {
            Ok(id) => id,
            // The phone cannot see private categories.
            Err(_) => return SyncReply::error(404, "unknown_category"),
        };
        let name = match v.get("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(n)) if !n.trim().is_empty() => {
                Some(n.chars().filter(|c| !c.is_control()).take(80).collect::<String>())
            }
            Some(_) => return SyncReply::error(400, "bad_request"),
        };
        let color = match v.get("color") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(c)) => match parse_color(c) {
                Some(c) => Some(Some(c)),
                None => return SyncReply::error(400, "bad_color"),
            },
            Some(_) => return SyncReply::error(400, "bad_color"),
        };
        match self
            .store
            .update_category(&id, name.as_deref(), color.as_ref().map(|c| c.as_deref()))
        {
            Ok(c) => SyncReply::json(&WireCategory::from(c)),
            Err(e) => store_error(e),
        }
    }

    fn delete_category(&self, id: &str) -> SyncReply {
        let id = CategoryId(id.to_owned());
        match self.store.category_shared(&id) {
            None => SyncReply::NoContent,
            Some(false) => SyncReply::error(404, "unknown_category"),
            Some(true) => match self.store.delete_category(&id) {
                Ok(_) => SyncReply::NoContent,
                Err(_) => SyncReply::error(500, "internal"),
            },
        }
    }
}

/// Seekable file reply (avoids reading the skipped prefix).
fn file_reply(path: &Path, mime: String, range: Option<&str>) -> SyncReply {
    let Ok(mut f) = File::open(path) else {
        return SyncReply::error(404, "not_found");
    };
    let Ok(size) = f.metadata().map(|m| m.len()) else {
        return SyncReply::error(404, "not_found");
    };
    match range_start(range, size) {
        Err(()) => SyncReply::Unsatisfiable(size),
        Ok(start) => {
            let start = start.unwrap_or(0);
            if f.seek(SeekFrom::Start(start)).is_err() {
                return SyncReply::error(500, "internal");
            }
            SyncReply::Bytes {
                status: if range.is_some() { 206 } else { 200 },
                mime,
                len: size - start,
                content_range: range
                    .is_some()
                    .then(|| format!("bytes {start}-{}/{size}", size - 1)),
                body: Box::new(f.take(size - start)),
            }
        }
    }
}

// ---- LAN server adapter (the only HTTP-specific code) ----------------------------------------

struct RevokeGuardReader<'a, R> {
    inner: R,
    is_active: &'a (dyn Fn() -> bool + Sync),
    revoked: &'a AtomicBool,
}

impl<R: Read> Read for RevokeGuardReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !(self.is_active)() {
            self.revoked.store(true, Ordering::Release);
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "device_revoked",
            ));
        }
        self.inner.read(buf)
    }
}

/// Serve one `/lan/v1/shelf/...` request (`suffix` = path after `/lan/v1/shelf`). The caller has
/// already checked the `Authorization` token.
pub(crate) fn serve_lan(
    sync: &ShelfSync,
    req: &mut crate::lan_http::Request<'_>,
    suffix: &str,
    device_name: Option<&str>,
    is_active: &(dyn Fn() -> bool + Sync),
) {
    let method = req.method.to_ascii_uppercase();
    let query = req.query.clone();
    let content_type = req.header("Content-Type").map(str::to_owned);
    let range = req.header("Range").map(str::to_owned);
    let content_length = req
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let revoked_during_read = AtomicBool::new(false);
    let reply = {
        let mut guarded_body = RevokeGuardReader {
            inner: &mut *req,
            is_active,
            revoked: &revoked_during_read,
        };
        sync.handle(SyncRequest {
            method: &method,
            path: suffix,
            query: &query,
            content_type: content_type.as_deref(),
            content_length,
            range: range.as_deref(),
            device_name,
            is_active: Some(is_active),
            body: &mut guarded_body,
        })
    };
    if revoked_during_read.load(Ordering::Acquire) || !is_active() {
        req.close_after();
        req.respond_json(401, r#"{"error":"device_revoked"}"#);
        return;
    }
    match reply {
        SyncReply::Json(status, body) => {
            if status == 401 || status == 413 {
                req.close_after();
            }
            req.respond_json(status, &body);
        }
        SyncReply::NoContent => req.respond_empty(204, &[]),
        SyncReply::Unsatisfiable(size) => {
            let cr = format!("bytes */{size}");
            req.respond_empty(416, &[("Content-Range", cr.as_str()), ("Accept-Ranges", "bytes")]);
        }
        SyncReply::Bytes {
            status,
            mime,
            len,
            content_range,
            body,
        } => {
            let mut headers = vec![("Content-Type", mime.as_str()), ("Accept-Ranges", "bytes")];
            if let Some(cr) = &content_range {
                headers.push(("Content-Range", cr.as_str()));
            }
            let revoked_during_write = AtomicBool::new(false);
            let mut guarded = RevokeGuardReader {
                inner: body,
                is_active,
                revoked: &revoked_during_write,
            };
            req.respond_stream(status, &headers, len, &mut guarded);
        }
    }
}

// ---- local API helpers (desktop app) ---------------------------------------------------------

#[derive(Serialize)]
struct DashCategory {
    id: String,
    name: String,
    color: Option<String>,
    order: u32,
    shared: bool,
    cloud: bool,
}

/// `GET /api/shelf/categories`: every category with its `shared` flag.
pub(crate) fn web_categories(store: &SqliteStore) -> String {
    let list: Vec<DashCategory> = store
        .sync_categories()
        .into_iter()
        .map(|c| DashCategory {
            id: c.id.0,
            name: c.name,
            color: c.color,
            order: c.position,
            shared: c.shared,
            cloud: c.cloud,
        })
        .collect();
    serde_json::json!({ "categories": list }).to_string()
}

/// `POST /api/shelf/categories/{id}/shared` with `{"shared": bool}` -> (status, json).
pub(crate) fn web_set_shared(store: &SqliteStore, id: &str, body: &[u8]) -> (u16, String) {
    web_set_category_switch(id, body, "shared", |id, value| {
        store.set_category_shared(id, value)
    })
}

pub(crate) fn web_set_cloud(store: &SqliteStore, id: &str, body: &[u8]) -> (u16, String) {
    web_set_category_switch(id, body, "cloud", |id, value| {
        store.set_category_cloud(id, value)
    })
}

fn web_set_category_switch(
    id: &str,
    body: &[u8],
    field: &str,
    set: impl FnOnce(&CategoryId, bool) -> cloudwind_shelf_core::Result<()>,
) -> (u16, String) {
    let Some(value) = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get(field).and_then(Value::as_bool))
    else {
        return (400, r#"{"error":"bad_request"}"#.into());
    };
    let id = CategoryId(percent_decode(id));
    match set(&id, value) {
        Ok(()) => (
            200,
            serde_json::json!({ "id": id.0, (field): value }).to_string(),
        ),
        Err(ShelfError::CategoryNotFound(_)) => (404, r#"{"error":"not_found"}"#.into()),
        Err(_) => (500, r#"{"error":"internal"}"#.into()),
    }
}

#[cfg(test)]
#[path = "shelf_sync_tests.rs"]
mod tests;
