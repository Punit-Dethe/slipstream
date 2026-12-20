//! Client for the agent's local JSON API on 127.0.0.1 (this app is the only Cloudwind UI).
//! The agent stays the single owner of the shelf database and settings; this app only reads
//! and asks for changes through the API.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};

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
        ureq::get(&format!("{}/api/settings", self.base))
            .timeout(std::time::Duration::from_millis(500))
            .call()
            .ok()
            .and_then(|response| response.into_json::<serde_json::Value>().ok())
            .is_some_and(|settings| settings["version"].is_string() && settings["ui_port"].is_u64())
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = ureq::get(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(5))
            .call();
        match resp {
            Ok(ok) => ok.into_json().with_context(|| format!("decoding {path}")),
            Err(ureq::Error::Status(code, resp)) => Err(extract_error(path, code, resp)),
            Err(e) => Err(anyhow::Error::new(e)).with_context(|| format!("GET {path}")),
        }
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let resp = ureq::post(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(10))
            .send_json(body);
        match resp {
            Ok(ok) => ok.into_json().with_context(|| format!("decoding {path}")),
            Err(ureq::Error::Status(code, resp)) => Err(extract_error(path, code, resp)),
            Err(e) => Err(anyhow::Error::new(e)).with_context(|| format!("POST {path}")),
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
            None => ureq::get(&url).timeout(timeout).call(),
            Some(body) => ureq::post(&url).timeout(timeout).send_json(body),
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
        match ureq::post(&url).timeout(timeout).send_json(body) {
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
        let resp = ureq::post(&format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(10))
            .call();
        match resp {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, resp)) => Err(extract_error(path, code, resp)),
            Err(e) => Err(anyhow::Error::new(e)).with_context(|| format!("POST {path}")),
        }
    }
}

fn extract_error(path: &str, code: u16, resp: ureq::Response) -> anyhow::Error {
    if let Ok(val) = resp.into_json::<serde_json::Value>() {
        if let Some(msg) = val.get("error").and_then(|v| v.as_str()) {
            return anyhow::anyhow!("{msg}");
        }
    }
    anyhow::anyhow!("{path} failed (HTTP {code})")
}
