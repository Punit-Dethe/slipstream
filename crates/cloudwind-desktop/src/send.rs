//! Send page controller: two-way transfer (phone outbox, received drops,
//! OLE drag-and-drop, native file picker, and Paste & send).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde::Deserialize;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, ModelRc, SharedString, VecModel, Weak};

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
    remaining_secs: Option<u64>,
}

type Thumbnail = SharedPixelBuffer<Rgba8Pixel>;

struct SendSnapshot {
    devices: DevicesPayload,
    outbox: Vec<OutboxSummary>,
    drops: DropsPayload,
}

#[derive(Default)]
struct CachedDrops {
    now: u64,
    quick: Vec<DropEntry>,
    saved: Vec<DropEntry>,
    thumbnails: HashMap<String, Option<Thumbnail>>,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let cached_drops = Arc::new(Mutex::new(CachedDrops::default()));
    let state = window.global::<SendState>();
    state.set_paste_supported(cfg!(any(windows, target_os = "macos")));
    state.set_rich_drop(cfg!(windows));
    #[cfg(not(windows))]
    {
        let (weak, api, cache) = (weak.clone(), api.clone(), cached_drops.clone());
        state.on_send_file(move |file| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SendState>();
            if !state.get_has_selected_target() {
                set_feedback(&weak, "Pair a phone first", true);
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

    // Open Devices section in Settings
    {
        let weak = weak.clone();
        state.on_open_devices(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<crate::SettingsState>().set_category("Devices".into());
                w.set_page("settings".into());
                w.invoke_page_changed("settings".into());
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
                set_feedback(&weak, "Select a device first", true);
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
                            set_feedback(&weak2, &err.to_string(), true);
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
                        set_feedback(&weak2, &format!("Sending to {target_name}…"), false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache_ref);
                    }
                    Err(err) => set_feedback(&weak2, &format!("Send failed: {err}"), true),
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
                set_feedback(&weak, "Select a device first", true);
                return;
            }
            let Some(text) = read_clipboard_text() else {
                set_feedback(&weak, "Clipboard has no text to send", true);
                return;
            };
            if text.is_empty() {
                set_feedback(&weak, "Clipboard is empty", true);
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
                set_feedback(&weak, "Select a device first", true);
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
                        set_feedback(&weak2, "Transfer cancelled", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => set_feedback(&weak2, &format!("Cancel failed: {err}"), true),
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
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/save", id.to_string(), "Saved permanently to Received folder");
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
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/delete", id.to_string(), "Deleted temporary file");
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
                        set_feedback(&weak2, &format!("Could not open folder: {err}"), true);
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

/// Handle an OLE drop onto the desktop window while the Send page is active.
#[cfg(windows)]
pub fn create_drop_sink(window: &MainWindow, api: Api) -> Arc<dyn cloudwind_platform::DropSink> {
    Arc::new(DesktopDropSink {
        window: window.as_weak(),
        api,
    })
}

#[cfg(windows)]
struct DesktopDropSink {
    window: Weak<MainWindow>,
    api: Api,
}

#[cfg(windows)]
impl cloudwind_platform::DropSink for DesktopDropSink {
    fn on_enter(&self, p: cloudwind_platform::IncomingDrag) {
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

    fn on_over(&self, _pos: cloudwind_platform::Point) {}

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
                set_feedback(&weak, "Select a device before dropping", true);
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
                set_feedback(&weak, "Nothing sendable in that drop", true);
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
                        let deadline = std::time::Instant::now() + Duration::from_secs(5);
                        while std::time::Instant::now() < deadline {
                            let still_staging = api2
                                .get::<Vec<OutboxSummary>>("/api/outbox")
                                .map(|items| items.iter().any(|it| it.state == "staging"))
                                .unwrap_or(false);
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
                        set_feedback(&weak2, &summary, false);
                        if let Some(w) = weak2.upgrade() {
                            w.global::<SendState>().invoke_refresh();
                        }
                    }
                    Err(err) => set_feedback(&weak2, &format!("Send failed: {err}"), true),
                });
            });
        });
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

#[cfg(windows)]
fn write_temp_png(img: &cloudwind_platform::Image) -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = dir.join(format!("cloudwind-drop-{ts}.png"));
    let file = std::fs::File::create(&path)?;
    let w = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(w, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(&img.rgba)?;
    Ok(path)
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
                    let state = w.global::<SendState>();
                    state.set_compose_sending(false);
                    if res.is_ok() {
                        state.set_compose_text(SharedString::new());
                    }
                }
            }
            match res {
                Ok(_) => {
                    set_feedback(&weak, &format!("Sending to {target_name}…"), false);
                    refresh_with_cache(weak.clone(), api.clone(), drops_cache);
                }
                Err(err) => set_feedback(&weak, &format!("Send failed: {err}"), true),
            }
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
    thread::spawn(move || {
        let res: anyhow::Result<serde_json::Value> =
            api.post(endpoint, &serde_json::json!({ "id": id }));
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(_) => {
                if !ok_msg.is_empty() {
                    set_feedback(&weak, ok_msg, false);
                }
                refresh_with_cache(weak.clone(), api.clone(), drops_cache);
            }
            Err(err) => set_feedback(&weak, &format!("Action failed: {err}"), true),
        });
    });
}

