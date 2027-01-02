//! The first setup: Perch (`pixels.rs`) on the page, and what belongs around it: the real shelf,
//! open beside the window so that every choice shows at once, the light look, and how it ends.

use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

use serde::Deserialize;
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{
    api::Api,
    pixels::{self, Area, Kind, Mood, Pixels},
    window_size, DesktopTheme, MainWindow, Pixel, SettingsState, Theme, WelcomeState,
};

pub const PAGE: &str = "welcome";
/// The laptop makes room for the phone first.
const PHONE_WAITS: f32 = 0.4;
const DEVICES: i32 = 4;
const READY: i32 = 5;
/// How long the shelf looks in after a choice where it cannot stay open.
const LOOKS_IN: Duration = Duration::from_millis(2600);

thread_local! {
    static SHOW: RefCell<Option<Rc<Show>>> = const { RefCell::new(None) };
    /// What the shelf is asked to do, one after the other.
    static SHELF: crate::setup::Serial = Default::default();
}

/// Some pixels and their rectangles on the page.
pub struct Display {
    pub pixels: RefCell<Pixels>,
    pub shown: Rc<VecModel<Pixel>>,
}

struct Show {
    window: Weak<MainWindow>,
    api: Api,
    star: Display,
    phone: Display,
    began: Instant,
    lands: Cell<Option<f32>>,
    /// When the pointer moved last.
    pointer: Cell<f32>,
    frames: Timer,
    idle: Timer,
    settles: Timer,
    beats: Cell<u32>,
    was_dark: bool,
    shelf: Shelf,
}

/// The real shelf beside the window.
struct Shelf {
    /// We opened it.
    held: Cell<bool>,
    looks_in: Timer,
    watch: Timer,
    asking: Cell<bool>,
    /// How often to look at it again.
    looks: Cell<u32>,
    /// How far it reached into the screen: at the top or bottom, and at a side.
    depth: Cell<[f32; 2]>,
}

#[derive(Deserialize, Clone)]
struct Seen {
    open: bool,
    #[serde(default)]
    edge: String,
    #[serde(default)]
    depth: f32,
}

/// Connects the page. Call once.
pub fn attach(window: &MainWindow, finish: impl Fn(&MainWindow, bool) + 'static) {
    let state = window.global::<WelcomeState>();
    state.on_place(|kind, x, y, w, h| with(|show, now| {
        let mut star = show.star.pixels.borrow_mut();
        let area = Area { x, y, w, h };
        if show.lands.get().is_none() {
            show.lands.set(Some(star.light_up(now, area)));
        } else {
            star.place(now, area, kind_of(kind));
        }
    }));
    state.on_place_phone(|kind, x, y, w, h| with(|show, now| {
        let mut phone = show.phone.pixels.borrow_mut();
        let wakes = kind_of(kind) == Kind::Screen;
        phone.place_after(now, PHONE_WAITS, Area { x, y, w, h }, kind_of(kind));
        if wakes {
            phone.feel(now + 0.5, Mood::Joy, 2.2);
        }
    }));
    state.on_skip_show(|| with(|show, now| {
        show.star.pixels.borrow_mut().finish(now);
        show.lands.set(Some(now));
    }));
    state.on_ripple(|x, y| with(|show, now| show.ripple(now, x, y)));
    state.on_react(|to| with(|show, now| show.react(now, &to)));
    state.on_toss(|from, fy, to, ty, size| with(|show, now| {
        let at = |x: f32, y: f32| Area { x: x - size / 2.0, y: y - size / 2.0, w: size, h: size };
        show.star.pixels.borrow_mut().toss(now, at(from, fy), at(to, ty));
    }));
    let weak = window.as_weak();
    state.on_keys_changed(move || {
        if let Some(window) = weak.upgrade() {
            window.global::<WelcomeState>().set_keys(keys(&window.global::<SettingsState>().get_hotkey_label()));
        }
    });
    let weak = window.as_weak();
    state.on_finish(move |library| {
        if let Some(window) = weak.upgrade() {
            finish(&window, library);
        }
    });
    let weak = window.as_weak();
    state.on_stepped(move |step| {
        if let Some(window) = weak.upgrade() {
            crate::computers::set_visible(step == DEVICES);
            if step == DEVICES {
                crate::cloud_backup::refresh(&window);
                crate::devices::refresh(&window);
            }
            with(|show, now| show.stepped(now, &window, step));
        }
    });
}

