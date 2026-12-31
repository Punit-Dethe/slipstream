use std::{
    collections::HashMap,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Mutex,
    },
};

use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{xfixes::ConnectionExt as _, xproto::*, Event},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

use crate::{
    linux_logic::{
        decode_file_uri_list, decode_gnome_copied_files, decode_html_bytes, encode_file_uri,
        encode_gnome_copied_files, preferred_target, text_names_files,
    },
    ClipboardSnapshot, Image, Result,
};

use super::{error, wayland_clipboard, x11::Worker};

const MAX_SELECTION: usize = 64 * 1024 * 1024;
const MAX_TRANSFERS: usize = 4;
const MAX_IMAGE_PIXELS: u64 = 25_000_000;

x11rb::atom_manager! {
    Atoms: AtomCookie {
        CLIPBOARD,
        TARGETS,
        INCR,
        UTF8_STRING,
        TEXT,
        URI_LIST: b"text/uri-list",
        GNOME_COPIED_FILES: b"x-special/gnome-copied-files",
        PLAIN: b"text/plain",
        PLAIN_UTF8: b"text/plain;charset=utf-8",
        PLAIN_UTF8_UPPER: b"text/plain;charset=UTF-8",
        HTML: b"text/html",
        RTF: b"text/rtf",
        APP_RTF: b"application/rtf",
        PNG: b"image/png",
        GRAIN: b"application/x-grain-dictation-v1",
        TRANSIENT: b"application/x-grain-transient-v1",
        OWN: b"application/x-slipstream-selection",
        SENSITIVE: b"x-kde-passwordManagerHint",
        KEEPASS: b"application/x-keepassxc",
        TRANSFER: b"_SLIPSTREAM_SELECTION",
    }
}

static OWNED_WINDOW: AtomicU32 = AtomicU32::new(NONE);
static OWNER: Mutex<Option<Worker>> = Mutex::new(None);

pub(crate) struct Watch {
    _x11: Option<Worker>,
    _wayland: Option<super::wayland::Worker>,
}

pub(crate) fn watch_clipboard(cb: Box<dyn Fn(ClipboardSnapshot) + Send>) -> Result<Watch> {
    if wayland_clipboard() {
        return Ok(Watch {
            _x11: None,
            _wayland: Some(super::wayland::watch(cb)?),
        });
    }
    let (conn, index) = x11rb::connect(None).map_err(error)?;
    let root = conn.setup().roots[index].root;
    let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
    conn.xfixes_query_version(2, 0)
        .map_err(error)?
        .reply()
        .map_err(error)?;
    conn.xfixes_select_selection_input(
        root,
        atoms.CLIPBOARD,
        x11rb::protocol::xfixes::SelectionEventMask::SET_SELECTION_OWNER
            | x11rb::protocol::xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
            | x11rb::protocol::xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )
    .map_err(error)?
    .check()
    .map_err(error)?;
    let mut sequence = 0_u32;
    let mut pending: Option<Read> = None;
    let worker = Worker::start(conn, "shelf-x11-clipboard", 512 * 1024, move |conn, event| {
        if let Event::XfixesSelectionNotify(event) = event {
            if let Some(old) = pending.take() {
                conn.destroy_window(old.window).map_err(error)?;
            }
            if event.owner != NONE && event.owner != OWNED_WINDOW.load(Ordering::Acquire) {
                sequence = sequence.wrapping_add(1);
                let mut read = Read {
                    selection: atoms.CLIPBOARD,
                    window: hidden_window(conn, root)?,
                    time: event.timestamp,
                    target: atoms.TARGETS,
                    offered: Vec::new(),
                    stage: Stage::Targets,
                    incremental: None,
                    snapshot: ClipboardSnapshot {
                        sequence,
                        source: owner_class(conn, event.owner),
                        ..Default::default()
                    },
                };
                read.request(conn, &atoms, atoms.TARGETS)?;
                pending = Some(read);
            }
        } else if let Some(read) = pending.as_mut() {
            let property = match event {
                Event::SelectionNotify(event)
                    if event.requestor == read.window && event.target == read.target =>
                {
                    Some(event.property)
                }
                Event::PropertyNotify(event)
                    if event.window == read.window
                        && event.atom == atoms.TRANSFER
                        && event.state == Property::NEW_VALUE
                        && read.incremental.is_some() =>
                {
                    Some(event.atom)
                }
                _ => None,
            };
            if let Some(property) = property {
                let done = read.consume(conn, &atoms, property)?;
                if done {
                    let finished = pending.take().expect("active transfer");
                    conn.destroy_window(finished.window).map_err(error)?;
                    let mut snapshot = finished.snapshot;
                    drop_path_text(&mut snapshot);
                    cb(snapshot);
                }
            }
        }
        conn.flush().map_err(error)
    })?;
    Ok(Watch {
        _x11: Some(worker),
        _wayland: None,
    })
}