fn refresh_with_cache(weak: Weak<MainWindow>, api: Api, drops_cache: Arc<Mutex<CachedDrops>>) {
    thread::spawn(move || {
        let result = (|| -> anyhow::Result<SendSnapshot> {
            let devices = api.get("/api/devices")?;
            let outbox = api.get("/api/outbox")?;
            let drops: DropsPayload = api.get("/api/drops")?;
            // Decode a small number of recent image drops on this worker, once per drop ID.
            let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
            let recent: Vec<_> = drops.quick.iter().chain(&drops.saved)
                .filter(|drop| is_image(&drop.path))
                .take(24)
                .collect();
            cache.thumbnails.retain(|id, _| recent.iter().any(|drop| &drop.id == id));
            for drop in recent {
                cache.thumbnails.entry(drop.id.clone()).or_insert_with(|| {
                    if drop.size > 16 * 1024 * 1024 {
                        return None;
                    }
                    let bytes = std::fs::read(&drop.path).ok()?;
                    crate::library::decode_fit(&bytes, 300, 150, false).ok()
                });
            }
            Ok(SendSnapshot { devices, outbox, drops })
        })();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                let state = w.global::<SendState>();
                match result {
                    Ok(snap) => {
                        state.set_load_error("".into());
                        apply_snapshot(&w, snap, &drops_cache);
                    }
                    Err(err) => state.set_load_error(format!("Could not refresh transfers: {err}").into()),
                }
            }
        });
    });
}

