//! Send page controller: two-way transfer (phone outbox, received drops,
//! OLE drag-and-drop, native file picker, and Paste & send).

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;

use serde::Deserialize;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, ModelRc, SharedString, VecModel, Weak};

use crate::library::{self, backend::{get_json, Page, Summary}, Backend, HttpBackend};
use crate::{api::Api, MainWindow, OutgoingItemView, ReceivedItemView, SendState, SendTarget};

const ALL_PHONES_TARGET_ID: &str = "all-phones";

#[derive(Deserialize, Default)]
struct DevicesPayload {
    #[serde(default)]
    phone: PhonePayload,
    #[serde(default)]
    paired_phones: Vec<PairedPhoneRecord>,
}

#[derive(Deserialize, Default, Clone)]
struct PairedPhoneRecord {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    online: bool,
}

#[derive(Deserialize, Default)]
struct PhonePayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    can_send: bool,
}

#[derive(Deserialize)]
struct OutboxSummary {
    id: String,
    #[serde(default)]
    device_id: String,
    kind: String,
    name: Option<String>,
    size: u64,
    bytes_served: Option<u64>,
    #[serde(default)]
    bytes_staged: Option<u64>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize, Default)]
struct DropsPayload {
    #[serde(default)]
    now: u64,
    #[serde(default)]
    quick: Vec<DropEntry>,
    #[serde(default)]
    saved: Vec<DropEntry>,
}

#[derive(Deserialize, Clone)]
struct DropEntry {
    id: String,
    name: String,
    #[serde(default)]
    path: PathBuf,
    size: u64,
    source: String,
    received_at: u64,
    expires_at: Option<u64>,
    #[serde(default)]
    exported: bool,
}

type Thumbnail = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Deserialize, Default)]
struct PeersPayload {
    #[serde(default)]
    peers: Vec<PeerRecord>,
}

#[derive(Deserialize, Default, Clone)]
struct PeerRecord {
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    state: String,
}

struct SendSnapshot {
    devices: DevicesPayload,
    peers: Vec<PeerRecord>,
    outbox: Vec<OutboxSummary>,
    now: u64,
    received: Vec<ReceivedEntry>,
}

#[derive(Default)]
struct CachedDrops {
    now: u64,
    received: Vec<ReceivedEntry>,
    thumbnails: HashMap<String, Thumbnail>,
    refreshing: bool,
    saving: HashSet<String>,
}

