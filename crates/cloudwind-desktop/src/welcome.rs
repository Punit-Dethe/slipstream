//! The first setup: the pixels of the star (`pixels.rs`) on the page, and what belongs around it:
//! the light look and how it ends.

use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{
    pixels::{self, Area, Edge, Kind, Pixels},
    DesktopTheme, MainWindow, Pixel, SettingsState, Theme, WelcomeState,
};

pub const PAGE: &str = "welcome";
/// The laptop makes room for the phone first.
const PHONE_WAITS: f32 = 0.4;

thread_local! {
    static SHOW: RefCell<Option<Rc<Show>>> = const { RefCell::new(None) };
}

/// Some pixels and their rectangles on the page.
struct Display {
    pixels: RefCell<Pixels>,
    shown: Rc<VecModel<Pixel>>,
}

struct Show {
    window: Weak<MainWindow>,
    star: Display,
    phone: Display,
    began: Instant,
    lands: Cell<Option<f32>>,
    frames: Timer,
    idle: Timer,
    beats: Cell<u32>,
    was_dark: bool,
}

/// Connects the page. Call once.
pub fn attach(window: &MainWindow, finish: impl Fn(&MainWindow, bool) + 'static) {
    let state = window.global::<WelcomeState>();
    state.on_place(|kind, x, y, w, h| with(|show, now| {
        let mut star = show.star.pixels.borrow_mut();
        let area = Area { x, y, w, h };
        if show.lands.get().is_none() {
            show.lands.set(Some(star.light_show(now, area)));
        } else {
            star.place(now, area, kind_of(kind));
        }
    }));
    state.on_place_phone(|kind, x, y, w, h| with(|show, now| {
        show.phone.pixels.borrow_mut().place_after(now, PHONE_WAITS, Area { x, y, w, h }, kind_of(kind));
    }));
    state.on_skip_show(|| with(|show, now| {
        show.star.pixels.borrow_mut().finish(now);
        show.lands.set(Some(now));
    }));
    state.on_ripple(|x, y| with(|show, now| show.ripple(now, x, y)));
    state.on_poke(|| with(|show, now| {
        let mut star = show.star.pixels.borrow_mut();
        star.blink(now);
        star.glitter(now);
    }));
    state.on_cheer(|| with(|show, now| show.star.pixels.borrow_mut().glitter(now)));
    state.on_look(|right| with(|show, now| show.star.pixels.borrow_mut().look(now, right)));
    let weak = window.as_weak();
    state.on_finish(move |library| {
        if let Some(window) = weak.upgrade() {
            finish(&window, library);
        }
    });
    let weak = window.as_weak();
    state.on_stepped(move |step| {
        if let Some(window) = weak.upgrade() {
            crate::computers::set_visible(step == 4);
            if step == 4 {
                crate::cloud_backup::refresh(&window);
                crate::devices::refresh(&window);
            }
            window.global::<WelcomeState>().set_keys(keys(&window.global::<SettingsState>().get_hotkey_label()));
        }
    });
}

fn kind_of(number: i32) -> Kind {
    match number {
        1 => Kind::Screen,
        2 => Kind::Near(Edge::Top),
        3 => Kind::Dim,
        4 => Kind::Dark,
        5 => Kind::Near(Edge::Bottom),
        6 => Kind::Near(Edge::Left),
        7 => Kind::Near(Edge::Right),
        _ => Kind::Star,
    }
}

/// "Ctrl+Shift+V" key by key.
fn keys(label: &str) -> ModelRc<SharedString> {
    let keys: Vec<SharedString> =
        label.split('+').map(str::trim).filter(|key| !key.is_empty()).map(Into::into).collect();
    ModelRc::new(VecModel::from(keys))
}

