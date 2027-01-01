//! The pixels of the star as a small flock: they fly in, perch as the star, and carry the
//! pictures of the first setup. Only numbers here; `welcome.rs` shows them.
//!
//! Positions are in logical pixels, `x` from the middle of the window and `y` from its top.
//! Everything is a function of the time handed in, so a late frame skips ahead instead of
//! slowing the flight down.

/// Squares on each side of the star.
pub const CELLS: usize = 12;
/// What is not part of the star: cards, devices, confetti.
const EXTRAS: usize = 88;
/// Lie under the eyes, so that closed eyes show the star and not a hole.
const LIDS: usize = 4;

const PAPER: [u8; 3] = [0xf3, 0xf1, 0xee];
const INK: [f32; 3] = [27.0, 27.0, 31.0];
/// The colours of the star: pink, red, orange, blue.
const HUES: [[f32; 3]; 4] = [[246.0, 128.0, 190.0], [254.0, 62.0, 84.0], [251.0, 128.0, 52.0], [104.0, 184.0, 232.0]];

/// A square: its middle, its size and its colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 3],
}

impl Look {
    fn square(x: f32, y: f32, size: f32, color: [f32; 3]) -> Self {
        Self { x, y, w: size, h: size, color }
    }

    /// Left, top, width and height on whole device pixels, so that neighbours leave no seam.
    pub fn snapped(&self, scale: f32) -> [f32; 4] {
        let edge = |at: f32| (at * scale).round();
        let (left, top) = (edge(self.x - self.w / 2.0), edge(self.y - self.h / 2.0));
        let (right, bottom) = (edge(self.x + self.w / 2.0), edge(self.y + self.h / 2.0));
        [left / scale, top / scale, (right - left) / scale, (bottom - top) / scale]
    }
}

/// What the squares beside the star show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scene {
    #[default]
    Alone,
    /// Four cards in the shelf the star stands on; empty when nothing is kept.
    Cards { kept: bool },
    /// A computer to the left and a phone to the right.
    Devices,
}

#[derive(Clone, Copy)]
struct Flight {
    from: Look,
    to: Look,
    /// The bends of the way, as in a cubic curve.
    bends: [(f32, f32); 2],
    start: f32,
    time: f32,
    /// Beats its wings on the way; the number keeps the beats apart.
    wings: Option<f32>,
}

impl Flight {
    fn resting(at: Look) -> Self {
        Self { from: at, to: at, bends: [(at.x, at.y); 2], start: 0.0, time: 0.0, wings: None }
    }

    fn end(&self) -> f32 {
        self.start + self.time
    }

    fn at(&self, now: f32) -> Look {
        if self.time <= 0.0 || now >= self.end() {
            return self.to;
        }
        let t = ((now - self.start) / self.time).clamp(0.0, 1.0);
        let e = if self.wings.is_some() { ease_both(t) } else { ease_out(t) };
        let curve = |a: f32, b: f32, c: f32, d: f32| {
            let r = 1.0 - e;
            r * r * r * a + 3.0 * r * r * e * b + 3.0 * r * e * e * c + e * e * e * d
        };
        let mix = |a: f32, b: f32, by: f32| a + (b - a) * by;
        // A square gets its final size only when it is nearly there.
        let size = if self.wings.is_some() { e * e * e } else { e };
        let (mut w, mut h) = (mix(self.from.w, self.to.w, size), mix(self.from.h, self.to.h, size));
        if let Some(phase) = self.wings {
            let air = (std::f32::consts::PI * t).sin().min(0.6) / 0.6;
            let beat = (phase + now * 21.0).sin().abs();
            h *= 1.0 - 0.62 * air * beat;
            w *= 1.0 + 0.5 * air * beat;
        }
        Look {
            x: curve(self.from.x, self.bends[0].0, self.bends[1].0, self.to.x),
            y: curve(self.from.y, self.bends[0].1, self.bends[1].1, self.to.y),
            w,
            h,
            color: std::array::from_fn(|i| mix(self.from.color[i], self.to.color[i], e)),
        }
    }
}