struct ReceivedEntry {
    item: Summary,
    // File path is only used with agents built without the Shelf API.
    fallback_path: Option<PathBuf>,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let cached_drops = Arc::new(Mutex::new(CachedDrops::default()));
    let state = window.global::<SendState>();
    state.on_note_is_blank(|text| text.trim().is_empty());
    state.set_paste_supported(cfg!(any(windows, target_os = "macos", target_os = "linux")));
    state.set_rich_drop(cfg!(windows));
    #[cfg(not(windows))]
    {
        let (weak, api, cache) = (weak.clone(), api.clone(), cached_drops.clone());
        state.on_send_file(move |file| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SendState>();
            if !state.get_has_selected_target() {
                crate::notifications::show(&weak, "Add a device first", true);
                return;
            }
            send_payload_async(
                weak.clone(), api.clone(), cache.clone(),
                state.get_selected_target_id().into(), state.get_selected_target_name().into(),
                vec![file.into()], None, false,
            );
        });
    }

    // Target selection
    {
        let weak = weak.clone();
        state.on_select_target(move |id| {
            if let Some(w) = weak.upgrade() {
                select_target_ui(&w, &id);
            }
        });
    }

    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_refresh(move || {
            refresh_with_cache(weak.clone(), api.clone(), drops_cache.clone());
        });
    }

    // Open inline "Add a device" panel on Send page
    {
        let weak = weak.clone();
        state.on_open_devices(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<crate::ComputersState>().invoke_open_add();
                w.set_page("send".into());
                w.invoke_page_changed("send".into());
            }
        });
    }

    // Choose files…
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_choose_files(move || {
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                crate::notifications::show(&weak, "Add a device first", true);
                return;
            }
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache_ref = drops_cache.clone();
            thread::spawn(move || {
                let files = match pick_files_dialog() {
                    Ok(files) => files,
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::notifications::show(&weak2, &err.to_string(), true);
                        });
                        return;
                    }
                };
                if files.is_empty() {
                    return;
                }
                let paths: Vec<String> = files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                let body = serde_json::json!({
                    "device_id": target_id,
                    "files": paths,
                });
                let res: anyhow::Result<serde_json::Value> = api2.post("/api/send", &body);
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        crate::notifications::show(&weak2, &format!("Sending to {target_name}…"), false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache_ref);
                    }
                    Err(err) => crate::notifications::show(&weak2, &format!("Couldn't send this. {err}"), true),
                });
            });
        });
    }

    // Paste & send (clipboard text/link — never logged!)
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_paste_and_send(move || {
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                crate::notifications::show(&weak, "Add a device first", true);
                return;
            }
            let Some(text) = read_clipboard_text() else {
                crate::notifications::show(&weak, "Copy a text or link first", true);
                return;
            };
            if text.is_empty() {
                crate::notifications::show(&weak, "Copy a text or link first", true);
                return;
            }
            send_payload_async(
                weak.clone(),
                api.clone(),
                drops_cache.clone(),
                target_id,
                target_name,
                Vec::new(),
                Some(text),
                false,
            );
        });
    }

    // Quick compose text/link send
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_send_compose(move |text| {
            let text_str = text.to_string();
            if text_str.trim().is_empty() {
                return;
            }
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                crate::notifications::show(&weak, "Add a device first", true);
                return;
            }
            let state = w.global::<SendState>();
            if state.get_compose_sending() {
                return;
            }
            state.set_compose_sending(true);
            send_payload_async(
                weak.clone(),
                api.clone(),
                drops_cache.clone(),
                target_id,
                target_name,
                Vec::new(),
                Some(text_str),
                true,
            );
        });
    }

    // Cancel an outbox item
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_cancel_outgoing(move |id| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            let id = id.to_string();
            thread::spawn(move || {
                let res = api2.post_empty(&format!("/api/outbox/{id}/cancel"));
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(()) => {
                        crate::notifications::show(&weak2, "Sending cancelled", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => crate::notifications::show(&weak2, &format!("Couldn't cancel this. {err}"), true),
                });
            });
        });
    }

    // Received filter & drop actions
    {
        let weak = weak.clone();
        let drops_cache = cached_drops.clone();
        state.on_set_received_filter(move |filter| {
            if let Some(w) = weak.upgrade() {
                w.global::<SendState>().set_received_filter(filter);
                let cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
                apply_received_filter(&w, &cache);
            }
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_save_drop(move |id| {
            save_received(weak.clone(), api.clone(), drops_cache.clone(), id.to_string());
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_open_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/open", id.to_string(), "");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_reveal_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/reveal", id.to_string(), "");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_delete_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/delete", id.to_string(), "Deleted");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_open_received_folder(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> =
                    api2.post("/api/open-received", &serde_json::json!({ "temp": false }));
                if let Err(err) = res {
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::notifications::show(&weak2, &format!("Couldn't open the folder. {err}"), true);
                    });
                }
            });
        });
    }

    refresh_with_cache(weak, api, cached_drops);
}

/// Trigger a refresh of the Send page (called on page switch and periodic poll timer).
pub fn refresh(window: &MainWindow) {
    window.global::<SendState>().invoke_refresh();
}

/// Handle a drop onto the desktop window while the Send page is active.
#[cfg(any(windows, target_os = "linux"))]
pub fn create_drop_sink(window: &MainWindow, api: Api) -> Arc<dyn cloudwind_platform::DropSink> {
    Arc::new(DesktopDropSink {
        window: window.as_weak(),
        api,
    })
}

#[cfg(any(windows, target_os = "linux"))]
struct DesktopDropSink {
    window: Weak<MainWindow>,
    api: Api,
}

