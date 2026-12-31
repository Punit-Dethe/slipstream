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
        hover_activation_band_on, hover_deadline, AutoCloseAction, AutoCloseSample, AutoCloseState,
        HoverAction, HoverAutoCloseMachine, HoverSample, HoverState, HoverTriggerMachine,
    },
    linux::{self, Input, PointerSample, PointerWatch, X11Inputs},
    selection::{ClipboardChangeWatch, ForegroundWindow},
    Edge, HoverWindowState, IncomingDrag, Rect, ShelfWindowHandle, Size, DEFAULT_AUTO_CLOSE_DELAY,
};
use cloudwind_shelf_core::{
    clamp_hover_open_delay_ms, CategoryId, ItemId, ShelfAppearance, ShelfEdge, ShelfStyle,
    ShortcutAction,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        winit_030::{winit, EventResult, WinitWindowAccessor},
        ComponentHandle, LogicalSize, PhysicalSize, Timer, TimerMode,
    },
    NotchEvent, PickKeySample, ShelfController, ShelfMode, ShelfWindow, ThemeMode, UiShelfMode,
};
use raw_window_handle::HasWindowHandle;
use winit::platform::{
    startup_notify::WindowAttributesExtStartupNotify, wayland::EventLoopBuilderExtWayland,
    x11::{WindowAttributesExtX11, WindowType},
};
use winit::window::ActivationToken;
use winit::{
    event::WindowEvent, platform::wayland::WindowAttributesExtWayland,
    platform::x11::EventLoopBuilderExtX11,
};

use super::linux_gnome_keys as gnome_keys;
use super::linux_portal::{read_portal_color_scheme, Activation, Portal, PortalBinding};
use super::{
    default_edge_gap_logical, drop_input, finish_hide, paste_stack_host::StackShelfStatus,
    platform_edge, resolve_theme, send_drop, Command, SlintShelfUi, Visibility,
};
use crate::{
    runtime::Runtime,
    shelf_api::AgentShelfApi,
    shelf_runtime::{BatchTransferUpdate, CaptureFeedback, ShelfUiHandle, ShowReason},
    shortcuts::{self, Binding, Wanted},
};

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
    static ACTIVATION: RefCell<Option<ActivationToken>> = const { RefCell::new(None) };
    /// The next window to be created wants the keyboard.
    static WANTS_KEYBOARD: Cell<bool> = const { Cell::new(false) };
}

fn with_host(callback: impl FnOnce(&Host)) {
    if let Some(host) = HOST.with_borrow(Clone::clone) {
        callback(&host);
    }
}

pub(crate) fn select_backend() -> Result<()> {
    let mut builder =
        winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
    if linux::wayland_windows() {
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
            let attrs = WindowAttributesExtX11::with_override_redirect(
                attrs,
                linux::unmanaged_windows(),
            );
            // For a desktop that manages the window: like its own panel, without a frame. Sway
            // gives the keyboard to every window as it appears, except to a notification.
            linux::expect_window("app.slipstream.agent");
            let kind = if WANTS_KEYBOARD.take() {
                WindowType::Dock
            } else {
                WindowType::Notification
            };
            let attrs = WindowAttributesExtX11::with_x11_window_type(attrs, vec![kind]);
            WindowAttributesExtWayland::with_name(attrs, "app.slipstream.agent", "slipstream")
                .with_active(false)
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_title("Slipstream Shelf")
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
                Command::Show(ShowReason::Hotkey) if host.is_stack_open() => {
                    host.expand_from_stack(true)
                }
                Command::Toggle if host.is_stack_open() => host.expand_from_stack(false),
                // As on Windows: the shortcut closes the shelf that has the keyboard.
                Command::Show(ShowReason::Hotkey) if host.visibility.is_open() => {
                    if host.has_keyboard() {
                        host.hide()
                    } else {
                        host.focus(true)
                    }
                }
                Command::Show(ShowReason::Collection(id)) if host.visibility.is_open() => {
                    if host.is_stack_open() {
                        let _ = host.expand_from_stack(false);
                    }
                    host.select_collection(id.as_ref());
                    host.focus(false)
                }
                Command::Show(ShowReason::Drop) if host.visibility.is_open() => {
                    if host.is_stack_open() {
                        let _ = host.expand_from_stack(false);
                    }
                    if let Some(controller) = host.controller.borrow().as_ref() {
                        controller.select_tab("quick-send");
                    }
                    host.focus(false)
                }
                Command::Toggle if host.visibility.is_open() => host.hide(),
                Command::Show(ShowReason::Collection(id)) => host
                    .show(ShowReason::Collection(id))
                    .and_then(|()| host.focus(false)),
                Command::Show(ShowReason::Drop) => {
                    host.show(ShowReason::Drop).and_then(|()| host.focus(false))
                }
                Command::Show(reason) => host.show(reason),
                Command::Toggle => host.show(ShowReason::Hotkey),
                Command::Drag => host.show(ShowReason::Hotkey).map(|()| {
                    if let Some(controller) = host.controller.borrow().as_ref() {
                        controller.set_mode(ShelfMode::Drag);
                    }
                }),
                Command::Hide => host.hide(),
                Command::PasteStack => host.paste_stack_shortcut(),
                Command::KeepOpen(enabled) => {
                    host.keep_open.set(enabled);
                    if enabled {
                        host.show(ShowReason::Hotkey)
                    } else {
                        host.hide()
                    }
                }
                Command::SuspendShortcuts(suspended) => {
                    host.suspended.set(suspended);
                    host.refresh_inputs();
                    Ok(())
                }
                Command::RunShortcut(keys) => {
                    host.run_shortcut(&keys);
                    Ok(())
                }
            };
            host.report(result);
        });
    });
}

pub(super) fn dispatch_feedback(feedback: CaptureFeedback) {
    let _ = slint::invoke_from_event_loop(move || {
        if linux::wayland_windows() {
            // No positioned overlay windows for regular Wayland clients: log it instead.
            let (notice, device) = super::capture_notice(&feedback);
            let (lead, name) = cloudwind_shelf_ui::status_notch_text(notice, &device);
            with_host(|host| {
                host.runtime
                    .record_info(format!("{lead} {name}").trim().to_owned())
            });
            return;
        }
        super::notch_presenter::feedback(feedback, |message| {
            with_host(|host| {
                if let Some(controller) = host.controller.borrow().as_ref() {
                    controller.show_toast(message);
                }
            });
        });
    });
}

/// Files going from or to your devices while the shelf is closed: how far, and how it ended.
pub(super) fn dispatch_batch(update: BatchTransferUpdate) {
    dispatch_notch(match update {
        BatchTransferUpdate::Progress {
            batch_id,
            device,
            direction,
            done,
            total,
            bytes_done,
            bytes_total,
        } => NotchEvent::BatchProgress {
            batch_id,
            direction,
            device,
            done,
            total,
            bytes_done,
            bytes_total,
        },
        BatchTransferUpdate::Complete {
            batch_id,
            device,
            direction,
            succeeded,
            total,
            failed,
        } => NotchEvent::BatchComplete {
            batch_id,
            direction,
            device,
            succeeded,
            total,
            failed,
        },
    });
}

fn dispatch_notch(event: NotchEvent) {
    // Native Wayland windows cannot be placed at the top of the screen.
    if !linux::wayland_windows() {
        let _ = slint::invoke_from_event_loop(move || {
            super::notch_presenter::download_notice(event)
        });
    }
}

