use std::{
    cell::RefCell,
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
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

use crate::{Edge, HotkeySpec, Point, Rect, Result, ShelfWindowHandle};

use super::{error, kde_desktop, wayland_session, xdnd::{EdgeDrag, OnTop}};

/// On a Wayland desktop X11 only knows where the pointer is while it is over an X11 window. These
/// two say whether it is over one of ours: the strips at the edge (X11 worker) or the shelf (UI).
static OVER_STRIP: AtomicBool = AtomicBool::new(false);
static OVER_SHELF: AtomicBool = AtomicBool::new(false);

/// The pointer entered or left the shelf's window.
/// Where X11 last saw the pointer. On a Wayland desktop it may have gone elsewhere since.
pub fn last_pointer() -> Option<Point> {
    with_display(|conn, index, _| {
        let root = conn.setup().roots[index].root;
        let pointer = conn
            .query_pointer(root)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        Ok(Point {
            x: pointer.root_x.into(),
            y: pointer.root_y.into(),
        })
    })
    .ok()
}

pub fn set_pointer_over_shelf(over: bool) {
    OVER_SHELF.store(over, Ordering::Release);
}

x11rb::atom_manager! {
    Atoms: AtomCookie {
        _NET_CURRENT_DESKTOP,
        _NET_WORKAREA,
        _NET_ACTIVE_WINDOW,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        WM_HINTS,
        WM_NORMAL_HINTS,
        WM_SIZE_HINTS,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DOCK,
        XdndSelection,
    }
}

pub(super) struct Worker {
    stop: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(
        conn: impl Into<Arc<RustConnection>>,
        name: &str,
        stack_size: usize,
        mut handle: impl FnMut(&RustConnection, Event) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let conn = conn.into();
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
    pub scale: f32,
    pub button_down: bool,
}

impl PointerSample {
    /// Where on this monitor a shelf on `edge` is mounted.
    pub fn dock_area(&self, edge: Edge) -> Rect {
        crate::linux_logic::dock_area(self.monitor, self.work, edge)
    }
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
    let known = !wayland_session()
        || OVER_STRIP.load(Ordering::Acquire)
        || OVER_SHELF.load(Ordering::Acquire);
    let mut point = Point {
        x: pointer.root_x.into(),
        y: pointer.root_y.into(),
    };
    let (monitors, primary) = monitors(conn, screen);
    // Where the pointer really is stays unknown while it is over a Wayland window: take the
    // monitor in use if the desktop says which, or the primary one, and a point that is outside
    // everything.
    let output = if known {
        monitors[crate::monitor_for_point(&monitors, point).unwrap_or(primary)]
    } else {
        super::sway::running()
            .then(super::sway::focused_output)
            .flatten()
            .filter(|output| monitors.contains(output))
            .unwrap_or(monitors[primary])
    };
    if !known {
        point = Point {
            x: i32::MIN / 2,
            y: i32::MIN / 2,
        };
    }
    let scale = read_scale(conn, root);
    let work = crate::linux_logic::output_work_area(output, &work_areas(conn, root, atoms));
    let buttons = KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3;
    Ok(PointerSample {
        point,
        monitor: output,
        work,
        scale,
        button_down: known && u16::from(pointer.mask & buttons) != 0,
    })
}

/// Every monitor, and which one is the primary (never empty).
fn monitors(conn: &RustConnection, screen: &Screen) -> (Vec<Rect>, usize) {
    use randr::ConnectionExt as _;
    let found = conn
        .randr_get_monitors(screen.root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.monitors)
        .unwrap_or_default();
    let primary = found.iter().position(|m| m.primary).unwrap_or(0);
    let mut all: Vec<Rect> = found
        .into_iter()
        .map(|m| Rect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()))
        .collect();
    if all.is_empty() {
        all.push(Rect::new(
            0,
            0,
            screen.width_in_pixels.into(),
            screen.height_in_pixels.into(),
        ));
    }
    (all, primary)
}

/// The areas that panels leave free on the current workspace: GNOME's list with one per monitor,
/// or else the one for the whole desktop.
fn work_areas(conn: &RustConnection, root: Window, atoms: &Atoms) -> Vec<u32> {
    let read = |property: Atom, offset: u32, length: u32| -> Vec<u32> {
        conn.get_property(false, root, property, AtomEnum::CARDINAL, offset, length)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(Iterator::collect))
            .unwrap_or_default()
    };
    let desktop = read(atoms._NET_CURRENT_DESKTOP, 0, 1).first().copied().unwrap_or(0);
    let per_monitor = conn
        .intern_atom(true, format!("_GTK_WORKAREAS_D{desktop}").as_bytes())
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
        .filter(|&atom| atom != x11rb::NONE)
        .map(|atom| read(atom, 0, 256))
        .unwrap_or_default();
    if per_monitor.is_empty() {
        let all = read(atoms._NET_WORKAREA, desktop.saturating_mul(4), 4);
        let screen = conn.get_geometry(root).ok().and_then(|cookie| cookie.reply().ok());
        match (&all[..], screen) {
            // KDE on Wayland goes on in the old scale after the scale was changed. No panels take
            // a third of the screen, or leave more free than there is.
            (&[x, y, width, height], Some(screen)) if wayland_session() => {
                let fits = |start: u32, size: u32, whole: u16| {
                    let whole = u32::from(whole);
                    start.saturating_add(size) <= whole && size >= whole / 3 * 2
                };
                if fits(x, width, screen.width) && fits(y, height, screen.height) {
                    all
                } else {
                    Vec::new()
                }
            }
            _ => all,
        }
    } else {
        per_monitor
    }
}

