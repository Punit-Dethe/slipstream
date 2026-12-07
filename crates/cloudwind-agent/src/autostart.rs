//! Start-with-Windows management via the per-user Registry Run key
//! (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).
//!
//! Uses Win32 Registry APIs directly (zero subprocess spawns, zero extra RAM),
//! and integrates natively with Windows Settings -> Apps -> Startup and Task Manager.

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;

use anyhow::Result;

#[cfg(windows)]
const RUN_VALUE_NAME: &str = "Cloudwind";

/// Preferred executable to register for startup:
/// 1. Installed `%LOCALAPPDATA%\Programs\Cloudwind\cloudwind-app.exe` if present
/// 2. Sibling `cloudwind-app.exe` next to the current binary if present
/// 3. Current executable itself (fallback)
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub fn preferred_app_exe() -> Result<PathBuf> {
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(installed) = crate::install::installed_app_exe() {
        if installed.exists() {
            return Ok(installed);
        }
    }
    let cur = std::env::current_exe()?;
    if let Some(dir) = cur.parent() {
        let app = dir.join(if cfg!(windows) { "cloudwind-app.exe" } else { "cloudwind-app" });
        if app.exists() {
            return Ok(app);
        }
    }
    Ok(cur)
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn is_enabled() -> bool {
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ},
    };

    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let name = wide(RUN_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return false;
        }
        let mut size: u32 = 0;
        let ok = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        ) == ERROR_SUCCESS
            && size > 2;
        RegCloseKey(hkey);
        ok
    }
}

#[cfg(windows)]
pub fn set_enabled(enable: bool) -> Result<()> {
    use anyhow::bail;
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        },
    };

    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let name = wide(RUN_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        );
        if rc != ERROR_SUCCESS {
            bail!("could not open Windows startup registry key (code {rc})");
        }

        let res = if enable {
            let exe = preferred_app_exe()?;
            let is_cli = exe
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("cloudwind"));
            let cmd = if is_cli {
                format!("\"{}\" run", exe.display())
            } else {
                format!("\"{}\"", exe.display())
            };
            let val = wide(&cmd);
            let bytes = std::slice::from_raw_parts(val.as_ptr() as *const u8, val.len() * 2);
            let rc = RegSetValueExW(hkey, name.as_ptr(), 0, REG_SZ, bytes.as_ptr(), bytes.len() as u32);
            if rc != ERROR_SUCCESS {
                Err(anyhow::anyhow!("could not write startup entry (code {rc})"))
            } else {
                Ok(())
            }
        } else {
            let rc = RegDeleteValueW(hkey, name.as_ptr());
            if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
                Err(anyhow::anyhow!("could not remove startup entry (code {rc})"))
            } else {
                Ok(())
            }
        };

        RegCloseKey(hkey);
        res
    }
}

#[cfg(target_os = "macos")]
fn launch_agent() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    Ok(PathBuf::from(home).join("Library/LaunchAgents/app.slipstream.agent.plist"))
}

#[cfg(target_os = "macos")]
pub fn is_enabled() -> bool {
    launch_agent().is_ok_and(|path| path.is_file())
}

#[cfg(target_os = "macos")]
pub fn set_enabled(enable: bool, config: Option<&std::path::Path>) -> Result<()> {
    use std::{
        fs,
        io::{ErrorKind, Write},
        os::unix::fs::PermissionsExt,
    };

    let path = launch_agent()?;
    if !enable {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        };
    }
    let executable = preferred_app_exe()?;
    let executable = executable
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("launch-at-login requires a Unicode executable path"))?;
    let default_cfg = crate::default_config_path().ok();
    let custom_config = config.filter(|p| default_cfg.as_deref() != Some(*p));
    let config_str = match custom_config {
        Some(cfg) => {
            let canonical = fs::canonicalize(cfg).unwrap_or_else(|_| cfg.to_path_buf());
            Some(
                canonical
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("launch-at-login requires a Unicode config path"))?
                    .to_owned(),
            )
        }
        None => None,
    };
    let plist = build_launch_agent_plist(executable, config_str.as_deref())?;
    let dir = path.parent().expect("LaunchAgents directory");
    fs::create_dir_all(dir)?;
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    pending.write_all(plist.as_bytes())?;
    let _ = fs::set_permissions(pending.path(), fs::Permissions::from_mode(0o644));
    pending.persist(path)?;
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(value: &str) -> Result<String> {
    if value.chars().any(char::is_control) {
        anyhow::bail!("launch-at-login path contains a control character");
    }
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;"))
}

#[cfg(any(target_os = "macos", test))]
fn build_launch_agent_plist(executable: &str, config: Option<&str>) -> Result<String> {
    let executable = xml_escape(executable)?;
    let mut args = format!("        <string>{executable}</string>\n");
    if let Some(config) = config {
        let escaped = xml_escape(config)?;
        args.push_str("        <string>--config</string>\n");
        args.push_str(&format!("        <string>{escaped}</string>\n"));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
    <key>Label</key><string>app.slipstream.agent</string>
    <key>ProgramArguments</key><array>
{args}    </array>
    <key>RunAtLoad</key><true/>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
    <key>ProcessType</key><string>Interactive</string>
    <key>EnvironmentVariables</key><dict>
        <key>SLINT_DESTROY_WINDOW_ON_HIDE</key><string>1</string>
    </dict>
</dict></plist>
"#
    ))
}

