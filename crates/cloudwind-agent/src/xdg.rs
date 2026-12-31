//! XDG Base Directory, `xdg-user-dirs`, runtime directory, and `file://` URI helpers for Linux.
//!
//! The pure parsing and path-resolution functions compile and are unit-tested on every OS;
//! the environment-reading entry points are used on Linux.

#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(any(target_os = "linux", test))]
use std::path::PathBuf;

/// Resolve `$XDG_CONFIG_HOME` (if set and absolute) or fall back to `$HOME/.config`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn config_home_from(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = xdg_config_home.filter(|s| is_unix_absolute(s)) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".config"))
}

/// Resolve `$XDG_DATA_HOME` (if set and absolute) or fall back to `$HOME/.local/share`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn data_home_from(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = xdg_data_home.filter(|s| is_unix_absolute(s)) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".local").join("share"))
}

/// Resolve `$XDG_CACHE_HOME` (if set and absolute) or fall back to `$HOME/.cache`.
#[cfg(any(target_os = "linux", test))]
#[allow(dead_code)]
pub(crate) fn cache_home_from(xdg_cache_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = xdg_cache_home.filter(|s| is_unix_absolute(s)) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".cache"))
}

/// Parse `XDG_DOWNLOAD_DIR=...` from an `xdg-user-dirs` `user-dirs.dirs` file.
///
/// Supports `$HOME/...` expansion, absolute paths, shell double-quote escapes (`\"`, `\\`, `\$`),
/// and ignores comments and unrelated keys. Returns `None` if absent or malformed.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_user_dirs_download(contents: &str, home: Option<&str>) -> Option<PathBuf> {
    let mut found: Option<PathBuf> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let unquoted = unquote_user_dir_value(rest.trim())?;
        if unquoted.is_empty() {
            continue;
        }
        let expanded = if let Some(tail) = unquoted.strip_prefix("$HOME") {
            let home = home.filter(|h| !h.is_empty())?;
            if tail.is_empty() {
                home.to_owned()
            } else if tail.starts_with('/') {
                format!("{}{tail}", home.trim_end_matches('/'))
            } else {
                continue;
            }
        } else if is_unix_absolute(&unquoted) {
            unquoted
        } else {
            continue;
        };
        found = Some(PathBuf::from(expanded));
    }
    found
}

#[cfg(any(target_os = "linux", test))]
fn unquote_user_dir_value(raw: &str) -> Option<String> {
    let inner = match (raw.strip_prefix('"'), raw.ends_with('"')) {
        (Some(rest), true) if raw.len() >= 2 => &rest[..rest.len() - 1],
        (None, false) => return Some(raw.to_owned()),
        _ => return None,
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            } else {
                out.push('\\');
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(any(target_os = "linux", test))]
fn is_unix_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// Encode raw path bytes as an RFC 8089 `file://` URI suitable for D-Bus `FileManager1.ShowItems`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn encode_file_uri_bytes(path: &[u8]) -> String {
    let mut uri = String::from("file://");
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(target_os = "linux")]
pub(crate) fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    encode_file_uri_bytes(path.as_os_str().as_bytes())
}

#[cfg(target_os = "linux")]
fn env_str(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
pub(crate) fn config_home() -> Option<PathBuf> {
    config_home_from(env_str("XDG_CONFIG_HOME").as_deref(), env_str("HOME").as_deref())
}

#[cfg(target_os = "linux")]
pub(crate) fn data_home() -> Option<PathBuf> {
    data_home_from(env_str("XDG_DATA_HOME").as_deref(), env_str("HOME").as_deref())
}

#[cfg(target_os = "linux")]
pub(crate) fn default_config_path() -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    Ok(config_home()
        .context("no XDG_CONFIG_HOME or HOME directory")?
        .join("cloudwind")
        .join("config.json"))
}

/// Default state directory on Linux when no explicit `--config` path was passed:
/// preserves an existing legacy `<config_dir>/state` if present, otherwise follows `$XDG_DATA_HOME`.
#[cfg(target_os = "linux")]
pub(crate) fn default_state_dir(config_path: &Path) -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    let legacy = config_path
        .parent()
        .context("config has no parent dir")?
        .join("state");
    let Some(state) = data_home().map(|data| data.join("cloudwind").join("state")) else {
        return Ok(legacy);
    };
    #[cfg(feature = "shelf")]
    set_empty_legacy_aside(&legacy, &state);
    Ok(if legacy.exists() { legacy } else { state })
}

