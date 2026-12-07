//! What the capture and screenshot shortcuts do (docs/research/FAST_CAPTURE_RETRIEVE.md §3).
//!
//! **Capture selection.** On a short-lived thread: wait for the shortcut's own modifiers to be
//! released, save the user's clipboard when that is safe, send the copy chord, wait for the
//! clipboard to change, read it, restore the saved clipboard as a transient write, and store what
//! was copied. Terminals (Windows, X11) never get a synthetic Ctrl+C, and nothing is injected
//! where input cannot be (Wayland, an elevated app under UIPI, macOS without Accessibility): the
//! highlighted PRIMARY selection (Linux) or the current clipboard is captured instead. The
//! automatic watcher is gated meanwhile, so capture ON never adds a second copy to All.
//!
//! **Screenshot.** The OS region picker: `ms-screenclip:` plus a one-shot clipboard arm (Windows),
//! `screencapture -i` (macOS) or the Screenshot portal (Linux). The result is copied into the
//! shelf; the portal's file is never deleted.

use std::{sync::Arc, thread, time::Duration};

use cloudwind_platform::{
    selection::{ClipboardChangeWatch, ForegroundWindow},
    ClipboardSnapshot, Modifiers,
};
use cloudwind_shelf_core::{
    capture::{CaptureInput, CaptureOutcome, SkipReason},
    CategoryId, ItemId, ShelfApi,
};

use crate::{
    runtime::Runtime,
    shelf_api::AgentShelfApi,
    shelf_runtime::{CaptureFeedback, CaptureResult, ShelfUiHandle},
    shelf_services::{begin_shortcut_capture, capture_input, last_shortcut_captured_item},
};

/// How long the copied content may take to reach the clipboard.
const COPY_WAIT: Duration = Duration::from_millis(300);
/// Let apps that publish formats in several steps (Electron, Office) finish.
const COPY_SETTLE: Duration = Duration::from_millis(40);
/// How long the shortcut's own modifiers may stay held before key-ups are synthesized.
const MODIFIER_WAIT: Duration = Duration::from_millis(150);
/// Wait after synthesizing paste before restoring the previous clipboard (so the target app
/// finishes reading the clipboard before we put the old clipboard back).
const PASTE_DELIVERY_WAIT: Duration = Duration::from_millis(200);
/// Brief settle after synthesizing paste during Shift+Enter keep-open before re-focusing the
/// shelf window.
const KEEP_OPEN_SETTLE_WAIT: Duration = Duration::from_millis(120);

/// The OS operations the capture flow needs; [`OsSelection`] in production, fakes in tests.
pub(crate) trait Selection {
    type Saved;
    fn foreground(&self) -> Option<ForegroundWindow>;
    fn can_inject(&self) -> bool;
    fn release_hotkey_modifiers(&self, wanted: Modifiers);
    fn save(&self) -> Option<Self::Saved>;
    /// Send the copy chord and wait for the clipboard to change. `false`: nothing was copied.
    fn copy_and_wait(&self) -> bool;
    fn read_clipboard(&self) -> Option<ClipboardSnapshot>;
    fn read_primary(&self) -> Option<ClipboardSnapshot>;
    fn sequence(&self) -> u64;
    fn restore(&self, saved: &Self::Saved) -> bool;
}

/// What [`grab`] got.
#[derive(Debug, Default)]
#[cfg_attr(not(test), allow(dead_code))] // `copied` / `restored` are asserted by the tests.
pub(crate) struct Grabbed {
    pub(crate) snapshot: Option<ClipboardSnapshot>,
    /// A synthetic copy changed the clipboard.
    pub(crate) copied: bool,
    /// The user's previous clipboard was put back.
    pub(crate) restored: bool,
}

fn has_content(snapshot: &ClipboardSnapshot) -> bool {
    snapshot.excluded
        || snapshot.text.as_deref().is_some_and(|text| !text.trim().is_empty())
        || !snapshot.files.is_empty()
        || snapshot.image.is_some()
        || snapshot.html.as_deref().is_some_and(|html| !html.trim().is_empty())
}

/// Get the user's selection, optionally restoring their previous clipboard afterwards (see module docs).
pub(crate) fn grab<S: Selection>(
    selection: &S,
    hotkey: Modifiers,
    restore_clipboard: bool,
) -> Grabbed {
    let window = selection.foreground();
    let terminal = window.as_ref().is_some_and(|window| window.terminal);
    let blocked = window.as_ref().is_some_and(|window| window.input_blocked);
    let fallback = || {
        let snapshot = selection
            .read_primary()
            .filter(has_content)
            .or_else(|| selection.read_clipboard());
        Grabbed {
            snapshot,
            ..Grabbed::default()
        }
    };
    if !selection.can_inject() || terminal || blocked {
        return fallback();
    }
    selection.release_hotkey_modifiers(hotkey);
    let saved = if restore_clipboard {
        selection.save()
    } else {
        None
    };
    if !selection.copy_and_wait() {
        // Nothing selected, or the app ignores the copy chord: the clipboard is untouched.
        return fallback();
    }
    let snapshot = selection.read_clipboard();
    let sequence = selection.sequence();
    // Only restore over our own copy: if anything wrote to the clipboard since, keep that.
    let restored = match &saved {
        Some(saved) if restore_clipboard && selection.sequence() == sequence => {
            selection.restore(saved)
        }
        _ => false,
    };
    Grabbed {
        snapshot,
        copied: true,
        restored,
    }
}