fn kind_of(number: i32) -> Kind {
    match number {
        1 => Kind::Screen,
        3 => Kind::Dim,
        4 => Kind::Dark,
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
pub fn enter(window: &MainWindow, api: Api) {
    if SHOW.with_borrow(Option::is_some) {
        return;
    }
    let theme = window.global::<DesktopTheme>();
    let still = window.global::<Theme>().get_reduced_motion();
    let star = pixels::star();
    let show = Rc::new(Show {
        window: window.as_weak(),
        api,
        star: Display::new(Pixels::new(&star, still)),
        phone: Display::new(Pixels::phone(&star, still)),
        began: Instant::now(),
        lands: Cell::new(None),
        pointer: Cell::new(f32::NEG_INFINITY),
        frames: Timer::default(),
        idle: Timer::default(),
        settles: Timer::default(),
        beats: Cell::new(0),
        was_dark: theme.get_dark(),
        shelf: Shelf {
            held: Cell::new(false),
            looks_in: Timer::default(),
            watch: Timer::default(),
            asking: Cell::new(false),
            looks: Cell::new(0),
            depth: Cell::new([window_size::SHELF; 2]),
        },
    });
    let state = window.global::<WelcomeState>();
    state.set_step(0);
    state.set_landed(false);
    state.set_tried(false);
    state.set_pixels(ModelRc::from(show.star.shown.clone()));
    state.set_twins(ModelRc::from(show.phone.shown.clone()));
    state.set_keys(keys(&window.global::<SettingsState>().get_hotkey_label()));
    theme.set_dark(false);
    show.idle.start(TimerMode::Repeated, Duration::from_millis(1400), || with(|show, now| {
        let beat = show.beats.get().wrapping_add(1);
        show.beats.set(beat);
        if show.window.upgrade().is_some_and(|window| window.global::<WelcomeState>().get_landed()) {
            let rests = now > show.pointer.get() + 3.0;
            show.star.pixels.borrow_mut().live(now, beat, rests);
            show.phone.pixels.borrow_mut().live(now, beat + 4, rests);
        }
    }));
    SHOW.set(Some(show));
}

/// The page is gone: the window looks as it did before, and the shelf is as it was.
pub fn leave(window: &MainWindow) {
    if let Some(show) = SHOW.take() {
        show.let_go();
        window.global::<DesktopTheme>().set_dark(show.was_dark);
        let state = window.global::<WelcomeState>();
        state.set_pixels(ModelRc::default());
        state.set_twins(ModelRc::default());
    }
}

/// The window can close at once; the shelf still hears about it.
pub fn finish() {
    SHELF.with(crate::setup::Serial::finish);
}

/// The step with the other devices is open.
pub fn on_devices(window: &MainWindow) -> bool {
    window.global::<WelcomeState>().get_step() == DEVICES
}

/// Perch looks after the pointer.
pub fn pointer(x: f32, y: f32) {
    with(|show, now| {
        show.pointer.set(now);
        show.star.pixels.borrow_mut().look_at(now, x, y);
        show.phone.pixels.borrow_mut().look_at(now, x, y);
    });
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

    fn react(&self, now: f32, to: &str) {
        let mut star = self.star.pixels.borrow_mut();
        if let Some(share) = to.strip_prefix("breadth ").and_then(|share| share.parse::<f32>().ok()) {
            // As long as the slider moves, and then back to its own shape.
            let long = 0.84 + share * 0.0036;
            let (wide, tall) = if self.edge().is_some_and(|edge| edge == "left" || edge == "right") { (1.0 / long, long) } else { (long, 1.0 / long) };
            star.stretch(now, wide, tall);
            self.settles.start(TimerMode::SingleShot, Duration::from_millis(520), || with(|show, now| {
                let mut star = show.star.pixels.borrow_mut();
                star.stretch(now, 1.0, 1.0);
                star.feel(now, Mood::Joy, 0.9);
            }));
        } else {
            star.react(now, to);
        }
        drop(star);
        if matches!(to, "top" | "bottom" | "left" | "right" | "docked" | "floating" | "light" | "dark" | "system") {
            self.show_shelf();
        }
    }

    fn edge(&self) -> Option<String> {
        Some(self.window.upgrade()?.global::<SettingsState>().get_shelf_position().into())
    }

    fn stepped(&self, now: f32, window: &MainWindow, step: i32) {
        let settings = window.global::<SettingsState>();
        self.star.pixels.borrow_mut().float(now, (1..=2).contains(&step) && settings.get_shelf_style() == "floating");
        window.global::<WelcomeState>().set_tried(false);
        if (1..DEVICES).contains(&step) {
            if !self.shelf.held.get() {
                self.show_shelf();
            }
        } else {
            self.let_go();
            if step == READY {
                self.watch();
            }
        }
    }

    /// Opens the shelf and keeps the window out of its way.
    fn show_shelf(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if !window.global::<SettingsState>().get_shelf_available() {
            return;
        }
        if !self.shelf.held.replace(true) || !window_size::beside_the_shelf() {
            self.hold(true);
        }
        if !window_size::beside_the_shelf() {
            self.shelf.looks_in.start(TimerMode::SingleShot, LOOKS_IN, || with(|show, _| show.hold(false)));
            return;
        }
        let edge = self.edge().unwrap_or_default();
        let depth = self.shelf.depth.get()[side(&edge)];
        window_size::make_room(&window, &edge, depth, window.global::<Theme>().get_reduced_motion());
        self.shelf.looks.set(8);
        self.watch();
    }

    /// The examples stay until the end of the steps with the shelf.
    fn hold(&self, open: bool) {
        self.ask(serde_json::json!({ "enabled": open, "examples": true }));
    }

    fn ask(&self, body: serde_json::Value) {
        let api = self.api.clone();
        SHELF.with(|shelf| shelf.send(move || {
            let _: anyhow::Result<serde_json::Value> = api.post("/api/shelf/keep-open", &body);
        }));
    }

    fn let_go(&self) {
        self.shelf.looks_in.stop();
        self.shelf.watch.stop();
        if self.shelf.held.replace(false) {
            self.ask(serde_json::json!({ "enabled": false, "examples": false }));
        }
    }

    /// Looks where the shelf is: after a choice for as long as it needs to get there, and in the
    /// last step until it was opened with the shortcut.
    fn watch(&self) {
        self.shelf.watch.start(TimerMode::Repeated, Duration::from_millis(300), || {
            let Some(show) = SHOW.with_borrow(Clone::clone) else { return };
            if show.shelf.held.get() {
                let looks = show.shelf.looks.get();
                show.shelf.looks.set(looks.saturating_sub(1));
                if looks == 0 {
                    show.shelf.watch.stop();
                    return;
                }
            }
            if show.shelf.asking.replace(true) {
                return;
            }
            let (api, weak) = (show.api.clone(), show.window.clone());
            std::thread::spawn(move || {
                let seen: anyhow::Result<Seen> = api.get("/api/shelf/keep-open");
                let _ = weak.upgrade_in_event_loop(move |window| with(|show, now| {
                    show.shelf.asking.set(false);
                    if let Ok(seen) = seen {
                        show.seen(now, &window, &seen);
                    }
                }));
            });
        });
    }

    fn seen(&self, now: f32, window: &MainWindow, seen: &Seen) {
        // On its way to another edge it is still at the old one.
        if !seen.open || seen.depth <= 0.0 || self.edge().as_deref() != Some(&seen.edge) {
            return;
        }
        let mut depth = self.shelf.depth.get();
        depth[side(&seen.edge)] = seen.depth;
        self.shelf.depth.set(depth);
        let state = window.global::<WelcomeState>();
        let tried = state.get_step() == READY && !self.shelf.held.get();
        if self.shelf.held.get() || tried {
            window_size::make_room(window, &seen.edge, seen.depth, window.global::<Theme>().get_reduced_motion());
        }
        if tried && !state.get_tried() {
            self.shelf.watch.stop();
            state.set_tried(true);
            self.react(now, "party");
        }
    }

    /// Shows how it is now. Returns whether anything still moves.
    fn paint(&self) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let now = self.began.elapsed().as_secs_f32();
        let scale = window.window().scale_factor();
        let state = window.global::<WelcomeState>();
        let mut busy = false;
        for display in [&self.star, &self.phone] {
            let mut pixels = display.pixels.borrow_mut();
            pixels.tick(now);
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

fn side(edge: &str) -> usize {
    usize::from(edge == "left" || edge == "right")
}

impl Display {
    pub fn new(pixels: Pixels) -> Self {
        Self { pixels: RefCell::new(pixels), shown: Rc::default() }
    }

    /// Only the pixels that changed are painted again.
    pub fn show(&self, pixels: &Pixels, now: f32, scale: f32) {
        for (at, (area, color)) in pixels.frame(now).into_iter().enumerate() {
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
