use std::{
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicI64, AtomicU8, AtomicUsize},
};

use serde_json::{json, Value};
use tungstenite::{
    handshake::server::{Request, Response},
    protocol::{frame::coding::CloseCode, CloseFrame},
};

use super::*;

#[test]
fn setting_the_clock_or_sleeping_asks_for_the_time_again() {
    let minute = Duration::from_secs(60);
    assert!(!clock_moved(minute, 1_000_000, 1_061_999));
    assert!(!clock_moved(minute, 1_000_000, 1_058_001));
    assert!(clock_moved(minute, 1_000_000, 1_072_000));
    assert!(clock_moved(minute, 1_000_000, 900_000));
    assert!(clock_moved(minute, 1_000_000, 9_000_000));
}

struct Client {
    room: String,
    address: String,
    ws: WebSocket<TcpStream>,
}

#[derive(Default)]
struct FakeNetwork {
    count: AtomicUsize,
    connects: AtomicUsize,
    cut: AtomicU8,
    mode: AtomicU8,
    stop: AtomicBool,
    now: AtomicI64,
    forwarded: Mutex<Vec<String>>,
}

pub(in crate::cloud) struct FakeHub {
    network: Arc<FakeNetwork>,
    thread: Option<JoinHandle<()>>,
    pub url: Url,
}

impl FakeHub {
    pub fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = resolve_url(Some(&format!("ws://{}", listener.local_addr().unwrap()))).unwrap();
        let network = Arc::new(FakeNetwork::default());
        let server = network.clone();
        let thread = thread::spawn(move || serve(listener, server));
        Self {
            network,
            thread: Some(thread),
            url,
        }
    }

    pub fn count(&self) -> usize {
        self.network.count.load(Relaxed)
    }

    pub fn connects(&self) -> usize {
        self.network.connects.load(Relaxed)
    }

    pub fn disconnect(&self, replaced: bool) {
        self.network
            .cut
            .store(if replaced { 2 } else { 1 }, Relaxed);
    }

    pub fn delivery(&self, loss: bool) {
        self.network.mode.store(if loss { 1 } else { 2 }, Relaxed);
    }

    pub fn frames(&self) -> Vec<String> {
        self.network.forwarded.lock().unwrap().clone()
    }
}

