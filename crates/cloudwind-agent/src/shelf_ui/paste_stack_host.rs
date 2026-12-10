//! Shared UI-thread coordinator for Paste Stack collect mode on Windows, macOS and Linux.
//!
//! Modelled on the Paste app: the Paste Stack shortcut (or Alt+S / "Create stack" on a shelf
//! selection) turns collect mode on. While it is on:
//! - every clipboard copy the existing watcher saves is appended to the stack
//!   ([`crate::shelf_services::set_stack_collector`]);
//! - every `Ctrl+V` / `Cmd+V` in any app pastes the front item (first copied, first pasted) and
//!   removes it; the next item is put on the clipboard right away;
//! - the live Shelf transitions into compact Stack mode (same `ShelfCard` visuals, metrics, and
//!   theme, with the search and tab rows hidden) without taking focus; pasting the last item, its
//!   Pause/Clear buttons, or the shortcut again ends the mode.
//!
//! **Memory-first discipline:** nothing here runs while collect mode is off. The OS
//! [`PasteWatchGuard`] and the capture listener exist only for the session and are dropped the
//! moment it ends. The stack itself is one small queue of item ids shared with the shelf.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use cloudwind_platform::{
    selection::clipboard_sequence, watch_paste_advance, PasteWatchEvent, PasteWatchGuard,
    PASTE_WATCH_ANY_APP,
};
use cloudwind_shelf_core::{CollectPaste, ItemId, PasteStack, ShelfApi};
use cloudwind_shelf_ui::slint::{self, Timer};

use crate::shelf_api::AgentShelfApi;

/// Lets the target app finish reading the clipboard before the next item replaces it.
const PASTE_ADVANCE_DELAY: Duration = Duration::from_millis(120);

/// Status passed from `paste_stack_host` to the live compact Stack Shelf (the queue items
/// themselves are always read directly from the single shared [`PasteStack`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StackShelfStatus {
    pub(super) can_advance: bool,
    pub(super) note: String,
}

/// What the native host provides (installed once with the desktop shelf, UI thread).
pub(super) struct Hooks {
    pub(super) api: Arc<AgentShelfApi>,
    /// Refresh the shelf's stack pill, card badges, and live stack card row.
    pub(super) sync_shelf: Box<dyn Fn()>,
    /// Show or update (`Some`) or close (`None`) the live compact Stack Shelf (non-activating).
    /// Hosts keep a normal/drag Shelf intact while open and bring the Stack Shelf back when
    /// the normal Shelf closes (`shelf_closed`).
    pub(super) show_stack_shelf: Box<dyn Fn(Option<StackShelfStatus>)>,
    /// Notify the live Stack Shelf that `popped` left the front of the queue on a confirmed paste
    /// so its card visibly exits one at a time. When `finished` is true (last item), the host
    /// closes the Stack Shelf once the exit animation finishes.
    pub(super) on_item_pasted: Box<dyn Fn(ItemId, bool)>,
    /// Whether the normal/drag shelf is open: a paste there (e.g. into search) is not a stack
    /// paste. Returns `false` when the shelf is only showing the non-activating Stack view.
    pub(super) shelf_open: Box<dyn Fn() -> bool>,
}

struct Session {
    generation: u64,
    /// `None` where the OS does not let us see the paste key (Wayland, macOS without
    /// Accessibility): copies still collect, pastes do not advance.
    _guard: Option<PasteWatchGuard>,
    staged: Option<(ItemId, u32)>,
    /// Clipboard sequence of an out-of-turn double-click copy: the next paste delivers that
    /// item without popping the front, then automatically restages the front item.
    out_of_turn_sequence: Option<u32>,
    preparing_secret: Option<ItemId>,
    paste_pending: bool,
    latest_copy_sequence: u32,
    stage_failed: bool,
}

