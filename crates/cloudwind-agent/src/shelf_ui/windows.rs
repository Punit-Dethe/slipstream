//! Windows Slint host. The tray, hotkey, hot zone and shelf HWND share the UI thread.

use std::{
    cell::{Cell, RefCell},
    ptr,
    rc::Rc,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use cloudwind_platform::{
    bump_display_epoch, client_area_animations, edge_rect, place_notch, register_drop_target,
    register_global_hotkey,
    selection::{ClipboardChangeWatch, ForegroundWindow},
    shelf_monitor, DropGuard, DropSink, Edge, HotkeyGuard, HoverWindowState, IncomingDrag,
    MonitorChoice, MonitorMetrics, Point, ShelfWindowHandle, Size,
};
use cloudwind_shelf_core::{
    CardSize, CategoryId, ItemId, ShelfApi, ShelfAppearance, ShelfEdge, ShelfStyle,
};
use cloudwind_shelf_ui::{
    configure_status_notch, configure_status_notch_theme,
    slint::{self, platform::WindowEvent, ComponentHandle, LogicalPosition, Timer, TimerMode},
    windows::{select_notch_backend, NotchSurface},
    NotchAction, NotchEvent, NotchMotion, PickKeySample, ShelfController, ShelfMode, ShelfWindow,
    StatusNotch, StatusNotchMotion, StatusNotchScheduler, StatusNotice, UiShelfMode,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    System::Threading::{AttachThreadInput, GetCurrentThreadId},
    UI::{
        HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU,
            VK_NUMPAD1, VK_RBUTTON, VK_RWIN,
        },
        WindowsAndMessaging::{
            GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
            WindowFromPoint,
        },
    },
};

use crate::{
    runtime::{BackgroundWorkGuard, Runtime},
    shelf_api::AgentShelfApi,
    shelf_runtime::{
        arrival_suppressed, BatchTransferUpdate, CaptureFeedback, HoverStateSnapshot,
        IncomingPairNotice, NativeInputs, ShelfUiHandle, ShowReason,
    },
};

use super::{
    default_edge_gap_logical, drop_input, finish_hide,
    paste_stack_host::StackShelfStatus,
    platform_edge, resolve_theme, send_drop, CaptureTargets, Command, SlintShelfUi, Visibility,
};

const ARRIVAL_IDLE: Duration = Duration::from_secs(5);
const DROP_GRACE: Duration = Duration::from_millis(180);
const DRAG_EXIT_GRACE: Duration = Duration::from_millis(450);
/// Post-OS-auth focus restoration grace window so Windows Hello (`CredentialUIBroker`) teardown
/// and transient focus handoff never trigger blur-to-hide.
const AUTH_FOCUS_GRACE: Duration = Duration::from_millis(600);

#[path = "../perf_probe.rs"]
mod perf_probe;

static HOVER_STATE: HoverStateSnapshot = HoverStateSnapshot::new();

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
}

fn with_host<T>(f: impl FnOnce(&Host) -> T) -> Option<T> {
    let host = HOST.with_borrow(Clone::clone)?;
    Some(f(&host))
}

fn with_window<T>(f: impl FnOnce(&DesktopWindow) -> T) -> Option<T> {
    let window = with_host(|host| host.window.borrow().clone()).flatten()?;
    Some(f(&window))
}

fn queue(f: impl FnOnce(&Host) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(|| {
        with_host(f);
    });
}

pub(crate) fn select_backend() -> Result<()> {
    // The tray creates an HWND before the loop starts.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    select_notch_backend()
}

pub(super) fn update_hotkey(
    patch: crate::runtime::SettingsPatch,
) -> Result<crate::runtime::SettingsSnapshot> {
    with_host(|host| host.inputs.borrow_mut().hotkey.update_settings(&host.runtime, patch))
        .ok_or_else(|| anyhow::anyhow!("Shelf is not ready"))?
}

pub(super) fn dispatch(command: Command) {
    if matches!(command, Command::Drag) {
        if std::env::var_os("CLOUDWIND_SHELF_DRAG_TRACE").is_some() {
            eprintln!("Shelf OLE hot-zone entry");
        }
        if with_window(|window| window.controller.is_dragging()) == Some(true) {
            return;
        }
    }
    queue(move |host| match command {
        Command::Show(ShowReason::Hotkey) => host.hotkey(),
        Command::Show(ShowReason::Hover(point)) => host.hover_open(point),
        Command::Show(ShowReason::Arrival(id)) => host.arrival(id),
        Command::Show(ShowReason::Collection(id)) => host.open_collection(id),
        Command::Show(ShowReason::Drop) => host.open_drop(),
        Command::Hide => host.hide(),
        Command::Toggle
            if host.is_normal_or_drag_shown()
                || host
                    .pending
                    .borrow()
                    .as_ref()
                    .is_some_and(|r| !matches!(r, Reveal::Stack(_))) =>
        {
            host.hide()
        }
        Command::Toggle => {
            let open_drop = host.take_recent_receive();
            host.reveal(Reveal::Browse { open_drop });
        }
        Command::Drag => host.reveal(Reveal::Drag),
        Command::PasteStack => host.paste_stack_shortcut(),
        Command::KeepOpen(enabled) => host.set_keep_open(enabled),
        Command::SuspendShortcuts(suspended) => {
            if let Some(ui) = host.runtime.shelf_ui.get() {
                host.inputs
                    .borrow_mut()
                    .hotkey
                    .set_suspended(suspended, &host.runtime, ui);
            }
        }
    });
}

pub(super) fn dispatch_batch(update: BatchTransferUpdate) {
    queue(move |host| host.handle_batch_update(update));
}

pub(super) fn dispatch_feedback(feedback: CaptureFeedback) {
    queue(move |host| host.capture_feedback(feedback));
}

pub(super) fn dispatch_device_request(name: String) {
    queue(move |host| {
        if host.is_shown() {
            let (message, _) =
                cloudwind_shelf_ui::status_notch_text(StatusNotice::DeviceRequest, &name);
            with_window(|window| window.controller.show_toast(message));
        } else if !arrival_suppressed() {
            let reduced = !client_area_animations();
            let action = host.notch_scheduler.borrow_mut().push(
                NotchEvent::Single {
                    notice: StatusNotice::DeviceRequest,
                    device: name,
                    item: None,
                },
                Instant::now(),
                reduced,
            );
            host.apply_notch_action(action, reduced);
        }
    });
}

pub(super) fn dispatch_pair(notice: Option<IncomingPairNotice>) {
    queue(move |host| host.incoming_pair(notice));
}

pub(super) fn resume_pair() {
    queue(Host::resume_pair);
}

pub(super) fn hover_window_state() -> HoverWindowState {
    HOVER_STATE.read()
}

pub(crate) struct DesktopShelf {
    /// Keeps the settings watcher registered; it unregisters once this is dropped.
    _watching: Arc<()>,
}

