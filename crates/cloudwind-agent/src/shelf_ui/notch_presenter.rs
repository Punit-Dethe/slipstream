//! The status notch on macOS and Linux (X11): a small borderless window created on demand when a
//! capture / screenshot shortcut reports back while the shelf is closed, and destroyed once it
//! retracts (no window, renderer or timer survives at idle). The Windows host has its own
//! layered-window notch with the same scheduler.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use cloudwind_shelf_core::CategoryId;
use cloudwind_shelf_ui::{
    configure_status_notch, configure_status_notch_theme,
    slint::{self, ComponentHandle, Timer},
    NotchAction, NotchEvent, StatusNotch, StatusNotchMotion, StatusNotchScheduler, StatusNotice,
    ThemeMode,
};

use super::{capture_notice, CaptureTargets};
use crate::{
    runtime::{BackgroundWorkGuard, Runtime},
    shelf_runtime::CaptureFeedback,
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
        }))
    });
}

pub(super) fn uninstall() {
    dismiss();
    PRESENTER.with_borrow_mut(Option::take);
}

/// Report a capture result (UI thread). With the shelf open the new card, or a toast via
/// `toast`, is the feedback instead.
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

/// Show a standalone status notice (e.g. Paste Stack armed / progress / done).
pub(super) fn show_notice(notice: StatusNotice) {
    with_presenter(|presenter| {
        presenter.push(NotchEvent::Single {
            notice,
            device: String::new(),
            item: None,
        });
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

    fn push(&self, event: NotchEvent) {
        if !self.enabled() {
            return;
        }
        let action = self
            .scheduler
            .borrow_mut()
            .push(event, Instant::now(), false);
        self.apply(action);
    }

    fn destroy(&self) {
        if let Some(window) = self.window.borrow_mut().take() {
            window.motion.stop();
            let _ = window.ui.hide();
        }
    }

    fn apply(&self, action: NotchAction) {
        match action {
            NotchAction::Open { presentation, hold } => {
                self.destroy();
                match self.create(presentation.notice, &presentation.device) {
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

    fn create(&self, notice: StatusNotice, device: &str) -> Result<NotchWindow> {
        let work = self.runtime.begin_background_work();
        let ui = StatusNotch::new()?;
        configure_status_notch(&ui, notice, device, false);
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
                if !presenter.enabled() {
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
        if !presenter.enabled() || (presenter.hooks.shelf_open)() {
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
        let target = shown.and_then(|shown| match shown.notice {
            StatusNotice::Captured { .. } => presenter.targets.borrow().get(&shown.device),
            _ => None,
        });
        (presenter, target)
    });
    if let Some((presenter, target)) = target {
        dismiss();
        (presenter.hooks.open)(target);
    }
}
