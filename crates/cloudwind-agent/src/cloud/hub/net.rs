use std::{
    io::{self, Read, Write},
    net::ToSocketAddrs,
    sync::{atomic::AtomicU64, Arc},
    time::{Duration, Instant},
};

use mio::{net::TcpStream, Events, Interest, Poll, Token, Waker};
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;
use tungstenite::{
    client::{client_with_config, IntoClientRequest},
    handshake::HandshakeError,
    protocol::WebSocketConfig,
    Error, WebSocket,
};
use url::Url;

use super::MAX_FRAME;

const WAKE: Token = Token(0);
const SOCKET: Token = Token(1);
pub(crate) const TIMEOUT: Duration = Duration::from_secs(12);

/// Run `job`, but stop waiting for it at the deadline. On a network without internet a name lookup
/// alone takes 20 seconds or more, and nothing can interrupt it.
fn within<T: Send + 'static>(
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    job: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = flume::bounded(1);
    std::thread::Builder::new()
        .name("hub-lookup".into())
        .stack_size(256 * 1024)
        .spawn(move || drop(sender.send(job())))
        .ok()?;
    loop {
        let until = deadline.min(Instant::now() + Duration::from_millis(250));
        match receiver.recv_deadline(until) {
            Ok(value) => return Some(value),
            Err(flume::RecvTimeoutError::Timeout) if Instant::now() < deadline && !cancelled() => {}
            Err(_) => return None,
        }
    }
}

pub(crate) struct Poller {
    pub poll: Poll,
    events: Events,
    #[cfg(unix)]
    network: Option<super::network::Notifications>,
}

impl Poller {
    pub fn new(network: Arc<AtomicU64>, watch: bool) -> io::Result<Self> {
        let poll = Poll::new()?;
        #[cfg(unix)]
        let network = watch
            .then(|| super::network::Notifications::watch(poll.registry(), network).ok())
            .flatten();
        #[cfg(not(unix))]
        let _ = (network, watch);
        Ok(Self {
            poll,
            events: Events::with_capacity(8),
            #[cfg(unix)]
            network,
        })
    }

    pub fn waker(&self) -> io::Result<Arc<Waker>> {
        Waker::new(self.poll.registry(), WAKE).map(Arc::new)
    }

    pub fn wait(&mut self, until: Option<Instant>) -> bool {
        let timeout = until.map(|until| until.saturating_duration_since(Instant::now()));
        let _ = self.poll.poll(&mut self.events, timeout);
        #[cfg(unix)]
        if let Some(network) = &mut self.network {
            if self
                .events
                .iter()
                .any(|event| event.token() == super::network::TOKEN)
            {
                network.changed();
            }
        }
        self.events.iter().any(|event| event.token() == WAKE)
    }