/// The real OS selection ([`cloudwind_platform::selection`]).
pub(crate) struct OsSelection;

impl Selection for OsSelection {
    type Saved = cloudwind_platform::selection::SavedClipboard;

    fn foreground(&self) -> Option<ForegroundWindow> {
        cloudwind_platform::selection::foreground()
    }

    fn can_inject(&self) -> bool {
        cloudwind_platform::selection::can_inject_input()
    }

    fn release_hotkey_modifiers(&self, wanted: Modifiers) {
        use cloudwind_platform::selection::{held_modifiers, release_modifiers, wait_modifiers_released};
        wait_modifiers_released(wanted, MODIFIER_WAIT, held_modifiers, thread::sleep, release_modifiers);
    }

    fn save(&self) -> Option<Self::Saved> {
        cloudwind_platform::selection::save_clipboard()
    }

    fn copy_and_wait(&self) -> bool {
        let mut watch = cloudwind_platform::selection::ClipboardChangeWatch::start();
        if cloudwind_platform::selection::send_copy().is_err() {
            return false;
        }
        let mut waited = Duration::ZERO;
        while waited < COPY_WAIT {
            thread::sleep(Duration::from_millis(10));
            waited += Duration::from_millis(10);
            if watch.changed() {
                thread::sleep(COPY_SETTLE);
                return true;
            }
        }
        false
    }

    fn read_clipboard(&self) -> Option<ClipboardSnapshot> {
        cloudwind_platform::selection::read_clipboard_now()
    }

    fn read_primary(&self) -> Option<ClipboardSnapshot> {
        cloudwind_platform::selection::read_primary_selection()
    }

    fn sequence(&self) -> u64 {
        cloudwind_platform::selection::clipboard_sequence()
    }

    fn restore(&self, saved: &Self::Saved) -> bool {
        cloudwind_platform::selection::restore_clipboard(saved).is_ok()
    }
}

/// Map a capture outcome to notch feedback.
pub(crate) fn result_of(outcome: anyhow::Result<CaptureOutcome>, screenshot: bool) -> CaptureResult {
    match outcome {
        Ok(CaptureOutcome::Stored(items)) | Ok(CaptureOutcome::Partial { items, .. })
            if !items.is_empty() =>
        {
            CaptureResult::Saved {
                count: items.len() as u32,
                screenshot,
            }
        }
        Ok(CaptureOutcome::Stored(_)) | Ok(CaptureOutcome::Partial { .. }) => {
            CaptureResult::Failed("Couldn't save it".into())
        }
        Ok(CaptureOutcome::Skipped(reason)) => match reason {
            SkipReason::ExcludedByFormat | SkipReason::BlocklistedApp(_) => CaptureResult::Private,
            SkipReason::Empty | SkipReason::DuplicateGrainDictation => CaptureResult::Nothing,
            SkipReason::TextTooLarge { .. } => CaptureResult::Failed("Text is too large".into()),
            _ => CaptureResult::Failed("Couldn't save it".into()),
        },
        Err(_) => CaptureResult::Failed("Couldn't save it".into()),
    }
}

fn target_name(runtime: &Runtime, target: &Option<CategoryId>) -> Option<String> {
    match target {
        None => Some("All".into()),
        Some(id) => crate::shortcuts::collection_name(runtime, id),
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    // Short-lived: one thread per shortcut press, gone when the capture is stored.
    let _ = thread::Builder::new()
        .name(name.into())
        .stack_size(512 * 1024)
        .spawn(work);
}

/// Feedback for a deleted destination collection.
fn missing_collection(ui: &Arc<dyn ShelfUiHandle>, target: Option<CategoryId>) {
    ui.capture_feedback(CaptureFeedback {
        target,
        target_name: String::new(),
        result: CaptureResult::Failed("That collection no longer exists".into()),
    });
}

/// The capture-selection shortcut.
pub(crate) fn capture_selection(
    runtime: &Arc<Runtime>,
    ui: &Arc<dyn ShelfUiHandle>,
    target: Option<CategoryId>,
    hotkey: Modifiers,
) {
    let runtime = runtime.clone();
    let ui = ui.clone();
    spawn("shelf-capture", move || {
        let Some(name) = target_name(&runtime, &target) else {
            return missing_collection(&ui, target);
        };
        // A second press while one runs is ignored.
        let Some(gate) = begin_shortcut_capture() else {
            return;
        };
        let restore = runtime.with_shelf_settings(|s| s.restore_clipboard_after_capture);
        let grabbed = grab(&OsSelection, hotkey, restore);
        let result = match grabbed.snapshot {
            Some(snapshot) => result_of(gate.capture(capture_input(snapshot), target.clone()), false),
            None => CaptureResult::Failed("Couldn't read the clipboard".into()),
        };
        drop(gate);
        ui.capture_feedback(CaptureFeedback {
            target,
            target_name: name,
            result,
        });
    });
}

/// Whether a keyboard pick may paste into `app`: never into terminals (Windows / Linux X11,
/// where synthetic Ctrl+V can inject literal control characters) or apps that cannot receive our
/// input (elevated apps under UIPI on Windows, or macOS without Accessibility permission), and
/// only when `app` is back in front and nothing replaced the copied item.
pub(crate) fn may_paste(
    app: &ForegroundWindow,
    foreground: Option<isize>,
    sequence_now: u64,
    sequence_at_pick: u64,
) -> bool {
    !app.terminal
        && !app.input_blocked
        && foreground == Some(app.id)
        && sequence_now == sequence_at_pick
}

/// Whether the current OS session and target window allow synthetic paste-back at all.
/// Wayland (`!can_inject_input()`), terminals (Windows/X11), elevated Windows apps, and macOS
/// without Accessibility stay safely copy-only.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn can_paste_to(app: &ForegroundWindow) -> bool {
    cloudwind_platform::selection::can_inject_input() && !app.terminal && !app.input_blocked
}

