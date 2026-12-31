//! What the capture and screenshot shortcuts do (docs/research/FAST_CAPTURE_RETRIEVE.md §3).
//!
//! **Capture selection.** On a short-lived thread: wait for the shortcut's own modifiers to be
//! released, send the copy chord, wait for the clipboard to change, read it, and store what was
//! copied. Terminals (Windows, X11) never get a synthetic Ctrl+C, and nothing is injected where
//! input cannot be (Wayland, an elevated app under UIPI, macOS without Accessibility): the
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
    CategoryId,
};

use crate::{
    runtime::Runtime,
    shelf_runtime::{CaptureFeedback, CaptureResult, ShelfUiHandle},
    shelf_services::{begin_shortcut_capture, capture_input},
};

/// How long the copied content may take to reach the clipboard.
const COPY_WAIT: Duration = Duration::from_millis(300);
/// Let apps that publish formats in several steps (Electron, Office) finish.
const COPY_SETTLE: Duration = Duration::from_millis(40);
/// How long the shortcut's own modifiers may stay held before key-ups are synthesized.
const MODIFIER_WAIT: Duration = Duration::from_millis(150);
/// Brief settle after synthesizing paste during Alt+Enter keep-open before re-focusing the
/// shelf window.
const KEEP_OPEN_SETTLE_WAIT: Duration = Duration::from_millis(120);

/// The OS operations the capture flow needs; [`OsSelection`] in production, fakes in tests.
pub(crate) trait Selection {
    fn foreground(&self) -> Option<ForegroundWindow>;
    fn can_inject(&self) -> bool;
    fn release_hotkey_modifiers(&self, wanted: Modifiers);
    /// Send the copy chord and wait for the clipboard to change. `false`: nothing was copied.
    fn copy_and_wait(&self) -> bool;
    fn read_clipboard(&self) -> Option<ClipboardSnapshot>;
    fn read_primary(&self) -> Option<ClipboardSnapshot>;
}

/// What [`grab`] got.
#[derive(Debug, Default)]
#[cfg_attr(not(test), allow(dead_code))] // `copied` is asserted by the tests.
pub(crate) struct Grabbed {
    pub(crate) snapshot: Option<ClipboardSnapshot>,
    /// A synthetic copy changed the clipboard.
    pub(crate) copied: bool,
}

fn has_content(snapshot: &ClipboardSnapshot) -> bool {
    snapshot.excluded
        || snapshot.text.as_deref().is_some_and(|text| !text.trim().is_empty())
        || !snapshot.files.is_empty()
        || snapshot.image.is_some()
        || snapshot.html.as_deref().is_some_and(|html| !html.trim().is_empty())
}

/// Get the user's selection (see module docs).
pub(crate) fn grab<S: Selection>(selection: &S, hotkey: Modifiers) -> Grabbed {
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
    if !selection.copy_and_wait() {
        // Nothing selected, or the app ignores the copy chord: the clipboard is untouched.
        return fallback();
    }
    let snapshot = selection.read_clipboard();
    Grabbed {
        snapshot,
        copied: true,
    }
}

/// The real OS selection ([`cloudwind_platform::selection`]).
pub(crate) struct OsSelection;

impl Selection for OsSelection {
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
            CaptureResult::Failed("Couldn't save this. Try again".into())
        }
        Ok(CaptureOutcome::Skipped(reason)) => match reason {
            SkipReason::ExcludedByFormat | SkipReason::BlocklistedApp(_) => CaptureResult::Private,
            SkipReason::Empty | SkipReason::DuplicateGrainDictation => CaptureResult::Nothing,
            SkipReason::TextTooLarge { .. } => CaptureResult::Failed("This text is too long to save".into()),
            _ => CaptureResult::Failed("Couldn't save this. Try again".into()),
        },
        Err(error) => CaptureResult::Failed(cloudwind_shelf_core::plain_message(&error)),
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
        result: CaptureResult::Failed("This collection was deleted".into()),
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
        let grabbed = grab(&OsSelection, hotkey);
        let result = match grabbed.snapshot {
            Some(snapshot) => result_of(gate.capture(capture_input(snapshot), target.clone()), false),
            None => CaptureResult::Failed("Another app is using the clipboard. Try again".into()),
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
/// `Alt+Enter` to keep the shelf open and reclaim keyboard focus after pasting).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PasteActionKind {
    PlainText,
    PrimaryType,
    LatestLocal,
    LatestRemote,
}

