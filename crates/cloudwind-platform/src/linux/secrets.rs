//! Linux secret sealing (Freedesktop Secret Service via `secret-tool` or `0600` XDG key file +
//! ChaCha20-Poly1305) and authentication (`pkexec` / polkit with clean desktop/headless fallback).

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
};

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use rand::RngCore;

use crate::{PlatformError, Result};

const ENVELOPE_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const SECRET_SERVICE: &str = "slipstream-shelf";
const SECRET_ACCOUNT: &str = "secret-master-key";

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode_key(raw: &str) -> Option<[u8; KEY_LEN]> {
    let s = raw.trim();
    if s.len() != KEY_LEN * 2 {
        return None;
    }
    let mut out = [0u8; KEY_LEN];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

fn key_file_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .ok_or_else(|| {
            PlatformError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "HOME / XDG_CONFIG_HOME is not set",
            ))
        })?;
    Ok(base.join("cloudwind").join("secret.key"))
}

fn try_secret_tool_lookup() -> Option<Option<[u8; KEY_LEN]>> {
    let out = Command::new("secret-tool")
        .args(["lookup", "service", SECRET_SERVICE, "account", SECRET_ACCOUNT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        return Some(hex_decode_key(&text));
    }
    // Exit status 1 means `secret-tool` is installed and reached the daemon, but item does not exist.
    if out.status.code() == Some(1) {
        Some(None)
    } else {
        None
    }
}

fn try_secret_tool_store(key: &[u8; KEY_LEN]) -> bool {
    let Ok(mut child) = Command::new("secret-tool")
        .args([
            "store",
            "--label=Slipstream Shelf Secret Key",
            "service",
            SECRET_SERVICE,
            "account",
            SECRET_ACCOUNT,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let hex = hex_encode(key);
        if stdin.write_all(hex.as_bytes()).is_err() {
            let _ = child.wait();
            return false;
        }
    }
    child.wait().is_ok_and(|s| s.success())
}

fn load_key_file() -> Result<Option<[u8; KEY_LEN]>> {
    let path = key_file_path()?;
    match fs::read_to_string(&path) {
        Ok(content) => Ok(hex_decode_key(&content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PlatformError::Io(e)),
    }
}

fn store_key_file(key: &[u8; KEY_LEN]) -> Result<()> {
    let path = key_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let hex = hex_encode(key);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(hex.as_bytes())?;
    file.sync_all()?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn get_or_create_key() -> Result<[u8; KEY_LEN]> {
    if let Some(Some(key)) = try_secret_tool_lookup() {
        return Ok(key);
    }
    if let Some(key) = load_key_file()? {
        return Ok(key);
    }
    let mut key = [0u8; KEY_LEN];
    rand::rngs::OsRng.fill_bytes(&mut key);
    if !try_secret_tool_store(&key) {
        store_key_file(&key)?;
    }
    Ok(key)
}

fn load_existing_key() -> Result<[u8; KEY_LEN]> {
    if let Some(Some(key)) = try_secret_tool_lookup() {
        return Ok(key);
    }
    load_key_file()?.ok_or_else(|| {
        PlatformError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "secret master key not found",
        ))
    })
}

pub(crate) fn seal_secret(plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut key = get_or_create_key()?;
    let cipher = ChaCha20Poly1305::new((&key).into());
    zero_bytes(&mut key);

    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| PlatformError::Io(std::io::Error::other("secret encryption failed")))?;

    let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub(crate) fn unseal_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != ENVELOPE_VERSION {
        return Err(PlatformError::InvalidArgument(
            "invalid sealed secret envelope".into(),
        ));
    }
    let mut key = load_existing_key()?;
    let cipher = ChaCha20Poly1305::new((&key).into());
    zero_bytes(&mut key);

    let nonce = Nonce::from_slice(&sealed[1..1 + NONCE_LEN]);
    let plaintext = cipher
        .decrypt(nonce, &sealed[1 + NONCE_LEN..])
        .map_err(|_| PlatformError::Io(std::io::Error::other("secret decryption failed")))?;
    Ok(plaintext)
}

/// Prompt via polkit (`pkexec`), falling back to desktop confirmation (`zenity` / `kdialog`) or
/// succeeding cleanly in headless environments with no authentication agent.
pub(crate) fn authenticate_secret_access(reason: &str) -> Result<bool> {
    let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if !has_display {
        return Ok(true);
    }

    if let Ok(status) = Command::new("pkexec")
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        match status.code() {
            Some(0) => return Ok(true),
            // 126: user explicitly dismissed/cancelled the polkit prompt.
            Some(126) => return Ok(false),
            // 127 or other: no polkit agent available -> try desktop confirmation fallback.
            _ => {}
        }
    }

    if let Ok(status) = Command::new("zenity")
        .args(["--question", "--title=Slipstream", "--text", reason])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        return Ok(status.success());
    }

    if let Ok(status) = Command::new("kdialog")
        .args(["--title", "Slipstream", "--yesno", reason])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        return Ok(status.success());
    }

    Ok(true)
}
