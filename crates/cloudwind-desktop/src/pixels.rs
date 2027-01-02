//! The 12 x 12 pixels of the star as a small display: they light up and go out all over, fizzle
//! away until the star is left, and later fill the little screens of the setup. Only numbers
//! here; `welcome.rs` shows them.
//!
//! Everything is a function of the time handed in (seconds), so a late frame skips ahead instead
//! of slowing down. Positions are logical pixels in the window.

pub const SIDE: usize = 12;
pub const CELLS: usize = SIDE * SIDE;

type Rgb = [f32; 3];
const PAGE: Rgb = [255.0; 3];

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge { Top, Bottom, Left, Right }

/// What the pixels show inside their area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The star, as large as the area.
    Star,
    /// The star so near that it fills the screen, with every pixel lit.
    Screen,
    /// Nearer still, and the eyes keep clear of this edge.
    Near(Edge),
    /// As `Screen`, but dimmed.
    Dim,
    /// All pixels are out.
    Dark,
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

/// Up and down again between 0 and 1.
fn bump(t: f32) -> f32 {
    if (0.0..1.0).contains(&t) { (std::f32::consts::PI * t).sin() } else { 0.0 }
}

/// A number between 0 and 1 that is always the same for the same pixel.
fn chance(at: usize, salt: u32) -> f32 {
    let mut n = (at as u32).wrapping_mul(0x9e37_79b1) ^ salt.wrapping_mul(0x85eb_ca6b);
    n = (n ^ (n >> 15)).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ (n >> 12)).wrapping_mul(0x297a_2d39);
    ((n ^ (n >> 15)) % 65_536) as f32 / 65_536.0
}

#[derive(Clone, Copy)]
struct Cell {
    /// Part of the star, in the colour it has on the page.
    star: Option<Rgb>,
    /// What it shows when every pixel is lit.
    full: Rgb,
    /// The left (`false`) or right half of an eye.
    eye: Option<bool>,
}

/// A pixel between two pictures: its middle, its size, how bright it is and how much it has of
/// the colour for a full screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Spot {
    x: f32,
    y: f32,
    size: f32,
    light: f32,
    full: f32,
}

const MOVE: f32 = 0.62;
const STAGGER: f32 = 0.16;
const BLINK: f32 = 0.17;
/// The light show: everything sparkles, then the pixels beside the star go out one by one.
const SPARKLE: f32 = 1.45;
const FIZZLE: f32 = 1.75;
pub const SHOW: f32 = SPARKLE + FIZZLE + 0.3;

pub struct Pixels {
    cells: Vec<Cell>,
    area: Area,
    kind: Kind,
    from: Vec<Spot>,
    /// The edge they had; none around the star.
    from_clip: Option<Area>,
    from_area: Area,
    moved: f32,
    /// When the light show began, until it is over.
    show: Option<f32>,
    ripple: Option<(f32, f32, f32)>,
    glitter: f32,
    blink: f32,
    look_right: bool,
    busy_until: f32,
    still: bool,
}

impl Pixels {
    /// `star` is the picture of the logo: 12 x 12 RGBA pixels. `still` shows every end at once.
    pub fn new(star: &[u8], still: bool) -> Self {
        let rgba = |at: usize| -> Option<(Rgb, f32)> {
            let pixel = star.get(at * 4..at * 4 + 4)?;
            (pixel[3] > 0).then(|| (std::array::from_fn(|i| f32::from(pixel[i])), f32::from(pixel[3]) / 255.0))
        };
        let eye = |at: usize| match (at / SIDE, at % SIDE) {
            (5, 4 | 7) => Some(false),
            (5, 5 | 8) => Some(true),
            _ => None,
        };
        // The colour of the nearest strong pixel, for those beside the star.
        let near = |at: usize| {
            let (col, row) = ((at % SIDE) as f32, (at / SIDE) as f32);
            (0..CELLS)
                .filter(|&other| eye(other).is_none() && rgba(other).is_some_and(|(_, alpha)| alpha > 0.5))
                .min_by(|&a, &b| {
                    let far = |o: usize| ((o % SIDE) as f32 - col).hypot((o / SIDE) as f32 - row);
                    far(a).total_cmp(&far(b))
                })
                .and_then(rgba)
                .map_or(PAGE, |(color, _)| color)
        };
        let cells = (0..CELLS)
            .map(|at| {
                let drawn = rgba(at);
                let pale = 0.08 + 0.3 * chance(at, 1);
                Cell {
                    star: drawn.map(|(color, alpha)| blend(PAGE, color, alpha)),
                    full: match drawn {
                        Some((color, alpha)) if alpha > 0.5 => blend(color, PAGE, (1.0 - alpha) * 0.5),
                        _ => blend(near(at), PAGE, pale),
                    },
                    eye: eye(at),
                }
            })
            .collect();
        Self {
            cells,
            area: Area::default(),
            kind: Kind::Dark,
            from: vec![Spot::default(); CELLS],
            from_clip: None,
            from_area: Area::default(),
            moved: f32::NEG_INFINITY,
            show: None,
            ripple: None,
            glitter: f32::NEG_INFINITY,
            blink: f32::NEG_INFINITY,
            look_right: false,
            busy_until: 0.0,
            still,
        }
    }

