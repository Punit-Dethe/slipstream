//! Clipboard selection events and ownership through the compositor's data-control protocol.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    sync::Mutex,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use wayland_client::{
    backend::ObjectId,
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_registry, wl_seat},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1 as ext_device, ext_data_control_manager_v1 as ext_manager,
    ext_data_control_offer_v1 as ext_offer, ext_data_control_source_v1 as ext_source,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1 as wlr_device, zwlr_data_control_manager_v1 as wlr_manager,
    zwlr_data_control_offer_v1 as wlr_offer, zwlr_data_control_source_v1 as wlr_source,
};

use crate::{
    linux_logic::{decode_html_bytes, is_excluded_mime, preferred_target, text_names_files},
    ClipboardSnapshot, PlatformError, Result,
};

use super::{
    clipboard::{decode_png, file_paths, gnome_file_paths},
    error,
};

const LIMIT: u64 = 64 * 1024 * 1024;
/// Without a byte moving for this long, the other program is given up on. A large picture is only
/// made into a PNG once somebody asks for it.
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TOTAL: Duration = Duration::from_secs(10);
const OWN: &str = "application/x-slipstream-selection";
const TRANSIENT: &str = "application/x-grain-transient-v1";
const SENSITIVE: &str = "x-kde-passwordManagerHint";
const FILES: &str = "text/uri-list";
const GNOME_FILES: &str = "x-special/gnome-copied-files";
const TEXT: &str = "text/plain;charset=utf-8";
const TEXT_UPPER: &str = "text/plain;charset=UTF-8";
const HTML: &str = "text/html";
const RTF: &str = "text/rtf";
const APP_RTF: &str = "application/rtf";
const PNG: &str = "image/png";
const GRAIN: &str = "application/x-grain-dictation-v1";

static OWNER: Mutex<Option<Worker>> = Mutex::new(None);

type Listener = Box<dyn Fn(ClipboardSnapshot) + Send>;

pub(super) fn watch(listener: Listener) -> Result<Worker> {
    let (connection, mut queue, mut state) = connect()?;
    // Establish a baseline while the listener is absent.
    queue.roundtrip(&mut state).map_err(error)?;
    state.listener = Some(listener);
    Worker::start(connection, queue, state)
}

/// Whether the compositor lets background programs see and set the clipboard.
pub(super) fn available() -> bool {
    connect().is_ok()
}

/// The clipboard as it was at one moment, on a connection that hears about every change since.
pub(super) struct Observation {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    changes: u32,
}

pub(super) fn observe() -> Option<Observation> {
    let (connection, mut queue, mut state) = connect().ok()?;
    queue.roundtrip(&mut state).ok()?;
    let changes = state.changes;
    Some(Observation {
        connection,
        queue,
        state,
        changes,
    })
}

/// Put one entry on the clipboard. With `observed`, only if nothing was copied since.
#[allow(clippy::too_many_arguments)]
pub(super) fn write(
    text: Option<&[u8]>,
    html: Option<&[u8]>,
    rtf: Option<&[u8]>,
    files: Option<&[u8]>,
    gnome_files: Option<&[u8]>,
    png: Option<Vec<u8>>,
    observed: Option<Observation>,
    transient: bool,
    sensitive: bool,
) -> Result<bool> {
    let mut owner = OWNER.lock().unwrap_or_else(|poison| poison.into_inner());
    let (connection, mut queue, mut state) = match observed {
        Some(mut seen) => {
            // The protocol has no conditional write. This asks right before the write, so only a
            // copy made within the same fraction of a millisecond could still go unnoticed.
            let current = seen.queue.roundtrip(&mut seen.state).is_ok();
            if !current || seen.state.finished || seen.state.changes != seen.changes {
                return Ok(false);
            }
            (seen.connection, seen.queue, seen.state)
        }
        None => connect()?,
    };
    state.text = text.map(<[u8]>::to_vec);
    state.html = html.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
    state.rtf = rtf.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
    state.files = files.map(<[u8]>::to_vec);
    state.gnome_files = gnome_files.map(<[u8]>::to_vec);
    state.png = png;
    let qh = queue.handle();
    let types = [
        Some(OWN),
        transient.then_some(TRANSIENT),
        sensitive.then_some(SENSITIVE),
        state.text.as_ref().map(|_| TEXT),
        state.text.as_ref().map(|_| "text/plain"),
        state.html.as_ref().map(|_| HTML),
        state.rtf.as_ref().map(|_| RTF),
        state.rtf.as_ref().map(|_| APP_RTF),
        state.files.as_ref().map(|_| FILES),
        state.gnome_files.as_ref().map(|_| GNOME_FILES),
        state.png.as_ref().map(|_| PNG),
    ];
    match &state.protocol {
        Protocol::Ext(manager, device) => {
            let source = manager.create_data_source(&qh, ());
            for mime in types.into_iter().flatten() {
                source.offer(mime.into());
            }
            device.set_selection(Some(&source));
        }
        Protocol::Wlr(manager, device) => {
            let source = manager.create_data_source(&qh, ());
            for mime in types.into_iter().flatten() {
                source.offer(mime.into());
            }
            device.set_selection(Some(&source));
        }
    }
    queue.roundtrip(&mut state).map_err(error)?;
    if state.finished {
        return Err(error("Wayland compositor rejected clipboard ownership"));
    }
    *owner = Some(Worker::start(connection, queue, state)?);
    Ok(true)
}

