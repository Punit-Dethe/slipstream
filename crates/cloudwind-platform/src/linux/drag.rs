//! Xdnd source for the X11 Shelf.

use std::{
    cell::RefCell,
    os::unix::ffi::OsStrExt,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{xproto::*, Event},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, NONE,
};
use xkeysym::key;

use crate::{
    linux_logic::encode_file_uri, DragOutcome, DragPayload, PlatformError, Result,
    ShelfWindowHandle,
};

use super::{error, x11::window_id};

x11rb::atom_manager! {
    Atoms: AtomCookie {
        XdndSelection,
        XdndAware,
        XdndProxy,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndTypeList,
        XdndActionList,
        XdndActionCopy,
        TARGETS,
        TIMESTAMP,
        UTF8_STRING,
        URI_LIST: b"text/uri-list",
        PLAIN: b"text/plain",
        PLAIN_UTF8: b"text/plain;charset=utf-8",
    }
}

const WAYLAND_DRAG: &str = "Drag-out on Wayland";
const PROTECTED_DRAG: &str = "Dragging protected items";

pub fn drag_error_message(error: &PlatformError) -> &'static str {
    match error {
        PlatformError::Unsupported(WAYLAND_DRAG) => "Wayland drag unavailable. Use Copy and Paste.",
        PlatformError::Unsupported(PROTECTED_DRAG) => "Use Copy for protected items.",
        PlatformError::InvalidArgument(message) if message == "Item is too large to drag" => {
            "Item too large to drag. Use Copy and Paste."
        }
        _ => "Couldn’t start drag. Use Copy and Paste.",
    }
}

const POLL_INTERVAL: Duration = Duration::from_millis(16);
const STATUS_TIMEOUT: Duration = Duration::from_millis(500);
const DROP_TIMEOUT: Duration = Duration::from_secs(5);

struct DragSession {
    result: Receiver<Result<DragOutcome>>,
    cancelled: Arc<AtomicBool>,
}

thread_local! {
    static SESSION: RefCell<Option<DragSession>> = const { RefCell::new(None) };
}

pub fn cancel_drag() {
    SESSION.with_borrow(|pending| {
        if let Some(session) = pending {
            session.cancelled.store(true, Ordering::Relaxed);
        }
    });
}

