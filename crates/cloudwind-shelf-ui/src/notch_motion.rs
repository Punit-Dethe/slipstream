#[cfg(windows)]
use {
    crate::windows::{register_frame_driver, request_frame_for_handle, NotchSurface},
    cloudwind_platform::ShelfWindowHandle,
};
use {
    crate::{ShelfWindow, StatusNotch},
    slint::{ComponentHandle, Timer, TimerMode, Weak},
    std::{
        cell::{Cell, RefCell},
        rc::Rc,
        time::{Duration, Instant},
    },
};

#[cfg(windows)]
pub(crate) trait FrameDriver {
    fn is_running(&self) -> bool;
    fn advance_frame(&self, now: Instant);
}

#[cfg(windows)]
pub struct NotchMotion {
    ui: Weak<ShelfWindow>,
    state: RefCell<Motion>,
    surface: Rc<NotchSurface>,
    last_frame: Cell<Option<Instant>>,
    on_closed: Box<dyn Fn()>,
    on_settled: RefCell<Option<Box<dyn Fn()>>>,
}

#[cfg(windows)]
impl NotchMotion {
    pub fn new(
        ui: &ShelfWindow,
        surface: Rc<NotchSurface>,
        on_closed: impl Fn() + 'static,
    ) -> Rc<Self> {
        ui.set_motion_driven(true);
        let motion = Rc::new(Self {
            ui: ui.as_weak(),
            state: RefCell::new(Motion::default()),
            surface,
            last_frame: Cell::new(None),
            on_closed: Box::new(on_closed),
            on_settled: RefCell::new(None),
        });
        motion.surface.set_motion(Rc::downgrade(&motion));
        let weak = Rc::downgrade(&motion);
        ui.on_shelf_width_changed(move || {
            if let Some(motion) = weak.upgrade() {
                motion.resize();
            }
        });
        let weak = Rc::downgrade(&motion);
        ui.on_shelf_depth_changed(move || {
            if let Some(motion) = weak.upgrade() {
                motion.resize();
            }
        });
        motion
    }

    /// Optional callback invoked when an open motion settles (e.g. after shrinking from normal
    /// Shelf height into compact Paste Stack height, so the host can refit the layered HWND
    /// without clipping mid-animation).
    pub fn set_on_settled(&self, cb: impl Fn() + 'static) {
        *self.on_settled.borrow_mut() = Some(Box::new(cb));
    }

    /// Retarget from the current position and velocity. A fresh reveal starts from a pill.
    pub fn open(&self, reduced_motion: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.mapped {
            state.width = Spring::at(ui.get_shelf_along());
            state.depth = Spring::at(ui.get_shelf_depth());
        }
        state.open = true;
        state.closing_fade = false;
        state.mapped = true;
        state.reduced = reduced_motion;
        state.fade_target = 1.0;
        state.width.target = ui.get_shelf_along();
        state.depth.target = ui.get_shelf_depth();
        state.reveal.target = 1.0;
        if reduced_motion {
            state.reveal = Spring::at(1.0);
            state.width = Spring::at(state.width.target);
            state.depth = Spring::at(state.depth.target);
        }
        state.apply(&ui);
        drop(state);
        self.start();
    }

    pub fn close(&self) {
        self.close_with_preview(false);
    }

    pub fn close_with_preview(&self, has_preview: bool) {
        let mut state = self.state.borrow_mut();
        state.begin_close(has_preview);
        drop(state);
        self.start();
    }

    pub fn stop(&self) {
        self.last_frame.set(None);
        *self.state.borrow_mut() = Motion::default();
    }

    fn resize(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut state = self.state.borrow_mut();
        if !state.open {
            return;
        }
        state.width.target = ui.get_shelf_along();
        state.depth.target = ui.get_shelf_depth();
        if state.reduced {
            state.width = Spring::at(state.width.target);
            state.depth = Spring::at(state.depth.target);
            state.apply(&ui);
            drop(state);
            if let Some(cb) = self.on_settled.borrow().as_ref() {
                cb();
            }
            return;
        }
        drop(state);
        self.start();
    }

    fn start(&self) {
        if self.last_frame.get().is_none() {
            self.last_frame.set(Some(Instant::now()));
        }
        self.surface.request_frame();
    }

