//! Pure, OS-independent logic for the top-center hover trigger and hover auto-close.
//!
//! All geometry operates in physical screen pixels with per-monitor DPI scaling. State machines
//! take monotonic `Duration` timestamps so unit tests can drive them deterministically with fake
//! clocks and synthetic pointer/window inputs on any OS.

use std::time::Duration;

use crate::{
    geometry::{along, depth as geometry_depth, edge_is_physical, edge_strip},
    Edge, Point, Rect,
};

/// Half-width of the top-center hover activation band in logical pixels (total width = 300 px,
/// matching the collapsed notch footprint).
pub const DEFAULT_HOVER_HALF_WIDTH_LOGICAL: u32 = 150;
/// Vertical thickness of the top-edge activation strip in logical pixels.
pub const DEFAULT_HOVER_EDGE_HEIGHT_LOGICAL: u32 = 3;
/// Extra hysteresis margin (logical pixels) the pointer must leave before a triggered or
/// button-suppressed hover re-arms.
pub const DEFAULT_HOVER_EXIT_MARGIN_LOGICAL: u32 = 10;
/// Vertical approach zone from the monitor top edge (logical pixels) where adaptive polling
/// speeds up so dwell entry latency stays low.
pub const DEFAULT_HOVER_APPROACH_HEIGHT_LOGICAL: u32 = 120;
/// Margin around the open shelf's real on-screen bounds (logical pixels) that counts as "inside"
/// for hover auto-close.
pub const DEFAULT_AUTO_CLOSE_MARGIN_LOGICAL: u32 = 24;
/// How long the pointer must remain outside the shelf bounds (+ margin) before a hover-opened
/// shelf auto-closes.
pub const DEFAULT_AUTO_CLOSE_DELAY: Duration = Duration::from_millis(400);

/// Polling interval while in the approach/activation zone or monitoring an open hover shelf.
pub const POLL_ACTIVE: Duration = Duration::from_millis(16);
/// Polling interval while the pointer is moving far below the top edge.
pub const POLL_MOVING_FAR: Duration = Duration::from_millis(80);
/// Polling interval once the pointer has been stationary far from the top edge (or suppressed).
pub const POLL_IDLE_FAR: Duration = Duration::from_millis(150);
/// Duration of pointer stillness far from the top edge before backing off to [`POLL_IDLE_FAR`].
pub const IDLE_BACKOFF_AFTER: Duration = Duration::from_secs(2);

/// Logical-pixel geometry parameters for the top-center hover trigger and auto-close corridor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverBandConfig {
    pub half_width_logical: u32,
    pub edge_height_logical: u32,
    pub exit_margin_logical: u32,
    pub approach_height_logical: u32,
    pub close_margin_logical: u32,
}