#[cfg(target_os = "linux")]
fn desktop_entry() -> Result<PathBuf> {
    let directory = crate::xdg::config_home()
        .ok_or_else(|| anyhow::anyhow!("no XDG configuration directory"))?;
    Ok(directory.join("autostart/app.slipstream.agent.desktop"))
}

#[cfg(target_os = "linux")]
pub fn is_enabled() -> bool {
    let Ok(path) = desktop_entry() else {
        return false;
    };
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    desktop_entry_enabled(&contents)
}

#[cfg(any(target_os = "linux", test))]
fn desktop_entry_enabled(contents: &str) -> bool {
    let mut hidden = false;
    let mut gnome_enabled = true;
    for raw in contents.lines() {
        let line = raw.trim();
        if let Some(val) = line.strip_prefix("Hidden=") {
            hidden = val.trim().eq_ignore_ascii_case("true");
        } else if let Some(val) = line.strip_prefix("X-GNOME-Autostart-enabled=") {
            gnome_enabled = !val.trim().eq_ignore_ascii_case("false");
        }
    }
    !hidden && gnome_enabled
}

#[cfg(target_os = "linux")]
pub fn set_enabled(enable: bool, config: Option<&std::path::Path>) -> Result<()> {
    use std::{fs, io::{ErrorKind, Write}};

    let path = desktop_entry()?;
    if !enable {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        };
    }
    let executable = preferred_app_exe()?;
    let value = executable.to_str().ok_or_else(|| anyhow::anyhow!("launch at login requires a Unicode executable path"))?;
    let exec = desktop_exec(value)?;
    let args = if executable.file_name().is_some_and(|name| name == "cloudwind") { " run" } else { "" };
    let config = if let Some(config) = config {
        let config = fs::canonicalize(config)?;
        let config = config.to_str().ok_or_else(|| anyhow::anyhow!("launch at login requires a Unicode config path"))?;
        format!(" --config {}", desktop_exec(config)?)
    } else {
        String::new()
    };
    let dir = path.parent().expect("autostart directory");
    fs::create_dir_all(dir)?;
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    write!(
        pending,
        "[Desktop Entry]\nType=Application\nName=Slipstream\nComment=Clipboard shelf and LAN transfer\nIcon=app.slipstream.agent\nExec={exec}{config}{args}\nTerminal=false\nStartupNotify=false\nX-GNOME-Autostart-enabled=true\n"
    )?;
    pending.persist(path)?;
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn desktop_exec(path: &str) -> Result<String> {
    if path.contains(['\0', '\n', '\r']) {
        anyhow::bail!("executable path contains a control character");
    }
    // Escape the quoted argument, then escape backslashes for the desktop value parser.
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\\\\\"),
            '"' | '`' | '$' => { quoted.push_str("\\\\"); quoted.push(ch); }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

#[cfg(test)]
mod unix_autostart_tests {
    use super::{build_launch_agent_plist, desktop_entry_enabled, desktop_exec};

    #[test]
    fn desktop_exec_escapes_both_desktop_value_and_argument_layers() {
        assert_eq!(desktop_exec(r#"/tmp/%f $a"b\c"#).unwrap(), r#""/tmp/%%f \\$a\\"b\\\\c""#);
        assert!(desktop_exec("/tmp/first\nExec=second").is_err());
    }

    #[test]
    fn desktop_entry_enabled_respects_hidden_and_gnome_autostart_flags() {
        assert!(desktop_entry_enabled("[Desktop Entry]\nName=Slipstream\nX-GNOME-Autostart-enabled=true\n"));
        assert!(!desktop_entry_enabled("[Desktop Entry]\nHidden=true\n"));
        assert!(!desktop_entry_enabled("[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"));
    }

    #[test]
    fn macos_launch_agent_plist_starts_shelf_only_and_escapes_xml() {
        let plist = build_launch_agent_plist(
            "/Applications/Slipstream.app/Contents/MacOS/cloudwind-app",
            None,
        )
        .unwrap();
        assert!(plist.contains("<string>app.slipstream.agent</string>"));
        assert!(plist.contains("<string>/Applications/Slipstream.app/Contents/MacOS/cloudwind-app</string>"));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(plist.contains("<key>LimitLoadToSessionType</key><string>Aqua</string>"));
        assert!(plist.contains("<key>ProcessType</key><string>Interactive</string>"));
        assert!(!plist.contains("--open"), "login item must never open the desktop window");
        assert!(!plist.contains("--config"));

        let scratch = build_launch_agent_plist(
            "/tmp/A&B/cloudwind-app",
            Some("/tmp/a<b/config.json"),
        )
        .unwrap();
        assert!(scratch.contains("/tmp/A&amp;B/cloudwind-app"));
        assert!(scratch.contains("<string>--config</string>"));
        assert!(scratch.contains("/tmp/a&lt;b/config.json"));
        assert!(build_launch_agent_plist("/tmp/bad\npath", None).is_err());
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn set_enabled(_enable: bool) -> Result<()> {
    anyhow::bail!("start-at-login is unavailable on this platform")
}
