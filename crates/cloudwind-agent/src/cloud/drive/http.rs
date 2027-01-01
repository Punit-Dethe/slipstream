use std::{
    io::{self, Read},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use serde::de::DeserializeOwned;
use serde_json::Value;
use time::{format_description::well_known::Rfc2822, OffsetDateTime};
use ureq::Response;
use ureq3::{
    http::request::Builder,
    unversioned::{
        resolver::DefaultResolver,
        transport::{ConnectionDetails, Connector, DefaultConnector, Transport},
    },
    AsSendBody, Body,
};

use url::Url;

pub(super) type DriveResponse = ureq3::http::Response<Body>;

const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

/// Prints each request's method, kind and time to the first response byte. Probe only.
pub(super) static TRACE: AtomicBool = AtomicBool::new(false);

pub(super) fn timed<T>(method: &str, url: &Url, send: impl FnOnce() -> Result<T>) -> Result<T> {
    if !TRACE.load(Ordering::Relaxed) {
        return send();
    }
    let start = Instant::now();
    let result = send();
    // File ids and upload sessions stay out of the output.
    let path = url.path();
    let kind = [
        "startPageToken",
        "changes",
        "generateIds",
        "upload",
        "about",
        "files/",
    ]
    .into_iter()
    .find(|kind| path.contains(kind))
    .unwrap_or("files search");
    println!(
        "    {method} {kind}: {} ms{}",
        start.elapsed().as_millis(),
        match &result {
            Err(Error::Status(status, _, _)) => format!(" HTTP {status}"),
            Err(_) => " failed".into(),
            Ok(_) => String::new(),
        }
    );
    result
}

#[derive(Clone, Default)]
pub struct Shutdown(Arc<(Mutex<bool>, Condvar)>);

impl Shutdown {
    pub fn stop(&self) {
        *self.0 .0.lock().unwrap() = true;
        self.0 .1.notify_all();
    }

    pub(super) fn check(&self) -> io::Result<()> {
        if *self.0 .0.lock().unwrap() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }

    pub(super) fn wait(&self, duration: Duration) -> io::Result<()> {
        let (flag, wake) = &*self.0;
        let (stopped, _) = wake
            .wait_timeout_while(flag.lock().unwrap(), duration, |stopped| !*stopped)
            .unwrap();
        if *stopped {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }
}

// The connector retains TLS sessions when an idle connection pool is dropped.
#[derive(Clone, Debug)]
struct DriveConnector(Arc<DefaultConnector>);

impl Connector<()> for DriveConnector {
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        proxy: Option<()>,
    ) -> std::result::Result<Option<Self::Out>, ureq3::Error> {
        self.0.connect(details, proxy)
    }
}

pub(super) struct Http {
    pub agent: ureq::Agent,
    drive: Mutex<Option<ureq3::Agent>>,
    connector: DriveConnector,
    rate_until: Mutex<Option<std::time::Instant>>,
    config: ureq3::config::Config,
    short: Duration,
    delay: Duration,
}

impl Default for Http {
    fn default() -> Self {
        Self::new(Duration::from_secs(1))
    }
}

impl Http {
    pub fn new(delay: Duration) -> Self {
        Self::with_timeouts(
            delay,
            Duration::from_secs(10),
            Duration::from_secs(45),
            Duration::from_secs(30),
        )
    }

    /// `short` is an overall deadline for JSON/control calls.
    /// `progress` is a per-read/per-write stall limit for transfers (no overall limit).
    pub fn with_timeouts(
        delay: Duration,
        connect: Duration,
        short: Duration,
        progress: Duration,
    ) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .max_idle_connections(0)
                .timeout_connect(connect)
                .timeout(short)
                .build(),
            drive: Mutex::new(None),
            connector: DriveConnector(Arc::new(DefaultConnector::default())),
            rate_until: Mutex::new(None),
            config: ureq3::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(0)
                .max_idle_connections(8)
                .max_idle_connections_per_host(6)
                .max_idle_age(Duration::from_secs(15))
                .timeout_connect(Some(connect))
                .timeout_per_read(Some(progress))
                .timeout_per_write(Some(progress))
                .input_buffer_size(32 * 1024)
                .output_buffer_size(64 * 1024)
                .user_agent("Slipstream (gzip)")
                .tls_config(
                    ureq3::tls::TlsConfig::builder()
                        .root_certs(ureq3::tls::RootCerts::PlatformVerifier)
                        .unversioned_rustls_crypto_provider(Arc::new(
                            rustls::crypto::ring::default_provider(),
                        ))
                        .build(),
                )
                .build(),
            short,
            delay,
        }
    }

    pub fn close_idle(&self) {
        *self.drive.lock().unwrap() = None;
    }

    pub fn send(
        &self,
        request: Builder,
        body: impl AsSendBody,
        control: bool,
    ) -> Result<DriveResponse> {
        let request = request
            .body(body)
            .map_err(|_| invalid("Invalid Drive request"))?;
        let agent = self
            .drive
            .lock()
            .unwrap()
            .get_or_insert_with(|| {
                ureq3::Agent::with_parts(
                    self.config.clone(),
                    self.connector.clone(),
                    DefaultResolver::default(),
                )
            })
            .clone();
        let request = agent
            .configure_request(request)
            .timeout_global(control.then_some(self.short))
            .build();
        let response = agent.run(request).map_err(|_| Error::Network)?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) || status == 308 {
            return Ok(response);
        }
        let after = header(&response, "Retry-After").and_then(parse_retry_after);
        let reason = match status {
            400 | 401 | 403 => drive_json::<Value>(response, 16 * 1024)
                .ok()
                .map_or(Reason::Other, |value| reason(&value)),
            _ => Reason::Other,
        };
        Err(Error::Status(status, reason, after))
    }

    pub fn wait_for_rate_limit(&self, stop: &Shutdown) -> io::Result<()> {
        loop {
            let until = *self.rate_until.lock().unwrap();
            match until.and_then(|until| until.checked_duration_since(std::time::Instant::now())) {
                Some(wait) if !wait.is_zero() => stop.wait(wait)?,
                _ => return stop.check(),
            }
        }
    }

    pub fn pause(
        &self,
        attempts: &mut u32,
        error: Option<&Error>,
        stop: &Shutdown,
    ) -> io::Result<bool> {
        const MAX_RETRIES: u32 = 4;
        stop.check()?;
        if *attempts == MAX_RETRIES {
            return Ok(false);
        }
        let base = self.delay * (1 << *attempts);
        let jitter = self.delay.mul_f64(rand::random::<f64>());
        let wait = error
            .and_then(Error::retry_after)
            .map_or(base, |after| after.max(base));
        if error.is_some_and(Error::rate_limited) {
            let mut until = self.rate_until.lock().unwrap();
            let next = std::time::Instant::now() + wait;
            *until = Some(until.map_or(next, |prior| prior.max(next)));
        }
        let wait = wait + jitter;
        *attempts += 1;
        stop.wait(wait)?;
        Ok(true)
    }

    pub fn retry<T>(&self, stop: &Shutdown, mut send: impl FnMut() -> Result<T>) -> Result<T> {
        let mut attempts = 0;
        loop {
            self.wait_for_rate_limit(stop)?;
            match send() {
                Err(error)
                    if error.retryable() && self.pause(&mut attempts, Some(&error), stop)? => {}
                result => return result,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Other,
    RateLimit,
    Storage,
    InvalidGrant,
    InvalidToken,
    InsufficientScope,
}

pub(super) enum Error {
    Status(u16, Reason, Option<Duration>),
    Network,
    Io(io::Error),
}

pub(super) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Network
                | Self::Status(429 | 500..=599, _, _)
                | Self::Status(403, Reason::RateLimit, _)
        )
    }

    pub fn status(&self, status: u16) -> bool {
        matches!(self, Self::Status(s, _, _) if *s == status)
    }

    fn rate_limited(&self) -> bool {
        matches!(
            self,
            Self::Status(429, _, _) | Self::Status(403, Reason::RateLimit, _)
        )
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status(_, _, after) => *after,
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let (kind, message) = match error {
            Error::Io(error) => return error,
            Error::Network => (io::ErrorKind::NetworkUnreachable, "Could not reach Google"),
            Error::Status(_, Reason::InvalidGrant | Reason::InsufficientScope, _)
            | Error::Status(401, _, _) => {
                return sign_in_again();
            }
            Error::Status(_, Reason::Storage, _) => {
                (io::ErrorKind::StorageFull, "Google Drive storage is full")
            }
            Error::Status(404 | 410, _, _) => {
                (io::ErrorKind::NotFound, "Google Drive file is missing")
            }
            Error::Status(409, _, _) => (io::ErrorKind::AlreadyExists, "Google Drive ID is in use"),
            Error::Status(403, Reason::RateLimit, _) | Error::Status(429, _, _) => (
                io::ErrorKind::ResourceBusy,
                "Google Drive rate limit reached",
            ),
            Error::Status(403, _, _) => (
                io::ErrorKind::PermissionDenied,
                "Google Drive access denied",
            ),
            Error::Status(status, _, _) => {
                return io::Error::other(format!("Google returned HTTP {status}"));
            }
        };
        io::Error::new(kind, message)
    }
}