pub(crate) fn start_drag(handle: &ShelfWindowHandle, payload: DragPayload) -> Result<DragOutcome> {
    let source = window_id(handle).ok_or(PlatformError::Unsupported(WAYLAND_DRAG))?;
    if matches!(payload, DragPayload::Opaque(_)) {
        return Err(PlatformError::Unsupported(PROTECTED_DRAG));
    }
    SESSION.with_borrow_mut(|pending| {
        if pending.is_some() {
            return Ok(DragOutcome::Cancelled);
        }
        let (send, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        thread::Builder::new()
            .name("x11-drag".into())
            .spawn(move || {
                let _ = send
                    .send(Drag::new(source, payload).and_then(|drag| drag.run(&worker_cancelled)));
            })?;
        *pending = Some(DragSession { result, cancelled });
        Ok(DragOutcome::Started)
    })
}

pub fn drag_is_cancelled() -> bool {
    SESSION.with_borrow(|pending| {
        pending
            .as_ref()
            .is_some_and(|session| session.cancelled.load(Ordering::Relaxed))
    })
}

/// Check for completion from the UI thread that started the drag.
pub fn poll_drag_result() -> Option<Result<DragOutcome>> {
    SESSION.with_borrow_mut(|pending| {
        let result = match pending.as_ref()?.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(error("X11 drag session ended")),
        };
        pending.take();
        Some(result)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    window: Window,
    receiver: Window,
    version: u32,
}

struct Hover {
    target: Target,
    position: Option<(i16, i16)>,
    waiting_since: Option<Instant>,
    accepted: bool,
}

struct Drag {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    shelf: Window,
    owner: Window,
    timestamp: Timestamp,
    types: Vec<Atom>,
    uris: String,
    text: String,
    escape: Option<Keycode>,
}

impl Drag {
    fn new(shelf: Window, payload: DragPayload) -> Result<Self> {
        let (conn, _) = x11rb::connect(None).map_err(error)?;
        let root = conn
            .get_geometry(shelf)
            .map_err(error)?
            .reply()
            .map_err(error)?
            .root;
        let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
        let (files, text) = match payload {
            DragPayload::Files(files) => (files, String::new()),
            DragPayload::Text(text) => (Vec::new(), text),
            DragPayload::Mixed { files, text } => (files, text),
            DragPayload::Opaque(_) => return Err(PlatformError::Unsupported(PROTECTED_DRAG)),
        };
        let mut uris = String::new();
        for file in files {
            if file.is_absolute() {
                uris.push_str(&encode_file_uri(file.as_os_str().as_bytes()));
                uris.push_str("\r\n");
            }
        }
        let mut types = Vec::new();
        if !uris.is_empty() {
            types.push(atoms.URI_LIST);
        }
        if !text.is_empty() {
            types.extend([atoms.UTF8_STRING, atoms.PLAIN_UTF8, atoms.PLAIN]);
        }
        if types.is_empty() {
            return Err(PlatformError::InvalidArgument("Nothing to drag".into()));
        }
        if uris.len().max(text.len()) > conn.maximum_request_bytes().saturating_sub(32) {
            return Err(PlatformError::InvalidArgument(
                "Item is too large to drag".into(),
            ));
        }

        // Own the selection on this connection so the drag worker receives requests and replies.
        let owner = conn.generate_id().map_err(error)?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            owner,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        conn.change_property32(
            PropMode::REPLACE,
            owner,
            atoms.XdndActionList,
            AtomEnum::ATOM,
            &[atoms.XdndActionCopy],
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        let timestamp = loop {
            if let Event::PropertyNotify(event) = conn.wait_for_event().map_err(error)? {
                if event.window == owner && event.atom == atoms.XdndActionList {
                    break event.time;
                }
            }
        };
        if types.len() > 3 {
            conn.change_property32(
                PropMode::REPLACE,
                owner,
                atoms.XdndTypeList,
                AtomEnum::ATOM,
                &types,
            )
            .map_err(error)?
            .check()
            .map_err(error)?;
        }
        let escape = escape_keycode(&conn);
        Ok(Self {
            conn,
            atoms,
            root,
            shelf,
            owner,
            timestamp,
            types,
            uris,
            text,
            escape,
        })
    }

    fn run(self, cancelled: &AtomicBool) -> Result<DragOutcome> {
        let pointer = self
            .conn
            .query_pointer(self.root)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        let selection = self.atoms.XdndSelection;
        if !pointer.mask.contains(KeyButMask::BUTTON1)
            || self
                .conn
                .get_selection_owner(selection)
                .map_err(error)?
                .reply()
                .map_err(error)?
                .owner
                != NONE
        {
            return Ok(DragOutcome::Cancelled);
        }
        self.conn
            .set_selection_owner(self.owner, selection, self.timestamp)
            .map_err(error)?
            .check()
            .map_err(error)?;
        if self
            .conn
            .get_selection_owner(selection)
            .map_err(error)?
            .reply()
            .map_err(error)?
            .owner
            != self.owner
        {
            return Ok(DragOutcome::Cancelled);
        }

        // Winit already has the implicit pointer grab from the press. Query the root on a separate
        // connection to locate the target and keep the UI event loop responsive.
        let mut hover: Option<Hover> = None;
        let mut released = None;
        let mut dropped_at = None;
        loop {
            while let Some(event) = self.conn.poll_for_event().map_err(error)? {
                match event {
                    Event::SelectionClear(event) if event.selection == selection => {
                        self.leave(hover.as_ref().filter(|_| dropped_at.is_none()))?;
                        return Ok(DragOutcome::Cancelled);
                    }
                    Event::SelectionRequest(request) if request.selection == selection => {
                        self.serve_selection(request)?;
                    }
                    Event::ClientMessage(event)
                        if event.window == self.owner && event.format == 32 =>
                    {
                        let data = event.data.as_data32();
                        if let Some(hover) = hover.as_mut().filter(|h| h.target.window == data[0]) {
                            if event.type_ == self.atoms.XdndStatus && dropped_at.is_none() {
                                hover.waiting_since = None;
                                hover.accepted =
                                    data[1] & 1 != 0 && data[4] == self.atoms.XdndActionCopy;
                            } else if event.type_ == self.atoms.XdndFinished && dropped_at.is_some()
                            {
                                return Ok(if hover.target.version < 5 || data[1] & 1 != 0 {
                                    DragOutcome::Copied
                                } else {
                                    DragOutcome::Cancelled
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }

            if let Some(time) = dropped_at {
                if Instant::now().duration_since(time) >= DROP_TIMEOUT {
                    return Ok(DragOutcome::Cancelled);
                }
            } else {
                if self.escape_pressed()? {
                    cancelled.store(true, Ordering::Relaxed);
                }
                if cancelled.load(Ordering::Relaxed) {
                    self.leave(hover.as_ref())?;
                    return Ok(DragOutcome::Cancelled);
                }
                let (target, position) = if let Some((_, target, position)) = released {
                    (target, position)
                } else {
                    let pointer = self
                        .conn
                        .query_pointer(self.root)
                        .map_err(error)?
                        .reply()
                        .map_err(error)?;
                    let target = self.target_at(pointer.child);
                    let position = (pointer.root_x, pointer.root_y);
                    if !pointer.mask.contains(KeyButMask::BUTTON1) {
                        released = Some((Instant::now(), target, position));
                    }
                    (target, position)
                };
                if hover.as_ref().map(|hover| hover.target) != target {
                    self.leave(hover.as_ref())?;
                    hover = target.map(|target| self.enter(target)).transpose()?;
                }
                if let Some(target) = hover.as_mut() {
                    if target.waiting_since.is_none() && target.position != Some(position) {
                        self.send(
                            target.target,
                            self.atoms.XdndPosition,
                            [
                                self.owner,
                                0,
                                pack_position(position),
                                self.timestamp,
                                self.atoms.XdndActionCopy,
                            ],
                        )?;
                        target.position = Some(position);
                        target.waiting_since = Some(Instant::now());
                    }
                }
                if let Some((released_at, _, _)) = released {
                    match hover.as_ref() {
                        Some(h) if h.waiting_since.is_none() && h.accepted => {
                            self.send(
                                h.target,
                                self.atoms.XdndDrop,
                                [self.owner, 0, self.timestamp, 0, 0],
                            )?;
                            dropped_at = Some(Instant::now());
                        }
                        Some(h)
                            if h.waiting_since.is_some()
                                && released_at.elapsed() < STATUS_TIMEOUT => {}
                        _ => {
                            self.leave(hover.as_ref())?;
                            return Ok(DragOutcome::Cancelled);
                        }
                    }
                }
            }
            self.conn.flush().map_err(error)?;
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn target_at(&self, mut child: Window) -> Option<Target> {
        while child != NONE && child != self.shelf {
            let proxy = |window| self.property(window, self.atoms.XdndProxy, AtomEnum::WINDOW);
            let receiver = proxy(child)
                .filter(|&id| proxy(id) == Some(id))
                .unwrap_or(child);
            if let Some(version) = self
                .property(receiver, self.atoms.XdndAware, AtomEnum::ATOM)
                .filter(|&v| v >= 3)
            {
                return Some(Target {
                    window: child,
                    receiver,
                    version: version.min(5),
                });
            }
            child = self.conn.query_pointer(child).ok()?.reply().ok()?.child;
        }
        None
    }

    fn property(&self, window: Window, property: Atom, kind: AtomEnum) -> Option<u32> {
        let reply = self
            .conn
            .get_property(false, window, property, kind, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32().and_then(|mut values| values.next())
    }

    fn enter(&self, target: Target) -> Result<Hover> {
        let mut data = [self.owner, target.version << 24, 0, 0, 0];
        if self.types.len() > 3 {
            data[1] |= 1;
        }
        for (slot, &kind) in data[2..].iter_mut().zip(&self.types) {
            *slot = kind;
        }
        self.send(target, self.atoms.XdndEnter, data)?;
        Ok(Hover {
            target,
            position: None,
            waiting_since: None,
            accepted: false,
        })
    }

    fn leave(&self, hover: Option<&Hover>) -> Result<()> {
        if let Some(hover) = hover {
            self.send(hover.target, self.atoms.XdndLeave, [self.owner, 0, 0, 0, 0])?;
            self.conn.flush().map_err(error)?;
        }
        Ok(())
    }

    fn send(&self, target: Target, message: Atom, data: [u32; 5]) -> Result<()> {
        self.conn
            .send_event(
                false,
                target.receiver,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, target.window, message, data),
            )
            .map_err(error)?;
        Ok(())
    }

    fn serve_selection(&self, request: SelectionRequestEvent) -> Result<()> {
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let sent = if request.target == self.atoms.TARGETS {
            let mut types = self.types.clone();
            types.extend([self.atoms.TARGETS, self.atoms.TIMESTAMP]);
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &types,
                )
                .map_err(error)?
                .check()
                .is_ok()
        } else if request.target == self.atoms.TIMESTAMP {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::INTEGER,
                    &[self.timestamp],
                )
                .map_err(error)?
                .check()
                .is_ok()
        } else if self.types.contains(&request.target) {
            let value = if request.target == self.atoms.URI_LIST {
                &self.uris
            } else {
                &self.text
            };
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    request.target,
                    value.as_bytes(),
                )
                .map_err(error)?
                .check()
                .is_ok()
        } else {
            false
        };
        self.conn
            .send_event(
                false,
                request.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: if sent { property } else { NONE },
                },
            )
            .map_err(error)?;
        Ok(())
    }

    fn escape_pressed(&self) -> Result<bool> {
        let Some(code) = self.escape else {
            return Ok(false);
        };
        let keys = self
            .conn
            .query_keymap()
            .map_err(error)?
            .reply()
            .map_err(error)?
            .keys;
        Ok(keys[usize::from(code / 8)] & (1 << (code % 8)) != 0)
    }
}

fn escape_keycode(conn: &RustConnection) -> Option<Keycode> {
    let setup = conn.setup();
    let count = setup
        .max_keycode
        .checked_sub(setup.min_keycode)?
        .checked_add(1)?;
    let mapping = conn
        .get_keyboard_mapping(setup.min_keycode, count)
        .ok()?
        .reply()
        .ok()?;
    let width = usize::from(mapping.keysyms_per_keycode);
    if width == 0 {
        return None;
    }
    let offset = mapping
        .keysyms
        .chunks(width)
        .position(|symbols| symbols.contains(&key::Escape))?;
    setup.min_keycode.checked_add(u8::try_from(offset).ok()?)
}

fn pack_position((x, y): (i16, i16)) -> u32 {
    (u32::from(x as u16) << 16) | u32::from(y as u16)
}
