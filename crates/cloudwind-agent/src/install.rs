//! Per-user Windows app installation:
//! - Copies `cloudwind-app.exe` and `cloudwind.exe` to `%LOCALAPPDATA%\Programs\Cloudwind\`
//! - Creates a Start Menu shortcut (`Slipstream`) with the embedded app icon
//! - Registers in Windows Settings -> Apps -> Installed apps (`HKCU\...\Uninstall\Cloudwind`)
//! - Zero admin privileges required.

use std::path::PathBuf;

#[cfg(windows)]
use anyhow::Context;
use anyhow::Result;

pub fn install_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("Cloudwind"))
}

#[cfg(windows)]
pub(crate) fn setup_app_exe() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{94759D5B-ADB8-4112-A5F7-8CFF930C4C2F}_is1");
    let value = wide("InstallLocation");
    let mut buffer = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ,
            std::ptr::null_mut(), buffer.as_mut_ptr().cast(), &mut bytes)
    };
    if result != 0 || bytes <= 2 {
        return None;
    }
    use std::os::windows::ffi::OsStringExt;
    let dir = std::ffi::OsString::from_wide(&buffer[..bytes as usize / 2 - 1]);
    let app = PathBuf::from(dir).join("cloudwind-app.exe");
    app.is_file().then_some(app)
}

pub fn installed_app_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(app) = setup_app_exe() {
        return Some(app);
    }
    install_dir().map(|d| d.join("cloudwind-app.exe"))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn start_menu_shortcut() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Perch.lnk"))
}

/// The app had other names before.
#[cfg(windows)]
fn remove_old_shortcuts(lnk: &std::path::Path) {
    for name in ["Cloudwind.lnk", "Slipstream.lnk"] {
        let _ = std::fs::remove_file(lnk.with_file_name(name));
    }
}

pub fn is_installed() -> bool {
    installed_app_exe().is_some_and(|p| p.exists())
}

#[cfg(windows)]
pub fn install(enable_autostart: bool, lan_port: u16) -> Result<Option<String>> {
    use std::fs;
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{RegCloseKey, RegCreateKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE},
    };

    if let Some(app) = setup_app_exe() {
        let dir = app.parent().context("installed executable has no parent directory")?;
        if let Some(lnk) = start_menu_shortcut() {
            if let Some(parent) = lnk.parent() {
                fs::create_dir_all(parent)?;
            }
            create_shortcut(&lnk, &app, "", dir, "Perch")?;
            remove_old_shortcuts(&lnk);
        }
        if enable_autostart {
            crate::autostart::set_enabled(true)?;
        }
        return Ok(None);
    }
    let dir = install_dir().context("LOCALAPPDATA not set")?;
    fs::create_dir_all(&dir)?;

    let cur_exe = std::env::current_exe()?;
    let src_dir = cur_exe.parent().context("current executable has no parent directory")?;

    let src_app = src_dir.join("cloudwind-app.exe");
    let src_cli = src_dir.join("cloudwind.exe");
    let src_desktop = src_dir.join("cloudwind-desktop.exe");
    if !src_app.exists() {
        anyhow::bail!("{} not found; build with `cargo build --release -p cloudwind-agent` first", src_app.display());
    }

    let dst_app = dir.join("cloudwind-app.exe");
    let dst_cli = dir.join("cloudwind.exe");
    let dst_desktop = dir.join("cloudwind-desktop.exe");

    copy_replacing(&src_app, &dst_app)?;
    if src_cli.exists() {
        copy_replacing(&src_cli, &dst_cli)?;
    }
    if src_desktop.exists() {
        copy_replacing(&src_desktop, &dst_desktop)?;
    }

    // Create Start Menu shortcut pointing to `cloudwind-app.exe` (background agent and shelf only).
    if let Some(lnk) = start_menu_shortcut() {
        if let Some(parent) = lnk.parent() {
            let _ = fs::create_dir_all(parent);
        }
        create_shortcut(&lnk, &dst_app, "", &dir, "Perch")?;
        remove_old_shortcuts(&lnk);
    }

    // Register in Windows "Installed apps" (HKCU Uninstall key)
    let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Cloudwind");
    let mut hkey: HKEY = std::ptr::null_mut();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if rc == ERROR_SUCCESS {
        let uninstall_cmd = if dst_cli.exists() {
            format!("\"{}\" uninstall", dst_cli.display())
        } else {
            format!("\"{}\" --uninstall", dst_app.display())
        };
        let size_kb = ((fs::metadata(&dst_app).map(|m| m.len()).unwrap_or(0)
            + fs::metadata(&dst_cli).map(|m| m.len()).unwrap_or(0)
            + fs::metadata(&dst_desktop).map(|m| m.len()).unwrap_or(0))
            / 1024) as u32;

        set_reg_sz(hkey, "DisplayName", "Perch");
        set_reg_sz(hkey, "DisplayVersion", env!("CARGO_PKG_VERSION"));
        set_reg_sz(hkey, "Publisher", "Perch");
        set_reg_sz(hkey, "DisplayIcon", &format!("{},0", dst_app.display()));
        set_reg_sz(hkey, "InstallLocation", &dir.display().to_string());
        set_reg_sz(hkey, "UninstallString", &uninstall_cmd);
        set_reg_dword(hkey, "EstimatedSize", size_kb);
        set_reg_dword(hkey, "NoModify", 1);
        set_reg_dword(hkey, "NoRepair", 1);
        unsafe { RegCloseKey(hkey) };
    }

    if enable_autostart {
        crate::autostart::set_enabled(true)?;
    }

    println!("Installed Perch to {}", dir.display());
    println!("Start Menu: Search for \"Perch\" to launch.");
    if enable_autostart {
        println!("Startup: Enabled (Perch will start quietly in the tray when Windows starts).");
    }
    let warning = (!allow_private_lan(&dst_app, lan_port)).then(|| {
        format!(
            "Phone transfers still need firewall access. As an administrator, open Windows Defender Firewall with Advanced Security > Inbound Rules > New Rule > Custom. Select {}, TCP local port {lan_port}, remote IP Local subnet, Allow the connection, and Private only.",
            dst_app.display()
        )
    });
    Ok(warning)
}

