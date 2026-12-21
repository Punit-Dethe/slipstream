//! The status notch on macOS and Linux (X11): a small borderless window created on demand when a
//! capture / screenshot shortcut reports back while the shelf is closed, and destroyed once it
//! retracts (no window, renderer or timer survives at idle). The Windows host has its own
//! layered-window notch with the same scheduler.
//!
//! While Paste Stack collect mode is on, the same window is pinned down in stack mode as the
//! stack panel ([`stack_panel`]); status notices wait until it retracts.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use cloudwind_shelf_core::CategoryId;
use cloudwind_shelf_ui::{
    configure_stack_panel, configure_status_notch, configure_status_notch_theme,
    slint::{self, ComponentHandle, Timer},
    NotchAction, NotchEvent, StackPanelView, StatusNotch, StatusNotchMotion, StatusNotchScheduler,
    StatusNotice, ThemeMode,
};

use super::{capture_notice, CaptureTargets};
use crate::{
    runtime::{BackgroundWorkGuard, Runtime},
    shelf_runtime::{CaptureFeedback, IncomingPairNotice},
};

/// Host hooks: place the notch window at the top centre, open a collection on click, and whether
/// the shelf itself is open.
pub(super) struct Hooks {
    pub(super) place: Box<dyn Fn(&StatusNotch) -> Result<()>>,
    pub(super) open: Box<dyn Fn(Option<CategoryId>)>,
    pub(super) shelf_open: Box<dyn Fn() -> bool>,
    /// Runs once the window is shown: native styling (no activation, always on top).
    pub(super) after_show: Box<dyn Fn(&StatusNotch)>,
    /// Resolves the current shelf theme (Dark/Light) for the status notch.
    pub(super) theme: Box<dyn Fn() -> ThemeMode>,
}

struct NotchWindow {
    ui: StatusNotch,
    motion: Rc<StatusNotchMotion>,
    /// Holds idle memory release until the notch has retracted and been destroyed.
    _work: BackgroundWorkGuard,
}

struct Presenter {
    runtime: Arc<Runtime>,
    hooks: Hooks,
    scheduler: RefCell<StatusNotchScheduler>,
    window: RefCell<Option<NotchWindow>>,
    generation: Cell<u64>,
    targets: RefCell<CaptureTargets>,
    /// The window is collect mode's pinned stack panel.
    stack_pinned: Cell<bool>,
}

thread_local! {
    static PRESENTER: RefCell<Option<Rc<Presenter>>> = const { RefCell::new(None) };
}

fn with_presenter(f: impl FnOnce(&Presenter)) {
    if let Some(presenter) = PRESENTER.with_borrow(Clone::clone) {
        f(&presenter);
    }
}

/// Install on the UI thread (once, with the desktop shelf).
pub(super) fn install(runtime: Arc<Runtime>, hooks: Hooks) {
    PRESENTER.with_borrow_mut(|slot| {
        *slot = Some(Rc::new(Presenter {
            runtime,
            hooks,
            scheduler: RefCell::new(StatusNotchScheduler::new()),
            window: RefCell::new(None),
            generation: Cell::new(0),
            targets: RefCell::new(CaptureTargets::default()),
            stack_pinned: Cell::new(false),
        }))
    });
}

pub(super) fn uninstall() {
    dismiss();
    PRESENTER.with_borrow_mut(Option::take);
}

/// Report a capture result (UI thread). With the shelf open the new card, or a toast via
/// `toast`, is the feedback instead.
pub(super) fn download_notice(event: NotchEvent) {
    with_presenter(|presenter| {
        if !(presenter.hooks.shelf_open)() {
            presenter.push(event);
        }
    });
}

pub(super) fn feedback(feedback: CaptureFeedback, toast: impl FnOnce(String)) {
    with_presenter(|presenter| {
        if (presenter.hooks.shelf_open)() {
            if let Some(message) = super::capture_toast(&feedback) {
                toast(message);
            }
            return;
        }
        let (notice, device) = capture_notice(&feedback);
        presenter
            .targets
            .borrow_mut()
            .remember(&device, feedback.target.clone());
        presenter.push(NotchEvent::Single {
            notice,
            device,
            item: None,
        });
    });
}

/// Announce a cloud device request in the existing notch.
pub(super) fn device_request(name: String, toast: impl FnOnce(String)) {
    with_presenter(|presenter| {
        if (presenter.hooks.shelf_open)() {
            toast(cloudwind_shelf_ui::status_notch_text(StatusNotice::DeviceRequest, &name).0);
        } else {
            presenter.push(NotchEvent::Single {
                notice: StatusNotice::DeviceRequest,
                device: name,
                item: None,
            });
        }
    });
}