fn ease_both(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (2.0 - 2.0 * t).powi(3) / 2.0 }
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

struct Cell {
    col: usize,
    row: usize,
    color: [f32; 3],
    /// Left or right half of an eye.
    eye: Option<bool>,
}

pub struct Flock {
    star: Vec<Cell>,
    flights: Vec<Flight>,
    /// Where the star stands: the middle of its feet.
    foot: (f32, f32),
    cell: f32,
    scene: Scene,
    hop: Option<f32>,
    /// Closed until then.
    eyes_open: f32,
    blink: f32,
    look_right: bool,
    busy_until: f32,
    /// The first flight is over then.
    arriving: f32,
    still: bool,
    seed: u32,
}

const HOP: f32 = 0.46;
const BLINK: f32 = 0.17;

impl Flock {
    /// `star` is the picture of the logo: 12 x 12 RGBA pixels. `still` shows every end at once.
    pub fn new(star: &[u8], still: bool) -> Self {
        let mut cells = Vec::new();
        for (at, pixel) in star.chunks_exact(4).enumerate().take(CELLS * CELLS) {
            let (col, row) = (at % CELLS, at / CELLS);
            if pixel[3] == 0 {
                continue;
            }
            let over = f32::from(pixel[3]) / 255.0;
            let color = std::array::from_fn(|i| f32::from(pixel[i]) * over + f32::from(PAPER[i]) * (1.0 - over));
            let eye = (row == 5).then_some(col).and_then(|col| match col {
                4 | 7 => Some(false),
                5 | 8 => Some(true),
                _ => None,
            });
            cells.push(Cell { col, row, color, eye });
        }
        // Under each half of an eye, the colour between its neighbours.
        let color_at = |cells: &[Cell], col: usize| {
            cells.iter().find(|c| c.row == 5 && c.col == col).map_or(INK, |c| c.color)
        };
        let lids: Vec<Cell> = [(4, 3, 6), (5, 3, 6), (7, 6, 9), (8, 6, 9)]
            .map(|(col, left, right)| {
                let (a, b) = (color_at(&cells, left), color_at(&cells, right));
                Cell { col, row: 5, color: std::array::from_fn(|i| (a[i] + b[i]) / 2.0), eye: None }
            })
            .into();
        debug_assert_eq!(lids.len(), LIDS);
        let star: Vec<Cell> = lids.into_iter().chain(cells).collect();
        let hidden = Look::square(0.0, -60.0, 0.0, INK);
        Self {
            flights: vec![Flight::resting(hidden); star.len() + EXTRAS],
            star,
            foot: (0.0, 0.0),
            cell: 0.0,
            scene: Scene::Alone,
            hop: None,
            eyes_open: 0.0,
            blink: f32::NEG_INFINITY,
            look_right: false,
            busy_until: 0.0,
            arriving: f32::NEG_INFINITY,
            still,
            seed: 0x5eed,
        }
    }

