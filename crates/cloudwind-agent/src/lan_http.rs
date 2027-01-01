//! Minimal HTTP/1.1 server over rustls for the direct (LAN) link. Replaces tiny_http, whose TLS
//! adapter (rustls 0.20) stalled each keep-alive request by 15-25 ms and wrote responses in pieces
//! (docs/LAN_SPEED.md). Here every connection is one thread with persistent keep-alive, Nagle is off,
//! small responses leave in a single write and request bodies are read straight into big buffers.
//!
//! Only what the phone protocol needs: `Content-Length` bodies (chunked uploads are refused with
//! 411), optional `Expect: 100-continue`, fixed-length responses.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};

use crate::lan::Identity;

const MAX_HEAD: usize = 16 * 1024;
#[cfg(not(feature = "shelf"))]
const MAX_CONNECTIONS: usize = 32;
#[cfg(feature = "shelf")]
const MAX_CONNECTIONS: usize = 32 + crate::peer::PARKED_POLLS;
/// How long an idle keep-alive connection waits for its next request.
const IDLE: Duration = Duration::from_secs(20);
/// Per read/write while a request is in progress. A phone that vanished mid-upload frees its thread
/// after this; the file stays resumable and a retry may take it over sooner (`Lan::stale_after`).
const IO: Duration = Duration::from_secs(60);
/// For a whole request head, the TLS handshake included.
const HEAD_TIME: Duration = Duration::from_secs(30);
/// A request body gets [`IO`], and longer by a second for each of these that has arrived. Some are
/// read before anyone is authenticated, so a declared length alone must not buy time.
const MIN_BODY_RATE: u64 = 4 * 1024;
/// Maximum unread request body we will drain to keep a connection alive. Bodies larger than this
/// are never drained (even for authenticated clients): the server replies with `Connection: close`
/// and closes via `lingering_close` so a rejected multi-GB upload cannot tie up a worker thread.
const DRAIN_LIMIT: u64 = 1 << 20;
pub(crate) const BUF: usize = 256 * 1024;

type Tls = StreamOwned<ServerConnection, Timed>;
type Conn = BufReader<Tls>;

/// A socket that can give several reads one deadline together. A read timeout alone starts again
/// with every byte, so a peer that trickles would never run into it.
pub(crate) struct Timed {
    sock: TcpStream,
    deadline: Option<Instant>,
}

impl Timed {
    /// Every read of `sock` together has to be done by `deadline`.
    pub(crate) fn until(sock: TcpStream, deadline: Instant) -> Self {
        Self { sock, deadline: Some(deadline) }
    }
}

impl std::ops::Deref for Timed {
    type Target = TcpStream;
    fn deref(&self) -> &TcpStream {
        &self.sock
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.sock.set_read_timeout(Some(left.min(IDLE)))?;
        }
        self.sock.read(buf)
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sock.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sock.flush()
    }
}

pub struct Server {
    listener: TcpListener,
    addr: SocketAddr,
    tls: Arc<ServerConfig>,
    stop: AtomicBool,
    active: Arc<AtomicUsize>,
    head_time: Duration,
    body_time: Duration,
}

pub(crate) fn tls_config(identity: &Identity) -> Result<Arc<ServerConfig>> {
    let cert = CertificateDer::from(crate::lan::pem_to_der(&identity.cert_pem)?);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(crate::lan::pem_to_der(&identity.key_pem)?));
    let mut config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

impl Server {
    pub fn bind(identity: &Identity, bind: &str, port: u16) -> Result<Arc<Self>> {
        let tls = tls_config(identity)?;
        let listener = if let Ok(ip) = bind.parse::<std::net::IpAddr>() {
            TcpListener::bind(SocketAddr::new(ip, port))
        } else {
            TcpListener::bind(format!("{bind}:{port}"))
        }
        .map_err(|e| anyhow!("cannot listen on {bind}:{port}: {e}"))?;
        let addr = listener.local_addr()?;
        Ok(Arc::new(Self { listener, addr, tls, stop: AtomicBool::new(false), active: Arc::new(AtomicUsize::new(0)), head_time: HEAD_TIME, body_time: IO }))
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting: wakes the blocking `accept()`; open connections end at their next request.
    pub fn unblock(&self) {
        self.stop.store(true, Relaxed);
        let wake = if self.addr.ip().is_unspecified() {
            let local: std::net::IpAddr = match self.addr.ip() {
                std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            };
            SocketAddr::new(local, self.addr.port())
        } else {
            self.addr
        };
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(200));
    }