pub(super) fn dispatch_device_joined(name: String) {
    let _ = slint::invoke_from_event_loop(move || {
        if linux::wayland_windows() {
            with_host(|host| {
                host.runtime
                    .record_info(format!("Add {name} to your devices? Open Send to review."))
            });
            return;
        }
        super::notch_presenter::device_joined(name, |message| {
            with_host(|host| {
                if let Some(controller) = host.controller.borrow().as_ref() {
                    controller.show_toast(message);
                }
            });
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
        let api_for_stack = Arc::clone(&api);
        let host = Rc::new(Host {
            runtime: runtime.clone(),
            api,
            controller: RefCell::new(None),
            visibility: Visibility::default(),
            x11: RefCell::new(None),
            portal: RefCell::new(None),
            input_config: RefCell::new(None),
            placement: Cell::new(None),
            bounds: Cell::new(None),
            hover: RefCell::new(HoverTriggerMachine::new(Default::default())),
            auto_close: RefCell::new(HoverAutoCloseMachine::new(24)),
            hover_open: Cell::new(false),
            hover_timer: Timer::default(),
            keep_open: Cell::new(false),
            outside_press: Cell::new(false),
            opened_for_drag: Cell::new(false),
            drag_close_timer: Timer::default(),
            arrival_timer: Timer::default(),
            pick_timer: Timer::default(),
            strip_timer: Timer::default(),
            strip_visit: Cell::new(StripVisit::New),
            focus_timer: Timer::default(),
            focus_lost_timer: Timer::default(),
            suspended: Cell::new(false),
            pick_keys: Cell::new(PickKeySample::default()),
            started: Instant::now(),
            dropped_files: RefCell::new(Vec::new()),
            pending_window: RefCell::new(None),
            portal_prefers_light: Cell::new(None),
            previous_app: RefCell::new(None),
            paste_in_flight: Cell::new(0),
        });
        HOST.with_borrow_mut(|slot| *slot = Some(host));
        let _ = runtime.shelf_ui.set(Arc::new(SlintShelfUi));
        super::notch_presenter::install(runtime.clone(), notch_hooks());
        super::paste_stack_host::install(stack_hooks(api_for_stack));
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
        super::paste_stack_host::uninstall();
        super::notch_presenter::uninstall();
        if let Some(host) = HOST.with_borrow_mut(Option::take) {
            host.report(host.hide());
        }
    }
}

/// Whether the pointer at the edge came there by itself.
#[derive(Clone, Copy, PartialEq)]
enum StripVisit {
    New,
    /// The strips were gone or covered. A pointer that shows up before `until` (at `point`, if
    /// that is known) was there all along.
    Settling {
        until: Duration,
        point: Option<cloudwind_platform::Point>,
    },
    /// It was there all along, and has not left since.
    Resting,
}

#[derive(PartialEq)]
struct InputConfig {
    enabled: bool,
    /// X11 grabs (open, pause, capture, screenshot, collections), or the portal bindings'
    /// preferred triggers on Wayland.
    shortcuts: Vec<Wanted>,
    /// Wayland capture slot targets.
    slots: Vec<String>,
    hover: bool,
    drag: bool,
    /// Where the strips that feel the pointer go.
    edge: Edge,
}

struct Host {
    runtime: Arc<Runtime>,
    api: Arc<AgentShelfApi>,
    controller: RefCell<Option<Rc<ShelfController>>>,
    visibility: Visibility,
    x11: RefCell<Option<X11Inputs>>,
    portal: RefCell<Option<Portal>>,
    input_config: RefCell<Option<InputConfig>>,
    placement: Cell<Option<(Rect, Edge)>>,
    bounds: Cell<Option<Rect>>,
    hover: RefCell<HoverTriggerMachine>,
    auto_close: RefCell<HoverAutoCloseMachine>,
    hover_open: Cell<bool>,
    hover_timer: Timer,
    keep_open: Cell<bool>,
    outside_press: Cell<bool>,
    opened_for_drag: Cell<bool>,
    drag_close_timer: Timer,
    arrival_timer: Timer,
    pick_timer: Timer,
    /// Brings the strips at the edge back after a click on one, or after the screen changed.
    strip_timer: Timer,
    strip_visit: Cell<StripVisit>,
    focus_timer: Timer,
    focus_lost_timer: Timer,
    /// Settings is recording a shortcut: the keys must reach it.
    suspended: Cell<bool>,
    pick_keys: Cell<PickKeySample>,
    started: Instant,
    dropped_files: RefCell<Vec<PathBuf>>,
    pending_window: RefCell<Option<slint::JoinHandle<()>>>,
    portal_prefers_light: Cell<Option<bool>>,
    /// The X11 window that was active when the shelf opened, for keyboard auto-paste.
    /// Always `None` on Wayland (copy-only).
    previous_app: RefCell<Option<ForegroundWindow>>,
    paste_in_flight: Cell<u32>,
}

impl Host {
    fn report(&self, result: Result<()>) {
        if let Err(error) = result {
            self.runtime.record_error(format!("Shelf: {error:#}"));
        }
    }

    fn update_hotkey(
        &self,
        patch: crate::runtime::SettingsPatch,
    ) -> Result<crate::runtime::SettingsSnapshot> {
        if linux::wayland_session() && gnome_keys::available() {
            let runtime = self.runtime.clone();
            let before = self.runtime.with_shelf_settings(Clone::clone);
            let snapshot = self.runtime.update_settings_checked(patch, |next| {
                let mut probe = next.clone();
                probe.enabled = true;
                let name = |id: &CategoryId| {
                    shortcuts::collection_name(&runtime, id).unwrap_or_default()
                };
                let (wanted, problems) = shortcuts::wanted(&probe, true, name);
                if let Some(problem) = problems.into_iter().next() {
                    anyhow::bail!(problem);
                }
                let (old, _) = shortcuts::wanted(&before, true, name);
                for wanted in &wanted {
                    if old.iter().any(|old| old.spec == wanted.spec) {
                        continue;
                    }
                    if let Some(owner) = gnome_keys::taken_by(&wanted.spec) {
                        anyhow::bail!("{} is already used by {owner}", wanted.spec);
                    }
                }
                Ok(())
            })?;
            self.refresh_inputs();
            return Ok(snapshot);
        }
        if linux::wayland_session() {
            if !linux::kde_desktop() {
                if patch.changes_open_hotkey() {
                    anyhow::bail!(
                        "Change this shortcut in your desktop's global shortcut settings"
                    );
                }
                // Portal bindings are fixed slots; their keys live in the desktop's settings.
                let snapshot = self.runtime.update_settings_checked(patch, |_| Ok(()))?;
                self.refresh_inputs();
                return Ok(snapshot);
            }
            let offered = |settings: &cloudwind_shelf_core::ShelfSettings| {
                let (wanted, _) = shortcuts::wanted(settings, true, |_| String::new());
                portal_bindings(&self.runtime, &wanted, &settings.portal_capture_slots)
            };
            let before = offered(&self.runtime.shelf_settings());
            let runtime = self.runtime.clone();
            let snapshot = self.runtime.update_settings_checked(patch, |next| {
                let (_, problems) = shortcuts::wanted(next, true, |id| {
                    shortcuts::collection_name(&runtime, id).unwrap_or_default()
                });
                problems.into_iter().next().map_or(Ok(()), |it| Err(anyhow::anyhow!(it)))
            })?;
            let after = offered(&self.runtime.shelf_settings());
            self.portal.borrow_mut().take();
            *self.input_config.borrow_mut() = None;
            super::linux_portal::forget_on_kde(before.into_iter().filter_map(|old| {
                let kept = after.iter().any(|new| new.id == old.id && new.trigger == old.trigger);
                (!kept).then_some(old.id)
            }));
            self.refresh_inputs();
            return Ok(snapshot);
        }
        // X11 grabs are exclusive even between our own connections: release ours, try the new
        // set, then register whichever set is saved (the old one if the check failed).
        self.x11.borrow_mut().take();
        *self.input_config.borrow_mut() = None;
        let runtime = self.runtime.clone();
        let result = self.runtime.update_settings_checked(patch, |next| {
            let mut probe = next.clone();
            probe.enabled = true;
            let (wanted, problems) = shortcuts::wanted(&probe, true, |id| {
                shortcuts::collection_name(&runtime, id).unwrap_or_default()
            });
            if let Some(problem) = problems.into_iter().next() {
                anyhow::bail!(problem);
            }
            let specs: Vec<_> = wanted.iter().map(|wanted| wanted.spec.clone()).collect();
            let (_trial, failures) = X11Inputs::start(&specs, None, |_| {})?;
            if let Some((Some(index), error)) = failures.into_iter().next() {
                anyhow::bail!("{} is already used by another app ({error})", specs[index]);
            }
            Ok(())
        });
        self.refresh_inputs();
        result
    }

    fn refresh_inputs(&self) {
        let config = self.runtime.with_shelf_settings(|settings| InputConfig {
            enabled: settings.enabled,
            shortcuts: if self.suspended.get() {
                Vec::new()
            } else {
                shortcuts::wanted(settings, true, |_| String::new()).0
            },
            slots: settings.portal_capture_slots.clone(),
            hover: settings.hover_open_enabled,
            drag: settings.hot_zone_enabled,
            edge: platform_edge(settings.position),
        });
        // Not inside the `if let`: hiding takes the controller while the borrow would still last.
        let controller = self.controller.borrow().clone();
        if !config.enabled {
            super::paste_stack_host::stop();
            self.report(self.hide());
        } else if let Some(controller) = controller {
            let settings = self.runtime.shelf_settings();
            let placement = self.placement.get();
            let edge_changed =
                placement.is_some_and(|(_, edge)| edge != platform_edge(settings.position));
            if self.visibility.is_open() && edge_changed {
                self.report(self.hide());
            } else {
                let (floating, edge_gap) = self.style_for(settings.style, placement.is_some());
                controller.set_shelf_style(floating, edge_gap);
                controller.set_shelf_breadth(settings.effective_shelf_breadth());
                controller.set_card_typography(
                    settings.effective_card_text_size_delta(),
                    settings.effective_card_text_weight(),
                );
                controller.set_card_tone(settings.effective_card_tone());
                controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
                controller.set_theme(self.resolve_linux_theme(settings.appearance, false));
                controller.set_card_size(settings.card_size);
                controller.set_previews_enabled(settings.show_previews);
                controller.set_link_previews_enabled(settings.link_preview_opt_in);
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
        self.portal.borrow_mut().take();
        self.hover_timer.stop();
        self.hover.borrow_mut().reset();
        let result = if config.enabled {
            self.register_inputs(&config)
        } else {
            self.sync_gnome_keys(&[]);
            Ok(())
        };
        *self.input_config.borrow_mut() = Some(config);
        self.report(result);
    }

    fn register_inputs(&self, config: &InputConfig) -> Result<()> {
        let Some(ui) = self.runtime.shelf_ui.get().cloned() else {
            return Ok(());
        };
        let gnome = linux::wayland_session() && gnome_keys::available();
        if gnome {
            self.sync_gnome_keys(&config.shortcuts);
        }
        if linux::wayland_session() {
            let runtime = self.runtime.clone();
            let failed = self.runtime.clone();
            let ui = ui.clone();
            let portal = Portal::start(
                (!gnome).then(|| portal_bindings(&self.runtime, &config.shortcuts, &config.slots)),
                move |activation| match activation {
                    Activation::Open(token) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            with_host(|host| {
                                if !host.visibility.is_open() {
                                    ACTIVATION.with_borrow_mut(|slot| {
                                        *slot = token.map(ActivationToken::from_raw)
                                    });
                                }
                            });
                            dispatch(Command::Show(ShowReason::Hotkey));
                        });
                    }
                    Activation::Shortcut(id) => {
                        if let Some(binding) = portal_action(&runtime, &id) {
                            shortcuts::run(
                                &binding,
                                &cloudwind_platform::HotkeySpec {
                                    modifiers: Default::default(),
                                    key: String::new(),
                                },
                                &runtime,
                                &ui,
                            );
                        }
                    }
                    Activation::ColorScheme(is_light) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            with_host(|host| host.system_theme_changed(is_light));
                        });
                    }
                },
                move |error| {
                    let text = format!("{error:#}");
                    failed.record_error(if text.contains("No such interface") {
                        "This desktop does not let apps set shortcuts. In its settings, bind a \
                         key to this command: cloudwind shortcut open"
                            .to_owned()
                    } else {
                        format!("Global shortcut unavailable: {text}")
                    });
                },
            )?;
            *self.portal.borrow_mut() = Some(portal);
            if linux::wayland_windows() {
                return Ok(());
            }
        }
        let motion_queued = Arc::new(AtomicBool::new(false));
        // On a Wayland desktop the desktop has the shortcuts: X11 grabs only work there while an
        // X11 window has the keyboard.
        let bindings = if linux::wayland_session() {
            Vec::new()
        } else {
            config.shortcuts.clone()
        };
        let specs: Vec<_> = bindings.iter().map(|wanted| wanted.spec.clone()).collect();
        let runtime = self.runtime.clone();
        let pointer = if config.hover || config.drag {
            PointerWatch::ButtonsAndMotion
        } else {
            PointerWatch::Buttons
        };
        let (guard, failures) =
            X11Inputs::start(&specs, Some(pointer), move |event| match event {
                // On the X11 worker: everything `run` does is queued or on its own thread.
                Input::Shortcut(index) => {
                    if let Some(wanted) = bindings.get(index) {
                        shortcuts::run(&wanted.binding, &wanted.spec, &runtime, &ui);
                    }
                }
                Input::Motion => {
                    if !motion_queued.swap(true, Ordering::Relaxed) {
                        let queued = motion_queued.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            queued.store(false, Ordering::Relaxed);
                            with_host(|host| host.pointer_changed(None));
                        });
                    }
                }
                Input::Button { pressed } => {
                    let _ = slint::invoke_from_event_loop(move || {
                        with_host(|host| host.pointer_button(pressed));
                    });
                }
                Input::StripPressed => {
                    let _ = slint::invoke_from_event_loop(|| with_host(Host::strip_pressed));
                }
                Input::Layout => {
                    let _ = slint::invoke_from_event_loop(|| {
                        with_host(|host| host.place_strips_after(Duration::from_millis(150)));
                    });
                }
            })?;
        *self.x11.borrow_mut() = Some(guard);
        self.place_strips();
        for (_, failure) in failures {
            self.runtime.record_error(failure);
        }
        Ok(())
    }

    fn sync_gnome_keys(&self, wanted: &[Wanted]) {
        if !linux::wayland_session() || !gnome_keys::available() {
            return;
        }
        let keys = wanted
            .iter()
            .map(|wanted| gnome_keys::Key {
                name: shortcuts::describe(&wanted.binding, |id| {
                    shortcuts::collection_name(&self.runtime, id).unwrap_or_default()
                }),
                spec: wanted.spec.clone(),
            })
            .collect();
        let config = self.runtime.config_path.clone();
        let usual = crate::default_config_path().ok();
        gnome_keys::sync(keys, config.filter(|config| Some(config) != usual.as_ref()));
    }

    /// A key the desktop passed on with `cloudwind shortcut`.
    fn run_shortcut(&self, keys: &str) {
        let wanted = if keys.eq_ignore_ascii_case("open") {
            None
        } else {
            let Ok(spec) = cloudwind_platform::parse_hotkey(keys) else {
                return;
            };
            let known = self
                .runtime
                .with_shelf_settings(|settings| shortcuts::wanted(settings, true, |_| String::new()).0);
            match known.into_iter().find(|wanted| wanted.spec == spec) {
                Some(wanted) => Some(wanted),
                None => return,
            }
        };
        match wanted {
            None | Some(Wanted { binding: Binding::OpenShelf, .. }) => {
                dispatch(Command::Show(ShowReason::Hotkey));
            }
            Some(wanted) => {
                if let Some(ui) = self.runtime.shelf_ui.get() {
                    shortcuts::run(&wanted.binding, &wanted.spec, &self.runtime, ui);
                }
            }
        }
    }

    /// Put the strips where the shelf's edge is now (on a Wayland desktop only).
    fn place_strips(&self) {
        let x11 = self.x11.borrow();
        let Some(x11) = x11.as_ref().filter(|x11| x11.has_strips()) else {
            return;
        };
        let edge = platform_edge(self.runtime.with_shelf_settings(|settings| settings.position));
        match x11.set_strips(&linux::edge_strips(edge)) {
            Ok(true) => {
                // After a click the wait has no end: a menu may hold the pointer for long.
                if !matches!(self.strip_visit.get(), StripVisit::Settling { until, .. } if until == Duration::MAX)
                {
                    self.settle_strips(None);
                }
            }
            Ok(false) => {}
            Err(error) => self.report(Err(error.into())),
        }
    }

    /// A strip that appears under a resting pointer is not a visit to the edge.
    fn settle_strips(&self, point: Option<cloudwind_platform::Point>) {
        self.hover.borrow_mut().reset();
        self.strip_visit.set(StripVisit::Settling {
            until: self.started.elapsed() + Duration::from_millis(200),
            point,
        });
    }

    fn place_strips_after(&self, delay: Duration) {
        self.strip_timer.start(TimerMode::SingleShot, delay, || {
            with_host(Host::place_strips);
        });
    }

    /// Someone clicked what lies below the strip, GNOME's clock for example. Get out of the way
    /// for the next click, and do not open because the pointer is still there afterwards.
    fn strip_pressed(&self) {
        self.hover.borrow_mut().reset();
        self.hover_timer.stop();
        self.strip_visit.set(StripVisit::Settling {
            until: Duration::MAX,
            point: linux::last_pointer(),
        });
        if let Some(x11) = self.x11.borrow().as_ref() {
            let _ = x11.set_strips(&[]);
        }
        self.place_strips_after(Duration::from_secs(2));
    }

    fn pointer_changed(&self, sample: Option<PointerSample>) {
        let (preferred, delay, hover, drag) = self.runtime.with_shelf_settings(|settings| {
            (
                platform_edge(settings.position),
                Duration::from_millis(
                    clamp_hover_open_delay_ms(settings.hover_open_delay_ms).into(),
                ),
                settings.hover_open_enabled,
                settings.hot_zone_enabled,
            )
        });
        if !self.visibility.is_open() && !hover && !drag {
            return;
        }
        if !self.visibility.is_open() {
            let over = linux::pointer_over_strip();
            let visit = match self.strip_visit.get() {
                settling @ StripVisit::Settling { until, point }
                    if self.started.elapsed() < until =>
                {
                    let near = |at: cloudwind_platform::Point| {
                        linux::last_pointer().is_some_and(|now| {
                            now.x.abs_diff(at.x) <= 4 && now.y.abs_diff(at.y) <= 4
                        })
                    };
                    if !over {
                        settling
                    } else if point.is_none_or(near) {
                        StripVisit::Resting
                    } else {
                        StripVisit::New
                    }
                }
                StripVisit::Resting if over => StripVisit::Resting,
                _ => StripVisit::New,
            };
            self.strip_visit.set(visit);
            if over && visit != StripVisit::New {
                return;
            }
        }
        let Some(sample) = sample.or_else(|| linux::sample_pointer().ok()) else {
            return;
        };
        let now = self.started.elapsed();
        let (trigger, close, deadline) = if self.visibility.is_open() {
            self.sync_pick_keys();
            let Some((_, edge)) = self.placement.get() else {
                return;
            };
            if self.opened_for_drag.get() {
                if sample.button_down
                    && (self.bounds.get().is_some_and(|r| r.contains(sample.point))
                        || self.in_edge_band(sample, edge))
                {
                    self.drag_close_timer.stop();
                } else {
                    self.schedule_drag_close();
                }
                return;
            }
            let mut machine = self.auto_close.borrow_mut();
            let engaged = self.keep_open.get()
                || self.paste_in_flight.get() > 0
                || self.controller.borrow().as_ref().is_some_and(|controller| {
                    let ui = controller.window();
                    // As on Windows: a hover-opened shelf has the keyboard too, and still goes
                    // when the pointer leaves.
                    controller.is_dragging()
                        || (ui.get_keyboard_active() && !self.hover_open.get())
                        || ui.get_adding_category()
                        || ui.get_reorder_source() >= 0
                        || ui.get_category_menu_open()
                        || ui.get_pill_menu_open()
                        || ui.get_secret_auth_in_flight()
                        || ui.get_show_about()
                        || ui.get_preview().editing
                        || ui.get_mode() == UiShelfMode::Drag
                        || ui.get_mode() == UiShelfMode::Stack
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
            let edge = preferred;
            if drag && sample.button_down && self.in_edge_band(sample, edge) && linux::xdnd_active()
            {
                self.hover.borrow_mut().reset();
                self.hover_timer.stop();
                self.report(self.show(ShowReason::Hotkey).map(|()| {
                    if self.visibility.is_open() {
                        self.opened_for_drag.set(true);
                        self.set_drop_mode(true);
                    }
                }));
                return;
            }
            if !hover {
                return;
            }
            let mut machine = self.hover.borrow_mut();
            let action = machine.step(
                HoverSample {
                    cursor: sample.point,
                    monitor: sample.monitor,
                    work: sample.dock_area(edge),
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
                    with_host(|host| host.pointer_changed(None))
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

    fn in_edge_band(&self, sample: PointerSample, edge: Edge) -> bool {
        hover_activation_band_on(
            sample.monitor,
            sample.dock_area(edge),
            edge,
            self.scale(Some(sample.scale)),
            Default::default(),
        )
        .contains(sample.point)
    }

    fn schedule_drag_close(&self) {
        if !self.drag_close_timer.running() {
            // Give winit time to deliver DroppedFile after the X11 button release.
            self.drag_close_timer
                .start(TimerMode::SingleShot, Duration::from_millis(250), || {
                    with_host(|host| host.report(host.hide()));
                });
        }
    }

    fn can_dismiss(&self) -> bool {
        self.visibility.is_open()
            && !self.keep_open.get()
            && self.paste_in_flight.get() == 0
            && self.controller.borrow().as_ref().is_some_and(|controller| {
                let ui = controller.window();
                ui.get_mode() == UiShelfMode::Normal
                    && !ui.get_secret_auth_in_flight()
                    && !controller.is_dragging()
            })
    }

    fn pointer_button(&self, pressed: bool) {
        if !self.visibility.is_open() {
            self.pointer_changed(None);
            return;
        }
        let Ok(sample) = linux::sample_pointer() else {
            return;
        };
        if self.can_dismiss() {
            let outside = self
                .bounds
                .get()
                .is_some_and(|bounds| !bounds.contains(sample.point));
            if pressed {
                self.outside_press.set(outside);
            } else if !sample.button_down && self.outside_press.replace(false) && outside {
                self.report(self.hide());
                return;
            }
        }
        self.pointer_changed(Some(sample));
    }

    fn focus_changed(&self, focused: bool) {
        // A desktop that hands the keyboard over does it in steps: for a moment nobody has it.
        if !focused && !linux::wayland_windows() && linux::keyboard_on_request() {
            self.focus_lost_timer
                .start(TimerMode::SingleShot, Duration::from_millis(40), || {
                    with_host(|host| host.focus_settled(false));
                });
        } else {
            self.focus_settled(focused);
        }
    }

    fn focus_settled(&self, focused: bool) {
        // Taking the keyboard ourselves makes a late "lost" arrive after it. Ask how it really is.
        let focused = if !linux::wayland_windows() {
            self.has_keyboard()
        } else {
            focused
        };
        let was_active = self.controller.borrow().as_ref().is_some_and(|controller| {
            let ui = controller.window();
            let was_active = ui.get_keyboard_active();
            ui.set_keyboard_active(focused && ui.get_mode() == UiShelfMode::Normal);
            was_active
        });
        // On X11, an outside press can become a drag into the shelf. Wait for button release.
        if !focused
            && was_active
            && self.can_dismiss()
            && (linux::wayland_windows() || !linux::sample_pointer().is_ok_and(|p| p.button_down))
        {
            self.report(self.hide());
        }
    }

    fn scale(&self, x11_hint: Option<f32>) -> f32 {
        let win_scale = self
            .controller
            .borrow()
            .as_ref()
            .map(|controller| controller.window().window().scale_factor());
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
        ui.set_os_pick_modifier_tracked(!linux::wayland_windows());
        let controller = Rc::new(ShelfController::attach(ui, self.api.clone()));
        controller.set_reduced_motion(linux::reduce_motion());
        // The session's one Paste Stack: it outlives this controller (dropped on every hide).
        controller.set_paste_stack(super::paste_stack_host::shared_stack());
        controller.on_closed_download(dispatch_notch);
        // A send the shelf was closed on still goes on.
        controller.on_send_batch(dispatch_notch);
        let ui = controller.window();
        ui.on_request_close(|| SlintShelfUi.hide());
        let runtime = self.runtime.clone();
        ui.on_category_shortcut(move |id| {
            SlintShelfUi.hide();
            super::open_shortcut_settings(&runtime, &id);
        });
        ui.on_item_picked(|| {
            // Enter, Shift+Enter, double-click, or Ctrl+1..9 pastes into the previous X11 window
            // (terminals and Wayland stay safely copy-only); Alt+Enter pastes without closing the
            // shelf; right-click menu / preview mouse picks copy.
            let mut picked = None;
            with_host(|host| {
                let (keyboard, keep_open) = host
                    .controller
                    .borrow()
                    .as_ref()
                    .map(|c| {
                        let ui = c.window();
                        let kb = ui.get_pick_from_keyboard();
                        let keep = ui.get_pick_keep_open();
                        ui.set_pick_from_keyboard(false);
                        ui.set_pick_keep_open(false);
                        ui.set_pick_external_launch(false);
                        (kb, keep)
                    })
                    .unwrap_or((false, false));
                let app = keyboard
                    .then(|| host.previous_app.borrow().clone())
                    .flatten();
                picked = Some((keep_open, app));
            });
            let Some((keep_open, paste)) = picked else {
                return;
            };
            let watch = ClipboardChangeWatch::start();
            if keep_open {
                if let Some(app) = paste.filter(crate::capture_flow::can_paste_to) {
                    with_host(|host| {
                        host.paste_in_flight.set(host.paste_in_flight.get() + 1);
                    });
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
                                            host.report(host.focus(false));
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
                    if let Some(app) = paste {
                        crate::capture_flow::paste_back(app, watch);
                    }
                });
            });
        });
        ui.on_request_text_focus(|| with_host(|host| host.report(host.focus(false))));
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
                    host.report(host.expand_from_stack(false));
                });
            });
        });
        ui.on_stack_paste_item(|_| {
            Timer::single_shot(Duration::ZERO, super::paste_stack_host::on_out_of_turn_copy);
        });
        ui.on_secret_auth_started(|| {
            with_host(|host| {
                // Keep the shelf open while polkit / Secret Service auth prompt is active.
                host.hover_open.set(false);
                host.hover_timer.stop();
                host.arrival_timer.stop();
            });
        });
        ui.on_secret_auth_finished(|keep_open| {
            if !keep_open {
                return;
            }
            with_host(|host| {
                if host.visibility.is_open() {
                    host.report(host.focus(false));
                    if let Some(c) = host.controller.borrow().as_ref() {
                        c.window().invoke_focus_cards();
                    }
                }
            });
        });
        // Alt+S, "Create stack", the pill's Arm and the Paste Stack shortcut over an open shelf:
        // transition in place into compact non-activating Stack mode, return focus to the previous
        // X11 window, and start collect mode there.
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
                with_host(|host| host.report(host.fit_canvas()))
            })
        };
        let relayout = || {
            Timer::single_shot(Duration::ZERO, || {
                with_host(|host| host.report(host.relayout_for_display_change()))
            })
        };
        ui.on_menu_canvas_changed(resize);
        ui.on_stack_canvas_changed(resize);
        controller.on_preview_canvas_changed(resize);
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::HoveredFile(_) => with_host(|host| {
                    host.sync_pick_keys();
                    host.set_drop_mode(true);
                }),
                WindowEvent::HoveredFileCancelled => with_host(|host| {
                    if host.opened_for_drag.get() {
                        host.schedule_drag_close();
                    } else {
                        host.set_drop_mode(false);
                    }
                }),
                WindowEvent::DroppedFile(path) => {
                    with_host(|host| host.queue_dropped_file(path.clone()))
                }
                WindowEvent::ModifiersChanged(mods) => {
                    if linux::wayland_windows() {
                        let ctrl = mods.state().control_key()
                            && !mods.state().super_key()
                            && !mods.state().alt_key();
                        with_host(|host| {
                            if let Some(controller) = host.controller.borrow().as_ref() {
                                controller.window().set_slint_pick_modifier_held(ctrl);
                            }
                        });
                    } else {
                        with_host(Host::sync_pick_keys);
                    }
                }
                WindowEvent::CursorEntered { .. } | WindowEvent::CursorMoved { .. } => {
                    linux::set_pointer_over_shelf(true);
                }
                WindowEvent::CursorLeft { .. } => {
                    linux::set_pointer_over_shelf(false);
                    if linux::wayland_session() {
                        with_host(|host| host.pointer_changed(None));
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => relayout(),
                WindowEvent::Focused(focused) => with_host(|host| host.focus_changed(*focused)),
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
        self.hover_timer.stop();
        self.arrival_timer.stop();
        self.pick_timer.stop();
        self.hover_open.set(false);
        if let Some(controller) = self.controller.borrow().as_ref() {
            let ui = controller.window();
            ui.set_keyboard_active(false);
            ui.set_os_pick_modifier_held(false);
            controller.set_mode(ShelfMode::Stack);
            if let Some(window) = window_id(ui) {
                let _ = linux::prepare_window(window, false);
            }
        }
        self.fit_canvas()?;
        if !linux::wayland_windows() {
            if let Some(app) = self.previous_app.borrow_mut().take() {
                cloudwind_platform::selection::activate_window(app.id);
            }
        }
        Ok(())
    }

    fn expand_from_stack(&self, focus_search: bool) -> Result<()> {
        if !self.is_stack_open() {
            return Ok(());
        }
        self.previous_app.replace(
            (!linux::wayland_windows())
                .then(cloudwind_platform::selection::foreground)
                .flatten()
                .filter(|app| app.pid != std::process::id()),
        );
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.set_mode(ShelfMode::Normal);
            controller.window().invoke_focus_cards();
        }
        self.fit_canvas()?;
        if !linux::wayland_windows() {
            let initial = linux::sample_pick_keys(None)
                .map(|(modifier, digits, _)| PickKeySample { modifier, digits })
                .unwrap_or_default();
            self.pick_keys.set(initial);
            if let Some(controller) = self.controller.borrow().as_ref() {
                controller
                    .window()
                    .set_os_pick_modifier_held(initial.modifier);
            }
            self.pick_timer
                .start(TimerMode::Repeated, Duration::from_millis(32), || {
                    with_host(Host::sync_pick_keys);
                });
        }
        self.focus(focus_search)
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
        self.previous_app.borrow_mut().take();
        let sample = if linux::wayland_windows() {
            None
        } else {
            Some(linux::sample_pointer()?)
        };
        let edge = platform_edge(settings.position);
        let placement = sample.map(|sample| (sample.dock_area(edge), edge));
        self.placement.set(placement);
        let controller = self.create_controller()?;
        let ui = controller.window();
        let x11_scale = sample.map(|sample| sample.scale);
        self.layout(&controller, placement.map(|(area, _)| area), x11_scale);
        let (floating, edge_gap) = self.style_for(settings.style, placement.is_some());
        controller.set_shelf_style(floating, edge_gap);
        controller.set_shelf_breadth(settings.effective_shelf_breadth());
        controller.set_card_typography(
            settings.effective_card_text_size_delta(),
            settings.effective_card_text_weight(),
        );
        controller.set_card_tone(settings.effective_card_tone());
        controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
        controller.set_theme(self.resolve_linux_theme(settings.appearance, true));
        controller.set_card_size(settings.card_size);
        controller.set_previews_enabled(settings.show_previews);
        controller.set_link_previews_enabled(settings.link_preview_opt_in);
        controller.set_stack_status(status.can_advance, &status.note);
        controller.set_mode(ShelfMode::Stack);
        controller.resume();
        controller.sync_paste_stack();
        *self.controller.borrow_mut() = Some(controller.clone());
        self.visibility.map();
        self.visibility.open();
        self.hover_open.set(false);
        self.runtime.set_shelf_open(true);
        let result = (|| {
            self.fit_canvas()?;
            if let Some(window) = window_id(ui) {
                linux::prepare_window(window, false)?;
            }
            ui.show()?;
            let ui = ui.clone_strong();
            let pending = slint::spawn_local(async move {
                let ready = ui.window().winit_window().await;
                with_host(|host| {
                    host.pending_window.borrow_mut().take();
                    let result = ready.map_err(anyhow::Error::from).and_then(|native| {
                        if let Some(window) = window_id(&ui) {
                            native.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
                            linux::prepare_window(window, false)?;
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

    fn show(&self, reason: ShowReason) -> Result<()> {
        let settings = self.runtime.shelf_settings();
        if !settings.enabled {
            return Ok(());
        }
        if self.is_stack_open() {
            return if matches!(reason, ShowReason::Arrival(_)) {
                Ok(())
            } else {
                self.expand_from_stack(matches!(reason, ShowReason::Hotkey))
            };
        }
        if self.visibility.is_open() {
            return Ok(());
        }
        // Collect mode keeps running while the shelf is open; its panel makes way.
        super::notch_presenter::dismiss();
        // Remember the active X11 window before mapping the shelf, for keyboard auto-paste.
        // Wayland returns None (no active window query or synthetic key injection).
        self.previous_app.replace(
            (!linux::wayland_windows())
                .then(cloudwind_platform::selection::foreground)
                .flatten()
                .filter(|app| app.pid != std::process::id()),
        );
        let sample = if linux::wayland_windows() {
            None
        } else {
            Some(linux::sample_pointer()?)
        };
        let edge = platform_edge(settings.position);
        let placement = sample.map(|sample| (sample.dock_area(edge), edge));
        self.placement.set(placement);
        let wants_keyboard = !matches!(reason, ShowReason::Arrival(_));
        WANTS_KEYBOARD.set(wants_keyboard);
        let controller = self.create_controller()?;
        let ui = controller.window();
        let x11_scale = sample.map(|sample| sample.scale);
        self.layout(&controller, placement.map(|(area, _)| area), x11_scale);
        let (floating, edge_gap) = self.style_for(settings.style, placement.is_some());
        controller.set_shelf_style(floating, edge_gap);
        controller.set_shelf_breadth(settings.effective_shelf_breadth());
        controller.set_card_typography(
            settings.effective_card_text_size_delta(),
            settings.effective_card_text_weight(),
        );
        controller.set_card_tone(settings.effective_card_tone());
        controller.set_shelf_bg_tone(settings.effective_shelf_bg_tone());
        controller.set_theme(self.resolve_linux_theme(settings.appearance, true));
        controller.set_card_size(settings.card_size);
        controller.set_previews_enabled(settings.show_previews);
        controller.set_link_previews_enabled(settings.link_preview_opt_in);
        controller.resume();
        if let ShowReason::Collection(id) = &reason {
            match id {
                Some(id) => controller.select_tab(&id.0),
                None => controller.select_tab("history"),
            }
        }
        if matches!(reason, ShowReason::Drop) {
            controller.select_tab("quick-send");
        }
        if matches!(reason, ShowReason::Arrival(_)) {
            controller.select_tab("quick-send");
            self.arrival_timer
                .start(TimerMode::SingleShot, Duration::from_secs(5), || {
                    with_host(|host| {
                        let auth_busy = host
                            .controller
                            .borrow()
                            .as_ref()
                            .is_some_and(|c| c.window().get_secret_auth_in_flight());
                        if !auth_busy {
                            SlintShelfUi.hide();
                        }
                    });
                });
        }
        *self.controller.borrow_mut() = Some(controller.clone());
        self.visibility.map();
        self.visibility.open();
        // As on Windows: a shelf that somebody opened gets the keyboard, one that opens by itself
        // does not. Hovering starts in the search field.
        // A Wayland window gets it from the desktop (`focus_changed`).
        let keyboard = match reason {
            _ if linux::wayland_windows() => None,
            ShowReason::Hover(_) => Some(true),
            ShowReason::Hotkey => Some(false),
            _ => None,
        };
        self.hover_open.set(matches!(reason, ShowReason::Hover(_)));
        *self.auto_close.borrow_mut() = HoverAutoCloseMachine::new(24);
        if !linux::wayland_windows() {
            let initial = linux::sample_pick_keys(None)
                .map(|(modifier, digits, _)| PickKeySample { modifier, digits })
                .unwrap_or_default();
            self.pick_keys.set(initial);
            ui.set_os_pick_modifier_held(initial.modifier);
            self.pick_timer
                .start(TimerMode::Repeated, Duration::from_millis(32), || {
                    with_host(Host::sync_pick_keys);
                });
        }
        self.runtime.set_shelf_open(true);
        let result = (|| {
            self.fit_canvas()?;
            if let Some(window) = window_id(ui) {
                linux::prepare_window(window, wants_keyboard)?;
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
                            linux::prepare_window(window, wants_keyboard)?;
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
                    if let Some(search) = keyboard.filter(|_| !host.opened_for_drag.get()) {
                        host.report(host.focus(search));
                    }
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
        let scale =
            if win_scale.is_finite() && (win_scale - 1.0).abs() > f32::EPSILON && win_scale > 0.0 {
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
        let (work, scale_hint) = if linux::wayland_windows() {
            let work = ui
                .window()
                .with_winit_window(|native| {
                    let monitor = native
                        .current_monitor()
                        .or_else(|| native.available_monitors().next())?;
                    let pos = monitor.position();
                    let size = monitor.size();
                    Some(Rect::new(pos.x, pos.y, size.width, size.height))
                })
                .flatten();
            (work, None)
        } else if let Ok(sample) = linux::sample_pointer() {
            let preferred = platform_edge(self.runtime.with_shelf_settings(|s| s.position));
            let area = sample.dock_area(preferred);
            self.placement.set(Some((area, preferred)));
            (Some(area), Some(sample.scale))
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

    fn select_collection(&self, target: Option<&CategoryId>) {
        if let Some(controller) = self.controller.borrow().as_ref() {
            controller.select_tab(target.map_or("history", |id| id.0.as_str()));
        }
    }

    fn focus(&self, search: bool) -> Result<()> {
        if let Some(controller) = self.controller.borrow().as_ref() {
            self.arrival_timer.stop();
            let ui = controller.window();
            if !linux::wayland_windows() {
                self.take_keyboard(search, 40);
                return Ok(());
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

    fn has_keyboard(&self) -> bool {
        self.controller.borrow().as_ref().is_some_and(|controller| {
            let ui = controller.window();
            window_id(ui).map_or_else(|| ui.get_keyboard_active(), linux::has_keyboard)
        })
    }

    /// The desktop does not give the keyboard to the shelf's X11 window by itself. Take it, or ask
    /// for it, as soon as the window is on the screen.
    fn take_keyboard(&self, search: bool, tries: u32) {
        let Some(controller) = self.controller.borrow().clone() else {
            return;
        };
        let ui = controller.window();
        let taken = window_id(ui).map(linux::take_keyboard);
        match taken {
            Some(Ok(true)) => {
                ui.set_keyboard_active(true);
                if search {
                    ui.invoke_focus_search();
                }
            }
            Some(Err(error)) => self.report(Err(error.into())),
            _ if tries > 0 => {
                self.focus_timer
                    .start(TimerMode::SingleShot, Duration::from_millis(10), move || {
                        with_host(|host| host.take_keyboard(search, tries - 1));
                    });
            }
            _ => {}
        }
    }

    fn queue_dropped_file(&self, path: PathBuf) {
        self.opened_for_drag.set(false);
        self.drag_close_timer.stop();
        let mut files = self.dropped_files.borrow_mut();
        if files.is_empty() {
            Timer::single_shot(Duration::ZERO, || with_host(Host::save_dropped_files));
        }
        files.push(path);
    }

    fn set_drop_mode(&self, active: bool) {
        self.outside_press.set(false);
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
        let target = (!linux::wayland_windows())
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
                controller
                    .show_toast_kind(cloudwind_shelf_ui::ToastKind::Error, "Add a device to send");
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

    fn sync_pick_keys(&self) {
        if !self.visibility.is_open() || linux::wayland_windows() {
            return;
        }
        let Some(controller) = self.controller.borrow().clone() else {
            return;
        };
        let ui = controller.window();
        let Ok((modifier, digits, focused)) = linux::sample_pick_keys(window_id(ui)) else {
            return;
        };
        let sample = PickKeySample { modifier, digits };
        let previous = self.pick_keys.replace(sample);
        if ui.get_os_pick_modifier_held() != sample.modifier {
            ui.set_os_pick_modifier_held(sample.modifier);
        }
        if !focused
            && !controller.is_dragging()
            && !ui.get_secret_auth_in_flight()
            && ui.get_mode() != UiShelfMode::Stack
        {
            if let Some(digit) = sample.newly_pressed_digit(previous) {
                ui.invoke_pick_visible_slot(i32::from(digit));
            }
        }
    }

    fn hide(&self) -> Result<()> {
        if !self.visibility.begin_hide() {
            return Ok(());
        }
        self.hover_timer.stop();
        self.drag_close_timer.stop();
        self.focus_timer.stop();
        self.focus_lost_timer.stop();
        self.keep_open.set(false);
        linux::set_pointer_over_shelf(false);
        self.outside_press.set(false);
        self.opened_for_drag.set(false);
        self.arrival_timer.stop();
        self.pick_timer.stop();
        self.pick_keys.set(PickKeySample::default());
        self.paste_in_flight.set(0);
        // Nobody gives the keyboard back when we have taken it ourselves.
        let had_keyboard = !linux::wayland_windows()
            && !linux::keyboard_on_request()
            && self.has_keyboard();
        let previous = self.previous_app.borrow_mut().take();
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
            if !linux::wayland_windows() && !self.runtime.with_shelf_settings(|s| s.hover_open_enabled) {
                linux::release_display();
            }
            crate::runtime::trim_memory();
        }
        self.visibility.unmap();
        // The shelf may have covered a pointer that rests at the edge.
        self.settle_strips(linux::last_pointer());
        if had_keyboard {
            match previous {
                Some(app) if !linux::wayland_session() => {
                    cloudwind_platform::selection::activate_window(app.id);
                }
                _ => {
                    let _ = linux::release_keyboard();
                }
            }
        }
        self.runtime.set_shelf_open(false);
        // Schedule the existing event-driven 2.5 s quiet settle (and 65 s follow-up) in Runtime so
        // pages freed asynchronously by the exiting card-thumbnail worker and display teardown are
        // returned without any periodic timer.
        self.runtime.note_background_activity();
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

fn window_id(ui: &ShelfWindow) -> Option<u32> {
    ui.window()
        .window_handle()
        .window_handle()
        .ok()
        .and_then(|handle| linux::window_id(&ShelfWindowHandle::new(handle.as_raw())))
}

/// Wayland portal bindings: fixed IDs whose keys the user sets in the desktop's shortcut
/// settings (`preferred_trigger` is only a suggestion). Besides open / pause / capture /
/// screenshot there are [`PORTAL_CAPTURE_SLOTS`](cloudwind_shelf_core::PORTAL_CAPTURE_SLOTS)
/// capture slots whose collection is picked in Settings.
///
/// Desktops ask the user about every one of them, so only those in use are offered. Hyprland asks
/// nothing and lists what an app offers for its own configuration file.
fn portal_bindings(runtime: &Runtime, wanted: &[Wanted], slots: &[String]) -> Vec<PortalBinding> {
    let spec_of = |binding: &Binding| {
        wanted
            .iter()
            .find(|wanted| &wanted.binding == binding)
            .map(|wanted| wanted.spec.clone())
    };
    let mut bindings = vec![PortalBinding {
        id: "open".into(),
        description: "Open Slipstream Shelf".into(),
        trigger: spec_of(&Binding::OpenShelf),
    }];
    if let Some(trigger) = spec_of(&Binding::Pause) {
        bindings.push(PortalBinding {
            id: "pause".into(),
            description: "Pause or resume clipboard capture".into(),
            trigger: Some(trigger),
        });
    }
    bindings.push(PortalBinding {
        id: "open-all".into(),
        description: "Open Shelf on All".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::Open(None))),
    });
    bindings.push(PortalBinding {
        id: "open-drop".into(),
        description: "Open Shelf on Drop".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::OpenDrop)),
    });
    bindings.push(PortalBinding {
        id: "capture".into(),
        description: "Capture the selection to All".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::Capture(None))),
    });
    bindings.push(PortalBinding {
        id: "screenshot".into(),
        description: "Screenshot to All".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::Screenshot(None))),
    });
    bindings.push(PortalBinding {
        id: "paste-stack".into(),
        description: "Start or stop the paste stack".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::PasteStack)),
    });
    bindings.push(PortalBinding {
        id: "paste-plain".into(),
        description: "Paste as plain text".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::PastePlainText)),
    });
    bindings.push(PortalBinding {
        id: "paste-primary".into(),
        description: "Paste primary type only".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::PastePrimaryType)),
    });
    bindings.push(PortalBinding {
        id: "paste-latest-local".into(),
        description: "Paste latest local item".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::PasteLatestLocal)),
    });
    bindings.push(PortalBinding {
        id: "paste-latest-remote".into(),
        description: "Paste latest remote item".into(),
        trigger: spec_of(&Binding::Action(ShortcutAction::PasteLatestRemote)),
    });
    for slot in 0..cloudwind_shelf_core::PORTAL_CAPTURE_SLOTS {
        let name = slots
            .get(slot)
            .filter(|id| !id.is_empty())
            .and_then(|id| shortcuts::collection_name(runtime, &CategoryId(id.clone())))
            .unwrap_or_else(|| "All".into());
        bindings.push(PortalBinding {
            id: format!("capture-{}", slot + 1),
            description: format!("Capture to slot {} ({name})", slot + 1),
            trigger: None,
        });
    }
    let hyprland = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v.contains("Hyprland"));
    let used = |slot: &str| {
        let index = slot.strip_prefix("capture-").and_then(|n| n.parse::<usize>().ok());
        index.is_some_and(|n| slots.get(n - 1).is_some_and(|id| !id.is_empty()))
    };
    bindings.retain(|it| hyprland || it.trigger.is_some() || used(&it.id));
    bindings
}

/// What an activated portal binding does (slot targets are read at activation time).
fn portal_action(runtime: &Runtime, id: &str) -> Option<Binding> {
    let action = match id {
        "pause" => return Some(Binding::Pause),
        "open-all" => ShortcutAction::Open(None),
        "open-drop" => ShortcutAction::OpenDrop,
        "capture" => ShortcutAction::Capture(None),
        "screenshot" => ShortcutAction::Screenshot(None),
        "paste-stack" => ShortcutAction::PasteStack,
        "paste-plain" => ShortcutAction::PastePlainText,
        "paste-primary" => ShortcutAction::PastePrimaryType,
        "paste-latest-local" => ShortcutAction::PasteLatestLocal,
        "paste-latest-remote" => ShortcutAction::PasteLatestRemote,
        slot => {
            let index: usize = slot.strip_prefix("capture-")?.parse().ok()?;
            let target = runtime.with_shelf_settings(|s| {
                s.portal_capture_slots
                    .get(index.checked_sub(1)?)
                    .filter(|id| !id.is_empty())
                    .map(|id| CategoryId(id.clone()))
            });
            ShortcutAction::Capture(target)
        }
    };
    Some(Binding::Action(action))
}

fn notch_window_id(ui: &cloudwind_shelf_ui::StatusNotch) -> Option<u32> {
    ui.window()
        .window_handle()
        .window_handle()
        .ok()
        .and_then(|handle| linux::window_id(&ShelfWindowHandle::new(handle.as_raw())))
}

/// Paste Stack collect mode: the pill lives in the normal shelf, and collect mode uses the
/// live compact `ShelfWindow` in non-activating `ShelfMode::Stack` (with Wayland fallback notice
/// when OS paste-advance is unavailable).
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
            let mut open = false;
            with_host(|host| open = host.visibility.is_open() && !host.is_stack_open());
            open
        }),
    }
}

