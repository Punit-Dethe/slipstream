//! Slint shelf host for X11 and floating Wayland windows.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use cloudwind_platform::{
    edge_rect,
    hover::{
        hover_deadline, AutoCloseAction, AutoCloseSample, AutoCloseState, HoverAction,
        HoverAutoCloseMachine, HoverSample, HoverState, HoverTriggerMachine,
    },
    linux::{self, Input, PointerSample, X11Inputs},
    Edge, HoverWindowState, IncomingDrag, Rect, ShelfWindowHandle, Size, DEFAULT_AUTO_CLOSE_DELAY,
};
use cloudwind_shelf_core::{
    clamp_hover_open_delay_ms, ShelfAppearance, ShelfEdge, ShelfStyle, DEFAULT_PAUSE_HOTKEY,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        winit_030::{winit, EventResult, WinitWindowAccessor},
        ComponentHandle, LogicalSize, PhysicalSize, Timer, TimerMode,
    },
    ShelfController, ShelfMode, ShelfWindow, ThemeMode,
};
use raw_window_handle::HasWindowHandle;
use winit::platform::{
    startup_notify::WindowAttributesExtStartupNotify, wayland::EventLoopBuilderExtWayland,
};
use winit::window::ActivationToken;
use winit::{
    event::WindowEvent, platform::wayland::WindowAttributesExtWayland,
    platform::x11::EventLoopBuilderExtX11,
};

use super::linux_portal::{read_portal_color_scheme, Activation, Portal};
use super::{
    default_edge_gap_logical, drop_input, finish_hide, platform_edge, resolve_theme, send_drop,
    Command, SlintShelfUi, Visibility,
};
use crate::{
    runtime::Runtime,
    shelf_api::AgentShelfApi,
    shelf_runtime::{ShelfUiHandle, ShowReason},
    shelf_services::toggle_capture_pause,
};

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
    static ACTIVATION: RefCell<Option<ActivationToken>> = const { RefCell::new(None) };
}

fn with_host(callback: impl FnOnce(&Host)) {
    if let Some(host) = HOST.with_borrow(Clone::clone) {
        callback(&host);
    }
}

