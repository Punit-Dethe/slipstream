use std::{
    io::{self, Read},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::Response;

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

pub(super) struct Http {
    pub agent: ureq::Agent,
    delay: Duration,
}

impl Default for Http {
    fn default() -> Self {
        Self::new(Duration::from_secs(1))
    }
}

impl Http {
    pub fn new(delay: Duration) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(Duration::from_secs(15))
                .timeout_write(Duration::from_secs(15))
                .timeout(Duration::from_secs(45))
                .build(),
            delay,
        }
    }

    pub fn pause(&self, attempts: &mut u32, stop: &Shutdown) -> io::Result<bool> {
        const MAX_RETRIES: u32 = 4;
        if *attempts == MAX_RETRIES {
            return Ok(false);
        }
        let base = self.delay * (1 << *attempts);
        let jitter = self.delay.mul_f64(rand::random::<f64>());
        *attempts += 1;
        stop.wait(base + jitter)?;
        Ok(true)
    }

    pub fn retry(
        &self,
        stop: &Shutdown,
        mut send: impl FnMut() -> Result<Response>,
    ) -> Result<Response> {
        let mut attempts = 0;
        loop {
            stop.check()?;
            match send() {
                Err(error) if error.retryable() && self.pause(&mut attempts, stop)? => {}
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
}

pub(super) enum Error {
    Status(u16, Reason),
    Network,
    Io(io::Error),
}

pub(super) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Network | Self::Status(429 | 500..=599, _) | Self::Status(403, Reason::RateLimit)
        )
    }

    pub fn status(&self, status: u16) -> bool {
        matches!(self, Self::Status(s, _) if *s == status)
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
            Error::Network => (io::ErrorKind::ConnectionAborted, "Could not reach Google"),
            Error::Status(_, Reason::InvalidGrant) | Error::Status(401, _) => {
                return sign_in_again();
            }
            Error::Status(_, Reason::Storage) => {
                (io::ErrorKind::StorageFull, "Google Drive storage is full")
            }
            Error::Status(404 | 410, _) => {
                (io::ErrorKind::NotFound, "Google Drive file is missing")
            }
            Error::Status(409, _) => (io::ErrorKind::AlreadyExists, "Google Drive ID is in use"),
            Error::Status(403, Reason::RateLimit) | Error::Status(429, _) => {
                (io::ErrorKind::WouldBlock, "Google Drive rate limit reached")
            }
            Error::Status(403, _) => (
                io::ErrorKind::PermissionDenied,
                "Google Drive access denied",
            ),
            Error::Status(status, _) => {
                return io::Error::other(format!("Google returned HTTP {status}"));
            }
        };
        io::Error::new(kind, message)
    }
}

pub(super) fn sign_in_again() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Sign in to Google Drive again",
    )
}

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn response(result: std::result::Result<Response, ureq::Error>) -> Result<Response> {
    match result {
        Ok(response) if (200..=299).contains(&response.status()) || response.status() == 308 => {
            Ok(response)
        }
        Ok(response) => Err(Error::Status(response.status(), Reason::Other)),
        Err(ureq::Error::Status(status, response)) => {
            let reason = match status {
                400 | 403 => json::<Value>(response, 16 * 1024)
                    .ok()
                    .map_or(Reason::Other, |value| reason(&value)),
                _ => Reason::Other,
            };
            Err(Error::Status(status, reason))
        }
        Err(ureq::Error::Transport(_)) => Err(Error::Network),
    }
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
            Some("rateLimitExceeded" | "userRateLimitExceeded") => result = Reason::RateLimit,
            _ => {}
        }
    }
    result
}

pub(super) fn json<T: DeserializeOwned>(response: Response, limit: u64) -> io::Result<T> {
    let mut body = zeroize::Zeroizing::new(Vec::new());
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "Incomplete Google response"))?;
    if body.len() as u64 > limit {
        return Err(invalid("Google response exceeds the size limit"));
    }
    serde_json::from_slice(&body).map_err(|_| invalid("Invalid Google response"))
}
