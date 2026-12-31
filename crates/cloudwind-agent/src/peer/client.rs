use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::SocketAddr,
    sync::{Arc, Condvar, Mutex, Weak},
    time::{Duration, Instant},
};

use mio::{net::TcpStream, Events, Interest, Poll, Token, Waker};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    StreamOwned,
};
use zeroize::Zeroizing;

use super::{
    members::{session_input, Members, MAX_LIST_BODY},
    sessions::{Challenge, ChallengeRequest, Lease, Login, LEASE},
    store::hash,
    PeerBody, PeerError, PeerResponse,
};

const MAX_HEAD: u64 = 16 * 1024;
const POOL_IDLE: Duration = Duration::from_secs(15);
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug)]
struct Pin {
    id: Option<String>,
    /// Devices that are known to be somebody else, see [`Client::connect_among`].
    others: Vec<String>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if let Some(id) = &self.id {
            let presented = hash(cert.as_ref());
            if self.others.contains(&presented) {
                return Err(TlsError::InvalidCertificate(
                    rustls::CertificateError::NotValidForName,
                ));
            }
            if *id != presented {
                return Err(TlsError::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(msg, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(msg, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[derive(Default)]
struct StopState {
    stopped: bool,
    wakers: Vec<Weak<Waker>>,
    children: Vec<Weak<Stop>>,
}

#[derive(Default)]
pub(super) struct Stop {
    inner: Mutex<StopState>,
    cv: Condvar,
}

impl Stop {
    pub fn child(&self) -> Arc<Self> {
        let child = Arc::new(Self::default());
        let mut state = self.inner.lock().unwrap();
        if state.stopped {
            child.stop();
        } else {
            state.children.retain(|child| child.strong_count() > 0);
            state.children.push(Arc::downgrade(&child));
        }
        child
    }

    fn track(&self, waker: &Arc<Waker>) -> io::Result<()> {
        let mut state = self.inner.lock().unwrap();
        if state.stopped {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        state.wakers.retain(|waker| waker.strong_count() > 0);
        state.wakers.push(Arc::downgrade(waker));
        Ok(())
    }

    pub fn stop(&self) {
        let mut state = self.inner.lock().unwrap();
        state.stopped = true;
        for waker in state.wakers.drain(..).filter_map(|waker| waker.upgrade()) {
            let _ = waker.wake();
        }
        for child in state.children.drain(..).filter_map(|child| child.upgrade()) {
            child.stop();
        }
        self.cv.notify_all();
    }

    pub fn stopped(&self) -> bool {
        self.inner.lock().unwrap().stopped
    }

    pub fn wait(&self, timeout: Duration) -> bool {
        let state = self.inner.lock().unwrap();
        self.cv
            .wait_timeout_while(state, timeout, |state| !state.stopped)
            .unwrap()
            .0
            .stopped
    }

    fn error(&self, error: io::Error) -> PeerError {
        if self.stopped() {
            PeerError::Stopped
        } else if matches!(
            error
                .get_ref()
                .and_then(|err| err.downcast_ref::<TlsError>()),
            Some(TlsError::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure
            ))
        ) {
            PeerError::NeedsPairing
        } else {
            PeerError::Offline(error)
        }
    }
}

const SOCKET: Token = Token(0);
const CANCEL: Token = Token(1);

// Windows does not reliably interrupt a blocking read with shutdown from another thread.
// Poll the nonblocking socket with a cancellation wakeup, without periodic timeout checks.
struct SocketIo {
    socket: TcpStream,
    poll: Poll,
    events: Events,
    stop: Arc<Stop>,
    _waker: Arc<Waker>,
    idle: Duration,
    handshake_deadline: Option<Instant>,
}

impl SocketIo {
    fn connect(address: SocketAddr, stop: Arc<Stop>, deadline: Instant) -> io::Result<Self> {
        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), CANCEL)?);
        stop.track(&waker)?;
        let mut socket = TcpStream::connect(address)?;
        poll.registry()
            .register(&mut socket, SOCKET, Interest::READABLE | Interest::WRITABLE)?;
        let mut io = Self {
            socket,
            poll,
            events: Events::with_capacity(2),
            stop,
            _waker: waker,
            idle: CONNECT_TIMEOUT,
            handshake_deadline: Some(deadline),
        };
        loop {
            io.ready(deadline)?;
            if let Some(error) = io.socket.take_error()? {
                return Err(error);
            }
            match io.socket.peer_addr() {
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::NotConnected => (),
                #[cfg(unix)]
                Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => (),
                Err(error) => return Err(error),
            }
        }
        io.socket.set_nodelay(true)?;
        Ok(io)
    }

    fn ready(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            if self.stop.stopped() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.poll.poll(&mut self.events, Some(left)) {
                Ok(()) if self.events.iter().any(|event| event.token() == SOCKET) => return Ok(()),
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                Err(error) => return Err(error),
            }
        }
    }

    fn io<T>(
        &mut self,
        mut operation: impl FnMut(&mut TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        let deadline = self
            .handshake_deadline
            .unwrap_or_else(|| Instant::now() + self.idle);
        loop {
            if self.stop.stopped() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            match operation(&mut self.socket) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.ready(deadline)?,
                result => return result,
            }
        }
    }
}

impl Read for SocketIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.io(|socket| socket.read(buf))
    }
}