impl Default for HoverBandConfig {
    fn default() -> Self {
        Self {
            half_width_logical: DEFAULT_HOVER_HALF_WIDTH_LOGICAL,
            edge_height_logical: DEFAULT_HOVER_EDGE_HEIGHT_LOGICAL,
            exit_margin_logical: DEFAULT_HOVER_EXIT_MARGIN_LOGICAL,
            approach_height_logical: DEFAULT_HOVER_APPROACH_HEIGHT_LOGICAL,
            close_margin_logical: DEFAULT_AUTO_CLOSE_MARGIN_LOGICAL,
        }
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
    (f64::from(len) * f64::from(sanitize_scale(scale)))
        .round()
        .min(f64::from(u32::MAX)) as u32
}

/// Activation strip depth (logical px) where the shelf's edge is not the monitor's physical
/// edge (a taskbar or another monitor lies beyond it): the pointer is not stopped there, so a
/// 3 px strip would be too hard to rest in.
pub const INTERNAL_EDGE_HEIGHT_LOGICAL: u32 = 8;

/// Hover-band geometry for a top-edge overlay shelf (macOS menu bar).
///
/// Keeps activation strictly to the top-center width (never the full top edge) so menu-bar items
/// on the left and status icons on the right never trigger the shelf. On a display with a center
/// hardware camera cutout, tightens the activation half-width to the notch itself.
pub fn top_overlay_hover_config(
    base: HoverBandConfig,
    frame: Rect,
    cutout: Option<Rect>,
) -> HoverBandConfig {
    let Some(cutout) = cutout.filter(|c| {
        c.width > 0 && c.width < frame.width && c.height > 0 && c.y == frame.y
    }) else {
        return base;
    };
    HoverBandConfig {
        half_width_logical: (cutout.width / 2).clamp(48, base.half_width_logical),
        ..base
    }
}

/// Top-center activation band in physical pixels on `monitor` at per-monitor `scale` (1.0 = 96 DPI).
pub fn hover_activation_band(monitor: Rect, scale: f32, config: HoverBandConfig) -> Rect {
    hover_activation_band_on(monitor, monitor, Edge::Top, scale, config)
}

/// The activation band for a shelf mounted on `edge`: centered along the (effective) work
/// area's edge and lying just inside it, so a taskbar docked on that edge is never part of it
/// (hovering the taskbar's centered icons must not open the shelf). It is the same size as the
/// top-center band (300 x 3 logical px), and deeper ([`INTERNAL_EDGE_HEIGHT_LOGICAL`]) where
/// the edge is not the monitor's physical edge. The corners are never part of it.
pub fn hover_activation_band_on(
    monitor: Rect,
    work: Rect,
    edge: Edge,
    scale: f32,
    config: HoverBandConfig,
) -> Rect {
    if monitor.width == 0 || monitor.height == 0 || work.width == 0 || work.height == 0 {
        return Rect::new(work.x, work.y, 0, 0);
    }
    let (start, len) = along(work, edge);
    let band_len = scale_len(config.half_width_logical.saturating_mul(2), scale)
        .max(1)
        .min(len);
    let mut depth_logical = config.edge_height_logical;
    if !edge_is_physical(monitor, work, edge) {
        depth_logical = depth_logical.max(INTERNAL_EDGE_HEIGHT_LOGICAL);
    }
    let room = geometry_depth(work, edge);
    let band_depth = scale_len(depth_logical, scale)
        .max(2u32.min(room))
        .min(room);
    edge_strip(
        work,
        edge,
        start + i64::from(len - band_len) / 2,
        band_len,
        band_depth,
    )
}

/// Hysteresis exit zone in physical pixels: after a hover triggers or is cancelled by a click/drag,
/// the pointer must leave this slightly larger top-center region before hover re-arms.
pub fn hover_exit_band(monitor: Rect, scale: f32, config: HoverBandConfig) -> Rect {
    hover_exit_band_on(monitor, monitor, Edge::Top, scale, config)
}

/// [`hover_exit_band`] for a shelf mounted on `edge` of `work`.
pub fn hover_exit_band_on(
    monitor: Rect,
    work: Rect,
    edge: Edge,
    scale: f32,
    config: HoverBandConfig,
) -> Rect {
    if monitor.width == 0 || monitor.height == 0 || work.width == 0 || work.height == 0 {
        return Rect::new(work.x, work.y, 0, 0);
    }
    let band = hover_activation_band_on(monitor, work, edge, scale, config);
    let margin = i64::from(scale_len(config.exit_margin_logical, scale));
    let (work_start, work_len) = along(work, edge);
    let (band_start, band_len) = along(band, edge);
    let lo = (band_start - margin).max(work_start);
    let hi = (band_start + i64::from(band_len) + margin).min(work_start + i64::from(work_len));
    let depth = (i64::from(geometry_depth(band, edge)) + margin)
        .min(i64::from(geometry_depth(work, edge))) as u32;
    edge_strip(work, edge, lo, (hi - lo).max(0) as u32, depth)
}

/// Full-width vertical approach zone at the top of `monitor` where adaptive polling speeds up.
pub fn hover_approach_band(monitor: Rect, scale: f32, config: HoverBandConfig) -> Rect {
    hover_approach_band_on(monitor, monitor, Edge::Top, scale, config)
}

/// [`hover_approach_band`] along the whole `edge` of `work`.
pub fn hover_approach_band_on(
    monitor: Rect,
    work: Rect,
    edge: Edge,
    scale: f32,
    config: HoverBandConfig,
) -> Rect {
    if monitor.width == 0 || monitor.height == 0 || work.width == 0 || work.height == 0 {
        return Rect::new(work.x, work.y, 0, 0);
    }
    let (start, len) = along(work, edge);
    let depth = scale_len(config.approach_height_logical, scale)
        .max(1)
        .min(geometry_depth(work, edge));
    edge_strip(work, edge, start, len, depth)
}

/// Expanded keep-open bounds around the real shelf window rect (`shelf_rect`) plus DPI-scaled
/// `margin_logical`. When `monitor_rect` is supplied, the top edge extends up to `monitor.y` so
/// the corridor from a monitor's top edge (even past a top taskbar) stays inside.
pub fn hover_keep_open_rect(
    shelf_rect: Rect,
    monitor_rect: Option<Rect>,
    scale: f32,
    margin_logical: u32,
) -> Rect {
    hover_keep_open_rect_on(shelf_rect, monitor_rect, Edge::Top, scale, margin_logical)
}

/// [`hover_keep_open_rect`] for a shelf mounted on `edge`: the side facing that edge extends
/// to the monitor's edge.
pub fn hover_keep_open_rect_on(
    shelf_rect: Rect,
    monitor_rect: Option<Rect>,
    edge: Edge,
    scale: f32,
    margin_logical: u32,
) -> Rect {
    let margin = i64::from(scale_len(margin_logical, scale));
    let mut left = i64::from(shelf_rect.x) - margin;
    let mut top = i64::from(shelf_rect.y) - margin;
    let mut right = shelf_rect.right() + margin;
    let mut bottom = shelf_rect.bottom() + margin;
    if let Some(mon) = monitor_rect {
        match edge {
            Edge::Top => top = top.min(i64::from(mon.y)),
            Edge::Bottom => bottom = bottom.max(mon.bottom()),
            Edge::Left => left = left.min(i64::from(mon.x)),
            Edge::Right => right = right.max(mon.right()),
        }
    }
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let (left, top) = (clamp(left), clamp(top));
    let right = right.clamp(left, i64::from(i32::MAX));
    let bottom = bottom.clamp(top, i64::from(i32::MAX));
    Rect::new(
        left as i32,
        top as i32,
        (right - left).min(i64::from(u32::MAX)) as u32,
        (bottom - top).min(i64::from(u32::MAX)) as u32,
    )
}

/// Snapshot of desktop/foreground state used to decide whether top-center hover is suppressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuppressContext {
    /// Workstation locked, screensaver active, or secure desktop (`QUNS_NOT_PRESENT`).
    pub workstation_locked: bool,
    /// Exclusive Direct3D fullscreen game or presentation mode
    /// (`QUNS_RUNNING_D3D_FULL_SCREEN` or `QUNS_PRESENTATION_MODE`).
    pub exclusive_fullscreen: bool,
    /// Shell reports a full-screen application (`QUNS_BUSY`).
    pub shell_busy_fullscreen: bool,
    /// Foreground window lives on the same monitor as the pointer.
    pub foreground_on_same_monitor: bool,
    /// Extended frame bounds (or window rect) of the foreground window, if available.
    pub foreground_rect: Option<Rect>,
    /// Full physical bounds (`rcMonitor`) of the pointer's monitor.
    pub monitor_rect: Rect,
    /// Foreground window is maximized (`IsZoomed`).
    pub foreground_maximized: bool,
    /// Foreground window is the desktop or shell window.
    pub foreground_is_desktop_or_shell: bool,
    /// Foreground window is minimized (`IsIconic`).
    pub foreground_minimized: bool,
}

/// Decide whether top-center hover should be suppressed for the current foreground/desktop state.
///
/// Maximized windows (e.g. a maximized browser with tabs at `y = 0`) are **not** suppressed—even
/// when an auto-hidden taskbar makes them match `rcMonitor`—unless Windows Shell also reports
/// fullscreen (`QUNS_BUSY`). Borderless fullscreen video/games/presentations (unmaximized windows
/// covering `rcMonitor`), exclusive D3D fullscreen, presentation mode, and locked workstations are
/// all suppressed.
pub fn should_suppress_hover(ctx: SuppressContext) -> bool {
    if ctx.workstation_locked || ctx.exclusive_fullscreen {
        return true;
    }
    if !ctx.foreground_on_same_monitor
        || ctx.foreground_is_desktop_or_shell
        || ctx.foreground_minimized
    {
        return false;
    }
    let Some(fg) = ctx.foreground_rect else {
        return false;
    };
    let covers_monitor = fg.x <= ctx.monitor_rect.x
        && fg.y <= ctx.monitor_rect.y
        && fg.right() >= ctx.monitor_rect.right()
        && fg.bottom() >= ctx.monitor_rect.bottom();
    if !covers_monitor {
        return false;
    }
    !ctx.foreground_maximized || ctx.shell_busy_fullscreen
}

