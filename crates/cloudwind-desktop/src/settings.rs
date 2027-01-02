//! Settings page controller: Shelf, Clipboard, Folders, Startup, and the
//! session activity log. The desktop app is the only Cloudwind UI (the web dashboard is retired).

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, SharedString, Weak};

use crate::{
    api::Api, computers::rows_in_place, send::fmt_ago, ActivityView, MainWindow, SettingsState,
    ShortcutRowView,
};

/// Rows shown in the Recent activity list.
const ACTIVITY_ROWS: usize = 8;

/// Wayland portal capture slots (matches the agent).
const PORTAL_SLOTS: usize = 3;

#[derive(Deserialize, Default, Clone)]
struct SettingsPayload {
    firewall_warning: Option<String>,
    #[serde(default)]
    start_on_login: bool,
    #[serde(default)]
    receive_dir: String,
    #[serde(default)]
    quick_send_ttl_secs: u64,
    #[serde(default)]
    lan_port: u16,
    #[serde(default)]
    ui_port: u16,
    #[serde(default)]
    config_path: String,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    exe_path: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    shelf: Option<ShelfPayload>,
    #[serde(default)]
    shelf_allowed_edges: Option<Vec<String>>,
    #[serde(default)]
    accessibility_granted: Option<bool>,
    #[serde(default)]
    shelf_collections: Vec<CollectionPayload>,
    #[serde(default)]
    shortcut_focus: Option<String>,
    #[serde(default)]
    default_excluded_apps: Vec<String>,
}

#[derive(Deserialize, Default, Clone)]
struct CollectionPayload {
    id: String,
    name: String,
}

/// One collection's global shortcuts and capture visibility (absent = not set).
#[derive(Deserialize, Serialize, Default, Clone, Debug, PartialEq)]
struct CollectionKeys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screenshot: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep_out_of_all: bool,
}

#[derive(Deserialize, Default, Clone)]
struct ShelfPayload {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    hotkey: String,
    #[serde(default)]
    hot_zone_enabled: bool,
    #[serde(default)]
    position: String,
    #[serde(default)]
    hover_open_enabled: bool,
    #[serde(default)]
    hover_open_delay_ms: u32,
    #[serde(default)]
    auto_reveal: bool,
    #[serde(default)]
    clipboard_capture: bool,
    #[serde(default = "default_true")]
    keep_grain_out_of_all: bool,
    #[serde(default)]
    link_preview_opt_in: bool,
    #[serde(default)]
    card_size: String,
    #[serde(default)]
    style: Option<String>,
    #[serde(default)]
    appearance: Option<String>,
    #[serde(default)]
    shelf_size: Option<String>,
    #[serde(default)]
    shelf_breadth: Option<u8>,
    #[serde(default)]
    card_text_size_delta: i16,
    #[serde(default = "default_card_text_weight")]
    card_text_weight: u16,
    #[serde(default = "default_card_tone")]
    card_tone: u8,
    #[serde(default)]
    shelf_bg_tone: u8,
    // Configs and agents from before the setting existed mean "on".
    #[serde(default = "default_true")]
    show_previews: bool,
    #[serde(default = "default_true")]
    show_card_details: bool,
    #[serde(default)]
    retention: RetentionPayload,
    #[serde(default)]
    open_all_hotkey: String,
    #[serde(default)]
    open_drop_hotkey: String,
    #[serde(default)]
    capture_hotkey: String,
    #[serde(default)]
    screenshot_hotkey: String,
    #[serde(default)]
    paste_stack_hotkey: String,
    #[serde(default)]
    paste_plain_hotkey: String,
    #[serde(default)]
    paste_primary_hotkey: String,
    #[serde(default)]
    paste_latest_local_hotkey: String,
    #[serde(default)]
    paste_latest_remote_hotkey: String,
    #[serde(default)]
    collection_shortcuts: BTreeMap<String, CollectionKeys>,
    #[serde(default)]
    portal_capture_slots: Vec<String>,
    #[serde(default = "default_true")]
    detect_secrets: bool,
    #[serde(default = "default_true")]
    require_auth_for_secrets: bool,
    #[serde(default)]
    excluded_apps: Vec<String>,
}

#[derive(Deserialize, Default, Clone)]
struct RetentionPayload {
    #[serde(default)]
    clipboard_max_items: usize,
    #[serde(default)]
    clipboard_max_age_secs: u64,
}

#[derive(Deserialize, Default)]
struct StatusPayload {
    #[serde(default)]
    cert_fingerprint: String,
    #[serde(default)]
    now: u64,
    #[serde(default)]
    recent: Vec<ActivityPayload>,
    #[serde(default)]
    shelf_health: Option<ShelfHealthPayload>,
}

#[derive(Deserialize, Default)]
struct ActivityPayload {
    #[serde(default)]
    at: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize, Default)]
struct ShelfHealthPayload {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    recovered_backup: Option<String>,
}

impl ShelfHealthPayload {
    fn is_ok(&self) -> bool {
        self.kind.is_empty() || self.kind == "ok"
    }

    fn banner_text(&self) -> Option<String> {
        if !self.is_ok() {
            return Some(
                self.message
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Perch can't open your library right now.".to_owned()),
            );
        }
        if let Some(backup) = &self.recovered_backup {
            return Some(self.message.clone().unwrap_or_else(|| {
                format!(
                    "Your library was damaged, so Perch started a new one. The old one is kept as {backup}, and your own files were not touched."
                )
            }));
        }
        None
    }
}

pub fn configure_platform(window: &MainWindow) {
    let state = window.global::<SettingsState>();
    #[cfg(target_os = "linux")]
    let (wayland, wayland_session) = (
        cloudwind_platform::linux::wayland_windows(),
        // On GNOME Slipstream keeps the shortcuts in GNOME's settings by itself.
        cloudwind_platform::linux::wayland_session()
            && !cloudwind_platform::linux::gnome_desktop(),
    );
    #[cfg(not(target_os = "linux"))]
    let (wayland, wayland_session) = (false, false);
    state.set_is_macos(cfg!(target_os = "macos"));
    state.set_is_linux(cfg!(target_os = "linux"));
    state.set_supports_install(cfg!(windows));
    state.set_supports_drag_zone(cfg!(windows) || (cfg!(target_os = "linux") && !wayland));
    state.set_supports_hover(!wayland);
    state.set_paste_permission(cfg!(target_os = "macos"));
    state.set_compositor_shortcuts(wayland_session);
    window
        .global::<crate::SendState>()
        .set_is_macos(cfg!(target_os = "macos"));
}

