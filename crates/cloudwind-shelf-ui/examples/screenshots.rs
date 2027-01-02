//! Headless screenshot generator for Cloudwind Shelf using Slint's software renderer.
//!
//! Renders every UI state and theme into `docs/screenshots/shelf/*.png` without needing an OS
//! display server.
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example screenshots

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore, CAT_ASSETS, CAT_COLORS, CAT_INSPIRATIONS, CAT_PROMPTS},
    Lane, LinkMeta, NewItem, Origin, SendProgress, SendState, ShelfApi, ShelfEdge, SourceApp,
};
use cloudwind_shelf_core::{CardSize, CategoryId, ItemId, ItemStore, SecretKind, ShelfSize};
use cloudwind_shelf_ui::{
    configure_status_notch, configure_status_notch_theme, CardMetrics, ShelfController, ShelfMode,
    ShelfWindow, StatusNotch, StatusNotchMotion, StatusNotice, ThemeMode,
};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter,
    },
    ComponentHandle, LogicalSize, Model,
};

#[path = "../tests/locked_api/mod.rs"]
mod locked_api;

const SCALE: f32 = 2.0;
const PAD_X: u32 = 36;
const PAD_BOTTOM: u32 = 36;
const FIXED_NOW: u64 = 1_800_000_000;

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

fn screenshot_window() -> anyhow::Result<ShelfWindow> {
    let ui = ShelfWindow::new()?;
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    Ok(ui)
}

/// A window at a given card size with its own store, for the card showcase shots.
fn showcase(store: Arc<FakeStore>, size: CardSize) -> anyhow::Result<ShelfController> {
    let ui = ShelfWindow::new()?;
    ui.global::<CardMetrics>().set_size(match size {
        CardSize::Small => 0,
        CardSize::Default => 1,
        CardSize::Large => 2,
    });
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    let api = Arc::new(FakeShelfApi::with_store(store, vec![]));
    let ctrl = ShelfController::attach_deterministic(ui, api as Arc<dyn ShelfApi>, FIXED_NOW);
    ctrl.set_reduced_motion(true);
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.window().show()?;
    ctrl.select_tab("history");
    Ok(ctrl)
}

/// A soft two-tone gradient PNG with a gentle wobble, standing in for a photo or page preview.
fn write_photo(dir: &Path, name: &str, top: [u8; 3], bottom: [u8; 3]) -> anyhow::Result<PathBuf> {
    let (w, h) = (296u32, 224u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let t = y as f32 / h as f32;
            let wobble = ((x as f32 / 23.0).sin() * 10.0) as i32;
            for c in 0..3 {
                let v = top[c] as f32 + (bottom[c] as f32 - top[c] as f32) * t;
                px.push((v as i32 + wobble).clamp(0, 255) as u8);
            }
            px.push(255);
        }
    }
    let path = dir.join(name);
    let mut enc = png::Encoder::new(BufWriter::new(File::create(&path)?), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&px)?;
    Ok(path)
}

fn render_window_to_png(path: &Path, light_backdrop: bool) -> anyhow::Result<()> {
    render_edge_to_png(path, light_backdrop, ShelfEdge::Top)
}

/// Mount the shelf on `edge` for a work area of `along` x `depth` logical px and resize the
/// headless window to the new canvas, as the agent does before placing the HWND.
fn mount(ctrl: &ShelfController, edge: ShelfEdge, along: f32, depth: f32) {
    ctrl.set_position(edge, along, depth);
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
}

/// Like [`render_window_to_png`], with the notch flush against `edge` of the backdrop.
fn render_edge_to_png(path: &Path, light_backdrop: bool, edge: ShelfEdge) -> anyhow::Result<()> {
    // Advance timers/animations once before rendering.
    slint::platform::update_timers_and_animations();

    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window must exist");
    let panel = win.size();

    // Ensure full redraw on every capture.
    win.request_redraw();
    let mut panel_buf = vec![
        PremultipliedRgbaColor {
            alpha: 0,
            red: 0,
            green: 0,
            blue: 0,
        };
        (panel.width * panel.height) as usize
    ];
    win.draw_if_needed(|renderer| {
        renderer.render(&mut panel_buf, panel.width as usize);
    });

    // Composite the notch against a desktop backdrop, flush with its mounted edge.
    let (out_w, out_h, off_x, off_y) = match edge {
        ShelfEdge::Top => (panel.width + PAD_X * 2, panel.height + PAD_BOTTOM, PAD_X, 0),
        ShelfEdge::Bottom => (
            panel.width + PAD_X * 2,
            panel.height + PAD_BOTTOM,
            PAD_X,
            PAD_BOTTOM,
        ),
        ShelfEdge::Left => (panel.width + PAD_BOTTOM, panel.height + PAD_X * 2, 0, PAD_X),
        ShelfEdge::Right => (
            panel.width + PAD_BOTTOM,
            panel.height + PAD_X * 2,
            PAD_BOTTOM,
            PAD_X,
        ),
    };
    let mut out_rgba = vec![0u8; (out_w * out_h * 4) as usize];

    for y in 0..out_h {
        let ny = y as f32 / out_h as f32;
        for x in 0..out_w {
            let nx = x as f32 / out_w as f32;
            let (r, g, b) = if light_backdrop {
                // Soft daylight desktop gradient
                let t = (nx * 0.45 + ny * 0.65).clamp(0.0, 1.0);
                (
                    214.0 + (186.0 - 214.0) * t,
                    224.0 + (206.0 - 224.0) * t,
                    238.0 + (228.0 - 238.0) * t,
                )
            } else {
                // Slate desktop backdrop with enough contrast to show the flares.
                let t = (nx * 0.5 + ny * 0.7).clamp(0.0, 1.0);
                (
                    24.0 + (14.0 - 24.0) * t,
                    30.0 + (18.0 - 30.0) * t,
                    44.0 + (28.0 - 44.0) * t,
                )
            };

            let idx = ((y * out_w + x) * 4) as usize;
            out_rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 3] = 255;
        }
    }

    // Alpha-blend premultiplied panel pixels onto the backdrop
    for y in 0..panel.height {
        for x in 0..panel.width {
            let p = panel_buf[(y * panel.width + x) as usize];
            if p.alpha == 0 {
                continue;
            }
            let ox = x + off_x;
            let oy = y + off_y;
            let idx = ((oy * out_w + ox) * 4) as usize;
            let inv_a = 255u16 - p.alpha as u16;
            let blend = |fg_pm: u8, bg: u8| -> u8 {
                let v = fg_pm as u16 + (bg as u16 * inv_a + 127) / 255;
                v.min(255) as u8
            };
            out_rgba[idx] = blend(p.red, out_rgba[idx]);
            out_rgba[idx + 1] = blend(p.green, out_rgba[idx + 1]);
            out_rgba[idx + 2] = blend(p.blue, out_rgba[idx + 2]);
            out_rgba[idx + 3] = 255;
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, out_w, out_h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&out_rgba)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn pending_file_shots(out: &Path) -> anyhow::Result<()> {
    use cloudwind_shelf_core::{Kind, Payload};
    let store = Arc::new(FakeStore::new());
    let artwork = tempfile::tempdir()?;
    let thumb = write_studio_landscape(artwork.path(), "studio.png")?;
    for (kind, name, mime, size) in [
        (Kind::Image, "Studio.jpg", "image/jpeg", 740_000),
        (Kind::Video, "Workshop.mp4", "video/mp4", 83_400_000),
        (Kind::File, "Agenda.pdf", "application/pdf", 181_000),
    ] {
        let mut item = NewItem::from_text(Lane::Clipboard, "", Origin::pc(None), FIXED_NOW);
        item.kind = kind;
        item.payload = Payload::PendingFile {
            name: name.into(),
            size,
            mime: mime.into(),
            sha256: "0".repeat(64),
        };
        if kind == Kind::Image {
            item.thumb = Some(thumb.clone());
        }
        store.insert(item)?;
    }
    let ctrl = showcase(store, CardSize::Default)?;
    let ui = ctrl.window();
    for (theme, light, name) in [
        (ThemeMode::Dark, false, "pending-files-dark.png"),
        (ThemeMode::Light, true, "pending-files-light.png"),
    ] {
        ctrl.set_theme(theme);
        let cards = ui.get_visible_cards();
        for i in 0..cards.row_count() {
            if let Some(mut card) = cards.row_data(i) {
                if card.kind == cloudwind_shelf_ui::CardKind::Video {
                    card.download_progress = 0.54;
                    cards.set_row_data(i, card);
                }
            }
        }
        render_window_to_png(&out.join(name), light)?;
    }
    Ok(())
}

fn screenshots_dir() -> PathBuf {
    // `CLOUDWIND_SHOTS_DIR` renders somewhere else (e.g. a scratch dir for before/after diffs).
    if let Some(dir) = std::env::var_os("CLOUDWIND_SHOTS_DIR") {
        return PathBuf::from(dir);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("docs")
        .join("screenshots")
        .join("shelf")
}

fn all_account_shots(out: &Path) -> anyhow::Result<()> {
    let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    let ctrl = ShelfController::attach_deterministic(screenshot_window()?, api, FIXED_NOW);
    ctrl.set_reduced_motion(true);
    let window = ctrl.window();
    window.show()?;
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    let x = window.get_tab_clip_x() + 155.0;
    let y = window.get_tab_row_y() + window.get_tab_row_height() + 4.0;
    window.invoke_open_pill_menu_for_slot(0, x, y);
    render_window_to_png(&out.join("all-menu.png"), false)?;
    window.set_pill_menu_open(false);

    ctrl.select_tab(CAT_COLORS);
    let slot = window
        .get_visible_cards()
        .iter()
        .position(|card| card.multiple_places)
        .expect("sample item in All and a collection");
    window.on_menu_canvas_changed({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window.window().set_size(LogicalSize::new(
                    window.get_shelf_canvas_width(),
                    window.get_shelf_canvas_height(),
                ));
            }
        }
    });
    window.invoke_open_menu_for_slot(slot as i32, 310.0, 105.0);
    render_edge_to_png(&out.join("delete-everywhere.png"), false, ShelfEdge::Top)?;
    Ok(())
}