    fn chance(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed % 10_000) as f32 / 10_000.0
    }

    /// Whether a later frame looks different from this one.
    pub fn busy(&self, now: f32) -> bool {
        !self.still && now < self.busy_until
    }

    fn home(&self, cell: &Cell) -> Look {
        Look::square(
            self.foot.0 + (cell.col as f32 + 0.5 - CELLS as f32 / 2.0) * self.cell,
            self.foot.1 - (CELLS as f32 - cell.row as f32 - 0.5) * self.cell,
            self.cell,
            cell.color,
        )
    }

    fn send(&mut self, at: usize, mut flight: Flight) {
        if self.still {
            flight = Flight::resting(flight.to);
        }
        self.busy_until = self.busy_until.max(flight.end() + 0.05);
        self.flights[at] = flight;
    }

    /// The very first picture: the flock sweeps through the window and settles as the star, feet
    /// first. Returns when the last one has landed.
    pub fn fly_in(&mut self, now: f32, window: (f32, f32), foot: (f32, f32), cell: f32) -> f32 {
        let (width, height) = window;
        (self.foot, self.cell, self.scene) = (foot, cell, Scene::Alone);
        let mut landed = now;
        for at in 0..self.flights.len() {
            let wild = [self.chance(), self.chance(), self.chance(), self.chance(), self.chance()];
            let off = |by: f32, far: f32| (by - 0.5) * 2.0 * far;
            let extra = at >= self.star.len();
            let to = if extra {
                // These fly on, out at the top.
                let hue = HUES[at % HUES.len()];
                Look::square(off(wild[2], width), -80.0 - wild[3] * 60.0, 7.0, hue)
            } else {
                self.home(&self.star[at])
            };
            let small = 5.0 + 3.0 * wild[4];
            let from = Look::square(-width / 2.0 - 30.0 - 150.0 * wild[0], height * 0.86 + off(wild[1], 70.0), small, to.color);
            let bends = [
                (width * 0.62 + off(wild[2], 60.0), height * 0.84 + off(wild[3], 90.0)),
                (width * 0.34 + off(wild[1], 70.0), -height * 0.22 + off(wild[0], 60.0)),
            ];
            let row = if extra { CELLS } else { self.star[at].row };
            let wait = (CELLS - row) as f32 / CELLS as f32 * 0.62 + wild[4] * 0.3;
            let flight = Flight { from, to, bends, start: now + wait, time: 1.75 + 0.2 * wild[3], wings: Some(wild[0] * 6.0) };
            if !extra {
                landed = landed.max(flight.end());
            }
            self.send(at, flight);
        }
        if self.still {
            self.eyes_open = now;
            return now;
        }
        self.eyes_open = landed + 0.16;
        self.arriving = landed;
        self.busy_until = self.eyes_open + 0.2;
        landed
    }

    /// Everybody is where they belong, at once.
    pub fn land(&mut self, now: f32) {
        for flight in &mut self.flights {
            *flight = Flight::resting(flight.to);
        }
        self.eyes_open = now;
        self.arriving = now;
        self.busy_until = now + 0.1;
    }

    /// The star stands at `foot` from now on, with squares of `cell`, and `scene` around it.
    pub fn perch(&mut self, now: f32, foot: (f32, f32), cell: f32, scene: Scene) {
        let moved = (foot.0 - self.foot.0, foot.1 - self.foot.1);
        let far = moved.0.hypot(moved.1);
        let resized = (cell - self.cell).abs() > 0.01;
        if far > 0.2 || resized {
            let before = self.cell;
            (self.foot, self.cell) = (foot, cell);
            for at in 0..self.star.len() {
                let (from, to) = (self.flights[at].at(now), self.home(&self.star[at]));
                let wild = self.chance();
                let on_the_way = self.flights[at];
                let flight = if now < on_the_way.end() && (now < self.arriving || (far < 60.0 && !resized)) {
                    // The perch moved a little before they got there: only the end of the way is new.
                    Flight { to, ..on_the_way }
                } else if resized && before > 0.0 {
                    // Takes off as a flock and settles again, feet first.
                    let row = self.star[at].row as f32 / CELLS as f32;
                    let lift = 46.0 + 70.0 * wild;
                    let side = (wild - 0.5) * 120.0;
                    Flight {
                        from,
                        to,
                        bends: [(from.x + side, from.y - lift), (to.x + side, to.y - lift)],
                        start: now + (1.0 - row) * 0.12 + wild * 0.1,
                        time: 0.56,
                        wings: Some(wild * 6.0),
                    }
                } else {
                    // One leap, or a short step beside a shelf that changes its size.
                    let lift = if far > 60.0 { 54.0 } else { 0.0 };
                    Flight {
                        from,
                        to,
                        bends: [(from.x + (to.x - from.x) * 0.3, from.y - lift), (from.x + (to.x - from.x) * 0.7, to.y - lift)],
                        start: now,
                        time: if far > 60.0 { 0.46 } else { 0.2 },
                        wings: None,
                    }
                };
                self.send(at, flight);
            }
        }
        if far > 0.2 || resized || scene != self.scene {
            let before = std::mem::replace(&mut self.scene, scene);
            self.set_scene(now, before);
        }
    }

    fn set_scene(&mut self, now: f32, before: Scene) {
        let first = self.star.len();
        for extra in 0..EXTRAS {
            let (from, to) = (self.flights[first + extra].at(now), self.extra(extra));
            let wild = self.chance();
            let shown = to.w > 0.0;
            let flight = match self.scene {
                // Away, without crossing the page.
                Scene::Alone => Flight { from, to: Look { w: 0.0, h: 0.0, ..from }, bends: [(from.x, from.y); 2], start: now, time: 0.18, wings: None },
                Scene::Cards { kept } => {
                    let card = (extra / 16) as f32;
                    let from = if before == (Scene::Cards { kept: !kept }) { from } else { Look { w: 0.0, h: 0.0, ..self.beside(extra) } };
                    let wait = if kept { 0.1 + card * 0.09 } else { (3.0 - card).max(0.0) * 0.05 };
                    Flight {
                        from,
                        to,
                        bends: [(from.x + (to.x - from.x) * 0.3, from.y - 70.0), (from.x + (to.x - from.x) * 0.8, to.y - 90.0)],
                        start: now + wait + 0.05 * wild,
                        time: 0.5,
                        wings: Some(wild * 6.0),
                    }
                }
                Scene::Devices => {
                    let from = if shown && from.w < 0.5 { Look { x: self.foot.0, y: self.foot.1 - 40.0, w: 4.0, h: 4.0, ..to } } else { from };
                    let lift = 30.0 + 80.0 * wild;
                    Flight { from, to, bends: [(from.x, from.y - lift), (to.x, to.y - lift)], start: now + 0.22 * wild, time: 0.55, wings: Some(wild * 6.0) }
                }
            };
            self.send(first + extra, flight);
        }
    }

    /// Where a square of a card waits while nothing is kept: outside, to the left.
    fn beside(&self, extra: usize) -> Look {
        let hue = HUES[extra / 16 % HUES.len()];
        Look::square(self.foot.0 - 260.0 - (extra % 7) as f32 * 9.0, self.foot.1 - 10.0 + (extra % 5) as f32 * 12.0, 6.0, hue)
    }

    /// Where an extra square belongs in the scene.
    fn extra(&self, extra: usize) -> Look {
        let (x, y) = self.foot;
        let hidden = Look::square(x, y - 30.0, 0.0, INK);
        match self.scene {
            Scene::Alone => hidden,
            Scene::Cards { .. } if extra >= 64 => hidden,
            Scene::Cards { kept: false } => Look { w: 0.0, h: 0.0, ..self.beside(extra) },
            Scene::Cards { kept: true } => {
                let (card, col, row) = (extra / 16, extra % 4, extra % 16 / 4);
                // Like the star itself: every square a little different.
                let pale = ((col * 7 + row * 5 + card * 3) % 6) as f32 * 0.055;
                let hue = HUES[card].map(|c| c + (255.0 - c) * pale);
                Look::square(x - 98.0 + card as f32 * 52.0 + (col as f32 + 0.5) * 10.0, y + 12.0 + (row as f32 + 0.5) * 10.0, 10.0, hue)
            }
            Scene::Devices => match outline(extra) {
                Some((left, up)) => Look::square(x + left, y - up, DEVICE_CELL, INK),
                None => Look { color: HUES[extra % HUES.len()], ..hidden },
            },
        }
    }

    /// Something goes from one device to the other.
    pub fn exchange(&mut self, now: f32, to_phone: bool) {
        if self.still || self.scene != Scene::Devices {
            return;
        }
        let (computer, phone) = ((self.foot.0 + COMPUTER, self.foot.1 - 42.0), (self.foot.0 + PHONE, self.foot.1 - 40.0));
        let (a, b) = if to_phone { (computer, phone) } else { (phone, computer) };
        let top = self.foot.1 - CELLS as f32 * self.cell - 46.0;
        for (order, extra) in (0..EXTRAS).filter(|&extra| outline(extra).is_none()).enumerate() {
            let hue = HUES[order % HUES.len()];
            let (from, to) = (Look::square(a.0, a.1, 9.0, hue), Look::square(b.0, b.1, 0.0, hue));
            let start = now + order as f32 * 0.09;
            self.send(self.star.len() + extra, Flight { from: Look { w: 0.0, h: 0.0, ..from }, to: Look { w: 9.0, h: 9.0, ..to }, bends: [(a.0 + 20.0, top), (b.0 - 20.0, top)], start, time: 0.95, wings: Some(order as f32) });
        }
    }

    /// The little squares of `exchange` are gone once they arrived.
    fn arrived(&self, at: usize, now: f32) -> bool {
        at >= self.star.len()
            && self.scene == Scene::Devices
            && outline(at - self.star.len()).is_none()
            && !self.flights[at].time.eq(&0.0)
            && now >= self.flights[at].end()
    }

    /// Confetti out of the star.
    pub fn celebrate(&mut self, now: f32) {
        self.hop(now);
        if self.still || self.scene != Scene::Alone {
            return;
        }
        let middle = (self.foot.0, self.foot.1 - 6.0 * self.cell);
        for extra in 0..EXTRAS {
            let (turn, far, late, size) = (self.chance(), self.chance(), self.chance(), self.chance());
            let angle = std::f32::consts::PI * (1.0 + turn);
            let out = (angle.cos() * (90.0 + 150.0 * far), angle.sin() * (70.0 + 130.0 * far));
            let hue = HUES[extra % HUES.len()];
            let from = Look::square(middle.0, middle.1, 7.0 + 6.0 * size, hue);
            let to = Look::square(middle.0 + out.0 * 1.25, middle.1 + out.1 * 0.3 + 150.0, 0.0, hue);
            let flight = Flight { from, to, bends: [(middle.0 + out.0 * 0.9, middle.1 + out.1 * 1.5), (middle.0 + out.0 * 1.2, middle.1 + out.1 * 1.2)], start: now + 0.12 + late * 0.12, time: 1.0 + 0.5 * far, wings: None };
            self.send(self.star.len() + extra, flight);
        }
    }

    pub fn hop(&mut self, now: f32) {
        let settled = self.flights[..self.star.len()].iter().all(|f| now >= f.end());
        if !self.still && settled && self.hop.is_none_or(|start| now >= start + HOP) {
            self.hop = Some(now);
            self.busy_until = self.busy_until.max(now + HOP + 0.05);
        }
    }

    pub fn blink(&mut self, now: f32) {
        if !self.still {
            self.blink = now;
            self.busy_until = self.busy_until.max(now + BLINK + 0.05);
        }
    }

    /// Returns whether the eyes turned.
    pub fn look(&mut self, now: f32, right: bool) -> bool {
        let turned = self.look_right != right;
        self.look_right = right;
        if turned {
            self.busy_until = self.busy_until.max(now + 0.05);
        }
        turned
    }

    /// 1 open, close to 0 shut.
    fn lids(&self, now: f32) -> f32 {
        const SHUT: f32 = 0.18;
        if now < self.eyes_open {
            return SHUT;
        }
        let opening = if self.still { 1.0 } else { ((now - self.eyes_open) / 0.12).min(1.0) };
        let blink = ((now - self.blink) / BLINK * 2.0 - 1.0).abs().min(1.0);
        SHUT + (1.0 - SHUT) * opening.min(blink)
    }

    /// How far the body is off the ground, and how wide and high it is meanwhile.
    fn leap(&self, now: f32) -> (f32, f32, f32) {
        let Some(t) = self.hop.map(|start| (now - start) / HOP).filter(|t| (0.0..1.0).contains(t)) else {
            return (0.0, 1.0, 1.0);
        };
        let bump = |t: f32| (std::f32::consts::PI * t).sin();
        if t < 0.24 {
            let down = bump(t / 0.24);
            (0.0, 1.0 + 0.07 * down, 1.0 - 0.13 * down)
        } else if t < 0.8 {
            let up = (t - 0.24) / 0.56;
            (4.0 * up * (1.0 - up) * self.cell * 2.1, 0.98, 1.03)
        } else {
            let down = bump((t - 0.8) / 0.2);
            (0.0, 1.0 + 0.05 * down, 1.0 - 0.09 * down)
        }
    }

    /// Every square as it is at `now`, back to front.
    pub fn frame(&self, now: f32) -> Vec<Look> {
        let (lift, wide, high) = self.leap(now);
        let lids = self.lids(now);
        let ink = [10.0; 3];
        self.flights
            .iter()
            .enumerate()
            .map(|(at, flight)| {
                let mut look = flight.at(now);
                if self.arrived(at, now) {
                    (look.w, look.h) = (0.0, 0.0);
                }
                let Some(cell) = self.star.get(at) else { return look };
                look.x = self.foot.0 + (look.x - self.foot.0) * wide;
                look.y = self.foot.1 + (look.y - self.foot.1) * high - lift;
                look.w *= wide;
                look.h *= high;
                if let Some(right_half) = cell.eye {
                    look.h *= lids;
                    let dark = right_half == self.look_right || lids < 0.6;
                    look.color = if dark { ink } else { [255.0; 3] };
                }
                look
            })
            .collect()
    }
}

