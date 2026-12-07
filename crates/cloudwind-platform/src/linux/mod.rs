//! Linux display and clipboard bindings.

mod clipboard;
mod wayland;
mod x11;
pub(crate) mod selection;

pub use x11::{accept_keyboard, place, prepare_window, release_display, window_id};
pub use x11::{sample_pointer, Input, PointerSample, X11Inputs};

pub(crate) use clipboard::{set_clipboard_mixed, watch_clipboard, Watch};

pub fn is_wayland() -> bool {
    crate::linux_logic::prefer_wayland(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some(),
    )
}

pub fn shelf_edges() -> crate::EdgeCapabilities {
    if is_wayland() {
        return crate::EdgeCapabilities::NONE;
    }
    sample_pointer().map_or(crate::EdgeCapabilities::NONE, |sample| sample.edges)
}

fn error(error: impl std::fmt::Display) -> crate::PlatformError {
    crate::PlatformError::Io(std::io::Error::other(error.to_string()))
}
