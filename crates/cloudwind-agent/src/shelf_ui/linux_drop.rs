//! Drops into the Linux shelf, and cards of the shelf dropped on its own collections.

use cloudwind_platform::{register_drop_target, DropGuard, DropSink, Point};
use cloudwind_shelf_ui::slint::{platform::WindowEvent as UiEvent, LogicalPosition};

use super::*;

/// A drag from the screen edge opened the shelf but never arrived over it.
const ARRIVAL_TIME: Duration = Duration::from_millis(2500);
/// A drag that leaves may come straight back.
const LEAVE_GRACE: Duration = Duration::from_millis(250);
/// How soon after a press in another app its drag begins, or the press was just a click.
const DRAG_START_TIME: Duration = Duration::from_millis(350);
/// Time to come back for another card after one was dragged to another app.
const NEXT_CARD_TIME: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct DropState {
    guard: RefCell<Option<DropGuard>>,
    /// Where the other app's drag is, in logical pixels.
    at: Cell<Option<LogicalPosition>>,
    saving: Cell<bool>,
    ticks: Cell<u32>,
    /// The keyboard went to another app: for a click there, or for a drag to the shelf.
    press: RefCell<Option<linux::DragWatch>>,
    press_timer: Timer,
    /// The shelf was open before the drag began.
    was_open: Cell<bool>,
    /// A card of ours is being dragged.
    own_drag: Cell<bool>,
    left_timer: Timer,
}

impl Host {
    /// Take drops with the shelf's window, which exists only while the shelf is open.
    pub(super) fn register_drops(&self, ui: &ShelfWindow) {
        let handle = ui.window().window_handle();
        linux::attach_display(&handle);
        let guard = ShelfWindowHandle::from_window(&handle)
            .map_err(anyhow::Error::from)
            .and_then(|handle| Ok(register_drop_target(&handle, Arc::new(ShelfDrops))?));
        match guard {
            Ok(guard) => *self.drops.guard.borrow_mut() = Some(guard),
            Err(error) => self.report(Err(error.context("Dropping things on the shelf"))),
        }
    }

    pub(super) fn end_drops(&self) {
        self.drops.guard.borrow_mut().take();
        self.drops.at.set(None);
        self.drops.saving.set(false);
        self.drops.own_drag.set(false);
        self.drops.left_timer.stop();
        self.keyboard_is_back();
    }

    /// The app that got a card may have taken the keyboard with it (KDE). A click elsewhere is
    /// then not heard on a Wayland desktop, and the shelf would stay open.
    fn close_when_left(&self, time: Duration) {
        self.drops.left_timer.start(TimerMode::SingleShot, time, || {
            with_host(|host| {
                if !host.visibility.is_open() || host.has_keyboard() && !host.hover_open.get() {
                    return;
                }
                let over_shelf = linux::sample_pointer().is_ok_and(|sample| {
                    host.bounds.get().is_some_and(|bounds| bounds.contains(sample.point))
                });
                if over_shelf || !host.can_dismiss() {
                    host.close_when_left(Duration::from_secs(1));
                } else {
                    host.report(host.hide());
                }
            });
        });
    }

    pub(super) fn keyboard_is_back(&self) {
        self.drops.press_timer.stop();
        self.drops.press.borrow_mut().take();
    }

    /// X11 tells when a press in another app ends: the shelf closes then, or stays for a drag.
    /// On a Wayland desktop only the lost keyboard tells of the press, so see whether a drag
    /// follows it.
    pub(super) fn close_unless_dragging(&self) {
        *self.drops.press.borrow_mut() = linux::DragWatch::new().ok();
        self.drops.press_timer.start(TimerMode::SingleShot, DRAG_START_TIME, || {
            with_host(|host| {
                let watch = host.drops.press.borrow_mut().take();
                if !host.can_dismiss() {
                    // The drag is here already, or something else keeps the shelf open.
                    return;
                }
                if watch.is_some_and(|watch| watch.started()) {
                    host.wait_for_drag(true);
                } else {
                    host.report(host.hide());
                }
            });
        });
    }

