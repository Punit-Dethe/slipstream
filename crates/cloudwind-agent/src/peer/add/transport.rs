use std::{
    io,
    net::SocketAddr,
    sync::{atomic::AtomicU64, Arc, Mutex},
    time::{Duration, Instant},
};

use mio::Waker;
use serde_json::json;
use tungstenite::{Message, WebSocket};
use url::Url;

use super::wire::{Clear, Frame};
use crate::{
    cloud::hub::{
        net::{blocked, Poller, Stream},
        Frame as HubFrame,
    },
    peer::{
        client::{read_json, Client, Stop},
        PeerBody,
    },
};

pub(super) const STEP: Duration = Duration::from_secs(3);
const RESEND: Duration = Duration::from_millis(500);
const MAX_CANDIDATES: usize = 8;

pub(super) enum Reply {
    Frame(Frame),
    Closed,
    Gone,
    Timeout,
}

pub(super) enum Transport {
    Hub(Box<Meeting>),
    Lan(Client),
}

impl Transport {
    pub fn lan(address: SocketAddr, stop: Arc<Stop>) -> Option<Self> {
        Client::connect(address, None, stop).ok().map(Self::Lan)
    }

    pub fn find(&mut self, frame: &Frame, matches: impl Fn(&Frame) -> bool) -> Vec<String> {
        let mut candidates = Vec::new();
        match self {
            Self::Hub(meeting) => {
                let end = Instant::now() + STEP;
                while Instant::now() < end && candidates.is_empty() {
                    let until = end.min(Instant::now() + RESEND);
                    if meeting.send(frame, until).is_err() {
                        break;
                    }
                    while let Ok(Some(event)) = meeting.receive_event(until) {
                        if let Event::Msg(reply) = event {
                            if matches(&reply) && !candidates.contains(&reply.from) {
                                candidates.push(reply.from);
                                if candidates.len() == MAX_CANDIDATES {
                                    return candidates;
                                }
                            }
                        }
                    }
                }
            }
            Self::Lan(_) => {
                if let Reply::Frame(reply) = self.request(frame, matches) {
                    candidates.push(reply.from);
                }
            }
        }
        candidates
    }

    pub fn request(&mut self, frame: &Frame, matches: impl Fn(&Frame) -> bool) -> Reply {
        match self {
            Self::Hub(meeting) => {
                let end = Instant::now() + STEP;
                while Instant::now() < end {
                    let until = end.min(Instant::now() + RESEND);
                    if meeting.send(frame, until).is_err() {
                        return Reply::Timeout;
                    }
                    loop {
                        match meeting.receive_event(until) {
                            Ok(Some(Event::Msg(reply))) => {
                                if frame.to.as_deref() == Some(reply.from.as_str())
                                    && matches!(reply.read::<Clear>(0, None), Some(Clear::Closed))
                                {
                                    return Reply::Closed;
                                }
                                if matches(&reply) {
                                    return Reply::Frame(reply);
                                }
                            }
                            Ok(Some(Event::Off(id))) => {
                                if frame.to.as_deref() == Some(id.as_str()) {
                                    return Reply::Gone;
                                }
                            }
                            Ok(None) => break,
                            Err(_) => return Reply::Timeout,
                        }
                    }
                }
                Reply::Timeout
            }
            Self::Lan(client) => {
                let Some(body) = serde_json::to_vec(frame).ok().map(zeroize::Zeroizing::new) else {
                    return Reply::Timeout;
                };
                for _ in 0..2 {
                    if let Ok(reply) =
                        client.request("POST", "add", &[], None, PeerBody::Json(&body), STEP)
                    {
                        if reply.status == 410 {
                            return Reply::Closed;
                        }
                        if reply.status >= 500 {
                            continue;
                        }
                        if reply.status != 200 {
                            return Reply::Timeout;
                        }
                        let Ok(answer) = read_json::<Frame>(reply) else {
                            return Reply::Timeout;
                        };
                        if matches!(answer.read::<Clear>(0, None), Some(Clear::Closed)) {
                            return Reply::Closed;
                        }
                        if matches(&answer) {
                            return Reply::Frame(answer);
                        }
                        return Reply::Timeout;
                    }
                }
                Reply::Timeout
            }
        }
    }
}

