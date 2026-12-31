//! Client for the agent's local JSON API on 127.0.0.1 (this app is the only settings window).
//! The agent stays the single owner of the shelf database and settings; this app only reads
//! and asks for changes through the API.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        OnceLock,
    },
};

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};

static TOKEN_FILE: OnceLock<PathBuf> = OnceLock::new();

/// Requests in a row that got no answer at all.
static UNANSWERED: AtomicU32 = AtomicU32::new(0);

/// Slipstream may have stopped since this window opened.
pub fn seems_stopped() -> bool {
    UNANSWERED.load(Ordering::Relaxed) >= 2
}

fn no_answer(error: ureq::Transport) -> anyhow::Error {
    UNANSWERED.fetch_add(1, Ordering::Relaxed);
    eprintln!("no answer from Slipstream: {error}");
    anyhow::anyhow!("Slipstream isn't answering. Try again in a moment")
}

fn answered(response: ureq::Response) -> ureq::Response {
    UNANSWERED.store(0, Ordering::Relaxed);
    response
}

/// Where the agent leaves the token for its API (`--token-file`).
pub fn set_token_file(path: PathBuf) {
    let _ = TOKEN_FILE.set(path);
}

/// Started by hand, without `--token-file`: look where the agent keeps its settings.
fn default_token_file() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let home = var("HOME").or_else(|| var("USERPROFILE"));
    let shared = home.as_ref().map(|home| home.join(".config/cloudwind/api-token"));
    let native = if cfg!(target_os = "macos") {
        home.map(|home| home.join("Library/Application Support/Slipstream/api-token"))
    } else if cfg!(target_os = "linux") {
        var("XDG_CONFIG_HOME").map(|dir| dir.join("cloudwind/api-token"))
    } else {
        None
    };
    native.filter(|path| path.is_file()).or(shared)
}

pub fn token_file() -> Option<PathBuf> {
    TOKEN_FILE.get().cloned().or_else(default_token_file)
}

/// Adds the token. It is read for every request because each start of the agent writes a new one.
pub fn authorized(request: ureq::Request) -> ureq::Request {
    match token_file().and_then(|path| std::fs::read_to_string(path).ok()) {
        Some(token) => request.set("X-Slipstream-Token", token.trim()),
        None => request,
    }
}

fn get(url: &str) -> ureq::Request {
    authorized(ureq::get(url))
}

fn post(url: &str) -> ureq::Request {
    authorized(ureq::post(url))
}

/// Why [`Api::call`] failed, for callers that react to the agent's error codes.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// The agent answered with an error: its `error` code and the whole body.
    Status { code: u16, error: String, body: serde_json::Value },
    /// No usable answer.
    Failed,
}

#[derive(Clone, Debug)]
pub struct Api {
    base: String,
}

