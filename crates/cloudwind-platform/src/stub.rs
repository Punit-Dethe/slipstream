//! Non-Windows implementations: thumbnails use portable image decoding, other calls are stubs.
//! macOS (WP-N) will get its own module alongside this one.

// The guard types are never constructed here.
#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::{
    ClipboardSnapshot, DragOutcome, DragPayload, DropSink, Edge, HotkeySpec, HoverZoneConfig,
    HoverZoneHost, Image, MonitorChoice, PlatformError, Result, ShelfWindowHandle, Size, SourceApp,
    StyleOpts,
};

pub(crate) struct DropGuardInner;
pub(crate) struct HotZoneInner;
pub(crate) struct HotkeyGuardInner;
pub(crate) struct ClipGuardInner;
pub(crate) struct HoverZoneInner;
pub(crate) struct PasteWatchGuardInner;

impl HoverZoneInner {
    pub(crate) fn set_open_delay(&self, _delay: Duration) {}
}

fn unsupported<T>(what: &'static str) -> Result<T> {
    Err(PlatformError::Unsupported(what))
}

pub(crate) fn apply_shelf_window_style(_h: &ShelfWindowHandle, _opts: StyleOpts) -> Result<()> {
    unsupported("apply_shelf_window_style")
}

pub(crate) fn place_top_center(
    _h: &ShelfWindowHandle,
    _size: Size,
    _monitor: MonitorChoice,
) -> Result<()> {
    unsupported("place_top_center")
}

pub(crate) fn start_drag(
    _h: &ShelfWindowHandle,
    _p: DragPayload,
    _preview: Option<Image>,
) -> Result<DragOutcome> {
    unsupported("start_drag")
}

pub(crate) fn register_drop_target(
    _h: &ShelfWindowHandle,
    _sink: Arc<dyn DropSink>,
) -> Result<DropGuardInner> {
    unsupported("register_drop_target")
}

pub(crate) fn create_hot_zone(
    _edge: Edge,
    _thickness_px: u32,
    _cb: Box<dyn Fn() + Send>,
) -> Result<HotZoneInner> {
    unsupported("create_hot_zone")
}

pub(crate) fn create_hover_zone(
    _config: HoverZoneConfig,
    _host: Arc<dyn HoverZoneHost>,
) -> Result<HoverZoneInner> {
    unsupported("create_hover_zone")
}

pub(crate) fn register_global_hotkey(
    _spec: &HotkeySpec,
    _cb: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    unsupported("register_global_hotkey")
}

pub(crate) fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    Ok(cloudwind_shelf_core::thumbs::decode_thumbnail(path, max)?.into())
}

pub(crate) fn media_info(_path: &Path) -> Option<crate::MediaInfo> {
    None
}

pub(crate) fn watch_clipboard(
    _cb: Box<dyn Fn(ClipboardSnapshot) + Send>,
) -> Result<ClipGuardInner> {
    unsupported("watch_clipboard")
}

pub(crate) fn foreground_app() -> Option<SourceApp> {
    None
}

pub(crate) fn double_click_time() -> Duration {
    Duration::from_millis(250)
}

pub(crate) fn system_prefers_light() -> bool {
    false
}

pub(crate) fn set_clipboard_text(_text: &str) -> Result<()> {
    unsupported("set_clipboard_text")
}

pub(crate) fn write_rich_text(
    _plain: &str,
    _html: Option<&[u8]>,
    _rtf: Option<&[u8]>,
) -> Result<()> {
    unsupported("write_rich_text")
}

pub(crate) fn set_clipboard_files(_paths: &[PathBuf]) -> Result<()> {
    unsupported("set_clipboard_files")
}

pub(crate) fn set_clipboard_mixed(_text: Option<&str>, _paths: &[PathBuf]) -> Result<()> {
    unsupported("set_clipboard_mixed")
}

pub(crate) fn current_foreground_target_id() -> Option<String> {
    None
}

pub(crate) fn watch_paste_advance(
    _target_id: String,
    _on_event: Arc<dyn Fn(crate::PasteWatchEvent) + Send + Sync>,
) -> Result<PasteWatchGuardInner> {
    unsupported("watch_paste_advance")
}

pub(crate) fn set_clipboard_secret_mixed(_text: Option<&str>, _paths: &[PathBuf]) -> Result<()> {
    unsupported("set_clipboard_secret_mixed")
}

pub(crate) fn seal_secret(_plaintext: &[u8]) -> Result<Vec<u8>> {
    unsupported("seal_secret")
}

pub(crate) fn unseal_secret(_sealed: &[u8]) -> Result<Vec<u8>> {
    unsupported("unseal_secret")
}

pub(crate) fn authenticate_secret_access(_reason: &str) -> Result<bool> {
    unsupported("authenticate_secret_access")
}

/// No player on this OS yet: the shelf offers "Open in player" (docs/perf/CROSS_PLATFORM.md).
pub(crate) fn open_video(
    _path: &Path,
    _max_w: u32,
    _max_h: u32,
) -> Result<Box<dyn crate::video::VideoPlayer>> {
    Err(PlatformError::Unsupported("video playback"))
}

pub(crate) fn run_video_helper(_args: Vec<std::ffi::OsString>) -> ! {
    std::process::exit(2)
}