impl DesktopShelf {
    pub(crate) fn install(runtime: Arc<Runtime>, api: Arc<AgentShelfApi>) -> Self {
        let api_for_stack = api.clone();
        HOST.with_borrow_mut(|host| {
            *host = Some(Rc::new(Host {
                runtime: runtime.clone(),
                api,
                window: RefCell::new(None),
                pending: RefCell::new(None),
                creating: Cell::new(false),
                inputs: RefCell::new(NativeInputs::default()),
                notch: RefCell::new(None),
                notch_scheduler: RefCell::new(StatusNotchScheduler::new()),
                notch_generation: Cell::new(0),
                capture_targets: RefCell::new(CaptureTargets::default()),
                keep_open: Cell::new(false),
                recent_receive_until: Cell::new(None),
            }));
        });
        super::paste_stack_host::install(super::paste_stack_host::Hooks {
            api: api_for_stack,
            sync_shelf: Box::new(|| {
                with_window(|window| window.controller.sync_paste_stack());
            }),
            show_stack_shelf: Box::new(|status| {
                with_host(|host| host.show_stack_shelf(status));
            }),
            on_item_pasted: Box::new(|id, finished| {
                with_host(|host| host.on_stack_item_pasted(id, finished));
            }),
            shelf_open: Box::new(|| {
                with_host(|host| {
                    host.is_normal_or_drag_shown()
                        || host
                            .pending
                            .borrow()
                            .as_ref()
                            .is_some_and(|r| !matches!(r, Reveal::Stack(_)))
                })
                .unwrap_or(false)
            }),
        });
        perf_probe::install(runtime.clone());
        let ui: Arc<dyn ShelfUiHandle> = Arc::new(SlintShelfUi);
        let _ = runtime.shelf_ui.set(ui);
        // Create the first guards on the running loop, after the platform has initialized, then
        // follow settings changes (hotkey, hot zone, hover trigger).
        let init_guard = runtime.begin_background_work();
        Timer::single_shot(Duration::ZERO, move || {
            let _guard = init_guard;
            with_host(Host::refresh_inputs);
        });
        let watching = Arc::new(());
        let alive = Arc::downgrade(&watching);
        runtime.watch_settings(move || {
            if alive.strong_count() == 0 {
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
        HOVER_STATE.set_open(false, false);
        HOVER_STATE.set_hwnd(None);
        let host = HOST.with_borrow_mut(Option::take);
        if let Some(host) = host {
            host.notch.borrow_mut().take();
            host.hide();
            host.runtime.set_shelf_open(false);
            if let Some(window) = host.window.borrow().as_ref() {
                window.motion.stop();
                window.finish_hide();
                if let Some(worker) = window.drop_worker.take() {
                    let _ = worker.join();
                }
            }
        }
    }
}

enum Reveal {
    /// Tray or programmatic open: shown on top, focus stays with the user's app.
    Browse { open_drop: bool },
    /// The shelf hotkey: shown on top and focused for keyboard navigation. `WM_HOTKEY` grants
    /// this process the foreground right.
    Hotkey { open_drop: bool },
    Hover { point: Point, open_drop: bool },
    Drag,
    Arrival(ItemId),
    /// A click on the status notch: like `Browse`, and a "Received from" notch also shows the
    /// item that arrived.
    Notch(Option<ItemId>),
    SendFailure,
    /// A collection open shortcut (`Some`) or a click on a "Saved to" notch: shown focused on
    /// that tab (`None` = All).
    Collection(Option<CategoryId>),
    /// Dedicated global "Open Drop" shortcut: shown focused directly on Drop (Quick Send).
    Drop,
    /// Live compact Paste Stack Shelf: shown non-activating with search and tab rows hidden.
    Stack(StackShelfStatus),
}

/// The small "Received from" / "Sent to" notch shown while the shelf is closed. Its own
/// no-activate window (it never takes focus); destroyed, raster and all, once it retracts.
struct StatusNotchWindow {
    ui: StatusNotch,
    motion: Rc<StatusNotchMotion>,
    /// The arrived item a click should show in the shelf.
    item: RefCell<Option<ItemId>>,
    failed: Cell<bool>,
    /// Holds idle memory release until the status notch finishes retracting and is destroyed.
    _work: BackgroundWorkGuard,
}

struct Host {
    runtime: Arc<Runtime>,
    api: Arc<AgentShelfApi>,
    window: RefCell<Option<Rc<DesktopWindow>>>,
    pending: RefCell<Option<Reveal>>,
    creating: Cell<bool>,
    inputs: RefCell<NativeInputs>,
    notch: RefCell<Option<Rc<StatusNotchWindow>>>,
    notch_scheduler: RefCell<StatusNotchScheduler>,
    /// Bumped on every notch show or dismissal; stale hold/retract timers see a newer value.
    notch_generation: Cell<u64>,
    /// Which collection a "Saved to <name>" notch opens when clicked.
    capture_targets: RefCell<CaptureTargets>,
    /// True while the user has "Keep Shelf open" toggled on in Settings for live customization.
    keep_open: Cell<bool>,
    /// While active (matching the "Received from phone" notch duration), opening the shelf via
    /// the regular hotkey, hover, or tray jumps straight to Drop unless overridden by a
    /// collection-specific shortcut.
    recent_receive_until: Cell<Option<Instant>>,
}

impl Host {
    fn refresh_inputs(&self) {
        if !self.runtime.with_shelf_settings(|s| s.enabled) {
            super::paste_stack_host::stop();
        }
        // Settings changed (or the window came or went). The hover watcher needs the edge
        // while the shelf is hidden; a shelf still showing at its old edge closes, and the next
        // open mounts it at the new one.
        let position = self.runtime.with_shelf_settings(|s| s.position);
        HOVER_STATE.set_edge(position);
        let moved = self.window.borrow().as_ref().is_some_and(|window| {
            window.visibility.is_open() && window.placed_edge.get().is_some_and(|edge| edge != position)
        });
        if moved {
            self.hide();
        }
        let window = self.window.borrow();
        if let Some(window) = window.as_ref() {
            let (
                size,
                style,
                appearance,
                shelf_breadth,
                text_size_delta,
                text_weight,
                card_tone,
                shelf_bg_tone,
                show_previews,
                link_previews,
            ) = self.runtime.with_shelf_settings(|s| {
                (
                    s.card_size,
                    s.style,
                    s.appearance,
                    s.effective_shelf_breadth(),
                    s.effective_card_text_size_delta(),
                    s.effective_card_text_weight(),
                    s.effective_card_tone(),
                    s.effective_shelf_bg_tone(),
                    s.show_previews,
                    s.link_preview_opt_in,
                )
            });
            window.apply_shelf_appearance(
                size,
                style,
                appearance,
                shelf_breadth,
                text_size_delta,
                text_weight,
                card_tone,
                shelf_bg_tone,
            );
            window.controller.set_previews_enabled(show_previews);
            window.controller.set_link_previews_enabled(link_previews);
        }
        if let Some(ui) = self.runtime.shelf_ui.get() {
            self.inputs.borrow_mut().refresh(
                &self.runtime,
                ui,
                window.as_ref().map(|window| &window.native),
            );
        }
    }

    fn is_shown(&self) -> bool {
        self.window
            .borrow()
            .as_ref()
            .is_some_and(|window| window.visibility.is_open())
    }

    fn is_normal_or_drag_shown(&self) -> bool {
        self.window.borrow().as_ref().is_some_and(|window| {
            window.visibility.is_open() && window.ui().get_mode() != UiShelfMode::Stack
        })
    }

    fn refresh_system_theme(&self) {
        let appearance = self.runtime.with_shelf_settings(|s| s.appearance);
        if appearance != ShelfAppearance::System {
            return;
        }
        let theme = resolve_theme(appearance, cloudwind_platform::system_prefers_light());
        if let Some(window) = self.window.borrow().as_ref() {
            window.controller.set_theme(theme);
            if window.visibility.is_mapped() {
                window.ui().window().request_redraw();
            }
        }
        if let Some(notch) = self.notch.borrow().as_ref() {
            configure_status_notch_theme(&notch.ui, theme);
            notch.ui.window().request_redraw();
        }
    }

    fn is_incoming_receive(notice: StatusNotice) -> bool {
        matches!(
            notice,
            StatusNotice::Received
                | StatusNotice::ReceivedItems(_)
                | StatusNotice::BatchProgress {
                    direction: cloudwind_shelf_ui::TransferDirection::Receiving,
                    ..
                }
                | StatusNotice::BatchComplete {
                    direction: cloudwind_shelf_ui::TransferDirection::Receiving,
                    succeeded: 1..,
                    ..
                }
        )
    }

    fn note_recent_receive(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let next = match self.recent_receive_until.get() {
            Some(existing) if existing > deadline => existing,
            _ => deadline,
        };
        self.recent_receive_until.set(Some(next));
    }

    fn take_recent_receive(&self) -> bool {
        self.recent_receive_until
            .take()
            .is_some_and(|until| Instant::now() <= until)
    }

    fn hotkey(&self) {
        let window = self
            .window
            .borrow()
            .clone()
            .filter(|window| window.visibility.is_open());
        match window {
            Some(window) if window.hwnd() == foreground() => self.hide(),
            Some(window) if window.ui().get_mode() == UiShelfMode::Normal => {
                HOVER_STATE.set_open(true, false);
                window.focus_search();
            }
            _ => {
                let open_drop = self.take_recent_receive();
                self.reveal(Reveal::Hotkey { open_drop });
            }
        }
    }

    fn hover_open(&self, point: Point) {
        if self.is_shown() || self.pending.borrow().is_some() {
            return;
        }
        let open_drop = self.take_recent_receive();
        self.reveal(Reveal::Hover { point, open_drop });
    }

    fn reveal(&self, reason: Reveal) {
        if !self.runtime.with_shelf_settings(|s| s.enabled) {
            return;
        }
        // Dismiss the status notch as the shelf opens.
        self.dismiss_notch();
        self.runtime.set_shelf_open(true);
        if let Some(window) = self.window.borrow().clone() {
            if let Err(error) = window.open(reason) {
                if !window.visibility.is_mapped() {
                    self.runtime.set_shelf_open(false);
                }
                self.runtime
                    .record_error(format!("Shelf could not open: {error:#}"));
            }
            return;
        }
        self.pending.replace(Some(reason));
        if self.creating.replace(true) {
            return;
        }
        let api = self.api.clone();
        if let Err(error) = slint::spawn_local(async move {
            let result = DesktopWindow::create(api).await;
            with_host(|host| {
                host.creating.set(false);
                let pending = host.pending.take();
                match result {
                    Ok(window) => {
                        host.window.replace(Some(window));
                        // Keep the drag strip below the new notch window.
                        host.refresh_inputs();
                        if let Some(reason) = pending {
                            host.reveal(reason);
                        } else {
                            host.runtime.set_shelf_open(false);
                        }
                    }
                    Err(error) => {
                        host.runtime.set_shelf_open(false);
                        host.runtime
                            .record_error(format!("Shelf window unavailable: {error:#}"));
                    }
                }
            });
        }) {
            self.creating.set(false);
            self.pending.take();
            self.runtime.set_shelf_open(false);
            self.runtime
                .record_error(format!("Shelf window unavailable: {error:#}"));
        }
    }

    fn set_keep_open(&self, enabled: bool) {
        self.keep_open.set(enabled);
        if enabled {
            if !self.is_shown() {
                self.reveal(Reveal::Browse { open_drop: false });
            }
        } else if self.is_shown() {
            self.hide();
        }
    }

    fn hide(&self) {
        self.keep_open.set(false);
        self.pending.take();
        if let Some(window) = self.window.borrow().as_ref() {
            window.hide();
        } else if !self.creating.get() {
            self.runtime.set_shelf_open(false);
        }
    }

    /// Something arrived in Quick Send. An open shelf shows the new card itself; a closed one
    /// stays closed and the "Received from" notch drops down instead.
    fn arrival(&self, id: ItemId) {
        if self.is_shown() || self.pending.borrow().is_some() {
            self.reveal(Reveal::Arrival(id));
            return;
        }
        let device = ShelfApi::store(&*self.api)
            .get(&id)
            .map(|item| item.origin.device)
            .unwrap_or_default();
        self.note_recent_receive(cloudwind_shelf_ui::NOTCH_HOLD);
        self.handle_notch_event(NotchEvent::Single {
            notice: StatusNotice::Received,
            device,
            item: Some(id),
        });
    }

    /// Open the shelf on a collection (`None` = All), or switch an open shelf to it.
    fn open_collection(&self, target: Option<CategoryId>) {
        // Explicit collection shortcut always overrides any temporary post-receive Drop redirect.
        self.recent_receive_until.set(None);
        let shown = self.window.borrow().clone().filter(|window| window.visibility.is_open());
        match shown {
            Some(window) => {
                window.select_collection(target.as_ref());
                window.activate();
            }
            None => self.reveal(Reveal::Collection(target)),
        }
    }

    /// Open the shelf directly on Drop (Quick Send), or switch an open shelf to it.
    fn open_drop(&self) {
        self.recent_receive_until.set(None);
        let shown = self.window.borrow().clone().filter(|window| window.visibility.is_open());
        match shown {
            Some(window) => {
                window.select_quick_send();
                window.activate();
            }
            None => self.reveal(Reveal::Drop),
        }
    }

    /// A capture / screenshot shortcut finished. While the shelf is open the new card (or a toast
    /// for nothing saved) is the feedback; otherwise the status notch drops down.
    fn capture_feedback(&self, feedback: CaptureFeedback) {
        if self.is_shown() {
            if let Some(message) = super::capture_toast(&feedback) {
                with_window(|window| window.controller.show_toast(message));
            }
            return;
        }
        let (notice, device) = super::capture_notice(&feedback);
        self.capture_targets
            .borrow_mut()
            .remember(&device, feedback.target.clone());
        self.handle_notch_event(NotchEvent::Single {
            notice,
            device,
            item: None,
        });
    }

    /// Another computer wants to pair: its code stays down until the session ends, also with the
    /// shelf switched off. An open shelf shows a toast, and the notch once it closes.
    fn incoming_pair(&self, notice: Option<IncomingPairNotice>) {
        let pair = super::pair_for_notch(notice.as_ref());
        if let Some(pair) = pair.as_ref().filter(|_| self.is_shown()) {
            with_window(|window| window.controller.show_toast(super::pair_toast(pair)));
        }
        let reduced = !client_area_animations();
        if pair.is_some() && self.pair_blocked() {
            // Keep the code; `resume_pair` shows it when the way is free.
            self.notch_scheduler.borrow_mut().hold_pair(pair, Instant::now());
            self.dismiss_notch();
            self.resume_pair();
            return;
        }
        let action = self.notch_scheduler.borrow_mut().set_pair(pair, Instant::now(), reduced);
        self.apply_notch_action(action, reduced);
    }

    fn pair_blocked(&self) -> bool {
        self.is_shown() || self.pending.borrow().is_some() || arrival_suppressed()
    }

    /// Show a pending pairing code that had to wait for the shelf or a full-screen app.
    fn resume_pair(&self) {
        if !self.notch_scheduler.borrow().pair_pending(Instant::now())
            || self.is_shown()
            || self.pending.borrow().is_some()
        {
            return;
        }
        if arrival_suppressed() {
            Timer::single_shot(Duration::from_secs(1), resume_pair);
            return;
        }
        let reduced = !client_area_animations();
        let action = self.notch_scheduler.borrow_mut().resume_pair(Instant::now(), reduced);
        self.apply_notch_action(action, reduced);
    }

    /// A Quick Send update from the shelf controller. With the shelf open its own status pill
    /// reports it; while closed, the status notch tracks single and batch sends cleanly.
    fn send_batch_event(&self, event: NotchEvent) {
        if self.is_shown() || self.pending.borrow().is_some() {
            return;
        }
        self.handle_notch_event(event);
    }

    /// Incoming LAN batch progress or completion (phone -> PC).
    fn handle_batch_update(&self, update: BatchTransferUpdate) {
        if self.is_shown() || self.pending.borrow().is_some() {
            return;
        }
        let event = match update {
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
        };
        self.handle_notch_event(event);
    }

    fn show_notch(&self, notice: StatusNotice, device: &str, item: Option<ItemId>) {
        self.handle_notch_event(NotchEvent::Single {
            notice,
            device: device.to_owned(),
            item,
        });
    }

    fn handle_notch_event(&self, event: NotchEvent) {
        let enabled = self.runtime.with_shelf_settings(|s| s.enabled);
        if !enabled || arrival_suppressed() || self.is_shown() {
            return;
        }
        let reduced = !client_area_animations();
        let action = self
            .notch_scheduler
            .borrow_mut()
            .push(event, Instant::now(), reduced);
        self.apply_notch_action(action, reduced);
    }

    fn apply_notch_action(&self, action: NotchAction, reduced: bool) {
        match action {
            NotchAction::Open { presentation, hold } => {
                if Self::is_incoming_receive(presentation.notice) {
                    self.note_recent_receive(hold);
                }
                // Ensure any previous finished window is gone before creating the fresh one.
                if let Some(old) = self.notch.borrow_mut().take() {
                    old.motion.stop();
                    let _ = old.ui.hide();
                }
                match StatusNotchWindow::create(&self.runtime, reduced, |ui| {
                    configure_status_notch(ui, presentation.notice, &presentation.device, reduced)
                }) {
                    Ok(notch) => {
                        notch.item.replace(presentation.item);
                        notch.failed.set(matches!(
                            presentation.notice,
                            StatusNotice::Failed
                                | StatusNotice::BatchComplete { failed: 1.., .. }
                        ));
                        self.notch.replace(Some(notch));
                        self.hold_notch(hold);
                    }
                    Err(error) => {
                        self.notch_scheduler.borrow_mut().dismiss_all();
                        self.runtime
                            .record_error(format!("Shelf notch unavailable: {error:#}"));
                    }
                }
            }
            NotchAction::UpdateInPlace {
                presentation,
                reschedule_hold,
            } => {
                if Self::is_incoming_receive(presentation.notice) {
                    self.note_recent_receive(
                        reschedule_hold.unwrap_or(cloudwind_shelf_ui::NOTCH_HOLD),
                    );
                }
                if let Some(notch) = self.notch.borrow().clone() {
                    configure_status_notch(
                        &notch.ui,
                        presentation.notice,
                        &presentation.device,
                        reduced,
                    );
                    notch.item.replace(presentation.item);
                    notch.failed.set(matches!(
                        presentation.notice,
                        StatusNotice::Failed | StatusNotice::BatchComplete { failed: 1.., .. }
                    ));
                    if let Some(delay) = reschedule_hold {
                        self.hold_notch(delay);
                    }
                }
            }
            NotchAction::MorphInPlace { presentation, hold } => {
                if Self::is_incoming_receive(presentation.notice) {
                    self.note_recent_receive(hold);
                }
                if let Some(notch) = self.notch.borrow().clone() {
                    configure_status_notch(
                        &notch.ui,
                        presentation.notice,
                        &presentation.device,
                        reduced,
                    );
                    notch.item.replace(presentation.item);
                    notch.failed.set(matches!(
                        presentation.notice,
                        StatusNotice::Failed | StatusNotice::BatchComplete { failed: 1.., .. }
                    ));
                    notch.motion.morph_in_place(reduced);
                    self.hold_notch(hold);
                }
            }
            NotchAction::Close => {
                self.notch_generation.set(self.notch_generation.get() + 1);
                if let Some(notch) = self.notch.borrow().clone() {
                    notch.motion.close();
                } else {
                    self.on_notch_close_finished();
                }
            }
            NotchAction::HoldMore(delay) => {
                self.hold_notch(delay);
            }
            NotchAction::None => {}
        }
    }

    fn hold_notch(&self, delay: Duration) {
        let generation = self.notch_generation.get() + 1;
        self.notch_generation.set(generation);
        Timer::single_shot(delay, move || {
            with_host(|host| {
                if host.notch_generation.get() != generation {
                    return;
                }
                let hovered = host
                    .notch
                    .borrow()
                    .as_ref()
                    .is_some_and(|notch| notch.ui.get_hovered());
                if !host.notch_enabled() {
                    host.dismiss_notch();
                    return;
                }
                let reduced = !client_area_animations();
                let action = host
                    .notch_scheduler
                    .borrow_mut()
                    .on_hold_expired(Instant::now(), hovered);
                host.apply_notch_action(action, reduced);
            });
        });
    }

    /// Notices belong to the shelf; a pairing code shows even with the shelf off.
    fn notch_enabled(&self) -> bool {
        self.runtime.with_shelf_settings(|s| s.enabled) || {
            let scheduler = self.notch_scheduler.borrow();
            scheduler.pair_pending(Instant::now())
                || scheduler
                    .active_presentation()
                    .is_some_and(|shown| shown.notice == StatusNotice::DeviceRequest)
        }
    }

    fn on_notch_close_finished(&self) {
        self.notch_generation.set(self.notch_generation.get() + 1);
        if let Some(notch) = self.notch.borrow_mut().take() {
            notch.motion.stop();
            let _ = notch.ui.hide();
        }
        if !self.notch_enabled() || self.pair_blocked() {
            self.notch_scheduler.borrow_mut().dismiss_all();
            self.resume_pair();
            return;
        }
        let reduced = !client_area_animations();
        let action = self
            .notch_scheduler
            .borrow_mut()
            .on_close_finished(Instant::now(), reduced);
        self.apply_notch_action(action, reduced);
    }

    /// Destroy the notch window now (no animation): its HWND, layered DIB and Slint tree.
    fn dismiss_notch(&self) {
        self.notch_generation.set(self.notch_generation.get() + 1);
        self.notch_scheduler.borrow_mut().dismiss_all();
        let notch = self.notch.borrow_mut().take();
        if let Some(notch) = notch {
            notch.motion.stop();
            let _ = notch.ui.hide();
        }
    }

    /// Paste Stack collect mode's live compact Shelf: uses the real `ShelfWindow` in
    /// `ShelfMode::Stack` without activating it. `None` closes the Stack Shelf.
    fn show_stack_shelf(&self, status: Option<StackShelfStatus>) {
        let Some(status) = status else {
            if matches!(self.pending.borrow().as_ref(), Some(Reveal::Stack(_))) {
                self.pending.take();
            }
            if let Some(window) = self.window.borrow().clone() {
                if window.visibility.is_open() && window.ui().get_mode() == UiShelfMode::Stack {
                    window.hide();
                }
            }
            return;
        };
        if !self.runtime.with_shelf_settings(|s| s.enabled) {
            return;
        }
        if let Some(window) = self.window.borrow().clone() {
            if window.visibility.is_open() {
                window
                    .controller
                    .set_stack_status(status.can_advance, &status.note);
                if window.ui().get_mode() == UiShelfMode::Stack {
                    window.controller.sync_paste_stack();
                    window.fit_canvas_if_growing();
                }
                return;
            }
        }
        if self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|r| !matches!(r, Reveal::Stack(_)))
        {
            return;
        }
        self.reveal(Reveal::Stack(status));
    }

    fn on_stack_item_pasted(&self, id: ItemId, finished: bool) {
        if let Some(window) = self.window.borrow().clone() {
            if window.visibility.is_open() && window.ui().get_mode() == UiShelfMode::Stack {
                let on_finished: Option<Box<dyn FnOnce()>> = finished.then(|| {
                    Box::new(|| {
                        queue(|host| {
                            if !super::paste_stack_host::is_collecting() {
                                host.show_stack_shelf(None);
                            }
                        });
                    }) as Box<dyn FnOnce()>
                });
                window
                    .controller
                    .notify_stack_item_pasted(&id, finished, on_finished);
                return;
            }
        }
        if finished {
            self.show_stack_shelf(None);
        }
    }

    /// The Paste Stack shortcut: stack an open normal shelf's selection (like Alt+S), otherwise
    /// start or stop collect mode.
    fn paste_stack_shortcut(&self) {
        use super::paste_stack_host::{self as stack, ShortcutAction};
        let window = self.window.borrow().clone().filter(|window| {
            window.visibility.is_open() && window.ui().get_mode() == UiShelfMode::Normal
        });
        let action = stack::shortcut_action(window.is_some(), stack::is_collecting(), || {
            window
                .as_ref()
                .map_or(0, |window| window.controller.stack_explicit_selection())
        });
        match (action, window) {
            // Transition the open Shelf in place into Stack mode, refocus previous app, then collect.
            (ShortcutAction::ArmSelection | ShortcutAction::Start, Some(window)) => {
                window.ui().invoke_stack_arm();
            }
            (ShortcutAction::ArmSelection | ShortcutAction::Start, None) => stack::start(),
            (ShortcutAction::Stop, _) => stack::stop(),
        }
    }

    /// The notch was clicked: open the full shelf at its configured edge.
    fn notch_clicked(&self) {
        if self
            .notch_scheduler
            .borrow()
            .active_presentation()
            .is_some_and(|shown| shown.notice == StatusNotice::DeviceRequest)
        {
            self.dismiss_notch();
            crate::desktop_launch::open_desktop(&self.runtime.ui_url, Some("send"));
            return;
        }
        let capture = self
            .notch_scheduler
            .borrow()
            .active_presentation()
            .and_then(|shown| match shown.notice {
                StatusNotice::Captured { .. } => {
                    Some(self.capture_targets.borrow().get(&shown.device))
                }
                StatusNotice::CaptureNote(_) => Some(None),
                _ => None,
            });
        if let Some(target) = capture {
            self.reveal(Reveal::Collection(target));
            return;
        }
        let item = self
            .notch
            .borrow()
            .as_ref()
            .and_then(|notch| notch.item.borrow().clone());
        let failed = self
            .notch
            .borrow()
            .as_ref()
            .is_some_and(|notch| notch.failed.get());
        self.reveal(if failed {
            Reveal::SendFailure
        } else {
            Reveal::Notch(item)
        });
    }
}

impl StatusNotchWindow {
    /// A new notch window; `configure` fills it (a status notice, or the stack panel) before it
    /// is sized, since stack mode has a taller canvas.
    fn create(
        runtime: &Arc<Runtime>,
        reduced: bool,
        configure: impl FnOnce(&StatusNotch),
    ) -> Result<Rc<Self>> {
        let work = runtime.begin_background_work();
        let ui = StatusNotch::new()?;
        let appearance = runtime.with_shelf_settings(|s| s.appearance);
        let theme = resolve_theme(appearance, cloudwind_platform::system_prefers_light());
        configure(&ui);
        configure_status_notch_theme(&ui, theme);
        let (width, height) = (ui.get_canvas_width(), ui.get_canvas_height());
        ui.window().set_size(slint::LogicalSize::new(width, height));
        let native = ShelfWindowHandle::from_window(&ui.window().window_handle())?;
        // The monitor the user is on, like an arrival reveal of the shelf.
        let metrics = shelf_monitor(MonitorChoice::UnderCursor)?;
        place_notch(
            &native,
            Size {
                width: width.ceil() as u32,
                height: height.ceil() as u32,
            },
            &metrics,
            Edge::Top,
        )?;
        let motion = StatusNotchMotion::new(&ui, || {
            queue(|host| {
                let closing = host
                    .notch
                    .borrow()
                    .as_ref()
                    .is_some_and(|notch| !notch.ui.get_shown());
                if !closing {
                    return;
                }
                host.on_notch_close_finished();
            });
        });
        // Queued: the click handler must not destroy the window it is running in.
        ui.on_clicked(|| queue(Host::notch_clicked));
        // The stack panel's x: empty the stack and end collect mode.
        ui.on_stack_clear(|| queue(|_| super::paste_stack_host::clear()));
        // Begin the compositor-clocked reveal before showing so frame 0 starts cleanly invisible.
        motion.open(reduced);
        // Shown without activation (WS_EX_NOACTIVATE, SWP_NOACTIVATE): focus stays put.
        ui.show()?;
        Ok(Rc::new(Self {
            ui,
            motion,
            item: RefCell::new(None),
            failed: Cell::new(false),
            _work: work,
        }))
    }
}

struct DesktopWindow {
    // Revoke OLE before the component destroys the HWND.
    _drop_target: DropGuard,
    surface: Rc<NotchSurface>,
    motion: Rc<NotchMotion>,
    controller: ShelfController,
    api: Arc<AgentShelfApi>,
    native: ShelfWindowHandle,
    visibility: Visibility,
    input: Cell<Input>,
    pick_keys: Cell<PickKeySample>,
    outside_press: Cell<bool>,
    input_timer: Timer,
    search_hotkey: RefCell<Option<HotkeyGuard>>,
    arrival_idle: Cell<Option<Instant>>,
    drag_position: Cell<Option<Point>>,
    drag_exit: Cell<Option<Instant>>,
    /// Drag mode began over an already open shelf: when the drag leaves or ends without a
    /// drop, go back to the normal cards instead of hiding.
    drag_over_open: Cell<bool>,
    drop_worker: Cell<Option<JoinHandle<()>>>,
    drop_pending: Cell<bool>,
    /// The edge the shelf was last placed on.
    placed_edge: Cell<Option<ShelfEdge>>,
    /// The monitor the shelf was last placed on (the preview grows the canvas there).
    placed_metrics: Cell<Option<MonitorMetrics>>,
    /// The app in front when the shelf opened: a keyboard pick pastes back into it.
    previous_app: RefCell<Option<ForegroundWindow>>,
    /// Number of Alt+Enter keep-open pastes currently in flight (suppresses blur-to-hide).
    paste_in_flight: Cell<u32>,
    /// Short post-OS-auth grace window so Windows foreground restoration never triggers blur-to-hide.
    auth_grace_until: Cell<Option<Instant>>,
}

impl DesktopWindow {
    async fn create(api: Arc<AgentShelfApi>) -> Result<Rc<Self>> {
        let ui = ShelfWindow::new()?;
        let height = ui.get_shelf_canvas_height();
        ui.window()
            .set_size(slint::LogicalSize::new(ui.get_shelf_canvas_width(), height));
        ui.set_native_host(true);
        ui.set_os_pick_modifier_tracked(true);
        let native = ShelfWindowHandle::from_window(&ui.window().window_handle())?;
        let surface = NotchSurface::attach(&ui, &native, |error| {
            with_host(|host| {
                host.runtime
                    .record_error(format!("Shelf rendering failed: {error:#}"))
            });
        })?;
        surface.set_on_system_theme_changed(|| {
            queue(Host::refresh_system_theme);
        });
        surface.on_display_change(|| {
            bump_display_epoch();
            with_window(DesktopWindow::on_display_change);
        });
        let motion = NotchMotion::new(&ui, surface.clone(), || {
            with_window(DesktopWindow::finish_hide);
        });
        motion.set_on_settled(|| {
            Timer::single_shot(Duration::ZERO, || {
                with_window(DesktopWindow::fit_canvas);
            });
        });
        let target = register_drop_target(&native, Arc::new(NativeDropTarget))?;
        let window = Rc::new(Self {
            _drop_target: target,
            surface,
            motion,
            controller: ShelfController::attach(ui, api.clone()),
            api,
            native,
            visibility: Visibility::default(),
            input: Cell::new(Input::default()),
            pick_keys: Cell::new(PickKeySample::default()),
            outside_press: Cell::new(false),
            input_timer: Timer::default(),
            search_hotkey: RefCell::new(None),
            arrival_idle: Cell::new(None),
            drag_position: Cell::new(None),
            drag_exit: Cell::new(None),
            drag_over_open: Cell::new(false),
            drop_worker: Cell::new(None),
            drop_pending: Cell::new(false),
            placed_edge: Cell::new(None),
            placed_metrics: Cell::new(None),
            previous_app: RefCell::new(None),
            paste_in_flight: Cell::new(0),
            auth_grace_until: Cell::new(None),
        });
        // One Paste Stack for the session: collect mode can start before this window exists.
        window
            .controller
            .set_paste_stack(super::paste_stack_host::shared_stack());

        // A Quick Send dropped in drag mode shows its result in the drag view; once the status
        // clears (success after a moment, or a dismissed error) go back to the normal shelf.
        window.controller.on_send_cleared(|| {
            queue(|_| {
                with_window(|window| {
                    if window.ui().get_mode() == UiShelfMode::Drag && !window.drop_pending.get() {
                        window.set_mode(ShelfMode::Normal);
                    }
                });
            });
        });

        // A send the user closed the shelf on still progresses/finishes: track it with the status notch.
        window.controller.on_send_batch(|event| {
            queue(move |host| host.send_batch_event(event));
        });

        // The preview panel grows or shrinks the canvas. Resize after the current event (a click
        // or key) has been dispatched; the move lands with the next frame (`fit_canvas`).
        window.controller.on_preview_canvas_changed(|| {
            Timer::single_shot(Duration::ZERO, || {
                with_window(DesktopWindow::fit_canvas);
            });
        });
        if let Some((show, link_previews)) = with_host(|host| {
            host.runtime
                .with_shelf_settings(|s| (s.show_previews, s.link_preview_opt_in))
        }) {
            window.controller.set_previews_enabled(show);
            window.controller.set_link_previews_enabled(link_previews);
        }

        let ui = window.ui();
        ui.on_menu_canvas_changed(|| {
            Timer::single_shot(Duration::ZERO, || {
                with_window(DesktopWindow::fit_canvas);
            });
        });
        ui.on_stack_canvas_changed(|| {
            Timer::single_shot(Duration::ZERO, || {
                with_window(DesktopWindow::fit_canvas_if_growing);
            });
        });
        ui.on_request_close(|| queue(Host::hide));
        ui.on_category_shortcut(|id| {
            queue(Host::hide);
            if let Some(runtime) = with_host(|host| host.runtime.clone()) {
                super::open_shortcut_settings(&runtime, &id);
            }
        });
        ui.on_item_picked(|| {
            // Enter, Shift+Enter, double-click, or Ctrl+1..9 also pastes into the app that was in
            // front (copy-only for terminals and elevated apps); Alt+Enter pastes without closing
            // the shelf; right-click menu / preview mouse picks only copy.
            let Some((keep_open, paste)) = with_window(|window| {
                let keyboard = window.ui().get_pick_from_keyboard();
                let keep_open = window.ui().get_pick_keep_open();
                window.ui().set_pick_from_keyboard(false);
                window.ui().set_pick_keep_open(false);
                window.ui().set_pick_external_launch(false);
                let app = keyboard
                    .then(|| window.previous_app.borrow().clone())
                    .flatten();
                (keep_open, app)
            }) else {
                return;
            };
            let watch = ClipboardChangeWatch::start();
            if keep_open {
                if let Some(app) = paste.filter(crate::capture_flow::can_paste_to) {
                    with_window(|window| {
                        window.paste_in_flight.set(window.paste_in_flight.get() + 1);
                    });
                    crate::capture_flow::paste_back_then(
                        app,
                        watch,
                        Some(Box::new(|pasted| {
                            queue(move |_| {
                                with_window(|window| {
                                    window
                                        .paste_in_flight
                                        .set(window.paste_in_flight.get().saturating_sub(1));
                                    if window.paste_in_flight.get() == 0 {
                                        window.reclaim_focus_after_paste();
                                    }
                                    if !pasted && window.visibility.is_open() {
                                        window.controller.show_toast("Copied");
                                    }
                                });
                            });
                        })),
                    );
                } else {
                    with_window(|window| {
                        window.controller.show_toast("Copied");
                    });
                }
                return;
            }
            queue(move |host| {
                host.hide();
                if let Some(app) = paste {
                    crate::capture_flow::paste_back(app, watch);
                }
            });
        });
        ui.on_request_text_focus(|| {
            with_window(DesktopWindow::activate);
        });
        // Close & clear the stack (Esc, ×, or shortcut again).
        ui.on_stack_disarm(|| queue(|_| super::paste_stack_host::clear()));
        ui.on_stack_clear(|| queue(|_| super::paste_stack_host::clear()));
        ui.on_stack_mutated(|| queue(|_| super::paste_stack_host::restage_front()));
        ui.on_stack_open_shelf(|| queue(|host| host.reveal(Reveal::Browse { open_drop: false })));
        ui.on_stack_paste_item(|_| queue(|_| super::paste_stack_host::on_out_of_turn_copy()));
        ui.on_secret_auth_started(|| {
            with_window(|window| {
                // Promote hover-opened shelf to engaged so moving the mouse to Windows Hello
                // or clicking inside the OS security dialog never dismisses the shelf.
                HOVER_STATE.set_open(true, false);
                HOVER_STATE.set_engaged(true);
                window.outside_press.set(false);
                window.arrival_idle.set(None);
                window.auth_grace_until.set(None);
            });
        });
        ui.on_secret_auth_finished(|keep_open| {
            with_window(|window| {
                window.outside_press.set(false);
                window.input.set(Input::read());
                if keep_open && window.visibility.is_open() {
                    window
                        .auth_grace_until
                        .set(Some(Instant::now() + AUTH_FOCUS_GRACE));
                    window.reclaim_focus_after_auth();
                } else {
                    window.auth_grace_until.set(None);
                }
            });
        });
        // Alt+S, "Create stack", the pill's Arm and the Paste Stack shortcut over an open shelf:
        // transition the open shelf in place into compact non-activating Stack mode (hiding search
        // and tab rows and showing only the queued cards), restore focus to the previous app, and
        // start collect mode there.
        ui.on_stack_arm(|| {
            let previous = with_window(|window| {
                window.transition_to_stack();
                window.previous_app.borrow().as_ref().map(|app| app.id)
            })
            .flatten();
            queue(move |_| {
                if let Some(hwnd) = previous {
                    cloudwind_platform::selection::activate_window(hwnd);
                }
                super::paste_stack_host::start();
            });
        });
        ui.window().on_close_requested(|| {
            queue(Host::hide);
            slint::CloseRequestResponse::KeepWindowShown
        });
        HOVER_STATE.set_hwnd(Some(window.hwnd() as isize));
        Ok(window)
    }

    fn ui(&self) -> &ShelfWindow {
        self.controller.window()
    }

    fn select_collection(&self, target: Option<&CategoryId>) {
        self.controller
            .select_tab(target.map_or("history", |id| id.0.as_str()));
    }

    fn select_quick_send(&self) {
        self.controller.select_tab("quick-send");
    }

    fn hwnd(&self) -> HWND {
        self.native
            .hwnd()
            .expect("the shelf window has a Win32 HWND") as HWND
    }

    fn open(self: &Rc<Self>, reason: Reveal) -> Result<()> {
        let was_shown = self.visibility.is_open();
        let hover = matches!(reason, Reveal::Hover { .. });
        if was_shown && hover {
            return Ok(());
        }
        if !was_shown && self.visibility.is_mapped() {
            // A new reveal can arrive during the fade. Unmap before freeing and
            // repositioning the old canvas so bottom and right mounts stay anchored.
            self.motion.stop();
            self.finish_hide();
        }
        let drag = matches!(reason, Reveal::Drag);
        let stack = matches!(reason, Reveal::Stack(_));
        let hotkey = matches!(reason, Reveal::Hotkey { .. } | Reveal::Collection(_) | Reveal::Drop);
        let send_failure = matches!(reason, Reveal::SendFailure);
        // An arrival can update the model while the user is already working in the shelf.
        if matches!(reason, Reveal::Arrival(_))
            && was_shown
            && (self.ui().get_keyboard_active()
                || self.ui().get_mode() == UiShelfMode::Drag
                || self.ui().get_mode() == UiShelfMode::Stack)
        {
            return Ok(());
        }
        let was_stack = was_shown && self.ui().get_mode() == UiShelfMode::Stack;
        self.drag_exit.set(None);
        if !was_shown {
            self.drag_over_open.set(false);
        }
        if let Reveal::Stack(ref status) = reason {
            self.controller
                .set_stack_status(status.can_advance, &status.note);
        }
        self.set_mode(if drag {
            ShelfMode::Drag
        } else if stack {
            ShelfMode::Stack
        } else {
            ShelfMode::Normal
        });
        let (monitor_choice, opened_by_hover) = match reason {
            Reveal::Hover { point, open_drop } => {
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                if open_drop {
                    self.select_quick_send();
                }
                (MonitorChoice::ContainingPoint(point), true)
            }
            Reveal::Arrival(id) => {
                self.animate_arrival(id);
                if !was_shown || self.arrival_idle.get().is_some() {
                    self.arrival_idle.set(Some(Instant::now() + ARRIVAL_IDLE));
                }
                (
                    MonitorChoice::UnderCursor,
                    was_shown && HOVER_STATE.read().opened_by_hover,
                )
            }
            Reveal::Notch(item) => {
                // Clicked on purpose: no idle auto-hide, unlike an arrival reveal.
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                if let Some(id) = item {
                    self.animate_arrival(id);
                }
                (MonitorChoice::UnderCursor, false)
            }
            Reveal::Browse { open_drop } | Reveal::Hotkey { open_drop } => {
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                if open_drop {
                    self.select_quick_send();
                }
                (MonitorChoice::UnderCursor, false)
            }
            Reveal::Drag | Reveal::SendFailure | Reveal::Stack(_) => {
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                (MonitorChoice::UnderCursor, false)
            }
            Reveal::Collection(ref target) => {
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                self.select_collection(target.as_ref());
                (MonitorChoice::UnderCursor, false)
            }
            Reveal::Drop => {
                self.arrival_idle.set(None);
                self.auth_grace_until.set(None);
                self.select_quick_send();
                (MonitorChoice::UnderCursor, false)
            }
        };
        if !was_shown || (was_stack && !stack) {
            // Remember the app the shelf opens over (or the app the user was pasting into
            // before clicking "+ Add" in the compact Stack shelf), for keyboard paste-back.
            let own = self.hwnd() as isize;
            if let Some(app) =
                cloudwind_platform::selection::foreground().filter(|app| app.id != own)
            {
                self.previous_app.replace(Some(app));
            } else if !was_shown {
                self.previous_app.replace(None);
            }
        }
        if let Some((
            size,
            style,
            appearance,
            shelf_breadth,
            text_size_delta,
            text_weight,
            card_tone,
            shelf_bg_tone,
        )) = with_host(|host| {
            host.runtime.with_shelf_settings(|s| {
                (
                    s.card_size,
                    s.style,
                    s.appearance,
                    s.effective_shelf_breadth(),
                    s.effective_card_text_size_delta(),
                    s.effective_card_text_weight(),
                    s.effective_card_tone(),
                    s.effective_shelf_bg_tone(),
                )
            })
        }) {
            self.apply_shelf_appearance(
                size,
                style,
                appearance,
                shelf_breadth,
                text_size_delta,
                text_weight,
                card_tone,
                shelf_bg_tone,
            );
        }
        if !was_shown || drag {
            self.place(monitor_choice)?;
        } else if was_stack && !stack {
            // Expanding from compact Stack Shelf back to full Shelf: grow the HWND immediately
            // so the spring expands without clipping.
            self.fit_canvas();
        }
        if !was_shown {
            self.controller.resume();
            if stack {
                // `resume()` reloads items; ensure the Stack card list is loaded immediately.
                self.controller.sync_paste_stack();
            }
        }
        if send_failure {
            self.controller.show_send_failure();
        }
        let reduced = !client_area_animations();
        self.controller.set_reduced_motion(reduced);
        self.motion.open(reduced);
        if self.visibility.map() {
            with_host(Host::refresh_inputs);
            // The backend installs the alpha mask before showing the HWND.
            if let Err(error) = self.ui().show() {
                self.motion.stop();
                self.finish_hide();
                return Err(error.into());
            }
        } else {
            // An always-on-top window may have been raised over it since.
            self.surface.raise();
        }
        self.visibility.open();
        self.publish_notch_size();
        HOVER_STATE.set_open(true, opened_by_hover);
        HOVER_STATE.set_engaged(self.is_engaged());
        self.update_search_hotkey();
        self.ui().window().request_redraw();
        if !was_shown {
            self.input.set(Input::read());
            let pick = read_pick_keys();
            self.pick_keys.set(pick);
            self.ui().set_os_pick_modifier_held(pick.modifier);
            self.outside_press.set(false);
            self.ui().invoke_focus_cards();
            let weak = Rc::downgrade(self);
            self.input_timer
                .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                    if let Some(window) = weak.upgrade() {
                        window.poll_input();
                    }
                });
        }
        if hover {
            self.focus_search();
        } else if hotkey {
            self.activate();
        } else if was_stack && !stack {
            // Clicking "+ Add" expands from non-activating Stack mode into Normal mode:
            // activate the shelf so Ctrl/Shift multi-select, Alt+S, and keyboard nav work at once.
            self.activate_from_stack();
        }
        Ok(())
    }

