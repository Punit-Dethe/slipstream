//! The Library's view of the agent's `/api/shelf/*` endpoints (see the agent's `web_shelf.rs`).

use std::{io::Read, time::Duration};

use anyhow::{anyhow, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;

use crate::api::authorized;

/// Transport to the agent. `HttpBackend` in the app; the screenshot example uses canned data.
pub trait Backend: Send + Sync + 'static {
    fn get(&self, path: &str) -> Result<Vec<u8>>;
    fn post(&self, path: &str, body: &Value) -> Result<Vec<u8>>;
    fn post_export(&self, path: &str, body: &Value) -> Result<Vec<u8>> {
        self.post(path, body)
    }
    /// Block until the shelf revision differs from `since` (or a timeout); returns the revision.
    fn wait_events(&self, since: u64) -> Result<u64> {
        #[derive(Deserialize)]
        struct Rev {
            rev: u64,
        }
        Ok(serde_json::from_slice::<Rev>(&self.get(&format!("/api/shelf/events?since={since}&wait=25"))?)?.rev)
    }
}

pub fn get_json<T: DeserializeOwned>(b: &dyn Backend, path: &str) -> Result<T> {
    Ok(serde_json::from_slice(&b.get(path)?)?)
}

pub struct HttpBackend {
    base: String,
    agent: ureq::Agent,
}

const MAX_BODY: u64 = 40 * 1024 * 1024;

impl HttpBackend {
    pub fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            // Long polls wait up to 25 s on the agent side.
            .timeout_read(Duration::from_secs(40))
            .timeout_write(Duration::from_secs(5))
            .build();
        Self { base: base.trim_end_matches('/').to_owned(), agent }
    }

    fn read(resp: std::result::Result<ureq::Response, ureq::Error>) -> Result<Vec<u8>> {
        match resp {
            Ok(r) => {
                let mut buf = Vec::new();
                r.into_reader().take(MAX_BODY).read_to_end(&mut buf)?;
                Ok(buf)
            }
            Err(ureq::Error::Status(code, r)) => {
                let msg = r
                    .into_json::<Value>()
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| format!("HTTP {code}"));
                Err(anyhow!(ApiError { status: code, message: msg }))
            }
            Err(e) => Err(anyhow!(Offline(e.to_string()))),
        }
    }
}

impl Backend for HttpBackend {
    fn get(&self, path: &str) -> Result<Vec<u8>> {
        Self::read(authorized(self.agent.get(&format!("{}{path}", self.base))).call())
    }

    fn post(&self, path: &str, body: &Value) -> Result<Vec<u8>> {
        Self::read(authorized(self.agent.post(&format!("{}{path}", self.base))).send_json(body))
    }

    fn post_export(&self, path: &str, body: &Value) -> Result<Vec<u8>> {
        // The agent reports completion after the streamed copy is published.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout_write(Duration::from_secs(5))
            .build();
        Self::read(authorized(agent.post(&format!("{}{path}", self.base))).send_json(body))
    }
}

/// The agent answered with an error status.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The agent could not be reached.
#[derive(Debug)]
pub struct Offline(pub String);

impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Slipstream is not running ({})", self.0)
    }
}

pub fn is_offline(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Offline>().is_some()
}

/// Text for a toast: the agent's message, or a short offline note.
pub fn error_text(e: &anyhow::Error) -> String {
    if is_offline(e) {
        "Slipstream is not running".into()
    } else if let Some(api) = e.downcast_ref::<ApiError>() {
        api.message.clone()
    } else {
        "Something went wrong".into()
    }
}

/// Percent-encode a query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Summary {
    pub id: String,
    pub kind: String,
    pub lane: String,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    pub favorite: bool,
    #[serde(default)]
    pub multiple_places: bool,
    pub category: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub text: String,
    #[serde(default)]
    pub custom_title: Option<String>,
    pub size: u64,
    pub link_title: Option<String>,
    pub link_description: Option<String>,
    pub link_image_kind: Option<String>,
    pub has_thumb: bool,
    #[serde(default)]
    pub pending_file: bool,
    #[serde(default)]
    pub exported: bool,
    pub mime: Option<String>,
    pub source_app: Option<String>,
    #[serde(default)]
    pub icon_key: Option<u64>,
    pub has_icon: bool,
    pub source_device: String,
    #[serde(default)]
    pub secret_kind: Option<String>,
    #[serde(default)]
    pub secret_label: Option<String>,
    #[serde(default)]
    pub secret_concealed: bool,
    #[serde(default)]
    pub secret_unlocked: bool,
    #[serde(default)]
    pub secret_remaining_secs: Option<u64>,
}

