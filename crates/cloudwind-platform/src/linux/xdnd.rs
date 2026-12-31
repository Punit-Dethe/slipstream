//! What both directions of X11 drag and drop (XDND version 5) share: the atoms, the messages, and
//! the hook that hands us the messages for winit's windows. The strips at the screen edge and
//! the desktops' helper windows are here too.
//!
//! X11 sends drag messages to the program that created the window, which is winit's connection.
//! winit only understands files, and answers everything else with "not here". `XdndProxy` would
//! redirect the messages, but no Wayland compositor looks at it. So the messages are taken where
//! Xlib turns them into events (`XESetWireToEvent`, Xlib's own extension hook), before winit sees
//! them. Nothing else of winit changes.

use std::{
    cell::Cell,
    collections::HashMap,
    ffi::{c_int, c_void, CStr},
    sync::{Arc, Mutex, OnceLock},
};

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use x11rb::{
    connection::Connection,
    protocol::{xproto::*, Event},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    x11_utils::TryParse,
    NONE,
};

use crate::{DropSink, PlatformError, Point, Rect, Result};

use super::error;

pub(super) const VERSION: u32 = 5;

x11rb::atom_manager! {
    pub(super) Atoms: AtomCookie {
        XdndAware,
        XdndProxy,
        XdndSelection,
        XdndTypeList,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        TARGETS,
        TIMESTAMP,
        INCR,
        UTF8_STRING,
        TEXT,
        URI_LIST: b"text/uri-list",
        PLAIN: b"text/plain",
        PLAIN_UTF8: b"text/plain;charset=utf-8",
        PLAIN_UTF8_UPPER: b"text/plain;charset=UTF-8",
        HTML: b"text/html",
        PNG: b"image/png",
        MOZ_URL: b"text/x-moz-url",
        OPAQUE: b"application/x-slipstream-opaque-drag",
        TRANSFER: b"_SLIPSTREAM_DRAG",
    }
}

/// `CLOUDWIND_SHELF_DRAG_TRACE=1` prints each step of a drag, on Windows too.
pub(super) fn trace(line: std::fmt::Arguments<'_>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("CLOUDWIND_SHELF_DRAG_TRACE").is_some()) {
        eprintln!("drag: {line}");
    }
}

/// The five words of an XDND message.
pub(super) type Words = [u32; 5];

pub(super) fn send(
    conn: &RustConnection,
    to: Window,
    window: Window,
    kind: Atom,
    words: Words,
) -> Result<()> {
    let event = ClientMessageEvent::new(32, window, kind, words);
    conn.send_event(false, to, EventMask::NO_EVENT, event)
        .map_err(error)?;
    conn.flush().map_err(error)
}

/// `XdndStatus`: whether a drop is welcome here. An empty rectangle and bit 1 ask the source to
/// report every move.
pub(super) fn status(atoms: &Atoms, window: Window, accepted: bool) -> Words {
    let action = if accepted { atoms.XdndActionCopy } else { NONE };
    [window, 2 | u32::from(accepted), 0, 0, action]
}

/// `XdndFinished`: the source may forget the data now.
pub(super) fn finished(atoms: &Atoms, window: Window, accepted: bool) -> Words {
    let action = if accepted { atoms.XdndActionCopy } else { NONE };
    [window, u32::from(accepted), action, 0, 0]
}

pub(super) fn pack_point(x: i32, y: i32) -> u32 {
    let clamp = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16;
    u32::from(clamp(x)) << 16 | u32::from(clamp(y))
}

pub(super) fn unpack_point(word: u32) -> (i16, i16) {
    ((word >> 16) as u16 as i16, word as u16 as i16)
}

/// The types named in an `XdndEnter`: up to three in the message itself, more in a property.
pub(super) fn offered_types(conn: &RustConnection, atoms: &Atoms, words: &Words) -> Vec<Atom> {
    if words[1] & 1 == 0 {
        return words[2..].iter().copied().filter(|&atom| atom != NONE).collect();
    }
    let reply = conn
        .get_property(false, words[0], atoms.XdndTypeList, AtomEnum::ATOM, 0, 1024)
        .ok()
        .and_then(|cookie| cookie.reply().ok());
    reply
        .and_then(|reply| reply.value32().map(Iterator::collect))
        .unwrap_or_default()
}