    /// Mount the shelf on the configured edge of the chosen monitor: size the UI for that
    /// monitor's work area first, then move the canvas flush with that edge of the work area.
    fn place(&self, choice: MonitorChoice) -> Result<()> {
        let position = with_host(|host| host.runtime.with_shelf_settings(|s| s.position))
            .unwrap_or_default();
        let edge = platform_edge(position);
        let metrics = shelf_monitor(choice)?;
        let (along, depth) = metrics.work_extent_logical(edge);
        self.controller.set_position(position, along, depth);
        place_notch(
            &self.native,
            Size {
                width: self.ui().get_shelf_canvas_width().ceil() as u32,
                height: self.ui().get_shelf_canvas_height().ceil() as u32,
            },
            &metrics,
            edge,
        )?;
        self.placed_edge.set(Some(position));
        self.placed_metrics.set(Some(metrics));
        HOVER_STATE.set_edge(position);
        Ok(())
    }

    /// Re-query monitor metrics after `WM_DPICHANGED`, `WM_DISPLAYCHANGE`, or work-area changes
    /// (`SPI_SETWORKAREA`) while the shelf is open so DPI changes, taskbar moves, and monitor
    /// disconnects keep the shelf crisp and inside the visible work area.
    fn on_display_change(&self) {
        if !self.visibility.is_open() {
            return;
        }
        let ui = self.ui();
        let pos = ui.window().position();
        let current = ui.window().size();
        let anchor = Point {
            x: pos.x + (current.width / 2) as i32,
            y: pos.y + (current.height / 2) as i32,
        };
        let Ok(metrics) = shelf_monitor(MonitorChoice::ContainingPoint(anchor)) else {
            return;
        };
        let edge = self
            .placed_edge
            .get()
            .or_else(|| with_host(|host| host.runtime.with_shelf_settings(|s| s.position)))
            .unwrap_or_default();
        let expected = edge_rect(
            metrics.work,
            Size {
                width: ui.get_shelf_canvas_width().ceil() as u32,
                height: ui.get_shelf_canvas_height().ceil() as u32,
            },
            metrics.scale,
            platform_edge(edge),
        );
        if self.placed_metrics.get() == Some(metrics)
            && pos.x == expected.x
            && pos.y == expected.y
            && current.width == expected.width
            && current.height == expected.height
        {
            return;
        }
        if let Err(error) = self.place(MonitorChoice::ContainingPoint(anchor)) {
            with_host(|host| {
                host.runtime
                    .record_error(format!("Shelf could not adapt to display change: {error:#}"))
            });
            return;
        }
        self.publish_notch_size();
        ui.window().request_redraw();
    }