pub(crate) fn select_backend() -> Result<()> {
    let mut builder =
        winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
    if linux::is_wayland() {
        builder.with_wayland();
    } else {
        builder.with_x11();
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(|attrs| {
            let token = ACTIVATION.with_borrow_mut(Option::take);
            let attrs = if let Some(token) = token {
                attrs.with_activation_token(token)
            } else {
                attrs
            };
            attrs
                .with_active(false)
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_title("Slipstream Shelf")
                .with_name("app.slipstream.agent", "slipstream")
        })
        .select()?;
    Ok(())
}

pub(super) fn update_hotkey(
    patch: crate::runtime::SettingsPatch,
) -> Result<crate::runtime::SettingsSnapshot> {
    HOST.with_borrow(Clone::clone)
        .ok_or_else(|| anyhow::anyhow!("Shelf is not ready"))?
        .update_hotkey(patch)
}

pub(super) fn dispatch(command: Command) {
    let _ = slint::invoke_from_event_loop(move || {
        with_host(|host| {
            let result = match command {
                Command::Show(ShowReason::Hotkey) if host.visibility.is_open() => host.focus(true),
                Command::Toggle if host.visibility.is_open() => host.hide(),
                Command::Show(reason) => host.show(reason),
                Command::Toggle => host.show(ShowReason::Hotkey),
                Command::Drag => host.show(ShowReason::Hotkey).map(|()| {
                    if let Some(controller) = host.controller.borrow().as_ref() {
                        controller.set_mode(ShelfMode::Drag);
                    }
                }),
                Command::Hide => host.hide(),
            };
            host.report(result);
        });
    });
}

pub(super) fn hover_window_state() -> HoverWindowState {
    HoverWindowState::default()
}

pub(crate) struct DesktopShelf {
    _watching: Arc<()>,
}

impl DesktopShelf {
    pub(crate) fn install(runtime: Arc<Runtime>, api: Arc<AgentShelfApi>) -> Self {
        let host = Rc::new(Host {
            runtime: runtime.clone(),
            api,
            controller: RefCell::new(None),
            visibility: Visibility::default(),
            x11: RefCell::new(None),
            x11_shortcut: RefCell::new(None),
            portal: RefCell::new(None),
            input_config: RefCell::new(None),
            placement: Cell::new(None),
            bounds: Cell::new(None),
            hover: RefCell::new(HoverTriggerMachine::new(Default::default())),
            auto_close: RefCell::new(HoverAutoCloseMachine::new(24)),
            hover_open: Cell::new(false),
            hover_timer: Timer::default(),
            arrival_timer: Timer::default(),
            started: Instant::now(),
            dropped_files: RefCell::new(Vec::new()),
            pending_window: RefCell::new(None),
            portal_prefers_light: Cell::new(None),
        });
        HOST.with_borrow_mut(|slot| *slot = Some(host));
        let _ = runtime.shelf_ui.set(Arc::new(SlintShelfUi));
        let init_guard = runtime.begin_background_work();
        Timer::single_shot(Duration::ZERO, move || {
            let _guard = init_guard;
            with_host(Host::refresh_inputs);
        });
        let watching = Arc::new(());
        let alive = Arc::downgrade(&watching);
        runtime.watch_settings(move || {
            if alive.upgrade().is_none() {
                return false;
            }
            let _ = slint::invoke_from_event_loop(|| with_host(Host::refresh_inputs));
            true
        });
        Self {
            _watching: watching,
        }
    }
}

impl Drop for DesktopShelf {
    fn drop(&mut self) {
        if let Some(host) = HOST.with_borrow_mut(Option::take) {
            host.report(host.hide());
        }
    }
}

#[derive(PartialEq)]
struct InputConfig {
    enabled: bool,
    hotkey: String,
    capture: bool,
    hover: bool,
}

struct Host {
    runtime: Arc<Runtime>,
    api: Arc<AgentShelfApi>,
    controller: RefCell<Option<Rc<ShelfController>>>,
    visibility: Visibility,
    x11: RefCell<Option<X11Inputs>>,
    x11_shortcut: RefCell<Option<(cloudwind_platform::HotkeySpec, X11Inputs)>>,
    portal: RefCell<Option<Portal>>,
    input_config: RefCell<Option<InputConfig>>,
    placement: Cell<Option<(Rect, Edge)>>,
    bounds: Cell<Option<Rect>>,
    hover: RefCell<HoverTriggerMachine>,
    auto_close: RefCell<HoverAutoCloseMachine>,
    hover_open: Cell<bool>,
    hover_timer: Timer,
    arrival_timer: Timer,
    started: Instant,
    dropped_files: RefCell<Vec<PathBuf>>,
    pending_window: RefCell<Option<slint::JoinHandle<()>>>,
    portal_prefers_light: Cell<Option<bool>>,
}

impl Host {
    fn report(&self, result: Result<()>) {
        if let Err(error) = result {
            self.runtime.record_error(format!("Shelf: {error:#}"));
        }
    }

    fn update_hotkey(&self, patch: crate::runtime::SettingsPatch) -> Result<crate::runtime::SettingsSnapshot> {
        if linux::is_wayland() {
            anyhow::bail!("Change this shortcut in your desktop's global shortcut settings");
        }
        let mut registration = None;
        let snapshot = self.runtime.update_settings_checked(patch, |next| {
            let spec = cloudwind_platform::parse_hotkey(&next.hotkey)?;
            if !spec.modifiers.any() {
                anyhow::bail!("Choose a shortcut with at least one modifier");
            }
            let active = self.input_config.borrow();
            if active.as_ref().is_some_and(|config|
                config.enabled && cloudwind_platform::parse_hotkey(&config.hotkey).ok().as_ref() == Some(&spec)
            ) {
                return Ok(());
            }
            let (guard, failures) = X11Inputs::start(Some(&spec), None, false, |event| {
                if matches!(event, Input::Open) {
                    SlintShelfUi.show(ShowReason::Hotkey);
                }
            })?;
            if let Some(error) = failures.first() {
                anyhow::bail!("Could not register {spec}. It may already be in use. ({error})");
            }
            if next.enabled {
                registration = Some((spec, guard));
            }
            Ok(())
        })?;
        if registration.is_some() {
            *self.x11_shortcut.borrow_mut() = registration;
        }
        self.refresh_inputs();
        Ok(snapshot)
    }

    fn refresh_inputs(&self) {
        let config = self.runtime.with_shelf_settings(|settings| InputConfig {
            enabled: settings.enabled,
            hotkey: settings.hotkey.clone(),
            capture: settings.clipboard_capture,
            hover: settings.hover_open_enabled,
        });
        if !config.enabled {
            self.report(self.hide());
        } else if let Some(controller) = self.controller.borrow().clone() {
            let settings = self.runtime.shelf_settings();
            let placement = self.placement.get();
            let edge_changed = placement
                .is_some_and(|(_, edge)| edge != platform_edge(settings.position));
            if self.visibility.is_open() && edge_changed {
                self.report(self.hide());
            } else {
                let (floating, edge_gap) = self.style_for(settings.style, placement.is_some());
                controller.set_shelf_style(floating, edge_gap);
                controller.set_shelf_size(settings.shelf_size);
                controller.set_theme(self.resolve_linux_theme(settings.appearance, false));
                controller.set_card_size(settings.card_size);
                controller.set_card_typography(settings.text_size, settings.text_weight);
                controller.set_previews_enabled(settings.show_previews);
                if self.visibility.is_open() {
                    self.report(self.fit_canvas());
                    controller.window().window().request_redraw();
                }
            }
        }
        if self.input_config.borrow().as_ref() == Some(&config) {
            return;
        }
        self.x11.borrow_mut().take();
        let keep_shortcut = config.enabled && self.x11_shortcut.borrow().as_ref().is_some_and(
            |(spec, _)| cloudwind_platform::parse_hotkey(&config.hotkey).ok().as_ref() == Some(spec),
        );
        if !keep_shortcut {
            self.x11_shortcut.borrow_mut().take();
        }
        self.portal.borrow_mut().take();
        self.hover_timer.stop();
        self.hover.borrow_mut().reset();
        let result = if config.enabled {
            self.register_inputs(&config)
        } else {
            Ok(())
        };
        *self.input_config.borrow_mut() = Some(config);
        self.report(result);
    }

    fn register_inputs(&self, config: &InputConfig) -> Result<()> {
        let open = cloudwind_platform::parse_hotkey(&config.hotkey)?;
        let pause = cloudwind_platform::parse_hotkey(DEFAULT_PAUSE_HOTKEY)?;
        if linux::is_wayland() {
            let runtime = self.runtime.clone();
            let portal = Portal::start(
                open,
                config.capture.then_some(pause),
                |activation| match activation {
                    Activation::Open(token) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            with_host(|host| {
                                if host.visibility.is_open() {
                                    host.report(host.focus(true));
                                } else {
                                    ACTIVATION.with_borrow_mut(|slot| {
                                        *slot = token.map(ActivationToken::from_raw)
                                    });
                                    host.report(host.show(ShowReason::Hotkey));
                                }
                            })
                        });
                    }
                    Activation::Pause => {
                        toggle_capture_pause();
                    }
                    Activation::ColorScheme(is_light) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            with_host(|host| host.system_theme_changed(is_light));
                        });
                    }
                },
                move |error| {
                    runtime.record_error(format!("Global shortcut unavailable: {error:#}"))
                },
            )?;
            *self.portal.borrow_mut() = Some(portal);
            return Ok(());
        }
        let motion_queued = AtomicBool::new(false);
        let (guard, failures) = X11Inputs::start(
            self.x11_shortcut.borrow().is_none().then_some(&open),
            config.capture.then_some(&pause),
            config.hover,
            {
                let motion_queued = Arc::new(motion_queued);
                move |event| match event {
                    Input::Open => SlintShelfUi.show(ShowReason::Hotkey),
                    Input::Pause => {
                        toggle_capture_pause();
                    }
                    Input::Motion => {
                        if !motion_queued.swap(true, Ordering::Relaxed) {
                            let queued = motion_queued.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                queued.store(false, Ordering::Relaxed);
                                with_host(Host::pointer_changed);
                            });
                        }
                    }
                }
            },
        )?;
        *self.x11.borrow_mut() = Some(guard);
        for failure in failures {
            self.runtime.record_error(failure);
        }
        Ok(())
    }

    fn pointer_changed(&self) {
        let Ok(sample) = linux::sample_pointer() else {
            return;
        };
        let (preferred, delay) = self.runtime.with_shelf_settings(|settings| {
            (
                platform_edge(settings.position),
                Duration::from_millis(
                    clamp_hover_open_delay_ms(settings.hover_open_delay_ms).into(),
                ),
            )
        });
        let now = self.started.elapsed();
        let (trigger, close, deadline) = if self.visibility.is_open() {
            let Some((_, edge)) = self.placement.get() else {
                return;
            };
            let mut machine = self.auto_close.borrow_mut();
            let engaged = self.controller.borrow().as_ref().is_some_and(|controller| {
                let ui = controller.window();
                controller.is_dragging()
                    || ui.get_keyboard_active()
                    || ui.get_category_menu_open()
                    || ui.get_pill_menu_open()
                    || ui.get_show_about()
                    || ui.get_mode() == cloudwind_shelf_ui::UiShelfMode::Drag
            });
            let action = machine.step(
                AutoCloseSample {
                    cursor: sample.point,
                    shelf_visible: true,
                    opened_by_hover: self.hover_open.get(),
                    engaged,
                    shelf_rect: self.bounds.get(),
                    monitor_rect: Some(sample.monitor),
                    edge,
                    scale: self.scale(Some(sample.scale)),
                },
                now,
                DEFAULT_AUTO_CLOSE_DELAY,
            );
            (
                HoverAction::None,
                action,
                hover_deadline(
                    HoverState::Idle,
                    machine.state(),
                    delay,
                    DEFAULT_AUTO_CLOSE_DELAY,
                ),
            )
        } else {
            let Some(edge) = sample.edges.resolve(preferred) else {
                self.hover.borrow_mut().reset();
                self.hover_timer.stop();
                return;
            };
            let mut machine = self.hover.borrow_mut();
            let action = machine.step(
                HoverSample {
                    cursor: sample.point,
                    monitor: sample.monitor,
                    work: sample.work,
                    edge,
                    scale: self.scale(Some(sample.scale)),
                    button_active: sample.button_down,
                    suppressed: false,
                    shelf_visible: false,
                },
                now,
                delay,
            );
            (
                action,
                AutoCloseAction::None,
                hover_deadline(
                    machine.state(),
                    AutoCloseState::Disarmed,
                    delay,
                    DEFAULT_AUTO_CLOSE_DELAY,
                ),
            )
        };
        if let Some(deadline) = deadline {
            self.hover_timer
                .start(TimerMode::SingleShot, deadline.saturating_sub(now), || {
                    with_host(Host::pointer_changed)
                });
        } else {
            self.hover_timer.stop();
        }
        if let HoverAction::Trigger { point } = trigger {
            self.report(self.show(ShowReason::Hover(point)));
        }
        if close == AutoCloseAction::Close {
            self.report(self.hide());
        }
    }

    fn scale(&self, x11_hint: Option<f32>) -> f32 {
        let win_scale = self.controller.borrow().as_ref().map(|controller| {
            controller.window().window().scale_factor()
        });
        match (win_scale, x11_hint) {
            // Prefer the live winit scale once a window exists and differs from the 1.0 default
            // (or when no X11 DPI hint is supplied, such as Wayland).
            (Some(ws), Some(hint)) if ws.is_finite() && ws > 0.0 => {
                if (ws - 1.0).abs() > f32::EPSILON || !hint.is_finite() || hint <= 0.0 {
                    ws
                } else {
                    hint
                }
            }
            (Some(ws), None) if ws.is_finite() && ws > 0.0 => ws,
            (_, Some(hint)) if hint.is_finite() && hint > 0.0 => hint,
            _ => 1.0,
        }
    }

    fn create_controller(&self) -> Result<Rc<ShelfController>> {
        let ui = ShelfWindow::new()?;
        ui.set_native_host(true);
        let controller = Rc::new(ShelfController::attach(ui, self.api.clone()));
        let ui = controller.window();
        ui.on_request_close(|| SlintShelfUi.hide());
        ui.on_item_picked(|| SlintShelfUi.hide());
        ui.on_request_text_focus(|| with_host(|host| host.report(host.focus(false))));
        ui.window().on_close_requested(|| {
            SlintShelfUi.hide();
            slint::CloseRequestResponse::KeepWindowShown
        });
        let resize = || {
            Timer::single_shot(Duration::ZERO, || {
                with_host(|host| host.report(host.fit_canvas()))
            })
        };
        let relayout = || {
            Timer::single_shot(Duration::ZERO, || {
                with_host(|host| host.report(host.relayout_for_display_change()))
            })
        };
        ui.on_menu_canvas_changed(resize);
        controller.on_preview_canvas_changed(resize);
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::HoveredFile(_) => with_host(|host| host.set_drop_mode(true)),
                WindowEvent::HoveredFileCancelled => with_host(|host| host.set_drop_mode(false)),
                WindowEvent::DroppedFile(path) => {
                    with_host(|host| host.queue_dropped_file(path.clone()))
                }
                WindowEvent::ScaleFactorChanged { .. } => relayout(),
                WindowEvent::ThemeChanged(theme) => {
                    let is_light = matches!(theme, winit::window::Theme::Light);
                    with_host(|host| host.system_theme_changed(is_light));
                }
                _ => {}
            }
            EventResult::Propagate
        });
        Ok(controller)
    }

    fn style_for(&self, style: ShelfStyle, has_x11_placement: bool) -> (bool, f32) {
        // Wayland windows cannot self-position flush to a monitor edge, so they always render
        // as a floating panel with symmetric shadow gutters (`edge_gap = 0.0`). On X11, Floating
        // uses the standard 12px edge gap and Docked attaches flush to the work-area edge.
        if !has_x11_placement {
            (true, 0.0)
        } else if style == ShelfStyle::Floating {
            (true, default_edge_gap_logical())
        } else {
            (false, 0.0)
        }
    }

    fn resolve_linux_theme(&self, appearance: ShelfAppearance, refresh_portal: bool) -> ThemeMode {
        if appearance != ShelfAppearance::System {
            return resolve_theme(appearance, false);
        }
        let prefers_light = if !refresh_portal {
            self.portal_prefers_light.get()
        } else {
            None
        }
        .or_else(|| {
            let live = read_portal_color_scheme();
            if live.is_some() {
                self.portal_prefers_light.set(live);
            }
            live
        })
        .unwrap_or(false);
        resolve_theme(appearance, prefers_light)
    }

    fn system_theme_changed(&self, is_light: bool) {
        self.portal_prefers_light.set(Some(is_light));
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

    fn show(&self, reason: ShowReason) -> Result<()> {
        let settings = self.runtime.shelf_settings();
        if !settings.enabled || self.visibility.is_open() {
            return Ok(());
        }
        let sample = if linux::is_wayland() {
            None
        } else {
            Some(linux::sample_pointer()?)
        };
        let placement = sample.and_then(|PointerSample { work, edges, .. }| {
            edges
                .resolve(platform_edge(settings.position))
                .map(|edge| (work, edge))
        });
        self.placement.set(placement);
        let controller = self.create_controller()?;
        let ui = controller.window();
        let x11_scale = sample.map(|sample| sample.scale);
        self.layout(&controller, sample.map(|sample| sample.work), x11_scale);
        let (floating, edge_gap) = self.style_for(settings.style, placement.is_some());
        controller.set_shelf_style(floating, edge_gap);
        controller.set_shelf_size(settings.shelf_size);
        controller.set_theme(self.resolve_linux_theme(settings.appearance, true));
        controller.set_card_size(settings.card_size);
        controller.set_card_typography(settings.text_size, settings.text_weight);
        controller.set_previews_enabled(settings.show_previews);
        controller.resume();
        if matches!(reason, ShowReason::Arrival(_)) {
            controller.select_tab("quick-send");
            self.arrival_timer
                .start(TimerMode::SingleShot, Duration::from_secs(5), || {
                    SlintShelfUi.hide()
                });
        }
        *self.controller.borrow_mut() = Some(controller.clone());
        self.visibility.map();
        self.visibility.open();
        self.hover_open.set(matches!(reason, ShowReason::Hover(_)));
        *self.auto_close.borrow_mut() = HoverAutoCloseMachine::new(24);
        self.runtime.set_shelf_open(true);
        let result = (|| {
            self.fit_canvas()?;
            if let Some(window) = window_id(ui) {
                linux::prepare_window(window)?;
            }
            ui.show()?;
            ui.invoke_focus_cards();
            let ui = ui.clone_strong();
            let pending = slint::spawn_local(async move {
                let ready = ui.window().winit_window().await;
                with_host(|host| {
                    host.pending_window.borrow_mut().take();
                    let result = ready.map_err(anyhow::Error::from).and_then(|native| {
                        if let Some(window) = window_id(&ui) {
                            native.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
                            linux::prepare_window(window)?;
                        }
                        if let Some(controller) = host.controller.borrow().as_ref() {
                            let monitor = native
                                .current_monitor()
                                .or_else(|| native.available_monitors().next());
                            let work = monitor.map(|monitor| {
                                let position = monitor.position();
                                let size = monitor.size();
                                Rect::new(position.x, position.y, size.width, size.height)
                            });
                            host.layout(controller, work, x11_scale);
                        }
                        host.fit_canvas()
                    });
                    host.report(result);
                });
            })?;
            *self.pending_window.borrow_mut() = Some(pending);
            Ok(())
        })();
        if result.is_err() {
            self.report(self.hide());
        }
        result
    }

    fn layout(&self, controller: &ShelfController, work: Option<Rect>, scale_hint: Option<f32>) {
        let ui = controller.window();
        let win_scale = ui.window().scale_factor();
        let scale = if win_scale.is_finite() && (win_scale - 1.0).abs() > f32::EPSILON && win_scale > 0.0 {
            win_scale
        } else if let Some(hint) = scale_hint.filter(|s| s.is_finite() && *s > 0.0) {
            hint
        } else if win_scale.is_finite() && win_scale > 0.0 {
            win_scale
        } else {
            1.0
        };
        let (edge, along, depth) = self
            .placement
            .get()
            .or_else(|| work.map(|work| (work, Edge::Top)))
            .map(|(work, edge)| {
                let (along, depth) = cloudwind_platform::work_extent_logical(work, scale, edge);
                (edge, along, depth)
            })
            .unwrap_or((Edge::Top, 800.0, 500.0));
        controller.set_position(
            match edge {
                Edge::Top => ShelfEdge::Top,
                Edge::Bottom => ShelfEdge::Bottom,
                Edge::Left => ShelfEdge::Left,
                Edge::Right => ShelfEdge::Right,
            },
            along,
            depth,
        );
    }

    fn relayout_for_display_change(&self) -> Result<()> {
        if !self.visibility.is_mapped() {
            return Ok(());
        }
        let controller = self.controller.borrow().clone();
        let Some(controller) = controller else {
            return Ok(());
        };
        let ui = controller.window();
        let (work, scale_hint) = if linux::is_wayland() {
            let work = ui.window().with_winit_window(|native| {
                let monitor = native
                    .current_monitor()
                    .or_else(|| native.available_monitors().next())?;
                let pos = monitor.position();
                let size = monitor.size();
                Some(Rect::new(pos.x, pos.y, size.width, size.height))
            }).flatten();
            (work, None)
        } else if let Ok(sample) = linux::sample_pointer() {
            let preferred = platform_edge(self.runtime.with_shelf_settings(|s| s.position));
            if let Some(edge) = sample.edges.resolve(preferred) {
                self.placement.set(Some((sample.work, edge)));
            }
            (Some(sample.work), Some(sample.scale))
        } else {
            (None, None)
        };
        self.layout(&controller, work, scale_hint);
        self.fit_canvas()
    }

    fn fit_canvas(&self) -> Result<()> {
        if !self.visibility.is_mapped() {
            return Ok(());
        }
        let controller = self.controller.borrow();
        let Some(controller) = controller.as_ref() else {
            return Ok(());
        };
        let ui = controller.window();
        let width = ui.get_shelf_canvas_width();
        let height = ui.get_shelf_canvas_height();
        if let (Some((work, edge)), Some(window)) = (self.placement.get(), window_id(ui)) {
            let size = Size {
                width: width.ceil() as u32,
                height: height.ceil() as u32,
            };
            let bounds = edge_rect(work, size, ui.window().scale_factor(), edge);
            // Match Slint/winit's physical size and X11's configure_window to the exact pixel
            // so fractional Xft.dpi scales never leave a 1 px seam against the mounted edge.
            ui.window()
                .set_size(PhysicalSize::new(bounds.width, bounds.height));
            linux::place(window, bounds)?;
            self.bounds.set(Some(bounds));
        } else {
            ui.window().set_size(LogicalSize::new(width, height));
        }
        Ok(())
    }

    fn focus(&self, search: bool) -> Result<()> {
        if let Some(controller) = self.controller.borrow().as_ref() {
            self.arrival_timer.stop();
            let ui = controller.window();
            if let Some(window) = window_id(ui) {
                linux::accept_keyboard(window)?;
            }
            ui.window()
                .with_winit_window(winit::window::Window::focus_window);
            ui.set_keyboard_active(true);
            if search {
                ui.invoke_focus_search();
            }
        }
        Ok(())
    }

    fn queue_dropped_file(&self, path: PathBuf) {
        let mut files = self.dropped_files.borrow_mut();
        if files.is_empty() {
            Timer::single_shot(Duration::ZERO, || with_host(Host::save_dropped_files));
        }
        files.push(path);
    }

    fn set_drop_mode(&self, active: bool) {
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.set_mode(if active {
                ShelfMode::Drag
            } else {
                ShelfMode::Normal
            });
        }
    }

    fn save_dropped_files(&self) {
        let files = self.dropped_files.take();
        if files.is_empty() {
            return;
        }
        let incoming = IncomingDrag {
            files,
            ..Default::default()
        };
        let controller = self.controller.borrow();
        let Some(controller) = controller.as_ref() else {
            return;
        };
        let target = (!linux::is_wayland())
            .then(|| linux::sample_pointer().ok())
            .flatten()
            .and_then(|sample| {
                self.bounds.get().map(|bounds| {
                    let scale = controller.window().window().scale_factor();
                    controller.drop_target_at(
                        (sample.point.x - bounds.x) as f32 / scale,
                        (sample.point.y - bounds.y) as f32 / scale,
                    )
                })
            })
            .unwrap_or_else(|| "history".into());
        controller.set_mode(ShelfMode::Normal);
        if target.is_empty() {
            return;
        }
        if target == "quick-send" {
            if let Some(device) = controller.selected_device() {
                let alias = controller.window().get_selected_device_alias().to_string();
                controller.track_send(alias, send_drop(&self.api, incoming, device));
            } else {
                controller.show_toast_kind(
                    cloudwind_shelf_ui::ToastKind::Error,
                    "Pair your phone to send",
                );
            }
            return;
        }
        let category = (target != "history").then(|| cloudwind_shelf_core::CategoryId(target));
        let api = self.api.clone();
        let result = std::thread::Builder::new()
            .name("shelf-drop".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                if let Err(error) = api.save_drop(&drop_input(incoming, None), category) {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_host(|host| host.report(Err(error.into())))
                    });
                }
            });
        self.report(result.map(|_| ()).map_err(Into::into));
    }

    fn hide(&self) -> Result<()> {
        if !self.visibility.begin_hide() {
            return Ok(());
        }
        self.hover_timer.stop();
        self.arrival_timer.stop();
        self.hover_open.set(false);
        self.placement.set(None);
        self.bounds.set(None);
        self.dropped_files.borrow_mut().clear();
        if let Some(pending) = self.pending_window.borrow_mut().take() {
            pending.abort();
        }
        let mut result = Ok(());
        if let Some(controller) = self.controller.borrow_mut().take() {
            controller.begin_hide();
            finish_hide(
                &controller,
                &*self.api,
                || {
                    result = controller.window().hide().map_err(Into::into);
                },
                || self.api.prune_device_subscribers(),
            );
            // Drop the controller, ShelfWindow, WinitWindowAdapter and softbuffer surface/context
            // before trimming glibc arenas so X11 (even without SLINT_DESTROY_WINDOW_ON_HIDE) and
            // Wayland return all torn-down window/UI heap pages immediately.
            drop(controller);
            // If X11 edge hover is disabled, drop the cached UI-thread X11 display connection too.
            if !linux::is_wayland() && !self.runtime.with_shelf_settings(|s| s.hover_open_enabled) {
                linux::release_display();
            }
            crate::runtime::trim_memory();
        }
        self.visibility.unmap();
        self.runtime.set_shelf_open(false);
        // Schedule the existing event-driven 2.5 s quiet settle (and 65 s follow-up) in Runtime so
        // pages freed asynchronously by the exiting card-thumbnail worker and display teardown are
        // returned without any periodic timer.
        self.runtime.note_background_activity();
        result
    }
}

fn window_id(ui: &ShelfWindow) -> Option<u32> {
    ui.window()
        .window_handle()
        .window_handle()
        .ok()
        .and_then(|handle| linux::window_id(&ShelfWindowHandle::new(handle.as_raw())))
}
