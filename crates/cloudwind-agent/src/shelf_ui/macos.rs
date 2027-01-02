use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use cloudwind_platform::{
    apply_shelf_window_style, edge_rect,
    hover::{
        hover_activation_band_on, hover_deadline, top_overlay_hover_config, AutoCloseAction,
        AutoCloseSample, AutoCloseState, HoverAction, HoverAutoCloseMachine, HoverBandConfig,
        HoverSample, HoverState, HoverTriggerMachine,
    },
    macos, register_drop_target, register_global_hotkey,
    selection::{ClipboardChangeWatch, ForegroundWindow},
    DropGuard, DropSink, Edge, HotkeyGuard, HoverWindowState, IncomingDrag, Point, Rect,
    ShelfWindowHandle, Size, StyleOpts, DEFAULT_AUTO_CLOSE_DELAY,
};
use cloudwind_shelf_core::{
    clamp_hover_open_delay_ms, CategoryId, ItemId, ShelfAppearance, ShelfEdge, ShelfStyle,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        winit_030::{winit, EventResult, WinitWindowAccessor},
        ComponentHandle, LogicalSize, Timer, TimerMode,
    },
    PickKeySample, ShelfController, ShelfMode, ShelfWindow, UiShelfMode,
};
use objc2::MainThreadMarker;
use winit::event::WindowEvent;
use winit::platform::macos::{
    ActivationPolicy, EventLoopBuilderExtMacOS, WindowAttributesExtMacOS,
};

use super::{
    default_edge_gap_logical, drop_input, finish_hide, paste_stack_host::StackShelfStatus,
    platform_edge, resolve_theme, send_drop, send_target_device, Command, SlintShelfUi, Visibility,
};
use crate::{
    runtime::Runtime,
    shelf_api::AgentShelfApi,
    shelf_runtime::{CaptureFeedback, ShelfUiHandle, ShowReason},
    shortcuts::ShelfShortcuts,
};

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
}

fn with_host<T>(callback: impl FnOnce(&Host) -> T) -> Option<T> {
    let host = HOST.with_borrow(Clone::clone)?;
    Some(callback(&host))
}

pub(crate) fn select_backend() -> Result<()> {
    let mut builder =
        winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
    builder
        .with_activation_policy(ActivationPolicy::Accessory)
        .with_default_menu(false)
        .with_activate_ignoring_other_apps(false);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(|attrs| {
            attrs
                .with_active(false)
                .with_decorations(false)
                .with_transparent(true)
                .with_accepts_first_mouse(true)
                .with_has_shadow(false)
        })
        .select()
        .map_err(Into::into)
}

pub(super) fn update_hotkey(
    patch: crate::runtime::SettingsPatch,
) -> Result<crate::runtime::SettingsSnapshot> {
    with_host(|host| {
        host.hotkey
            .borrow_mut()
            .update_settings(&host.runtime, patch)
    })
    .ok_or_else(|| anyhow::anyhow!("Shelf is not ready"))?
}

pub(super) fn dispatch(command: Command) {
    let _ = slint::invoke_from_event_loop(move || {
        with_host(|host| {
            let cursor = macos::pointer();
            let result = match command {
                Command::Show(ShowReason::Hotkey) if host.is_stack_open() => {
                    host.expand_from_stack(true)
                }
                Command::Toggle if host.is_stack_open() => host.expand_from_stack(false),
                Command::Show(ShowReason::Hotkey) if host.visibility.is_open() => {
                    host.focus_search_shortcut()
                }
                Command::Toggle if host.visibility.is_open() => host.hide(),
                Command::Show(ShowReason::Hotkey) | Command::Toggle | Command::Drag => {
                    host.show(cursor, false, None)
                }
                Command::Show(ShowReason::Hover(point)) => host.show(point, true, None),
                Command::Show(ShowReason::Arrival(id)) => host.show(cursor, false, Some(id)),
                Command::Show(ShowReason::Collection(id)) => host.open_collection(id),
                Command::Show(ShowReason::Drop) => host.open_drop(),
                Command::Hide => host.hide(),
                Command::PasteStack => host.paste_stack_shortcut(),
                Command::Show(ShowReason::Settings) | Command::KeepOpen(true) => {
                    let result = host.show(cursor, false, None);
                    host.keep_open.set(true);
                    result
                }
                Command::KeepOpen(false) => host.hide(),
                Command::SuspendShortcuts(suspended) => {
                    if let Some(ui) = host.runtime.shelf_ui.get() {
                        host.hotkey
                            .borrow_mut()
                            .set_suspended(suspended, &host.runtime, ui);
                    }
                    Ok(())
                }
            };
            host.report(result);
        });
    });
}

pub(super) fn dispatch_feedback(feedback: CaptureFeedback) {
    let _ = slint::invoke_from_event_loop(move || {
        super::notch_presenter::feedback(feedback, |message| {
            with_host(|host| {
                if let Some(controller) = host.controller.borrow().as_ref() {
                    controller.show_toast(message);
                }
            });
        });
    });
}

pub(super) fn dispatch_notice(notice: cloudwind_shelf_ui::StatusNotice, text: String) {
    let _ = slint::invoke_from_event_loop(move || {
        super::notch_presenter::notice(notice, text, |message| {
            with_host(|host| {
                if let Some(controller) = host.controller.borrow().as_ref() {
                    controller.show_toast(message);
                }
            });
        });
    });
}

pub(super) fn hover_window_state() -> HoverWindowState {
    // Native macOS hover events and the window state both stay on the UI thread.
    HoverWindowState::default()
}

pub(crate) struct DesktopShelf {
    _watching: Arc<()>,
}