    /// A drag from another app came over a strip at the edge.
    pub(super) fn drag_at_edge(&self) {
        if self.runtime.with_shelf_settings(|settings| settings.hot_zone_enabled) {
            self.hover.borrow_mut().reset();
            self.hover_timer.stop();
            self.report(self.open_for_drag());
        }
    }

    /// A drag from another app reached the closed shelf's edge.
    pub(super) fn open_for_drag(&self) -> Result<()> {
        if self.visibility.is_open() {
            return Ok(());
        }
        self.show(ShowReason::Hotkey)?;
        if self.visibility.is_open() {
            self.wait_for_drag(false);
        }
        Ok(())
    }

    /// Show where to drop, and close again if the drag does not come.
    fn wait_for_drag(&self, was_open: bool) {
        self.drops.was_open.set(was_open);
        self.opened_for_drag.set(true);
        self.set_drop_mode(true);
        self.close_drag_after(ARRIVAL_TIME);
    }

    /// The drag left the shelf (or ended elsewhere): close a shelf that only opened for it, give
    /// one that was open its cards back.
    pub(super) fn schedule_drag_close(&self) {
        if !self.drag_close_timer.running() {
            self.close_drag_after(LEAVE_GRACE);
        }
    }

    fn close_drag_after(&self, time: Duration) {
        self.drag_close_timer.start(TimerMode::SingleShot, time, || {
            with_host(|host| {
                if linux::drop_pending() || host.drops.saving.get() {
                    host.close_drag_after(LEAVE_GRACE);
                } else if host.opened_for_drag.get() {
                    host.report(host.hide());
                } else {
                    host.set_drop_mode(false);
                }
            });
        });
    }

    /// While the shelf is open: scroll the collections under a resting drag, and notice an app
    /// that vanished in the middle of one.
    pub(super) fn drag_tick(&self) {
        let own_drag = self.controller.borrow().as_ref().is_some_and(|c| c.is_dragging());
        if self.drops.own_drag.replace(own_drag) && !own_drag && linux::wayland_session() {
            // The next movement over the shelf says so again.
            linux::set_pointer_over_shelf(false);
            self.close_when_left(NEXT_CARD_TIME);
        }
        let Some(at) = self.drops.at.get() else {
            return;
        };
        if let Some(controller) = self.controller.borrow().clone() {
            controller.window().invoke_scroll_drop_targets(at.x, at.y);
            self.hover_drop(&controller, at);
        }
        let ticks = self.drops.ticks.get().wrapping_add(1);
        self.drops.ticks.set(ticks);
        if ticks % 32 == 0 {
            linux::forget_dead_drag();
        }
    }

    fn hover_drop(&self, controller: &ShelfController, at: LogicalPosition) {
        let ui = controller.window();
        if ui.get_mode() != UiShelfMode::Drag {
            return;
        }
        self.drops.at.set(Some(at));
        let target = controller.drop_target_at(at.x, at.y);
        let was = ui.get_hovered_drop_target();
        if target == "quick-send" {
            // The drag has the pointer: let Slint find the device under it.
            ui.window().dispatch_event(UiEvent::PointerMoved { position: at });
        } else if was == "quick-send" {
            ui.window().dispatch_event(UiEvent::PointerExited);
        }
        if was != target.as_str() {
            ui.set_hovered_drop_target(target.into());
        }
    }

    fn end_hover(&self, controller: &ShelfController) {
        if self.drops.at.take().is_some() {
            let ui = controller.window();
            ui.set_hovered_drop_target("".into());
            ui.window().dispatch_event(UiEvent::PointerExited);
        }
    }

    fn logical(&self, controller: &ShelfController, point: Point) -> LogicalPosition {
        // Wayland reports logical positions, X11 pixels.
        let scale = if linux::wayland_windows() {
            1.0
        } else {
            controller.window().window().scale_factor()
        };
        LogicalPosition::new(point.x as f32 / scale, point.y as f32 / scale)
    }

