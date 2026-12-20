//! Devices page controller: This device name, fallback phones & pairing QR.

use std::{
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use qrcode::{Color, QrCode};
use serde::Deserialize;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};

use crate::{
    api::Api,
    computers::FallbackPhone,
    send::fmt_ago,
    DevicesState, MainWindow, PairedPhoneView,
};

#[derive(Deserialize, Default)]
struct DevicesPayload {
    #[serde(default)]
    this_pc: ThisPcPayload,
    #[serde(default)]
    phone: PhonePayload,
    #[serde(default)]
    paired_phones: Vec<PairedPhonePayload>,
}

#[derive(Deserialize, Default)]
struct PairedPhonePayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    legacy: bool,
    #[serde(default)]
    last_seen: Option<u64>,
    #[serde(default)]
    online: bool,
}

#[derive(Deserialize, Default)]
struct ThisPcPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    lan_ips: Vec<String>,
    #[serde(default)]
    lan_port: u16,
    #[serde(default)]
    cert_fingerprint: String,
}

#[derive(Deserialize, Default)]
struct PhonePayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    known: bool,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    last_seen: Option<u64>,
    #[serde(default)]
    can_send: bool,
    #[serde(default)]
    unpair_supported: bool,
}

#[derive(Deserialize)]
struct SavedIdentity {
    device_name: String,
}

#[derive(Deserialize)]
struct PairPayload {
    code: String,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let state = window.global::<DevicesState>();

    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_refresh(move || {
            fetch_devices(weak.clone(), api.clone());
        });
    }

    // Save PC device name
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_save_pc_name(move |name| {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<DevicesState>();
            if state.get_pc_name_saving() {
                return;
            }
            state.set_pc_name_saving(true);
            let api = api.clone();
            let weak = weak.clone();
            let trimmed = name.trim().to_string();
            thread::spawn(move || {
                let res: anyhow::Result<SavedIdentity> =
                    api.post("/api/settings", &serde_json::json!({ "device_name": trimmed }));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    let state = w.global::<DevicesState>();
                    state.set_pc_name_saving(false);
                    match res {
                        Ok(saved) => {
                            state.set_pc_name_revision(state.get_pc_name_revision().wrapping_add(1));
                            state.set_pc_name(saved.device_name.as_str().into());
                            state.set_pc_name_dirty(false);
                            w.global::<crate::ComputersState>()
                                .set_this_name(saved.device_name.into());
                            crate::notifications::show(&weak, "Device name saved", false);
                        }
                        Err(err) => crate::notifications::show(&weak, &format!("{err}"), true),
                    }
                });
            });
        });
    }

    // Toggle Pair QR panel & fetch /api/pair
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_toggle_pair_panel(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            let next = !s.get_pair_panel_open();
            s.set_pair_panel_open(next);
            if !next {
                return;
            }
            fetch_pair_qr(weak.clone(), api.clone());
        });
    }

    // Regenerate Pair QR (mints a fresh single-use pairing offer)
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_regenerate_pair_qr(move || {
            fetch_pair_qr(weak.clone(), api.clone());
        });
    }

    // Request / cancel / confirm unpair for a paired phone
    {
        let weak = weak.clone();
        state.on_request_unpair_phone(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            s.set_confirm_unpair_id(id);
        });
    }
    {
        let weak = weak.clone();
        state.on_cancel_unpair_phone(move || {
            let Some(w) = weak.upgrade() else { return };
            w.global::<DevicesState>()
                .set_confirm_unpair_id(SharedString::new());
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_confirm_unpair_phone(move |id| {
            let id_str = id.to_string();
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let path = format!("/api/devices/phones/{id_str}/unpair");
                let res: anyhow::Result<DevicesPayload> =
                    api2.post(&path, &serde_json::json!({}));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak2.upgrade() else { return };
                    let s = w.global::<DevicesState>();
                    s.set_confirm_unpair_id(SharedString::new());
                    match res {
                        Ok(data) => {
                            apply_devices(&w, data);
                            crate::notifications::show(&weak2, "Device removed", false);
                        }
                        Err(err) => crate::notifications::show(&weak2, &format!("{err}"), true),
                    }
                });
            });
        });
    }

    // Copy pairing code to clipboard (never log!)
    {
        let weak = weak.clone();
        state.on_copy_pair_code(move || {
            let Some(w) = weak.upgrade() else { return };
            let code = w.global::<DevicesState>().get_pair_code().to_string();
            if code.is_empty() {
                return;
            }
            if copy_text(&code) {
                crate::notifications::show(&weak, "Pairing code copied to clipboard", false);
            } else {
                crate::notifications::show(&weak, "Could not access clipboard", true);
            }
        });
    }
}

pub fn refresh(window: &MainWindow) {
    window.global::<DevicesState>().invoke_refresh();
}

pub fn open_pair_qr(window: &MainWindow) {
    let s = window.global::<DevicesState>();
    s.set_pair_panel_open(true);
    s.invoke_regenerate_pair_qr();
}

fn fetch_devices(weak: Weak<MainWindow>, api: Api) {
    let Some(w) = weak.upgrade() else { return };
    let revision = w.global::<DevicesState>().get_pc_name_revision();
    thread::spawn(move || {
        let res: anyhow::Result<DevicesPayload> = api.get("/api/devices");
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<DevicesState>();
            match res {
                Ok(data) => {
                    state.set_load_error("".into());
                    if may_refresh_name(
                        state.get_pc_name_dirty(),
                        state.get_pc_name_saving(),
                        state.get_pc_name_revision(),
                        revision,
                    ) {
                        state.set_pc_name(data.this_pc.name.as_str().into());
                    }
                    apply_devices(&w, data);
                }
                Err(err) => state.set_load_error(format!("Could not reach agent: {err}").into()),
            }
        });
    });
}

