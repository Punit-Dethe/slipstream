//! Headless screenshot generator for `cloudwind-desktop` (Send, Settings + Devices,
//! custom title bar normal/maximized, and sidebar) using Slint's software renderer.
//!
//! Renders realistic fake data into `docs/screenshots/desktop/*.png` (or `$CLOUDWIND_SHOTS_DIR`)
//! without needing an OS display server.
//!
//! Usage:
//!   cargo run -p cloudwind-desktop --example desktop_screenshots
//!   ... -- long-text   the smallest windows with long and non-Latin names

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
};

use qrcode::{Color, QrCode};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter,
    },
    ComponentHandle, Image, LogicalSize, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel,
};

#[path = "../src/brand.rs"]
mod brand;

slint::include_modules!();

const SCALE: f32 = 2.0;
/// Where "Largest file" sits in the mixed-devices scene.
const MENU_Y: f32 = 1216.0;

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct HeadlessPlatform;

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: SCALE,
        });
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn render_qr_image(payload: &str, scale: usize) -> Image {
    let code = QrCode::new(payload.as_bytes()).expect("qr");
    let width = code.width();
    let quiet = 4usize;
    let total = width + quiet * 2;
    let side = (total * scale) as u32;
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
    Image::from_rgba8(buf)
}

fn render_window_to_png(
    window: &MainWindow,
    width: f32,
    height: f32,
    path: &Path,
) -> anyhow::Result<()> {
    if let Ok(filter) = std::env::var("CLOUDWIND_SHOTS_FILTER") {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !filter.split(',').any(|selected| selected == name) {
            return Ok(());
        }
    }
    window.window().set_size(LogicalSize::new(width, height));
    slint::platform::update_timers_and_animations();

    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window");
    let size = win.size();
    win.request_redraw();
    let mut buf = vec![
        PremultipliedRgbaColor {
            alpha: 0,
            red: 0,
            green: 0,
            blue: 0,
        };
        (size.width * size.height) as usize
    ];
    win.draw_if_needed(|renderer| {
        renderer.render(&mut buf, size.width as usize);
    });

    let mut rgba = vec![0u8; (size.width * size.height * 4) as usize];
    for (i, p) in buf.iter().enumerate() {
        let idx = i * 4;
        rgba[idx] = p.red;
        rgba[idx + 1] = p.green;
        rgba[idx + 2] = p.blue;
        rgba[idx + 3] = 255;
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, size.width, size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn screenshots_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLOUDWIND_SHOTS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("docs")
        .join("screenshots")
        .join("desktop")
}

fn populate_send_fake(w: &MainWindow) {
    let s = w.global::<SendState>();
    s.set_phone_paired(true);
    s.set_targets(ModelRc::new(VecModel::from(vec![
        SendTarget {
            id: "dev-pixel-9".into(),
            name: "Pixel 9 Pro".into(),
            subtitle: "Online".into(),
            online: true,
            can_send: true,
        },
        SendTarget {
            id: "dev-galaxy".into(),
            name: "Work Phone".into(),
            subtitle: "Queues offline".into(),
            online: false,
            can_send: true,
        },
        SendTarget {
            id: "all-phones".into(),
            name: "All paired phones".into(),
            subtitle: "2 phones".into(),
            online: true,
            can_send: true,
        },
    ])));
    s.set_target_names(ModelRc::new(VecModel::from(vec!["Pixel 9 Pro".into(), "Work Phone".into()])));
    s.set_target_ids(ModelRc::new(VecModel::from(vec!["dev-pixel-9".into(), "dev-galaxy".into()])));
    s.set_target_at(0);
    s.set_selected_target_id("dev-pixel-9".into());
    s.set_selected_target_name("Pixel 9 Pro".into());
    s.set_selected_target_hint("Online on Wi-Fi".into());
    s.set_has_selected_target(true);
    s.set_drag_active(false);
    s.set_drag_label("".into());

    s.set_outgoing(ModelRc::new(VecModel::from(vec![
        OutgoingItemView {
            id: "out-1".into(),
            kind_label: "FILE".into(),
            title: "Q4-architecture-deck.pdf".into(),
            target_name: "Pixel 9 Pro".into(),
            size_text: "14.2 MB".into(),
            status_text: "Sending · 64%".into(),
            sending: true,
            failed: false,
            progress: 0.64,
        },
        OutgoingItemView {
            id: "out-2".into(),
            kind_label: "LINK".into(),
            title: "https://slint.dev/releases/1.19".into(),
            target_name: "Work Laptop".into(),
            size_text: "32 B".into(),
            status_text: "Waiting for Work Laptop".into(),
            sending: false,
            failed: false,
            progress: 0.08,
        },
        OutgoingItemView {
            id: "out-3".into(),
            kind_label: "FILE".into(),
            title: "holiday-video.mp4".into(),
            target_name: "Work Phone".into(),
            size_text: "1.4 GB".into(),
            status_text: "The file was moved or deleted before it could be sent".into(),
            sending: false,
            failed: true,
            progress: 0.0,
        },
    ])));

    s.set_quick_count(2);
    s.set_saved_count(1);
    s.set_received_filter("all".into());
    s.set_received(ModelRc::new(VecModel::from(vec![
        ReceivedItemView {
            card: LibCard {
                id: "drop-1".into(),
                kind: "file".into(),
                title: "boarding-pass-SFO.pdf".into(),
                size: "428 KB".into(),
                ttl: "22h left".into(),
                source_mono: "PH".into(),
                source_color: slint::Color::from_rgb_u8(48, 48, 53),
                is_quick_send: true,
                can_save: true,
                ..Default::default()
            },
            is_quick: true,
        },
        ReceivedItemView {
            card: LibCard {
                id: "drop-2".into(),
                kind: "image".into(),
                title: "Coastal trail.jpg".into(),
                size: "4.6 MB".into(),
                ttl: "18h left".into(),
                source_mono: "PH".into(),
                source_color: slint::Color::from_rgb_u8(48, 48, 53),
                has_thumb: true,
                thumb: received_artwork(),
                is_quick_send: true,
                can_save: true,
                save_state: "saved".into(),
                ..Default::default()
            },
            is_quick: true,
        },
        ReceivedItemView {
            card: LibCard {
                id: "drop-3".into(),
                kind: "video".into(),
                title: "Evening walk.mp4".into(),
                size: "12 MB".into(),
                time: "Yesterday".into(),
                source_mono: "PH".into(),
                source_color: slint::Color::from_rgb_u8(48, 48, 53),
                has_thumb: true,
                thumb: received_artwork(),
                is_quick_send: true,
                ..Default::default()
            },
            is_quick: false,
        },
    ])));
}

// Synthetic landscape fixture shared by the image and video poster.
fn received_artwork() -> Image {
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(520, 280);
    for (y, row) in pixels.make_mut_slice().chunks_mut(520).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let ridge = 155.0 + (x as f32 * 0.013).sin() * 34.0 + (x as f32 * 0.029).cos() * 15.0;
            let shade = (y / 5) as u8;
            *pixel = if y < 106 {
                Rgba8Pixel::new(128 + shade, 157 + shade, 174 + shade, 255)
            } else if (y as f32) < ridge {
                Rgba8Pixel::new(65 - shade / 2, 117 - shade / 2, 133 - shade / 2, 255)
            } else {
                Rgba8Pixel::new(126 - shade / 2, 137 - shade / 2, 96 - shade / 2, 255)
            };
        }
    }
    Image::from_rgba8(pixels)
}

