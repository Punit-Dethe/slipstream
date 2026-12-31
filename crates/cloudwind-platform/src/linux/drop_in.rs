//! Drops from other apps into our X11 windows: files, text, links and pictures.
//!
//! The messages come from the hook in [`super::xdnd`] and are answered on the UI thread, on a
//! connection that lives only as long as the drag. The data itself is fetched on a thread, so a
//! slow app never stops the shelf.

use std::{
    cell::RefCell,
    sync::atomic::{AtomicU32, Ordering},
    sync::Arc,
    time::{Duration, Instant},
};

use x11rb::{
    connection::Connection,
    protocol::{xproto::*, Event},
    rust_connection::RustConnection,
    NONE,
};

use crate::{
    drag::dropped_url,
    linux_logic::{decode_html_bytes, preferred_target},
    DropSink, IncomingDrag, Point, Result, ShelfWindowHandle,
};

use super::{
    clipboard::{decode_png, file_paths},
    drag_out::{own_source, readable},
    error,
    xdnd::{self, trace, Atoms},
};

const MAX_URIS: usize = 16 * 1024 * 1024;
const MAX_TEXT: usize = 4 * 1024 * 1024;
const MAX_PNG: usize = 64 * 1024 * 1024;
/// A source may be silent this long while it prepares the data.
const SOURCE_TIME: Duration = Duration::from_secs(5);
/// How long a drop waits for the shelf to become the active window.
const ACTIVATION_TIME: Duration = Duration::from_secs(1);

pub(crate) struct DropGuardInner {
    _x11: Option<xdnd::Registration>,
    _wayland: Option<super::wayland_dnd::Registration>,
}

pub(crate) fn register_drop_target(
    handle: &ShelfWindowHandle,
    sink: Arc<dyn DropSink>,
) -> Result<DropGuardInner> {
    Ok(match super::window_id(handle) {
        Some(window) => DropGuardInner {
            _x11: Some(xdnd::register(window, sink)?),
            _wayland: None,
        },
        None => DropGuardInner {
            _x11: None,
            _wayland: Some(super::wayland_dnd::register(handle, sink)?),
        },
    })
}

/// Drops whose data is still on its way.
static FETCHING: AtomicU32 = AtomicU32::new(0);

/// A drop was accepted and its data is still being fetched.
pub fn drop_pending() -> bool {
    FETCHING.load(Ordering::Acquire) != 0
}

struct Session {
    conn: RustConnection,
    screen: usize,
    atoms: Atoms,
    window: Window,
    source: Window,
    types: Vec<Atom>,
    /// Our own card, dragged by this process: the shelf knows what it is.
    own: bool,
    takes: bool,
    accepted: bool,
    at: Point,
}

/// Another app is dragging over one of our windows right now.
pub fn drag_over() -> bool {
    SESSION.with_borrow(Option::is_some)
}