#[cfg(any(windows, target_os = "linux"))]
impl cloudwind_platform::DropSink for DesktopDropSink {
    fn on_enter(&self, p: cloudwind_platform::IncomingDrag) {
        #[cfg(target_os = "linux")]
        let label = match describe_offered_drag(&p.formats) {
            Some(label) => label,
            None => return,
        };
        #[cfg(windows)]
        let label = describe_incoming_drag(&p);
        let weak = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                if w.get_page().as_str() == "send" {
                    let s = w.global::<SendState>();
                    s.set_drag_active(true);
                    s.set_drag_label(label.into());
                }
            }
        });
    }

    fn on_over(&self, pos: cloudwind_platform::Point) {
        let weak = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<SendState>().set_drag_y(pos.y as f32 / w.window().scale_factor());
            }
        });
    }

    fn on_leave(&self) {
        let weak = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                let s = w.global::<SendState>();
                s.set_drag_active(false);
                s.set_drag_label(SharedString::new());
            }
        });
    }

    fn on_drop(&self, p: cloudwind_platform::IncomingDrag, _pos: cloudwind_platform::Point) {
        let weak = self.window.clone();
        let api = self.api.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<SendState>();
            s.set_drag_active(false);
            s.set_drag_label(SharedString::new());
            if w.get_page().as_str() != "send" {
                return;
            }
            let target_id = s.get_selected_target_id().to_string();
            let target_name = s.get_selected_target_name().to_string();
            if target_id.is_empty() {
                crate::notifications::show(&weak, "Add a device first", true);
                return;
            }

            let mut files: Vec<String> = p
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            let text = p.url.or(p.text);
            let mut temp_image_path: Option<PathBuf> = None;

            if files.is_empty() && text.is_none() {
                if let Some(img) = p.image {
                    if let Ok(path) = write_temp_png(&img) {
                        files.push(path.display().to_string());
                        temp_image_path = Some(path);
                    }
                }
            }

            if files.is_empty() && text.as_deref().unwrap_or("").is_empty() {
                crate::notifications::show(&weak, "Slipstream can't send this. Try a file, image, link or text", true);
                return;
            }

            let summary = format!("Sending to {target_name}…");

            let weak2 = weak.clone();
            let api2 = api.clone();
            thread::spawn(move || {
                let body = serde_json::json!({
                    "device_id": target_id,
                    "files": files,
                    "text": text,
                });
                let res: anyhow::Result<serde_json::Value> = api2.post("/api/send", &body);
                if let Some(tmp) = temp_image_path {
                    if res.is_ok() {
                        // Staging runs off-thread on the agent; wait briefly until staging finishes
                        // before removing the temporary PNG we wrote for the drag drop.
                        let deadline = std::time::Instant::now() + Duration::from_secs(60);
                        while std::time::Instant::now() < deadline {
                            let still_staging = api2
                                .get::<Vec<OutboxSummary>>("/api/outbox")
                                .map(|items| items.iter().any(|it| it.state == "staging"))
                                .unwrap_or(true);
                            if !still_staging {
                                break;
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                    let _ = std::fs::remove_file(tmp);
                }
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        crate::notifications::show(&weak2, &summary, false);
                        if let Some(w) = weak2.upgrade() {
                            w.global::<SendState>().invoke_refresh();
                        }
                    }
                    Err(err) => crate::notifications::show(&weak2, &format!("Couldn't send this. {err}"), true),
                });
            });
        });
    }
}

/// Before the drop only the names of the formats are known. `None`: nothing we can send.
#[cfg(target_os = "linux")]
fn describe_offered_drag(formats: &[String]) -> Option<&'static str> {
    let has = |name: &str| formats.iter().any(|format| format == name);
    if has("text/x-moz-url") {
        Some("Release to send link")
    } else if has("text/uri-list") {
        Some("Release to send files")
    } else if formats.iter().any(|f| f.starts_with("text/plain") || f.ends_with("STRING")) {
        Some("Release to send text")
    } else if has("image/png") {
        Some("Release to send image")
    } else {
        has("text/html").then_some("Release to send text")
    }
}