/// Show or end an incoming pairing code (UI thread), also with the shelf switched off. With the
/// shelf open it is a `toast` first, and the notch once the shelf closes.
pub(super) fn incoming_pair(notice: Option<IncomingPairNotice>, toast: impl FnOnce(String)) {
    with_presenter(|presenter| {
        let pair = super::pair_for_notch(notice.as_ref());
        let now = Instant::now();
        if let Some(shown) = pair.as_ref().filter(|_| (presenter.hooks.shelf_open)()) {
            toast(super::pair_toast(shown));
            presenter.scheduler.borrow_mut().hold_pair(pair, now);
            return;
        }
        let action = presenter.scheduler.borrow_mut().set_pair(pair, now, false);
        presenter.apply(action);
    });
}

/// The shelf closed: show a pairing code that is still waiting.
pub(super) fn resume_pair() {
    with_presenter(|presenter| {
        if (presenter.hooks.shelf_open)() || presenter.stack_pinned.get() {
            return;
        }
        let action = presenter.scheduler.borrow_mut().resume_pair(Instant::now(), false);
        presenter.apply(action);
    });
}

/// Paste Stack collect mode's legacy status-notch panel (retained for compatibility while the
/// desktop hosts use the live compact `ShelfWindow` in `ShelfMode::Stack`).
#[allow(dead_code)]
pub(super) fn stack_panel(view: Option<StackPanelView>) {
    with_presenter(|presenter| {
        let Some(view) = view else {
            if presenter.stack_pinned.replace(false) {
                presenter.generation.set(presenter.generation.get() + 1);
                let motion = presenter.window.borrow().as_ref().map(|w| w.motion.clone());
                match motion {
                    Some(motion) => motion.close(),
                    None => close_finished(),
                }
            }
            return;
        };
        if !presenter.enabled() || (presenter.hooks.shelf_open)() {
            return;
        }
        if presenter.stack_pinned.get() {
            if let Some(window) = presenter.window.borrow().as_ref() {
                if window.ui.get_stack_mode() && window.ui.get_shown() {
                    configure_stack_panel(&window.ui, &view, false);
                    return;
                }
            }
        }
        // A status notice showing now makes way: the panel takes the notch window.
        presenter.generation.set(presenter.generation.get() + 1);
        presenter.scheduler.borrow_mut().dismiss_all();
        presenter.destroy();
        match presenter.create(|ui| configure_stack_panel(ui, &view, false)) {
            Ok(window) => {
                *presenter.window.borrow_mut() = Some(window);
                presenter.stack_pinned.set(true);
            }
            Err(error) => presenter
                .runtime
                .record_error(format!("Paste stack panel unavailable: {error:#}")),
        }
    });
}

/// The shelf opened: the notch makes way at once.
pub(super) fn dismiss() {
    with_presenter(|presenter| {
        presenter.generation.set(presenter.generation.get() + 1);
        presenter.scheduler.borrow_mut().dismiss_all();
        presenter.destroy();
    });
}

impl Presenter {
    fn enabled(&self) -> bool {
        self.runtime.with_shelf_settings(|s| s.enabled)
    }

    /// Notices belong to the shelf; a pairing code shows even with the shelf off.
    fn notch_enabled(&self) -> bool {
        let scheduler = self.scheduler.borrow();
        self.enabled()
            || scheduler.pair_pending(Instant::now())
            || scheduler
                .active_presentation()
                .is_some_and(|shown| shown.notice == StatusNotice::DeviceRequest)
    }

    fn push(&self, event: NotchEvent) {
        // The pinned stack panel owns the notch window while collect mode is on.
        let request = matches!(
            &event,
            NotchEvent::Single {
                notice: StatusNotice::DeviceRequest,
                ..
            }
        );
        if (!self.enabled() && !request) || self.stack_pinned.get() {
            return;
        }
        let action = self
            .scheduler
            .borrow_mut()
            .push(event, Instant::now(), false);
        self.apply(action);
    }

    fn destroy(&self) {
        self.stack_pinned.set(false);
        if let Some(window) = self.window.borrow_mut().take() {
            window.motion.stop();
            let _ = window.ui.hide();
        }
    }