/// After a keyboard pick (Enter / Ctrl+1..9) copied an item and the shelf began hiding: bring
/// `app` back, check it is in front and the clipboard still holds the pick, wait for the pick's
/// modifiers to be released, then send the paste chord. Any failed check leaves it copy-only.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn paste_back(app: ForegroundWindow, watch: ClipboardChangeWatch) {
    paste_back_then(app, watch, None);
}

/// Like [`paste_back`], optionally running `after(pasted)` once paste delivery settles (used by
/// `Shift+Enter` to keep the shelf open and reclaim keyboard focus after pasting).
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn paste_back_then(
    app: ForegroundWindow,
    mut watch: ClipboardChangeWatch,
    after: Option<Box<dyn FnOnce(bool) + Send>>,
) {
    use cloudwind_platform::selection as sel;
    if !can_paste_to(&app) {
        if let Some(after) = after {
            after(false);
        }
        return;
    }
    spawn("shelf-paste", move || {
        sel::activate_window(app.id);
        let all = Modifiers {
            ctrl: true,
            shift: true,
            alt: true,
            win: true,
        };
        sel::wait_modifiers_released(
            all,
            Duration::from_millis(300),
            sel::held_modifiers,
            thread::sleep,
            sel::release_modifiers,
        );
        let changed = u64::from(watch.changed());
        let pasted = if may_paste(&app, sel::foreground_id(), changed, 0) {
            sel::send_paste().is_ok()
        } else {
            false
        };
        if let Some(after) = after {
            if pasted {
                thread::sleep(KEEP_OPEN_SETTLE_WAIT);
            }
            after(pasted);
        }
    });
}

/// Operations needed by [`execute_paste_last`]; [`OsPasteLast`] in production, fakes in tests.
pub(crate) trait PasteLastOps {
    type Saved;
    type Watch;
    fn item_exists(&self, id: &ItemId) -> bool;
    fn copy_item(&self, id: &ItemId) -> Result<(), String>;
    fn foreground(&self) -> Option<ForegroundWindow>;
    fn foreground_id(&self) -> Option<isize>;
    fn can_inject(&self) -> bool;
    fn release_hotkey_modifiers(&self, wanted: Modifiers);
    fn save(&self) -> Option<Self::Saved>;
    fn start_watch(&self) -> Self::Watch;
    fn watch_changed(&self, watch: &mut Self::Watch) -> bool;
    fn send_paste(&self) -> bool;
    fn sleep(&self, duration: Duration);
    fn restore(&self, saved: &Self::Saved) -> bool;
}

/// Outcome of the "Paste last shortcut capture" shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PasteLastOutcome {
    /// Pasted into the foreground app (no intrusive UI needed).
    Pasted { restored: bool },
    /// Left on the clipboard because auto-paste was unavailable or blocked.
    CopiedOnly,
    /// No capture/screenshot shortcut has saved an item yet this session.
    NothingYet,
    /// The last shortcut-captured item was deleted.
    Missing,
    /// Writing the item to the clipboard failed.
    Failed(String),
}

/// Core testable flow for `ShortcutAction::PasteLastCapture`.
pub(crate) fn execute_paste_last<P: PasteLastOps>(
    ops: &P,
    item_id: Option<&ItemId>,
    hotkey: Modifiers,
    restore_clipboard: bool,
) -> PasteLastOutcome {
    let Some(id) = item_id else {
        return PasteLastOutcome::NothingYet;
    };
    if !ops.item_exists(id) {
        return PasteLastOutcome::Missing;
    }
    let window = ops.foreground();
    let can_paste = ops.can_inject()
        && window
            .as_ref()
            .is_some_and(|window| !window.terminal && !window.input_blocked);
    if !can_paste {
        return match ops.copy_item(id) {
            Ok(()) => PasteLastOutcome::CopiedOnly,
            Err(error) => PasteLastOutcome::Failed(error),
        };
    }
    let target = window.expect("checked above");
    ops.release_hotkey_modifiers(hotkey);
    let saved = if restore_clipboard { ops.save() } else { None };
    if let Err(error) = ops.copy_item(id) {
        return PasteLastOutcome::Failed(error);
    }
    let mut watch = ops.start_watch();
    if !may_paste(&target, ops.foreground_id(), u64::from(ops.watch_changed(&mut watch)), 0) {
        return PasteLastOutcome::CopiedOnly;
    }
    if !ops.send_paste() {
        return PasteLastOutcome::CopiedOnly;
    }
    let restored = match &saved {
        Some(saved) if restore_clipboard => {
            ops.sleep(PASTE_DELIVERY_WAIT);
            if !ops.watch_changed(&mut watch) {
                ops.restore(saved)
            } else {
                false
            }
        }
        _ => false,
    };
    PasteLastOutcome::Pasted { restored }
}