impl Write for SocketIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.io(|socket| socket.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Tls = StreamOwned<ClientConnection, SocketIo>;

struct Socket {
    io: BufReader<Tls>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Socket {
    fn connect(
        address: SocketAddr,
        config: &Arc<ClientConfig>,
        stop: &Arc<Stop>,
        idle: Duration,
    ) -> Result<Self, PeerError> {
        let deadline = Instant::now() + idle;
        let mut sock =
            SocketIo::connect(address, stop.clone(), deadline).map_err(|e| stop.error(e))?;
        let mut tls =
            ClientConnection::new(config.clone(), ServerName::IpAddress(address.ip().into()))
                .map_err(|e| stop.error(io::Error::other(e)))?;
        while tls.is_handshaking() {
            tls.complete_io(&mut sock).map_err(|e| stop.error(e))?;
        }
        sock.handshake_deadline = None;
        let io = BufReader::with_capacity(8192, StreamOwned::new(tls, sock));
        Ok(Self { io })
    }

    fn head(&mut self) -> io::Result<Head> {
        let mut data = Vec::with_capacity(512);
        let mut input = self.io.by_ref().take(MAX_HEAD);
        while !data.ends_with(b"\r\n\r\n") {
            if input.read_until(b'\n', &mut data)? == 0 {
                return Err(invalid("incomplete peer response"));
            }
        }
        let mut slots = [httparse::EMPTY_HEADER; 48];
        let mut response = httparse::Response::new(&mut slots);
        if !response
            .parse(&data)
            .is_ok_and(|parsed| parsed.is_complete())
        {
            return Err(invalid("invalid peer response"));
        }
        let status = response
            .code
            .ok_or_else(|| invalid("missing peer status"))?;
        let mut head = Head {
            status,
            len: None,
            range: None,
            etag: None,
            keep: response.version == Some(1),
        };
        for header in response.headers {
            let value = std::str::from_utf8(header.value)
                .map_err(|_| invalid("invalid response header"))?;
            if header.name.eq_ignore_ascii_case("content-length") {
                if head.len.is_some() {
                    return Err(invalid("repeated response length"));
                }
                head.len = Some(
                    value
                        .parse()
                        .map_err(|_| invalid("invalid response length"))?,
                );
            } else if header.name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(invalid("unsupported transfer encoding"));
            } else if header.name.eq_ignore_ascii_case("connection") {
                head.keep &= !value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("close"));
            } else if header.name.eq_ignore_ascii_case("content-range") {
                head.range = Some(value.into());
            } else if header.name.eq_ignore_ascii_case("etag") {
                head.etag = Some(value.into());
            }
        }
        Ok(head)
    }
}

struct Head {
    status: u16,
    len: Option<u64>,
    range: Option<String>,
    etag: Option<String>,
    keep: bool,
}

struct Pool {
    stop: Arc<Stop>,
    idle: Mutex<Option<(Socket, Instant)>>,
}

impl Pool {
    fn take(&self) -> Option<Socket> {
        self.idle
            .lock()
            .unwrap()
            .take()
            .filter(|(_, since)| since.elapsed() < POOL_IDLE)
            .map(|(socket, _)| socket)
    }
}

struct Body {
    socket: Option<Socket>,
    remaining: u64,
    pool: Arc<Pool>,
    keep: bool,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let len = self.remaining.min(buf.len() as u64) as usize;
        let read = self.socket.as_mut().unwrap().io.read(&mut buf[..len])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.remaining -= read as u64;
        self.recycle();
        Ok(read)
    }
}

impl Body {
    fn recycle(&mut self) {
        if self.remaining == 0 && self.keep && !self.pool.stop.stopped() {
            if let Some(socket) = self.socket.take() {
                *self.pool.idle.lock().unwrap() = Some((socket, Instant::now()));
            }
        }
    }
}

pub(super) struct Client {
    pub id: String,
    pub address: SocketAddr,
    config: Arc<ClientConfig>,
    pool: Arc<Pool>,
    lease: Mutex<Option<(Lease, Instant)>>,
}