/// Up to 0.2.1 the first start at login opened a second, empty library in the legacy folder, and
/// that one hid the library in use. Rename it while nothing was ever put into it: no item, no
/// other device, no Google account and nothing waiting to be sent.
#[cfg(all(target_os = "linux", feature = "shelf"))]
fn set_empty_legacy_aside(legacy: &Path, state: &Path) {
    use cloudwind_shelf_core::sqlite::library_has_content;
    let alone = || {
        let members = std::fs::read(legacy.join("members.json")).ok()?;
        let members: serde_json::Value = serde_json::from_slice(&members).ok()?;
        Some(members["records"].as_object()?.len() <= 1)
    };
    // No entries under `key` (or at the top); a file that was never written has none.
    let none_in = |file: &str, key: Option<&str>| match std::fs::read(legacy.join(file)) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|all| {
            let list = key.map_or(Some(&all), |key| all.get(key));
            list.and_then(|list| list.as_array()).is_some_and(|list| list.is_empty())
        }),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    if legacy.exists()
        && library_has_content(state) == Some(true)
        && library_has_content(legacy) == Some(false)
        && alone() == Some(true)
        && !legacy.join("google-drive.sealed").exists()
        && none_in("paired_devices.json", Some("devices"))
        && none_in("outbox/queue.json", None)
    {
        let aside = legacy.with_file_name("state-unused");
        if !aside.exists() {
            let _ = std::fs::rename(legacy, aside);
        }
    }
}

/// Default received-files directory on Linux: `<XDG_DOWNLOAD_DIR>/Slipstream` (usually `~/Downloads/Slipstream`).
#[cfg(target_os = "linux")]
pub(crate) fn default_receive_dir() -> PathBuf {
    let home = env_str("HOME");
    if let Some(env_dl) = env_str("XDG_DOWNLOAD_DIR").filter(|s| is_unix_absolute(s)) {
        return PathBuf::from(env_dl).join(crate::drops::DEFAULT_FOLDER_NAME);
    }
    if let Some(cfg_home) = config_home() {
        let user_dirs = cfg_home.join("user-dirs.dirs");
        if let Ok(contents) = std::fs::read_to_string(&user_dirs) {
            if let Some(dl) = parse_user_dirs_download(&contents, home.as_deref()) {
                return dl.join(crate::drops::DEFAULT_FOLDER_NAME);
            }
        }
    }
    if let Some(home) = home {
        return PathBuf::from(home)
            .join("Downloads")
            .join(crate::drops::DEFAULT_FOLDER_NAME);
    }
    PathBuf::from(crate::drops::DEFAULT_FOLDER_NAME)
}

/// Per-user runtime directory for locks and local IPC sockets (`$XDG_RUNTIME_DIR/slipstream`,
/// falling back to a `0o700` user-owned directory in `/tmp`).
#[cfg(target_os = "linux")]
pub(crate) fn runtime_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let uid = unsafe { libc::geteuid() };
    let base = env_str("XDG_RUNTIME_DIR")
        .filter(|s| is_unix_absolute(s))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .map(|p| p.join("slipstream"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("slipstream-{uid}")));

    match std::fs::symlink_metadata(&base) {
        Ok(meta) => {
            if !meta.file_type().is_dir() || meta.uid() != uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("runtime dir {} is not owned by uid {uid}", base.display()),
                ));
            }
            if (meta.permissions().mode() & 0o077) != 0 {
                let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&base)?;
        }
        Err(err) => return Err(err),
    }
    Ok(base)
}

