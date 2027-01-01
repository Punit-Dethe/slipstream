//! The first setup: the star's squares (`flock.rs`) on the page, and what belongs around it: the
//! light look, the size of the window, and how it ends.

use std::{cell::RefCell, rc::Rc, time::{Duration, Instant}};

use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{
    flock::{self, Flock, Look, Scene},
    DesktopTheme, MainWindow, Pixel, SettingsState, Theme, WelcomeState,
};

pub const PAGE: &str = "welcome";

thread_local! {
    static SHOW: RefCell<Option<Rc<Show>>> = const { RefCell::new(None) };
}

struct Show {
    window: Weak<MainWindow>,
    flock: RefCell<Flock>,
    began: Instant,
    flown: std::cell::Cell<bool>,
    lands_at: std::cell::Cell<f32>,
    squares: Rc<VecModel<Pixel>>,
    frames: Timer,
    idle: Timer,
    beats: std::cell::Cell<u32>,
    was_dark: bool,
}

/// Connects the page. Call once.
pub fn attach(window: &MainWindow, finish: impl Fn(&MainWindow, bool) + 'static) {
    let state = window.global::<WelcomeState>();
    state.on_place(|x, y, cell, scene| with(|show, now| {
        let scene = match scene {
            1 => Scene::Cards { kept: true },
            2 => Scene::Cards { kept: false },
            3 => Scene::Devices,
            _ => Scene::Alone,
        };
        if show.flown.replace(true) {
            show.flock.borrow_mut().perch(now, (x, y), cell, scene);
        } else if let Some(window) = show.window.upgrade() {
            let size = window.window().size().to_logical(window.window().scale_factor());
            let landed = show.flock.borrow_mut().fly_in(now, (size.width, size.height), (x, y), cell);
            show.lands_at.set(landed);
        }
    }));
    state.on_skip_flight(|| with(|show, now| {
        show.flock.borrow_mut().land(now);
        show.lands_at.set(now);
    }));
    state.on_poke(|| with(|show, now| {
        let mut flock = show.flock.borrow_mut();
        flock.hop(now);
        flock.blink(now);
    }));
    state.on_cheer(|| with(|show, now| show.flock.borrow_mut().celebrate(now)));
    state.on_pointer(|right| with(|show, now| { show.flock.borrow_mut().look(now, right); }));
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
    let squares = Rc::new(VecModel::default());
    let state = window.global::<WelcomeState>();
    state.set_step(0);
    state.set_landed(false);
    state.set_pixels(ModelRc::from(squares.clone()));
    state.set_keys(keys(&window.global::<SettingsState>().get_hotkey_label()));
    let show = Rc::new(Show {
        window: window.as_weak(),
        flock: RefCell::new(Flock::new(&flock::star(), window.global::<Theme>().get_reduced_motion())),
        began: Instant::now(),
        flown: Default::default(),
        lands_at: std::cell::Cell::new(f32::INFINITY),
        squares,
        frames: Timer::default(),
        idle: Timer::default(),
        beats: Default::default(),
        was_dark: theme.get_dark(),
    });
    theme.set_dark(false);
    theme.set_paper(true);
    // Something moves now and then, also when nobody does anything.
    show.idle.start(TimerMode::Repeated, Duration::from_millis(1300), || with(|show, now| {
        let beat = show.beats.get().wrapping_add(1);
        show.beats.set(beat);
        let mut flock = show.flock.borrow_mut();
        if now > show.lands_at.get() + 1.0 {
            if beat % 3 == 0 {
                flock.blink(now);
            }
            if beat % 2 == 0 {
                flock.exchange(now, beat % 4 == 0);
            }
        }
    }));
    SHOW.set(Some(show));
}

/// The page is gone: the window looks as it did before.
pub fn leave(window: &MainWindow) {
    if let Some(show) = SHOW.take() {
        let theme = window.global::<DesktopTheme>();
        theme.set_paper(false);
        theme.set_dark(show.was_dark);
        window.global::<WelcomeState>().set_pixels(ModelRc::default());
    }
}

/// The step with the other devices is open.
pub fn on_devices(window: &MainWindow) -> bool {
    window.global::<WelcomeState>().get_step() == 4
}

fn with(act: impl FnOnce(&Show, f32)) {
    let Some(show) = SHOW.with_borrow(Clone::clone) else { return };
    act(&show, show.began.elapsed().as_secs_f32());
    if !show.frames.running() {
        show.paint();
        show.frames.start(TimerMode::Repeated, Duration::from_millis(16), || {
            if let Some(show) = SHOW.with_borrow(Clone::clone) {
                show.paint();
            }
        });
    }
}

impl Show {
    fn paint(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let now = self.began.elapsed().as_secs_f32();
        let flock = self.flock.borrow();
        show_squares(&self.squares, &flock.frame(now), window.window());
        if now >= self.lands_at.get() && !window.global::<WelcomeState>().get_landed() {
            window.global::<WelcomeState>().set_landed(true);
        }
        if !flock.busy(now) {
            self.frames.stop();
        }
    }
}

/// Puts the squares on the page; only those that moved are painted again.
pub fn show_squares(model: &VecModel<Pixel>, looks: &[Look], window: &slint::Window) {
    let scale = window.scale_factor();
    let middle = window.size().width as f32 / scale / 2.0;
    for (at, look) in looks.iter().enumerate() {
        let [x, y, w, h] = Look { x: look.x + middle, ..*look }.snapped(scale);
        let [r, g, b] = look.color.map(|c| c.round() as u8);
        let pixel = Pixel { x, y, w, h, color: Color::from_rgb_u8(r, g, b) };
        if at >= model.row_count() {
            model.push(pixel);
        } else if model.row_data(at).as_ref() != Some(&pixel) {
            model.set_row_data(at, pixel);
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
