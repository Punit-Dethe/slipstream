//! Drag and drop for our native Wayland windows, in both directions.
//!
//! winit 0.30 has no drag and drop on Wayland at all. A connection can have any number of data
//! devices, so this adds one beside winit's own objects, with its own event queue and thread. It
//! exists only while a window is registered (the desktop app is open).

use std::{
    collections::HashMap,
    ffi::c_void,
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
};

use raw_window_handle::RawWindowHandle;
use wayland_client::{
    backend::{Backend, ObjectId},
    delegate_noop, event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
        wl_pointer::{self, WlPointer},
        wl_registry,
        wl_seat::{self, WlSeat},
        wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};

use crate::{
    linux_logic::preferred_target, DragOutcome, DragPayload, DropSink, IncomingDrag,
    PlatformError, Point, Result, ShelfWindowHandle,
};

use super::{
    drag_out::{Active, Content, Part},
    drop_in::{assemble, begin_fetch, deliver, Format},
    error,
    wayland::{read_offer, write_offer},
    xdnd::on_ui,
};

const URIS: &str = "text/uri-list";
const TEXTS: [&str; 4] = [
    "text/plain;charset=utf-8",
    "text/plain;charset=UTF-8",
    "UTF8_STRING",
    "text/plain",
];
const MOZ_URL: &str = "text/x-moz-url";
const HTML: &str = "text/html";
const PNG: &str = "image/png";

static DISPLAY: AtomicUsize = AtomicUsize::new(0);
static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

pub(super) fn attach(display: *mut c_void) {
    DISPLAY.store(display as usize, Ordering::Release);
}

/// What the UI thread needs to start a drag.
struct Shared {
    conn: Connection,
    queue: QueueHandle<State>,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    /// The serial of the last button press over one of our windows; a drag has to name it.
    pressed: Arc<AtomicU32>,
}

pub(super) struct Registration {
    stop: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        SHARED.lock().unwrap_or_else(|poison| poison.into_inner()).take();
        let _ = self.stop.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn surface_of(handle: &ShelfWindowHandle) -> Option<*mut c_void> {
    match handle.raw() {
        RawWindowHandle::Wayland(handle) => Some(handle.surface.as_ptr()),
        _ => None,
    }
}

/// One window at a time: the desktop app has only one.
pub(super) fn register(
    handle: &ShelfWindowHandle,
    sink: Arc<dyn DropSink>,
) -> Result<Registration> {
    let display = DISPLAY.load(Ordering::Acquire) as *mut c_void;
    let surface = surface_of(handle).filter(|_| !display.is_null()).ok_or(
        PlatformError::Unsupported("drops without an attached display"),
    )?;
    // Safety: winit's display outlives its windows, and the registration is dropped with them.
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
    let (globals, queue) = registry_queue_init::<State>(&conn).map_err(error)?;
    let handle = queue.handle();
    let seat: WlSeat = globals.bind(&handle, 1..=5, ()).map_err(error)?;
    let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ()).map_err(error)?;
    let device = manager.get_data_device(&seat, &handle, ());
    let pressed = Arc::new(AtomicU32::new(0));
    let state = State {
        surface: surface as usize,
        sink,
        offers: HashMap::new(),
        hover: None,
        pointer: None,
        pressed: Arc::clone(&pressed),
    };
    conn.flush().map_err(error)?;
    *SHARED.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(Shared {
        conn: conn.clone(),
        queue: handle,
        manager,
        device,
        pressed,
    });
    let (stop, wake) = UnixStream::pair()?;
    let thread = std::thread::Builder::new()
        .name("wayland-dnd".into())
        .stack_size(256 * 1024)
        .spawn(move || pump(&conn, queue, state, &wake))?;
    Ok(Registration {
        stop,
        thread: Some(thread),
    })
}