const DEVICE_CELL: f32 = 7.0;
/// The middle of the two devices, from the feet of the star.
const COMPUTER: f32 = -118.0;
const PHONE: f32 = 128.0;

/// The squares of the computer (50) and the phone (30), from the feet of the star to the right
/// and up. Nothing for the squares that travel between them.
fn outline(extra: usize) -> Option<(f32, f32)> {
    let frame = |at: usize, wide: usize, high: usize| {
        let side = high - 2;
        match at {
            _ if at < wide => (at, 0),
            _ if at < 2 * wide => (at - wide, high - 1),
            _ if at < 2 * wide + side => (0, at - 2 * wide + 1),
            _ => (wide - 1, at - 2 * wide - side + 1),
        }
    };
    let half = DEVICE_CELL / 2.0;
    let (col, row, left) = match extra {
        // The keyboard, a little wider than the screen.
        0..14 => (extra, 0, COMPUTER - 7.0 * DEVICE_CELL),
        14..50 => {
            let (col, row) = frame(extra - 14, 12, 8);
            (col, row + 1, COMPUTER - 6.0 * DEVICE_CELL)
        }
        50..80 => {
            let (col, row) = frame(extra - 50, 6, 11);
            (col, row, PHONE - 3.0 * DEVICE_CELL)
        }
        _ => return None,
    };
    Some((left + col as f32 * DEVICE_CELL + half, row as f32 * DEVICE_CELL + half))
}