    /// The preview opened, closed or changed height: give the window the canvas the UI now asks
    /// for, flush with the same edge of the same monitor. While shown, the move, the resize and
    /// the new frame reach the compositor in one `UpdateLayeredWindowIndirect`, so a canvas that
    /// grows up from a bottom shelf or left from a right one never jumps.
    fn fit_canvas(&self) {
        let ui = self.ui();
        let logical = (ui.get_shelf_canvas_width(), ui.get_shelf_canvas_height());
        let (Some(metrics), Some(edge)) = (self.placed_metrics.get(), self.placed_edge.get()) else {
            ui.window()
                .set_size(slint::LogicalSize::new(logical.0, logical.1));
            return;
        };
        let size = Size {
            width: logical.0.ceil() as u32,
            height: logical.1.ceil() as u32,
        };
        let bounds = edge_rect(metrics.work, size, metrics.scale, platform_edge(edge));
        if !self.visibility.is_mapped() {
            // Hidden: the next open places it anyway; just keep Slint's size in step.
            ui.window()
                .set_size(slint::LogicalSize::new(logical.0, logical.1));
            return;
        }
        let pos = ui.window().position();
        let current = ui.window().size();
        if pos.x == bounds.x
            && pos.y == bounds.y
            && current.width == bounds.width
            && current.height == bounds.height
        {
            return;
        }
        self.surface.set_bounds(bounds);
        // Opening a preview raises the shelf like any open does.
        self.surface.raise();
        self.publish_notch_size();
        ui.window().request_redraw();
    }