/// An unmapped helper window: the drag's source, or where dropped data arrives.
pub(super) fn helper_window(conn: &RustConnection, screen: usize) -> Result<Window> {
    let window = conn.generate_id().map_err(error)?;
    let root = conn.setup().roots[screen].root;
    let aux = CreateWindowAux::new()
        .override_redirect(1)
        .event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(0, window, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux)
        .map_err(error)?
        .check()
        .map_err(error)?;
    Ok(window)
}

// ---- winit's connection ----------------------------------------------------------------------

/// The few Xlib calls we make on winit's own connection. libX11 is already loaded by then.
struct Xlib {
    display: *mut c_void,
    ungrab_pointer: unsafe extern "C" fn(*mut c_void, libc::c_ulong) -> c_int,
    sync: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
}

// Safety: only used on the UI thread; Xlib's own lock (winit calls XInitThreads) covers the rest.
unsafe impl Send for Xlib {}
unsafe impl Sync for Xlib {}

type WireToEvent = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int;

static XLIB: OnceLock<Option<Xlib>> = OnceLock::new();
static DEFAULT_HANDLER: OnceLock<WireToEvent> = OnceLock::new();
/// `XdndEnter`, `Position`, `Leave` and `Drop`.
static MESSAGES: OnceLock<[Atom; 4]> = OnceLock::new();
static UI_RUNNER: OnceLock<fn(Box<dyn FnOnce() + Send>)> = OnceLock::new();
static TARGETS: Mutex<Option<HashMap<Window, Arc<dyn DropSink>>>> = Mutex::new(None);

/// How this crate gets work onto the UI thread. Drop targets need it; set it once at the start.
pub fn set_ui_runner(run: fn(Box<dyn FnOnce() + Send>)) {
    let _ = UI_RUNNER.set(run);
}

pub(super) fn on_ui(work: impl FnOnce() + Send + 'static) {
    if let Some(run) = UI_RUNNER.get() {
        run(Box::new(work));
    }
}

/// Tell drag and drop which connection the app's windows live on. Call it on the UI thread with
/// any window of the app; only the first call does something.
pub fn attach_display(window: &(impl HasDisplayHandle + ?Sized)) {
    let Ok(handle) = window.display_handle() else {
        return;
    };
    match handle.as_raw() {
        RawDisplayHandle::Xlib(handle) => {
            let Some(display) = handle.display else {
                return;
            };
            XLIB.get_or_init(|| unsafe { attach_xlib(display.as_ptr()) });
        }
        RawDisplayHandle::Wayland(handle) => super::wayland_dnd::attach(handle.display.as_ptr()),
        _ => {}
    }
}

unsafe fn attach_xlib(display: *mut c_void) -> Option<Xlib> {
    unsafe {
        let lib = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return None;
        }
        let symbol = |name: &CStr| {
            let found = libc::dlsym(lib, name.as_ptr());
            (!found.is_null()).then_some(found)
        };
        let xlib = Xlib {
            display,
            ungrab_pointer: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void, libc::c_ulong) -> c_int,
            >(symbol(c"XUngrabPointer")?),
            sync: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
            >(symbol(c"XSync")?),
        };
        let set_handler = std::mem::transmute::<
            *mut c_void,
            unsafe extern "C" fn(*mut c_void, c_int, WireToEvent) -> Option<WireToEvent>,
        >(symbol(c"XESetWireToEvent")?);
        let atoms = {
            let (conn, _) = x11rb::connect(None).ok()?;
            let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
            [atoms.XdndEnter, atoms.XdndPosition, atoms.XdndLeave, atoms.XdndDrop]
        };
        let _ = MESSAGES.set(atoms);
        let previous = set_handler(display, CLIENT_MESSAGE_EVENT.into(), wire_to_event)?;
        let _ = DEFAULT_HANDLER.set(previous);
        Some(xlib)
    }
}

/// Runs inside Xlib with its connection locked: take the message, touch nothing else.
unsafe extern "C" fn wire_to_event(
    display: *mut c_void,
    event: *mut c_void,
    wire: *mut c_void,
) -> c_int {
    let Some(default) = DEFAULT_HANDLER.get() else {
        return 0;
    };
    // Xlib's own handler also counts the request numbers, so it runs for every message.
    let keep = unsafe { default(display, event, wire) };
    let bytes = unsafe { std::slice::from_raw_parts(wire.cast::<u8>().cast_const(), 32) };
    let Ok((message, _)) = ClientMessageEvent::try_parse(bytes) else {
        return keep;
    };
    if keep == 0
        || message.format != 32
        || !MESSAGES.get().is_some_and(|known| known.contains(&message.type_))
        || !is_target(message.window)
    {
        return keep;
    }
    // Not across the C frame.
    let _ = std::panic::catch_unwind(|| {
        on_ui(move || super::drop_in::message(message.window, message.type_, message.data.as_data32()))
    });
    0
}