fn pump(conn: &Connection, mut queue: EventQueue<State>, mut state: State, wake: &UnixStream) {
    loop {
        if queue.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
            return;
        }
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let poll = |fd: i32| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [poll(conn.as_fd().as_raw_fd()), poll(wake.as_raw_fd())];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if ready <= 0 || fds[1].revents != 0 {
            return;
        }
        match read.read() {
            Ok(_) => {}
            // winit's thread was faster and took the events off the socket.
            Err(wayland_client::backend::WaylandError::Io(error))
                if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

struct Hover {
    offer: WlDataOffer,
    serial: u32,
    types: Arc<Vec<String>>,
    at: Point,
    accepted: Arc<AtomicBool>,
}

struct State {
    surface: usize,
    sink: Arc<dyn DropSink>,
    offers: HashMap<ObjectId, Vec<String>>,
    hover: Option<Hover>,
    pointer: Option<WlPointer>,
    pressed: Arc<AtomicU32>,
}

fn wanted(types: &[String]) -> Option<&'static str> {
    [URIS, TEXTS[0], TEXTS[1], TEXTS[2], TEXTS[3], MOZ_URL, PNG, HTML]
        .into_iter()
        .find(|wanted| types.iter().any(|offered| offered == wanted))
}

impl State {
    /// Ask the window whether it wants the drop here, and answer the compositor.
    fn over(&self, conn: &Connection, entered: Option<IncomingDrag>) {
        let Some(hover) = &self.hover else { return };
        let (sink, conn, at) = (Arc::clone(&self.sink), conn.clone(), hover.at);
        let (offer, serial) = (hover.offer.clone(), hover.serial);
        let accepted = Arc::clone(&hover.accepted);
        let mime = wanted(&hover.types);
        on_ui(move || {
            if let Some(drag) = entered {
                sink.on_enter(drag);
            }
            sink.on_over(at);
            let mime = mime.filter(|_| sink.accepts_drop_at(at));
            if accepted.swap(mime.is_some(), Ordering::AcqRel) != mime.is_some() {
                offer.accept(serial, mime.map(str::to_owned));
                let action = if mime.is_some() { DndAction::Copy } else { DndAction::None };
                offer.set_actions(action, action);
                let _ = conn.flush();
            }
        });
    }

    fn dropped(&mut self, conn: &Connection) {
        let Some(hover) = self.hover.take() else { return };
        let sink = Arc::clone(&self.sink);
        if !hover.accepted.load(Ordering::Acquire) {
            hover.offer.destroy();
            on_ui(move || sink.on_leave());
            return;
        }
        begin_fetch();
        let (conn, again) = (conn.clone(), Arc::clone(&sink));
        let at = hover.at;
        let started = std::thread::Builder::new()
            .name("wayland-drop-in".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let offered: Vec<&str> = hover.types.iter().map(String::as_str).collect();
                let mut read = |format: Format| {
                    let choices: &[&str] = match format {
                        Format::Uris => &[URIS],
                        Format::MozUrl => &[MOZ_URL],
                        Format::Text => &TEXTS,
                        Format::Html => &[HTML],
                        Format::Png => &[PNG],
                    };
                    let mime = preferred_target(&offered, choices)?;
                    read_offer(&conn, |fd| hover.offer.receive(mime.to_owned(), fd))
                };
                let mut drop = assemble(&mut read);
                drop.has_image = offered.contains(&PNG);
                drop.formats = hover.types.to_vec();
                if !drop.is_empty() {
                    hover.offer.finish();
                }
                hover.offer.destroy();
                let _ = conn.flush();
                deliver(sink, Some(drop).filter(|drop| !drop.is_empty()), at);
            });
        if started.is_err() {
            deliver(again, None, at);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.offers.insert(id.id(), Vec::new());
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id: Some(offer),
            } => {
                let types = state.offers.remove(&offer.id()).unwrap_or_default();
                if surface.id().as_ptr() as usize != state.surface {
                    offer.destroy();
                    return;
                }
                let drag = IncomingDrag {
                    has_image: types.iter().any(|offered| offered == PNG),
                    formats: types.clone(),
                    ..Default::default()
                };
                state.hover = Some(Hover {
                    offer,
                    serial,
                    types: Arc::new(types),
                    at: point(x, y),
                    accepted: Arc::new(AtomicBool::new(false)),
                });
                state.over(conn, Some(drag));
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if let Some(hover) = state.hover.as_mut() {
                    hover.at = point(x, y);
                    state.over(conn, None);
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(hover) = state.hover.take() {
                    hover.offer.destroy();
                    let sink = Arc::clone(&state.sink);
                    on_ui(move || sink.on_leave());
                }
            }
            wl_data_device::Event::Drop => state.dropped(conn),
            // The clipboard. winit's side of the app reads that; only let the offer go.
            wl_data_device::Event::Selection { id: Some(offer) } => {
                state.offers.remove(&offer.id());
                offer.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);
}

fn point(x: f64, y: f64) -> Point {
    Point {
        x: x.round() as i32,
        y: y.round() as i32,
    }
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if let Some(types) = state.offers.get_mut(&offer.id()) {
                types.push(mime_type);
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(has),
        } = event
        {
            let has = has.contains(wl_seat::Capability::Pointer);
            if has && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(queue, ()));
            } else if !has {
                state.pointer = None;
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = event
        {
            state.pressed.store(serial, Ordering::Release);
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

delegate_noop!(State: WlDataDeviceManager);

// ---- dragging out ----------------------------------------------------------------------------

/// The data of one drag, and the mark that it is still running.
struct Outgoing {
    content: Arc<Content>,
    active: Mutex<Option<Active>>,
}

pub(super) fn start_drag(handle: &ShelfWindowHandle, payload: DragPayload) -> Result<DragOutcome> {
    let shared = SHARED.lock().unwrap_or_else(|poison| poison.into_inner());
    let (Some(shared), Some(surface)) = (shared.as_ref(), surface_of(handle)) else {
        return Err(PlatformError::Unsupported("dragging out of this window"));
    };
    let content = Content::new(payload)?;
    let Some(active) = Active::begin() else {
        return Ok(DragOutcome::Cancelled);
    };
    // Safety: the caller's window is alive, and so is its surface.
    let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }
        .map_err(error)?;
    let surface = WlSurface::from_id(&shared.conn, surface).map_err(error)?;
    let mimes = [(URIS, Part::Uris)]
        .into_iter()
        .chain(TEXTS.map(|text| (text, Part::Text)))
        .filter(|&(_, part)| content.part(part).is_some())
        .map(|(mime, _)| mime)
        .collect::<Vec<_>>();
    if mimes.is_empty() {
        return Ok(DragOutcome::Cancelled);
    }
    let outgoing = Outgoing {
        content: Arc::new(content),
        active: Mutex::new(Some(active)),
    };
    let source = shared.manager.create_data_source(&shared.queue, outgoing);
    for mime in mimes {
        source.offer(mime.into());
    }
    source.set_actions(DndAction::Copy);
    let pressed = shared.pressed.load(Ordering::Acquire);
    shared.device.start_drag(Some(&source), &surface, None, pressed);
    shared.conn.flush().map_err(error)?;
    Ok(DragOutcome::Started)
}

impl Dispatch<WlDataSource, Outgoing> for State {
    fn event(
        _: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        outgoing: &Outgoing,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let end = || {
            outgoing
                .active
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .take();
        };
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let part = if mime_type == URIS { Part::Uris } else { Part::Text };
                let content = Arc::clone(&outgoing.content);
                // A slow reader must not hold up the queue.
                let _ = std::thread::Builder::new()
                    .name("wayland-drag-data".into())
                    .stack_size(128 * 1024)
                    .spawn(move || {
                        write_offer(File::from(fd), content.part(part).unwrap_or_default());
                    });
            }
            wl_data_source::Event::DndDropPerformed => end(),
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => {
                end();
                source.destroy();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_first_useful_type() {
        let types = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        assert_eq!(wanted(&types(&["text/plain", "text/uri-list"])), Some(URIS));
        assert_eq!(wanted(&types(&["text/html", "image/png"])), Some(PNG));
        assert_eq!(wanted(&types(&["application/x-other"])), None);
    }
}