    /// Grow the layered HWND immediately when the target canvas expands (e.g. Stack -> Normal or
    /// vertical stack growing); shrinks wait for `NotchMotion::on_settled` so the spring never clips.
    fn fit_canvas_if_growing(&self) {
        if !self.visibility.is_mapped() {
            return;
        }
        let ui = self.ui();
        let (Some(metrics), Some(edge)) = (self.placed_metrics.get(), self.placed_edge.get()) else {
            return;
        };
        let size = Size {
            width: ui.get_shelf_canvas_width().ceil() as u32,
            height: ui.get_shelf_canvas_height().ceil() as u32,
        };
        let bounds = edge_rect(metrics.work, size, metrics.scale, platform_edge(edge));
        let current = ui.window().size();
        if bounds.width > current.width || bounds.height > current.height {
            self.fit_canvas();
        }
    }

    /// Transition an already-open normal Shelf in place into the compact non-activating Stack
    /// Shelf (search & tab rows hidden, showing only the queued cards in order).
    fn transition_to_stack(&self) {
        self.arrival_idle.set(None);
        self.auth_grace_until.set(None);
        self.outside_press.set(false);
        self.drag_over_open.set(false);
        self.ui().set_keyboard_active(false);
        self.ui().set_os_pick_modifier_held(false);
        self.pick_keys.set(PickKeySample::default());
        self.set_mode(ShelfMode::Stack);
        HOVER_STATE.set_open(true, false);
        HOVER_STATE.set_engaged(true);
        self.publish_notch_size();
        self.ui().window().request_redraw();
    }