    pub(crate) fn is_running(&self) -> bool {
        self.last_frame.get().is_some()
    }

    pub(crate) fn advance_frame(&self, now: Instant) {
        let (Some(ui), Some(last)) = (self.ui.upgrade(), self.last_frame.get()) else {
            return;
        };
        // A compositor tick can already be queued when an idle spring retargets.
        let dt = now.saturating_duration_since(last).as_secs_f32();
        let mut state = self.state.borrow_mut();
        let settled = state.advance(dt);
        let closed = settled && !state.open;
        let open_settled = settled && state.open;
        self.last_frame.set((!settled).then_some(now.max(last)));
        state.apply(&ui);
        drop(state);
        if closed {
            self.stop();
            (self.on_closed)();
        } else if open_settled {
            if let Some(cb) = self.on_settled.borrow().as_ref() {
                cb();
            }
        }
    }
}

#[cfg(windows)]
impl FrameDriver for NotchMotion {
    fn is_running(&self) -> bool {
        NotchMotion::is_running(self)
    }

    fn advance_frame(&self, now: Instant) {
        NotchMotion::advance_frame(self, now);
    }
}

// ---------------------------------------------------------------------------
// F1: Quick Send drag-out box fade-in / fade-out (140 ms cubic ease-out)
// ---------------------------------------------------------------------------

const CARD_SEND_DURATION: f32 = 0.14;
/// The devices come out slowly enough to see where they come from, and go back faster.
const SPREAD_OPEN_DURATION: f32 = 0.25;
const SPREAD_CLOSE_DURATION: f32 = 0.18;

/// Smooth ease-out fade/slide state for the in-shelf Quick Send box (`CardSendZone`).
#[derive(Default)]
struct CardSendState {
    target: f32,
    value: f32,
    t: f32,
    running: bool,
    /// Starts and ends gently (the devices) instead of starting at full speed (the box).
    gentle: bool,
}

impl CardSendState {
    fn gentle() -> Self {
        Self {
            gentle: true,
            ..Self::default()
        }
    }

    fn set_target(&mut self, show: bool, reduced_motion: bool) -> bool {
        let target = if show { 1.0 } else { 0.0 };
        self.target = target;
        if reduced_motion {
            self.value = target;
            self.t = 1.0;
            self.running = false;
            return false;
        }
        if (self.value - target).abs() < 0.001 {
            self.value = target;
            self.t = 1.0;
            self.running = false;
            return false;
        }
        // Resume seamlessly from current visual progress without jumping.
        let linear_done = if self.gentle {
            inv_smoothstep(if show { self.value } else { 1.0 - self.value })
        } else if show {
            1.0 - (1.0 - self.value.clamp(0.0, 1.0)).cbrt()
        } else {
            1.0 - self.value.clamp(0.0, 1.0).cbrt()
        };
        self.t = linear_done.clamp(0.0, 1.0);
        self.running = true;
        true
    }

    fn snap(&mut self, value: f32) {
        self.target = value;
        self.value = value;
        self.t = 1.0;
        self.running = false;
    }

    /// Advance by `dt` seconds. Returns `true` when settled.
    fn advance(&mut self, dt: f32) -> bool {
        if !self.running {
            return true;
        }
        let duration = match (self.gentle, self.target >= 0.5) {
            (false, _) => CARD_SEND_DURATION,
            (true, true) => SPREAD_OPEN_DURATION,
            (true, false) => SPREAD_CLOSE_DURATION,
        };
        self.t = (self.t + dt.max(0.0) / duration).min(1.0);
        let eased = if self.gentle {
            self.t * self.t * (3.0 - 2.0 * self.t)
        } else {
            ease_out_cubic(self.t)
        };
        self.value = if self.target >= 0.5 {
            eased
        } else {
            1.0 - eased
        };
        if self.t >= 1.0 - 1e-4 {
            self.t = 1.0;
            self.value = self.target;
            self.running = false;
            true
        } else {
            false
        }
    }
}

/// Drives `ShelfWindow::card-send-reveal` on the DWM compositor clock (including during an OLE
/// `DoDragDrop` modal loop on Windows), with a timer fallback for non-Win32 windows.
pub(crate) struct CardSendMotion {
    ui: Weak<ShelfWindow>,
    state: RefCell<CardSendState>,
    /// How far the devices have come out of the box (`ShelfWindow::send-spread`).
    spread: RefCell<CardSendState>,
    last_frame: Cell<Option<Instant>>,
    compositor_backed: Cell<bool>,
    fallback_timer: Timer,
}