fn populate_send_empty(w: &MainWindow) {
    let s = w.global::<SendState>();
    s.set_phone_paired(false);
    s.set_targets(ModelRc::new(VecModel::<SendTarget>::default()));
    s.set_selected_target_id("".into());
    s.set_selected_target_name("".into());
    s.set_selected_target_hint("".into());
    s.set_has_selected_target(false);
    s.set_drag_active(false);
    s.set_drag_label("".into());
    s.set_compose_text("".into());
    s.set_outgoing(ModelRc::new(VecModel::<OutgoingItemView>::default()));
    s.set_quick_count(0);
    s.set_saved_count(0);
    s.set_received_filter("all".into());
    s.set_received(ModelRc::new(VecModel::<ReceivedItemView>::default()));
}

fn populate_devices_fake(w: &MainWindow) {
    let d = w.global::<DevicesState>();
    d.set_pc_name("Studio PC".into());
    d.set_pc_lan_info("192.168.1.42 : 47615".into());
    d.set_pc_fingerprint_short("a9f4c12e…83b70d41".into());

    d.set_phone_name("Pixel 9 Pro".into());
    d.set_phone_paired(true);
    d.set_phone_known(true);
    d.set_phone_online(true);
    d.set_phone_last_seen("Just now".into());
    d.set_phone_channel_note("Direct Wi-Fi ready".into());
    d.set_unpair_supported(true);
    d.set_paired_phones(ModelRc::new(VecModel::from(vec![PairedPhoneView {
        id: "dev-demo1234".into(),
        name: "Pixel 9 Pro".into(),
        legacy: false,
        online: true,
        last_seen: "Just now".into(),
    }])));

    let sample_code = "cloudwind://pair/eyJ2IjozLCJmIjoicTZ1cnE2dXJxNnVycTZ1cnE2dXJxNnVycTZ1cnE2dXJxNnVycTZ1cnE2cyIsInQiOiJFQkVTRXhRVkZoY1lHUm9iSEIwZUh5QWhJaU1rSlNZbiIsIm4iOiJTdHVkaW8gUEMiLCJhIjoid0tnQkJRb0FBQUkiLCJtIjoiSzdNUCJ9";
    d.set_pair_available(true);
    d.set_pair_replacing(false);
    d.set_pair_joined_name("".into());
    d.set_pair_code(sample_code.into());
    d.set_pair_display_code("K7MP-4XQ2".into());
    d.set_pair_qr(render_qr_image(sample_code, 4));
    d.set_pair_error("".into());

    let c = w.global::<ComputersState>();
    c.set_available(true);
    c.set_this_name("Studio PC".into());
    c.set_this_os("Windows".into());
    c.set_can_leave(true);
    c.set_has_other_computers(true);
    c.set_syncs_collections(true);
    c.set_connected_count(2);
    c.set_devices(ModelRc::new(VecModel::from(vec![
        computer_device("Studio Mac", "Connected", "green", "macOS", ""),
        phone_device("Pixel 9 Pro", "Connected", "green", "Android", false),
    ])));
}