pub fn attach(window: &MainWindow, api: Api) {
    configure_platform(window);
    let weak = window.as_weak();
    window
        .global::<crate::PathDisplay>()
        .on_middle_elide(|path, max_chars| {
            middle_elide_path(&path, max_chars.max(0) as usize).into()
        });
    let s = window.global::<SettingsState>();
    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        s.on_refresh(move || fetch_all(weak.clone(), api.clone()));
    }

    // Shelf switches & inputs
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_enabled(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "enabled": v } }),
                "Shelf setting saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_recording(move |active| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            let prev = state.get_recording();
            state.set_recording(active);
            if prev != active {
                suspend_shortcuts(api.clone(), active);
            }
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_hotkey(move |hotkey| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            state.set_saving_shortcut(true);
            let (weak, api) = (weak.clone(), api.clone());
            thread::spawn(move || {
                let res: anyhow::Result<SettingsPayload> = api.post(
                    "/api/settings",
                    &serde_json::json!({ "shelf": { "hotkey": hotkey.as_str() } }),
                );
                let _: anyhow::Result<serde_json::Value> = api.post(
                    "/api/shelf/shortcuts/suspend",
                    &serde_json::json!({ "suspended": false }),
                );
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    let state = w.global::<SettingsState>();
                    state.set_saving_shortcut(false);
                    match res {
                        Ok(snap) => {
                            apply_settings(&w, snap);
                            crate::notifications::show(&weak, "Shortcut saved", false);
                        }
                        Err(err) => crate::notifications::show(&weak, err.to_string(), true),
                    }
                });
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_hot_zone_enabled(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "hot_zone_enabled": v } }),
                "Saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_position(move |edge| {
            if setup_change(&weak, &api, SetupChoice::Position(edge.to_string())) { return; }
            let edge = edge.to_string();
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>()
                    .set_shelf_position(edge.as_str().into());
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "position": edge } }),
                "Shelf position updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_style(move |style| {
            if setup_change(&weak, &api, SetupChoice::Style(normalize_shelf_style(&style))) { return; }
            let style = normalize_shelf_style(&style).to_owned();
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>()
                    .set_shelf_style(style.as_str().into());
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "style": style } }),
                "Shelf style updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_appearance(move |appearance| {
            if setup_change(&weak, &api, SetupChoice::Appearance(normalize_shelf_appearance(&appearance))) { return; }
            let appearance = normalize_shelf_appearance(&appearance).to_owned();
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>()
                    .set_shelf_appearance(appearance.as_str().into());
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "appearance": appearance } }),
                "Shelf theme updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_size(move |size| {
            let size = normalize_shelf_size(&size).to_owned();
            let breadth = shelf_size_default_breadth(&size);
            if let Some(w) = weak.upgrade() {
                let g = w.global::<SettingsState>();
                g.set_shelf_size(size.as_str().into());
                g.set_shelf_breadth(breadth as i32);
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "shelf_size": size } }),
                "Shelf size updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_breadth(move |breadth| {
            let clamped = breadth.clamp(0, 100) as u8;
            if setup_change(&weak, &api, SetupChoice::Breadth(clamped)) { return; }
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>()
                    .set_shelf_breadth(clamped as i32);
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "shelf_breadth": clamped } }),
                "Shelf size updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_card_text_size(move |delta| {
            let clamped = delta.clamp(-10, 10) as i16;
            if let Some(w) = weak.upgrade() {
                let g = w.global::<SettingsState>();
                g.set_card_text_size_delta(clamped as i32);
                let size = g.get_card_size().to_string();
                let weight = g.get_card_text_weight().clamp(300, 500) as u16;
                update_typography_readouts(&g, &size, clamped, weight);
            }
            patch_quiet(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "card_text_size_delta": clamped } }),
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_card_text_weight(move |weight| {
            let clamped = weight.clamp(300, 500) as u16;
            if let Some(w) = weak.upgrade() {
                let g = w.global::<SettingsState>();
                g.set_card_text_weight(clamped as i32);
                let size = g.get_card_size().to_string();
                let delta = g.get_card_text_size_delta().clamp(-10, 10) as i16;
                update_typography_readouts(&g, &size, delta, clamped);
            }
            patch_quiet(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "card_text_weight": clamped } }),
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_card_tone(move |tone| {
            let clamped = tone.clamp(0, 3) as u8;
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>().set_card_tone(clamped as i32);
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "card_tone": clamped } }),
                "Card surface updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_bg_tone(move |tone| {
            let clamped = tone.clamp(0, 3) as u8;
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>()
                    .set_shelf_bg_tone(clamped as i32);
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "shelf_bg_tone": clamped } }),
                "Shelf background updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_keep_shelf_open(move |enabled| {
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>().set_keep_shelf_open(enabled);
            }
            let (weak, api) = (weak.clone(), api.clone());
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api.post(
                    "/api/shelf/keep-open",
                    &serde_json::json!({ "enabled": enabled }),
                );
                if let Err(err) = res {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.global::<SettingsState>().set_keep_shelf_open(false);
                        }
                        crate::notifications::show(&weak, &format!("{err}"), true);
                    });
                }
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_hover_open_enabled(move |v| {
            if setup_change(&weak, &api, SetupChoice::Hover(v)) { return; }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "hover_open_enabled": v } }),
                "Hover-open setting saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_hover_delay(move |ms| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "hover_open_delay_ms": ms } }),
                "Hover delay updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_auto_reveal(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "auto_reveal": v } }),
                "Auto-reveal updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_card_size(move |size| {
            let size = size.to_string();
            set_card_size_now(&weak, &size);
            if let Some(w) = weak.upgrade() {
                let g = w.global::<SettingsState>();
                let delta = g.get_card_text_size_delta().clamp(-10, 10) as i16;
                let weight = g.get_card_text_weight().clamp(300, 500) as u16;
                update_typography_readouts(&g, &size, delta, weight);
            }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "card_size": size } }),
                "Card size updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_show_previews(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "show_previews": v } }),
                "Card previews updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_show_card_details(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "show_card_details": v } }),
                "Card details updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_link_previews(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "link_preview_opt_in": v } }),
                "Link previews updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_keep_grain_out_of_all(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "keep_grain_out_of_all": v } }),
                "Grain visibility updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_clipboard_capture(move |v| {
            if setup_change(&weak, &api, SetupChoice::Capture(v)) { return; }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "clipboard_capture": v } }),
                "Clipboard capture updated",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_clipboard_retention(move |items_raw, days_raw| {
            let Ok(items) = items_raw.trim().parse::<usize>() else {
                crate::notifications::show(&weak, "Enter a valid number of items", true);
                return;
            };
            let Ok(days) = days_raw.trim().parse::<f64>() else {
                crate::notifications::show(&weak, "Enter a valid number of days", true);
                return;
            };
            if items < 1 {
                crate::notifications::show(&weak, "History must keep at least 1 item", true);
                return;
            }
            if !days.is_finite() || days < 1.0 {
                crate::notifications::show(
                    &weak,
                    "History must keep items for at least 1 day",
                    true,
                );
                return;
            }
            let secs = (days * 86_400.0).round() as u64;
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({
                    "shelf": {
                        "retention": {
                            "clipboard_max_items": items,
                            "clipboard_max_age_secs": secs,
                        }
                    }
                }),
                "History limits saved",
            );
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_detect_secrets(move |v| {
            if setup_change(&weak, &api, SetupChoice::Secrets(v)) { return; }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "detect_secrets": v } }),
                "Saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_require_auth_for_secrets(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "require_auth_for_secrets": v } }),
                "Saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_add_excluded_app(move |raw| {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            let mut list: Vec<String> = state
                .get_excluded_apps()
                .iter()
                .map(|s| s.to_string())
                .collect();
            if list
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
            {
                state.set_new_excluded_app(SharedString::new());
                crate::notifications::show(&weak, "App is already excluded", false);
                return;
            }
            list.push(trimmed);
            state.set_new_excluded_app(SharedString::new());
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "excluded_apps": list } }),
                "Excluded app added",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_remove_excluded_app(move |app| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            let target = app.as_str();
            let list: Vec<String> = state
                .get_excluded_apps()
                .iter()
                .map(|s| s.to_string())
                .filter(|existing| !existing.eq_ignore_ascii_case(target))
                .collect();
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "excluded_apps": list } }),
                "Excluded app removed",
            );
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_shortcut(move |target, spec| {
            let target_str = target.to_string();
            let spec_str = spec.to_string();
            if let Some(owner) =
                SHORTCUTS.with_borrow(|cache| find_shortcut_conflict(cache, &target_str, &spec_str))
            {
                suspend_shortcuts(api.clone(), false);
                crate::notifications::show(
                    &weak,
                    format!("{} is already used by {owner}", shortcut_label(&spec_str)),
                    true,
                );
                return;
            }
            if target_str == "open" {
                if let Some(w) = weak.upgrade() {
                    w.global::<SettingsState>().invoke_save_hotkey(spec);
                }
                return;
            }
            save_shortcut(weak.clone(), api.clone(), target_str, spec_str);
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_clear_shortcut(move |target| {
            save_shortcut(weak.clone(), api.clone(), target.to_string(), String::new());
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_collection_keep_out_of_all(move |id, keep_out| {
            let body = SHORTCUTS
                .with_borrow(|cache| collection_keep_out_patch(&cache.keys, id.as_str(), keep_out));
            patch(
                weak.clone(),
                api.clone(),
                body,
                "Saved",
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_portal_slot(move |slot, choice| {
            let Some(slots) = SHORTCUTS.with_borrow(|cache| {
                let slot = usize::try_from(slot)
                    .ok()
                    .filter(|slot| *slot < PORTAL_SLOTS)?;
                let mut slots = cache.slots.clone();
                slots.resize(PORTAL_SLOTS, String::new());
                slots[slot] = usize::try_from(choice)
                    .ok()
                    .and_then(|choice| choice.checked_sub(1))
                    .and_then(|at| cache.collections.get(at))
                    .map(|c| c.id.clone())
                    .unwrap_or_default();
                Some(slots)
            }) else {
                return;
            };
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "shelf": { "portal_capture_slots": slots } }),
                "Saved",
            );
        });
    }

    // Folders & Quick Send
    {
        let (weak, api) = (weak.clone(), api.clone());
        let picking = Arc::new(AtomicBool::new(false));
        s.on_choose_receive_dir(move || {
            let Some(w) = weak.upgrade() else { return };
            if picking.swap(true, Ordering::Relaxed) {
                return;
            }
            let start = w.global::<SettingsState>().get_receive_dir().to_string();
            let (weak, api, picking) = (weak.clone(), api.clone(), picking.clone());
            thread::spawn(move || {
                let chosen = crate::copy_dialog::folder(&start);
                picking.store(false, Ordering::Relaxed);
                match chosen {
                    Ok(Some(dir)) => patch(
                        weak,
                        api,
                        serde_json::json!({ "receive_dir": dir.to_string_lossy() }),
                        "Received folder updated",
                    ),
                    Ok(None) => {}
                    Err(err) => {
                        let _ = weak.upgrade_in_event_loop(move |w| {
                            crate::notifications::show(&w.as_weak(), err.to_string(), true);
                        });
                    }
                }
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_open_receive_dir(move || {
            post_open(
                weak.clone(),
                api.clone(),
                "/api/open-received",
                Some(serde_json::json!({ "temp": false })),
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_quick_send_ttl(move |secs| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "quick_send_ttl_secs": secs as u64 }),
                "Quick Send expiry updated",
            );
        });
    }

    // Startup & system
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_start_on_login(move |v| {
            if setup_change(&weak, &api, SetupChoice::Login(v)) { return; }
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "start_on_login": v }),
                if v {
                    "Launch at login enabled"
                } else {
                    "Launch at login disabled"
                },
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_install_app(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<SettingsPayload> =
                    api2.post("/api/install", &serde_json::json!({}));
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(snap) => {
                        let warning = snap.firewall_warning.clone();
                        if let Some(w) = weak2.upgrade() {
                            apply_settings(&w, snap);
                        }
                        match warning {
                            Some(message) => crate::notifications::show(&weak2, &message, true),
                            None => crate::notifications::show(
                                &weak2,
                                "Perch is installed",
                                false,
                            ),
                        }
                    }
                    Err(err) => {
                        crate::notifications::show(&weak2, &format!("Couldn't install Perch. {err}"), true)
                    }
                });
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_ui_port(move |raw| match raw.trim().parse::<u16>() {
            Ok(port) => patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "ui_port": port }),
                "Saved. It applies after the next start",
            ),
            Err(_) => {
                crate::notifications::show(&weak, "Enter a port between 1024 and 65535", true)
            }
        });
    }
    {
        s.on_open_accessibility_settings(move || {
            #[cfg(target_os = "macos")]
            {
                let _ = thread::Builder::new()
                    .name("open-accessibility".into())
                    .stack_size(128 * 1024)
                    .spawn(|| {
                        use std::process::{Command, Stdio};
                        if let Ok(mut child) = Command::new("/usr/bin/open")
                            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            let _ = child.wait();
                        }
                    });
            }
        });
    }
}