#[derive(Debug, PartialEq, Eq)]
enum PrimaryClipboard {
    Files(Vec<std::path::PathBuf>),
    KeepImage,
    Text(String),
}

fn plain_text_from_snapshot(snapshot: &ClipboardSnapshot) -> Option<String> {
    if snapshot.excluded {
        return None;
    }
    if let Some(text) = snapshot.text.as_deref().filter(|t| !t.is_empty()) {
        return Some(text.to_owned());
    }
    if let Some(html) = snapshot.html.as_deref() {
        let plain = cloudwind_shelf_core::capture::html_to_plain_text(html);
        if !plain.trim().is_empty() {
            return Some(plain);
        }
    }
    if !snapshot.files.is_empty() {
        let joined = snapshot
            .files
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}

fn primary_from_snapshot(snapshot: &ClipboardSnapshot) -> Option<PrimaryClipboard> {
    if snapshot.excluded {
        return None;
    }
    if !snapshot.files.is_empty() {
        return Some(PrimaryClipboard::Files(snapshot.files.clone()));
    }
    if snapshot.image.is_some() {
        return Some(PrimaryClipboard::KeepImage);
    }
    plain_text_from_snapshot(snapshot).map(PrimaryClipboard::Text)
}

fn pick_latest_by_origin<'a>(
    items: &'a [cloudwind_shelf_core::Item],
    local: bool,
    now: u64,
    is_unlocked: impl Fn(&cloudwind_shelf_core::ItemId) -> bool,
) -> Option<&'a cloudwind_shelf_core::Item> {
    items.iter().find(|item| {
        let is_local = item.origin.is_local();
        is_local == local
            && !item.effective_expires_at().is_some_and(|at| at <= now)
            && (!item.secret_concealed || is_unlocked(&item.id))
    })
}

/// Global paste actions (Paste as plain text, Paste primary type only, Paste latest local / remote).
pub(crate) fn paste_action(
    runtime: &Arc<Runtime>,
    kind: PasteActionKind,
    hotkey: Modifiers,
    ui: &Arc<dyn ShelfUiHandle>,
) {
    let runtime = runtime.clone();
    let ui = ui.clone();
    spawn("shelf-paste-action", move || {
        use cloudwind_platform::selection as sel;
        use cloudwind_shelf_core::{Query, ShelfApi};

        let ready = match kind {
            PasteActionKind::PlainText => sel::read_clipboard_now()
                .and_then(|snap| plain_text_from_snapshot(&snap))
                .is_some_and(|text| cloudwind_platform::set_clipboard_text(&text).is_ok()),
            PasteActionKind::PrimaryType => match sel::read_clipboard_now()
                .and_then(|snap| primary_from_snapshot(&snap))
            {
                Some(PrimaryClipboard::Files(files)) => {
                    cloudwind_platform::set_clipboard_files(&files).is_ok()
                }
                Some(PrimaryClipboard::KeepImage) => true,
                Some(PrimaryClipboard::Text(text)) => {
                    cloudwind_platform::set_clipboard_text(&text).is_ok()
                }
                None => false,
            },
            PasteActionKind::LatestLocal | PasteActionKind::LatestRemote => {
                let Some(api) = runtime.shelf_api() else {
                    return;
                };
                let local = kind == PasteActionKind::LatestLocal;
                let now = cloudwind_shelf_core::now_secs();
                let store = api.store();
                let mut found = None;
                let mut offset = 0usize;
                const PAGE: usize = 64;
                while offset < 512 {
                    let page = store.list(&Query::All, PAGE, offset);
                    if page.is_empty() {
                        break;
                    }
                    if let Some(item) =
                        pick_latest_by_origin(&page, local, now, |id| api.secret_unlocked(id))
                    {
                        found = Some(item.id.clone());
                        break;
                    }
                    if page.len() < PAGE {
                        break;
                    }
                    offset += page.len();
                }
                found.is_some_and(|id| api.copy_to_clipboard(&id).is_ok())
            }
        };
        let problem = if !ready {
            match kind {
                PasteActionKind::PlainText => "No text to paste",
                PasteActionKind::PrimaryType => "Nothing to paste",
                PasteActionKind::LatestLocal => "Nothing copied on this computer yet",
                PasteActionKind::LatestRemote => "Nothing from your other devices yet",
            }
        } else if !sel::can_inject_input() {
            // It is on the clipboard, only this app does not take keys from Slipstream.
            if cfg!(target_os = "macos") {
                "Copied. Press ⌘V to paste"
            } else {
                "Copied. Press Ctrl+V to paste"
            }
        } else {
            ""
        };
        if !problem.is_empty() {
            ui.capture_feedback(CaptureFeedback {
                target: None,
                target_name: String::new(),
                result: CaptureResult::Failed(problem.into()),
            });
            return;
        }
        sel::wait_modifiers_released(
            hotkey,
            MODIFIER_WAIT,
            sel::held_modifiers,
            thread::sleep,
            sel::release_modifiers,
        );
        let _ = sel::send_paste();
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
            result: CaptureResult::Failed({
                runtime.record_error(format!("Screenshot failed: {error}"));
                "Couldn't take a screenshot. Try again".into()
            }),
        }),
    }
}