impl CardSendMotion {
    pub(crate) fn new(ui: &ShelfWindow) -> Rc<Self> {
        let motion = Rc::new(Self {
            ui: ui.as_weak(),
            state: RefCell::new(CardSendState::default()),
            spread: RefCell::new(CardSendState::gentle()),
            last_frame: Cell::new(None),
            compositor_backed: Cell::new(false),
            fallback_timer: Timer::default(),
        });
        #[cfg(windows)]
        if let Ok(handle) = ShelfWindowHandle::from_window(&ui.window().window_handle()) {
            let weak: std::rc::Weak<dyn FrameDriver> =
                Rc::downgrade(&motion) as std::rc::Weak<dyn FrameDriver>;
            if register_frame_driver(&handle, weak) {
                motion.compositor_backed.set(true);
            }
        }
        motion
    }

    pub(crate) fn show(self: &Rc<Self>, reduced_motion: bool) {
        self.set_target(true, reduced_motion);
    }

    /// Open the box into its devices, or fold them back.
    pub(crate) fn spread(self: &Rc<Self>, open: bool, reduced_motion: bool) {
        self.spread.borrow_mut().set_target(open, reduced_motion);
        self.publish();
        self.run();
    }

    fn publish(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_card_send_reveal(self.state.borrow().value);
            ui.set_send_spread(self.spread.borrow().value);
        }
    }

    pub(crate) fn hide(self: &Rc<Self>, reduced_motion: bool) {
        self.set_target(false, reduced_motion);
    }

    pub(crate) fn snap_hidden(&self) {
        self.fallback_timer.stop();
        self.last_frame.set(None);
        self.state.borrow_mut().snap(0.0);
        self.spread.borrow_mut().snap(0.0);
        self.publish();
    }

    fn set_target(self: &Rc<Self>, show: bool, reduced_motion: bool) {
        self.state.borrow_mut().set_target(show, reduced_motion);
        self.publish();
        self.run();
    }

    fn run(self: &Rc<Self>) {
        if !self.moving() {
            self.fallback_timer.stop();
            self.last_frame.set(None);
            return;
        }
        if self.last_frame.get().is_none() {
            self.last_frame.set(Some(Instant::now()));
        }
        if self.compositor_backed.get() {
            #[cfg(windows)]
            if let Some(ui) = self.ui.upgrade() {
                if let Ok(handle) = ShelfWindowHandle::from_window(&ui.window().window_handle()) {
                    request_frame_for_handle(&handle);
                }
            }
        } else {
            let weak = Rc::downgrade(self);
            self.fallback_timer
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    if let Some(motion) = weak.upgrade() {
                        motion.advance_frame(Instant::now());
                    }
                });
        }
    }

    // Read by the Windows platform's compositor frame loop.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn is_running(&self) -> bool {
        self.moving()
    }

    fn moving(&self) -> bool {
        self.state.borrow().running || self.spread.borrow().running
    }

    fn advance(&self, dt: f32) -> bool {
        let box_settled = self.state.borrow_mut().advance(dt);
        let spread_settled = self.spread.borrow_mut().advance(dt);
        self.publish();
        box_settled && spread_settled
    }

    pub(crate) fn advance_frame(&self, now: Instant) {
        let Some(last) = self.last_frame.get() else {
            return;
        };
        let dt = now.saturating_duration_since(last).as_secs_f32();
        let settled = self.advance(dt);
        if settled {
            self.last_frame.set(None);
            self.fallback_timer.stop();
        } else {
            self.last_frame.set(Some(now.max(last)));
        }
    }

    /// Deterministically advance by `dt` (for tests and mid-fade screenshots).
    pub(crate) fn step(&self, dt: Duration) -> bool {
        self.fallback_timer.stop();
        self.last_frame.set(None);
        !self.advance(dt.as_secs_f32())
    }
}

#[cfg(windows)]
impl FrameDriver for CardSendMotion {
    fn is_running(&self) -> bool {
        CardSendMotion::is_running(self)
    }