/// Every state of a locked collection, in both themes and on a side edge.
fn lock_shots(out: &Path) -> anyhow::Result<()> {
    let api = Arc::new(locked_api::LockedApi::new());
    let keys = CategoryId::from("Keys");
    let ctrl = ShelfController::attach_deterministic(
        screenshot_window()?,
        Arc::clone(&api) as Arc<dyn ShelfApi>,
        locked_api::NOW,
    );
    ctrl.set_reduced_motion(true);
    let window = ctrl.window();
    window.show()?;
    window.set_unlock_name("Windows Hello".into());
    api.lock_collection(&keys)?;
    for (edge, theme, light, name) in [
        (ShelfEdge::Top, ThemeMode::Dark, false, "dark"),
        (ShelfEdge::Top, ThemeMode::Light, true, "light"),
        (ShelfEdge::Left, ThemeMode::Dark, false, "left"),
    ] {
        ctrl.set_theme(theme);
        let (w, h) = if edge == ShelfEdge::Top { (1920.0, 1032.0) } else { (1032.0, 1920.0) };
        mount(&ctrl, edge, w, h);
        let shot = |state: &str| {
            let file = out.join(format!("lock-{name}-{state}.png"));
            if edge == ShelfEdge::Top {
                render_window_to_png(&file, light)
            } else {
                render_edge_to_png(&file, light, edge)
            }
        };
        let menu = |id: &str, state: &str, page: &str| {
            let slot = window.get_tabs().iter().position(|tab| tab.id == id).unwrap();
            let y = window.get_tab_row_y() + window.get_tab_row_height() + 4.0;
            window.invoke_open_pill_menu_for_slot(slot as i32, window.get_tab_clip_x() + 60.0, y);
            window.set_pill_menu_page(page.into());
            shot(state)?;
            window.set_pill_menu_open(false);
            anyhow::Ok(())
        };
        ctrl.suspend();
        ctrl.resume();
        ctrl.select_tab("history");
        ctrl.select_tab("Keys");
        shot("closed")?;
        menu("Keys", "menu-closed", "main")?;
        menu("Work", "menu-lock", "lock")?;
        api.open_locked_collections()?;
        ctrl.select_tab("history");
        ctrl.select_tab("Keys");
        ctrl.suspend();
        api.open_locked_collections()?;
        ctrl.resume();
        shot("open")?;
        menu("Keys", "menu-open", "main")?;
        ctrl.suspend();
        api.no_key.store(true, std::sync::atomic::Ordering::SeqCst);
        ctrl.resume();
        shot("no-key")?;
        api.no_key.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    let empty = Arc::new(FakeShelfApi::with_store(Arc::new(FakeStore::new()), Vec::new()));
    let ctrl = ShelfController::attach_deterministic(screenshot_window()?, empty, FIXED_NOW);
    ctrl.window().show()?;
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_window_to_png(&out.join("history-off.png"), false)
}

fn collection_menu_shots(out: &Path) -> anyhow::Result<()> {
    let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    api.fake_store()
        .set_category_shared(&CategoryId::from(CAT_PROMPTS), false)?;
    api.fake_store()
        .set_category_cloud(&CategoryId::from(CAT_ASSETS), false)?;
    let ctrl = ShelfController::attach_deterministic(screenshot_window()?, api, FIXED_NOW);
    ctrl.set_reduced_motion(true);
    let window = ctrl.window();
    window.show()?;

    for (theme, theme_name, light) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
        for (id, state) in [
            (CAT_COLORS, "shared"),
            (CAT_PROMPTS, "private"),
            (CAT_ASSETS, "backup-off"),
        ] {
            let slot = window
                .get_tabs()
                .iter()
                .position(|tab| tab.id.as_str() == id)
                .expect("sample collection");
            let x = window.get_tab_clip_x() + 155.0;
            let y = window.get_tab_row_y() + window.get_tab_row_height() + 4.0;
            window.invoke_open_pill_menu_for_slot(slot as i32, x, y);
            fit_canvas(&ctrl);
            render_window_to_png(&out.join(format!("{theme_name}-{state}.png")), light)?;
            if state == "shared" {
                window.set_pill_menu_color_expanded(true);
                render_window_to_png(&out.join(format!("{theme_name}-open-colour.png")), light)?;
                window.set_pill_menu_color_expanded(false);
                for page in ["sync", "backup-off", "lock", "clear", "confirm-delete"] {
                    window.set_pill_menu_page(page.into());
                    let file = out.join(format!("{theme_name}-open-{page}.png"));
                    render_window_to_png(&file, light)?;
                }
            }
            window.set_pill_menu_open(false);
            fit_canvas(&ctrl);
        }
        window.invoke_open_menu_for_slot(0, 300.0, 120.0);
        fit_canvas(&ctrl);
        render_window_to_png(&out.join(format!("{theme_name}-card.png")), light)?;
        window.set_category_menu_open(false);
        fit_canvas(&ctrl);
    }

    let slot = window
        .get_tabs()
        .iter()
        .position(|tab| tab.id.as_str() == CAT_ASSETS)
        .expect("backup-off sample collection");
    for (edge, name, theme, light) in [
        (ShelfEdge::Left, "left", ThemeMode::Dark, false),
        (ShelfEdge::Right, "right", ThemeMode::Light, true),
    ] {
        ctrl.set_theme(theme);
        mount(&ctrl, edge, 1032.0, 1920.0);
        let x = if edge == ShelfEdge::Left {
            24.0
        } else {
            window.get_shelf_canvas_width() - 24.0
        };
        let y = window.get_tab_row_y() + window.get_tab_row_height() + 4.0;
        window.invoke_open_pill_menu_for_slot(slot as i32, x, y);
        fit_canvas(&ctrl);
        render_edge_to_png(
            &out.join(format!("{name}-edge-backup-off.png")),
            light,
            edge,
        )?;
        window.set_pill_menu_open(false);
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .expect("install headless software platform");

    let out_dir = screenshots_dir();
    fs::create_dir_all(&out_dir)?;

    if let Some(scale) = std::env::args().nth(1) {
        if scale == "all-accounts" {
            return all_account_shots(&out_dir);
        }
        if scale == "locks" {
            return lock_shots(&out_dir);
        }
        if scale == "category-sync-menu" {
            return collection_menu_shots(&out_dir);
        }
        if scale == "pending-files" {
            return pending_file_shots(&out_dir);
        }
        if scale == "notch-right" {
            return status_notch_shots(&out_dir, true);
        }
        if scale == "pair-notch" {
            return pair_notch_shots(&out_dir);
        }
        if scale == "secrets" {
            return secret_shots(&out_dir);
        }
        if scale == "preview-edit" {
            return preview_edit_shots(&out_dir);
        }
        if scale == "stack" || scale == "stack-panel" {
            return stack_shots(&out_dir, scale == "stack");
        }
        if scale == "cards" {
            return card_redesign_shots(&out_dir);
        }
        if scale == "figma-cards" {
            return figma_cards_shots(&out_dir);
        }
        if scale == "readme" {
            let readme_dir = out_dir.parent().unwrap_or(&out_dir).join("readme");
            return readme_shots(&readme_dir);
        }
        if scale == "grain" {
            let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
            let mut origin = Origin::pc(None);
            origin.grain_dictation_id = Some("3f2b9c1e-1b14-4ccd-8d6f-9bb73fdf4cf9".into());
            let clip = api
                .fake_store()
                .insert_grain_dictation(NewItem::from_text(
                    Lane::Clipboard,
                    "Pick up the artwork on Thursday.",
                    origin,
                    FIXED_NOW,
                ))?
                .expect("fresh dictation");
            let ctrl = ShelfController::attach_deterministic(
                screenshot_window()?,
                api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            ctrl.set_reduced_motion(true);
            ctrl.window().show()?;
            ctrl.select_tab(&clip.category.expect("Grain collection").0);
            return render_window_to_png(&out_dir.join("63_grain_collection.png"), false);
        }
        return preview_shots(&out_dir, scale.parse()?);
    }

    let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    let window = screenshot_window()?;
    let ctrl =
        ShelfController::attach_deterministic(window, api.clone() as Arc<dyn ShelfApi>, FIXED_NOW);
    ctrl.set_reduced_motion(true);
    ctrl.window().show()?;

    let weak = ctrl.window().as_weak();
    ctrl.window().on_menu_canvas_changed(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_size(LogicalSize::new(
                ui.get_shelf_canvas_width(),
                ui.get_shelf_canvas_height(),
            ));
        }
    });

    // 1. Normal History tab (Dark theme)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("01_history_dark.png"), false)?;
    pill_reorder_shot(&ctrl, &*api, &out_dir)?;

    // 1b. Mid-scroll History tab (verifying both left & right edge fades)
    ctrl.window().invoke_ensure_card_visible(10);
    render_window_to_png(&out_dir.join("01b_scrolled_fades.png"), false)?;
    ctrl.window().invoke_reset_scroll();

    // 2. Quick Send lane tab (showing TTL countdown badges & all media/file/text/link/color kinds)
    ctrl.select_tab("quick-send");
    render_window_to_png(&out_dir.join("02_quick_send_ttl.png"), false)?;

    ctrl.set_force_hover_index(Some(0));
    render_window_to_png(&out_dir.join("02b_received_hover_save.png"), false)?;
    ctrl.set_card_size(CardSize::Small);
    fit_canvas(&ctrl);
    render_window_to_png(&out_dir.join("02c_received_hover_save_small.png"), false)?;
    ctrl.set_card_size(CardSize::Default);
    fit_canvas(&ctrl);
    ctrl.set_force_hover_index(None);

    // A received card can be dropped on All while its inbox timer is visible.
    let w = ctrl.window();
    let card = w
        .get_visible_cards()
        .row_data(0)
        .expect("visible Quick Send card");
    ctrl.set_dragged_card_for_test(Some(&ItemId(card.id.to_string())));
    let y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
    let x = (0..w.get_tab_clip_width() as u32)
        .map(|x| w.get_tab_clip_x() + x as f32)
        .find(|&x| ctrl.card_drop_tab_at(x, y).as_deref() == Some("history"))
        .expect("All drop target");
    ctrl.card_drag_over(x, y);
    render_window_to_png(&out_dir.join("02d_received_drag_to_all.png"), false)?;
    ctrl.set_dragged_card_for_test(None);

    // 3. Type-filter mode (Grid toggle): present types only, selected filter, filter + search,
    //    and mid-animation staggered fade-out / fade-in frames.
    ctrl.select_tab("history");
    ctrl.set_filter_mode(true);
    render_window_to_png(&out_dir.join("03a_filter_mode_all.png"), false)?;

    // Sparse collection (Inspirations has only Links + Images): absent types are omitted.
    ctrl.select_tab(CAT_INSPIRATIONS);
    render_window_to_png(&out_dir.join("03b_filter_mode_present_only.png"), false)?;

    // Selected filter ("Links" in white-selected style) on the All (History) tab.
    ctrl.select_tab("history");
    ctrl.select_type_filter(Some(cloudwind_shelf_core::TypeFilter::Link));
    render_window_to_png(&out_dir.join("03c_filter_selected.png"), false)?;

    // Filter + Search combined ("Links" + "Firefox").
    ctrl.set_search("Firefox");
    render_window_to_png(&out_dir.join("03d_filter_selected_with_search.png"), false)?;
    ctrl.set_search("");
    ctrl.set_filter_mode(false);

    // Mid-animation frames (staggered fade-out of tabs at 75 ms, then staggered fade-in of
    // filter pills at 75 ms into the second phase).
    ctrl.set_reduced_motion(false);
    ctrl.set_filter_mode(true);
    ctrl.step_pill_transition(std::time::Duration::from_millis(75));
    render_window_to_png(&out_dir.join("03e_filter_anim_fade_out.png"), false)?;
    ctrl.step_pill_transition(std::time::Duration::from_millis(160));
    render_window_to_png(&out_dir.join("03f_filter_anim_fade_in.png"), false)?;
    ctrl.set_reduced_motion(true);

    // 3g. The Videos filter (its own pill, separate from Images).
    ctrl.select_tab("history");
    ctrl.select_type_filter(Some(cloudwind_shelf_core::TypeFilter::Video));
    render_window_to_png(&out_dir.join("03g_filter_videos.png"), false)?;
    ctrl.select_type_filter(None);
    ctrl.set_filter_mode(false);
    ctrl.set_filter_mode(false);

    // 4. Favorites tab (Star chip selected)
    ctrl.select_tab("favorites");
    render_window_to_png(&out_dir.join("04_favorites.png"), false)?;

    // 5-8. Every category tab
    ctrl.select_tab(CAT_PROMPTS);
    render_window_to_png(&out_dir.join("05_category_prompts.png"), false)?;

    ctrl.select_tab(CAT_COLORS);
    render_window_to_png(&out_dir.join("06_category_colors.png"), false)?;

    ctrl.select_tab(CAT_ASSETS);
    render_window_to_png(&out_dir.join("07_category_assets.png"), false)?;

    ctrl.select_tab(CAT_INSPIRATIONS);
    render_window_to_png(&out_dir.join("08_category_inspirations.png"), false)?;

    // 9. Search results (Colors from Figma + Links with preview & domain-only fallback from Firefox)
    ctrl.select_tab("history");
    ctrl.set_search("Figma");
    render_window_to_png(&out_dir.join("09_search_results.png"), false)?;

    ctrl.set_search("Firefox");
    render_window_to_png(&out_dir.join("09b_search_link_fallback.png"), false)?;

    // 10. Search empty state + Empty History state
    ctrl.set_search("nonexistent-query-xyz");
    render_window_to_png(&out_dir.join("10_empty_search.png"), false)?;

    // 11. Hover overlay (glass scrim + Delete / Star / Copy) on an image and a text card
    ctrl.select_tab("history");
    ctrl.set_force_hover_index(Some(1));
    render_window_to_png(&out_dir.join("11_hover_actions.png"), false)?;
    ctrl.set_card_size(CardSize::Small);
    fit_canvas(&ctrl);
    render_window_to_png(&out_dir.join("11c_hover_actions_small.png"), false)?;
    ctrl.set_card_size(CardSize::Default);
    fit_canvas(&ctrl);
    ctrl.set_force_hover_index(Some(3));
    render_window_to_png(&out_dir.join("11b_hover_actions_text.png"), false)?;
    ctrl.set_force_hover_index(None);

    // 12. Card menu (right-click / "more") open on the image card, then its category page
    ctrl.select_tab("history");
    ctrl.window().invoke_open_menu_for_slot(1, 250.0, 104.0);
    render_window_to_png(&out_dir.join("12_card_menu.png"), false)?;
    ctrl.window().set_category_menu_page("categories".into());
    render_window_to_png(&out_dir.join("12b_card_menu_categories.png"), false)?;
    ctrl.window().set_category_menu_open(false);
    ctrl.window().set_category_menu_page("main".into());

    // 12c. Quick Send menu opens at a card near the right edge.
    ctrl.select_tab("quick-send");
    ctrl.window().invoke_open_menu_for_slot(4, 900.0, 60.0);
    render_window_to_png(&out_dir.join("12c_card_menu_edge_quick_send.png"), false)?;
    ctrl.window().set_category_menu_open(false);

    // 13. Focused search field with its caret.
    ctrl.select_tab("history");
    ctrl.window().invoke_focus_search();
    render_window_to_png(&out_dir.join("13_search_focused.png"), false)?;
    ctrl.window().invoke_focus_cards();

    // 13b. Keyboard focus ring after arrow navigation (no selection UI otherwise)
    ctrl.window().set_keyboard_nav(true);
    render_window_to_png(&out_dir.join("13b_keyboard_focus.png"), false)?;
    ctrl.window().set_keyboard_nav(false);

    // 13e. Filters offered while typing.
    ctrl.window().set_keyboard_active(true);
    ctrl.window().invoke_focus_search();
    ctrl.set_search("s");
    ctrl.open_search_suggestions();
    render_window_to_png(&out_dir.join("13e_search_suggestions.png"), false)?;
    ctrl.set_search("");
    ctrl.window().invoke_focus_cards();
    ctrl.select_tab("history");
    ctrl.window().set_keyboard_active(false);

    // 13d. Search-to-jump: a query that starts a collection name offers it (Tab enters it).
    ctrl.window().set_keyboard_active(true);
    ctrl.set_search("insp");
    ctrl.window().invoke_focus_search();
    render_window_to_png(&out_dir.join("13d_search_jump_chip.png"), false)?;
    ctrl.window().invoke_focus_cards();
    ctrl.select_tab("history");
    ctrl.window().set_keyboard_active(false);

    // 14. Inline "+" Add-category flow
    ctrl.select_tab("history");
    ctrl.window().set_adding_category(true);
    ctrl.window().set_new_category_name("Design Refs".into());
    render_window_to_png(&out_dir.join("14_add_category_flow.png"), false)?;
    ctrl.window().set_adding_category(false);
    ctrl.window().set_new_category_name("".into());

    // 15. Drag mode: something dragged in from another app. The search and tab rows stay; the
    // cards give way to the dashed drop zone, with the Quick Send box on the right.
    ctrl.select_tab("history");
    ctrl.set_mode(ShelfMode::Drag);
    render_window_to_png(&out_dir.join("15_drag_mode_devices.png"), false)?;
    // 15a. Hovering a collection pill: the pill lights up, the zone says "Drop to add to collection"
    ctrl.window().set_hovered_drop_target(CAT_ASSETS.into());
    render_window_to_png(&out_dir.join("15a_drag_mode_collection_hover.png"), false)?;
    // 15e. Hovering the drop zone itself (saves to History)
    ctrl.window().set_hovered_drop_target("history".into());
    render_window_to_png(&out_dir.join("15e_drag_mode_zone_hover.png"), false)?;
    // 15b. Hovering the square Quick Send box
    ctrl.window().set_hovered_drop_target("quick-send".into());
    ctrl.window().set_send_hot_target(0);
    render_window_to_png(&out_dir.join("15b_drag_mode_quick_send_hover.png"), false)?;
    ctrl.window().set_hovered_drop_target("".into());
    ctrl.window().set_send_hot_target(-1);

    // 15d. Drag mode with 10 collections: the tab row auto-scrolls near its edges during a
    // drag so every pill stays reachable; Quick Send stays put.
    {
        use cloudwind_shelf_ui::{slint::Model, slint::ModelRc, slint::VecModel, TabChipData};
        let names = [
            "Prompts",
            "Colors",
            "Assets",
            "Inspirations",
            "Invoices",
            "Recipes",
            "Snippets",
            "Travel",
            "Screenshots",
            "Reading list",
        ];
        let saved = ctrl.window().get_tabs();
        let mut tabs: Vec<TabChipData> = saved.iter().take(1).collect();
        let (_, zero, _, _, _) = cloudwind_shelf_ui::adapter::category_pill_colors(None);
        tabs.extend(names.iter().enumerate().map(|(i, name)| TabChipData {
            id: format!("cat-shot-{i}").into(),
            label: (*name).into(),
            count: (i as i32 * 3) % 7 + 1,
            active: false,
            is_category: true,
            private_cat: false,
            cloud_off: false,
            lock: 0,
            has_color: false,
            color_hex: "".into(),
            pill_bg: zero,
            pill_hover_bg: zero,
            pill_fg: zero,
            pill_count_fg: zero,
        }));
        ctrl.window().set_tabs(ModelRc::new(VecModel::from(tabs)));
        // Lay the new pills out once (a throwaway frame) so the row knows it overflows.
        render_window_to_png(&out_dir.join("15d_drag_mode_10_categories.png"), false)?;
        // Hold the drag at the right end of the tab row, as the auto-scroll would.
        for _ in 0..200 {
            let ui = ctrl.window();
            let x = ui.get_tab_clip_x() + ui.get_tab_clip_width() - 8.0;
            ui.invoke_scroll_drop_targets(x, ui.get_tab_row_y() + 10.0);
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
        ctrl.window().set_hovered_drop_target("cat-shot-9".into());
        render_window_to_png(&out_dir.join("15d_drag_mode_10_categories.png"), false)?;
        ctrl.window().set_hovered_drop_target("".into());

        // 15f. Normal mode, same overflowing row with a collection selected (white pill) and
        // a shelf card dragged onto another collection pill (light ring).
        ctrl.set_mode(ShelfMode::Normal);
        let tabs: Vec<TabChipData> = ctrl
            .window()
            .get_tabs()
            .iter()
            .map(|mut t| {
                t.active = t.id == "cat-shot-1";
                t
            })
            .collect();
        ctrl.window().set_active_tab_id("cat-shot-1".into());
        ctrl.window().set_tabs(ModelRc::new(VecModel::from(tabs)));
        ctrl.window().set_card_drop_tab("cat-shot-3".into());
        render_window_to_png(
            &out_dir.join("15f_tab_overflow_selected_card_drop.png"),
            false,
        )?;
        ctrl.window().set_card_drop_tab("".into());
        ctrl.window().set_tabs(saved);
        ctrl.select_tab("history");
    }

    // 15g. Selection: a plain click selects one card (ring + wash, no badge, no preview); Ctrl+click
    // adds more, with order badges in on-screen order and the "Copy N" pill in the search row.
    {
        ctrl.set_mode(ShelfMode::Normal);
        ctrl.select_tab("history");
        let w = ctrl.window();
        let id_at = |index: i32| {
            w.get_visible_cards()
                .iter()
                .find(|c| c.model_index == index)
                .map(|c| c.id.clone())
                .expect("card is materialized")
        };
        w.invoke_card_clicked(id_at(1), 1, false, false);
        render_window_to_png(&out_dir.join("15g_single_click_selected.png"), false)?;
        for index in [3, 4] {
            w.invoke_card_clicked(id_at(index), index, true, false);
        }
        render_window_to_png(&out_dir.join("15g_multi_select_copy_pill.png"), false)?;

        // 15j. The selected cards are queued in shelf order.
        w.invoke_stack_toggle_card(id_at(1));
        stack_pill_shots(&ctrl, &out_dir)?;
        ctrl.set_theme(ThemeMode::Dark);
        w.invoke_stack_clear();
        w.set_toast_shown(false);

        // 15h/15i. Dragging a selected card: the Quick Send box appears immediately on drag
        // start over the far end of the row (card on the left -> box on the right), with a
        // quick smooth fade-in, then highlights when hovered.
        let dragged = ItemId(id_at(1).to_string());
        ctrl.set_reduced_motion(false);
        ctrl.set_dragged_card_for_test(Some(&dragged));
        ctrl.step_card_send(std::time::Duration::from_millis(50));
        render_window_to_png(&out_dir.join("15h2_card_drag_send_fade_in.png"), false)?;
        ctrl.step_card_send(std::time::Duration::from_millis(120));
        render_window_to_png(&out_dir.join("15h_card_drag_send_right.png"), false)?;
        ctrl.set_reduced_motion(true);
        w.set_send_hot_target(0);
        render_window_to_png(&out_dir.join("15i_card_drag_send_hover.png"), false)?;
        w.set_send_hot_target(-1);
        // 15k-15n. Several devices: closed, open over the first, over another one, and a drop on all.
        {
            use cloudwind_shelf_core::{Device, DeviceId, DeviceType};
            let real = api.devices();
            let device = |id: &str, name: &str, device_type, online| Device {
                id: DeviceId(id.into()),
                alias: name.into(),
                device_type,
                online,
                queues_offline: online,
            };
            api.set_devices(vec![
                device("mac", "MacBook", DeviceType::Desktop, true),
                device("pixel", "Pixel 8", DeviceType::Mobile, true),
                device("ipad", "iPad", DeviceType::Mobile, true),
                device("work", "Work Laptop", DeviceType::Desktop, false),
            ]);
            ctrl.refresh();
            ctrl.set_dragged_card_for_test(Some(&dragged));
            render_window_to_png(&out_dir.join("15k_devices_closed.png"), false)?;
            let y = w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0;
            let find = |target: &str| {
                (0..w.get_shelf_canvas_width() as i32)
                    .rev()
                    .find(|x| ctrl.card_drop_tab_at(*x as f32, y).as_deref() == Some(target))
            };
            find("quick-send");
            render_window_to_png(&out_dir.join("15l_devices_open.png"), false)?;
            let open = find("quick-send").and_then(|_| find("quick-send:pixel"));
            assert!(open.is_some(), "the devices are out");
            render_window_to_png(&out_dir.join("15m_devices_other.png"), false)?;
            ctrl.set_theme(ThemeMode::Light);
            render_window_to_png(&out_dir.join("15m2_devices_other_light.png"), false)?;
            ctrl.set_theme(ThemeMode::Dark);
            ctrl.set_dragged_card_for_test(None);
            ctrl.drop_cards_on_target(std::slice::from_ref(&dragged), "quick-send:*");
            render_window_to_png(&out_dir.join("15n_devices_all_sending.png"), false)?;
            // Let it finish, so that it doesn't show in the next pictures.
            for _ in 0..60 {
                if !w.get_send_status().active {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                render_window_to_png(&out_dir.join("15n_devices_all_sent.png"), false)?;
            }
            // 15o-15q. Almost a full row, more than fit, and the list of them after the drop.
            let names = [
                "MacBook", "Pixel 8", "iPad", "Work Laptop", "Studio PC", "Galaxy Tab", "Mac mini",
                "Living Room", "Old Phone", "ThinkPad", "Media PC",
            ];
            for (count, shot) in [(6, "15o_devices_full_row.png"), (11, "15p_devices_too_many.png")] {
                api.set_devices(
                    names[..count]
                        .iter()
                        .enumerate()
                        .map(|(i, name)| {
                            let phone = matches!(i, 1 | 2 | 5 | 8);
                            let kind = if phone { DeviceType::Mobile } else { DeviceType::Desktop };
                            device(name, name, kind, i != 3)
                        })
                        .collect(),
                );
                ctrl.refresh();
                ctrl.set_dragged_card_for_test(Some(&dragged));
                find("quick-send");
                find("quick-send:iPad");
                render_window_to_png(&out_dir.join(shot), false)?;
                ctrl.set_dragged_card_for_test(None);
            }
            ctrl.drop_cards_on_target(std::slice::from_ref(&dragged), "quick-send:?");
            render_window_to_png(&out_dir.join("15q_devices_pick.png"), false)?;
            w.invoke_send_pick_cancel();
            api.set_devices(real);
            ctrl.refresh();
        }
        ctrl.set_dragged_card_for_test(None);
        w.invoke_clear_selection_clicked();

        // 15j. A card on the right half of the row -> box on the left.
        let visible = (w.get_card_viewport_extent() / w.get_card_stride()).floor() as i32;
        let right = ItemId(id_at(visible - 1).to_string());
        ctrl.set_dragged_card_for_test(Some(&right));
        render_window_to_png(&out_dir.join("15j_card_drag_send_left.png"), false)?;
        ctrl.set_dragged_card_for_test(None);
    }

    // 16. Drag mode with NO devices online (disabled Quick Send box with reason)
    let saved_devices = api.devices();
    api.set_devices(vec![]);
    ctrl.refresh();
    ctrl.set_mode(ShelfMode::Drag);
    render_window_to_png(&out_dir.join("16_drag_mode_no_device.png"), false)?;
    api.set_devices(saved_devices);
    ctrl.refresh();

    // 17. Send states: waiting (queued), in progress, sent, long device name, long error (drag box + header pill)
    let waiting = SendProgress {
        state: SendState::Queued,
        bytes_sent: 0,
        bytes_total: 3_670_016,
        items_done: 0,
        items_total: 1,
    };
    let progress = |state: SendState| SendProgress {
        state,
        bytes_sent: 2_280_000,
        bytes_total: 3_670_016,
        items_done: 1,
        items_total: 2,
    };
    let long_name = "Living Room Samsung Galaxy S24 Ultra (Work Profile)";
    let long_error = SendState::Failed(
        "connection refused by 192.168.1.42:47615 (os error 10061) while uploading \
         IMG_20261204_181502_HDR_final_edit.jpg after 3 retries; the device may have \
         left the network"
            .into(),
    );
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.select_tab("history");
    ctrl.set_send_progress("Pixel 8", Some(&waiting));
    render_window_to_png(&out_dir.join("17f0_pill_waiting.png"), false)?;
    ctrl.set_send_progress("", Some(&progress(SendState::Done)));
    render_window_to_png(&out_dir.join("17f1_pill_sent_short.png"), false)?;
    ctrl.set_send_progress("", Some(&progress(SendState::Sending)));
    render_window_to_png(&out_dir.join("17f2_pill_sending_short.png"), false)?;
    ctrl.set_send_progress("Pixel 8", Some(&progress(SendState::Sending)));
    render_window_to_png(&out_dir.join("17f_pill_sending.png"), false)?;
    let mut queued_send = ctrl.window().get_send_status();
    queued_send.state_label = "Sending 1 of 3".into();
    queued_send.full_text = queued_send.state_label.clone();
    ctrl.window().set_send_status(queued_send);
    render_window_to_png(&out_dir.join("17j_sending_queue.png"), false)?;
    ctrl.set_send_progress(long_name, Some(&progress(SendState::Done)));
    render_window_to_png(&out_dir.join("17g_pill_sent_long_name.png"), false)?;
    ctrl.set_send_progress(long_name, Some(&progress(long_error.clone())));
    render_window_to_png(&out_dir.join("17h_pill_error_long.png"), false)?;
    let mut retryable = ctrl.window().get_send_status();
    retryable.can_retry = true;
    ctrl.window().set_send_status(retryable.clone());
    render_window_to_png(&out_dir.join("17h2_pill_error_retry_long.png"), false)?;
    retryable.state_label = "Couldn't send to Pixel 8".into();
    ctrl.window().set_send_status(retryable);
    render_window_to_png(&out_dir.join("17h3_pill_error_retry.png"), false)?;
    ctrl.set_send_progress(long_name, Some(&progress(long_error)));
    {
        use slint::{platform::WindowEvent, LogicalPosition};
        let ui = ctrl.window();
        let left = (ui.get_shelf_canvas_width() - ui.get_shelf_width()) / 2.0;
        let pill_x = left + ui.get_shelf_width() - 12.0 - 26.0 - 8.0 - 60.0;
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(pill_x, 25.0),
        });
        render_window_to_png(&out_dir.join("17i_pill_error_hover.png"), false)?;
        ui.window().dispatch_event(WindowEvent::PointerExited);
    }
    ctrl.set_send_progress("Pixel 8", None);

    // 18. About screen (with AboutSlint widget)
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.window().set_show_about(true);
    render_window_to_png(&out_dir.join("18_about_screen.png"), false)?;
    ctrl.window().set_show_about(false);

    // 19. Light theme now maps to the same black notch body (on a light wallpaper)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("19_theme_light_is_black.png"), true)?;
    ctrl.set_theme(ThemeMode::Dark);

    // 20. Link / long-text clamping: titles and URLs wrap to 2-3 lines, then an ellipsis
    {
        let store = api.store();
        let origin = || {
            Origin::pc(Some(SourceApp {
                name: "Firefox".into(),
                key: None,
                icon_png: None,
            }))
        };
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "Ship the notch shelf: black body, pill tabs, roomy cards, a glass hover bar, \
             a single menu for every action, smooth wheel scrolling and no more selection \
             borders. Long notes like this one must stop after three lines.",
            origin(),
            FIXED_NOW - 40,
        ))?;
        let titled = store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://www.example.com/design/continuous-corners",
            origin(),
            FIXED_NOW - 30,
        ))?;
        api.fake_store().set_link_meta(
            &titled.id,
            Some(LinkMeta {
                title: Some(
                    "Why continuous corners make every rounded rectangle on screen feel \
                     softer, calmer and more natural"
                        .into(),
                ),
                image: None,
                fetched_at: FIXED_NOW,
                ..Default::default()
            }),
        )?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://github.com/slint-ui/slint/blob/master/docs/astro/src/content/docs/reference/elements/text.mdx?plain=1#L120-L188",
            origin(),
            FIXED_NOW - 20,
        ))?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://docs.rs/slint",
            origin(),
            FIXED_NOW - 10,
        ))?;
    }
    ctrl.refresh();
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("20_link_text_clamp.png"), false)?;

    // 22-24. Real pointer events (not forced state) to verify the interaction fixes.
    {
        use slint::{platform::PointerEventButton, platform::WindowEvent, LogicalPosition};
        let ui = ctrl.window();
        let win = ui.window();
        let left = (ui.get_shelf_canvas_width() - ui.get_shelf_width()) / 2.0;
        let at = |x, y| LogicalPosition::new(left + x, y);
        // Card slot 1 spans x 172..320; cards start ~16px below the tab row at this height.
        let card_y = 94.0 + 56.0;
        win.dispatch_event(WindowEvent::PointerMoved {
            position: at(240.0, card_y),
        });
        // Move onto the Copy button of the overlay (top-right of the card).
        win.dispatch_event(WindowEvent::PointerMoved {
            position: at(302.0, 94.0 + 18.0),
        });
        render_window_to_png(&out_dir.join("22_pointer_on_overlay_button.png"), false)?;

        // Wheel: three vertical notches scroll the card row horizontally.
        for _ in 0..3 {
            win.dispatch_event(WindowEvent::PointerScrolled {
                position: at(240.0, card_y),
                delta_x: 0.0,
                delta_y: -60.0,
            });
        }
        let scrolled = ctrl.window().get_card_scroll_target();
        println!("wheel: card-scroll-target after 3 notches = {scrolled}px");
        assert!(
            scrolled > 150.0,
            "vertical wheel must scroll the cards horizontally"
        );
        render_window_to_png(&out_dir.join("23_wheel_scrolled.png"), false)?;

        // Press-drag on a card (toward bottom-left): fires drag-out, never pans the row.
        let dragged = Rc::new(RefCell::new(String::new()));
        let d = dragged.clone();
        ctrl.window()
            .on_card_drag_started(move |id| *d.borrow_mut() = id.to_string());
        win.dispatch_event(WindowEvent::PointerMoved {
            position: at(400.0, card_y),
        });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at(400.0, card_y),
            button: PointerEventButton::Left,
        });
        for step in 1..=10 {
            win.dispatch_event(WindowEvent::PointerMoved {
                position: at(400.0 - step as f32 * 20.0, card_y + step as f32 * 3.0),
            });
        }
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at(200.0, card_y + 30.0),
            button: PointerEventButton::Left,
        });
        let after = ctrl.window().get_card_scroll_target();
        println!(
            "drag: started for {:?}, scroll target {scrolled} -> {after}",
            dragged.borrow()
        );
        assert!(
            !dragged.borrow().is_empty(),
            "press-drag must start a drag-out"
        );
        assert_eq!(scrolled, after, "press-drag must not pan the card row");

        // Right-click opens the card menu at the pointer.
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at(620.0, card_y),
            button: PointerEventButton::Right,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at(620.0, card_y),
            button: PointerEventButton::Right,
        });
        assert!(
            ctrl.window().get_category_menu_open(),
            "right-click must open the card menu"
        );
        render_window_to_png(&out_dir.join("24_right_click_menu.png"), false)?;
        // Outside click dismisses it.
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at(60.0, 30.0),
            button: PointerEventButton::Left,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at(60.0, 30.0),
            button: PointerEventButton::Left,
        });
        assert!(
            !ctrl.window().get_category_menu_open(),
            "outside click must close the menu"
        );
        win.dispatch_event(WindowEvent::PointerExited);
    }

    // 21. Empty shelf state (truly empty store)
    let empty_api = Arc::new(FakeShelfApi::with_store(Arc::new(FakeStore::new()), vec![]));
    let empty_win = screenshot_window()?;
    let empty_ctrl =
        ShelfController::attach_deterministic(empty_win, empty_api as Arc<dyn ShelfApi>, FIXED_NOW);
    empty_ctrl.set_reduced_motion(true);
    empty_ctrl.set_theme(ThemeMode::Dark);
    empty_ctrl.window().show()?;
    render_window_to_png(&out_dir.join("21_empty_shelf.png"), false)?;

    // 25. Footer legibility: light photo, dark photo, light and white swatches, text, file
    {
        let dir = std::env::temp_dir().join("cloudwind-shelf-shots");
        fs::create_dir_all(&dir)?;
        let write_png = |name: &str, top: [u8; 3], bottom: [u8; 3]| -> anyhow::Result<PathBuf> {
            let (w, h) = (296u32, 224u32);
            let mut px = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let t = y as f32 / h as f32;
                    let wobble = ((x as f32 / 23.0).sin() * 10.0) as i32;
                    for c in 0..3 {
                        let v = top[c] as f32 + (bottom[c] as f32 - top[c] as f32) * t;
                        px.push((v as i32 + wobble).clamp(0, 255) as u8);
                    }
                    px.push(255);
                }
            }
            let path = dir.join(name);
            let mut enc = png::Encoder::new(BufWriter::new(File::create(&path)?), w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()?.write_image_data(&px)?;
            Ok(path)
        };
        let light = write_png("light-photo.png", [236, 244, 252], [250, 246, 236])?;
        let dark = write_png("dark-photo.png", [28, 30, 38], [8, 8, 12])?;

        use cloudwind_shelf_core::ItemStore;
        let store = Arc::new(FakeStore::new());
        let source_icons = std::env::var_os("CLOUDWIND_SHOT_ICONS_DIR").map(PathBuf::from);
        let origin = |app: &str| {
            Origin::pc(Some(SourceApp {
                name: app.into(),
                key: None,
                icon_png: source_icons
                    .as_ref()
                    .and_then(|dir| fs::read(dir.join(format!("{app}.png"))).ok())
                    .map(Into::into),
            }))
        };
        let file = |path: PathBuf, mime: &str, app: &str, age: u64| {
            NewItem::from_file(
                Lane::Clipboard,
                path,
                2_831_155,
                mime,
                None,
                origin(app),
                FIXED_NOW - age,
            )
        };
        // Oldest first: the shelf lists newest on the left.
        store.insert(file(
            PathBuf::from("Quarterly report.pdf"),
            "application/pdf",
            "Explorer",
            3600,
        ))?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "Pick up the prints before six and send the final layout to the printer.",
            origin("Notepad"),
            FIXED_NOW - 1500,
        ))?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "#FFFFFF",
            origin("Figma"),
            FIXED_NOW - 900,
        ))?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "#F5A353",
            origin("Figma"),
            FIXED_NOW - 600,
        ))?;
        store.insert(file(dark, "image/png", "Photos", 420))?;
        store.insert(file(light, "image/png", "Photos", 120))?;

        let footer_api = Arc::new(FakeShelfApi::with_store(store, vec![]));
        let footer_win = screenshot_window()?;
        let footer_ctrl = ShelfController::attach_deterministic(
            footer_win,
            footer_api as Arc<dyn ShelfApi>,
            FIXED_NOW,
        );
        footer_ctrl.set_reduced_motion(true);
        footer_ctrl.set_theme(ThemeMode::Dark);
        footer_ctrl.window().show()?;
        footer_ctrl.select_tab("history");
        render_window_to_png(&out_dir.join("25_card_footers.png"), false)?;
        footer_ctrl.set_force_hover_index(Some(0));
        render_window_to_png(
            &out_dir.join("25b_card_footers_hover_light_photo.png"),
            false,
        )?;
        if source_icons.is_some() {
            footer_ctrl.set_force_hover_index(Some(4));
            render_window_to_png(&out_dir.join("26_source_app.png"), false)?;
            footer_ctrl.set_force_hover_index(None);
            footer_ctrl.set_search("type:text Notepad");
            render_window_to_png(&out_dir.join("27_source_app_search.png"), false)?;
        }
    }

    // 30-38. Mount positions: top (the default), bottom, left and right, on a 1920 x 1080
    // monitor at 100% with a 48 px bottom taskbar (work area 1920 x 1032), plus the column
    // layout with many cards, scrolled, in drag mode, and on a 1366 x 768 display at 150%.
    {
        let pos_api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
        let pos_win = screenshot_window()?;
        let pos =
            ShelfController::attach_deterministic(pos_win, pos_api as Arc<dyn ShelfApi>, FIXED_NOW);
        pos.set_reduced_motion(true);
        pos.set_theme(ThemeMode::Dark);
        pos.window().show()?;
        pos.select_tab("history");
        let shot = |name: &str, edge| render_edge_to_png(&out_dir.join(name), false, edge);

        mount(&pos, ShelfEdge::Top, 1920.0, 1032.0);
        shot("30_position_top.png", ShelfEdge::Top)?;
        mount(&pos, ShelfEdge::Bottom, 1920.0, 1032.0);
        shot("31_position_bottom.png", ShelfEdge::Bottom)?;
        mount(&pos, ShelfEdge::Left, 1032.0, 1920.0);
        shot("32_position_left.png", ShelfEdge::Left)?;
        mount(&pos, ShelfEdge::Right, 1032.0, 1920.0);
        shot("33_position_right.png", ShelfEdge::Right)?;

        // Column with many cards, scrolled to the middle (both fades) with a keyboard focus.
        pos.select_tab("history");
        pos.window().set_keyboard_nav(true);
        pos.window().invoke_key_navigate(1);
        for _ in 0..8 {
            pos.window().invoke_key_navigate(1);
        }
        shot("34_position_right_many_scrolled.png", ShelfEdge::Right)?;
        pos.window().set_keyboard_nav(false);
        pos.window().invoke_reset_scroll();
        pos.select_tab("history");

        // Drag mode in a column: drop zone above, Quick Send at the bottom; then hovering a
        // collection pill and the Quick Send box.
        mount(&pos, ShelfEdge::Left, 1032.0, 1920.0);
        pos.set_mode(ShelfMode::Drag);
        shot("35_position_left_drag.png", ShelfEdge::Left)?;
        pos.window().set_hovered_drop_target(CAT_ASSETS.into());
        shot("35b_position_left_drag_collection.png", ShelfEdge::Left)?;
        pos.window().set_hovered_drop_target("quick-send".into());
        pos.window().set_send_hot_target(0);
        shot("35c_position_left_drag_quick_send.png", ShelfEdge::Left)?;
        pos.window().set_hovered_drop_target("".into());
        pos.window().set_send_hot_target(-1);

        // Drag mode at the bottom keeps the row layout.
        mount(&pos, ShelfEdge::Bottom, 1920.0, 1032.0);
        shot("36_position_bottom_drag.png", ShelfEdge::Bottom)?;
        pos.set_mode(ShelfMode::Normal);

        // 1366 x 768 at 150% with a bottom taskbar: 911 x 480 logical work area.
        mount(&pos, ShelfEdge::Right, 480.0, 910.0);
        shot("37_position_right_small_screen.png", ShelfEdge::Right)?;
        mount(&pos, ShelfEdge::Top, 910.0, 480.0);
        shot("38_position_top_small_screen.png", ShelfEdge::Top)?;
    }

    use cloudwind_shelf_ui::slint::Model as _;
    // 28-35. Card overhaul showcase: sizes, file families, links, colours, Quick Send timer,
    // favorites and the hover star, toasts and keyboard hints.
    {
        let dir = std::env::temp_dir().join("cloudwind-shelf-shots");
        fs::create_dir_all(&dir)?;
        let bright = write_photo(&dir, "bright-preview.png", [246, 242, 232], [214, 226, 240])?;
        let dusk = write_photo(&dir, "dusk-photo.png", [92, 70, 120], [24, 18, 40])?;
        let app = |name: &str| {
            Origin::pc(Some(SourceApp {
                name: name.into(),
                key: None,
                icon_png: None,
            }))
        };
        let clip = || Origin::pc(None);
        let link_with = |store: &FakeStore,
                         url: &str,
                         title: Option<&str>,
                         image: Option<&PathBuf>,
                         age: u64|
         -> anyhow::Result<()> {
            let it = store.insert(NewItem::from_text(
                Lane::Clipboard,
                url,
                app("Microsoft Edge"),
                FIXED_NOW - age,
            ))?;
            if title.is_some() || image.is_some() {
                store.set_link_meta(
                    &it.id,
                    Some(LinkMeta {
                        title: title.map(str::to_owned),
                        image: image.cloned(),
                        fetched_at: FIXED_NOW,
                        ..Default::default()
                    }),
                )?;
            }
            Ok(())
        };

        // 28. The same mix at each card size (oldest first; newest shows on the left).
        let mixed = || -> anyhow::Result<Arc<FakeStore>> {
            let store = Arc::new(FakeStore::new());
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "#F5A353",
                app("Figma"),
                FIXED_NOW - 4000,
            ))?;
            store.insert(NewItem::from_file(
                Lane::Clipboard,
                PathBuf::from("Q3 board deck final.pptx"),
                8_400_000,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                None,
                app("File Explorer"),
                FIXED_NOW - 3000,
            ))?;
            store.insert(NewItem::from_file(
                Lane::Clipboard,
                dusk.clone(),
                2_831_155,
                "image/png",
                None,
                app("Photos"),
                FIXED_NOW - 2400,
            ))?;
            link_with(
                &store,
                "https://github.com/slint-ui/slint/blob/master/docs/reference/text.md",
                None,
                None,
                1800,
            )?;
            link_with(
                &store,
                "https://www.dock.cool/",
                Some("A useful Dock for live widgets."),
                Some(&bright),
                900,
            )?;
            store.insert(NewItem::from_text(Lane::Clipboard, "Tasks, Notes & Calendar. One beautiful app for planning the week, with reminders that follow you between devices.", clip(), FIXED_NOW - 45))?;
            Ok(store)
        };
        for (size, name) in [
            (CardSize::Small, "28a_card_size_small.png"),
            (CardSize::Default, "28c_card_size_default.png"),
            (CardSize::Large, "28d_card_size_large.png"),
        ] {
            let ctrl = showcase(mixed()?, size)?;
            render_window_to_png(&out_dir.join(name), false)?;
            drop(ctrl);
        }

        // 29. File families, then an unknown extension and a file with none.
        {
            let store = Arc::new(FakeStore::new());
            let files: [(&str, u64); 14] = [
                ("Setup Cloudwind 0.2.msi", 31_000_000),
                ("main.rs", 18_400),
                ("Holiday shots.zip", 412_000_000),
                ("Mockup hero.psd", 96_000_000),
                ("Interview take 3.mkv", 1_240_000_000),
                ("Voice memo Tuesday.m4a", 3_200_000),
                ("README.md", 6_100),
                ("Launch plan.pptx", 8_400_000),
                ("Budget 2027.xlsx", 220_000),
                ("Contract signed.docx", 148_000),
                ("Boarding pass.pdf", 178_000),
                ("scene-final.blend", 64_000_000),
                ("LICENSE", 1_100),
                ("dataset.parquet", 512_000_000),
            ];
            for (i, (name, size)) in files.iter().enumerate() {
                store.insert(NewItem::from_file(
                    Lane::Clipboard,
                    PathBuf::from(name),
                    *size,
                    "application/octet-stream",
                    None,
                    app("File Explorer"),
                    FIXED_NOW - 6000 + i as u64 * 300,
                ))?;
            }
            let ctrl = showcase(store, CardSize::Default)?;
            render_window_to_png(&out_dir.join("29a_file_families.png"), false)?;
            ctrl.window().invoke_ensure_card_visible(9);
            render_window_to_png(&out_dir.join("29b_file_families_more.png"), false)?;
            ctrl.window().invoke_ensure_card_visible(13);
            render_window_to_png(&out_dir.join("29c_file_unknown_ext.png"), false)?;
        }

        // 30. Links: previewed on a bright page, image-only preview, no preview (path), bare host.
        {
            let store = Arc::new(FakeStore::new());
            link_with(&store, "https://example.com", None, None, 2400)?;
            link_with(
                &store,
                "https://docs.rs/slint/latest/slint/struct.Timer.html",
                None,
                None,
                1800,
            )?;
            link_with(
                &store,
                "https://revone.app/pricing",
                None,
                Some(&dusk),
                1200,
            )?;
            link_with(
                &store,
                "https://linear.app/method",
                Some("The Linear Method: practices for building software that people love"),
                None,
                600,
            )?;
            link_with(
                &store,
                "https://www.dock.cool/",
                Some("A useful Dock for live widgets."),
                Some(&bright),
                60,
            )?;
            let ctrl = showcase(store, CardSize::Default)?;
            render_window_to_png(&out_dir.join("30_links_previewed_and_plain.png"), false)?;
            ctrl.set_theme(ThemeMode::Light);
            render_window_to_png(
                &out_dir.join("30_links_previewed_and_plain_light.png"),
                true,
            )?;
        }

        // 31. Colour cards: hex where every card starts its text; a favorite on a light swatch.
        {
            let store = Arc::new(FakeStore::new());
            for (i, hex) in [
                "#1E1E2E",
                "#FFFFFF",
                "#0A84FF",
                "#F2C14E",
                "#34C75980",
                "#FF453A",
                "#D3D3D3",
                "#BABABA",
            ]
            .iter()
            .enumerate()
            {
                let it = store.insert(NewItem::from_text(
                    Lane::Clipboard,
                    *hex,
                    app("Figma"),
                    FIXED_NOW - 3000 + i as u64 * 400,
                ))?;
                if *hex == "#FFFFFF" || *hex == "#0A84FF" {
                    store.set_favorite(&it.id, true)?;
                }
            }
            let ctrl = showcase(store, CardSize::Default)?;
            render_window_to_png(&out_dir.join("31_color_cards.png"), false)?;
            ctrl.set_theme(ThemeMode::Light);
            render_window_to_png(&out_dir.join("31c_color_cards_light.png"), true)?;
            ctrl.set_theme(ThemeMode::Dark);
            ctrl.set_search("light grey");
            render_window_to_png(&out_dir.join("31b_light_grey_search.png"), false)?;
        }

        {
            let store = Arc::new(FakeStore::new());
            link_with(
                &store,
                "https://youtu.be/AAAAAAAAAAA",
                Some("A walk through the city at dusk"),
                Some(&dusk),
                60,
            )?;
            link_with(
                &store,
                "https://youtube.com/playlist?list=PLsample",
                Some("Weekend photography playlist"),
                Some(&bright),
                120,
            )?;
            let favicon = dir.join("card-favicon.png");
            write_favicon(&favicon, 64)?;
            let icon = store.insert(NewItem::from_text(
                Lane::Clipboard,
                "https://example.com",
                app("Microsoft Edge"),
                FIXED_NOW - 180,
            ))?;
            store.set_link_meta(
                &icon.id,
                Some(LinkMeta {
                    title: Some("Example Site".into()),
                    image: Some(favicon),
                    image_kind: cloudwind_shelf_core::LinkImageKind::Favicon,
                    fetched_at: FIXED_NOW,
                    ..Default::default()
                }),
            )?;
            link_with(
                &store,
                "https://docs.rs/slint/latest/slint/struct.Timer.html",
                None,
                None,
                240,
            )?;
            let ctrl = showcase(store, CardSize::Default)?;
            render_window_to_png(&out_dir.join("30b_youtube_video_playlist.png"), false)?;
            for (edge, edge_name) in [
                (ShelfEdge::Top, "top"),
                (ShelfEdge::Bottom, "bottom"),
                (ShelfEdge::Left, "left"),
                (ShelfEdge::Right, "right"),
            ] {
                let (along, depth) = if edge.is_vertical() {
                    (1032.0, 1920.0)
                } else {
                    (1920.0, 1032.0)
                };
                for (size, size_name) in [
                    (CardSize::Small, "small"),
                    (CardSize::Default, "default"),
                    (CardSize::Large, "large"),
                ] {
                    ctrl.set_card_size(size);
                    mount(&ctrl, edge, along, depth);
                    render_edge_to_png(
                        &out_dir.join(format!("30c_links_{edge_name}_{size_name}.png")),
                        false,
                        edge,
                    )?;
                }
            }
        }

        // 32. Quick Send countdown as quiet footer text; under an hour it turns warm.
        {
            let store = Arc::new(FakeStore::new());
            let phone = || Origin::device("Pixel 8");
            let ttl = |age: u64| Some(FIXED_NOW - age + 86_400);
            store.insert(
                NewItem::from_file(
                    Lane::QuickSend,
                    PathBuf::from("Boarding pass.pdf"),
                    178_000,
                    "application/pdf",
                    None,
                    phone(),
                    FIXED_NOW - 85_000,
                )
                .expiring_at(ttl(85_000)),
            )?;
            store.insert(
                NewItem::from_text(Lane::QuickSend, "#FF6B35", phone(), FIXED_NOW - 60_000)
                    .expiring_at(ttl(60_000)),
            )?;
            store.insert(
                NewItem::from_file(
                    Lane::QuickSend,
                    dusk.clone(),
                    3_500_000,
                    "image/png",
                    None,
                    phone(),
                    FIXED_NOW - 7200,
                )
                .expiring_at(ttl(7200)),
            )?;
            store.insert(
                NewItem::from_text(
                    Lane::QuickSend,
                    "Wi-Fi password for the guest network is on the fridge",
                    phone(),
                    FIXED_NOW - 600,
                )
                .expiring_at(ttl(600)),
            )?;
            let ctrl = showcase(store, CardSize::Default)?;
            ctrl.select_tab("quick-send");
            render_window_to_png(&out_dir.join("32_quick_send_timer.png"), false)?;
        }

        // 33. Favorites: filled stars in place over artwork, swatches and text; hover star.
        let fav_store = || -> anyhow::Result<Arc<FakeStore>> {
            let store = Arc::new(FakeStore::new());
            let a = store.insert(NewItem::from_file(
                Lane::Clipboard,
                bright.clone(),
                2_100_000,
                "image/png",
                None,
                app("Photos"),
                FIXED_NOW - 4000,
            ))?;
            let b = store.insert(NewItem::from_text(
                Lane::Clipboard,
                "#FFFFFF",
                app("Figma"),
                FIXED_NOW - 3000,
            ))?;
            let c = store.insert(NewItem::from_text(
                Lane::Clipboard,
                "You are a senior Rust reviewer. Point out bugs first, style last.",
                clip(),
                FIXED_NOW - 2000,
            ))?;
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "Meeting moved to Thursday 3pm, same room.",
                app("Outlook"),
                FIXED_NOW - 1000,
            ))?;
            store.insert(NewItem::from_file(
                Lane::Clipboard,
                dusk.clone(),
                2_831_155,
                "image/png",
                None,
                app("Photos"),
                FIXED_NOW - 500,
            ))?;
            for id in [&a.id, &b.id, &c.id] {
                store.set_favorite(id, true)?;
            }
            Ok(store)
        };
        {
            let ctrl = showcase(fav_store()?, CardSize::Default)?;
            render_window_to_png(&out_dir.join("33a_favorites_in_place.png"), false)?;
            ctrl.set_force_hover_index(Some(0));
            render_window_to_png(&out_dir.join("33b_hover_star_outline.png"), false)?;
            ctrl.set_force_hover_index(Some(1));
            render_window_to_png(&out_dir.join("33c_hover_text_card.png"), false)?;
            ctrl.set_force_hover_index(Some(2));
            render_window_to_png(&out_dir.join("33d_hover_favorite_text.png"), false)?;
            ctrl.set_force_hover_index(Some(4));
            render_window_to_png(&out_dir.join("33e_hover_favorite_photo.png"), false)?;
            ctrl.set_force_hover_index(None);
        }

        {
            let ctrl = showcase(fav_store()?, CardSize::Small)?;
            ctrl.set_force_hover_index(Some(0));
            render_window_to_png(&out_dir.join("61_card_stars_at_rest_and_hover.png"), false)?;
        }

        // 34. Toasts at the top of the notch: delete with Undo, a move, an error. Then Undo.
        {
            let store = fav_store()?;
            let prompts = CategoryId(CAT_PROMPTS.into());
            store.upsert_category(cloudwind_shelf_core::Category {
                id: prompts.clone(),
                name: "Prompts".into(),
                position: 0,
                color: None,
            })?;
            let ctrl = showcase(store.clone(), CardSize::Default)?;
            let first = ctrl
                .window()
                .get_visible_cards()
                .row_data(0)
                .expect("a card")
                .id;
            ctrl.window().invoke_card_delete(first.clone());
            assert!(ctrl.undo_pending(), "delete waits out the Undo window");
            assert_eq!(
                ctrl.window().get_total_card_count(),
                4,
                "the deleted card hides at once"
            );
            render_window_to_png(&out_dir.join("34a_toast_deleted_undo.png"), false)?;
            ctrl.window().invoke_toast_action_clicked();
            assert!(!ctrl.undo_pending());
            assert_eq!(
                ctrl.window().get_total_card_count(),
                5,
                "Undo brings the card back"
            );
            assert!(store
                .get(&cloudwind_shelf_core::ItemId(first.to_string()))
                .is_some());
            let second = ctrl
                .window()
                .get_visible_cards()
                .row_data(1)
                .expect("a card")
                .id;
            ctrl.window()
                .invoke_card_move_to_category(second, CAT_PROMPTS.into());
            render_window_to_png(&out_dir.join("34b_toast_moved.png"), false)?;
            ctrl.show_toast_kind(
                cloudwind_shelf_ui::ToastKind::Error,
                "Couldn't copy: the file was moved or deleted",
            );
            render_window_to_png(&out_dir.join("34c_toast_error.png"), false)?;
        }

        // 35. Keyboard: Ctrl held shows the 1..9 badges, plus the focus ring.
        {
            let ctrl = showcase(mixed()?, CardSize::Default)?;
            ctrl.window().set_keyboard_active(true);
            ctrl.window().set_slint_pick_modifier_held(true);
            ctrl.window().set_keyboard_nav(true);
            ctrl.window().invoke_key_navigate(1);
            render_window_to_png(&out_dir.join("35_keyboard_hints_focus.png"), false)?;
        }

        // 39. Text & code cards at Small, Medium and Large in top layout: bottom-aligned, max 3
        // lines with an ellipsis, including neutral SourceApp { name: "Clipboard", key: None }.
        let neutral_clipboard = || {
            Origin::pc(Some(SourceApp {
                name: "Clipboard".into(),
                key: None,
                icon_png: None,
            }))
        };
        let text_showcase = || -> anyhow::Result<Arc<FakeStore>> {
            let store = Arc::new(FakeStore::new());
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "cargo test --workspace --features cloudwind-agent/shelf",
                app("Windows Terminal"),
                FIXED_NOW - 3600,
            ))?;
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "fn clamp_lines(h: f32, line: f32) -> f32 {\n    let max_h = line * 3.0;\n    h.min(max_h)\n}\n// extra line that must elide",
                app("Visual Studio Code"),
                FIXED_NOW - 2400,
            ))?;
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "Meeting moved to Thursday 3pm, same room.",
                app("Outlook"),
                FIXED_NOW - 1200,
            ))?;
            let fav = store.insert(NewItem::from_text(
                Lane::Clipboard,
                "You are a senior Rust reviewer. Point out bugs first, style last, and keep feedback short.",
                clip(),
                FIXED_NOW - 600,
            ))?;
            store.set_favorite(&fav.id, true)?;
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "Tasks, Notes & Calendar. One beautiful app for planning the week, with reminders that follow you between devices and stay in sync.",
                neutral_clipboard(),
                FIXED_NOW - 30,
            ))?;
            Ok(store)
        };
        for (size, name) in [
            (CardSize::Small, "39a_text_cards_small.png"),
            (CardSize::Default, "39b_text_cards_default.png"),
            (CardSize::Large, "39c_text_cards_large.png"),
        ] {
            let ctrl = showcase(text_showcase()?, size)?;
            render_window_to_png(&out_dir.join(name), false)?;
            drop(ctrl);
        }

        // 40-41, 43-44. Left, right, top and bottom layouts at Small, Medium and Large: every
        // edge uses the same CardMetrics footprint, so 43/44 cards match 40/41 exactly. Plus
        // Small drag mode on the left, and row drag mode, a toast and the send-status pill at
        // Small and Large on the top/bottom.
        for (edge, prefix, edge_name) in [
            (ShelfEdge::Left, "40", "left"),
            (ShelfEdge::Right, "41", "right"),
            (ShelfEdge::Top, "43", "top"),
            (ShelfEdge::Bottom, "44", "bottom"),
        ] {
            let (along, depth) = if edge.is_vertical() {
                (1032.0, 1920.0)
            } else {
                (1920.0, 1032.0)
            };
            let side_api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
            let side_win = screenshot_window()?;
            let side_ctrl = ShelfController::attach_deterministic(
                side_win,
                side_api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            side_ctrl.set_reduced_motion(true);
            side_ctrl.set_theme(ThemeMode::Dark);
            side_ctrl.window().show()?;
            side_ctrl.select_tab("history");
            for (size, suffix) in [
                (CardSize::Small, "a_small"),
                (CardSize::Default, "b_default"),
                (CardSize::Large, "c_large"),
            ] {
                side_ctrl.set_card_size(size);
                mount(&side_ctrl, edge, along, depth);
                render_edge_to_png(
                    &out_dir.join(format!("{prefix}{suffix}_position_{edge_name}.png")),
                    false,
                    edge,
                )?;
            }
            if edge == ShelfEdge::Left {
                side_ctrl.set_card_size(CardSize::Small);
                mount(&side_ctrl, edge, along, depth);
                side_ctrl.set_mode(ShelfMode::Drag);
                render_edge_to_png(
                    &out_dir.join("40d_position_left_small_drag.png"),
                    false,
                    edge,
                )?;
                side_ctrl.set_mode(ShelfMode::Normal);
                side_ctrl.set_card_size(CardSize::Default);
                mount(&side_ctrl, edge, along, depth);
                let short_send = SendProgress {
                    state: SendState::Sending,
                    bytes_sent: 1_000,
                    bytes_total: 4_000,
                    items_done: 0,
                    items_total: 1,
                };
                side_ctrl.set_send_progress("", Some(&short_send));
                render_edge_to_png(
                    &out_dir.join("40e_position_left_pill_short.png"),
                    false,
                    edge,
                )?;
                let long_err = SendProgress {
                    state: SendState::Failed("connection refused".into()),
                    bytes_sent: 0,
                    bytes_total: 4_000,
                    items_done: 0,
                    items_total: 1,
                };
                side_ctrl.set_send_progress(
                    "Living Room Samsung Galaxy S24 Ultra (Work Profile)",
                    Some(&long_err),
                );
                render_edge_to_png(
                    &out_dir.join("40f_position_left_pill_long.png"),
                    false,
                    edge,
                )?;
                side_ctrl.set_send_progress("", None);
            }
            if !edge.is_vertical() {
                let progress = SendProgress {
                    state: SendState::Sending,
                    bytes_sent: 2_280_000,
                    bytes_total: 3_670_016,
                    items_done: 1,
                    items_total: 2,
                };
                for (size, tag) in [(CardSize::Small, "small"), (CardSize::Large, "large")] {
                    side_ctrl.set_card_size(size);
                    mount(&side_ctrl, edge, along, depth);
                    side_ctrl.set_mode(ShelfMode::Drag);
                    // The large drag reference includes the toast. Start it for this shot
                    // instead of relying on the small shot's toast still being alive.
                    if size == CardSize::Large {
                        side_ctrl.show_toast("Copied to clipboard");
                    }
                    render_edge_to_png(
                        &out_dir.join(format!("{prefix}d_position_{edge_name}_{tag}_drag.png")),
                        false,
                        edge,
                    )?;
                    side_ctrl.set_mode(ShelfMode::Normal);
                    side_ctrl.show_toast("Copied to clipboard");
                    side_ctrl.set_send_progress("Pixel 8", Some(&progress));
                    render_edge_to_png(
                        &out_dir.join(format!(
                            "{prefix}e_position_{edge_name}_{tag}_toast_pill.png"
                        )),
                        false,
                        edge,
                    )?;
                    side_ctrl.set_send_progress("Pixel 8", None);
                }
            }
            drop(side_ctrl);
        }

        // 45. Sticky type-filter mode: Colors selected on the top shelf, then the same shelf
        // after a hide/show cycle (suspend + resume) with no grid-pill press in between.
        {
            let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
            let ctrl = ShelfController::attach_deterministic(
                screenshot_window()?,
                api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            ctrl.set_reduced_motion(true);
            ctrl.set_theme(ThemeMode::Dark);
            ctrl.window().show()?;
            ctrl.select_tab("history");
            mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
            ctrl.set_filter_mode(true);
            ctrl.select_type_filter(Some(cloudwind_shelf_core::TypeFilter::Color));
            render_window_to_png(&out_dir.join("45a_filter_sticky_before_hide.png"), false)?;
            ctrl.suspend();
            ctrl.resume();
            assert!(ctrl.filter_mode(), "filter mode survives a hide/show cycle");
            assert_eq!(
                ctrl.active_type_filter(),
                Some(cloudwind_shelf_core::TypeFilter::Color)
            );
            render_window_to_png(&out_dir.join("45b_filter_sticky_after_reopen.png"), false)?;
        }

        // 46. Category pill row (S6 pinned "+", S7 right-click menu, S8 muted + Material You tonal colours).
        {
            use cloudwind_shelf_core::{Category, CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL};

            // 46a & 46b: Overflowing pill row with pinned "+" + left-side gradient fade,
            // then "+" expanded leftward into the new-category input in place (no scrolling).
            let overflow_store = Arc::new(FakeStore::new());
            cloudwind_shelf_core::fake::seed(&overflow_store, FIXED_NOW);
            let extras = [
                (
                    "cat-email",
                    "Email templates",
                    Some(CATEGORY_COLORS_MUTED[1].hex),
                    false,
                ),
                ("cat-invoices", "Invoices", None, true),
                (
                    "cat-recipes",
                    "Recipes",
                    Some(CATEGORY_COLORS_TONAL[3].hex),
                    false,
                ),
                (
                    "cat-snippets",
                    "Snippets",
                    Some(CATEGORY_COLORS_MUTED[4].hex),
                    false,
                ),
                (
                    "cat-travel",
                    "Travel",
                    Some(CATEGORY_COLORS_TONAL[4].hex),
                    false,
                ),
                (
                    "cat-reading",
                    "Reading list",
                    Some(CATEGORY_COLORS_TONAL[0].hex),
                    false,
                ),
            ];
            overflow_store.set_category_color(
                &CategoryId(CAT_COLORS.into()),
                Some(CATEGORY_COLORS_MUTED[0].hex),
            )?;
            overflow_store.set_category_color(
                &CategoryId(CAT_ASSETS.into()),
                Some(CATEGORY_COLORS_MUTED[2].hex),
            )?;
            for (i, (id, name, color, is_private)) in extras.iter().enumerate() {
                let cid = CategoryId((*id).into());
                overflow_store.upsert_category(Category {
                    id: cid.clone(),
                    name: (*name).into(),
                    position: 10 + i as u32,
                    color: color.map(str::to_owned),
                })?;
                if *is_private {
                    overflow_store.set_category_shared(&cid, false)?;
                }
            }
            let api = Arc::new(FakeShelfApi::with_store(
                overflow_store,
                cloudwind_shelf_core::fake::sample_devices(),
            ));
            let ctrl = ShelfController::attach_deterministic(
                screenshot_window()?,
                api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            ctrl.set_reduced_motion(true);
            ctrl.set_theme(ThemeMode::Dark);
            ctrl.window().show()?;
            ctrl.select_tab("history");
            mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
            render_window_to_png(
                &out_dir.join("46a_category_overflow_pinned_plus.png"),
                false,
            )?;

            // Expand "+" leftward in place over the overflowing pills (no scrolling).
            ctrl.window().set_adding_category(true);
            ctrl.window().set_new_category_name("Design Specs".into());
            render_window_to_png(
                &out_dir.join("46b_category_overflow_add_expanded.png"),
                false,
            )?;
            ctrl.window().set_adding_category(false);
            ctrl.window().set_new_category_name("".into());

            // 46c: All 6 muted dark-tint shades (with a coloured pill selected & real items).
            let muted_store = Arc::new(FakeStore::new());
            cloudwind_shelf_core::fake::seed(&muted_store, FIXED_NOW);
            for cid in [CAT_PROMPTS, CAT_COLORS, CAT_ASSETS, CAT_INSPIRATIONS] {
                muted_store.delete_category(&CategoryId(cid.into()))?;
            }
            for (i, (name, preset)) in [
                ("Colors", CATEGORY_COLORS_MUTED[0]),
                ("Emails", CATEGORY_COLORS_MUTED[1]),
                ("Assets", CATEGORY_COLORS_MUTED[2]),
                ("Notes", CATEGORY_COLORS_MUTED[3]),
                ("Prompts", CATEGORY_COLORS_MUTED[4]),
            ]
            .into_iter()
            .enumerate()
            {
                let cid = CategoryId(format!("cat-muted-{i}"));
                muted_store.upsert_category(Category {
                    id: cid.clone(),
                    name: name.into(),
                    position: i as u32,
                    color: Some(preset.hex.into()),
                })?;
                if i == 1 {
                    muted_store.set_category_shared(&cid, false)?;
                } else if i == 2 {
                    muted_store.set_category_cloud(&cid, false)?;
                }
            }
            for (i, hex) in ["#1A2B45", "#0A84FF", "#3E1D24", "#1B3526"]
                .iter()
                .enumerate()
            {
                muted_store.insert(
                    NewItem::from_text(
                        Lane::Clipboard,
                        *hex,
                        Origin::pc(Some(SourceApp {
                            name: "Figma".into(),
                            key: None,
                            icon_png: None,
                        })),
                        FIXED_NOW - 100 - i as u64 * 60,
                    )
                    .in_category(Some(CategoryId("cat-muted-0".into()))),
                )?;
            }
            let muted_api = Arc::new(FakeShelfApi::with_store(
                muted_store,
                cloudwind_shelf_core::fake::sample_devices(),
            ));
            let muted_ctrl = ShelfController::attach_deterministic(
                screenshot_window()?,
                muted_api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            muted_ctrl.set_reduced_motion(true);
            muted_ctrl.set_theme(ThemeMode::Dark);
            muted_ctrl.window().show()?;
            muted_ctrl.select_tab("cat-muted-0");
            mount(&muted_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
            render_window_to_png(&out_dir.join("46c_category_colors_muted.png"), false)?;

            // 46e, 46e2, 46e3 & 46f: Category pill right-click menu (F4 compact Colour row
            // collapsed, expanded inline swatch drawer, Grain Slate swatch, and delete confirm),
            // captured on `muted_ctrl` while it is the active software window.
            muted_ctrl.select_tab("history");
            let menu_y = muted_ctrl.window().get_tab_row_y()
                + muted_ctrl.window().get_tab_row_height()
                + 4.0;
            let menu_x = muted_ctrl.window().get_tab_clip_x() + 410.0;
            muted_ctrl
                .window()
                .invoke_open_pill_menu_for_slot(2, menu_x, menu_y);
            fit_canvas(&muted_ctrl);
            render_window_to_png(&out_dir.join("46e_category_pill_menu.png"), false)?;
            muted_ctrl.window().set_pill_menu_color_expanded(true);
            render_window_to_png(
                &out_dir.join("46e2_category_pill_menu_color_expanded.png"),
                false,
            )?;
            muted_ctrl.window().set_pill_menu_color_expanded(false);
            muted_ctrl.window().set_pill_menu_color("#24323C".into());
            render_window_to_png(
                &out_dir.join("46e3_category_pill_menu_grain_slate.png"),
                false,
            )?;
            muted_ctrl
                .window()
                .set_pill_menu_page("confirm-delete".into());
            render_window_to_png(
                &out_dir.join("46f_category_pill_menu_delete_confirm.png"),
                false,
            )?;
            for (page, name) in [
                ("backup-off", "46g_category_pill_menu_backup_off.png"),
                ("sync", "46h_category_pill_menu_sync.png"),
                ("lock", "46i_category_pill_menu_lock.png"),
                ("clear", "46j_category_pill_menu_clear.png"),
            ] {
                muted_ctrl.window().set_pill_menu_page(page.into());
                render_window_to_png(&out_dir.join(name), false)?;
            }
            muted_ctrl.window().set_pill_menu_open(false);

            // 46d: All 6 brighter Material You tonal shades (with a coloured pill selected).
            let tonal_store = Arc::new(FakeStore::new());
            cloudwind_shelf_core::fake::seed(&tonal_store, FIXED_NOW);
            for cid in [CAT_PROMPTS, CAT_COLORS, CAT_ASSETS, CAT_INSPIRATIONS] {
                tonal_store.delete_category(&CategoryId(cid.into()))?;
            }
            for (i, (name, preset)) in [
                ("Colors", CATEGORY_COLORS_TONAL[0]),
                ("Emails", CATEGORY_COLORS_TONAL[1]),
                ("Assets", CATEGORY_COLORS_TONAL[2]),
                ("Notes", CATEGORY_COLORS_TONAL[3]),
                ("Prompts", CATEGORY_COLORS_TONAL[4]),
            ]
            .into_iter()
            .enumerate()
            {
                let cid = CategoryId(format!("cat-tonal-{i}"));
                tonal_store.upsert_category(Category {
                    id: cid.clone(),
                    name: name.into(),
                    position: i as u32,
                    color: Some(preset.hex.into()),
                })?;
                if i == 4 {
                    tonal_store.set_category_shared(&cid, false)?;
                }
            }
            for (i, hex) in ["#1E6B42", "#1E56A0", "#8F2838", "#6038A0"]
                .iter()
                .enumerate()
            {
                tonal_store.insert(
                    NewItem::from_text(
                        Lane::Clipboard,
                        *hex,
                        Origin::pc(Some(SourceApp {
                            name: "Figma".into(),
                            key: None,
                            icon_png: None,
                        })),
                        FIXED_NOW - 100 - i as u64 * 60,
                    )
                    .in_category(Some(CategoryId("cat-tonal-2".into()))),
                )?;
            }
            let tonal_api = Arc::new(FakeShelfApi::with_store(
                tonal_store,
                cloudwind_shelf_core::fake::sample_devices(),
            ));
            let tonal_ctrl = ShelfController::attach_deterministic(
                screenshot_window()?,
                tonal_api as Arc<dyn ShelfApi>,
                FIXED_NOW,
            );
            tonal_ctrl.set_reduced_motion(true);
            tonal_ctrl.set_theme(ThemeMode::Dark);
            tonal_ctrl.window().show()?;
            tonal_ctrl.select_tab("cat-tonal-2");
            mount(&tonal_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
            render_window_to_png(&out_dir.join("46d_category_colors_tonal.png"), false)?;
        }

        // 42. Neutral Clipboard-source card zoomed in (6x native vector render) showing the
        // proprietary ClipboardIcon glyph for SourceApp { name: "Clipboard", key: None }.
        {
            let store = Arc::new(FakeStore::new());
            store.insert(NewItem::from_text(
                Lane::Clipboard,
                "Background capture with neutral Clipboard source â€” shows the vector clipboard mark instead of a CL letter badge.",
                neutral_clipboard(),
                FIXED_NOW - 120,
            ))?;
            let ctrl = showcase(store, CardSize::Default)?;
            let ui = ctrl.window();
            let card_w = ui.get_card_width();
            let card_h = ui.get_card_height();
            let shelf_left = (ui.get_shelf_canvas_width() - ui.get_shelf_width()) / 2.0;
            let card_x = shelf_left + 12.0;
            let card_y = ui.get_shelf_height() - 12.0 - card_h;
            let zoom_scale: f32 = 6.0;
            let win = CURRENT_WINDOW
                .with(|slot| slot.borrow().clone())
                .expect("headless software window must exist");
            win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                scale_factor: zoom_scale,
            });
            ui.window().set_size(LogicalSize::new(
                ui.get_shelf_canvas_width(),
                ui.get_shelf_canvas_height(),
            ));
            slint::platform::update_timers_and_animations();
            win.request_redraw();
            let panel = win.size();
            let mut panel_buf = vec![
                PremultipliedRgbaColor {
                    alpha: 0,
                    red: 0,
                    green: 0,
                    blue: 0,
                };
                (panel.width * panel.height) as usize
            ];
            win.draw_if_needed(|renderer| {
                renderer.render(&mut panel_buf, panel.width as usize);
            });
            // Restore default scale for any later renders.
            win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                scale_factor: SCALE,
            });

            let pad = (12.0 * zoom_scale).round() as u32;
            let crop_x = ((card_x * zoom_scale).round() as u32).saturating_sub(pad);
            let crop_y = ((card_y * zoom_scale).round() as u32).saturating_sub(pad);
            let crop_w = ((card_w * zoom_scale).round() as u32 + pad * 2)
                .min(panel.width.saturating_sub(crop_x));
            let crop_h = ((card_h * zoom_scale).round() as u32 + pad * 2)
                .min(panel.height.saturating_sub(crop_y));
            let mut out_rgba = vec![0u8; (crop_w * crop_h * 4) as usize];
            for y in 0..crop_h {
                for x in 0..crop_w {
                    let p = panel_buf[((crop_y + y) * panel.width + (crop_x + x)) as usize];
                    let idx = ((y * crop_w + x) * 4) as usize;
                    // Composite onto pure black notch surface (#000000).
                    out_rgba[idx] = p.red;
                    out_rgba[idx + 1] = p.green;
                    out_rgba[idx + 2] = p.blue;
                    out_rgba[idx + 3] = 255;
                }
            }
            let zoom_path = out_dir.join("42_clipboard_glyph_zoom.png");
            let mut enc =
                png::Encoder::new(BufWriter::new(File::create(&zoom_path)?), crop_w, crop_h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()?.write_image_data(&out_rgba)?;
            println!("Saved {}", zoom_path.display());
        }
    }

    status_notch_shots(&out_dir, false)?;
    preview_shots(&out_dir, SCALE)?;
    appearance_shots(&out_dir)?;

    Ok(())
}

fn pill_reorder_shot(
    ctrl: &ShelfController,
    api: &dyn ShelfApi,
    out_dir: &Path,
) -> anyhow::Result<()> {
    use slint::{
        platform::{PointerEventButton, WindowEvent},
        LogicalPosition,
    };

    let ui = ctrl.window();
    let categories = api.store().categories();
    ctrl.set_mode(ShelfMode::Drag);
    let left = ui.get_tab_clip_x();
    let width = ui.get_tab_clip_width();
    let y = ui.get_tab_row_y() + ui.get_tab_row_height() / 2.0;
    let center = |id: &str| {
        let hits: Vec<_> = (0..width as i32)
            .map(|i| left + i as f32)
            .filter(|x| ctrl.drop_target_at(*x, y) == id)
            .collect();
        hits[hits.len() / 2]
    };
    let from = center(categories[0].id.as_str());
    let to = center(categories[2].id.as_str()) + 12.0;
    ctrl.set_mode(ShelfMode::Normal);
    let win = ui.window();
    win.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(from, y),
    });
    win.dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(from, y),
        button: PointerEventButton::Left,
    });
    win.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(to, y),
    });
    assert_eq!(ui.get_reorder_source(), 1);
    assert!(ui.get_reorder_target() >= 3);
    slint::platform::update_timers_and_animations();
    std::thread::sleep(std::time::Duration::from_millis(180));
    render_window_to_png(&out_dir.join("14b_collection_reorder.png"), false)?;
    win.dispatch_event(WindowEvent::PointerExited);
    ui.set_reorder_source(-1);
    ui.set_reorder_target(-1);
    Ok(())
}

