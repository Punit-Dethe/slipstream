//! Perch: the star of the logo as a small character made of pixels. It lights up one pixel at a
//! time, hops, leans, looks around and makes faces while the first setup goes on, and later fills
//! the screens of the devices. Only numbers here; `welcome.rs` shows them.
//!
//! Everything is a function of the time handed in (seconds), so a late frame skips ahead instead
//! of slowing down. Positions are logical pixels in the window.

use std::f32::consts::{PI, TAU};

const SIDE: usize = 12;

type Rgb = [f32; 3];
const PAGE: Rgb = [255.0; 3];
const INK: Rgb = [22.0, 20.0, 26.0];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    fn mix(self, to: Area, by: f32) -> Area {
        Area { x: mix(self.x, to.x, by), y: mix(self.y, to.y, by), w: mix(self.w, to.w, by), h: mix(self.h, to.h, by) }
    }

    fn cut(self, by: Area) -> Area {
        let (x, y) = (self.x.max(by.x), self.y.max(by.y));
        let (right, bottom) = ((self.x + self.w).min(by.x + by.w), (self.y + self.h).min(by.y + by.h));
        if right <= x || bottom <= y {
            return Area { x, y, ..Area::default() };
        }
        Area { x, y, w: right - x, h: bottom - y }
    }

    /// On whole device pixels, so that neighbours leave no seam.
    pub fn snapped(self, scale: f32) -> Area {
        let edge = |at: f32| (at * scale).round() / scale;
        let (x, y) = (edge(self.x), edge(self.y));
        Area { x, y, w: edge(self.x + self.w) - x, h: edge(self.y + self.h) - y }
    }
}

/// What the pixels show inside their area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The star, as large as the area.
    Star,
    /// So near that it fills a screen, with every pixel lit.
    Screen,
    /// As `Screen`, but dimmed and asleep.
    Dim,
    /// All pixels are out.
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood { Smile, Joy, Wow, Sleepy, Hush, Wink, Cool }

/// Something it does once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// A jump, as a share of its height.
    Hop(f32),
    /// Over to one side (-1 or 1), and back after a look.
    Side(f32),
    /// Makes itself small, then a little hop.
    Duck,
    Cheer,
    Wiggle,
    /// It was floating and comes down.
    Land,
}

fn mix(a: f32, b: f32, by: f32) -> f32 {
    a + (b - a) * by
}

fn blend(a: Rgb, b: Rgb, by: f32) -> Rgb {
    std::array::from_fn(|i| mix(a[i], b[i], by))
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (2.0 - 2.0 * t).powi(3) / 2.0 }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Goes a little too far and comes back.
fn springy(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    1.0 + 2.9 * t * t * t + 1.9 * t * t
}

/// Up and down again between 0 and 1.
fn bump(t: f32) -> f32 {
    if (0.0..1.0).contains(&t) { (PI * t).sin() } else { 0.0 }
}

/// A number between 0 and 1 that is always the same for the same pixel.
fn chance(at: usize, salt: u32) -> f32 {
    let mut n = (at as u32).wrapping_mul(0x9e37_79b1) ^ salt.wrapping_mul(0x85eb_ca6b);
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    ((n ^ (n >> 15)) % 65_536) as f32 / 65_536.0
}

/// A value on its way to another one.
#[derive(Clone, Copy)]
struct Glide { from: f32, to: f32, at: f32 }

const GLIDE: f32 = 0.34;
/// The share of the pixels that is between unlit and lit.
const FRINGE: f32 = 0.06;
const UNLIT: Rgb = [234.0, 234.0, 238.0];

impl Glide {
    const fn at(value: f32) -> Self {
        Self { from: value, to: value, at: f32::NEG_INFINITY }
    }

    fn now(self, now: f32) -> f32 {
        mix(self.from, self.to, springy((now - self.at) / GLIDE))
    }

    /// Returns whether that is somewhere new.
    fn go(&mut self, now: f32, to: f32) -> bool {
        let new = (self.to - to).abs() > 0.001;
        if new {
            *self = Self { from: self.now(now), to, at: now };
        }
        new
    }
}

// ---- The face ----

/// A part of the face, in pixels of the star: x, y, width, height, and its colour.
type Part = (f32, f32, f32, f32, Rgb);
const WHITE: Rgb = [255.0; 3];

const OPEN: &[Part] = &[(4.0, 4.5, 1.0, 1.5, INK), (7.0, 4.5, 1.0, 1.5, INK), (4.5, 4.5, 0.5, 0.5, WHITE), (7.5, 4.5, 0.5, 0.5, WHITE)];
const SHUT: &[Part] = &[(3.75, 5.5, 1.5, 0.5, INK), (6.75, 5.5, 1.5, 0.5, INK)];
const HAPPY: &[Part] = &[
    (3.5, 5.5, 0.5, 0.5, INK), (4.0, 5.0, 1.0, 0.5, INK), (5.0, 5.5, 0.5, 0.5, INK),
    (6.5, 5.5, 0.5, 0.5, INK), (7.0, 5.0, 1.0, 0.5, INK), (8.0, 5.5, 0.5, 0.5, INK),
];
const BIG: &[Part] = &[(3.5, 4.0, 1.5, 2.0, INK), (7.0, 4.0, 1.5, 2.0, INK), (4.25, 4.25, 0.5, 0.5, WHITE), (7.75, 4.25, 0.5, 0.5, WHITE)];
const WINK: &[Part] = &[
    (4.0, 4.5, 1.0, 1.5, INK), (4.5, 4.5, 0.5, 0.5, WHITE),
    (6.5, 5.5, 0.5, 0.5, INK), (7.0, 5.0, 1.0, 0.5, INK), (8.0, 5.5, 0.5, 0.5, INK),
];
const GLASSES: &[Part] = &[
    (2.5, 4.5, 7.0, 0.5, INK), (3.0, 5.0, 2.5, 1.0, INK), (6.5, 5.0, 2.5, 1.0, INK),
    (3.5, 5.0, 0.5, 0.5, WHITE), (7.0, 5.0, 0.5, 0.5, WHITE),
];
const CURVE: &[Part] = &[(5.0, 6.5, 0.5, 0.5, INK), (5.5, 7.0, 1.0, 0.5, INK), (6.5, 6.5, 0.5, 0.5, INK)];
const LAUGH: &[Part] = &[(5.0, 6.5, 2.0, 0.5, INK), (5.5, 7.0, 1.0, 0.5, INK)];
const ROUND: &[Part] = &[(5.5, 6.5, 1.0, 1.0, INK)];
const SMALL: &[Part] = &[(5.5, 6.75, 1.0, 0.5, INK)];
/// The most parts a face has.
const PARTS: usize = 9;