fn hidden_window(conn: &RustConnection, root: Window) -> Result<Window> {
    let window = conn.generate_id().map_err(error)?;
    conn.create_window(
        0,
        window,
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
    Ok(window)
}

fn owner_class(conn: &RustConnection, window: Window) -> Option<crate::SourceApp> {
    let property = conn
        .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    let class = property.value.split(|&byte| byte == 0).nth(1)?;
    let name = std::str::from_utf8(class).ok()?;
    (!name.is_empty()).then(|| crate::SourceApp {
        name: name.to_owned(),
        key: Some(format!("x11:{}", name.to_ascii_lowercase())),
        icon_png: None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Targets,
    GnomeFiles,
    UriList,
    Text,
    Grain,
    RichHtml,
    RichRtf,
    Png,
    Html,
    Done,
}

struct Read {
    selection: Atom,
    window: Window,
    time: Timestamp,
    target: Atom,
    offered: Vec<Atom>,
    stage: Stage,
    incremental: Option<(Atom, Vec<u8>)>,
    snapshot: ClipboardSnapshot,
}

impl Read {
    fn request(&mut self, conn: &RustConnection, atoms: &Atoms, target: Atom) -> Result<()> {
        self.target = target;
        conn.convert_selection(
            self.window,
            self.selection,
            target,
            atoms.TRANSFER,
            self.time,
        )
        .map_err(error)?;
        Ok(())
    }

    fn consume(&mut self, conn: &RustConnection, atoms: &Atoms, property: Atom) -> Result<bool> {
        if property != NONE {
            let reply = conn
                .get_property(
                    true,
                    self.window,
                    property,
                    AtomEnum::ANY,
                    0,
                    (MAX_SELECTION / 4) as u32,
                )
                .map_err(error)?
                .reply()
                .map_err(error)?;
            if reply.bytes_after != 0 {
                return Ok(true);
            }
            if reply.type_ == atoms.INCR && self.incremental.is_none() {
                self.incremental = Some((NONE, Vec::new()));
                return Ok(false);
            }
            if let Some((kind, bytes)) = self.incremental.as_mut() {
                if !reply.value.is_empty() {
                    if bytes.len() + reply.value.len() > MAX_SELECTION
                        || (*kind != NONE && *kind != reply.type_)
                    {
                        return Ok(true);
                    }
                    *kind = reply.type_;
                    bytes.extend_from_slice(&reply.value);
                    return Ok(false);
                }
                let (kind, value) = self.incremental.take().expect("incremental transfer");
                self.apply(atoms, kind, &value);
            } else {
                self.apply(atoms, reply.type_, &reply.value);
            }
        }
        if let Some((next_stage, target)) = self.next_lazy_target(atoms) {
            self.stage = next_stage;
            self.request(conn, atoms, target)?;
            Ok(false)
        } else {
            self.stage = Stage::Done;
            Ok(true)
        }
    }

    /// Lazily select the next X11 selection target in `plan_capture` priority order
    /// (files -> non-whitespace text (+ optional Grain marker) -> image/png -> text/html),
    /// short-circuiting as soon as a winning payload has been retrieved.
    fn next_lazy_target(&self, atoms: &Atoms) -> Option<(Stage, Atom)> {
        if self.snapshot.excluded || self.offered.is_empty() {
            return None;
        }

        let after = |candidate: Stage| -> bool {
            let rank = |s: Stage| match s {
                Stage::Targets => 0,
                Stage::GnomeFiles => 1,
                Stage::UriList => 2,
                Stage::Text => 3,
                Stage::Grain => 4,
                Stage::RichHtml => 5,
                Stage::RichRtf => 6,
                Stage::Png => 7,
                Stage::Html => 8,
                Stage::Done => 9,
            };
            rank(candidate) > rank(self.stage)
        };

        if self.snapshot.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            if after(Stage::Grain) && self.offered.contains(&atoms.GRAIN) {
                return Some((Stage::Grain, atoms.GRAIN));
            }
            if after(Stage::RichHtml) && self.offered.contains(&atoms.HTML) {
                return Some((Stage::RichHtml, atoms.HTML));
            }
            if after(Stage::RichRtf) {
                if let Some(target) = preferred_target(&self.offered, &[atoms.RTF, atoms.APP_RTF]) {
                    return Some((Stage::RichRtf, target));
                }
            }
            return None;
        }
        if self.snapshot.image.is_some()
            || matches!(
                self.stage,
                Stage::Html | Stage::Grain | Stage::RichHtml | Stage::RichRtf
            )
        {
            return None;
        }

        if after(Stage::GnomeFiles) && self.offered.contains(&atoms.GNOME_COPIED_FILES) {
            return Some((Stage::GnomeFiles, atoms.GNOME_COPIED_FILES));
        }
        if self.snapshot.files.is_empty() && after(Stage::UriList) && self.offered.contains(&atoms.URI_LIST) {
            return Some((Stage::UriList, atoms.URI_LIST));
        }
        if after(Stage::Text) {
            if let Some(target) = preferred_target(
                &self.offered,
                &[
                    atoms.UTF8_STRING,
                    atoms.PLAIN_UTF8,
                    atoms.PLAIN_UTF8_UPPER,
                    atoms.PLAIN,
                    atoms.TEXT,
                    AtomEnum::STRING.into(),
                ],
            ) {
                return Some((Stage::Text, target));
            }
        }
        if !self.snapshot.files.is_empty() { return None; }
        if after(Stage::Png) && self.offered.contains(&atoms.PNG) {
            return Some((Stage::Png, atoms.PNG));
        }
        if after(Stage::Html) && self.offered.contains(&atoms.HTML) {
            return Some((Stage::Html, atoms.HTML));
        }
        None
    }

    fn apply(&mut self, atoms: &Atoms, kind: Atom, value: &[u8]) {
        if self.target == atoms.TARGETS && kind == u32::from(AtomEnum::ATOM) {
            let offered: Vec<_> = value
                .chunks_exact(4)
                .map(|bytes| u32::from_ne_bytes(bytes.try_into().expect("four bytes")))
                .collect();
            if [atoms.SENSITIVE, atoms.KEEPASS, atoms.TRANSIENT, atoms.OWN]
                .iter()
                .any(|target| offered.contains(target))
            {
                self.snapshot.excluded = true;
                return;
            }
            self.offered = offered;
        } else if self.target == atoms.GNOME_COPIED_FILES {
            self.snapshot.files = gnome_file_paths(value);
        } else if self.target == atoms.URI_LIST {
            self.snapshot.files = file_paths(value);
        } else if self.target == atoms.PNG {
            self.snapshot.image = decode_png(value);
        } else if self.target == atoms.HTML {
            if self.stage != Stage::RichHtml || value.len() <= crate::MAX_RICH_FORMAT_BYTES {
                self.snapshot.html = decode_html_bytes(value);
            }
        } else if self.target == atoms.RTF || self.target == atoms.APP_RTF {
            if !value.is_empty() && value.len() <= crate::MAX_RICH_FORMAT_BYTES {
                self.snapshot.rtf = Some(value.to_vec());
            }
        } else if self.target == atoms.GRAIN {
            if self.snapshot.text.is_some() {
                self.snapshot.grain_dictation_id = crate::grain::parse_grain_marker(value);
            }
        } else if self.target != atoms.TARGETS {
            self.snapshot.text = if kind == u32::from(AtomEnum::STRING) {
                Some(value.iter().copied().map(char::from).collect())
            } else {
                std::str::from_utf8(value).ok().map(str::to_owned)
            };
        }
    }
}

pub(super) fn file_paths(value: &[u8]) -> Vec<PathBuf> {
    decode_file_uri_list(value)
        .into_iter()
        .map(|bytes| PathBuf::from(OsString::from_vec(bytes)))
        .collect()
}

/// File managers offer the paths of copied files as text too. That is not a second copy.
pub(super) fn drop_path_text(snapshot: &mut ClipboardSnapshot) {
    if snapshot.text.as_deref().is_some_and(|text| text_names_files(text, &snapshot.files)) {
        snapshot.text = None;
        snapshot.html = None;
        snapshot.rtf = None;
    }
}

pub(super) fn gnome_file_paths(value: &[u8]) -> Vec<PathBuf> {
    decode_gnome_copied_files(value)
        .into_iter()
        .map(|bytes| PathBuf::from(OsString::from_vec(bytes)))
        .collect()
}

pub(super) fn decode_png(value: &[u8]) -> Option<Image> {
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(value), image::ImageFormat::Png);
    // The same limits as on Windows: a screenshot of two 4K screens fits, also with 16 bits
    // per channel.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 8);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return None;
    }
    let rgba = image::DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    let (width, height) = rgba.dimensions();
    Image::new(width, height, rgba.into_raw()).ok()
}