impl DesktopShelf {
    pub(crate) fn install(runtime: Arc<Runtime>, api: Arc<AgentShelfApi>) -> Self {
        let api_for_stack = Arc::clone(&api);
        let host = Rc::new(Host {
            runtime: runtime.clone(),
            api,
            controller: RefCell::new(None),
            visibility: Visibility::default(),
            placement: Cell::new(None),
            bounds: Cell::new(None),
            hover: RefCell::new(HoverTriggerMachine::new(Default::default())),
            auto_close: RefCell::new(HoverAutoCloseMachine::new(24)),
            hover_open: Cell::new(false),
            keep_open: Cell::new(false),
            timer: Timer::default(),
            close_timer: Timer::default(),
            arrival_timer: Timer::default(),
            pick_timer: Timer::default(),
            pick_keys: Cell::new(PickKeySample::default()),
            previous_app: RefCell::new(None),
            paste_in_flight: Cell::new(0),
            started: Instant::now(),
            hotkey: RefCell::new(ShelfShortcuts::default()),
            pointer_monitor: RefCell::new(None),
            drop_target: RefCell::new(None),
            search_hotkey: RefCell::new(None),
            pending_window: RefCell::new(None),
            accessibility_hint_logged: Cell::new(false),
            hover_hint_logged: Cell::new(false),
        });
        HOST.with_borrow_mut(|slot| *slot = Some(host));
        let _ = runtime.shelf_ui.set(Arc::new(SlintShelfUi));
        super::notch_presenter::install(runtime.clone(), notch_hooks());
        super::paste_stack_host::install(stack_hooks(api_for_stack));
        Timer::single_shot(Duration::ZERO, || {
            with_host(Host::refresh_inputs);
        });
        let watching = Arc::new(());
        let alive = Arc::downgrade(&watching);
        runtime.watch_settings(move || {
            if alive.upgrade().is_none() {
                return false;
            }
            let _ = slint::invoke_from_event_loop(|| {
                with_host(Host::refresh_inputs);
            });
            true
        });
        Self {
            _watching: watching,
        }
    }
}

impl Drop for DesktopShelf {
    fn drop(&mut self) {
        super::paste_stack_host::uninstall();
        super::notch_presenter::uninstall();
        if let Some(host) = HOST.with_borrow_mut(Option::take) {
            host.report(host.hide());
        }
    }
}

struct Host {
    runtime: Arc<Runtime>,
    api: Arc<AgentShelfApi>,
    controller: RefCell<Option<Rc<ShelfController>>>,
    visibility: Visibility,
    placement: Cell<Option<(Rect, Edge)>>,
    bounds: Cell<Option<Rect>>,
    hover: RefCell<HoverTriggerMachine>,
    auto_close: RefCell<HoverAutoCloseMachine>,
    hover_open: Cell<bool>,
    /// The settings hold it open while they change it.
    keep_open: Cell<bool>,
    timer: Timer,
    close_timer: Timer,
    arrival_timer: Timer,
    pick_timer: Timer,
    pick_keys: Cell<PickKeySample>,
    previous_app: RefCell<Option<ForegroundWindow>>,
    paste_in_flight: Cell<u32>,
    started: Instant,
    hotkey: RefCell<ShelfShortcuts>,
    pointer_monitor: RefCell<Option<macos::PointerMonitor>>,
    drop_target: RefCell<Option<DropGuard>>,
    search_hotkey: RefCell<Option<HotkeyGuard>>,
    pending_window: RefCell<Option<slint::JoinHandle<()>>>,
    accessibility_hint_logged: Cell<bool>,
    hover_hint_logged: Cell<bool>,
}

impl Host {
    fn report(&self, result: Result<()>) {
        if let Err(error) = result {
            self.runtime.record_error(format!("Shelf: {error:#}"));
        }
    }

    fn refresh_inputs(&self) {
        let _work = self.runtime.begin_background_work();
        let (enabled, hotkey_change, hover_enabled) = self.runtime.with_shelf_settings(|s| {
            (
                s.enabled,
                self.hotkey.borrow().change(&self.runtime, s),
                s.hover_open_enabled,
            )
        });
        // Not inside the `if let`: hiding takes the controller while the borrow would still last.
        let controller = self.controller.borrow().clone();
        if !enabled {
            super::paste_stack_host::stop();
            self.report(self.hide());
        } else if let Some(controller) = controller {
            let settings = self.runtime.shelf_settings();
            let floating = settings.style == ShelfStyle::Floating;
            let edge_changed = self.placement.get().is_some_and(|(_, edge)| {
                edge != platform_edge(settings.position)
                    || (edge == Edge::Top && floating != controller.shelf_floating())
            });
            if self.visibility.is_open() && edge_changed {
                // Held open by the settings: it comes back at its new edge.
                let back = self.keep_open.get();
                self.report(self.hide());
                if back {
                    self.report(self.show(macos::pointer(), false, None));
                    self.keep_open.set(true);
                }
            } else {
                let theme = resolve_theme(
                    settings.appearance,
                    cloudwind_platform::system_prefers_light(),
                );
                controller.set_theme(theme);
                controller.set_shelf_style(floating, default_edge_gap_logical());
                controller.set_shelf_breadth(settings.effective_shelf_breadth());
                controller.set_card_typography(
                    settings.effective_card_text_size_delta(),
                    settings.effective_card_text_weight(),
                );
                controller.set_card_tone(settings.effective_card_tone());
                controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
                controller.set_card_size(settings.card_size);
                controller.set_previews_enabled(settings.show_previews);
                controller.set_card_details(settings.show_card_details);
                controller.set_link_previews_enabled(settings.link_preview_opt_in);
                if self.visibility.is_open() {
                    self.report(self.fit_canvas());
                    controller.window().window().request_redraw();
                }
            }
        }
        if let Some(ui) = self.runtime.shelf_ui.get() {
            self.hotkey
                .borrow_mut()
                .apply(hotkey_change, &self.runtime, ui);
        }

        let mut monitor = self.pointer_monitor.borrow_mut();
        if enabled && hover_enabled {
            if monitor.is_none() {
                let mtm = MainThreadMarker::new().expect("shelf runs on the AppKit thread");
                match macos::PointerMonitor::start(mtm, || {
                    with_host(Host::pointer_changed);
                }) {
                    Ok(watcher) => {
                        self.hover_hint_logged.set(false);
                        *monitor = Some(watcher);
                    }
                    Err(_) => {
                        if !self.hover_hint_logged.replace(true) {
                            self.runtime.record_error(
                                "Edge hover unavailable: allow Perch in System Settings → Privacy & Security → Input Monitoring."
                                    .into(),
                            );
                        }
                    }
                }
            }
        } else {
            monitor.take();
            self.timer.stop();
            self.close_timer.stop();
            self.hover.borrow_mut().reset();
            self.hover_open.set(false);
        }
    }

    fn pointer_changed(&self) {
        objc2::rc::autoreleasepool(|_| self.pointer_changed_inner());
    }