struct OsPasteLast {
    api: Arc<AgentShelfApi>,
}

impl PasteLastOps for OsPasteLast {
    type Saved = cloudwind_platform::selection::SavedClipboard;
    type Watch = ClipboardChangeWatch;

    fn item_exists(&self, id: &ItemId) -> bool {
        self.api.store().get(id).is_some()
    }

    fn copy_item(&self, id: &ItemId) -> Result<(), String> {
        self.api.copy_to_clipboard(id).map_err(|err| err.to_string())
    }

    fn foreground(&self) -> Option<ForegroundWindow> {
        cloudwind_platform::selection::foreground()
    }

    fn foreground_id(&self) -> Option<isize> {
        cloudwind_platform::selection::foreground_id()
    }

    fn can_inject(&self) -> bool {
        cloudwind_platform::selection::can_inject_input()
    }

    fn release_hotkey_modifiers(&self, wanted: Modifiers) {
        use cloudwind_platform::selection::{held_modifiers, release_modifiers, wait_modifiers_released};
        wait_modifiers_released(wanted, MODIFIER_WAIT, held_modifiers, thread::sleep, release_modifiers);
    }

    fn save(&self) -> Option<Self::Saved> {
        cloudwind_platform::selection::save_clipboard()
    }

    fn start_watch(&self) -> Self::Watch {
        ClipboardChangeWatch::start()
    }

    fn watch_changed(&self, watch: &mut Self::Watch) -> bool {
        watch.changed()
    }

