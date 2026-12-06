//! Pure geometry for placing the shelf and the hot zone. All rects are in physical screen pixels
//! (what Win32 `MONITORINFO.rcWork` reports for a per-monitor-DPI-aware process); sizes passed in
//! by the UI are logical pixels and are scaled by the monitor's scale factor (1.0 = 96 DPI).

/// A point in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// A rectangle in physical screen pixels. Monitors left of / above the primary have negative origins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Exclusive right edge.
    pub fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    /// Exclusive bottom edge.
    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// Half-open containment: the right and bottom edges are outside.
    pub fn contains(&self, p: Point) -> bool {
        (p.x as i64) >= self.x as i64
            && (p.x as i64) < self.right()
            && (p.y as i64) >= self.y as i64
            && (p.y as i64) < self.bottom()
    }
}

/// A screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

/// Edges that can host a shelf on a particular output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeCapabilities(u8);

impl EdgeCapabilities {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(0b1111);

    pub fn with(self, edge: Edge) -> Self {
        Self(self.0 | (1 << edge as u8))
    }

    pub fn allows(self, edge: Edge) -> bool {
        self.0 & (1 << edge as u8) != 0
    }

    /// Keep the preference when possible. Otherwise try bottom, left, right, then top.
    pub fn resolve(self, preferred: Edge) -> Option<Edge> {
        [preferred, Edge::Bottom, Edge::Left, Edge::Right, Edge::Top]
            .into_iter()
            .find(|&edge| self.allows(edge))
    }
}

/// Placement for a top-mounted overlay shelf anchored to the physical screen top (covering
/// the macOS menu bar) while keeping interactive content below any hardware camera cutout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopOverlayLayout {
    /// Area the shelf anchors to: horizontally centered on the full display `frame`, flush with
    /// `frame.y`, extending down to `work.bottom()` so a bottom Dock is still cleared.
    pub bounds: Rect,
    /// Height of the reserved black strip at the very top of the shelf (`0` when there is no
    /// cutout; equals the cutout height on notched displays). All interactive UI sits below it.
    pub top_inset: u32,
}

/// Compute a top-down hardware camera cutout rectangle from display `frame`, `safeAreaInsets.top`,
/// and the `(origin_x, width)` spans of `auxiliaryTopLeftArea` and `auxiliaryTopRightArea`.
///
/// Returns `None` on non-notched displays (`safe_top <= 0`). If `safe_top > 0` but AppKit omits
/// either auxiliary side area, falls back to reserving the full top inset strip.
pub fn screen_top_cutout(
    frame: Rect,
    safe_top: f64,
    aux_left: (f64, f64),
    aux_right: (f64, f64),
) -> Option<Rect> {
    if !safe_top.is_finite() || safe_top <= 0.0 || frame.width == 0 || frame.height == 0 {
        return None;
    }
    let inset = safe_top.ceil().min(f64::from(frame.height)) as u32;
    if inset == 0 {
        return None;
    }
    let (left_x, left_w) = aux_left;
    let (right_x, right_w) = aux_right;
    if left_x.is_finite()
        && left_w.is_finite()
        && right_x.is_finite()
        && right_w.is_finite()
        && left_w > 0.0
        && right_w > 0.0
    {
        let left_end = (left_x + left_w).floor() as i32;
        let right_start = right_x.ceil() as i32;
        if right_start > left_end {
            return Some(Rect::new(
                left_end,
                frame.y,
                (right_start - left_end) as u32,
                inset,
            ));
        }
    }
    Some(Rect::new(frame.x, frame.y, frame.width, inset))
}

/// Overlay placement for a top-mounted shelf on a display whose full bounds are `frame` and whose
/// visible frame is `work` (all top-down coordinates). Anchors to the very top of `frame` (over
/// the menu bar on every Mac, notched or not) and reports the black cutout `top_inset` when a
/// hardware notch is present.
pub fn top_shelf_layout(frame: Rect, work: Rect, cutout: Option<Rect>) -> TopOverlayLayout {
    let top = i64::from(frame.y);
    let max_bottom = frame.bottom().max(top + 1);
    let bottom = work.bottom().clamp(top + 1, max_bottom);
    let bounds = Rect::new(frame.x, frame.y, frame.width, (bottom - top) as u32);
    let top_inset = cutout
        .filter(|c| {
            c.width > 0
                && c.height > 0
                && c.y == frame.y
                && c.right() > i64::from(bounds.x)
                && i64::from(c.x) < bounds.right()
        })
        .map_or(0, |c| c.height.min(bounds.height));
    TopOverlayLayout { bounds, top_inset }
}