/// Choose the adaptive polling sleep duration for the next tick.
pub fn choose_poll_interval(
    in_approach_or_band: bool,
    shelf_hover_open: bool,
    suppressed: bool,
    last_cursor_move: Duration,
    now: Duration,
) -> Duration {
    if shelf_hover_open {
        return POLL_ACTIVE;
    }
    if suppressed {
        return POLL_IDLE_FAR;
    }
    if in_approach_or_band {
        return POLL_ACTIVE;
    }
    if now.saturating_sub(last_cursor_move) < IDLE_BACKOFF_AFTER {
        POLL_MOVING_FAR
    } else {
        POLL_IDLE_FAR
    }
}

/// When the running dwell (open) or exit grace (close) ends, on the machines' clock, if one is
/// running. The dwell wins when both are (it can't be while the shelf is hover-open).
pub fn hover_deadline(
    trigger: HoverState,
    auto_close: AutoCloseState,
    open_delay: Duration,
    close_delay: Duration,
) -> Option<Duration> {
    match (trigger, auto_close) {
        (HoverState::Dwelling { entered_at, .. }, _) => Some(entered_at + open_delay),
        (_, AutoCloseState::Leaving { left_at }) => Some(left_at + close_delay),
        _ => None,
    }
}

/// Shorten the next poll wait so it ends at `deadline` (`elapsed` is the current time on the same
/// clock). The watcher still samples movement and clicks throughout the dwell; this only stops the
/// last wait from adding up to a whole poll interval after the dwell or grace has ended
/// (docs/perf/E-input-latency.md).
pub fn cap_poll_at_deadline(
    sleep_for: Duration,
    deadline: Option<Duration>,
    elapsed: Duration,
) -> Duration {
    match deadline {
        Some(deadline) => sleep_for.min(deadline.saturating_sub(elapsed)),
        None => sleep_for,
    }
}

/// States of the top-center hover dwell trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverState {
    /// Pointer is outside the activation band; ready to begin a dwell.
    Idle,
    /// Pointer is resting inside the activation band with no buttons held.
    Dwelling { entered_at: Duration, monitor: Rect },
    /// Trigger fired; stay quiet until pointer exits the hysteresis band while shelf is closed.
    TriggeredUntilExit,
    /// Cancelled by a mouse button press/hold or suppression in the band; stay quiet until exit.
    SuppressedUntilExit,
}

/// Input sample for one step of [`HoverTriggerMachine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverSample {
    pub cursor: Point,
    pub monitor: Rect,
    /// The monitor's effective work area (see `effective_work_area`).
    pub work: Rect,
    /// The edge the shelf is mounted on.
    pub edge: Edge,
    pub scale: f32,
    /// True if any mouse button is currently held OR was pressed since the previous dwell tick.
    pub button_active: bool,
    /// True when fullscreen or workstation lock suppresses hover.
    pub suppressed: bool,
    /// True when the shelf window is already visible (from any trigger).
    pub shelf_visible: bool,
}

/// Output action of [`HoverTriggerMachine::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverAction {
    None,
    Trigger { point: Point },
}

/// Pure dwell state machine for top-center hover-to-open.
#[derive(Debug, Clone)]
pub struct HoverTriggerMachine {
    config: HoverBandConfig,
    state: HoverState,
}

impl HoverTriggerMachine {
    pub fn new(config: HoverBandConfig) -> Self {
        Self {
            config,
            state: HoverState::Idle,
        }
    }

    pub fn state(&self) -> HoverState {
        self.state
    }

    pub fn is_dwelling(&self) -> bool {
        matches!(self.state, HoverState::Dwelling { .. })
    }

    pub fn set_config(&mut self, config: HoverBandConfig) {
        self.config = config;
    }

    pub fn reset(&mut self) {
        self.state = HoverState::Idle;
    }

    pub fn step(&mut self, sample: HoverSample, now: Duration, delay: Duration) -> HoverAction {
        let band = hover_activation_band_on(
            sample.monitor,
            sample.work,
            sample.edge,
            sample.scale,
            self.config,
        );
        let exit_band =
            hover_exit_band_on(sample.monitor, sample.work, sample.edge, sample.scale, self.config);
        let in_band = band.contains(sample.cursor);
        let in_exit = exit_band.contains(sample.cursor);

        if sample.shelf_visible {
            self.state = if in_exit {
                HoverState::TriggeredUntilExit
            } else {
                HoverState::Idle
            };
            return HoverAction::None;
        }

        if sample.suppressed {
            self.state = if in_exit {
                HoverState::SuppressedUntilExit
            } else {
                HoverState::Idle
            };
            return HoverAction::None;
        }

        if sample.button_active {
            if in_band || in_exit || self.is_dwelling() {
                self.state = HoverState::SuppressedUntilExit;
            }
            return HoverAction::None;
        }

        match self.state {
            HoverState::Idle => {
                if in_band {
                    if delay.is_zero() {
                        self.state = HoverState::TriggeredUntilExit;
                        return HoverAction::Trigger {
                            point: sample.cursor,
                        };
                    }
                    self.state = HoverState::Dwelling {
                        entered_at: now,
                        monitor: sample.monitor,
                    };
                }
                HoverAction::None
            }
            HoverState::Dwelling {
                entered_at,
                monitor,
            } => {
                if !in_band {
                    self.state = HoverState::Idle;
                    return HoverAction::None;
                }
                if monitor != sample.monitor {
                    self.state = HoverState::Dwelling {
                        entered_at: now,
                        monitor: sample.monitor,
                    };
                    return HoverAction::None;
                }
                if now.saturating_sub(entered_at) >= delay {
                    self.state = HoverState::TriggeredUntilExit;
                    return HoverAction::Trigger {
                        point: sample.cursor,
                    };
                }
                HoverAction::None
            }
            HoverState::TriggeredUntilExit | HoverState::SuppressedUntilExit => {
                if !in_exit {
                    self.state = HoverState::Idle;
                }
                HoverAction::None
            }
        }
    }
}

/// States of the hover auto-close state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCloseState {
    /// Shelf is hidden or was not opened by hover.
    Disarmed,
    /// Shelf is open via hover and either pointer is inside bounds or shelf is engaged.
    Watching,
    /// Pointer is outside bounds and shelf is not engaged; waiting for grace period.
    Leaving { left_at: Duration },
    /// Close has been requested; waiting for the window to hide.
    CloseRequested,
}