fn face(mood: Mood) -> (&'static [Part], &'static [Part]) {
    match mood {
        Mood::Smile => (OPEN, CURVE),
        Mood::Joy => (HAPPY, LAUGH),
        Mood::Wow => (BIG, ROUND),
        Mood::Sleepy => (SHUT, SMALL),
        Mood::Hush => (SHUT, CURVE),
        Mood::Wink => (WINK, CURVE),
        Mood::Cool => (GLASSES, CURVE),
    }
}

// ---- The body ----

/// How the body is changed for a moment, as shares of its size.
#[derive(Clone, Copy, Default)]
struct Pose { dx: f32, lift: f32, taller: f32, lean: f32 }

const CROUCH: f32 = 0.13;
const FLIGHT: f32 = 0.34;
const LANDING: f32 = 0.22;
const HOP: f32 = CROUCH + FLIGHT + LANDING;

/// Crouch, jump and land: how high it is (0 to 1), and how much taller than usual.
fn hop(t: f32) -> (f32, f32) {
    if !(0.0..HOP).contains(&t) {
        (0.0, 0.0)
    } else if t < CROUCH {
        (0.0, -0.16 * smooth(t / CROUCH))
    } else if t < CROUCH + FLIGHT {
        let p = (t - CROUCH) / FLIGHT;
        (4.0 * p * (1.0 - p), if p < 0.25 { mix(-0.16, 0.12, smooth(p * 4.0)) } else { mix(0.12, 0.0, smooth((p - 0.25) / 0.75)) })
    } else {
        (0.0, -0.17 * bump(((t - CROUCH - FLIGHT) / LANDING).powf(0.7)))
    }
}

impl Act {
    fn lasts(self) -> f32 {
        match self {
            Act::Hop(_) => HOP,
            Act::Side(_) => 1.15 + HOP,
            Act::Duck => 0.95 + HOP,
            Act::Cheer => 3.0 * HOP,
            Act::Wiggle => 0.9,
            Act::Land => 0.55,
        }
    }

    fn pose(self, t: f32) -> Pose {
        match self {
            Act::Hop(high) => {
                let (up, taller) = hop(t);
                Pose { lift: up * high, taller, ..Pose::default() }
            }
            Act::Side(way) => {
                let flown = |t: f32| smooth((t - CROUCH) / FLIGHT);
                let ((up, taller), (back, shorter)) = (hop(t), hop(t - 1.15));
                Pose {
                    dx: way * 0.3 * (flown(t) - flown(t - 1.15)),
                    lift: 0.2 * up + 0.14 * back,
                    taller: taller + shorter,
                    lean: way * 0.1 * (smooth(t / 0.3) - smooth((t - 1.0) / 0.3)),
                }
            }
            Act::Duck => {
                let down = smooth(t / 0.18) - smooth((t - 0.8) / 0.15);
                let (up, taller) = hop(t - 0.95);
                Pose { lift: 0.14 * up, taller: taller - 0.24 * down, ..Pose::default() }
            }
            Act::Cheer => {
                let turn = (t / HOP).floor().clamp(0.0, 2.0);
                let (up, taller) = hop(t - turn * HOP);
                Pose { lift: up * [0.24, 0.34, 0.16][turn as usize], taller, lean: [0.05, -0.05, 0.0][turn as usize] * up, ..Pose::default() }
            }
            Act::Wiggle => Pose { lean: 0.09 * (TAU * 2.6 * t).sin() * (1.0 - t / 0.9).max(0.0), ..Pose::default() },
            Act::Land => Pose { taller: -0.16 * bump((t - 0.16) / 0.36), ..Pose::default() },
        }
    }
}

// ---- All of it ----

#[derive(Clone, Copy)]
struct Cell {
    /// Part of the star, in the colour it has on the page.
    star: Option<Rgb>,
    /// What it shows when every pixel is lit.
    full: Rgb,
    /// When it lights up, 0 to 1.
    turn: f32,
}

/// A pixel between two pictures: its middle, its size, how bright it is and how much it has of
/// the colour for a full screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Spot { x: f32, y: f32, size: f32, light: f32, full: f32 }

const MOVE: f32 = 0.62;
const STAGGER: f32 = 0.16;
const BLINK: f32 = 0.13;
/// One pixel after the other, slowly at first, then the face.
const FILL: f32 = 1.35;
const POP: f32 = 0.24;
const AWAKE: f32 = 0.1 + FILL + POP;
/// The words may come.
pub const SHOW: f32 = AWAKE + 0.2;

/// Paper squares when something worked out.
const PAPERS: usize = 30;
const PARTY: f32 = 1.9;
/// A pixel on its way to another device.
pub const TOSS: f32 = 0.62;

