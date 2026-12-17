//! macOS native config, receive, and per-user runtime directory helpers.
//!
//! Pure path-resolution helpers compile and run in unit tests on every OS; the environment-reading
//! entry points are used on macOS.

#[cfg(any(target_os = "macos", test))]
use std::path::{Path, PathBuf};

/// Legacy config location (`~/.config/cloudwind/config.json`) preserved for existing macOS users.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn legacy_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("cloudwind").join("config.json")
}

/// Native macOS config location (`~/Library/Application Support/Slipstream/config.json`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn native_config_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Slipstream")
        .join("config.json")
}

/// Resolve the default macOS config path: keep using an existing `~/.config/cloudwind` config or
/// state directory so upgrades never lose keys or data; new installs use
/// `~/Library/Application Support/Slipstream/config.json`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn default_config_path_in(home: &Path) -> PathBuf {
    let legacy = legacy_config_path(home);
    if legacy.exists() || legacy.parent().is_some_and(|dir| dir.join("state").exists()) {
        return legacy;
    }
    native_config_path(home)
}

/// Default received-files folder on macOS: `~/Downloads/Slipstream` (matching Windows and Linux).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn default_receive_dir_in(home: &Path) -> PathBuf {
    home.join("Downloads").join(crate::drops::DEFAULT_FOLDER_NAME)
}

/// Per-user directory for single-instance locks (`$TMPDIR/slipstream` on macOS, where Apple sets a
/// per-user `0o700` `$TMPDIR`, falling back to `/tmp/slipstream-<uid>`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn runtime_dir_from(tmpdir: Option<&str>, uid: u32) -> PathBuf {
    if let Some(dir) = tmpdir.filter(|s| s.starts_with('/') && !s.is_empty()) {
        return PathBuf::from(dir).join("slipstream");
    }
    PathBuf::from("/tmp").join(format!("slipstream-{uid}"))
}

#[cfg(target_os = "macos")]
pub(crate) fn default_config_path() -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    let home = std::env::var_os("HOME").context("no home directory")?;
    Ok(default_config_path_in(Path::new(&home)))
}

#[cfg(target_os = "macos")]
pub(crate) fn default_receive_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        return default_receive_dir_in(Path::new(&home));
    }
    PathBuf::from(crate::drops::DEFAULT_FOLDER_NAME)
}

#[cfg(target_os = "macos")]
pub(crate) fn runtime_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let uid = unsafe { libc::geteuid() };
    let tmpdir = std::env::var("TMPDIR").ok().filter(|v| !v.is_empty());
    let base = runtime_dir_from(tmpdir.as_deref(), uid);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_config_uses_application_support_for_fresh_profile_and_keeps_legacy_data() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        assert_eq!(
            default_config_path_in(home),
            home.join("Library")
                .join("Application Support")
                .join("Slipstream")
                .join("config.json")
        );

        let legacy = legacy_config_path(home);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, b"{}").unwrap();
        assert_eq!(
            default_config_path_in(home),
            legacy,
            "existing ~/.config/cloudwind/config.json must be preserved"
        );
    }

    #[test]
    fn macos_receive_dir_defaults_to_slipstream_in_downloads_and_runtime_dir_prefers_tmpdir() {
        let home = Path::new("/Users/tester");
        assert_eq!(
            default_receive_dir_in(home),
            home.join("Downloads").join("Slipstream")
        );

        assert_eq!(
            runtime_dir_from(Some("/var/folders/ab/cd/T/"), 501),
            PathBuf::from("/var/folders/ab/cd/T/").join("slipstream")
        );
        assert_eq!(
            runtime_dir_from(Some("relative/tmp"), 501),
            PathBuf::from("/tmp").join("slipstream-501")
        );
        assert_eq!(
            runtime_dir_from(None, 501),
            PathBuf::from("/tmp").join("slipstream-501")
        );
    }
}
