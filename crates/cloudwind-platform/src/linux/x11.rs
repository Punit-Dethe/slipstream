use std::{
    cell::RefCell,
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    thread::{self, JoinHandle},
};

use raw_window_handle::RawWindowHandle;
use x11rb::{
    connection::Connection,
    protocol::{randr, xinput, xproto::*, Event},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
use xkeysym::key;

use crate::{EdgeCapabilities, HotkeySpec, Point, Rect, Result, ShelfWindowHandle};

use super::error;

x11rb::atom_manager! {
    Atoms: AtomCookie {
        _NET_CURRENT_DESKTOP,
        _NET_WORKAREA,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        WM_HINTS,
        XdndSelection,
    }
}

pub(super) struct Worker {
    stop: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(
        conn: RustConnection,
        name: &str,
        stack_size: usize,
        mut handle: impl FnMut(&RustConnection, Event) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (stop, wake) = UnixStream::pair()?;
        let thread = thread::Builder::new()
            .name(name.into())
            .stack_size(stack_size)
            .spawn(move || {
            loop {
                let timeout = match conn.poll_for_event() {
                    Ok(Some(event)) => {
                        if handle(&conn, event).is_err() {
                            return;
                        }
                        0
                    }
                    Ok(None) => -1,
                    Err(_) => return,
                };
                let mut fds = [
                    libc::pollfd {
                        fd: conn.stream().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // While draining x11rb's buffered events, still observe the stop socket.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
                if fds[1].revents != 0 || fds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                    return;
                }
                if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return;
                }
            }
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy)]
pub struct PointerSample {
    pub point: Point,
    pub monitor: Rect,
    pub work: Rect,
    pub edges: EdgeCapabilities,
    pub scale: f32,
    pub button_down: bool,
}

struct DisplayState {
    conn: RustConnection,
    index: usize,
    atoms: Atoms,
    /// Cached X11 keycodes for `[main_row, keypad]` of digits `'1'..='9'`.
    digit_keycodes: [[u8; 2]; 9],
}

thread_local! {
    static DISPLAY: RefCell<Option<DisplayState>> = const { RefCell::new(None) };
}

fn resolve_digit_keycodes(conn: &RustConnection) -> [[u8; 2]; 9] {
    let mut codes = [[0u8; 2]; 9];
    let setup = conn.setup();
    let min = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(min).saturating_add(1);
    let Ok(cookie) = conn.get_keyboard_mapping(min, count) else {
        return codes;
    };
    let Ok(mapping) = cookie.reply() else {
        return codes;
    };
    let width = usize::from(mapping.keysyms_per_keycode);
    if width == 0 {
        return codes;
    }
    let code_for = |symbol: u32| -> u8 {
        mapping
            .keysyms
            .chunks(width)
            .position(|symbols| symbols.contains(&symbol))
            .map_or(0, |offset| min.saturating_add(offset as u8))
    };
    for (i, pair) in codes.iter_mut().enumerate() {
        pair[0] = code_for(u32::from(b'1' + i as u8));
        pair[1] = code_for(key::KP_1 + i as u32);
    }
    codes
}

fn with_display<T>(f: impl FnOnce(&RustConnection, usize, &Atoms) -> Result<T>) -> Result<T> {
    with_display_state(|state| f(&state.conn, state.index, &state.atoms))
}

fn with_display_state<T>(f: impl FnOnce(&DisplayState) -> Result<T>) -> Result<T> {
    DISPLAY.with_borrow_mut(|display| {
        if display.is_none() {
            let (conn, index) = x11rb::connect(None).map_err(error)?;
            let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
            let digit_keycodes = resolve_digit_keycodes(&conn);
            *display = Some(DisplayState {
                conn,
                index,
                atoms,
                digit_keycodes,
            });
        }
        let state = display.as_ref().expect("display initialized");
        let result = f(state);
        if result.is_err() {
            display.take();
        }
        result
    })
}

/// Sample X11 Ctrl modifier state, pressed `1..=9` digit mask, and whether `window` currently
/// owns X11 input focus. Works even while unfocused or during an XDND drag.
pub fn sample_pick_keys(window: Option<u32>) -> Result<(bool, u16, bool)> {
    with_display_state(|state| {
        let root = state.conn.setup().roots[state.index].root;
        let pointer = state
            .conn
            .query_pointer(root)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        let ctrl = u16::from(pointer.mask & KeyButMask::CONTROL) != 0;
        let other = u16::from(pointer.mask & (KeyButMask::MOD1 | KeyButMask::MOD4)) != 0;
        let ctrl_only = ctrl && !other;
        let keymap = state
            .conn
            .query_keymap()
            .map_err(error)?
            .reply()
            .map_err(error)?;
        let key_down = |kc: u8| -> bool {
            kc != 0 && (keymap.keys[(kc / 8) as usize] & (1u8 << (kc % 8))) != 0
        };
        let mut digits = 0u16;
        for (i, &[main, pad]) in state.digit_keycodes.iter().enumerate() {
            if key_down(main) || key_down(pad) {
                digits |= 1 << i;
            }
        }
        let focused = match window {
            Some(win) => state
                .conn
                .get_input_focus()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.focus == win),
            None => false,
        };
        Ok((ctrl_only, digits, focused))
    })
}

/// Drop the cached UI-thread X11 display connection while the shelf is closed and idle.
pub fn release_display() {
    DISPLAY.with_borrow_mut(Option::take);
}

pub fn sample_pointer() -> Result<PointerSample> {
    with_display(read_pointer)
}

pub fn xdnd_active() -> bool {
    with_display(|conn, _, atoms| {
        let reply = conn
            .get_selection_owner(atoms.XdndSelection)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        Ok(reply.owner != x11rb::NONE)
    })
    .unwrap_or(false)
}

fn read_pointer(conn: &RustConnection, index: usize, atoms: &Atoms) -> Result<PointerSample> {
    let screen = &conn.setup().roots[index];
    let root = screen.root;
    let pointer = conn
        .query_pointer(root)
        .map_err(error)?
        .reply()
        .map_err(error)?;
    let point = Point {
        x: pointer.root_x.into(),
        y: pointer.root_y.into(),
    };
    use randr::ConnectionExt as _;
    let output = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|reply| {
            let monitors: Vec<Rect> = reply
                .monitors
                .into_iter()
                .map(|m| Rect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()))
                .collect();
            crate::monitor_for_point(&monitors, point).map(|idx| monitors[idx])
        })
        .unwrap_or_else(|| {
            Rect::new(
                0,
                0,
                screen.width_in_pixels.into(),
                screen.height_in_pixels.into(),
            )
        });
    let xft_dpi = read_xft_dpi(conn, root);
    let scale = crate::linux_logic::resolve_x11_scale(
        std::env::var("WINIT_X11_SCALE_FACTOR").ok().as_deref(),
        xft_dpi,
        std::env::var("GDK_SCALE").ok().as_deref(),
    );
    let desktop = conn
        .get_property(
            false,
            root,
            atoms._NET_CURRENT_DESKTOP,
            AtomEnum::CARDINAL,
            0,
            1,
        )
        .map_err(error)?
        .reply()
        .map_err(error)?
        .value32()
        .and_then(|mut values| values.next())
        .unwrap_or(0);
    let reserved = conn
        .get_property(
            false,
            root,
            atoms._NET_WORKAREA,
            AtomEnum::CARDINAL,
            desktop.saturating_mul(4),
            4,
        )
        .map_err(error)?
        .reply()
        .map_err(error)?;
    let area = reserved.value32().map(Iterator::collect::<Vec<_>>);
    let (work, edges) = crate::linux_logic::output_work_area(output, area.as_deref());
    let buttons = KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3;
    Ok(PointerSample {
        point,
        monitor: output,
        work,
        edges,
        scale,
        button_down: u16::from(pointer.mask & buttons) != 0,
    })
}