pub fn refresh(window: &MainWindow) {
    window.global::<SettingsState>().invoke_refresh();
}

pub fn setup_entering(window: &MainWindow) {
    if SETUP_PENDING.with_borrow(VecDeque::is_empty) {
        SETUP_REVISION.set(SETUP_REVISION.get().wrapping_add(1));
        window.global::<SettingsState>().set_settings_loaded(false);
        SETUP_BASE.with_borrow_mut(|base| *base = None);
    }
}

pub fn setup_left() {
    if SETUP_PENDING.with_borrow(VecDeque::is_empty) {
        SETUP_BASE.with_borrow_mut(|base| *base = None);
    }
}

/// The window can close immediately. Let the agent finish any choices already made.
pub fn finish() {
    SETUP_WRITES.with(crate::setup::Serial::finish);
}

pub fn refresh_activity(window: &MainWindow, api: Api) {
    let state = window.global::<SettingsState>();
    if state.get_category() != "About" || !state.get_advanced_open() {
        return;
    }
    let weak = window.as_weak();
    thread::spawn(move || {
        if let Ok(status) = api.get("/api/status") {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    apply_status(&w, status);
                }
            });
        }
    });
}

fn shortcut_label(raw: &str) -> String {
    let Ok(spec) = cloudwind_platform::parse_hotkey(raw) else {
        return raw.into();
    };
    if !cfg!(target_os = "macos") {
        return spec.to_string();
    }
    let m = spec.modifiers;
    let mut label = String::new();
    for (on, glyph) in [(m.win, '⌘'), (m.alt, '⌥'), (m.ctrl, '⌃'), (m.shift, '⇧')] {
        if on {
            label.push(glyph);
        }
    }
    label.push_str(&spec.key);
    label
}

pub fn handle_shortcut_event(
    window: &MainWindow,
    event: &slint::winit_030::winit::event::WindowEvent,
    modifiers: &mut slint::winit_030::winit::keyboard::ModifiersState,
) -> bool {
    use slint::winit_030::winit::{
        event::{ElementState, WindowEvent},
        keyboard::{Key, NamedKey},
        platform::modifier_supplement::KeyEventExtModifierSupplement,
    };

    let state = window.global::<SettingsState>();
    match event {
        WindowEvent::ModifiersChanged(current) => *modifiers = current.state(),
        WindowEvent::Focused(false) => {
            if state.get_recording() {
                state.invoke_set_recording(false);
            }
        }
        WindowEvent::KeyboardInput { event, .. }
            if state.get_recording() && ["settings", crate::welcome::PAGE].contains(&window.get_page().as_str()) =>
        {
            if event.state == ElementState::Pressed && !event.repeat {
                let key = event.key_without_modifiers();
                match key {
                    Key::Named(NamedKey::Escape) => state.invoke_set_recording(false),
                    Key::Named(
                        NamedKey::Control
                        | NamedKey::Shift
                        | NamedKey::Alt
                        | NamedKey::AltGraph
                        | NamedKey::Super
                        | NamedKey::Meta,
                    ) => {}
                    _ => match recorded_spec(&key, *modifiers) {
                        Ok(spec) => {
                            state.set_recording(false);
                            state.invoke_save_shortcut(state.get_recording_target(), spec.into());
                        }
                        Err(message) => {
                            crate::notifications::show(&window.as_weak(), message, true)
                        }
                    },
                }
            }
            return true;
        }
        _ => {}
    }
    false
}