#[cfg(target_os = "linux")]
fn linux_screenshot(runtime: &Arc<Runtime>, ui: &Arc<dyn ShelfUiHandle>, target: Option<CategoryId>) {
    use std::sync::atomic::{AtomicU32, Ordering};
    /// The copy GNOME puts on the clipboard can be read a moment after the file arrived.
    const CLIPBOARD_COPY: std::time::Duration = std::time::Duration::from_millis(1500);
    static LATEST: AtomicU32 = AtomicU32::new(0);
    let this = LATEST.fetch_add(1, Ordering::AcqRel) + 1;
    crate::shelf_services::set_screenshot_armed(true);
    let shot = crate::shelf_ui::portal_screenshot();
    let taken = matches!(shot, Ok(Some(_)));
    match shot {
        // Copied into the shelf; the portal's file (e.g. ~/Pictures/Screenshots) stays.
        Ok(Some(path)) => {
            store_screenshot(runtime, ui, target, file_input(&path));
        }
        Ok(None) => {}
        Err(error) => ui.capture_feedback(CaptureFeedback {
            target,
            target_name: String::new(),
            result: CaptureResult::Failed({
                runtime.record_error(format!("Screenshot unavailable: {error:#}"));
                "Couldn't take a screenshot. Try again".into()
            }),
        }),
    }
    if taken {
        std::thread::sleep(CLIPBOARD_COPY);
    }
    // A newer screenshot is still waiting for its picture.
    if LATEST.load(Ordering::Acquire) == this {
        crate::shelf_services::set_screenshot_armed(false);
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
                result: CaptureResult::Failed({
                    runtime.record_error(format!("Snipping Tool unavailable: {error}"));
                    "Couldn't open the Snipping Tool".into()
                }),
            });
            return;
        }
        set_screenshot_armed(true);
        let arm = {
            let runtime = runtime.clone();
            let ui = ui.clone();
            let target = target.clone();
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
                ui.capture_feedback(CaptureFeedback {
                    target,
                    target_name: String::new(),
                    result: CaptureResult::Failed(
                        "This screenshot won't be added. Try again".into(),
                    ),
                });
                return;
            }
        };
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(250), || {
            let done = ARMED.with_borrow_mut(|armed| {
                let Some(armed) = armed.as_mut() else {
                    return false;
                };
                // Taking long to choose the area is not giving up.
                if screen_clip_in_foreground() {
                    armed.overlay_seen = true;
                    armed.overlay_gone_at = None;
                    return false;
                }
                if armed.started.elapsed() > ARM_TIMEOUT && !armed.overlay_seen {
                    return true;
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
    use std::cell::RefCell;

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
        fn foreground(&self) -> Option<ForegroundWindow> {
            self.window.clone()
        }

        fn can_inject(&self) -> bool {
            self.can_inject
        }

        fn release_hotkey_modifiers(&self, wanted: Modifiers) {
            self.log(format!("release alt={} shift={}", wanted.alt, wanted.shift));
        }

        fn copy_and_wait(&self) -> bool {
            self.log("copy");
            let Some(selected) = self.selected else {
                return false;
            };
            *self.clipboard.borrow_mut() = Some(selected);
            true
        }

        fn read_clipboard(&self) -> Option<ClipboardSnapshot> {
            let snapshot = self.clipboard.borrow().map(text).unwrap_or_default();
            Some(snapshot)
        }

        fn read_primary(&self) -> Option<ClipboardSnapshot> {
            self.primary.map(text)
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
    fn copies_the_selection_to_capture() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("previous")),
            selected: Some("selected"),
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey());
        assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("selected"));
        assert!(grabbed.copied);
        assert_eq!(*fake.clipboard.borrow(), Some("selected"));
        assert_eq!(
            *fake.log.borrow(),
            ["release alt=true shift=true", "copy"]
        );
    }

    #[test]
    fn nothing_selected_captures_the_clipboard_without_touching_it() {
        let fake = Fake {
            window: app(false, false),
            can_inject: true,
            clipboard: RefCell::new(Some("on clipboard")),
            ..Fake::default()
        };
        let grabbed = grab(&fake, hotkey());
        assert_eq!(grabbed.snapshot.unwrap().text.as_deref(), Some("on clipboard"));
        assert!(!grabbed.copied);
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
                ..Fake::default()
            };
            let grabbed = grab(&fake, hotkey());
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
            grab(&fake, hotkey()).snapshot.unwrap().text.as_deref(),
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

    #[test]
    fn paste_actions_extract_plain_text_primary_type_and_local_vs_remote_items() {
        // 1. Plain text strips HTML and respects excluded flag.
        let html_only = ClipboardSnapshot {
            html: Some("<p>Hello <b>world</b></p>".into()),
            ..Default::default()
        };
        assert_eq!(plain_text_from_snapshot(&html_only).as_deref(), Some("Hello world"));

        let excluded = ClipboardSnapshot {
            text: Some("secret-pw".into()),
            excluded: true,
            ..Default::default()
        };
        assert_eq!(plain_text_from_snapshot(&excluded), None);
        assert_eq!(primary_from_snapshot(&excluded), None);

        // 2. Primary type prefers Files > Image > Text.
        let files_and_text = ClipboardSnapshot {
            files: vec![std::path::PathBuf::from("photo.png")],
            text: Some("photo.png".into()),
            html: Some("<a href='file:///photo.png'>photo</a>".into()),
            ..Default::default()
        };
        assert_eq!(
            primary_from_snapshot(&files_and_text),
            Some(PrimaryClipboard::Files(vec![std::path::PathBuf::from("photo.png")]))
        );

        let image_and_html = ClipboardSnapshot {
            image: Some(cloudwind_platform::Image {
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 255],
            }),
            html: Some("<img src='x'>".into()),
            ..Default::default()
        };
        assert_eq!(primary_from_snapshot(&image_and_html), Some(PrimaryClipboard::KeepImage));

        let rich_text = ClipboardSnapshot {
            text: Some("Hello".into()),
            html: Some("<b>Hello</b>".into()),
            ..Default::default()
        };
        assert_eq!(
            primary_from_snapshot(&rich_text),
            Some(PrimaryClipboard::Text("Hello".into()))
        );

        // 3. Latest local vs remote item skips expired items and locked secrets.
        use cloudwind_shelf_core::{Item, ItemId, Kind, Lane, Origin, Payload};
        let make = |id: &str, device: &str, expires_at: Option<u64>, secret: bool| Item {
            id: ItemId(id.into()),
            lane: Lane::Clipboard,
            kind: Kind::Text,
            payload: Payload::Text(id.into()),
            created_at: 100,
            last_used_at: None,
            expires_at,
            favorite: false,
            category: None,
            categories: Vec::new(),
            origin: if device == Origin::THIS_PC {
                Origin::pc(None)
            } else {
                Origin::device(device)
            },
            thumb: None,
            link_meta: None,
            has_rich: false,
            custom_title: None,
            secret_kind: None,
            secret_concealed: secret,
            hidden_from_history: false,
        };
        let items = vec![
            make("locked-local", Origin::THIS_PC, None, true),
            make("expired-remote", "Pixel 9", Some(50), false),
            make("fresh-remote", "Pixel 9", Some(200), false),
            make("plain-local", Origin::THIS_PC, None, false),
        ];
        assert_eq!(
            pick_latest_by_origin(&items, true, 100, |_| false).map(|i| i.id.0.as_str()),
            Some("plain-local")
        );
        assert_eq!(
            pick_latest_by_origin(&items, true, 100, |id| id.0 == "locked-local")
                .map(|i| i.id.0.as_str()),
            Some("locked-local")
        );
        assert_eq!(
            pick_latest_by_origin(&items, false, 100, |_| false).map(|i| i.id.0.as_str()),
            Some("fresh-remote")
        );
    }
}