/// Let go of the button grab the server gave winit when the mouse button went down. Only one
/// connection can follow the pointer, and during a drag that has to be the drag's own.
pub(super) fn release_winit_pointer() {
    if let Some(Some(xlib)) = XLIB.get() {
        unsafe {
            (xlib.ungrab_pointer)(xlib.display, 0);
            (xlib.sync)(xlib.display, 0);
        }
    }
}

fn targets<T>(use_them: impl FnOnce(&mut HashMap<Window, Arc<dyn DropSink>>) -> T) -> T {
    let mut targets = TARGETS.lock().unwrap_or_else(|poison| poison.into_inner());
    use_them(targets.get_or_insert_default())
}

/// The window is one of ours and takes drops through [`crate::register_drop_target`].
pub(super) fn is_target(window: Window) -> bool {
    targets(|targets| targets.contains_key(&window))
}

pub(super) fn sink_of(window: Window) -> Option<Arc<dyn DropSink>> {
    targets(|targets| targets.get(&window).cloned())
}

pub(super) struct Registration(Window);

pub(super) fn register(window: Window, sink: Arc<dyn DropSink>) -> Result<Registration> {
    trace(format_args!("attached: {}", matches!(XLIB.get(), Some(Some(_)))));
    if !matches!(XLIB.get(), Some(Some(_))) || UI_RUNNER.get().is_none() {
        return Err(PlatformError::Unsupported("drops without an attached X11 display"));
    }
    targets(|targets| targets.insert(window, sink));
    trace(format_args!("window {window:#x} takes drops"));
    Ok(Registration(window))
}

impl Drop for Registration {
    fn drop(&mut self) {
        targets(|targets| targets.remove(&self.0));
        super::drop_in::window_gone(self.0);
    }
}

// ---- the closed shelf's edge -----------------------------------------------------------------

/// While an X11 program drags something, a Wayland desktop lays a window of its own over the Wayland
/// app under the pointer, to pass the drag on. It overlooks windows it does not manage, like the
/// shelf and the strips, and would cover them: a card dropped on a collection would end up in the
/// app behind the shelf. This brings ours back to the top whenever such a window appears.
pub(super) struct OnTop {
    root: Window,
    wm_check: Atom,
    /// The desktop's window that appeared last.
    helper: Cell<Window>,
    strips: Arc<Mutex<Vec<Window>>>,
}

impl OnTop {
    pub(super) fn new(conn: &RustConnection, root: Window) -> Result<Self> {
        let wm_check = conn
            .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")
            .map_err(error)?
            .reply()
            .map_err(error)?
            .atom;
        Ok(Self {
            root,
            wm_check,
            helper: Cell::new(NONE),
            strips: Arc::default(),
        })
    }

    /// Where the strips that exist now have to be listed.
    pub(super) fn strips(&self) -> Arc<Mutex<Vec<Window>>> {
        self.strips.clone()
    }

    /// For every window that appears on the screen.
    pub(super) fn appeared(&self, conn: &RustConnection, event: &MapNotifyEvent) {
        if !event.override_redirect {
            return;
        }
        let desktop = conn
            .get_property(false, self.root, self.wm_check, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32()?.next());
        // Windows of one program share the upper part of their number.
        let program = !conn.setup().resource_id_mask;
        if desktop.is_none_or(|desktop| desktop & program != event.window & program) {
            return;
        }
        self.helper.set(event.window);
        let mut ours: Vec<Window> = targets(|targets| targets.keys().copied().collect());
        ours.extend(self.strips.lock().unwrap_or_else(|e| e.into_inner()).iter());
        let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        for window in ours {
            let _ = conn.configure_window(window, &above);
        }
        let _ = conn.flush();
    }

    /// For every window that moves. The desktop makes a helper it hides tiny.
    pub(super) fn moved(&self, event: &ConfigureNotifyEvent) {
        if event.window == self.helper.get() && event.width > 1 && event.height > 1 {
            let place = Rect::new(
                event.x.into(),
                event.y.into(),
                event.width.into(),
                event.height.into(),
            );
            let mut last = HELPER.lock().unwrap_or_else(|e| e.into_inner());
            *last = Some(Helper {
                window: event.window,
                place,
                count: last.map_or(0, |last| last.count.wrapping_add(1)),
            });
        }
    }
}