fn computer_device(name: &str, status: &str, tone: &str, detail: &str, note: &str) -> DeviceView {
    DeviceView {
        id: name.into(),
        target: name.into(),
        kind: "computer".into(),
        name: name.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        note: note.into(),
        connected: tone == "green",
        needs_pairing: status == "Pair again",
        legacy: false,
        from_devices_api: false,
        can_remove: true,
        sync_collections: true,
        allow_send: true,
        allow_receive: true,
        ..Default::default()
    }
}

fn phone_device(name: &str, status: &str, tone: &str, detail: &str, legacy: bool) -> DeviceView {
    DeviceView {
        id: name.into(),
        target: name.into(),
        kind: "phone".into(),
        name: name.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        note: if legacy {
            "Update the app to sync with all your devices".into()
        } else {
            "".into()
        },
        connected: tone == "green",
        needs_pairing: false,
        iphone: detail.starts_with("iOS"),
        legacy,
        from_devices_api: false,
        can_remove: true,
        ..Default::default()
    }
}

/// Click "Largest file" open, step down twice with the keyboard, photograph it, then choose.
fn menu_shot(window: &MainWindow, out: &Path) -> anyhow::Result<()> {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let state = window.global::<ComputersState>();
    window.global::<SyncState>().set_sync_open(true);
    let chosen = Rc::new(std::cell::Cell::new(0));
    state.on_set_max_file({
        let chosen = chosen.clone();
        move |mb| chosen.set(mb)
    });
    render_window_to_png(window, 1180.0, 1240.0, &out.join("33_menu_closed.png"))?;
    let position = slint::LogicalPosition::new(986.0, MENU_Y);
    let button = PointerEventButton::Left;
    let send = |event| window.window().dispatch_event(event);
    send(WindowEvent::PointerMoved { position });
    send(WindowEvent::PointerPressed { position, button });
    send(WindowEvent::PointerReleased { position, button });
    let press = |key: Key| {
        send(WindowEvent::KeyPressed { text: key.into() });
        send(WindowEvent::KeyReleased { text: key.into() });
    };
    press(Key::DownArrow);
    render_window_to_png(window, 1180.0, 1240.0, &out.join("33_menu_open.png"))?;
    press(Key::Return);
    window.global::<SyncState>().set_sync_open(false);
    println!("menu chose {} MB (expected 1024)", chosen.get());
    Ok(())
}