fn apply_snapshot(w: &MainWindow, snap: SendSnapshot, drops_cache: &Arc<Mutex<CachedDrops>>) {
    let s = w.global::<SendState>();
    let has_paired = !snap.devices.paired_phones.is_empty() || snap.devices.phone.paired;
    s.set_phone_paired(has_paired);

    // Build target chips: per paired phone, plus "All paired phones" when 2+ phones are paired.
    // With a single paired phone, this shows the exact same single chip as before.
    let mut targets = Vec::new();
    let phone = &snap.devices.phone;
    if !snap.devices.paired_phones.is_empty() {
        for p in &snap.devices.paired_phones {
            let subtitle = if p.online {
                "Online".to_string()
            } else {
                "Queues offline".to_string()
            };
            targets.push(SendTarget {
                id: p.id.clone().into(),
                name: p.name.clone().into(),
                subtitle: subtitle.into(),
                online: p.online,
                can_send: true,
            });
        }
        if snap.devices.paired_phones.len() >= 2 {
            let any_online = snap.devices.paired_phones.iter().any(|p| p.online);
            targets.push(SendTarget {
                id: ALL_PHONES_TARGET_ID.into(),
                name: "All paired phones".into(),
                subtitle: format!("{} phones", snap.devices.paired_phones.len()).into(),
                online: any_online,
                can_send: true,
            });
        }
    } else if phone.can_send {
        let subtitle = if phone.online {
            "Online".to_string()
        } else {
            "Queues offline".to_string()
        };
        targets.push(SendTarget {
            id: phone.id.clone().into(),
            name: phone.name.clone().into(),
            subtitle: subtitle.into(),
            online: phone.online,
            can_send: true,
        });
    }
    let current_id = s.get_selected_target_id().to_string();
    let chosen_id = if targets.iter().any(|t| t.id.as_str() == current_id && t.can_send) {
        current_id
    } else {
        targets
            .iter()
            .find(|t| t.can_send)
            .map(|t| t.id.to_string())
            .unwrap_or_default()
    };

    s.set_targets(ModelRc::new(VecModel::from(targets)));
    select_target_ui(w, &chosen_id);

    // Build the outgoing queue
    let mut outgoing = Vec::new();
    let phone_display = if phone.name.is_empty() {
        "Your phone".to_string()
    } else {
        phone.name.clone()
    };
    for item in &snap.outbox {
        let target_name = snap
            .devices
            .paired_phones
            .iter()
            .find(|p| p.id == item.device_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| phone_display.clone());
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
        let (status_text, sending, progress) = if item.state == "staging" {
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
                        format!("Downloading to phone · {}%", (frac * 100.0).round() as u32),
                        true,
                        frac,
                    )
                }
                Some(_) => ("Delivering to phone…".into(), true, 0.5),
                None => ("Queued · waiting for phone".into(), false, 0.08),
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
            progress,
        });
    }
    s.set_outgoing(ModelRc::new(VecModel::from(outgoing)));

    // Cache & render received drops
    {
        let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.now = snap.drops.now;
        cache.quick = snap.drops.quick;
        cache.saved = snap.drops.saved;
        apply_received_filter(w, &cache);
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
                    "Online on Wi-Fi".to_string()
                } else {
                    "Delivers when your phone checks in".to_string()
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

fn apply_received_filter(w: &MainWindow, cache: &CachedDrops) {
    let s = w.global::<SendState>();
    s.set_quick_count(cache.quick.len() as i32);
    s.set_saved_count(cache.saved.len() as i32);
    let filter = s.get_received_filter().to_string();
    let mut rows = Vec::new();
    if filter == "all" || filter == "quick" {
        for item in &cache.quick {
            rows.push(drop_to_row(item, true, &cache));
        }
    }
    if filter == "all" || filter == "saved" {
        for item in &cache.saved {
            rows.push(drop_to_row(item, false, &cache));
        }
    }
    s.set_received(ModelRc::new(VecModel::from(rows)));
}

fn is_image(path: &std::path::Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
        matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico")
    )
}

fn drop_to_row(item: &DropEntry, is_quick: bool, cache: &CachedDrops) -> ReceivedItemView {
    let source_label = match item.source.as_str() {
        "direct" => "Direct Wi-Fi",
        "cloud" => "Cloud inbox",
        "localsend" => "LAN",
        other => other,
    };
    let expiry_text = item
        .remaining_secs
        .map(fmt_remaining)
        .unwrap_or_else(|| "Temporary".into());
    let thumb = cache.thumbnails.get(&item.id).and_then(|image| image.clone());
    ReceivedItemView {
        id: item.id.clone().into(),
        name: item.name.clone().into(),
        size_text: fmt_bytes(item.size).into(),
        source_label: source_label.into(),
        is_quick,
        expiry_text: expiry_text.into(),
        age_text: fmt_ago(Some(item.received_at), cache.now).into(),
        file_ext: std::path::Path::new(&item.name).extension().and_then(|ext| ext.to_str())
            .unwrap_or("File").to_ascii_uppercase().into(),
        has_thumb: thumb.is_some(),
        thumb: thumb.map(Image::from_rgba8).unwrap_or_default(),
    }
}