fn recorded_spec(
    key: &slint::winit_030::winit::keyboard::Key,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> Result<String, &'static str> {
    use slint::winit_030::winit::keyboard::{Key, NamedKey};

    if modifiers.is_empty() {
        return Err("Hold a modifier and press another key.");
    }
    let key = match key {
        Key::Named(NamedKey::Space) => "Space".into(),
        Key::Named(NamedKey::ArrowUp) => "Up".into(),
        Key::Named(NamedKey::ArrowDown) => "Down".into(),
        Key::Named(NamedKey::ArrowLeft) => "Left".into(),
        Key::Named(NamedKey::ArrowRight) => "Right".into(),
        Key::Named(key) => format!("{key:?}"),
        Key::Character(key) => match key.as_str() {
            "`" => "Backquote",
            "-" => "Minus",
            "=" => "Equal",
            "," => "Comma",
            "." => "Period",
            "/" => "Slash",
            ";" => "Semicolon",
            "'" => "Quote",
            "[" => "BracketLeft",
            "]" => "BracketRight",
            "\\" => "Backslash",
            other => other,
        }
        .to_owned(),
        _ => return Err("That key cannot be used in a shortcut."),
    };
    let mut raw = String::new();
    for (on, name) in [
        (modifiers.control_key(), "Ctrl+"),
        (modifiers.alt_key(), "Alt+"),
        (modifiers.shift_key(), "Shift+"),
        (modifiers.super_key(), "Win+"),
    ] {
        if on {
            raw.push_str(name);
        }
    }
    raw.push_str(&key);
    cloudwind_platform::parse_hotkey(&raw)
        .map(|spec| spec.to_string())
        .map_err(|_| "That key cannot be used in a shortcut.")
}

enum SetupChoice {
    Position(String),
    Style(&'static str),
    Appearance(&'static str),
    Breadth(u8),
    Hover(bool),
    Capture(bool),
    Secrets(bool),
    Login(bool),
}

impl SetupChoice {
    fn supported(&self, s: &SettingsState<'_>) -> bool {
        if matches!(self, Self::Login(_)) {
            return true;
        }
        s.get_shelf_available() && match self {
            Self::Position(edge) => match edge.as_str() {
                "top" => s.get_shelf_allow_top(),
                "bottom" => s.get_shelf_allow_bottom(),
                "left" => s.get_shelf_allow_left(),
                "right" => s.get_shelf_allow_right(),
                _ => false,
            },
            Self::Hover(_) => s.get_supports_hover(),
            _ => true,
        }
    }

    fn body(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Position(v) => json!({"shelf": {"position": v}}),
            Self::Style(v) => json!({"shelf": {"style": v}}),
            Self::Appearance(v) => json!({"shelf": {"appearance": v}}),
            Self::Breadth(v) => json!({"shelf": {"shelf_breadth": v}}),
            Self::Hover(v) => json!({"shelf": {"hover_open_enabled": v}}),
            Self::Capture(v) => json!({"shelf": {"clipboard_capture": v}}),
            Self::Secrets(v) => json!({"shelf": {"detect_secrets": v}}),
            Self::Login(v) => json!({"start_on_login": v}),
        }
    }

    fn show(&self, s: &SettingsState<'_>) {
        match self {
            Self::Position(v) => s.set_shelf_position(v.as_str().into()),
            Self::Style(v) => s.set_shelf_style((*v).into()),
            Self::Appearance(v) => s.set_shelf_appearance((*v).into()),
            Self::Breadth(v) => s.set_shelf_breadth(i32::from(*v)),
            Self::Hover(v) => s.set_hover_open_enabled(*v),
            Self::Capture(v) => s.set_clipboard_capture(*v),
            Self::Secrets(v) => s.set_detect_secrets(*v),
            Self::Login(v) => s.set_start_on_login(*v),
        }
    }
}

thread_local! {
    static SETUP_BASE: RefCell<Option<SettingsPayload>> = const { RefCell::new(None) };
    static SETUP_PENDING: RefCell<VecDeque<SetupChoice>> = const { RefCell::new(VecDeque::new()) };
    static SETUP_WRITES: crate::setup::Serial = Default::default();
    static SETUP_REVISION: Cell<u64> = const { Cell::new(0) };
    static SETUP_READING: Cell<bool> = const { Cell::new(false) };
}

fn setup_change(weak: &Weak<MainWindow>, api: &Api, choice: SetupChoice) -> bool {
    let Some(w) = weak.upgrade() else { return false };
    if w.get_page() != crate::welcome::PAGE {
        return false;
    }
    let s = w.global::<SettingsState>();
    if !s.get_settings_loaded() || w.get_agent_offline() || !choice.supported(&s) {
        return true;
    }
    SETUP_REVISION.set(SETUP_REVISION.get().wrapping_add(1));
    choice.show(&s);
    let body = choice.body();
    SETUP_PENDING.with_borrow_mut(|pending| pending.push_back(choice));
    let weak = weak.clone();
    let api = api.clone();
    SETUP_WRITES.with(|writes| writes.send(move || {
        let result = api.post("/api/settings", &body);
        let _ = weak.upgrade_in_event_loop(move |w| setup_saved(&w, result));
    }));
    true
}

fn setup_saved(w: &MainWindow, result: anyhow::Result<SettingsPayload>) {
    SETUP_PENDING.with_borrow_mut(|pending| pending.pop_front());
    let failed = result.is_err();
    let snapshot = match result {
        Ok(snapshot) => Some(snapshot),
        Err(error) => {
            crate::notifications::show(&w.as_weak(), format!("Couldn't save the setting. {error}"), true);
            None
        }
    };
    let show = SETUP_BASE.with_borrow_mut(|base| {
        if let Some(snapshot) = snapshot {
            *base = Some(snapshot);
        }
        base.clone()
    });
    if let Some(snapshot) = show {
        apply_settings(w, snapshot);
    }
    let s = w.global::<SettingsState>();
    SETUP_PENDING.with_borrow(|pending| {
        for choice in pending {
            choice.show(&s);
        }
    });
    if w.get_page() != crate::welcome::PAGE {
        setup_left();
    } else if failed && SETUP_PENDING.with_borrow(VecDeque::is_empty) && !w.get_agent_offline() {
        refresh(w);
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    fn app() -> MainWindow {
        slint::platform::set_platform(Box::new(crate::accessibility_tests::Headless)).unwrap();
        let window = MainWindow::new().unwrap();
        window.set_page(crate::welcome::PAGE.into());
        setup_entering(&window);
        window
    }

    #[test]
    fn onboarding_cannot_commit_defaults_or_unsupported_choices() {
        let window = app();
        let state = window.global::<SettingsState>();
        let api = Api::new("http://127.0.0.1:1");
        let weak = window.as_weak();
        assert!(!state.get_settings_loaded());
        assert!(setup_change(&weak, &api, SetupChoice::Login(true)));
        assert!(!state.get_start_on_login());

        state.set_settings_loaded(true);
        state.set_shelf_allow_left(false);
        state.set_supports_hover(false);
        assert!(setup_change(&weak, &api, SetupChoice::Position("left".into())));
        assert_ne!(state.get_shelf_position(), "left");
        assert!(setup_change(&weak, &api, SetupChoice::Hover(false)));
        assert!(state.get_hover_open_enabled());
        assert!(SETUP_PENDING.with_borrow(VecDeque::is_empty));
    }

    #[test]
    fn onboarding_rollback_keeps_newer_choices_until_their_own_answer() {
        let window = app();
        let state = window.global::<SettingsState>();
        let initial = SettingsPayload {
            shelf: Some(ShelfPayload { clipboard_capture: true, ..Default::default() }),
            ..Default::default()
        };
        SETUP_BASE.replace(Some(initial.clone()));
        apply_settings(&window, initial.clone());
        SETUP_PENDING.with_borrow_mut(|pending| {
            pending.extend([SetupChoice::Capture(false), SetupChoice::Login(true)]);
            for choice in pending {
                choice.show(&state);
            }
        });
        assert!(!state.get_clipboard_capture());
        assert!(state.get_start_on_login());
        setup_saved(&window, Err(anyhow::anyhow!("testing a rejected save")));
        assert!(state.get_clipboard_capture());
        assert!(state.get_start_on_login());
        setup_saved(&window, Ok(SettingsPayload { start_on_login: true, ..initial }));
        assert!(state.get_clipboard_capture());
        assert!(state.get_start_on_login());
        assert!(SETUP_PENDING.with_borrow(VecDeque::is_empty));
    }
}

fn fetch_all(weak: Weak<MainWindow>, api: Api) {
    let setup = weak.upgrade().is_some_and(|w| w.get_page() == crate::welcome::PAGE);
    if setup && (!SETUP_PENDING.with_borrow(VecDeque::is_empty) || SETUP_READING.replace(true)) {
        return;
    }
    let started = SETUP_REVISION.get();
    thread::spawn(move || {
        let settings: anyhow::Result<SettingsPayload> = api.get("/api/settings");
        let status = (!setup).then(|| api.get::<StatusPayload>("/api/status"));
        let _ = slint::invoke_from_event_loop(move || {
            if setup {
                SETUP_READING.set(false);
            }
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            if SETUP_REVISION.get() == started && SETUP_PENDING.with_borrow(VecDeque::is_empty) {
                match settings {
                    Ok(snap) => {
                        state.set_load_error("".into());
                        if w.get_page() == crate::welcome::PAGE {
                            SETUP_BASE.with_borrow_mut(|base| *base = Some(snap.clone()));
                        }
                        apply_settings(&w, snap);
                        state.set_settings_loaded(true);
                    }
                    Err(err) => state.set_load_error(err.to_string().into()),
                }
            }
            if let Some(Ok(st)) = status {
                apply_status(&w, st);
            }
        });
    });
}

fn patch(weak: Weak<MainWindow>, api: Api, body: serde_json::Value, ok_msg: &'static str) {
    thread::spawn(move || {
        let res: anyhow::Result<SettingsPayload> = api.post("/api/settings", &body);
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(snap) => {
                if let Some(w) = weak.upgrade() {
                    apply_settings(&w, snap);
                }
                crate::notifications::show(&weak, ok_msg, false);
            }
            Err(err) => {
                crate::notifications::show(&weak, &format!("{err}"), true);
                fetch_all(weak.clone(), api.clone());
            }
        });
    });
}