    fn pointer_changed_inner(&self) {
        let point = macos::pointer();
        if self.visibility.is_open() {
            self.sync_pick_keys();
            if self.hover_open.get() {
                self.update_hover_close(point);
            }
            return;
        }
        let mtm = MainThreadMarker::new().expect("AppKit event monitor");
        let Some((screen, point)) = macos::screen_and_point(mtm, point) else {
            return;
        };
        let (edge, delay) = self.runtime.with_shelf_settings(|s| {
            (
                platform_edge(s.position),
                Duration::from_millis(u64::from(clamp_hover_open_delay_ms(s.hover_open_delay_ms))),
            )
        });
        let Some(edge) = screen.edges.resolve(edge) else {
            return;
        };
        // On macOS top edge, hover activation always watches the physical top-center / notch
        // strip (even when Floating opens the panel below the menu bar) so pushing the pointer
        // to the top edge still opens the shelf; `hover_keep_open_rect_on` bridges down into the
        // floating panel across the menu bar and gap.
        let (work, _) = screen.layout(edge, false);
        let band_cfg = if edge == Edge::Top {
            top_overlay_hover_config(HoverBandConfig::default(), screen.frame, screen.cutout)
        } else {
            HoverBandConfig::default()
        };
        let mut hover = self.hover.borrow_mut();
        hover.set_config(band_cfg);
        let suppressed = edge == Edge::Top
            && (hover.is_dwelling()
                || hover_activation_band_on(screen.frame, work, edge, 1.0, band_cfg)
                    .contains(point))
            && macos::menu_open();
        let now = self.started.elapsed();
        let action = hover.step(
            HoverSample {
                cursor: point,
                // Top overlays the menu bar from the physical screen top (narrow top-center /
                // notch activation band); other edges anchor inside the visible work area.
                monitor: screen.frame,
                work,
                edge,
                scale: 1.0,
                button_active: macos::mouse_button_down(),
                suppressed,
                shelf_visible: false,
            },
            now,
            delay,
        );
        if let Some(deadline) = hover_deadline(
            hover.state(),
            AutoCloseState::Disarmed,
            delay,
            DEFAULT_AUTO_CLOSE_DELAY,
        ) {
            if !self.timer.running() {
                self.timer.start(
                    slint::TimerMode::SingleShot,
                    deadline.saturating_sub(now),
                    || {
                        with_host(Host::pointer_changed);
                    },
                );
            }
        } else {
            self.timer.stop();
        }
        if let HoverAction::Trigger { point } = action {
            SlintShelfUi.show(ShowReason::Hover(point));
        }
    }

    fn update_hover_close(&self, point: Point) {
        let engaged = macos::drag_in_progress()
            || self.paste_in_flight.get() > 0
            || self.controller.borrow().as_ref().is_some_and(|controller| {
                let ui = controller.window();
                controller.is_dragging()
                    || ui.get_keyboard_active()
                    || ui.get_category_menu_open()
                    || ui.get_pill_menu_open()
                    || ui.get_secret_auth_in_flight()
                    || ui.get_show_about()
                    || ui.get_preview().editing
                    || ui.get_mode() == UiShelfMode::Drag
                    || ui.get_mode() == UiShelfMode::Stack
            });
        let Some((work, edge)) = self.placement.get() else {
            return;
        };
        let now = self.started.elapsed();
        let mut machine = self.auto_close.borrow_mut();
        let action = machine.step(
            AutoCloseSample {
                cursor: point,
                shelf_visible: self.visibility.is_open(),
                opened_by_hover: self.hover_open.get(),
                engaged,
                shelf_rect: self.bounds.get(),
                monitor_rect: Some(work),
                edge,
                scale: 1.0,
            },
            now,
            DEFAULT_AUTO_CLOSE_DELAY,
        );
        if let Some(deadline) = hover_deadline(
            HoverState::Idle,
            machine.state(),
            Duration::ZERO,
            DEFAULT_AUTO_CLOSE_DELAY,
        ) {
            if !self.close_timer.running() {
                self.close_timer.start(
                    slint::TimerMode::SingleShot,
                    deadline.saturating_sub(now),
                    || {
                        with_host(Host::pointer_changed);
                    },
                );
            }
        } else {
            self.close_timer.stop();
        }
        drop(machine);
        if action == AutoCloseAction::Close {
            self.report(self.hide());
        }
    }

    fn maybe_log_accessibility_hint(&self) {
        if !macos::accessibility_granted() && !self.accessibility_hint_logged.replace(true) {
            self.runtime.record_info(
                "Copied to clipboard. Allow Perch in System Settings → Privacy & Security → Accessibility for automatic paste."
                    .into(),
            );
        }
    }