fn apply_devices(w: &MainWindow, data: DevicesPayload) {
    let s = w.global::<DevicesState>();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let lan_info = if data.this_pc.lan_ips.is_empty() {
        if cfg!(target_os = "macos") {
            "No suitable LAN address. Connect this Mac to Wi-Fi or Ethernet.".into()
        } else {
            "No suitable LAN address. Connect this device to Wi-Fi or Ethernet.".into()
        }
    } else {
        format!("{} : {}", data.this_pc.lan_ips.join(", "), data.this_pc.lan_port)
    };
    s.set_pc_lan_info(lan_info.into());
    let fp = data.this_pc.cert_fingerprint;
    let fp_short = if fp.len() > 16 {
        format!("{}…{}", &fp[..8], &fp[fp.len() - 8..])
    } else {
        fp
    };
    s.set_pc_fingerprint_short(fp_short.into());

    s.set_phone_name(
        if data.phone.name.is_empty() {
            "Your phone".into()
        } else {
            data.phone.name.into()
        },
    );
    s.set_phone_paired(data.phone.paired);
    s.set_phone_known(data.phone.known);
    s.set_phone_online(data.phone.online);
    s.set_phone_last_seen(fmt_ago(data.phone.last_seen, now).into());
    let channel_note = if data.phone.online {
        "Direct Wi-Fi ready"
    } else if data.phone.can_send {
        "Items queue for pickup"
    } else if data.phone.paired {
        "Open Slipstream on Wi-Fi once"
    } else {
        "Add a phone to connect"
    };
    s.set_phone_channel_note(channel_note.into());
    s.set_unpair_supported(data.phone.unpair_supported);

    let fallback_phones: Vec<FallbackPhone> = data
        .paired_phones
        .iter()
        .map(|p| FallbackPhone {
            id: p.id.clone(),
            name: p.name.clone(),
            legacy: p.legacy,
            last_seen: p.last_seen,
            online: p.online,
        })
        .collect();
    let paired_phones: Vec<PairedPhoneView> = data
        .paired_phones
        .into_iter()
        .map(|p| PairedPhoneView {
            id: p.id.into(),
            name: if p.name.is_empty() {
                "Phone".into()
            } else {
                p.name.into()
            },
            legacy: p.legacy,
            online: p.online,
            last_seen: fmt_ago(p.last_seen, now).into(),
        })
        .collect();
    s.set_paired_phones(ModelRc::new(VecModel::from(paired_phones)));

    crate::computers::set_devices_fallback(
        data.this_pc.name,
        fallback_phones,
        data.phone.unpair_supported,
    );
}

/// Render a QR code string into a crisp high-contrast RGBA `slint::Image`.
///
/// `scale` is the minimum pixels per module; dense codes are never drawn smaller than that, and small
/// codes are scaled up to roughly 260 px. The page shows the image at its native size (no resampling),
/// with the 4-module quiet zone the QR spec requires, so phone cameras get clean square modules.
pub fn render_qr_image(payload: &str, scale: usize) -> Option<Image> {
    let code = QrCode::new(payload.as_bytes()).ok()?;
    let width = code.width();
    let quiet = 4usize;
    let total_modules = width + quiet * 2;
    let scale = scale.max(320 / total_modules);
    let side = (total_modules * scale) as u32;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(side, side);
    let pixels = buf.make_mut_slice();
    let white = Rgba8Pixel::new(255, 255, 255, 255);
    let black = Rgba8Pixel::new(10, 10, 12, 255);
    pixels.fill(white);

    for my in 0..width {
        for mx in 0..width {
            if code[(mx, my)] == Color::Dark {
                let x0 = (mx + quiet) * scale;
                let y0 = (my + quiet) * scale;
                for dy in 0..scale {
                    let row = (y0 + dy) * (side as usize);
                    for dx in 0..scale {
                        pixels[row + x0 + dx] = black;
                    }
                }
            }
        }
    }
    Some(Image::from_rgba8(buf))
}

fn copy_text(text: &str) -> bool {
    cloudwind_platform::set_clipboard_mixed(Some(text), &[]).is_ok()
}


fn fetch_pair_qr(weak: Weak<MainWindow>, api: Api) {
    if let Some(w) = weak.upgrade() {
        w.global::<DevicesState>().set_pair_error(SharedString::new());
    }
    thread::spawn(move || {
        let res: anyhow::Result<PairPayload> = api.get("/api/pair");
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            match res {
                Ok(pair) => {
                    if let Some(img) = render_qr_image(&pair.code, 6) {
                        s.set_pair_qr(img);
                        s.set_pair_code(pair.code.into());
                        s.set_pair_available(true);
                        s.set_pair_error(SharedString::new());
                    } else {
                        s.set_pair_available(false);
                        s.set_pair_error("Could not render pairing QR code.".into());
                    }
                }
                Err(_) => {
                    s.set_pair_available(false);
                    s.set_pair_error(
                        "Could not generate a pairing code. Make sure the Slipstream agent is running, then try again."
                            .into(),
                    );
                }
            }
        });
    });
}

fn may_refresh_name(dirty: bool, saving: bool, current_revision: i32, fetched_revision: i32) -> bool {
    !dirty && !saving && current_revision == fetched_revision
}

#[cfg(test)]
mod tests {
    use super::may_refresh_name;

    #[test]
    fn polling_respects_device_name_drafts_and_completed_saves() {
        assert!(!may_refresh_name(true, false, 0, 0));
        assert!(!may_refresh_name(false, true, 0, 0));
        assert!(!may_refresh_name(false, false, 1, 0));
        assert!(may_refresh_name(false, false, 1, 1));
    }
}