pub(super) fn sign_in_again() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "Sign in to Google Drive again")
}

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn response(result: std::result::Result<Response, ureq::Error>) -> Result<Response> {
    match result {
        Ok(response) if (200..=299).contains(&response.status()) || response.status() == 308 => {
            Ok(response)
        }
        Ok(response) => Err(Error::Status(response.status(), Reason::Other, None)),
        Err(ureq::Error::Status(status, response)) => {
            let retry_after = match status {
                403 | 429 | 500..=599 => response.header("Retry-After").and_then(parse_retry_after),
                _ => None,
            };
            let reason = match status {
                400 | 401 | 403 => json::<Value>(response, 16 * 1024)
                    .ok()
                    .map_or(Reason::Other, |value| reason(&value)),
                _ => Reason::Other,
            };
            Err(Error::Status(status, reason, retry_after))
        }
        Err(ureq::Error::Transport(_)) => Err(Error::Network),
    }
}

pub(super) fn parse_retry_after(header: &str) -> Option<Duration> {
    let trimmed = header.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    }
    let at = OffsetDateTime::parse(trimmed, &Rfc2822).ok()?;
    let delta = at - OffsetDateTime::now_utc();
    let wait = if delta.is_negative() {
        Duration::ZERO
    } else {
        Duration::try_from(delta).ok()?
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

fn reason(value: &Value) -> Reason {
    match value["error"].as_str() {
        Some("invalid_grant") => return Reason::InvalidGrant,
        Some("invalid_token") => return Reason::InvalidToken,
        _ => {}
    }
    let mut result = Reason::Other;
    for error in value["error"]["errors"].as_array().into_iter().flatten() {
        match error["reason"].as_str() {
            Some("storageQuotaExceeded") => return Reason::Storage,
            Some("insufficientPermissions") => return Reason::InsufficientScope,
            Some("rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded") => {
                result = Reason::RateLimit
            }
            _ => {}
        }
    }
    result
}

pub(super) fn header<'a>(response: &'a DriveResponse, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}

pub(super) fn drive_json<T: DeserializeOwned>(
    response: DriveResponse,
    limit: u64,
) -> io::Result<T> {
    read_json(response.into_body().into_reader(), limit)
}

pub(super) fn json<T: DeserializeOwned>(response: Response, limit: u64) -> io::Result<T> {
    read_json(response.into_reader(), limit)
}

fn read_json<T: DeserializeOwned>(reader: impl Read, limit: u64) -> io::Result<T> {
    let mut body = zeroize::Zeroizing::new(Vec::new());
    reader
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete Google response"))?;
    if body.len() as u64 > limit {
        return Err(invalid("Google response exceeds the size limit"));
    }
    serde_json::from_slice(&body).map_err(|_| invalid("Invalid Google response"))
}