impl Session {
    fn begin_paste(&mut self, front: Option<&ItemId>, sequence: u32) -> bool {
        let ready = !self.paste_pending && self.staged.as_ref().is_some_and(|(id, staged)| {
            front == Some(id) && (*staged == 0 || *staged == sequence)
        });
        self.paste_pending |= ready;
        ready
    }
}

thread_local! {
    static STACK: Arc<Mutex<PasteStack>> = Arc::new(Mutex::new(PasteStack::new()));
    static HOOKS: RefCell<Option<Rc<Hooks>>> = const { RefCell::new(None) };
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// What the Paste Stack shortcut should do (see [`shortcut_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShortcutAction {
    /// The shelf selection was queued: arm like Alt+S (hide, refocus, start collecting).
    ArmSelection,
    /// Start collect mode (hiding the shelf first if it is open).
    Start,
    /// Collect mode is on: end it, keeping what is queued.
    Stop,
}

/// Decide what the Paste Stack shortcut does. `queue_selection` queues the open shelf's
/// selection and returns how many cards it added (only called while the shelf is open).
pub(super) fn shortcut_action(
    shelf_open: bool,
    collecting: bool,
    queue_selection: impl FnOnce() -> usize,
) -> ShortcutAction {
    if shelf_open && queue_selection() > 0 {
        ShortcutAction::ArmSelection
    } else if collecting {
        ShortcutAction::Stop
    } else {
        ShortcutAction::Start
    }
}

fn stack() -> Arc<Mutex<PasteStack>> {
    STACK.with(Arc::clone)
}

fn hooks() -> Option<Rc<Hooks>> {
    HOOKS.with_borrow(Clone::clone)
}

fn lock(stack: &Mutex<PasteStack>) -> std::sync::MutexGuard<'_, PasteStack> {
    stack.lock().unwrap_or_else(|e| e.into_inner())
}

/// The session's one Paste Stack: the shelf controller uses it too, so the pill and the panel
/// always agree and the stack outlives the shelf window.
pub(super) fn shared_stack() -> Arc<Mutex<PasteStack>> {
    stack()
}

pub(super) fn install(hooks: Hooks) {
    HOOKS.with_borrow_mut(|slot| *slot = Some(Rc::new(hooks)));
}

/// The desktop shelf is going away: end collect mode and drop the hooks.
pub(super) fn uninstall() {
    end_session();
    lock(&stack()).stop_collecting();
    HOOKS.with_borrow_mut(Option::take);
}

pub(super) fn is_collecting() -> bool {
    lock(&stack()).is_collecting()
}

/// Turn collect mode on (or refresh it): put the front item on the clipboard, watch pastes in
/// every app, collect copies and show the panel. Call after the shelf has been hidden.
pub(super) fn start() {
    let Some(hooks) = hooks() else { return };
    end_session();
    let front = lock(&stack()).start_collecting();
    let generation = next_generation();
    let guard = watch_paste_advance(
        PASTE_WATCH_ANY_APP.to_owned(),
        Arc::new(move |event| {
            let sequence = clipboard_sequence() as u32;
            let _ = slint::invoke_from_event_loop(move || on_paste_event(generation, event, sequence));
        }),
    )
    .ok();
    SESSION.with_borrow_mut(|slot| {
        *slot = Some(Session {
            generation,
            _guard: guard,
            staged: None,
            out_of_turn_sequence: None,
            preparing_secret: None,
            paste_pending: false,
            latest_copy_sequence: 0,
            stage_failed: false,
        })
    });
    crate::shelf_services::set_stack_collector(Some(Arc::new(move |sequence, ids| {
        let _ = slint::invoke_from_event_loop(move || on_copied(generation, sequence, ids));
    })));
    if let Some(id) = front {
        stage(&hooks, generation, id);
    }
    refresh(&hooks);
}

/// End collect mode and clear the stack (pure Paste model: closing the stack clears it).
pub(super) fn stop() {
    clear();
}