/// The small status notch shown while the shelf is closed: "Received from" (D1) and "Sent to"
/// (D2), settled with the tick drawn at the top centre.
fn status_notch_shots(out_dir: &Path, right_only: bool) -> anyhow::Result<()> {
    let shots = [
        ("60_notch_received.png", StatusNotice::Received, "Pixel 8"),
        ("61_notch_sent.png", StatusNotice::Sent, "Pixel 8"),
        (
            "62_notch_received_right.png",
            StatusNotice::Received,
            "Galaxy S25 Ultra",
        ),
        ("63_notch_queued.png", StatusNotice::Queued(2), ""),
        (
            "64_notch_sent_batch.png",
            StatusNotice::SentItems(3),
            "Pixel 8",
        ),
        ("65_notch_failed.png", StatusNotice::Failed, "Pixel 8"),
        (
            "66_notch_batch_receiving.png",
            StatusNotice::BatchProgress {
                direction: cloudwind_shelf_ui::TransferDirection::Receiving,
                done: 4,
                total: 12,
                progress_permille: 375,
            },
            "Pixel 8",
        ),
        (
            "67_notch_batch_sending.png",
            StatusNotice::BatchProgress {
                direction: cloudwind_shelf_ui::TransferDirection::Sending,
                done: 7,
                total: 12,
                progress_permille: 625,
            },
            "Pixel 8",
        ),
        (
            "68_notch_batch_complete.png",
            StatusNotice::BatchComplete {
                direction: cloudwind_shelf_ui::TransferDirection::Receiving,
                succeeded: 12,
                total: 12,
                failed: 0,
            },
            "Pixel 8",
        ),
        (
            "69_notch_batch_partial_failure.png",
            StatusNotice::BatchComplete {
                direction: cloudwind_shelf_ui::TransferDirection::Receiving,
                succeeded: 10,
                total: 12,
                failed: 2,
            },
            "Pixel 8",
        ),
    ];
    let captured = [
        (
            "70_notch_saved_collection.png",
            StatusNotice::Captured {
                count: 1,
                screenshot: false,
            },
            "Inspiration",
        ),
        (
            "71_notch_saved_screenshot.png",
            StatusNotice::Captured {
                count: 1,
                screenshot: true,
            },
            "",
        ),
        (
            "72_notch_saved_items.png",
            StatusNotice::Captured {
                count: 3,
                screenshot: false,
            },
            "Inspiration",
        ),
        (
            "73_notch_private_not_saved.png",
            StatusNotice::CaptureNote(cloudwind_shelf_ui::CaptureNote::Private),
            "",
        ),
    ];
    for (name, notice, device) in shots.into_iter().chain(captured) {
        if right_only && name != "62_notch_received_right.png" {
            continue;
        }
        // Each new window becomes the one `render_edge_to_png` captures.
        let notch = StatusNotch::new()?;
        configure_status_notch(&notch, notice, device, true);
        notch.window().set_size(LogicalSize::new(
            notch.get_canvas_width(),
            notch.get_canvas_height(),
        ));
        notch.show()?;
        notch.set_shown(true);
        render_edge_to_png(&out_dir.join(name), false, ShelfEdge::Top)?;
    }
    if right_only {
        return Ok(());
    }
    // 60b: Mid-animation open frame (F5 â€” smooth slide + fade + slight scale at 70 ms).
    {
        let notch = StatusNotch::new()?;
        configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", false);
        notch.window().set_size(LogicalSize::new(
            notch.get_canvas_width(),
            notch.get_canvas_height(),
        ));
        let motion = StatusNotchMotion::new(&notch, || {});
        motion.open(false);
        notch.show()?;
        motion.step(std::time::Duration::from_millis(70));
        render_edge_to_png(
            &out_dir.join("60b_notch_received_mid_open.png"),
            false,
            ShelfEdge::Top,
        )?;
    }
    Ok(())
}

