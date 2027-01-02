//! The card of a new version (`ui/update.slint`), and what the sidebar and the settings say about
//! one. The agent does the work; this asks how far it is.

use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::{
    api::Api,
    pixels::{self, Area, Kind, Pixels},
    welcome::Display,
    DesktopTheme, MainWindow, Theme, UpdateNote, UpdateState,
};

pub const PAGE: &str = "update";

thread_local! {
    static CARD: RefCell<Option<Rc<Card>>> = const { RefCell::new(None) };
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

/// What lives while the card is open.
struct Card {
    window: Weak<MainWindow>,
    star: Display,
    began: Instant,
    lands: Cell<Option<f32>>,
    /// The new version runs: a little party once Perch is there.
    party: Cell<bool>,
    pointer: Cell<f32>,
    frames: Timer,
    idle: Timer,
    asks: Timer,
    beats: Cell<u32>,
    was_dark: bool,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub(crate) struct Seen {
    current: String,
    automatic: bool,
    state: String,
    looking: bool,
    version: String,
    notes: Vec<Note>,
    progress: f32,
    error: String,
    by_hand: bool,
}

#[derive(Deserialize, Clone, PartialEq)]
struct Note {
    title: String,
    text: String,
}

/// Connects the page. Call once; `leave` goes back to where the card was opened.
pub fn attach(window: &MainWindow, api: Api, leave: impl Fn(&MainWindow) + 'static) {
    let state = window.global::<UpdateState>();
    state.on_place(|x, y, size| with(|card, now| {
        let area = Area { x, y, w: size, h: size };
        let mut star = card.star.pixels.borrow_mut();
        if card.lands.get().is_none() {
            card.lands.set(Some(star.light_up(now, area)));
        } else {
            star.place(now, area, Kind::Star);
        }
    }));
    state.on_react(|to| with(|card, now| card.star.pixels.borrow_mut().react(now, &to)));
    let weak = window.as_weak();
    state.on_close(move || {
        if let Some(window) = weak.upgrade() {
            leave(&window);
        }
    });
    let send = {
        let weak = window.as_weak();
        move |body: serde_json::Value| ask(&weak, &api, Some(body))
    };
    let act = send.clone();
    state.on_install(move || act(serde_json::json!({ "action": "install" })));
    let act = send.clone();
    state.on_look(move || act(serde_json::json!({ "action": "look" })));
    state.on_set_automatic(move |on| send(serde_json::json!({ "action": "automatic", "on": on })));
}

/// Asks the agent how it stands.
pub fn refresh(window: &MainWindow, api: &Api) {
    ask(&window.as_weak(), api, None);
}

fn ask(weak: &Weak<MainWindow>, api: &Api, action: Option<serde_json::Value>) {
    // An action is never left out; another question is when the last one has no answer yet.
    if action.is_none() && ASKING.replace(true) {
        return;
    }
    let (weak, api, question) = (weak.clone(), api.clone(), action.is_none());
    std::thread::spawn(move || {
        let seen: anyhow::Result<Seen> = match action {
            Some(body) => api.post("/api/update", &body),
            None => api.get("/api/update"),
        };
        let _ = weak.upgrade_in_event_loop(move |window| {
            if question {
                ASKING.set(false);
            }
            if let Ok(seen) = seen {
                show(&window, seen);
            }
        });
    });
}

pub(crate) fn show(window: &MainWindow, seen: Seen) {
    let state = window.global::<UpdateState>();
    let before = state.get_state();
    let changed = before != seen.state || state.get_version() != seen.version;
    if changed {
        let notes: Vec<UpdateNote> = seen.notes.iter()
            .map(|note| UpdateNote { title: note.title.as_str().into(), text: note.text.as_str().into() })
            .collect();
        state.set_notes(ModelRc::new(VecModel::from(notes)));
    }
    state.set_current(seen.current.into());
    state.set_version(seen.version.into());
    state.set_automatic(seen.automatic);
    state.set_looking(seen.looking);
    state.set_progress(seen.progress);
    state.set_error(seen.error.into());
    state.set_by_hand(seen.by_hand);
    state.set_state(seen.state.as_str().into());
    with(|card, now| {
        let mut star = card.star.pixels.borrow_mut();
        star.fill(now, (seen.state == "downloading").then_some(seen.progress));
        match seen.state.as_str() {
            _ if !changed => {}
            "installing" => star.react(now, "cheer"),
            "done" => card.party.set(true),
            _ => {}
        }
    });
}

/// The card is open from now on.
pub fn enter(window: &MainWindow, api: Api) {
    if CARD.with_borrow(Option::is_some) {
        return;
    }
    let theme = window.global::<DesktopTheme>();
    let still = window.global::<Theme>().get_reduced_motion();
    let card = Rc::new(Card {
        window: window.as_weak(),
        star: Display::new(Pixels::new(&pixels::star(), still)),
        began: Instant::now(),
        lands: Cell::new(None),
        party: Cell::new(window.global::<UpdateState>().get_state() == "done"),
        pointer: Cell::new(f32::NEG_INFINITY),
        frames: Timer::default(),
        idle: Timer::default(),
        asks: Timer::default(),
        beats: Cell::new(0),
        was_dark: theme.get_dark(),
    });
    window.global::<UpdateState>().set_pixels(ModelRc::from(card.star.shown.clone()));
    theme.set_dark(false);
    card.idle.start(TimerMode::Repeated, Duration::from_millis(1400), || with(|card, now| {
        let beat = card.beats.get().wrapping_add(1);
        card.beats.set(beat);
        if card.lands.get().is_some_and(|at| now >= at) {
            card.star.pixels.borrow_mut().live(now, beat, now > card.pointer.get() + 3.0);
        }
    }));
    let weak = window.as_weak();
    card.asks.start(TimerMode::Repeated, Duration::from_millis(300), move || {
        if let Some(window) = weak.upgrade() {
            refresh(&window, &api);
        }
    });
    CARD.set(Some(card));
}

/// The card is gone, and the window looks as it did before.
pub fn leave(window: &MainWindow) {
    if let Some(card) = CARD.take() {
        window.global::<DesktopTheme>().set_dark(card.was_dark);
        window.global::<UpdateState>().set_pixels(ModelRc::default());
    }
}

/// Perch looks after the pointer.
pub fn pointer(x: f32, y: f32) {
    with(|card, now| {
        card.pointer.set(now);
        card.star.pixels.borrow_mut().look_at(now, x, y);
    });
}

fn with(act: impl FnOnce(&Card, f32)) {
    let Some(card) = CARD.with_borrow(Clone::clone) else { return };
    act(&card, card.began.elapsed().as_secs_f32());
    if !card.frames.running() && card.paint() {
        card.frames.start(TimerMode::Repeated, Duration::from_millis(16), || {
            if let Some(card) = CARD.with_borrow(Clone::clone) {
                if !card.paint() {
                    card.frames.stop();
                }
            }
        });
    }
}

impl Card {
    /// Shows how it is now. Returns whether anything still moves.
    fn paint(&self) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let now = self.began.elapsed().as_secs_f32();
        let mut star = self.star.pixels.borrow_mut();
        if self.party.get() && self.lands.get().is_some_and(|at| now >= at) {
            self.party.set(false);
            star.react(now, "party");
        }
        star.tick(now);
        self.star.show(&star, now, window.window().scale_factor());
        star.busy(now)
    }
}