/// Empty the stack and end collect mode (the stack bar's x, Esc, or shortcut again).
pub(super) fn clear() {
    lock(&stack()).clear();
    end_session();
    if let Some(hooks) = hooks() {
        (hooks.show_stack_shelf)(None);
        (hooks.sync_shelf)();
    }
}

/// Re-stage the current front item after an in-stack mutation (remove card, reorder, reverse,
/// or plain-text toggle).
pub(super) fn restage_front() {
    let Some(hooks) = hooks() else { return };
    if !is_collecting() {
        return;
    }
    let front = lock(&stack()).front().cloned();
    let generation = SESSION.with_borrow_mut(|slot| {
        let session = slot.as_mut()?;
        session.out_of_turn_sequence = None;
        if front.is_none() {
            session.staged = None;
            session.preparing_secret = None;
            session.stage_failed = false;
            return None;
        }
        Some(session.generation)
    });
    if let (Some(generation), Some(id)) = (generation, front) {
        stage(&hooks, generation, id);
    }
    refresh(&hooks);
}

/// Remember an out-of-turn double-click copy inside the live Stack view so the next Ctrl+V
/// pastes that item without popping the front, and then automatically restages the front.
pub(super) fn on_out_of_turn_copy() {
    let seq = clipboard_sequence() as u32;
    SESSION.with_borrow_mut(|slot| {
        if let Some(session) = slot.as_mut() {
            session.out_of_turn_sequence = Some(seq);
        }
    });
}

/// The normal shelf closed: bring the live Stack Shelf back while collecting.
pub(super) fn shelf_closed() {
    if let Some(hooks) = hooks() {
        if is_collecting() {
            let front = lock(&stack()).front().cloned();
            let restage = SESSION.with_borrow(|slot| {
                let session = slot.as_ref()?;
                let id = front?;
                (!session.paste_pending
                    && session.staged.as_ref().is_none_or(|(staged, _)| *staged != id))
                    .then_some((session.generation, id))
            });
            if let Some((generation, id)) = restage {
                stage(&hooks, generation, id);
            }
            (hooks.show_stack_shelf)(Some(status()));
        }
    }
}

fn next_generation() -> u64 {
    GENERATION.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    })
}

/// Drop the paste watcher and the capture listener (the stack keeps its state).
fn end_session() {
    next_generation();
    let had = SESSION.with_borrow_mut(Option::take).is_some();
    if had {
        crate::shelf_services::set_stack_collector(None);
    }
}

fn can_advance() -> bool {
    SESSION.with_borrow(|slot| slot.as_ref().is_some_and(|s| s._guard.is_some()))
}

fn status() -> StackShelfStatus {
    let can_advance = can_advance();
    let mut note = String::new();
    SESSION.with_borrow(|slot| {
        if let Some(session) = slot.as_ref() {
            if session.preparing_secret.is_some() {
                note = "Preparing a concealed secret…".to_owned();
            } else if session.stage_failed {
                note = "Couldn’t prepare the next item".to_owned();
            }
        }
    });
    if note.is_empty() && !can_advance {
        note = "Pasting won’t advance the stack on this system".to_owned();
    }
    StackShelfStatus { can_advance, note }
}

fn refresh(hooks: &Hooks) {
    (hooks.sync_shelf)();
    if is_collecting() {
        (hooks.show_stack_shelf)(Some(status()));
    } else {
        (hooks.show_stack_shelf)(None);
    }
}