/// Input sample for one step of [`HoverAutoCloseMachine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoCloseSample {
    pub cursor: Point,
    pub shelf_visible: bool,
    pub opened_by_hover: bool,
    pub engaged: bool,
    pub shelf_rect: Option<Rect>,
    pub monitor_rect: Option<Rect>,
    /// The edge the shelf is mounted on; the keep-open bounds reach that monitor edge.
    pub edge: Edge,
    pub scale: f32,
}

/// Output action of [`HoverAutoCloseMachine::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCloseAction {
    None,
    Close,
}

/// Pure auto-close state machine for hover-opened shelf sessions.
#[derive(Debug, Clone)]
pub struct HoverAutoCloseMachine {
    margin_logical: u32,
    state: AutoCloseState,
}

impl HoverAutoCloseMachine {
    pub fn new(margin_logical: u32) -> Self {
        Self {
            margin_logical,
            state: AutoCloseState::Disarmed,
        }
    }

    pub fn state(&self) -> AutoCloseState {
        self.state
    }

    pub fn step(
        &mut self,
        sample: AutoCloseSample,
        now: Duration,
        close_delay: Duration,
    ) -> AutoCloseAction {
        if !sample.shelf_visible || !sample.opened_by_hover {
            self.state = AutoCloseState::Disarmed;
            return AutoCloseAction::None;
        }
        if self.state == AutoCloseState::CloseRequested {
            return AutoCloseAction::None;
        }
        if sample.engaged {
            self.state = AutoCloseState::Watching;
            return AutoCloseAction::None;
        }
        let Some(shelf_rect) = sample.shelf_rect else {
            self.state = AutoCloseState::Watching;
            return AutoCloseAction::None;
        };
        let keep_open = hover_keep_open_rect_on(
            shelf_rect,
            sample.monitor_rect,
            sample.edge,
            sample.scale,
            self.margin_logical,
        );
        if keep_open.contains(sample.cursor) {
            self.state = AutoCloseState::Watching;
            return AutoCloseAction::None;
        }

        match self.state {
            AutoCloseState::Leaving { left_at } => {
                if now.saturating_sub(left_at) >= close_delay {
                    self.state = AutoCloseState::CloseRequested;
                    AutoCloseAction::Close
                } else {
                    AutoCloseAction::None
                }
            }
            AutoCloseState::Disarmed | AutoCloseState::Watching => {
                if close_delay.is_zero() {
                    self.state = AutoCloseState::CloseRequested;
                    AutoCloseAction::Close
                } else {
                    self.state = AutoCloseState::Leaving { left_at: now };
                    AutoCloseAction::None
                }
            }
            AutoCloseState::CloseRequested => AutoCloseAction::None,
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
        height: 1080,
    };
    const DELAY: Duration = Duration::from_millis(220);
    const CLOSE_DELAY: Duration = Duration::from_millis(400);

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn activation_and_exit_bands_scale_per_monitor_dpi_and_negative_origins() {
        let cfg = HoverBandConfig::default();

        // 100% FHD: width 300 centered at x=960 -> [810, 1110), height 3
        assert_eq!(
            hover_activation_band(FHD, 1.0, cfg),
            Rect::new(810, 0, 300, 3)
        );
        // Exit band widens by 10 on each side and 10 vertically -> [800, 1120), height 13
        assert_eq!(hover_exit_band(FHD, 1.0, cfg), Rect::new(800, 0, 320, 13));

        // 125% on 2560x1440: width 375, height 4
        let qhd = Rect::new(0, 0, 2560, 1440);
        assert_eq!(
            hover_activation_band(qhd, 1.25, cfg),
            Rect::new(1092, 0, 375, 4)
        );

        // 150% on 3840x2160: width 450, height 5
        let uhd = Rect::new(0, 0, 3840, 2160);
        assert_eq!(
            hover_activation_band(uhd, 1.5, cfg),
            Rect::new(1695, 0, 450, 5)
        );

        // 200% on negative-origin secondary monitor to the left and above
        let left = Rect::new(-1920, -300, 1920, 1080);
        assert_eq!(
            hover_activation_band(left, 2.0, cfg),
            Rect::new(-1260, -300, 600, 6)
        );
        assert_eq!(
            hover_exit_band(left, 2.0, cfg),
            Rect::new(-1280, -300, 640, 26)
        );

        // Bad scales default to 1.0; tiny monitors clamp safely.
        assert_eq!(hover_activation_band(FHD, f32::NAN, cfg).width, 300);
        assert_eq!(
            hover_activation_band(Rect::new(0, 0, 100, 1), 1.0, cfg),
            Rect::new(0, 0, 100, 1)
        );
    }

    #[test]
    fn keep_open_rect_expands_with_dpi_and_bridges_top_taskbar() {
        let shelf = Rect::new(500, 40, 920, 206); // monitor with 40px top taskbar
        let keep = hover_keep_open_rect(shelf, Some(FHD), 1.0, 24);
        assert_eq!(keep, Rect::new(476, 0, 968, 270));
        // Top-edge hover point is kept inside while moving down into the shelf.
        assert!(keep.contains(Point { x: 960, y: 0 }));
        assert!(keep.contains(Point { x: 960, y: 269 }));
        assert!(!keep.contains(Point { x: 960, y: 270 }));

        // At 150% DPI, margin is 36px.
        let shelf_hi = Rect::new(500, 0, 1380, 309);
        let keep_hi = hover_keep_open_rect(shelf_hi, Some(Rect::new(0, 0, 2560, 1440)), 1.5, 24);
        assert_eq!(keep_hi, Rect::new(464, -36, 1452, 381));
    }

    #[test]
    fn fullscreen_and_lock_suppression_rules() {
        let base = SuppressContext {
            workstation_locked: false,
            exclusive_fullscreen: false,
            shell_busy_fullscreen: false,
            foreground_on_same_monitor: true,
            foreground_rect: Some(Rect::new(0, 0, 1920, 1032)), // normal maximized browser
            monitor_rect: FHD,
            foreground_maximized: true,
            foreground_is_desktop_or_shell: false,
            foreground_minimized: false,
        };
        // Normal maximized browser (work area < monitor) -> NOT suppressed.
        assert!(!should_suppress_hover(base));

        // Maximized browser with auto-hidden taskbar (covers full monitor, not QUNS_BUSY) -> NOT suppressed.
        let mut auto_hide = base;
        auto_hide.foreground_rect = Some(FHD);
        assert!(!should_suppress_hover(auto_hide));

        // Maximized app that Windows Shell also reports QUNS_BUSY -> suppressed.
        let mut max_busy = auto_hide;
        max_busy.shell_busy_fullscreen = true;
        assert!(should_suppress_hover(max_busy));

        // Borderless fullscreen video / F11 browser (unmaximized, covers monitor) -> suppressed.
        let mut borderless = base;
        borderless.foreground_rect = Some(FHD);
        borderless.foreground_maximized = false;
        assert!(should_suppress_hover(borderless));

        // Borderless fullscreen on ANOTHER monitor -> does NOT suppress this monitor.
        let mut other_mon = borderless;
        other_mon.foreground_on_same_monitor = false;
        assert!(!should_suppress_hover(other_mon));

        // Desktop / Shell covering full monitor -> NOT suppressed.
        let mut desktop = borderless;
        desktop.foreground_is_desktop_or_shell = true;
        assert!(!should_suppress_hover(desktop));

        // Minimized window -> NOT suppressed.
        let mut iconic = borderless;
        iconic.foreground_minimized = true;
        assert!(!should_suppress_hover(iconic));

        // Exclusive D3D game or presentation mode -> suppressed globally.
        let mut d3d = base;
        d3d.exclusive_fullscreen = true;
        assert!(should_suppress_hover(d3d));

        // Workstation locked -> suppressed globally.
        let mut locked = base;
        locked.workstation_locked = true;
        assert!(should_suppress_hover(locked));
    }

    #[test]
    fn dwell_triggers_after_delay_and_requires_exit_before_rearm() {
        let mut m = HoverTriggerMachine::new(HoverBandConfig::default());
        let sample = |x, y| HoverSample {
            cursor: Point { x, y },
            monitor: FHD,
            work: FHD,
            edge: Edge::Top,
            scale: 1.0,
            button_active: false,
            suppressed: false,
            shelf_visible: false,
        };

        // Outside band -> Idle
        assert_eq!(m.step(sample(960, 200), ms(0), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);

        // Enter band at t=100
        assert_eq!(m.step(sample(960, 0), ms(100), DELAY), HoverAction::None);
        assert!(m.is_dwelling());

        // Still before 100 + 220 = 320 -> no trigger
        assert_eq!(m.step(sample(962, 1), ms(319), DELAY), HoverAction::None);

        // At t=320 -> triggers once!
        assert_eq!(
            m.step(sample(962, 1), ms(320), DELAY),
            HoverAction::Trigger {
                point: Point { x: 962, y: 1 }
            }
        );
        assert_eq!(m.state(), HoverState::TriggeredUntilExit);

        // Staying in band (even if shelf hides via Esc) must NOT re-trigger
        assert_eq!(m.step(sample(962, 1), ms(800), DELAY), HoverAction::None);
        assert_eq!(m.step(sample(962, 10), ms(900), DELAY), HoverAction::None); // still in exit band (<13)

        // Leaving exit band (y=20) re-arms to Idle
        assert_eq!(m.step(sample(962, 20), ms(920), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);

        // Re-entering and dwelling triggers again
        assert_eq!(m.step(sample(960, 0), ms(1000), DELAY), HoverAction::None);
        assert_eq!(
            m.step(sample(960, 0), ms(1220), DELAY),
            HoverAction::Trigger {
                point: Point { x: 960, y: 0 }
            }
        );
    }

    #[test]
    fn fast_pass_and_tab_click_and_snap_drag_do_not_trigger() {
        let mut m = HoverTriggerMachine::new(HoverBandConfig::default());
        let sample = |x, y, button| HoverSample {
            cursor: Point { x, y },
            monitor: FHD,
            work: FHD,
            edge: Edge::Top,
            scale: 1.0,
            button_active: button,
            suppressed: false,
            shelf_visible: false,
        };

        // Fast pass through band for 100ms then leaving -> no trigger
        assert_eq!(m.step(sample(960, 0, false), ms(0), DELAY), HoverAction::None);
        assert_eq!(m.step(sample(960, 0, false), ms(100), DELAY), HoverAction::None);
        assert_eq!(m.step(sample(960, 40, false), ms(120), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);

        // Maximized browser tab click: enter band, click at t=80ms, release at t=140ms,
        // keep pointer resting on tab -> latched SuppressedUntilExit, never opens!
        assert_eq!(m.step(sample(960, 0, false), ms(200), DELAY), HoverAction::None);
        assert_eq!(m.step(sample(960, 0, false), ms(280), DELAY), HoverAction::None);
        assert_eq!(
            m.step(sample(960, 0, true), ms(300), DELAY),
            HoverAction::None
        );
        assert_eq!(m.state(), HoverState::SuppressedUntilExit);
        assert_eq!(
            m.step(sample(960, 0, false), ms(360), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(sample(960, 0, false), ms(900), DELAY),
            HoverAction::None
        );

        // Leave exit band -> re-arms
        assert_eq!(
            m.step(sample(960, 30, false), ms(950), DELAY),
            HoverAction::None
        );
        assert_eq!(m.state(), HoverState::Idle);

        // Aero Snap window drag: enter band with button held, then release at top edge -> no trigger!
        assert_eq!(
            m.step(sample(960, 0, true), ms(1000), DELAY),
            HoverAction::None
        );
        assert_eq!(m.state(), HoverState::SuppressedUntilExit);
        assert_eq!(
            m.step(sample(960, 0, false), ms(1100), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(sample(960, 0, false), ms(1600), DELAY),
            HoverAction::None
        );
    }

    #[test]
    fn dwell_restarts_when_switching_monitors_and_respects_suppression() {
        let mut m = HoverTriggerMachine::new(HoverBandConfig::default());
        let right = Rect::new(1920, 0, 2560, 1440);
        let mk = |mon, x, y, suppressed| HoverSample {
            cursor: Point { x, y },
            monitor: mon,
            work: mon,
            edge: Edge::Top,
            scale: 1.0,
            button_active: false,
            suppressed,
            shelf_visible: false,
        };

        assert_eq!(
            m.step(mk(FHD, 960, 0, false), ms(0), DELAY),
            HoverAction::None
        );
        // Jump to second monitor's top center at t=150 -> dwell restarts from t=150
        assert_eq!(
            m.step(mk(right, 3200, 0, false), ms(150), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(mk(right, 3200, 0, false), ms(369), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(mk(right, 3200, 0, false), ms(370), DELAY),
            HoverAction::Trigger {
                point: Point { x: 3200, y: 0 }
            }
        );

        // Leave, then re-enter while fullscreen suppressed -> does not trigger even after exiting fullscreen until pointer leaves
        assert_eq!(
            m.step(mk(right, 3200, 50, false), ms(400), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(mk(right, 3200, 0, true), ms(500), DELAY),
            HoverAction::None
        );
        assert_eq!(
            m.step(mk(right, 3200, 0, false), ms(900), DELAY),
            HoverAction::None
        );
    }

    #[test]
    fn auto_close_honors_origin_bounds_grace_and_engaged_states() {
        let mut ac = HoverAutoCloseMachine::new(DEFAULT_AUTO_CLOSE_MARGIN_LOGICAL);
        let shelf = Rect::new(500, 0, 920, 206);
        let mk = |x, y, visible, by_hover, engaged| AutoCloseSample {
            cursor: Point { x, y },
            shelf_visible: visible,
            opened_by_hover: by_hover,
            engaged,
            shelf_rect: visible.then_some(shelf),
            monitor_rect: Some(FHD),
            edge: Edge::Top,
            scale: 1.0,
        };

        // Hotkey-opened shelf never auto-closes even when pointer is far outside.
        assert_eq!(
            ac.step(mk(960, 800, true, false, false), ms(0), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 800, true, false, false), ms(5000), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Disarmed);

        // Hover-opened shelf stays open while inside shelf or within 24px margin.
        assert_eq!(
            ac.step(mk(960, 100, true, true, false), ms(0), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 229, true, true, false), ms(100), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Watching);

        // Leaving bounds starts countdown; re-entering before 400ms cancels it.
        assert_eq!(
            ac.step(mk(960, 235, true, true, false), ms(200), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.state(),
            AutoCloseState::Leaving { left_at: ms(200) }
        );
        assert_eq!(
            ac.step(mk(960, 235, true, true, false), ms(550), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 180, true, true, false), ms(560), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Watching);

        // Engaged (search focused / menu / drag / send) pauses & clears leave timer even outside.
        assert_eq!(
            ac.step(mk(960, 600, true, true, false), ms(600), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 600, true, true, true), ms(900), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Watching);

        // Becoming un-engaged outside starts a FRESH 400ms grace period (does not close immediately).
        assert_eq!(
            ac.step(mk(960, 600, true, true, false), ms(1000), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 600, true, true, false), ms(1399), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 600, true, true, false), ms(1400), CLOSE_DELAY),
            AutoCloseAction::Close
        );
        assert_eq!(ac.state(), AutoCloseState::CloseRequested);

        // Does not emit duplicate Close while waiting for hide; resets once hidden.
        assert_eq!(
            ac.step(mk(960, 600, true, true, false), ms(1500), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(mk(960, 600, false, false, false), ms(1520), CLOSE_DELAY),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Disarmed);
    }

    #[test]
    fn shelf_visible_cancels_dwell_and_auto_close_waits_for_window_rect() {
        let mut m = HoverTriggerMachine::new(HoverBandConfig::default());
        // Start dwelling, then shelf opens externally (e.g. hotkey or arrival) while cursor is in band.
        assert_eq!(
            m.step(
                HoverSample {
                    cursor: Point { x: 960, y: 0 },
                    monitor: FHD,
                    work: FHD,
                    edge: Edge::Top,
                    scale: 1.0,
                    button_active: false,
                    suppressed: false,
                    shelf_visible: false,
                },
                ms(0),
                DELAY,
            ),
            HoverAction::None
        );
        assert!(m.is_dwelling());
        assert_eq!(
            m.step(
                HoverSample {
                    cursor: Point { x: 960, y: 0 },
                    monitor: FHD,
                    work: FHD,
                    edge: Edge::Top,
                    scale: 1.0,
                    button_active: false,
                    suppressed: false,
                    shelf_visible: true,
                },
                ms(100),
                DELAY,
            ),
            HoverAction::None
        );
        assert_eq!(m.state(), HoverState::TriggeredUntilExit);
        // Once shelf hides, cursor still at top center must not immediately re-trigger.
        assert_eq!(
            m.step(
                HoverSample {
                    cursor: Point { x: 960, y: 0 },
                    monitor: FHD,
                    work: FHD,
                    edge: Edge::Top,
                    scale: 1.0,
                    button_active: false,
                    suppressed: false,
                    shelf_visible: false,
                },
                ms(500),
                DELAY,
            ),
            HoverAction::None
        );

        // Auto-close waits quietly if shelf_rect is None (window still creating lazily)
        // and honors negative-origin secondary monitor DPI once rect appears.
        let mut ac = HoverAutoCloseMachine::new(DEFAULT_AUTO_CLOSE_MARGIN_LOGICAL);
        let left_mon = Rect::new(-2560, 0, 2560, 1440);
        let left_shelf = Rect::new(-1970, 0, 1380, 309); // 150% DPI -> margin 36px -> bottom 345
        assert_eq!(
            ac.step(
                AutoCloseSample {
                    cursor: Point { x: -1280, y: 900 },
                    shelf_visible: true,
                    opened_by_hover: true,
                    engaged: false,
                    shelf_rect: None,
                    monitor_rect: Some(left_mon),
                    edge: Edge::Top,
                    scale: 1.5,
                },
                ms(0),
                CLOSE_DELAY,
            ),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Watching);
        // Inside 36px margin (y=344) -> Watching
        assert_eq!(
            ac.step(
                AutoCloseSample {
                    cursor: Point { x: -1280, y: 344 },
                    shelf_visible: true,
                    opened_by_hover: true,
                    engaged: false,
                    shelf_rect: Some(left_shelf),
                    monitor_rect: Some(left_mon),
                    edge: Edge::Top,
                    scale: 1.5,
                },
                ms(100),
                CLOSE_DELAY,
            ),
            AutoCloseAction::None
        );
        assert_eq!(ac.state(), AutoCloseState::Watching);
        // Just outside 36px margin (y=345) -> starts leaving, closes after 400ms
        assert_eq!(
            ac.step(
                AutoCloseSample {
                    cursor: Point { x: -1280, y: 345 },
                    shelf_visible: true,
                    opened_by_hover: true,
                    engaged: false,
                    shelf_rect: Some(left_shelf),
                    monitor_rect: Some(left_mon),
                    edge: Edge::Top,
                    scale: 1.5,
                },
                ms(200),
                CLOSE_DELAY,
            ),
            AutoCloseAction::None
        );
        assert_eq!(
            ac.step(
                AutoCloseSample {
                    cursor: Point { x: -1280, y: 345 },
                    shelf_visible: true,
                    opened_by_hover: true,
                    engaged: false,
                    shelf_rect: Some(left_shelf),
                    monitor_rect: Some(left_mon),
                    edge: Edge::Top,
                    scale: 1.5,
                },
                ms(600),
                CLOSE_DELAY,
            ),
            AutoCloseAction::Close
        );
    }

    #[test]
    fn adaptive_poll_tiers_back_off_at_idle_and_accelerate_near_top() {
        assert_eq!(
            choose_poll_interval(false, false, false, ms(0), ms(500)),
            POLL_MOVING_FAR
        );
        assert_eq!(
            choose_poll_interval(false, false, false, ms(0), ms(2500)),
            POLL_IDLE_FAR
        );
        assert_eq!(
            choose_poll_interval(true, false, false, ms(0), ms(5000)),
            POLL_ACTIVE
        );
        assert_eq!(
            choose_poll_interval(false, true, false, ms(0), ms(5000)),
            POLL_ACTIVE
        );
        assert_eq!(
            choose_poll_interval(true, false, true, ms(0), ms(100)),
            POLL_IDLE_FAR
        );
    }

    #[test]
    fn poll_waits_end_at_the_dwell_or_grace_deadline() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        let dwelling = HoverState::Dwelling { entered_at: ms(1000), monitor };
        let leaving = AutoCloseState::Leaving { left_at: ms(2000) };
        let (open, close) = (ms(220), ms(400));

        assert_eq!(hover_deadline(dwelling, AutoCloseState::Disarmed, open, close), Some(ms(1220)));
        assert_eq!(hover_deadline(HoverState::Idle, leaving, open, close), Some(ms(2400)));
        assert_eq!(hover_deadline(dwelling, leaving, open, close), Some(ms(1220)));
        assert_eq!(
            hover_deadline(HoverState::TriggeredUntilExit, AutoCloseState::Watching, open, close),
            None
        );

        // 10 ms before the dwell ends, a 16 ms poll is cut to 10 ms; past it, to zero.
        assert_eq!(cap_poll_at_deadline(POLL_ACTIVE, Some(ms(1220)), ms(1210)), ms(10));
        assert_eq!(cap_poll_at_deadline(POLL_ACTIVE, Some(ms(1220)), ms(1230)), ms(0));
        // Far from the deadline, or none: the poll interval stands.
        assert_eq!(cap_poll_at_deadline(POLL_ACTIVE, Some(ms(2400)), ms(2000)), POLL_ACTIVE);
        assert_eq!(cap_poll_at_deadline(POLL_IDLE_FAR, None, ms(5000)), POLL_IDLE_FAR);
    }

    #[test]
    fn edge_bands_follow_the_shelf_edge_and_skip_taskbars_and_corners() {
        let cfg = HoverBandConfig::default();
        // No taskbar: the band hugs the physical edge, centered, 300 x 3.
        assert_eq!(
            hover_activation_band_on(FHD, FHD, Edge::Bottom, 1.0, cfg),
            Rect::new(810, 1077, 300, 3)
        );
        assert_eq!(
            hover_activation_band_on(FHD, FHD, Edge::Left, 1.0, cfg),
            Rect::new(0, 390, 3, 300)
        );
        assert_eq!(
            hover_activation_band_on(FHD, FHD, Edge::Right, 1.0, cfg),
            Rect::new(1917, 390, 3, 300)
        );
        // Top with the default arguments is unchanged.
        assert_eq!(
            hover_activation_band_on(FHD, FHD, Edge::Top, 1.0, cfg),
            hover_activation_band(FHD, 1.0, cfg)
        );

        // Bottom taskbar, bottom shelf: the band sits just above the taskbar (8 px deep, since
        // the pointer is not stopped there) and the taskbar's centered icons never open it.
        let work = Rect::new(0, 0, 1920, 1032);
        let band = hover_activation_band_on(FHD, work, Edge::Bottom, 1.0, cfg);
        assert_eq!(band, Rect::new(810, 1024, 300, 8));
        assert!(!band.contains(Point { x: 960, y: 1079 }));
        assert!(!band.contains(Point { x: 960, y: 1040 }));
        assert!(band.contains(Point { x: 960, y: 1031 }));

        // Left taskbar at 150%: band starts at the taskbar's inner edge, 12 px deep, 450 long.
        let mon = Rect::new(0, 0, 2560, 1440);
        let work = Rect::new(93, 0, 2467, 1440);
        let band = hover_activation_band_on(mon, work, Edge::Left, 1.5, cfg);
        assert_eq!(band, Rect::new(93, 495, 12, 450));

        // Corners are never part of any band.
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            let band = hover_activation_band_on(FHD, FHD, edge, 1.0, cfg);
            for corner in [
                Point { x: 0, y: 0 },
                Point { x: 1919, y: 0 },
                Point { x: 0, y: 1079 },
                Point { x: 1919, y: 1079 },
            ] {
                assert!(!band.contains(corner), "{edge:?} {corner:?}");
            }
        }
    }

    #[test]
    fn exit_and_approach_bands_mirror_the_top_logic_per_edge() {
        let cfg = HoverBandConfig::default();
        assert_eq!(
            hover_exit_band_on(FHD, FHD, Edge::Right, 1.0, cfg),
            Rect::new(1907, 380, 13, 320)
        );
        assert_eq!(
            hover_exit_band_on(FHD, FHD, Edge::Bottom, 1.0, cfg),
            Rect::new(800, 1067, 320, 13)
        );
        assert_eq!(
            hover_approach_band_on(FHD, FHD, Edge::Left, 1.0, cfg),
            Rect::new(0, 0, 120, 1080)
        );
        let work = Rect::new(0, 0, 1920, 1032);
        assert_eq!(
            hover_approach_band_on(FHD, work, Edge::Bottom, 1.0, cfg),
            Rect::new(0, 912, 1920, 120)
        );
    }

    #[test]
    fn dwell_triggers_on_a_side_edge() {
        let mut m = HoverTriggerMachine::new(HoverBandConfig::default());
        let sample = |x, y| HoverSample {
            cursor: Point { x, y },
            monitor: FHD,
            work: FHD,
            edge: Edge::Right,
            scale: 1.0,
            button_active: false,
            suppressed: false,
            shelf_visible: false,
        };
        // Resting at the top center does nothing for a right-edge shelf.
        assert_eq!(m.step(sample(960, 0), ms(0), DELAY), HoverAction::None);
        assert_eq!(m.step(sample(960, 0), ms(500), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);
        // Resting at the right edge's center does.
        assert_eq!(m.step(sample(1919, 540), ms(600), DELAY), HoverAction::None);
        assert_eq!(
            m.step(sample(1919, 541), ms(820), DELAY),
            HoverAction::Trigger {
                point: Point { x: 1919, y: 541 }
            }
        );
        // Leaving the exit band (13 px from the edge) re-arms.
        assert_eq!(m.step(sample(1900, 541), ms(900), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);
    }

    #[test]
    fn keep_open_bridges_to_the_mounted_edge() {
        // Right-edge shelf with a right taskbar between it and the monitor edge.
        let shelf = Rect::new(1546, 60, 312, 960);
        let keep = hover_keep_open_rect_on(shelf, Some(FHD), Edge::Right, 1.0, 24);
        assert_eq!(keep, Rect::new(1522, 36, 398, 1008));
        assert!(keep.contains(Point { x: 1919, y: 540 }));
        assert!(!keep.contains(Point { x: 1521, y: 540 }));
        // Bottom shelf reaches down to the monitor bottom; left shelf to its left.
        let keep = hover_keep_open_rect_on(Rect::new(500, 800, 920, 222), Some(FHD), Edge::Bottom, 1.0, 24);
        assert_eq!(keep.bottom(), 1080);
        assert_eq!(keep.y, 776);
        let keep = hover_keep_open_rect_on(Rect::new(70, 60, 312, 960), Some(FHD), Edge::Left, 1.0, 24);
        assert_eq!((keep.x, keep.right()), (0, 406));

        // The auto-close machine uses the edge: leaving to the left of a right-edge shelf closes.
        let mut m = HoverAutoCloseMachine::new(24);
        let sample = |x| AutoCloseSample {
            cursor: Point { x, y: 540 },
            shelf_visible: true,
            opened_by_hover: true,
            engaged: false,
            shelf_rect: Some(shelf),
            monitor_rect: Some(FHD),
            edge: Edge::Right,
            scale: 1.0,
        };
        assert_eq!(m.step(sample(1919), ms(0), CLOSE_DELAY), AutoCloseAction::None);
        assert_eq!(m.state(), AutoCloseState::Watching);
        assert_eq!(m.step(sample(1000), ms(10), CLOSE_DELAY), AutoCloseAction::None);
        assert_eq!(m.step(sample(1000), ms(410), CLOSE_DELAY), AutoCloseAction::Close);
    }

    #[test]
    fn top_overlay_hover_zone_is_limited_to_center_or_notch_and_guards_menus() {
        // Non-notched 1440x900 Mac: top overlay covers the menu bar, hover band is centered 300x3.
        let frame = Rect::new(0, -900, 1440, 900);
        let work = Rect::new(0, -875, 1440, 805);
        let overlay = crate::top_shelf_layout(frame, work, None);
        let cfg = top_overlay_hover_config(HoverBandConfig::default(), frame, None);
        let band = hover_activation_band_on(frame, overlay.bounds, Edge::Top, 1.0, cfg);
        assert_eq!(band, Rect::new(570, -900, 300, 3));
        // Menu items on the left and status icons on the right are outside the activation band.
        assert!(!band.contains(Point { x: 120, y: -900 }));
        assert!(!band.contains(Point { x: 569, y: -900 }));
        assert!(!band.contains(Point { x: 870, y: -900 }));
        assert!(!band.contains(Point { x: 1320, y: -900 }));
        // Top center is inside.
        assert!(band.contains(Point { x: 720, y: -900 }));

        // Notched MacBook Pro 14" (1512x982, 184x37 notch at x=664..848): band tightens to notch.
        let mbp_frame = Rect::new(0, -982, 1512, 982);
        let mbp_work = Rect::new(0, -945, 1512, 875);
        let cutout = crate::screen_top_cutout(mbp_frame, 37.0, (0.0, 664.0), (848.0, 664.0));
        let mbp_overlay = crate::top_shelf_layout(mbp_frame, mbp_work, cutout);
        let notch_cfg = top_overlay_hover_config(HoverBandConfig::default(), mbp_frame, cutout);
        let notch_band =
            hover_activation_band_on(mbp_frame, mbp_overlay.bounds, Edge::Top, 1.0, notch_cfg);
        assert_eq!(notch_band, Rect::new(664, -982, 184, 3));
        // Menu bar items just left or right of the camera housing never enter the band.
        assert!(!notch_band.contains(Point { x: 660, y: -982 }));
        assert!(!notch_band.contains(Point { x: 850, y: -982 }));
        assert!(notch_band.contains(Point { x: 756, y: -982 }));

        // Passing over the notch, holding a mouse button, or having an open menu all block opening.
        let mut m = HoverTriggerMachine::new(notch_cfg);
        let mk = |x, y, button_active, suppressed| HoverSample {
            cursor: Point { x, y },
            monitor: mbp_frame,
            work: mbp_overlay.bounds,
            edge: Edge::Top,
            scale: 1.0,
            button_active,
            suppressed,
            shelf_visible: false,
        };
        // Passing over briefly (< dwell) does not open.
        assert_eq!(m.step(mk(756, -982, false, false), ms(0), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(756, -982, false, false), ms(100), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(600, -982, false, false), ms(150), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);
        // Open menu suppresses trigger even after dwell time.
        assert_eq!(m.step(mk(756, -982, false, true), ms(200), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(756, -982, false, true), ms(600), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::SuppressedUntilExit);
        // Leave exit band to re-arm.
        assert_eq!(m.step(mk(756, -900, false, false), ms(650), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::Idle);
        // Mouse button down while dwelling cancels opening.
        assert_eq!(m.step(mk(756, -982, false, false), ms(700), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(756, -982, true, false), ms(800), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(756, -982, false, false), ms(1200), DELAY), HoverAction::None);
        assert_eq!(m.state(), HoverState::SuppressedUntilExit);
        // Leave exit band, then dwell cleanly -> opens.
        assert_eq!(m.step(mk(756, -900, false, false), ms(1250), DELAY), HoverAction::None);
        assert_eq!(m.step(mk(756, -982, false, false), ms(1300), DELAY), HoverAction::None);
        assert_eq!(
            m.step(mk(756, -982, false, false), ms(1520), DELAY),
            HoverAction::Trigger {
                point: Point { x: 756, y: -982 }
            }
        );
    }
}