    fn advance_frame(&self, now: Instant) {
        CardSendMotion::advance_frame(self, now);
    }
}

// ---------------------------------------------------------------------------
// F5: StatusNotch compositor-clocked smooth open / close (250 ms / 200 ms)
// ---------------------------------------------------------------------------

/// Duration of the status notch open slide + fade + scale.
pub const STATUS_NOTCH_OPEN_SECS: f32 = 0.25;
/// Duration of the status notch close slide + fade + scale.
pub const STATUS_NOTCH_CLOSE_SECS: f32 = 0.20;
const STATUS_NOTCH_TICK_DELAY_SECS: f32 = 0.12;
const STATUS_NOTCH_TICK_SECS: f32 = 0.22;

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn inv_smoothstep(v: f32) -> f32 {
    0.5 - ((1.0 - 2.0 * v.clamp(0.0, 1.0)).asin() / 3.0).sin()
}

fn inv_ease_out_cubic(v: f32) -> f32 {
    1.0 - (1.0 - v.clamp(0.0, 1.0)).cbrt()
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn inv_ease_in_out_cubic(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v < 0.5 {
        (v / 4.0).cbrt()
    } else {
        1.0 - ((1.0 - v) * 2.0).cbrt() / 2.0
    }
}

#[derive(Default)]
struct StatusNotchState {
    open: bool,
    reduced: bool,
    progress: f32,
    t: f32,
    body_running: bool,
    tick_elapsed: f32,
    tick: f32,
    tick_running: bool,
}

impl StatusNotchState {
    fn begin_open(&mut self, reduced: bool) {
        self.open = true;
        self.reduced = reduced;
        if reduced {
            self.progress = 1.0;
            self.t = 1.0;
            self.body_running = false;
            self.tick = 1.0;
            self.tick_elapsed = STATUS_NOTCH_TICK_DELAY_SECS + STATUS_NOTCH_TICK_SECS;
            self.tick_running = false;
            return;
        }
        if self.progress >= 0.999 {
            self.progress = 1.0;
            self.t = 1.0;
            self.body_running = false;
        } else {
            // Invert open curve so mid-close retargeting resumes without a jump.
            self.t = inv_ease_out_cubic(self.progress);
            self.body_running = true;
        }
        // Replay the tick cleanly when opening or retargeting to a fresh notice.
        self.tick = 0.0;
        self.tick_elapsed = if self.progress >= 0.999 {
            STATUS_NOTCH_TICK_DELAY_SECS
        } else {
            0.0
        };
        self.tick_running = true;
    }

    fn morph_in_place(&mut self, reduced: bool) {
        self.reduced = reduced;
        if reduced {
            self.tick = 1.0;
            self.tick_elapsed = STATUS_NOTCH_TICK_DELAY_SECS + STATUS_NOTCH_TICK_SECS;
            self.tick_running = false;
            return;
        }
        // Replay only the icon wipe in place without touching `open` or `progress`.
        self.tick = 0.0;
        self.tick_elapsed = STATUS_NOTCH_TICK_DELAY_SECS;
        self.tick_running = true;
    }

    fn begin_close(&mut self) -> bool {
        self.open = false;
        self.tick_running = false;
        if self.reduced || self.progress <= 0.001 {
            self.progress = 0.0;
            self.t = 1.0;
            self.body_running = false;
            return true;
        }
        // `progress = 1 - ease_in_out_cubic(t)` -> invert `1 - progress`.
        self.t = inv_ease_in_out_cubic(1.0 - self.progress);
        self.body_running = true;
        false
    }

    fn is_running(&self) -> bool {
        self.body_running || self.tick_running
    }

    /// Advance by `dt` seconds. Returns `(settled, closed)`.
    fn advance(&mut self, dt: f32) -> (bool, bool) {
        let dt = dt.max(0.0);
        if self.body_running {
            let dur = if self.open {
                STATUS_NOTCH_OPEN_SECS
            } else {
                STATUS_NOTCH_CLOSE_SECS
            };
            self.t = (self.t + dt / dur).min(1.0);
            self.progress = if self.open {
                ease_out_cubic(self.t)
            } else {
                1.0 - ease_in_out_cubic(self.t)
            };
            if self.t >= 1.0 - 1e-4 {
                self.t = 1.0;
                self.progress = if self.open { 1.0 } else { 0.0 };
                self.body_running = false;
            }
        }
        if self.tick_running {
            self.tick_elapsed += dt;
            let raw = ((self.tick_elapsed - STATUS_NOTCH_TICK_DELAY_SECS) / STATUS_NOTCH_TICK_SECS)
                .clamp(0.0, 1.0);
            self.tick = ease_out_cubic(raw);
            if raw >= 1.0 {
                self.tick = 1.0;
                self.tick_running = false;
            }
        }
        let settled = !self.is_running();
        let closed = settled && !self.open;
        (settled, closed)
    }

    fn apply(&self, ui: &StatusNotch) {
        ui.set_driven_progress(self.progress);
        ui.set_driven_tick(self.tick);
    }
}

/// Compositor-clocked open/close motion for [`StatusNotch`], matching [`NotchMotion`]'s
/// DWM-vsynced architecture inside a fixed-size layered window.
pub struct StatusNotchMotion {
    ui: Weak<StatusNotch>,
    state: RefCell<StatusNotchState>,
    last_frame: Cell<Option<Instant>>,
    compositor_backed: Cell<bool>,
    fallback_timer: Timer,
    on_closed: Box<dyn Fn()>,
}

impl StatusNotchMotion {
    pub fn new(ui: &StatusNotch, on_closed: impl Fn() + 'static) -> Rc<Self> {
        ui.set_motion_driven(true);
        ui.set_driven_progress(0.0);
        ui.set_driven_tick(0.0);
        let motion = Rc::new(Self {
            ui: ui.as_weak(),
            state: RefCell::new(StatusNotchState::default()),
            last_frame: Cell::new(None),
            compositor_backed: Cell::new(false),
            fallback_timer: Timer::default(),
            on_closed: Box::new(on_closed),
        });
        #[cfg(windows)]
        if let Ok(handle) = ShelfWindowHandle::from_window(&ui.window().window_handle()) {
            let weak: std::rc::Weak<dyn FrameDriver> =
                Rc::downgrade(&motion) as std::rc::Weak<dyn FrameDriver>;
            if register_frame_driver(&handle, weak) {
                motion.compositor_backed.set(true);
            }
        }
        motion
    }

    pub fn open(self: &Rc<Self>, reduced_motion: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let running = {
            let mut st = self.state.borrow_mut();
            st.begin_open(reduced_motion);
            st.apply(&ui);
            st.is_running()
        };
        ui.set_shown(true);
        if running {
            self.start();
        } else {
            self.fallback_timer.stop();
            self.last_frame.set(None);
        }
    }

    /// Replay the completion badge animation in place while keeping the notch body steady
    /// (never restarts or interrupts the open/close body motion).
    pub fn morph_in_place(self: &Rc<Self>, reduced_motion: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let running = {
            let mut st = self.state.borrow_mut();
            st.morph_in_place(reduced_motion);
            st.apply(&ui);
            st.is_running()
        };
        if running {
            self.start();
        }
    }

    pub fn is_opening(&self) -> bool {
        let st = self.state.borrow();
        st.open && st.body_running
    }

    pub fn is_closing(&self) -> bool {
        let st = self.state.borrow();
        !st.open && st.body_running
    }

    pub fn close(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let immediate = {
            let mut st = self.state.borrow_mut();
            let immediate = st.begin_close();
            st.apply(&ui);
            immediate
        };
        ui.set_shown(false);
        if immediate {
            self.stop();
            (self.on_closed)();
        } else {
            self.start();
        }
    }

    pub fn stop(&self) {
        self.fallback_timer.stop();
        self.last_frame.set(None);
        *self.state.borrow_mut() = StatusNotchState::default();
    }

    fn start(self: &Rc<Self>) {
        if self.last_frame.get().is_none() {
            self.last_frame.set(Some(Instant::now()));
        }
        if self.compositor_backed.get() {
            #[cfg(windows)]
            if let Some(ui) = self.ui.upgrade() {
                if let Ok(handle) = ShelfWindowHandle::from_window(&ui.window().window_handle()) {
                    request_frame_for_handle(&handle);
                }
            }
        } else {
            let weak = Rc::downgrade(self);
            self.fallback_timer
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    if let Some(motion) = weak.upgrade() {
                        motion.advance_frame(Instant::now());
                    }
                });
        }
    }

    pub fn is_running(&self) -> bool {
        self.state.borrow().is_running()
    }

    pub(crate) fn advance_frame(&self, now: Instant) {
        let (Some(ui), Some(last)) = (self.ui.upgrade(), self.last_frame.get()) else {
            return;
        };
        let dt = now.saturating_duration_since(last).as_secs_f32();
        let (settled, closed) = {
            let mut st = self.state.borrow_mut();
            let res = st.advance(dt);
            st.apply(&ui);
            res
        };
        if settled {
            self.last_frame.set(None);
            self.fallback_timer.stop();
        } else {
            self.last_frame.set(Some(now.max(last)));
        }
        if closed {
            self.stop();
            (self.on_closed)();
        }
    }

    /// Deterministically advance by `dt` (for tests and mid-animation screenshots).
    pub fn step(&self, dt: Duration) -> bool {
        self.fallback_timer.stop();
        self.last_frame.set(None);
        let Some(ui) = self.ui.upgrade() else {
            return false;
        };
        let (settled, closed) = {
            let mut st = self.state.borrow_mut();
            let res = st.advance(dt.as_secs_f32());
            st.apply(&ui);
            res
        };
        if closed {
            self.stop();
            (self.on_closed)();
        }
        !settled
    }
}

