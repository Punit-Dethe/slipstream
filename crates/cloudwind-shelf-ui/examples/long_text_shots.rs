//! The Shelf with long German words, Japanese, Arabic and emoji in every name, at high scaling,
//! in the largest text setting and on a 1280x720 screen: nothing may overlap, be cut without "…"
//! or fall out of the window.
//!
//! Usage: cargo run -p cloudwind-shelf-ui --example long_text_shots -- --out <dir>

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    secrets::SecretKind,
    CardSize, Category, CategoryId, Device, DeviceId, DeviceType, ItemStore, Lane, NewItem, Origin,
    ShelfEdge,
};
use cloudwind_shelf_ui::{ShelfController, ShelfWindow, ThemeMode, ToastKind};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalSize,
};

const FIXED_NOW: u64 = 1_800_000_000;

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static NEXT_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

struct HeadlessPlatform;

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        win.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: NEXT_SCALE.get(),
        });
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn render_to_png(path: &Path, bg: [u8; 3]) -> anyhow::Result<(u32, u32)> {
    slint::platform::update_timers_and_animations();
    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless window");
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
    let mut out = vec![0u8; (size.width * size.height * 4) as usize];
    for (i, px) in buf.iter().enumerate() {
        let inv_a = 255u16 - u16::from(px.alpha);
        out[i * 4] = px
            .red
            .saturating_add(((u16::from(bg[0]) * inv_a) / 255) as u8);
        out[i * 4 + 1] = px
            .green
            .saturating_add(((u16::from(bg[1]) * inv_a) / 255) as u8);
        out[i * 4 + 2] = px
            .blue
            .saturating_add(((u16::from(bg[2]) * inv_a) / 255) as u8);
        out[i * 4 + 3] = 255;
    }
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), size.width, size.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&out)?;
    Ok((size.width, size.height))
}

fn fit(ui: &ShelfWindow) {
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
}

const NAMES: [&str; 4] = [
    "Donaudampfschifffahrtsgesellschaftskapitänsmützenfabrik",
    "東京都渋谷区のデザイン資料とスクリーンショット集",
    "مجموعة الصور والملاحظات المهمة للمشروع الجديد",
    "👩‍👩‍👧‍👦🏳️‍🌈🚀✨ Familie & Reise 🏝️🌋🗺️ 2026",
];

fn shelf(
    edge: ShelfEdge,
    scale: f32,
    size: CardSize,
    text_delta: i16,
) -> anyhow::Result<ShelfController> {
    NEXT_SCALE.set(scale);
    let store = Arc::new(FakeStore::new());
    for (i, name) in NAMES.iter().enumerate() {
        store.upsert_category(Category {
            id: CategoryId(format!("c{i}")),
            name: (*name).into(),
            position: i as u32,
            color: None,
        })?;
    }
    for (i, name) in NAMES.iter().enumerate() {
        let age = i as u64 * 60;
        let from = || Origin::device(*name);
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            format!("{name} {name} {name}"),
            from(),
            FIXED_NOW - age - 1,
        ))?;
        store.insert(NewItem::from_file(
            Lane::Clipboard,
            format!("{name}.pdf"),
            2048,
            "application/pdf",
            None,
            from(),
            FIXED_NOW - age - 2,
        ))?;
    }
    store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://www.donaudampfschifffahrtsgesellschaft-kapitaensmuetze.example/sehr/langer/pfad",
        Origin::pc(None),
        FIXED_NOW - 500,
    ))?;
    let mut secret = NewItem::from_text(Lane::Clipboard, "hidden", Origin::pc(None), FIXED_NOW);
    secret.secret_concealed = true;
    secret.secret_kind = Some(SecretKind::ApiKey);
    store.insert(secret)?;
    let devices = NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| Device {
            id: DeviceId(format!("d{i}")),
            alias: (*name).into(),
            device_type: if i % 2 == 0 {
                DeviceType::Mobile
            } else {
                DeviceType::Desktop
            },
            online: i != 1,
            queues_offline: true,
        })
        .collect();
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new()?,
        Arc::new(FakeShelfApi::with_store(store, devices)),
        FIXED_NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_card_size(size);
    ctrl.set_card_typography(text_delta, 400);
    // The work area of a 1280x720 screen with a 48 px taskbar.
    let (w, h) = (1280.0 / scale, (720.0 - 48.0) / scale);
    if matches!(edge, ShelfEdge::Top | ShelfEdge::Bottom) {
        ctrl.set_position(edge, w, h);
    } else {
        ctrl.set_position(edge, h, w);
    }
    fit(ctrl.window());
    ctrl.window().show()?;
    ctrl.select_tab("history");
    Ok(ctrl)
}

