//! The card of a new version without a display, with a clock of its own: it appears, downloads, is
//! put in place, and says hello after the start of the new version.
//!
//!   cargo run -p cloudwind-desktop --example update_film -- <folder> [fps] [from seconds] [to seconds]
//!
//! Writes `0001.rgba` … (440x600 at scale 2, or `SIZE=660x400`). `STATE=failed` shows only that.

use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter, WindowEvent,
    },
    Color, ComponentHandle, LogicalSize, ModelRc, VecModel,
};

#[path = "../src/pixels.rs"]
#[allow(dead_code)]
mod pixels;
use pixels::{Area, Kind, Pixels};

slint::include_modules!();

const SCALE: f32 = 2.0;
const DOWNLOADS: f32 = 4.0;
const ARRIVED: f32 = 8.0;
const RESTARTS: f32 = 10.0;
const ENDS: f32 = 14.0;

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

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().expect("a folder"));
    let mut number = |usual: f32| args.next().and_then(|n| n.parse().ok()).unwrap_or(usual);
    let (fps, from, to) = (number(30.0), number(0.0), number(ENDS));
    std::fs::create_dir_all(&folder)?;
    slint::platform::set_platform(Box::new(Film)).expect("platform");

    let ui = MainWindow::new()?;
    let only = std::env::var("STATE").ok();
    let state = ui.global::<UpdateState>();
    state.set_current("0.2.4".into());
    state.set_version("0.2.5".into());
    state.set_error("The download stopped".into());
    state.set_state(only.as_deref().unwrap_or("available").into());
    let notes = [
        ("Updates by themselves", "Perch tells you when something new is out, and puts it in place."),
        ("Dictation stays out", "Text from speech-to-text apps no longer fills your clipboard."),
        ("A nicer goodbye", "Signing in with Google ends on a page of our own."),
    ];
    let notes = notes.map(|(title, text)| UpdateNote { title: title.into(), text: text.into() });
    state.set_notes(ModelRc::new(VecModel::from(notes.to_vec())));
    let model = Rc::new(VecModel::<Pixel>::default());
    state.set_pixels(ModelRc::from(model.clone()));

    let fresh = || Pixels::new(&pixels::star(), false);
    let star = Rc::new(RefCell::new((fresh(), None::<f32>, Area::default())));
    let placed = star.clone();
    state.on_place(move |x, y, size| {
        let (star, lands, home) = &mut *placed.borrow_mut();
        *home = Area { x, y, w: size, h: size };
        if lands.is_some() {
            star.place(CLOCK.get(), *home, Kind::Star);
        } else {
            *lands = Some(star.light_up(CLOCK.get(), *home));
        }
    });
    ui.set_page("update".into());

    let size = std::env::var("SIZE").ok().and_then(|size| {
        let (w, h) = size.split_once('x')?;
        Some(LogicalSize::new(w.parse().ok()?, h.parse().ok()?))
    }).unwrap_or(LogicalSize::new(440.0, 600.0));
    ui.show()?;
    ui.set_least_width(380.0);
    ui.set_least_height(340.0);
    ui.window().set_size(size);
    let window = WINDOW.with_borrow(Clone::clone).unwrap();
    let (width, height) = (window.size().width as usize, window.size().height as usize);
    let blank = PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 0 };
    let mut shown = vec![blank; width * height];
    let mut written = 0;
    let mut cheers = None;
    for frame in 0..(to * fps) as u32 {
        let now = frame as f32 / fps;
        CLOCK.set(now);
        let passes = |at: f32| only.is_none() && now >= at && now - 1.0 / fps < at;
        if passes(DOWNLOADS) {
            state.set_state("downloading".into());
        }
        if passes(ARRIVED) {
            state.set_state("installing".into());
            star.borrow_mut().0.fill(now, None);
            star.borrow_mut().0.react(now, "cheer");
        }
        if passes(RESTARTS) {
            state.set_state("done".into());
            let (star, lands, home) = &mut *star.borrow_mut();
            *star = fresh();
            cheers = Some(star.light_up(now, *home));
            *lands = cheers;
        }
        if only.is_none() && (DOWNLOADS..ARRIVED).contains(&now) && frame % 6 == 0 {
            let share = ((now - DOWNLOADS) / (ARRIVED - DOWNLOADS - 0.3)).min(1.0);
            state.set_progress(share);
            star.borrow_mut().0.fill(now, Some(share));
        }
        {
            let (star, lands, _) = &mut *star.borrow_mut();
            if cheers.is_some_and(|at| now >= at) {
                cheers = None;
                star.react(now, "party");
            }
            if lands.is_some_and(|at| now >= at) && frame % (1.4 * fps) as u32 == 0 {
                star.live(now, (now / 1.4).round() as u32, true);
            }
            star.tick(now);
            model.set_vec(star.frame(now).into_iter().map(|(area, color)| {
                let Area { x, y, w, h } = area.snapped(SCALE);
                let [r, g, b] = color.map(|c| c.round() as u8);
                Pixel { x, y, w, h, color: Color::from_rgb_u8(r, g, b) }
            }).collect::<Vec<_>>());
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