/// The picture of the logo, one pixel per square.
pub fn star() -> Vec<u8> {
    let logo = include_bytes!("../../../assets/brand/slipstream-star-12.png");
    image::load_from_memory(logo).map(|logo| logo.into_rgba8().into_raw()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flock(still: bool) -> Flock {
        let mut flock = Flock::new(&star(), still);
        flock.fly_in(0.0, (460.0, 700.0), (0.0, 300.0), 15.0);
        flock
    }

    /// Wide and high, without the squares beside the star.
    fn body(flock: &Flock, now: f32) -> [f32; 4] {
        let squares = flock.frame(now);
        let star = &squares[..flock.star.len()];
        let least = |side: fn(&Look) -> f32| star.iter().map(side).fold(f32::INFINITY, f32::min);
        let most = |side: fn(&Look) -> f32| star.iter().map(side).fold(f32::NEG_INFINITY, f32::max);
        [least(|l| l.x - l.w / 2.0), least(|l| l.y - l.h / 2.0), most(|l| l.x + l.w / 2.0), most(|l| l.y + l.h / 2.0)]
    }

    #[test]
    fn the_flock_starts_outside_and_lands_as_the_star() {
        let mut flock = flock(false);
        assert!(flock.frame(0.0).iter().all(|look| look.x + look.w / 2.0 < -230.0), "nobody is seen before the flight");
        assert!(flock.busy(1.0) && !flock.busy(9.0));
        assert_eq!(body(&flock, 9.0), [-90.0, 120.0, 90.0, 300.0]);
        // The page is laid out again on the way.
        flock.perch(0.3, (0.0, 302.0), 15.0, Scene::Alone);
        assert!(body(&flock, 0.6)[0] < -240.0, "still coming");
        assert_eq!(body(&flock, 9.0), [-90.0, 122.0, 90.0, 302.0]);
        flock.perch(0.3, (0.0, 300.0), 15.0, Scene::Alone);
        // A click ends the flight.
        flock.land(1.0);
        assert_eq!(body(&flock, 1.0), [-90.0, 120.0, 90.0, 300.0]);
    }

    #[test]
    fn it_leaps_from_where_it_is_and_ends_exactly_on_its_perch() {
        let mut flock = flock(false);
        flock.perch(9.0, (100.0, 200.0), 3.0, Scene::Alone);
        let midway = body(&flock, 9.3);
        // Called away before it arrived.
        flock.perch(9.3, (-150.0, 420.0), 3.0, Scene::Alone);
        let again = body(&flock, 9.3);
        assert!(midway.iter().zip(again).all(|(a, b)| (a - b).abs() < 0.01), "no jump: {midway:?} {again:?}");
        assert_eq!(body(&flock, 12.0), [-168.0, 384.0, -132.0, 420.0]);
        assert!(!flock.busy(12.0));
    }

    #[test]
    fn without_motion_every_picture_is_there_at_once() {
        let mut flock = flock(true);
        assert_eq!(body(&flock, 0.0), [-90.0, 120.0, 90.0, 300.0]);
        flock.perch(0.0, (0.0, 200.0), 9.0, Scene::Cards { kept: true });
        let cards = |flock: &Flock| flock.frame(0.0)[flock.star.len()..].iter().filter(|look| look.w > 0.0).count();
        assert_eq!(cards(&flock), 64);
        flock.perch(0.0, (0.0, 200.0), 9.0, Scene::Cards { kept: false });
        assert_eq!(cards(&flock), 0);
        flock.perch(0.0, (0.0, 200.0), 9.0, Scene::Devices);
        assert_eq!(cards(&flock), 80);
        flock.hop(0.0);
        flock.celebrate(0.0);
        assert!(!flock.busy(0.0));
    }

    #[test]
    fn the_eyes_shut_and_follow() {
        let mut flock = flock(false);
        let eye = |flock: &Flock, now: f32, right_half: bool| {
            let at = flock.star.iter().position(|cell| cell.eye == Some(right_half)).unwrap();
            flock.frame(now)[at]
        };
        assert!(eye(&flock, 9.0, false).h > 14.0);
        flock.blink(9.0);
        assert!(eye(&flock, 9.0 + BLINK / 2.0, false).h < 4.0);
        assert!(eye(&flock, 9.5, false).h > 14.0);
        let (left, right) = (eye(&flock, 9.5, false).color, eye(&flock, 9.5, true).color);
        assert!(flock.look(9.5, true));
        assert_eq!((eye(&flock, 9.5, true).color, eye(&flock, 9.5, false).color), (left, right));
    }

    #[test]
    fn neighbours_leave_no_seam_at_any_scale() {
        let flock = flock(true);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut row: Vec<_> = flock.frame(0.0)[LIDS..flock.star.len()]
                .iter()
                .zip(&flock.star[LIDS..])
                .filter(|(_, cell)| cell.row == 6)
                .map(|(look, _)| look.snapped(scale))
                .collect();
            row.sort_by(|a, b| a[0].total_cmp(&b[0]));
            for pair in row.windows(2) {
                let gap = pair[1][0] - pair[0][0] - pair[0][2];
                assert!(gap.abs() < 0.001 || gap > 10.0, "{scale}: {gap}");
            }
        }
    }
}