pub struct Pixels {
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    area: Area,
    kind: Kind,
    from: Vec<Spot>,
    /// The edge they had; none around the star.
    from_clip: Option<Area>,
    from_area: Area,
    /// Where the face was: its middle and the size of a pixel.
    from_face: (f32, f32, f32),
    moved: f32,
    /// When it began to light up.
    show: Option<f32>,
    ripple: Option<(f32, f32, f32)>,
    party: f32,
    toss: Option<(f32, Area, Area)>,
    blink: f32,
    /// The face it makes, since when and until when.
    mood: (Mood, f32, f32),
    act: Option<(Act, f32)>,
    /// What it does and feels a moment later.
    next: Option<(f32, Option<Act>, Mood, f32)>,
    gaze: [Glide; 2],
    /// Until then it looks where it wants to, not at the pointer.
    gaze_held: f32,
    floats: Glide,
    size: [Glide; 2],
    /// How much of it is lit while something comes in.
    filled: Option<Glide>,
    busy_until: f32,
    still: bool,
}

impl Pixels {
    /// `star` is the picture of the logo: 12 x 12 RGBA pixels. `still` shows every end at once.
    pub fn new(star: &[u8], still: bool) -> Self {
        Self::grid(star, SIDE, SIDE, still)
    }

    /// The same colours and face on a tall screen with pixels of its own.
    pub fn phone(star: &[u8], still: bool) -> Self {
        Self::grid(star, 9, 19, still)
    }

    fn grid(star: &[u8], cols: usize, rows: usize, still: bool) -> Self {
        let rgba = |at: usize| -> Option<(Rgb, f32)> {
            // The logo looks to one side. Here the face is drawn on top, so its eyes are filled in.
            let at = match (at / SIDE, at % SIDE) {
                (5, 4 | 5) => 5 * SIDE + 3,
                (5, 7 | 8) => 5 * SIDE + 6,
                _ => at,
            };
            let pixel = star.get(at * 4..at * 4 + 4)?;
            (pixel[3] > 0).then(|| (std::array::from_fn(|i| f32::from(pixel[i])), f32::from(pixel[3]) / 255.0))
        };
        // The colour of the nearest strong pixel, for those beside the star.
        let near = |col: f32, row: f32| {
            let far = |o: usize| ((o % SIDE) as f32 - col).hypot((o / SIDE) as f32 - row);
            (0..SIDE * SIDE)
                .filter(|&other| rgba(other).is_some_and(|(_, alpha)| alpha > 0.5))
                .min_by(|&a, &b| far(a).total_cmp(&far(b)))
                .and_then(rgba)
                .map_or(PAGE, |(color, _)| color)
        };
        let logo = (cols, rows) == (SIDE, SIDE);
        let mut cells: Vec<Cell> = (0..cols * rows)
            .map(|at| {
                let drawn = if logo { rgba(at) } else { None };
                let (col, row) = ((at % cols) as f32, (at / cols) as f32);
                let pale = 0.06 + 0.26 * chance(at, 1);
                Cell {
                    star: drawn.map(|(color, alpha)| blend(PAGE, color, alpha)),
                    full: match drawn {
                        Some((color, alpha)) if alpha > 0.5 => blend(color, PAGE, (1.0 - alpha) * 0.5),
                        _ if logo => blend(near(col, row), PAGE, pale),
                        _ => blend(near(col + 1.5, row * 12.0 / rows as f32 - 0.2), PAGE, pale),
                    },
                    turn: 0.0,
                }
            })
            .collect();
        // It grows from its heart outwards, not quite evenly.
        let mut order: Vec<usize> = (0..cells.len()).filter(|&at| cells[at].star.is_some()).collect();
        let far = |at: usize| ((at % cols) as f32 - 5.0).hypot((at / cols) as f32 - 5.5) + 2.2 * chance(at, 6);
        order.sort_by(|&a, &b| far(a).total_cmp(&far(b)));
        let last = order.len().max(2) as f32 - 1.0;
        for (rank, at) in order.into_iter().enumerate() {
            cells[at].turn = (rank as f32 / last).powf(0.6);
        }
        Self {
            cols,
            rows,
            from: vec![Spot::default(); cells.len()],
            cells,
            area: Area::default(),
            kind: Kind::Dark,
            from_clip: None,
            from_area: Area::default(),
            from_face: (0.0, 0.0, 0.0),
            moved: f32::NEG_INFINITY,
            show: None,
            ripple: None,
            party: f32::NEG_INFINITY,
            toss: None,
            blink: f32::NEG_INFINITY,
            mood: (Mood::Smile, f32::NEG_INFINITY, f32::NEG_INFINITY),
            act: None,
            next: None,
            gaze_held: f32::NEG_INFINITY,
            gaze: [Glide::at(0.0); 2],
            floats: Glide::at(0.0),
            size: [Glide::at(1.0); 2],
            filled: None,
            busy_until: 0.0,
            still,
        }
    }

    /// Whether a later frame looks different from this one.
    pub fn busy(&self, now: f32) -> bool {
        !self.still && (now < self.busy_until || (self.floats.to > 0.0 && self.kind == Kind::Star))
    }

    fn keep_busy(&mut self, until: f32) {
        self.busy_until = self.busy_until.max(until + 0.05);
    }

    /// It lights up in `area`, one pixel after the other. Returns when it is there.
    pub fn light_up(&mut self, now: f32, area: Area) -> f32 {
        (self.area, self.kind, self.moved) = (area, Kind::Star, f32::NEG_INFINITY);
        if self.still {
            return now;
        }
        self.show = Some(now);
        self.keep_busy(now + SHOW + 0.5);
        now + SHOW
    }

    /// It is there at once.
    pub fn finish(&mut self, now: f32) {
        if self.show.take().is_some() {
            self.keep_busy(now);
        }
    }