    fn create_controller(&self) -> Result<Rc<ShelfController>> {
        let ui = ShelfWindow::new()?;
        ui.set_native_host(true);
        ui.set_os_pick_modifier_tracked(true);
        let controller = Rc::new(ShelfController::attach(ui, self.api.clone()));
        controller.set_reduced_motion(macos::reduce_motion());
        // The session's one Paste Stack: it outlives this controller (dropped on every hide).
        controller.set_paste_stack(super::paste_stack_host::shared_stack());
        controller.on_closed_download(|event| {
            let _ = slint::invoke_from_event_loop(move || {
                super::notch_presenter::download_notice(event)
            });
        });
        let ui = controller.window();
        ui.on_request_close(|| SlintShelfUi.hide());
        let runtime = self.runtime.clone();
        ui.on_category_shortcut(move |id| {
            SlintShelfUi.hide();
            super::open_shortcut_settings(&runtime, &id);
        });
        ui.on_item_picked(|| {
            let picked = with_host(|host| {
                let (keyboard, keep_open, external_launch) = host
                    .controller
                    .borrow()
                    .as_ref()
                    .map(|c| {
                        let ui = c.window();
                        let kb = ui.get_pick_from_keyboard();
                        let keep = ui.get_pick_keep_open();
                        let ext = ui.get_pick_external_launch();
                        ui.set_pick_from_keyboard(false);
                        ui.set_pick_keep_open(false);
                        ui.set_pick_external_launch(false);
                        (kb, keep, ext)
                    })
                    .unwrap_or((false, false, false));
                let app = if external_launch {
                    host.previous_app.borrow_mut().take();
                    None
                } else {
                    host.previous_app.borrow().clone()
                };
                (keyboard, keep_open, app)
            });
            let Some((keyboard, keep_open, app)) = picked else {
                return;
            };
            let watch = ClipboardChangeWatch::start();
            if keep_open {
                if let Some(app) = app.filter(|a| keyboard && crate::capture_flow::can_paste_to(a))
                {
                    with_host(|host| {
                        host.paste_in_flight.set(host.paste_in_flight.get() + 1);
                    });
                    macos::restore_previous_app(app.id as i32);
                    crate::capture_flow::paste_back_then(
                        app,
                        watch,
                        Some(Box::new(|pasted| {
                            let _ = slint::invoke_from_event_loop(move || {
                                with_host(|host| {
                                    host.paste_in_flight
                                        .set(host.paste_in_flight.get().saturating_sub(1));
                                    if host.visibility.is_open() {
                                        if host.paste_in_flight.get() == 0 {
                                            host.report(host.focus_search());
                                            if let Some(c) = host.controller.borrow().as_ref() {
                                                c.window().invoke_focus_cards();
                                            }
                                        }
                                        if !pasted {
                                            if let Some(c) = host.controller.borrow().as_ref() {
                                                c.show_toast("Copied");
                                            }
                                        }
                                    }
                                });
                            });
                        })),
                    );
                } else {
                    with_host(|host| {
                        if keyboard {
                            host.maybe_log_accessibility_hint();
                        }
                        if let Some(c) = host.controller.borrow().as_ref() {
                            c.show_toast("Copied");
                        }
                    });
                }
                return;
            }
            let _ = slint::invoke_from_event_loop(move || {
                with_host(|host| {
                    host.report(host.hide());
                    if keyboard {
                        if let Some(app) = app {
                            if crate::capture_flow::can_paste_to(&app) {
                                crate::capture_flow::paste_back(app, watch);
                            } else {
                                host.maybe_log_accessibility_hint();
                            }
                        }
                    }
                });
            });
        });
        ui.on_request_text_focus(|| {
            with_host(|host| {
                host.report(host.focus_search());
            });
        });
        // The pill's Pause ends collect mode (keeping the queue); its x empties the stack.
        ui.on_stack_disarm(|| {
            Timer::single_shot(Duration::ZERO, super::paste_stack_host::clear);
        });
        ui.on_stack_clear(|| {
            Timer::single_shot(Duration::ZERO, super::paste_stack_host::clear);
        });
        ui.on_stack_mutated(|| {
            Timer::single_shot(Duration::ZERO, super::paste_stack_host::restage_front);
        });
        ui.on_stack_open_shelf(|| {
            let _ = slint::invoke_from_event_loop(|| {
                with_host(|host| {
                    host.report(host.expand_from_stack(true));
                });
            });
        });
        ui.on_stack_paste_item(|_| {
            Timer::single_shot(Duration::ZERO, super::paste_stack_host::on_out_of_turn_copy);
        });
        ui.on_secret_auth_started(|| {
            with_host(|host| {
                // Keep the shelf open while LocalAuthentication / Keychain prompt is active.
                host.hover_open.set(false);
                host.close_timer.stop();
                host.arrival_timer.stop();
            });
        });
        ui.on_secret_auth_finished(|keep_open| {
            if !keep_open {
                return;
            }
            with_host(|host| {
                if host.visibility.is_open() {
                    host.report(host.focus_search());
                    if let Some(c) = host.controller.borrow().as_ref() {
                        c.window().invoke_focus_cards();
                    }
                }
            });
        });
        // Alt+S, "Create stack", the pill's Arm and the Paste Stack shortcut over an open shelf:
        // transition in place into compact non-activating Stack mode, reactivate the previous app,
        // and start collect mode there.
        ui.on_stack_arm(|| {
            let _ = slint::invoke_from_event_loop(|| {
                with_host(|host| {
                    host.report(host.transition_to_stack());
                    super::paste_stack_host::start();
                });
            });
        });
        ui.window().on_close_requested(|| {
            SlintShelfUi.hide();
            slint::CloseRequestResponse::KeepWindowShown
        });
        let resize = || {
            Timer::single_shot(Duration::ZERO, || {
                with_host(|host| host.report(host.fit_canvas()));
            })
        };
        ui.on_menu_canvas_changed(resize);
        ui.on_stack_canvas_changed(resize);
        controller.on_preview_canvas_changed(resize);
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::ThemeChanged(theme) => {
                    let is_light = matches!(theme, winit::window::Theme::Light);
                    with_host(|host| host.system_theme_changed(is_light));
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    Timer::single_shot(Duration::ZERO, || {
                        with_host(|host| host.report(host.relayout_current_screen()));
                    });
                }
                WindowEvent::ModifiersChanged(_) => {
                    with_host(Host::sync_pick_keys);
                }
                _ => {}
            }
            EventResult::Propagate
        });
        Ok(controller)
    }

    fn system_theme_changed(&self, is_light: bool) {
        let appearance = self.runtime.with_shelf_settings(|s| s.appearance);
        if appearance != ShelfAppearance::System {
            return;
        }
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.set_theme(resolve_theme(appearance, is_light));
            if self.visibility.is_mapped() {
                controller.window().window().request_redraw();
            }
        }
    }

    fn controller(&self) -> Result<Rc<ShelfController>> {
        if let Some(controller) = self.controller.borrow().as_ref() {
            return Ok(controller.clone());
        }
        let controller = self.create_controller()?;
        *self.controller.borrow_mut() = Some(controller.clone());
        Ok(controller)
    }

    fn is_stack_open(&self) -> bool {
        self.visibility.is_open()
            && self
                .controller
                .borrow()
                .as_ref()
                .is_some_and(|c| c.window().get_mode() == UiShelfMode::Stack)
    }

    fn transition_to_stack(&self) -> Result<()> {
        if !self.visibility.is_open() {
            return Ok(());
        }
        self.close_timer.stop();
        self.arrival_timer.stop();
        self.pick_timer.stop();
        self.search_hotkey.borrow_mut().take();
        self.hover_open.set(false);
        if let Some(controller) = self.controller.borrow().as_ref() {
            let ui = controller.window();
            ui.set_keyboard_active(false);
            ui.set_os_pick_modifier_held(false);
            controller.set_mode(ShelfMode::Stack);
        }
        self.fit_canvas()?;
        if let Some(app) = self.previous_app.borrow_mut().take() {
            macos::restore_previous_app(app.id as i32);
        }
        Ok(())
    }

    fn expand_from_stack(&self, focus: bool) -> Result<()> {
        if !self.is_stack_open() {
            return Ok(());
        }
        self.previous_app.replace(
            cloudwind_platform::selection::foreground().filter(|app| app.pid != std::process::id()),
        );
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.set_mode(ShelfMode::Normal);
        }
        self.fit_canvas()?;
        let initial_pick = read_pick_keys();
        self.pick_keys.set(initial_pick);
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller
                .window()
                .set_os_pick_modifier_held(initial_pick.modifier);
            controller.window().invoke_focus_cards();
        }
        self.pick_timer
            .start(TimerMode::Repeated, Duration::from_millis(25), || {
                with_host(Host::sync_pick_keys);
            });
        *self.search_hotkey.borrow_mut() = register_global_hotkey(
            "Cmd+F",
            Box::new(|| {
                let _ = slint::invoke_from_event_loop(|| {
                    with_host(|host| {
                        host.report(host.focus_search_shortcut());
                    });
                });
            }),
        )
        .ok();
        if focus {
            self.focus_search()?;
        }
        Ok(())
    }

    fn show_stack(&self, status: StackShelfStatus) -> Result<()> {
        let settings = self.runtime.shelf_settings();
        if !settings.enabled {
            return Ok(());
        }
        if self.visibility.is_open() {
            if let Some(controller) = self.controller.borrow().as_ref() {
                controller.set_stack_status(status.can_advance, &status.note);
                if controller.window().get_mode() == UiShelfMode::Stack {
                    controller.sync_paste_stack();
                    self.fit_canvas()?;
                }
            }
            return Ok(());
        }
        super::notch_presenter::dismiss();
        let mtm = MainThreadMarker::new().expect("shelf runs on the AppKit thread");
        let screen = macos::screen(mtm, macos::pointer()).context("no display")?;
        let edge = screen
            .edges
            .resolve(platform_edge(settings.position))
            .context("no shelf edge")?;
        let floating = settings.style == ShelfStyle::Floating;
        let (work, top_inset) = screen.layout(edge, floating);
        let controller = self.controller()?;
        let ui = controller.window();
        let (along, depth) = if edge.is_vertical() {
            (work.height, work.width)
        } else {
            (work.width, work.height)
        };
        let shelf_edge = match edge {
            Edge::Top => ShelfEdge::Top,
            Edge::Bottom => ShelfEdge::Bottom,
            Edge::Left => ShelfEdge::Left,
            Edge::Right => ShelfEdge::Right,
        };
        controller.set_position(shelf_edge, along as f32, depth as f32);
        ui.set_top_inset(top_inset as f32);
        ui.set_safe_search_width(16_777_216.0);
        controller.set_shelf_style(floating, default_edge_gap_logical());
        controller.set_shelf_breadth(settings.effective_shelf_breadth());
        controller.set_card_typography(
            settings.effective_card_text_size_delta(),
            settings.effective_card_text_weight(),
        );
        controller.set_card_tone(settings.effective_card_tone());
        controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
        controller.set_theme(resolve_theme(
            settings.appearance,
            cloudwind_platform::system_prefers_light(),
        ));
        controller.set_card_size(settings.card_size);
        controller.set_previews_enabled(settings.show_previews);
        controller.set_card_details(settings.show_card_details);
        controller.set_link_previews_enabled(settings.link_preview_opt_in);
        controller.set_stack_status(status.can_advance, &status.note);
        controller.set_mode(ShelfMode::Stack);
        // Never capture or steal focus when opening the non-activating Stack Shelf.
        self.previous_app.borrow_mut().take();
        self.placement.set(Some((work, edge)));
        controller.resume();
        controller.sync_paste_stack();
        self.visibility.map();
        self.visibility.open();
        self.runtime.set_shelf_open(true);
        let result = (|| {
            let canvas_w = ui.get_shelf_canvas_width();
            let canvas_h = ui.get_shelf_canvas_height();
            ui.window().set_size(LogicalSize::new(canvas_w, canvas_h));
            let initial_bounds = edge_rect(
                work,
                Size {
                    width: canvas_w.ceil() as u32,
                    height: canvas_h.ceil() as u32,
                },
                1.0,
                edge,
            );
            ui.window().set_position(slint::LogicalPosition::new(
                initial_bounds.x as f32,
                (initial_bounds.y - macos::primary_top(mtm)) as f32,
            ));
            if native_handle(ui).is_ok() {
                self.style_and_place(ui)?;
            }
            ui.show()?;
            if native_handle(ui).is_ok() {
                self.finish_show(ui)?;
            } else {
                let ui = ui.clone_strong();
                let task = slint::spawn_local(async move {
                    let native = ui.window().winit_window().await;
                    with_host(|host| {
                        host.pending_window.borrow_mut().take();
                        let result = native
                            .map_err(anyhow::Error::from)
                            .and_then(|_| host.finish_show(&ui));
                        if result.is_err() {
                            host.report(host.hide());
                        }
                        host.report(result);
                    });
                })
                .context("schedule AppKit stack shelf setup")?;
                *self.pending_window.borrow_mut() = Some(task);
                let _ = slint::invoke_from_event_loop(|| {});
            }
            Ok(())
        })();
        if result.is_err() {
            self.report(self.hide());
            return result;
        }
        self.hover_open.set(false);
        Ok(())
    }

    fn show_stack_shelf(&self, status: Option<StackShelfStatus>) {
        match status {
            Some(status) => self.report(self.show_stack(status)),
            None => {
                if self.is_stack_open() {
                    self.report(self.hide());
                }
            }
        }
    }

    fn on_stack_item_pasted(&self, id: ItemId, finished: bool) {
        if self.is_stack_open() {
            if let Some(controller) = self.controller.borrow().clone() {
                let on_finished: Option<Box<dyn FnOnce()>> = finished.then(|| {
                    Box::new(|| {
                        let _ = slint::invoke_from_event_loop(|| {
                            with_host(|host| {
                                if !super::paste_stack_host::is_collecting() {
                                    host.show_stack_shelf(None);
                                }
                            });
                        });
                    }) as Box<dyn FnOnce()>
                });
                controller.notify_stack_item_pasted(&id, finished, on_finished);
                self.report(self.fit_canvas());
                return;
            }
        }
        if finished {
            self.show_stack_shelf(None);
        }
    }

    fn show(&self, point: Point, hover: bool, arrival: Option<ItemId>) -> Result<()> {
        let settings = self.runtime.shelf_settings();
        if !settings.enabled {
            return Ok(());
        }
        if self.is_stack_open() {
            return if arrival.is_some() {
                Ok(())
            } else {
                self.expand_from_stack(!hover)
            };
        }
        if self.visibility.is_open() {
            return Ok(());
        }
        // Collect mode keeps running while the shelf is open; its panel makes way.
        super::notch_presenter::dismiss();
        let mtm = MainThreadMarker::new().expect("shelf runs on the AppKit thread");
        let screen = macos::screen(mtm, point).context("no display")?;
        let edge = screen
            .edges
            .resolve(platform_edge(settings.position))
            .context("no shelf edge")?;
        let floating = settings.style == ShelfStyle::Floating;
        let (work, top_inset) = screen.layout(edge, floating);
        let controller = self.controller()?;
        let ui = controller.window();
        let (along, depth) = if edge.is_vertical() {
            (work.height, work.width)
        } else {
            (work.width, work.height)
        };
        let shelf_edge = match edge {
            Edge::Top => ShelfEdge::Top,
            Edge::Bottom => ShelfEdge::Bottom,
            Edge::Left => ShelfEdge::Left,
            Edge::Right => ShelfEdge::Right,
        };
        controller.set_position(shelf_edge, along as f32, depth as f32);
        ui.set_top_inset(top_inset as f32);
        ui.set_safe_search_width(16_777_216.0);
        controller.set_shelf_style(floating, default_edge_gap_logical());
        controller.set_shelf_breadth(settings.effective_shelf_breadth());
        controller.set_card_typography(
            settings.effective_card_text_size_delta(),
            settings.effective_card_text_weight(),
        );
        controller.set_card_tone(settings.effective_card_tone());
        controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
        controller.set_theme(resolve_theme(
            settings.appearance,
            cloudwind_platform::system_prefers_light(),
        ));
        controller.set_card_size(settings.card_size);
        controller.set_previews_enabled(settings.show_previews);
        controller.set_card_details(settings.show_card_details);
        controller.set_link_previews_enabled(settings.link_preview_opt_in);
        self.previous_app.replace(
            cloudwind_platform::selection::foreground().filter(|app| app.pid != std::process::id()),
        );
        self.placement.set(Some((work, edge)));
        controller.resume();
        if arrival.is_some() {
            controller.select_tab("quick-send");
            self.arrival_timer
                .start(slint::TimerMode::SingleShot, Duration::from_secs(5), || {
                    with_host(|host| {
                        let auth_busy = host
                            .controller
                            .borrow()
                            .as_ref()
                            .is_some_and(|c| c.window().get_secret_auth_in_flight());
                        if !auth_busy {
                            host.report(host.hide());
                        }
                    });
                });
        }
        self.visibility.map();
        self.visibility.open();
        self.runtime.set_shelf_open(true);
        let result = (|| {
            let canvas_w = ui.get_shelf_canvas_width();
            let canvas_h = ui.get_shelf_canvas_height();
            let size = LogicalSize::new(canvas_w, canvas_h);
            ui.window().set_size(size);
            let initial_bounds = edge_rect(
                work,
                Size {
                    width: canvas_w.ceil() as u32,
                    height: canvas_h.ceil() as u32,
                },
                1.0,
                edge,
            );
            ui.window().set_position(slint::LogicalPosition::new(
                initial_bounds.x as f32,
                (initial_bounds.y - macos::primary_top(mtm)) as f32,
            ));
            if native_handle(ui).is_ok() {
                self.style_and_place(ui)?;
            }
            ui.show()?;
            if native_handle(ui).is_ok() {
                self.finish_show(ui)?;
            } else {
                let ui = ui.clone_strong();
                let task = slint::spawn_local(async move {
                    let native = ui.window().winit_window().await;
                    with_host(|host| {
                        host.pending_window.borrow_mut().take();
                        let result = native
                            .map_err(anyhow::Error::from)
                            .and_then(|_| host.finish_show(&ui));
                        if result.is_err() {
                            host.report(host.hide());
                        }
                        host.report(result);
                    });
                })
                .context("schedule AppKit shelf setup")?;
                *self.pending_window.borrow_mut() = Some(task);
                let _ = slint::invoke_from_event_loop(|| {});
            }
            Ok(())
        })();
        // Use the same rollback path if opening failed after creating the renderer.
        if result.is_err() {
            self.report(self.hide());
            return result;
        }
        self.hover_open.set(hover);
        *self.auto_close.borrow_mut() = HoverAutoCloseMachine::new(24);
        let initial_pick = read_pick_keys();
        self.pick_keys.set(initial_pick);
        ui.set_os_pick_modifier_held(initial_pick.modifier);
        self.pick_timer
            .start(TimerMode::Repeated, Duration::from_millis(25), || {
                with_host(Host::sync_pick_keys);
            });
        ui.invoke_focus_cards();
        *self.search_hotkey.borrow_mut() = register_global_hotkey(
            "Cmd+F",
            Box::new(|| {
                let _ = slint::invoke_from_event_loop(|| {
                    with_host(|host| {
                        host.report(host.focus_search_shortcut());
                    });
                });
            }),
        )
        .ok();
        Ok(())
    }

    fn finish_show(&self, ui: &ShelfWindow) -> Result<()> {
        self.style_and_place(ui)?;
        *self.drop_target.borrow_mut() = Some(register_drop_target(
            &native_handle(ui)?,
            Arc::new(NativeDropTarget),
        )?);
        Ok(())
    }

    fn style_and_place(&self, ui: &ShelfWindow) -> Result<()> {
        let handle = native_handle(ui)?;
        apply_shelf_window_style(&handle, StyleOpts::default())?;
        self.fit_canvas()?;
        macos::order_front(&handle)?;
        Ok(())
    }

    fn fit_canvas(&self) -> Result<()> {
        let Some((work, edge)) = self.placement.get() else {
            return Ok(());
        };
        if !self.visibility.is_mapped() {
            return Ok(());
        }
        let controller = self.controller()?;
        let ui = controller.window();
        let size = Size {
            width: ui.get_shelf_canvas_width().ceil() as u32,
            height: ui.get_shelf_canvas_height().ceil() as u32,
        };
        super::note_shown(ui, self.runtime.with_shelf_settings(|s| s.position));
        let bounds = edge_rect(work, size, 1.0, edge);
        macos::place(&native_handle(ui)?, bounds)?;
        self.bounds.set(Some(bounds));
        Ok(())
    }

    fn relayout_current_screen(&self) -> Result<()> {
        if !self.visibility.is_open() {
            return Ok(());
        }
        let mtm = MainThreadMarker::new().expect("shelf runs on the AppKit thread");
        let anchor = self.bounds.get().map_or_else(macos::pointer, |r| Point {
            x: r.x + (r.width / 2) as i32,
            y: r.y + (r.height / 2) as i32,
        });
        let Some(screen) = macos::screen(mtm, anchor) else {
            return Ok(());
        };
        let settings = self.runtime.shelf_settings();
        let Some(edge) = screen.edges.resolve(platform_edge(settings.position)) else {
            return Ok(());
        };
        let floating = settings.style == ShelfStyle::Floating;
        let (work, top_inset) = screen.layout(edge, floating);
        if self.placement.get() == Some((work, edge)) {
            return self.fit_canvas();
        }
        let controller = self.controller()?;
        let ui = controller.window();
        let (along, depth) = if edge.is_vertical() {
            (work.height, work.width)
        } else {
            (work.width, work.height)
        };
        let shelf_edge = match edge {
            Edge::Top => ShelfEdge::Top,
            Edge::Bottom => ShelfEdge::Bottom,
            Edge::Left => ShelfEdge::Left,
            Edge::Right => ShelfEdge::Right,
        };
        controller.set_position(shelf_edge, along as f32, depth as f32);
        ui.set_top_inset(top_inset as f32);
        self.placement.set(Some((work, edge)));
        self.fit_canvas()
    }

    /// Open (or switch the open shelf) to a collection, focused for the keyboard (`None` = All).
    fn open_collection(&self, target: Option<CategoryId>) -> Result<()> {
        if !self.visibility.is_open() {
            self.show(macos::pointer(), false, None)?;
        }
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.select_tab(target.as_ref().map_or("history", |id| id.0.as_str()));
        }
        self.focus_search()
    }

    /// Open (or switch the open shelf) to Drop (Quick Send), focused for the keyboard.
    fn open_drop(&self) -> Result<()> {
        if !self.visibility.is_open() {
            self.show(macos::pointer(), false, None)?;
        }
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.select_tab("quick-send");
        }
        self.focus_search()
    }

    fn focus_search_shortcut(&self) -> Result<()> {
        if self.visibility.is_open() {
            self.focus_search()?;
            self.controller()?.window().invoke_focus_search();
        }
        Ok(())
    }

    fn focus_search(&self) -> Result<()> {
        if !self.visibility.is_open() {
            return Ok(());
        }
        self.close_timer.stop();
        self.arrival_timer.stop();
        let mtm = MainThreadMarker::new().expect("shelf runs on the AppKit thread");
        let controller = self.controller()?;
        let ui = controller.window();
        macos::focus(&native_handle(ui)?, mtm)?;
        ui.set_keyboard_active(true);
        Ok(())
    }

    fn save_drop(&self, payload: IncomingDrag, target: String) {
        if !self.visibility.is_open() {
            return;
        }
        let Ok(controller) = self.controller() else {
            return;
        };
        if send_target_device(&target).is_some() {
            controller.close_send_targets();
            controller.set_mode(ShelfMode::Normal);
            let api = self.api.clone();
            controller.send_dropped(&target, move |devices| send_drop(&api, payload, devices));
            return;
        }
        controller.close_send_targets();
        controller.set_mode(ShelfMode::Normal);
        let api = self.api.clone();
        let spawned = std::thread::Builder::new()
            .name("shelf-drop".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let category = (target != "history").then(|| CategoryId(target.clone()));
                let result = api.save_drop(&drop_input(payload, None), category);
                let _ = slint::invoke_from_event_loop(move || {
                    with_host(|host| {
                        if host.visibility.is_open() {
                            if let Ok(controller) = host.controller() {
                                match result {
                                    Ok(()) => {
                                        controller.select_tab(&target);
                                        controller.show_toast("Saved");
                                    }
                                    Err(error) => controller.show_toast_kind(
                                        cloudwind_shelf_ui::ToastKind::Error,
                                        error.user_message(),
                                    ),
                                }
                            }
                        }
                    });
                });
            });
        self.report(spawned.map(|_| ()).map_err(Into::into));
    }

    fn sync_pick_keys(&self) {
        if !self.visibility.is_open() {
            return;
        }
        let sample = read_pick_keys();
        let previous = self.pick_keys.replace(sample);
        let Some(controller) = self.controller.borrow().clone() else {
            return;
        };
        let ui = controller.window();
        if ui.get_os_pick_modifier_held() != sample.modifier {
            ui.set_os_pick_modifier_held(sample.modifier);
        }
        if controller.is_dragging()
            || ui.get_secret_auth_in_flight()
            || ui.get_mode() == UiShelfMode::Stack
        {
            return;
        }
        let focused = native_handle(ui).is_ok_and(|h| macos::is_key_window(&h));
        if !focused {
            if let Some(digit) = sample.newly_pressed_digit(previous) {
                ui.invoke_pick_visible_slot(i32::from(digit));
            }
        }
    }

    fn hide(&self) -> Result<()> {
        if !self.visibility.begin_hide() {
            return Ok(());
        }
        super::note_hidden();
        self.keep_open.set(false);
        self.close_timer.stop();
        self.arrival_timer.stop();
        self.pick_timer.stop();
        self.pick_keys.set(PickKeySample::default());
        self.paste_in_flight.set(0);
        if let Some(task) = self.pending_window.borrow_mut().take() {
            task.abort();
        }
        self.drop_target.borrow_mut().take();
        self.search_hotkey.borrow_mut().take();
        self.hover_open.set(false);
        self.placement.set(None);
        self.bounds.set(None);
        let mut result = Ok(());
        objc2::rc::autoreleasepool(|_| {
            if let Some(controller) = self.controller.borrow_mut().take() {
                let ui = controller.window();
                controller.begin_hide();
                controller.set_mode(ShelfMode::Normal);
                ui.set_keyboard_active(false);
                ui.set_category_menu_open(false);
                ui.set_pill_menu_open(false);
                ui.set_show_about(false);
                finish_hide(
                    &controller,
                    &*self.api,
                    || {
                        result = ui.hide().map_err(Into::into);
                    },
                    || self.api.prune_device_subscribers(),
                );
                // Drop ShelfController, ShelfWindow, WinitWindowAdapter, and softbuffer surface
                // inside the autoreleasepool before returning free malloc pages to macOS.
                drop(controller);
            }
        });
        crate::runtime::trim_memory();
        self.visibility.unmap();
        self.runtime.set_shelf_open(false);
        // Schedule the 2.5 s quiet settle (and 65 s follow-up) so allocations freed
        // asynchronously by the exiting thumbnail worker and AppKit runloop drain are returned.
        self.runtime.note_background_activity();
        if let Some(app) = self.previous_app.borrow_mut().take() {
            macos::restore_previous_app(app.id as i32);
        }
        // Collect mode: the stack panel comes back down.
        Timer::single_shot(Duration::ZERO, super::paste_stack_host::shelf_closed);
        result
    }

    /// The Paste Stack shortcut: stack an open shelf's selection (like Alt+S), otherwise start
    /// or stop collect mode.
    fn paste_stack_shortcut(&self) -> Result<()> {
        use super::paste_stack_host::{self as stack, ShortcutAction};
        let controller =
            self.controller.borrow().clone().filter(|c| {
                self.visibility.is_open() && c.window().get_mode() == UiShelfMode::Normal
            });
        let action = stack::shortcut_action(controller.is_some(), stack::is_collecting(), || {
            controller
                .as_ref()
                .map_or(0, |controller| controller.stack_explicit_selection())
        });
        match (action, controller) {
            (ShortcutAction::ArmSelection | ShortcutAction::Start, Some(controller)) => {
                controller.window().invoke_stack_arm();
            }
            (ShortcutAction::ArmSelection | ShortcutAction::Start, None) => stack::start(),
            (ShortcutAction::Stop, _) => stack::stop(),
        }
        Ok(())
    }
}