pub(crate) fn set_clipboard_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    set_selection(text, None, None, paths, None, None, false, false).map(|_| ())
}

pub(crate) fn write_rich_text(
    plain: &str,
    html: Option<&[u8]>,
    rtf: Option<&[u8]>,
) -> Result<()> {
    set_selection(Some(plain), html, rtf, &[], None, None, false, false).map(|_| ())
}

/// Write protected contents with `x-kde-passwordManagerHint` + transient + self-write markers so
/// clipboard managers and Slipstream's own watcher never re-capture it.
pub(crate) fn set_clipboard_secret_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    set_selection(text, None, None, paths, None, None, true, true).map(|_| ())
}

struct ClipboardObservation {
    token: u64,
    seen: Seen,
}

enum Seen {
    X11 {
        conn: RustConnection,
        screen: usize,
        owner: Window,
    },
    Wayland(super::wayland::Observation),
}

static OBSERVATION: Mutex<Option<ClipboardObservation>> = Mutex::new(None);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// `None` on a Wayland desktop that does not show its clipboard to background programs (GNOME).
pub(crate) fn clipboard_token() -> Option<u64> {
    let seen = if wayland_clipboard() {
        Seen::Wayland(super::wayland::observe()?)
    } else {
        observe_x11()?
    };
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    *OBSERVATION.lock().unwrap_or_else(|error| error.into_inner()) =
        Some(ClipboardObservation { token, seen });
    Some(token)
}