/// Show a one-line status above the page. Confirmations fade out on their own after a short
/// moment; errors stay until the next action replaces them.
fn set_feedback(weak: &Weak<MainWindow>, msg: &str, is_error: bool) {
    if let Some(w) = weak.upgrade() {
        let s = w.global::<SendState>();
        let msg: SharedString = msg.into();
        s.set_feedback(msg.clone());
        s.set_feedback_error(is_error);
        if !is_error && !msg.is_empty() {
            let weak = weak.clone();
            slint::Timer::single_shot(FEEDBACK_LINGER, move || {
                if let Some(w) = weak.upgrade() {
                    let s = w.global::<SendState>();
                    if s.get_feedback() == msg && !s.get_feedback_error() {
                        s.set_feedback(SharedString::new());
                    }
                }
            });
        }
    }
}

const FEEDBACK_LINGER: Duration = Duration::from_millis(2500);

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

pub fn fmt_remaining(secs: u64) -> String {
    if secs == 0 {
        return "Expiring".into();
    }
    if secs < 60 {
        return "<1m left".into();
    }
    if secs < 3600 {
        return format!("{}m left", secs / 60);
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h < 24 {
        if m > 0 && h < 6 {
            format!("{h}h {m}m left")
        } else {
            format!("{h}h left")
        }
    } else {
        let d = h / 24;
        let rh = h % 24;
        if rh > 0 {
            format!("{d}d {rh}h left")
        } else {
            format!("{d}d left")
        }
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
    picker_output(std::process::Command::new("/usr/bin/osascript")
        .args(["-e", r#"set selected to choose file with multiple selections allowed
set output to ""
repeat with selectedFile in selected
    set output to output & POSIX path of selectedFile & character id 0
end repeat
return output"#])
        .output(), 1, '\0')
}

#[cfg(target_os = "linux")]
fn pick_files_dialog() -> anyhow::Result<Vec<PathBuf>> {
    let output = std::process::Command::new("zenity")
        .args(["--file-selection", "--multiple", "--separator=\n"])
        .output();
    if output.as_ref().is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
        return picker_output(std::process::Command::new("kdialog")
            .args(["--getopenfilename", ".", "--multiple", "--separate-output"])
            .output(), 1, '\n');
    }
    picker_output(output, 1, '\n')
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn picker_output(
    output: std::io::Result<std::process::Output>, cancel_code: i32, separator: char,
) -> anyhow::Result<Vec<PathBuf>> {
    let output = output.map_err(|_| anyhow::anyhow!("Could not open a file picker. You can drop files into Send."))?;
    if !output.status.success() {
        if output.status.code() == Some(cancel_code) {
            return Ok(Vec::new());
        }
        anyhow::bail!("Could not open a file picker. You can drop files into Send.");
    }
    let paths = String::from_utf8(output.stdout)?;
    Ok(paths.trim_end_matches('\n').split(separator)
        .filter(|path| !path.is_empty()).map(PathBuf::from).collect())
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
    let output = std::process::Command::new("/usr/bin/pbpaste").output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_remaining_cleanly() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.0 KB");
        assert_eq!(fmt_bytes(3 * 1_048_576), "3.0 MB");
        assert_eq!(fmt_remaining(0), "Expiring");
        assert_eq!(fmt_remaining(45), "<1m left");
        assert_eq!(fmt_remaining(90 * 60), "1h 30m left");
        assert_eq!(fmt_remaining(26 * 3600), "1d 2h left");
        assert_eq!(fmt_ago(None, 1000), "Never connected");
        assert_eq!(fmt_ago(Some(980), 1000), "Just now");
        assert_eq!(fmt_ago(Some(700), 1000), "5 min ago");
    }
}