fn patch_quiet(weak: Weak<MainWindow>, api: Api, body: serde_json::Value) {
    thread::spawn(move || {
        let res: anyhow::Result<SettingsPayload> = api.post("/api/settings", &body);
        if let Err(err) = res {
            let _ = slint::invoke_from_event_loop(move || {
                crate::notifications::show(&weak, &format!("{err}"), true);
                fetch_all(weak.clone(), api.clone());
            });
        }
    });
}

fn post_open(
    weak: Weak<MainWindow>,
    api: Api,
    endpoint: &'static str,
    body: Option<serde_json::Value>,
) {
    thread::spawn(move || {
        let res = match body {
            Some(b) => api.post::<_, serde_json::Value>(endpoint, &b).map(|_| ()),
            None => api.post_empty(endpoint),
        };
        if let Err(err) = res {
            let _ = slint::invoke_from_event_loop(move || {
                crate::notifications::show(&weak, &format!("Couldn't open the folder. {err}"), true);
            });
        }
    });
}

/// `https://user@host:port/path` -> `host:port` (just the host for display).
fn middle_elide_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<_> = path.chars().collect();
    if chars.len() <= max_chars {
        return path.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let prefix_len = (max_chars - 1) / 3;
    let suffix_len = max_chars - 1 - prefix_len;
    chars[..prefix_len]
        .iter()
        .copied()
        .chain(std::iter::once('…'))
        .chain(chars[chars.len() - suffix_len..].iter().copied())
        .collect()
}

#[cfg(test)]
mod path_tests {
    use super::middle_elide_path;

    #[test]
    fn paths_keep_the_root_and_more_of_the_tail() {
        let path = r"C:\Users\someone\backups\Cloudwind\inbox";
        assert_eq!(middle_elide_path(path, 25), r"C:\Users…\Cloudwind\inbox");
    }

    #[test]
    fn path_elision_handles_unicode_and_tiny_budgets() {
        assert_eq!(middle_elide_path("📁/受信", 4), "📁/受信");
        assert_eq!(middle_elide_path("📁/長い/受信", 5), "📁…/受信");
        assert_eq!(middle_elide_path("abc", 1), "…");
        assert_eq!(middle_elide_path("abc", 0), "");
    }
}

fn apply_settings(w: &MainWindow, snap: SettingsPayload) {
    let s = w.global::<SettingsState>();
    s.set_start_on_login(snap.start_on_login);
    s.set_receive_dir(snap.receive_dir.into());
    s.set_quick_send_ttl_secs(snap.quick_send_ttl_secs as i32);
    s.set_lan_port(snap.lan_port.to_string().into());
    s.set_ui_port(snap.ui_port.to_string().into());
    s.set_config_path(snap.config_path.into());
    s.set_exe_path(snap.exe_path.into());
    s.set_version(snap.version.into());
    s.set_installed(snap.installed);
    if let Some(granted) = snap.accessibility_granted {
        s.set_accessibility_granted(granted);
    }

    match snap.shelf {
        Some(shelf) => {
            apply_shortcuts(&s, &shelf, snap.shelf_collections, snap.shortcut_focus);
            let allowed = |edge: &str| {
                snap.shelf_allowed_edges
                    .as_ref()
                    .is_none_or(|edges| edges.iter().any(|candidate| candidate == edge))
            };
            s.set_shelf_allow_top(allowed("top"));
            s.set_shelf_allow_bottom(allowed("bottom"));
            s.set_shelf_allow_left(allowed("left"));
            s.set_shelf_allow_right(allowed("right"));
            s.set_shelf_available(true);
            s.set_shelf_enabled(shelf.enabled);
            s.set_hotkey_label(shortcut_label(&shelf.hotkey).into());
            s.set_hot_zone_enabled(shelf.hot_zone_enabled);
            let position = if shelf.position.is_empty() { "top" } else { &shelf.position };
            // Where the shelf really is: the desktop's own bar may have the chosen edge
            // (the order of `EdgeCapabilities::resolve`).
            let position = [position, "bottom", "left", "right", "top"]
                .into_iter()
                .find(|edge| allowed(edge))
                .unwrap_or(position);
            s.set_shelf_position(position.into());
            s.set_hover_open_enabled(shelf.hover_open_enabled);
            s.set_hover_open_delay_ms(shelf.hover_open_delay_ms as f32);
            s.set_auto_reveal(shelf.auto_reveal);
            s.set_link_previews(shelf.link_preview_opt_in);
            s.set_card_size(normalize_card_size(&shelf.card_size).into());
            s.set_shelf_style(
                normalize_shelf_style(shelf.style.as_deref().unwrap_or("docked")).into(),
            );
            s.set_shelf_appearance(
                normalize_shelf_appearance(shelf.appearance.as_deref().unwrap_or("dark")).into(),
            );
            let norm_size = normalize_shelf_size(shelf.shelf_size.as_deref().unwrap_or("medium"));
            s.set_shelf_size(norm_size.into());
            let breadth = shelf
                .shelf_breadth
                .map(|b| b.min(100))
                .unwrap_or_else(|| shelf_size_default_breadth(norm_size));
            s.set_shelf_breadth(breadth as i32);
            let card_size_norm = normalize_card_size(&shelf.card_size);
            let text_delta = shelf.card_text_size_delta.clamp(-10, 10);
            let text_weight = shelf.card_text_weight.clamp(300, 500);
            s.set_card_text_size_delta(text_delta as i32);
            s.set_card_text_weight(text_weight as i32);
            s.set_card_tone(shelf.card_tone.min(3) as i32);
            s.set_shelf_bg_tone(shelf.shelf_bg_tone.min(3) as i32);
            update_typography_readouts(&s, card_size_norm, text_delta, text_weight);
            s.set_show_previews(shelf.show_previews);
            s.set_show_card_details(shelf.show_card_details);
            s.set_clipboard_capture(shelf.clipboard_capture);
            s.set_keep_grain_out_of_all(shelf.keep_grain_out_of_all);
            s.set_clipboard_max_items(shelf.retention.clipboard_max_items.to_string().into());
            let days = shelf.retention.clipboard_max_age_secs as f64 / 86_400.0;
            let days_str = if (days - days.round()).abs() < 1e-6 {
                format!("{}", days.round() as u64)
            } else {
                format!("{days:.1}")
            };
            s.set_clipboard_max_days(days_str.into());
            s.set_detect_secrets(shelf.detect_secrets);
            s.set_require_auth_for_secrets(shelf.require_auth_for_secrets);
            let user_excluded: Vec<SharedString> = shelf
                .excluded_apps
                .into_iter()
                .map(SharedString::from)
                .collect();
            s.set_excluded_apps(rows_in_place(s.get_excluded_apps(), user_excluded));
            s.set_default_excluded_apps_text(snap.default_excluded_apps.join(", ").into());
        }
        None => {
            s.set_shelf_available(false);
        }
    }
}

