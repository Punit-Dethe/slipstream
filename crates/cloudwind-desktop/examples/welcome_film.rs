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

#[path = "../src/flock.rs"]
#[allow(dead_code)]
mod flock;
use flock::{Flock, Look, Scene};

slint::include_modules!();

const SIZE: (f32, f32) = (460.0, 700.0);
const SCALE: f32 = 2.0;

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
    (4.2, 300.0, 300.0, false),
    (4.9, 230.0, 537.0, true),   // Set it up
    (6.9, 172.0, 462.0, true),   // Bottom
    (8.2, 282.0, 462.0, true),   // Left
    (9.5, 386.0, 462.0, true),   // Right
    (10.6, 70.0, 462.0, true),   // Top
    (11.6, 330.0, 560.0, true),  // Floating
    (12.9, 390.0, 661.0, true),  // Continue
    (14.0, 90.0, 462.0, true),   // Light
    (15.2, 230.0, 462.0, true),  // Dark
    (16.2, 390.0, 661.0, true),  // Continue
    (18.2, 398.0, 388.0, true),  // Keep: off
    (19.4, 398.0, 388.0, true),  // and on
    (21.0, 390.0, 661.0, true),  // Continue
    (26.0, 390.0, 661.0, true),  // Later
    (29.5, 230.0, 300.0, false),
];

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().expect("a folder"));
    let mut number = |usual: f32| args.next().and_then(|n| n.parse().ok()).unwrap_or(usual);
    let (fps, from, to) = (number(30.0), number(0.0), number(30.0));
    std::fs::create_dir_all(&folder)?;
    slint::platform::set_platform(Box::new(Film)).expect("platform");

    let ui = MainWindow::new()?;
    ui.set_page("welcome".into());
    ui.global::<DesktopTheme>().set_paper(true);
    fill(&ui);

    let birds = Rc::new(RefCell::new((Flock::new(&flock::star(), false), None::<f32>)));
    let squares = Rc::new(VecModel::<Pixel>::default());
    let state = ui.global::<WelcomeState>();
    state.set_pixels(ModelRc::from(squares.clone()));
    let flying = birds.clone();
    state.on_place(move |x, y, cell, scene| {
        let (flock, lands) = &mut *flying.borrow_mut();
        let now = CLOCK.get();
        let scene = [Scene::Alone, Scene::Cards { kept: true }, Scene::Cards { kept: false }, Scene::Devices][scene as usize];
        if lands.is_some() {
            flock.perch(now, (x, y), cell, scene);
        } else {
            *lands = Some(flock.fly_in(now, SIZE, (x, y), cell));
        }
    });
    let poked = birds.clone();
    state.on_poke(move || poked.borrow_mut().0.hop(CLOCK.get()));
    let cheered = birds.clone();
    state.on_cheer(move || cheered.borrow_mut().0.celebrate(CLOCK.get()));
    let watched = birds.clone();
    state.on_pointer(move |right| { watched.borrow_mut().0.look(CLOCK.get(), right); });

    ui.show()?;
    ui.window().set_size(LogicalSize::new(SIZE.0, SIZE.1));
    let window = WINDOW.with_borrow(Clone::clone).unwrap();
    let (width, height) = (window.size().width as usize, window.size().height as usize);
    let blank = PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 0 };
    let mut shown = vec![blank; width * height];
    let mut walk = WALK.iter().peekable();
    let mut release = None;
    let mut written = 0;
    for frame in 0..(to * fps) as u32 {
        let now = frame as f32 / fps;
        CLOCK.set(now);
        if let Some(position) = release.take() {
            window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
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
            let (flock, lands) = &mut *birds.borrow_mut();
            let landed = lands.is_some_and(|at| now >= at);
            if landed != ui.global::<WelcomeState>().get_landed() {
                ui.global::<WelcomeState>().set_landed(landed);
            }
            if landed && (now * fps) as u32 % (3.9 * fps) as u32 == 0 {
                flock.blink(now);
            }
            if landed && (now * fps) as u32 % (2.6 * fps) as u32 == 0 {
                flock.exchange(now, (now / 2.6) as u32 % 2 == 0);
            }
            show(&squares, &flock.frame(now));
        }
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| { renderer.render(&mut shown, width); });
        if now >= from {
            written += 1;
            let bytes: Vec<u8> = shown.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
            std::fs::write(folder.join(format!("{written:04}.rgba")), bytes)?;
        }
    }
    println!("{written} frames of {width}x{height}");
    Ok(())
}

fn show(model: &VecModel<Pixel>, looks: &[Look]) {
    let pixels = looks.iter().map(|look| {
        let [x, y, w, h] = Look { x: look.x + SIZE.0 / 2.0, ..*look }.snapped(SCALE);
        let [r, g, b] = look.color.map(|c| c.round() as u8);
        Pixel { x, y, w, h, color: Color::from_rgb_u8(r, g, b) }
    });
    model.set_vec(pixels.collect::<Vec<_>>());
}

fn fill(ui: &MainWindow) {
    let s = ui.global::<SettingsState>();
    s.set_shelf_available(true);
    s.set_supports_hover(true);
    s.set_hover_open_enabled(true);
    s.set_clipboard_capture(true);
    s.set_detect_secrets(true);
    s.set_hotkey_label("Ctrl+Shift+V".into());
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