    fn apply_shelf_appearance(
        &self,
        size: CardSize,
        style: ShelfStyle,
        appearance: ShelfAppearance,
        shelf_breadth: u8,
        text_size_delta: i16,
        text_weight: u16,
        card_tone: u8,
        shelf_bg_tone: u8,
    ) {
        let theme = resolve_theme(appearance, cloudwind_platform::system_prefers_light());
        let theme_changed = self.controller.theme() != theme;
        if theme_changed {
            self.controller.set_theme(theme);
        }
        let typo_changed = self
            .controller
            .set_card_typography(text_size_delta, text_weight);
        let tone_changed = self.controller.set_card_tone(card_tone);
        let bg_tone_changed = self.controller.set_shelf_bg_tone(shelf_bg_tone);
        let floating = style == ShelfStyle::Floating;
        let layout_changed = self.controller.card_size() != size
            || self.controller.shelf_breadth() != shelf_breadth
            || self.controller.shelf_floating() != floating;
        if !layout_changed {
            if (theme_changed || typo_changed || tone_changed || bg_tone_changed)
                && self.visibility.is_mapped()
            {
                self.ui().window().request_redraw();
            }
            return;
        }
        if self.visibility.is_mapped() && !self.visibility.is_open() {
            return;
        }
        let ui = self.ui();
        // Capture the old canvas centre before resizing so a widening right/bottom shelf stays
        // anchored on the monitor it is showing on.
        let old_anchor = if self.visibility.is_open() {
            let pos = ui.window().position();
            let old_size = ui.window().size();
            Some(Point {
                x: pos.x + (old_size.width / 2) as i32,
                y: pos.y + (old_size.height / 2) as i32,
            })
        } else {
            None
        };
        self.controller
            .set_shelf_style(floating, default_edge_gap_logical());
        self.controller.set_shelf_breadth(shelf_breadth);
        self.controller.set_card_size(size);
        if let Some(anchor) = old_anchor {
            if let Err(error) = self.place(MonitorChoice::ContainingPoint(anchor)) {
                with_host(|host| {
                    host.runtime
                        .record_error(format!("Shelf could not resize: {error:#}"))
                });
            }
            self.publish_notch_size();
            ui.window().request_redraw();
        } else {
            ui.window().set_size(slint::LogicalSize::new(
                ui.get_shelf_canvas_width(),
                ui.get_shelf_canvas_height(),
            ));
        }
    }