fn apply_status(w: &MainWindow, st: StatusPayload) {
    let s = w.global::<SettingsState>();
    if let Some(health) = st.shelf_health {
        let banner = health.banner_text().unwrap_or_default();
        s.set_shelf_health_banner(banner.into());
        s.set_shelf_health_error(!health.is_ok());
    } else {
        s.set_shelf_health_banner("".into());
        s.set_shelf_health_error(false);
    }
    let activity: Vec<ActivityView> = st
        .recent
        .iter()
        .take(ACTIVITY_ROWS)
        .map(|ev| ActivityView {
            kind: ev.kind.as_str().into(),
            message: ev.message.as_str().into(),
            ago: fmt_ago(Some(ev.at), st.now).into(),
        })
        .collect();
    s.set_activity(rows_in_place(s.get_activity(), activity));
    s.set_cert_fingerprint(st.cert_fingerprint.into());
}

/// Settings → Shortcuts: the per-collection map and collections the last settings load reported,
/// used to build the replacement map a change sends (UI thread only).
#[derive(Default)]
struct ShortcutCache {
    open: String,
    open_all: String,
    open_drop: String,
    capture: String,
    screenshot: String,
    paste_stack: String,
    paste_plain: String,
    paste_primary: String,
    paste_latest_local: String,
    paste_latest_remote: String,
    keys: BTreeMap<String, CollectionKeys>,
    collections: Vec<CollectionPayload>,
    slots: Vec<String>,
}

fn suspend_shortcuts(api: Api, suspended: bool) {
    thread::spawn(move || {
        let _: anyhow::Result<serde_json::Value> = api.post(
            "/api/shelf/shortcuts/suspend",
            &serde_json::json!({ "suspended": suspended }),
        );
    });
}

fn canonical_chord(spec: &str) -> Option<String> {
    let parts: Vec<String> = spec
        .split('+')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let key = parts.last()?.clone();
    let mut mods: Vec<String> = parts[..parts.len() - 1]
        .iter()
        .map(|m| match m.as_str() {
            "control" => "ctrl".to_owned(),
            "command" | "cmd" | "meta" | "win" | "super" => "super".to_owned(),
            "option" => "alt".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    mods.sort();
    mods.dedup();
    mods.push(key);
    Some(mods.join("+"))
}

/// If `spec` is already bound to a different shortcut target, returns that owner's display label.
fn find_shortcut_conflict(cache: &ShortcutCache, target: &str, spec: &str) -> Option<String> {
    let needle = canonical_chord(spec)?;
    let globals = [
        ("open", cache.open.as_str(), "Open Shelf"),
        ("open_all", cache.open_all.as_str(), "Open All"),
        ("open_drop", cache.open_drop.as_str(), "Open Drop"),
        ("capture", cache.capture.as_str(), "Capture to All"),
        ("screenshot", cache.screenshot.as_str(), "Screenshot to All"),
        ("paste_stack", cache.paste_stack.as_str(), "Paste stack"),
        (
            "paste_plain",
            cache.paste_plain.as_str(),
            "Paste as plain text",
        ),
        (
            "paste_primary",
            cache.paste_primary.as_str(),
            "Paste primary type only",
        ),
        (
            "paste_latest_local",
            cache.paste_latest_local.as_str(),
            "Paste latest local item",
        ),
        (
            "paste_latest_remote",
            cache.paste_latest_remote.as_str(),
            "Paste latest remote item",
        ),
    ];
    for (id, existing, label) in globals {
        if id != target && canonical_chord(existing).as_deref() == Some(needle.as_str()) {
            return Some(label.to_owned());
        }
    }
    for (col_id, keys) in &cache.keys {
        let col_name = cache
            .collections
            .iter()
            .find(|c| &c.id == col_id)
            .map(|c| c.name.as_str())
            .unwrap_or("another collection");
        for (kind, existing, prefix) in [
            ("open", keys.open.as_deref(), "Open"),
            ("capture", keys.capture.as_deref(), "Capture to"),
            ("screenshot", keys.screenshot.as_deref(), "Screenshot to"),
        ] {
            let full_target = format!("{kind}:{col_id}");
            if full_target != target {
                if let Some(ex) = existing {
                    if canonical_chord(ex).as_deref() == Some(needle.as_str()) {
                        return Some(format!("{prefix} {col_name}"));
                    }
                }
            }
        }
    }
    None
}

thread_local! {
    static SHORTCUTS: RefCell<ShortcutCache> = RefCell::new(ShortcutCache::default());
}

/// The `/api/settings` body that sets (or, with an empty `spec`, clears) the shortcut `target`
/// names: `open`, `capture`, `screenshot`, or `<kind>:<collection id>`.
fn shortcut_patch(
    keys: &BTreeMap<String, CollectionKeys>,
    target: &str,
    spec: &str,
) -> Option<serde_json::Value> {
    let spec = spec.trim();
    let field = match target {
        "open" if !spec.is_empty() => "hotkey",
        "open_all" => "open_all_hotkey",
        "open_drop" => "open_drop_hotkey",
        "capture" => "capture_hotkey",
        "screenshot" => "screenshot_hotkey",
        "paste_stack" => "paste_stack_hotkey",
        "paste_plain" => "paste_plain_hotkey",
        "paste_primary" => "paste_primary_hotkey",
        "paste_latest_local" => "paste_latest_local_hotkey",
        "paste_latest_remote" => "paste_latest_remote_hotkey",
        _ => {
            let (kind, id) = target.split_once(':')?;
            let mut keys = keys.clone();
            let entry = keys.entry(id.to_owned()).or_default();
            let slot = match kind {
                "open" => &mut entry.open,
                "capture" => &mut entry.capture,
                "screenshot" => &mut entry.screenshot,
                _ => return None,
            };
            *slot = (!spec.is_empty()).then(|| spec.to_owned());
            keys.retain(|_, k| {
                k.open.is_some()
                    || k.capture.is_some()
                    || k.screenshot.is_some()
                    || k.keep_out_of_all
            });
            return Some(serde_json::json!({ "shelf": { "collection_shortcuts": keys } }));
        }
    };
    Some(serde_json::json!({ "shelf": { field: spec } }))
}

fn collection_keep_out_patch(
    keys: &BTreeMap<String, CollectionKeys>,
    id: &str,
    keep_out: bool,
) -> serde_json::Value {
    let mut keys = keys.clone();
    keys.entry(id.to_owned()).or_default().keep_out_of_all = keep_out;
    keys.retain(|_, k| {
        k.open.is_some() || k.capture.is_some() || k.screenshot.is_some() || k.keep_out_of_all
    });
    serde_json::json!({ "shelf": { "collection_shortcuts": keys } })
}

/// Collection rows for Settings → Shortcuts, with `focus` (the Shelf's "Shortcut…" request) first.
fn shortcut_rows(cache: &ShortcutCache, focus: &str) -> Vec<ShortcutRowView> {
    let mut rows: Vec<ShortcutRowView> = cache
        .collections
        .iter()
        .map(|collection| {
            let keys = cache.keys.get(&collection.id).cloned().unwrap_or_default();
            let label = |spec: Option<String>| shortcut_label(spec.as_deref().unwrap_or("")).into();
            ShortcutRowView {
                id: collection.id.as_str().into(),
                name: collection.name.as_str().into(),
                open: label(keys.open),
                capture: label(keys.capture),
                screenshot: label(keys.screenshot),
                keep_out_of_all: keys.keep_out_of_all,
            }
        })
        .collect();
    if let Some(at) = rows.iter().position(|row| row.id == focus) {
        let row = rows.remove(at);
        rows.insert(0, row);
    }
    rows
}

fn apply_shortcuts(
    s: &SettingsState,
    shelf: &ShelfPayload,
    collections: Vec<CollectionPayload>,
    focus: Option<String>,
) {
    s.set_open_all_label(shortcut_label(&shelf.open_all_hotkey).into());
    s.set_open_drop_label(shortcut_label(&shelf.open_drop_hotkey).into());
    s.set_capture_label(shortcut_label(&shelf.capture_hotkey).into());
    s.set_screenshot_label(shortcut_label(&shelf.screenshot_hotkey).into());
    s.set_paste_stack_label(shortcut_label(&shelf.paste_stack_hotkey).into());
    s.set_paste_plain_label(shortcut_label(&shelf.paste_plain_hotkey).into());
    s.set_paste_primary_label(shortcut_label(&shelf.paste_primary_hotkey).into());
    s.set_paste_latest_local_label(shortcut_label(&shelf.paste_latest_local_hotkey).into());
    s.set_paste_latest_remote_label(shortcut_label(&shelf.paste_latest_remote_hotkey).into());
    if let Some(focus) = focus {
        s.set_focus_collection(focus.into());
        s.set_category("Shortcuts".into());
    }
    let focus = s.get_focus_collection();
    let names: Vec<slint::SharedString> = std::iter::once("All".into())
        .chain(collections.iter().map(|c| c.name.as_str().into()))
        .collect();
    let slot_choices: Vec<i32> = (0..PORTAL_SLOTS)
        .map(|i| {
            let id = shelf
                .portal_capture_slots
                .get(i)
                .map(String::as_str)
                .unwrap_or("");
            collections
                .iter()
                .position(|c| !id.is_empty() && c.id == id)
                .map_or(0, |at| at as i32 + 1)
        })
        .collect();
    SHORTCUTS.with_borrow_mut(|cache| {
        cache.open = shelf.hotkey.clone();
        cache.open_all = shelf.open_all_hotkey.clone();
        cache.open_drop = shelf.open_drop_hotkey.clone();
        cache.capture = shelf.capture_hotkey.clone();
        cache.screenshot = shelf.screenshot_hotkey.clone();
        cache.paste_stack = shelf.paste_stack_hotkey.clone();
        cache.paste_plain = shelf.paste_plain_hotkey.clone();
        cache.paste_primary = shelf.paste_primary_hotkey.clone();
        cache.paste_latest_local = shelf.paste_latest_local_hotkey.clone();
        cache.paste_latest_remote = shelf.paste_latest_remote_hotkey.clone();
        cache.keys = shelf.collection_shortcuts.clone();
        cache.collections = collections;
        cache.slots = shelf.portal_capture_slots.clone();
        s.set_collection_shortcuts(rows_in_place(
            s.get_collection_shortcuts(),
            shortcut_rows(cache, &focus),
        ));
    });
    s.set_collection_names(rows_in_place(s.get_collection_names(), names));
    s.set_slot_choices(rows_in_place(s.get_slot_choices(), slot_choices));
}

fn save_shortcut(weak: Weak<MainWindow>, api: Api, target: String, spec: String) {
    let Some(body) = SHORTCUTS.with_borrow(|cache| shortcut_patch(&cache.keys, &target, &spec))
    else {
        return;
    };
    let Some(w) = weak.upgrade() else { return };
    let state = w.global::<SettingsState>();
    state.set_recording_target(target.as_str().into());
    state.set_saving_shortcut(true);
    let message = if spec.trim().is_empty() {
        "Shortcut removed"
    } else {
        "Shortcut saved"
    };
    thread::spawn(move || {
        let res: anyhow::Result<SettingsPayload> = api.post("/api/settings", &body);
        let _: anyhow::Result<serde_json::Value> = api.post(
            "/api/shelf/shortcuts/suspend",
            &serde_json::json!({ "suspended": false }),
        );
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<SettingsState>().set_saving_shortcut(false);
            }
            match res {
                Ok(snap) => {
                    if let Some(w) = weak.upgrade() {
                        apply_settings(&w, snap);
                    }
                    crate::notifications::show(&weak, message, false);
                }
                Err(err) => crate::notifications::show(&weak, err.to_string(), true),
            }
        });
    });
}