#[cfg(windows)]
fn allow_private_lan(program: &std::path::Path, port: u16) -> bool {
    let rule = format!("name=Cloudwind LAN ({})", program.display());
    let app = format!("program={}", program.display());
    let port = format!("localport={port}");
    let _ = firewall_rule("delete", &[&rule, &app]);
    firewall_rule(
        "add",
        &[&rule, &app, &port, "dir=in", "action=allow", "protocol=TCP", "profile=private", "remoteip=localsubnet"],
    )
}

#[cfg(windows)]
fn firewall_rule(verb: &str, args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let Some(system_dir) = std::env::var_os("SystemRoot") else { return false };
    std::process::Command::new(PathBuf::from(system_dir).join("System32/netsh.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .args(["advfirewall", "firewall", verb, "rule"])
        .args(args)
        .output()
        .is_ok_and(|result| result.status.success())
}

#[cfg(windows)]
pub fn uninstall() -> Result<()> {
    use std::fs;
    use windows_sys::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};

    let _ = crate::autostart::set_enabled(false);
    if let Some(lnk) = start_menu_shortcut() {
        remove_old_shortcuts(&lnk);
        let _ = fs::remove_file(lnk);
    }
    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Cloudwind");
        RegDeleteKeyW(HKEY_CURRENT_USER, subkey.as_ptr());
    }
    if let Some(dir) = install_dir() {
        if dir.exists() {
            let app = dir.join("cloudwind-app.exe");
            let rule = format!("name=Cloudwind LAN ({})", app.display());
            let program = format!("program={}", app.display());
            let _ = firewall_rule("delete", &[&rule, &program]);
            let _ = fs::remove_file(app);
            let _ = fs::remove_file(dir.join("cloudwind.exe"));
            let _ = fs::remove_file(dir.join("cloudwind-desktop.exe"));
            let _ = fs::remove_dir(&dir);
        }
    }
    println!("Uninstalled Perch app shortcuts and startup entry. Your photos and config were NOT touched.");
    Ok(())
}

#[cfg(windows)]
fn copy_replacing(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    if src == dst {
        return Ok(());
    }
    // If the target exe is currently running, Windows allows renaming it aside before copying the new one.
    if dst.exists() {
        let old = dst.with_extension("old.exe");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(dst, &old);
    }
    std::fs::copy(src, dst)
        .with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
    Ok(())
}

#[cfg(windows)]
fn create_shortcut(
    lnk: &std::path::Path,
    target: &std::path::Path,
    args: &str,
    work_dir: &std::path::Path,
    desc: &str,
) -> Result<()> {
    let esc = |s: &str| s.replace('\'', "''");
    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut('{}'); \
         $s.TargetPath = '{}'; \
         $s.Arguments = '{}'; \
         $s.WorkingDirectory = '{}'; \
         $s.IconLocation = '{},0'; \
         $s.Description = '{}'; \
         $s.Save()",
        esc(&lnk.display().to_string()),
        esc(&target.display().to_string()),
        esc(args),
        esc(&work_dir.display().to_string()),
        esc(&target.display().to_string()),
        esc(desc),
    );
    let system_dir = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let powershell =
        PathBuf::from(system_dir).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let status = std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
        .status()
        .context("creating Start Menu shortcut")?;
    if !status.success() {
        anyhow::bail!("failed to create Start Menu shortcut");
    }
    Ok(())
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn set_reg_sz(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str, value: &str) {
    use windows_sys::Win32::System::Registry::{RegSetValueExW, REG_SZ};
    let n = wide(name);
    let v = wide(value);
    unsafe {
        let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
        RegSetValueExW(hkey, n.as_ptr(), 0, REG_SZ, bytes.as_ptr(), bytes.len() as u32);
    }
}

#[cfg(windows)]
fn set_reg_dword(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str, value: u32) {
    use windows_sys::Win32::System::Registry::{RegSetValueExW, REG_DWORD};
    let n = wide(name);
    unsafe {
        let bytes = value.to_le_bytes();
        RegSetValueExW(hkey, n.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), bytes.len() as u32);
    }
}

#[cfg(not(windows))]
pub fn install(_enable_autostart: bool, _lan_port: u16) -> Result<Option<String>> {
    anyhow::bail!("app installation is currently implemented for Windows")
}

#[cfg(not(windows))]
pub fn uninstall() -> Result<()> {
    anyhow::bail!("app uninstallation is currently implemented for Windows")
}