/// Device-joined and new-version notches, and cards synced from another computer next to a phone's.
fn pair_notch_shots(out_dir: &Path) -> anyhow::Result<()> {
    for (notice, text, file) in [
        (StatusNotice::DeviceJoined, "Studio Mac", "88_notch_device_joined.png"),
        (StatusNotice::UpdateReady, "0.2.5", "88b_notch_update_ready.png"),
    ] {
        let notch = StatusNotch::new()?;
        configure_status_notch(&notch, notice, text, true);
        notch.window().set_size(LogicalSize::new(
            notch.get_canvas_width(),
            notch.get_canvas_height(),
        ));
        notch.show()?;
        notch.set_shown(true);
        render_edge_to_png(
            &out_dir.join(file),
            false,
            ShelfEdge::Top,
        )?;
    }

    let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    let from_computer = |app: &str| Origin {
        app: Some(cloudwind_shelf_core::SourceApp {
            name: app.into(),
            key: None,
            icon_png: None,
        }),
        desktop_peer: true,
        ..Origin::device("Work Laptop")
    };
    for (text, origin) in [
        ("Sent from a phone", Origin::device("Pixel 8")),
        (
            "Copied on the laptop, app unknown",
            from_computer("Clipboard"),
        ),
        ("Copied in Firefox on the laptop", from_computer("Firefox")),
    ] {
        api.fake_store()
            .insert(NewItem::from_text(Lane::Clipboard, text, origin, FIXED_NOW))?;
    }
    let ctrl = ShelfController::attach_deterministic(
        screenshot_window()?,
        api as Arc<dyn ShelfApi>,
        FIXED_NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.window().show()?;
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("88_cards_from_computer.png"), false)
}

/// A procedurally drawn landscape (sky, sun glow, rolling hills) at any size, so the preview
/// shots show a photo-like image without shipping a raster asset.
fn write_landscape(path: &Path, w: u32, h: u32) -> anyhow::Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?.into_stream_writer()?;
    let mut row = vec![0u8; (w * 3) as usize];
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t.clamp(0.0, 1.0);
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            // Sky: deep blue at the top to a warm haze at the horizon, plus a soft sun glow.
            let t = (fy / 0.62).min(1.0);
            let mut c = [
                lerp(70.0, 236.0, t),
                lerp(126.0, 214.0, t),
                lerp(196.0, 170.0, t),
            ];
            let d = ((fx - 0.72).powi(2) + (fy - 0.42).powi(2)).sqrt();
            let glow = (1.0 - d / 0.35).max(0.0).powi(2) * 60.0;
            c = [c[0] + glow, c[1] + glow * 0.8, c[2] + glow * 0.3];
            // Three layers of hills, far to near.
            let layers = [
                (0.58, 0.035, 2.3, 0.0, [118.0, 150.0, 104.0]),
                (0.68, 0.05, 1.6, 1.7, [86.0, 140.0, 66.0]),
                (0.80, 0.06, 1.1, 3.1, [60.0, 116.0, 44.0]),
            ];
            for (base, amp, freq, phase, col) in layers {
                let ridge = base
                    + amp * (fx * std::f32::consts::TAU * freq + phase).sin()
                    + amp * 0.4 * (fx * std::f32::consts::TAU * freq * 3.1 + phase * 2.0).sin();
                if fy >= ridge {
                    let shade = 1.0 - ((fy - ridge) * 0.9).min(0.35);
                    let light = 1.0 + 0.18 * (1.0 - (fx - 0.72).abs() * 1.6).max(0.0);
                    c = [
                        col[0] * shade * light,
                        col[1] * shade * light,
                        col[2] * shade * light,
                    ];
                }
            }
            let i = (x * 3) as usize;
            for k in 0..3 {
                row[i + k] = c[k].round().clamp(0.0, 255.0) as u8;
            }
        }
        std::io::Write::write_all(&mut writer, &row)?;
    }
    writer.finish()?;
    Ok(())
}

/// A small procedurally drawn site icon (a blue rounded square with a white ring), standing in
/// for a fetched favicon.
fn write_favicon(path: &Path, side: u32) -> anyhow::Result<()> {
    let mut px = Vec::with_capacity((side * side * 4) as usize);
    let s = side as f32;
    for y in 0..side {
        for x in 0..side {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded square mask (radius s/4), anti-aliased by distance.
            let r = s / 4.0;
            let dx = (r - fx).max(fx - (s - r)).max(0.0);
            let dy = (r - fy).max(fy - (s - r)).max(0.0);
            let corner = (dx * dx + dy * dy).sqrt() - r;
            let a = (0.5 - corner).clamp(0.0, 1.0);
            // A white ring in the middle.
            let d = ((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt();
            let ring = (1.0 - ((d - s * 0.24).abs() - s * 0.07)).clamp(0.0, 1.0);
            let base = [46.0, 108.0, 230.0];
            let c: Vec<u8> = base
                .iter()
                .map(|b| (b + (255.0 - b) * ring).round() as u8)
                .collect();
            px.extend_from_slice(&[c[0], c[1], c[2], (a * 255.0).round() as u8]);
        }
    }
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), side, side);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&px)?;
    Ok(())
}

/// Resize the headless window to the canvas (the preview grows it), as the agent does.
fn fit_canvas(ctrl: &ShelfController) {
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
}