fn notch_hooks() -> super::notch_presenter::Hooks {
    use cloudwind_shelf_ui::StatusNotch;
    fn place(ui: &StatusNotch) -> Result<()> {
        let Some(window) = notch_window_id(ui) else {
            return Ok(());
        };
        let sample = linux::sample_pointer()?;
        let size = Size {
            width: ui.get_canvas_width().ceil() as u32,
            height: ui.get_canvas_height().ceil() as u32,
        };
        linux::prepare_window(window, false)?;
        linux::place(
            window,
            cloudwind_platform::top_center_rect(
                sample.dock_area(Edge::Top),
                size,
                ui.window().scale_factor(),
            ),
        )?;
        Ok(())
    }
    super::notch_presenter::Hooks {
        place: Box::new(place),
        after_show: Box::new(|ui: &StatusNotch| {
            if notch_window_id(ui).is_some() {
                let _ = place(ui);
                return;
            }
            // The X11 window appears with the first frame.
            let weak = ui.as_weak();
            let _ = slint::spawn_local(async move {
                let Some(ui) = weak.upgrade() else { return };
                if let Ok(native) = ui.window().winit_window().await {
                    native.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
                    let _ = place(&ui);
                }
            });
        }),
        open: Box::new(|target| {
            SlintShelfUi.show(ShowReason::Collection(target));
        }),
        shelf_open: Box::new(|| {
            HOST.with_borrow(Clone::clone)
                .is_some_and(|host| host.visibility.is_open())
        }),
        theme: Box::new(|| {
            HOST.with_borrow(Clone::clone)
                .map(|host| {
                    let appearance = host.runtime.with_shelf_settings(|s| s.appearance);
                    host.resolve_linux_theme(appearance, true)
                })
                .unwrap_or(ThemeMode::Dark)
        }),
    }
}