fn read_xft_dpi(conn: &RustConnection, root: Window) -> Option<f32> {
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            16_384,
        )
        .ok()?
        .reply()
        .ok()?;
    let text = std::str::from_utf8(&reply.value).ok()?;
    crate::linux_logic::parse_xft_dpi(text)
}

/// Read `Xft.dpi` from the X11 root `RESOURCE_MANAGER` property without leaving a connection open.
pub(super) fn query_xft_dpi_once() -> Option<f32> {
    let (conn, index) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(index)?.root;
    read_xft_dpi(&conn, root)
}

pub fn window_id(handle: &ShelfWindowHandle) -> Option<u32> {
    match handle.raw() {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}

pub fn prepare_window(window: u32) -> Result<()> {
    with_display(|conn, _, atoms| {
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &[
                atoms._NET_WM_STATE_ABOVE,
                atoms._NET_WM_STATE_SKIP_TASKBAR,
                atoms._NET_WM_STATE_SKIP_PAGER,
            ],
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        // ICCCM InputHint = false. The WM can still activate the shelf on an explicit request.
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.WM_HINTS,
            atoms.WM_HINTS,
            &[1, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        Ok(())
    })
}

pub fn accept_keyboard(window: u32) -> Result<()> {
    with_display(|conn, _, _| {
        let hint = u32::from(AtomEnum::WM_HINTS);
        let reply = conn
            .get_property(false, window, hint, hint, 0, 9)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        let mut hints = [0; 9];
        if let Some(values) = reply.value32() {
            for (slot, value) in hints.iter_mut().zip(values) {
                *slot = value;
            }
        }
        hints[0] |= 1;
        hints[1] = 1;
        conn.change_property32(PropMode::REPLACE, window, hint, hint, &hints)
            .map_err(error)?
            .check()
            .map_err(error)?;
        Ok(())
    })
}

pub fn place(window: u32, rect: Rect) -> Result<()> {
    with_display(|conn, _, _| {
        let mut aux = ConfigureWindowAux::new().x(rect.x).y(rect.y);
        if rect.width > 0 && rect.height > 0 {
            aux = aux.width(rect.width).height(rect.height);
        }
        conn.configure_window(window, &aux)
            .map_err(error)?
            .check()
            .map_err(error)?;
        Ok(())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The shortcut at this index of the `shortcuts` passed to [`X11Inputs::start`].
    Shortcut(usize),
    Motion,
    Button { pressed: bool },
}

pub enum PointerWatch {
    Buttons,
    ButtonsAndMotion,
}

pub struct X11Inputs {
    _worker: Worker,
}

impl X11Inputs {
    /// Grab every shortcut on one connection and one worker thread. Failures are returned per
    /// shortcut index (`None` for pointer input) while the rest stay active.
    pub fn start(
        shortcuts: &[HotkeySpec],
        pointer: Option<PointerWatch>,
        callback: impl Fn(Input) + Send + 'static,
    ) -> Result<(Self, Vec<(Option<usize>, String)>)> {
        let (conn, index) = x11rb::connect(None).map_err(error)?;
        let root = conn.setup().roots[index].root;
        let mut bindings = Vec::new();
        let mut failures = Vec::new();
        for (index, spec) in shortcuts.iter().enumerate() {
            match grab(&conn, root, spec) {
                Ok(binding) => bindings.push((binding, Input::Shortcut(index))),
                Err(err) => failures.push((Some(index), format!("Shortcut {spec}: {err}"))),
            }
        }
        if let Some(pointer) = pointer {
            use xinput::ConnectionExt as _;
            let subscribe = || -> Result<()> {
                // XI 2.1 continues delivering raw motion while an XDND source grabs the pointer.
                conn.xinput_xi_query_version(2, 1)
                    .map_err(error)?
                    .reply()
                    .map_err(error)?;
                let mut mask =
                    xinput::XIEventMask::RAW_BUTTON_PRESS | xinput::XIEventMask::RAW_BUTTON_RELEASE;
                if matches!(pointer, PointerWatch::ButtonsAndMotion) {
                    mask |= xinput::XIEventMask::RAW_MOTION;
                }
                conn.xinput_xi_select_events(
                    root,
                    &[xinput::EventMask {
                        deviceid: u16::from(xinput::Device::ALL_MASTER),
                        mask: vec![mask],
                    }],
                )
                .map_err(error)?
                .check()
                .map_err(error)?;
                Ok(())
            };
            if let Err(err) = subscribe() {
                failures.push((None, format!("Shelf pointer input: {err}")));
            }
        }
        let worker = Worker::start(conn, "shelf-x11-input", 128 * 1024, move |_, event| {
            match event {
                Event::KeyPress(event) => {
                    for ((code, masks), action) in &bindings {
                        if event.detail == *code && masks.contains(&(u16::from(event.state) & 0xff))
                        {
                            callback(*action);
                        }
                    }
                }
                Event::XinputRawMotion(_) => callback(Input::Motion),
                Event::XinputRawButtonPress(event) if (1..=3).contains(&event.detail) => {
                    callback(Input::Button { pressed: true });
                }
                Event::XinputRawButtonRelease(event) if (1..=3).contains(&event.detail) => {
                    callback(Input::Button { pressed: false });
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok((Self { _worker: worker }, failures))
    }
}

fn grab(conn: &RustConnection, root: Window, spec: &HotkeySpec) -> Result<(u8, Vec<u16>)> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let count = setup.max_keycode - min + 1;
    let mapping = conn
        .get_keyboard_mapping(min, count)
        .map_err(error)?
        .reply()
        .map_err(error)?;
    let width = usize::from(mapping.keysyms_per_keycode);
    if width == 0 {
        return Err(error("X11 keyboard map is empty"));
    }
    let code_for = |symbol| {
        mapping
            .keysyms
            .chunks(width)
            .position(|symbols| symbols.contains(&symbol))
            .map(|offset| min + offset as u8)
    };
    let code = code_for(keysym(&spec.key))
        .ok_or_else(|| error("key is absent from the X11 keyboard map"))?;
    let modifier_map = conn
        .get_modifier_mapping()
        .map_err(error)?
        .reply()
        .map_err(error)?;
    let modifier_width = modifier_map.keycodes.len() / 8;
    let mask_for = |symbol, fallback| {
        code_for(symbol)
            .and_then(|code| {
                modifier_map
                    .keycodes
                    .chunks_exact(modifier_width.max(1))
                    .position(|codes| codes.contains(&code))
                    .map(|slot| 1_u16 << slot)
            })
            .unwrap_or(fallback)
    };
    let mods = spec.modifiers;
    let mut required = 0;
    for (on, mask) in [
        (mods.shift, u16::from(ModMask::SHIFT)),
        (mods.ctrl, u16::from(ModMask::CONTROL)),
        (mods.alt, mask_for(key::Alt_L, u16::from(ModMask::M1))),
        (mods.win, mask_for(key::Super_L, u16::from(ModMask::M4))),
    ] {
        if on {
            required |= mask;
        }
    }
    let lock = u16::from(ModMask::LOCK);
    let num = mask_for(key::Num_Lock, 0);
    let mut masks = vec![
        required,
        required | lock,
        required | num,
        required | lock | num,
    ];
    masks.sort_unstable();
    masks.dedup();
    for (index, &mask) in masks.iter().enumerate() {
        if let Err(err) = conn
            .grab_key(
                false,
                root,
                ModMask::from(mask),
                code,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .map_err(error)?
            .check()
        {
            for &grabbed in &masks[..index] {
                let _ = conn.ungrab_key(code, root, ModMask::from(grabbed));
            }
            let _ = conn.flush();
            return Err(error(err));
        }
    }
    Ok((code, masks))
}

fn keysym(name: &str) -> u32 {
    if name.len() == 1 {
        return u32::from(name.as_bytes()[0].to_ascii_lowercase());
    }
    if let Some(number) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return key::F1 + number - 1;
    }
    match name {
        "Space" => key::space,
        "Tab" => key::Tab,
        "Enter" => key::Return,
        "Esc" => key::Escape,
        "Backspace" => key::BackSpace,
        "Delete" => key::Delete,
        "Insert" => key::Insert,
        "Home" => key::Home,
        "End" => key::End,
        "PageUp" => key::Page_Up,
        "PageDown" => key::Page_Down,
        "Up" => key::Up,
        "Down" => key::Down,
        "Left" => key::Left,
        "Right" => key::Right,
        "Backquote" => key::grave,
        "Minus" => key::minus,
        "Equal" => key::equal,
        "Comma" => key::comma,
        "Period" => key::period,
        "Slash" => key::slash,
        "Semicolon" => key::semicolon,
        "Quote" => key::apostrophe,
        "BracketLeft" => key::bracketleft,
        "BracketRight" => key::bracketright,
        "Backslash" => key::backslash,
        _ => 0,
    }
}