/// 50-58. The preview panel: image (landscape, portrait), colour, SVG, text and video under a
/// top shelf; a bottom and a right mount; one frame mid-way through the open animation.
/// Set `CLOUDWIND_PREVIEW_VIDEO` to a real video file to show its Shell poster, frame size and
/// duration (the docs shots use a synthetic 1080p clip); otherwise the "video" is a PNG named
/// .mp4, which still exercises the poster path.
fn preview_shots(out_dir: &Path, scale: f32) -> anyhow::Result<()> {
    let media =
        std::env::temp_dir().join(format!("cloudwind-preview-shots-{}", std::process::id()));
    fs::create_dir_all(&media)?;
    let landscape = media.join("rolling-hills-2400x1340.png");
    write_landscape(&landscape, 2400, 1340)?;
    let portrait = media.join("hill-path-portrait.png");
    write_landscape(&portrait, 1080, 1620)?;
    let video = match std::env::var_os("CLOUDWIND_PREVIEW_VIDEO") {
        Some(path) => PathBuf::from(path),
        None => {
            let fake = media.join("image actions.mp4");
            write_landscape(&fake, 1660, 1080)?;
            fake
        }
    };

    let store = Arc::new(FakeStore::new());
    let file = |path: &Path, mime: &str, at: u64| -> anyhow::Result<()> {
        let size = fs::metadata(path)?.len();
        let app = Some(SourceApp {
            name: "Explorer".into(),
            key: None,
            icon_png: None,
        });
        store.insert(NewItem::from_file(
            Lane::Clipboard,
            path.to_path_buf(),
            size,
            mime,
            None,
            Origin::pc(app),
            at,
        ))?;
        Ok(())
    };
    let text = |s: &str, at: u64| -> anyhow::Result<()> {
        store.insert(NewItem::from_text(Lane::Clipboard, s, Origin::pc(None), at))?;
        Ok(())
    };
    // Newest first: 0 landscape, 1 portrait, 2 colour, 3 SVG, 4 text, 5 video.
    file(&landscape, "image/png", FIXED_NOW - 60)?;
    file(&portrait, "image/png", FIXED_NOW - 120)?;
    text("#C19AFA", FIXED_NOW - 180)?;
    text(
        r#"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="size-6">
  <path stroke-linecap="round" stroke-linejoin="round" d="M14.857 17.082a23.848 23.848 0 0 0 5.454-1.31A8.967 8.967 0 0 1 18 9.75V9A6 6 0 0 0 6 9v.75a8.967 8.967 0 0 1-2.312 6.022c1.733.64 3.56 1.085 5.455 1.31m5.714 0a24.255 24.255 0 0 1-5.714 0m5.714 0a3 3 0 1 1-5.714 0" />
</svg>"#,
        FIXED_NOW - 240,
    )?;
    text(
        "Release notes: Shelf previews\n\n\
         Click a card to preview it right under the Shelf. Images and video posters are \
         decoded at the panel's size, colours list HEX, RGB, CMYK and HSL, SVG shows the \
         render and its markup, and text scrolls.\n\n\
         Click the card again, press Esc or use the close button to hide it. Enter, \
         double-click, Ctrl+1..9 and the Copy button still copy and paste back.\n\n\
         The panel holds one decoded preview at a time and frees it when it closes or the \
         Shelf hides.",
        FIXED_NOW - 300,
    )?;
    file(&video, "video/mp4", FIXED_NOW - 360)?;
    // 6 = page thumbnail and description, 7 = favicon, 8 = no metadata.
    let og = media.join("link-og-hills.png");
    write_landscape(&og, 1200, 630)?;
    let favicon = media.join("link-favicon.png");
    write_favicon(&favicon, 64)?;
    for (url, image, title, description, image_kind, at) in [
        (
            "https://dribbble.com/shots/24051877-Rolling-Hills-Poster",
            &og,
            "Rolling Hills Poster by Mara Lind",
            "A calm sunrise over layered green hills, drawn as flat shapes with soft gradients. \
             Available as a 50 x 70 cm print and as a desktop wallpaper in three sizes.",
            cloudwind_shelf_core::LinkImageKind::Preview,
            FIXED_NOW - 420,
        ),
        (
            "https://docs.rs/slint/latest/slint/",
            &favicon,
            "slint - Rust",
            "Slint is a declarative GUI toolkit to build native user interfaces for desktop and embedded applications.",
            cloudwind_shelf_core::LinkImageKind::Favicon,
            FIXED_NOW - 480,
        ),
    ] {
        let it = store.insert(NewItem::from_text(Lane::Clipboard, url, Origin::pc(None), at))?;
        store.set_link_meta(
            &it.id,
            Some(LinkMeta {
                title: Some(title.into()),
                description: Some(description.into()),
                image: Some(image.clone()),
                image_kind,
                favicon: None,
                fetched_at: FIXED_NOW,
            }),
        )?;
    }

    text("https://example.org/guide", FIXED_NOW - 540)?;
    // 9, 10 = files, which show the glyph of their type even with a stored picture.
    for (name, mime, at) in [
        ("Contract.pdf", "application/pdf", FIXED_NOW - 600),
        ("settings.json", "application/json", FIXED_NOW - 660),
    ] {
        let path = media.join(name);
        fs::write(&path, "{}")?;
        file(&path, mime, at)?;
        let id = store.list(&cloudwind_shelf_core::Query::All, 32, 0).last().expect("oldest item").id.clone();
        store.set_thumb(&id, Some(&og))?;
    }
    let ctrl = showcase(store, CardSize::Default)?;
    ctrl.window()
        .window()
        .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
    ctrl.set_preview_double_click_interval(std::time::Duration::ZERO);
    // Video cards get a scripted player (no helper process in this example).
    let fake_video = Rc::new(RefCell::new(FakeVideo::default()));
    install_fake_player(&fake_video);
    let shots = [
        (0, "50_preview_image_landscape.png"),
        (1, "51_preview_image_portrait.png"),
        (2, "52_preview_color.png"),
        (3, "53_preview_svg.png"),
        (4, "54_preview_text.png"),
        (5, "55_preview_video.png"),
        (6, "59a_preview_link_thumbnail.png"),
        (7, "59b_preview_link_favicon.png"),
        (8, "59c_preview_link_without_metadata.png"),
        (9, "59d_preview_file_pdf.png"),
        (10, "59e_preview_file_json.png"),
    ];
    for (index, name) in shots {
        ctrl.preview_card(index);
        fit_canvas(&ctrl);
        render_window_to_png(&out_dir.join(name), false)?;
    }

    ctrl.preview_card(0);
    fit_canvas(&ctrl);
    let ui = ctrl.window();
    use slint::platform::{PointerEventButton, WindowEvent};
    let point = slint::LogicalPosition::new(
        ui.get_shelf_canvas_width() * 0.66,
        ui.get_shelf_depth() + 8.0 + ui.get_preview_panel_height() * 0.5,
    );
    for _ in 0..7 {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: point,
            delta_x: 0.0,
            delta_y: 75.0,
        });
    }
    render_window_to_png(&out_dir.join("50b_preview_image_zoomed.png"), false)?;
    let panned = slint::LogicalPosition::new(point.x + 170.0, point.y + 55.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: point,
        button: PointerEventButton::Left,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: panned });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: panned,
        button: PointerEventButton::Left,
    });
    render_window_to_png(&out_dir.join("50c_preview_image_zoomed_panned.png"), false)?;

    video_shots(&ctrl, &fake_video, out_dir)?;

    // Bottom mount: the panel sits over the shelf.
    ctrl.preview_card(5);
    mount(&ctrl, ShelfEdge::Bottom, 1920.0, 1032.0);
    ctrl.preview_card(0);
    fit_canvas(&ctrl);
    render_edge_to_png(
        &out_dir.join("56_preview_bottom.png"),
        false,
        ShelfEdge::Bottom,
    )?;
    ctrl.preview_card(0);

    // Right mount: the panel opens beside the column, toward the screen centre.
    mount(&ctrl, ShelfEdge::Right, 1032.0, 1920.0);
    ctrl.preview_card(2);
    fit_canvas(&ctrl);
    render_edge_to_png(
        &out_dir.join("57_preview_right.png"),
        false,
        ShelfEdge::Right,
    )?;
    ctrl.preview_card(2);

    // Mid-animation: ~80 ms into the open (slide, expand and fade), in 16 ms frames as the
    // agent's frame timer drives it.
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    fit_canvas(&ctrl);
    ctrl.set_reduced_motion(false);
    ctrl.preview_card(0);
    for _ in 0..5 {
        ctrl.step_preview(std::time::Duration::from_millis(16));
    }
    fit_canvas(&ctrl);
    render_window_to_png(&out_dir.join("58_preview_opening_80ms.png"), false)?;
    while ctrl.step_preview(std::time::Duration::from_millis(16)) {}

    // Model the shared 120 ms fade at its halfway point on a bottom mount.
    ctrl.set_reduced_motion(true);
    mount(&ctrl, ShelfEdge::Bottom, 1920.0, 1032.0);
    ctrl.preview_card(0);
    fit_canvas(&ctrl);
    assert!(ctrl.begin_hide());
    ctrl.window().set_notch_opacity(0.5);
    render_edge_to_png(
        &out_dir.join("58b_preview_hiding_60ms.png"),
        false,
        ShelfEdge::Bottom,
    )?;
    ctrl.suspend();

    let _ = fs::remove_dir_all(&media);
    Ok(())
}

/// What the scripted screenshot player reports.
#[derive(Default)]
struct FakeVideo {
    playing: bool,
    position_ms: u64,
    muted: bool,
    frame: u64,
    unsupported: bool,
    /// Still opening the file: no frame yet.
    loading: bool,
}

const FAKE_DURATION_MS: u64 = 83_000;

struct FakePlayer {
    shared: Rc<RefCell<FakeVideo>>,
    size: (u32, u32),
}

impl cloudwind_platform::video::VideoPlayer for FakePlayer {
    fn play(&mut self) {
        let mut v = self.shared.borrow_mut();
        v.playing = true;
        v.frame += 1;
    }
    fn pause(&mut self) {
        self.shared.borrow_mut().playing = false;
    }
    fn seek(&mut self, position_ms: u64, _exact: bool) {
        let mut v = self.shared.borrow_mut();
        v.position_ms = position_ms;
        v.frame += 1;
    }
    fn set_muted(&mut self, muted: bool) {
        self.shared.borrow_mut().muted = muted;
    }
    fn status(&self) -> cloudwind_platform::video::VideoStatus {
        use cloudwind_platform::video::{VideoState, VideoStatus};
        let v = self.shared.borrow();
        VideoStatus {
            state: if v.loading {
                VideoState::Loading
            } else if v.playing {
                VideoState::Playing
            } else {
                VideoState::Paused
            },
            position_ms: v.position_ms,
            duration_ms: if v.loading { 0 } else { FAKE_DURATION_MS },
            muted: v.muted,
            frame_width: self.size.0,
            frame_height: self.size.1,
        }
    }
    fn read_frame(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64> {
        let seq = self.shared.borrow().frame + 1;
        if seq <= after || self.shared.borrow().loading {
            return None;
        }
        let (w, h) = self.size;
        sink(w, h, &fake_recording_frame(w, h));
        Some(seq)
    }
}

fn install_fake_player(shared: &Rc<RefCell<FakeVideo>>) {
    let shared = shared.clone();
    cloudwind_shelf_ui::set_player_factory(Some(Rc::new(move |_path: &Path, w: u32, h: u32| {
        if shared.borrow().unsupported {
            return None;
        }
        let size = cloudwind_platform::video::fit_frame(1920, 1080, w, h);
        Some(Box::new(FakePlayer {
            shared: shared.clone(),
            size,
        })
            as Box<dyn cloudwind_platform::video::VideoPlayer>)
    })));
}

/// A BGRA frame that reads as a screen recording: a dark app window with a sidebar, a toolbar,
/// a few content cards and a selection highlight.
fn fake_recording_frame(w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let fw = w as f32;
    let fh = h as f32;
    let rects: [(f32, f32, f32, f32, [u8; 3]); 9] = [
        (0.0, 0.0, 1.0, 1.0, [0x2a, 0x27, 0x24]),
        (0.0, 0.0, 1.0, 0.06, [0x3a, 0x35, 0x31]),
        (0.0, 0.06, 0.18, 1.0, [0x33, 0x2f, 0x2b]),
        (0.02, 0.12, 0.16, 0.16, [0x9a, 0x5a, 0x3c]),
        (0.22, 0.12, 0.58, 0.48, [0xb0, 0x8c, 0x5f]),
        (0.61, 0.12, 0.97, 0.48, [0x6f, 0x8f, 0x4f]),
        (0.22, 0.52, 0.58, 0.9, [0x8f, 0x62, 0x9c]),
        (0.61, 0.52, 0.97, 0.9, [0xc2, 0x8e, 0x3c]),
        (0.60, 0.50, 0.98, 0.92, [0xe8, 0xa8, 0x40]),
    ];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / fw, y as f32 / fh);
            let mut c = rects[0].4;
            for (i, &(x0, y0, x1, y1, col)) in rects.iter().enumerate().skip(1) {
                // The highlight (last) is an outline only.
                let inside = u >= x0 && u < x1 && v >= y0 && v < y1;
                if i == rects.len() - 1 {
                    let edge = inside
                        && !(u >= x0 + 0.004
                            && u < x1 - 0.004
                            && v >= y0 + 0.007
                            && v < y1 - 0.007);
                    if edge {
                        c = col;
                    }
                } else if inside {
                    c = col;
                }
            }
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[c[2], c[1], c[0], 255]);
        }
    }
    px
}

/// Inline playback states: playing with the control bar (pointer over the video), paused, Play
/// pressed while the file is still loading, and a file Windows can't decode.
fn video_shots(
    ctrl: &ShelfController,
    fake: &Rc<RefCell<FakeVideo>>,
    out_dir: &Path,
) -> anyhow::Result<()> {
    use slint::platform::WindowEvent;
    ctrl.preview_card(5);
    fit_canvas(ctrl);
    ctrl.step_preview_video();
    ctrl.toggle_preview_video();
    fake.borrow_mut().position_ms = 23_400;
    for _ in 0..3 {
        ctrl.step_preview_video();
    }
    let ui = ctrl.window();
    let over_video = slint::LogicalPosition::new(
        ui.get_shelf_canvas_width() * 0.5,
        ui.get_shelf_depth() + 8.0 + ui.get_preview_panel_height() * 0.45,
    );
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: over_video,
    });
    render_window_to_png(&out_dir.join("55b_preview_video_playing.png"), false)?;

    ctrl.toggle_preview_video();
    ctrl.step_preview_video();
    ui.window().dispatch_event(WindowEvent::PointerExited);
    render_window_to_png(&out_dir.join("55c_preview_video_paused.png"), false)?;

    ctrl.preview_card(4);
    *fake.borrow_mut() = FakeVideo {
        loading: true,
        ..Default::default()
    };
    ctrl.preview_card(5);
    fit_canvas(ctrl);
    ctrl.step_preview_video();
    ctrl.toggle_preview_video();
    ctrl.step_preview_video();
    render_window_to_png(&out_dir.join("55e_preview_video_loading.png"), false)?;

    ctrl.preview_card(4);
    *fake.borrow_mut() = FakeVideo {
        unsupported: true,
        ..Default::default()
    };
    ctrl.preview_card(5);
    fit_canvas(ctrl);
    render_window_to_png(&out_dir.join("55d_preview_video_unsupported.png"), false)?;
    *fake.borrow_mut() = FakeVideo::default();
    ctrl.preview_card(5);
    Ok(())
}

/// Appearance matrix shots: Dark & Light Ã— Docked & Floating Ã— Top & Left,
/// Extra Small & Extra Large size tiers, Light floating preview, Light drag/Quick Send,
/// and Light floating status notch.
fn appearance_shots(out_dir: &Path) -> anyhow::Result<()> {
    use cloudwind_shelf_core::{Category, CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL};

    let tmp = std::env::temp_dir().join("cloudwind-appearance-shots");
    let _ = fs::create_dir_all(&tmp);
    let landscape = tmp.join("landscape.png");
    write_landscape(&landscape, 640, 420)?;

    let store = Arc::new(FakeStore::new());
    cloudwind_shelf_core::fake::seed(&store, FIXED_NOW);
    // Add a Grain category with its slate colour plus muted & tonal categories so light-mode
    // pill adaptation is exercised alongside the seeded items.
    store.upsert_category(Category {
        id: CategoryId("cat-grain".into()),
        name: "Grain".into(),
        position: 0,
        color: Some("#24323C".into()),
    })?;
    store.upsert_category(Category {
        id: CategoryId(CAT_PROMPTS.into()),
        name: "Prompts".into(),
        position: 1,
        color: Some(CATEGORY_COLORS_MUTED[0].hex.into()),
    })?;
    store.upsert_category(Category {
        id: CategoryId(CAT_COLORS.into()),
        name: "Colors".into(),
        position: 2,
        color: Some(CATEGORY_COLORS_TONAL[0].hex.into()),
    })?;
    store.upsert_category(Category {
        id: CategoryId(CAT_ASSETS.into()),
        name: "Assets".into(),
        position: 3,
        color: Some(CATEGORY_COLORS_MUTED[2].hex.into()),
    })?;
    // Seed a landscape photo so media scrims & preview show cleanly in light mode too.
    store.insert(NewItem::from_file(
        Lane::Clipboard,
        landscape.clone(),
        148_200,
        "image/png",
        Some("alpine-dawn.png".into()),
        Origin::pc(Some(SourceApp {
            name: "Photos".into(),
            key: None,
            icon_png: None,
        })),
        FIXED_NOW - 15,
    ))?;

    let api = Arc::new(FakeShelfApi::with_store(
        store,
        cloudwind_shelf_core::fake::sample_devices(),
    ));
    let ctrl = ShelfController::attach_deterministic(
        screenshot_window()?,
        api as Arc<dyn ShelfApi>,
        FIXED_NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.window().show()?;
    ctrl.select_tab("history");

    // 70: Light + Docked + Top (Medium)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.set_shelf_style(false, 0.0);
    ctrl.set_shelf_size(ShelfSize::Medium);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("70_light_docked_top.png"),
        true,
        ShelfEdge::Top,
    )?;

    // 71: Light + Floating + Top (Medium)
    ctrl.set_shelf_style(true, 12.0);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("71_light_floating_top.png"),
        true,
        ShelfEdge::Top,
    )?;

    // 72: Dark + Floating + Top (Medium)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_shelf_style(true, 12.0);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("72_dark_floating_top.png"),
        false,
        ShelfEdge::Top,
    )?;

    // 73: Light + Docked + Left (Medium)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.set_shelf_style(false, 0.0);
    mount(&ctrl, ShelfEdge::Left, 1032.0, 1920.0);
    render_edge_to_png(
        &out_dir.join("73_light_docked_left.png"),
        true,
        ShelfEdge::Left,
    )?;

    // 74: Light + Floating + Left (Medium)
    ctrl.set_shelf_style(true, 12.0);
    mount(&ctrl, ShelfEdge::Left, 1032.0, 1920.0);
    render_edge_to_png(
        &out_dir.join("74_light_floating_left.png"),
        true,
        ShelfEdge::Left,
    )?;

    // 75: Dark + Floating + Left (Medium)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_shelf_style(true, 12.0);
    mount(&ctrl, ShelfEdge::Left, 1032.0, 1920.0);
    render_edge_to_png(
        &out_dir.join("75_dark_floating_left.png"),
        false,
        ShelfEdge::Left,
    )?;

    // 76 & 77: Size tiers XS and XL on Top (Dark Docked)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_shelf_style(false, 0.0);
    ctrl.set_shelf_size(ShelfSize::ExtraSmall);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(&out_dir.join("76_tier_xs_top.png"), false, ShelfEdge::Top)?;

    ctrl.set_shelf_size(ShelfSize::ExtraLarge);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(&out_dir.join("77_tier_xl_top.png"), false, ShelfEdge::Top)?;

    // 78 & 79: Size tiers XS and XL on Left (Light Floating)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.set_shelf_style(true, 12.0);
    ctrl.set_shelf_size(ShelfSize::ExtraSmall);
    mount(&ctrl, ShelfEdge::Left, 1032.0, 1920.0);
    render_edge_to_png(&out_dir.join("78_tier_xs_left.png"), true, ShelfEdge::Left)?;

    ctrl.set_shelf_size(ShelfSize::ExtraLarge);
    mount(&ctrl, ShelfEdge::Left, 1032.0, 1920.0);
    render_edge_to_png(&out_dir.join("79_tier_xl_left.png"), true, ShelfEdge::Left)?;

    // 80: Light + Floating + Top with Preview panel open (Medium)
    ctrl.set_shelf_size(ShelfSize::Medium);
    ctrl.set_theme(ThemeMode::Light);
    ctrl.set_shelf_style(true, 12.0);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    ctrl.preview_card(0);
    fit_canvas(&ctrl);
    render_edge_to_png(
        &out_dir.join("80_light_floating_preview.png"),
        true,
        ShelfEdge::Top,
    )?;
    ctrl.close_preview();

    // 81: Light + Floating + Top in Drag mode (DropZone + QuickSendBox)
    ctrl.set_mode(ShelfMode::Drag);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("81_light_floating_drag.png"),
        true,
        ShelfEdge::Top,
    )?;
    ctrl.set_mode(ShelfMode::Normal);

    // 82: Light StatusNotch (docked top-centre; status notch stays top-centre regardless of shelf style)
    let notch = StatusNotch::new()?;
    configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", true);
    configure_status_notch_theme(&notch, ThemeMode::Light);
    notch.window().set_size(LogicalSize::new(
        notch.get_canvas_width(),
        notch.get_canvas_height(),
    ));
    notch.show()?;
    notch.set_shown(true);
    render_edge_to_png(
        &out_dir.join("82_light_status_notch.png"),
        true,
        ShelfEdge::Top,
    )?;

    pair_notch_shots(&out_dir)?;
    secret_shots(&out_dir)?;
    preview_edit_shots(&out_dir)?;
    card_redesign_shots(&out_dir)?;

    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Secret card showcase (dark and light) plus preview panel hidden and revealed states.
/// Uses obviously fake placeholder values only (`sk-test-XXXX...`).
fn stack_pill_shots(ctrl: &ShelfController, out_dir: &Path) -> anyhow::Result<()> {
    let w = ctrl.window();
    for (theme, suffix, light) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        w.set_toast_shown(false);
        render_window_to_png(&out_dir.join(format!("15j_stack_pill_{suffix}.png")), light)?;
        w.invoke_stack_arm();
        w.set_toast_shown(false);
        render_window_to_png(
            &out_dir.join(format!("15j_stack_pill_armed_{suffix}.png")),
            light,
        )?;
        w.invoke_stack_disarm();
    }
    Ok(())
}

fn stack_shots(out_dir: &Path, include_pill: bool) -> anyhow::Result<()> {
    let store = Arc::new(FakeStore::new());
    let mut ids = Vec::new();
    for (index, text) in [
        "Release checklist",
        "Design review notes",
        "https://example.org/roadmap",
    ]
    .into_iter()
    .enumerate()
    {
        ids.push(
            store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    text,
                    Origin::pc(None),
                    FIXED_NOW - 60 + index as u64,
                ))?
                .id,
        );
    }
    let mut secret = NewItem::from_text(
        Lane::Clipboard,
        "synthetic secret fixture",
        Origin::pc(None),
        FIXED_NOW,
    );
    secret.secret_kind = Some(SecretKind::Password);
    secret.secret_concealed = true;
    let secret = store.insert(secret)?.id;

    if include_pill {
        let ctrl = showcase(store.clone(), CardSize::Default)?;
        for id in &ids {
            ctrl.window().invoke_stack_toggle_card(id.0.as_str().into());
        }
        stack_pill_shots(&ctrl, out_dir)?;
    }

    let ctrl = showcase(store, CardSize::Default)?;
    let stack = ctrl.paste_stack();
    let with_secret = [ids[0].clone(), secret, ids[2].clone()];
    for (theme, suffix, light) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        for (state, items) in [
            ("empty", &[][..]),
            ("three_items", ids.as_slice()),
            ("concealed_secret", &with_secret[..]),
        ] {
            {
                let mut stack = stack.lock().unwrap();
                stack.clear();
                stack.start_collecting();
                stack.on_copied(items);
            }
            ctrl.set_mode(ShelfMode::Stack);
            ctrl.sync_paste_stack();
            mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
            render_window_to_png(
                &out_dir.join(format!("97_stack_shelf_{state}_{suffix}.png")),
                light,
            )?;
        }
    }
    Ok(())
}