/// The desktop's helper window, and the place of the app it stood for.
///
/// GNOME only shows its helper when the pointer comes to another window than before, counting
/// from the last drag, and it does not count the shelf. So the second card in a row that goes
/// straight to the same app finds no helper there. The hidden one still listens.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Helper {
    pub(super) window: Window,
    place: Rect,
    /// Tells one appearance from the next at the same place.
    count: u32,
}

static HELPER: Mutex<Option<Helper>> = Mutex::new(None);

/// The helper that appeared last, in this drag or one before.
pub(super) fn last_helper() -> Option<Helper> {
    *HELPER.lock().unwrap_or_else(|e| e.into_inner())
}

impl Helper {
    /// Whether it still listens at `at`: nothing appeared since, and there is no panel.
    pub(super) fn listens(&self, at: (i32, i32)) -> bool {
        let at = Point { x: at.0, y: at.1 };
        self.place.contains(at) && last_helper() == Some(*self) && super::x11::in_work_area(at)
    }
}

/// Makes the strips at the screen edge notice drags from other apps. It works on the connection
/// that created them, because that is where the messages arrive.
#[derive(Clone, Copy)]
pub(super) struct EdgeDrag(Atoms);

impl EdgeDrag {
    pub(super) fn new(conn: &RustConnection) -> Result<Self> {
        Ok(Self(Atoms::new(conn).map_err(error)?.reply().map_err(error)?))
    }

    /// Without waiting for an answer: another thread reads this connection.
    pub(super) fn watch(&self, conn: &RustConnection, strip: Window) -> Result<()> {
        let kind = AtomEnum::ATOM;
        conn.change_property32(PropMode::REPLACE, strip, self.0.XdndAware, kind, &[VERSION])
            .map(|_| ())
            .map_err(error)
    }

    /// True once for each drag that comes over a strip with something the shelf can keep.
    pub(super) fn entered(&self, conn: &RustConnection, message: &ClientMessageEvent) -> bool {
        if message.format != 32 {
            return false;
        }
        let (atoms, strip) = (&self.0, message.window);
        let words = message.data.as_data32();
        // A source that is gone in the meantime needs no answer.
        if message.type_ == atoms.XdndEnter {
            // Our own card on its way out must not open the shelf again.
            return words[0] != super::drag_out::own_source()
                && super::drop_in::takes(atoms, &offered_types(conn, atoms, &words));
        } else if message.type_ == atoms.XdndPosition {
            // The strip itself takes nothing. The answer keeps the source going.
            let _ = send(conn, words[0], words[0], atoms.XdndStatus, status(atoms, strip, false));
        } else if message.type_ == atoms.XdndDrop {
            let _ = send(conn, words[0], words[0], atoms.XdndFinished, finished(atoms, strip, false));
        }
        false
    }
}

/// Notices that some program begins a drag: it takes `XdndSelection`, and compositors take it for
/// Wayland apps. Nothing says when the drag ends without coming here.
pub struct DragWatch(RustConnection);

impl DragWatch {
    pub fn new() -> Result<Self> {
        use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
        let (conn, screen) = x11rb::connect(None).map_err(error)?;
        let root = conn.setup().roots[screen].root;
        let atom = conn.intern_atom(false, b"XdndSelection").map_err(error)?;
        conn.xfixes_query_version(5, 0).map_err(error)?.reply().map_err(error)?;
        let atom = atom.reply().map_err(error)?.atom;
        conn.xfixes_select_selection_input(root, atom, SelectionEventMask::SET_SELECTION_OWNER)
            .map_err(error)?
            .check()
            .map_err(error)?;
        Ok(Self(conn))
    }

    pub fn started(&self) -> bool {
        while let Ok(Some(event)) = self.0.poll_for_event() {
            if matches!(event, Event::XfixesSelectionNotify(event) if event.owner != x11rb::NONE) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_keep_their_sign_on_monitors_left_of_the_first() {
        for (x, y) in [(0, 0), (1919, 1079), (-1920, -200), (32767, -32768)] {
            assert_eq!(unpack_point(pack_point(x, y)), (x as i16, y as i16));
        }
        assert_eq!(unpack_point(pack_point(70_000, -70_000)), (32767, -32768));
        assert_eq!(pack_point(3, 4), 3 << 16 | 4);
    }
}