enum Protocol {
    Ext(
        ext_manager::ExtDataControlManagerV1,
        ext_device::ExtDataControlDeviceV1,
    ),
    Wlr(
        wlr_manager::ZwlrDataControlManagerV1,
        wlr_device::ZwlrDataControlDeviceV1,
    ),
}

struct State {
    protocol: Protocol,
    offers: HashMap<ObjectId, Vec<String>>,
    /// How often the clipboard has changed on this connection.
    changes: u32,
    sequence: u32,
    listener: Option<Listener>,
    text: Option<Vec<u8>>,
    html: Option<Vec<u8>>,
    rtf: Option<Vec<u8>>,
    files: Option<Vec<u8>>,
    gnome_files: Option<Vec<u8>>,
    png: Option<Vec<u8>>,
    finished: bool,
    /// Report the primary selection instead of the clipboard (one-shot reads).
    primary: bool,
    /// The last offer carried a privacy marker.
    excluded: bool,
}

fn connect() -> Result<(Connection, EventQueue<State>, State)> {
    let conn = Connection::connect_to_env().map_err(error)?;
    let (globals, queue) = registry_queue_init::<State>(&conn).map_err(error)?;
    let qh = queue.handle();
    let seat = globals
        .contents()
        .with_list(|list| {
            list.iter()
                .find(|global| global.interface == "wl_seat")
                .map(|global| {
                    globals
                        .registry()
                        .bind::<wl_seat::WlSeat, _, _>(global.name, 1, &qh, ())
                })
        })
        .ok_or_else(|| error("Wayland session has no seat"))?;
    let protocol = if let Ok(manager) =
        globals.bind::<ext_manager::ExtDataControlManagerV1, _, _>(&qh, 1..=1, ())
    {
        let device = manager.get_data_device(&seat, &qh, ());
        Protocol::Ext(manager, device)
    } else if let Ok(manager) =
        globals.bind::<wlr_manager::ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ())
    {
        let device = manager.get_data_device(&seat, &qh, ());
        Protocol::Wlr(manager, device)
    } else {
        return Err(PlatformError::Unsupported(
            "Wayland clipboard without ext-data-control or wlr-data-control",
        ));
    };
    Ok((
        conn,
        queue,
        State {
            protocol,
            offers: HashMap::new(),
            changes: 0,
            sequence: 0,
            listener: None,
            text: None,
            html: None,
            rtf: None,
            files: None,
            gnome_files: None,
            png: None,
            finished: false,
            primary: false,
            excluded: false,
        },
    ))
}

