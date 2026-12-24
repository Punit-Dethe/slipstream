//! Windows implementation of the shelf platform contracts. Native registrations are
//! owned by their guards. Geometry and hotkey parsing are shared with the platform stubs.

// Some guard types are still stubs.
#![allow(dead_code)]

mod thumbs;

use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

static DISPLAY_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Notify platform monitor caches (hover zone, drag hot zone) that display topology, DPI, or
/// work-area bounds changed so they re-query immediately instead of waiting for their TTL.
pub fn bump_display_epoch() {
    DISPLAY_EPOCH.fetch_add(1, Ordering::Release);
}

pub(crate) fn display_epoch() -> u64 {
    DISPLAY_EPOCH.load(Ordering::Acquire)
}

use crate::{Image, PlatformError, Result, ShelfWindowHandle};
use windows_sys::Win32::Foundation::{GetLastError, HWND};

mod app_source;
pub(crate) use app_source::SourceProcess;
mod clipboard;
mod clipboard_write;
pub(crate) use clipboard_write::{clipboard_token, write_peer_clipboard};
mod folder_dialog;
pub use folder_dialog::pick_folder;
mod hotkey;
mod layered;
mod monitor;
mod secrets;
mod window;
mod video;

pub(crate) use secrets::{authenticate_secret_access, seal_secret, unseal_secret};

pub(crate) use video::{open_video, run_video_helper};
pub use video::open_video_in_process;

pub(crate) use clipboard::{watch_clipboard, ClipGuardInner};
pub(crate) use clipboard_write::{
    set_clipboard_files, set_clipboard_mixed, set_clipboard_secret_mixed, set_clipboard_text,
    write_rich_text,
};
pub(crate) use hotkey::{register_global_hotkey, HotkeyGuardInner};
mod input;
pub(crate) use clipboard::read_now as read_clipboard_now;
pub(crate) use hotkey::{arm_clipboard, ClipboardArmInner};
pub(crate) use input::{
    activate_window, clipboard_sequence, foreground, foreground_id, held_modifiers,
    launch_screen_clip, release_modifiers, screen_clip_in_foreground, send_ctrl_chord,
};
pub use layered::{client_area_animations, wait_for_compositor_frame, LayeredSurface};
pub use monitor::{place_notch, place_notch_top_center, shelf_monitor};
pub(crate) use monitor::metrics as monitor_metrics;
pub(crate) use monitor::place_top_center;
pub(crate) use window::{
    apply_shelf_window_style, double_click_time, foreground_app, system_prefers_light,
};

mod drag_out;
mod drop_target;
mod hot_zone;
mod hover_zone;
mod ole;
mod paste_watch;

pub(crate) use drag_out::start_drag;
pub(crate) use drop_target::{register_drop_target, DropGuardInner};
pub(crate) use hot_zone::{create_hot_zone, HotZoneInner};
pub(crate) use hover_zone::{create_hover_zone, HoverZoneInner};
pub(crate) use paste_watch::{
    current_foreground_target_id, watch_paste_advance, PasteWatchGuardInner,
};

fn todo<T>(what: &'static str) -> Result<T> {
    Err(PlatformError::NotImplemented(what))
}

fn hwnd(h: &ShelfWindowHandle) -> Result<HWND> {
    h.hwnd()
        .map(|hwnd| hwnd as HWND)
        .ok_or_else(|| PlatformError::InvalidArgument("expected a Win32 window handle".into()))
}

fn last_error(op: &'static str) -> PlatformError {
    PlatformError::Os {
        op,
        code: unsafe { GetLastError() }.into(),
    }
}

// (drag, drop target and hot zone live in their own modules)

pub(crate) fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    thumbs::shell_thumbnail(path, max)
}

#[doc(hidden)]
pub fn source_app_icon_for_path(path: &Path) -> Option<Image> {
    thumbs::source_artwork(path, None).1
}

pub(crate) fn media_info(path: &Path) -> Option<crate::MediaInfo> {
    thumbs::media_info(path)
}