fn default_true() -> bool {
    true
}

fn default_card_text_weight() -> u16 {
    400
}

fn default_card_tone() -> u8 {
    3
}

fn update_typography_readouts(
    s: &SettingsState<'_>,
    card_size: &str,
    delta_tenths: i16,
    weight: u16,
) {
    let delta = delta_tenths.clamp(-10, 10) as f32 / 10.0;
    let (tier, base_body, base_meta, base_code) = match card_size {
        "small" => ("Small", 11.0_f32, 10.0_f32, 10.0_f32),
        "large" => ("Large", 13.0_f32, 11.0_f32, 11.0_f32),
        _ => ("Default", 12.0_f32, 10.0_f32, 10.0_f32),
    };
    let body = (base_body + delta).max(9.0);
    let meta = (base_meta + delta).max(8.0);
    let code = (base_code + delta).max(8.0);
    let delta_str = if delta_tenths == 0 {
        "Default".to_owned()
    } else if delta_tenths > 0 {
        format!("+{delta:.1}px")
    } else {
        format!("{delta:.1}px")
    };
    s.set_card_text_size_badge(format!("{body:.1} px").into());
    s.set_card_text_size_readout(
        format!(
            "{tier} card · body {body:.1}px · meta {meta:.1}px · code {code:.1}px ({delta_str}) — double-click to reset"
        )
        .into(),
    );

    let w_setting = weight.clamp(300, 500);
    let effective_w = if card_size == "small" {
        (w_setting + 50).clamp(350, 550)
    } else {
        w_setting
    };
    let w_step = match w_setting {
        ..=324 => "Lightest",
        325..=374 => "Lighter",
        375..=424 => "Default",
        425..=474 => "Bolder",
        _ => "Boldest",
    };
    s.set_card_text_weight_badge(format!("{effective_w}").into());
    s.set_card_text_weight_readout(
        format!("{tier} card · weight {effective_w} ({w_step}) — double-click to reset").into(),
    );
}

/// The agent sends "small" | "default" | "large" (older agents send "medium" or "compact" for
/// Default); anything else shows Default.
fn normalize_card_size(raw: &str) -> &'static str {
    match raw {
        "small" => "small",
        "large" => "large",
        _ => "default",
    }
}

fn normalize_shelf_style(raw: &str) -> &'static str {
    match raw {
        "floating" => "floating",
        _ => "docked",
    }
}

fn normalize_shelf_appearance(raw: &str) -> &'static str {
    match raw {
        "light" => "light",
        "system" => "system",
        _ => "dark",
    }
}

fn normalize_shelf_size(raw: &str) -> &'static str {
    match raw {
        "extra_small" => "extra_small",
        "small" => "small",
        "large" => "large",
        "extra_large" => "extra_large",
        _ => "medium",
    }
}

fn shelf_size_default_breadth(size: &str) -> u8 {
    match size {
        "extra_small" => 17,
        "small" => 33,
        "large" => 67,
        "extra_large" => 83,
        _ => 50,
    }
}

/// Reflect the choice in the segmented control at once; the agent's reply confirms it.
fn set_card_size_now(weak: &Weak<MainWindow>, size: &str) {
    if let Some(w) = weak.upgrade() {
        w.global::<SettingsState>()
            .set_card_size(normalize_card_size(size).into());
    }
}