/// Whether a point is where windows go, and not on a panel or dock.
pub(super) fn in_work_area(point: Point) -> bool {
    with_display(|conn, index, atoms| {
        let areas = work_areas(conn, conn.setup().roots[index].root, atoms);
        Ok(areas.chunks_exact(4).any(|area| {
            Rect::new(area[0] as i32, area[1] as i32, area[2], area[3]).contains(point)
        }))
    })
    .unwrap_or(false)
}

/// Where the strips that feel the pointer belong for a shelf on `edge`: one per monitor, none
/// while the active X11 window (a game, a video) fills the screen.
pub fn edge_strips(edge: Edge) -> Vec<Rect> {
    with_display(|conn, index, atoms| {
        let screen = &conn.setup().roots[index];
        if active_window_is_fullscreen(conn, screen.root, atoms) {
            return Ok(Vec::new());
        }
        let areas = work_areas(conn, screen.root, atoms);
        let scale = read_scale(conn, screen.root);
        Ok(monitors(conn, screen)
            .0
            .into_iter()
            .map(|monitor| {
                let work = crate::linux_logic::output_work_area(monitor, &areas);
                let area = crate::linux_logic::dock_area(monitor, work, edge);
                crate::linux_logic::edge_strip_rect(
                    crate::hover::hover_activation_band_on(
                        monitor,
                        area,
                        edge,
                        scale,
                        Default::default(),
                    ),
                    edge,
                    crate::geometry::edge_is_physical(monitor, area, edge),
                    scale,
                )
            })
            .collect())
    })
    .unwrap_or_default()
}

fn active_window_is_fullscreen(conn: &RustConnection, root: Window, atoms: &Atoms) -> bool {
    let read = |window: Window, property: Atom, kind: AtomEnum| -> Vec<u32> {
        conn.get_property(false, window, property, kind, 0, 32)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(Iterator::collect))
            .unwrap_or_default()
    };
    read(root, atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW)
        .first()
        .filter(|&&window| window != x11rb::NONE)
        .is_some_and(|&window| {
            read(window, atoms._NET_WM_STATE, AtomEnum::ATOM)
                .contains(&atoms._NET_WM_STATE_FULLSCREEN)
        })
}