    fn animate_arrival(&self, id: ItemId) {
        let ui = self.ui();
        ui.set_show_about(false);
        ui.set_category_menu_open(false);
        ui.set_pill_menu_open(false);
        ui.set_arriving_item(id.0.as_str().into());
        ui.set_arrival_pending(true);
        self.controller.select_tab("quick-send");
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(45), move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_arriving_item() == id.0.as_str() {
                    ui.set_arrival_pending(false);
                }
            }
        });
    }

    fn hide(&self) {
        if !self.visibility.begin_hide() {
            return;
        }
        cloudwind_platform::input_trace::mark("hide-start", self.hwnd() as usize);
        let has_preview = self.controller.begin_hide();
        HOVER_STATE.set_open(false, false);
        self.input_timer.stop();
        self.search_hotkey.borrow_mut().take();
        self.arrival_idle.set(None);
        self.auth_grace_until.set(None);
        self.paste_in_flight.set(0);
        self.clear_drop_hover();
        self.drag_over_open.set(false);
        self.ui().set_keyboard_active(false);
        self.ui().set_os_pick_modifier_held(false);
        self.pick_keys.set(PickKeySample::default());
        self.ui().set_arrival_pending(false);
        self.ui().set_arriving_item("".into());
        self.ui().set_category_menu_open(false);
        self.ui().set_pill_menu_open(false);
        self.ui().set_adding_category(false);
        self.ui().set_new_category_name("".into());
        self.ui().set_show_about(false);
        self.motion.close_with_preview(has_preview);
    }

    fn finish_hide(&self) {
        if !self.visibility.unmap() {
            return;
        }
        if let Err(error) = self.ui().hide() {
            with_host(|host| {
                host.runtime
                    .record_error(format!("Shelf could not hide: {error:#}"))
            });
        }
        perf_probe::event("hidden", 0);
        finish_hide(&self.controller, &*self.api, || self.surface.release_buffer(), || {
            // Closed shelf: drop the open-shelf device subscriptions so `shelf-runtime`
            // stops its 500 ms phone poll.
            self.api.prune_device_subscribers();
            with_host(Host::refresh_inputs);
        });
        with_host(|host| host.runtime.set_shelf_open(false));
        // Collect mode: the stack panel comes back down.
        queue(|_| super::paste_stack_host::shelf_closed());
    }

    fn activate(&self) {
        if !self.visibility.is_open() {
            return;
        }
        self.surface.raise();
        let current = foreground();
        if current != self.hwnd()
            && !activate_foreground(self.hwnd(), current, HOVER_STATE.read().opened_by_hover)
        {
            return;
        }
        self.arrival_idle.set(None);
        self.auth_grace_until.set(None);
        self.ui().set_keyboard_active(true);
        HOVER_STATE.set_engaged(self.is_engaged());
    }

    fn activate_from_stack(&self) {
        if !self.visibility.is_open() {
            return;
        }
        self.surface.raise();
        let current = foreground();
        if current != self.hwnd() {
            let _ = activate_foreground(self.hwnd(), current, true);
        }
        self.arrival_idle.set(None);
        self.auth_grace_until.set(None);
        let focused = foreground() == self.hwnd();
        self.ui().set_keyboard_active(focused);
        self.ui().invoke_focus_cards();
        HOVER_STATE.set_engaged(self.is_engaged());
    }

    fn reclaim_focus_after_auth(&self) {
        if !self.visibility.is_open() {
            return;
        }
        self.surface.raise();
        let current = foreground();
        if current != self.hwnd() {
            let _ = activate_foreground(self.hwnd(), current, true);
        }
        self.arrival_idle.set(None);
        // Preserve `auth_grace_until` across Windows Hello teardown and only mark keyboard focus
        // active when this HWND actually holds foreground, so transient focus loss never hides
        // the shelf and ends the 60-second secret session.
        let focused = foreground() == self.hwnd();
        self.ui().set_keyboard_active(focused);
        self.ui().invoke_focus_cards();
        HOVER_STATE.set_engaged(self.is_engaged());
    }

    fn reclaim_focus_after_paste(&self) {
        if !self.visibility.is_open() {
            return;
        }
        self.surface.raise();
        let current = foreground();
        if current != self.hwnd() {
            // Use the AttachThreadInput fallback so the shelf can reclaim focus from the app we
            // just pasted into after Alt+Enter.
            let _ = activate_foreground(self.hwnd(), current, true);
        }
        self.arrival_idle.set(None);
        let focused = foreground() == self.hwnd();
        if focused {
            self.auth_grace_until.set(None);
        } else {
            self.auth_grace_until
                .set(Some(Instant::now() + AUTH_FOCUS_GRACE));
        }
        self.ui().set_keyboard_active(focused);
        self.ui().invoke_focus_cards();
        HOVER_STATE.set_engaged(self.is_engaged());
    }

    fn is_engaged(&self) -> bool {
        let ui = self.ui();
        // Hover grants keyboard focus automatically. The pointer can still dismiss the shelf.
        // A Quick Send in flight does not hold the shelf open: it carries on after the shelf
        // closes and the "Sent to" notch reports the result.
        (ui.get_keyboard_active() && !HOVER_STATE.read().opened_by_hover)
            || ui.get_category_menu_open()
            || ui.get_pill_menu_open()
            || ui.get_adding_category()
            || ui.get_secret_auth_in_flight()
            || ui.get_show_about()
            || ui.get_preview().editing
            || ui.get_mode() == UiShelfMode::Drag
            || ui.get_mode() == UiShelfMode::Stack
            || ui.get_reorder_source() >= 0
            || self.controller.is_dragging()
            || self.outside_press.get()
            || self.drop_pending.get()
            || self.paste_in_flight.get() > 0
            || self.drag_position.get().is_some()
    }

    fn focus_search(&self) {
        self.activate();
        self.ui().invoke_focus_search();
    }

    fn set_mode(&self, mode: ShelfMode) {
        self.controller.set_mode(mode);
        self.update_search_hotkey();
    }

    fn update_search_hotkey(&self) {
        let mut hotkey = self.search_hotkey.borrow_mut();
        if !self.visibility.is_open() || self.ui().get_mode() != UiShelfMode::Normal {
            hotkey.take();
        } else if hotkey.is_none() {
            // WM_HOTKEY gives this thread foreground permission for the user's shortcut.
            *hotkey = register_global_hotkey(
                "Ctrl+F",
                Box::new(|| {
                    queue(|_| {
                        with_window(|window| {
                            if window.visibility.is_open() && window.ui().get_mode() == UiShelfMode::Normal {
                                window.focus_search();
                            }
                        });
                    });
                }),
            )
            .ok();
        }
    }

    fn publish_notch_size(&self) {
        let ui = self.ui();
        let scale = ui.window().scale_factor();
        // The preview panel counts as part of the shelf for the hover keep-open bounds.
        HOVER_STATE.set_notch_size(Size {
            width: (ui.get_hover_width() * scale).round() as u32,
            height: (ui.get_hover_height() * scale).round() as u32,
        });
    }

    /// Sync Ctrl-held badge visibility from `GetAsyncKeyState` and, when the shelf does not have
    /// OS keyboard focus (e.g. during an OS drag or hover/tray open), dispatch Ctrl+1..9 card
    /// picks on rising digit edges. Returns `true` if a card pick was dispatched.
    fn sync_pick_keys(&self) -> bool {
        let sample = read_pick_keys();
        let previous = self.pick_keys.replace(sample);
        let ui = self.ui();
        if ui.get_os_pick_modifier_held() != sample.modifier {
            ui.set_os_pick_modifier_held(sample.modifier);
            if self.controller.is_dragging() {
                self.present_now();
            }
        }
        if self.controller.is_dragging()
            || ui.get_secret_auth_in_flight()
            || ui.get_mode() == UiShelfMode::Stack
        {
            return false;
        }
        if foreground() != self.hwnd() {
            if let Some(digit) = sample.newly_pressed_digit(previous) {
                ui.invoke_pick_visible_slot(i32::from(digit));
                return true;
            }
        }
        false
    }

    fn poll_input(&self) {
        self.publish_notch_size();
        HOVER_STATE.set_engaged(self.is_engaged());
        let input = Input::read();
        let previous = self.input.replace(input);
        if self.sync_pick_keys() {
            return;
        }
        if self.controller.is_dragging() {
            return;
        }
        // Suppress all focus-loss, outside-click, Escape, and arrival-idle dismissals while an
        // OS authentication dialog (Windows Hello / Windows Security) is active.
        if self.ui().get_secret_auth_in_flight() {
            self.outside_press.set(false);
            return;
        }
        let now = Instant::now();
        let in_auth_grace = self
            .auth_grace_until
            .get()
            .is_some_and(|until| now < until);
        if in_auth_grace {
            if input.mouse == 0 && foreground() != self.hwnd() {
                let current = foreground();
                let _ = activate_foreground(self.hwnd(), current, true);
                let focused = foreground() == self.hwnd();
                if self.ui().get_keyboard_active() != focused {
                    self.ui().set_keyboard_active(focused);
                    HOVER_STATE.set_engaged(self.is_engaged());
                }
            }
        } else if self.auth_grace_until.get().is_some() {
            self.auth_grace_until.set(None);
            // If Windows never returned foreground after an OS auth dialog or keep-open paste,
            // stay open in the non-focused topmost state (like tray/Browse open) rather than
            // treating the transient OS focus handoff as a deliberate Shelf dismissal.
            if foreground() != self.hwnd() && self.ui().get_keyboard_active() {
                self.ui().set_keyboard_active(false);
                HOVER_STATE.set_engaged(self.is_engaged());
            }
        }
        // Without focus the shelf only sees Esc through the async key state. With focus, the
        // Slint key handler closes menus/prompts/preview first and then requests close itself.
        let drag = self.ui().get_mode() == UiShelfMode::Drag;
        let stack = self.ui().get_mode() == UiShelfMode::Stack;
        // Type-filter mode is sticky, so Esc closes the shelf as usual and never leaves it.
        // Stack mode is non-activating: never hijack Escape meant for the user's active app.
        if !stack
            && input.escape
            && !previous.escape
            && (drag || !self.ui().get_keyboard_active() || foreground() != self.hwnd())
        {
            let ui = self.ui();
            let preview = ui.get_preview();
            match resolve_unfocused_escape(UnfocusedEscapeState {
                drag,
                preview_editing: preview.editing,
                show_about: ui.get_show_about(),
                pill_menu_open: ui.get_pill_menu_open(),
                category_menu_open: ui.get_category_menu_open(),
                adding_category: ui.get_adding_category(),
                preview_active: preview.active,
                selected_count: ui.get_selected_count(),
            }) {
                UnfocusedEscapeAction::CancelPreviewEdit => ui.invoke_request_preview_edit_cancel(),
                UnfocusedEscapeAction::CloseAbout => ui.set_show_about(false),
                UnfocusedEscapeAction::ClosePillMenu => ui.set_pill_menu_open(false),
                UnfocusedEscapeAction::CloseCategoryMenu => ui.set_category_menu_open(false),
                UnfocusedEscapeAction::CancelAddCategory => {
                    ui.set_adding_category(false);
                    ui.set_new_category_name("".into());
                }
                UnfocusedEscapeAction::ClosePreview => ui.invoke_preview_close(),
                UnfocusedEscapeAction::ClearSelection => ui.invoke_clear_selection_clicked(),
                UnfocusedEscapeAction::HideShelf => self.hide(),
            }
            return;
        }
        let keep_open = with_host(|host| host.keep_open.get()).unwrap_or(false);
        if should_hide_on_focus_loss(
            drag || stack || keep_open,
            self.paste_in_flight.get(),
            in_auth_grace,
            input.mouse,
            self.ui().get_keyboard_active(),
            foreground() == self.hwnd(),
        ) {
            self.hide();
            return;
        }
        let cursor = cursor_position();
        let inside = cursor.is_some_and(|point| unsafe { WindowFromPoint(point) } == self.hwnd());
        if !drag && !stack && !keep_open {
            // An outside press can start an OLE drag into the already open shelf.
            // Dismiss on release if no native drag has switched it into drop mode.
            if input.mouse & !previous.mouse != 0 && cursor.is_some() && !inside {
                self.outside_press.set(true);
            }
            if input.mouse == 0 && self.outside_press.replace(false) {
                self.hide();
                return;
            }
        }
        if !keep_open {
            if let Some(deadline) = self.arrival_idle.get() {
                if inside {
                    self.arrival_idle.set(Some(Instant::now() + ARRIVAL_IDLE));
                } else if !self.outside_press.get() && Instant::now() >= deadline {
                    self.hide();
                }
            }
        }
        if drag && !self.drop_pending.get() {
            // After a drop on Quick Send the drag view shows that send's progress. It stays
            // while the pointer rests on the shelf; moving away closes it like any drag, and the
            // send carries on in the background (the "Sent to" notch reports it).
            let showing_send = input.mouse == 0 && self.ui().get_send_status().active;
            let in_strip = cursor.is_some_and(|point| {
                with_host(|host| {
                    host.inputs.borrow().drag_zone_contains(Point {
                        x: point.x,
                        y: point.y,
                    })
                }) == Some(true)
            });
            if showing_send && inside {
                self.drag_exit.set(None);
            } else if input.mouse != 0 && (inside || in_strip) {
                self.drag_exit.set(None);
                if let Some(point) = self.drag_position.get() {
                    let pos = self.logical_point(point);
                    self.ui().invoke_scroll_drop_targets(pos.x, pos.y);
                    self.update_drop_hover(point);
                }
            } else if let Some(left) = self.drag_exit.get() {
                let grace = if input.mouse == 0 && !showing_send {
                    DROP_GRACE
                } else {
                    DRAG_EXIT_GRACE
                };
                if left.elapsed() >= grace {
                    if self.drag_over_open.replace(false) {
                        // The drag left (or ended outside) a shelf the user already had open:
                        // put the cards back rather than closing it.
                        self.drag_exit.set(None);
                        self.clear_drop_hover();
                        self.set_mode(ShelfMode::Normal);
                    } else {
                        self.hide();
                    }
                }
            } else {
                self.drag_exit.set(Some(Instant::now()));
            }
        }
    }

    fn begin_native_drag(&self) {
        if self.ui().get_mode() == UiShelfMode::Normal {
            self.drag_over_open.set(true);
            self.arrival_idle.set(None);
        self.auth_grace_until.set(None);
            self.ui().set_show_about(false);
            self.ui().set_category_menu_open(false);
            self.ui().set_pill_menu_open(false);
            self.set_mode(ShelfMode::Drag);
            HOVER_STATE.set_open(true, false);
            HOVER_STATE.set_engaged(true);
        }
        self.outside_press.set(false);
        self.drag_exit.set(None);
    }

    fn logical_point(&self, point: Point) -> LogicalPosition {
        let scale = self.ui().window().scale_factor();
        LogicalPosition::new(point.x as f32 / scale, point.y as f32 / scale)
    }

    fn update_drop_hover(&self, point: Point) {
        if self.ui().get_mode() != UiShelfMode::Drag {
            return;
        }
        if self.sync_pick_keys() {
            return;
        }
        self.drag_position.set(Some(point));
        let pos = self.logical_point(point);
        let target = self.controller.drop_target_at(pos.x, pos.y);
        let quick_send = target == "quick-send";
        let was_quick_send = self.ui().get_hovered_drop_target() == "quick-send";
        self.ui().set_hovered_drop_target(target.into());
        if quick_send {
            // OLE owns the native move stream. Let Slint hit-test the peer chips.
            self.ui()
                .window()
                .dispatch_event(WindowEvent::PointerMoved { position: pos });
        } else if was_quick_send {
            self.ui()
                .window()
                .dispatch_event(WindowEvent::PointerExited);
        }
    }

    /// Our own card drag is over the shelf: highlight the tab pill under the pointer. OLE runs
    /// its own message loop during the drag, so the shelf event loop does not render; present
    /// the frame directly when the highlight changes.
    fn card_drag_over(&self, point: Point) {
        let _ = self.sync_pick_keys();
        let pos = self.logical_point(point);
        if self.controller.card_drag_over(pos.x, pos.y) {
            self.present_now();
        }
    }

    fn card_drag_leave(&self) {
        if self.controller.card_drag_leave() {
            self.present_now();
        }
    }

    fn present_now(&self) {
        if self.visibility.is_open() {
            if let Err(error) = self.surface.present(self.ui().window()) {
                with_host(|host| {
                    host.runtime
                        .record_error(format!("Shelf rendering failed: {error:#}"))
                });
            }
        }
    }

    /// The dragged cards (one card or the multi-selection) and the target under `point` (a tab
    /// pill or the in-shelf Quick Send box), when one of our own cards is dropped
    /// (or hovering) over a target that accepts it.
    fn own_card_drop(&self, point: Point) -> Option<(Vec<ItemId>, String)> {
        let items = self.controller.dragged_items();
        if items.is_empty() {
            return None;
        }
        let pos = self.logical_point(point);
        let tab = self.controller.card_drop_tab_at(pos.x, pos.y)?;
        Some((items, tab))
    }

    fn clear_drop_hover(&self) {
        self.drag_position.set(None);
        self.ui().set_hovered_drop_target("".into());
        self.ui()
            .window()
            .dispatch_event(WindowEvent::PointerExited);
    }

    fn accept_drop(&self, incoming: IncomingDrag, point: Point) {
        self.update_drop_hover(point);
        let target = self.ui().get_hovered_drop_target();
        self.clear_drop_hover();
        if target.is_empty() || !self.visibility.is_open() || self.drop_pending.get() {
            return;
        }
        if target == "quick-send" {
            let Some(device) = self.controller.selected_device() else {
                self.show_drop_error("Add a device to send");
                return;
            };
            let alias = self.ui().get_selected_device_alias().to_string();
            let result = send_drop(&self.api, incoming, device);
            self.controller.track_send(alias, result);
            return;
        }
        let category = (target != "history").then(|| CategoryId(target.to_string()));
        let api = self.api.clone();
        self.drop_pending.set(true);
        if let Some(previous) = self.drop_worker.take() {
            let _ = previous.join();
        }
        match thread::Builder::new()
            .name("shelf-drop".into())
            .spawn(move || {
                let result = save_drop(&api, incoming, category.clone());
                queue(move |_| {
                    with_window(|window| {
                        window.drop_pending.set(false);
                        match result {
                            Ok(()) => {
                                window.set_mode(ShelfMode::Normal);
                                window.controller.select_tab(
                                    category.as_ref().map_or("history", CategoryId::as_str),
                                );
                                window.controller.show_toast("Saved to Shelf");
                            }
                            Err(err) => window.show_drop_error(format!("Drop failed: {err}")),
                        }
                    });
                });
            }) {
            Ok(worker) => self.drop_worker.set(Some(worker)),
            Err(err) => {
                self.drop_pending.set(false);
                self.show_drop_error(format!("Could not process the drop: {err}"));
            }
        }
    }

    fn show_drop_error(&self, message: impl Into<String>) {
        self.set_mode(ShelfMode::Normal);
        self.controller
            .show_toast_kind(cloudwind_shelf_ui::ToastKind::Error, message);
    }
}

fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UnfocusedEscapeState {
    drag: bool,
    preview_editing: bool,
    show_about: bool,
    pill_menu_open: bool,
    category_menu_open: bool,
    adding_category: bool,
    preview_active: bool,
    selected_count: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnfocusedEscapeAction {
    CancelPreviewEdit,
    CloseAbout,
    ClosePillMenu,
    CloseCategoryMenu,
    CancelAddCategory,
    ClosePreview,
    ClearSelection,
    HideShelf,
}

/// Mirror `app.slint`'s Escape priority when the shelf does not hold OS keyboard focus so pressing
/// Escape closes only an open preview/menu instead of dismissing the entire shelf.
fn resolve_unfocused_escape(state: UnfocusedEscapeState) -> UnfocusedEscapeAction {
    if state.preview_editing {
        UnfocusedEscapeAction::CancelPreviewEdit
    } else if state.show_about {
        UnfocusedEscapeAction::CloseAbout
    } else if state.pill_menu_open {
        UnfocusedEscapeAction::ClosePillMenu
    } else if state.category_menu_open {
        UnfocusedEscapeAction::CloseCategoryMenu
    } else if state.adding_category {
        UnfocusedEscapeAction::CancelAddCategory
    } else if state.preview_active {
        UnfocusedEscapeAction::ClosePreview
    } else if !state.drag && state.selected_count > 1 {
        UnfocusedEscapeAction::ClearSelection
    } else {
        UnfocusedEscapeAction::HideShelf
    }
}

fn should_hide_on_focus_loss(
    drag: bool,
    paste_in_flight: u32,
    in_auth_grace: bool,
    mouse_buttons: u8,
    keyboard_active: bool,
    is_foreground: bool,
) -> bool {
    !drag
        && paste_in_flight == 0
        && !in_auth_grace
        && mouse_buttons == 0
        && keyboard_active
        && !is_foreground
}

fn can_retry_hover_activation(hover: bool, previous: HWND, current: HWND) -> bool {
    hover && !previous.is_null() && previous == current
}

fn activate_foreground(shelf: HWND, previous: HWND, hover: bool) -> bool {
    unsafe {
        if SetForegroundWindow(shelf) != 0 {
            return true;
        }
        if !can_retry_hover_activation(hover, previous, foreground()) {
            return false;
        }
        // Unlike WM_HOTKEY, a hover notification doesn't grant foreground permission.
        // Share the foreground input queue for the request, then detach immediately.
        let current_thread = GetCurrentThreadId();
        let foreground_thread = GetWindowThreadProcessId(previous, ptr::null_mut());
        if foreground_thread == 0
            || foreground_thread == current_thread
            || AttachThreadInput(current_thread, foreground_thread, 1) == 0
        {
            return false;
        }
        let activated = SetForegroundWindow(shelf) != 0;
        AttachThreadInput(current_thread, foreground_thread, 0);
        activated
    }
}

fn cursor_position() -> Option<POINT> {
    let mut point = POINT::default();
    (unsafe { GetCursorPos(&mut point) } != 0).then_some(point)
}

#[derive(Clone, Copy, Default)]
struct Input {
    escape: bool,
    mouse: u8,
}

impl Input {
    fn read() -> Self {
        let pressed = |key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 };
        Self {
            escape: pressed(VK_ESCAPE),
            mouse: u8::from(pressed(VK_LBUTTON))
                | (u8::from(pressed(VK_RBUTTON)) << 1)
                | (u8::from(pressed(VK_MBUTTON)) << 2),
        }
    }
}

fn read_pick_keys() -> PickKeySample {
    let pressed = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) < 0 };
    let ctrl = pressed(VK_CONTROL) && !pressed(VK_MENU) && !pressed(VK_LWIN) && !pressed(VK_RWIN);
    let mut digits = 0u16;
    for i in 0..9u16 {
        if pressed(0x31 + i) || pressed(VK_NUMPAD1 + i) {
            digits |= 1 << i;
        }
    }
    PickKeySample {
        modifier: ctrl,
        digits,
    }
}

struct NativeDropTarget;

impl DropSink for NativeDropTarget {
    fn on_enter(&self, incoming: IncomingDrag) {
        if std::env::var_os("CLOUDWIND_SHELF_DRAG_TRACE").is_some() {
            eprintln!("Shelf OLE notch entry: {:?}", incoming.formats);
        }
        with_window(|window| {
            if window.visibility.is_open() && !window.controller.is_dragging() {
                window.begin_native_drag();
            }
        });
    }

    fn on_over(&self, point: Point) {
        with_window(|window| {
            if window.controller.is_dragging() {
                window.card_drag_over(point);
            } else {
                window.update_drop_hover(point);
            }
        });
    }

    fn on_leave(&self) {
        with_window(|window| {
            if window.controller.is_dragging() {
                window.card_drag_leave();
            } else if window.ui().get_mode() == UiShelfMode::Drag {
                window.clear_drop_hover();
            }
        });
    }

    fn on_drop(&self, incoming: IncomingDrag, point: Point) {
        // Finish OLE dispatch before starting work or changing the window layout.
        if let Some((items, tab)) = with_window(|window| window.own_card_drop(point)).flatten() {
            // Our own cards, dropped on a tab pill or the Quick Send box. Runs after DoDragDrop
            // returns.
            queue(move |_| {
                with_window(|window| window.controller.drop_cards_on_target(&items, &tab));
            });
        } else if !incoming.is_empty()
            && with_window(|window| window.controller.is_dragging()) == Some(false)
        {
            queue(move |_| {
                with_window(|window| window.accept_drop(incoming, point));
            });
        }
    }

    fn accepts_drop_at(&self, point: Point) -> bool {
        with_window(|window| {
            if window.controller.is_dragging() {
                return window.visibility.is_open() && window.own_card_drop(point).is_some();
            }
            let pos = window.logical_point(point);
            window.visibility.is_open()
                && !window.drop_pending.get()
                && !window.controller.drop_target_at(pos.x, pos.y).is_empty()
        }) == Some(true)
    }
}

fn save_drop(
    api: &AgentShelfApi,
    mut incoming: IncomingDrag,
    category: Option<CategoryId>,
) -> Result<()> {
    let source = incoming.take_source_app();
    api.save_drop(&drop_input(incoming, source), category)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_activation_retry_requires_the_same_foreground_window() {
        let (mut previous_token, mut other_token) = (0u8, 0u8);
        let previous = ptr::from_mut(&mut previous_token).cast();
        let other = ptr::from_mut(&mut other_token).cast();
        assert!(can_retry_hover_activation(true, previous, previous));
        assert!(!can_retry_hover_activation(true, previous, other));
        assert!(!can_retry_hover_activation(false, previous, previous));
        assert!(!can_retry_hover_activation(true, ptr::null_mut(), ptr::null_mut()));
    }

    #[test]
    fn transient_focus_loss_after_auth_does_not_dismiss_shelf() {
        // Inside the post-auth grace window, focus owned by Windows Hello / another app never hides.
        assert!(!should_hide_on_focus_loss(false, 0, true, 0, true, false));
        // If focus was never reclaimed after grace ends, keyboard_active is cleared to false so
        // the shelf stays open on top (matching tray/Browse open).
        assert!(!should_hide_on_focus_loss(false, 0, false, 0, false, false));
        // Once keyboard focus WAS genuinely held and later lost outside grace, blur hides normally.
        assert!(should_hide_on_focus_loss(false, 0, false, 0, true, false));
        // While focused or during a keep-open paste, blur never hides.
        assert!(!should_hide_on_focus_loss(false, 0, false, 0, true, true));
        assert!(!should_hide_on_focus_loss(false, 1, false, 0, true, false));
    }

    #[test]
    fn unfocused_escape_closes_preview_before_hiding_shelf() {
        assert_eq!(
            resolve_unfocused_escape(UnfocusedEscapeState {
                preview_active: true,
                selected_count: 1,
                ..Default::default()
            }),
            UnfocusedEscapeAction::ClosePreview
        );
        assert_eq!(
            resolve_unfocused_escape(UnfocusedEscapeState {
                preview_editing: true,
                preview_active: true,
                ..Default::default()
            }),
            UnfocusedEscapeAction::CancelPreviewEdit
        );
        assert_eq!(
            resolve_unfocused_escape(UnfocusedEscapeState {
                selected_count: 2,
                ..Default::default()
            }),
            UnfocusedEscapeAction::ClearSelection
        );
        assert_eq!(
            resolve_unfocused_escape(UnfocusedEscapeState {
                selected_count: 1,
                ..Default::default()
            }),
            UnfocusedEscapeAction::HideShelf
        );
    }
}