/// The page is there from now on. Starts from the beginning.
pub fn enter(window: &MainWindow) {
    if SHOW.with_borrow(Option::is_some) {
        return;
    }
    let theme = window.global::<DesktopTheme>();
    let still = window.global::<Theme>().get_reduced_motion();
    let star = pixels::star();
    let display = || Display { pixels: RefCell::new(Pixels::new(&star, still)), shown: Rc::default() };
    let show = Rc::new(Show {
        window: window.as_weak(),
        star: display(),
        phone: display(),
        began: Instant::now(),
        lands: Cell::new(None),
        frames: Timer::default(),
        idle: Timer::default(),
        beats: Cell::new(0),
        was_dark: theme.get_dark(),
    });
    let state = window.global::<WelcomeState>();
    state.set_step(0);
    state.set_landed(false);
    state.set_pixels(ModelRc::from(show.star.shown.clone()));
    state.set_twins(ModelRc::from(show.phone.shown.clone()));
    state.set_keys(keys(&window.global::<SettingsState>().get_hotkey_label()));
    theme.set_dark(false);
    // Something moves now and then, also when nobody does anything.
    show.idle.start(TimerMode::Repeated, Duration::from_millis(1400), || with(|show, now| {
        let beat = show.beats.get().wrapping_add(1);
        show.beats.set(beat);
        let Some(window) = show.window.upgrade() else { return };
        let state = window.global::<WelcomeState>();
        if !state.get_landed() {
            return;
        }
        if beat % 3 == 0 {
            show.star.pixels.borrow_mut().blink(now);
        }
        if state.get_step() == 4 && beat % 2 == 0 {
            // Light goes from the computer to the phone.
            show.ripple(now, state.get_glass_x(), state.get_glass_y() + state.get_glass_height() / 2.0);
        }
    }));
    SHOW.set(Some(show));
}

/// The page is gone: the window looks as it did before.
pub fn leave(window: &MainWindow) {
    if let Some(show) = SHOW.take() {
        window.global::<DesktopTheme>().set_dark(show.was_dark);
        let state = window.global::<WelcomeState>();
        state.set_pixels(ModelRc::default());
        state.set_twins(ModelRc::default());
    }
}

/// The step with the other devices is open.
pub fn on_devices(window: &MainWindow) -> bool {
    window.global::<WelcomeState>().get_step() == 4
}

fn with(act: impl FnOnce(&Show, f32)) {
    let Some(show) = SHOW.with_borrow(Clone::clone) else { return };
    act(&show, show.began.elapsed().as_secs_f32());
    if !show.frames.running() && show.paint() {
        show.frames.start(TimerMode::Repeated, Duration::from_millis(16), || {
            if let Some(show) = SHOW.with_borrow(Clone::clone) {
                if !show.paint() {
                    show.frames.stop();
                }
            }
        });
    }
}

impl Show {
    fn ripple(&self, now: f32, x: f32, y: f32) {
        self.star.pixels.borrow_mut().ripple(now, x, y);
        self.phone.pixels.borrow_mut().ripple(now, x, y);
    }

    /// Shows how it is now. Returns whether anything still moves.
    fn paint(&self) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let now = self.began.elapsed().as_secs_f32();
        let scale = window.window().scale_factor();
        let state = window.global::<WelcomeState>();
        let mut busy = false;
        for display in [&self.star, &self.phone] {
            let pixels = display.pixels.borrow();
            display.show(&pixels, now, scale);
            busy |= pixels.busy(now);
        }
        let glass = self.star.pixels.borrow().frame_area(now).snapped(scale);
        state.set_glass_x(glass.x);
        state.set_glass_y(glass.y);
        state.set_glass_width(glass.w);
        state.set_glass_height(glass.h);
        if !state.get_landed() && self.lands.get().is_some_and(|at| now >= at) {
            state.set_landed(true);
        }
        busy
    }
}

impl Display {
    /// Only the pixels that changed are painted again.
    fn show(&self, pixels: &Pixels, now: f32, scale: f32) {
        for (at, (area, color)) in pixels.frame(now).enumerate() {
            let Area { x, y, w, h } = area.snapped(scale);
            let [r, g, b] = color.map(|c| c.round() as u8);
            let pixel = Pixel { x, y, w, h, color: Color::from_rgb_u8(r, g, b) };
            if at >= self.shown.row_count() {
                self.shown.push(pixel);
            } else if self.shown.row_data(at).as_ref() != Some(&pixel) {
                self.shown.set_row_data(at, pixel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_is_shown_key_by_key() {
        let shown = |label: &str| keys(label).iter().map(String::from).collect::<Vec<_>>();
        assert_eq!(shown("Ctrl+Shift+V"), ["Ctrl", "Shift", "V"]);
        assert!(shown("").is_empty());
    }
}