#[derive(Deserialize, Debug)]
pub struct Page {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<Summary>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Counts {
    pub history: u32,
    pub favorites: u32,
    pub quick_send: u32,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct CategoryDto {
    pub id: String,
    pub name: String,
    pub count: u32,
    /// `false`: private, stays on this PC.
    #[serde(default = "yes")]
    pub shared: bool,
    #[serde(default)]
    pub color: Option<String>,
    /// "Back up to Google Drive".
    #[serde(default = "yes")]
    pub cloud: bool,
    /// `none`, `closed`, `open` or `no_key`.
    #[serde(default)]
    pub lock: String,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct AllDto {
    pub shared: bool,
    pub cloud: bool,
}

impl CategoryDto {
    pub fn locked(&self) -> bool {
        !self.lock.is_empty() && self.lock != "none"
    }

    /// Locked, and its items can't be seen now.
    pub fn closed(&self) -> bool {
        self.locked() && self.lock != "open"
    }
}

/// A colour a collection can have.
#[derive(Deserialize, Debug, Clone)]
pub struct ColorDto {
    pub name: String,
    pub hex: String,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct StorageHealthDto {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub recovered_backup: Option<String>,
}

impl StorageHealthDto {
    pub fn is_ok(&self) -> bool {
        self.kind.is_empty() || self.kind == "ok"
    }

    pub fn banner_text(&self) -> Option<String> {
        if !self.is_ok() {
            return Some(
                self.message
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Slipstream can't open your library right now.".to_owned()),
            );
        }
        if let Some(backup) = &self.recovered_backup {
            return Some(self.message.clone().unwrap_or_else(|| {
                format!(
                    "Your library was damaged, so Slipstream started a new one. The old one is kept as {backup}, and your own files were not touched."
                )
            }));
        }
        None
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct Overview {
    #[serde(default = "yes")]
    pub available: bool,
    pub counts: Counts,
    pub categories: Vec<CategoryDto>,
    /// The two switches of All.
    #[serde(default)]
    pub all: Option<AllDto>,
    #[serde(default)]
    pub storage_health: Option<StorageHealthDto>,
    #[serde(default)]
    pub colors: Vec<ColorDto>,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            available: true,
            counts: Counts::default(),
            categories: Vec::new(),
            all: None,
            storage_health: None,
            colors: Vec::new(),
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    pub full_text: String,
    pub truncated: bool,
    pub path: Option<String>,
    pub file_exists: bool,
    /// Its copy in Google Drive: `backed_up`, `waiting`, `over_limit` or `error`.
    #[serde(default)]
    pub drive: Option<String>,
    /// Width and height of a picture.
    #[serde(default)]
    pub pixels: Option<(u32, u32)>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct DeviceDto {
    pub id: String,
    pub alias: String,
    pub online: bool,
    pub can_send: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query() {
        assert_eq!(super::encode("a b/ü"), "a%20b%2F%C3%BC");
    }

    #[test]
    fn storage_health_dto_formats_banners() {
        let ok = StorageHealthDto {
            kind: "ok".into(),
            ..Default::default()
        };
        assert!(ok.is_ok());
        assert!(ok.banner_text().is_none());

        let locked = StorageHealthDto {
            kind: "read_only_or_locked".into(),
            ..Default::default()
        };
        assert!(!locked.is_ok());
        assert!(locked.banner_text().is_some());

        let recovered = StorageHealthDto {
            kind: "ok".into(),
            recovered_backup: Some("shelf.corrupt-123.db".into()),
            ..Default::default()
        };
        assert!(recovered.is_ok());
        assert!(recovered
            .banner_text()
            .unwrap()
            .contains("shelf.corrupt-123.db"));
    }
}
