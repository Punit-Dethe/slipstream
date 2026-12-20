//! Headless screenshot generator for `cloudwind-desktop` (Send, Settings + Devices,
//! custom title bar normal/maximized, and sidebar) using Slint's software renderer.
//!
//! Renders realistic fake data into `docs/screenshots/desktop/*.png` (or `$CLOUDWIND_SHOTS_DIR`)
//! without needing an OS display server.
//!
//! Usage:
//!   cargo run -p cloudwind-desktop --example desktop_screenshots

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

slint::include_modules!();

const SCALE: f32 = 2.0;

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
    let quiet = 2usize;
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

fn render_window_to_png(window: &MainWindow, width: f32, height: f32, path: &Path) -> anyhow::Result<()> {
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
            status_text: "Downloading to phone · 64%".into(),
            sending: true,
            progress: 0.64,
        },
        OutgoingItemView {
            id: "out-2".into(),
            kind_label: "LINK".into(),
            title: "https://slint.dev/releases/1.19".into(),
            target_name: "Work Phone".into(),
            size_text: "32 B".into(),
            status_text: "Queued · waiting for phone".into(),
            sending: false,
            progress: 0.08,
        },
    ])));

    s.set_quick_count(2);
    s.set_saved_count(1);
    s.set_received_filter("all".into());
    s.set_received(ModelRc::new(VecModel::from(vec![
        ReceivedItemView {
            card: LibCard {
                id: "drop-1".into(), kind: "file".into(), title: "boarding-pass-SFO.pdf".into(),
                size: "428 KB".into(), file_ext: "PDF".into(), ttl: "22h left".into(),
                ext_color: slint::Color::from_rgb_u8(218, 100, 92),
                source_mono: "PH".into(), source_color: slint::Color::from_rgb_u8(48, 48, 53),
                is_quick_send: true, can_save: true, ..Default::default()
            },
            is_quick: true,
        },
        ReceivedItemView {
            card: LibCard {
                id: "drop-2".into(), kind: "image".into(), title: "Coastal trail.jpg".into(),
                size: "4.6 MB".into(), file_ext: "JPG".into(), ttl: "18h left".into(),
                source_mono: "PH".into(), source_color: slint::Color::from_rgb_u8(48, 48, 53),
                has_thumb: true, thumb: received_artwork(),
                is_quick_send: true, can_save: true, save_state: "saved".into(), ..Default::default()
            },
            is_quick: true,
        },
        ReceivedItemView {
            card: LibCard {
                id: "drop-3".into(), kind: "video".into(), title: "Evening walk.mp4".into(),
                size: "12 MB".into(), file_ext: "MP4".into(), time: "Yesterday".into(),
                source_mono: "PH".into(), source_color: slint::Color::from_rgb_u8(48, 48, 53),
                has_thumb: true, thumb: received_artwork(),
                is_quick_send: true, ..Default::default()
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
            let ridge = 155.0 + (x as f32 * 0.013).sin() * 34.0
                + (x as f32 * 0.029).cos() * 15.0;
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

    let sample_code = "cloudwind://pair/eyJ2IjoxLCJrZXkiOiJkZW1vLXBhaXJpbmcta2V5IiwicG9ydCI6NDc2MTV9";
    d.set_pair_panel_open(true);
    d.set_pair_available(true);
    d.set_pair_code(sample_code.into());
    d.set_pair_qr(render_qr_image(sample_code, 4));
    d.set_pair_error("".into());
}

fn computer(name: &str, status: &str, tone: &str, detail: &str) -> ComputerView {
    ComputerView {
        id: name.into(),
        name: name.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        connected: tone == "green",
        needs_pairing: status == "Pair again",
        sync_collections: true,
        allow_send: true,
        allow_receive: true,
        ..Default::default()
    }
}

/// Computers on the Send page: pairing, mixed states and sync settings.
fn computers_shots(window: &MainWindow, out: &Path) -> anyhow::Result<()> {
    let shot = |name: &str, height: f32| render_window_to_png(window, 820.0, height, &out.join(name));
    window.set_page("send".into());
    window.global::<DevicesState>().set_pair_panel_open(false);
    let s = window.global::<ComputersState>();
    s.set_available(true);
    shot("20_computers_none.png", 620.0)?;

    s.set_step("list".into());
    shot("21_computers_searching.png", 620.0)?;
    let nearby = |name: &str, os: &str| NearbyComputerView {
        id: name.into(),
        name: name.into(),
        os: os.into(),
    };
    s.set_nearby(ModelRc::new(VecModel::from(vec![
        nearby("Studio Mac", "macOS"),
        nearby("Work Laptop", "Windows"),
        nearby("Living room", "Linux"),
    ])));
    shot("22_computers_nearby.png", 620.0)?;
    s.set_step("address".into());
    s.set_address("192.168.1.20".into());
    s.set_pair_error(
        "Couldn't reach 192.168.1.20. Check that both computers are on the same network and that a \
         firewall isn't blocking Slipstream. On Windows, the network must be set to Private."
            .into(),
    );
    shot("23_computers_address_unreachable.png", 660.0)?;

    s.set_pair_name("Studio Mac".into());
    s.set_pair_error("".into());
    s.set_pair_countdown("Expires in 1:52".into());
    s.set_step("code".into());
    shot("24_computers_code_empty.png", 620.0)?;
    s.set_pair_code("4821".into());
    shot("25_computers_code_entry.png", 620.0)?;
    s.set_pair_code("".into());
    s.set_pair_error("Wrong code. 4 tries left.".into());
    shot("26_computers_wrong_code.png", 620.0)?;
    s.set_pair_countdown("".into());
    s.set_pair_error("This code has expired.".into());
    s.set_pair_action("Get a new code".into());
    shot("27_computers_expired.png", 620.0)?;

    s.set_step("".into());
    s.set_incoming_name("Work Laptop".into());
    s.set_incoming_code("482 193".into());
    s.set_incoming_countdown("Expires in 1:37".into());
    shot("28_computers_incoming.png", 620.0)?;
    s.set_incoming_code("".into());

    let mut refusing = computer("Studio Mac", "Connected", "green", "macOS");
    refusing.send_note = "Studio Mac isn't receiving right now".into();
    let mut one_way = computer("Work Laptop", "Offline", "neutral", "Windows · last seen 5 min ago");
    one_way.allow_receive = false;
    s.set_computers(ModelRc::new(VecModel::from(vec![
        refusing,
        one_way,
        computer("Living room", "Pair again", "red", "Linux"),
        computer("Reception", "Needs update", "neutral", "Update Slipstream on Reception"),
        computer(
            "A computer with a really long name that has to be cut",
            "Connecting…",
            "neutral",
            "Windows",
        ),
    ])));
    s.set_confirm_unpair_id("Work Laptop".into());
    shot("29_computers_paired.png", 1240.0)?;
    s.set_confirm_unpair_id("".into());
    s.set_sync_on(false);
    s.set_computers(ModelRc::new(VecModel::from(vec![computer(
        "Studio Mac",
        "Sync is off",
        "neutral",
        "macOS",
    )])));
    shot("30_computers_sync_off.png", 620.0)
}

fn populate_settings_fake(w: &MainWindow) {
    // Same middle elision as the app (src/settings.rs) so path fields render their text.
    w.global::<PathDisplay>().on_middle_elide(|path, max_chars| {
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
    s.set_exe_path("C:\\Users\\Sample\\AppData\\Local\\Programs\\Cloudwind\\cloudwind-app.exe".into());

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

fn main() -> anyhow::Result<()> {
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .expect("install headless software platform");

    let out = screenshots_dir();
    fs::create_dir_all(&out)?;

    let window = MainWindow::new()?;
    populate_send_fake(&window);
    populate_devices_fake(&window);
    populate_settings_fake(&window);
    window.show()?;

    if std::env::args().nth(1).as_deref() == Some("computers") {
        window.global::<DesktopTheme>().set_dark(true);
        return computers_shots(&window, &out);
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
        ("Home", "01_home_light.png", 820.0, 620.0),
        ("Shelf", "04_shelf_light.png", 820.0, 990.0),
        ("Clipboard", "05_clipboard_light.png", 820.0, 700.0),
        ("Shortcuts", "06_shortcuts_light.png", 820.0, 660.0),
        ("General", "07_general_light.png", 820.0, 640.0),
    ] {
        settings.set_category(category.into());
        render_window_to_png(&window, width, height, &out.join(name))?;
    }

    // Send collapsed (default) and Send with expanded big QR
    window.set_page("send".into());
    window.global::<DevicesState>().set_pair_panel_open(false);
    render_window_to_png(&window, 820.0, 720.0, &out.join("02_send_light.png"))?;
    window.global::<DevicesState>().set_pair_panel_open(true);
    render_window_to_png(&window, 820.0, 720.0, &out.join("03_send_qr_light.png"))?;

    // Dark Mode captures
    window.global::<DesktopTheme>().set_dark(true);
    window.set_page("settings".into());
    settings.set_category("Home".into());
    render_window_to_png(&window, 820.0, 620.0, &out.join("08_home_dark.png"))?;
    settings.set_category("Shelf".into());
    render_window_to_png(&window, 820.0, 990.0, &out.join("09_shelf_dark.png"))?;
    window.set_page("send".into());
    window.global::<DevicesState>().set_pair_panel_open(true);
    render_window_to_png(&window, 820.0, 720.0, &out.join("10_send_qr_dark.png"))?;

    if settings_only {
        return Ok(());
    }

    computers_shots(&window, &out)
}