    fn apply(&self, action: NotchAction) {
        match action {
            NotchAction::Open { presentation, hold } => {
                self.destroy();
                match self.create(|ui| {
                    configure_status_notch(ui, presentation.notice, &presentation.device, false)
                }) {
                    Ok(window) => {
                        *self.window.borrow_mut() = Some(window);
                        self.hold(hold);
                    }
                    Err(error) => {
                        self.scheduler.borrow_mut().dismiss_all();
                        self.runtime
                            .record_error(format!("Shelf notch unavailable: {error:#}"));
                    }
                }
            }
            NotchAction::UpdateInPlace {
                presentation,
                reschedule_hold,
            } => {
                if let Some(window) = self.window.borrow().as_ref() {
                    configure_status_notch(
                        &window.ui,
                        presentation.notice,
                        &presentation.device,
                        false,
                    );
                }
                if let Some(delay) = reschedule_hold {
                    self.hold(delay);
                }
            }
            NotchAction::MorphInPlace { presentation, hold } => {
                if let Some(window) = self.window.borrow().as_ref() {
                    configure_status_notch(
                        &window.ui,
                        presentation.notice,
                        &presentation.device,
                        false,
                    );
                    window.motion.morph_in_place(false);
                }
                self.hold(hold);
            }
            NotchAction::Close => {
                self.generation.set(self.generation.get() + 1);
                let motion = self.window.borrow().as_ref().map(|w| w.motion.clone());
                match motion {
                    Some(motion) => motion.close(),
                    None => close_finished(),
                }
            }
            NotchAction::HoldMore(delay) => self.hold(delay),
            NotchAction::None => {}
        }
    }

    /// A new notch window; `configure` fills it (a status notice, or the stack panel) before it
    /// is sized, since stack mode has a taller canvas.
    fn create(&self, configure: impl FnOnce(&StatusNotch)) -> Result<NotchWindow> {
        let work = self.runtime.begin_background_work();
        let ui = StatusNotch::new()?;
        configure(&ui);
        configure_status_notch_theme(&ui, (self.hooks.theme)());
        ui.window().set_size(slint::LogicalSize::new(
            ui.get_canvas_width(),
            ui.get_canvas_height(),
        ));
        (self.hooks.place)(&ui)?;
        let motion = StatusNotchMotion::new(&ui, || {
            // Deferred: the motion callback must not destroy the window it runs in.
            Timer::single_shot(Duration::ZERO, close_finished);
        });
        ui.on_clicked(|| Timer::single_shot(Duration::ZERO, clicked));
        // The stack panel's x: empty the stack and end collect mode.
        ui.on_stack_clear(|| Timer::single_shot(Duration::ZERO, super::paste_stack_host::clear));
        motion.open(false);
        ui.show()?;
        (self.hooks.after_show)(&ui);
        Ok(NotchWindow {
            ui,
            motion,
            _work: work,
        })
    }

    fn hold(&self, delay: Duration) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        Timer::single_shot(delay, move || {
            with_presenter(|presenter| {
                if presenter.generation.get() != generation {
                    return;
                }
                if !presenter.notch_enabled() {
                    return dismiss();
                }
                let hovered = presenter
                    .window
                    .borrow()
                    .as_ref()
                    .is_some_and(|window| window.ui.get_hovered());
                let action = presenter
                    .scheduler
                    .borrow_mut()
                    .on_hold_expired(Instant::now(), hovered);
                presenter.apply(action);
            });
        });
    }
}

fn close_finished() {
    with_presenter(|presenter| {
        let closing = presenter
            .window
            .borrow()
            .as_ref()
            .map_or(true, |window| !window.ui.get_shown());
        if !closing {
            return;
        }
        presenter.generation.set(presenter.generation.get() + 1);
        presenter.destroy();
        if !presenter.notch_enabled() || (presenter.hooks.shelf_open)() {
            presenter.scheduler.borrow_mut().dismiss_all();
            return;
        }
        let action = presenter
            .scheduler
            .borrow_mut()
            .on_close_finished(Instant::now(), false);
        presenter.apply(action);
    });
}

fn clicked() {
    let target = PRESENTER.with_borrow(Clone::clone).map(|presenter| {
        let shown = presenter.scheduler.borrow().active_presentation().cloned();
        let devices = shown
            .as_ref()
            .is_some_and(|shown| shown.notice == StatusNotice::DeviceRequest);
        let target = shown.and_then(|shown| match shown.notice {
            StatusNotice::Captured { .. } => presenter.targets.borrow().get(&shown.device),
            _ => None,
        });
        (presenter, target, devices)
    });
    if let Some((presenter, target, devices)) = target {
        dismiss();
        if devices {
            crate::desktop_launch::open_desktop(&presenter.runtime.ui_url, Some("send"));
        } else {
            (presenter.hooks.open)(target);
        }
    }
}
