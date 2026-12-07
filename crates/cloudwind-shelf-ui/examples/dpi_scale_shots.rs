//! Headless multi-scale screenshot generator for the DPI & resolution audit.
//!
//! Renders `ShelfWindow` (normal, preview, clamped 1366x768 laptop, vertical 1080x1920 portrait)
//! and `StatusNotch` at scale factors 1.0, 1.25, 1.5, 2.0, and 2.5 using Slint's software
//! renderer into an output directory (default: temporary scratch folder).
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example dpi_scale_shots -- --out <dir>

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use cloudwind_platform::{work_extent_logical, Edge, Rect};
use cloudwind_shelf_core::{fake::FakeShelfApi, ShelfApi, ShelfEdge};
use cloudwind_shelf_ui::{
    configure_status_notch, ShelfController, ShelfWindow, StatusNotch, StatusNotice, ThemeMode,
};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalSize,
};

const FIXED_NOW: u64 = 1_800_000_000;
const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 2.0, 2.5];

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
        out[i * 4] = px.red.saturating_add(((u16::from(bg[0]) * inv_a) / 255) as u8);
        out[i * 4 + 1] = px.green.saturating_add(((u16::from(bg[1]) * inv_a) / 255) as u8);
        out[i * 4 + 2] = px.blue.saturating_add(((u16::from(bg[2]) * inv_a) / 255) as u8);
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

fn main() -> anyhow::Result<()> {
    let mut out_dir = std::env::temp_dir().join("slipstream-dpi-audit");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--out" {
            if let Some(dir) = args.next() {
                out_dir = PathBuf::from(dir);
            }
        }
    }
    fs::create_dir_all(&out_dir)?;
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .map_err(|e| anyhow::anyhow!("set_platform: {e}"))?;

    let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    let backdrop = [36, 42, 54];

    for scale in SCALES {
        let pct = (scale * 100.0).round() as u32;
        NEXT_SCALE.set(scale);

        // 1. Standard top shelf + preview at this scale.
        {
            let ui = ShelfWindow::new()?;
            let ctrl = ShelfController::attach_deterministic(ui, api.clone(), FIXED_NOW);
            ctrl.set_reduced_motion(true);
            ctrl.set_theme(ThemeMode::Dark);
            ctrl.set_position(ShelfEdge::Top, 1920.0, 1040.0);
            fit(ctrl.window());
            ctrl.window().show()?;
            ctrl.select_tab("history");
            let p1 = out_dir.join(format!("01_shelf_{pct}pct.png"));
            let (w, h) = render_to_png(&p1, backdrop)?;
            println!("{}: {}x{} ({:.2} MiB)", p1.file_name().unwrap().to_string_lossy(), w, h, (w * h * 4) as f64 / 1_048_576.0);

            // Open preview on first card.
            ctrl.window().invoke_key_preview_toggle();
            ctrl.step_preview(Duration::from_secs(1));
            fit(ctrl.window());
            let p2 = out_dir.join(format!("02_preview_{pct}pct.png"));
            let (pw, ph) = render_to_png(&p2, backdrop)?;
            println!("{}: {}x{} ({:.2} MiB)", p2.file_name().unwrap().to_string_lossy(), pw, ph, (pw * ph * 4) as f64 / 1_048_576.0);
        }

        // 2. StatusNotch at this scale (checks concave flare seams & badge alignment).
        {
            let notch = StatusNotch::new()?;
            configure_status_notch(&notch, StatusNotice::Received, "Pixel 8 Pro", ShelfEdge::Top, true);
            notch.set_motion_driven(true);
            notch.set_driven_progress(1.0);
            notch.set_driven_tick(1.0);
            notch.set_shown(true);
            notch.window().set_size(LogicalSize::new(
                notch.get_canvas_width(),
                notch.get_canvas_height(),
            ));
            notch.show()?;
            let p3 = out_dir.join(format!("03_status_notch_{pct}pct.png"));
            let (w, h) = render_to_png(&p3, backdrop)?;
            println!("{}: {}x{}", p3.file_name().unwrap().to_string_lossy(), w, h);
        }
    }

    // 3. Clamped small laptop: 1366x768 @ 150% (work = 1366x696 physical).
    {
        NEXT_SCALE.set(1.5);
        let work = Rect::new(0, 0, 1366, 696);
        let (along, depth) = work_extent_logical(work, 1.5, Edge::Top);
        let ui = ShelfWindow::new()?;
        let ctrl = ShelfController::attach_deterministic(ui, api.clone(), FIXED_NOW);
        ctrl.set_reduced_motion(true);
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_position(ShelfEdge::Top, along, depth);
        fit(ctrl.window());
        ctrl.window().show()?;
        ctrl.select_tab("history");
        ctrl.window().invoke_key_preview_toggle();
        ctrl.step_preview(Duration::from_secs(1));
        fit(ctrl.window());
        let p = out_dir.join("04_laptop_1366x768_150pct_preview.png");
        let (w, h) = render_to_png(&p, backdrop)?;
        println!("{}: {}x{} (must fit <= 1366x696)", p.file_name().unwrap().to_string_lossy(), w, h);
        assert!(w <= 1366 && h <= 696, "laptop 1366x768 @ 150% overflowed: {w}x{h}");
    }

    // 4. Portrait vertical monitor: 1080x1920 @ 200% (work = 1080x1824 physical), right-mounted shelf + preview.
    {
        NEXT_SCALE.set(2.0);
        let work = Rect::new(1920, 0, 1080, 1824);
        let (along, depth) = work_extent_logical(work, 2.0, Edge::Right);
        let ui = ShelfWindow::new()?;
        let ctrl = ShelfController::attach_deterministic(ui, api.clone(), FIXED_NOW);
        ctrl.set_reduced_motion(true);
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_position(ShelfEdge::Right, along, depth);
        fit(ctrl.window());
        ctrl.window().show()?;
        ctrl.select_tab("history");
        ctrl.window().invoke_key_preview_toggle();
        ctrl.step_preview(Duration::from_secs(1));
        fit(ctrl.window());
        let p = out_dir.join("05_vertical_1080x1920_200pct_preview.png");
        let (w, h) = render_to_png(&p, backdrop)?;
        println!("{}: {}x{} (must fit <= 1080x1824)", p.file_name().unwrap().to_string_lossy(), w, h);
        assert!(w <= 1080 && h <= 1824, "vertical 1080x1920 @ 200% overflowed: {w}x{h}");
    }

    Ok(())
}