#[cfg(test)]
mod card_size_tests {
    #[test]
    fn card_sizes_and_legacy_values_normalize_to_three_options() {
        assert_eq!(super::normalize_card_size("small"), "small");
        assert_eq!(super::normalize_card_size("compact"), "default");
        assert_eq!(super::normalize_card_size("default"), "default");
        assert_eq!(super::normalize_card_size("medium"), "default");
        assert_eq!(super::normalize_card_size("large"), "large");
        assert_eq!(super::normalize_card_size(""), "default");
        assert_eq!(super::normalize_card_size("huge"), "default");
    }

    #[test]
    fn missing_show_previews_means_on() {
        let old: super::ShelfPayload = serde_json::from_str(r#"{"card_size":"large"}"#).unwrap();
        assert!(old.show_previews);
        let off: super::ShelfPayload = serde_json::from_str(r#"{"show_previews":false}"#).unwrap();
        assert!(!off.show_previews);
        assert!(old.show_card_details);
    }

    #[test]
    fn secret_settings_defaults() {
        let old: super::ShelfPayload = serde_json::from_str(r#"{}"#).unwrap();
        assert!(old.detect_secrets);
        assert!(old.require_auth_for_secrets);
        assert!(old.excluded_apps.is_empty());

        let custom: super::ShelfPayload =
            serde_json::from_str(r#"{"detect_secrets":false,"require_auth_for_secrets":false,"excluded_apps":["Slack"]}"#)
                .unwrap();
        assert!(!custom.detect_secrets);
        assert!(!custom.require_auth_for_secrets);
        assert_eq!(custom.excluded_apps, vec!["Slack"]);
    }

    #[test]
    fn shelf_style_appearance_and_size_normalize_with_safe_defaults() {
        assert_eq!(super::normalize_shelf_style("floating"), "floating");
        assert_eq!(super::normalize_shelf_style("docked"), "docked");
        assert_eq!(super::normalize_shelf_style("other"), "docked");

        assert_eq!(super::normalize_shelf_appearance("light"), "light");
        assert_eq!(super::normalize_shelf_appearance("system"), "system");
        assert_eq!(super::normalize_shelf_appearance("dark"), "dark");
        assert_eq!(super::normalize_shelf_appearance("oled"), "dark");

        assert_eq!(super::normalize_shelf_size("extra_small"), "extra_small");
        assert_eq!(super::normalize_shelf_size("small"), "small");
        assert_eq!(super::normalize_shelf_size("medium"), "medium");
        assert_eq!(super::normalize_shelf_size("large"), "large");
        assert_eq!(super::normalize_shelf_size("extra_large"), "extra_large");
        assert_eq!(super::normalize_shelf_size("unknown"), "medium");
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    fn shortcut_targets_become_settings_patches() {
        let mut keys = BTreeMap::new();
        keys.insert(
            "insp".to_owned(),
            CollectionKeys {
                open: Some("Ctrl+Alt+I".into()),
                ..CollectionKeys::default()
            },
        );
        assert_eq!(
            shortcut_patch(&keys, "open_all", " Alt+Shift+A "),
            Some(serde_json::json!({ "shelf": { "open_all_hotkey": "Alt+Shift+A" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "open_all", ""),
            Some(serde_json::json!({ "shelf": { "open_all_hotkey": "" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "open_drop", " Alt+Shift+D "),
            Some(serde_json::json!({ "shelf": { "open_drop_hotkey": "Alt+Shift+D" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "open_drop", ""),
            Some(serde_json::json!({ "shelf": { "open_drop_hotkey": "" } }))
        );

        let cache = ShortcutCache {
            open: "Alt+Q".into(),
            open_drop: "Alt+Shift+D".into(),
            keys: keys.clone(),
            collections: vec![CollectionPayload {
                id: "insp".into(),
                name: "Inspiration".into(),
            }],
            ..ShortcutCache::default()
        };
        assert_eq!(
            find_shortcut_conflict(&cache, "open_drop", "alt+q"),
            Some("Open Shelf".to_owned())
        );
        assert_eq!(find_shortcut_conflict(&cache, "open", "Alt+Q"), None);
        assert_eq!(
            find_shortcut_conflict(&cache, "open_all", "Alt+Ctrl+i"),
            Some("Open Inspiration".to_owned())
        );
        assert_eq!(
            shortcut_patch(&keys, "capture", " Alt+Shift+C "),
            Some(serde_json::json!({ "shelf": { "capture_hotkey": "Alt+Shift+C" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "screenshot", ""),
            Some(serde_json::json!({ "shelf": { "screenshot_hotkey": "" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "paste_stack", " Alt+Shift+P "),
            Some(serde_json::json!({ "shelf": { "paste_stack_hotkey": "Alt+Shift+P" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "paste_plain", " Ctrl+Shift+Alt+V "),
            Some(serde_json::json!({ "shelf": { "paste_plain_hotkey": "Ctrl+Shift+Alt+V" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "paste_primary", " Alt+Shift+1 "),
            Some(serde_json::json!({ "shelf": { "paste_primary_hotkey": "Alt+Shift+1" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "paste_latest_local", " Alt+Shift+L "),
            Some(serde_json::json!({ "shelf": { "paste_latest_local_hotkey": "Alt+Shift+L" } }))
        );
        assert_eq!(
            shortcut_patch(&keys, "paste_latest_remote", " Alt+Shift+R "),
            Some(serde_json::json!({ "shelf": { "paste_latest_remote_hotkey": "Alt+Shift+R" } }))
        );
        // The open-shelf shortcut cannot be turned off.
        assert_eq!(shortcut_patch(&keys, "open", ""), None);
        assert_eq!(
            shortcut_patch(&keys, "capture:grain", "Alt+Shift+G"),
            Some(serde_json::json!({ "shelf": { "collection_shortcuts": {
                "insp": { "open": "Ctrl+Alt+I" },
                "grain": { "capture": "Alt+Shift+G" },
            } } }))
        );
        // Clearing a collection's last shortcut drops it from the map.
        assert_eq!(
            shortcut_patch(&keys, "open:insp", ""),
            Some(serde_json::json!({ "shelf": { "collection_shortcuts": {} } }))
        );
        assert_eq!(shortcut_patch(&keys, "paste:insp", "Ctrl+1"), None);

        // Enabling Keep out of All stores the flag even without any key binding, and clearing
        // a shortcut preserves the flag until toggled off.
        assert_eq!(
            collection_keep_out_patch(&keys, "grain", true),
            Some(serde_json::json!({ "shelf": { "collection_shortcuts": {
                "insp": { "open": "Ctrl+Alt+I" },
                "grain": { "keep_out_of_all": true },
            } } }))
            .unwrap()
        );
        let mut kept = keys.clone();
        kept.get_mut("insp").unwrap().keep_out_of_all = true;
        assert_eq!(
            shortcut_patch(&kept, "open:insp", ""),
            Some(serde_json::json!({ "shelf": { "collection_shortcuts": {
                "insp": { "keep_out_of_all": true },
            } } }))
        );
        assert_eq!(
            collection_keep_out_patch(&kept, "insp", false),
            serde_json::json!({ "shelf": { "collection_shortcuts": {
                "insp": { "open": "Ctrl+Alt+I" },
            } } })
        );
    }

    #[test]
    fn requested_collection_row_comes_first() {
        let cache = ShortcutCache {
            collections: vec![
                CollectionPayload {
                    id: "a".into(),
                    name: "Alpha".into(),
                },
                CollectionPayload {
                    id: "b".into(),
                    name: "Beta".into(),
                },
            ],
            ..ShortcutCache::default()
        };
        let rows = shortcut_rows(&cache, "b");
        assert_eq!(rows[0].id, "b");
        assert_eq!(rows[1].name, "Alpha");
        assert_eq!(rows[1].open, "");
    }
}