fn secret_shots(out_dir: &Path) -> anyhow::Result<()> {
    let store = Arc::new(FakeStore::new());
    let make_secret = |val: &str,
                       kind: SecretKind,
                       age_secs: u64,
                       expires_in: Option<u64>,
                       custom_title: Option<&str>,
                       app_name: &str| {
        let mut item = NewItem::from_text(
            Lane::Clipboard,
            val,
            Origin::pc(Some(SourceApp {
                name: app_name.to_owned(),
                key: None,
                icon_png: None,
            })),
            FIXED_NOW - age_secs,
        );
        item.secret_kind = Some(kind);
        item.secret_concealed = true;
        item.expires_at = expires_in.map(|secs| FIXED_NOW + secs);
        item.custom_title = custom_title.map(str::to_owned);
        item
    };

    // Newest first: renamed kept API key, default API key, Password, kept Auth token, normal text.
    store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Release checklist: verify DPAPI sealing and reveal window before tagging.",
        Origin::pc(Some(SourceApp {
            name: "VS Code".to_owned(),
            key: None,
            icon_png: None,
        })),
        FIXED_NOW - 900,
    ))?;
    store.insert(make_secret(
        "ghp_test_XXXX0000FAKE0000TOKEN0000000000",
        SecretKind::AuthToken,
        420,
        None,
        Some("Staging deploy token"),
        "Terminal",
    ))?;
    store.insert(make_secret(
        "FakeTestPw!XXXX-0000",
        SecretKind::Password,
        240,
        Some(3360),
        None,
        "Browser",
    ))?;
    store.insert(make_secret(
        "sk-test-XXXX-1111-FAKE-DEFAULT-KEY",
        SecretKind::ApiKey,
        120,
        Some(3480),
        None,
        "Browser",
    ))?;
    let fake_revealed_value = "sk-test-XXXX-0000-FAKE-GOOGLE-API-KEY-9999";
    let google_key = store.insert(make_secret(
        fake_revealed_value,
        SecretKind::ApiKey,
        30,
        None,
        Some("Google API key"),
        "Chrome",
    ))?;

    let ctrl = showcase(store.clone(), CardSize::Default)?;
    ctrl.set_shelf_size(ShelfSize::Medium);
    ctrl.set_shelf_style(false, 0.0);

    // 83: Secret cards in Dark theme (resting)
    ctrl.set_theme(ThemeMode::Dark);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("83_secrets_cards_dark.png"),
        false,
        ShelfEdge::Top,
    )?;

    // 84: Secret cards in Light theme (resting)
    ctrl.set_theme(ThemeMode::Light);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("84_secrets_cards_light.png"),
        true,
        ShelfEdge::Top,
    )?;

    // 85: Secret preview hidden (Dark theme)
    ctrl.set_theme(ThemeMode::Dark);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    ctrl.preview_card(0);
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    render_edge_to_png(
        &out_dir.join("85_secrets_preview_hidden_dark.png"),
        false,
        ShelfEdge::Top,
    )?;

    // 86: Secret preview revealed with 45s countdown (Dark theme)
    let now = std::time::Instant::now();
    ctrl.reveal_secret_for_test(&google_key.id, fake_revealed_value.to_owned(), now);
    ctrl.advance_secret_reveal_at(now + std::time::Duration::from_secs(15));
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    render_edge_to_png(
        &out_dir.join("86_secrets_preview_revealed_dark.png"),
        false,
        ShelfEdge::Top,
    )?;

    // 87: Secret preview revealed (Light theme)
    ctrl.set_theme(ThemeMode::Light);
    render_edge_to_png(
        &out_dir.join("87_secrets_preview_revealed_light.png"),
        true,
        ShelfEdge::Top,
    )?;

    // 88: Secret preview hidden (Light theme)
    ctrl.window().invoke_preview_hide_secret();
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    render_edge_to_png(
        &out_dir.join("88_secrets_preview_hidden_light.png"),
        true,
        ShelfEdge::Top,
    )?;

    // 97: Renaming a secret in the preview editor: title field only, the value stays hidden.
    for (theme, suffix, light_bg) in [
        (ThemeMode::Light, "light", true),
        (ThemeMode::Dark, "dark", false),
    ] {
        ctrl.set_theme(theme);
        ctrl.window().invoke_preview_edit(true);
        fit_canvas(&ctrl);
        slint::platform::update_timers_and_animations();
        render_edge_to_png(
            &out_dir.join(format!("97_preview_secret_rename_{suffix}.png")),
            light_bg,
            ShelfEdge::Top,
        )?;
        ctrl.window().invoke_preview_edit_cancel();
    }

    // 98: Editing a secret's value: after OS auth (or inside the 60 s window) the preview
    // editor opens with the decrypted value below the title. Fake value only.
    for (theme, suffix, light_bg) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        ctrl.edit_secret_for_test(
            &google_key.id,
            "sk-test-XXXX-0000-FAKE-ROTATED-KEY".to_owned(),
        );
        fit_canvas(&ctrl);
        slint::platform::update_timers_and_animations();
        render_edge_to_png(
            &out_dir.join(format!("98_preview_secret_edit_value_{suffix}.png")),
            light_bg,
            ShelfEdge::Top,
        )?;
        ctrl.window().invoke_preview_edit_cancel();
    }
    ctrl.close_preview();
    ctrl.set_theme(ThemeMode::Dark);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);

    // 99: Right-click "Protect" on a plain card, and "Rename title" / "Unprotect" on a secret.
    let weak = ctrl.window().as_weak();
    ctrl.window().on_menu_canvas_changed(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_size(LogicalSize::new(
                ui.get_shelf_canvas_width(),
                ui.get_shelf_canvas_height(),
            ));
        }
    });
    ctrl.window().invoke_open_menu_for_slot(4, 920.0, 120.0);
    render_edge_to_png(
        &out_dir.join("99_protect_menu_dark.png"),
        false,
        ShelfEdge::Top,
    )?;
    ctrl.window().set_category_menu_open(false);
    ctrl.window().invoke_open_menu_for_slot(0, 640.0, 120.0);
    render_edge_to_png(
        &out_dir.join("99b_unprotect_menu_dark.png"),
        false,
        ShelfEdge::Top,
    )?;
    ctrl.window().set_category_menu_open(false);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);

    // 100: A protected file previews locked; its button opens a short-lived decrypted copy
    // after OS auth (no thumbnail, name or contents on screen).
    let pdf = store.insert(NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("Q3-salaries.pdf"),
        482_133,
        "application/pdf",
        None,
        Origin::pc(None),
        FIXED_NOW - 10,
    ))?;
    store.protect_item(&pdf.id)?;
    ctrl.select_tab("history");
    ctrl.preview_card(0);
    fit_canvas(&ctrl);
    for (theme, suffix, light_bg) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        render_edge_to_png(
            &out_dir.join(format!("100_protected_file_preview_{suffix}.png")),
            light_bg,
            ShelfEdge::Top,
        )?;
    }

    ctrl.close_preview();
    Ok(())
}

/// 90-96. Preview editing, title-above-media, large scrolled HTML rich clip, New clip (dark &
/// light), and Quick Send white saved tick.
fn preview_edit_shots(out_dir: &Path) -> anyhow::Result<()> {
    use slint::Model as _;
    let media = std::env::temp_dir().join(format!(
        "cloudwind-preview-edit-shots-{}",
        std::process::id()
    ));
    fs::create_dir_all(&media)?;
    let landscape = media.join("alpine-sunrise.png");
    write_landscape(&landscape, 2400, 1340)?;
    let og = media.join("link-og-hills.png");
    write_landscape(&og, 1200, 630)?;
    let qs_photo = media.join("camera-roll.png");
    write_landscape(&qs_photo, 1200, 900)?;

    let store = Arc::new(FakeStore::new());
    // 0: Landscape photo with custom title (title shown above media)
    store.insert(
        NewItem::from_file(
            Lane::Clipboard,
            landscape.clone(),
            fs::metadata(&landscape)?.len(),
            "image/png",
            None,
            Origin::pc(Some(SourceApp {
                name: "Photos".into(),
                key: None,
                icon_png: None,
            })),
            FIXED_NOW - 10,
        )
        .with_custom_title(Some("Alpine Sunrise â€” Raw Export".into())),
    )?;

    // 1: Normal text clip (for view + edit mode)
    store.insert(
        NewItem::from_text(
            Lane::Clipboard,
            "Release notes: Preview editing\n\n\
             Editing now lives right inside the preview panel so long clips scroll naturally and \
             Save / Cancel stay anchored at the bottom.\n\n\
             Press Ctrl+S or Ctrl+Enter to save, or Esc to cancel.",
            Origin::pc(Some(SourceApp {
                name: "Notes".into(),
                key: None,
                icon_png: None,
            })),
            FIXED_NOW - 20,
        )
        .with_custom_title(Some("Release Notes Draft".into())),
    )?;

    // 2: Large rich HTML clip (> 20,000 chars across many sections so it scrolls & shows HTML badge)
    let large_html_plain: String = (1..=180)
        .map(|i| {
            format!(
                "Section {i:02} â€” Quarterly Architecture Review\n\
                 Summary: Rich HTML clipboard content captured from the browser preserves bold, \
                 italics, headings, tables, and hyperlinks when pasted into Word or Google Docs. \
                 Use Paste as plain text from the header whenever you need unformatted prose."
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let rich_item = store.insert(NewItem::from_text(
        Lane::Clipboard,
        large_html_plain,
        Origin::pc(Some(SourceApp {
            name: "Chrome".into(),
            key: None,
            icon_png: None,
        })),
        FIXED_NOW - 30,
    ))?;
    store.set_rich_formats(
        &rich_item.id,
        Some(b"<h1>Quarterly Architecture Review</h1><p><b>Summary:</b> Rich HTML clip.</p>"),
        None,
    )?;

    // 3: Link with thumbnail (title above thumbnail, description & URL below)
    let link_it = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://dribbble.com/shots/24051877-Rolling-Hills-Poster",
        Origin::pc(None),
        FIXED_NOW - 40,
    ))?;
    store.set_link_meta(
        &link_it.id,
        Some(LinkMeta {
            title: Some("Rolling Hills Poster by Mara Lind".into()),
            description: Some(
                "A calm sunrise over layered green hills, drawn as flat shapes with soft gradients. \
                 Available as a 50 x 70 cm print and desktop wallpaper."
                    .into(),
            ),
            image: Some(og.clone()),
            image_kind: cloudwind_shelf_core::LinkImageKind::Preview,
            favicon: None,
            fetched_at: FIXED_NOW,
        }),
    )?;

    // Quick Send photo item to verify the white "Saved to device" tick.
    store.insert(
        NewItem::from_file(
            Lane::QuickSend,
            qs_photo.clone(),
            fs::metadata(&qs_photo)?.len(),
            "image/png",
            None,
            Origin::device("Pixel 8"),
            FIXED_NOW - 5,
        )
        .expiring_at(Some(FIXED_NOW + 3600)),
    )?;

    let ctrl = showcase(store, CardSize::Default)?;
    ctrl.set_preview_double_click_interval(std::time::Duration::ZERO);
    let ui = ctrl.window();

    for (theme, suffix, light_bg) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        ctrl.select_tab("history");
        ctrl.close_preview();

        // Text preview: View mode
        ctrl.preview_card(1);
        fit_canvas(&ctrl);
        render_window_to_png(
            &out_dir.join(format!("90_preview_text_view_{suffix}.png")),
            light_bg,
        )?;

        // Text preview: Edit mode (focus body so focus border is clearly visible)
        ui.invoke_preview_edit(false);
        fit_canvas(&ctrl);
        slint::platform::update_timers_and_animations();
        render_window_to_png(
            &out_dir.join(format!("91_preview_text_edit_{suffix}.png")),
            light_bg,
        )?;
        ui.invoke_preview_edit_cancel();

        // Image preview: Title above media
        ctrl.preview_card(0);
        fit_canvas(&ctrl);
        render_window_to_png(
            &out_dir.join(format!("92_preview_image_title_above_{suffix}.png")),
            light_bg,
        )?;

        // Large rich HTML preview: HTML badge + Paste as plain text + scrolled down!
        ctrl.preview_card(2);
        fit_canvas(&ctrl);
        let scroll_pt = slint::LogicalPosition::new(
            ui.get_shelf_canvas_width() * 0.5,
            ui.get_shelf_depth() + 8.0 + ui.get_preview_panel_height() * 0.55,
        );
        for _ in 0..8 {
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: scroll_pt,
                    delta_x: 0.0,
                    delta_y: -140.0,
                });
        }
        render_window_to_png(
            &out_dir.join(format!("93_preview_large_html_scrolled_{suffix}.png")),
            light_bg,
        )?;
        ctrl.close_preview();

        // New clip (Ctrl+N) in preview panel
        ui.invoke_open_new_clip();
        fit_canvas(&ctrl);
        slint::platform::update_timers_and_animations();
        render_window_to_png(
            &out_dir.join(format!("94_preview_new_clip_{suffix}.png")),
            light_bg,
        )?;
        ui.invoke_preview_edit_cancel();
    }

    // Link with thumbnail (title above thumbnail, description below)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.select_tab("history");
    ctrl.preview_card(3);
    fit_canvas(&ctrl);
    render_window_to_png(
        &out_dir.join("95_preview_link_thumb_title_above_dark.png"),
        false,
    )?;
    ctrl.close_preview();

    // Quick Send card with saved tick (white!)
    ctrl.select_tab("quick-send");
    let qs_id = ui
        .get_visible_cards()
        .row_data(0)
        .expect("quick send card")
        .id;
    ctrl.set_force_hover_index(Some(0));
    ui.invoke_card_save_finished(qs_id, "".into());
    fit_canvas(&ctrl);
    render_window_to_png(&out_dir.join("96_quick_send_saved_tick_white.png"), false)?;
    ctrl.set_force_hover_index(None);

    let _ = fs::remove_dir_all(&media);
    Ok(())
}

/// 98. Card redesign showcase: every card type at rest & on hover (flat non-image hover, Eye+Star
/// top-right), renamed text/link/file/colour/secret, border-only selection, Ctrl-held badges,
/// dark & light themes, Small & Large card sizes.
fn card_redesign_shots(out_dir: &Path) -> anyhow::Result<()> {
    let tmp = std::env::temp_dir().join(format!("cloudwind-card-redesign-{}", std::process::id()));
    fs::create_dir_all(&tmp)?;
    let photo = write_photo(&tmp, "alpine-dawn.png", [72, 118, 176], [234, 186, 138])?;
    let video = write_photo(&tmp, "demo-walkthrough.mp4", [44, 58, 92], [18, 22, 34])?;
    let link_og = write_photo(
        &tmp,
        "design-system-og.png",
        [228, 236, 248],
        [188, 206, 232],
    )?;
    let app = |name: &str| {
        Origin::pc(Some(SourceApp {
            name: name.into(),
            key: None,
            icon_png: None,
        }))
    };

    // Renamed cards across text, rich text, link with preview, link without preview, file, colour, secret.
    let renamed_store = Arc::new(FakeStore::new());
    let mut sec = NewItem::from_text(
        Lane::Clipboard,
        "sk-test-XXXX-0000-FAKE",
        app("Chrome"),
        FIXED_NOW - 700,
    )
    .with_custom_title(Some("Google Maps API key".into()));
    sec.secret_kind = Some(SecretKind::ApiKey);
    sec.secret_concealed = true;
    renamed_store.insert(sec)?;
    renamed_store.insert(
        NewItem::from_text(Lane::Clipboard, "#0A84FF", app("Figma"), FIXED_NOW - 600)
            .with_custom_title(Some("Primary Accent Blue".into())),
    )?;
    renamed_store.insert(
        NewItem::from_file(
            Lane::Clipboard,
            PathBuf::from("Q4-quarterly-financial-report-final-v3.pdf"),
            1_153_434,
            "application/pdf",
            None,
            app("File Explorer"),
            FIXED_NOW - 500,
        )
        .with_custom_title(Some("Q4 Board Pack".into())),
    )?;
    let renamed_link_plain = renamed_store.insert(
        NewItem::from_text(
            Lane::Clipboard,
            "https://docs.rs/slint/latest/slint/struct.Timer.html",
            app("Firefox"),
            FIXED_NOW - 400,
        )
        .with_custom_title(Some("Slint Timer Docs".into())),
    )?;
    renamed_store.set_link_meta(
        &renamed_link_plain.id,
        Some(LinkMeta {
            title: Some("Timer in slint - Rust".into()),
            image: None,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    let renamed_link_thumb = renamed_store.insert(
        NewItem::from_text(
            Lane::Clipboard,
            "https://linear.app/method",
            app("Firefox"),
            FIXED_NOW - 300,
        )
        .with_custom_title(Some("Team Product Playbook".into())),
    )?;
    renamed_store.set_link_meta(
        &renamed_link_thumb.id,
        Some(LinkMeta {
            title: Some("The Linear Method: practices for building software".into()),
            image: Some(link_og.clone()),
            image_kind: cloudwind_shelf_core::LinkImageKind::Preview,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    let rich_renamed = renamed_store.insert(
        NewItem::from_text(
            Lane::Clipboard,
            "This entire body paragraph must be hidden because the card has a custom title.",
            app("Word"),
            FIXED_NOW - 200,
        )
        .with_custom_title(Some("Q1 Kickoff Summary".into())),
    )?;
    renamed_store.set_rich_formats(&rich_renamed.id, Some(b"<b>Q1</b>"), None)?;
    renamed_store.insert(
        NewItem::from_text(
            Lane::Clipboard,
            "ssh -i ~/.ssh/prod.pem deploy@10.0.14.8 -- hidden body text when renamed",
            app("Windows Terminal"),
            FIXED_NOW - 100,
        )
        .with_custom_title(Some("Prod Bastion SSH".into())),
    )?;

    let ctrl = showcase(renamed_store, CardSize::Default)?;
    ctrl.set_shelf_size(ShelfSize::ExtraLarge);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    for (theme, suffix, light_bg) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl.set_theme(theme);
        render_edge_to_png(
            &out_dir.join(format!("98a_renamed_cards_{suffix}.png")),
            light_bg,
            ShelfEdge::Top,
        )?;
    }

    // All-types strip: text, rich, link+thumb, link-plain, image, video, audio, json, zip, colour, secret.
    let all_store = Arc::new(FakeStore::new());
    let mut s_pw = NewItem::from_text(
        Lane::Clipboard,
        "FakeTestPw!0000",
        app("Browser"),
        FIXED_NOW - 1100,
    );
    s_pw.secret_kind = Some(SecretKind::Password);
    s_pw.secret_concealed = true;
    s_pw.expires_at = Some(FIXED_NOW + 3000);
    all_store.insert(s_pw)?;
    all_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "#F5A353",
        app("Figma"),
        FIXED_NOW - 1000,
    ))?;
    all_store.insert(NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("release-bundle.zip"),
        18_874_368,
        "application/zip",
        None,
        app("File Explorer"),
        FIXED_NOW - 900,
    ))?;
    all_store.insert(NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("settings-schema.json"),
        14_336,
        "application/json",
        None,
        app("Visual Studio Code"),
        FIXED_NOW - 800,
    ))?;
    all_store.insert(NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("podcast-intro.mp3"),
        4_404_019,
        "audio/mpeg",
        None,
        app("File Explorer"),
        FIXED_NOW - 700,
    ))?;
    all_store.insert(NewItem::from_file(
        Lane::Clipboard,
        video.clone(),
        13_002_342,
        "video/mp4",
        None,
        app("Photos"),
        FIXED_NOW - 600,
    ))?;
    all_store.insert(NewItem::from_file(
        Lane::Clipboard,
        photo.clone(),
        295_000,
        "image/png",
        None,
        app("Photos"),
        FIXED_NOW - 500,
    ))?;
    let l_plain = all_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://github.com/slint-ui/slint/releases",
        app("Firefox"),
        FIXED_NOW - 400,
    ))?;
    all_store.set_link_meta(
        &l_plain.id,
        Some(LinkMeta {
            title: Some("Slint releases and migration notes".into()),
            image: None,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    let l_thumb = all_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://slint.dev/docs",
        app("Firefox"),
        FIXED_NOW - 300,
    ))?;
    all_store.set_link_meta(
        &l_thumb.id,
        Some(LinkMeta {
            title: Some("Slint 1.19 Documentation and UI Reference".into()),
            image: Some(link_og),
            image_kind: cloudwind_shelf_core::LinkImageKind::Preview,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    let rich_plain = all_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Formatted meeting summary with bold headings and bullet points copied from docs.",
        app("Chrome"),
        FIXED_NOW - 200,
    ))?;
    all_store.set_rich_formats(&rich_plain.id, Some(b"<b>Formatted</b>"), None)?;
    all_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Plain clipboard note that wraps cleanly to three lines with an ellipsis when more text follows.",
        app("Notepad"),
        FIXED_NOW - 100,
    ))?;

    let ctrl2 = showcase(all_store, CardSize::Default)?;
    ctrl2.set_shelf_size(ShelfSize::ExtraLarge);
    mount(&ctrl2, ShelfEdge::Top, 1920.0, 1032.0);
    // Hover on non-image (rich text card 1) + border-only selection on card 0 + Ctrl held badges!
    ctrl2.select_indices(&[0]);
    ctrl2.set_force_hover_index(Some(1));
    ctrl2.window().set_slint_pick_modifier_held(true);
    for (theme, suffix, light_bg) in [
        (ThemeMode::Dark, "dark", false),
        (ThemeMode::Light, "light", true),
    ] {
        ctrl2.set_theme(theme);
        render_edge_to_png(
            &out_dir.join(format!("98b_all_types_hover_ctrl_{suffix}.png")),
            light_bg,
            ShelfEdge::Top,
        )?;
    }

    // Scrolled right to show video, audio, json, zip, colour, secret â€” hover on colour swatch (no charcoal gradient!).
    ctrl2.set_theme(ThemeMode::Dark);
    ctrl2.window().set_slint_pick_modifier_held(false);
    ctrl2.select_indices(&[]);
    ctrl2.window().invoke_ensure_card_visible(10);
    ctrl2.set_force_hover_index(Some(9));
    render_edge_to_png(
        &out_dir.join("98c_media_file_color_secret_hover.png"),
        false,
        ShelfEdge::Top,
    )?;
    ctrl2.set_force_hover_index(None);

    // Small and Large card sizes with the new layout.
    ctrl2.window().invoke_reset_scroll();
    ctrl2.set_card_size(CardSize::Small);
    mount(&ctrl2, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("98d_all_types_small.png"),
        false,
        ShelfEdge::Top,
    )?;
    ctrl2.set_card_size(CardSize::Large);
    mount(&ctrl2, ShelfEdge::Top, 1920.0, 1032.0);
    render_edge_to_png(
        &out_dir.join("98e_all_types_large.png"),
        false,
        ShelfEdge::Top,
    )?;

    // The same cards without the bottom line (app, type, time), every kind and size.
    ctrl2.set_card_details(false);
    for (size, name) in [
        (CardSize::Large, "large"),
        (CardSize::Default, "default"),
        (CardSize::Small, "small"),
    ] {
        ctrl2.set_card_size(size);
        mount(&ctrl2, ShelfEdge::Top, 1920.0, 1032.0);
        for (theme, suffix, light_bg) in [
            (ThemeMode::Dark, "dark", false),
            (ThemeMode::Light, "light", true),
        ] {
            ctrl2.set_theme(theme);
            ctrl2.window().set_slint_pick_modifier_held(false);
            for (part, card) in [("start", 0), ("end", 30)] {
                ctrl2.window().invoke_reset_scroll();
                ctrl2.window().invoke_ensure_card_visible(card);
                render_edge_to_png(
                    &out_dir.join(format!("99_no_details_{name}_{suffix}_{part}.png")),
                    light_bg,
                    ShelfEdge::Top,
                )?;
            }
        }
    }
    ctrl2.window().invoke_reset_scroll();
    ctrl2.window().set_slint_pick_modifier_held(true);
    render_edge_to_png(
        &out_dir.join("99b_no_details_ctrl.png"),
        true,
        ShelfEdge::Top,
    )?;

    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

