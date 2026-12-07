//! Linux side of [`crate::selection`]. X11: `_NET_ACTIVE_WINDOW`, XTest Ctrl+C / Ctrl+V, the
//! CLIPBOARD / PRIMARY selections and an XFixes change watch. Terminals (GNOME Terminal, Konsole,
//! Alacritty, Kitty, WezTerm, xterm, etc.) are flagged via `WM_CLASS` (`is_terminal_app`) so both
//! synthetic Ctrl+C (SIGINT) and synthetic Ctrl+V (literal control characters in shells/TUI apps)
//! fall back conservatively to copy-only. Wayland: no synthetic input or foreground window exists
//! for regular clients; only one-shot data-control reads of the clipboard and primary selection.

use std::path::PathBuf;

use x11rb::{
    connection::Connection,
    protocol::{xproto::*, xtest::ConnectionExt as _},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME,
};
use xkeysym::key;

pub(crate) use super::clipboard::ChangeWatch;
use super::{error, is_wayland};
use crate::{
    selection::{is_terminal_app, ForegroundWindow, RESTORE_MAX_BYTES},
    ClipboardSnapshot, Modifiers, PlatformError, Result,
};

fn connect() -> Option<(RustConnection, Window)> {
    if is_wayland() {
        return None;
    }
    let (conn, index) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[index].root;
    Some((conn, root))
}

fn atom(conn: &RustConnection, name: &[u8]) -> Option<Atom> {
    Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom)
}

fn active_window(conn: &RustConnection, root: Window) -> Option<Window> {
    let active = atom(conn, b"_NET_ACTIVE_WINDOW")?;
    let reply = conn
        .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let window = reply.value32()?.next();
    window.filter(|&window| window != 0)
}

pub(crate) fn foreground() -> Option<ForegroundWindow> {
    let (conn, root) = connect()?;
    let window = active_window(&conn, root)?;
    let class = conn
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    let mut parts = class
        .value
        .split(|&byte| byte == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned());
    let instance = parts.next().unwrap_or_default();
    let name = parts.next().filter(|name| !name.is_empty()).unwrap_or(instance.clone());
    let pid = atom(&conn, b"_NET_WM_PID")
        .and_then(|pid| {
            conn.get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)
                .ok()?
                .reply()
                .ok()
        })
        .and_then(|reply| reply.value32()?.next())
        .unwrap_or(0);
    Some(ForegroundWindow {
        id: window as isize,
        pid,
        terminal: is_terminal_app(&name) || is_terminal_app(&instance),
        name,
        input_blocked: false,
    })
}

pub(crate) fn foreground_id() -> Option<isize> {
    let (conn, root) = connect()?;
    active_window(&conn, root).map(|window| window as isize)
}

pub(crate) fn held_modifiers() -> Modifiers {
    let Some((conn, root)) = connect() else {
        return Modifiers::default();
    };
    let Some(mask) = conn
        .query_pointer(root)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| u16::from(reply.mask))
    else {
        return Modifiers::default();
    };
    Modifiers {
        shift: mask & u16::from(KeyButMask::SHIFT) != 0,
        ctrl: mask & u16::from(KeyButMask::CONTROL) != 0,
        alt: mask & u16::from(KeyButMask::MOD1) != 0,
        win: mask & u16::from(KeyButMask::MOD4) != 0,
    }
}

fn keycodes(conn: &RustConnection, symbols: &[u32]) -> Option<Vec<Option<u8>>> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let count = setup.max_keycode - min + 1;
    let mapping = conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
    let width = usize::from(mapping.keysyms_per_keycode);
    if width == 0 {
        return None;
    }
    Some(
        symbols
            .iter()
            .map(|symbol| {
                mapping
                    .keysyms
                    .chunks(width)
                    .position(|symbols| symbols.contains(symbol))
                    .map(|offset| min + offset as u8)
            })
            .collect(),
    )
}

/// XTest key events: `true` = press. Sent in one batch and flushed together.
fn fake_keys(conn: &RustConnection, root: Window, keys: &[(u8, bool)]) -> Result<()> {
    for &(code, press) in keys {
        let kind = if press {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        };
        conn.xtest_fake_input(kind, code, CURRENT_TIME, root, 0, 0, 0)
            .map_err(error)?;
    }
    conn.sync().map_err(error)
}

