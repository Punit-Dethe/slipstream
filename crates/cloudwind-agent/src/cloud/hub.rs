//! The hub accelerates the durable Drive route. The socket owns no upload bookkeeping.
mod keys;
mod net;
mod network;
#[cfg(test)]
pub(super) mod tests;

use std::{
    borrow::Cow,
    collections::{BTreeSet, VecDeque},
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cloudwind_shelf_core::sqlite::{
    CloudRecord, LibraryCollection, LibraryItem, SqliteStore, LIBRARY_PAGE_LIMIT,
};
use mio::{Token, Waker};
use rand::Rng;
use serde::Deserialize;
use tungstenite::{Message, WebSocket};
use url::Url;

use self::{
    keys::Room,
    net::{blocked, Poller, Stream},
};
use super::{devices, wire};

pub(super) use keys::KeySync;
pub(super) const KEY_PREFIX: &str = keys::PREFIX;
const MAX_FRAME: usize = 262_144;
const MAX_RECORDS: usize = 180_000;
const MAX_KEYS: usize = 64;
const COALESCE: Duration = Duration::from_secs(1);
const PING: Duration = Duration::from_secs(60);
const PONG: Duration = Duration::from_secs(15);
const LOOK_DELAYS: [u64; 4] = [0, 2, 4, 8];

#[derive(Default)]
pub(super) struct LookRetries {
    started: Option<Instant>,
    step: usize,
}

impl LookRetries {
    pub fn request(&mut self, now: Instant) {
        self.started = Some(now);
        self.step = 0;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.started
            .map(|now| now + Duration::from_secs(LOOK_DELAYS[self.step]))
    }

    pub fn checked(&mut self, missing: bool) {
        self.step += 1;
        if !missing || self.step == LOOK_DELAYS.len() {
            self.started = None;
        }
    }
}

pub(crate) fn resolve_url(configured: Option<&str>) -> Option<Url> {
    let raw = configured.or(option_env!("SLIPSTREAM_HUB_URL"))?.trim();
    if raw.len() > 512 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws"
            if cfg!(test) && matches!(url.host_str()?, "localhost" | "127.0.0.1" | "[::1]") =>
        {
            "ws"
        }
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    let path = format!("{}/v1/connect", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Some(url)
}

#[derive(Default)]
struct State {
    room: Option<Arc<Room>>,
    online: BTreeSet<String>,
    connected: bool,
    connect_look: bool,
    incoming: BTreeSet<String>,
    publications: BTreeSet<String>,
    publish_at: Option<Instant>,
}

pub(super) struct Socket {
    state: Mutex<State>,
    stop: AtomicBool,
    network: Arc<AtomicU64>,
    waker: Arc<Waker>,
    changed: Box<dyn Fn() + Send + Sync>,
}

pub(super) struct Hub {
    socket: Arc<Socket>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    pub fn start(
        url: Url,
        shelf: Arc<SqliteStore>,
        collections: bool,
        changed: impl Fn() + Send + Sync + 'static,
        clock: impl Fn(i64) + Send + 'static,
    ) -> io::Result<Self> {
        let network = Arc::new(AtomicU64::new(0));
        let poller = Poller::new(network.clone(), url.scheme() == "wss")?;
        let socket = Arc::new(Socket {
            state: Mutex::default(),
            stop: AtomicBool::new(false),
            network,
            waker: Arc::new(Waker::new(poller.poll.registry(), Token(0))?),
            changed: Box::new(changed),
        });
        let shared = socket.clone();
        let thread = thread::Builder::new()
            .name("cloud-hub".into())
            .stack_size(256 * 1024)
            .spawn(move || shared.run(url, shelf, collections, poller, clock))?;
        Ok(Self {
            socket,
            thread: Some(thread),
        })
    }

    pub fn socket(&self) -> &Arc<Socket> {
        &self.socket
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.socket.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Socket {
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.wake();
    }

    pub fn reconnect(&self) {
        self.network.fetch_add(1, Relaxed);
        self.wake();
    }

    fn wake(&self) {
        let _ = self.waker.wake();
    }

    pub fn set_room(&self, room: Arc<Room>) {
        let mut state = self.state.lock().unwrap();
        if state
            .room
            .as_ref()
            .is_none_or(|old| old.address != room.address)
        {
            state.room = Some(room);
            self.wake();
        }
    }

    pub fn online(&self, device: &str) -> bool {
        if self.stop.load(Relaxed) {
            return false;
        }
        let state = self.state.lock().unwrap();
        state
            .room
            .as_ref()
            .is_some_and(|room| state.online.contains(&room.address_of(device)))
    }

    pub fn connected(&self) -> bool {
        !self.stop.load(Relaxed) && self.state.lock().unwrap().connected
    }

    pub fn take_looks(&self) -> (bool, BTreeSet<String>) {
        let mut state = self.state.lock().unwrap();
        (
            std::mem::take(&mut state.connect_look),
            std::mem::take(&mut state.incoming),
        )
    }

    pub fn published(&self, key: &str) {
        let mut state = self.state.lock().unwrap();
        if self.stop.load(Relaxed) || state.online.is_empty() {
            return;
        }
        if state.publications.len() >= MAX_KEYS {
            if !key.starts_with(KEY_PREFIX) && !key.starts_with(devices::PREFIX) {
                return;
            }
            let old = state
                .publications
                .iter()
                .find(|key| !key.starts_with(KEY_PREFIX) && !key.starts_with(devices::PREFIX))
                .cloned();
            let Some(old) = old else { return };
            state.publications.remove(&old);
        }
        state.publications.insert(key.into());
        state
            .publish_at
            .get_or_insert_with(|| Instant::now() + COALESCE);
        self.wake();
    }

    fn disconnected(&self) {
        let mut state = self.state.lock().unwrap();
        state.online.clear();
        state.publications.clear();
        state.publish_at = None;
        let changed = std::mem::take(&mut state.connected);
        drop(state);
        if changed {
            (self.changed)();
        }
    }

    fn run(
        self: &Arc<Self>,
        url: Url,
        shelf: Arc<SqliteStore>,
        collections: bool,
        mut poller: Poller,
        clock: impl Fn(i64),
    ) {
        #[cfg(windows)]
        let _notifications = (url.scheme() == "wss").then(|| network::Notifications::watch(self));
        let waker = Arc::downgrade(&self.waker);
        let (events, overflow) = shelf.subscribe_bounded_with_wake(move || {
            if let Some(waker) = waker.upgrade() {
                let _ = waker.wake();
            }
        });
        let mut tls = None;
        let mut failed = 0u32;
        let mut retry = None;
        let mut replaced = false;
        let mut previous = (0, String::new());
        while !self.stop.load(Relaxed) {
            let room = self.state.lock().unwrap().room.clone();
            let Some(room) = room else {
                poller.wait(None);
                continue;
            };
            let sequence = self.network.load(Relaxed);
            if previous.0 != sequence || previous.1 != room.address {
                failed = 0;
                retry = None;
                replaced = false;
                previous = (sequence, room.address.clone());
            }
            if replaced || retry.is_some_and(|time| Instant::now() < time) {
                poller.wait(retry.filter(|_| !replaced));
                continue;
            }
            let cancelled = || self.stop.load(Relaxed) || self.network.load(Relaxed) != sequence;
            if let Some((socket, requested)) = poller.connect(&url, &room, &mut tls, cancelled) {
                let mut connection = Connection {
                    room: &room,
                    transport: socket,
                    requested,
                    shelf: &shelf,
                    collections,
                    clock: &clock,
                    changed: &|| events.try_iter().count() != 0 || overflow.swap(false, Relaxed),
                    cancelled: &cancelled,
                };
                let end = self.connected_loop(&mut poller, &mut connection);
                replaced = end == End::Replaced;
                if self.connected() {
                    failed = 0;
                }
                self.disconnected();
                if collections {
                    let _ = shelf.hub_capture(false);
                }
            }
            retry = Some(Instant::now() + backoff(failed, rand::thread_rng().gen_range(80..=120)));
            failed = failed.saturating_add(1);
        }
        self.disconnected();
        self.state.lock().unwrap().room = None;
    }

    fn connected_loop(&self, poller: &mut Poller, connection: &mut Connection<'_>) -> End {
        let mut ping = connection.requested + PING;
        let mut pong = None;
        let mut hello = Some(connection.requested + PONG);
        let mut capture = false;
        let mut batch = None;
        let mut first = None;
        let mut sending = VecDeque::new();
        let mut write_pending = false;
        let mut greeted = None;
        while !(connection.cancelled)() {
            loop {
                match connection.transport.read() {
                    Ok(Message::Close(frame)) => {
                        return if frame.is_some_and(|frame| u16::from(frame.code) == 4001) {
                            End::Replaced
                        } else {
                            End::Failed
                        };
                    }
                    Ok(Message::Pong(payload)) if payload.as_ref() == b"slipstream" => pong = None,
                    Ok(Message::Text(text)) => {
                        if self.receive(connection, text.as_str(), hello.is_some()) {
                            hello = None;
                            greeted = Some((Instant::now(), devices::wall_ms()));
                            ping = Instant::now() + PING;
                        }
                    }
                    Ok(_) => {}
                    Err(error) if blocked(&error) => break,
                    Err(_) => return End::Failed,
                }
                if (connection.cancelled)() {
                    return End::Failed;
                }
            }
            let now = Instant::now();
            if hello.or(pong).is_some_and(|deadline| now >= deadline) {
                return End::Failed;
            }
            // The clock was set, or the computer slept: the greeting tells the difference anew.
            if greeted.is_some_and(|(at, wall)| {
                clock_moved(now.saturating_duration_since(at), wall, devices::wall_ms())
            }) {
                return End::Failed;
            }
            let (others, publish_at, switching) = {
                let state = self.state.lock().unwrap();
                (
                    !state.online.is_empty(),
                    state.publish_at,
                    state
                        .room
                        .as_ref()
                        .is_some_and(|room| room.address != connection.room.address),
                )
            };
            if connection.collections && others != capture {
                capture = others && connection.shelf.hub_capture(true).is_ok();
                if !capture {
                    let _ = connection.shelf.hub_capture(false);
                    batch = None;
                    first = None;
                }
            }
            if (connection.changed)()
                && capture
                && connection.shelf.hub_has_changes().unwrap_or(false)
            {
                let first = *first.get_or_insert(now);
                batch = Some((now + Duration::from_millis(300)).min(first + COALESCE));
            }
            if !others {
                sending.clear();
            }
            if now >= ping && pong.is_none() {
                sending.push_front(Message::Ping(b"slipstream".as_slice().into()));
                ping = now + PING;
                pong = Some(now + PONG);
            }
            if sending.is_empty() && others {
                if publish_at.is_some_and(|deadline| now >= deadline) {
                    let mut state = self.state.lock().unwrap();
                    state.publish_at = None;
                    let keys = std::mem::take(&mut state.publications);
                    if let Ok(plain) =
                        serde_json::to_vec(&serde_json::json!({"k":"look", "keys":keys}))
                    {
                        sending.extend(sealed_message(connection.room, &plain));
                    }
                }
                if batch.is_some_and(|deadline| now >= deadline) {
                    batch = None;
                    first = None;
                    let mut records = Records::new();
                    let _ = connection
                        .shelf
                        .hub_take_records(|record| records.push(record));
                    sending.extend(
                        records
                            .finish()
                            .into_iter()
                            .filter_map(|plain| sealed_message(connection.room, &plain)),
                    );
                }
            }
            while !sending.is_empty()
                || write_pending
                || connection.transport.get_ref().wants_write()
            {
                let result = if write_pending || connection.transport.get_ref().wants_write() {
                    connection.transport.flush()
                } else {
                    connection.transport.send(sending.pop_front().unwrap())
                };
                match result {
                    Ok(()) => write_pending = false,
                    Err(error) if blocked(&error) => {
                        write_pending = true;
                        break;
                    }
                    Err(_) => return End::Failed,
                }
            }
            let publish_at = self.state.lock().unwrap().publish_at;
            if switching && (publish_at.is_none() && !write_pending || hello.is_some()) {
                return End::Failed;
            }
            if poller
                .interest(connection.transport.get_mut().socket(), write_pending)
                .is_err()
            {
                return End::Failed;
            }
            let ready = (!write_pending && sending.is_empty()).then_some(());
            poller.wait(
                [
                    Some(ping),
                    hello,
                    pong,
                    ready.and(batch),
                    ready.and(publish_at),
                ]
                .into_iter()
                .flatten()
                .min(),
            );
        }
        End::Failed
    }

    fn receive(&self, connection: &Connection<'_>, text: &str, first: bool) -> bool {
        let Ok(message) = serde_json::from_str::<Frame>(text) else {
            return false;
        };
        match message {
            Frame::Hello { v: 1, now, online } if first && (1..(1_i64 << 48)).contains(&now) => {
                let half_rtt = (connection.requested.elapsed().as_millis() / 2) as i64;
                let offset = now
                    .saturating_add(half_rtt)
                    .saturating_sub(devices::wall_ms() as i64);
                (connection.clock)(if offset.unsigned_abs() >= 2_000 {
                    offset
                } else {
                    0
                });
                let mut state = self.state.lock().unwrap();
                state.online = online
                    .into_iter()
                    .take(64)
                    .filter(|id| wire::hex(id, 32))
                    .collect();
                state.online.remove(&connection.room.address);
                state.connected = true;
                state.connect_look = true;
                drop(state);
                (self.changed)();
                true
            }
            _ if first => false,
            Frame::On { id } if id != connection.room.address && wire::hex(&id, 32) => {
                let mut state = self.state.lock().unwrap();
                if state.online.len() < 64 && state.online.insert(id) {
                    drop(state);
                    (self.changed)();
                }
                false
            }
            Frame::Off { id } => {
                let mut state = self.state.lock().unwrap();
                if state.online.remove(&id) {
                    if state.online.is_empty() {
                        state.publications.clear();
                        state.publish_at = None;
                    }
                    drop(state);
                    (self.changed)();
                }
                false
            }
            Frame::Msg { from, to, b } => {
                if to.as_ref().is_some_and(|to| to != &connection.room.address) {
                    return false;
                }
                let Some(plain) = connection.room.open(&from, to.as_deref(), &b) else {
                    return false;
                };
                if plain.len() > MAX_RECORDS {
                    return false;
                }
                match serde_json::from_slice::<Payload>(&plain) {
                    Ok(Payload::Look { keys }) => {
                        let mut state = self.state.lock().unwrap();
                        for key in keys.into_iter().take(MAX_KEYS).filter(|key| valid_key(key)) {
                            if state.incoming.len() >= 4 * MAX_KEYS {
                                break;
                            }
                            state.incoming.insert(key);
                        }
                        drop(state);
                        (self.changed)();
                    }
                    Ok(Payload::Records { collections, items }) if connection.collections => {
                        let _ = apply_records(connection.shelf, collections, items);
                    }
                    _ => {}
                }
                false
            }
            _ => false,
        }
    }
}

struct Connection<'a> {
    room: &'a Room,
    transport: WebSocket<Stream>,
    requested: Instant,
    shelf: &'a SqliteStore,
    collections: bool,
    clock: &'a dyn Fn(i64),
    changed: &'a dyn Fn() -> bool,
    cancelled: &'a dyn Fn() -> bool,
}

#[derive(PartialEq)]
enum End {
    Failed,
    Replaced,
}

fn clock_moved(elapsed: Duration, from: u64, to: u64) -> bool {
    to.abs_diff(from.saturating_add(elapsed.as_millis() as u64)) >= 2_000
}

fn backoff(failures: u32, percent: u64) -> Duration {
    Duration::from_millis((1 << failures.min(9)).min(300) * percent * 10)
}

fn valid_key(key: &str) -> bool {
    key.len() <= 160
        && key.starts_with("slipstream/v1/")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.'))
}

fn sealed_message(room: &Room, plain: &[u8]) -> Option<Message> {
    let b = room.seal(plain)?;
    Some(Message::Text(
        serde_json::json!({"t":"msg","b":b}).to_string().into(),
    ))
}

fn apply_records(
    shelf: &SqliteStore,
    collections: Vec<Box<LibraryCollection>>,
    items: Vec<Box<LibraryItem>>,
) -> anyhow::Result<()> {
    let mut batch = super::Batch::new(shelf, false);
    for record in collections
        .into_iter()
        .map(CloudRecord::Collection)
        .chain(items.into_iter().map(CloudRecord::Item))
    {
        batch.push(record)?;
    }
    batch.flush()?;
    shelf.wake_peer_feed();
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Frame<'a> {
    Hello {
        v: u32,
        now: i64,
        online: Vec<String>,
    },
    On {
        id: String,
    },
    Off {
        id: String,
    },
    Msg {
        from: String,
        to: Option<String>,
        #[serde(borrow)]
        b: Cow<'a, str>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
enum Payload {
    Look {
        keys: Vec<String>,
    },
    Records {
        collections: Vec<Box<LibraryCollection>>,
        items: Vec<Box<LibraryItem>>,
    },
    #[serde(other)]
    Unknown,
}

const RECORDS_START: &[u8] = br#"{"k":"records","collections":["#;
const RECORDS_ITEMS: &[u8] = br#"],"items":["#;
const RECORDS_END: &[u8] = b"]}";

struct Records {
    messages: Vec<Vec<u8>>,
    buffer: Vec<u8>,
    items: bool,
    comma: bool,
    count: usize,
}

impl Records {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            buffer: RECORDS_START.to_vec(),
            items: false,
            comma: false,
            count: 0,
        }
    }

    fn push(&mut self, record: CloudRecord) -> bool {
        let mut encoded = Limited(Vec::new());
        let (result, is_item) = match record {
            CloudRecord::Collection(record) => {
                (serde_json::to_writer(&mut encoded, &record), false)
            }
            CloudRecord::Item(record) => (serde_json::to_writer(&mut encoded, &record), true),
        };
        if result.is_err() {
            return true;
        }
        if self.count == LIBRARY_PAGE_LIMIT
            || self.buffer.len()
                + encoded.0.len()
                + usize::from(self.comma)
                + RECORDS_END.len()
                + if !self.items { RECORDS_ITEMS.len() } else { 0 }
                > MAX_RECORDS
        {
            self.flush();
            if self.messages.len() == 4 {
                return false;
            }
        }
        if is_item && !self.items {
            self.buffer.extend_from_slice(RECORDS_ITEMS);
            self.items = true;
            self.comma = false;
        }
        if self.comma {
            self.buffer.push(b',');
        }
        self.buffer.extend_from_slice(&encoded.0);
        self.comma = true;
        self.count += 1;
        true
    }

    fn flush(&mut self) {
        if !self.comma {
            return;
        }
        if !self.items {
            self.buffer.extend_from_slice(RECORDS_ITEMS);
        }
        self.buffer.extend_from_slice(RECORDS_END);
        self.messages
            .push(std::mem::replace(&mut self.buffer, RECORDS_START.to_vec()));
        self.items = false;
        self.comma = false;
        self.count = 0;
    }

    fn finish(mut self) -> Vec<Vec<u8>> {
        self.flush();
        self.messages
    }
}

struct Limited(Vec<u8>);

impl Write for Limited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len()
            > MAX_RECORDS - RECORDS_START.len() - RECORDS_ITEMS.len() - RECORDS_END.len()
        {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
