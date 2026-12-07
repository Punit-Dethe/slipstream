//! Desktop shelf lifecycle and commands shared by the native hosts.

use std::cell::Cell;

use cloudwind_platform::{Edge, HoverWindowState, IncomingDrag};
use cloudwind_shelf_core::{SendHandle, ShelfApi, ShelfAppearance, ShelfEdge};
use cloudwind_shelf_ui::{ShelfController, ThemeMode};

use crate::{
    outbox::Outgoing,
    runtime::trim_memory,
    shelf_api::AgentShelfApi,
    shelf_runtime::{BatchTransferUpdate, ShelfUiHandle, ShowReason},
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