fn read_pick_keys() -> PickKeySample {
    PickKeySample {
        modifier: macos::command_modifier_down(),
        digits: macos::pressed_digit_mask(),
    }
}

fn native_handle(ui: &ShelfWindow) -> Result<ShelfWindowHandle> {
    ShelfWindowHandle::from_window(&ui.window().window_handle()).context("AppKit window handle")
}

struct NativeDropTarget;

impl DropSink for NativeDropTarget {
    fn on_enter(&self, _: IncomingDrag) {
        with_host(|host| {
            host.sync_pick_keys();
            if let Some(controller) = host.controller.borrow().as_ref() {
                if !controller.is_dragging() {
                    controller.set_mode(ShelfMode::Drag);
                    host.close_timer.stop();
                    host.arrival_timer.stop();
                }
            }
        });
    }

    fn on_over(&self, point: Point) {
        with_host(|host| {
            host.sync_pick_keys();
            if let Some(controller) = host.controller.borrow().as_ref() {
                let ui = controller.window();
                let scale = ui.window().scale_factor();
                let x = point.x as f32 / scale;
                let y = point.y as f32 / scale;
                if controller.is_dragging() {
                    controller.card_drag_over(x, y);
                } else {
                    ui.invoke_scroll_drop_targets(x, y);
                    ui.set_hovered_drop_target(controller.drop_target_at(x, y).into());
                }
            }
        });
    }