#[cfg(windows)]
fn describe_incoming_drag(p: &cloudwind_platform::IncomingDrag) -> String {
    if !p.files.is_empty() {
        let n = p.files.len();
        format!("Release to send {n} file{}", if n == 1 { "" } else { "s" })
    } else if p.url.is_some() {
        "Release to send link".into()
    } else if p.has_image || p.image.is_some() {
        "Release to send image".into()
    } else {
        "Release to send text".into()
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn write_temp_png(img: &cloudwind_platform::Image) -> anyhow::Result<PathBuf> {
    // Only this user can read it, and nobody can know its name before.
    let mut file = tempfile::Builder::new()
        .prefix("cloudwind-drop-")
        .suffix(".png")
        .tempfile()?;
    let w = std::io::BufWriter::new(file.as_file_mut());
    let mut enc = png::Encoder::new(w, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(&img.rgba)?;
    writer.finish()?;
    Ok(file.into_temp_path().keep()?)
}

fn send_payload_async(
    weak: Weak<MainWindow>,
    api: Api,
    drops_cache: Arc<Mutex<CachedDrops>>,
    device_id: String,
    target_name: String,
    files: Vec<String>,
    text: Option<String>,
    compose: bool,
) {
    thread::spawn(move || {
        let body = serde_json::json!({
            "device_id": device_id,
            "files": files,
            "text": text,
        });
        let res: anyhow::Result<serde_json::Value> = api.post("/api/send", &body);
        let _ = slint::invoke_from_event_loop(move || {
            if compose {
                if let Some(w) = weak.upgrade() {
                    finish_compose(&w.global::<SendState>(), res.is_ok());
                }
            }
            match res {
                Ok(_) => {
                    crate::notifications::show(&weak, &format!("Sending to {target_name}…"), false);
                    refresh_with_cache(weak.clone(), api.clone(), drops_cache);
                }
                Err(err) => crate::notifications::show(&weak, &format!("Couldn't send this. {err}"), true),
            }
        });
    });
}

fn finish_compose(state: &SendState, succeeded: bool) {
    state.set_compose_sending(false);
    if succeeded {
        state.set_compose_text(SharedString::new());
    }
}

fn save_received(weak: Weak<MainWindow>, api: Api, cache: Arc<Mutex<CachedDrops>>, id: String) {
    let Some(w) = weak.upgrade() else { return };
    let fallback = {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = cache.received.iter().find(|entry| entry.item.id == id) else { return };
        if entry.item.exported {
            return;
        }
        let fallback = entry.fallback_path.is_some();
        if !cache.saving.insert(id.clone()) {
            return;
        }
        apply_received_filter(&w, &cache);
        fallback
    };
    thread::spawn(move || {
        let backend = HttpBackend::new(api.base());
        let (path, body) = if fallback {
            ("/api/drops/save".to_owned(), serde_json::json!({ "id": id }))
        } else {
            (format!("/api/shelf/items/{id}/save"), serde_json::json!({}))
        };
        let result = backend.post_export(&path, &body);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.saving.remove(&id);
            match result {
                Ok(_) => {
                    if let Some(entry) = cache.received.iter_mut().find(|entry| entry.item.id == id) {
                        entry.item.exported = true;
                    }
                }
                Err(err) => crate::notifications::show(&weak, &format!("Couldn't save this file. {err}"), true),
            }
            apply_received_filter(&w, &cache);
        });
    });
}

fn drop_action(
    weak: Weak<MainWindow>,
    api: Api,
    drops_cache: Arc<Mutex<CachedDrops>>,
    endpoint: &'static str,
    id: String,
    ok_msg: &'static str,
) {
    let shelf_item = drops_cache.lock().unwrap_or_else(|e| e.into_inner()).received
        .iter().any(|entry| entry.item.id == id && entry.fallback_path.is_none());
    thread::spawn(move || {
        let res = if shelf_item {
            let action = endpoint.rsplit('/').next().unwrap();
            api.post_empty(&format!("/api/shelf/items/{id}/{action}"))
        } else {
            api.post::<_, serde_json::Value>(endpoint, &serde_json::json!({ "id": id })).map(|_| ())
        };
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(_) => {
                if !ok_msg.is_empty() {
                    crate::notifications::show(&weak, ok_msg, false);
                }
                refresh_with_cache(weak.clone(), api.clone(), drops_cache);
            }
            Err(err) => crate::notifications::show(&weak, &format!("That didn't work. {err}"), true),
        });
    });
}

fn refresh_with_cache(weak: Weak<MainWindow>, api: Api, drops_cache: Arc<Mutex<CachedDrops>>) {
    {
        let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.refreshing {
            return;
        }
        cache.refreshing = true;
    }
    thread::spawn(move || {
        let result = (|| -> anyhow::Result<SendSnapshot> {
            let devices = api.get("/api/devices")?;
            let peers = api
                .get::<PeersPayload>("/api/peers")
                .map(|p| p.peers)
                .unwrap_or_default();
            let outbox = api.get("/api/outbox")?;
            let drops: DropsPayload = api.get("/api/drops")?;
            let backend = HttpBackend::new(api.base());
            let received = received_items(&backend).unwrap_or_else(|_| {
                drops.quick.into_iter().chain(drops.saved).map(fallback_drop).collect()
            });
            // Keep the newest artwork bounded and retry pending previews on the next poll.
            let recent: Vec<_> = received.iter().filter(|entry| entry.item.has_thumb).take(24).collect();
            let missing = {
                let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.thumbnails.retain(|id, _| recent.iter().any(|entry| &entry.item.id == id));
                recent.into_iter().filter(|entry| !cache.thumbnails.contains_key(&entry.item.id))
                    .collect::<Vec<_>>()
            };
            let thumbnails: Vec<_> = missing.into_iter().filter_map(|entry| {
                let result = match &entry.fallback_path {
                    Some(path) => std::fs::read(path).ok()
                        .and_then(|bytes| library::decode_fit(&bytes, 400, 284, true).ok()),
                    None => library::load_card_thumbnail(&backend, &entry.item.id, 400, 284).ok(),
                };
                result.map(|pixels| (entry.item.id.clone(), pixels))
            }).collect();
            drops_cache.lock().unwrap_or_else(|e| e.into_inner()).thumbnails.extend(thumbnails);
            Ok(SendSnapshot { devices, peers, outbox, now: drops.now, received })
        })();
        let _ = slint::invoke_from_event_loop(move || {
            drops_cache.lock().unwrap_or_else(|e| e.into_inner()).refreshing = false;
            if let Some(w) = weak.upgrade() {
                let state = w.global::<SendState>();
                match result {
                    Ok(snap) => {
                        state.set_load_error("".into());
                        apply_snapshot(&w, snap, &drops_cache);
                    }
                    Err(err) => state.set_load_error(err.to_string().into()),
                }
            }
        });
    });
}