fn main() -> anyhow::Result<()> {
    let out_dir = std::env::args().nth(2).map_or_else(
        || std::env::temp_dir().join("slipstream-long-text"),
        PathBuf::from,
    );
    fs::create_dir_all(&out_dir)?;
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .map_err(|e| anyhow::anyhow!("set_platform: {e}"))?;
    let backdrop = [36, 42, 54];

    for (name, edge, scale, size, delta) in [
        ("top_100", ShelfEdge::Top, 1.0, CardSize::Default, 0),
        (
            "top_150_large_text",
            ShelfEdge::Top,
            1.5,
            CardSize::Default,
            10,
        ),
        ("top_200", ShelfEdge::Top, 2.0, CardSize::Default, 0),
        ("top_125_xl", ShelfEdge::Top, 1.25, CardSize::Large, 10),
        ("left_100", ShelfEdge::Left, 1.0, CardSize::Default, 0),
        (
            "left_150_large_text",
            ShelfEdge::Left,
            1.5,
            CardSize::Default,
            10,
        ),
        ("left_200_xs", ShelfEdge::Left, 2.0, CardSize::Small, 0),
    ] {
        let ctrl = shelf(edge, scale, size, delta)?;
        let ui = ctrl.window();
        let shot = |what: &str| -> anyhow::Result<()> {
            fit(ctrl.window());
            render_to_png(&out_dir.join(format!("{name}_{what}.png")), backdrop)?;
            Ok(())
        };
        shot("cards")?;
        ctrl.show_toast_kind(
            ToastKind::Error,
            format!("{} konnte nicht gesendet werden", NAMES[0]),
        );
        shot("toast")?;
        ui.invoke_open_menu_for_slot(1, 200.0, 60.0);
        shot("card_menu")?;
        ui.set_category_menu_page("categories".into());
        shot("card_menu_categories")?;
        ui.set_category_menu_page("send-devices".into());
        shot("card_menu_devices")?;
        ui.set_category_menu_open(false);
        ui.invoke_open_pill_menu_for_slot(0, 100.0, 60.0);
        shot("pill_menu")?;
        ui.set_pill_menu_page("confirm-delete".into());
        shot("pill_menu_delete")?;
        ui.set_pill_menu_open(false);
        ctrl.set_filter_mode(true);
        ctrl.step_pill_transition(Duration::from_secs(1));
        shot("filters")?;
        ctrl.set_filter_mode(false);
        ui.invoke_key_preview_toggle();
        ctrl.step_preview(Duration::from_secs(1));
        shot("preview")?;
        for (what, slot) in [("preview_text", 1), ("preview_pdf", 2)] {
            ctrl.preview_card(slot);
            ctrl.step_preview(Duration::from_secs(1));
            shot(what)?;
        }
        ctrl.preview_card(1);
        ctrl.step_preview(Duration::from_secs(1));
        ui.invoke_preview_edit(true);
        ctrl.step_preview(Duration::from_secs(1));
        shot("preview_edit")?;
        ui.invoke_preview_edit_cancel();
        ctrl.close_preview();
        ctrl.step_preview(Duration::from_secs(1));
        ctrl.set_mode(cloudwind_shelf_ui::ShelfMode::Drag);
        shot("drag")?;
    }
    Ok(())
}
