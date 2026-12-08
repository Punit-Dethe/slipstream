//! Shared UI-thread coordinator for armed Paste Stack sessions across Windows, macOS, and Linux.
//!
//! **Memory-first discipline:** Zero hooks, zero timers, and zero background threads exist while
//! disarmed. The OS [`PasteWatchGuard`] is created ONLY inside [`arm`] and dropped immediately
//! when the stack empties, the user presses `Esc`, the foreground app switches, or the shelf
//! reopens.

use std::{
    cell::{Cell, RefCell},
    sync::{Arc, Mutex},
    time::Duration,
};

use cloudwind_platform::{watch_paste_advance, PasteWatchEvent, PasteWatchGuard};
use cloudwind_shelf_core::{PasteStack, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{self, Timer},
    StatusNotice,
};

const PASTE_ADVANCE_DELAY: Duration = Duration::from_millis(120);

struct ArmedSession {
    generation: u64,
    _guard: PasteWatchGuard,
    stack: Arc<Mutex<PasteStack>>,
    api: Arc<dyn ShelfApi>,
    show_notice: Arc<dyn Fn(StatusNotice) + Send + Sync>,
    on_sync: Box<dyn Fn()>,
}

thread_local! {
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static SESSION: RefCell<Option<ArmedSession>> = const { RefCell::new(None) };
}

fn next_generation() -> u64 {
    GENERATION.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    })
}

/// Tear down any active OS paste hook silently (e.g. when the shelf reopens or exits).
pub(super) fn disarm_silent() {
    next_generation();
    if let Some(session) = SESSION.with_borrow_mut(Option::take) {
        session
            .stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disarm();
        (session.on_sync)();
    }
}

/// The shelf's Arm button while armed: tear down the OS paste watcher and disarm `stack`,
/// keeping the queued items so Arm (or Alt+S) can resume.
pub(super) fn pause(stack: &Arc<Mutex<PasteStack>>) {
    disarm_silent();
    stack.lock().unwrap_or_else(|e| e.into_inner()).disarm();
}

/// Arm `stack` for `target_id`, stage item #1 onto the clipboard (with self-copy suppression),
/// and install the temporary OS paste observer.
///
/// Returns `Ok(true)` if armed with an active OS hook, `Ok(false)` if item #1 was staged onto
/// the clipboard without automatic advance (e.g. Wayland or macOS without Accessibility), or
/// `Err(msg)` if the stack was empty or clipboard write failed.
pub(super) fn arm(
    stack: Arc<Mutex<PasteStack>>,
    api: Arc<dyn ShelfApi>,
    target_id: Option<String>,
    show_notice: Arc<dyn Fn(StatusNotice) + Send + Sync>,
    on_sync: Box<dyn Fn()>,
) -> Result<bool, String> {
    disarm_silent();

    let resolved_target = target_id
        .filter(|s| !s.is_empty())
        .or_else(cloudwind_platform::current_foreground_target_id)
        .unwrap_or_default();

    let (first_id, count) = {
        let mut st = stack.lock().unwrap_or_else(|e| e.into_inner());
        let Some(first) = st.arm(resolved_target.clone()) else {
            return Err("Paste stack is empty".into());
        };
        (first, st.len().min(u32::MAX as usize) as u32)
    };

    if let Err(err) = api.copy_to_clipboard(&first_id) {
        stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disarm();
        on_sync();
        return Err(err.to_string());
    }

    if resolved_target.is_empty() {
        stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disarm();
        on_sync();
        show_notice(StatusNotice::PasteStackArmed(count));
        return Ok(false);
    }

    let gen = next_generation();
    let hook = watch_paste_advance(
        resolved_target,
        Arc::new(move |ev| {
            let _ = slint::invoke_from_event_loop(move || handle_event(gen, ev));
        }),
    );

    match hook {
        Ok(guard) => {
            SESSION.with_borrow_mut(|slot| {
                *slot = Some(ArmedSession {
                    generation: gen,
                    _guard: guard,
                    stack,
                    api,
                    show_notice: Arc::clone(&show_notice),
                    on_sync,
                });
            });
            SESSION.with_borrow(|slot| {
                if let Some(s) = slot.as_ref() {
                    (s.on_sync)();
                }
            });
            show_notice(StatusNotice::PasteStackArmed(count));
            Ok(true)
        }
        Err(_) => {
            // Clean fallback when global key observation isn't available (macOS without
            // Accessibility, Wayland): item #1 is already staged on the clipboard.
            stack
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .disarm();
            on_sync();
            show_notice(StatusNotice::PasteStackArmed(count));
            Ok(false)
        }
    }
}

fn handle_event(gen: u64, event: PasteWatchEvent) {
    let matches = SESSION.with_borrow(|slot| {
        slot.as_ref().is_some_and(|s| s.generation == gen)
    });
    if !matches {
        return;
    }

    match event {
        PasteWatchEvent::PasteTriggered => {
            // Wait ~120ms so the target app finishes reading the current clipboard payload
            // before we stage the next item onto the clipboard.
            Timer::single_shot(PASTE_ADVANCE_DELAY, move || advance_after_paste(gen));
        }
        PasteWatchEvent::Cancelled => {
            if let Some(session) = SESSION.with_borrow_mut(Option::take) {
                if session.generation == gen {
                    let was_armed = session
                        .stack
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .disarm();
                    (session.on_sync)();
                    if was_armed {
                        (session.show_notice)(StatusNotice::PasteStackDisarmed);
                    }
                }
            }
        }
        PasteWatchEvent::ForegroundChanged(new_id) => {
            let should_disarm = SESSION.with_borrow(|slot| {
                slot.as_ref().is_some_and(|s| {
                    s.generation == gen
                        && s.stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .on_foreground_app_changed(&new_id)
                })
            });
            if should_disarm {
                if let Some(session) = SESSION.with_borrow_mut(Option::take) {
                    (session.on_sync)();
                    (session.show_notice)(StatusNotice::PasteStackDisarmed);
                }
            }
        }
    }
}

fn advance_after_paste(gen: u64) {
    enum Outcome {
        Next {
            remaining: u32,
            show_notice: Arc<dyn Fn(StatusNotice) + Send + Sync>,
        },
        Done,
        Ignore,
    }

    let outcome = SESSION.with_borrow(|slot| {
        let Some(session) = slot.as_ref().filter(|s| s.generation == gen) else {
            return Outcome::Ignore;
        };
        let (next, remaining) = {
            let mut st = session.stack.lock().unwrap_or_else(|e| e.into_inner());
            if !st.is_armed() {
                return Outcome::Ignore;
            }
            let next = st.on_paste_triggered();
            let remaining = st.len().min(u32::MAX as usize) as u32;
            (next, remaining)
        };
        (session.on_sync)();
        match next {
            Some(next_id) => {
                let _ = session.api.copy_to_clipboard(&next_id);
                Outcome::Next {
                    remaining,
                    show_notice: Arc::clone(&session.show_notice),
                }
            }
            None => Outcome::Done,
        }
    });

    match outcome {
        Outcome::Next {
            remaining,
            show_notice,
        } => {
            show_notice(StatusNotice::PasteStackRemaining(remaining));
        }
        Outcome::Done => {
            // Tear down the temporary OS hook immediately!
            if let Some(session) = SESSION.with_borrow_mut(Option::take) {
                (session.on_sync)();
                (session.show_notice)(StatusNotice::PasteStackDone);
            }
        }
        Outcome::Ignore => {}
    }
}