    fn on_leave(&self) {
        with_host(|host| {
            if let Some(controller) = host.controller.borrow().as_ref() {
                if controller.is_dragging() {
                    controller.card_drag_leave();
                } else {
                    controller.close_send_targets();
                    controller.set_mode(ShelfMode::Normal);
                    controller.window().set_hovered_drop_target("".into());
                }
            }
            host.update_hover_close(macos::pointer());
        });
    }

    fn on_drop(&self, payload: IncomingDrag, point: Point) {
        if let Some((items, tab)) = Self::own_card_drop(point) {
            let _ = slint::invoke_from_event_loop(move || {
                with_host(|host| {
                    if let Some(controller) = host.controller.borrow().as_ref() {
                        controller.drop_cards_on_target(&items, &tab);
                    }
                });
            });
            return;
        }
        if payload.is_empty() {
            return;
        }
        let target = Self::target_at(point);
        if !target.is_empty() {
            let _ = slint::invoke_from_event_loop(move || {
                with_host(|host| host.save_drop(payload, target));
            });
        }
    }

    fn accepts_drop_at(&self, point: Point) -> bool {
        if Self::is_own_drag() {
            return Self::own_card_drop(point).is_some();
        }
        !Self::target_at(point).is_empty()
    }
}

impl NativeDropTarget {
    fn is_own_drag() -> bool {
        with_host(|host| {
            host.controller
                .borrow()
                .as_ref()
                .is_some_and(|c| c.is_dragging())
        })
        .unwrap_or(false)
    }

