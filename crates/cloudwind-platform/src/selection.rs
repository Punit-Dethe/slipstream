//! Primitives for the global capture shortcuts and keyboard auto-paste
//! (docs/research/FAST_CAPTURE_RETRIEVE.md §1.1, §3.3): the foreground window, held modifiers,
//! synthetic copy/paste, clipboard change detection, and an on-demand clipboard read.
//!
//! Every function runs on demand from a shortcut; nothing here keeps a thread or a registration.
//! Pure decisions (terminal detection) are plain functions so they are unit-tested on every OS.

use std::time::{Duration, Instant};

use crate::{ClipboardSnapshot, Modifiers, PlatformError, Result};

#[cfg(windows)]
use crate::win as imp_sel;
#[cfg(target_os = "macos")]
use crate::macos::selection as imp_sel;
#[cfg(target_os = "linux")]
use crate::linux::selection as imp_sel;

/// The app that has keyboard focus, as far as the capture shortcuts care.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForegroundWindow {
    /// Win32 `HWND`, X11 window ID or macOS PID: whatever [`activate_window`] accepts.
    pub id: isize,
    pub pid: u32,
    /// Process (Windows), WM_CLASS (X11) or app name (macOS).
    pub name: String,
    /// A terminal, where Ctrl+C would interrupt the running command (Windows, X11).
    pub terminal: bool,
    /// Synthetic input cannot reach it: an elevated app under UIPI on Windows, or no
    /// Accessibility permission on macOS.
    pub input_blocked: bool,
}

/// Terminal emulators and consoles by process / WM_CLASS / app name (case-insensitive, `.exe`
/// optional). Sending Ctrl+C to these with nothing selected sends SIGINT.
pub fn is_terminal_app(name: &str) -> bool {
    const TERMINALS: &[&str] = &[
        "windowsterminal",
        "wt",
        "openconsole",
        "conhost",
        "cmd",
        "powershell",
        "pwsh",
        "mintty",
        "putty",
        "kitty",
        "alacritty",
        "wezterm",
        "wezterm-gui",
        "foot",
        "footclient",
        "gnome-terminal",
        "gnome-terminal-server",
        "konsole",
        "xterm",
        "uxterm",
        "urxvt",
        "rxvt",
        "tilix",
        "terminator",
        "xfce4-terminal",
        "mate-terminal",
        "lxterminal",
        "qterminal",
        "terminology",
        "st",
        "st-256color",
        "sakura",
        "guake",
        "yakuake",
        "tilda",
        "hyper",
        "tabby",
        "warp",
        "ghostty",
        "contour",
        "rio",
        "kgx",
        "ptyxis",
        "blackbox",
        "conemu",
        "conemu64",
        "cmder",
        "fluent terminal",
    ];
    let name = name.trim();
    let name = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
        .to_ascii_lowercase();
    !name.is_empty() && TERMINALS.contains(&name.as_str())
}

/// Console window classes on Windows (conhost, Windows Terminal, PuTTY, mintty, ConEmu).
pub fn is_terminal_window_class(class: &str) -> bool {
    matches!(
        class,
        "ConsoleWindowClass"
            | "CASCADIA_HOSTING_WINDOW_CLASS"
            | "PuTTY"
            | "mintty"
            | "VirtualConsoleClass"
    )
}

/// The Windows screen snipping UI (`ms-screenclip:`), by process name.
pub fn is_screen_clip_app(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.trim_end_matches(".exe"),
        "screenclippinghost" | "snippingtool" | "screensketch"
    )
}

/// The foreground window, or `None` (desktop, or not available on this session).
pub fn foreground() -> Option<ForegroundWindow> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    return imp_sel::foreground();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    None
}

/// Modifier keys physically held now.
pub fn held_modifiers() -> Modifiers {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    return imp_sel::held_modifiers();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Modifiers::default()
}

/// Synthetic key-up for modifiers that are still down (never presses any key).
pub fn release_modifiers(held: Modifiers) {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    imp_sel::release_modifiers(held);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = held;
}