#[cfg(test)]
mod edge_capability_tests {
    use super::*;

    #[test]
    fn resolve_prefers_the_setting_then_an_allowed_edge() {
        assert_eq!(EdgeCapabilities::ALL.resolve(Edge::Right), Some(Edge::Right));
        let allowed = EdgeCapabilities::NONE.with(Edge::Left).with(Edge::Bottom);
        assert_eq!(allowed.resolve(Edge::Top), Some(Edge::Bottom));
        assert_eq!(allowed.resolve(Edge::Left), Some(Edge::Left));
        assert_eq!(EdgeCapabilities::NONE.resolve(Edge::Top), None);
    }

    #[test]
    fn top_shelf_overlays_menu_bar_on_non_notched_displays() {
        // 1440x900 display with 25pt menu bar and 70pt bottom Dock (top-down coordinates).
        let frame = Rect::new(0, -900, 1440, 900);
        let work = Rect::new(0, -875, 1440, 805);
        assert_eq!(screen_top_cutout(frame, 0.0, (0.0, 0.0), (0.0, 0.0)), None);
        let layout = top_shelf_layout(frame, work, None);
        assert_eq!(
            layout,
            TopOverlayLayout {
                bounds: Rect::new(0, -900, 1440, 830),
                top_inset: 0,
            }
        );
        // Anchoring a 992x238 shelf puts its top flush with the physical top edge (over menu bar).
        let placed = edge_rect(layout.bounds, Size { width: 992, height: 238 }, 1.0, Edge::Top);
        assert_eq!(placed, Rect::new(224, -900, 992, 238));
    }

    #[test]
    fn top_shelf_grows_out_of_hardware_notch_on_notched_macbook() {
        // Simulated MacBook Pro 14" (1512x982 logical, 37pt notch centered at x=664..848, 70pt Dock).
        let frame = Rect::new(0, -982, 1512, 982);
        let work = Rect::new(0, -945, 1512, 875);
        let cutout = screen_top_cutout(frame, 37.0, (0.0, 664.0), (848.0, 664.0));
        assert_eq!(cutout, Some(Rect::new(664, -982, 184, 37)));

        let layout = top_shelf_layout(frame, work, cutout);
        assert_eq!(
            layout,
            TopOverlayLayout {
                bounds: Rect::new(0, -982, 1512, 912),
                top_inset: 37,
            }
        );
        // Shelf is centered around the physical notch at y = frame.y, with 37pt black inset reserved.
        let placed = edge_rect(layout.bounds, Size { width: 992, height: 275 }, 1.0, Edge::Top);
        let cutout = cutout.unwrap();
        assert_eq!(placed.y, frame.y);
        assert_eq!(placed.x + (placed.width as i32) / 2, cutout.x + (cutout.width as i32) / 2);
        assert!(placed.x < cutout.x && placed.right() > cutout.right());
        assert_eq!(layout.top_inset, cutout.height);

        // Even with a left-side Dock shifting `work.x`, the top shelf stays centered on the notch.
        let side_dock_work = Rect::new(72, -945, 1440, 945);
        let side_layout = top_shelf_layout(frame, side_dock_work, Some(cutout));
        assert_eq!(side_layout.bounds, Rect::new(0, -982, 1512, 982));
        assert_eq!(side_layout.top_inset, 37);

        // Fallback when auxiliary areas are omitted still reserves the top inset.
        let fallback = screen_top_cutout(frame, 37.0, (0.0, 0.0), (0.0, 0.0));
        assert_eq!(fallback, Some(Rect::new(0, -982, 1512, 37)));
        assert_eq!(top_shelf_layout(frame, work, fallback).top_inset, 37);
    }