fn build_send_targets(devices: &DevicesPayload, peers: &[PeerRecord]) -> Vec<SendTarget> {
    let mut targets = Vec::new();
    for p in peers {
        if p.id.is_empty()
            || p.state == "account_conflict"
            || !p.kind.as_deref().is_none_or(|k| k == "computer")
        {
            continue;
        }
        let online = p.state == "connected";
        let subtitle = if online { "Online" } else { "Not connected" };
        let name = if p.name.trim().is_empty() {
            "Computer"
        } else {
            p.name.as_str()
        };
        targets.push(SendTarget {
            id: format!("peer:{}", p.id).into(),
            name: name.into(),
            subtitle: subtitle.into(),
            online,
            can_send: true,
        });
    }
    let phone = &devices.phone;
    if !devices.paired_phones.is_empty() {
        for p in &devices.paired_phones {
            let subtitle = if p.online {
                "Online".to_string()
            } else {
                "Not connected".to_string()
            };
            targets.push(SendTarget {
                id: p.id.clone().into(),
                name: p.name.clone().into(),
                subtitle: subtitle.into(),
                online: p.online,
                can_send: true,
            });
        }
        if devices.paired_phones.len() >= 2 {
            let any_online = devices.paired_phones.iter().any(|p| p.online);
            targets.push(SendTarget {
                id: ALL_PHONES_TARGET_ID.into(),
                name: "All phones".into(),
                subtitle: format!("{} phones", devices.paired_phones.len()).into(),
                online: any_online,
                can_send: true,
            });
        }
    } else if phone.can_send {
        let subtitle = if phone.online {
            "Online".to_string()
        } else {
            "Not connected".to_string()
        };
        targets.push(SendTarget {
            id: phone.id.clone().into(),
            name: phone.name.clone().into(),
            subtitle: subtitle.into(),
            online: phone.online,
            can_send: true,
        });
    }
    targets
}

fn apply_snapshot(w: &MainWindow, snap: SendSnapshot, drops_cache: &Arc<Mutex<CachedDrops>>) {
    let s = w.global::<SendState>();
    let targets = build_send_targets(&snap.devices, &snap.peers);
    let has_paired = !targets.is_empty() || snap.devices.phone.paired;
    s.set_phone_paired(has_paired);

    let current_id = s.get_selected_target_id().to_string();
    let chosen_id = if targets.iter().any(|t| t.id.as_str() == current_id && t.can_send) {
        current_id
    } else {
        targets
            .iter()
            .find(|t| t.can_send && t.online)
            .or_else(|| targets.iter().find(|t| t.can_send))
            .map(|t| t.id.to_string())
            .unwrap_or_default()
    };

    // Only devices that can get something, so the picker is there when there is a choice.
    let (names, ids): (Vec<SharedString>, Vec<SharedString>) = targets
        .iter()
        .filter(|t| t.can_send)
        .map(|t| (t.name.clone(), t.id.clone()))
        .unzip();
    s.set_target_at(ids.iter().position(|id| id.as_str() == chosen_id).map_or(-1, |at| at as i32));
    s.set_target_names(crate::computers::rows_in_place(s.get_target_names(), names));
    s.set_target_ids(crate::computers::rows_in_place(s.get_target_ids(), ids));
    s.set_targets(ModelRc::new(VecModel::from(targets)));
    select_target_ui(w, &chosen_id);
    let rows = w.global::<crate::ComputersState>().get_devices();
    let mut devices: Vec<_> = rows.iter().collect();
    set_targets(w, &mut devices);
    for (i, device) in devices.into_iter().enumerate() {
        if rows.row_data(i).as_ref() != Some(&device) {
            rows.set_row_data(i, device);
        }
    }

    // Build the outgoing queue
    let mut outgoing = Vec::new();
    let known_devices = w.global::<crate::ComputersState>().get_devices();
    let phone = &snap.devices.phone;
    let phone_display = if phone.name.is_empty() {
        "Your phone".to_string()
    } else {
        phone.name.clone()
    };
    for item in &snap.outbox {
        let stripped_id = item.device_id.strip_prefix("peer:").unwrap_or(&item.device_id);
        let target_name = snap
            .peers
            .iter()
            .find(|p| p.id == stripped_id)
            .map(|p| p.name.clone())
            .filter(|n| !n.trim().is_empty())
            .or_else(|| {
                known_devices
                    .iter()
                    .find(|d| d.id.as_str() == item.device_id || d.id.as_str() == stripped_id)
                    .map(|d| d.name.to_string())
            })
            .or_else(|| {
                snap.devices
                    .paired_phones
                    .iter()
                    .find(|p| p.id == item.device_id)
                    .map(|p| p.name.clone())
            })
            .unwrap_or_else(|| {
                if item.device_id.starts_with("peer:") {
                    "Device".to_string()
                } else {
                    phone_display.clone()
                }
            });
        let kind_label = match item.kind.as_str() {
            "file" => "FILE",
            "link" => "LINK",
            _ => "TEXT",
        };
        let title = item
            .name
            .clone()
            .unwrap_or_else(|| match item.kind.as_str() {
                "link" => "Link".into(),
                _ => "Text message".into(),
            });
        let failed = item.state == "failed";
        let (status_text, sending, progress) = if failed {
            (item.error.clone().unwrap_or_else(|| "Couldn't send this".into()), false, 0.0)
        } else if item.state == "staging" {
            let frac = item
                .bytes_staged
                .filter(|_| item.size > 0)
                .map(|staged| (staged as f32 / item.size as f32).clamp(0.0, 1.0))
                .unwrap_or(0.05);
            (
                format!("Preparing… {}%", (frac * 100.0).round() as u32),
                true,
                frac,
            )
        } else {
            match item.bytes_served {
                Some(served) if item.size > 0 => {
                    let frac = (served as f32 / item.size as f32).clamp(0.0, 1.0);
                    (
                        format!("Sending · {}%", (frac * 100.0).round() as u32),
                        true,
                        frac,
                    )
                }
                Some(_) => ("Sending…".into(), true, 0.5),
                None => (format!("Waiting for {target_name}"), false, 0.08),
            }
        };
        outgoing.push(OutgoingItemView {
            id: item.id.clone().into(),
            kind_label: kind_label.into(),
            title: title.into(),
            target_name: target_name.into(),
            size_text: fmt_bytes(item.size).into(),
            status_text: status_text.into(),
            sending,
            failed,
            progress,
        });
    }
    s.set_outgoing(crate::computers::rows_in_place(s.get_outgoing(), outgoing));

    // Cache & render received drops
    {
        let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.now = snap.now;
        let mut received = snap.received;
        for entry in &mut received {
            if cache.received.iter().any(|old| old.item.id == entry.item.id && old.item.exported) {
                entry.item.exported = true;
            }
        }
        cache.received = received;
        apply_received_filter(w, &cache);
    }
}