pub(super) struct Worker {
    stop: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(conn: Connection, mut queue: EventQueue<State>, mut state: State) -> Result<Self> {
        let (stop, wake) = UnixStream::pair()?;
        let thread = thread::Builder::new()
            .name("shelf-wayland-clipboard".into())
            .stack_size(512 * 1024)
            .spawn(move || loop {
                if queue.dispatch_pending(&mut state).is_err()
                    || state.finished
                    || conn.flush().is_err()
                {
                    break;
                }
                let Some(read) = queue.prepare_read() else {
                    continue;
                };
                let mut fds = [
                    libc::pollfd {
                        fd: conn.as_fd().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
                if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if ready <= 0 || fds[1].revents != 0 || read.read().is_err() {
                    break;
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

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore ext_manager::ExtDataControlManagerV1);
delegate_noop!(State: ignore wlr_manager::ZwlrDataControlManagerV1);

macro_rules! data_control {
    ($device:ident, $device_type:ident, $offer:ident, $offer_type:ident, $source:ident, $source_type:ident) => {
        impl Dispatch<$device::$device_type, ()> for State {
            fn event(state: &mut Self, _: &$device::$device_type, event: $device::Event, _: &(),
                conn: &Connection, _: &QueueHandle<Self>) {
                if matches!(event, $device::Event::Selection { .. }) {
                    state.changes = state.changes.wrapping_add(1);
                }
                match event {
                    $device::Event::DataOffer { id } => { state.offers.insert(id.id(), Vec::new()); }
                    $device::Event::Selection { id: Some(offer) } if !state.primary => {
                        let types = state.offers.remove(&offer.id()).unwrap_or_default();
                        state.capture(&types, |mime| read_offer(conn, |fd| offer.receive(mime.to_owned(), fd)));
                        offer.destroy();
                    }
                    $device::Event::PrimarySelection { id: Some(offer) } if state.primary => {
                        let types = state.offers.remove(&offer.id()).unwrap_or_default();
                        state.capture(&types, |mime| read_offer(conn, |fd| offer.receive(mime.to_owned(), fd)));
                        offer.destroy();
                    }
                    $device::Event::Selection { id: Some(offer) } | $device::Event::PrimarySelection { id: Some(offer) } => {
                        state.offers.remove(&offer.id());
                        offer.destroy();
                    }
                    $device::Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, $device::$device_type, [
                $device::EVT_DATA_OFFER_OPCODE => ($offer::$offer_type, ())
            ]);
        }

        impl Dispatch<$offer::$offer_type, ()> for State {
            fn event(state: &mut Self, offer: &$offer::$offer_type, event: $offer::Event, _: &(),
                _: &Connection, _: &QueueHandle<Self>) {
                if let $offer::Event::Offer { mime_type } = event {
                    if let Some(types) = state.offers.get_mut(&offer.id()) {
                        types.push(mime_type);
                    }
                }
            }
        }

        impl Dispatch<$source::$source_type, ()> for State {
            fn event(state: &mut Self, source: &$source::$source_type, event: $source::Event, _: &(),
                _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    $source::Event::Send { mime_type, fd } => {
                        let bytes = match mime_type.as_str() {
                            FILES => state.files.as_deref(),
                            GNOME_FILES => state.gnome_files.as_deref(),
                            TEXT | "text/plain" => state.text.as_deref(),
                            HTML => state.html.as_deref(),
                            RTF | APP_RTF => state.rtf.as_deref(),
                            PNG => state.png.as_deref(),
                            SENSITIVE => Some(&b"secret"[..]),
                            _ => None,
                        };
                        if let Some(bytes) = bytes {
                            write_offer(File::from(fd), bytes);
                        }
                    }
                    $source::Event::Cancelled => {
                        source.destroy();
                        state.finished = true;
                    }
                    _ => {}
                }
            }
        }
    };
}

data_control!(
    ext_device,
    ExtDataControlDeviceV1,
    ext_offer,
    ExtDataControlOfferV1,
    ext_source,
    ExtDataControlSourceV1
);
data_control!(
    wlr_device,
    ZwlrDataControlDeviceV1,
    wlr_offer,
    ZwlrDataControlOfferV1,
    wlr_source,
    ZwlrDataControlSourceV1
);

impl State {
    fn capture(&mut self, offered: &[String], mut read: impl FnMut(&str) -> Option<Vec<u8>>) {
        let Some(listener) = &self.listener else {
            return;
        };
        let offered: Vec<_> = offered.iter().map(String::as_str).collect();
        self.excluded = offered.iter().any(|mime| is_excluded_mime(mime));
        if self.excluded {
            return;
        }
        self.sequence = self.sequence.wrapping_add(1);

        // Lazy priority order matching `plan_capture`: files -> non-whitespace text
        // (+ optional Grain marker) -> image/png -> text/html. Never fetch or decode
        // lower-priority formats once a winning payload is available.
        let mut files = preferred_target(&offered, &[GNOME_FILES])
            .and_then(&mut read)
            .map_or_else(Vec::new, |bytes| gnome_file_paths(&bytes));
        if files.is_empty() {
            files = preferred_target(&offered, &[FILES])
                .and_then(&mut read)
                .map_or_else(Vec::new, |bytes| file_paths(&bytes));
        }
        let text = preferred_target(&offered, &[TEXT, TEXT_UPPER, "UTF8_STRING", "text/plain"])
            .and_then(&mut read)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            // File managers offer the paths as text too. That is not a second copy.
            .filter(|text| !text_names_files(text, &files));
        if text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            let grain_dictation_id = preferred_target(&offered, &[GRAIN])
                .and_then(&mut read)
                .and_then(|bytes| crate::grain::parse_grain_marker(&bytes));
            let html = preferred_target(&offered, &[HTML])
                .and_then(&mut read)
                .filter(|bytes| bytes.len() <= crate::MAX_RICH_FORMAT_BYTES)
                .and_then(|bytes| decode_html_bytes(&bytes));
            let rtf = preferred_target(&offered, &[RTF, APP_RTF])
                .and_then(&mut read)
                .filter(|bytes| !bytes.is_empty() && bytes.len() <= crate::MAX_RICH_FORMAT_BYTES);
            listener(ClipboardSnapshot {
                sequence: self.sequence,
                text,
                html,
                rtf,
                grain_dictation_id,
                files,
                ..Default::default()
            });
            return;
        }

        if !files.is_empty() {
            listener(ClipboardSnapshot { sequence: self.sequence, files, ..Default::default() });
            return;
        }
        let image = preferred_target(&offered, &[PNG])
            .and_then(&mut read)
            .and_then(|bytes| decode_png(&bytes));
        if image.is_some() {
            listener(ClipboardSnapshot {
                sequence: self.sequence,
                image,
                ..Default::default()
            });
            return;
        }

        let html = preferred_target(&offered, &[HTML])
            .and_then(&mut read)
            .and_then(|bytes| decode_html_bytes(&bytes));
        listener(ClipboardSnapshot {
            sequence: self.sequence,
            text,
            html,
            ..Default::default()
        });
    }
}

pub(super) fn read_offer(
    conn: &Connection,
    receive: impl FnOnce(std::os::fd::BorrowedFd<'_>),
) -> Option<Vec<u8>> {
    let (mut reader, writer) = UnixStream::pair().ok()?;
    receive(writer.as_fd());
    drop(writer);
    conn.flush().ok()?;
    let end = Instant::now() + IO_TOTAL;
    let mut result = Vec::new();
    let mut buffer = [0; 65536];
    loop {
        let remaining = end.checked_duration_since(Instant::now())?.min(IO_TIMEOUT);
        if remaining.is_zero() {
            return None;
        }
        reader.set_read_timeout(Some(remaining)).ok()?;
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            return Some(result);
        }
        if (result.len() + read) as u64 > LIMIT {
            return None;
        }
        result.extend_from_slice(&buffer[..read]);
    }
}

pub(super) fn write_offer(mut file: File, mut bytes: &[u8]) {
    let fd = file.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return;
    }
    let end = Instant::now() + IO_TOTAL;
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    while !bytes.is_empty() {
        let Some(remaining) = end.checked_duration_since(Instant::now()) else {
            return;
        };
        if unsafe { libc::poll(&mut poll, 1, remaining.min(IO_TIMEOUT).as_millis() as _) } <= 0 {
            return;
        }
        match file.write(bytes) {
            Ok(0) => return,
            Ok(n) => bytes = &bytes[n..],
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

/// Read the clipboard (or the primary selection) once: bind data-control, and the compositor
/// reports the current selection during the first roundtrip.
pub(super) fn read_now(primary: bool) -> Option<ClipboardSnapshot> {
    let (_connection, mut queue, mut state) = connect().ok()?;
    let slot = std::sync::Arc::new(Mutex::new(None));
    let sink = slot.clone();
    state.primary = primary;
    state.listener = Some(Box::new(move |snapshot| {
        *sink.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(snapshot);
    }));
    queue.roundtrip(&mut state).ok()?;
    let snapshot = slot.lock().unwrap_or_else(|poison| poison.into_inner()).take();
    Some(snapshot.unwrap_or_else(|| ClipboardSnapshot {
        excluded: state.excluded,
        ..Default::default()
    }))
}