/// Stage through the normal clipboard API. Secret verification can display an OS dialog, so
/// run it off the UI thread and write the result only while this item is still at the front.
fn stage(hooks: &Hooks, generation: u64, id: ItemId) {
    let item = hooks.api.store().get(&id);
    let secret = item.as_ref().filter(|it| it.secret_concealed).cloned();
    let Some(secret) = secret else {
        let plain = lock(&stack()).plain_text();
        let is_text = item
            .as_ref()
            .is_some_and(|it| matches!(it.kind, cloudwind_shelf_core::Kind::Text | cloudwind_shelf_core::Kind::Link));
        let written = if plain && is_text {
            hooks.api.copy_as_plain_text(&id).is_ok()
        } else {
            hooks.api.copy_to_clipboard(&id).is_ok()
        };
        mark_staged(generation, id, written, clipboard_sequence() as u32);
        return;
    };
    let prepare = SESSION.with_borrow_mut(|slot| {
        let Some(session) = slot.as_mut().filter(|s| s.generation == generation) else { return false };
        if session.preparing_secret.as_ref() == Some(&id) {
            return false;
        }
        session.staged = None;
        session.stage_failed = false;
        session.preparing_secret = Some(id.clone());
        true
    });
    if prepare {
        let api = Arc::clone(&hooks.api);
        std::thread::spawn(move || {
            let write = api.prepare_concealed_copy(&secret);
            let _ = slint::invoke_from_event_loop(move || {
                let preparing = SESSION.with_borrow(|slot| {
                    slot.as_ref().is_some_and(|session| {
                        session.generation == generation && session.preparing_secret.as_ref() == Some(&id)
                    })
                });
                if !preparing || lock(&stack()).front() != Some(&id) {
                    return;
                }
                let written = write.is_ok_and(|write| write().is_ok());
                mark_staged(generation, id, written, clipboard_sequence() as u32);
                if let Some(hooks) = self::hooks() {
                    refresh(&hooks);
                }
            });
        });
    }
}

fn mark_staged(generation: u64, id: ItemId, written: bool, sequence: u32) {
    SESSION.with_borrow_mut(|slot| {
        if let Some(session) = slot.as_mut().filter(|s| s.generation == generation) {
            session.staged = written.then_some((id, sequence));
            session.preparing_secret = None;
            session.stage_failed = !written;
        }
    });
}

fn on_copied(generation: u64, sequence: u32, ids: Vec<ItemId>) {
    let Some(hooks) = hooks() else { return };
    let can_stage = SESSION.with_borrow_mut(|slot| {
        let session = slot.as_mut().filter(|s| s.generation == generation)?;
        session.latest_copy_sequence = sequence;
        Some(!session.paste_pending && session._guard.is_some())
    });
    let Some(can_stage) = can_stage else { return };
    let shared = stack();
    let restage = {
        let mut stack = lock(&shared);
        if !stack.is_collecting() {
            return;
        }
        stack.on_copied(&ids)
    };
    // A newer copy may still be on its way from the clipboard watcher. Preserve it until it
    // is captured. X11 numbers watcher events locally, so there is no native counter to compare.
    let current = clipboard_sequence() as u32;
    if can_stage && (current == 0 || current == sequence) {
        if let Some(front) = restage {
            stage(&hooks, generation, front);
        } else if let [first] = ids.as_slice() {
            if hooks.api.store().get(first).is_some_and(|item| item.secret_concealed) {
                stage(&hooks, generation, first.clone());
            } else {
                // The first ordinary copy is already on the clipboard in its original formats.
                mark_staged(generation, first.clone(), true, current);
            }
        }
    }
    refresh(&hooks);
}

fn on_paste_event(generation: u64, event: PasteWatchEvent, sequence: u32) {
    if !matches!(event, PasteWatchEvent::PasteTriggered) {
        // The any-app watcher reports neither Esc nor app switches.
        return;
    }
    if hooks().is_some_and(|hooks| (hooks.shelf_open)()) {
        return;
    }
    // If the user double-clicked a card out of turn, let this Ctrl+V paste that item without
    // popping the front, then restage the front item after the target app reads the clipboard.
    let was_out_of_turn = SESSION.with_borrow_mut(|slot| {
        let session = slot.as_mut().filter(|s| s.generation == generation)?;
        let expected = session.out_of_turn_sequence?;
        if expected == 0 || expected == sequence {
            session.out_of_turn_sequence = None;
            Some(true)
        } else {
            None
        }
    });
    if was_out_of_turn == Some(true) {
        Timer::single_shot(PASTE_ADVANCE_DELAY, restage_front);
        return;
    }
    let front = lock(&stack()).front().cloned();
    let advance_ready = SESSION.with_borrow_mut(|slot| {
        slot.as_mut()
            .filter(|s| s.generation == generation)
            .is_some_and(|session| session.begin_paste(front.as_ref(), sequence))
    });
    if advance_ready {
        Timer::single_shot(PASTE_ADVANCE_DELAY, move || advance(generation, front, sequence));
    }
}