/// Wait until none of `wanted` is held (the hotkey's own modifiers), polling every 10 ms for up to
/// `limit`; if they are still down then, send synthetic key-ups for them. Without this the
/// synthetic copy would arrive as e.g. Ctrl+Alt+Shift+C.
pub fn wait_modifiers_released(
    wanted: Modifiers,
    limit: Duration,
    mut held: impl FnMut() -> Modifiers,
    mut sleep: impl FnMut(Duration),
    release: impl FnOnce(Modifiers),
) -> bool {
    let start = Instant::now();
    let mut waited = Duration::ZERO;
    loop {
        let now = held();
        let still = Modifiers {
            ctrl: wanted.ctrl && now.ctrl,
            shift: wanted.shift && now.shift,
            alt: wanted.alt && now.alt,
            win: wanted.win && now.win,
        };
        if !still.any() {
            return true;
        }
        if waited >= limit || start.elapsed() >= limit + Duration::from_millis(50) {
            release(still);
            return false;
        }
        sleep(Duration::from_millis(10));
        waited += Duration::from_millis(10);
    }
}

/// Send the platform copy chord (Ctrl+C, ⌘C on macOS) to the focused app.
pub fn send_copy() -> Result<()> {
    #[cfg(windows)]
    return crate::win::send_ctrl_chord(b'C');
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return imp_sel::send_copy();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Err(PlatformError::Unsupported("synthetic copy"))
}

/// Send the platform paste chord (Ctrl+V, ⌘V on macOS) to the focused app.
pub fn send_paste() -> Result<()> {
    #[cfg(windows)]
    return crate::win::send_ctrl_chord(b'V');
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return imp_sel::send_paste();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Err(PlatformError::Unsupported("synthetic paste"))
}

/// Whether a synthetic copy or paste can reach the app in front (on Wayland only X11 apps).
pub fn can_inject_input() -> bool {
    #[cfg(target_os = "linux")]
    return imp_sel::can_inject();
    #[cfg(not(target_os = "linux"))]
    cfg!(any(windows, target_os = "macos"))
}

/// A monotonically changing clipboard counter (Windows sequence number, macOS change count).
/// `0` where the OS has none (Linux).
pub fn clipboard_sequence() -> u64 {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    return imp_sel::clipboard_sequence();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    0
}

/// Detects the next clipboard change after it was created (Windows / macOS: the sequence
/// number; X11: an XFixes owner-change subscription on a short-lived connection).
pub struct ClipboardChangeWatch {
    #[cfg(target_os = "linux")]
    inner: Option<crate::linux::selection::ChangeWatch>,
    baseline: u64,
}

impl ClipboardChangeWatch {
    pub fn start() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            inner: crate::linux::selection::ChangeWatch::start(),
            baseline: clipboard_sequence(),
        }
    }

    /// Whether the clipboard has changed since [`Self::start`] (non-blocking).
    pub fn changed(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(inner) = self.inner.as_mut() {
            return inner.changed();
        }
        clipboard_sequence() != self.baseline
    }
}

/// What is on the clipboard right now, attributed to the foreground app. Privacy markers set
/// `excluded`. `None` when the clipboard cannot be read.
pub fn read_clipboard_now() -> Option<ClipboardSnapshot> {
    #[cfg(windows)]
    return crate::win::read_clipboard_now();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return imp_sel::read_clipboard_now();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    None
}

/// The X11 PRIMARY / Wayland primary selection (highlighted text, no copy needed). `None`
/// elsewhere.
pub fn read_primary_selection() -> Option<ClipboardSnapshot> {
    #[cfg(target_os = "linux")]
    return imp_sel::read_primary_selection();
    #[cfg(not(target_os = "linux"))]
    None
}

/// Bring a remembered [`ForegroundWindow::id`] back to the front. Returns whether it is in front.
pub fn activate_window(id: isize) -> bool {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    return imp_sel::activate_window(id);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = id;
        false
    }
}

/// The foreground window's [`ForegroundWindow::id`], cheaply.
pub fn foreground_id() -> Option<isize> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    return imp_sel::foreground_id();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    None
}


/// One-shot clipboard listener for the Windows screenshot shortcut: `on_update` runs on the
/// registering (UI) thread for every clipboard change until the guard is dropped. It shares the
/// hotkey message window, so arming costs no window, thread or wakeup of its own.
#[must_use = "the clipboard arm stops when the guard is dropped"]
pub struct ClipboardArm {
    #[cfg(windows)]
    _inner: crate::win::ClipboardArmInner,
}