    /// Accept until [`Self::unblock`]; one lean thread per connection. Invokes `on_close` once
    /// each connection thread finishes so the closed agent can reclaim pages faulted by thread
    /// exit (`DLL_THREAD_DETACH`).
    pub fn serve<H, C>(self: &Arc<Self>, handler: Arc<H>, on_close: Arc<C>)
    where
        H: Fn(&mut Request<'_>) + Send + Sync + 'static,
        C: Fn() + Send + Sync + 'static,
    {
        for sock in self.listener.incoming() {
            if self.stop.load(Relaxed) {
                break;
            }
            let Ok(sock) = sock else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            if self.active.load(Relaxed) >= MAX_CONNECTIONS {
                continue; // dropped: the phone retries
            }
            self.active.fetch_add(1, Relaxed);
            let slot = Slot(self.active.clone());
            let (server, handler, on_close) = (self.clone(), handler.clone(), on_close.clone());
            let _ = thread::Builder::new().name("lan-conn".into()).stack_size(256 * 1024).spawn(move || {
                let _slot = slot;
                let _ = server.connection(sock, &*handler);
                on_close();
            });
        }
    }

    fn connection<H: Fn(&mut Request<'_>)>(&self, sock: TcpStream, handler: &H) -> io::Result<()> {
        sock.set_nodelay(true)?;
        let _ = enable_tcp_keepalive(&sock);
        sock.set_write_timeout(Some(IO))?;
        sock.set_read_timeout(Some(IO))?;
        let tls = ServerConnection::new(self.tls.clone()).map_err(io::Error::other)?;
        // 8 KiB covers HTTP request heads; large upload bodies read directly into `BUF` (256 KiB),
        // bypassing the BufReader buffer so idle keep-alive/long-poll connections don't hold 64 KiB.
        let mut conn = BufReader::with_capacity(8 * 1024, StreamOwned::new(tls, Timed { sock, deadline: None }));
        loop {
            let deadline = Instant::now() + self.head_time;
            conn.get_mut().sock.deadline = Some(deadline);
            let Some(head) = read_head(&mut conn, deadline)? else { break };
            let head = zeroize::Zeroizing::new(head);
            conn.get_mut().sock.deadline = None;
            conn.get_ref().sock.set_read_timeout(Some(IO))?;
            let mut req = match Request::parse(&head, &mut conn) {
                Ok(req) => req,
                Err(status) => {
                    let _ = write_simple(conn.get_mut(), status, br#"{"error":"bad_request"}"#, false, &[]);
                    break;
                }
            };
            req.body_time = self.body_time;
            handler(&mut req);
            if !req.responded {
                req.respond_json(500, r#"{"error":"internal"}"#);
            }
            req.wipe_auth();
            let (keep, left, failed) = (req.keep_alive, req.remaining, req.failed);
            drop(req);
            if failed || self.stop.load(Relaxed) {
                break;
            }
            if !keep {
                if left > 0 {
                    lingering_close(&mut conn);
                    return Ok(());
                }
                break;
            }
            if left > 0 {
                // The handler answered without reading the whole body (refusal or conflict).
                // Always bound draining to `DRAIN_LIMIT`, even for authenticated requests.
                if left > DRAIN_LIMIT || !drain(&mut conn, left) {
                    lingering_close(&mut conn);
                    return Ok(());
                }
            }
        }
        let tls = conn.get_mut();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Ok(())
    }
}

struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

/// Read one request head. `None` when the peer closed (or idled out) between requests.
fn read_head(conn: &mut Conn, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::with_capacity(512);
    while !head.ends_with(b"\r\n\r\n") {
        let room = MAX_HEAD.saturating_sub(head.len());
        if room == 0 || Instant::now() > deadline {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "request head too large or too slow"));
        }
        match conn.by_ref().take(room as u64).read_until(b'\n', &mut head) {
            Ok(0) => return Ok(None),
            Ok(_) => {
                if head == b"\r\n" {
                    head.clear(); // tolerate a stray CRLF between requests
                }
            }
            Err(_) if head.is_empty() => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(Some(head))
}

fn drain(conn: &mut Conn, mut left: u64) -> bool {
    let mut buf = [0u8; 8192];
    conn.get_mut().sock.deadline = Some(Instant::now() + Duration::from_secs(1));
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        match conn.read(&mut buf[..want]) {
            Ok(0) | Err(_) => return false,
            Ok(n) => left -= n as u64,
        }
    }
    true
}

/// Close without resetting: on Windows, closing with request bytes still unread sends RST, which can
/// destroy the response before the phone reads it.
fn lingering_close(conn: &mut Conn) {
    let tls = conn.get_mut();
    tls.conn.send_close_notify();
    let _ = tls.flush();
    let _ = tls.sock.shutdown(Shutdown::Write);
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    let mut sink = [0u8; 16 * 1024];
    let mut budget = 4u64 << 20;
    while budget > 0 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() || tls.sock.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        let len = budget.min(sink.len() as u64) as usize;
        match tls.sock.read(&mut sink[..len]) {
            Ok(0) | Err(_) => break,
            Ok(n) => budget = budget.saturating_sub(n as u64),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        422 => "Unprocessable Content",
        423 => "Locked",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

fn write_simple(
    out: &mut Tls,
    status: u16,
    json: &[u8],
    keep_alive: bool,
    extra_headers: &[(String, String)],
) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(192 + json.len());
    write!(bytes, "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\n", reason(status), json.len())?;
    if !json.is_empty() {
        bytes.extend_from_slice(b"Content-Type: application/json\r\n");
    }
    for (k, v) in extra_headers {
        bytes.extend_from_slice(k.as_bytes());
        bytes.extend_from_slice(b": ");
        bytes.extend_from_slice(v.as_bytes());
        bytes.extend_from_slice(b"\r\n");
    }
    if !keep_alive {
        bytes.extend_from_slice(b"Connection: close\r\n");
    }
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(json);
    out.write_all(&bytes)?;
    out.flush()
}

pub struct Request<'a> {
    pub method: String,
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
    extra_headers: Vec<(String, String)>,
    conn: &'a mut Conn,
    remaining: u64,
    expect_continue: bool,
    keep_alive: bool,
    responded: bool,
    failed: bool,
    body_time: Duration,
    body_started: Option<Instant>,
    body_read: u64,
}

impl<'a> Request<'a> {
    fn wipe_auth(&mut self) {
        for (key, value) in &mut self.headers {
            if key.eq_ignore_ascii_case("Authorization") {
                zeroize::Zeroize::zeroize(value);
            }
        }
    }
    fn parse(head: &[u8], conn: &'a mut Conn) -> Result<Self, u16> {
        let mut slots = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Request::new(&mut slots);
        if !parsed.parse(head).is_ok_and(|s| s.is_complete()) {
            return Err(400);
        }
        let http11 = parsed.version == Some(1);
        let mut headers = Vec::with_capacity(parsed.headers.len());
        let (mut length, mut keep_alive, mut expect_continue) = (None, http11, false);
        for h in parsed.headers.iter() {
            let value = std::str::from_utf8(h.value).map_err(|_| 400u16)?.trim().to_string();
            if h.name.eq_ignore_ascii_case("content-length") {
                if length.is_some() {
                    return Err(400);
                }
                length = Some(value.parse::<u64>().map_err(|_| 400u16)?);
            } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(411);
            } else if h.name.eq_ignore_ascii_case("connection") {
                let v = value.to_ascii_lowercase();
                if v.contains("close") {
                    keep_alive = false;
                } else if v.contains("keep-alive") {
                    keep_alive = true;
                }
            } else if h.name.eq_ignore_ascii_case("expect") {
                expect_continue = value.eq_ignore_ascii_case("100-continue");
            }
            headers.push((h.name.to_string(), value));
        }
        let target = parsed.path.ok_or(400u16)?;
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Ok(Self {
            method: parsed.method.ok_or(400u16)?.to_string(),
            path: path.to_string(),
            query: query.to_string(),
            headers,
            extra_headers: Vec::new(),
            conn,
            remaining: length.unwrap_or(0),
            expect_continue,
            keep_alive,
            responded: false,
            failed: false,
            body_time: IO,
            body_started: None,
            body_read: 0,
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.conn.get_ref().sock.peer_addr()
    }

    /// Attach an extra response header emitted on the single reply write.
    pub fn set_response_header(&mut self, name: &str, value: String) {
        if let Some(existing) = self.extra_headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            existing.1 = value;
        } else {
            self.extra_headers.push((name.to_string(), value));
        }
    }

    /// Answer now and close the connection afterwards (used for unauthenticated requests).
    #[cfg(feature = "shelf")]
    #[cfg(feature = "shelf")]
    pub(crate) fn body_len(&self) -> u64 {
        self.remaining
    }

    pub fn has_body(&self) -> bool {
        self.remaining != 0
    }

    pub fn close_after(&mut self) {
        self.keep_alive = false;
    }

    fn out(&mut self) -> &mut Tls {
        self.conn.get_mut()
    }

    pub fn respond_json(&mut self, status: u16, json: &str) {
        self.respond_bytes(status, json.as_bytes());
    }

    fn respond_bytes(&mut self, status: u16, body: &[u8]) {
        if self.responded {
            return;
        }
        self.responded = true;
        if status == 413 || self.remaining > DRAIN_LIMIT {
            self.keep_alive = false;
        }
        let keep = self.keep_alive;
        let extra = std::mem::take(&mut self.extra_headers);
        if write_simple(self.out(), status, body, keep, &extra).is_err() {
            self.failed = true;
        }
    }

    /// Respond with `len` bytes from `body`, plus extra headers. Returns false if the phone went away.
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn respond_stream(&mut self, status: u16, headers: &[(&str, &str)], len: u64, body: &mut dyn Read) -> bool {
        if self.responded {
            return false;
        }
        self.responded = true;
        if status == 413 || self.remaining > DRAIN_LIMIT {
            self.keep_alive = false;
        }
        let mut head = format!("HTTP/1.1 {status} {}\r\nContent-Length: {len}\r\n", reason(status));
        for (k, v) in headers {
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        for (k, v) in &self.extra_headers {
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        if !self.keep_alive {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        let ok = (|| -> io::Result<()> {
            let out = self.out();
            out.write_all(head.as_bytes())?;
            let mut buf = vec![0u8; BUF];
            let mut left = len;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = body.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                out.write_all(&buf[..n])?;
                left -= n as u64;
            }
            out.flush()
        })()
        .is_ok();
        if !ok {
            self.failed = true; // the length promise is broken: the connection cannot be reused
        }
        ok
    }

    /// Respond with headers only.
    #[cfg_attr(not(feature = "shelf"), allow(dead_code))]
    pub fn respond_empty(&mut self, status: u16, headers: &[(&str, &str)]) {
        self.respond_stream(status, headers, 0, &mut io::empty());
    }
}

/// The request body (bounded by `Content-Length`).
impl Read for Request<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        if self.expect_continue {
            self.expect_continue = false;
            let out = self.out();
            out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            out.flush()?;
        }
        let started = *self.body_started.get_or_insert_with(Instant::now);
        let earned = Duration::from_secs(self.body_read / MIN_BODY_RATE);
        self.conn.get_mut().sock.deadline = Some(started + self.body_time + earned);
        let want = self.remaining.min(buf.len() as u64) as usize;
        match self.conn.read(&mut buf[..want]) {
            Ok(0) => {
                self.failed = true;
                Err(io::ErrorKind::UnexpectedEof.into())
            }
            Ok(n) => {
                self.remaining -= n as u64;
                self.body_read += n as u64;
                Ok(n)
            }
            Err(e) => {
                self.failed = true;
                Err(e)
            }
        }
    }
}

/// Enable TCP keepalive (20 s idle, 5 s probe interval) so silently dropped Wi-Fi peers free
/// long-poll and transfer threads within ~30 s instead of hanging for the OS 2-hour default.
#[cfg(windows)]
pub(crate) fn enable_tcp_keepalive(sock: &TcpStream) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        tcp_keepalive, WSAIoctl, SIO_KEEPALIVE_VALS, SOCKET, SOCKET_ERROR,
    };