    fn accept_drop(&self, incoming: IncomingDrag, at: LogicalPosition) {
        let Some(controller) = self.controller.borrow().clone() else {
            return;
        };
        self.hover_drop(&controller, at);
        let target = controller.window().get_hovered_drop_target().to_string();
        self.end_hover(&controller);
        self.drag_close_timer.stop();
        if self.opened_for_drag.replace(false) {
            // Like a shelf opened by resting at the edge: it closes when the pointer has left.
            self.hover_open.set(!self.drops.was_open.get());
        }
        if linux::wayland_session() && !linux::wayland_windows() {
            // The other app has the keyboard. Only when the shelf loses it do we hear of a click
            // elsewhere, which closes the shelf.
            self.report(self.focus(false));
        }
        if target.is_empty() {
            self.set_drop_mode(false);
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
            self.set_drop_mode(false);
            return;
        }
        self.drops.saving.set(true);
        let api = self.api.clone();
        let saving = std::thread::Builder::new()
            .name("shelf-drop".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let category = (target != "history").then(|| CategoryId(target.clone()));
                let result = api.save_drop(&drop_input(incoming, None), category);
                let _ = slint::invoke_from_event_loop(move || {
                    with_host(|host| {
                        host.drops.saving.set(false);
                        host.set_drop_mode(false);
                        let Some(controller) = host.controller.borrow().clone() else {
                            return;
                        };
                        match result {
                            Ok(_) => {
                                controller.select_tab(&target);
                                controller.show_toast("Saved to Shelf");
                            }
                            Err(error) => controller.show_toast_kind(
                                cloudwind_shelf_ui::ToastKind::Error,
                                error.user_message(),
                            ),
                        }
                    });
                });
            });
        if saving.is_err() {
            self.drops.saving.set(false);
            self.set_drop_mode(false);
        }
        self.report(saving.map(|_| ()).map_err(Into::into));
    }
}

struct ShelfDrops;

fn with_shelf<T>(use_it: impl FnOnce(&Host, &ShelfController) -> T) -> Option<T> {
    let host = HOST.with_borrow(Clone::clone)?;
    let controller = host.controller.borrow().clone()?;
    host.visibility.is_open().then(|| use_it(&host, &controller))
}

/// Our own dragged cards and the collection or Quick Send box under them.
fn own_cards(point: Point) -> Option<(Vec<ItemId>, String)> {
    with_shelf(|host, controller| {
        let items = controller.dragged_items();
        let at = host.logical(controller, point);
        let target = controller.card_drop_tab_at(at.x, at.y)?;
        (!items.is_empty()).then_some((items, target))
    })
    .flatten()
}

impl DropSink for ShelfDrops {
    fn on_enter(&self, _: IncomingDrag) {
        with_shelf(|host, controller| {
            host.sync_pick_keys();
            if !controller.is_dragging() {
                host.drag_close_timer.stop();
                if controller.window().get_mode() == UiShelfMode::Normal {
                    host.arrival_timer.stop();
                    host.set_drop_mode(true);
                }
            }
        });
    }

    fn on_over(&self, point: Point) {
        with_shelf(|host, controller| {
            let at = host.logical(controller, point);
            if controller.is_dragging() {
                controller.card_drag_over(at.x, at.y);
            } else {
                host.drag_close_timer.stop();
                host.hover_drop(controller, at);
            }
        });
    }

    fn on_leave(&self) {
        with_shelf(|host, controller| {
            if controller.is_dragging() {
                controller.card_drag_leave();
            } else {
                host.end_hover(controller);
                if controller.window().get_mode() == UiShelfMode::Drag {
                    host.schedule_drag_close();
                }
            }
        });
    }

    fn on_drop(&self, incoming: IncomingDrag, point: Point) {
        if let Some((items, target)) = own_cards(point) {
            let _ = slint::invoke_from_event_loop(move || {
                with_shelf(|_, controller| controller.drop_cards_on_target(&items, &target));
            });
            return;
        }
        with_shelf(|host, controller| {
            if !incoming.is_empty() && !controller.is_dragging() {
                host.accept_drop(incoming, host.logical(controller, point));
            }
        });
    }

    fn accepts_drop_at(&self, point: Point) -> bool {
        if with_shelf(|_, controller| controller.is_dragging()) == Some(true) {
            return own_cards(point).is_some();
        }
        with_shelf(|host, controller| {
            let at = host.logical(controller, point);
            !host.drops.saving.get()
                && !linux::drop_pending()
                && !controller.drop_target_at(at.x, at.y).is_empty()
        }) == Some(true)
    }
}