/// High-resolution anti-aliased golden-hour alpine horizon PNG for README hero & preview shots.
fn write_studio_landscape(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let (w, h) = (1600u32, 900u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    let fw = w as f32;
    let fh = h as f32;

    let ridge = |nx: f32,
                 base: f32,
                 a1: f32,
                 f1: f32,
                 p1: f32,
                 a2: f32,
                 f2: f32,
                 p2: f32,
                 a3: f32,
                 f3: f32,
                 p3: f32|
     -> f32 {
        base + (nx * f1 + p1).sin() * a1 + (nx * f2 + p2).sin() * a2 + (nx * f3 + p3).sin() * a3
    };
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t.clamp(0.0, 1.0);
    let smoothstep = |e0: f32, e1: f32, x: f32| {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };

    for y in 0..h {
        let ny = y as f32 / fh;
        for x in 0..w {
            let nx = x as f32 / fw;

            // Multi-stop golden-hour sky: deep twilight indigo -> soft lavender-blue -> warm apricot horizon
            let (mut r, mut g, mut b) = if ny < 0.38 {
                let t = ny / 0.38;
                (
                    lerp(36.0, 96.0, t),
                    lerp(56.0, 118.0, t),
                    lerp(108.0, 166.0, t),
                )
            } else {
                let t = ((ny - 0.38) / 0.34).clamp(0.0, 1.0);
                (
                    lerp(96.0, 242.0, t),
                    lerp(118.0, 186.0, t),
                    lerp(166.0, 144.0, t),
                )
            };

            // Warm sun halo just above the distant ridge
            let sx = (nx - 0.67) * (fw / fh);
            let sy = ny - 0.51;
            let dist = (sx * sx + sy * sy).sqrt();
            let halo = (-dist * 3.4).exp();
            let disc = 1.0 - smoothstep(0.042, 0.056, dist);
            r = lerp(r, 255.0, (halo * 0.45 + disc * 0.92).min(1.0));
            g = lerp(g, 232.0, (halo * 0.38 + disc * 0.90).min(1.0));
            b = lerp(b, 196.0, (halo * 0.25 + disc * 0.85).min(1.0));

            // 4 layered misty mountain ridges with sub-pixel smoothstep anti-aliasing
            let layers: [(f32, [f32; 3], [f32; 3]); 4] = [
                (
                    ridge(nx, 0.57, 0.060, 4.2, 0.4, 0.028, 9.5, 1.8, 0.011, 19.0, 0.7),
                    [114.0, 116.0, 148.0],
                    [156.0, 142.0, 160.0],
                ),
                (
                    ridge(nx, 0.65, 0.055, 3.6, 2.2, 0.026, 8.2, 0.5, 0.010, 17.5, 2.4),
                    [74.0, 84.0, 116.0],
                    [102.0, 100.0, 128.0],
                ),
                (
                    ridge(
                        nx, 0.74, 0.050, 4.8, 4.1, 0.022, 10.4, 3.0, 0.009, 21.0, 1.1,
                    ),
                    [44.0, 56.0, 82.0],
                    [62.0, 72.0, 96.0],
                ),
                (
                    ridge(nx, 0.83, 0.042, 3.9, 1.0, 0.019, 8.8, 4.7, 0.008, 18.0, 3.3),
                    [24.0, 34.0, 52.0],
                    [34.0, 46.0, 66.0],
                ),
            ];

            for (ry, top_col, bot_col) in layers {
                let cov = smoothstep(ry - 0.0022, ry + 0.0022, ny);
                if cov > 0.0 {
                    let depth = ((ny - ry) / (1.0 - ry).max(0.05)).clamp(0.0, 1.0);
                    let lr = lerp(top_col[0], bot_col[0], depth);
                    let lg = lerp(top_col[1], bot_col[1], depth);
                    let lb = lerp(top_col[2], bot_col[2], depth);
                    r = lerp(r, lr, cov);
                    g = lerp(g, lg, cov);
                    b = lerp(b, lb, cov);
                }
            }

            px.push(r.round().clamp(0.0, 255.0) as u8);
            px.push(g.round().clamp(0.0, 255.0) as u8);
            px.push(b.round().clamp(0.0, 255.0) as u8);
            px.push(255);
        }
    }

    let path = dir.join(name);
    let mut enc = png::Encoder::new(BufWriter::new(File::create(&path)?), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&px)?;
    Ok(path)
}

/// Composite the Shelf (docked or floating on any edge) onto a wallpaper image or studio-grey fallback.
fn render_readme_to_png(
    path: &Path,
    wallpaper: Option<&image::RgbaImage>,
    edge: ShelfEdge,
    pad_along: u32,
    pad_opp: u32,
    crop_y_bias: f32,
) -> anyhow::Result<()> {
    slint::platform::update_timers_and_animations();

    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window must exist");
    let panel = win.size();

    win.request_redraw();
    let mut panel_buf = vec![
        PremultipliedRgbaColor {
            alpha: 0,
            red: 0,
            green: 0,
            blue: 0,
        };
        (panel.width * panel.height) as usize
    ];
    win.draw_if_needed(|renderer| {
        renderer.render(&mut panel_buf, panel.width as usize);
    });

    let (out_w, out_h, off_x, off_y) = match edge {
        ShelfEdge::Top => (
            panel.width + pad_along * 2,
            panel.height + pad_opp,
            pad_along,
            0,
        ),
        ShelfEdge::Bottom => (
            panel.width + pad_along * 2,
            panel.height + pad_opp,
            pad_along,
            pad_opp,
        ),
        ShelfEdge::Left => (
            panel.width + pad_opp,
            panel.height + pad_along * 2,
            0,
            pad_along,
        ),
        ShelfEdge::Right => (
            panel.width + pad_opp,
            panel.height + pad_along * 2,
            pad_opp,
            pad_along,
        ),
    };
    let mut out_rgba = vec![0u8; (out_w * out_h * 4) as usize];

    if let Some(wp) = wallpaper {
        let (sw, sh) = (wp.width() as f32, wp.height() as f32);
        let (dw, dh) = (out_w as f32, out_h as f32);
        // Scale to cover destination canvas
        let scale = (dw / sw).max(dh / sh);
        let scaled_w = sw * scale;
        let scaled_h = sh * scale;
        let offset_x = (scaled_w - dw) * 0.5;
        let offset_y = (scaled_h - dh) * crop_y_bias.clamp(0.0, 1.0);

        for y in 0..out_h {
            let sy = ((y as f32 + offset_y) / scale).clamp(0.0, sh - 1.001);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(wp.height() - 1);
            let fy = sy - y0 as f32;
            for x in 0..out_w {
                let sx = ((x as f32 + offset_x) / scale).clamp(0.0, sw - 1.001);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(wp.width() - 1);
                let fx = sx - x0 as f32;

                let p00 = wp.get_pixel(x0, y0).0;
                let p10 = wp.get_pixel(x1, y0).0;
                let p01 = wp.get_pixel(x0, y1).0;
                let p11 = wp.get_pixel(x1, y1).0;

                let idx = ((y * out_w + x) * 4) as usize;
                for c in 0..3 {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    let v = top * (1.0 - fy) + bot * fy;
                    out_rgba[idx + c] = v.round().clamp(0.0, 255.0) as u8;
                }
                out_rgba[idx + 3] = 255;
            }
        }
    } else {
        for y in 0..out_h {
            let ny = y as f32 / out_h as f32;
            for x in 0..out_w {
                let nx = x as f32 / out_w as f32;
                let dx = (nx - 0.5) * 1.4;
                let dy = (ny - 0.35) * 1.15;
                let radial = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.35) / 1.35;
                let diag = (nx * 0.35 + ny * 0.65).clamp(0.0, 1.0);
                let base = 228.0 - radial * 24.0 - diag * 18.0;
                let idx = ((y * out_w + x) * 4) as usize;
                out_rgba[idx] = (base - 2.0).round().clamp(0.0, 255.0) as u8;
                out_rgba[idx + 1] = base.round().clamp(0.0, 255.0) as u8;
                out_rgba[idx + 2] = (base + 5.0).round().clamp(0.0, 255.0) as u8;
                out_rgba[idx + 3] = 255;
            }
        }
    }

    for y in 0..panel.height {
        for x in 0..panel.width {
            let p = panel_buf[(y * panel.width + x) as usize];
            if p.alpha == 0 {
                continue;
            }
            let ox = x + off_x;
            let oy = y + off_y;
            let idx = ((oy * out_w + ox) * 4) as usize;
            let inv_a = 255u16 - p.alpha as u16;
            let blend = |fg_pm: u8, bg: u8| -> u8 {
                let v = fg_pm as u16 + (bg as u16 * inv_a + 127) / 255;
                v.min(255) as u8
            };
            out_rgba[idx] = blend(p.red, out_rgba[idx]);
            out_rgba[idx + 1] = blend(p.green, out_rgba[idx + 1]);
            out_rgba[idx + 2] = blend(p.blue, out_rgba[idx + 2]);
            out_rgba[idx + 3] = 255;
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), out_w, out_h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&out_rgba)?;
    println!("Saved {} ({}x{})", path.display(), out_w, out_h);
    Ok(())
}