impl Api {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into().trim_end_matches('/').to_string() }
    }

    #[allow(dead_code)]
    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn is_agent_reachable(&self) -> bool {
        get(&format!("{}/api/settings", self.base))
            .timeout(std::time::Duration::from_millis(500))
            .call()
            .ok()
            .and_then(|response| response.into_json::<serde_json::Value>().ok())
            .is_some_and(|settings| settings["version"].is_string() && settings["ui_port"].is_u64())
            .then(|| UNANSWERED.store(0, Ordering::Relaxed))
            .is_some()
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = get(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(5))
            .call();
        match resp {
            Ok(ok) => answered(ok).into_json().context(UNREADABLE),
            Err(ureq::Error::Status(_, resp)) => Err(extract_error(answered(resp))),
            Err(ureq::Error::Transport(e)) => Err(no_answer(e)),
        }
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let resp = post(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(10))
            .send_json(body);
        match resp {
            Ok(ok) => answered(ok).into_json().context(UNREADABLE),
            Err(ureq::Error::Status(_, resp)) => Err(extract_error(answered(resp))),
            Err(ureq::Error::Transport(e)) => Err(no_answer(e)),
        }
    }

    /// `GET` without a body, `POST` with one.
    pub fn call<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
        timeout: std::time::Duration,
    ) -> Result<T, CallError> {
        let url = format!("{}{path}", self.base);
        let resp = match body {
            None => get(&url).timeout(timeout).call(),
            Some(body) => post(&url).timeout(timeout).send_json(body),
        };
        match resp {
            Ok(ok) => ok.into_json().map_err(|_| CallError::Failed),
            Err(ureq::Error::Status(code, resp)) => {
                let body: serde_json::Value = resp.into_json().unwrap_or_default();
                let error = body["error"].as_str().unwrap_or_default().to_owned();
                Err(CallError::Status { code, error, body })
            }
            Err(_) => Err(CallError::Failed),
        }
    }

    /// `POST` with a JSON body where a `204` or empty body is also a valid success.
    pub fn post_optional_json(
        &self,
        path: &str,
        body: &serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<Option<serde_json::Value>, CallError> {
        let url = format!("{}{path}", self.base);
        match post(&url).timeout(timeout).send_json(body) {
            Ok(ok) => {
                let text = ok.into_string().map_err(|_| CallError::Failed)?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    serde_json::from_str(trimmed)
                        .map(Some)
                        .map_err(|_| CallError::Failed)
                }
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body: serde_json::Value = resp.into_json().unwrap_or_default();
                let error = body["error"].as_str().unwrap_or_default().to_owned();
                Err(CallError::Status { code, error, body })
            }
            Err(_) => Err(CallError::Failed),
        }
    }

    pub fn post_empty(&self, path: &str) -> Result<()> {
        let resp = post(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(10))
            .call();
        match resp {
            Ok(ok) => {
                answered(ok);
                Ok(())
            }
            Err(ureq::Error::Status(_, resp)) => Err(extract_error(answered(resp))),
            Err(ureq::Error::Transport(e)) => Err(no_answer(e)),
        }
    }
}

const UNREADABLE: &str = "This window and Slipstream are different versions. Restart Slipstream";

fn extract_error(resp: ureq::Response) -> anyhow::Error {
    let body: serde_json::Value = resp.into_json().unwrap_or_default();
    anyhow::anyhow!(sentence(body["error"].as_str().unwrap_or_default()))
}

/// Slipstream answers with a sentence for people or with a code such as `not_found`.
fn sentence(error: &str) -> String {
    match error {
        "not_found" => "This is no longer there".to_owned(),
        "device_not_found" => "This device is no longer connected to Slipstream".to_owned(),
        "forbidden_origin" | "token_required" => {
            "Slipstream was restarted. Close this window and open it again".to_owned()
        }
        "payload_too_large" => "This is too large".to_owned(),
        text if text.contains(' ') => {
            let mut chars = text.chars();
            chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
        }
        _ => "Something went wrong. Try again".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_technical_errors_become_sentences() {
        assert_eq!(sentence("The disk is full"), "The disk is full");
        assert_eq!(sentence("choose a device first"), "Choose a device first");
        assert_eq!(sentence("device_not_found"), "This device is no longer connected to Slipstream");
        for unknown in ["invalid_json", "", "outbox_unavailable"] {
            assert_eq!(sentence(unknown), "Something went wrong. Try again");
        }
        let error = Api::new("http://127.0.0.1:1").get::<serde_json::Value>("/api/settings").unwrap_err();
        assert_eq!(error.to_string(), "Slipstream isn't answering. Try again in a moment");
    }

    #[test]
    fn requests_carry_the_token_the_agent_wrote_last() {
        let file = std::env::temp_dir().join(format!("slipstream-token-{}", std::process::id()));
        set_token_file(file.clone());
        for token in ["first", "second"] {
            std::fs::write(&file, format!("{token}\n")).unwrap();
            let request = get("http://127.0.0.1:1/");
            assert_eq!(request.header("X-Slipstream-Token"), Some(token));
        }
        std::fs::remove_file(&file).unwrap();
        assert_eq!(post("http://127.0.0.1:1/").header("X-Slipstream-Token"), None);
    }
}