    #[test]
    fn top_shelf_layout_handles_negative_origin_secondary_displays() {
        let frame = Rect::new(-1600, -900, 1600, 900);
        let work = Rect::new(-1600, -875, 1600, 835);
        let cutout = screen_top_cutout(frame, 40.0, (-1600.0, 725.0), (-725.0, 725.0));
        assert_eq!(cutout, Some(Rect::new(-875, -900, 150, 40)));
        assert_eq!(
            top_shelf_layout(frame, work, cutout),
            TopOverlayLayout {
                bounds: Rect::new(-1600, -900, 1600, 860),
                top_inset: 40,
            }
        );
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn scale_len(len: u32, scale: f32) -> u32 {
    (len as f64 * sanitize_scale(scale) as f64)
        .round()
        .min(u32::MAX as f64) as u32
}

/// Where the shelf goes: horizontally centered in `work_area`, flush with its top edge.
/// `size` (logical) is scaled by `scale` and clamped to the work area. A non-finite or
/// non-positive scale is treated as 1.0.
pub fn top_center_rect(work_area: Rect, size: Size, scale: f32) -> Rect {
    edge_rect(work_area, size, scale, Edge::Top)
}

impl Edge {
    /// Left and right mount a vertical (column) shelf.
    pub fn is_vertical(self) -> bool {
        matches!(self, Edge::Left | Edge::Right)
    }
}

/// `size` (logical, scaled by `scale`) flush with `edge` of `area` and centered along it,
/// clamped to `area` so no part is ever outside it. With `area` the monitor's work area the
/// shelf can never cover the taskbar or leave the screen, whichever edge the taskbar is on.
pub fn edge_rect(area: Rect, size: Size, scale: f32, edge: Edge) -> Rect {
    anchored_rect(
        area,
        Size {
            width: scale_len(size.width, scale),
            height: scale_len(size.height, scale),
        },
        edge,
    )
}

/// `size` (physical) flush with `edge` of `area` and centered along it, clamped to `area`.
/// Also locates the visible notch inside the shelf's larger transparent canvas.
pub fn anchored_rect(area: Rect, size: Size, edge: Edge) -> Rect {
    let w = size.width.min(area.width);
    let h = size.height.min(area.height);
    let center_x = area.x as i64 + (area.width - w) as i64 / 2;
    let center_y = area.y as i64 + (area.height - h) as i64 / 2;
    let (x, y) = match edge {
        Edge::Top => (center_x, area.y as i64),
        Edge::Bottom => (center_x, area.bottom() - h as i64),
        Edge::Left => (area.x as i64, center_y),
        Edge::Right => (area.right() - w as i64, center_y),
    };
    Rect::new(x as i32, y as i32, w, h)
}

/// The work area in logical pixels as (length along `edge`, depth across it). The shelf UI
/// sizes its body from these so the canvas always fits (see `ShelfWindow.work-along`).
pub fn work_extent_logical(work: Rect, scale: f32, edge: Edge) -> (f32, f32) {
    let scale = sanitize_scale(scale);
    let (w, h) = (work.width as f32 / scale, work.height as f32 / scale);
    if edge.is_vertical() {
        (h, w)
    } else {
        (w, h)
    }
}

/// Shrink `work` by any auto-hide app bar (the auto-hide taskbar) that `rcWork` does not
/// exclude. `autohide[edge]` is the bar's thickness in physical pixels on that edge of the
/// monitor (`[top, bottom, left, right]`). A bar only counts where the work area still reaches
/// the monitor edge, so a docked taskbar is never subtracted twice. Keeps at least 1 px.
pub fn effective_work_area(monitor: Rect, work: Rect, autohide: [u32; 4]) -> Rect {
    let mut left = work.x as i64;
    let mut top = work.y as i64;
    let mut right = work.right();
    let mut bottom = work.bottom();
    let [t, b, l, r] = autohide.map(i64::from);
    if top <= monitor.y as i64 {
        top += t;
    }
    if bottom >= monitor.bottom() {
        bottom -= b;
    }
    if left <= monitor.x as i64 {
        left += l;
    }
    if right >= monitor.right() {
        right -= r;
    }
    let right = right.max(left + 1);
    let bottom = bottom.max(top + 1);
    Rect::new(
        left as i32,
        top as i32,
        (right - left) as u32,
        (bottom - top) as u32,
    )
}

/// The strip `depth` deep against `edge` of `area` (inside it), spanning `[start, start + len)`
/// along the edge (absolute screen coordinates).
pub(crate) fn edge_strip(area: Rect, edge: Edge, start: i64, len: u32, depth: u32) -> Rect {
    match edge {
        Edge::Top => Rect::new(start as i32, area.y, len, depth),
        Edge::Bottom => Rect::new(start as i32, (area.bottom() - depth as i64) as i32, len, depth),
        Edge::Left => Rect::new(area.x, start as i32, depth, len),
        Edge::Right => Rect::new((area.right() - depth as i64) as i32, start as i32, depth, len),
    }
}

/// `area`'s start and length along `edge`.
pub(crate) fn along(area: Rect, edge: Edge) -> (i64, u32) {
    if edge.is_vertical() {
        (area.y as i64, area.height)
    } else {
        (area.x as i64, area.width)
    }
}

/// `area`'s depth across `edge`.
pub(crate) fn depth(area: Rect, edge: Edge) -> u32 {
    if edge.is_vertical() {
        area.width
    } else {
        area.height
    }
}

/// Whether `work`'s `edge` is the monitor's physical edge (no taskbar or app bar between
/// them), so the pointer is stopped there and a thin strip is easy to hit.
pub(crate) fn edge_is_physical(monitor: Rect, work: Rect, edge: Edge) -> bool {
    match edge {
        Edge::Top => work.y <= monitor.y,
        Edge::Bottom => work.bottom() >= monitor.bottom(),
        Edge::Left => work.x <= monitor.x,
        Edge::Right => work.right() >= monitor.right(),
    }
}

/// Index of the monitor containing `p`; if none does (point in a gap between monitors), the
/// monitor whose rect is nearest. `None` only when `monitors` is empty.
pub fn monitor_for_point(monitors: &[Rect], p: Point) -> Option<usize> {
    if let Some(i) = monitors.iter().position(|m| m.contains(p)) {
        return Some(i);
    }
    let dist = |m: &Rect| {
        let dx = if (p.x as i64) < m.x as i64 {
            m.x as i64 - p.x as i64
        } else {
            (p.x as i64 - (m.right() - 1)).max(0)
        };
        let dy = if (p.y as i64) < m.y as i64 {
            m.y as i64 - p.y as i64
        } else {
            (p.y as i64 - (m.bottom() - 1)).max(0)
        };
        dx * dx + dy * dy
    };
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| dist(m))
        .map(|(i, _)| i)
}

/// The hot-zone strip on `edge` of `monitor` (full monitor bounds, not the work area, so it sits on
/// the very edge): `thickness_px` deep, `length_px` long, centered along the edge. Both are
/// physical pixels and are clamped to the monitor.
pub fn hot_zone_rect(monitor: Rect, edge: Edge, thickness_px: u32, length_px: u32) -> Rect {
    let thick_h = thickness_px.clamp(1, monitor.height.max(1));
    let thick_w = thickness_px.clamp(1, monitor.width.max(1));
    match edge {
        Edge::Top | Edge::Bottom => {
            let len = length_px.min(monitor.width);
            let x = monitor.x as i64 + (monitor.width - len) as i64 / 2;
            let y = if edge == Edge::Top {
                monitor.y as i64
            } else {
                monitor.bottom() - thick_h as i64
            };
            Rect::new(x as i32, y as i32, len, thick_h)
        }
        Edge::Left | Edge::Right => {
            let len = length_px.min(monitor.height);
            let y = monitor.y as i64 + (monitor.height - len) as i64 / 2;
            let x = if edge == Edge::Left {
                monitor.x as i64
            } else {
                monitor.right() - thick_w as i64
            };
            Rect::new(x as i32, y as i32, thick_w, len)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    };

    #[test]
    fn top_center_at_100_percent() {
        let r = top_center_rect(
            FHD,
            Size {
                width: 800,
                height: 240,
            },
            1.0,
        );
        assert_eq!(r, Rect::new(560, 0, 800, 240));
    }

    #[test]
    fn top_center_scaled() {
        let wa = Rect::new(0, 0, 2560, 1400);
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 240
                },
                1.25
            ),
            Rect::new(780, 0, 1000, 300)
        );
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 240
                },
                1.5
            ),
            Rect::new(680, 0, 1200, 360)
        );
        assert_eq!(
            top_center_rect(
                Rect::new(0, 0, 3840, 2100),
                Size {
                    width: 801,
                    height: 1
                },
                2.0
            ),
            Rect::new(1119, 0, 1602, 2)
        );
        // 1.75 * 333 = 582.75 -> 583
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 333,
                    height: 10
                },
                1.75
            )
            .width,
            583
        );
    }

    #[test]
    fn top_center_clamped_and_offset_monitor() {
        assert_eq!(
            top_center_rect(
                FHD,
                Size {
                    width: 5000,
                    height: 5000
                },
                1.0
            ),
            FHD
        );
        // Secondary monitor to the left of the primary, with a top taskbar (work area starts at y=40).
        let wa = Rect::new(-1920, 40, 1920, 1040);
        assert_eq!(
            top_center_rect(
                wa,
                Size {
                    width: 800,
                    height: 200
                },
                1.0
            ),
            Rect::new(-1360, 40, 800, 200)
        );
    }

    #[test]
    fn bad_scale_is_one() {
        let s = Size {
            width: 100,
            height: 10,
        };
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(top_center_rect(FHD, s, bad).width, 100);
        }
    }

    #[test]
    fn contains_and_monitor_choice() {
        let mons = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, -200, 2560, 1440),
            Rect::new(-1280, 0, 1280, 1024),
        ];
        assert!(mons[0].contains(Point { x: 0, y: 0 }));
        assert!(!mons[0].contains(Point { x: 1920, y: 0 }));
        assert_eq!(monitor_for_point(&mons, Point { x: 1920, y: 0 }), Some(1));
        assert_eq!(monitor_for_point(&mons, Point { x: -5, y: 500 }), Some(2));
        assert_eq!(monitor_for_point(&mons, Point { x: 100, y: 100 }), Some(0));
        // In the gap below monitor 2 (which is only 1024 tall): nearest is monitor 2 or 0; 0 is closer.
        assert_eq!(monitor_for_point(&mons, Point { x: -1, y: 1050 }), Some(0));
        assert_eq!(monitor_for_point(&mons, Point { x: 99_999, y: 0 }), Some(1));
        assert_eq!(monitor_for_point(&[], Point::default()), None);
    }

    #[test]
    fn hot_zone() {
        let m = Rect::new(0, 0, 1920, 1080);
        assert_eq!(
            hot_zone_rect(m, Edge::Top, 2, 600),
            Rect::new(660, 0, 600, 2)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Bottom, 2, 600),
            Rect::new(660, 1078, 600, 2)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Left, 3, 400),
            Rect::new(0, 340, 3, 400)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Right, 3, 400),
            Rect::new(1917, 340, 3, 400)
        );
        assert_eq!(
            hot_zone_rect(m, Edge::Top, 0, 99_999),
            Rect::new(0, 0, 1920, 1)
        );
        let left = Rect::new(-1280, -100, 1280, 1024);
        assert_eq!(
            hot_zone_rect(left, Edge::Top, 2, 400),
            Rect::new(-840, -100, 400, 2)
        );
    }

    const EDGES: [Edge; 4] = [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];

    fn inside(r: Rect, area: Rect) -> bool {
        r.x >= area.x && r.y >= area.y && r.right() <= area.right() && r.bottom() <= area.bottom()
    }

    /// The four docked-taskbar layouts of a 1920 x 1080 monitor at 100%.
    fn taskbars() -> [(Edge, Rect); 4] {
        [
            (Edge::Bottom, Rect::new(0, 0, 1920, 1032)),
            (Edge::Top, Rect::new(0, 48, 1920, 1032)),
            (Edge::Left, Rect::new(62, 0, 1858, 1080)),
            (Edge::Right, Rect::new(0, 0, 1858, 1080)),
        ]
    }

    #[test]
    fn edge_rect_is_flush_and_centered_per_edge() {
        let work = Rect::new(0, 0, 1920, 1032); // bottom taskbar
        let horizontal = Size { width: 992, height: 238 };
        let vertical = Size { width: 328, height: 960 };
        assert_eq!(edge_rect(work, horizontal, 1.0, Edge::Top), Rect::new(464, 0, 992, 238));
        // Bottom mirrors top and sits right above the taskbar.
        assert_eq!(edge_rect(work, horizontal, 1.0, Edge::Bottom), Rect::new(464, 794, 992, 238));
        assert_eq!(edge_rect(work, vertical, 1.0, Edge::Left), Rect::new(0, 36, 328, 960));
        assert_eq!(edge_rect(work, vertical, 1.0, Edge::Right), Rect::new(1592, 36, 328, 960));
        assert_eq!(top_center_rect(work, horizontal, 1.0), edge_rect(work, horizontal, 1.0, Edge::Top));
    }

    #[test]
    fn shelf_never_covers_a_taskbar_on_any_edge() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        for (bar, work) in taskbars() {
            for edge in EDGES {
                let size = if edge.is_vertical() {
                    Size { width: 328, height: 1100 }
                } else {
                    Size { width: 992, height: 238 }
                };
                let r = edge_rect(work, size, 1.0, edge);
                assert!(inside(r, work), "taskbar {bar:?}, shelf {edge:?}: {r:?}");
                assert!(inside(r, monitor));
                // Flush with the work area's edge on the shelf's side.
                let flush = match edge {
                    Edge::Top => r.y == work.y,
                    Edge::Bottom => r.bottom() == work.bottom(),
                    Edge::Left => r.x == work.x,
                    Edge::Right => r.right() == work.right(),
                };
                assert!(flush, "taskbar {bar:?}, shelf {edge:?}: {r:?}");
            }
        }
        // Left taskbar, left shelf: the shelf starts right of the taskbar.
        let r = edge_rect(taskbars()[2].1, Size { width: 328, height: 960 }, 1.0, Edge::Left);
        assert_eq!(r.x, 62);
    }

    #[test]
    fn edge_rect_scales_with_dpi_and_negative_origins() {
        // 2560 x 1440 at 150%, bottom taskbar 72 px, monitor left of and above the primary.
        let work = Rect::new(-2560, -400, 2560, 1368);
        let r = edge_rect(work, Size { width: 328, height: 840 }, 1.5, Edge::Right);
        assert_eq!(r, Rect::new(-492, -400 + (1368 - 1260) / 2, 492, 1260));
        let r = edge_rect(work, Size { width: 992, height: 238 }, 1.5, Edge::Bottom);
        assert_eq!(r, Rect::new(-2560 + (2560 - 1488) / 2, -400 + 1368 - 357, 1488, 357));
        // 125%: 1.25 * 238 = 297.5 -> 298
        let r = edge_rect(Rect::new(0, 0, 1920, 1032), Size { width: 992, height: 238 }, 1.25, Edge::Top);
        assert_eq!(r.height, 298);
        assert!(inside(r, Rect::new(0, 0, 1920, 1032)));
    }

    #[test]
    fn small_screens_clamp_instead_of_leaving_the_screen() {
        // 1366 x 768 at 150% with a bottom taskbar: 1366 x 720 physical work area,
        // only ~911 x 480 logical, smaller than the full-width notch canvas.
        let work = Rect::new(0, 0, 1366, 720);
        for edge in EDGES {
            let size = if edge.is_vertical() {
                Size { width: 328, height: 2000 }
            } else {
                Size { width: 992, height: 238 }
            };
            for scale in [1.0, 1.25, 1.5] {
                let r = edge_rect(work, size, scale, edge);
                assert!(inside(r, work), "{edge:?} @ {scale}: {r:?}");
            }
        }
        let (along, depth) = work_extent_logical(work, 1.5, Edge::Top);
        assert!((along - 910.67).abs() < 0.01 && (depth - 480.0).abs() < 0.01);
        let (along, depth) = work_extent_logical(work, 1.5, Edge::Left);
        assert!((along - 480.0).abs() < 0.01 && (depth - 910.67).abs() < 0.01);
        assert_eq!(work_extent_logical(work, f32::NAN, Edge::Top), (1366.0, 720.0));
    }

    #[test]
    fn anchored_rect_finds_the_notch_inside_its_canvas() {
        let canvas = Rect::new(100, 50, 328, 1032);
        let notch = Size { width: 312, height: 960 };
        assert_eq!(anchored_rect(canvas, notch, Edge::Left), Rect::new(100, 86, 312, 960));
        assert_eq!(anchored_rect(canvas, notch, Edge::Right), Rect::new(116, 86, 312, 960));
        let canvas = Rect::new(0, 800, 992, 238);
        let notch = Size { width: 652, height: 222 };
        assert_eq!(anchored_rect(canvas, notch, Edge::Top), Rect::new(170, 800, 652, 222));
        assert_eq!(anchored_rect(canvas, notch, Edge::Bottom), Rect::new(170, 816, 652, 222));
    }

    #[test]
    fn auto_hide_taskbars_shrink_the_work_area_once() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        // Auto-hide bottom taskbar: rcWork == rcMonitor, the 48 px bar is subtracted.
        assert_eq!(
            effective_work_area(monitor, monitor, [0, 48, 0, 0]),
            Rect::new(0, 0, 1920, 1032)
        );
        // A docked bar already excluded from rcWork is not subtracted again.
        let docked = Rect::new(0, 0, 1920, 1032);
        assert_eq!(effective_work_area(monitor, docked, [0, 48, 0, 0]), docked);
        // Left and top auto-hide bars on a negative-origin monitor.
        let left = Rect::new(-1920, -200, 1920, 1080);
        assert_eq!(
            effective_work_area(left, left, [40, 0, 62, 0]),
            Rect::new(-1858, -160, 1858, 1040)
        );
        // Degenerate input keeps a 1 px area.
        assert_eq!(effective_work_area(monitor, monitor, [600, 600, 0, 0]).height, 1);
    }
}