pub(crate) fn release_modifiers(held: Modifiers) {
    let Some((conn, root)) = connect() else {
        return;
    };
    let mut symbols = Vec::new();
    for (on, pair) in [
        (held.ctrl, [key::Control_L, key::Control_R]),
        (held.shift, [key::Shift_L, key::Shift_R]),
        (held.alt, [key::Alt_L, key::Alt_R]),
        (held.win, [key::Super_L, key::Super_R]),
    ] {
        if on {
            symbols.extend(pair);
        }
    }
    let Some(codes) = keycodes(&conn, &symbols) else {
        return;
    };
    let keys: Vec<_> = codes.into_iter().flatten().map(|code| (code, false)).collect();
    let _ = fake_keys(&conn, root, &keys);
}

fn ctrl_chord(symbol: u32) -> Result<()> {
    let (conn, root) = connect().ok_or(PlatformError::Unsupported(
        "synthetic input on Wayland",
    ))?;
    let codes = keycodes(&conn, &[key::Control_L, symbol])
        .ok_or_else(|| error("X11 keyboard map is empty"))?;
    let (Some(ctrl), Some(code)) = (codes[0], codes[1]) else {
        return Err(error("key is absent from the X11 keyboard map"));
    };
    fake_keys(
        &conn,
        root,
        &[(ctrl, true), (code, true), (code, false), (ctrl, false)],
    )
}

pub(crate) fn send_copy() -> Result<()> {
    ctrl_chord(key::c)
}

pub(crate) fn send_paste() -> Result<()> {
    ctrl_chord(key::v)
}

pub(crate) fn clipboard_sequence() -> u64 {
    0
}

pub(crate) fn read_clipboard_now() -> Option<ClipboardSnapshot> {
    let mut snapshot = if is_wayland() {
        super::wayland::read_now(false)?
    } else {
        super::clipboard::read_now(false)?
    };
    if !snapshot.excluded && snapshot.source.is_none() {
        snapshot.source = source_app();
    }
    Some(snapshot)
}

pub(crate) fn read_primary_selection() -> Option<ClipboardSnapshot> {
    let mut snapshot = if is_wayland() {
        super::wayland::read_now(true)?
    } else {
        super::clipboard::read_now(true)?
    };
    if !snapshot.excluded && snapshot.source.is_none() {
        snapshot.source = source_app();
    }
    Some(snapshot)
}

fn source_app() -> Option<crate::SourceApp> {
    let window = foreground()?;
    (!window.name.is_empty()).then(|| crate::SourceApp {
        key: Some(format!("x11:{}", window.name.to_ascii_lowercase())),
        name: window.name,
        icon_png: None,
    })
}

/// The user's clipboard text / file list, put back after a synthetic copy. Images are not
/// restored on Linux.
#[derive(Debug)]
pub(crate) struct SavedClipboard {
    text: Option<String>,
    files: Vec<PathBuf>,
}

pub(crate) fn save_clipboard() -> Option<SavedClipboard> {
    if is_wayland() {
        // No synthetic copy happens on Wayland, so nothing needs restoring.
        return None;
    }
    let snapshot = super::clipboard::read_now(false)?;
    let text = snapshot.text.filter(|text| !text.is_empty());
    let size = text.as_ref().map_or(0, String::len)
        + snapshot
            .files
            .iter()
            .map(|path| path.as_os_str().len())
            .sum::<usize>();
    if snapshot.excluded
        || snapshot.image.is_some()
        || (text.is_none() && snapshot.files.is_empty())
        || size > RESTORE_MAX_BYTES
    {
        return None;
    }
    Some(SavedClipboard {
        text,
        files: snapshot.files,
    })
}

pub(crate) fn restore_clipboard(saved: &SavedClipboard) -> Result<()> {
    super::clipboard::set_clipboard_transient(saved.text.as_deref(), &saved.files)
}

pub(crate) fn activate_window(id: isize) -> bool {
    let Some((conn, root)) = connect() else {
        return false;
    };
    let window = id as Window;
    if active_window(&conn, root) == Some(window) {
        return true;
    }
    let Some(active) = atom(&conn, b"_NET_ACTIVE_WINDOW") else {
        return false;
    };
    // EWMH activation request, source indication 2 (pager / user action).
    let event = ClientMessageEvent::new(32, window, active, [2, 0, 0, 0, 0]);
    if conn
        .send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .is_err()
        || conn.flush().is_err()
    {
        return false;
    }
    for _ in 0..10 {
        if active_window(&conn, root) == Some(window) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}