fn observe_x11() -> Option<Seen> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let atom = conn.intern_atom(false, b"CLIPBOARD").ok()?.reply().ok()?.atom;
    conn.xfixes_query_version(2, 0).ok()?.reply().ok()?;
    conn.xfixes_select_selection_input(root, atom,
        x11rb::protocol::xfixes::SelectionEventMask::SET_SELECTION_OWNER
        | x11rb::protocol::xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
        | x11rb::protocol::xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE).ok()?.check().ok()?;
    let owner = conn.get_selection_owner(atom).ok()?.reply().ok()?.owner;
    Some(Seen::X11 { conn, screen, owner })
}

pub(crate) fn write_peer_clipboard(
    expected: u64, text: Option<&str>, html: Option<&[u8]>, rtf: Option<&[u8]>,
    paths: &[PathBuf], png: Option<&Path>,
) -> Result<bool> {
    let png = png.map(std::fs::read).transpose()?;
    set_selection(text, html, rtf, paths, png, Some(expected), false, false)
}

fn set_selection(
    text: Option<&str>,
    html: Option<&[u8]>,
    rtf: Option<&[u8]>,
    paths: &[PathBuf],
    png: Option<Vec<u8>>,
    expected: Option<u64>,
    transient: bool,
    sensitive: bool,
) -> Result<bool> {
    let text = text.map(|text| text.as_bytes().to_vec());
    let html = html.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
    let rtf = rtf.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
    let (files, gnome_files) = if paths.is_empty() {
        (None, None)
    } else {
        let mut value = String::new();
        let mut raw_paths = Vec::with_capacity(paths.len());
        for path in paths {
            if !Path::is_absolute(path) {
                return Err(error("clipboard file paths must be absolute"));
            }
            let raw = path.as_os_str().as_bytes();
            raw_paths.push(raw);
            value.push_str(&encode_file_uri(raw));
            value.push_str("\r\n");
        }
        (
            Some(value.into_bytes()),
            Some(encode_gnome_copied_files(&raw_paths)),
        )
    };
    let observed = match expected {
        Some(expected) => {
            let mut observation = OBSERVATION.lock().unwrap_or_else(|error| error.into_inner());
            if observation.as_ref().is_none_or(|o| o.token != expected) {
                return Ok(false);
            }
            Some(observation.take().expect("checked clipboard token").seen)
        }
        None => None,
    };
    let observed = match observed {
        Some(Seen::Wayland(seen)) => {
            return super::wayland::write(
                text.as_deref(),
                html.as_deref(),
                rtf.as_deref(),
                files.as_deref(),
                gnome_files.as_deref(),
                png,
                Some(seen),
                transient,
                sensitive,
            )
        }
        Some(Seen::X11 { conn, screen, owner }) => Some((conn, screen, owner)),
        None => None,
    };
    if observed.is_none() && wayland_clipboard() {
        match super::wayland::write(
            text.as_deref(),
            html.as_deref(),
            rtf.as_deref(),
            files.as_deref(),
            gnome_files.as_deref(),
            None,
            None,
            transient,
            sensitive,
        ) {
            Err(crate::PlatformError::Unsupported(_)) if std::env::var_os("DISPLAY").is_some() => {}
            result => return result,
        }
    }
    let mut owner = OWNER.lock().unwrap_or_else(|poison| poison.into_inner());
    let (conn, index, prior) = if let Some((conn, screen, owner)) = observed {
        (conn, screen, Some(owner))
    } else {
        let (conn, index) = x11rb::connect(None).map_err(error)?;
        (conn, index, None)
    };
    let root = conn.setup().roots[index].root;
    let atoms = Atoms::new(&conn).map_err(error)?.reply().map_err(error)?;
    let window = hidden_window(&conn, root)?;
    let mut offered = vec![atoms.TARGETS, atoms.OWN];
    if transient {
        offered.push(atoms.TRANSIENT);
    }
    if sensitive {
        offered.push(atoms.SENSITIVE);
    }
    if text.is_some() {
        offered.extend([atoms.UTF8_STRING, atoms.PLAIN_UTF8, atoms.PLAIN, atoms.TEXT]);
    }
    if html.is_some() {
        offered.push(atoms.HTML);
    }
    if rtf.is_some() {
        offered.push(atoms.RTF);
        offered.push(atoms.APP_RTF);
    }
    if png.is_some() { offered.push(atoms.PNG); }
    if files.is_some() {
        offered.push(atoms.URI_LIST);
        offered.push(atoms.GNOME_COPIED_FILES);
    }
    let chunk = conn
        .maximum_request_bytes()
        .saturating_sub(64)
        .min(64 * 1024);
    if let Some(prior) = prior {
        conn.grab_server().map_err(error)?.check().map_err(error)?;
        let actual = conn.get_selection_owner(atoms.CLIPBOARD).map_err(error)?.reply().map_err(error)?.owner;
        if actual != prior { return Ok(false); }
        // The round trip queued selection changes already seen by the server, including a
        // same-window recopy. No competing client can replace the selection while we hold the grab.
        while let Some(event) = conn.poll_for_event().map_err(error)? {
            if matches!(event, Event::XfixesSelectionNotify(_)) { return Ok(false); }
        }
    }
    let previous = OWNED_WINDOW.swap(window, Ordering::AcqRel);
    let acquire = || -> Result<()> {
        conn.set_selection_owner(window, atoms.CLIPBOARD, CURRENT_TIME)
            .map_err(error)?
            .check()
            .map_err(error)?;
        let actual = conn
            .get_selection_owner(atoms.CLIPBOARD)
            .map_err(error)?
            .reply()
            .map_err(error)?
            .owner;
        if actual != window {
            return Err(error("X11 clipboard ownership was denied"));
        }
        Ok(())
    };
    if let Err(err) = acquire() {
        OWNED_WINDOW.store(previous, Ordering::Release);
        return Err(err);
    }
    if expected.is_some() { conn.ungrab_server().map_err(error)?.check().map_err(error)?; }
    let mut transfers = HashMap::<(Window, Atom), (Atom, usize)>::new();
    let worker = Worker::start(conn, "shelf-x11-selection", 128 * 1024, move |conn, event| {
        let data = |target| {
            if target == atoms.OWN || target == atoms.TRANSIENT {
                Some(&[][..])
            } else if target == atoms.SENSITIVE {
                Some(&b"secret"[..])
            } else if target == atoms.URI_LIST {
                files.as_deref()
            } else if target == atoms.GNOME_COPIED_FILES {
                gnome_files.as_deref()
            } else if target == atoms.PNG {
                png.as_deref()
            } else if target == atoms.HTML {
                html.as_deref()
            } else if target == atoms.RTF || target == atoms.APP_RTF {
                rtf.as_deref()
            } else {
                text.as_deref()
            }
        };
        match event {
            Event::SelectionClear(_) => {
                // The server hands this window's id to the next program that starts, and the
                // watcher would take that program's copy for our own.
                let _ = OWNED_WINDOW.compare_exchange(
                    window,
                    NONE,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                return Err(error("selection ownership ended"));
            }
            Event::SelectionRequest(request) if request.selection == atoms.CLIPBOARD => {
                let property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                let mut send = || -> Result<bool> {
                    if request.target == atoms.TARGETS {
                        conn.change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            AtomEnum::ATOM,
                            &offered,
                        )
                        .map_err(error)?
                        .check()
                        .map_err(error)?;
                    } else if let Some(value) =
                        data(request.target).filter(|_| offered.contains(&request.target))
                    {
                        let kind = if request.target == atoms.TEXT {
                            atoms.UTF8_STRING
                        } else {
                            request.target
                        };
                        if value.len() <= chunk {
                            conn.change_property8(
                                PropMode::REPLACE,
                                request.requestor,
                                property,
                                kind,
                                value,
                            )
                            .map_err(error)?
                            .check()
                            .map_err(error)?;
                        } else if transfers.len() < MAX_TRANSFERS
                            && value.len() <= MAX_SELECTION
                        {
                            conn.change_window_attributes(
                                request.requestor,
                                &ChangeWindowAttributesAux::new().event_mask(
                                    EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY,
                                ),
                            )
                            .map_err(error)?
                            .check()
                            .map_err(error)?;
                            conn.change_property32(
                                PropMode::REPLACE,
                                request.requestor,
                                property,
                                atoms.INCR,
                                &[value.len() as u32],
                            )
                            .map_err(error)?
                            .check()
                            .map_err(error)?;
                            transfers.insert((request.requestor, property), (kind, 0));
                        } else {
                            return Ok(false);
                        }
                    } else {
                        return Ok(false);
                    }
                    Ok(true)
                };
                let sent = send().unwrap_or(false);
                conn.send_event(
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
            }
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                let key = (event.window, event.atom);
                if let Some((kind, offset)) = transfers.remove(&key) {
                    let value = data(kind).expect("active transfer data");
                    let end = (offset + chunk).min(value.len());
                    let sent = conn
                        .change_property8(
                            PropMode::REPLACE,
                            event.window,
                            event.atom,
                            kind,
                            &value[offset..end],
                        )
                        .map_err(error)?
                        .check()
                        .is_ok();
                    if sent && end > offset {
                        transfers.insert(key, (kind, end));
                    }
                }
            }
            Event::DestroyNotify(event) => {
                transfers.retain(|(window, _), _| *window != event.window)
            }
            _ => {}
        }
        conn.flush().map_err(error)
    })?;
    *owner = Some(worker);
    Ok(true)
}