    /// Show `kind` in `area` from now on. An area that changes while they are on their way only
    /// moves the end of that way.
    pub fn place(&mut self, now: f32, area: Area, kind: Kind) {
        // They go out where they are.
        let area = if kind == Kind::Dark && self.kind != Kind::Dark { self.area } else { area };
        if area == self.area && kind == self.kind {
            return;
        }
        let coming = self.show.is_some_and(|began| now < began + SHOW);
        if kind == self.kind && (coming || now < self.moved + MOVE + STAGGER) {
            self.area = area;
            return;
        }
        // From what is on the page right now, without a jump.
        self.from = (0..self.cells.len()).map(|at| self.spot(at, now)).collect();
        self.from_face = self.middle(now);
        (self.from_clip, self.from_area) = (self.clip(now), self.frame_area(now));
        if self.kind == Kind::Dark {
            // Lights up where it will be.
            self.from = (0..self.cells.len()).map(|at| Spot { light: 0.0, ..self.end(area, kind, at) }).collect();
            self.from_face = self.home(area, kind);
            (self.from_clip, self.from_area) = (Self::clip_of(area, kind), area);
        }
        self.show = None;
        (self.area, self.kind, self.moved) = (area, kind, now);
        self.keep_busy(now + MOVE + STAGGER + 0.2);
    }

    /// As `place`, but out of the dark only once there is room.
    pub fn place_after(&mut self, now: f32, wait: f32, area: Area, kind: Kind) {
        let dark = self.kind == Kind::Dark;
        self.place(now, area, kind);
        if dark && kind != Kind::Dark && self.moved == now {
            self.moved += wait;
            self.keep_busy(self.moved + MOVE + STAGGER + 0.2);
        }
    }

    /// A wave of light from a point of the page.
    pub fn ripple(&mut self, now: f32, x: f32, y: f32) {
        if !self.still {
            self.ripple = Some((now, x, y));
            self.keep_busy(now + 1.1);
        }
    }

    pub fn blink(&mut self, now: f32) {
        if !self.still {
            self.blink = now;
            self.keep_busy(now + BLINK);
        }
    }

    /// Makes a face for a while.
    pub fn feel(&mut self, now: f32, mood: Mood, lasts: f32) {
        if !self.still {
            self.mood = (mood, now, now + lasts);
            self.keep_busy(now + lasts + BLINK);
        }
    }

    pub fn act(&mut self, now: f32, act: Act) {
        if !self.still {
            self.act = Some((act, now));
            self.keep_busy(now + act.lasts());
        }
    }

    /// Whether it has nothing to do.
    pub fn idle(&self, now: f32) -> bool {
        now > self.mood.2 && self.act.is_none_or(|(act, began)| now > began + act.lasts())
    }

    /// Looks there: -1 to 1 to the side, and down.
    pub fn look(&mut self, now: f32, x: f32, y: f32) {
        if self.still {
            return;
        }
        let across = self.gaze[0].go(now, x.clamp(-1.0, 1.0) * 0.6);
        let down = self.gaze[1].go(now, y.clamp(-1.0, 1.0) * 0.4);
        if across || down {
            self.keep_busy(now + GLIDE);
        }
    }

    /// Looks at a point of the page, unless it has something better to do.
    pub fn look_at(&mut self, now: f32, x: f32, y: f32) {
        let (own_x, own_y) = (self.area.x + self.area.w / 2.0, self.area.y + self.area.h / 2.0);
        if now >= self.gaze_held {
            let step = |far: f32| (far / 220.0 * 3.0).round() / 3.0;
            self.look(now, step(x - own_x), step(y - own_y));
        }
    }

    fn glance(&mut self, now: f32, x: f32, y: f32, lasts: f32) {
        self.look(now, x, y);
        self.gaze_held = now + lasts;
        self.keep_busy(now + lasts);
    }

    fn then(&mut self, at: f32, act: Option<Act>, mood: Mood, lasts: f32) {
        if self.still {
            return;
        }
        self.next = Some((at, act, mood, lasts));
        self.keep_busy(at + lasts);
    }

    /// It has seen what was chosen.
    pub fn react(&mut self, now: f32, to: &str) {
        self.next = None;
        match to {
            "left" | "right" => {
                let way = if to == "right" { 1.0 } else { -1.0 };
                self.glance(now, way, 0.0, 1.5);
                self.act(now, Act::Side(way));
                self.feel(now + 0.3, Mood::Joy, 1.1);
            }
            "top" => {
                self.glance(now, 0.0, -1.0, 1.2);
                self.act(now, Act::Hop(0.34));
                self.feel(now, Mood::Joy, 1.2);
            }
            "bottom" => {
                self.glance(now, 0.0, 1.0, 1.1);
                self.act(now, Act::Duck);
                self.then(now + 0.95, None, Mood::Joy, 1.0);
            }
            "floating" => {
                self.float(now, true);
                self.feel(now, Mood::Wow, 0.9);
                self.then(now + 1.0, None, Mood::Joy, 1.0);
            }
            "docked" => {
                self.float(now, false);
                self.feel(now + 0.15, Mood::Joy, 1.0);
            }
            "light" => self.feel(now, Mood::Cool, 2.6),
            "dark" => self.feel(now, Mood::Sleepy, 2.2),
            "system" => {
                self.act(now, Act::Wiggle);
                self.feel(now, Mood::Wink, 1.3);
            }
            "covered" => self.feel(now, Mood::Hush, 1.8),
            "uncovered" => self.feel(now, Mood::Wow, 1.3),
            "touch" => {
                self.act(now, Act::Hop(0.2));
                self.feel(now, Mood::Joy, 1.1);
            }
            "wakes" => {
                self.feel(now, Mood::Sleepy, 0.55);
                self.then(now + 0.6, Some(Act::Hop(0.26)), Mood::Joy, 1.1);
            }
            "bye" => self.feel(now, Mood::Hush, 0.8),
            "cheer" | "party" => {
                if to == "party" {
                    self.party(now + 0.25);
                }
                self.glance(now, 0.0, 0.0, 1.9);
                self.act(now, Act::Cheer);
                self.feel(now, Mood::Joy, 2.4);
            }
            _ => {
                // Clicked: every time something else.
                match (now * 7.0) as u32 % 3 {
                    0 => self.act(now, Act::Wiggle),
                    1 => self.act(now, Act::Hop(0.28)),
                    _ => self.act(now, Act::Duck),
                }
                self.feel(now, Mood::Joy, 1.3);
            }
        }
    }

