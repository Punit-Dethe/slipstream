//! Linux display and clipboard bindings.

mod clipboard;
pub(crate) use clipboard::{clipboard_token, write_peer_clipboard};
mod paste_watch;
mod secrets;
mod wayland;
mod x11;
pub(crate) mod selection;

pub use x11::{accept_keyboard, place, prepare_window, release_display, sample_pick_keys, window_id};
pub use x11::{sample_pointer, xdnd_active, Input, PointerSample, PointerWatch, X11Inputs};

pub(crate) use clipboard::{
    set_clipboard_mixed, set_clipboard_secret_mixed, watch_clipboard, write_rich_text, Watch,
};
pub(crate) use paste_watch::{
    current_foreground_target_id, watch_paste_advance, PasteWatchGuardInner,
};
pub(crate) use secrets::{authenticate_secret_access, seal_secret, unseal_secret};

pub fn is_wayland() -> bool {
    crate::linux_logic::prefer_wayland(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some(),
    )
}

/// The desktop asks for less motion (GNOME's "Animation Effects" switched off).
///
/// Read once per run on a thread of its own, started by the first call: until the answer is
/// there, and on desktops without the setting, this is `false`.
pub fn reduce_motion() -> bool {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Once,
    };
    static ASK: Once = Once::new();
    static REDUCED: AtomicBool = AtomicBool::new(false);
    ASK.call_once(|| {
        std::thread::spawn(|| {
            let answer = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "enable-animations"])
                .output();
            if answer.is_ok_and(|a| a.status.success() && a.stdout.trim_ascii() == b"false") {
                REDUCED.store(true, Ordering::Relaxed);
            }
        });
    });
    REDUCED.load(Ordering::Relaxed)
}

/// Bridge `GDK_SCALE` to `WINIT_X11_SCALE_FACTOR` on X11 when neither `WINIT_X11_SCALE_FACTOR`
/// nor `Xft.dpi` is configured (winit 0.30 ignores `GDK_SCALE` natively).
///
/// Must be called early in `main` before spawning background threads.
pub fn init_x11_scale_env() {
    if is_wayland() {
        return;
    }
    let winit_env = std::env::var("WINIT_X11_SCALE_FACTOR").ok();
    let gdk_scale = std::env::var("GDK_SCALE").ok();
    // Skip any X11 query when GDK_SCALE isn't set or WINIT_X11_SCALE_FACTOR already wins.
    if winit_env.as_deref().map(str::trim).is_some_and(|s| !s.is_empty())
        || gdk_scale.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        return;
    }
    let xft_dpi = x11::query_xft_dpi_once();
    if let Some(scale) = crate::linux_logic::gdk_scale_fallback_for_winit(
        winit_env.as_deref(),
        xft_dpi,
        gdk_scale.as_deref(),
    ) {
        // Safety: invoked at the start of `main` before worker threads start.
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("WINIT_X11_SCALE_FACTOR", format!("{scale}"));
        }
    }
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