    fn own_card_drop(point: Point) -> Option<(Vec<ItemId>, String)> {
        with_host(|host| {
            let controller = host.controller.borrow();
            let controller = controller.as_ref()?;
            let items = controller.dragged_items();
            if items.is_empty() {
                return None;
            }
            let scale = controller.window().window().scale_factor();
            let tab =
                controller.card_drop_tab_at(point.x as f32 / scale, point.y as f32 / scale)?;
            Some((items, tab))
        })
        .flatten()
    }

    fn target_at(point: Point) -> String {
        with_host(|host| {
            let controller = host.controller.borrow();
            let Some(controller) = controller.as_ref() else {
                return String::new();
            };
            let scale = controller.window().window().scale_factor();
            controller.drop_target_at(point.x as f32 / scale, point.y as f32 / scale)
        })
        .unwrap_or_default()
    }
}

/// Paste Stack collect mode: the pill lives in the normal shelf, and collect mode itself uses
/// the live compact `ShelfWindow` in non-activating `ShelfMode::Stack`.
fn stack_hooks(api: Arc<AgentShelfApi>) -> super::paste_stack_host::Hooks {
    super::paste_stack_host::Hooks {
        api,
        sync_shelf: Box::new(|| {
            with_host(|host| {
                if let Some(controller) = host.controller.borrow().as_ref() {
                    controller.sync_paste_stack();
                }
            });
        }),
        show_stack_shelf: Box::new(|status| {
            with_host(|host| host.show_stack_shelf(status));
        }),
        on_item_pasted: Box::new(|id, finished| {
            with_host(|host| host.on_stack_item_pasted(id, finished));
        }),
        shelf_open: Box::new(|| {
            with_host(|host| host.visibility.is_open() && !host.is_stack_open()).unwrap_or(false)
        }),
    }
}