/// Fill in where files for each device go.
pub fn set_targets(w: &MainWindow, devices: &mut [crate::DeviceView]) {
    let targets: Vec<SendTarget> = w.global::<SendState>().get_targets().iter().filter(|t| t.can_send).collect();
    for device in devices {
        let target = targets
            .iter()
            .find(|t| t.id == device.id || t.id.strip_prefix("peer:") == Some(device.id.as_str()))
            .or_else(|| targets.iter().find(|t| t.name == device.name));
        device.target = target.map(|t| t.id.clone()).unwrap_or_default();
    }
}

fn select_target_ui(w: &MainWindow, id: &str) {
    let s = w.global::<SendState>();
    let targets = s.get_targets();
    for i in 0..targets.row_count() {
        if let Some(t) = targets.row_data(i) {
            if t.id.as_str() == id {
                s.set_selected_target_id(t.id.clone());
                s.set_selected_target_name(t.name.clone());
                let hint = if t.online {
                    "Online".to_string()
                } else {
                    format!("Delivers when {} connects", t.name)
                };
                s.set_selected_target_hint(hint.into());
                s.set_has_selected_target(t.can_send);
                return;
            }
        }
    }
    s.set_selected_target_id(SharedString::new());
    s.set_selected_target_name(SharedString::new());
    s.set_selected_target_hint(SharedString::new());
    s.set_has_selected_target(false);
}

fn received_items(backend: &HttpBackend) -> anyhow::Result<Vec<ReceivedEntry>> {
    let mut offset = 0;
    let mut received = Vec::new();
    loop {
        let page: Page = get_json(backend, &format!("/api/shelf/items?tab=quick_send&limit=500&offset={offset}"))?;
        if page.items.is_empty() {
            break;
        }
        offset += page.items.len();
        received.extend(page.items.into_iter().filter(|item| item.source_device != "pc")
            .map(|item| ReceivedEntry { item, fallback_path: None }));
        if offset >= page.total {
            break;
        }
    }
    Ok(received)
}

fn fallback_drop(drop: DropEntry) -> ReceivedEntry {
    let extension = drop.name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    let kind = match extension.as_deref() {
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico") => "image",
        Some("mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi") => "video",
        _ => "file",
    };
    ReceivedEntry {
        item: Summary {
            pending_file: false,
            id: drop.id,
            kind: kind.into(),
            lane: "quick_send".into(),
            created_at: drop.received_at,
            expires_at: drop.expires_at,
            favorite: false,
            multiple_places: false,
            category: None,
            categories: Vec::new(),
            text: drop.name,
            custom_title: None,
            size: drop.size,
            link_title: None,
            link_description: None,
            link_image_kind: None,
            exported: drop.exported,
            has_thumb: kind == "image" && drop.size <= 16 * 1024 * 1024,
            mime: Some("application/octet-stream".into()),
            source_app: None,
            icon_key: None,
            has_icon: false,
            source_device: match drop.source.as_str() {
                "direct" | "cloud" | "" => "Phone",
                "localsend" => "LAN",
                other => other,
            }.into(),
            secret_kind: None,
            secret_label: None,
            secret_concealed: false,
            secret_unlocked: false,
            secret_remaining_secs: None,
        },
        fallback_path: Some(drop.path),
    }
}