fn advance(generation: u64, front: Option<ItemId>, pasted_sequence: u32) {
    let latest_copy = SESSION.with_borrow_mut(|slot| {
        let session = slot.as_mut().filter(|s| s.generation == generation)?;
        std::mem::take(&mut session.paste_pending).then_some(session.latest_copy_sequence)
    });
    let Some(latest_copy) = latest_copy else { return };
    let Some(hooks) = hooks() else { return };
    let outcome = {
        let shared = stack();
        let mut stack = lock(&shared);
        if stack.front() != front.as_ref() {
            return;
        }
        stack.on_collect_paste()
    };
    match outcome {
        CollectPaste::Ignored | CollectPaste::Empty => {}
        CollectPaste::Next(next) => {
            let current = clipboard_sequence() as u32;
            if current == 0 || current == pasted_sequence || current == latest_copy {
                stage(&hooks, generation, next);
            }
            if let Some(popped) = front {
                (hooks.on_item_pasted)(popped, false);
            }
            if is_collecting() {
                (hooks.show_stack_shelf)(Some(status()));
            }
        }
        CollectPaste::Finished => {
            // The last item went in: animate its card exiting, then close the Stack Shelf.
            end_session();
            if let Some(popped) = front {
                (hooks.on_item_pasted)(popped, true);
            } else {
                (hooks.show_stack_shelf)(None);
            }
            (hooks.sync_shelf)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_paste_can_consume_the_staged_front() {
        let front = ItemId("front".into());
        let mut session = Session {
            generation: 1,
            _guard: None,
            staged: None,
            out_of_turn_sequence: None,
            preparing_secret: None,
            paste_pending: false,
            latest_copy_sequence: 0,
            stage_failed: false,
        };
        // Failed writes and a newer clipboard copy must leave the queue alone.
        assert!(!session.begin_paste(Some(&front), 3));
        session.stage_failed = true;
        assert!(!session.begin_paste(Some(&front), 3));
        session.stage_failed = false;
        session.preparing_secret = Some(front.clone());
        assert!(!session.begin_paste(Some(&front), 3));
        session.preparing_secret = None;
        session.staged = Some((front.clone(), 3));
        assert!(!session.begin_paste(Some(&front), 4));
        assert!(session.begin_paste(Some(&front), 3));
        assert!(!session.begin_paste(Some(&front), 3));
    }

    #[test]
    fn shortcut_stacks_an_open_selection_otherwise_toggles() {
        // Open shelf with a selection: queue it and arm like Alt+S, whatever the mode.
        assert_eq!(shortcut_action(true, false, || 2), ShortcutAction::ArmSelection);
        assert_eq!(shortcut_action(true, true, || 1), ShortcutAction::ArmSelection);
        // No selection: start, or end a running collect mode.
        assert_eq!(shortcut_action(true, false, || 0), ShortcutAction::Start);
        assert_eq!(shortcut_action(true, true, || 0), ShortcutAction::Stop);
        // Shelf closed: the selection is never consulted.
        let consulted = Cell::new(false);
        let queue = || {
            consulted.set(true);
            1
        };
        assert_eq!(shortcut_action(false, false, queue), ShortcutAction::Start);
        assert!(!consulted.get());
        assert_eq!(shortcut_action(false, true, || 1), ShortcutAction::Stop);
    }
}