/// Read the X11 CLIPBOARD (or PRIMARY) once, synchronously, on a short-lived connection (capture
/// shortcuts). Privacy markers set `excluded`. An empty selection reads as an empty snapshot.
pub(crate) fn read_now(primary: bool) -> Option<ClipboardSnapshot> {
    use std::time::{Duration, Instant};
    let (conn, index) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[index].root;
    let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
    let selection = if primary {
        AtomEnum::PRIMARY.into()
    } else {
        atoms.CLIPBOARD
    };
    let owner = conn.get_selection_owner(selection).ok()?.reply().ok()?.owner;
    if owner == NONE {
        return Some(ClipboardSnapshot::default());
    }
    let window = hidden_window(&conn, root).ok()?;
    let mut read = Read {
        selection,
        window,
        time: CURRENT_TIME,
        target: atoms.TARGETS,
        offered: Vec::new(),
        stage: Stage::Targets,
        incremental: None,
        snapshot: ClipboardSnapshot::default(),
    };
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut run = || -> Option<()> {
        read.request(&conn, &atoms, atoms.TARGETS).ok()?;
        conn.flush().ok()?;
        loop {
            match conn.poll_for_event().ok()? {
                Some(event) => {
                    let property = match event {
                        Event::SelectionNotify(event)
                            if event.requestor == read.window && event.target == read.target =>
                        {
                            Some(event.property)
                        }
                        Event::PropertyNotify(event)
                            if event.window == read.window
                                && event.atom == atoms.TRANSFER
                                && event.state == Property::NEW_VALUE
                                && read.incremental.is_some() =>
                        {
                            Some(event.atom)
                        }
                        _ => None,
                    };
                    if let Some(property) = property {
                        if read.consume(&conn, &atoms, property).ok()? {
                            return Some(());
                        }
                        conn.flush().ok()?;
                    }
                }
                None => {
                    let remaining = deadline.checked_duration_since(Instant::now())?;
                    let mut fd = libc::pollfd {
                        fd: std::os::fd::AsRawFd::as_raw_fd(conn.stream()),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let wait = remaining.as_millis().min(50) as i32;
                    unsafe { libc::poll(&mut fd, 1, wait) };
                }
            }
        }
    };
    let finished = run();
    let _ = conn.destroy_window(window);
    let _ = conn.flush();
    finished?;
    drop_path_text(&mut read.snapshot);
    Some(read.snapshot)
}

/// Subscribes to CLIPBOARD owner changes on a short-lived connection (dropped with the watch).
pub(crate) struct ChangeWatch {
    conn: RustConnection,
}

impl ChangeWatch {
    pub(crate) fn start() -> Option<Self> {
        if wayland_clipboard() {
            return None;
        }
        let (conn, index) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots[index].root;
        let clipboard = conn.intern_atom(false, b"CLIPBOARD").ok()?.reply().ok()?.atom;
        conn.xfixes_query_version(2, 0).ok()?.reply().ok()?;
        conn.xfixes_select_selection_input(
            root,
            clipboard,
            x11rb::protocol::xfixes::SelectionEventMask::SET_SELECTION_OWNER,
        )
        .ok()?
        .check()
        .ok()?;
        Some(Self { conn })
    }

    pub(crate) fn changed(&mut self) -> bool {
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            if matches!(event, Event::XfixesSelectionNotify(_)) {
                return true;
            }
        }
        false
    }
}