/// Curated, high-impact top-docked README showcase screenshots on a real desktop wallpaper.
fn readme_shots(out_dir: &Path) -> anyhow::Result<()> {
    use cloudwind_shelf_core::{Category, CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL};

    fs::create_dir_all(out_dir)?;
    let tmp = std::env::temp_dir().join(format!("cloudwind-readme-shots-{}", std::process::id()));
    fs::create_dir_all(&tmp)?;

    let wallpaper = std::env::var_os("README_WALLPAPER")
        .and_then(|p| image::open(p).ok())
        .map(|img| img.to_rgba8());

    let hero_photo = if let Some(src) = std::env::var_os("README_SPACE_IMG") {
        let dst = tmp.join("carina-nebula.jpg");
        fs::copy(src, &dst)?;
        dst
    } else {
        write_studio_landscape(&tmp, "alpine-dusk.png")?
    };
    let hero_photo_len = fs::metadata(&hero_photo)?.len();
    let hero_photo_mime = if hero_photo.extension().and_then(|e| e.to_str()) == Some("jpg") {
        "image/jpeg"
    } else {
        "image/png"
    };

    let link_img = if let Some(src) = std::env::var_os("README_LINK_IMG") {
        let dst = tmp.join("coldplay.jpg");
        fs::copy(src, &dst)?;
        Some(dst)
    } else {
        None
    };

    // More wallpaper below the Shelf, to place phone pictures on.
    let below = |default: u32| {
        std::env::var("README_BELOW")
            .ok()
            .and_then(|px| px.parse().ok())
            .unwrap_or(default)
    };

    let icon_dir = std::env::var_os("README_ICON_DIR").map(PathBuf::from);
    let load_icon = |file: &str| -> Option<Arc<[u8]>> {
        let dir = icon_dir.as_ref()?;
        fs::read(dir.join(file)).ok().map(Arc::from)
    };
    let icon_chrome = load_icon("chrome.png");
    let icon_explorer = load_icon("explorer.png");
    let icon_vscode = load_icon("vscode.png");

    let app_with = |name: &str, icon: &Option<Arc<[u8]>>| {
        Origin::pc(Some(SourceApp {
            name: name.into(),
            key: Some(format!("readme:{}", name.to_lowercase())),
            icon_png: icon.clone(),
        }))
    };

    // --- 3: Top-Docked Live Paste Stack (tighter crop, meadow horizon behind) ---
    let stack_only = std::env::var_os("README_STACK_ONLY").is_some();
    if stack_only {
        let stack_store = Arc::new(FakeStore::new());
        // Cohesive 4-step Paste Stack story: Title -> Carina Nebula image -> NASA article link -> Description.
        let s1 = stack_store.insert(NewItem::from_text(
            Lane::Clipboard,
            "Cosmic Cliffs in the Carina Nebula: Webb's Deepest View of Star Birth",
            app_with("Chrome", &icon_chrome),
            FIXED_NOW - 120,
        ))?;
        let s2 = stack_store.insert(NewItem::from_file(
            Lane::Clipboard,
            hero_photo.clone(),
            hero_photo_len,
            hero_photo_mime,
            None,
            Origin::pc(None),
            FIXED_NOW - 90,
        ))?;
        let s3 = stack_store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://science.nasa.gov/asset/webb/cosmic-cliffs-carina-nebula",
            app_with("Chrome", &icon_chrome),
            FIXED_NOW - 60,
        ))?;
        stack_store.set_link_meta(
            &s3.id,
            Some(LinkMeta {
                title: Some("Cosmic Cliffs, Glittering Landscape of Star Birth".into()),
                image: None,
                fetched_at: FIXED_NOW,
                ..Default::default()
            }),
        )?;
        let s4 = stack_store.insert(NewItem::from_text(
            Lane::Clipboard,
            "Captured by the James Webb Space Telescope, this glittering edge of NGC 3324 reveals towering peaks of gas and dust sculpted by ultraviolet radiation.",
            app_with("Chrome", &icon_chrome),
            FIXED_NOW - 15,
        ))?;
        let stack_ids = vec![s1.id, s2.id, s3.id, s4.id];
        let stack_ctrl = showcase(stack_store, CardSize::Default)?;
        stack_ctrl.set_shelf_style(false, 0.0);
        stack_ctrl.set_theme(ThemeMode::Dark);
        {
            let stack = stack_ctrl.paste_stack();
            let mut s = stack.lock().unwrap();
            s.clear();
            s.start_collecting();
            s.on_copied(&stack_ids);
        }
        stack_ctrl.set_mode(ShelfMode::Stack);
        stack_ctrl.sync_paste_stack();
        mount(&stack_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("03_paste_stack.png"),
            wallpaper.as_ref(),
            ShelfEdge::Top,
            140,
            118,
            0.42,
        )?;
        let _ = fs::remove_dir_all(&tmp);
        return Ok(());
    }

    // --- 1 & 2: Hero Top-Docked Shelf (NASA space photo, warm coral colour, Linear link, masked API key, link preview, JSON file) + Preview ---
    let store = Arc::new(FakeStore::new());
    for (id, name, pos, color) in [
        (
            CAT_PROMPTS,
            "Prompts",
            1,
            Some(CATEGORY_COLORS_MUTED[0].hex),
        ),
        (CAT_COLORS, "Colors", 2, Some(CATEGORY_COLORS_TONAL[0].hex)),
        (CAT_ASSETS, "Assets", 3, Some(CATEGORY_COLORS_MUTED[2].hex)),
    ] {
        store.upsert_category(Category {
            id: CategoryId(id.into()),
            name: name.into(),
            position: pos,
            color: color.map(str::to_owned),
        })?;
    }
    // Add one Grain dictation so the Grain pill appears in the bar (kept out of All by default)
    let mut grain_origin = Origin::pc(None);
    grain_origin.grain_dictation_id = Some("readme-grain-1".into());
    store.insert_grain_dictation(NewItem::from_text(
        Lane::Clipboard,
        "Send the updated release notes after lunch.",
        grain_origin,
        FIXED_NOW - 1200,
    ))?;

    // Background items in Quick Send & Prompts so every visible collection pill has realistic counts
    store.insert(NewItem::from_text(
        Lane::QuickSend,
        "Boarding pass — gate B14, seat 12A",
        Origin::device("Pixel 9"),
        FIXED_NOW - 1800,
    ))?;
    store.insert(NewItem::from_text(
        Lane::QuickSend,
        "https://maps.example.com/coffee-roasters",
        Origin::device("Pixel 9"),
        FIXED_NOW - 1500,
    ))?;
    let p1 = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Summarize these meeting notes into 3 action items with owners.",
        Origin::pc(None),
        FIXED_NOW - 1400,
    ))?;
    store.set_category(&p1.id, Some(CategoryId(CAT_PROMPTS.into())))?;
    let p2 = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Rewrite this paragraph so it reads clearly for a non-technical user.",
        app_with("VS Code", &icon_vscode),
        FIXED_NOW - 1300,
    ))?;
    store.set_category(&p2.id, Some(CategoryId(CAT_PROMPTS.into())))?;

    // Card 6 (peeking on right edge): JSON file
    let json_item = store.insert(NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("settings-schema.json"),
        14_336,
        "application/json",
        None,
        app_with("Explorer", &icon_explorer),
        FIXED_NOW - 720,
    ))?;
    // Card 5: link with a preview picture
    let preview_link = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://open.spotify.com/artist/4gzpq5DPGxSnKTe4SA8HAU",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 480,
    ))?;
    store.set_link_meta(
        &preview_link.id,
        Some(LinkMeta {
            title: Some("Coldplay".into()),
            image: link_img,
            image_kind: cloudwind_shelf_core::LinkImageKind::Preview,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    store.set_category(&preview_link.id, Some(CategoryId(CAT_ASSETS.into())))?;
    // Card 4: Auto-detected secret API key
    let mut hero_secret = NewItem::from_text(
        Lane::Clipboard,
        "sk-test-XXXX-1111-FAKE-DEMO-KEY",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 300,
    );
    hero_secret.secret_kind = Some(SecretKind::ApiKey);
    hero_secret.secret_concealed = true;
    hero_secret.expires_at = Some(FIXED_NOW + 3480);
    store.insert(hero_secret)?;
    // Card 3: Link card with clean site title
    let hero_link = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://linear.app/method",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 180,
    ))?;
    store.set_link_meta(
        &hero_link.id,
        Some(LinkMeta {
            title: Some("The Linear Method: practices for building software".into()),
            image: None,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    // Card 2: Refined warm coral-terracotta colour swatch (Clipboard icon)
    let color_item = store.insert(NewItem::from_text(
        Lane::Clipboard,
        "#E06D53",
        Origin::pc(None),
        FIXED_NOW - 90,
    ))?;
    store.set_category(&color_item.id, Some(CategoryId(CAT_COLORS.into())))?;
    // Card 1: Iconic NASA JWST Cosmic Cliffs space photo
    let photo_item = store.insert(NewItem::from_file(
        Lane::Clipboard,
        hero_photo.clone(),
        hero_photo_len,
        hero_photo_mime,
        None,
        app_with("Explorer", &icon_explorer),
        FIXED_NOW - 15,
    ))?;
    store.set_category(&photo_item.id, Some(CategoryId(CAT_ASSETS.into())))?;
    let _ = store.set_favorite(&json_item.id, true);
    let _ = store.set_favorite(&photo_item.id, true);

    let ctrl = showcase(store.clone(), CardSize::Default)?;
    ctrl.set_shelf_size(ShelfSize::Large);
    ctrl.set_shelf_style(false, 0.0); // Top-docked!
    ctrl.set_theme(ThemeMode::Dark);
    mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    // Generous breathing room around the hero top-docked Shelf so the sunlit meadow & sky shine!
    let variants_only = std::env::var_os("README_VARIANTS_ONLY").is_some();
    if !variants_only {
        render_readme_to_png(
            &out_dir.join("01_hero_shelf.png"),
            wallpaper.as_ref(),
            ShelfEdge::Top,
            300,
            below(440),
            0.44,
        )?;

        // 02: Same top-docked Shelf with Instant Preview open for NASA Cosmic Cliffs (moderate crop)
        ctrl.preview_card(0);
        let ui = ctrl.window();
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        render_readme_to_png(
            &out_dir.join("02_shelf_preview.png"),
            wallpaper.as_ref(),
            ShelfEdge::Top,
            200,
            180,
            0.45,
        )?;
        ctrl.close_preview();
    }

    if std::env::var_os("README_QUICKSEND").is_some() {
        let qs_api = Arc::new(FakeShelfApi::with_store(
            store.clone(),
            cloudwind_shelf_core::fake::sample_devices(),
        ));
        let qs_ctrl = ShelfController::attach_deterministic(
            screenshot_window()?,
            qs_api as Arc<dyn ShelfApi>,
            FIXED_NOW,
        );
        qs_ctrl.set_reduced_motion(true);
        qs_ctrl.set_shelf_size(ShelfSize::Large);
        qs_ctrl.set_shelf_style(false, 0.0);
        qs_ctrl.set_theme(ThemeMode::Dark);
        qs_ctrl.window().show()?;
        qs_ctrl.select_tab("history");
        qs_ctrl.set_mode(ShelfMode::Drag);
        qs_ctrl
            .window()
            .set_hovered_drop_target("quick-send".into());
        mount(&qs_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("07_quick_send.png"),
            wallpaper.as_ref(),
            ShelfEdge::Top,
            140,
            below(130),
            0.42,
        )?;
        let _ = fs::remove_dir_all(&tmp);
        return Ok(());
    }

    if std::env::var_os("README_LAYOUTS").is_some() {
        // Render all 4 layout/theme/style combinations onto ONE unified Meadow desktop canvas:
        // Top: Docked Dark | Bottom: Floating Light | Left: Docked Light | Right: Floating Dark
        let capture_panel = |c: &ShelfController| -> (u32, u32, Vec<PremultipliedRgbaColor>) {
            slint::platform::update_timers_and_animations();
            let win = CURRENT_WINDOW
                .with(|slot| slot.borrow().clone())
                .expect("headless software window must exist");
            let sz = win.size();
            win.request_redraw();
            let mut buf = vec![
                PremultipliedRgbaColor {
                    alpha: 0,
                    red: 0,
                    green: 0,
                    blue: 0,
                };
                (sz.width * sz.height) as usize
            ];
            win.draw_if_needed(|r| {
                r.render(&mut buf, sz.width as usize);
            });
            let _ = c;
            (sz.width, sz.height, buf)
        };

        // Top: Docked Dark (Small size so all 4 shelves sit comfortably on one 16:10 canvas with zero overlap)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::Small);
        ctrl.set_shelf_style(false, 0.0);
        mount(&ctrl, ShelfEdge::Top, 1600.0, 1000.0);
        let (tw, th, tbuf) = capture_panel(&ctrl);

        // Bottom: Floating Light
        ctrl.set_theme(ThemeMode::Light);
        ctrl.set_shelf_size(ShelfSize::Small);
        ctrl.set_shelf_style(true, 14.0);
        mount(&ctrl, ShelfEdge::Bottom, 1600.0, 1000.0);
        let (bw, bh, bbuf) = capture_panel(&ctrl);

        // Left: Docked Light (compact vertical column)
        ctrl.set_theme(ThemeMode::Light);
        ctrl.set_shelf_size(ShelfSize::ExtraSmall);
        ctrl.set_shelf_style(false, 0.0);
        mount(&ctrl, ShelfEdge::Left, 920.0, 1600.0);
        let (lw, lh, lbuf) = capture_panel(&ctrl);

        // Right: Floating Dark (compact vertical column)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::ExtraSmall);
        ctrl.set_shelf_style(true, 14.0);
        mount(&ctrl, ShelfEdge::Right, 920.0, 1600.0);
        let (rw, rh, rbuf) = capture_panel(&ctrl);

        // Size canvas cleanly so left/right columns clear top/bottom shelves with nice meadow breathing room
        let horiz_w = tw.max(bw);
        let side_w = lw.max(rw);
        let out_w = (horiz_w + side_w * 2 + 240).max(2800);
        let out_h = (th + bh + lh.max(rh) + 120)
            .max(1760)
            .min((out_w as f32 * 0.68) as u32);
        // Ensure vertical height fits side columns with generous top/bottom margin
        let out_h = out_h.max(lh.max(rh) + 220).max(th + bh + 480);

        let mut out_rgba = vec![0u8; (out_w * out_h * 4) as usize];
        if let Some(wp) = wallpaper.as_ref() {
            let (sw, sh) = (wp.width() as f32, wp.height() as f32);
            let (dw, dh) = (out_w as f32, out_h as f32);
            let scale = (dw / sw).max(dh / sh);
            let offset_x = (sw * scale - dw) * 0.5;
            let offset_y = (sh * scale - dh) * 0.5;
            for y in 0..out_h {
                let sy = ((y as f32 + offset_y) / scale).clamp(0.0, sh - 1.001);
                let y0 = sy.floor() as u32;
                let y1 = (y0 + 1).min(wp.height() - 1);
                let fy = sy - y0 as f32;
                for x in 0..out_w {
                    let sx = ((x as f32 + offset_x) / scale).clamp(0.0, sw - 1.001);
                    let x0 = sx.floor() as u32;
                    let x1 = (x0 + 1).min(wp.width() - 1);
                    let fx = sx - x0 as f32;
                    let p00 = wp.get_pixel(x0, y0).0;
                    let p10 = wp.get_pixel(x1, y0).0;
                    let p01 = wp.get_pixel(x0, y1).0;
                    let p11 = wp.get_pixel(x1, y1).0;
                    let idx = ((y * out_w + x) * 4) as usize;
                    for c in 0..3 {
                        let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                        let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                        out_rgba[idx + c] =
                            (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                    }
                    out_rgba[idx + 3] = 255;
                }
            }
        }

        let blit = |dst: &mut [u8],
                    pw: u32,
                    ph: u32,
                    pbuf: &[PremultipliedRgbaColor],
                    ox: u32,
                    oy: u32| {
            for y in 0..ph {
                let dy = y + oy;
                if dy >= out_h {
                    continue;
                }
                for x in 0..pw {
                    let dx = x + ox;
                    if dx >= out_w {
                        continue;
                    }
                    let p = pbuf[(y * pw + x) as usize];
                    if p.alpha == 0 {
                        continue;
                    }
                    let idx = ((dy * out_w + dx) * 4) as usize;
                    let inv_a = 255u16 - p.alpha as u16;
                    let blend = |fg_pm: u8, bg: u8| -> u8 {
                        (fg_pm as u16 + (bg as u16 * inv_a + 127) / 255).min(255) as u8
                    };
                    dst[idx] = blend(p.red, dst[idx]);
                    dst[idx + 1] = blend(p.green, dst[idx + 1]);
                    dst[idx + 2] = blend(p.blue, dst[idx + 2]);
                    dst[idx + 3] = 255;
                }
            }
        };

        // Top-center (Docked Dark)
        blit(&mut out_rgba, tw, th, &tbuf, (out_w - tw) / 2, 0);
        // Bottom-center (Floating Light)
        blit(&mut out_rgba, bw, bh, &bbuf, (out_w - bw) / 2, out_h - bh);
        // Left-center (Docked Light)
        blit(&mut out_rgba, lw, lh, &lbuf, 0, (out_h - lh) / 2);
        // Right-center (Floating Dark)
        blit(&mut out_rgba, rw, rh, &rbuf, out_w - rw, (out_h - rh) / 2);

        let out_path = out_dir.join("06_layouts.png");
        let mut encoder = png::Encoder::new(BufWriter::new(File::create(&out_path)?), out_w, out_h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&out_rgba)?;
        println!(
            "Saved {} ({}x{}) [top={}x{}, bot={}x{}, left={}x{}, right={}x{}]",
            out_path.display(),
            out_w,
            out_h,
            tw,
            th,
            bw,
            bh,
            lw,
            lh,
            rw,
            rh
        );
        let _ = fs::remove_dir_all(&tmp);
        return Ok(());
    }

    if std::env::var_os("README_VARIANTS").is_some() || variants_only {
        // 06: Side (Right edge, Docked Dark)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::Medium);
        ctrl.set_shelf_style(false, 0.0);
        mount(&ctrl, ShelfEdge::Right, 1032.0, 1920.0);
        render_readme_to_png(
            &out_dir.join("06_side_right_docked.png"),
            wallpaper.as_ref(),
            ShelfEdge::Right,
            180,
            1680,
            0.50,
        )?;

        // 07: Top Floating (Dark)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::Large);
        ctrl.set_shelf_style(true, 16.0);
        mount(&ctrl, ShelfEdge::Top, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("07_top_floating_dark.png"),
            wallpaper.as_ref(),
            ShelfEdge::Top,
            380,
            960,
            0.48,
        )?;

        // 08: Bottom Docked (Dark)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::Large);
        ctrl.set_shelf_style(false, 0.0);
        mount(&ctrl, ShelfEdge::Bottom, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("08_bottom_docked_dark.png"),
            wallpaper.as_ref(),
            ShelfEdge::Bottom,
            380,
            960,
            0.48,
        )?;

        // 09: Bottom Floating (Dark)
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_shelf_size(ShelfSize::Large);
        ctrl.set_shelf_style(true, 16.0);
        mount(&ctrl, ShelfEdge::Bottom, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("09_bottom_floating_dark.png"),
            wallpaper.as_ref(),
            ShelfEdge::Bottom,
            380,
            960,
            0.48,
        )?;

        // 10: Bottom Floating (Light)
        ctrl.set_theme(ThemeMode::Light);
        ctrl.set_shelf_size(ShelfSize::Large);
        ctrl.set_shelf_style(true, 16.0);
        mount(&ctrl, ShelfEdge::Bottom, 1920.0, 1032.0);
        render_readme_to_png(
            &out_dir.join("10_bottom_floating_light.png"),
            wallpaper.as_ref(),
            ShelfEdge::Bottom,
            380,
            960,
            0.48,
        )?;
    }

    if variants_only {
        let _ = fs::remove_dir_all(&tmp);
        return Ok(());
    }

    // --- 3: Top-Docked Live Paste Stack (tighter crop, meadow horizon behind) ---
    let stack_store = Arc::new(FakeStore::new());
    let s1 = stack_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Cosmic Cliffs in the Carina Nebula: Webb's Deepest View of Star Birth",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 120,
    ))?;
    let s2 = stack_store.insert(NewItem::from_file(
        Lane::Clipboard,
        hero_photo.clone(),
        hero_photo_len,
        hero_photo_mime,
        None,
        Origin::pc(None),
        FIXED_NOW - 90,
    ))?;
    let s3 = stack_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://science.nasa.gov/asset/webb/cosmic-cliffs-carina-nebula",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 60,
    ))?;
    stack_store.set_link_meta(
        &s3.id,
        Some(LinkMeta {
            title: Some("Cosmic Cliffs, Glittering Landscape of Star Birth".into()),
            image: None,
            fetched_at: FIXED_NOW,
            ..Default::default()
        }),
    )?;
    let s4 = stack_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Captured by the James Webb Space Telescope, this glittering edge of NGC 3324 reveals towering peaks of gas and dust sculpted by ultraviolet radiation.",
        app_with("Chrome", &icon_chrome),
        FIXED_NOW - 15,
    ))?;
    let stack_ids = vec![s1.id, s2.id, s3.id, s4.id];
    let stack_ctrl = showcase(stack_store, CardSize::Default)?;
    stack_ctrl.set_shelf_style(false, 0.0);
    stack_ctrl.set_theme(ThemeMode::Dark);
    {
        let stack = stack_ctrl.paste_stack();
        let mut s = stack.lock().unwrap();
        s.clear();
        s.start_collecting();
        s.on_copied(&stack_ids);
    }
    stack_ctrl.set_mode(ShelfMode::Stack);
    stack_ctrl.sync_paste_stack();
    mount(&stack_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_readme_to_png(
        &out_dir.join("03_paste_stack.png"),
        wallpaper.as_ref(),
        ShelfEdge::Top,
        140,
        118,
        0.42,
    )?;

    // --- 4: Top-Docked Automatic Secrets Protection (tighter crop, meadow horizon behind) ---
    let sec_store = Arc::new(FakeStore::new());
    for (id, name, color) in [
        ("readme-passwords", "Passwords", CATEGORY_COLORS_MUTED[0].hex),
        ("readme-personal", "Personal", CATEGORY_COLORS_MUTED[2].hex),
        ("readme-work", "Work", CATEGORY_COLORS_TONAL[0].hex),
    ] {
        sec_store.upsert_category(Category {
            id: CategoryId(id.into()),
            name: name.into(),
            position: 1,
            color: Some(color.into()),
        })?;
    }
    let make_sec = |val: &str,
                    kind: SecretKind,
                    age: u64,
                    exp: Option<u64>,
                    title: Option<&str>,
                    origin: Origin| {
        let mut item = NewItem::from_text(Lane::Clipboard, val, origin, FIXED_NOW - age);
        item.secret_kind = Some(kind);
        item.secret_concealed = true;
        item.expires_at = exp.map(|s| FIXED_NOW + s);
        item.custom_title = title.map(str::to_owned);
        item
    };
    sec_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "Release checklist: verify OS sealing and reveal window before tagging.",
        app_with("VS Code", &icon_vscode),
        FIXED_NOW - 900,
    ))?;
    sec_store.insert(make_sec(
        "ghp_test_XXXX0000FAKE0000TOKEN0000000000",
        SecretKind::AuthToken,
        420,
        None,
        Some("Staging deploy token"),
        app_with("VS Code", &icon_vscode),
    ))?;
    sec_store.insert(make_sec(
        "FakeTestPw!XXXX-0000",
        SecretKind::Password,
        240,
        Some(3360),
        None,
        app_with("Chrome", &icon_chrome),
    ))?;
    sec_store.insert(make_sec(
        "sk-test-XXXX-1111-FAKE-DEFAULT-KEY",
        SecretKind::ApiKey,
        120,
        Some(3480),
        None,
        app_with("Chrome", &icon_chrome),
    ))?;
    sec_store.insert(make_sec(
        "sk-test-XXXX-0000-FAKE-GOOGLE-API-KEY-9999",
        SecretKind::ApiKey,
        30,
        None,
        Some("Google API key"),
        app_with("Chrome", &icon_chrome),
    ))?;
    let sec_ctrl = showcase(sec_store, CardSize::Default)?;
    sec_ctrl.set_shelf_size(ShelfSize::Medium);
    sec_ctrl.set_shelf_style(false, 0.0);
    sec_ctrl.set_theme(ThemeMode::Dark);
    mount(&sec_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    // The first two collections are locked.
    let tabs = sec_ctrl.window().get_tabs();
    for row in 0..tabs.row_count() {
        if let Some(mut tab) = tabs.row_data(row) {
            if tab.label == "Passwords" || tab.label == "Personal" {
                tab.lock = 1;
                tab.count = 0;
                tabs.set_row_data(row, tab);
            }
        }
    }
    render_readme_to_png(
        &out_dir.join("04_secrets.png"),
        wallpaper.as_ref(),
        ShelfEdge::Top,
        140,
        130,
        0.42,
    )?;

    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

fn figma_cards_shots(out_dir: &Path) -> anyhow::Result<()> {
    let tmp = std::env::temp_dir().join("cloudwind-figma-cards-shots");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;

    let dark_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="56" height="56" viewBox="0 0 24 24" fill="none" stroke="#1e222b" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9.5"/><path d="M12 2.5C7 6 7 18 12 21.5M12 2.5C17 6 17 18 12 21.5M12 2.5V21.5M2.5 12H21.5M4.2 6.8Q12 10 19.8 6.8M4.2 17.2Q12 14 19.8 17.2"/></svg>"##;
    let light_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="56" height="56" viewBox="0 0 24 24" fill="none" stroke="#eef2f7" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9.5"/><path d="M12 2.5C7 6 7 18 12 21.5M12 2.5C17 6 17 18 12 21.5M12 2.5V21.5M2.5 12H21.5M4.2 6.8Q12 10 19.8 6.8M4.2 17.2Q12 14 19.8 17.2"/></svg>"##;

    let svg_dark_path = tmp.join("globe.svg");
    fs::write(&svg_dark_path, dark_svg)?;
    let svg_light_path = tmp.join("globe-white.svg");
    fs::write(&svg_light_path, light_svg)?;

    let store = Arc::new(FakeStore::new());
    let app = |name: &str| {
        Origin::pc(Some(SourceApp {
            name: name.into(),
            key: None,
            icon_png: None,
        }))
    };

    let code = "fn protect(c: &mut Clip) {\n    if !c.starred {\n        c.starred = true;\n        c.save();\n    }\n}";

    let mut bin_file = NewItem::from_file(
        Lane::Clipboard,
        tmp.join("backup-2026-12-11.bin"),
        4_200_000,
        "application/octet-stream",
        None,
        app("File Explorer"),
        FIXED_NOW - 3 * 86_400,
    );
    bin_file.favorite = true;
    store.insert(bin_file)?;

    store.insert(NewItem::from_file(
        Lane::Clipboard,
        tmp.join("campaign-performance.xlsx"),
        240_000,
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        None,
        app("File Explorer"),
        FIXED_NOW - 3600,
    ))?;

    let mut svg_light_item = NewItem::from_file(
        Lane::Clipboard,
        svg_light_path,
        1_240,
        "image/svg+xml",
        None,
        app("File Explorer"),
        FIXED_NOW - 900,
    );
    svg_light_item.favorite = true;
    store.insert(svg_light_item)?;

    store.insert(NewItem::from_file(
        Lane::Clipboard,
        svg_dark_path,
        1_240,
        "image/svg+xml",
        None,
        app("File Explorer"),
        FIXED_NOW - 900,
    ))?;

    let mut named_code = NewItem::from_text(
        Lane::Clipboard,
        code,
        app("Visual Studio Code"),
        FIXED_NOW - 840,
    );
    named_code.custom_title = Some("Protect clip".into());
    store.insert(named_code)?;

    let mut code_item = NewItem::from_text(
        Lane::Clipboard,
        code,
        app("Visual Studio Code"),
        FIXED_NOW - 840,
    );
    code_item.favorite = true;
    store.insert(code_item)?;

    let ctrl = showcase(store, CardSize::Large)?;
    ctrl.set_force_hover_index(Some(0));
    render_window_to_png(&out_dir.join("99a_figma_code_svg_dark.png"), false)?;

    ctrl.set_theme(ThemeMode::Light);
    render_window_to_png(&out_dir.join("99b_figma_code_svg_light.png"), true)?;

    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_force_hover_index(Some(2));
    use slint::Model;
    ctrl.window()
        .set_copied_card_id(ctrl.window().get_visible_cards().row_data(1).unwrap().id);
    render_window_to_png(&out_dir.join("99c_figma_copied_state_dark.png"), false)?;

    // Showcase all 7 Figma Rich Text card variants (Dark + Light)
    let rich_store = Arc::new(FakeStore::new());
    let rich_cases: &[(&str, &str, u64)] = &[
        (
            "The art of attention\nLess noise. More meaning.\nGood design makes room for what matters.",
            "<p style=\"font-family: Georgia, serif; font-size: 16px\">The art of attention</p><p>Less noise. More meaning.<br>Good design makes room<br>for what matters.</p>",
            24 * 60,
        ),
        (
            "Best regards,\nAlex Morgan\nProduct Designer\nStudio North",
            "<p><i>Best regards,</i><br><b>Alex Morgan</b><br>Product Designer<br>Studio North</p>",
            18 * 60,
        ),
        (
            "Design review\nRead the full guidelines before the next release.\nImportant: retain formats",
            "<p><b>Design review</b><br><a href=\"https://example.com\">Read the full guidelines</a><br>before the next release.<br><b>Important:</b> retain formats</p>",
            12 * 60,
        ),
        (
            "Release checklist\n• Review keyboard flow\n• Check visual contrast\n• Verify copied formats",
            "<p><b>Release checklist</b></p><ul><li>Review keyboard flow</li><li>Check visual contrast</li><li>Verify copied formats</li></ul>",
            8 * 60,
        ),
        (
            "Project brief\nA faster way to work.\nBuild around real habits.\nPrioritize quick recall.",
            "<h2>Project brief</h2><p>A faster way to work.<br>Build around real habits.<br>Prioritize quick recall.</p>",
            5 * 60,
        ),
        (
            "Make the important things easy to find and the rest easy to ignore. Design for everyday use.",
            "<p><b>Make the important things</b><br>easy to find and the rest<br><i>easy to ignore.</i><br>Design for everyday use.</p>",
            2 * 60,
        ),
        (
            "Approved for release",
            "<p><b>Approved for release</b></p>",
            30 * 60,
        ),
    ];
    for (idx, (plain, html, age)) in rich_cases.iter().enumerate() {
        let item = rich_store.insert(NewItem::from_text(
            Lane::Clipboard,
            *plain,
            Origin::pc(None),
            FIXED_NOW - *age + idx as u64,
        ))?;
        rich_store.set_rich_formats(&item.id, Some(html.as_bytes()), None)?;
    }
    let rich_ctrl = showcase(rich_store, CardSize::Large)?;
    render_window_to_png(&out_dir.join("99d_figma_rich_text_dark.png"), false)?;
    rich_ctrl.set_theme(ThemeMode::Light);
    render_window_to_png(&out_dir.join("99e_figma_rich_text_light.png"), true)?;

    // Showcase multi-language Code cards (Rust, Python, JSON, TypeScript, SQL)
    let code_store = Arc::new(FakeStore::new());
    let code_cases: &[(&str, Option<&str>, u64)] = &[
        (
            "SELECT id, title\nFROM items\nWHERE favorite = 1\nORDER BY created_at DESC",
            None,
            40 * 60,
        ),
        (
            "export function Card({ title }: Props) {\n  const [open, setOpen] = useState(false)\n  return (\n    <div className=\"card\">{title}</div>\n  )\n}",
            None,
            25 * 60,
        ),
        (
            "{\n  \"name\": \"slipstream\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}",
            None,
            18 * 60,
        ),
        (
            "def protect(clip):\n    if not clip.starred:\n        clip.starred = True\n        clip.save()",
            None,
            10 * 60,
        ),
        (
            code,
            Some("Protect clip"),
            14 * 60,
        ),
    ];
    for (idx, (snippet, title, age)) in code_cases.iter().enumerate() {
        let mut ni = NewItem::from_text(
            Lane::Clipboard,
            *snippet,
            app("Visual Studio Code"),
            FIXED_NOW - *age + idx as u64,
        );
        ni.custom_title = title.map(str::to_owned);
        code_store.insert(ni)?;
    }
    let code_ctrl = showcase(code_store, CardSize::Large)?;
    render_window_to_png(&out_dir.join("99f_figma_code_langs_dark.png"), false)?;
    code_ctrl.set_theme(ThemeMode::Light);
    render_window_to_png(&out_dir.join("99g_figma_code_langs_light.png"), true)?;

    // Showcase exact Figma 01a pill row: Drop 2, Star, Grid, All, Grain, Colors, Assets, Notes, Prompts, +
    let pill_store = Arc::new(FakeStore::new());
    let mk_cat =
        |id: &str, name: &str, pos: u32, color: Option<&str>| cloudwind_shelf_core::Category {
            id: CategoryId(id.into()),
            name: name.into(),
            position: pos,
            color: color.map(str::to_owned),
        };
    let cat_grain = CategoryId("cat-grain".into());
    let cat_colors = CategoryId("cat-colors".into());
    let cat_assets = CategoryId("cat-assets".into());
    let cat_notes = CategoryId("cat-notes".into());
    let cat_prompts = CategoryId("cat-prompts".into());
    pill_store.upsert_category(mk_cat("cat-grain", "Grain", 0, Some("#24323C")))?;
    pill_store.upsert_category(mk_cat("cat-colors", "Colors", 1, Some("#1A2B45")))?;
    pill_store.upsert_category(mk_cat("cat-assets", "Assets", 2, Some("#1B3526")))?;
    pill_store.upsert_category(mk_cat("cat-notes", "Notes", 3, None))?;
    pill_store.upsert_category(mk_cat("cat-prompts", "Prompts", 4, None))?;
    // 2 items in Drop (Quick Send)
    for idx in 0..2u64 {
        pill_store.insert(NewItem::from_text(
            Lane::QuickSend,
            format!("Drop clip {}", idx + 1),
            Origin::pc(None),
            FIXED_NOW - 60 - idx * 30,
        ))?;
    }
    // Populated collections matching Figma counts + cards
    let mut c1 = NewItem::from_text(Lane::Clipboard, "#E06D53", Origin::pc(None), FIXED_NOW - 60);
    c1.category = Some(cat_colors.clone());
    pill_store.insert(c1)?;
    let mut c2 = NewItem::from_file(
        Lane::Clipboard,
        tmp.join("Perch design notes.pdf"),
        420_000,
        "application/pdf",
        None,
        app("File Explorer"),
        FIXED_NOW - 7200,
    );
    c2.category = Some(cat_assets.clone());
    pill_store.insert(c2)?;
    let mut c3 = NewItem::from_text(
        Lane::Clipboard,
        code,
        app("Visual Studio Code"),
        FIXED_NOW - 840,
    );
    c3.category = Some(cat_prompts.clone());
    pill_store.insert(c3)?;
    let mut c4 = NewItem::from_text(
        Lane::Clipboard,
        "Pick up the artwork on Thursday.",
        Origin::pc(None),
        FIXED_NOW - 300,
    );
    c4.category = Some(cat_grain.clone());
    pill_store.insert(c4)?;
    let mut c5 = NewItem::from_text(
        Lane::Clipboard,
        "Design system notes for the shelf.",
        Origin::pc(None),
        FIXED_NOW - 500,
    );
    c5.category = Some(cat_notes.clone());
    pill_store.insert(c5)?;
    let mut c6 = NewItem::from_text(
        Lane::Clipboard,
        "Draft release notes for v0.2",
        Origin::pc(None),
        FIXED_NOW - 900,
    );
    c6.category = Some(cat_prompts.clone());
    pill_store.insert(c6)?;
    let mut c7 = NewItem::from_file(
        Lane::Clipboard,
        tmp.join("globe.svg"),
        1_240,
        "image/svg+xml",
        None,
        app("File Explorer"),
        FIXED_NOW - 950,
    );
    c7.category = Some(cat_assets.clone());
    pill_store.insert(c7)?;

    let pill_ctrl = showcase(pill_store, CardSize::Large)?;
    pill_ctrl.set_shelf_size(ShelfSize::Large);
    mount(&pill_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_window_to_png(&out_dir.join("99h_figma_pill_row_dark.png"), false)?;
    pill_ctrl.set_theme(ThemeMode::Light);
    render_window_to_png(&out_dir.join("99i_figma_pill_row_light.png"), true)?;

    // Verify bottom alignment across Small, Default, and Large for 1-line, 2-line, 3-line,
    // 4-line, overflowing long text, and Code cards.
    let align_store = Arc::new(FakeStore::new());
    let align_texts: &[&str] = &[
        "Short one-liner.",
        "Two lines of clean copy that sit flush above the footer.",
        "Three lines of readable body copy sitting right above the footer metadata strip cleanly.",
        "This is a much longer clipboard note that easily exceeds four wrapped lines on every single card size so we can verify that all four lines fill completely and the ellipsis sits on the exact same bottom baseline as shorter cards.",
        code,
    ];
    for (idx, txt) in align_texts.iter().enumerate() {
        align_store.insert(NewItem::from_text(
            Lane::Clipboard,
            *txt,
            Origin::pc(None),
            FIXED_NOW - 600 + idx as u64 * 60,
        ))?;
    }
    for (size, fname) in [
        (CardSize::Small, "99j_align_small.png"),
        (CardSize::Default, "99k_align_default.png"),
        (CardSize::Large, "99l_align_large.png"),
    ] {
        let _c = showcase(align_store.clone(), size)?;
        render_window_to_png(&out_dir.join(fname), false)?;
    }

    // 1:1 Figma 01a hero shelf comparison: LinkPreview, Image, Color, LinkNoPrev, FilePDF, Code
    let hero_photo = {
        let (w, h) = (376u32, 288u32);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let ny = y as f32 / h as f32;
            for x in 0..w {
                let nx = x as f32 / w as f32;
                let hill = 0.44 + 0.08 * ((nx - 0.45) * 4.2).cos();
                let (r, g, b) = if ny < hill {
                    // Blue sky transitioning to warm sunrise glow near horizon
                    let t = (ny / hill).clamp(0.0, 1.0);
                    let r = 98.0 + (252.0 - 98.0) * t * t;
                    let g = 158.0 + (240.0 - 158.0) * t;
                    let b = 202.0 + (200.0 - 202.0) * t;
                    (r, g, b)
                } else {
                    // Sunlit green-gold hillside
                    let t = ((ny - hill) / (1.0 - hill)).clamp(0.0, 1.0);
                    let shade = 0.72 + 0.28 * (1.0 - nx * 0.55) * (1.0 - t * 0.35);
                    (156.0 * shade, 174.0 * shade, 54.0 * shade)
                };
                px.push(r.round().clamp(0.0, 255.0) as u8);
                px.push(g.round().clamp(0.0, 255.0) as u8);
                px.push(b.round().clamp(0.0, 255.0) as u8);
                px.push(255);
            }
        }
        let path = tmp.join("alpine-sunrise.png");
        let mut enc = png::Encoder::new(BufWriter::new(File::create(&path)?), w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&px)?;
        path
    };
    let hero_store = Arc::new(FakeStore::new());
    hero_store.upsert_category(mk_cat("cat-grain", "Grain", 0, Some("#24323C")))?;
    hero_store.upsert_category(mk_cat("cat-colors", "Colors", 1, Some("#1A2B45")))?;
    hero_store.upsert_category(mk_cat("cat-assets", "Assets", 2, Some("#1B3526")))?;
    hero_store.upsert_category(mk_cat("cat-notes", "Notes", 3, None))?;
    hero_store.upsert_category(mk_cat("cat-prompts", "Prompts", 4, None))?;
    // Inserted oldest-to-newest so newest appears on the left (matching Figma 01a order!)
    hero_store.insert(NewItem::from_text(
        Lane::Clipboard,
        code,
        app("Visual Studio Code"),
        FIXED_NOW - 840,
    ))?;
    hero_store.insert(NewItem::from_file(
        Lane::Clipboard,
        tmp.join("Perch design notes.pdf"),
        420_000,
        "application/pdf",
        None,
        app("File Explorer"),
        FIXED_NOW - 720,
    ))?;
    let link_plain = hero_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://example.com/alpine-notes",
        app("Chrome"),
        FIXED_NOW - 240,
    ))?;
    hero_store.set_link_meta(
        &link_plain.id,
        Some(LinkMeta {
            title: Some("Alpine lake at sunrise: a weekend field guide".into()),
            image: None,
            fetched_at: FIXED_NOW - 240,
            ..Default::default()
        }),
    )?;
    hero_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "#E06D53",
        Origin::pc(None),
        FIXED_NOW - 180,
    ))?;
    hero_store.insert(NewItem::from_file(
        Lane::Clipboard,
        hero_photo.clone(),
        180_000,
        "image/png",
        None,
        app("File Explorer"),
        FIXED_NOW - 120,
    ))?;
    let link_prev = hero_store.insert(NewItem::from_text(
        Lane::Clipboard,
        "https://example.com/alpine-lake",
        app("Chrome"),
        FIXED_NOW - 60,
    ))?;
    hero_store.set_link_meta(
        &link_prev.id,
        Some(LinkMeta {
            title: Some("Alpine lake at sunrise: a weekend field guide".into()),
            image: Some(hero_photo),
            image_kind: cloudwind_shelf_core::LinkImageKind::Preview,
            fetched_at: FIXED_NOW - 60,
            ..Default::default()
        }),
    )?;

    let hero_ctrl = showcase(hero_store, CardSize::Large)?;
    hero_ctrl.set_shelf_size(ShelfSize::Large);
    mount(&hero_ctrl, ShelfEdge::Top, 1920.0, 1032.0);
    render_window_to_png(&out_dir.join("99m_figma_hero_dark.png"), false)?;
    hero_ctrl.set_theme(ThemeMode::Light);
    render_window_to_png(&out_dir.join("99n_figma_hero_light.png"), true)?;

    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}
