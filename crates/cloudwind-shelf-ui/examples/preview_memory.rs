//! What an open preview costs in RAM: Private Bytes of this process with the panel closed and
//! then open on a 4K image, a long text, an SVG and a video, rendered by Slint's software
//! renderer into a frame buffer the size of the canvas (the agent's layered-window DIB follows
//! the canvas the same way). Windows only.
//!
//! ```powershell
//! cargo run --release -p cloudwind-shelf-ui --example preview_memory -- [scale] [video.mp4]
//! ```
//!
//! `scale` is the display scale factor (default 1.5). Without a video path the "video" is a PNG
//! named .mp4, which goes through the same poster path.

#[cfg(not(windows))]
fn main() {
    eprintln!("preview_memory measures Windows Private Bytes.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    measure::run()
}

#[cfg(windows)]
mod measure {
    use std::{
        cell::RefCell,
        fs::File,
        io::{BufWriter, Write},
        mem,
        path::{Path, PathBuf},
        rc::Rc,
        sync::Arc,
        time::Duration,
    };

    use cloudwind_shelf_core::{
        fake::{FakeShelfApi, FakeStore},
        CardSize, ItemStore, Lane, NewItem, Origin, ShelfApi,
    };
    use cloudwind_shelf_ui::{CardMetrics, ShelfController, ShelfWindow, ThemeMode};
    use slint::{
        platform::{
            software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
            Platform, PlatformError, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalSize,
    };
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };

    const NOW: u64 = 1_800_000_000;

    thread_local! {
        static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
        static FRAME: RefCell<Vec<PremultipliedRgbaColor>> = const { RefCell::new(Vec::new()) };
    }

    struct Headless(f32);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            win.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: self.0,
            });
            WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
            Ok(win)
        }
    }

    fn private_bytes() -> usize {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = mem::size_of_val(&c) as u32;
        c.cb = size;
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size) };
        c.PrivateUsage
    }

    fn mib(bytes: isize) -> String {
        format!("{:+.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }

    /// Fit the window to the canvas and render a full frame into a canvas-sized buffer that is
    /// reallocated whenever the canvas changes size, like the layered window's DIB section.
    fn render(ctrl: &ShelfController) {
        let ui = ctrl.window();
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        slint::platform::update_timers_and_animations();
        let win = WINDOW.with(|w| w.borrow().clone()).expect("window");
        let size = win.size();
        let len = (size.width * size.height) as usize;
        FRAME.with(|frame| {
            let mut frame = frame.borrow_mut();
            if frame.len() != len {
                *frame = Vec::new();
                *frame = vec![PremultipliedRgbaColor::default(); len];
            }
            win.request_redraw();
            win.draw_if_needed(|r| {
                r.render(&mut frame, size.width as usize);
            });
        });
    }

    fn write_photo(path: &Path, w: u32, h: u32) -> anyhow::Result<()> {
        let mut enc = png::Encoder::new(BufWriter::new(File::create(path)?), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?.into_stream_writer()?;
        let mut row = vec![0u8; (w * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (x * 3) as usize;
                // Noisy gradient so the PNG is photo-sized, not a few KB.
                let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 27;
                row[i] = ((x * 255 / w) as u8).wrapping_add(n as u8);
                row[i + 1] = ((y * 255 / h) as u8).wrapping_add(n as u8);
                row[i + 2] = 140u8.wrapping_add(n as u8);
            }
            writer.write_all(&row)?;
        }
        writer.finish()?;
        Ok(())
    }

    pub fn run() -> anyhow::Result<()> {
        let mut args = std::env::args().skip(1);
        let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.5);
        let video_arg = args.next().map(PathBuf::from);
        slint::platform::set_platform(Box::new(Headless(scale)))
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        let dir = std::env::temp_dir().join(format!("cloudwind-preview-mem-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let photo = dir.join("photo-3840x2160.png");
        write_photo(&photo, 3840, 2160)?;
        let video = match video_arg {
            Some(path) => path,
            None => {
                let fake = dir.join("clip.mp4");
                write_photo(&fake, 1920, 1080)?;
                fake
            }
        };
        // ~190 KB of prose: the panel shows (and holds) the first 20,000 characters.
        let paragraph = "Shelf previews keep one decoded body at a time and free it on close. ";
        let long_text: String = (0..2_800).map(|i| {
            if i % 12 == 11 { format!("{paragraph}\n\n") } else { paragraph.to_owned() }
        }).collect();
        let svg = {
            let mut s = String::from(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300">"#,
            );
            for i in 0..400 {
                let (x, y) = ((i * 37) % 400, (i * 53) % 300);
                s.push_str(&format!(
                    r##"<circle cx="{x}" cy="{y}" r="{}" fill="#{:06x}" fill-opacity="0.6"/>"##,
                    4 + i % 20,
                    (i * 2_654_435) & 0xff_ffff
                ));
            }
            s.push_str("</svg>");
            s
        };

        let store = Arc::new(FakeStore::new());
        let file = |path: &Path, mime: &str, at: u64| -> anyhow::Result<()> {
            let size = std::fs::metadata(path)?.len();
            store.insert(NewItem::from_file(
                Lane::Clipboard,
                path.to_path_buf(),
                size,
                mime,
                None,
                Origin::pc(None),
                at,
            ))?;
            Ok(())
        };
        // Newest first: 0 photo, 1 long text, 2 SVG, 3 video.
        file(&photo, "image/png", NOW - 1)?;
        store.insert(NewItem::from_text(Lane::Clipboard, &long_text, Origin::pc(None), NOW - 2))?;
        store.insert(NewItem::from_text(Lane::Clipboard, &svg, Origin::pc(None), NOW - 3))?;
        file(&video, "video/mp4", NOW - 4)?;

        let ui = ShelfWindow::new()?;
        ui.global::<CardMetrics>().set_size(2);
        let _ = CardSize::Default;
        let api = Arc::new(FakeShelfApi::with_store(store, vec![]));
        let ctrl = ShelfController::attach_deterministic(ui, api as Arc<dyn ShelfApi>, NOW);
        ctrl.set_reduced_motion(true);
        ctrl.set_theme(ThemeMode::Dark);
        ctrl.set_preview_double_click_interval(Duration::ZERO);
        // A 1920 x 1080 display at `scale`: logical work area.
        ctrl.set_position(cloudwind_shelf_core::ShelfEdge::Top, 1920.0 / scale, 1032.0 / scale);
        ctrl.window().show()?;
        ctrl.select_tab("history");

        // Warm up: open and close every kind once so one-time costs (glyph caches, decoder
        // tables, the mono font, COM/WIC for the Shell thumbnail) are not counted as the
        // preview's steady cost.
        for i in 0..4 {
            ctrl.preview_card(i);
            render(&ctrl);
            ctrl.preview_card(i);
            render(&ctrl);
        }
        render(&ctrl);

        println!("scale {scale}, canvas closed {}x{} logical", ctrl.window().get_shelf_canvas_width(), ctrl.window().get_shelf_canvas_height());
        let names = ["4K image (3840x2160 PNG)", "long text (190 KB)", "SVG (400 shapes)", "video (poster)"];
        for (i, name) in names.iter().enumerate() {
            let closed = private_bytes();
            ctrl.preview_card(i);
            render(&ctrl);
            let open = private_bytes();
            let w = ctrl.window();
            let held = ctrl.preview_held_bytes();
            let canvas = (w.get_shelf_canvas_width(), w.get_shelf_canvas_height());
            ctrl.preview_card(i);
            render(&ctrl);
            let after = private_bytes();
            println!(
                "{name:<26} open {} (raster {:.2} MiB, canvas {:.0}x{:.0}) | closed again {}",
                mib(open as isize - closed as isize),
                held as f64 / (1024.0 * 1024.0),
                canvas.0,
                canvas.1,
                mib(after as isize - closed as isize),
            );
        }
        println!("private bytes at end: {:.2} MiB", private_bytes() as f64 / (1024.0 * 1024.0));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