/// Unified "Your devices" scenes on the Send page.
fn computers_shots(window: &MainWindow, out: &Path) -> anyhow::Result<()> {
    let shot =
        |name: &str, height: f32| render_window_to_png(window, 1180.0, height, &out.join(name));
    window.set_page("send".into());
    window
        .global::<SettingsState>()
        .set_cloud_account("signed_out".into());
    let d = window.global::<DevicesState>();
    d.set_pair_replacing(false);
    d.set_pair_joined_name("".into());
    let s = window.global::<ComputersState>();
    let reset_add = |s: &ComputersState| {
        s.set_add_mode("".into());
        s.set_step("".into());
        s.set_address("".into());
        s.set_pair_name("".into());
        s.set_pair_code("".into());
        s.set_pair_also_joining("".into());
        s.set_pair_confirm(false);
        s.set_pair_busy(false);
        s.set_pair_error("".into());
        s.set_pair_action("".into());
        s.set_pair_result("".into());
    };
    s.set_available(true);
    s.set_this_name("Studio PC".into());
    s.set_this_os("Windows".into());
    reset_add(&s);
    s.set_selected_device_id("".into());
    s.set_confirm_remove_id("".into());
    s.set_confirm_leave(false);
    s.set_sync_on(true);

    // 1. Your devices when alone
    populate_send_empty(window);
    s.set_devices(ModelRc::new(VecModel::<DeviceView>::default()));
    s.set_can_leave(false);
    s.set_has_other_computers(false);
    s.set_syncs_collections(false);
    s.set_connected_count(0);
    shot("20_devices_only_this.png", 640.0)?;

    // 2. Mixed list collapsed (connected first, then others by last seen)
    populate_send_fake(window);
    let mut mac = computer_device(
        "Studio Mac",
        "Connected",
        "green",
        "macOS",
        "Not receiving clipboard",
    );
    mac.send_note = "Studio Mac isn't receiving right now".into();

    let mut laptop = computer_device(
        "Work Laptop",
        "Offline",
        "neutral",
        "Windows · last seen 5 min ago",
        "Clipboard off",
    );
    laptop.allow_send = false;
    laptop.allow_receive = false;

    let mixed = vec![
        mac,
        phone_device("Punit's iPhone", "Connected", "green", "iOS", false),
        laptop,
        phone_device(
            "Pixel 9 Pro",
            "Offline",
            "neutral",
            "Android · last seen 2 h ago",
            false,
        ),
    ];
    s.set_devices(ModelRc::new(VecModel::from(mixed)));
    s.set_can_leave(true);
    s.set_has_other_computers(true);
    s.set_syncs_collections(true);
    s.set_connected_count(2);
    shot("21_devices_mixed_collapsed.png", 920.0)?;

    // 3. One computer expanded (3 switches + per-switch note + Remove button)
    s.set_selected_device_id("Studio Mac".into());
    shot("22_devices_computer_expanded.png", 1240.0)?;
    let sync = window.global::<SyncState>();
    let settings = window.global::<SettingsState>();
    settings.set_cloud_account("signed_in".into());
    settings.set_cloud_email("alex.morgan@example.com".into());
    settings.set_cloud_enabled(true);
    settings.set_cloud_toggle(true);
    settings.set_cloud_can_sync(true);
    settings.set_cloud_activity("Up to date · 2 min ago".into());
    settings.set_cloud_activity_tone("green".into());
    settings.set_cloud_backed_up("127 items · 1.4 GB".into());
    settings.set_cloud_free("12.6 GB".into());
    s.set_selected_device_id("Pixel 9 Pro".into());
    shot("22a_devices_page.png", 1000.0)?;
    sync.set_sync_open(true);
    shot("22b_devices_sync.png", 1400.0)?;
    sync.set_sync_open(false);
    sync.set_drive_open(true);
    shot("22b_devices_drive.png", 1400.0)?;
    sync.set_sync_open(true);
    sync.set_asking("cat:work".into());
    sync.set_drive_open(true);
    sync.set_clipboard_open(true);
    shot("22c_devices_everything_open.png", 1900.0)?;
    sync.set_asking("".into());
    sync.set_sync_open(false);
    sync.set_drive_open(false);
    sync.set_clipboard_open(false);
    settings.set_cloud_account("signed_out".into());
    settings.set_cloud_activity("".into());
    let send = window.global::<SendState>();
    send.set_drag_active(true);
    send.set_target_ids(ModelRc::new(VecModel::from(vec!["Work Laptop".into(), "all-phones".into()])));
    send.set_selected_target_id("Work Laptop".into());
    send.set_drag_label("Send 3 files".into());
    shot("22d_devices_drag.png", 760.0)?;
    send.set_drag_active(false);
    s.set_selected_device_id("Studio Mac".into());

    // 4. Remove confirmation (inside expanded Work Laptop)
    s.set_selected_device_id("Work Laptop".into());
    s.set_confirm_remove_id("Work Laptop".into());
    shot("23_devices_remove_confirm.png", 1040.0)?;
    s.set_confirm_remove_id("".into());
    s.set_selected_device_id("".into());

    // 4a. A value list, opened with a click and moved with the keyboard
    menu_shot(window, out)?;

    // 4b. Leave confirmation (in this device row)
    window.global::<FocusSpot>().set_wanted("".into());
    s.set_selected_device_id("this".into());
    shot("24a_devices_this.png", 1000.0)?;
    s.set_confirm_leave(true);
    shot("24_devices_leave_confirm.png", 760.0)?;
    s.set_confirm_leave(false);

    // 5. Legacy phone
    s.set_devices(ModelRc::new(VecModel::from(vec![
        computer_device("Studio Mac", "Connected", "green", "macOS", ""),
        phone_device(
            "Old iPhone",
            "Offline",
            "neutral",
            "iOS · last seen 1 day ago",
            true,
        ),
    ])));
    s.set_connected_count(1);
    shot("25_devices_legacy_phone.png", 760.0)?;

    // 6. Add a device open (QR + short code)
    s.set_devices(ModelRc::new(VecModel::from(vec![
        computer_device("Studio Mac", "Connected", "green", "macOS", ""),
        phone_device("Pixel 9 Pro", "Connected", "green", "Android", false),
    ])));
    s.set_connected_count(2);
    reset_add(&s);
    s.set_add_mode("show".into());
    shot("26_add_device_open.png", 760.0)?;

    // 7. Enter a code — empty (new computer alone, signed out -> Sign in with Google)
    populate_send_empty(window);
    s.set_devices(ModelRc::new(VecModel::<DeviceView>::default()));
    s.set_can_leave(false);
    s.set_has_other_computers(false);
    s.set_syncs_collections(false);
    s.set_connected_count(0);
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("code".into());
    shot("27_enter_code_empty.png", 700.0)?;

    // 8. Enter a code — checking
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("code".into());
    s.set_pair_code("K7MP-4XQ2".into());
    s.set_pair_busy(true);
    shot("28_enter_code_checking.png", 700.0)?;

    // 9. Enter a code — wrong code
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("code".into());
    s.set_pair_error("That code doesn't match. Check it on the other computer.".into());
    shot("29_enter_code_wrong.png", 700.0)?;

    // 10. Enter a code — join question with other devices
    s.set_devices(ModelRc::new(VecModel::from(vec![phone_device(
        "Pixel 9 Pro",
        "Connected",
        "green",
        "Android",
        false,
    )])));
    s.set_can_leave(true);
    s.set_syncs_collections(true);
    s.set_connected_count(1);
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("code".into());
    s.set_pair_name("Studio Mac".into());
    s.set_pair_also_joining("Also joining: iPhone, Work Laptop".into());
    s.set_pair_confirm(true);
    s.set_pair_action("Join".into());
    shot("30_enter_code_join_question.png", 740.0)?;

    // 11. Enter a code — done on another network (signed out)
    s.set_devices(ModelRc::new(VecModel::from(vec![computer_device(
        "Studio Mac",
        "Offline",
        "neutral",
        "macOS",
        "",
    )])));
    s.set_can_leave(true);
    s.set_has_other_computers(true);
    s.set_syncs_collections(true);
    s.set_connected_count(0);
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("done".into());
    s.set_pair_result(
        "They sync when both are on the same Wi-Fi. To sync from anywhere, sign in with Google on both."
            .into(),
    );
    shot("31_enter_code_done_other_network.png", 740.0)?;

    // 12. Different Google accounts
    window
        .global::<SettingsState>()
        .set_cloud_account("signed_in".into());
    s.set_devices(ModelRc::new(VecModel::<DeviceView>::default()));
    s.set_can_leave(false);
    s.set_has_other_computers(false);
    s.set_syncs_collections(false);
    s.set_connected_count(0);
    reset_add(&s);
    s.set_add_mode("enter".into());
    s.set_step("code".into());
    s.set_pair_error(
        "These devices use different Google accounts. Sign in with the same one on both.".into(),
    );
    shot("32_enter_code_different_google.png", 700.0)?;

    reset_add(&s);
    Ok(())
}

