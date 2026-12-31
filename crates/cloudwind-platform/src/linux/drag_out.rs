//! Dragging out of an X11 window (also under XWayland): an XDND source on its own connection.
//!
//! [`start_drag`] returns at once with [`DragOutcome::Started`]; a thread follows the pointer,
//! talks to the windows under it and hands over the data. [`drag_in_progress`] turns false when
//! the button is up and the drop is decided. The thread stays a little longer when another app
//! still has to fetch the data. Whatever happens to the thread, closing its connection gives the
//! pointer, the keyboard and the selection back.
//!
//! Wayland compositors take part as ordinary X11 programs: they put a window of their own under
//! the pointer while it is over a Wayland app, and pass on what is said to that window.

use std::{
    collections::HashMap,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::{Duration, Instant},
};

use x11rb::{
    connection::{Connection, RequestConnection},
    cursor::Handle as CursorTheme,
    protocol::{shape, xfixes, xproto::*, Event},
    resource_manager,
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

use crate::{
    linux_logic::encode_file_uri, DragOutcome, DragPayload, PlatformError, Result,
    ShelfWindowHandle,
};

use super::{
    error,
    xdnd::{self, trace, Atoms, Words},
};

/// The pointer is looked at again this often, for windows that appear under a resting pointer.
const LOOK_AGAIN: Duration = Duration::from_millis(100);
/// How long a target may think about a drop after the button is up.
const ANSWER_TIME: Duration = Duration::from_secs(4);
/// How long a target may be silent while it fetches the data.
const FETCH_TIME: Duration = Duration::from_secs(30);
/// Our own shelf answers in milliseconds.
const OWN_DROP_TIME: Duration = Duration::from_secs(2);
/// KDE took its window from under a resting pointer: looks until we believe it.
const LOOKS_TAKEN: u8 = 3;
/// Nothing at all under a resting pointer on KDE: looks until we believe it.
const LOOKS_NOTHING: u8 = 10;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SOURCE: AtomicU32 = AtomicU32::new(NONE);

/// A drag started here still follows the pointer.
pub fn drag_in_progress() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// The source window of our own latest drag, or `NONE`.
pub(super) fn own_source() -> Window {
    SOURCE.load(Ordering::Acquire)
}

/// Marks the drag as running for as long as it lives, whatever ends it.
pub(super) struct Active;

impl Active {
    pub(super) fn begin() -> Option<Self> {
        (!ACTIVE.swap(true, Ordering::AcqRel)).then_some(Self)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}

pub(crate) fn start_drag(handle: &ShelfWindowHandle, payload: DragPayload) -> Result<DragOutcome> {
    let outcome = begin(handle, payload);
    trace(format_args!("out: {outcome:?}"));
    outcome
}

fn begin(handle: &ShelfWindowHandle, payload: DragPayload) -> Result<DragOutcome> {
    let Some(shelf) = super::window_id(handle) else {
        return super::wayland_dnd::start_drag(handle, payload);
    };
    let content = Content::new(payload)?;
    let Some(active) = Active::begin() else {
        return Ok(DragOutcome::Cancelled);
    };
    let scale = super::sample_pointer().map_or(1.0, |sample| sample.scale);
    let (conn, screen) = x11rb::connect(None).map_err(error)?;
    let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
    let root = conn.setup().roots[screen].root;
    let source = xdnd::helper_window(&conn, screen)?;
    let time = server_time(&conn, &atoms, source)?;

    let escape = keycode(&conn, xkeysym::key::Escape);
    xdnd::release_winit_pointer();
    let grabbed = conn
        .grab_pointer(
            false,
            root,
            EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            NONE,
            NONE,
            CURRENT_TIME,
        )
        .map_err(error)?
        .reply()
        .map_err(error)?;
    if grabbed.status != GrabStatus::SUCCESS {
        return Err(error(format!("the pointer belongs to another program: {:?}", grabbed.status)));
    }
    let pointer = conn.query_pointer(root).map_err(error)?.reply().map_err(error)?;
    if u16::from(pointer.mask & KeyButMask::BUTTON1) == 0 {
        // A flick: the button was up again before the drag began.
        return Ok(DragOutcome::Cancelled);
    }
    // For Escape. Without it the drag still works.
    let _ = conn
        .grab_keyboard(false, root, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
        .map_err(error)?
        .reply();

    let types = content.types(&atoms);
    conn.change_property32(
        PropMode::REPLACE,
        source,
        atoms.XdndTypeList,
        AtomEnum::ATOM,
        &types.iter().map(|&(atom, _)| atom).collect::<Vec<_>>(),
    )
    .map_err(error)?;
    // Compositors start their side of the drag when they see the new owner.
    SOURCE.store(source, Ordering::Release);
    conn.set_selection_owner(source, atoms.XdndSelection, time)
        .map_err(error)?
        .check()
        .map_err(error)?;
    let icon = Icon::new(&conn, screen, &content, scale).ok();
    let desktop = super::wayland_session().then(|| desktop(&conn, root)).flatten();
    let net = if desktop.as_ref().is_some_and(Desktop::is_mutter) {
        Net::new(&conn, screen)?
    } else {
        None
    };
    let mut drag = Drag {
        root,
        source,
        shelf,
        opaque: matches!(content, Content::Opaque),
        cursors: Cursors::default(),
        escape,
        types,
        content,
        icon,
        helper: net.as_ref().and(xdnd::last_helper()),
        net,
        kwin: desktop.filter(Desktop::is_plasma_6).map(|desktop| desktop.window),
        rest: Rest::default(),
        time,
        at: (pointer.root_x.into(), pointer.root_y.into()),
        target: None,
        phase: Phase::Dragging,
        transfers: HashMap::new(),
        active: Some(active),
        atoms,
        conn,
    };
    std::thread::Builder::new()
        .name("shelf-drag".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            drag.cursors = Cursors::load(&drag.conn, screen);
            let ended = drag.run();
            trace(format_args!("ended: {ended:?}"));
            drag.finish();
        })?;
    Ok(DragOutcome::Started)
}

/// The data, ready to hand over.
pub(super) enum Content {
    Data {
        uris: Option<Vec<u8>>,
        text: Option<Vec<u8>>,
        files: usize,
    },
    /// A locked secret: there is nothing in it, so nothing can leak. Only the shelf takes it.
    Opaque,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Part {
    Uris,
    Text,
    Opaque,
}

impl Content {
    pub(super) fn new(payload: DragPayload) -> Result<Self> {
        let (files, text) = match payload {
            DragPayload::Files(files) => (files, None),
            DragPayload::Text(text) => (Vec::new(), Some(text)),
            DragPayload::Mixed { files, text } => (files, Some(text)),
            DragPayload::Opaque(_) => return Ok(Self::Opaque),
        };
        if files.is_empty() && text.is_none() {
            return Err(PlatformError::InvalidArgument("drag file list is empty".into()));
        }
        let mut uris = String::new();
        let mut names = Vec::new();
        for file in &files {
            let file: PathBuf = std::path::absolute(file)?;
            uris.push_str(&encode_file_uri(file.as_os_str().as_bytes()));
            uris.push_str("\r\n");
            if !names.is_empty() {
                names.push(b'\n');
            }
            names.extend_from_slice(file.as_os_str().as_bytes());
        }
        Ok(Self::Data {
            uris: (!files.is_empty()).then(|| uris.into_bytes()),
            // Files alone also come as text, for apps that only take text (their paths).
            text: Some(text.map_or(names, String::into_bytes)),
            files: files.len(),
        })
    }

    pub(super) fn part(&self, part: Part) -> Option<&[u8]> {
        match (self, part) {
            (Self::Data { uris, .. }, Part::Uris) => uris.as_deref(),
            (Self::Data { text, .. }, Part::Text) => text.as_deref(),
            (Self::Opaque, Part::Opaque) => Some(b"opaque"),
            _ => None,
        }
    }

    /// The offered types, best first.
    fn types(&self, atoms: &Atoms) -> Vec<(Atom, Part)> {
        [
            (atoms.URI_LIST, Part::Uris),
            (atoms.PLAIN_UTF8, Part::Text),
            (atoms.UTF8_STRING, Part::Text),
            (atoms.PLAIN, Part::Text),
            (atoms.TEXT, Part::Text),
            (atoms.OPAQUE, Part::Opaque),
        ]
        .into_iter()
        .filter(|&(_, part)| self.part(part).is_some())
        .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    window: Window,
    /// Where its messages go: the window itself or its `XdndProxy`.
    to: Window,
    version: u32,
}

/// What we know about the window under the pointer.
struct Over {
    target: Target,
    ours: bool,
    accepted: bool,
    /// The last position message has no answer yet; the next one waits for it.
    waiting: bool,
    /// The pointer moved since the last position message.
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Dragging,
    /// The button is up; the target still has to answer the last position.
    Released(Instant),
    /// The target has the drop and fetches the data. Restarts with every request.
    Dropped(Instant),
    Done,
}

struct Drag {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    source: Window,
    shelf: Window,
    opaque: bool,
    content: Content,
    types: Vec<(Atom, Part)>,
    cursors: Cursors,
    icon: Option<Icon>,
    net: Option<Net>,
    escape: u8,
    time: Timestamp,
    at: (i32, i32),
    target: Option<Over>,
    phase: Phase,
    /// Large data going out in pieces: (requestor, property) -> (type, what, bytes sent).
    transfers: HashMap<(Window, Atom), (Atom, Part, usize)>,
    active: Option<Active>,
    /// GNOME's helper window from before this drag.
    helper: Option<xdnd::Helper>,
    /// A window of KDE's, on Wayland only.
    kwin: Option<Window>,
    rest: Rest,
}

/// Tells when KDE has ended the drag on its side.
///
/// Escape goes to KDE alone during a drag. It takes its window from under the pointer and gives
/// the pointer to the Wayland app below: X hears neither of the key nor of the release.
#[derive(Default)]
struct Rest {
    taken: bool,
    looks: u8,
}

impl Rest {
    /// One look at a resting pointer: whether a window of KDE's was under it at the look
    /// before, is there now, and whether there is any window at all.
    fn ended(&mut self, was_kwin: bool, is_kwin: bool, any: bool) -> bool {
        if is_kwin {
            *self = Self::default();
            return false;
        }
        if was_kwin {
            *self = Self { taken: true, looks: 0 };
        }
        self.looks = self.looks.saturating_add(1);
        if self.taken {
            self.looks >= LOOKS_TAKEN
        } else {
            !any && self.looks >= LOOKS_NOTHING
        }
    }
}

impl Drag {
    fn run(&mut self) -> Result<()> {
        self.follow()?;
        while self.phase != Phase::Done {
            let mut motion = None;
            while let Some(event) = self.conn.poll_for_event().map_err(error)? {
                match event {
                    // Only the last of many moves counts.
                    Event::MotionNotify(event) => motion = Some(event),
                    event => {
                        if let Some(motion) = motion.take() {
                            self.motion(&motion)?;
                        }
                        self.event(event)?;
                    }
                }
            }
            if let Some(motion) = motion {
                self.motion(&motion)?;
                // Its questions to the server may have brought more events along.
                continue;
            }
            if self.phase == Phase::Done {
                break;
            }
            self.conn.flush().map_err(error)?;
            let wait = match self.phase {
                Phase::Dragging => LOOK_AGAIN,
                Phase::Released(until) | Phase::Dropped(until) => {
                    until.saturating_duration_since(Instant::now())
                }
                Phase::Done => Duration::ZERO,
            };
            if !readable(&self.conn, wait) {
                match self.phase {
                    Phase::Dragging => self.look_again()?,
                    Phase::Released(_) => self.leave()?,
                    _ => self.phase = Phase::Done,
                }
            }
        }
        Ok(())
    }

    fn motion(&mut self, event: &MotionNotifyEvent) -> Result<()> {
        self.time = event.time;
        self.at = (event.root_x.into(), event.root_y.into());
        self.rest = Rest::default();
        if self.phase == Phase::Dragging {
            self.follow()?;
        }
        Ok(())
    }

    fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::ButtonRelease(event) if event.detail == 1 && self.phase == Phase::Dragging => {
                self.time = event.time;
                self.at = (event.root_x.into(), event.root_y.into());
                self.follow()?;
                self.release()?;
            }
            Event::KeyPress(event)
                if event.detail == self.escape && self.phase == Phase::Dragging =>
            {
                self.time = event.time;
                self.leave()?;
            }
            Event::ClientMessage(event) if event.format == 32 => {
                let words = event.data.as_data32();
                if event.type_ == self.atoms.XdndStatus {
                    self.answered(&words)?;
                } else if event.type_ == self.atoms.XdndFinished
                    && matches!(self.phase, Phase::Dropped(_))
                    && self.target.as_ref().is_some_and(|over| over.target.window == words[0])
                {
                    self.phase = Phase::Done;
                }
            }
            Event::SelectionRequest(request) if request.owner == self.source => {
                self.still_busy();
                self.serve(&request)?;
            }
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                self.still_busy();
                self.serve_more(event.window, event.atom)?;
            }
            // Another drag of ours (or a stray program) took over.
            Event::SelectionClear(event)
                if event.selection == self.atoms.XdndSelection
                    && self.phase == Phase::Dragging =>
            {
                self.leave()?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Bring the window under the pointer up to date.
    fn follow(&mut self) -> Result<()> {
        if let Some(icon) = &self.icon {
            icon.follow(&self.conn, self.at)?;
        }
        if let Some(net) = &self.net {
            net.follow(&self.conn, self.at)?;
        }
        let found = self.under(self.at)
            .filter(|target| !self.opaque || self.is_shelf(target.window));
        if self.target.as_ref().map(|over| over.target) != found {
            trace(format_args!("over {found:?} at {:?}", self.at));
            if let Some(old) = self.target.take() {
                self.tell(old.target, self.atoms.XdndLeave, [self.source, 0, 0, 0, 0])?;
            }
            if let Some(target) = found {
                let mut words = [self.source, target.version << 24, 0, 0, 0];
                if self.types.len() > 3 {
                    words[1] |= 1;
                }
                for (word, &(atom, _)) in words[2..].iter_mut().zip(&self.types) {
                    *word = atom;
                }
                self.tell(target, self.atoms.XdndEnter, words)?;
                self.target = Some(Over {
                    target,
                    ours: self.is_shelf(target.window),
                    accepted: false,
                    waiting: false,
                    moved: true,
                });
            }
        } else if let Some(over) = self.target.as_mut() {
            over.moved = true;
        }
        self.tell_position()?;
        self.show_cursor()
    }

    fn under(&self, at: (i32, i32)) -> Option<Target> {
        let hide = |hidden| self.net.as_ref().map(|net| net.hide(&self.conn, hidden));
        hide(true);
        let found = find_target(&self.conn, &self.atoms, self.root, at);
        hide(false);
        found.or_else(|| {
            let helper = self.helper.filter(|helper| helper.listens(at))?;
            Some(Target {
                window: helper.window,
                to: helper.window,
                version: xdnd::VERSION,
            })
        })
    }

    fn is_shelf(&self, window: Window) -> bool {
        window == self.shelf || xdnd::is_target(window)
    }

    fn tell_position(&mut self) -> Result<()> {
        let Some(over) = self.target.as_mut().filter(|over| over.moved && !over.waiting) else {
            return Ok(());
        };
        over.moved = false;
        over.waiting = true;
        let target = over.target;
        let words = [
            self.source,
            0,
            xdnd::pack_point(self.at.0, self.at.1),
            self.time,
            self.atoms.XdndActionCopy,
        ];
        self.tell(target, self.atoms.XdndPosition, words)
    }

    fn answered(&mut self, words: &Words) -> Result<()> {
        let Some(over) = self.target.as_mut().filter(|over| over.target.window == words[0]) else {
            return Ok(());
        };
        let accepted = words[1] & 1 != 0;
        if accepted != over.accepted {
            trace(format_args!("accepted: {accepted}"));
        }
        over.accepted = accepted;
        over.waiting = false;
        match self.phase {
            Phase::Dragging => {
                self.tell_position()?;
                self.show_cursor()
            }
            Phase::Released(_) => self.drop_now(),
            _ => Ok(()),
        }
    }

    fn release(&mut self) -> Result<()> {
        trace(format_args!("released at {:?}", self.at));
        self.let_go()?;
        if self.target.as_ref().is_some_and(|over| over.ours) {
            self.phase = Phase::Released(Instant::now() + OWN_DROP_TIME);
        } else {
            // The shelf goes back to normal now, however long the other app takes.
            self.active = None;
            self.phase = Phase::Released(Instant::now() + ANSWER_TIME);
        }
        self.drop_now()
    }

    /// Drop, once the target has answered for the very place the button went up.
    fn drop_now(&mut self) -> Result<()> {
        self.tell_position()?;
        let Some(over) = &self.target else {
            self.phase = Phase::Done;
            return Ok(());
        };
        if over.waiting {
            return Ok(());
        }
        if !over.accepted {
            return self.leave();
        }
        let (target, ours) = (over.target, over.ours);
        self.tell(target, self.atoms.XdndDrop, [self.source, 0, self.time, 0, 0])?;
        let time = if ours { OWN_DROP_TIME } else { FETCH_TIME };
        self.phase = Phase::Dropped(Instant::now() + time);
        Ok(())
    }

    fn leave(&mut self) -> Result<()> {
        self.phase = Phase::Done;
        if let Some(over) = self.target.take() {
            self.tell(over.target, self.atoms.XdndLeave, [self.source, 0, 0, 0, 0])?;
        }
        Ok(())
    }

    fn still_busy(&mut self) {
        if let Phase::Dropped(until) = &mut self.phase {
            *until = Instant::now() + FETCH_TIME;
        }
    }

    /// The pointer rests: something may have appeared under it, or the release was missed.
    fn look_again(&mut self) -> Result<()> {
        let pointer = self
            .conn
            .query_pointer(self.root)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        let at = (pointer.root_x.into(), pointer.root_y.into());
        let moved = std::mem::replace(&mut self.at, at) != at;
        let was_kwin = self.over_kwin();
        let found = self.under(at)
            .filter(|target| !self.opaque || self.is_shelf(target.window));
        if moved || self.target.as_ref().map(|over| over.target) != found {
            self.follow()?;
        }
        if u16::from(pointer.mask & KeyButMask::BUTTON1) == 0 {
            return self.release();
        }
        if moved {
            self.rest = Rest::default();
        } else if self.kwin.is_some() {
            let any = pointer.child != NONE || self.target.is_some();
            if self.rest.ended(was_kwin, self.over_kwin(), any) {
                trace(format_args!("the desktop ended it"));
                self.leave()?;
            }
        }
        Ok(())
    }

    /// Windows of one program share the upper part of their number.
    fn over_kwin(&self) -> bool {
        let program = !self.conn.setup().resource_id_mask;
        self.kwin.zip(self.target.as_ref())
            .is_some_and(|(kwin, over)| kwin & program == over.target.window & program)
    }

    fn tell(&self, target: Target, kind: Atom, words: Words) -> Result<()> {
        xdnd::send(&self.conn, target.to, target.window, kind, words)
    }

    fn show_cursor(&mut self) -> Result<()> {
        let cursor = match &self.target {
            Some(over) if over.accepted => self.cursors.copy,
            // Between two collections of the shelf nothing is refused.
            Some(over) if over.ours => self.cursors.carry,
            _ => self.cursors.none,
        };
        if cursor != NONE && cursor != self.cursors.shown {
            self.cursors.shown = cursor;
            self.conn
                .change_active_pointer_grab(
                    cursor,
                    CURRENT_TIME,
                    EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                )
                .map_err(error)?;
        }
        Ok(())
    }

    fn let_go(&mut self) -> Result<()> {
        if let Some(icon) = self.icon.take() {
            self.conn.destroy_window(icon.window).map_err(error)?;
        }
        if let Some(net) = self.net.take() {
            self.conn.destroy_window(net.window).map_err(error)?;
        }
        self.conn.ungrab_pointer(CURRENT_TIME).map_err(error)?;
        self.conn.ungrab_keyboard(CURRENT_TIME).map_err(error)?;
        self.conn.flush().map_err(error)
    }

    fn finish(&mut self) {
        let _ = self.let_go();
        // GNOME only ends its side when the selection is given up, not when the window goes.
        let owner = self
            .conn
            .get_selection_owner(self.atoms.XdndSelection)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        if owner.is_some_and(|reply| reply.owner == self.source) {
            let _ = self
                .conn
                .set_selection_owner(NONE, self.atoms.XdndSelection, CURRENT_TIME);
        }
        let _ = self.conn.sync();
        let _ = SOURCE.compare_exchange(self.source, NONE, Ordering::AcqRel, Ordering::Acquire);
        self.active = None;
    }

    // ---- handing over the data ---------------------------------------------------------------

    fn chunk(&self) -> usize {
        self.conn
            .maximum_request_bytes()
            .saturating_sub(64)
            .clamp(1024, 256 * 1024)
    }

    fn serve(&mut self, request: &SelectionRequestEvent) -> Result<()> {
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let conn = &self.conn;
        let (to, target) = (request.requestor, request.target);
        trace(format_args!("asked for type {target}"));
        let mut sent = true;
        if target == self.atoms.TARGETS {
            let mut list: Vec<Atom> = vec![self.atoms.TARGETS, self.atoms.TIMESTAMP];
            list.extend(self.types.iter().map(|&(atom, _)| atom));
            conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::ATOM, &list)
                .map_err(error)?;
        } else if target == self.atoms.TIMESTAMP {
            conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::INTEGER, &[self.time])
                .map_err(error)?;
        } else if let Some(&(_, part)) = self.types.iter().find(|&&(atom, _)| atom == target) {
            let bytes = self.content.part(part).unwrap_or_default();
            let kind = if target == self.atoms.TEXT {
                self.atoms.UTF8_STRING
            } else {
                target
            };
            if bytes.len() <= self.chunk() {
                conn.change_property8(PropMode::REPLACE, to, property, kind, bytes)
                    .map_err(error)?;
            } else {
                // Too big for one message: the target deletes the property when it wants more.
                let watch =
                    ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
                conn.change_window_attributes(to, &watch).map_err(error)?;
                conn.change_property32(
                    PropMode::REPLACE,
                    to,
                    property,
                    self.atoms.INCR,
                    &[bytes.len() as u32],
                )
                .map_err(error)?;
                self.transfers.insert((to, property), (kind, part, 0));
            }
        } else {
            sent = false;
        }
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: to,
            selection: request.selection,
            target,
            property: if sent { property } else { NONE },
        };
        conn.send_event(false, to, EventMask::NO_EVENT, reply)
            .map_err(error)?;
        conn.flush().map_err(error)
    }

    fn serve_more(&mut self, window: Window, property: Atom) -> Result<()> {
        let Some((kind, part, from)) = self.transfers.remove(&(window, property)) else {
            return Ok(());
        };
        let bytes = self.content.part(part).unwrap_or_default();
        let to = (from + self.chunk()).min(bytes.len());
        // The empty piece at the end tells the target that it has everything.
        self.conn
            .change_property8(PropMode::REPLACE, window, property, kind, &bytes[from..to])
            .map_err(error)?;
        self.conn.flush().map_err(error)?;
        if to > from {
            self.transfers.insert((window, property), (kind, part, to));
        }
        Ok(())
    }
}

/// Wait until the server has something to say. False when it has not within `wait`.
pub(super) fn readable(conn: &RustConnection, wait: Duration) -> bool {
    let mut fd = libc::pollfd {
        fd: conn.stream().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Rounded up, so a wait below a millisecond does not spin.
    let wait = wait.as_micros().div_ceil(1000).min(60_000) as libc::c_int;
    unsafe { libc::poll(&mut fd, 1, wait) != 0 }
}

/// The innermost window at a point that takes drops, from the outside in, like every toolkit.
fn find_target(
    conn: &RustConnection,
    atoms: &Atoms,
    root: Window,
    (x, y): (i32, i32),
) -> Option<Target> {
    let mut window = root;
    for _ in 0..16 {
        let child = conn
            .translate_coordinates(root, window, x as i16, y as i16)
            .ok()?
            .reply()
            .ok()?
            .child;
        if child == NONE {
            break;
        }
        if let Some(target) = aware(conn, atoms, child) {
            return Some(target);
        }
        window = child;
    }
    aware(conn, atoms, root)
}

fn aware(conn: &RustConnection, atoms: &Atoms, window: Window) -> Option<Target> {
    let read = |window, property, kind: AtomEnum| -> Option<u32> {
        conn.get_property(false, window, property, kind, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    };
    // Both questions go out together: this runs for every window under every move.
    let version = conn
        .get_property(false, window, atoms.XdndAware, AtomEnum::ATOM, 0, 1)
        .ok()?;
    let proxy = read(window, atoms.XdndProxy, AtomEnum::WINDOW)
        .filter(|&proxy| read(proxy, atoms.XdndProxy, AtomEnum::WINDOW) == Some(proxy));
    let version = match proxy {
        Some(proxy) => read(proxy, atoms.XdndAware, AtomEnum::ATOM),
        None => version.reply().ok()?.value32()?.next(),
    }?;
    (version >= 3).then_some(Target {
        window,
        to: proxy.unwrap_or(window),
        version: version.min(xdnd::VERSION),
    })
}

/// The server's clock. A selection taken "now" would lose against a slightly older request.
fn server_time(conn: &RustConnection, atoms: &Atoms, window: Window) -> Result<Timestamp> {
    conn.change_property8(PropMode::APPEND, window, atoms.TRANSFER, AtomEnum::STRING, b"")
        .map_err(error)?;
    conn.flush().map_err(error)?;
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        match conn.poll_for_event().map_err(error)? {
            Some(Event::PropertyNotify(event)) => return Ok(event.time),
            Some(_) => {}
            None => {
                readable(conn, until.saturating_duration_since(Instant::now()));
            }
        }
    }
    Err(error("the X server does not answer"))
}

fn keycode(conn: &RustConnection, symbol: u32) -> u8 {
    let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
    conn.get_keyboard_mapping(min, max - min + 1)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|map| {
            map.keysyms
                .chunks(usize::from(map.keysyms_per_keycode).max(1))
                .position(|symbols| symbols.contains(&symbol))
        })
        .map_or(0, |offset| min + offset as u8)
}

/// The desktop's own drag cursors.
#[derive(Default)]
struct Cursors {
    copy: Cursor,
    carry: Cursor,
    none: Cursor,
    shown: Cursor,
}

impl Cursors {
    fn load(conn: &RustConnection, screen: usize) -> Self {
        let theme = resource_manager::new_from_default(conn)
            .ok()
            .and_then(|db| CursorTheme::new(conn, screen, &db).ok()?.reply().ok());
        let load = |names: &[&str]| {
            let theme = theme.as_ref()?;
            names
                .iter()
                .filter_map(|name| theme.load_cursor(conn, name).ok())
                .find(|&cursor| cursor != NONE)
        };
        let carry = load(&["grabbing", "closedhand", "dnd-move", "fleur"]).unwrap_or(NONE);
        Self {
            copy: load(&["copy", "dnd-copy"]).unwrap_or(carry),
            none: load(&["no-drop", "dnd-no-drop", "not-allowed", "crossed_circle"])
                .unwrap_or(carry),
            carry,
            shown: NONE,
        }
    }
}

/// A small sheet of paper that travels beside the pointer. The server paints it.
struct Icon {
    window: Window,
    offset: i32,
}

/// Filled rectangles of the drag picture in units of one logical pixel: (colour, x, y, w, h).
fn sheets(files: usize) -> Vec<(u32, [i16; 4])> {
    const EDGE: u32 = 0x8a8a8e;
    const PAPER: u32 = 0xf5f5f7;
    const INK: u32 = 0xb4b4ba;
    let mut parts = Vec::new();
    let mut sheet = |x: i16, y: i16| {
        parts.push((EDGE, [x, y, 24, 30]));
        parts.push((PAPER, [x + 1, y + 1, 22, 28]));
    };
    if files > 1 {
        sheet(6, 0);
        sheet(0, 5);
    } else {
        sheet(0, 0);
    }
    let y = if files > 1 { 5 } else { 0 };
    for (line, width) in [(8, 14), (13, 14), (18, 9)] {
        parts.push((INK, [5, y + line, width, 2]));
    }
    parts
}

impl Icon {
    fn new(conn: &RustConnection, screen: usize, content: &Content, scale: f32) -> Result<Self> {
        let files = match content {
            Content::Data { files, .. } => *files,
            Content::Opaque => 0,
        };
        let scale = if scale.is_finite() { scale.clamp(1.0, 4.0) } else { 1.0 };
        let px = |v: i16| (f32::from(v) * scale).round() as i16;
        let parts: Vec<_> = sheets(files)
            .into_iter()
            .map(|(color, [x, y, w, h])| {
                let (left, top) = (px(x), px(y));
                let rect = Rectangle {
                    x: left,
                    y: top,
                    width: (px(x + w) - left) as u16,
                    height: (px(y + h) - top) as u16,
                };
                (color, rect)
            })
            .collect();
        let width = parts.iter().map(|(_, r)| r.x as u16 + r.width).max().unwrap_or(1);
        let height = parts.iter().map(|(_, r)| r.y as u16 + r.height).max().unwrap_or(1);
        let setup = &conn.setup().roots[screen];
        let window = conn.generate_id().map_err(error)?;
        let picture = conn.generate_id().map_err(error)?;
        let gc = conn.generate_id().map_err(error)?;
        conn.create_pixmap(setup.root_depth, picture, setup.root, width, height)
            .map_err(error)?;
        conn.create_gc(gc, picture, &CreateGCAux::new()).map_err(error)?;
        for (color, rect) in &parts {
            conn.change_gc(gc, &ChangeGCAux::new().foreground(*color))
                .map_err(error)?;
            conn.poly_fill_rectangle(picture, gc, &[*rect]).map_err(error)?;
        }
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .save_under(1)
            .background_pixmap(picture);
        conn.create_window(
            setup.root_depth,
            window,
            setup.root,
            -100,
            -100,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        conn.free_gc(gc).map_err(error)?;
        conn.free_pixmap(picture).map_err(error)?;
        // Cut to the sheets, and invisible to the pointer: the drop goes to what is below.
        use xfixes::ConnectionExt as _;
        conn.xfixes_query_version(5, 0).map_err(error)?.reply().map_err(error)?;
        let region = conn.generate_id().map_err(error)?;
        let rects: Vec<_> = parts.iter().map(|(_, rect)| *rect).collect();
        conn.xfixes_create_region(region, &rects).map_err(error)?;
        conn.xfixes_set_window_shape_region(window, shape::SK::BOUNDING, 0, 0, region)
            .map_err(error)?;
        conn.xfixes_set_region(region, &[]).map_err(error)?;
        conn.xfixes_set_window_shape_region(window, shape::SK::INPUT, 0, 0, region)
            .map_err(error)?
            .check()
            .map_err(error)?;
        conn.xfixes_destroy_region(region).map_err(error)?;
        let icon = Self {
            window,
            offset: i32::from(px(14)),
        };
        conn.map_window(window).map_err(error)?;
        Ok(icon)
    }

    fn follow(&self, conn: &RustConnection, (x, y): (i32, i32)) -> Result<()> {
        let aux = ConfigureWindowAux::new()
            .x(x + self.offset)
            .y(y + self.offset)
            .stack_mode(StackMode::ABOVE);
        conn.configure_window(self.window, &aux).map_err(error)?;
        Ok(())
    }
}

struct Desktop {
    window: Window,
    name: String,
}

impl Desktop {
    /// GNOME's window manager and the ones built on it (Budgie, elementary, Cinnamon).
    fn is_mutter(&self) -> bool {
        self.name.contains("GNOME Shell") || self.name.contains("Mutter")
    }

    /// Plasma 5 does not know Escape during a drag, and loses its window for no reason at times.
    fn is_plasma_6(&self) -> bool {
        self.name.contains("KWin")
            && std::env::var("KDE_SESSION_VERSION").map_or(true, |version| version != "5")
    }
}

/// The window manager: a window of its own, and its name.
fn desktop(conn: &RustConnection, root: Window) -> Option<Desktop> {
    let read = |window, name: &[u8]| -> Option<Vec<u8>> {
        let atom = conn.intern_atom(true, name).ok()?.reply().ok()?.atom;
        let property = conn.get_property(false, window, atom, AtomEnum::ANY, 0, 64).ok()?;
        Some(property.reply().ok()?.value)
    };
    let window = read(root, b"_NET_SUPPORTING_WM_CHECK")?;
    let window = u32::from_ne_bytes(window.get(..4)?.try_into().ok()?);
    let name = String::from_utf8_lossy(&read(window, b"_NET_WM_NAME")?).into_owned();
    Some(Desktop { window, name })
}

/// A clear window that lies under the pointer for the whole drag, on GNOME Wayland only.
///
/// When the button goes up over something that takes no drop, GNOME ends the drag on its
/// side and gives the pointer to whatever is there. Over the desktop or a Wayland window
/// that is not us: X never hears of the release, and the drag would go on until the pointer
/// comes back to an X window. With this one below the pointer it always does.
struct Net {
    window: Window,
    all: xfixes::Region,
    nothing: xfixes::Region,
}

impl Net {
    const SIZE: u16 = 320;

    fn new(conn: &RustConnection, screen: usize) -> Result<Option<Self>> {
        let setup = &conn.setup().roots[screen];
        let Some(visual) = setup
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == 32)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == VisualClass::TRUE_COLOR)
        else {
            return Ok(None);
        };
        use xfixes::ConnectionExt as _;
        conn.xfixes_query_version(5, 0).map_err(error)?.reply().map_err(error)?;
        let new_id = || conn.generate_id().map_err(error);
        let (window, colors, all, nothing) = (new_id()?, new_id()?, new_id()?, new_id()?);
        conn.create_colormap(ColormapAlloc::NONE, colors, setup.root, visual.visual_id)
            .map_err(error)?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colors);
        let far = -2 * Self::SIZE as i16;
        conn.create_window(
            32,
            window,
            setup.root,
            far,
            far,
            Self::SIZE,
            Self::SIZE,
            0,
            WindowClass::INPUT_OUTPUT,
            visual.visual_id,
            &aux,
        )
        .map_err(error)?
        .check()
        .map_err(error)?;
        let whole = Rectangle { x: 0, y: 0, width: Self::SIZE, height: Self::SIZE };
        conn.xfixes_create_region(all, &[whole]).map_err(error)?;
        conn.xfixes_create_region(nothing, &[]).map_err(error)?;
        conn.map_window(window).map_err(error)?;
        Ok(Some(Self { window, all, nothing }))
    }

    /// Out of the way while we look for what is really under the pointer.
    fn hide(&self, conn: &RustConnection, hidden: bool) {
        use xfixes::ConnectionExt as _;
        let region = if hidden { self.nothing } else { self.all };
        let _ = conn.xfixes_set_window_shape_region(self.window, shape::SK::INPUT, 0, 0, region);
        if !hidden {
            // XWayland passes a new shape on with the next change of the picture only.
            let _ = conn.clear_area(false, self.window, 0, 0, 1, 1);
        }
    }

    fn follow(&self, conn: &RustConnection, (x, y): (i32, i32)) -> Result<()> {
        let half = i32::from(Self::SIZE / 2);
        let aux = ConfigureWindowAux::new()
            .x(x - half)
            .y(y - half)
            .stack_mode(StackMode::ABOVE);
        conn.configure_window(self.window, &aux).map_err(error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &Content) -> &str {
        std::str::from_utf8(content.part(Part::Text).unwrap()).unwrap()
    }

    #[test]
    fn files_become_uris_and_paths() {
        let names = ["/a b/ä #1%.txt", "/x/+&?.png"];
        let content =
            Content::new(DragPayload::Files(names.iter().map(PathBuf::from).collect())).unwrap();
        assert_eq!(
            content.part(Part::Uris).unwrap(),
            b"file:///a%20b/%C3%A4%20%231%25.txt\r\nfile:///x/%2B%26%3F.png\r\n"
        );
        assert_eq!(text(&content), "/a b/ä #1%.txt\n/x/+&?.png");
        assert!(Content::new(DragPayload::Files(Vec::new())).is_err());
    }

    #[test]
    fn text_has_no_files_and_mixed_has_both() {
        let content = Content::new(DragPayload::Text("hi".into())).unwrap();
        assert!(content.part(Part::Uris).is_none());
        assert_eq!(text(&content), "hi");
        let content = Content::new(DragPayload::Mixed {
            files: vec!["/f".into()],
            text: "note".into(),
        })
        .unwrap();
        assert_eq!(content.part(Part::Uris).unwrap(), b"file:///f\r\n");
        assert_eq!(text(&content), "note");
    }

    #[test]
    fn a_locked_secret_carries_nothing() {
        let content = Content::new(DragPayload::Opaque("item-id".into())).unwrap();
        assert!(content.part(Part::Text).is_none() && content.part(Part::Uris).is_none());
        assert_eq!(content.part(Part::Opaque), Some(&b"opaque"[..]));
    }

    #[test]
    fn a_drag_kde_has_ended_is_noticed() {
        // Its window went away and stayed away, whatever lies below.
        let mut rest = Rest::default();
        assert!(!rest.ended(true, true, true));
        assert!(!rest.ended(true, false, true));
        assert!(!rest.ended(false, false, true));
        assert!(rest.ended(false, false, true));
        // From one app to the next there is a moment without.
        let mut rest = Rest::default();
        assert!(!rest.ended(true, false, false));
        assert!(!rest.ended(false, true, true));
        assert!(!rest.ended(true, true, true));
        // Resting over an X11 app that takes no drop is no reason to stop; over nothing it is.
        let mut rest = Rest::default();
        assert!((0..50).all(|_| !rest.ended(false, false, true)));
        let mut rest = Rest::default();
        assert_eq!((1..50).find(|_| rest.ended(false, false, false)), Some(10));
    }

    #[test]
    fn only_one_drag_at_a_time() {
        let first = Active::begin().unwrap();
        assert!(drag_in_progress() && Active::begin().is_none());
        drop(first);
        assert!(!drag_in_progress());
    }
}