impl Session {
    fn fetch(&self, time: Timestamp) -> Result<IncomingDrag> {
        let until = Instant::now() + ACTIVATION_TIME;
        let mut drop = fetch(self, time)?;
        // KDE hands the data of Wayland apps only to an active X11 window, and the shelf does
        // not become active by a drag over it.
        if drop.is_empty() && super::wayland_session() && Instant::now() < until {
            self.activate()?;
            while drop.is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(40));
                drop = fetch(self, time)?;
            }
        }
        Ok(drop)
    }

    fn activate(&self) -> Result<()> {
        super::accept_keyboard(self.window)?;
        let root = self.conn.setup().roots[self.screen].root;
        // 2: on behalf of the user, who just dropped something here.
        let words = [2, x11rb::CURRENT_TIME, 0, 0, 0];
        let event = ClientMessageEvent::new(32, self.window, self.atoms._NET_ACTIVE_WINDOW, words);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, root, mask, event).map_err(error)?;
        self.conn.flush().map_err(error)
    }

    /// The last word to the source. The connection closes after it, so wait until it is out.
    fn finish(&self, accepted: bool) -> Result<()> {
        let answer = xdnd::finished(&self.atoms, self.window, accepted);
        let (to, kind) = (self.source, self.atoms.XdndFinished);
        xdnd::send(&self.conn, to, to, kind, answer)?;
        self.conn.get_input_focus().map_err(error)?.reply().map_err(error)?;
        Ok(())
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// The app that dragged over us went away without a word. Call it now and then while a drag is
/// over the shelf.
pub fn forget_dead_drag() {
    let dead = SESSION.with_borrow(|session| {
        session.as_ref().is_some_and(|session| {
            let gone = || {
                session
                    .conn
                    .get_window_attributes(session.source)
                    .ok()?
                    .reply()
                    .ok()
            };
            gone().is_none()
        })
    });
    if dead {
        leave();
    }
}

fn leave() {
    if let Some(session) = SESSION.with_borrow_mut(Option::take) {
        if let Some(sink) = xdnd::sink_of(session.window) {
            sink.on_leave();
        }
    }
}

/// One drag message for one of our windows, on the UI thread.
pub(super) fn message(window: Window, kind: Atom, words: xdnd::Words) {
    let handled = (|| -> Result<()> {
        let Some(sink) = xdnd::sink_of(window) else {
            return Ok(());
        };
        let active = SESSION.with_borrow(|session| {
            session
                .as_ref()
                .filter(|s| s.window == window && s.source == words[0])
                .map(|s| (s.atoms.XdndPosition, s.atoms.XdndLeave, s.atoms.XdndDrop))
        });
        match active {
            Some((position, _, _)) if kind == position => hover(&*sink, &words),
            Some((_, gone, _)) if kind == gone => {
                leave();
                Ok(())
            }
            Some((_, _, dropped)) if kind == dropped => dropped_here(&sink, words[2]),
            _ => enter(&*sink, window, kind, &words),
        }
    })();
    if handled.is_err() {
        leave();
    }
}

fn enter(sink: &dyn DropSink, window: Window, kind: Atom, words: &xdnd::Words) -> Result<()> {
    let (conn, screen) = x11rb::connect(None).map_err(error)?;
    let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
    if kind != atoms.XdndEnter {
        return Ok(());
    }
    // A new drag without a goodbye from the last one.
    leave();
    let types = xdnd::offered_types(&conn, &atoms, words);
    trace(format_args!("in: from {:#x}, {:?}", words[0], names(&conn, &types)));
    let own = words[0] != NONE && words[0] == own_source();
    let session = Session {
        takes: own || takes(&atoms, &types),
        own,
        accepted: false,
        at: Point::default(),
        source: words[0],
        window,
        screen,
        types,
        atoms,
        conn,
    };
    let offer = IncomingDrag {
        has_image: session.types.contains(&session.atoms.PNG),
        formats: names(&session.conn, &session.types),
        ..Default::default()
    };
    SESSION.set(Some(session));
    sink.on_enter(offer);
    Ok(())
}

/// Something in the offer is of use to the shelf.
pub(super) fn takes(atoms: &Atoms, types: &[Atom]) -> bool {
    [
        atoms.URI_LIST,
        atoms.UTF8_STRING,
        atoms.PLAIN_UTF8,
        atoms.PLAIN_UTF8_UPPER,
        atoms.PLAIN,
        atoms.MOZ_URL,
        atoms.PNG,
        atoms.HTML,
        AtomEnum::STRING.into(),
    ]
    .iter()
    .any(|wanted| types.contains(wanted))
}

fn names(conn: &RustConnection, types: &[Atom]) -> Vec<String> {
    let asked: Vec<_> = types.iter().take(64).map(|&atom| conn.get_atom_name(atom)).collect();
    asked
        .into_iter()
        .filter_map(|cookie| cookie.ok()?.reply().ok())
        .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
        .collect()
}

fn hover(sink: &dyn DropSink, words: &xdnd::Words) -> Result<()> {
    // Not borrowed while the sink runs: it may start or end things of its own.
    let (at, takes) = SESSION.with_borrow_mut(|session| -> Result<_> {
        let session = session.as_mut().expect("checked by the caller");
        let root = session.conn.setup().roots[session.screen].root;
        let (x, y) = xdnd::unpack_point(words[2]);
        let inside = session
            .conn
            .translate_coordinates(root, session.window, x, y)
            .map_err(error)?
            .reply()
            .map_err(error)?;
        session.at = Point {
            x: inside.dst_x.into(),
            y: inside.dst_y.into(),
        };
        Ok((session.at, session.takes))
    })?;
    sink.on_over(at);
    let accepted = takes && sink.accepts_drop_at(at);
    SESSION.with_borrow_mut(|session| {
        let Some(session) = session else {
            return Ok(());
        };
        session.accepted = accepted;
        let answer = xdnd::status(&session.atoms, session.window, accepted);
        let (to, kind) = (session.source, session.atoms.XdndStatus);
        xdnd::send(&session.conn, to, to, kind, answer)
    })
}

fn dropped_here(sink: &Arc<dyn DropSink>, time: Timestamp) -> Result<()> {
    let Some(session) = SESSION.with_borrow_mut(Option::take) else {
        return Ok(());
    };
    let done = |accepted| session.finish(accepted);
    if !session.accepted {
        sink.on_leave();
        return done(false);
    }
    if session.own {
        let offer = IncomingDrag {
            formats: names(&session.conn, &session.types),
            ..Default::default()
        };
        sink.on_drop(offer, session.at);
        return done(true);
    }
    let sink = Arc::clone(sink);
    FETCHING.fetch_add(1, Ordering::AcqRel);
    let started = std::thread::Builder::new()
        .name("shelf-drop-in".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                session.fetch(time)
            }))
            .ok()
            .and_then(Result::ok)
            .filter(|drop| !drop.is_empty());
            let _ = session.finish(drop.is_some());
            let at = session.at;
            deliver(sink, drop, at);
        });
    if started.is_err() {
        FETCHING.fetch_sub(1, Ordering::AcqRel);
    }
    Ok(started.map(|_| ())?)
}