    /// What waited for its moment begins. Call before `frame`.
    pub fn tick(&mut self, now: f32) {
        if let Some((at, act, mood, lasts)) = self.next {
            if now >= at {
                self.next = None;
                if let Some(act) = act {
                    self.act(now, act);
                }
                self.feel(now, mood, lasts);
            }
        }
    }

    /// Alive when nobody does anything: blinks, looks around, and now and then a little hop.
    /// `beat` counts up about every second and a half.
    pub fn live(&mut self, now: f32, beat: u32, pointer_rests: bool) {
        if self.still || !self.idle(now) || self.next.is_some() || !matches!(self.kind, Kind::Star | Kind::Screen) {
            return;
        }
        match beat % 12 {
            5 if pointer_rests => self.look(now, chance(beat as usize, 21) * 2.0 - 1.0, chance(beat as usize, 22) - 0.5),
            6 | 10 if pointer_rests => self.look(now, 0.0, 0.0),
            8 if beat % 24 == 8 => {
                self.act(now, Act::Hop(0.14));
                self.feel(now, Mood::Joy, 1.0);
            }
            8 => self.act(now, Act::Wiggle),
            0 | 3 | 7 | 9 => self.blink(now),
            _ => {}
        }
    }

    /// Leaves the ground, or comes down again.
    pub fn float(&mut self, now: f32, on: bool) {
        if !self.still && self.floats.go(now, if on { 1.0 } else { 0.0 }) {
            self.keep_busy(now + GLIDE);
            if !on {
                self.act(now, Act::Land);
            }
        }
    }

    /// Only this share of its pixels is lit, and it waits with its eyes shut. `None`: all of it.
    pub fn fill(&mut self, now: f32, share: Option<f32>) {
        let filled = match (share, self.filled) {
            (None, None) => return,
            (None, Some(_)) => None,
            (Some(share), Some(mut filled)) => {
                if !filled.go(now, share) {
                    return;
                }
                Some(filled)
            }
            (Some(share), None) => Some(Glide { from: 1.0, to: share, at: now }),
        };
        self.filled = filled;
        self.keep_busy(now + GLIDE);
    }

    /// How much a pixel is lit while something comes in. They go in the order they first came.
    fn lit(&self, at: usize, now: f32) -> f32 {
        let Some(filled) = self.filled else { return 1.0 };
        let share = if self.still { filled.to } else { mix(filled.from, filled.to, ease((now - filled.at) / GLIDE)) };
        let place = self.cells[at].turn.powf(1.0 / 0.6);
        smooth((share * (1.0 + FRINGE) - place) / FRINGE)
    }

    /// Wider or taller than usual.
    pub fn stretch(&mut self, now: f32, wide: f32, tall: f32) {
        if self.still {
            return;
        }
        let (w, h) = (self.size[0].go(now, wide), self.size[1].go(now, tall));
        if w || h {
            self.keep_busy(now + GLIDE);
        }
    }

    /// Paper squares fly.
    pub fn party(&mut self, now: f32) {
        if !self.still {
            self.party = now;
            self.keep_busy(now + PARTY);
        }
    }

    /// A pixel flies from here to there.
    pub fn toss(&mut self, now: f32, from: Area, to: Area) {
        if !self.still {
            self.toss = Some((now, from, to));
            self.keep_busy(now + TOSS);
        }
    }

    fn clip_of(area: Area, kind: Kind) -> Option<Area> {
        (kind != Kind::Star).then_some(area)
    }

    /// The edge of what they may fill.
    fn clip(&self, now: f32) -> Option<Area> {
        let to = Self::clip_of(self.area, self.kind);
        let t = ease((now - self.moved) / MOVE);
        if t >= 1.0 || self.still || (self.from_clip.is_none() && to.is_none()) {
            return to;
        }
        // Also from the star to a screen and back: it opens around the star and closes on it.
        Some(self.from_area.mix(self.area, t))
    }

    /// The frame of the little screen around them.
    pub fn frame_area(&self, now: f32) -> Area {
        self.clip(now).unwrap_or(self.area)
    }

    /// The middle of the picture, and how large a pixel is.
    fn home(&self, area: Area, kind: Kind) -> (f32, f32, f32) {
        let pitch = match kind {
            Kind::Star | Kind::Dark => area.w / self.cols as f32,
            // The laptop looks at a part of the star, the phone has a pixel for every place.
            _ if self.cols == SIDE => (area.w / 11.0).max(area.h / 9.0),
            _ => (area.w / self.cols as f32).max(area.h / self.rows as f32),
        };
        (area.x + area.w / 2.0, area.y + area.h / 2.0, pitch)
    }

    fn middle(&self, now: f32) -> (f32, f32, f32) {
        let (from, to) = (self.from_face, self.home(self.area, self.kind));
        let t = if self.still { 1.0 } else { ease((now - self.moved) / MOVE) };
        (mix(from.0, to.0, t), mix(from.1, to.1, t), mix(from.2, to.2, t))
    }