fn populate_settings_fake(w: &MainWindow) {
    // Same middle elision as the app (src/settings.rs) so path fields render their text.
    w.global::<PathDisplay>()
        .on_middle_elide(|path, max_chars| {
            let chars: Vec<char> = path.chars().collect();
            let max = max_chars.max(0) as usize;
            if chars.len() <= max {
                return path;
            }
            if max == 0 {
                return "".into();
            }
            let head = (max - 1) / 3;
            let tail = max - 1 - head;
            let mut out: String = chars[..head].iter().collect();
            out.push('…');
            out.extend(&chars[chars.len() - tail..]);
            out.into()
        });
    let s = w.global::<SettingsState>();
    s.set_supports_install(true);
    s.set_supports_drag_zone(true);
    s.set_supports_hover(true);
    s.set_shelf_available(true);
    s.set_shelf_enabled(true);
    s.set_hotkey_label("Ctrl+Shift+V".into());
    s.set_hot_zone_enabled(true);
    s.set_shelf_position("top".into());
    s.set_hover_open_enabled(true);
    s.set_hover_open_delay_ms(220.0);
    s.set_auto_reveal(true);
    s.set_link_previews(false);
    s.set_card_size("default".into());
    s.set_clipboard_capture(true);
    s.set_clipboard_max_items("500".into());
    s.set_clipboard_max_days("15".into());

    s.set_receive_dir("C:\\Users\\Sample\\Downloads\\Cloudwind".into());
    s.set_quick_send_ttl_secs(86400);

    s.set_start_on_login(true);
    s.set_installed(true);
    s.set_ui_port("47616".into());
    s.set_version("0.1.2".into());
    s.set_lan_port("47615".into());
    s.set_config_path("C:\\Users\\Sample\\.config\\cloudwind\\config.json".into());
    s.set_exe_path(
        "C:\\Users\\Sample\\AppData\\Local\\Programs\\Cloudwind\\cloudwind-app.exe".into(),
    );

    let ev = |kind: &str, message: &str, ago: &str| ActivityView {
        kind: kind.into(),
        message: message.into(),
        ago: ago.into(),
    };
    s.set_activity(ModelRc::new(VecModel::from(vec![
        ev(
            "quick",
            "Received / invoice-december-final-version-with-a-very-long-file-name-that-must-wrap.pdf",
            "2 min ago",
        ),
        ev("error", "LAN transfer: timed out waiting for phone acknowledgement", "31 min ago"),
        ev("info", "Paired a new phone", "1 h ago"),
    ])));
}