fn apply_received_filter(w: &MainWindow, cache: &CachedDrops) {
    let s = w.global::<SendState>();
    let quick = cache.received.iter().filter(|entry| entry.item.expires_at.is_some()).count();
    s.set_quick_count(quick as i32);
    s.set_saved_count((cache.received.len() - quick) as i32);
    let filter = s.get_received_filter();
    let rows: Vec<_> = cache.received.iter().filter_map(|entry| {
        let item = &entry.item;
        let is_quick = item.expires_at.is_some();
        if (filter == "quick" && !is_quick) || (filter == "saved" && is_quick) {
            return None;
        }
        let thumb = cache.thumbnails.get(&item.id).cloned().map(Image::from_rgba8);
        let mut card = library::item_card(item, cache.now, thumb);
        if cache.saving.contains(&item.id) {
            card.save_state = "saving".into();
        }
        Some(ReceivedItemView { card, is_quick })
    }).collect();
    s.set_received(ModelRc::new(VecModel::from(rows)));
}

/// Show a one-line status above the page. Confirmations fade out on their own after a short
/// moment; errors stay until the next action replaces them.


pub fn fmt_bytes(b: u64) -> String {
    if b < 1024 {
        format!("{b} B")
    } else if b < 1_048_576 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else if b < 1_073_741_824 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", b as f64 / 1_073_741_824.0)
    }
}

pub fn fmt_ago(ts: Option<u64>, now: u64) -> String {
    let Some(ts) = ts else {
        return "Never connected".into();
    };
    let s = now.saturating_sub(ts);
    match s {
        0..=59 => "Just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => {
            let d = s / 86400;
            format!("{d} day{} ago", if d == 1 { "" } else { "s" })
        }
    }
}

/// Native Windows multi-file open dialog via `GetOpenFileNameW`.
#[cfg(windows)]
fn pick_files_dialog() -> anyhow::Result<Vec<PathBuf>> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OPENFILENAMEW,
    };

    let mut buf = vec![0u16; 32_768];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = "Choose files to send\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Ok(Vec::new());
    }
    let parts: Vec<OsString> = buf
        .split(|&c| c == 0)
        .take_while(|slice| !slice.is_empty())
        .map(OsString::from_wide)
        .collect();
    Ok(match parts.as_slice() {
        [] => Vec::new(),
        [single] => vec![PathBuf::from(single)],
        [dir, rest @ ..] => {
            let base = PathBuf::from(dir);
            rest.iter().map(|name| base.join(name)).collect()
        }
    })
}

#[cfg(target_os = "macos")]
fn pick_files_dialog() -> anyhow::Result<Vec<PathBuf>> {
    use std::process::{Command, Stdio};
    picker_output(
        Command::new("/usr/bin/osascript")
            .stdin(Stdio::null())
            .args([
                "-e",
                r#"set selected to choose file with prompt "Choose files to send" with multiple selections allowed
set output to ""
repeat with selectedFile in selected
    set output to output & POSIX path of selectedFile & character id 0
end repeat
return output"#,
            ])
            .output(),
        1,
        '\0',
    )
}

#[cfg(target_os = "linux")]
fn pick_files_dialog() -> anyhow::Result<Vec<PathBuf>> {
    use cloudwind_platform::linux::{choose_files, FileDialog};
    choose_files(FileDialog::OpenMany, "Choose files to send")
        .map_err(|_| anyhow::anyhow!("Couldn't open the file window. Drop the files here instead"))
}

#[cfg(target_os = "macos")]
fn picker_output(
    output: std::io::Result<std::process::Output>, cancel_code: i32, separator: char,
) -> anyhow::Result<Vec<PathBuf>> {
    let output = output.map_err(|_| anyhow::anyhow!("Couldn't open the file window. Drop the files here instead"))?;
    if !output.status.success() {
        if output.status.code() == Some(cancel_code) {
            return Ok(Vec::new());
        }
        anyhow::bail!("Couldn't open the file window. Drop the files here instead");
    }
    parse_picker_stdout(&output.stdout, separator)
}

