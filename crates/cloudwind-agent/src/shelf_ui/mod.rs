//! Desktop shelf lifecycle and commands shared by the native hosts.

use std::cell::Cell;

use cloudwind_platform::{Edge, HoverWindowState, IncomingDrag};
use cloudwind_shelf_core::{SendHandle, ShelfApi, ShelfAppearance, ShelfEdge};
use cloudwind_shelf_ui::{ShelfController, ThemeMode};

use crate::{
    outbox::Outgoing,
    runtime::trim_memory,
    shelf_api::AgentShelfApi,
    shelf_runtime::{BatchTransferUpdate, IncomingPairNotice, ShelfUiHandle, ShowReason},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as native;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as native;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_portal;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod notch_presenter;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod paste_stack_host;
#[cfg(target_os = "linux")]
pub(crate) use linux_portal::portal_screenshot;
#[cfg(target_os = "linux")]
use linux as native;

pub(crate) use native::{select_backend, DesktopShelf};

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn update_hotkey(
    patch: crate::runtime::SettingsPatch,
) -> anyhow::Result<crate::runtime::SettingsSnapshot> {
    let (send, receive) = std::sync::mpsc::channel();
    cloudwind_shelf_ui::slint::invoke_from_event_loop(move || {
        let _ = send.send(native::update_hotkey(patch));
    })?;
    receive.recv()?
}

enum Command {
    Show(ShowReason),
    Hide,
    Toggle,
    Drag,
    /// The Paste Stack shortcut (see [`ShelfUiHandle::toggle_paste_stack`]).
    PasteStack,
    /// Pin the shelf open for live customization preview, or release it.
    KeepOpen(bool),
    /// Temporarily suspend or resume global OS hotkeys while recording a shortcut.
    SuspendShortcuts(bool),
}

pub(crate) struct SlintShelfUi;

impl ShelfUiHandle for SlintShelfUi {
    fn show(&self, reason: ShowReason) {
        native::dispatch(Command::Show(reason));
    }

    fn hide(&self) {
        native::dispatch(Command::Hide);
    }

    fn toggle(&self) {
        native::dispatch(Command::Toggle);
    }

    fn enter_drag_mode(&self) {
        native::dispatch(Command::Drag);
    }

    fn batch_update(&self, update: BatchTransferUpdate) {
        #[cfg(windows)]
        windows::dispatch_batch(update);
        #[cfg(not(windows))]
        let _ = update;
    }

    fn capture_feedback(&self, feedback: crate::shelf_runtime::CaptureFeedback) {
        native::dispatch_feedback(feedback);
    }

    fn incoming_pair(&self, notice: Option<IncomingPairNotice>) {
        native::dispatch_pair(notice);
    }

    fn cloud_device_request(&self, name: String) {
        native::dispatch_device_request(name);
    }

    fn toggle_paste_stack(&self) {
        native::dispatch(Command::PasteStack);
    }

    fn set_keep_open(&self, enabled: bool) {
        native::dispatch(Command::KeepOpen(enabled));
    }

    fn set_shortcuts_suspended(&self, suspended: bool) {
        native::dispatch(Command::SuspendShortcuts(suspended));
    }

    fn hover_window_state(&self) -> HoverWindowState {
        native::hover_window_state()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WindowState {
    #[default]
    Hidden,
    Mapped,
    Open,
}

#[derive(Default)]
struct Visibility(Cell<WindowState>);

impl Visibility {
    fn is_open(&self) -> bool {
        self.0.get() == WindowState::Open
    }

    fn is_mapped(&self) -> bool {
        self.0.get() != WindowState::Hidden
    }

    fn map(&self) -> bool {
        if self.is_mapped() {
            return false;
        }
        self.0.set(WindowState::Mapped);
        true
    }

    fn open(&self) {
        self.0.set(WindowState::Open);
    }

    fn begin_hide(&self) -> bool {
        if !self.is_open() {
            return false;
        }
        self.0.set(WindowState::Mapped);
        true
    }

    fn unmap(&self) -> bool {
        self.0.replace(WindowState::Hidden) != WindowState::Hidden
    }
}

fn finish_hide(
    controller: &ShelfController,
    api: &impl ShelfApi,
    release_buffer: impl FnOnce(),
    refresh_inputs: impl FnOnce(),
) {
    release_buffer();
    controller.suspend();
    api.store().release_memory();
    refresh_inputs();
    trim_memory();
    // A pairing code made way for the shelf: show it again.
    native::resume_pair();
}

/// What the notch scheduler needs for `notice`; `None` also for a malformed code.
fn pair_for_notch(
    notice: Option<&IncomingPairNotice>,
) -> Option<(String, cloudwind_shelf_ui::PairCode, std::time::Duration)> {
    let notice = notice?;
    let code = cloudwind_shelf_ui::PairCode::parse(&notice.code)?;
    Some((notice.name.clone(), code, notice.expires_in))
}

/// With the shelf open the code is a toast; the notch takes over once the shelf closes.
fn pair_toast(pair: &(String, cloudwind_shelf_ui::PairCode, std::time::Duration)) -> String {
    let notice = cloudwind_shelf_ui::StatusNotice::PairCode(pair.1);
    let (text, _) = cloudwind_shelf_ui::status_notch_text(notice, &pair.0);
    format!("{text}: {}", pair.1.grouped())
}

fn platform_edge(edge: ShelfEdge) -> Edge {
    match edge {
        ShelfEdge::Top => Edge::Top,
        ShelfEdge::Bottom => Edge::Bottom,
        ShelfEdge::Left => Edge::Left,
        ShelfEdge::Right => Edge::Right,
    }
}

/// Resolve the shelf's active [`ThemeMode`] from the user's [`ShelfAppearance`] setting and
/// the OS's current light-mode preference.
pub(super) fn resolve_theme(appearance: ShelfAppearance, system_prefers_light: bool) -> ThemeMode {
    match appearance {
        ShelfAppearance::Dark => ThemeMode::Dark,
        ShelfAppearance::Light => ThemeMode::Light,
        ShelfAppearance::System => {
            if system_prefers_light {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            }
        }
    }
}

/// Native logical-pixel gap between the screen edge and a floating shelf.
/// macOS uses a tighter 10pt popover offset (Control Center / menu bar style);
/// Windows 11 and Linux X11 use a 12px floating panel inset.
pub(super) const fn default_edge_gap_logical() -> f32 {
    #[cfg(target_os = "macos")]
    {
        10.0
    }
    #[cfg(not(target_os = "macos"))]
    {
        12.0
    }
}

fn drop_input(
    incoming: IncomingDrag,
    source: Option<cloudwind_shelf_core::SourceApp>,
) -> cloudwind_shelf_core::capture::CaptureInput {
    use cloudwind_shelf_core::capture::{CaptureFile, CaptureImage, CaptureInput};

    CaptureInput {
        source,
        files: incoming
            .files
            .into_iter()
            .map(CaptureFile::from_disk)
            .collect(),
        text: incoming.url.or(incoming.text),
        image: incoming.image.map(|image| CaptureImage {
            width: image.width,
            height: image.height,
            rgba: image.rgba,
        }),
        ..Default::default()
    }
}

fn send_drop(
    api: &AgentShelfApi,
    incoming: IncomingDrag,
    device: cloudwind_shelf_core::DeviceId,
) -> cloudwind_shelf_core::Result<SendHandle> {
    let input = drop_input(incoming, None);
    let items = if !input.files.is_empty() {
        outgoing_files(&input)
    } else if let Some(image) = input.image {
        vec![Outgoing::Png(
            cloudwind_shelf_core::capture::encode_rgba_to_png(&image)?,
        )]
    } else {
        input
            .text
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                if cloudwind_shelf_core::detect_kind(&text) == cloudwind_shelf_core::Kind::Link {
                    Outgoing::Link(text)
                } else {
                    Outgoing::Text(text)
                }
            })
            .into_iter()
            .collect()
    };
    api.send_items(&device, items)
}

fn outgoing_files(input: &cloudwind_shelf_core::capture::CaptureInput) -> Vec<Outgoing> {
    use cloudwind_shelf_core::capture::{
        plan_capture, CaptureDecision, CapturePolicy, PlannedItem,
    };

    let policy = CapturePolicy {
        enabled: true,
        ..Default::default()
    };
    let CaptureDecision::Capture(items) =
        plan_capture(input, &policy, cloudwind_shelf_core::now_secs())
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            if let PlannedItem::File {
                source_path,
                name,
                mime,
                ..
            } = item
            {
                Some(Outgoing::File {
                    path: source_path,
                    name,
                    mime,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Remembers which collection each recent "Saved to <name>" notch stands for, so a click opens
/// that tab. Bounded: only the last few names.
#[derive(Default)]
struct CaptureTargets(Vec<(String, Option<cloudwind_shelf_core::CategoryId>)>);

impl CaptureTargets {
    fn remember(&mut self, name: &str, target: Option<cloudwind_shelf_core::CategoryId>) {
        self.0.retain(|(known, _)| known != name);
        if self.0.len() >= 8 {
            self.0.remove(0);
        }
        self.0.push((name.to_owned(), target));
    }

    fn get(&self, name: &str) -> Option<cloudwind_shelf_core::CategoryId> {
        self.0
            .iter()
            .find(|(known, _)| known == name)
            .and_then(|(_, target)| target.clone())
    }
}

/// The status notch for a capture result: the notice and its text run (the collection name, or
/// the failure message).
fn capture_notice(
    feedback: &crate::shelf_runtime::CaptureFeedback,
) -> (cloudwind_shelf_ui::StatusNotice, String) {
    use crate::shelf_runtime::CaptureResult;
    use cloudwind_shelf_ui::{CaptureNote, StatusNotice};
    match &feedback.result {
        CaptureResult::Saved { count, screenshot } => (
            StatusNotice::Captured {
                count: *count,
                screenshot: *screenshot,
            },
            feedback.target_name.clone(),
        ),
        CaptureResult::Nothing => (StatusNotice::CaptureNote(CaptureNote::Nothing), String::new()),
        CaptureResult::Private => (StatusNotice::CaptureNote(CaptureNote::Private), String::new()),
        CaptureResult::Failed(message) => {
            (StatusNotice::CaptureNote(CaptureNote::Failed), message.clone())
        }
    }
}

/// With the shelf open the saved card shows up by itself; anything else becomes a toast.
/// The collection pill's "Shortcut…" item: open Settings → Shortcuts at that collection's row.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn open_shortcut_settings(runtime: &crate::runtime::Runtime, collection: &str) {
    runtime.focus_shortcut_row(collection.to_owned());
    crate::desktop_launch::open_desktop(&runtime.ui_url, Some("shortcuts"));
}

fn capture_toast(feedback: &crate::shelf_runtime::CaptureFeedback) -> Option<String> {
    use crate::shelf_runtime::CaptureResult;
    match &feedback.result {
        CaptureResult::Saved { .. } => None,
        CaptureResult::Nothing => Some("Nothing to capture".into()),
        CaptureResult::Private => Some("Private content not saved".into()),
        CaptureResult::Failed(message) => Some(message.clone()),
    }
}

#[cfg(test)]
mod capture_feedback_tests {
    use cloudwind_shelf_core::CategoryId;
    use cloudwind_shelf_ui::{status_notch_text, CaptureNote, StatusNotice};

    use super::*;
    use crate::shelf_runtime::{CaptureFeedback, CaptureResult};

    #[test]
    fn incoming_pair_becomes_notch_text_and_never_logs_the_code() {
        let mut notice = IncomingPairNotice {
            name: "Studio Mac".into(),
            code: "482193".into(),
            expires_in: std::time::Duration::from_secs(97),
        };
        let pair = pair_for_notch(Some(&notice)).unwrap();
        assert_eq!(pair_toast(&pair), "Studio Mac wants to pair: 482 193");
        assert!(!format!("{notice:?} {pair:?}").contains("482"));
        notice.code = "48219".into();
        assert!(pair_for_notch(Some(&notice)).is_none());
        assert!(pair_for_notch(None).is_none());
    }

    #[test]
    fn capture_results_become_notch_text_and_click_targets() {
        let saved = CaptureFeedback {
            target: Some(CategoryId("insp".into())),
            target_name: "Inspiration".into(),
            result: CaptureResult::Saved {
                count: 1,
                screenshot: false,
            },
        };
        let (notice, device) = capture_notice(&saved);
        assert_eq!(
            status_notch_text(notice, &device),
            ("Saved to".to_owned(), "Inspiration".to_owned())
        );
        assert_eq!(capture_toast(&saved), None);

        let failed = CaptureFeedback {
            target: None,
            target_name: String::new(),
            result: CaptureResult::Failed("Snipping Tool unavailable".into()),
        };
        let (notice, device) = capture_notice(&failed);
        assert_eq!(notice, StatusNotice::CaptureNote(CaptureNote::Failed));
        assert_eq!(status_notch_text(notice, &device).0, "Snipping Tool unavailable");

        let mut targets = CaptureTargets::default();
        targets.remember("Inspiration", Some(CategoryId("insp".into())));
        targets.remember("All", None);
        assert_eq!(targets.get("Inspiration"), Some(CategoryId("insp".into())));
        assert_eq!(targets.get("All"), None);
        for n in 0..20 {
            targets.remember(&format!("c{n}"), None);
        }
        assert_eq!(targets.0.len(), 8);
    }
}
