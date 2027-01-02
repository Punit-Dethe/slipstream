//! `/api/shelf/*`: the Library API used by the desktop app (`cloudwind-desktop`, WP-D1).
//!
//! The agent stays the only owner of `shelf.db`: the desktop app lists, previews and changes
//! items only through these endpoints. Every route is restricted to local requests with a
//! `127.0.0.1` / `localhost` Host header (see `web::is_local_app_request`); the native app
//! sends no Origin header. Clipboard contents are never logged.
//!
//! Routes (ids are path segments, JSON bodies are small):
//! - `GET  /api/shelf/overview` -> counts per tab and the category list
//! - `GET  /api/shelf/items?tab=&type=&where=&q=&offset=&limit=` -> one page of item summaries.
//!   `where`: `here` (on this computer) or `away` (the file is still elsewhere)
//! - `POST /api/shelf/items` `{"text","custom_title"?,"category"?}` -> create a manual text clip
//! - `GET  /api/shelf/items/{id}` -> full detail (whole text, file path, link, colour)
//! - `POST /api/shelf/items/{id}/update` `{"text"?,"custom_title"?}` -> edit text / custom title
//! - `GET  /api/shelf/items/{id}/thumb` | `/preview` | `/icon` -> image bytes
//! - `POST /api/shelf/items/{id}/copy` | `/open` | `/reveal` | `/delete` | `/save` (export a Quick Send file) | `/promote` (keep a library copy)
//! - `POST /api/shelf/items/{id}/favorite` `{"favorite":bool}`
//! - `POST /api/shelf/items/{id}/category` `{"category":id|null}`
//! - `POST /api/shelf/items/{id}/send` `{"device":id}`
//! - `GET  /api/shelf/devices`
//! - `POST /api/shelf/categories` `{"name"}`; `POST /api/shelf/categories/{id}/rename` `{"name"}`;
//!   `POST /api/shelf/categories/{id}/delete` (items stay, uncategorized) and `/clear`
//!   `{"everywhere"?:bool}` -> `{"kept"}` (the collection stays, and so do starred and protected items)
//! - `POST /api/shelf/categories/{id}/unlock` | `/lock` | `/remove-lock` and `POST /api/shelf/close-locked`:
//!   locked collections (docs/LOCKED_COLLECTIONS.md); the first three may ask the person
//! - `POST /api/shelf/copy` `{"ids":[..]}` copies several items at once
//! - `POST /api/shelf/categories/{id}/color` `{"color":"#RRGGBB"|null}` and `/cloud` `{"cloud":bool,"remove"?:bool}`
//! - `GET /api/shelf/categories` and `POST /api/shelf/categories/{id}/shared` belong to the
//!   shared-category sync work (`shelf_sync.rs`, routed in `web.rs`); see [`owns`].
//! - `GET  /api/shelf/events?since=REV&wait=SECS` -> `{"rev"}` once the shelf changed (long poll)

use std::{
    collections::HashMap,
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::Duration,
};

use cloudwind_shelf_core::{
    looks_like_code, now_secs, sqlite::SqliteStore, Category, CategoryId, CollectionLock, CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL, DeviceId, Item, ItemId, ItemStore,
    Kind, Lane, LibraryFilter, NewItem, Origin, LibraryTab, Payload, ShelfApi, ShelfError, TypeFilter,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{runtime::Runtime, shelf_api::AgentShelfApi, web::write_response};

const JSON: &str = "application/json; charset=utf-8";
pub(crate) const PREFIX: &str = "/api/shelf/";
const MAX_PAGE: usize = 500;
/// Summaries carry at most this much text; the detail endpoint has the rest.
const PREVIEW_CHARS: usize = 600;
/// The detail endpoint truncates larger texts (the app shows a note).
const MAX_DETAIL_TEXT: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WAIT_SECS: u64 = 30;
const MAX_WAITERS: usize = 8;

/// Whether this module answers `method path`. The shared-category local API routes under the
/// same prefix are served by `web.rs` / `shelf_sync.rs`.
pub(crate) fn owns(method: &str, path: &str) -> bool {
    let Some(rest) = path.strip_prefix(PREFIX) else { return false };
    !matches!(
        (method, rest.split('/').collect::<Vec<_>>().as_slice()),
        ("GET", ["categories"]) | ("POST", ["categories", _, "shared"])
    )
}

/// Change counter for one store, bumped by a listener thread on every store event.
struct Revision {
    rev: Mutex<u64>,
    cv: Condvar,
}

impl Revision {
    fn get(&self) -> u64 {
        *self.rev.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_change(&self, since: u64, timeout: Duration) -> u64 {
        let guard = self.rev.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self
            .cv
            .wait_timeout_while(guard, timeout, |rev| *rev == since)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// The revision for `store`, starting its listener thread on first use. The thread ends when the
/// store is dropped (its event channel closes).
fn revision(store: &Arc<SqliteStore>) -> Arc<Revision> {
    // The weak reference keeps the address from being used again by another store.
    type Known = HashMap<usize, (std::sync::Weak<SqliteStore>, Arc<Revision>)>;
    static MAP: OnceLock<Mutex<Known>> = OnceLock::new();
    let key = Arc::as_ptr(store) as usize;
    let mut map = MAP.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, rev)) = map.get(&key) {
        return rev.clone();
    }
    let rev = Arc::new(Revision { rev: Mutex::new(1), cv: Condvar::new() });
    let events = store.subscribe();
    let bump = rev.clone();
    let spawned = std::thread::Builder::new()
        .name("library-events".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            while events.recv().is_ok() {
                // Coalesce bursts (e.g. a sweep) into one wake-up.
                while events.try_recv().is_ok() {}
                *bump.rev.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                bump.cv.notify_all();
            }
        });
    if spawned.is_ok() {
        map.insert(key, (Arc::downgrade(store), rev.clone()));
    }
    rev
}

static WAITERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Serialize)]
struct CategoryView {
    id: String,
    name: String,
    count: u32,
    /// `false`: private, stays on this PC (not synced to the phone).
    shared: bool,
    color: Option<String>,
    /// "Back up to Google Drive".
    cloud: bool,
    /// `none`, `closed`, `open` or `no_key`.
    lock: &'static str,
}

#[derive(Serialize)]
struct ItemSummary {
    id: String,
    /// `text`, `code`, `link`, `image`, `video`, `file` or `color`.
    kind: &'static str,
    lane: &'static str,
    created_at: u64,
    expires_at: Option<u64>,
    favorite: bool,
    multiple_places: bool,
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    categories: Vec<String>,
    /// Text preview (first characters), URL, `#RRGGBB` or file name.
    text: String,
    /// Optional user-assigned custom title.
    custom_title: Option<String>,
    /// Full payload size in bytes (file size or text length).
    size: u64,
    link_title: Option<String>,
    link_description: Option<String>,
    link_image_kind: Option<cloudwind_shelf_core::LinkImageKind>,
    has_thumb: bool,
    pending_file: bool,
    exported: bool,
    mime: Option<String>,
    source_app: Option<String>,
    has_icon: bool,
    icon_key: Option<u64>,
    /// `pc` or the sending device's name.
    source_device: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret_label: Option<&'static str>,
    secret_concealed: bool,
    secret_unlocked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret_remaining_secs: Option<u64>,
}

