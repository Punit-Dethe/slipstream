//! The first setup without a display, with a clock of its own: every frame of a walk through it.
//!
//!   cargo run -p cloudwind-desktop --example welcome_film -- <folder> [fps] [from seconds] [to seconds]
//!
//! Writes `0001.rgba` … (460x700 at scale 2); `ffmpeg -f rawvideo` turns them into a film.

use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
    },
    Color, ComponentHandle, LogicalPosition, LogicalSize, ModelRc, VecModel,
};

#[path = "../src/pixels.rs"]
#[allow(dead_code)]
mod pixels;
use pixels::{Area, Edge, Kind, Pixels};

slint::include_modules!();

const SCALE: f32 = 2.0;

/// `SIZE=400x440`, `EDGE=left`, `LOOK=light`; `STEP=3` goes there at 4 s instead of the walk,
/// `STEP=code` to the QR code.
fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static CLOCK: Cell<f32> = const { Cell::new(0.0) };
}

struct Film;

impl Platform for Film {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: SCALE });
        WINDOW.set(Some(window.clone()));
        Ok(window)
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_secs_f32(CLOCK.get())
    }
}

/// When the pointer goes where, and whether it clicks there.
const WALK: &[(f32, f32, f32, bool)] = &[
    (5.6, 230.0, 605.0, true),   // Set it up
    (7.4, 184.0, 424.0, true),   // Bottom
    (8.5, 276.0, 424.0, true),   // Left
    (9.6, 367.0, 424.0, true),   // Right
    (10.7, 93.0, 424.0, true),   // Top
    (11.7, 323.0, 478.0, true),  // Floating
    (12.9, 258.0, 653.0, true),  // Continue
    (14.2, 108.0, 424.0, true),  // Light
    (15.4, 230.0, 424.0, true),  // Dark
    (16.4, 330.0, 482.0, true),  // wider
    (17.4, 258.0, 653.0, true),  // Continue
    (19.0, 395.0, 428.0, true),  // Keep: off
    (20.2, 395.0, 428.0, true),  // and on
    (21.2, 395.0, 478.0, true),  // Cover: off
    (22.2, 395.0, 478.0, true),  // and on
    (23.2, 258.0, 653.0, true),  // Continue
    (26.6, 258.0, 653.0, true),  // Not now
];

struct Show {
    star: Pixels,
    phone: Pixels,
    lands: Option<f32>,
}

fn kind_of(number: i32) -> Kind {
    [
        Kind::Star, Kind::Screen, Kind::Near(Edge::Top), Kind::Dim, Kind::Dark,
        Kind::Near(Edge::Bottom), Kind::Near(Edge::Left), Kind::Near(Edge::Right),
    ][number as usize]
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().expect("a folder"));
    let mut number = |usual: f32| args.next().and_then(|n| n.parse().ok()).unwrap_or(usual);
    let (fps, from, to) = (number(30.0), number(0.0), number(31.0));
    std::fs::create_dir_all(&folder)?;
    slint::platform::set_platform(Box::new(Film)).expect("platform");

    let ui = MainWindow::new()?;
    ui.set_page("welcome".into());
    fill(&ui);
    let size = setting("SIZE").and_then(|size| {
        let (w, h) = size.split_once('x')?;
        Some(LogicalSize::new(w.parse().ok()?, h.parse().ok()?))
    }).unwrap_or(LogicalSize::new(460.0, 700.0));
    let mut step = setting("STEP");
    let walk = if step.is_some() { &[] } else { WALK };

    let show = Rc::new(RefCell::new(Show {
        star: Pixels::new(&pixels::star(), false),
        phone: Pixels::new(&pixels::star(), false),
        lands: None,
    }));
    let models = [Rc::new(VecModel::<Pixel>::default()), Rc::new(VecModel::<Pixel>::default())];
    let state = ui.global::<WelcomeState>();
    state.set_pixels(ModelRc::from(models[0].clone()));
    state.set_twins(ModelRc::from(models[1].clone()));
    let s = show.clone();
    state.on_place(move |kind, x, y, w, h| {
        let show = &mut *s.borrow_mut();
        let area = Area { x, y, w, h };
        if show.lands.is_some() {
            show.star.place(CLOCK.get(), area, kind_of(kind));
        } else {
            show.lands = Some(show.star.light_show(CLOCK.get(), area));
        }
    });
    let s = show.clone();
    state.on_place_phone(move |kind, x, y, w, h| s.borrow_mut().phone.place_after(CLOCK.get(), 0.4, Area { x, y, w, h }, kind_of(kind)));
    let s = show.clone();
    state.on_ripple(move |x, y| {
        let show = &mut *s.borrow_mut();
        show.star.ripple(CLOCK.get(), x, y);
        show.phone.ripple(CLOCK.get(), x, y);
    });
    let s = show.clone();
    state.on_cheer(move || s.borrow_mut().star.glitter(CLOCK.get()));
    let s = show.clone();
    state.on_look(move |right| s.borrow_mut().star.look(CLOCK.get(), right));

    ui.show()?;
    ui.window().set_size(size);
    let window = WINDOW.with_borrow(Clone::clone).unwrap();
    let (width, height) = (window.size().width as usize, window.size().height as usize);
    let blank = PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 0 };
    let mut shown = vec![blank; width * height];
    let mut walk = walk.iter().peekable();
    let mut release = None;
    let mut written = 0;
    for frame in 0..(to * fps) as u32 {
        let now = frame as f32 / fps;
        CLOCK.set(now);
        if let Some(position) = release.take() {
            window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        }
        if let Some(step) = step.take_if(|_| now >= 4.0) {
            if step == "type" {
                ui.global::<ComputersState>().set_step("code".into());
                ui.global::<ComputersState>().set_add_mode("enter".into());
            }
            if step == "ask" {
                let c = ui.global::<ComputersState>();
                c.set_pair_name("Studio Mac".into());
                c.set_pair_action("Join".into());
                c.set_pair_confirm(true);
                c.set_step("code".into());
                c.set_add_mode("enter".into());
            }
            if step == "code" {
                ui.global::<ComputersState>().set_add_mode("show".into());
                let devices = ui.global::<DevicesState>();
                devices.set_pair_available(true);
                devices.set_pair_display_code("K7PM 4XQ2".into());
                devices.set_pair_qr(slint::Image::from_rgb8(qr()));
            }
            ui.global::<WelcomeState>().set_step(step.parse().unwrap_or(4));
        }
        if let Some(&(_, x, y, click)) = walk.next_if(|step| step.0 <= now) {
            let position = LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            if click {
                window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
                release = Some(position);
            }
        }
        {
            let show = &mut *show.borrow_mut();
            let state = ui.global::<WelcomeState>();
            let landed = show.lands.is_some_and(|at| now >= at);
            if landed != state.get_landed() {
                state.set_landed(landed);
            }
            if landed && frame % (4.2 * fps) as u32 == 0 {
                show.star.blink(now);
            }
            if state.get_step() == 4 && frame % (2.8 * fps) as u32 == 0 {
                let (x, y) = (state.get_glass_x(), state.get_glass_y() + state.get_glass_height() / 2.0);
                show.star.ripple(now, x, y);
                show.phone.ripple(now, x, y);
            }
            let glass = show.star.frame_area(now).snapped(SCALE);
            state.set_glass_x(glass.x);
            state.set_glass_y(glass.y);
            state.set_glass_width(glass.w);
            state.set_glass_height(glass.h);
            paint(&models[0], &show.star, now);
            paint(&models[1], &show.phone, now);
        }
        slint::platform::update_timers_and_animations();
        if now >= from {
            window.draw_if_needed(|renderer| { renderer.render(&mut shown, width); });
            written += 1;
            let bytes: Vec<u8> = shown.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
            std::fs::write(folder.join(format!("{written:04}.rgba")), bytes)?;
        }
    }
    println!("{written} frames of {width}x{height}");
    Ok(())
}