impl Drop for FakeHub {
    fn drop(&mut self) {
        self.network.stop.store(true, Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn send(client: &mut Client, message: &Value) {
    let _ = client.ws.send(Message::Text(message.to_string().into()));
}

fn serve(listener: TcpListener, network: Arc<FakeNetwork>) {
    let mut clients = Vec::<Client>::new();
    let mut held = None;
    while !network.stop.load(Relaxed) {
        if let Ok((tcp, _)) = listener.accept() {
            // Windows hands down the mode of the listener, and the request can come a moment later.
            tcp.set_nonblocking(false).unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut room = String::new();
            let mut address = String::new();
            if let Ok(ws) = tungstenite::accept_hdr(tcp, |req: &Request, res: Response| {
                assert_eq!(req.uri().path(), "/v1/connect");
                room = req.headers()["authorization"]
                    .to_str()
                    .unwrap()
                    .strip_prefix("Bearer ")
                    .unwrap()
                    .into();
                address = req.headers()["x-slipstream-address"]
                    .to_str()
                    .unwrap()
                    .into();
                assert_eq!(room.len(), 43);
                assert!(wire::hex(&address, 32));
                Ok(res)
            }) {
                let mut client = Client { room, address, ws };
                client.ws.get_ref().set_nonblocking(true).unwrap();
                let online: Vec<_> = clients
                    .iter()
                    .filter(|old| old.room == client.room)
                    .map(|old| old.address.clone())
                    .collect();
                let clock = network.now.load(Relaxed);
                send(
                    &mut client,
                    &json!({
                        "t":"hello", "v":1, "online":online,
                        "now": if clock == 0 { devices::wall_ms() as i64 } else { clock },
                    }),
                );
                for old in clients.iter_mut().filter(|old| old.room == client.room) {
                    send(old, &json!({"t":"on", "id":client.address}));
                }
                clients.push(client);
                network.connects.fetch_add(1, Relaxed);
            }
        }
        let cut = network.cut.swap(0, Relaxed);
        if cut != 0 {
            if cut == 2 {
                for client in &mut clients {
                    let _ = client.ws.close(Some(CloseFrame {
                        code: CloseCode::Library(4001),
                        reason: "".into(),
                    }));
                }
            }
            clients.clear();
            held = None;
        }
        let mut dropped = Vec::new();
        let mut messages = Vec::new();
        for (index, client) in clients.iter_mut().enumerate() {
            loop {
                match client.ws.read() {
                    Ok(Message::Text(text)) => {
                        let wire: Value = serde_json::from_str(text.as_str()).unwrap();
                        network.forwarded.lock().unwrap().push(text.to_string());
                        let mut frame = json!({"t":"msg", "from":client.address, "b":wire["b"]});
                        if let Some(to) = wire.get("to") {
                            frame["to"] = to.clone();
                        }
                        let outgoing = (client.room.clone(), client.address.clone(), frame);
                        match network.mode.load(Relaxed) {
                            1 => {}
                            2 => {
                                if let Some(previous) = held.take() {
                                    messages.push(outgoing.clone());
                                    messages.push(previous);
                                    messages.push(outgoing);
                                } else {
                                    held = Some(outgoing);
                                }
                            }
                            _ => messages.push(outgoing),
                        }
                    }
                    Ok(Message::Close(_)) => {
                        dropped.push(index);
                        break;
                    }
                    Ok(_) => {}
                    Err(error) if blocked(&error) => break,
                    Err(_) => {
                        dropped.push(index);
                        break;
                    }
                }
            }
        }
        for index in dropped.into_iter().rev() {
            let client = clients.remove(index);
            for other in clients.iter_mut().filter(|other| other.room == client.room) {
                send(other, &json!({"t":"off", "id":client.address}));
            }
        }
        for (room, address, message) in messages {
            for client in clients.iter_mut().filter(|client| {
                client.room == room
                    && client.address != address
                    && message["to"].as_str().is_none_or(|to| to == client.address)
            }) {
                send(client, &message);
            }
        }
        network.count.store(clients.len(), Relaxed);
        thread::sleep(Duration::from_millis(2));
    }
}

/// A connection made with a known key, whoever holds it.
pub(in crate::cloud) struct Holder {
    room: Room,
    ws: WebSocket<TcpStream>,
}

impl Holder {
    pub fn connect(url: &Url, key: &[u8; 32], device: &str) -> Self {
        use tungstenite::client::IntoClientRequest;
        let room = Room::new(key, device);
        let mut request = url.as_str().into_client_request().unwrap();
        for (name, value) in [
            ("authorization", format!("Bearer {}", room.secret.as_str())),
            ("x-slipstream-address", room.address.clone()),
        ] {
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        let tcp = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
        let (ws, _) = tungstenite::client(request, tcp).unwrap();
        Self { room, ws }
    }

    pub fn send(&mut self, plain: &[u8], to: Option<&str>) {
        let to = to.map(|device| self.room.address_of(device));
        let message = sealed_message(&self.room, plain, to.as_deref()).unwrap();
        self.ws.send(message).unwrap();
    }

    pub fn send_records(&mut self, shelf: &SqliteStore, to: &str) {
        let mut records = Records::new();
        shelf
            .hub_take_records(|record| records.push(record))
            .unwrap();
        for plain in records.finish() {
            self.send(&plain, Some(to));
        }
    }

    /// The kinds of the messages that a device sent in this room.
    pub fn kinds(&self, server: &FakeHub, from: &str) -> Vec<String> {
        let from = self.room.address_of(from);
        server
            .frames()
            .iter()
            .filter_map(|frame| {
                let frame: Value = serde_json::from_str(frame).unwrap();
                let plain = self
                    .room
                    .open(&from, frame["to"].as_str(), frame["b"].as_str()?)?;
                let note: Value = serde_json::from_slice(&plain).unwrap();
                Some(note["k"].as_str()?.to_owned())
            })
            .collect()
    }
}

pub(in crate::cloud) fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "hub did not reach the expected state"
        );
        thread::sleep(Duration::from_millis(3));
    }
}

/// Exercise the production wire and capture code in the randomized test without sleeping
/// for a debounce on each simulated delivery.
pub(in crate::cloud) fn deliver_records(from: &SqliteStore, to: &SqliteStore, duplicate: bool) {
    let key = [3; 32];
    let sender = Room::new(&key, "sender");
    let receiver = Room::new(&key, "receiver");
    let mut records = Records::new();
    from.hub_take_records(|record| records.push(record))
        .unwrap();
    for message in records.finish().into_iter().rev() {
        let sealed = sender.seal(&message, None).unwrap();
        let plain = receiver.open(&sender.address, None, &sealed).unwrap();
        for _ in 0..=usize::from(duplicate) {
            let Payload::Records { collections, items } = serde_json::from_slice(&plain).unwrap()
            else {
                panic!("expected records");
            };
            apply_records(to, collections, items).unwrap();
        }
    }
}

#[test]
fn jitter_and_cap() {
    for (attempt, ms) in [
        1000, 2000, 4000, 8000, 16000, 32000, 64000, 128000, 256000, 300000, 300000,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(backoff(attempt as u32, 100).as_millis(), ms);
        assert_eq!(backoff(attempt as u32, 80).as_millis(), ms * 8 / 10);
        assert_eq!(backoff(attempt as u32, 120).as_millis(), ms * 12 / 10);
    }
}

#[test]
fn look_retries_stop_when_all_keys_arrive_and_extend_on_new_hints() {
    let now = Instant::now();
    let later = now + Duration::from_secs(3);
    let mut looks = LookRetries::default();
    assert_eq!(looks.deadline(), None);
    looks.request(now);
    assert_eq!(looks.deadline(), Some(now));
    looks.checked(true);
    assert_eq!(looks.deadline(), Some(now + Duration::from_secs(2)));
    looks.request(later);
    for delay in [0, 2, 4, 8] {
        assert_eq!(looks.deadline(), Some(later + Duration::from_secs(delay)));
        looks.checked(true);
    }
    assert_eq!(looks.deadline(), None);
    looks.request(later);
    looks.checked(false);
    assert_eq!(looks.deadline(), None);
}

#[test]
fn record_batches_are_bounded_and_ordered() {
    let mut batch = Records::new();
    assert!(
        batch.push(CloudRecord::Collection(Box::new(LibraryCollection {
            uid: "collection".into(),
            ..Default::default()
        })))
    );
    for _ in 0..5 {
        let keep = batch.push(CloudRecord::Item(Box::new(LibraryItem {
            uid: "x".repeat(140_000),
            ..Default::default()
        })));
        if !keep {
            break;
        }
    }
    let messages = batch.finish();
    assert_eq!(messages.len(), 4);
    for (index, message) in messages.iter().enumerate() {
        assert!(message.len() <= MAX_RECORDS);
        let Payload::Records { collections, items } = serde_json::from_slice(message).unwrap()
        else {
            panic!("expected a record batch");
        };
        assert_eq!(collections.len(), usize::from(index == 0));
        assert_eq!(items.len(), 1);
    }
}

#[test]
fn paired_only_hub_keeps_member_frames_and_waits_for_them_before_room_switch() {
    let mut sending = VecDeque::from([
        Outgoing::Frame(Message::Text("members".into())),
        Outgoing::Cloud {
            plain: Arc::from(*b"cloud"),
            records: true,
            to: Some("0".repeat(32)),
        },
    ]);
    prune_outgoing(&mut sending, true, false);
    assert_eq!(sending.len(), 1);
    assert!(matches!(sending.front(), Some(Outgoing::Frame(_))));

    prune_outgoing(&mut sending, false, false);
    assert!(sending.is_empty());

    assert!(!ready_to_switch(
        false, true, false, true, false, true, false
    ));
    assert!(!ready_to_switch(
        false, true, false, true, true, false, false
    ));
    assert!(ready_to_switch(false, true, false, true, true, true, false));
    assert!(ready_to_switch(
        false, false, false, false, false, true, false
    ));
    assert!(ready_to_switch(true, true, true, false, false, false, true));
}
