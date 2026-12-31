//! Linux display and clipboard bindings.

mod clipboard;
pub(crate) use clipboard::{clipboard_token, write_peer_clipboard};
mod file_dialog;
pub use file_dialog::{choose_files, FileDialog};
mod keyring;
mod launch;
pub use launch::activation_token;
mod media_facts;
mod paste_watch;
mod relaunch;
mod secrets;
mod sway;
mod thumbs;
pub(crate) use thumbs::{media_info, shell_thumbnail};
mod wayland;
mod x11;
pub(crate) mod selection;
mod drag_out;
mod drop_in;
mod wayland_dnd;
mod xdnd;

pub use drag_out::drag_in_progress;
pub(crate) use drag_out::start_drag;
pub(crate) use drop_in::{register_drop_target, DropGuardInner};
pub use drop_in::{drag_over, drop_pending, forget_dead_drag};
pub use xdnd::{attach_display, set_ui_runner, DragWatch};

pub use sway::expect_window;
pub use relaunch::survive_xwayland_restart;
pub use x11::{
    edge_strips, has_keyboard, last_pointer, place,
    pointer_over_strip, prepare_window, raise,
    release_display, release_keyboard, sample_pick_keys, sample_pointer, set_pointer_over_shelf,
    take_keyboard, window_id, xdnd_active, Input, PointerSample, PointerWatch, X11Inputs,
};

pub(crate) use clipboard::{
    set_clipboard_mixed, set_clipboard_secret_mixed, watch_clipboard, write_rich_text, Watch,
};
pub(crate) use paste_watch::{
    current_foreground_target_id, watch_paste_advance, PasteWatchGuardInner,
};
pub(crate) use secrets::{authenticate_secret_access, seal_secret, unseal_secret};

/// The desktop itself runs on Wayland: shortcuts, other apps' windows and synthetic keys go
/// through the compositor, whatever our own windows are.
pub fn wayland_session() -> bool {
    crate::linux_logic::prefer_wayland(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some(),
    )
}

/// The shelf's windows are native Wayland windows: they cannot choose their place, stay on top
/// or see the pointer. Only without XWayland. With it the shelf uses X11 windows on a Wayland
/// desktop too, which can (docs/audit/LINUX_DESKTOP.md). `SLIPSTREAM_NATIVE_WAYLAND=1` keeps it
/// native, for tests.
pub fn wayland_windows() -> bool {
    static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wayland_session()
        && *NATIVE.get_or_init(|| {
            std::env::var_os("SLIPSTREAM_NATIVE_WAYLAND").is_some_and(|value| value == "1")
                || x11rb::connect(None).is_err()
        })
}

/// The desktop does not manage the shelf's windows (X11 override-redirect): they stay exactly
/// where we put them, above panels, on every workspace, out of the dock and the window switcher.
///
/// KDE and Sway on Wayland never give such a window the keyboard. There they are managed: like a
/// panel on KDE, as floating windows on Sway.
pub fn unmanaged_windows() -> bool {
    !wayland_windows() && !(wayland_session() && (kde_desktop() || sway::running()))
}

/// The clipboard goes through the compositor's data-control protocol. Desktops without it
/// (GNOME) pass the clipboard on to XWayland in both directions, so there the X11 way works.
/// Desktops with it (KDE, Sway) only do so while an X11 window has the keyboard.
fn wayland_clipboard() -> bool {
    static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wayland_session() && *NATIVE.get_or_init(|| wayland_windows() || wayland::available())
}

/// GNOME, or a desktop built on it that keeps its shortcuts the same way (Ubuntu).
pub fn gnome_desktop() -> bool {
    desktop_is("gnome")
}

/// The desktop gives the keyboard to one of our X11 windows when it is asked, and takes it back
/// from one that helps itself: Wayland desktops other than GNOME and those built like it.
pub fn keyboard_on_request() -> bool {
    wayland_session()
        && !["gnome", "x-cinnamon", "pantheon", "budgie"].into_iter().any(desktop_is)
}

pub fn kde_desktop() -> bool {
    desktop_is("kde")
}

/// KDE offers a drag to one receiver per program, the oldest: that is the clipboard of Slint,
/// which ignores it. Only an X11 window of ours can take drops there.
pub fn drops_need_x11() -> bool {
    kde_desktop() && wayland_session() && !wayland_windows()
}

fn desktop_is(wanted: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|names| names.split(':').any(|name| name.eq_ignore_ascii_case(wanted)))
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
    if wayland_windows() {
        return;
    }
    let winit_env = std::env::var("WINIT_X11_SCALE_FACTOR").ok();
    let gdk_scale = std::env::var("GDK_SCALE").ok();
    // Skip any X11 query when GDK_SCALE isn't set or WINIT_X11_SCALE_FACTOR already wins. On a
    // Wayland desktop the answer is always needed, see below.
    let wayland = wayland_session();
    if winit_env.as_deref().map(str::trim).is_some_and(|s| !s.is_empty())
        || !wayland && gdk_scale.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        return;
    }
    let xft_dpi = x11::query_xft_dpi_once();
    // A Wayland desktop that names no DPI enlarges X11 windows itself (Sway). winit would guess
    // from the monitor's size in millimetres and enlarge them a second time.
    let unscaled = (wayland && xft_dpi.is_none()).then_some(1.0);
    if let Some(scale) = crate::linux_logic::gdk_scale_fallback_for_winit(
        winit_env.as_deref(),
        xft_dpi,
        gdk_scale.as_deref(),
    )
    .or(unscaled)
    {
        // Safety: invoked at the start of `main` before worker threads start.
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("WINIT_X11_SCALE_FACTOR", format!("{scale}"));
        }
    }
}

pub fn shelf_edges() -> crate::EdgeCapabilities {
    if wayland_windows() {
        return crate::EdgeCapabilities::NONE;
    }
    crate::EdgeCapabilities::ALL
}

fn error(error: impl std::fmt::Display) -> crate::PlatformError {
    crate::PlatformError::Io(std::io::Error::other(error.to_string()))
}