    fn send_paste(&self) -> bool {
        cloudwind_platform::selection::send_paste().is_ok()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn restore(&self, saved: &Self::Saved) -> bool {
        cloudwind_platform::selection::restore_clipboard(saved).is_ok()
    }
}

/// The "Paste last shortcut capture" global shortcut.
pub(crate) fn paste_last_capture(
    runtime: &Arc<Runtime>,
    ui: &Arc<dyn ShelfUiHandle>,
    hotkey: Modifiers,
) {
    let runtime = runtime.clone();
    let ui = ui.clone();
    spawn("shelf-paste-last", move || {
        // Gate the clipboard watcher and prevent overlapping shortcut clipboard swaps.
        let Some(gate) = begin_shortcut_capture() else {
            return;
        };
        // A successful paste shows no notch (whose guard would otherwise cover this): release the
        // saved clipboard formats and the item's SQLite pages once the shortcut settles.
        let _work = runtime.begin_background_work();
        let item_id = last_shortcut_captured_item();
        let restore = runtime.with_shelf_settings(|s| s.restore_clipboard_after_capture);
        let Some(api) = runtime.shelf_api() else {
            drop(gate);
            return;
        };
        let outcome = execute_paste_last(&OsPasteLast { api }, item_id.as_ref(), hotkey, restore);
        drop(gate);
        let feedback = match outcome {
            // The paste itself is immediate visual feedback.
            PasteLastOutcome::Pasted { .. } => None,
            PasteLastOutcome::CopiedOnly => Some(CaptureResult::Copied("Copied last capture".into())),
            PasteLastOutcome::NothingYet => Some(CaptureResult::Notice("Nothing captured yet".into())),
            PasteLastOutcome::Missing => {
                Some(CaptureResult::Notice("Last capture no longer exists".into()))
            }
            PasteLastOutcome::Failed(message) => Some(CaptureResult::Failed(message)),
        };
        if let Some(result) = feedback {
            ui.capture_feedback(CaptureFeedback {
                target: None,
                target_name: String::new(),
                result,
            });
        }
    });
}

/// Store a screenshot file (copied into the shelf) or image and report it.
fn store_screenshot(
    runtime: &Runtime,
    ui: &Arc<dyn ShelfUiHandle>,
    target: Option<CategoryId>,
    input: CaptureInput,
) -> Option<CaptureOutcome> {
    let name = target_name(runtime, &target).unwrap_or_else(|| "All".into());
    let (result, outcome) = match begin_shortcut_capture() {
        Some(gate) => match gate.capture(input, target.clone()) {
            Ok(outcome) => (result_of(Ok(outcome.clone()), true), Some(outcome)),
            Err(error) => (result_of(Err(error), true), None),
        },
        None => (CaptureResult::Failed("Another capture is still running".into()), None),
    };
    ui.capture_feedback(CaptureFeedback {
        target,
        target_name: name,
        result,
    });
    outcome
}

/// The screenshot shortcut.
pub(crate) fn screenshot(
    runtime: &Arc<Runtime>,
    ui: &Arc<dyn ShelfUiHandle>,
    target: Option<CategoryId>,
) {
    if target_name(runtime, &target).is_none() {
        return missing_collection(ui, target);
    }
    #[cfg(windows)]
    windows_snip::start(runtime, ui, target);
    #[cfg(target_os = "macos")]
    {
        let runtime = runtime.clone();
        let ui = ui.clone();
        spawn("shelf-screenshot", move || macos_screenshot(&runtime, &ui, target));
    }
    #[cfg(target_os = "linux")]
    {
        let runtime = runtime.clone();
        let ui = ui.clone();
        spawn("shelf-screenshot", move || linux_screenshot(&runtime, &ui, target));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn file_input(path: &std::path::Path) -> CaptureInput {
    CaptureInput {
        files: vec![cloudwind_shelf_core::capture::CaptureFile::from_disk(path)],
        ..CaptureInput::default()
    }
}

#[cfg(target_os = "macos")]
fn macos_screenshot(runtime: &Arc<Runtime>, ui: &Arc<dyn ShelfUiHandle>, target: Option<CategoryId>) {
    if !cloudwind_platform::selection::screen_capture_permitted() {
        ui.capture_feedback(CaptureFeedback {
            target,
            target_name: String::new(),
            result: CaptureResult::Failed(
                "Allow Screen Recording for Slipstream in System Settings".into(),
            ),
        });
        return;
    }
    let path = std::env::temp_dir().join(format!(
        "slipstream-screenshot-{}-{}.png",
        std::process::id(),
        cloudwind_shelf_core::now_secs()
    ));
    match cloudwind_platform::selection::capture_screen_region(&path) {
        Ok(true) => {
            let outcome = store_screenshot(runtime, ui, target, file_input(&path));
            // The shelf copied the file; keep it only if it was stored by reference.
            let referenced = outcome.as_ref().is_some_and(|outcome| match outcome {
                CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } => {
                    items.iter().any(|result| match &result.item.payload {
                        cloudwind_shelf_core::Payload::File { path: stored, .. } => stored == &path,
                        _ => false,
                    })
                }
                CaptureOutcome::Skipped(_) => false,
            });
            if !referenced {
                let _ = std::fs::remove_file(&path);
            }
        }
        // Cancelled with Esc: no feedback.
        Ok(false) => {}
        Err(error) => ui.capture_feedback(CaptureFeedback {
            target,
            target_name: String::new(),
            result: CaptureResult::Failed(format!("Screenshot failed: {error}")),
        }),
    }
}

#[cfg(target_os = "linux")]
fn linux_screenshot(runtime: &Arc<Runtime>, ui: &Arc<dyn ShelfUiHandle>, target: Option<CategoryId>) {
    match crate::shelf_ui::portal_screenshot() {
        // Copied into the shelf; the portal's file (e.g. ~/Pictures/Screenshots) stays.
        Ok(Some(path)) => {
            store_screenshot(runtime, ui, target, file_input(&path));
        }
        Ok(None) => {}
        Err(error) => ui.capture_feedback(CaptureFeedback {
            target,
            target_name: String::new(),
            result: CaptureResult::Failed(format!("Screenshot unavailable: {error:#}")),
        }),
    }
}

/// Windows: `ms-screenclip:` and a one-shot clipboard arm on the UI thread's shortcut window.
#[cfg(windows)]
mod windows_snip {
    use std::{
        cell::RefCell,
        sync::Arc,
        time::{Duration, Instant},
    };

    use cloudwind_platform::selection::{
        arm_clipboard, launch_screen_clip, read_clipboard_now, screen_clip_in_foreground,
        ClipboardArm,
    };
    use cloudwind_shelf_core::CategoryId;
    use cloudwind_shelf_ui::slint::{Timer, TimerMode};

    use super::{spawn, store_screenshot};
    use crate::{
        runtime::Runtime,
        shelf_runtime::{CaptureFeedback, CaptureResult, ShelfUiHandle},
        shelf_services::{capture_input, set_screenshot_armed},
    };

    /// Give up when no snip arrives within this time.
    const ARM_TIMEOUT: Duration = Duration::from_secs(60);
    /// After the snipping overlay closes, wait this long for the image before treating it as a
    /// cancel (the clipboard write can trail the overlay).
    const CANCEL_GRACE: Duration = Duration::from_millis(1500);

    struct Armed {
        _arm: ClipboardArm,
        _timer: Timer,
        started: Instant,
        overlay_seen: bool,
        overlay_gone_at: Option<Instant>,
    }

    thread_local! {
        static ARMED: RefCell<Option<Armed>> = const { RefCell::new(None) };
    }

    fn disarm() {
        // Dropping the arm removes the clipboard listener (and the window when idle).
        let armed = ARMED.with_borrow_mut(Option::take);
        drop(armed);
        set_screenshot_armed(false);
    }

    pub(super) fn start(
        runtime: &Arc<Runtime>,
        ui: &Arc<dyn ShelfUiHandle>,
        target: Option<CategoryId>,
    ) {
        disarm();
        if let Err(error) = launch_screen_clip() {
            ui.capture_feedback(CaptureFeedback {
                target,
                target_name: String::new(),
                result: CaptureResult::Failed(format!("Snipping Tool unavailable: {error}")),
            });
            return;
        }
        set_screenshot_armed(true);
        let arm = {
            let runtime = runtime.clone();
            let ui = ui.clone();
            arm_clipboard(Box::new(move || {
                let runtime = runtime.clone();
                let ui = ui.clone();
                let target = target.clone();
                // Decode off the UI thread; text copied meanwhile is ignored.
                spawn("shelf-screenshot", move || {
                    let Some(snapshot) = read_clipboard_now() else { return };
                    if snapshot.excluded || snapshot.image.is_none() {
                        return;
                    }
                    let _ = cloudwind_shelf_ui::slint::invoke_from_event_loop(disarm);
                    store_screenshot(&runtime, &ui, target, capture_input(snapshot));
                });
            }))
        };
        let arm = match arm {
            Ok(arm) => arm,
            Err(error) => {
                set_screenshot_armed(false);
                runtime.record_error(format!("Screenshot shortcut unavailable: {error}"));
                return;
            }
        };
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(250), || {
            let done = ARMED.with_borrow_mut(|armed| {
                let Some(armed) = armed.as_mut() else {
                    return false;
                };
                if armed.started.elapsed() > ARM_TIMEOUT {
                    return true;
                }
                if screen_clip_in_foreground() {
                    armed.overlay_seen = true;
                    armed.overlay_gone_at = None;
                    return false;
                }
                if !armed.overlay_seen {
                    return false;
                }
                let gone = *armed.overlay_gone_at.get_or_insert_with(Instant::now);
                gone.elapsed() > CANCEL_GRACE
            });
            if done {
                disarm();
            }
        });
        ARMED.with_borrow_mut(|armed| {
            *armed = Some(Armed {
                _arm: arm,
                _timer: timer,
                started: Instant::now(),
                overlay_seen: false,
                overlay_gone_at: None,
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// A scripted clipboard. Nothing here touches the real clipboard or sends input.
    #[derive(Default)]
    struct Fake {
        window: Option<ForegroundWindow>,
        can_inject: bool,
        clipboard: RefCell<Option<&'static str>>,
        primary: Option<&'static str>,
        /// What the focused app puts on the clipboard for Ctrl+C (`None`: nothing selected).
        selected: Option<&'static str>,
        restorable: bool,
        /// Another app writes the clipboard right after our copy.
        interloper: bool,
        sequence: Cell<u64>,
        log: RefCell<Vec<String>>,
    }

    fn text(value: &str) -> ClipboardSnapshot {
        ClipboardSnapshot {
            text: Some(value.into()),
            ..ClipboardSnapshot::default()
        }
    }

    impl Fake {
        fn log(&self, entry: impl Into<String>) {
            self.log.borrow_mut().push(entry.into());
        }
    }

    impl Selection for Fake {
        type Saved = Option<&'static str>;

        fn foreground(&self) -> Option<ForegroundWindow> {
            self.window.clone()
        }

        fn can_inject(&self) -> bool {
            self.can_inject
        }

        fn release_hotkey_modifiers(&self, wanted: Modifiers) {
            self.log(format!("release alt={} shift={}", wanted.alt, wanted.shift));
        }

        fn save(&self) -> Option<Self::Saved> {
            self.log("save");
            self.restorable.then(|| *self.clipboard.borrow())
        }

        fn copy_and_wait(&self) -> bool {
            self.log("copy");
            let Some(selected) = self.selected else {
                return false;
            };
            *self.clipboard.borrow_mut() = Some(selected);
            self.sequence.set(self.sequence.get() + 1);
            true
        }

        fn read_clipboard(&self) -> Option<ClipboardSnapshot> {
            let snapshot = self.clipboard.borrow().map(text).unwrap_or_default();
            if self.interloper {
                self.sequence.set(self.sequence.get() + 1);
            }
            Some(snapshot)
        }

        fn read_primary(&self) -> Option<ClipboardSnapshot> {
            self.primary.map(text)
        }

        fn sequence(&self) -> u64 {
            let value = self.sequence.get();
            // The interloper's write lands between our read and the restore check.
            if self.interloper && !self.log.borrow().iter().any(|e| e == "seq") {
                self.log("seq");
                self.sequence.set(value + 1);
            }
            value
        }

        fn restore(&self, saved: &Self::Saved) -> bool {
            self.log("restore");
            *self.clipboard.borrow_mut() = *saved;
            true
        }
    }

    fn app(terminal: bool, input_blocked: bool) -> Option<ForegroundWindow> {
        Some(ForegroundWindow {
            id: 1,
            pid: 2,
            name: "app".into(),
            terminal,
            input_blocked,
        })
    }

    fn hotkey() -> Modifiers {
        Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::default()
        }
    }

    #[test]
    fn copies_the_selection_and_restores_the_clipboard() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("previous")),
            selected: Some("selected"),
            restorable: true,
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey(), true);
        assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("selected"));
        assert!(grabbed.copied && grabbed.restored);
        assert_eq!(*fake.clipboard.borrow(), Some("previous"));
        assert_eq!(
            *fake.log.borrow(),
            ["release alt=true shift=true", "save", "copy", "restore"]
        );
    }

    #[test]
    fn restore_off_leaves_captured_selection_on_clipboard() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("previous")),
            selected: Some("selected"),
            restorable: true,
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey(), false);
        assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("selected"));
        assert!(grabbed.copied && !grabbed.restored);
        assert_eq!(*fake.clipboard.borrow(), Some("selected"));
        assert_eq!(
            *fake.log.borrow(),
            ["release alt=true shift=true", "copy"]
        );
    }

    #[test]
    fn unsafe_clipboard_is_left_with_the_copy() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("office object")),
            selected: Some("selected"),
            restorable: false,
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey(), true);
        assert!(grabbed.copied && !grabbed.restored);
        assert_eq!(*fake.clipboard.borrow(), Some("selected"));
    }

    #[test]
    fn a_newer_clipboard_write_is_never_overwritten() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("previous")),
            selected: Some("selected"),
            restorable: true,
            interloper: true,
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey(), true);
        assert!(grabbed.copied && !grabbed.restored);
        assert!(!fake.log.borrow().iter().any(|entry| entry == "restore"));
    }

    #[test]
    fn nothing_selected_captures_the_clipboard_without_touching_it() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("on clipboard")),
            restorable: true,
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey(), true);
        assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("on clipboard"));
        assert!(!grabbed.copied && !grabbed.restored);
        assert!(!fake.log.borrow().iter().any(|entry| entry == "restore"));
    }

    #[test]
    fn terminals_and_blocked_apps_get_no_synthetic_copy() {
        for (window, can_inject) in [
            (app(true, false), true),
            (app(false, true), true),
            (app(false, false), false),
        ] {
            let fake = Fake {
                window,
                can_inject,
                clipboard: RefCell::new(Some("on clipboard")),
                primary: Some("highlighted"),
                selected: Some("never"),
                restorable: true,
                ..Fake::default()
            };
            let grabbed = grab(&fake, hotkey(), true);
            // PRIMARY (X11 / Wayland highlight) wins over the clipboard when it has text.
            assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("highlighted"));
            assert!(fake.log.borrow().is_empty(), "{:?}", fake.log.borrow());
        }
        // Without a primary selection the current clipboard is used.
        let fake = Fake {
            window: app(true, false),
            can_inject: true,
            clipboard: RefCell::new(Some("on clipboard")),
            ..Fake::default()
        };
        assert_eq!(
            grab(&fake, hotkey(), true).snapshot.unwrap().text.as_deref(),
            Some("on clipboard")
        );
    }

    #[test]
    fn keyboard_paste_needs_the_same_app_and_clipboard() {
        let front = app(false, false).unwrap();
        assert!(may_paste(&front, Some(1), 7, 7));
        // Another window came to the front, or the clipboard changed since the pick.
        assert!(!may_paste(&front, Some(9), 7, 7));
        assert!(!may_paste(&front, None, 7, 7));
        assert!(!may_paste(&front, Some(1), 8, 7));
        // Terminals and elevated apps stay copy-only.
        assert!(!may_paste(&app(true, false).unwrap(), Some(1), 7, 7));
        assert!(!may_paste(&app(false, true).unwrap(), Some(1), 7, 7));
    }

    #[test]
    fn outcomes_map_to_feedback() {
        assert_eq!(
            result_of(Ok(CaptureOutcome::Skipped(SkipReason::Empty)), false),
            CaptureResult::Nothing
        );
        assert_eq!(
            result_of(Ok(CaptureOutcome::Skipped(SkipReason::ExcludedByFormat)), false),
            CaptureResult::Private
        );
        assert_eq!(
            result_of(
                Ok(CaptureOutcome::Skipped(SkipReason::BlocklistedApp("1password".into()))),
                false
            ),
            CaptureResult::Private
        );
        assert!(matches!(
            result_of(Err(anyhow::anyhow!("disk full")), true),
            CaptureResult::Failed(_)
        ));
    }

    #[derive(Default)]
    struct FakePasteLast {
        stored: RefCell<std::collections::HashMap<String, &'static str>>,
        clipboard: RefCell<Option<&'static str>>,
        window: Option<ForegroundWindow>,
        foreground_now: Option<isize>,
        can_inject: bool,
        restorable: bool,
        interloper_after_paste: bool,
        paste_ok: bool,
        sequence: Cell<u64>,
        log: RefCell<Vec<String>>,
    }

    impl FakePasteLast {
        fn log(&self, entry: impl Into<String>) {
            self.log.borrow_mut().push(entry.into());
        }
    }

    impl PasteLastOps for FakePasteLast {
        type Saved = Option<&'static str>;
        type Watch = u64;

        fn item_exists(&self, id: &ItemId) -> bool {
            self.stored.borrow().contains_key(&id.0)
        }

        fn copy_item(&self, id: &ItemId) -> Result<(), String> {
            self.log(format!("copy:{}", id.0));
            let text = self
                .stored
                .borrow()
                .get(&id.0)
                .copied()
                .ok_or_else(|| "Item not found".to_owned())?;
            *self.clipboard.borrow_mut() = Some(text);
            self.sequence.set(self.sequence.get() + 1);
            Ok(())
        }

        fn foreground(&self) -> Option<ForegroundWindow> {
            self.window.clone()
        }

        fn foreground_id(&self) -> Option<isize> {
            self.foreground_now.or_else(|| self.window.as_ref().map(|w| w.id))
        }

        fn can_inject(&self) -> bool {
            self.can_inject
        }

        fn release_hotkey_modifiers(&self, wanted: Modifiers) {
            self.log(format!("release alt={} shift={}", wanted.alt, wanted.shift));
        }

        fn save(&self) -> Option<Self::Saved> {
            self.log("save");
            self.restorable.then(|| *self.clipboard.borrow())
        }

        fn start_watch(&self) -> Self::Watch {
            self.sequence.get()
        }

        fn watch_changed(&self, watch: &mut Self::Watch) -> bool {
            self.sequence.get() != *watch
        }

        fn send_paste(&self) -> bool {
            self.log("paste");
            self.paste_ok
        }

        fn sleep(&self, duration: Duration) {
            self.log(format!("sleep:{}ms", duration.as_millis()));
            if self.interloper_after_paste {
                *self.clipboard.borrow_mut() = Some("from-other-app");
                self.sequence.set(self.sequence.get() + 1);
            }
        }

        fn restore(&self, saved: &Self::Saved) -> bool {
            self.log("restore");
            *self.clipboard.borrow_mut() = *saved;
            true
        }
    }

    #[test]
    fn paste_last_handles_empty_and_deleted_items_without_touching_clipboard() {
        let fake = FakePasteLast {
            clipboard: RefCell::new(Some("user ctrl-c")),
            window: app(false, false),
            can_inject: true,
            restorable: true,
            paste_ok: true,
            ..FakePasteLast::default()
        };
        assert_eq!(
            execute_paste_last(&fake, None, hotkey(), true),
            PasteLastOutcome::NothingYet
        );
        assert_eq!(
            execute_paste_last(&fake, Some(&ItemId("deleted-id".into())), hotkey(), true),
            PasteLastOutcome::Missing
        );
        assert_eq!(*fake.clipboard.borrow(), Some("user ctrl-c"));
        assert!(fake.log.borrow().is_empty());
    }

    #[test]
    fn paste_last_pastes_captured_item_and_restores_prior_clipboard() {
        let id = ItemId("cap-1".into());
        let fake = FakePasteLast {
            stored: RefCell::new(std::collections::HashMap::from([(
                id.0.clone(),
                "captured snippet",
            )])),
            clipboard: RefCell::new(Some("regular ctrl-c")),
            window: app(false, false),
            can_inject: true,
            restorable: true,
            paste_ok: true,
            ..FakePasteLast::default()
        };
        assert_eq!(
            execute_paste_last(&fake, Some(&id), hotkey(), true),
            PasteLastOutcome::Pasted { restored: true }
        );
        assert_eq!(*fake.clipboard.borrow(), Some("regular ctrl-c"));
        assert_eq!(
            *fake.log.borrow(),
            [
                "release alt=true shift=true",
                "save",
                "copy:cap-1",
                "paste",
                "sleep:200ms",
                "restore",
            ]
        );
    }

    #[test]
    fn paste_last_respects_restore_off_and_interloper_guard() {
        let id = ItemId("cap-2".into());
        // Restore toggle off -> does not save or restore.
        let off = FakePasteLast {
            stored: RefCell::new(std::collections::HashMap::from([(
                id.0.clone(),
                "captured snippet",
            )])),
            clipboard: RefCell::new(Some("regular ctrl-c")),
            window: app(false, false),
            can_inject: true,
            restorable: true,
            paste_ok: true,
            ..FakePasteLast::default()
        };
        assert_eq!(
            execute_paste_last(&off, Some(&id), hotkey(), false),
            PasteLastOutcome::Pasted { restored: false }
        );
        assert_eq!(*off.clipboard.borrow(), Some("captured snippet"));
        assert!(!off.log.borrow().iter().any(|e| e == "save" || e == "restore"));

        // Interloper writes to clipboard during paste delivery -> restore aborted.
        let interloper = FakePasteLast {
            stored: RefCell::new(std::collections::HashMap::from([(
                id.0.clone(),
                "captured snippet",
            )])),
            clipboard: RefCell::new(Some("regular ctrl-c")),
            window: app(false, false),
            can_inject: true,
            restorable: true,
            interloper_after_paste: true,
            paste_ok: true,
            ..FakePasteLast::default()
        };
        assert_eq!(
            execute_paste_last(&interloper, Some(&id), hotkey(), true),
            PasteLastOutcome::Pasted { restored: false }
        );
        assert_eq!(*interloper.clipboard.borrow(), Some("from-other-app"));
        assert!(!interloper.log.borrow().iter().any(|e| e == "restore"));
    }

    #[test]
    fn paste_last_falls_back_to_copy_only_when_blocked_terminal_or_focus_changed() {
        let id = ItemId("cap-3".into());
        for (window, can_inject, foreground_now) in [
            (app(true, false), true, None),
            (app(false, true), true, None),
            (app(false, false), false, None),
            (app(false, false), true, Some(99)),
        ] {
            let fake = FakePasteLast {
                stored: RefCell::new(std::collections::HashMap::from([(
                    id.0.clone(),
                    "captured snippet",
                )])),
                clipboard: RefCell::new(Some("regular ctrl-c")),
                window,
                foreground_now,
                can_inject,
                restorable: true,
                paste_ok: true,
                ..FakePasteLast::default()
            };
            assert_eq!(
                execute_paste_last(&fake, Some(&id), hotkey(), true),
                PasteLastOutcome::CopiedOnly
            );
            assert_eq!(*fake.clipboard.borrow(), Some("captured snippet"));
            assert!(!fake.log.borrow().iter().any(|e| e == "paste" || e == "restore"));
        }
    }
}