#[cfg(windows)]
impl FrameDriver for StatusNotchMotion {
    fn is_running(&self) -> bool {
        StatusNotchMotion::is_running(self)
    }

    fn advance_frame(&self, now: Instant) {
        StatusNotchMotion::advance_frame(self, now);
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Motion {
    #[cfg(windows)]
    mapped: bool,
    open: bool,
    reduced: bool,
    closing_fade: bool,
    reveal: Spring,
    width: Spring,
    depth: Spring,
    fade: f32,
    fade_target: f32,
}

#[cfg(any(windows, test))]
impl Motion {
    fn begin_close(&mut self, has_preview: bool) {
        self.open = false;
        self.closing_fade = has_preview;
        if has_preview && !self.reduced {
            self.fade = 1.0;
        }
        self.reveal.target = 0.0;
        self.fade_target = 0.0;
    }

    fn advance(&mut self, dt: f32) -> bool {
        if self.reduced || self.closing_fade {
            let diff = self.fade_target - self.fade;
            self.fade += diff.clamp(-dt / 0.12, dt / 0.12);
            return self.fade == self.fade_target;
        }

        let (omega, damping) = if self.open { (28.0, 0.75) } else { (36.0, 1.0) };
        self.reveal.advance(dt, omega, damping);
        if self.reveal.value < 0.0 {
            self.reveal.value = 0.0;
            self.reveal.velocity = 0.0;
        }
        self.width.advance(dt, 28.0, 0.75);
        self.depth.advance(dt, 28.0, 0.92);
        let reveal_done = self.reveal.settle(0.004, 0.12);
        let width_done = self.width.settle(0.7, 24.0);
        let depth_done = self.depth.settle(0.7, 24.0);
        reveal_done && ((width_done && depth_done) || !self.open)
    }

    #[cfg(windows)]
    fn apply(&self, ui: &ShelfWindow) {
        ui.set_notch_reveal(self.reveal.value);
        ui.set_notch_width(self.width.value);
        ui.set_notch_depth(self.depth.value);
        ui.set_notch_opacity(if self.reduced || self.closing_fade {
            self.fade
        } else {
            1.0
        });
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
}

#[cfg(any(windows, test))]
impl Spring {
    fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
        }
    }

    /// Exact solution of x'' + 2 ζω x' + ω²(x - target) = 0 for a fixed target
    /// during this frame. It remains stable after skipped frames or modal dispatch.
    fn advance(&mut self, dt: f32, omega: f32, damping: f32) {
        let displacement = self.value - self.target;
        let decay = omega * damping;
        let envelope = (-decay * dt).exp();
        let slope = self.velocity + decay * displacement;
        let (next, derivative) = if damping == 1.0 {
            (displacement + slope * dt, slope)
        } else {
            let frequency = omega * (1.0 - damping * damping).sqrt();
            let (sin, cos) = (frequency * dt).sin_cos();
            (
                displacement * cos + slope * sin / frequency,
                -displacement * frequency * sin + slope * cos,
            )
        };
        self.value = self.target + next * envelope;
        self.velocity = (derivative - decay * next) * envelope;
    }

    fn settle(&mut self, distance: f32, velocity: f32) -> bool {
        if (self.value - self.target).abs() < distance && self.velocity.abs() < velocity {
            *self = Self::at(self.target);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_overshoots_and_settles_then_close_shrinks_monotonically() {
        let mut motion = Motion {
            open: true,
            reveal: Spring {
                target: 1.0,
                ..Spring::default()
            },
            ..Motion::default()
        };
        let mut peak = 0.0f32;
        let mut done = false;
        for _ in 0..27 {
            done = motion.advance(1.0 / 60.0);
            peak = peak.max(motion.reveal.value);
        }
        assert!(done && (1.02..1.04).contains(&peak));

        motion.begin_close(false);
        let mut previous = 1.0;
        for _ in 0..18 {
            done = motion.advance(1.0 / 60.0);
            assert!((0.0..=previous).contains(&motion.reveal.value));
            previous = motion.reveal.value;
        }
        assert!(done && previous == 0.0);
    }

    #[test]
    fn close_with_preview_fades_without_moving_the_notch() {
        let mut motion = Motion {
            open: true,
            reveal: Spring::at(0.9),
            width: Spring::at(512.0),
            ..Motion::default()
        };
        motion.begin_close(true);
        assert!(!motion.advance(0.06));
        assert_eq!(motion.fade, 0.5);
        assert_eq!(motion.reveal.value, 0.9);
        assert_eq!(motion.width.value, 512.0);
        assert!(motion.advance(0.06));
        assert_eq!(motion.fade, 0.0);
    }

    #[test]
    fn card_send_fades_in_and_out_smoothly_and_reverses_without_jump() {
        let mut st = CardSendState::default();
        assert!(st.set_target(true, false));
        assert_eq!(st.value, 0.0);

        // Monotonic cubic ease-out over 140 ms.
        let mut prev = 0.0f32;
        for _ in 0..8 {
            st.advance(1.0 / 60.0);
            assert!(st.value > prev && st.value <= 1.0);
            prev = st.value;
        }
        assert!(st.advance(0.05));
        assert_eq!(st.value, 1.0);
        assert!(!st.running);

        // Reverse mid-close without jumping.
        assert!(st.set_target(false, false));
        assert!(!st.advance(0.07));
        let mid = st.value;
        assert!(mid > 0.05 && mid < 0.95);
        assert!(st.set_target(true, false));
        assert!((st.value - mid).abs() < 0.001, "reversing must not jump");
        assert!(st.advance(0.20));
        assert_eq!(st.value, 1.0);

        // Reduced motion snaps immediately.
        assert!(!st.set_target(false, true));
        assert_eq!(st.value, 0.0);
    }

    #[test]
    fn status_notch_opens_smoothly_in_250ms_closes_monotonically_in_200ms_and_retargets() {
        let mut st = StatusNotchState::default();
        st.begin_open(false);
        assert_eq!(st.progress, 0.0);
        assert_eq!(st.tick, 0.0);
        assert!(st.is_running());

        // Advance 250 ms in 60 Hz steps: body reaches 1.0 monotonically with no overshoot.
        let mut prev = 0.0f32;
        for _ in 0..15 {
            st.advance(1.0 / 60.0);
            assert!(st.progress >= prev && st.progress <= 1.0);
            prev = st.progress;
        }
        assert_eq!(st.progress, 1.0);
        assert!(!st.body_running);
        assert!(st.tick > 0.0 && st.tick < 1.0, "tick still drawing after body opens");

        // Finish tick draw.
        let (settled, closed) = st.advance(0.20);
        assert!(settled && !closed);
        assert_eq!(st.tick, 1.0);

        // Close monotonically over 200 ms (no overshoot stall).
        assert!(!st.begin_close());
        let mut prev = 1.0f32;
        let mut closed = false;
        for _ in 0..12 {
            let (_, c) = st.advance(1.0 / 60.0);
            assert!(st.progress <= prev && st.progress >= 0.0);
            prev = st.progress;
            closed = c;
        }
        assert!(closed && st.progress == 0.0);

        // Retarget mid-close resumes smoothly from the exact current progress.
        st.begin_open(true);
        assert_eq!(st.progress, 1.0);
        st.reduced = false;
        assert!(!st.begin_close());
        st.advance(0.10);
        let mid = st.progress;
        assert!((mid - 0.5).abs() < 0.02);
        st.begin_open(false);
        assert!((st.progress - mid).abs() < 0.001);
        let before = st.progress;
        st.advance(0.016);
        assert!(st.progress > before, "retargeting mid-close must immediately move back toward 1");
    }

    #[test]
    fn all_motions_settle_at_same_wall_clock_speed_from_60hz_to_240hz() {
        let rates = [60.0f32, 90.0, 120.0, 144.0, 165.0, 240.0];
        let mut notch_open_times = Vec::new();
        let mut notch_close_times = Vec::new();

        for hz in rates {
            let dt = 1.0 / hz;

            // 1. Shelf open spring
            let mut motion = Motion {
                open: true,
                reveal: Spring { target: 1.0, ..Spring::default() },
                width: Spring::at(920.0),
                ..Motion::default()
            };
            let mut elapsed = 0.0f32;
            while !motion.advance(dt) {
                elapsed += dt;
                assert!(elapsed < 1.0, "open spring hung at {hz} Hz");
            }
            notch_open_times.push(elapsed);

            // 2. Shelf close spring
            motion.begin_close(false);
            let mut close_elapsed = 0.0f32;
            while !motion.advance(dt) {
                close_elapsed += dt;
                assert!(close_elapsed < 1.0, "close spring hung at {hz} Hz");
            }
            notch_close_times.push(close_elapsed);

            // 3. CardSendState (140 ms)
            let mut send = CardSendState::default();
            assert!(send.set_target(true, false));
            let mut send_elapsed = 0.0f32;
            while !send.advance(dt) {
                send_elapsed += dt;
                assert!(send_elapsed < 0.5, "CardSend hung at {hz} Hz");
            }
            assert!(
                (send_elapsed - CARD_SEND_DURATION).abs() <= dt + 0.002,
                "CardSend @ {hz} Hz took {send_elapsed:.4}s (expected ~{CARD_SEND_DURATION}s)"
            );

            // 4. StatusNotchState (250 ms open + tick to 340 ms, 200 ms close)
            let mut sn = StatusNotchState::default();
            sn.begin_open(false);
            let mut sn_open = 0.0f32;
            while !sn.advance(dt).0 {
                sn_open += dt;
                assert!(sn_open < 1.0, "StatusNotch open hung at {hz} Hz");
            }
            let expected_sn = STATUS_NOTCH_TICK_DELAY_SECS + STATUS_NOTCH_TICK_SECS;
            assert!(
                (sn_open - expected_sn).abs() <= dt + 0.002,
                "StatusNotch open @ {hz} Hz took {sn_open:.4}s (expected ~{expected_sn}s)"
            );
            assert!(!sn.begin_close());
            let mut sn_close = 0.0f32;
            while !sn.advance(dt).1 {
                sn_close += dt;
                assert!(sn_close < 1.0, "StatusNotch close hung at {hz} Hz");
            }
            assert!(
                (sn_close - STATUS_NOTCH_CLOSE_SECS).abs() <= dt + 0.002,
                "StatusNotch close @ {hz} Hz took {sn_close:.4}s (expected ~{STATUS_NOTCH_CLOSE_SECS}s)"
            );
        }

        // Across 60..240 Hz, open/close spring settle times must stay within one 60 Hz frame (~17 ms).
        let open_min = notch_open_times.iter().copied().fold(f32::INFINITY, f32::min);
        let open_max = notch_open_times.iter().copied().fold(0.0f32, f32::max);
        assert!(
            open_max - open_min <= 0.020,
            "open spring drifted across refresh rates: {notch_open_times:?}"
        );
        let close_min = notch_close_times.iter().copied().fold(f32::INFINITY, f32::min);
        let close_max = notch_close_times.iter().copied().fold(0.0f32, f32::max);
        assert!(
            close_max - close_min <= 0.020,
            "close spring drifted across refresh rates: {notch_close_times:?}"
        );
    }
}