    /// Where a pixel is once everything has moved.
    fn end(&self, area: Area, kind: Kind, at: usize) -> Spot {
        let (x, y, pitch) = self.home(area, kind);
        let (light, full) = match kind {
            Kind::Star => (if self.cells[at].star.is_some() { 1.0 } else { 0.0 }, 0.0),
            Kind::Dark => (0.0, 0.0),
            Kind::Screen => (1.0, 1.0),
            Kind::Dim => (0.3, 1.0),
        };
        Spot {
            x: x + ((at % self.cols) as f32 + 0.5 - self.cols as f32 / 2.0) * pitch,
            y: y + ((at / self.cols) as f32 + 0.5 - self.rows as f32 / 2.0) * pitch,
            size: pitch,
            light,
            full,
        }
    }

    fn spot(&self, at: usize, now: f32) -> Spot {
        let end = self.end(self.area, self.kind, at);
        if self.still {
            return end;
        }
        if let Some(began) = self.show {
            let t = (now - began - 0.1 - FILL * self.cells[at].turn) / POP;
            return Spot { size: end.size * springy(t).max(0.0), light: if t > 0.0 { end.light } else { 0.0 }, ..end };
        }
        // The middle of the star goes first. A screen stays whole.
        let (col, row) = ((at % self.cols) as f32 - 5.5, (at / self.cols) as f32 - 5.0);
        let wait = if self.from_clip.is_none() { STAGGER * (col.hypot(row) / 8.0).min(1.0) } else { 0.0 };
        let t = (now - self.moved - wait) / MOVE;
        if t >= 1.3 {
            return end;
        }
        let from = self.from[at];
        let (by, lit) = (ease(t), smooth((now - self.moved - wait - 0.2 * chance(at, 2)) / MOVE));
        Spot {
            x: mix(from.x, end.x, by),
            y: mix(from.y, end.y, by),
            size: mix(from.size, end.size, by),
            light: mix(from.light, end.light, lit),
            full: mix(from.full, end.full, by),
        }
    }

    /// How high it floats, as a share of its height.
    fn floating(&self, now: f32) -> f32 {
        self.floats.now(now).max(0.0) * (0.1 + 0.022 * (now * 2.3).sin())
    }

    fn pose(&self, now: f32) -> Pose {
        match self.act {
            Some((act, began)) if !self.still && now < began + act.lasts() => act.pose(now - began),
            _ => Pose::default(),
        }
    }

    /// The same edges in the body as it stands right now. `is` says how much of it is the star:
    /// a picture on a screen only bounces a little.
    fn bent(&self, now: f32, area: Area, is: f32) -> Area {
        let (x, y, pitch) = self.middle(now);
        let (w, h) = (pitch * self.cols as f32, pitch * SIDE as f32);
        let pose = self.pose(now);
        let wide = mix(1.0, self.size[0].now(now) * (1.0 - 0.7 * pose.taller), is);
        let tall = mix(1.0, self.size[1].now(now) * (1.0 + pose.taller), is);
        let ground = y + h * 0.44;
        let lift = (pose.lift + self.floating(now)) * h * is;
        let row = ground - (area.y + area.h / 2.0);
        let shift = (pose.dx * w + pose.lean * row) * is;
        let across = |at: f32| x + (at - x) * wide + shift;
        let down = |at: f32| ground - (ground - at) * tall - lift;
        let (left, top) = (across(area.x), down(area.y));
        Area { x: left, y: top, w: across(area.x + area.w) - left, h: down(area.y + area.h) - top }
    }

    /// The parts of the face with the eyes as they are now.
    fn parts(&self, now: f32) -> Vec<Part> {
        let awake = self.show.map_or(0.0, |began| began + AWAKE);
        if now < awake || self.spot(0, now).light.max(self.spot(5 * self.cols + 5, now).light) < 0.28 {
            return Vec::new();
        }
        let (mut mood, since, until) = self.mood;
        if now < since || now >= until {
            mood = if self.kind == Kind::Dim { Mood::Sleepy } else if self.filled.is_some() { Mood::Hush } else { Mood::Smile };
        }
        let (eyes, mouth) = face(mood);
        // A blink on the way to another face, and as it wakes up.
        let shut = |at: f32| !self.still && (at..at + BLINK).contains(&now);
        let blinks = shut(self.blink) || shut(since) || shut(until) || (self.show.is_some() && shut(awake));
        let drop = if mood == Mood::Cool && !self.still { -5.0 * (1.0 - springy((now - since - BLINK) / 0.3)) } else { 0.0 };
        let eyes = if blinks { SHUT } else { eyes };
        eyes.iter().map(|&(x, y, w, h, c)| (x, y + drop, w, h, c)).chain(mouth.iter().copied()).collect()
    }