fn read_scale(conn: &RustConnection, root: Window) -> f32 {
    crate::linux_logic::resolve_x11_scale(
        std::env::var("WINIT_X11_SCALE_FACTOR").ok().as_deref(),
        read_xft_dpi(conn, root),
        std::env::var("GDK_SCALE").ok().as_deref(),
    )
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

/// `keyboard`: this window wants the keyboard. Some desktops only give it to a window that said so
/// before it appeared.
pub fn prepare_window(window: u32, keyboard: bool) -> Result<()> {
    with_display(|conn, screen, atoms| {
        let root = conn.setup().roots[screen].root;
        // A desktop reads the property as the window appears, and later only takes requests.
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
        for states in [
            [atoms._NET_WM_STATE_ABOVE, atoms._NET_WM_STATE_SKIP_TASKBAR],
            [atoms._NET_WM_STATE_SKIP_PAGER, 0],
        ] {
            const ADD: u32 = 1;
            let message = ClientMessageEvent::new(
                32,
                window,
                atoms._NET_WM_STATE,
                [ADD, states[0], states[1], 1, 0],
            );
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            conn.send_event(false, root, mask, message)
                .map_err(error)?;
        }
        // ICCCM InputHint. The WM can still activate the shelf on an explicit request.
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.WM_HINTS,
            atoms.WM_HINTS,
            &[1, u32::from(keyboard), 0, 0, 0, 0, 0, 0, 0],
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        Ok(())
    })
}

fn accept_keyboard(window: u32) -> Result<()> {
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

/// Give the keyboard to one of our windows, or ask the desktop to
/// ([`crate::linux::keyboard_on_request`]). `false` while the window is not on the screen yet, or
/// the desktop has not answered: ask again.
pub fn take_keyboard(window: u32) -> Result<bool> {
    let ask = crate::linux::keyboard_on_request();
    if ask && has_keyboard(window) {
        return Ok(true);
    }
    if ask {
        accept_keyboard(window)?;
    }
    with_display(|conn, index, atoms| {
        let root = conn.setup().roots[index].root;
        let shown = conn
            .get_window_attributes(window)
            .map_err(error)?
            .reply()
            .map_err(error)?
            .map_state
            == MapState::VIEWABLE;
        if shown && ask {
            // As a pager asks: the user opened the shelf just now, whatever window was in use.
            let message = ClientMessageEvent::new(
                32,
                window,
                atoms._NET_ACTIVE_WINDOW,
                [2, x11rb::CURRENT_TIME, 0, 0, 0],
            );
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            conn.send_event(false, root, mask, message)
                .map_err(error)?
                .check()
                .map_err(error)?;
        } else if shown {
            conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
                .map_err(error)?
                .check()
                .map_err(error)?;
        }
        Ok(shown && !ask)
    })
}

/// Give the keyboard up before our window goes away. A Wayland desktop hands it to the window that
/// had it before; nobody else can.
pub fn release_keyboard() -> Result<()> {
    with_display(|conn, _, _| {
        conn.set_input_focus(
            InputFocus::POINTER_ROOT,
            u32::from(InputFocus::POINTER_ROOT),
            x11rb::CURRENT_TIME,
        )
        .map_err(error)?
        .check()
        .map_err(error)
    })
}

/// Whether the pointer rests on a strip at the edge.
pub fn pointer_over_strip() -> bool {
    OVER_STRIP.load(Ordering::Acquire)
}

/// Whether `window` has the keyboard.
pub fn has_keyboard(window: u32) -> bool {
    with_display(|conn, _, _| {
        let focus = conn.get_input_focus().map_err(error)?.reply().map_err(error)?;
        Ok(focus.focus == window)
    })
    .unwrap_or(false)
}

/// Put `window` above the other windows the desktop does not manage.
pub fn raise(window: u32) -> Result<()> {
    with_display(|conn, _, _| {
        conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .map_err(error)?
            .check()
            .map_err(error)
    })
}

/// Without this some desktops first show the window in the middle of the screen.
fn appear_at(conn: &RustConnection, atoms: &Atoms, window: u32, rect: Rect) -> Result<()> {
    let reply = conn
        .get_property(false, window, atoms.WM_NORMAL_HINTS, atoms.WM_SIZE_HINTS, 0, 18)
        .map_err(error)?
        .reply()
        .map_err(error)?;
    let mut hints: Vec<u32> = reply.value32().map(Iterator::collect).unwrap_or_default();
    hints.resize(18, 0);
    // USPosition: the desktop does not look for a better place.
    hints[0] |= 1;
    hints[1] = rect.x as u32;
    hints[2] = rect.y as u32;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.WM_NORMAL_HINTS,
        atoms.WM_SIZE_HINTS,
        &hints,
    )
    .map_err(error)?
    .check()
    .map_err(error)
}

pub fn place(window: u32, rect: Rect) -> Result<()> {
    let sway = super::sway::running();
    with_display(|conn, _, atoms| {
        let state = conn.get_window_attributes(window).map_err(error)?;
        let hidden = state.reply().map_err(error)?.map_state == MapState::UNMAPPED;
        if hidden {
            appear_at(conn, atoms, window, rect)?;
        }
        if sway {
            if hidden {
                super::sway::appear_at(window, rect);
            }
            // Asking Sway for the size it already has puts the window in the middle again.
            let size = conn.get_geometry(window).map_err(error)?.reply().map_err(error)?;
            if (u32::from(size.width), u32::from(size.height)) == (rect.width, rect.height) {
                return Ok(());
            }
        }
        let mut aux = ConfigureWindowAux::new().x(rect.x).y(rect.y);
        if rect.width > 0 && rect.height > 0 {
            aux = aux.width(rect.width).height(rect.height);
        }
        conn.configure_window(window, &aux)
            .map_err(error)?
            .check()
            .map_err(error)?;
        Ok(())
    })?;
    if sway {
        super::sway::place(window, rect);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The shortcut at this index of the `shortcuts` passed to [`X11Inputs::start`].
    Shortcut(usize),
    Motion,
    Button { pressed: bool },
    /// A click on a strip: it was meant for whatever is below.
    StripPressed,
    /// Another app's drag came over a strip.
    StripDrag,
    /// Monitors, panels or the active window changed: the strips may belong elsewhere.
    Layout,
}

#[derive(Clone, Copy)]
pub enum PointerWatch {
    Buttons,
    ButtonsAndMotion,
}

pub struct X11Inputs {
    _worker: Worker,
    strips: Option<Strips>,
}

/// Invisible windows at the shelf's edge that feel the pointer on a Wayland desktop, where X11
/// hears nothing of it elsewhere. They live on the worker's connection, which gets their events.
/// Only requests without a reply are allowed here: waiting for one would take events away from
/// the worker's `poll`.
struct Strips {
    conn: Arc<RustConnection>,
    root: Window,
    visual: Visualid,
    colormap: Colormap,
    drags: EdgeDrag,
    atoms: Atoms,
    /// The same windows, for the worker.
    listed: Arc<Mutex<Vec<Window>>>,
    windows: RefCell<Vec<(Window, Rect)>>,
}

impl Strips {
    fn new(
        conn: Arc<RustConnection>,
        index: usize,
        listed: Arc<Mutex<Vec<Window>>>,
    ) -> Result<Self> {
        use randr::ConnectionExt as _;
        let screen = &conn.setup().roots[index];
        let root = screen.root;
        // A picture without colour or cover: the desktop draws nothing, but it takes the pointer.
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == 32)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == VisualClass::TRUE_COLOR)
            .map(|visual| visual.visual_id)
            .ok_or_else(|| error("X11 has no transparent windows"))?;
        let drags = EdgeDrag::new(&conn)?;
        let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
        let colormap = conn.generate_id().map_err(error)?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)
            .map_err(error)?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::SUBSTRUCTURE_NOTIFY),
        )
        .map_err(error)?;
        conn.randr_select_input(root, randr::NotifyMask::SCREEN_CHANGE)
            .map_err(error)?;
        conn.flush().map_err(error)?;
        Ok(Self {
            conn,
            root,
            visual,
            colormap,
            drags,
            atoms,
            listed,
            windows: RefCell::new(Vec::new()),
        })
    }

    /// KDE offers what a Wayland app drags only to windows it manages: be a panel there.
    fn manage(&self, window: Window, rect: Rect) -> Result<()> {
        let atoms = &self.atoms;
        // Position and size are the user's: the desktop does not look for a better place.
        let size = [1 | 2, rect.x as u32, rect.y as u32, rect.width, rect.height];
        let mut hints = [0; 18];
        hints[..5].copy_from_slice(&size);
        for (property, kind, values) in [
            (
                atoms._NET_WM_WINDOW_TYPE,
                u32::from(AtomEnum::ATOM),
                &[atoms._NET_WM_WINDOW_TYPE_DOCK][..],
            ),
            (atoms.WM_NORMAL_HINTS, atoms.WM_SIZE_HINTS, &hints[..]),
            // Never the keyboard.
            (atoms.WM_HINTS, atoms.WM_HINTS, &[1, 0, 0, 0, 0, 0, 0, 0, 0][..]),
            (
                atoms._NET_WM_STATE,
                u32::from(AtomEnum::ATOM),
                &[
                    atoms._NET_WM_STATE_ABOVE,
                    atoms._NET_WM_STATE_SKIP_TASKBAR,
                    atoms._NET_WM_STATE_SKIP_PAGER,
                ][..],
            ),
        ] {
            self.conn
                .change_property32(PropMode::REPLACE, window, property, kind, values)
                .map_err(error)?;
        }
        Ok(())
    }

    /// Whether anything had to move.
    fn set(&self, wanted: &[Rect]) -> Result<bool> {
        let mut windows = self.windows.borrow_mut();
        if windows.iter().map(|(_, rect)| rect).eq(wanted) {
            return Ok(false);
        }
        for (window, _) in windows.drain(..) {
            self.conn.destroy_window(window).map_err(error)?;
        }
        OVER_STRIP.store(false, Ordering::Release);
        for &rect in wanted {
            let window = self.conn.generate_id().map_err(error)?;
            self.conn
                .create_window(
                    32,
                    window,
                    self.root,
                    rect.x as i16,
                    rect.y as i16,
                    rect.width as u16,
                    rect.height as u16,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    self.visual,
                    &CreateWindowAux::new()
                        .background_pixel(0)
                        .border_pixel(0)
                        .colormap(self.colormap)
                        .override_redirect(u32::from(!kde_desktop()))
                        .event_mask(
                            EventMask::LEAVE_WINDOW
                                | EventMask::POINTER_MOTION
                                | EventMask::BUTTON_PRESS,
                        ),
                )
                .map_err(error)?;
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    AtomEnum::WM_NAME,
                    AtomEnum::STRING,
                    b"Slipstream edge",
                )
                .map_err(error)?;
            if kde_desktop() {
                self.manage(window, rect)?;
            }
            self.drags.watch(&self.conn, window)?;
            self.conn.map_window(window).map_err(error)?;
            windows.push((window, rect));
        }
        *self.listed.lock().unwrap_or_else(|e| e.into_inner()) =
            windows.iter().map(|&(window, _)| window).collect();
        self.conn.flush().map_err(error)?;
        Ok(true)
    }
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
        let conn = Arc::new(conn);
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
        let on_top = if wayland_session() {
            conn.change_window_attributes(
                root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
            )
            .map_err(error)?;
            Some(OnTop::new(&conn, root)?)
        } else {
            None
        };
        // Only a Wayland desktop hides the pointer from us.
        let strips = match &on_top {
            Some(on_top) if matches!(pointer, Some(PointerWatch::ButtonsAndMotion)) => {
                Strips::new(conn.clone(), index, on_top.strips())
                    .inspect_err(|err| failures.push((None, format!("Shelf edge: {err}"))))
                    .ok()
            }
            _ => None,
        };
        let layout = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
        let has_strips = strips.is_some();
        let drags = strips.as_ref().map(|strips| strips.drags);
        let worker = Worker::start(conn, "shelf-x11-input", 128 * 1024, move |conn, event| {
            match event {
                Event::KeyPress(event) => {
                    for ((code, masks), action) in &bindings {
                        if event.detail == *code && masks.contains(&(u16::from(event.state) & 0xff))
                        {
                            callback(*action);
                        }
                    }
                }
                // Core pointer events only come from the strips.
                Event::LeaveNotify(_) => {
                    OVER_STRIP.store(false, Ordering::Release);
                    callback(Input::Motion);
                }
                // Not EnterNotify: that also comes when our shelf closes over the place where X11 last
                // saw the pointer, however long ago it went on to a Wayland window.
                Event::MotionNotify(_) => {
                    OVER_STRIP.store(true, Ordering::Release);
                    callback(Input::Motion);
                }
                Event::ButtonPress(_) => callback(Input::StripPressed),
                Event::ClientMessage(event)
                    if drags.is_some_and(|drags| drags.entered(conn, &event)) =>
                {
                    callback(Input::StripDrag);
                }
                Event::MapNotify(event) => {
                    if let Some(on_top) = &on_top {
                        on_top.appeared(conn, &event);
                    }
                }
                Event::ConfigureNotify(event) => {
                    if let Some(on_top) = &on_top {
                        on_top.moved(&event);
                    }
                }
                Event::RandrScreenChangeNotify(_) => callback(Input::Layout),
                Event::PropertyNotify(event)
                    if has_strips
                        && [
                            layout._NET_WORKAREA,
                            layout._NET_CURRENT_DESKTOP,
                            layout._NET_ACTIVE_WINDOW,
                        ]
                        .contains(&event.atom) =>
                {
                    callback(Input::Layout);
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
        Ok((
            Self {
                _worker: worker,
                strips,
            },
            failures,
        ))
    }

    /// Whether this session needs [`Self::set_strips`] to feel the pointer at the edge.
    pub fn has_strips(&self) -> bool {
        self.strips.is_some()
    }

    /// Move the strips to these places ([`edge_strips`]), or remove them.
    pub fn set_strips(&self, wanted: &[Rect]) -> Result<bool> {
        self.strips
            .as_ref()
            .map_or(Ok(false), |strips| strips.set(wanted))
    }
}

impl Drop for X11Inputs {
    fn drop(&mut self) {
        if self.set_strips(&[]).is_ok() {
            OVER_STRIP.store(false, Ordering::Release);
        }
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