#[derive(Serialize)]
struct ItemDetail {
    #[serde(flatten)]
    summary: ItemSummary,
    /// Whole text / URL / hex (up to 2 MiB) or the file name.
    full_text: String,
    truncated: bool,
    /// Where the file is now (files only).
    path: Option<String>,
    file_exists: bool,
    file_provenance: Option<cloudwind_shelf_core::FileProvenance>,
    /// Whether "Show in folder" applies (a user-visible file; see `ShelfApi::can_reveal`).
    can_reveal: bool,
    /// Its copy in Google Drive: `backed_up`, `waiting`, `over_limit`, `error`, or none.
    #[serde(skip_serializing_if = "Option::is_none")]
    drive: Option<&'static str>,
    /// Width and height of a picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pixels: Option<(u32, u32)>,
}

fn kind_name(item: &Item) -> &'static str {
    if item.secret_concealed {
        return "secret";
    }
    match (&item.kind, &item.payload) {
        (Kind::Text, Payload::Text(t)) if looks_like_code(t) => "code",
        (k, _) => k.as_str(),
    }
}

fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    match s.char_indices().nth(max) {
        Some((i, _)) => (s[..i].to_owned(), true),
        None => (s.to_owned(), false),
    }
}

fn summary(item: &Item, api: &AgentShelfApi) -> ItemSummary {
    let (text, mime) = if item.secret_concealed {
        (String::new(), None)
    } else {
        match &item.payload {
            Payload::Text(t) => (truncate_chars(t, PREVIEW_CHARS).0, None),
            Payload::Url(t) | Payload::Hex(t) => (truncate_chars(t, 2048).0, None),
            Payload::File { name, mime, .. } | Payload::PendingFile { name, mime, .. } => {
                (name.clone(), Some(mime.clone()))
            }
        }
    };
    let link_previews = api.settings().link_preview_opt_in;
    let link = item.link_meta.as_ref().filter(|_| !item.secret_concealed);
    let source_icon = item.origin.app.as_ref()
        .filter(|_| item.origin.is_local())
        .and_then(|app| app.icon_png.as_deref());
    ItemSummary {
        id: item.id.0.clone(),
        kind: kind_name(item),
        lane: item.lane.as_str(),
        created_at: item.created_at,
        expires_at: item.effective_expires_at(),
        favorite: item.favorite,
        category: item.category.as_ref().map(|c| c.0.clone()),
        multiple_places: item.is_in_multiple_places(),
        categories: item.all_categories().into_iter().map(|c| c.0).collect(),
        text,
        custom_title: item.custom_title.clone(),
        size: if item.secret_concealed { 0 } else { item.payload.size() },
        link_title: link.and_then(|m| m.title.clone()),
        link_description: link.and_then(|m| m.description.clone()),
        link_image_kind: link.filter(|_| link_previews).map(|m| m.image_kind),
        exported: api.can_save(item) && api.was_exported(&item.id),
        pending_file: item.payload.is_pending(),
        has_thumb: !item.secret_concealed
            && (item.thumb.is_some()
                || (link_previews && link.is_some_and(|m| m.image.is_some()))
                || item.kind == Kind::Image
                || (item.kind == Kind::Video && item.payload.is_pending())),
        mime,
        source_app: item.origin.app.as_ref().map(|a| a.name.clone()),
        has_icon: source_icon.is_some(),
        icon_key: source_icon.map(|png| {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            png.hash(&mut hash);
            hash.finish()
        }),
        source_device: item.origin.device.clone(),
        secret_kind: item.secret_kind.map(|k| k.as_str()),
        secret_label: item.secret_kind.map(|k| k.label()),
        secret_concealed: item.secret_concealed,
        secret_unlocked: item.secret_concealed && api.secret_unlocked(&item.id),
        secret_remaining_secs: item
            .secret_concealed
            .then(|| {
                api.secret_unlock_remaining(&item.id)
                    .map(|d| d.as_secs().max(1))
            })
            .flatten(),
    }
}

fn detail_of(item: &Item, api: &AgentShelfApi) -> ItemDetail {
    let (full_text, truncated) = if item.secret_concealed {
        (String::new(), false)
    } else {
        match &item.payload {
            Payload::Text(t) | Payload::Url(t) | Payload::Hex(t) => {
                truncate_bytes(t, MAX_DETAIL_TEXT)
            }
            Payload::File { name, .. } | Payload::PendingFile { name, .. } => (name.clone(), false),
        }
    };
    let path = api.item_file_path(&item.id);
    ItemDetail {
        summary: summary(item, api),
        full_text,
        truncated,
        // The readable copy of a locked file is only made when somebody asks for it.
        file_exists: path.is_some()
            || (matches!(item.payload, Payload::File { .. }) && api.is_locked_item(&item.id)),
        drive: api.drive_state(&item.id),
        pixels: match &path {
            Some(path) if item.kind == Kind::Image => cloudwind_shelf_core::thumbs::picture_size(path),
            _ => None,
        },
        file_provenance: match &item.payload {
            Payload::File { path, .. } => Some(api.file_provenance(&item.id, path)),
            _ => None,
        },
        path: path.map(|p| p.to_string_lossy().into_owned()),
        can_reveal: api.can_reveal(item),
    }
}

fn deserialize_double_option<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (percent_decode(k) == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn send_json<T: Serialize>(stream: &mut TcpStream, value: &T) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, "200 OK", JSON, &body);
}

fn send_error(stream: &mut TcpStream, status: &str, message: &str) {
    write_response(stream, status, JSON, json!({ "error": message }).to_string().as_bytes());
}

fn send_shelf_error(stream: &mut TcpStream, err: ShelfError) {
    let status = match &err {
        ShelfError::ItemNotFound(_)
        | ShelfError::CategoryNotFound(_)
        | ShelfError::DeviceNotFound(_) => "404 Not Found",
        ShelfError::InvalidInput(_) | ShelfError::Unsupported(_) => "400 Bad Request",
        ShelfError::Storage { .. } => "503 Service Unavailable",
        _ => "500 Internal Server Error",
    };
    // Shelf errors name ids and settings, never clipboard contents.
    send_error(stream, status, &err.user_message());
}

fn send_file(stream: &mut TcpStream, path: &Path) {
    let ok = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_IMAGE_BYTES);
    match ok.then(|| std::fs::read(path)).and_then(|r| r.ok()) {
        Some(bytes) => write_response(stream, "200 OK", content_type_for(path), &bytes),
        None => send_error(stream, "404 Not Found", "not_found"),
    }
}

fn parse_body<T: for<'de> Deserialize<'de>>(stream: &mut TcpStream, body: &[u8]) -> Option<T> {
    let parsed = serde_json::from_slice(if body.is_empty() { b"{}" } else { body }).ok();
    if parsed.is_none() {
        send_error(stream, "400 Bad Request", "invalid_json");
    }
    parsed
}