    /// Every rectangle as it is at `now`, and its colour: always as many, and those that are not
    /// there have no size. The paper, the pixels, the face, and what
    /// flies over to another device.
    pub fn frame(&self, now: f32) -> Vec<(Area, Rgb)> {
        let clip = self.clip(now);
        let cut = |area: Area| clip.map_or(area, |clip| area.cut(clip));
        let (x, y, pitch) = self.middle(now);
        let none = (Area::default(), PAGE);
        let mut all = Vec::with_capacity(self.cells.len() + PARTS + PAPERS + 1);

        let star = self.spot(5 * self.cols + 5, now);

        // The paper comes from behind it.
        let t = now - self.party;
        for at in 0..PAPERS {
            let life = PARTY * (0.7 + 0.3 * chance(at, 11));
            all.push(if (0.0..life).contains(&t) {
                let way = (chance(at, 12) - 0.5) * 2.6;
                let speed = pitch * (22.0 + 20.0 * chance(at, 13));
                let size = pitch * (0.5 + 0.5 * chance(at, 14)) * (1.0 - smooth((t / life - 0.7) / 0.3));
                let (px, py) = (x + way.sin() * speed * t * 0.8, y - way.cos() * speed * t + pitch * 27.0 * t * t);
                let turn = (t * (5.0 + 6.0 * chance(at, 15))).cos().abs().max(0.2);
                let color = [[255.0, 105.0, 186.0], [254.0, 45.0, 76.0], [250.0, 130.0, 50.0], [95.0, 180.0, 230.0], [115.0, 218.0, 74.0]][at % 5];
                (Area { x: px - size / 2.0, y: py - size * turn / 2.0, w: size, h: size * turn }, color)
            } else { none });
        }

        for (at, cell) in self.cells.iter().enumerate() {
            let spot = self.spot(at, now);
            if spot.light < 0.02 || spot.size <= 0.0 {
                all.push(none);
                continue;
            }
            let mut color = blend(cell.star.unwrap_or(cell.full), cell.full, spot.full);
            if let Some(began) = self.show {
                // Bright as it lights up.
                color = blend(color, PAGE, 0.55 * (1.0 - smooth((now - began - 0.1 - FILL * cell.turn) / 0.4)));
            }
            color = blend(UNLIT, color, self.lit(at, now));
            if let Some((began, x, y)) = self.ripple {
                color = blend(color, PAGE, 0.5 * bump((now - began - (spot.x - x).hypot(spot.y - y) / 620.0) / 0.42));
            }
            let area = Area { x: spot.x - spot.size / 2.0, y: spot.y - spot.size / 2.0, w: spot.size, h: spot.size };
            all.push((cut(self.bent(now, area, 1.0 - spot.full)), blend(PAGE, color, spot.light.min(1.0))));
        }

        // The face moves a little more than the body, which makes it round.
        let pose = self.pose(now);
        let (gx, gy) = (self.gaze[0].now(now) + pose.lean * 5.0, self.gaze[1].now(now) - pose.lift * 0.8);
        let bob = -(pose.lift * 2.2) * star.full;
        let parts = self.parts(now);
        for at in 0..PARTS {
            all.push(parts.get(at).map_or(none, |&(px, py, w, h, color)| {
                let area = Area { x: x + (px + gx - 6.0) * pitch, y: y + (py + gy + bob - 6.0) * pitch, w: w * pitch, h: h * pitch };
                let light = star.light.min(1.0);
                (cut(self.bent(now, area, 1.0 - star.full)), if light < 0.9 { blend(blend(PAGE, self.cells[at].full, light), color, 0.5) } else { color })
            }));
        }

        all.push(match self.toss {
            Some((began, from, to)) if (0.0..TOSS).contains(&(now - began)) => {
                let t = (now - began) / TOSS;
                let mut area = from.mix(to, t);
                area.y -= 4.0 * t * (1.0 - t) * from.w * 2.6;
                (area, [255.0, 88.0, 150.0])
            }
            _ => none,
        });
        all
    }
}