/// Fast, allocation-free check for whether a D-Bus session bus is reachable in this environment.
/// Avoids initializing `zbus` / `async-io` / `blocking` threads in headless sessions with no bus.
#[cfg(target_os = "linux")]
pub(crate) fn has_session_bus() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let bus = PathBuf::from(rt).join("bus");
        if bus.exists() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_base_dirs_honor_absolute_overrides_and_ignore_relative_or_empty() {
        assert_eq!(
            config_home_from(Some("/custom/cfg"), Some("/home/alice")),
            Some(PathBuf::from("/custom/cfg"))
        );
        assert_eq!(
            config_home_from(Some("relative/cfg"), Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".config"))
        );
        assert_eq!(
            config_home_from(Some(""), Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".config"))
        );
        assert_eq!(
            data_home_from(Some("/srv/data"), Some("/home/alice")),
            Some(PathBuf::from("/srv/data"))
        );
        assert_eq!(
            data_home_from(None, Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".local").join("share"))
        );
        assert_eq!(
            cache_home_from(None, Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".cache"))
        );
        assert_eq!(config_home_from(None, None), None);
    }

    #[test]
    fn parses_localized_and_escaped_xdg_user_dirs_download() {
        let sample = r#"
# This file is written by xdg-user-dirs-update
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/Téléchargements"
XDG_DOCUMENTS_DIR="$HOME/Documents"
"#;
        assert_eq!(
            parse_user_dirs_download(sample, Some("/home/alice")),
            Some(PathBuf::from("/home/alice/Téléchargements"))
        );

        let absolute = "XDG_DOWNLOAD_DIR=\"/mnt/fast/My \\\"Downloads\\\"\"\n";
        assert_eq!(
            parse_user_dirs_download(absolute, Some("/home/alice")),
            Some(PathBuf::from("/mnt/fast/My \"Downloads\""))
        );

        let home_only = "XDG_DOWNLOAD_DIR=\"$HOME\"\n";
        assert_eq!(
            parse_user_dirs_download(home_only, Some("/home/alice")),
            Some(PathBuf::from("/home/alice"))
        );

        let relative_ignored = "XDG_DOWNLOAD_DIR=\"Downloads\"\n";
        assert_eq!(parse_user_dirs_download(relative_ignored, Some("/home/alice")), None);
    }

    #[cfg(all(target_os = "linux", feature = "shelf"))]
    #[test]
    fn only_an_empty_second_library_is_set_aside() {
        use cloudwind_shelf_core::{sqlite::SqliteStore, Category, CategoryId, ItemStore};
        let dir = tempfile::tempdir().unwrap();
        let (legacy, state) = (dir.path().join("config/state"), dir.path().join("data/state"));
        let aside = dir.path().join("config/state-unused");
        let library = |at: &Path, used: bool| {
            let store = SqliteStore::open_in_state_dir(at).unwrap();
            if used {
                let work = Category { id: CategoryId("work".into()), name: "Work".into(), position: 0, color: None };
                store.upsert_category(work).unwrap();
            }
        };
        let members = |count: usize| {
            let records: serde_json::Map<_, _> =
                (0..count).map(|n| (n.to_string(), serde_json::json!({}))).collect();
            let all = serde_json::json!({ "records": records }).to_string();
            std::fs::write(legacy.join("members.json"), all).unwrap();
        };
        library(&legacy, false);
        members(1);
        // Nothing to go back to.
        set_empty_legacy_aside(&legacy, &state);
        assert!(legacy.exists());
        library(&state, true);
        // Another device was added there.
        members(2);
        set_empty_legacy_aside(&legacy, &state);
        assert!(legacy.exists());
        members(1);
        // A Google account, a phone or something to send.
        std::fs::create_dir_all(legacy.join("outbox")).unwrap();
        for (file, used, unused) in [
            ("google-drive.sealed", "x", None),
            ("paired_devices.json", r#"{"devices":[{"id":"a"}]}"#, Some(r#"{"devices":[]}"#)),
            ("outbox/queue.json", r#"[{"id":"a"}]"#, Some("[]")),
        ] {
            std::fs::write(legacy.join(file), used).unwrap();
            set_empty_legacy_aside(&legacy, &state);
            assert!(legacy.exists(), "{file}");
            match unused {
                Some(unused) => std::fs::write(legacy.join(file), unused).unwrap(),
                None => std::fs::remove_file(legacy.join(file)).unwrap(),
            }
        }
        set_empty_legacy_aside(&legacy, &state);
        assert!(!legacy.exists() && aside.join("shelf.db").exists());
        // One in use stays.
        std::fs::remove_dir_all(&aside).unwrap();
        library(&legacy, true);
        members(1);
        set_empty_legacy_aside(&legacy, &state);
        assert!(legacy.exists() && !aside.exists());
    }

    #[test]
    fn encodes_file_uris_with_spaces_percent_hash_and_utf8() {
        assert_eq!(
            encode_file_uri_bytes("/home/alice/My File #1 100% café.pdf".as_bytes()),
            "file:///home/alice/My%20File%20%231%20100%25%20caf%C3%A9.pdf"
        );
    }
}