impl Client {
    /// An absent pin is only used to learn the certificate for a manually entered address.
    /// No HTTP request has been sent when this returns.
    pub fn connect(
        address: SocketAddr,
        pin: Option<&str>,
        stop: Arc<Stop>,
    ) -> Result<Self, PeerError> {
        Self::connect_among(address, pin, Vec::new(), stop)
    }

    /// The router can give the address of a device that is off to one of `others`. When one of
    /// them answers, the device looked for is merely not there and needs no new pairing.
    pub fn connect_among(
        address: SocketAddr,
        pin: Option<&str>,
        others: Vec<String>,
        stop: Arc<Stop>,
    ) -> Result<Self, PeerError> {
        let provider = rustls::crypto::ring::default_provider();
        let verifier = Pin {
            id: pin.map(str::to_owned),
            others,
            algorithms: provider.signature_verification_algorithms,
        };
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| stop.error(io::Error::other(e)))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.resumption = rustls::client::Resumption::disabled();
        let mut config = Arc::new(config);
        let socket = Socket::connect(address, &config, &stop, CONNECT_TIMEOUT)?;
        let id = socket
            .io
            .get_ref()
            .conn
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(|cert| hash(cert.as_ref()))
            .ok_or_else(|| stop.error(invalid("missing peer certificate")))?;
        if pin.is_none() {
            let provider = rustls::crypto::ring::default_provider();
            let mut pinned = ClientConfig::builder_with_provider(Arc::new(provider.clone()))
                .with_safe_default_protocol_versions()
                .map_err(|e| stop.error(io::Error::other(e)))?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pin {
                    id: Some(id.clone()),
                    others: Vec::new(),
                    algorithms: provider.signature_verification_algorithms,
                }))
                .with_no_client_auth();
            pinned.alpn_protocols = config.alpn_protocols.clone();
            pinned.resumption = rustls::client::Resumption::disabled();
            config = Arc::new(pinned);
        }
        let pool = Arc::new(Pool {
            stop,
            idle: Mutex::new(Some((socket, Instant::now()))),
        });
        Ok(Self {
            id,
            address,
            config,
            pool,
            lease: Mutex::default(),
        })
    }

    pub fn mesh_request(
        &self,
        members: &Members,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: PeerBody<'_>,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        let (token, _) = self.session(members)?;
        let retry = match &body {
            PeerBody::Empty => Some(PeerBody::Empty),
            PeerBody::Json(bytes) => Some(PeerBody::Json(bytes)),
            PeerBody::Stream { .. } => None,
        };
        let response = self.request(method, path, headers, Some(&token), body, idle)?;
        if response.status != 401 {
            return Ok(response);
        }
        let error: super::pairing::Failure = read_json(response)?;
        if error.error == "unknown_device" {
            return Err(PeerError::AwaitingApproval);
        }
        if error.error != "session_expired" {
            return Err(PeerError::NeedsPairing);
        }
        {
            let mut lease = self.lease.lock().unwrap();
            if lease
                .as_ref()
                .is_some_and(|(lease, _)| lease.token == token)
            {
                *lease = None;
            }
        }
        let (token, _) = self.session(members)?;
        let Some(body) = retry else {
            return Err(PeerError::Offline(io::Error::other(
                "peer session renewed; resume transfer",
            )));
        };
        let response = self.request(method, path, headers, Some(&token), body, idle)?;
        if response.status == 401 {
            return denied_session(members, &self.id, response);
        }
        Ok(response)
    }

    pub fn session(&self, members: &Members) -> Result<(Zeroizing<String>, String), PeerError> {
        let mut cached = self.lease.lock().unwrap();
        if let Some((lease, until)) = cached.as_ref().filter(|(_, until)| *until > Instant::now()) {
            let _ = until;
            return Ok((lease.token.clone(), lease.members.clone()));
        }
        let id = &members.key.id;
        let challenge: Challenge =
            self.login_call(members, "challenge", &ChallengeRequest { id: id.clone() })?;
        let sig = members
            .key
            .sign(session_input(&self.id, id, &challenge.nonce).as_bytes())
            .map_err(|error| PeerError::Offline(io::Error::other(error)))?;
        let lease: Lease = self.login_call(
            members,
            "session",
            &Login {
                id: id.clone(),
                nonce: challenge.nonce,
                sig,
                member: Some(members.own()),
            },
        )?;
        if lease.expires_in == 0 || lease.expires_in > LEASE.as_secs() {
            return Err(PeerError::Offline(invalid("invalid peer session lease")));
        }
        let result = (lease.token.clone(), lease.members.clone());
        let until = Instant::now() + Duration::from_secs(lease.expires_in.saturating_sub(5));
        *cached = Some((lease, until));
        Ok(result)
    }

    fn login_call<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        members: &Members,
        path: &str,
        data: &T,
    ) -> Result<R, PeerError> {
        let body = serde_json::to_vec(data)
            .map_err(io::Error::other)
            .map_err(PeerError::Offline)?;
        let response = self.request(
            "POST",
            &format!("mesh/{path}"),
            &[],
            None,
            PeerBody::Json(&body),
            Duration::from_secs(4),
        )?;
        match response.status {
            200 => read_json(response),
            401 => denied_session(members, &self.id, response),
            _ => Err(PeerError::Offline(invalid("peer session refused"))),
        }
    }

    pub fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        token: Option<&str>,
        body: PeerBody<'_>,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        let stop = &self.pool.stop;
        if stop.stopped() {
            return Err(PeerError::Stopped);
        }
        let valid_value = |s: &str| !s.bytes().any(|c| c < 32 || c == 127);
        if !matches!(method, "GET" | "POST" | "PUT" | "DELETE")
            || !path.bytes().all(|c| c > 32 && c < 127)
            || headers
                .iter()
                .any(|(key, value)| !key.eq_ignore_ascii_case("Range") || !valid_value(value))
            || token.is_some_and(|value| !valid_value(value))
        {
            return Err(stop.error(invalid("invalid peer request")));
        }
        let mut socket = match self.pool.take() {
            Some(socket) => socket,
            None => Socket::connect(self.address, &self.config, stop, CONNECT_TIMEOUT)?,
        };
        let (len, expect) = match &body {
            PeerBody::Empty => (0, false),
            PeerBody::Json(bytes) => (bytes.len() as u64, false),
            PeerBody::Stream { len, .. } => (*len, *len > 1024 * 1024),
        };
        let head = (|| -> io::Result<Head> {
            let out = socket.io.get_mut();
            out.sock.idle = idle;
            let mut head = Zeroizing::new(format!(
                "{method} /lan/v1/{path} HTTP/1.1\r\nHost: {}\r\nContent-Length: {len}\r\n",
                self.address,
            ));
            if let Some(token) = token {
                head.push_str("Authorization: Bearer ");
                head.push_str(token);
                head.push_str("\r\n");
            }
            if matches!(body, PeerBody::Json(_)) {
                head.push_str("Content-Type: application/json\r\n");
            }
            if expect {
                head.push_str("Expect: 100-continue\r\n");
            }
            for (key, value) in headers {
                use std::fmt::Write as _;
                let _ = write!(*head, "{key}: {value}\r\n");
            }
            head.push_str("\r\n");
            out.write_all(head.as_bytes())?;
            if expect {
                out.flush()?;
                let mut first = socket.head()?;
                if first.status != 100 {
                    first.keep = false;
                    return Ok(first);
                }
            }
            let out = socket.io.get_mut();
            match body {
                PeerBody::Empty => (),
                PeerBody::Json(bytes) => out.write_all(bytes)?,
                PeerBody::Stream { len, reader } => {
                    if io::copy(&mut reader.take(len), out)? != len {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
            }
            out.flush()?;
            socket.head()
        })()
        .map_err(|e| stop.error(e))?;
        let remaining = head
            .len
            .or((head.status == 204).then_some(0))
            .ok_or_else(|| stop.error(invalid("missing response length")))?;
        let mut body = Body {
            socket: Some(socket),
            remaining,
            pool: self.pool.clone(),
            keep: head.keep,
        };
        body.recycle();
        Ok(PeerResponse {
            status: head.status,
            content_length: head.len,
            content_range: head.range,
            etag: head.etag,
            body: Box::new(body),
        })
    }
}

fn denied_session<T>(
    members: &Members,
    peer: &str,
    response: PeerResponse,
) -> Result<T, PeerError> {
    let error: super::pairing::Failure = read_json(response)?;
    if !error.members.is_empty() {
        // Only a removal signed by one of our devices, newer than our admission, changes anything.
        let _ = members.merge(peer, &error.members);
    }
    Err(if error.error == "unknown_device" {
        PeerError::AwaitingApproval
    } else {
        PeerError::NeedsPairing
    })
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(
    response: PeerResponse,
) -> Result<T, PeerError> {
    let mut data = Zeroizing::new(Vec::new());
    response
        .body
        .take(MAX_LIST_BODY + 1)
        .read_to_end(&mut data)
        .map_err(PeerError::Offline)?;
    if data.len() as u64 > MAX_LIST_BODY {
        return Err(PeerError::Offline(invalid(
            "peer membership response is too large",
        )));
    }
    serde_json::from_slice(&data)
        .map_err(io::Error::other)
        .map_err(PeerError::Offline)
}