/// Hand a fetched drop to its window on the UI thread.
pub(super) fn deliver(sink: Arc<dyn DropSink>, drop: Option<IncomingDrag>, at: Point) {
    trace(format_args!(
        "in: fetched {:?}",
        drop.as_ref().map(|d| (d.files.len(), d.text.as_ref().map(String::len), d.url.is_some(), d.image.is_some()))
    ));
    xdnd::on_ui(move || {
        match drop {
            Some(drop) => sink.on_drop(drop, at),
            None => sink.on_leave(),
        }
        FETCHING.fetch_sub(1, Ordering::AcqRel);
    });
}

pub(super) fn begin_fetch() {
    FETCHING.fetch_add(1, Ordering::AcqRel);
}

fn fetch(session: &Session, time: Timestamp) -> Result<IncomingDrag> {
    let atoms = &session.atoms;
    let window = xdnd::helper_window(&session.conn, session.screen)?;
    let types = &session.types;
    let string = Atom::from(AtomEnum::STRING);
    let text = preferred_target(
        types,
        &[
            atoms.PLAIN_UTF8,
            atoms.UTF8_STRING,
            atoms.PLAIN_UTF8_UPPER,
            atoms.PLAIN,
            string,
        ],
    );
    let mut read = |format: Format| {
        let (atom, limit) = match format {
            Format::Uris => (atoms.URI_LIST, MAX_URIS),
            Format::MozUrl => (atoms.MOZ_URL, MAX_TEXT),
            Format::Text => (text?, MAX_TEXT),
            Format::Html => (atoms.HTML, MAX_TEXT),
            Format::Png => (atoms.PNG, MAX_PNG),
        };
        types
            .contains(&atom)
            .then(|| convert(&session.conn, atoms, window, atom, time, limit))
            .flatten()
            .map(|(kind, bytes)| {
                if format == Format::Text && kind == string {
                    // ISO Latin-1 by definition.
                    bytes.into_iter().map(char::from).collect::<String>().into_bytes()
                } else {
                    bytes
                }
            })
    };
    let mut drop = assemble(&mut read);
    drop.has_image = types.contains(&atoms.PNG);
    drop.formats = names(&session.conn, types);
    Ok(drop)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Format {
    Uris,
    MozUrl,
    Text,
    Html,
    Png,
}

/// Turn what the source offers into one drop. In the order Windows uses: files, then the link,
/// then text, and a picture only when there is none of these. Nothing is fetched that is not used.
pub(super) fn assemble(read: &mut dyn FnMut(Format) -> Option<Vec<u8>>) -> IncomingDrag {
    let uris = read(Format::Uris).unwrap_or_default();
    let files = file_paths(&uris);
    if !files.is_empty() {
        // File managers repeat the names as text. That is not a second thing to keep.
        return IncomingDrag {
            files,
            ..Default::default()
        };
    }
    let text = read(Format::Text)
        .map(|bytes| decode_text(&bytes))
        .filter(|text| !text.is_empty());
    let link = web_link(&uris).or_else(|| {
        let bytes = read(Format::MozUrl)?;
        // The address and the page title, one per line.
        Some(decode_text(&bytes).lines().next()?.to_owned())
    });
    let url = dropped_url(link, text.as_deref());
    let blank = |text: &Option<String>| text.as_deref().is_none_or(|text| text.trim().is_empty());
    let mut drop = IncomingDrag {
        text,
        url,
        ..Default::default()
    };
    if drop.url.is_none() && blank(&drop.text) {
        drop.image = read(Format::Png)
            .and_then(|bytes| decode_png(&bytes))
            .filter(|image| {
                image.rgba.len() <= cloudwind_shelf_core::capture::DEFAULT_MAX_IMAGE_BYTES
            });
        if drop.image.is_none() {
            let html = read(Format::Html)
                .and_then(|bytes| decode_html_bytes(&bytes))
                .map(|html| cloudwind_shelf_core::capture::html_to_plain_text(&html))
                .filter(|text| !text.trim().is_empty());
            drop.text = html.or(drop.text);
        }
    }
    drop
}

/// The first line of a uri-list that is not a file, unless it is a comment.
fn web_link(uris: &[u8]) -> Option<String> {
    std::str::from_utf8(uris)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("file:"))
        .map(str::to_owned)
}