pub(super) enum Event {
    Msg(Frame),
    Off(String),
}

pub(super) struct Meeting {
    poller: Poller,
    socket: WebSocket<Stream>,
}

impl Meeting {
    pub fn open(
        url: &Url,
        secret: &str,
        address: &str,
        cancelled: impl Fn() -> bool,
        waker_slot: Option<(&Mutex<Option<(u64, Arc<Waker>)>>, u64)>,
    ) -> Option<Self> {
        let mut poller = Poller::new(Arc::new(AtomicU64::new(0)), false).ok()?;
        if let Some((slot, epoch)) = waker_slot {
            if let Ok(waker) = poller.waker() {
                *slot.lock().unwrap() = Some((epoch, waker));
            }
        }
        let (socket, _) = poller.connect(url, secret, address, &mut None, cancelled, STEP)?;
        let mut meeting = Self { poller, socket };
        let limit = Instant::now() + STEP;
        loop {
            match meeting.frame(limit).ok()? {
                Some(Message::Text(text))
                    if matches!(
                        serde_json::from_str::<HubFrame<'_>>(&text),
                        Ok(HubFrame::Hello { v: 1, .. })
                    ) =>
                {
                    return Some(meeting);
                }
                Some(_) => {}
                None => return None,
            }
        }
    }

    fn frame(&mut self, deadline: Instant) -> io::Result<Option<Message>> {
        loop {
            match self.socket.read() {
                Ok(Message::Close(_)) => return Err(io::ErrorKind::ConnectionAborted.into()),
                Ok(message) => return Ok(Some(message)),
                Err(error) if blocked(&error) => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    self.flush(deadline)?;
                    if self.poller.wait(Some(deadline)) {
                        return Ok(None);
                    }
                }
                Err(_) => return Err(io::ErrorKind::ConnectionAborted.into()),
            }
        }
    }

    pub fn receive(&mut self, deadline: Instant) -> io::Result<Option<Frame>> {
        while let Some(event) = self.receive_event(deadline)? {
            if let Event::Msg(frame) = event {
                return Ok(Some(frame));
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }

    pub fn receive_event(&mut self, deadline: Instant) -> io::Result<Option<Event>> {
        while let Some(message) = self.frame(deadline)? {
            if let Message::Text(text) = message {
                match serde_json::from_str::<HubFrame<'_>>(&text) {
                    Ok(HubFrame::Msg { from, to, b }) => {
                        return Ok(Some(Event::Msg(Frame {
                            from,
                            to,
                            b: zeroize::Zeroizing::new(b.into_owned()),
                        })));
                    }
                    Ok(HubFrame::Off { id }) => return Ok(Some(Event::Off(id))),
                    _ => {}
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }

    pub fn send(&mut self, outbound: &Frame, deadline: Instant) -> io::Result<()> {
        let mut frame = json!({ "t": "msg", "b": outbound.b.as_str() });
        if let Some(to) = &outbound.to {
            frame["to"] = to.as_str().into();
        }
        self.write(Message::Text(frame.to_string().into()), deadline)
    }

    pub fn ping(&mut self, deadline: Instant) -> io::Result<()> {
        self.write(Message::Ping(b"slipstream".as_slice().into()), deadline)
    }

    fn write(&mut self, message: Message, deadline: Instant) -> io::Result<()> {
        match self.socket.send(message) {
            Ok(()) => Ok(()),
            Err(error) if blocked(&error) => self.flush(deadline),
            Err(_) => Err(io::ErrorKind::ConnectionAborted.into()),
        }
    }

    fn flush(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            match self.socket.flush() {
                Ok(()) => return self.poller.interest(self.socket.get_mut().socket(), false),
                Err(error) if blocked(&error) => {
                    if Instant::now() >= deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    self.poller.interest(self.socket.get_mut().socket(), true)?;
                    self.poller.wait(Some(deadline));
                }
                Err(_) => return Err(io::ErrorKind::ConnectionAborted.into()),
            }
        }
    }
}