/// Squares that look like a QR code.
fn qr() -> slint::SharedPixelBuffer<slint::Rgb8Pixel> {
    let mut picture = slint::SharedPixelBuffer::new(29, 29);
    for (at, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (at % 29, at / 29);
        let corner = |x: usize, y: usize| x < 7 && y < 7 && (x % 6 == 0 || y % 6 == 0 || ((2..5).contains(&x) && (2..5).contains(&y)));
        let near = (x < 8 || x > 20) && y < 8 || x < 8 && y > 20;
        let dark = if near { corner(x, y) || x > 20 && corner(28 - x, y) || y > 20 && corner(x, 28 - y) } else { (at * 7919 + x * y * 31) % 5 < 2 };
        *pixel = slint::Rgb8Pixel::from(if dark { [0; 3] } else { [255; 3] });
    }
    picture
}

fn paint(model: &VecModel<Pixel>, pixels: &Pixels, now: f32) {
    let shown = pixels.frame(now).map(|(area, color)| {
        let Area { x, y, w, h } = area.snapped(SCALE);
        let [r, g, b] = color.map(|c| c.round() as u8);
        Pixel { x, y, w, h, color: Color::from_rgb_u8(r, g, b) }
    });
    model.set_vec(shown.collect::<Vec<_>>());
}

fn fill(ui: &MainWindow) {
    let s = ui.global::<SettingsState>();
    s.set_settings_loaded(true);
    s.set_shelf_available(true);
    s.set_supports_hover(true);
    s.set_hover_open_enabled(true);
    s.set_clipboard_capture(true);
    s.set_detect_secrets(true);
    s.set_hotkey_label("Ctrl+Shift+V".into());
    if let Some(edge) = setting("EDGE") {
        s.set_shelf_position(edge.into());
    }
    if let Some(look) = setting("LOOK") {
        s.set_shelf_appearance(look.into());
    }
    s.set_cloud_account("signed_out".into());
    let keys: Vec<slint::SharedString> = ["Ctrl", "Shift", "V"].map(Into::into).into();
    ui.global::<WelcomeState>().set_keys(ModelRc::new(VecModel::from(keys)));
    let weak = ui.as_weak();
    s.on_set_shelf_position(move |edge| weak.unwrap().global::<SettingsState>().set_shelf_position(edge));
    let weak = ui.as_weak();
    s.on_set_shelf_style(move |style| weak.unwrap().global::<SettingsState>().set_shelf_style(style));
    let weak = ui.as_weak();
    s.on_set_shelf_appearance(move |look| weak.unwrap().global::<SettingsState>().set_shelf_appearance(look));
}