/// The picture of the logo, one pixel per square.
pub fn star() -> Vec<u8> {
    let logo = include_bytes!("../../../assets/brand/slipstream-star-12.png");
    image::load_from_memory(logo).map(|logo| logo.into_rgba8().into_raw()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_fills_up_as_something_comes_in() {
        let mut pixels = there();
        let logo = logo(&pixels);
        let lit = |pixels: &Pixels, now: f32| {
            logo.iter().filter(|&&at| pixels.frame(now)[PAPERS + at].1 != UNLIT).count()
        };
        pixels.fill(10.0, Some(0.0));
        assert_eq!(lit(&pixels, 11.0), 0);
        pixels.fill(11.0, Some(0.5));
        let half = lit(&pixels, 12.0);
        assert!((logo.len() * 4 / 10..=logo.len() * 6 / 10).contains(&half), "{half} of {}", logo.len());
        pixels.fill(12.0, Some(1.0));
        assert_eq!(lit(&pixels, 13.0), logo.len());
        pixels.fill(13.0, None);
        assert_eq!(pixels.frame(14.0), there().frame(14.0));
    }

    const HOME: Area = Area { x: 100.0, y: 120.0, w: 240.0, h: 240.0 };
    const GLASS: Area = Area { x: 50.0, y: 50.0, w: 360.0, h: 220.0 };

    /// The pixels themselves, without the face and the paper.
    fn body(pixels: &Pixels, now: f32) -> Vec<Area> {
        pixels.frame(now)[PAPERS..][..pixels.cells.len()].iter().map(|(area, _)| *area).collect()
    }

    fn lit(pixels: &Pixels, now: f32) -> Vec<usize> {
        body(pixels, now).iter().enumerate().filter(|(_, area)| area.w > 0.0).map(|(at, _)| at).collect()
    }

    fn logo(pixels: &Pixels) -> Vec<usize> {
        (0..pixels.cells.len()).filter(|&at| pixels.cells[at].star.is_some()).collect()
    }

    fn there() -> Pixels {
        let mut pixels = Pixels::new(&star(), false);
        pixels.light_up(0.0, HOME);
        pixels.finish(0.0);
        pixels
    }

    #[test]
    fn it_lights_up_one_pixel_after_the_other_and_wakes_up() {
        let mut pixels = Pixels::new(&star(), false);
        let over = pixels.light_up(0.0, HOME);
        assert!(lit(&pixels, 0.0).is_empty(), "it begins with a plain page");
        let all = logo(&pixels);
        let mut before = 0;
        for step in 1..200 {
            let now = lit(&pixels, step as f32 * over / 200.0);
            assert!(now.len() >= before && now.len() <= before + 4, "a few at most at once: {before} to {}", now.len());
            assert!(now.iter().all(|at| all.contains(at)), "only the star lights up");
            before = now.len();
        }
        assert_eq!(before, all.len());
        assert!(pixels.parts(AWAKE - 0.05).is_empty() && !pixels.parts(over).is_empty(), "the face comes last");
        let first = body(&pixels, over + 1.0).into_iter().find(|area| area.w > 0.0).unwrap();
        assert!((first.w - 20.0).abs() < 0.01 && (first.h - 20.0).abs() < 0.01);
        assert!(pixels.busy(1.0) && !pixels.busy(over + 1.0));
    }

    #[test]
    fn a_click_ends_it_and_motion_can_be_off() {
        let mut pixels = Pixels::new(&star(), false);
        pixels.light_up(0.0, HOME);
        pixels.finish(0.4);
        assert_eq!(lit(&pixels, 0.4), logo(&pixels));

        let mut still = Pixels::new(&star(), true);
        assert_eq!(still.light_up(0.0, HOME), 0.0);
        assert_eq!(lit(&still, 0.0), logo(&still));
        let before = still.frame(0.0);
        still.act(0.0, Act::Cheer);
        still.party(0.0);
        assert!(still.frame(0.3) == before && !still.busy(0.0));
        still.place(0.0, GLASS, Kind::Screen);
        let covered: f32 = body(&still, 0.0).iter().map(|area| area.w * area.h).sum();
        assert!((covered / (GLASS.w * GLASS.h) - 1.0).abs() < 0.001, "the whole screen is lit: {covered}");
    }

    #[test]
    fn a_phone_is_lit_from_edge_to_edge_with_the_whole_face_on_it() {
        let screen = Area { x: 10.0, y: 10.0, w: 72.0, h: 150.0 };
        let mut phone = Pixels::phone(&star(), true);
        phone.place(0.0, screen, Kind::Screen);
        let covered: f32 = body(&phone, 0.0).iter().map(|area| area.w * area.h).sum();
        assert!((covered / (screen.w * screen.h) - 1.0).abs() < 0.001, "{covered}");
        let (_, _, pitch) = phone.middle(0.0);
        assert!(!phone.parts(0.0).is_empty());
        for (x, _, w, _, _) in phone.parts(0.0) {
            let (left, right) = ((x - 6.0) * pitch, (x + w - 6.0) * pitch);
            assert!(left > -screen.w / 2.0 + pitch && right < screen.w / 2.0 - pitch);
        }
    }

    #[test]
    fn a_phone_goes_out_where_it_is_and_shows_no_face_in_the_dark() {
        let mut phone = Pixels::phone(&star(), false);
        phone.place(0.0, HOME, Kind::Dark);
        assert!(phone.parts(1.0).is_empty());
        phone.place_after(2.0, 0.4, GLASS, Kind::Screen);
        assert!(phone.parts(2.1).is_empty() && !phone.parts(4.0).is_empty());
        phone.place(5.0, HOME, Kind::Dark);
        for area in body(&phone, 5.2).into_iter().filter(|area| area.w > 0.0) {
            assert!(area.x >= GLASS.x - 0.01 && area.x + area.w <= GLASS.x + GLASS.w + 0.01);
        }
        assert!(phone.parts(6.5).is_empty());
    }

    #[test]
    fn it_goes_on_from_where_it_is_and_stays_inside_its_screen() {
        let mut pixels = there();
        pixels.place(5.0, GLASS, Kind::Screen);
        let spots = |pixels: &Pixels, now: f32| (0..pixels.cells.len()).map(|at| pixels.spot(at, now)).collect::<Vec<_>>();
        let midway = spots(&pixels, 5.3);
        pixels.place(5.3, HOME, Kind::Star);
        for (before, after) in midway.iter().zip(spots(&pixels, 5.3)) {
            assert!((before.x - after.x).abs() < 0.01 && (before.size - after.size).abs() < 0.01, "a jump");
        }
        assert_eq!(lit(&pixels, 9.0), logo(&pixels));
        pixels.place(9.0, GLASS, Kind::Screen);
        for area in body(&pixels, 12.0).into_iter().filter(|area| area.w > 0.0) {
            assert!(area.x >= 50.0 && area.y >= 50.0 && area.x + area.w <= 410.01 && area.y + area.h <= 270.01);
        }
        assert_eq!(pixels.frame_area(12.0), GLASS);
    }

    #[test]
    fn whatever_it_does_it_ends_where_it_began() {
        for act in [Act::Hop(0.3), Act::Side(1.0), Act::Duck, Act::Cheer, Act::Wiggle, Act::Land] {
            let mut pixels = there();
            let before = body(&pixels, 1.0);
            pixels.act(1.0, act);
            let mut last = before.clone();
            let mut moved = false;
            for step in 1..=(act.lasts() * 120.0) as usize {
                let now = body(&pixels, 1.0 + step as f32 / 120.0);
                let far = now.iter().zip(&last).map(|(a, b)| (a.x - b.x).abs().max((a.y - b.y).abs())).fold(0.0, f32::max);
                assert!(far < 18.0, "{act:?} jumps by {far}");
                moved |= far > 0.5;
                last = now;
            }
            assert!(moved, "{act:?}");
            for (a, b) in body(&pixels, 1.01 + act.lasts()).iter().zip(&before) {
                assert!((a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01, "{act:?}");
            }
        }
    }

    #[test]
    fn neighbours_leave_no_seam_at_any_scale() {
        let mut pixels = Pixels::new(&star(), true);
        pixels.place(0.0, GLASS, Kind::Screen);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let row: Vec<_> = body(&pixels, 0.0).into_iter().skip(4 * SIDE).take(SIDE).map(|area| area.snapped(scale)).collect();
            for pair in row.windows(2).filter(|pair| pair[0].w > 0.0 && pair[1].w > 0.0) {
                assert!((pair[1].x - pair[0].x - pair[0].w).abs() < 0.001, "{scale}: {pair:?}");
            }
        }
    }
}