/// Arm [`ClipboardArm`] (Windows only; the thread must pump messages).
pub fn arm_clipboard(on_update: Box<dyn Fn()>) -> Result<ClipboardArm> {
    #[cfg(windows)]
    return crate::win::arm_clipboard(on_update).map(|_inner| ClipboardArm { _inner });
    #[cfg(not(windows))]
    {
        let _ = on_update;
        Err(PlatformError::Unsupported("clipboard arm"))
    }
}

/// Open the OS region-capture UI (`ms-screenclip:` on Windows). Returns at once; the snip
/// arrives on the clipboard (see [`arm_clipboard`]).
pub fn launch_screen_clip() -> Result<()> {
    #[cfg(windows)]
    return crate::win::launch_screen_clip();
    #[cfg(not(windows))]
    Err(PlatformError::Unsupported("ms-screenclip"))
}

/// Whether the Windows snipping overlay is in front (a snip in progress).
pub fn screen_clip_in_foreground() -> bool {
    #[cfg(windows)]
    return crate::win::screen_clip_in_foreground();
    #[cfg(not(windows))]
    false
}

/// macOS: run `screencapture -i -x <path>` (interactive region / window, no sound) and wait for
/// it. `Ok(true)` when a file was written, `Ok(false)` when the user cancelled (Esc).
pub fn capture_screen_region(path: &std::path::Path) -> Result<bool> {
    #[cfg(target_os = "macos")]
    return crate::macos::selection::capture_screen_region(path);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(PlatformError::Unsupported("screencapture"))
    }
}

/// macOS: whether Screen Recording is granted (read-only preflight, never prompts). `true` on
/// other OSes.
pub fn screen_capture_permitted() -> bool {
    #[cfg(target_os = "macos")]
    return crate::macos::selection::screen_capture_permitted();
    #[cfg(not(target_os = "macos"))]
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_are_recognised() {
        for name in [
            "WindowsTerminal.exe",
            "conhost",
            "pwsh.EXE",
            "Alacritty",
            "kitty",
            "gnome-terminal-server",
            "konsole",
            "wezterm-gui",
            "foot",
            "ghostty",
        ] {
            assert!(is_terminal_app(name), "{name}");
        }
        for name in ["chrome.exe", "Code", "firefox", "explorer", "", "sterminal"] {
            assert!(!is_terminal_app(name), "{name}");
        }
        assert!(is_terminal_window_class("ConsoleWindowClass"));
        assert!(is_terminal_window_class("CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(!is_terminal_window_class("Chrome_WidgetWin_1"));
        assert!(is_screen_clip_app("ScreenClippingHost.exe"));
        assert!(is_screen_clip_app("SnippingTool"));
        assert!(!is_screen_clip_app("mspaint"));
    }

    #[test]
    fn modifier_wait_returns_once_released() {
        let wanted = Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::default()
        };
        // Released after 3 polls: no synthetic key-up.
        let mut polls = 0;
        let mut released = None;
        let ok = wait_modifiers_released(
            wanted,
            Duration::from_millis(150),
            || {
                polls += 1;
                Modifiers {
                    alt: polls < 3,
                    shift: polls < 2,
                    // Unrelated keys the user holds are ignored.
                    ctrl: true,
                    ..Modifiers::default()
                }
            },
            |_| {},
            |m| released = Some(m),
        );
        assert!(ok);
        assert_eq!(polls, 3);
        assert_eq!(released, None);

        // Still held after the limit: key-up only for the hotkey's own modifiers still down.
        let mut sleeps = 0;
        let ok = wait_modifiers_released(
            wanted,
            Duration::from_millis(150),
            || Modifiers {
                alt: true,
                ctrl: true,
                ..Modifiers::default()
            },
            |_| sleeps += 1,
            |m| released = Some(m),
        );
        assert!(!ok);
        assert_eq!(sleeps, 15);
        assert_eq!(
            released,
            Some(Modifiers {
                alt: true,
                ..Modifiers::default()
            })
        );
    }
}