/// The status notch hangs from the top centre of the display under the pointer.
fn notch_hooks() -> super::notch_presenter::Hooks {
    use cloudwind_shelf_ui::StatusNotch;
    super::notch_presenter::Hooks {
        place: Box::new(|ui: &StatusNotch| {
            let mtm = MainThreadMarker::new().context("notch off the AppKit thread")?;
            let screen = macos::screen(mtm, macos::pointer()).context("no display")?;
            let (work, _) = screen.layout(Edge::Top, false);
            let size = Size {
                width: ui.get_canvas_width().ceil() as u32,
                height: ui.get_canvas_height().ceil() as u32,
            };
            let bounds = cloudwind_platform::top_center_rect(work, size, 1.0);
            ui.window().set_position(slint::LogicalPosition::new(
                bounds.x as f32,
                (bounds.y - macos::primary_top(mtm)) as f32,
            ));
            Ok(())
        }),
        after_show: Box::new(|ui: &StatusNotch| {
            // Non-activating, above other apps; the winit window may need a frame to exist.
            if let Ok(handle) = ShelfWindowHandle::from_window(&ui.window().window_handle()) {
                let _ = apply_shelf_window_style(&handle, StyleOpts::default());
                let _ = macos::order_front(&handle);
            }
        }),
        open: Box::new(|target| {
            with_host(|host| {
                let result = host.open_collection(target);
                host.report(result);
            });
        }),
        shelf_open: Box::new(|| with_host(|host| host.visibility.is_open()).unwrap_or(false)),
        theme: Box::new(|| {
            with_host(|host| {
                let appearance = host.runtime.with_shelf_settings(|s| s.appearance);
                resolve_theme(appearance, cloudwind_platform::system_prefers_light())
            })
            .unwrap_or(cloudwind_shelf_ui::ThemeMode::Dark)
        }),
    }
}