fn ok(stream: &mut TcpStream) {
    write_response(stream, "200 OK", JSON, br#"{"ok":true}"#);
}

/// Handle one `/api/shelf/*` request. Takes the stream because `events` may answer later from
/// its own thread.
pub(crate) fn handle(
    mut stream: TcpStream,
    runtime: &Runtime,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
) {
    let api = runtime.shelf_api();
    let store = runtime.shelf_bridge.get().map(|b| b.store().clone());
    let rest = &path[PREFIX.len()..];
    let segments: Vec<&str> = rest.split('/').collect();
    if matches!((method, segments.as_slice()), ("GET", ["overview"])) {
        overview(&mut stream, runtime, store.as_ref());
        return;
    }
    let (Some(api), Some(store)) = (api, store) else {
        let health = runtime.shelf_health();
        let message = health
            .banner_text()
            .unwrap_or_else(|| "shelf_unavailable".to_owned());
        write_response(
            &mut stream,
            "503 Service Unavailable",
            JSON,
            json!({ "error": message, "storage_health": health })
                .to_string()
                .as_bytes(),
        );
        return;
    };
    // Items of locked collections are only found while those are open.
    let find = |id: &ItemId| api.store().try_get(id);
    match (method, segments.as_slice()) {
        ("POST", ["categories", id, action @ ("unlock" | "lock" | "remove-lock")]) => {
            let (id, action) = (CategoryId(percent_decode(id)), (*action).to_owned());
            // May show an OS prompt: run off the single-threaded API loop.
            std::thread::spawn(move || {
                let result = match action.as_str() {
                    "unlock" => api.open_locked_collections(),
                    "lock" => api.lock_collection(&id),
                    _ => api.remove_collection_lock(&id),
                };
                match result {
                    Ok(()) => ok(&mut stream),
                    Err(err) => send_shelf_error(&mut stream, err),
                }
            });
        }
        // Several items at once, as the Shelf copies them.
        ("POST", ["copy"]) => {
            #[derive(Deserialize)]
            struct Req {
                ids: Vec<String>,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let ids: Vec<ItemId> = req.ids.into_iter().map(ItemId).collect();
            // May ask the person.
            std::thread::spawn(move || match api.copy_items_to_clipboard(&ids) {
                Ok(()) => ok(&mut stream),
                Err(e) => send_shelf_error(&mut stream, e),
            });
        }
        ("POST", ["close-locked"]) => {
            api.close_locked_collections();
            ok(&mut stream);
        }
        ("POST", ["categories", id, "color"]) => {
            #[derive(Deserialize)]
            struct Req {
                color: Option<String>,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            match api.set_category_color(&CategoryId(percent_decode(id)), req.color) {
                Ok(()) => ok(&mut stream),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("POST", ["categories", id, "cloud"]) => {
            #[derive(Deserialize)]
            struct Req {
                cloud: bool,
                /// With `cloud` off: also remove what is in Google Drive.
                #[serde(default)]
                remove: bool,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let id = CategoryId(percent_decode(id));
            let result = if req.cloud {
                api.set_category_cloud(&id, true)
            } else {
                api.turn_off_category_backup(&id, req.remove)
            };
            match result {
                Ok(()) => ok(&mut stream),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("POST", ["categories", id, "prioritize"]) => {
            api.prioritize_collection_files(&CategoryId((*id).to_owned()));
            ok(&mut stream);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        ("POST", ["toggle"]) => {
            let enabled = runtime.with_shelf_settings(|settings| settings.enabled);
            let status = match runtime.shelf_ui.get() {
                Some(ui) if enabled => {
                    ui.toggle();
                    "204 No Content"
                }
                _ => "503 Service Unavailable",
            };
            write_response(&mut stream, status, JSON, b"");
        }
        #[cfg(target_os = "linux")]
        ("POST", ["shortcut"]) => {
            #[derive(Deserialize)]
            struct Req {
                keys: String,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            if let Some(ui) = runtime.shelf_ui.get() {
                ui.run_shortcut(req.keys);
            }
            write_response(&mut stream, "204 No Content", JSON, b"");
        }
        // Where the shelf is right now, and how far it reaches into the screen.
        ("GET", ["keep-open"]) => {
            #[cfg(all(any(windows, target_os = "macos", target_os = "linux"), feature = "shelf"))]
            let shown = crate::shelf_ui::shown();
            #[cfg(not(all(any(windows, target_os = "macos", target_os = "linux"), feature = "shelf")))]
            let shown: Option<(cloudwind_shelf_core::ShelfEdge, f32)> = None;
            send_json(&mut stream, &match shown {
                Some((edge, depth)) => json!({ "open": true, "edge": edge, "depth": depth }),
                None => json!({ "open": false }),
            });
        }
        ("POST", ["keep-open"]) => {
            #[derive(Deserialize)]
            struct Req {
                enabled: bool,
                /// The first setup: an empty shelf shows a few cards until this is `false`.
                examples: Option<bool>,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let shelf_enabled = runtime.with_shelf_settings(|settings| settings.enabled);
            match runtime.shelf_ui.get() {
                Some(ui) if shelf_enabled || !req.enabled => {
                    match req.examples {
                        Some(true) => add_examples(&store),
                        Some(false) => remove_examples(&store),
                        None => {}
                    }
                    ui.set_keep_open(req.enabled);
                    send_json(&mut stream, &json!({ "enabled": req.enabled }));
                }
                _ => write_response(&mut stream, "503 Service Unavailable", JSON, b""),
            }
        }
        ("POST", ["shortcuts", "suspend"]) => {
            #[derive(Deserialize)]
            struct Req {
                suspended: bool,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            match runtime.shelf_ui.get() {
                Some(ui) => {
                    ui.set_shortcuts_suspended(req.suspended);
                    send_json(&mut stream, &json!({ "suspended": req.suspended }));
                }
                None => write_response(&mut stream, "503 Service Unavailable", JSON, b""),
            }
        }
        ("GET", ["items"]) => list(&mut stream, &api, &store, query),
        ("POST", ["items"]) => {
            #[derive(Deserialize)]
            struct Req {
                text: String,
                #[serde(default)]
                custom_title: Option<String>,
                #[serde(default)]
                category: Option<String>,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let category = req
                .category
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .map(CategoryId);
            match api.create_text_clip(req.text, req.custom_title, category) {
                Ok(item) => send_json(&mut stream, &detail_of(&item, &api)),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("GET", ["events"]) => events(stream, &store, query),
        ("GET", ["devices"]) => {
            let devices: Vec<_> = api
                .devices()
                .into_iter()
                .map(|d| {
                    let can_send = d.can_send();
                    json!({
                        "id": d.id.0, "alias": d.alias, "device_type": d.device_type,
                        "online": d.online, "can_send": can_send,
                    })
                })
                .collect();
            send_json(&mut stream, &devices);
        }
        ("POST", ["categories"]) => {
            #[derive(Deserialize)]
            struct Req {
                name: String,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let name = req.name.trim();
            if name.is_empty() || name.chars().count() > 40 {
                send_error(&mut stream, "400 Bad Request", "Category names are 1 to 40 characters");
                return;
            }
            let existing = match store.try_categories_list() {
                Ok(existing) => existing,
                Err(e) => {
                    send_shelf_error(&mut stream, e);
                    return;
                }
            };
            let id = CategoryId(format!("cat-{:016x}", rand::random::<u64>()));
            let position = existing.iter().map(|c| c.position + 1).max().unwrap_or(0);
            match store.upsert_category(Category {
                id: id.clone(),
                name: name.to_owned(),
                position,
                color: None,
            }) {
                Ok(()) => send_json(&mut stream, &json!({ "id": id.0 })),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("POST", ["categories", id, "rename"]) => {
            #[derive(Deserialize)]
            struct Req {
                name: String,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let name = req.name.trim();
            if name.is_empty() || name.chars().count() > 40 {
                send_error(&mut stream, "400 Bad Request", "Category names are 1 to 40 characters");
                return;
            }
            match store.update_category(&CategoryId(percent_decode(id)), Some(name), None) {
                Ok(_) => ok(&mut stream),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("POST", ["categories", id, "clear"]) => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                everywhere: bool,
            }
            let Some(req) = parse_body::<Req>(&mut stream, body) else { return };
            let id = CategoryId(percent_decode(id));
            // Item by item, so it may take a moment.
            std::thread::spawn(move || match api.clear_category(&id, req.everywhere) {
                Ok(kept) => send_json(&mut stream, &json!({ "kept": kept })),
                Err(e) => send_shelf_error(&mut stream, e),
            });
        }
        ("POST", ["categories", id, "delete"]) => {
            match api.delete_category(&CategoryId(percent_decode(id))) {
                Ok(()) => ok(&mut stream),
                Err(e) => send_shelf_error(&mut stream, e),
            }
        }
        ("POST", ["items", id, "save"]) => {
            let id = ItemId((*id).to_owned());
            std::thread::spawn(move || {
                match api.save_to_device(&id) {
                    Ok(()) => ok(&mut stream),
                    Err(err) => send_shelf_error(&mut stream, err),
                }
            });
        }
        ("POST", ["items", id, "reveal-secret"]) => {
            let id = ItemId((*id).to_owned());
            // OS auth prompts block until the user confirms; run off the single-threaded API loop.
            std::thread::spawn(move || {
                match api.reveal_secret(&id) {
                    Ok(text) => {
                        let remaining_secs = api
                            .secret_unlock_remaining(&id)
                            .map(|d| d.as_secs().max(1));
                        send_json(
                            &mut stream,
                            &json!({ "text": text, "remaining_secs": remaining_secs }),
                        );
                    }
                    Err(err) => send_shelf_error(&mut stream, err),
                }
            });
        }
        ("POST", ["items", id, "unlock"]) => {
            let id = ItemId((*id).to_owned());
            std::thread::spawn(move || match api.unlock_secrets(std::slice::from_ref(&id)) {
                Ok(()) => {
                    let remaining_secs = api
                        .secret_unlock_remaining(&id)
                        .map(|d| d.as_secs().max(1));
                    send_json(
                        &mut stream,
                        &json!({ "ok": true, "remaining_secs": remaining_secs }),
                    );
                }
                Err(err) => send_shelf_error(&mut stream, err),
            });
        }
        ("POST", ["items", id, "lock"]) => {
            let id = ItemId((*id).to_owned());
            api.lock_secret(&id);
            ok(&mut stream);
        }
        ("POST", ["items", id, "protect"]) => {
            let id = ItemId((*id).to_owned());
            match api.protect_item(&id) {
                Ok(_) => ok(&mut stream),
                Err(err) => send_shelf_error(&mut stream, err),
            }
        }
        ("POST", ["items", id, "unprotect"]) => {
            let id = ItemId((*id).to_owned());
            // May show an OS prompt: run off the single-threaded API loop.
            std::thread::spawn(move || match api.unprotect_item(&id) {
                Ok(_) => ok(&mut stream),
                Err(err) => send_shelf_error(&mut stream, err),
            });
        }
        ("POST", ["items", id, "copy"]) => {
            let id = ItemId((*id).to_owned());
            let item = store.try_get_item(&id).ok().flatten();
            if item.as_ref().is_some_and(|item| item.payload.is_pending()) {
                let token = cloudwind_platform::clipboard_token();
                std::thread::spawn(move || {
                    let Some(path) = wait_for_file(&api, &id) else {
                        return send_error(
                            &mut stream,
                            "409 Conflict",
                            "This file isn't here yet. Open Perch on the device that has it.",
                        );
                    };
                    let copied = token.is_some_and(|token| {
                        cloudwind_platform::write_peer_clipboard(
                            token,
                            None,
                            None,
                            None,
                            &[path],
                            None,
                        )
                        .unwrap_or(false)
                    });
                    send_json(&mut stream, &json!({"copied": copied}));
                });
            } else if item.is_some_and(|it| it.secret_concealed) {
                std::thread::spawn(move || match api.copy_to_clipboard(&id) {
                    Ok(()) => ok(&mut stream),
                    Err(err) => send_shelf_error(&mut stream, err),
                });
            } else {
                match api.copy_to_clipboard(&id) {
                    Ok(()) => ok(&mut stream),
                    Err(err) => send_shelf_error(&mut stream, err),
                }
            }
        }
        ("POST", ["items", id, "download"]) => {
            let id = ItemId((*id).to_owned());
            std::thread::spawn(move || {
                if wait_for_file(&api, &id).is_some() {
                    ok(&mut stream);
                } else {
                    send_error(
                        &mut stream,
                        "409 Conflict",
                        "This file isn't here yet. Open Perch on the device that has it.",
                    );
                }
            });
        }
        ("GET", ["items", id, asset @ ("thumb" | "preview")]) => {
            let thumb_request = *asset == "thumb";
            let id = ItemId((*id).to_owned());
            std::thread::spawn(move || match api.store().try_get(&id) {
                Ok(Some(item)) => item_route(
                    &mut stream,
                    &api,
                    &store,
                    item,
                    "GET",
                    &[if thumb_request { "thumb" } else { "preview" }],
                    &[],
                ),
                _ => send_error(&mut stream, "404 Not Found", "not_found"),
            });
        }
        (_, ["items", id, rest @ ..]) => {
            let id = ItemId((*id).to_owned());
            let item = match find(&id) {
                Ok(Some(item)) => item,
                Ok(None) => {
                    send_error(&mut stream, "404 Not Found", "not_found");
                    return;
                }
                Err(e) => {
                    send_shelf_error(&mut stream, e);
                    return;
                }
            };
            item_route(&mut stream, &api, &store, item, method, rest, body);
        }
        _ => send_error(&mut stream, "404 Not Found", "not_found"),
    }
}

fn wait_for_file(api: &AgentShelfApi, id: &ItemId) -> Option<PathBuf> {
    if let Some(path) = api.item_file_path(id) {
        return Some(path);
    }
    let ticket = api.download_files(std::slice::from_ref(id))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if ticket().iter().all(|state| !state.active()) {
            return api.item_file_path(id);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

fn item_route(
    stream: &mut TcpStream,
    api: &AgentShelfApi,
    _store: &SqliteStore,
    item: Item,
    method: &str,
    rest: &[&str],
    body: &[u8],
) {
    let id = item.id.clone();
    match (method, rest) {
        ("GET", []) => {
            send_json(stream, &detail_of(&item, api));
        }
        ("POST", ["update"]) | ("PATCH", []) => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                text: Option<String>,
                #[serde(default, deserialize_with = "deserialize_double_option")]
                custom_title: Option<Option<String>>,
            }
            let Some(req) = parse_body::<Req>(stream, body) else { return };
            match api.update_item(&id, req.text, req.custom_title) {
                Ok(updated) => send_json(stream, &detail_of(&updated, api)),
                Err(e) => send_shelf_error(stream, e),
            }
        }
        ("GET", ["thumb"]) => {
            let link_previews = api.settings().link_preview_opt_in;
            if let Some(picture) = item.thumb.as_deref().and_then(cloudwind_shelf_core::locked_picture) {
                return write_response(stream, "200 OK", "application/octet-stream", &picture);
            }
            let thumb = item
                .thumb
                .clone()
                .filter(|p| p.is_file())
                .or_else(|| {
                    link_previews
                        .then(|| item.link_meta.as_ref().and_then(|m| m.image.clone()))
                        .flatten()
                        .filter(|p| p.is_file())
                })
                .or_else(|| {
                    (item.kind == Kind::Image)
                        .then(|| api.item_file_path(&id))
                        .flatten()
                })
                .or_else(|| {
                    item.payload
                        .is_pending()
                        .then(|| api.shared_thumbnail(&id))
                        .flatten()
                });
            match thumb {
                Some(p) => send_file(stream, &p),
                None => send_error(stream, "404 Not Found", "not_found"),
            }
        }
        ("GET", ["preview"]) => {
            if item.kind == Kind::Image && api.is_locked_item(&id) {
                return match api.with_readable_file(item).payload {
                    Payload::File { path, .. } => send_file(stream, &path),
                    _ => send_error(stream, "404 Not Found", "not_found"),
                };
            }
            let link_previews = api.settings().link_preview_opt_in;
            let source = match item.kind {
                Kind::Image => api
                    .item_file_path(&id)
                    .or_else(|| item.thumb.clone())
                    .or_else(|| {
                        item.payload
                            .is_pending()
                            .then(|| api.shared_thumbnail(&id))
                            .flatten()
                    }),
                Kind::Link => link_previews
                    .then(|| item.link_meta.as_ref().and_then(|m| m.image.clone()))
                    .flatten(),
                _ => item.thumb.clone(),
            };
            match source {
                Some(p) => send_file(stream, &p),
                None => send_error(stream, "404 Not Found", "not_found"),
            }
        }
        ("GET", ["icon"]) => match item.origin.app.as_ref().and_then(|a| a.icon_png.as_deref()) {
            Some(png) => write_response(stream, "200 OK", "image/png", png),
            None => send_error(stream, "404 Not Found", "not_found"),
        },
        ("POST", ["copy"]) => match api.copy_to_clipboard(&id) {
            Ok(()) => ok(stream),
            Err(err) => send_shelf_error(stream, err),
        },
        ("POST", ["open"]) => match api.open(&id) {
            Ok(()) => ok(stream),
            Err(err) => send_shelf_error(stream, err),
        },
        ("POST", ["reveal"]) => {
            api.reveal(&id);
            ok(stream);
        }
        ("POST", ["promote"]) => match api.promote(&id) {
            Ok(()) => ok(stream),
            Err(e) => send_shelf_error(stream, e),
        },
        ("POST", ["delete"]) => {
            #[derive(Deserialize)]
            struct Request {
                place: Option<String>,
            }
            let place = if body.is_empty() {
                None
            } else {
                let Some(request) = parse_body::<Request>(stream, body) else {
                    return;
                };
                request.place
            };
            match api.delete_from_place(&id, place.as_deref()) {
                Ok(()) => ok(stream),
                Err(e) => send_shelf_error(stream, e),
            }
        }
        ("POST", ["favorite"]) => {
            #[derive(Deserialize)]
            struct Req {
                favorite: bool,
            }
            let Some(req) = parse_body::<Req>(stream, body) else {
                return;
            };
            match api.set_favorite(&id, req.favorite) {
                Ok(()) => ok(stream),
                Err(e) => send_shelf_error(stream, e),
            }
        }
        ("POST", ["category"]) => {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                category: Option<String>,
                #[serde(default)]
                add: Option<String>,
                #[serde(default)]
                remove: Option<String>,
            }
            let Some(req) = parse_body::<Req>(stream, body) else { return };
            let res = if let Some(cat) = req.add {
                api.add_category(&id, &CategoryId(cat))
            } else if let Some(cat) = req.remove {
                api.delete_from_place(&id, Some(&cat))
            } else {
                api.set_category(&id, req.category.map(CategoryId))
            };
            match res {
                Ok(()) => ok(stream),
                Err(e) => send_shelf_error(stream, e),
            }
        }
        ("POST", ["send"]) => {
            #[derive(Deserialize)]
            struct Req {
                device: String,
            }
            let Some(req) = parse_body::<Req>(stream, body) else { return };
            match api.send_to_device(&DeviceId(req.device), &[id]) {
                Ok(handle) => send_json(stream, &json!({ "handle": handle.0 })),
                Err(e) => send_shelf_error(stream, e),
            }
        }
        _ => send_error(stream, "404 Not Found", "not_found"),
    }
}

fn truncate_bytes(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_owned(), false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_owned(), true)
}

fn lock_name(lock: CollectionLock) -> &'static str {
    match lock {
        CollectionLock::None => "none",
        CollectionLock::Closed => "closed",
        CollectionLock::Open => "open",
        CollectionLock::NoKey => "no_key",
    }
}

fn overview(stream: &mut TcpStream, runtime: &Runtime, store: Option<&Arc<SqliteStore>>) {
    let Some(store) = store else {
        let health = runtime.shelf_health();
        send_json(
            stream,
            &json!({
                "rev": 0,
                "available": false,
                "counts": { "history": 0, "favorites": 0, "all": 0, "quick_send": 0 },
                "categories": [],
                "storage_health": health,
            }),
        );
        return;
    };
    let api = runtime.shelf_api();
    if let Some(api) = &api {
        api.reconcile_drops();
    }
    let rev = revision(store).get();
    let (available, counts, categories) =
        match (store.try_counts_snapshot(), store.try_sync_categories()) {
            (Ok(counts), Ok(cats)) => {
                let categories: Vec<CategoryView> = cats
                    .into_iter()
                    .map(|c| CategoryView {
                        lock: api.as_ref().map_or("none", |api| lock_name(api.collection_lock(&c.id))),
                        count: counts.category(&c.id),
                        id: c.id.0,
                        name: c.name,
                        shared: c.shared,
                        cloud: c.cloud,
                        color: c.color,
                    })
                    .collect();
                (store.health().is_ok(), counts, categories)
            }
            _ => (false, cloudwind_shelf_core::Counts::default(), Vec::new()),
        };
    let health = store.health();
    let all = CategoryId("all".into());
    send_json(
        stream,
        &json!({
            "rev": rev,
            "available": available,
            "counts": {
                "history": counts.clipboard, "favorites": counts.favorites,
                "all": counts.all, "quick_send": counts.quick_send,
            },
            "categories": categories,
            // All syncs and is backed up like a collection.
            "all": { "shared": store.category_shared(&all), "cloud": store.category_cloud(&all) },
            "storage_health": health,
            "colors": CATEGORY_COLORS_MUTED
                .iter()
                .chain(&CATEGORY_COLORS_TONAL)
                .map(|color| json!({ "name": color.name, "hex": color.hex }))
                .collect::<Vec<_>>(),
        }),
    );
}

fn list(stream: &mut TcpStream, api: &AgentShelfApi, store: &Arc<SqliteStore>, query: &str) {
    let tab = query_param(query, "tab").unwrap_or_default();
    let Some(tab) = LibraryTab::parse(&tab) else {
        send_error(stream, "400 Bad Request", "unknown_tab");
        return;
    };
    if matches!(tab, LibraryTab::QuickSend | LibraryTab::All) {
        api.reconcile_drops();
    }
    let rev = revision(store).get();
    let kind = match query_param(query, "type").filter(|t| !t.is_empty() && t != "all") {
        Some(t) => match TypeFilter::parse(&t) {
            Some(k) => Some(k),
            None => {
                send_error(stream, "400 Bad Request", "unknown_type");
                return;
            }
        },
        None => None,
    };
    let pending = match query_param(query, "where").as_deref() {
        None | Some("") => None,
        Some("here") => Some(false),
        Some("away") => Some(true),
        Some(_) => {
            send_error(stream, "400 Bad Request", "unknown_place");
            return;
        }
    };
    let search = query_param(query, "q").unwrap_or_default();
    let offset = query_param(query, "offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    let limit = query_param(query, "limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .min(MAX_PAGE);
    let locked = matches!(&tab, LibraryTab::Category(id) if store.category_locked(id));
    let filter = LibraryFilter { tab, kind, pending, search, ..Default::default() };
    let page = if locked {
        api.store().try_list_cards_page(&filter, limit, offset, &[])
    } else {
        store.library_page(&filter, limit, offset)
    };
    match page {
        Ok(page) => {
            let items: Vec<ItemSummary> = page.items.iter().map(|item| summary(item, api)).collect();
            send_json(stream, &json!({ "rev": rev, "total": page.total, "offset": offset, "items": items }));
        }
        Err(e) => send_shelf_error(stream, e),
    }
}

fn events(mut stream: TcpStream, store: &Arc<SqliteStore>, query: &str) {
    let rev = revision(store);
    let since: u64 = query_param(query, "since").and_then(|v| v.parse().ok()).unwrap_or(0);
    let wait = query_param(query, "wait")
        .and_then(|v| v.parse().ok())
        .unwrap_or(25)
        .min(MAX_WAIT_SECS);
    let current = rev.get();
    let answer = |stream: &mut TcpStream, rev: u64| send_json(stream, &json!({ "rev": rev }));
    if current != since || wait == 0 || WAITERS.fetch_add(1, Ordering::SeqCst) >= MAX_WAITERS {
        if current == since && wait > 0 {
            WAITERS.fetch_sub(1, Ordering::SeqCst);
        }
        answer(&mut stream, current);
        return;
    }
    // The local API server is single-threaded: wait on a short-lived thread so other requests
    // keep flowing while the desktop app's long poll is open.
    let spawned = std::thread::Builder::new()
        .name("library-poll".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let now = rev.wait_change(since, Duration::from_secs(wait));
            answer(&mut stream, now);
            WAITERS.fetch_sub(1, Ordering::SeqCst);
        });
    if spawned.is_err() {
        WAITERS.fetch_sub(1, Ordering::SeqCst);
    }
}

const EXAMPLE: &str = "setup-example:";

/// An empty shelf says little about how it will look, so the first setup puts a few cards on it.
fn add_examples(store: &SqliteStore) {
    if !store.is_empty() {
        return;
    }
    let now = now_secs();
    for (age, text) in [
        "Gate B12, boards at 18:40",
        "#5FB4E6",
        "const perch = \"hello\";\nconsole.log(perch);",
        "Lunch at one, near the station",
        "#FF69B7",
        "Everything you copy lands here",
    ]
    .iter()
    .rev()
    .enumerate()
    .rev()
    {
        let card = NewItem::from_text(Lane::Clipboard, *text, Origin::pc(None), now - 60 * age as u64);
        let _ = store.insert_external(&format!("{EXAMPLE}{age}"), card);
    }
}

pub(crate) fn remove_examples(store: &SqliteStore) {
    for id in store.external_ids(EXAMPLE).unwrap_or_default() {
        let _ = store.delete_external(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::{add_examples, percent_decode, remove_examples};
    use crate::{drops::DropStore, runtime::Runtime, shelf_api::AgentShelfApi, shelf_bridge::ShelfBridge};
    use cloudwind_shelf_core::{sqlite::SqliteStore, ItemStore, Lane, NewItem, Origin, SourceApp};
    use serde_json::{json, Value};
    use std::sync::Arc;

    #[test]
    fn examples_come_only_to_an_empty_shelf_and_go_again() {
        let d = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(d.path()).unwrap();
        add_examples(&store);
        assert_eq!(store.len(), 6);
        add_examples(&store);
        assert_eq!(store.len(), 6);
        let copied = NewItem::from_text(Lane::Clipboard, "mine", Origin::pc(None), 100);
        let copied = store.insert(copied).unwrap();
        remove_examples(&store);
        assert_eq!(store.len(), 1);
        add_examples(&store);
        assert!(store.len() == 1 && store.get(&copied.id).is_some(), "only what was copied is left");
    }

    #[test]
    fn library_api_lists_filters_changes_and_long_polls() {
        let d = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            None, d.path().join("received"),
            3600, 0, 0, String::new(), None, String::new(),
        ));
        let store = Arc::new(SqliteStore::open_in_state_dir(d.path()).unwrap());
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let bridge = Arc::new(ShelfBridge::new(store.clone(), 3600));
        let api = Arc::new(AgentShelfApi::new(runtime.clone(), drops.clone(), bridge.clone()));
        let _ = runtime.shelf_bridge.set(bridge);
        let _ = runtime.shelf_api.set(Arc::downgrade(&api));

        let image = d.path().join("shelf").join("pic.png");
        std::fs::write(&image, b"\x89PNG fake").unwrap();
        let mut ids = Vec::new();
        for (i, text) in ["hello world", "let x = run();", "https://example.com", "#00FF00"].iter().enumerate() {
            let mut n = NewItem::from_text(Lane::Clipboard, *text, Origin::pc(None), 100 + i as u64);
            if i == 0 {
                n.origin.app = Some(SourceApp {
                    name: "Notepad".into(),
                    key: None,
                    icon_png: Some(vec![1, 2, 3].into()),
                });
            }
            ids.push(store.insert(n).unwrap().id.0);
        }
        let img = store
            .insert(NewItem::from_file(Lane::QuickSend, image.clone(), 9, "image/png", None, Origin::device("Phone"), 200))
            .unwrap();

        let server = crate::web::start_open().unwrap();
        let base = format!("http://{}/api/shelf", server.addr());
        let (rt2, srv2) = (runtime.clone(), server.clone());
        let worker = std::thread::spawn(move || crate::web::serve(rt2, drops, srv2));
        let get = |p: &str| ureq::get(&format!("{base}{p}")).call().unwrap().into_json::<Value>().unwrap();
        let post = |p: &str, body: Value| ureq::post(&format!("{base}{p}")).send_json(body);

        let ov = get("/overview");
        assert_eq!(ov["counts"]["history"], 4);
        assert_eq!(ov["counts"]["quick_send"], 1);
        let page = get("/items?tab=history&limit=2");
        assert_eq!(page["total"], 4);
        assert_eq!(page["items"].as_array().unwrap().len(), 2);
        assert_eq!(page["items"][0]["kind"], "color");
        assert_eq!(get("/items?tab=all&type=code")["items"][0]["kind"], "code");
        assert_eq!(get("/items?tab=all&type=image")["items"][0]["id"], img.id.0);
        assert_eq!(get("/items?tab=all&q=hello%20wor")["total"], 1);
        assert_eq!(get("/items?tab=all&where=here")["total"], 5);
        assert_eq!(get("/items?tab=all&where=away")["total"], 0);
        assert!(matches!(ureq::get(&format!("{base}/items?where=moon")).call(), Err(ureq::Error::Status(400, _))));
        assert!(matches!(ureq::get(&format!("{base}/items?tab=bogus")).call(), Err(ureq::Error::Status(400, _))));

        let detail = get(&format!("/items/{}", ids[0]));
        assert_eq!(detail["full_text"], "hello world");
        assert_eq!(detail["source_app"], "Notepad");
        assert_eq!(detail["has_icon"], true);
        let icon = ureq::get(&format!("{base}/items/{}/icon", ids[0])).call().unwrap();
        assert_eq!(icon.header("Content-Type"), Some("image/png"));
        let thumb = ureq::get(&format!("{base}/items/{}/thumb", img.id.0)).call().unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut thumb.into_reader(), &mut bytes).unwrap();
        assert_eq!(bytes, b"\x89PNG fake");
        assert_eq!(get(&format!("/items/{}", img.id.0))["path"], image.to_string_lossy().as_ref());

        // Changes bump the revision; a long poll returns as soon as something changes.
        let rev = get("/overview")["rev"].as_u64().unwrap();
        assert_eq!(get(&format!("/events?since={}&wait=0", rev))["rev"], rev);
        let poll = {
            let url = format!("{base}/events?since={rev}&wait=10");
            std::thread::spawn(move || ureq::get(&url).call().unwrap().into_json::<Value>().unwrap())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        // The single-threaded server still answers while the poll waits.
        assert_eq!(get("/overview")["counts"]["favorites"], 0);
        post(&format!("/items/{}/favorite", ids[1]), json!({"favorite": true})).unwrap();
        assert!(poll.join().unwrap()["rev"].as_u64().unwrap() > rev);
        assert_eq!(get("/items?tab=favorites")["items"][0]["id"], ids[1]);

        let cat = post("/categories", json!({"name": "Work"})).unwrap().into_json::<Value>().unwrap();
        let cat_id = cat["id"].as_str().unwrap().to_owned();
        post(&format!("/items/{}/category", ids[0]), json!({"category": cat_id})).unwrap();
        assert_eq!(get(&format!("/items?tab=cat:{cat_id}"))["total"], 1);
        post(&format!("/categories/{cat_id}/rename"), json!({"name": "Jobs"})).unwrap();
        let ov = get("/overview");
        assert_eq!(ov["categories"][0]["name"], "Jobs");
        assert_eq!(ov["categories"][0]["count"], 1);
        assert_eq!(ov["categories"][0]["shared"], true);
        assert_eq!(ov["categories"][0]["lock"], "none");
        let cloud = ov["categories"][0]["cloud"].as_bool().unwrap();
        post(&format!("/categories/{cat_id}/cloud"), json!({"cloud": !cloud})).unwrap();
        post(&format!("/categories/{cat_id}/color"), json!({"color": "#1A2B45"})).unwrap();
        let changed = &get("/overview")["categories"][0];
        assert_eq!((changed["cloud"].as_bool(), changed["color"].as_str()), (Some(!cloud), Some("#1A2B45")));
        assert_eq!(get("/overview")["all"], json!({ "shared": true, "cloud": false }));
        post("/categories/all/cloud", json!({ "cloud": true })).unwrap();
        assert_eq!(get("/overview")["all"]["cloud"], true);
        post("/categories/all/shared", json!({ "shared": false })).unwrap();
        assert_eq!(get("/overview")["all"]["shared"], false);
        post("/close-locked", json!({})).unwrap();
        // The shared-category routes (shelf_sync.rs) still answer under the same prefix.
        post(&format!("/categories/{cat_id}/shared"), json!({"shared": false})).unwrap();
        assert_eq!(get("/overview")["categories"][0]["shared"], false);
        assert_eq!(get("/categories")["categories"][0]["shared"], false);
        assert!(matches!(post("/categories", json!({"name": "  "})), Err(ureq::Error::Status(400, _))));
        assert!(matches!(post("/items/nope/category", json!({"category": null})), Err(ureq::Error::Status(404, _))));
        let cleared = post(&format!("/categories/{cat_id}/clear"), json!({})).unwrap();
        assert_eq!(cleared.into_json::<Value>().unwrap(), json!({ "kept": 0 }));
        assert_eq!(get("/overview")["categories"][0]["count"], 0);
        post(&format!("/categories/{cat_id}/delete"), json!({})).unwrap();
        assert!(get("/overview")["categories"].as_array().unwrap().is_empty());
        assert_eq!(store.get(&ids[0].as_str().into()).unwrap().category, None);

        ureq::post(&format!("{base}/items/{}/delete", ids[2]))
            .call()
            .unwrap();
        assert_eq!(get("/items?tab=history")["total"], 3);
        assert!(get("/devices").as_array().unwrap().is_empty());

        // Foreign origins and Host headers (DNS rebinding) are refused.
        let foreign = ureq::get(&format!("{base}/overview")).set("Origin", "https://evil.example").call();
        assert!(matches!(foreign, Err(ureq::Error::Status(403, _))));
        let rebind = ureq::get(&format!("{base}/overview")).set("Host", "evil.example").call();
        assert!(matches!(rebind, Err(ureq::Error::Status(403, _))));

        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    #[test]
    fn decodes_query_values() {
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        assert_eq!(percent_decode("%E2%9C%93"), "✓");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn overview_and_status_expose_storage_health_on_open_failure_and_recovery() {
        use crate::shelf_runtime::{LogShelfUi, ShelfRuntime};

        // 1. Open failure (newer schema) surfaces typed health in /api/shelf/overview and /api/status,
        //    while /api/shelf/items returns 503 rather than an empty 200.
        let d = tempfile::tempdir().unwrap();
        let db_path = d.path().join(cloudwind_shelf_core::sqlite::DB_FILE_NAME);
        {
            let store = SqliteStore::open_in_state_dir(d.path()).unwrap();
            drop(store);
            // Bump user_version past SCHEMA_VERSION via a raw file edit isn't needed — open with
            // SqliteStore's schema version constant using another temp db? Use rusqlite via file?
            // Instead write a valid SQLite header with user_version = 99 at offset 60..64.
            let mut bytes = std::fs::read(&db_path).unwrap();
            bytes[60..64].copy_from_slice(&99i32.to_be_bytes());
            std::fs::write(&db_path, &bytes).unwrap();
        }
        let runtime = Arc::new(Runtime::new(
            None,
            d.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let ui = Arc::new(LogShelfUi::new(&runtime));
        assert!(ShelfRuntime::start(d.path(), runtime.clone(), drops.clone(), ui).is_err());

        let server = crate::web::start_open().unwrap();
        let root = format!("http://{}", server.addr());
        let (rt2, srv2) = (runtime.clone(), server.clone());
        let worker = std::thread::spawn(move || crate::web::serve(rt2, drops, srv2));

        let ov: Value = ureq::get(&format!("{root}/api/shelf/overview"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(ov["available"], false);
        assert_eq!(ov["storage_health"]["kind"], "newer_schema");
        assert!(ov["storage_health"]["message"].as_str().unwrap().contains("newer"));

        let st: Value = ureq::get(&format!("{root}/api/status"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(st["shelf_health"]["kind"], "newer_schema");

        let items_res = ureq::get(&format!("{root}/api/shelf/items?tab=history")).call();
        assert!(matches!(items_res, Err(ureq::Error::Status(503, _))));

        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();

        // 2. Corrupt DB at open is moved aside, fresh DB starts, and recovery is surfaced.
        let d2 = tempfile::tempdir().unwrap();
        std::fs::write(
            d2.path().join(cloudwind_shelf_core::sqlite::DB_FILE_NAME),
            b"corrupted-shelf-db",
        )
        .unwrap();
        let runtime2 = Arc::new(Runtime::new(
            None,
            d2.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let drops2 = Arc::new(DropStore::load(d2.path()).unwrap());
        let ui2 = Arc::new(LogShelfUi::new(&runtime2));
        let _shelf = ShelfRuntime::start(d2.path(), runtime2.clone(), drops2.clone(), ui2).unwrap();

        let server2 = crate::web::start_open().unwrap();
        let root2 = format!("http://{}", server2.addr());
        let (rt3, srv3) = (runtime2.clone(), server2.clone());
        let worker2 = std::thread::spawn(move || crate::web::serve(rt3, drops2, srv3));

        let ov2: Value = ureq::get(&format!("{root2}/api/shelf/overview"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(ov2["available"], true);
        assert_eq!(ov2["storage_health"]["kind"], "ok");
        assert!(ov2["storage_health"]["recovered_backup"]
            .as_str()
            .unwrap()
            .starts_with("shelf.corrupt-"));

        let st2: Value = ureq::get(&format!("{root2}/api/status"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert!(st2["recent"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ev| ev["kind"] == "error"
                && ev["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("started a new one"))));

        runtime2.request_shutdown();
        server2.unblock();
        worker2.join().unwrap();
    }

    #[test]
    fn legacy_config_with_capture_rules_loads_and_drops_on_save() {
        use crate::{
            drops::DropStore,
            runtime::Runtime,
            shelf_runtime::{LogShelfUi, ShelfRuntime},
            Config,
        };
        use serde_json::Value;

        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.json");
        // Write a config from an older build that contains `capture_rules` and confirm it loads.
        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "key": cloudwind_core::LibraryKey::generate().to_base64(),
                "receive_dir": dir.path().join("received").to_string_lossy(),
                "shelf": {
                    "enabled": true,
                    "clipboard_capture": true,
                    "capture_rules": [
                        {
                            "app_key": r"exe:c:\program files\zen browser\zen.exe",
                            "app_name": "Zen",
                            "kind": "link",
                            "category": "cat-links",
                            "keep_in_history": false,
                            "enabled": true
                        }
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();
        let loaded: Config =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(loaded.shelf.enabled);
        assert!(loaded.shelf.clipboard_capture);
        assert!(loaded.shelf.keep_grain_out_of_all);

        let runtime = Arc::new(Runtime::new(
            Some(cfg_path.clone()),
            dir.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        runtime.load_shelf_settings(loaded.shelf);
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let ui = Arc::new(LogShelfUi::new(&runtime));
        let _shelf = ShelfRuntime::start(dir.path(), runtime.clone(), drops.clone(), ui).unwrap();

        let server = crate::web::start_open().unwrap();
        let root = format!("http://{}", server.addr());
        let (rt2, srv2) = (runtime.clone(), server.clone());
        let worker = std::thread::spawn(move || crate::web::serve(rt2, drops, srv2));

        // Saving settings ignores any unknown `capture_rules` key and drops it from config.json.
        let saved: Value = ureq::post(&format!("{root}/api/settings"))
            .send_json(serde_json::json!({
                "shelf": {
                    "auto_reveal": false,
                    "keep_grain_out_of_all": false,
                    "capture_rules": []
                }
            }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(saved["shelf"]["auto_reveal"], false);
        assert_eq!(saved["shelf"]["keep_grain_out_of_all"], false);
        assert!(saved["shelf"].get("capture_rules").is_none());

        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(persisted["shelf"].get("capture_rules").is_none());
        assert_eq!(persisted["shelf"]["keep_grain_out_of_all"], false);

        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    #[test]
    fn create_manual_clip_and_update_item_via_http() {
        use crate::{
            drops::DropStore,
            runtime::Runtime,
            shelf_runtime::{LogShelfUi, ShelfRuntime},
        };
        use serde_json::Value;

        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(Runtime::new(
            None,
            dir.path().join("received"),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let ui = Arc::new(LogShelfUi::new(&runtime));
        let _shelf = ShelfRuntime::start(dir.path(), runtime.clone(), drops.clone(), ui).unwrap();

        let server = crate::web::start_open().unwrap();
        let root = format!("http://{}", server.addr());
        let (rt2, srv2) = (runtime.clone(), server.clone());
        let worker = std::thread::spawn(move || crate::web::serve(rt2, drops, srv2));

        // 1. Create a manual text clip with a custom title.
        let created: Value = ureq::post(&format!("{root}/api/shelf/items"))
            .send_json(json!({
                "text": "123 Market St, Suite 400",
                "custom_title": "Shipping Address"
            }))
            .unwrap()
            .into_json()
            .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["custom_title"], "Shipping Address");
        assert_eq!(created["full_text"], "123 Market St, Suite 400");

        // 2. Search finds it by custom title.
        let page: Value = ureq::get(&format!("{root}/api/shelf/items?tab=all&q=Shipping"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["id"], id);
        assert_eq!(page["items"][0]["custom_title"], "Shipping Address");

        // 3. Update body text and custom title.
        let updated: Value = ureq::post(&format!("{root}/api/shelf/items/{id}/update"))
            .send_json(json!({
                "text": "456 Mission St, Floor 2",
                "custom_title": "Office Address"
            }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(updated["custom_title"], "Office Address");
        assert_eq!(updated["full_text"], "456 Mission St, Floor 2");

        // 4. Clear custom title with null while keeping text untouched.
        let cleared: Value = ureq::post(&format!("{root}/api/shelf/items/{id}/update"))
            .send_json(json!({ "custom_title": null }))
            .unwrap()
            .into_json()
            .unwrap();
        assert!(cleared["custom_title"].is_null());
        assert_eq!(cleared["full_text"], "456 Mission St, Floor 2");

        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }
}