    pub fn connect(
        &mut self,
        url: &Url,
        secret: &str,
        address: &str,
        tls: &mut Option<Arc<ClientConfig>>,
        cancelled: impl Fn() -> bool,
        timeout: Duration,
    ) -> Option<(WebSocket<Stream>, Instant)> {
        let deadline = Instant::now() + timeout;
        let host = url.host_str()?.trim_matches(['[', ']']);
        let port = url
            .port()
            .unwrap_or(if url.scheme() == "wss" { 443 } else { 80 });
        let mut stream = None;
        // An address of a kind the network only pretends to carry must not use up all the time.
        let name = (host.to_owned(), port);
        let mut addresses: Vec<_> = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => vec![(ip, port).into()],
            Err(_) => within(deadline, &cancelled, move || {
                name.to_socket_addrs().map(Iterator::collect).ok()
            })??,
        };
        addresses.sort_by_key(|address| address.is_ipv6());
        for (index, address) in addresses.into_iter().enumerate() {
            let until = deadline.min(Instant::now() + TIMEOUT / 3);
            if cancelled() || Instant::now() >= deadline {
                return None;
            }
            let Ok(mut tcp) = TcpStream::connect(address) else {
                continue;
            };
            let token = Token(SOCKET.0 + 2 + index);
            self.poll
                .registry()
                .register(&mut tcp, token, Interest::READABLE | Interest::WRITABLE)
                .ok()?;
            loop {
                self.wait(Some(until));
                if cancelled() || Instant::now() >= until || tcp.take_error().ok()?.is_some() {
                    break;
                }
                // Windows names the other end before it has answered, so that alone means nothing.
                let answered = |event: &mio::event::Event| {
                    event.token() == token && event.is_writable() && !event.is_error()
                };
                if self.events.iter().any(answered) && tcp.peer_addr().is_ok() {
                    stream = Some(tcp);
                    break;
                }
            }
            if stream.is_some() {
                break;
            }
        }
        let tcp = stream?;
        let mut stream = if url.scheme() == "wss" {
            let config = if let Some(config) = tls {
                config.clone()
            } else {
                let config = Arc::new(
                    ClientConfig::builder_with_provider(Arc::new(
                        rustls::crypto::ring::default_provider(),
                    ))
                    .with_safe_default_protocol_versions()
                    .ok()?
                    .with_platform_verifier()
                    .ok()?
                    .with_no_client_auth(),
                );
                *tls = Some(config.clone());
                config
            };
            let mut tls = StreamOwned::new(
                ClientConnection::new(config, host.to_owned().try_into().ok()?).ok()?,
                tcp,
            );
            while tls.conn.is_handshaking() || tls.conn.wants_write() {
                if cancelled() || Instant::now() >= deadline {
                    return None;
                }
                match tls.conn.complete_io(&mut tls.sock) {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        let writable = tls.conn.wants_write();
                        self.interest(&mut tls.sock, writable).ok()?;
                        self.wait(Some(deadline));
                    }
                    Err(_) => return None,
                }
            }
            Stream::Tls(Box::new(tls))
        } else {
            Stream::Plain(tcp)
        };

        // The socket is already registered. Retain write readiness for the request.
        self.interest(stream.socket(), true).ok()?;
        let mut request = url.as_str().into_client_request().ok()?;
        let mut bearer = format!("Bearer {secret}");
        let mut header = bearer.parse::<tungstenite::http::HeaderValue>().ok()?;
        zeroize::Zeroize::zeroize(&mut bearer);
        header.set_sensitive(true);
        request.headers_mut().insert("Authorization", header);
        request
            .headers_mut()
            .insert("X-Slipstream-Address", address.parse().ok()?);
        let config = WebSocketConfig::default()
            .read_buffer_size(4096)
            .write_buffer_size(0)
            .max_write_buffer_size(2 * MAX_FRAME)
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME));
        let requested = Instant::now();
        let mut result = client_with_config(request, stream, Some(config));
        loop {
            match result {
                Ok((socket, _)) => return Some((socket, requested)),
                Err(HandshakeError::Interrupted(pending)) => {
                    if cancelled() || Instant::now() >= deadline {
                        return None;
                    }
                    self.wait(Some(deadline));
                    result = pending.handshake();
                }
                Err(HandshakeError::Failure(_)) => return None,
            }
        }
    }

    pub fn interest(&self, tcp: &mut TcpStream, writable: bool) -> io::Result<()> {
        let interest = if writable {
            Interest::READABLE | Interest::WRITABLE
        } else {
            Interest::READABLE
        };
        self.poll.registry().reregister(tcp, SOCKET, interest)
    }
}

pub(crate) fn blocked(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == io::ErrorKind::WouldBlock)
}

pub(crate) enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Stream {
    pub fn socket(&mut self) -> &mut TcpStream {
        match self {
            Self::Plain(tcp) => tcp,
            Self::Tls(tls) => &mut tls.sock,
        }
    }

    pub fn wants_write(&self) -> bool {
        matches!(self, Self::Tls(tls) if tls.conn.wants_write())
    }
}

impl Read for Stream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(bytes),
            Self::Tls(tls) => tls.read(bytes),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(bytes),
            Self::Tls(tls) => tls.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.flush(),
            Self::Tls(tls) => tls.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_lookup_without_an_answer_does_not_outlast_the_deadline() {
        let start = Instant::now();
        let slow = || std::thread::sleep(Duration::from_secs(5));
        assert!(within(start + Duration::from_millis(300), || false, slow).is_none());
        assert!(within(start + Duration::from_secs(5), || true, slow).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(within(start + Duration::from_secs(5), || false, || 7), Some(7));
    }
}