#[cfg(any(target_os = "macos", test))]
fn parse_picker_stdout(stdout: &[u8], separator: char) -> anyhow::Result<Vec<PathBuf>> {
    let paths = String::from_utf8(stdout.to_vec())?;
    Ok(paths
        .trim_end_matches('\n')
        .split(separator)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect())
}

/// Read Unicode text from the Windows clipboard without logging any content.
#[cfg(windows)]
fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalUnlock},
    };
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if handle.is_null() {
            None
        } else {
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                Some(text)
            }
        };
        CloseClipboard();
        result
    }
}

#[cfg(target_os = "macos")]
fn read_clipboard_text() -> Option<String> {
    use std::process::{Command, Stdio};
    let output = Command::new("/usr/bin/pbpaste")
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "linux")]
fn read_clipboard_text() -> Option<String> {
    cloudwind_platform::selection::read_clipboard_now()?.text
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_hint_names_what_is_dragged_before_its_data_is_known() {
        let hint = |formats: &[&str]| {
            let formats: Vec<_> = formats.iter().map(|&format| format.to_owned()).collect();
            describe_offered_drag(&formats)
        };
        let files = ["application/vnd.portal.files", "text/uri-list", "text/plain;charset=utf-8"];
        assert_eq!(hint(&files), Some("Release to send files"));
        assert_eq!(hint(&["text/x-moz-url", "text/uri-list"]), Some("Release to send link"));
        assert_eq!(hint(&["UTF8_STRING", "text/html"]), Some("Release to send text"));
        assert_eq!(hint(&["image/png"]), Some("Release to send image"));
        assert_eq!(hint(&["application/x-strange"]), None);
    }

    #[test]
    fn finish_compose_keeps_draft_on_failure_and_clears_on_success() {
        use std::rc::Rc;
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };

        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let ui = MainWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(820.0, 620.0));
        ui.set_page("send".into());
        let state = ui.global::<SendState>();
        let draft = "First line\nSecond line";
        state.set_compose_text(draft.into());
        state.set_compose_sending(true);
        finish_compose(&state, false);
        assert!(!state.get_compose_sending());
        assert_eq!(state.get_compose_text(), draft);
        state.set_compose_sending(true);
        finish_compose(&state, true);
        assert!(!state.get_compose_sending());
        assert!(state.get_compose_text().is_empty());
    }

    #[test]
    fn formats_bytes_and_age() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.0 KB");
        assert_eq!(fmt_bytes(3 * 1_048_576), "3.0 MB");
        assert_eq!(fmt_ago(None, 1000), "Never connected");
        assert_eq!(fmt_ago(Some(980), 1000), "Just now");
        assert_eq!(fmt_ago(Some(700), 1000), "5 min ago");
    }

    #[test]
    fn parses_nul_and_newline_file_picker_output() {
        let mac = parse_picker_stdout(b"/Users/tester/My File #1.pdf\0/Users/tester/caf\xc3\xa9.png\0\n", '\0').unwrap();
        assert_eq!(
            mac,
            vec![
                PathBuf::from("/Users/tester/My File #1.pdf"),
                PathBuf::from("/Users/tester/café.png"),
            ]
        );
        assert!(parse_picker_stdout(b"\n", '\0').unwrap().is_empty());
    }

    #[test]
    fn send_targets_include_computers_next_to_phones() {
        let devices = DevicesPayload {
            phone: PhonePayload::default(),
            paired_phones: vec![PairedPhoneRecord {
                id: "dev-phone-1".into(),
                name: "Pixel 9".into(),
                online: false,
            }],
        };
        let peers = vec![
            PeerRecord {
                id: "a".repeat(64),
                kind: Some("computer".into()),
                name: "Studio".into(),
                state: "connected".into(),
            },
            PeerRecord {
                id: "b".repeat(64),
                kind: None,
                name: "Work Laptop".into(),
                state: "offline".into(),
            },
            // Phone records in /api/peers should not duplicate paired_phones entries.
            PeerRecord {
                id: "c".repeat(64),
                kind: Some("phone".into()),
                name: "Pixel 9".into(),
                state: "connected".into(),
            },
        ];
        let targets = build_send_targets(&devices, &peers);
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].id.as_str(), format!("peer:{}", "a".repeat(64)));
        assert_eq!(targets[0].name.as_str(), "Studio");
        assert!(targets[0].online);
        assert_eq!(targets[0].subtitle.as_str(), "Online");
        assert_eq!(targets[1].id.as_str(), format!("peer:{}", "b".repeat(64)));
        assert_eq!(targets[1].name.as_str(), "Work Laptop");
        assert!(!targets[1].online);
        assert_eq!(targets[1].subtitle.as_str(), "Not connected");
        assert_eq!(targets[2].id.as_str(), "dev-phone-1");
        assert_eq!(targets[2].name.as_str(), "Pixel 9");
    }
}