    /// Whether a later frame looks different from this one.
    pub fn busy(&self, now: f32) -> bool {
        !self.still && now < self.busy_until
    }

    fn keep_busy(&mut self, until: f32) {
        self.busy_until = self.busy_until.max(until + 0.05);
    }

    /// All pixels light up and go out, until only the star in `area` is left. Returns when.
    pub fn light_show(&mut self, now: f32, area: Area) -> f32 {
        (self.area, self.kind, self.moved) = (area, Kind::Star, f32::NEG_INFINITY);
        if self.still {
            return now;
        }
        self.show = Some(now);
        self.keep_busy(now + SHOW);
        now + SHOW
    }

    /// Ends the show: the star is there.
    pub fn finish(&mut self, now: f32) {
        if self.show.take().is_some() {
            self.keep_busy(now);
        }
    }

    /// Show `kind` in `area` from now on. An area that changes while they are on their way only
    /// moves the end of that way.
    pub fn place(&mut self, now: f32, area: Area, kind: Kind) {
        if area == self.area && kind == self.kind {
            return;
        }
        let sparkling = self.show.is_some_and(|began| now < began + SHOW);
        if kind == self.kind && (sparkling || now < self.moved + MOVE + STAGGER) {
            self.area = area;
            return;
        }
        // From what is on the page right now, without a jump.
        self.from = (0..CELLS).map(|at| self.spot(at, now)).collect();
        (self.from_clip, self.from_area) = (self.clip(now), self.frame_area(now));
        if self.kind == Kind::Dark && self.moved == f32::NEG_INFINITY {
            // For the first time: lights up where it is.
            self.from = (0..CELLS).map(|at| Spot { light: 0.0, ..Self::end(area, kind, at, false) }).collect();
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

    /// The pixels around the star light up once more.
    pub fn glitter(&mut self, now: f32) {
        if !self.still && self.kind == Kind::Star {
            self.glitter = now;
            self.keep_busy(now + 1.7);
        }
    }

    pub fn blink(&mut self, now: f32) {
        if !self.still {
            self.blink = now;
            self.keep_busy(now + BLINK);
        }
    }

    pub fn look(&mut self, now: f32, right: bool) {
        if self.look_right != right {
            self.look_right = right;
            self.keep_busy(now);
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

    /// Where a pixel is once everything has moved.
    fn end(area: Area, kind: Kind, at: usize, star: bool) -> Spot {
        let (col, row) = ((at % SIDE) as f32 + 0.5, (at / SIDE) as f32 + 0.5);
        let half = SIDE as f32 / 2.0;
        let cover = (area.w / 11.0).max(area.h / 9.0);
        let (pitch, light, full) = match kind {
            Kind::Star | Kind::Dark => (area.w / SIDE as f32, 0.0, 0.0),
            Kind::Screen => (cover, 1.0, 1.0),
            Kind::Near(_) => (cover * 1.2, 1.0, 1.0),
            Kind::Dim => (cover, 0.3, 1.0),
        };
        // The eyes are in the middle of a screen, or beside the shelf on it.
        let (across, down) = match kind {
            Kind::Near(Edge::Top) => (0.5, 0.79),
            Kind::Near(Edge::Bottom) => (0.5, 0.21),
            Kind::Near(Edge::Left) => (0.64, 0.5),
            Kind::Near(Edge::Right) => (0.36, 0.5),
            _ => (0.5, 0.5),
        };
        Spot {
            x: area.x + area.w * across + (col - half) * pitch,
            y: area.y + area.h * down + (row - if full > 0.0 { 5.5 } else { half }) * pitch,
            size: pitch,
            light: if kind == Kind::Star && star { 1.0 } else { light },
            full,
        }
    }

    fn spot(&self, at: usize, now: f32) -> Spot {
        let end = Self::end(self.area, self.kind, at, self.cells[at].star.is_some());
        if self.still {
            return end;
        }
        if let Some(began) = self.show {
            return self.sparkle(at, now - began, end);
        }
        // The middle of the star goes first. A screen stays whole.
        let (col, row) = ((at % SIDE) as f32 - 5.5, (at / SIDE) as f32 - 5.0);
        let wait = if self.from_clip.is_none() { STAGGER * (col.hypot(row) / 8.0).min(1.0) } else { 0.0 };
        let t = (now - self.moved - wait) / MOVE;
        if t >= 1.0 && self.glitter + 1.7 < now {
            return end;
        }
        let from = self.from[at];
        let (by, lit) = (ease(t), smooth((now - self.moved - wait - 0.2 * chance(at, 2)) / MOVE));
        let mut spot = Spot {
            x: mix(from.x, end.x, by),
            y: mix(from.y, end.y, by),
            size: mix(from.size, end.size, by),
            light: mix(from.light, end.light, lit),
            full: mix(from.full, end.full, by),
        };
        if self.cells[at].star.is_none() && self.kind == Kind::Star {
            let wait = 0.25 * chance(at, 3) + 0.06 * col.hypot(row);
            let pulse = bump((now - self.glitter - wait) / 0.5).max(0.8 * bump((now - self.glitter - wait - 0.55) / 0.4));
            let lit = pulse * (0.35 + 0.65 * chance(at, 4));
            if lit > spot.light {
                (spot.light, spot.full, spot.size) = (lit, 1.0, end.size * (0.5 + 0.5 * lit));
            }
        }
        spot
    }

    /// The light show, `t` seconds in.
    fn sparkle(&self, at: usize, t: f32, end: Spot) -> Spot {
        let (col, row) = ((at % SIDE) as f32 - 5.5, (at / SIDE) as f32 - 5.5);
        let out = col.hypot(row);
        // It begins in the middle and spreads.
        let begins = 0.05 + out * 0.075 + 0.1 * chance(at, 5);
        let star = self.cells[at].star.is_some();
        // A pixel of the star stays on from here, any other one goes out for good.
        let settles = SPARKLE + FIZZLE * if star { 0.15 + 0.7 * chance(at, 6) } else { 0.9 * chance(at, 6).powf(1.3) * (1.15 - out / 20.0) };
        let beat = 0.34 + 0.5 * chance(at, 7);
        let since = t - begins;
        let mut light = 0.0;
        if since > 0.0 {
            let turn = (since / beat).floor();
            let into = (since - turn * beat) / beat;
            let salt = 100 + turn as u32;
            if (turn < 1.0 || chance(at, salt) < 0.8) && begins + turn * beat < settles {
                // Quick to light, slow to go out.
                let strong = (0.6 + 0.4 * chance(at, salt + 500)) * mix(1.0, 0.6, smooth((t - SPARKLE) / FIZZLE));
                light = strong * if into < 0.18 { smooth(into / 0.18) } else { 1.0 - smooth((into - 0.32) / 0.68) };
            }
        }
        let stays = if star { smooth((t - settles) / 0.3) } else { 0.0 };
        let light = light.max(stays);
        // A lit pixel is a little smaller than its place until it locks in.
        Spot { size: end.size * mix(0.46 + 0.4 * light, 1.0, stays), light, full: 1.0 - stays, ..end }
    }

    /// 1 open, close to 0 shut.
    fn lids(&self, now: f32) -> f32 {
        1.0 - 0.86 * bump((now - self.blink) / BLINK)
    }

    /// Every pixel as it is at `now`, and its colour. Those that are out have no size.
    pub fn frame(&self, now: f32) -> impl Iterator<Item = (Area, Rgb)> + '_ {
        let clip = self.clip(now);
        let lids = self.lids(now);
        self.cells.iter().enumerate().map(move |(at, cell)| {
            let spot = self.spot(at, now);
            if spot.light < 0.02 {
                return (Area::default(), PAGE);
            }
            let eye = cell.eye.map(|right| if right == self.look_right { [10.0; 3] } else { [255.0; 3] });
            // While all sparkle there is no face yet.
            let star = eye.or(cell.star).unwrap_or(cell.full);
            let full = if self.show.is_some() && cell.eye.is_some() { self.cells[at - at % SIDE + 6].full } else { eye.unwrap_or(cell.full) };
            let mut color = blend(star, full, spot.full);
            if let Some((began, x, y)) = self.ripple {
                let wave = bump((now - began - (spot.x - x).hypot(spot.y - y) / 620.0) / 0.42);
                color = blend(color, PAGE, if cell.eye.is_some() { 0.0 } else { 0.55 * wave });
            }
            let h = if cell.eye.is_some() && spot.full < 0.5 { spot.size * lids } else { spot.size };
            let area = Area { x: spot.x - spot.size / 2.0, y: spot.y - h / 2.0, w: spot.size, h };
            (clip.map_or(area, |clip| area.cut(clip)), blend(PAGE, color, spot.light.min(1.0)))
        })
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

    const HOME: Area = Area { x: 100.0, y: 120.0, w: 240.0, h: 240.0 };
    const GLASS: Area = Area { x: 50.0, y: 50.0, w: 360.0, h: 220.0 };

    fn lit(pixels: &Pixels, now: f32) -> Vec<usize> {
        pixels.frame(now).enumerate().filter(|(_, (area, _))| area.w > 0.0).map(|(at, _)| at).collect()
    }

    fn logo(pixels: &Pixels) -> Vec<usize> {
        (0..CELLS).filter(|&at| pixels.cells[at].star.is_some()).collect()
    }

    #[test]
    fn everything_sparkles_and_the_star_is_left() {
        let mut pixels = Pixels::new(&star(), false);
        let over = pixels.light_show(0.0, HOME);
        assert!(lit(&pixels, 0.0).is_empty(), "it begins with a plain page");
        let beside = |now: f32| lit(&pixels, now).iter().filter(|at| pixels.cells[**at].star.is_none()).count();
        assert!(beside(1.2) > 15, "pixels beside the star light up too: {}", beside(1.2));
        assert!(beside(2.6) < beside(1.2), "and fizzle away");
        assert_eq!(lit(&pixels, over), logo(&pixels));
        let first = pixels.frame(over).find(|(area, _)| area.w > 0.0).unwrap().0;
        assert!((first.w - 20.0).abs() < 0.01 && (first.h - 20.0).abs() < 0.01);
        assert!(pixels.busy(1.0) && !pixels.busy(over + 1.0));
    }

    #[test]
    fn a_click_ends_the_show_and_motion_can_be_off() {
        let mut pixels = Pixels::new(&star(), false);
        pixels.light_show(0.0, HOME);
        pixels.finish(0.4);
        assert_eq!(lit(&pixels, 0.4), logo(&pixels));

        let mut still = Pixels::new(&star(), true);
        assert_eq!(still.light_show(0.0, HOME), 0.0);
        assert_eq!(lit(&still, 0.0), logo(&still));
        still.place(0.0, GLASS, Kind::Screen);
        still.ripple(0.0, 0.0, 0.0);
        assert!(!still.busy(0.0));
        let covered: f32 = still.frame(0.0).map(|(area, _)| area.w * area.h).sum();
        assert!((covered / (GLASS.w * GLASS.h) - 1.0).abs() < 0.001, "the whole screen is lit: {covered}");
    }

    #[test]
    fn it_goes_on_from_where_it_is_and_stays_inside_its_screen() {
        let mut pixels = Pixels::new(&star(), false);
        pixels.light_show(0.0, HOME);
        pixels.finish(5.0);
        pixels.place(5.0, GLASS, Kind::Screen);
        let spots = |pixels: &Pixels, now: f32| (0..CELLS).map(|at| pixels.spot(at, now)).collect::<Vec<_>>();
        let midway = spots(&pixels, 5.3);
        pixels.place(5.3, HOME, Kind::Star);
        for (before, after) in midway.iter().zip(spots(&pixels, 5.3)) {
            assert!((before.x - after.x).abs() < 0.01 && (before.size - after.size).abs() < 0.01, "a jump");
        }
        assert_eq!(lit(&pixels, 9.0), logo(&pixels));
        pixels.place(9.0, GLASS, Kind::Screen);
        for (area, _) in pixels.frame(12.0).filter(|(area, _)| area.w > 0.0) {
            assert!(area.x >= 50.0 && area.y >= 50.0 && area.x + area.w <= 410.01 && area.y + area.h <= 270.01);
        }
        assert_eq!(pixels.frame_area(12.0), GLASS);
    }

    #[test]
    fn a_page_that_is_laid_out_again_does_not_start_over() {
        let mut pixels = Pixels::new(&star(), false);
        pixels.light_show(0.0, HOME);
        pixels.place(0.2, Area { y: 124.0, ..HOME }, Kind::Star);
        assert!(lit(&pixels, 1.2).iter().any(|at| pixels.cells[*at].star.is_none()), "still sparkling");
        pixels.finish(4.0);
        pixels.place(4.0, GLASS, Kind::Screen);
        let before = pixels.spot(0, 4.2).light;
        pixels.place(4.2, Area { w: 364.0, ..GLASS }, Kind::Screen);
        assert!((pixels.spot(0, 4.2).light - before).abs() < 0.01);
    }

    #[test]
    fn neighbours_leave_no_seam_at_any_scale() {
        let mut pixels = Pixels::new(&star(), true);
        pixels.place(0.0, GLASS, Kind::Screen);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let row: Vec<_> = pixels.frame(0.0).skip(4 * SIDE).take(SIDE).map(|(area, _)| area.snapped(scale)).collect();
            for pair in row.windows(2).filter(|pair| pair[0].w > 0.0 && pair[1].w > 0.0) {
                assert!((pair[1].x - pair[0].x - pair[0].w).abs() < 0.001, "{scale}: {pair:?}");
            }
        }
    }
}