    let ka = tcp_keepalive {
        onoff: 1,
        keepalivetime: 20_000,
        keepaliveinterval: 5_000,
    };
    let mut returned: u32 = 0;
    let rc = unsafe {
        WSAIoctl(
            sock.as_raw_socket() as SOCKET,
            SIO_KEEPALIVE_VALS,
            (&ka as *const tcp_keepalive).cast(),
            std::mem::size_of::<tcp_keepalive>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn enable_tcp_keepalive(sock: &TcpStream) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let fd = sock.as_raw_fd();
    let set = |level: libc::c_int, opt: libc::c_int, val: libc::c_int| -> io::Result<()> {
        let rc = unsafe {
            libc::setsockopt(
                fd,
                level,
                opt,
                (&val as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 20)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 5)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn enable_tcp_keepalive(sock: &TcpStream) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let fd = sock.as_raw_fd();
    let set = |level: libc::c_int, opt: libc::c_int, val: libc::c_int| -> io::Result<()> {
        let rc = unsafe {
            libc::setsockopt(
                fd,
                level,
                opt,
                (&val as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, 20)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 5)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3)?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn enable_tcp_keepalive(_sock: &TcpStream) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_keepalive_enables_on_lan_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server_sock, _) = listener.accept().unwrap();
        enable_tcp_keepalive(&server_sock).unwrap();

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::{
                getsockopt, SOCKET, SOL_SOCKET, SO_KEEPALIVE,
            };
            let mut val: i32 = 0;
            let mut len = std::mem::size_of::<i32>() as i32;
            let rc = unsafe {
                getsockopt(
                    server_sock.as_raw_socket() as SOCKET,
                    SOL_SOCKET,
                    SO_KEEPALIVE,
                    (&mut val as *mut i32).cast(),
                    &mut len,
                )
            };
            assert_eq!(rc, 0);
            assert_ne!(val, 0, "SO_KEEPALIVE must be enabled on LAN socket");
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut val: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            let rc = unsafe {
                libc::getsockopt(
                    server_sock.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_KEEPALIVE,
                    (&mut val as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            assert_eq!(rc, 0);
            assert_ne!(val, 0, "SO_KEEPALIVE must be enabled on Unix LAN socket");
        }
        drop(client);
    }

    /// Sends `start` and then a byte every half second. Returns whether the server gave up on it.
    fn trickle(start: &[u8]) -> bool {
        let d = tempfile::tempdir().unwrap();
        let identity = crate::lan::load_or_create_identity(&d.path().join("id")).unwrap();
        let mut server = Server::bind(&identity, "127.0.0.1", 0).unwrap();
        let limits = Arc::get_mut(&mut server).unwrap();
        (limits.head_time, limits.body_time) = (Duration::from_secs(2), Duration::from_secs(2));
        let (srv, addr) = (server.clone(), server.addr());
        let t = thread::spawn(move || {
            // Like a handler that reads its body before it knows who is asking.
            let handler = |req: &mut Request<'_>| {
                let _ = io::copy(req, &mut io::sink());
                req.respond_json(200, "{}");
            };
            srv.serve(Arc::new(handler), Arc::new(|| {}))
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(crate::lan::pem_to_der(&identity.cert_pem).unwrap().into()).unwrap();
        let cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let conn = rustls::ClientConnection::new(cfg, "cloudwind.local".try_into().unwrap()).unwrap();
        let mut c = StreamOwned::new(conn, TcpStream::connect(addr).unwrap());
        c.write_all(start).unwrap();
        c.sock.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let began = Instant::now();
        let mut closed = false;
        while !closed && began.elapsed() < Duration::from_secs(8) {
            closed |= c.write_all(b"a").and_then(|()| c.flush()).is_err();
            closed |= match c.read(&mut [0; 512]) {
                // An answer means the same: the handler's read failed and the slot is coming back.
                Ok(_) => true,
                Err(e) => !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut),
            };
        }
        server.unblock();
        t.join().unwrap();
        closed
    }

    #[test]
    fn a_trickled_request_head_does_not_keep_its_connection() {
        assert!(trickle(b"GET /"));
    }

    #[test]
    fn a_trickled_request_body_does_not_keep_its_connection() {
        assert!(trickle(b"POST /lan/v1/pair HTTP/1.1\r\nContent-Length: 8000\r\n\r\n"));
    }
}