/// Long German words, Japanese, Arabic and emoji in the smallest windows: the usual 720x500 and
/// what is left of a 1280x720 screen at 200 %. Tall pictures show the whole page at that width.
fn long_text_shots(window: &MainWindow, out: &Path) -> anyhow::Result<()> {
    const GERMAN: &str = "Donaudampfschifffahrtsgesellschaftskapitänsmütze";
    const JAPANESE: &str = "東京オフィスの共有ノートパソコンと会議室の大画面";
    const ARABIC: &str = "حاسوب المكتب الرئيسي في الطابق الثالث للمراجعة";
    const EMOJI: &str = "👩‍👩‍👧‍👦 Familie 🏳️‍🌈 Fotos 📷🎉";
    window.set_least_width(400.0);
    window.set_least_height(300.0);
    let c = window.global::<ComputersState>();
    let d = window.global::<DevicesState>();
    let s = window.global::<SettingsState>();
    let send = window.global::<SendState>();
    c.set_this_name(GERMAN.into());
    d.set_pc_name(GERMAN.into());
    c.set_devices(ModelRc::new(VecModel::from(vec![
        computer_device(
            GERMAN,
            "Offline",
            "neutral",
            "Windows · last seen 5 min ago",
            "Clipboard off",
        ),
        phone_device(JAPANESE, "Connected", "green", "iOS", false),
        phone_device(ARABIC, "Pair again", "red", "Android", false),
        phone_device(EMOJI, "Connected", "green", "Android", true),
    ])));
    send.set_outgoing(ModelRc::new(VecModel::from(vec![OutgoingItemView {
        id: "out".into(),
        title: format!("{GERMAN} {ARABIC}.pdf").into(),
        target_name: JAPANESE.into(),
        size_text: "14.2 MB".into(),
        status_text: "Sending · 64%".into(),
        sending: true,
        progress: 0.64,
        ..Default::default()
    }])));
    s.set_excluded_apps(ModelRc::new(VecModel::from(vec![
        format!("{GERMAN}.exe").into(),
        "KeePass.exe".into(),
        format!("{JAPANESE}.exe").into(),
        format!("{ARABIC}.exe").into(),
    ])));
    s.set_collection_shortcuts(ModelRc::new(VecModel::from(
        [GERMAN, JAPANESE, ARABIC, EMOJI]
            .map(|name| ShortcutRowView {
                id: name.into(),
                name: name.into(),
                open: "Ctrl+Alt+Shift+Win+F12".into(),
                capture: "Ctrl+Alt+I".into(),
                ..Default::default()
            })
            .to_vec(),
    )));
    s.set_open_all_label("Ctrl+Alt+Shift+A".into());
    s.set_advanced_open(true);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email(format!("{}@example.com", GERMAN.to_lowercase()).into());
    s.set_cloud_enabled(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Up to date · 2 min ago".into());
    s.set_cloud_backed_up("120 items · 9.8 GB · 4 waiting · 3 over the limit".into());
    s.set_cloud_free("0.4 GB".into());

    for dark in [false, true] {
        window.global::<DesktopTheme>().set_dark(dark);
        for (page, tall) in [
            ("Send", 1900.0),
            ("Shelf", 1500.0),
            ("Clipboard", 900.0),
            ("Shortcuts", 900.0),
            ("About", 900.0),
        ] {
            window.set_page(if page == "Send" { "send" } else { "settings" }.into());
            if page != "Send" {
                s.set_category(page.into());
            }
            for (width, height, name) in [
                (640.0, 312.0, "low"),
                (640.0, tall, "w640"),
                (720.0, tall, "w720"),
            ] {
                // One theme is enough for the low window.
                if dark && name != "w720" {
                    continue;
                }
                let theme = if dark { "dark" } else { "light" };
                let file = format!("{}_{name}_{theme}.png", page.to_lowercase());
                render_window_to_png(window, width, height, &out.join(file))?;
            }
        }
    }

    // The questions and cards that open on a page.
    window.global::<DesktopTheme>().set_dark(false);
    window.set_page("send".into());
    let shot = |name: &str, height: f32| {
        render_window_to_png(
            window,
            640.0,
            height,
            &out.join(format!("{name}_w640_light.png")),
        )
    };
    c.set_selected_device_id(GERMAN.into());
    c.set_confirm_remove_id(GERMAN.into());
    shot("remove", 1240.0)?;
    c.set_confirm_remove_id("".into());
    shot("device", 1240.0)?;
    c.set_selected_device_id("this".into());
    c.set_add_mode("show".into());
    shot("add", 700.0)?;
    c.set_add_mode("enter".into());
    c.set_step("code".into());
    c.set_pair_name(GERMAN.into());
    c.set_pair_also_joining(format!("Also joining: {JAPANESE}, {ARABIC}").into());
    c.set_pair_confirm(true);
    c.set_pair_action("Join".into());
    shot("join", 700.0)?;
    c.set_add_mode("".into());
    s.set_cloud_confirming(true);
    shot("cloud_question", 1900.0)?;
    s.set_cloud_confirming(false);
    s.set_cloud_editing(true);
    shot("cloud_limits", 1900.0)?;
    s.set_cloud_editing(false);
    Ok(())
}

fn populate_sync_fake(window: &MainWindow) {
    let row = |id: &str, label: &str, rgb: Option<(u8, u8, u8)>, shared: bool, cloud: bool, locked: bool| LibSyncRow {
        id: id.into(),
        label: label.into(),
        color: rgb.map(|(r, g, b)| slint::Color::from_rgb_u8(r, g, b)).unwrap_or_default(),
        has_color: rgb.is_some(),
        shared,
        cloud,
        locked,
    };
    let state = window.global::<LibraryState>();
    state.set_sync_rows(ModelRc::new(VecModel::from(vec![
        row("history", "All", None, true, false, false),
        row("cat:insp", "Inspiration", Some((0xc8, 0x6b, 0x52)), true, true, false),
        row("cat:work", "Work notes", Some((0x3d, 0x6d, 0xb5)), true, true, false),
        row("cat:recipes", "Recipes", Some((0x4c, 0x8a, 0x5e)), true, true, false),
        row("cat:private", "Private", None, true, true, true),
        row("cat:grain", "Grain", Some((0xb3, 0x8a, 0x3a)), false, true, false),
    ])));
    state.set_sync_summary("All and 4 of 5 collections".into());
}

fn main() -> anyhow::Result<()> {
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .expect("install headless software platform");

    let out = screenshots_dir();
    fs::create_dir_all(&out)?;

    let window = MainWindow::new()?;
    brand::attach(&window);
    populate_send_fake(&window);
    populate_devices_fake(&window);
    populate_settings_fake(&window);
    populate_sync_fake(&window);
    window.show()?;

    if let Some(scene @ ("computers" | "computers-light")) = std::env::args().nth(1).as_deref() {
        window
            .global::<DesktopTheme>()
            .set_dark(scene == "computers");
        return computers_shots(&window, &out);
    }

    if std::env::args().nth(1).as_deref() == Some("long-text") {
        return long_text_shots(&window, &out);
    }

    if std::env::args().nth(1).as_deref() == Some("cloud-backup") {
        return cloud_backup_shots(&window, &out);
    }

    let settings_only = std::env::args().nth(1).as_deref() == Some("settings");
    window.global::<TitleBarState>().set_maximized(false);
    window.global::<DesktopTheme>().set_dark(false);

    let settings = window.global::<SettingsState>();
    settings.set_open_all_label("Alt+Shift+A".into());
    settings.set_capture_label("Alt+Shift+C".into());
    settings.set_screenshot_label("Alt+Shift+S".into());
    settings.set_paste_stack_label("Alt+Shift+P".into());
    settings.set_cert_fingerprint("f03b369bf92fb5bf9f9bfbd4415c2c9c077a2a5f".into());
    let row = |id: &str, name: &str, open: &str, capture: &str| ShortcutRowView {
        id: id.into(),
        name: name.into(),
        open: open.into(),
        capture: capture.into(),
        screenshot: "".into(),
        keep_out_of_all: false,
    };
    settings.set_collection_shortcuts(ModelRc::new(VecModel::from(vec![
        row("insp", "Inspiration", "", "Ctrl+Alt+I"),
        row("grain", "Grain", "Alt+Shift+G", ""),
        row("work", "Work notes", "", ""),
    ])));

    // Light Mode captures
    window.set_page("settings".into());
    for (category, name, width, height) in [
        ("Shelf", "04_shelf_light.png", 1180.0, 1400.0),
        ("Clipboard", "05_clipboard_light.png", 1180.0, 760.0),
        ("Shortcuts", "06_shortcuts_light.png", 1180.0, 760.0),
        ("About", "08_about_light.png", 1180.0, 760.0),
    ] {
        settings.set_category(category.into());
        render_window_to_png(&window, width, height, &out.join(name))?;
    }

    // Send collapsed (default) and Send with expanded Add a device card
    window.set_page("send".into());
    window.global::<ComputersState>().set_add_mode("".into());
    render_window_to_png(&window, 820.0, 760.0, &out.join("02_send_light.png"))?;
    window
        .global::<ComputersState>()
        .set_add_mode("show".into());
    render_window_to_png(&window, 820.0, 760.0, &out.join("03_send_qr_light.png"))?;

    // Dark Mode captures
    window.global::<DesktopTheme>().set_dark(true);
    window.set_page("settings".into());
    settings.set_category("Shelf".into());
    render_window_to_png(&window, 1180.0, 1400.0, &out.join("09_shelf_dark.png"))?;
    window.set_page("send".into());
    window
        .global::<ComputersState>()
        .set_add_mode("show".into());
    render_window_to_png(&window, 820.0, 760.0, &out.join("10_send_qr_dark.png"))?;

    if settings_only {
        return Ok(());
    }

    computers_shots(&window, &out)
}

fn cloud_backup_shots(window: &MainWindow, out: &Path) -> anyhow::Result<()> {
    window.set_page("send".into());
    let s = window.global::<SettingsState>();
    window.global::<SyncState>().set_drive_open(true);
    s.set_cloud_file_gb("2".into());
    s.set_cloud_total_gb("10".into());
    s.set_cloud_reserve_gb("1".into());

    let reset = |s: &SettingsState| {
        s.set_cloud_email("".into());
        s.set_cloud_activity("".into());
        s.set_cloud_activity_tone("neutral".into());
        s.set_cloud_backed_up("".into());
        s.set_cloud_free("".into());
        s.set_cloud_message("".into());
        s.set_cloud_enabled(false);
        s.set_cloud_can_sync(false);
        s.set_cloud_toggle(false);
        s.set_cloud_deleting(false);
        s.set_cloud_delete_pending(false);
        s.set_cloud_busy(false);
        s.set_cloud_confirming(false);
        s.set_cloud_turning_off(false);
        s.set_cloud_editing(false);
    };

    window.global::<DesktopTheme>().set_dark(true);

    // 1. Signed out
    reset(&s);
    s.set_cloud_account("signed_out".into());
    render_window_to_png(window, 820.0, 680.0, &out.join("cb_01_signed_out_dark.png"))?;

    // 2. Waiting for browser
    reset(&s);
    s.set_cloud_account("waiting_for_browser".into());
    s.set_cloud_activity("Finish signing in in your browser.".into());
    s.set_cloud_activity_tone("blue".into());
    render_window_to_png(
        window,
        820.0,
        680.0,
        &out.join("cb_02_waiting_browser_dark.png"),
    )?;

    // 3. Syncing
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("alex.morgan@example.com".into());
    s.set_cloud_enabled(true);
    s.set_cloud_can_sync(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Syncing…".into());
    s.set_cloud_activity_tone("blue".into());
    s.set_cloud_backed_up("124 items · 1.4 GB · 3 waiting".into());
    s.set_cloud_free("12.6 GB".into());
    render_window_to_png(window, 820.0, 720.0, &out.join("cb_03_syncing_dark.png"))?;

    // 4. Up to date (dark + light)
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("alex.morgan@example.com".into());
    s.set_cloud_enabled(true);
    s.set_cloud_can_sync(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Up to date · 2 min ago".into());
    s.set_cloud_activity_tone("green".into());
    s.set_cloud_backed_up("127 items · 1.4 GB".into());
    s.set_cloud_free("12.6 GB".into());
    render_window_to_png(window, 820.0, 720.0, &out.join("cb_04_up_to_date_dark.png"))?;
    window.global::<DesktopTheme>().set_dark(false);
    render_window_to_png(
        window,
        820.0,
        720.0,
        &out.join("cb_04_up_to_date_light.png"),
    )?;
    window.global::<DesktopTheme>().set_dark(true);

    // 5. Error with long email + long error message + narrow window (720px)
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email(
        "alexandra.montgomery.design.studio+slipstream@very-long-company-domain.example.com".into(),
    );
    s.set_cloud_enabled(true);
    s.set_cloud_can_sync(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Some changes could not sync.".into());
    s.set_cloud_activity_tone("red".into());
    s.set_cloud_backed_up("120 items · 9.8 GB · 4 waiting · 3 over the limit".into());
    s.set_cloud_free("0.4 GB".into());
    s.set_cloud_message("Google Drive returned a temporary server error while uploading large attachments. Slipstream will keep trying automatically.".into());
    render_window_to_png(
        window,
        720.0,
        760.0,
        &out.join("cb_05_error_narrow_dark.png"),
    )?;

    // 6. Sign in again
    reset(&s);
    s.set_cloud_account("sign_in_again".into());
    s.set_cloud_activity("Sign in again to resume cloud backup.".into());
    s.set_cloud_activity_tone("red".into());
    render_window_to_png(
        window,
        820.0,
        680.0,
        &out.join("cb_06_sign_in_again_dark.png"),
    )?;

    // 7. Delete failed / retry deletion
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("alex.morgan@example.com".into());
    s.set_cloud_delete_pending(true);
    s.set_cloud_activity("Could not finish deleting the backup. You can retry.".into());
    s.set_cloud_activity_tone("red".into());
    s.set_cloud_message("Sign in to the Google account whose backup you were deleting.".into());
    render_window_to_png(
        window,
        820.0,
        720.0,
        &out.join("cb_07_delete_pending_dark.png"),
    )?;

    // 8. Sign out / delete backup confirmation
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("alex.morgan@example.com".into());
    s.set_cloud_enabled(true);
    s.set_cloud_can_sync(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Up to date · 2 min ago".into());
    s.set_cloud_activity_tone("green".into());
    s.set_cloud_backed_up("127 items · 1.4 GB".into());
    s.set_cloud_free("12.6 GB".into());
    s.set_cloud_confirming(true);
    render_window_to_png(
        window,
        820.0,
        760.0,
        &out.join("cb_08_sign_out_confirm_dark.png"),
    )?;

    // 9. Limits editing
    s.set_cloud_confirming(false);
    s.set_cloud_editing(true);
    render_window_to_png(
        window,
        820.0,
        780.0,
        &out.join("cb_09_limits_edit_dark.png"),
    )?;

    // 10. Signed in to a different Google account: the warning (dark + light)
    reset(&s);
    s.set_cloud_account("signed_in".into());
    s.set_cloud_email("sam.lee@example.com".into());
    s.set_cloud_enabled(true);
    s.set_cloud_toggle(true);
    s.set_cloud_activity("Waiting for your answer below.".into());
    s.set_cloud_switching(true);
    s.set_cloud_switch_devices("Desk PC, Pixel 8".into());
    s.set_cloud_switch_unsent(
        "3 changes on this computer have not reached another device yet.".into(),
    );
    s.set_cloud_save_copy(true);
    render_window_to_png(
        window,
        820.0,
        840.0,
        &out.join("cb_10_switch_warning_dark.png"),
    )?;
    window.global::<DesktopTheme>().set_dark(false);
    render_window_to_png(
        window,
        820.0,
        840.0,
        &out.join("cb_10_switch_warning_light.png"),
    )?;
    window.global::<DesktopTheme>().set_dark(true);
    s.set_cloud_save_copy(false);
    render_window_to_png(
        window,
        820.0,
        820.0,
        &out.join("cb_11_switch_without_copy_dark.png"),
    )?;
    s.set_cloud_switching(false);
    s.set_cloud_save_copy(true);

    // 12. Restore from a copy, signed out
    reset(&s);
    s.set_cloud_account("signed_out".into());
    s.set_cloud_restore_confirming(true);
    render_window_to_png(
        window,
        820.0,
        720.0,
        &out.join("cb_12_restore_confirm_dark.png"),
    )?;
    s.set_cloud_restore_confirming(false);

    Ok(())
}