/// UTF-8, or the UTF-16 that Mozilla and some Chromium formats use.
fn decode_text(bytes: &[u8]) -> String {
    let wide = |bytes: &[u8]| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    let mut text = if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        wide(rest)
    } else if bytes.len() >= 2 && bytes.len() % 2 == 0 && bytes[0] != 0 && bytes[1] == 0 {
        wide(bytes)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

/// Fetch one format from the source, also when it comes in pieces.
fn convert(
    conn: &RustConnection,
    atoms: &Atoms,
    window: Window,
    target: Atom,
    time: Timestamp,
    limit: usize,
) -> Option<(Atom, Vec<u8>)> {
    conn.convert_selection(window, atoms.XdndSelection, target, atoms.TRANSFER, time)
        .ok()?;
    conn.flush().ok()?;
    let mut until = Instant::now() + SOURCE_TIME;
    let mut pieces: Option<Vec<u8>> = None;
    loop {
        let Some(event) = conn.poll_for_event().ok()? else {
            let left = until.checked_duration_since(Instant::now())?;
            readable(conn, left);
            continue;
        };
        match event {
            Event::SelectionNotify(event) if event.requestor == window && event.target == target => {
                if event.property == NONE {
                    return None;
                }
            }
            Event::PropertyNotify(event)
                if event.window == window
                    && event.atom == atoms.TRANSFER
                    && event.state == Property::NEW_VALUE
                    && pieces.is_some() => {}
            _ => continue,
        }
        until = Instant::now() + SOURCE_TIME;
        let reply = conn
            .get_property(
                true,
                window,
                atoms.TRANSFER,
                AtomEnum::ANY,
                0,
                (limit / 4 + 1) as u32,
            )
            .ok()?
            .reply()
            .ok()?;
        conn.flush().ok()?;
        if reply.bytes_after != 0 {
            return None;
        }
        match &mut pieces {
            None if reply.type_ == atoms.INCR => pieces = Some(Vec::new()),
            None => return Some((reply.type_, reply.value)),
            Some(all) if reply.value.is_empty() => {
                return Some((reply.type_, std::mem::take(all)));
            }
            Some(all) => {
                if all.len() + reply.value.len() > limit {
                    return None;
                }
                all.extend_from_slice(&reply.value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, path::PathBuf};

    fn drop_of(offer: &[(Format, &[u8])]) -> (IncomingDrag, Vec<Format>) {
        let asked = RefCell::new(Vec::new());
        let drop = assemble(&mut |format| {
            asked.borrow_mut().push(format);
            offer
                .iter()
                .find(|(offered, _)| *offered == format)
                .map(|(_, bytes)| bytes.to_vec())
        });
        (drop, asked.into_inner())
    }

    #[test]
    fn files_win_and_nothing_else_is_fetched() {
        let (drop, asked) = drop_of(&[
            (Format::Uris, b"file:///a%20b/%C3%A4%23.txt\r\nfile:///c\r\n"),
            (Format::Text, b"/a b/x\n/c"),
        ]);
        assert_eq!(drop.files, [PathBuf::from("/a b/ä#.txt"), "/c".into()]);
        assert!(drop.text.is_none() && drop.url.is_none());
        assert_eq!(asked, [Format::Uris]);
    }

    #[test]
    fn links_come_from_any_of_the_browser_formats() {
        let (drop, _) = drop_of(&[
            (Format::Uris, b"# page\r\nhttps://example.org/a\r\n"),
            (Format::Text, b"A page"),
        ]);
        assert_eq!(drop.url.as_deref(), Some("https://example.org/a"));
        assert_eq!(drop.text.as_deref(), Some("A page"));

        let moz: Vec<u8> = "https://example.org/b\nTitle"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let (drop, _) = drop_of(&[(Format::MozUrl, &moz)]);
        assert_eq!(drop.url.as_deref(), Some("https://example.org/b"));

        let (drop, _) = drop_of(&[(Format::Text, b" https://example.org/c ")]);
        assert_eq!(drop.url.as_deref(), Some("https://example.org/c"));
    }

    #[test]
    fn text_comes_before_a_picture_and_html_is_the_last_resort() {
        let (drop, asked) = drop_of(&[
            (Format::Text, "Grüße".as_bytes()),
            (Format::Png, b"x"),
            (Format::Html, b"<b>x</b>"),
        ]);
        assert_eq!(drop.text.as_deref(), Some("Grüße"));
        assert!(!asked.contains(&Format::Png) && !asked.contains(&Format::Html));

        let (drop, _) = drop_of(&[(Format::Html, b"<p>One &amp; <b>two</b></p>")]);
        assert_eq!(drop.text.as_deref().map(str::trim), Some("One & two"));
        assert!(drop_of(&[]).0.is_empty());
    }

    #[test]
    fn a_picture_without_text_is_read() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(2, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = drop_of(&[(Format::Png, &png)]).0.image.unwrap();
        assert_eq!((image.width, image.height, image.rgba.len()), (2, 1, 8));
    }
}
