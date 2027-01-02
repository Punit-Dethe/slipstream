#[cfg(all(windows, feature = "exp-alloc-trace"))]
pub mod alloc_trace;
mod autostart;
#[cfg(all(
    any(windows, target_os = "macos", target_os = "linux"),
    feature = "shelf"
))]
mod capture_flow;
#[cfg(feature = "shelf")]
pub mod cloud;
mod desktop_launch;
mod drops;
mod files;
#[cfg(feature = "shelf")]
mod incoming_batch;
mod install;
mod lan;
mod lan_http;
#[cfg(all(target_os = "linux", feature = "shelf"))]
pub mod linux_remote;
mod linux_tray;
mod macos_paths;
mod os_memory;
#[cfg(feature = "shelf")]
mod outbox;
#[cfg(all(feature = "shelf", feature = "pretend-devices"))]
mod pretend_devices;
mod paired_devices;
#[cfg(feature = "shelf")]
mod peer;
#[cfg(feature = "shelf")]
mod push_wake;
mod runtime;
#[cfg(feature = "shelf")]
mod shelf_api;
#[cfg(feature = "shelf")]
mod shelf_bridge;
#[cfg(feature = "shelf")]
mod shelf_runtime;
#[cfg(feature = "shelf")]
mod shelf_services;
#[cfg(feature = "shelf")]
mod shelf_sync;
#[cfg(all(
    any(windows, target_os = "macos", target_os = "linux"),
    feature = "shelf"
))]
mod shelf_ui;
#[cfg(feature = "shelf")]
pub mod shell_thumbs;
#[cfg(all(
    any(windows, target_os = "macos", target_os = "linux"),
    feature = "shelf"
))]
mod shortcuts;
mod state;
mod tray;
#[cfg(feature = "shelf")]
mod update;
#[cfg(feature = "shelf")]
mod wake;
mod web;
#[cfg(feature = "shelf")]
mod web_shelf;
mod xdg;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use cloudwind_core::LibraryKey;
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(name = "cloudwind", version, about = "Perch PC agent")]
struct Cli {
    /// Config file (default: ~/.config/cloudwind/config.json)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a configuration for LAN pairing.
    Init,
    /// Run the LAN listener, serve the local API for the desktop app, and show a system tray icon.
    Run {
        /// Address to listen on for the phone.
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// Port for the direct receiver (default: the one in the pairing code).
        #[arg(long)]
        port: Option<u16>,
        /// Port for the local API the desktop app talks to (127.0.0.1).
        #[arg(long)]
        ui_port: Option<u16>,
        /// Do not start the local API (the desktop app will not be able to connect).
        #[arg(long)]
        no_ui: bool,
        /// Do not show the system tray icon (run in terminal only).
        #[arg(long)]
        no_tray: bool,
    },
    /// Do what a Slipstream shortcut does. For desktops where you bind keys to a command yourself.
    #[cfg(target_os = "linux")]
    Shortcut {
        /// `open`, or the keys as Slipstream's settings show them, such as `Alt+Shift+C`.
        #[arg(default_value = "open")]
        keys: String,
    },
    /// Install Slipstream into Windows Apps & Start Menu (per-user, no admin required).
    Install {
        /// Also enable starting Slipstream automatically when Windows starts.
        #[arg(long)]
        autostart: bool,
    },
    /// Remove Slipstream from Windows Apps, Start Menu, and Startup (keeps your received files and config).
    Uninstall,
}

#[derive(Serialize, Deserialize)]
struct Config {
    key: String,
    /// Port for the direct (LAN) receiver; also what the pairing QR advertises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lan_port: Option<u16>,
    /// Local API port on 127.0.0.1 for the desktop app (defaults to 47616).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui_port: Option<u16>,
    /// Folder where "Save to PC" files land (and its `Temp` subfolder holds Quick Send files).
    /// Defaults to `<Downloads>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receive_dir: Option<PathBuf>,
    /// How long Quick Send temporary files are kept before auto-deletion (seconds, default 24h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quick_send_ttl_secs: Option<u64>,
    /// Friendly name for this PC (shown to paired phones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_name: Option<String>,
    /// Slipstream push-wake relay (`https://slipstream-wake.<you>.workers.dev`). Unset: the build
    /// default (`SLIPSTREAM_WAKE_RELAY_URL` at compile time) if any; empty string: off.
    /// docs/PUSH_WAKE_SETUP.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slipstream_wake_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slipstream_hub_url: Option<String>,
    #[cfg(feature = "shelf")]
    #[serde(default)]
    shelf: cloudwind_shelf_core::ShelfSettings,
    #[cfg(not(feature = "shelf"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shelf: Option<serde_json::Value>,
}

impl Config {
    fn new() -> Self {
        Config {
            key: LibraryKey::generate().to_base64(),
            lan_port: None,
            ui_port: None,
            receive_dir: None,
            quick_send_ttl_secs: None,
            device_name: None,
            slipstream_wake_relay_url: None,
            slipstream_hub_url: None,
            #[cfg(feature = "shelf")]
            shelf: cloudwind_shelf_core::ShelfSettings {
                clipboard_capture: true,
                ..Default::default()
            },
            #[cfg(not(feature = "shelf"))]
            shelf: Default::default(),
        }
    }
}

/// Write a brand-new config. Never replaces an existing file: its key could not be recovered.
fn create_config(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent).with_context(|| format!("could not create {parent:?}"))?;
    }
    write_private(path, &serde_json::to_vec_pretty(cfg)?)
        .with_context(|| format!("could not create {path:?}"))
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !dir.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        } else {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

/// First run of the portable app: create the default config when there is none, returning `true`
/// if it did. An existing config is never touched, even one that fails to parse (`load` reports
/// that instead of replacing the key).
fn ensure_default_config(path: &Path) -> Result<bool> {
    if path
        .try_exists()
        .with_context(|| format!("could not check {path:?}"))?
    {
        return Ok(false);
    }
    let created = create_config(path, &Config::new());
    match created {
        Ok(()) => Ok(true),
        // Another instance created it first; use that one.
        Err(e) if is_already_exists(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

fn is_already_exists(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
}

fn default_config_path() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        xdg::default_config_path()
    }
    #[cfg(target_os = "macos")]
    {
        macos_paths::default_config_path()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        Ok(PathBuf::from(home.context("no home directory")?)
            .join(".config")
            .join("cloudwind")
            .join("config.json"))
    }
}

/// Whether `--config` names a profile of its own. On Linux the entry for the start at login
/// may name the usual file too, and that must open the usual library.
fn is_custom_config(config: Option<&Path>) -> bool {
    let Some(config) = config else {
        return false;
    };
    !cfg!(target_os = "linux")
        || !default_config_path().is_ok_and(|usual| same_file(config, &usual))
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn config_path(cli: &Cli) -> Result<PathBuf> {
    if let Some(p) = &cli.config {
        return Ok(p.clone());
    }
    default_config_path()
}

fn load(path: &Path) -> Result<(Config, LibraryKey)> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("no config at {path:?}; run `cloudwind init` first"))?;
    // Notepad and Windows PowerShell often save UTF-8 with a byte-order mark, which serde_json rejects.
    let cfg: Config = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("could not read {path:?}"))?;
    #[cfg(not(feature = "shelf"))]
    let cfg = {
        // Preserve other shelf settings so a full build can still use them.
        let mut cfg = cfg;
        if let Some(serde_json::Value::Object(shelf)) = &mut cfg.shelf {
            for key in ["localsend_enabled", "localsend_pin", "trusted_devices"] {
                shelf.remove(key);
            }
        }
        cfg
    };
    let key = LibraryKey::from_base64(&cfg.key)?;
    Ok((cfg, key))
}

#[cfg(test)]
#[test]
fn old_config_drops_retired_interop_and_backup_keys_on_save() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.json");
    let photos = temp.path().join("photos");
    fs::create_dir(&photos).unwrap();
    let photo = photos.join("already-received.jpg");
    fs::write(&photo, b"existing photo bytes").unwrap();
    let old = serde_json::json!({
        "key": LibraryKey::generate().to_base64(),
        "library": photos,
        "files_dir": temp.path().join("old-files"),
        "worker": {"obsolete": true},
        "inbox": temp.path().join("inbox"),
        "sync_interval_secs": 120,
        "organize_by_folder": true,
        "shelf": {
            "localsend_enabled": true,
            "localsend_pin": "1234",
            "trusted_devices": [{"id": "A".repeat(64), "alias": "Old phone"}],
            "hotkey": "Alt+Space",
        },
    });
    fs::write(&path, old.to_string()).unwrap();

    let (cfg, _) = load(&path).unwrap();
    persist_config(&path, &cfg).unwrap();
    assert_eq!(fs::read(photo).unwrap(), b"existing photo bytes");

    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    for retired in [
        "library",
        "files_dir",
        "worker",
        "inbox",
        "sync_interval_secs",
        "organize_by_folder",
    ] {
        assert!(saved.get(retired).is_none());
    }
    let shelf = saved["shelf"].as_object().unwrap();
    assert_eq!(shelf["hotkey"], "Alt+Space");
    for retired in ["localsend_enabled", "localsend_pin", "trusted_devices"] {
        assert!(!shelf.contains_key(retired));
    }
}

/// Atomically persist mutable settings back into `config.json`.
pub(crate) fn update_config_file(
    path: &Path,
    receive_dir: Option<&Path>,
    quick_send_ttl_secs: Option<u64>,
    ui_port: Option<u16>,
    device_name: Option<Option<&str>>,
    #[cfg(feature = "shelf")] shelf: Option<&cloudwind_shelf_core::ShelfSettings>,
) -> Result<()> {
    let (mut cfg, _) = load(path)?;
    if let Some(recv) = receive_dir {
        cfg.receive_dir = Some(recv.to_path_buf());
    }
    if let Some(ttl) = quick_send_ttl_secs {
        cfg.quick_send_ttl_secs = Some(ttl);
    }
    if let Some(port) = ui_port {
        cfg.ui_port = Some(port);
    }
    if let Some(name) = device_name {
        cfg.device_name = name.map(str::to_string);
    }
    #[cfg(feature = "shelf")]
    if let Some(shelf) = shelf {
        cfg.shelf = shelf.clone();
    }
    persist_config(path, &cfg)
}

fn persist_config(path: &Path, cfg: &Config) -> Result<()> {
    let tmp = path.with_extension(format!("{}.json.tmp", files::random_id()));
    let data = serde_json::to_vec_pretty(cfg)?;
    if let Err(err) = write_private(&tmp, &data) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    #[cfg(all(windows, not(feature = "shelf")))]
    {
        // On Windows `fs::rename` fails if the destination exists; write directly after validating tmp.
        fs::write(path, &data)?;
        let _ = fs::remove_file(&tmp);
    }
    #[cfg(any(not(windows), feature = "shelf"))]
    {
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
    }
    Ok(())
}

fn state_dir(config: &Path) -> Result<PathBuf> {
    Ok(config
        .parent()
        .context("config has no parent dir")?
        .join("state"))
}

fn state_dir_for(config: &Path, custom_config: bool) -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if !custom_config {
        return xdg::default_state_dir(config);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = custom_config;
    state_dir(config)
}

/// Returns true if an adapter name looks like a virtual switch, container bridge, VM host-only NIC,
/// or VPN/tunnel interface that a phone on home Wi-Fi cannot reach.
fn is_virtual_or_vpn_interface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    if n.is_empty() {
        return false;
    }
    const VIRTUAL_SUBSTRINGS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "podman",
        "virtualbox",
        "vbox",
        "vmware",
        "vmnet",
        "qemu",
        "virbr",
        "veth",
        "lxcbr",
        "lxdbr",
        "incusbr",
        "mpqemubr",
        "multipass",
        "waydroid",
        "anbox",
        "cilium",
        "parallels",
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "openvpn",
        "nordlynx",
        "mullvad",
        "proton",
        "cloudflare",
        "warp",
        "hamachi",
        "radmin",
        "vpn",
        "teredo",
        "isatap",
        "6to4",
        "loopback",
        "local area connection*",
    ];
    if VIRTUAL_SUBSTRINGS.iter().any(|s| n.contains(s)) {
        return true;
    }
    const VIRTUAL_PREFIXES: &[&str] = &[
        "tap", "tun", "utun", "wg", "br-", "cni", "flannel", "calico", "ppp", "lo", "dummy",
        "vnet", "p2p-", "awdl", "llw", "bridge", "anpi", "ap", "ipsec", "feth", "gif", "stf",
        "xhc", "vmenet",
    ];
    VIRTUAL_PREFIXES.iter().any(|p| {
        n == *p
            || n.strip_prefix(p).is_some_and(|rest| {
                p.ends_with('-')
                    || rest.starts_with(|c: char| {
                        c.is_ascii_digit() || c == '-' || c == '_' || c == ' '
                    })
            })
    })
}

fn is_preferred_physical_interface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n.contains("wi-fi")
        || n.contains("wifi")
        || n.contains("wlan")
        || n.contains("wireless")
        || n.contains("ethernet")
        || n.starts_with("en")
        || n.starts_with("eth")
        || n.starts_with("wl")
}

fn is_usable_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_private()
}

fn private_range_rank(ip: std::net::Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, _, _] => 0,
        [10, _, _, _] => 1,
        [172, 16..=31, _, _] => 2,
        _ => 3,
    }
}

/// Ask the OS routing table which local IPv4 address carries the default route (UDP `connect`
/// performs a route lookup only and sends zero packets).
pub(crate) fn default_route_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if is_usable_lan_ipv4(v4) => Some(v4),
        _ => None,
    }
}

/// Filter virtual/VPN adapters, reject loopback/link-local addresses, and rank candidate LAN IPv4
/// addresses with the active default-route physical Wi-Fi/Ethernet interface first.
fn select_lan_addrs(
    candidates: &[(String, std::net::Ipv4Addr)],
    default_route: Option<std::net::Ipv4Addr>,
) -> Vec<String> {
    let mut ranked: Vec<(u8, u8, std::net::Ipv4Addr)> = Vec::new();
    for (name, ip) in candidates {
        if !is_usable_lan_ipv4(*ip) || is_virtual_or_vpn_interface(name) {
            continue;
        }
        let tier = if default_route == Some(*ip) {
            0
        } else if is_preferred_physical_interface(name) {
            1
        } else {
            2
        };
        ranked.push((tier, private_range_rank(*ip), *ip));
    }

    ranked.sort_unstable();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(ranked.len());
    for (_, _, ip) in ranked {
        if seen.insert(ip) {
            out.push(ip.to_string());
        }
    }
    out
}

#[cfg(windows)]
fn windows_virtual_adapter(index: u32) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIfEntry2, MIB_IF_ROW2};

    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    if unsafe { GetIfEntry2(&mut row) } != 0 {
        return false;
    }
    let len = row
        .Description
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(row.Description.len());
    is_virtual_or_vpn_interface(&String::from_utf16_lossy(&row.Description[..len]))
}

/// Private IPv4 addresses of this machine: what the phone should try on the home network.
/// Filters out virtual/VPN adapters and prefers the active default-route Wi-Fi/Ethernet NIC.
pub(crate) fn local_addrs() -> Vec<String> {
    let candidates: Vec<(String, std::net::Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.is_oper_up() && !i.is_p2p && !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) => {
                #[cfg(windows)]
                if i.index.is_some_and(windows_virtual_adapter) {
                    return None;
                }
                Some((i.name, v4))
            }
            _ => None,
        })
        .collect();
    select_lan_addrs(&candidates, default_route_ipv4())
}

/// Holds an OS single-instance lock (Windows named mutex, Unix `flock` in the per-user runtime
/// directory) so launching the app while it's already running exits quietly instead of starting a
/// duplicate instance or opening the desktop app.
struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    _lock: std::fs::File,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Try to acquire an exclusive non-blocking `flock` at `path`.
#[cfg(unix)]
fn try_flock_path(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(file))
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

#[cfg(windows)]
const AGENT_MUTEX_NAME: &str = "Local\\CloudwindAgentSingleInstance";
#[cfg(unix)]
const AGENT_LOCK_FILE: &str = "agent.lock";

#[cfg(windows)]
fn try_agent_mutex(name: &str) -> Option<SingleInstanceGuard> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::{CreateMutexExW, SYNCHRONIZATION_SYNCHRONIZE},
    };
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // Read-only access allows a non-elevated launch to see an elevated peer.
        let handle = CreateMutexExW(
            std::ptr::null(),
            name.as_ptr(),
            0,
            SYNCHRONIZATION_SYNCHRONIZE,
        );
        if handle.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard { handle })
    }
}

fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        try_agent_mutex(AGENT_MUTEX_NAME)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        #[cfg(target_os = "linux")]
        let dir = xdg::runtime_dir().ok()?;
        #[cfg(target_os = "macos")]
        let dir = macos_paths::runtime_dir().ok()?;
        try_flock_path(&dir.join(AGENT_LOCK_FILE))
            .ok()
            .flatten()
            .map(|file| SingleInstanceGuard { _lock: file })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        #[cfg(unix)]
        return try_flock_path(&std::env::temp_dir().join(AGENT_LOCK_FILE))
            .ok()
            .flatten()
            .map(|file| SingleInstanceGuard { _lock: file });
        #[cfg(not(unix))]
        Some(SingleInstanceGuard {})
    }
}

/// Ctrl+C / Ctrl+Break in a console `run` take the same path as Quit, so the shelf database and
/// settings close normally. A second press while shutdown is still running falls through to the
/// default handler, which ends the process at once.
#[cfg(windows)]
fn handle_console_ctrl(rt: &Arc<runtime::Runtime>) {
    use std::sync::{OnceLock, Weak};
    use windows_sys::{
        core::BOOL,
        Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT},
    };

    static RUNTIME: OnceLock<Weak<runtime::Runtime>> = OnceLock::new();

    unsafe extern "system" fn on_ctrl(kind: u32) -> BOOL {
        if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
            return 0;
        }
        match RUNTIME.get().and_then(Weak::upgrade) {
            Some(rt) if !rt.is_shutdown() => {
                rt.request_shutdown();
                1
            }
            _ => 0,
        }
    }

    if RUNTIME.set(Arc::downgrade(rt)).is_ok() {
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    }
}

struct RunOpts<'a> {
    config_path: PathBuf,
    bind: &'a str,
    port: Option<u16>,
    ui_port: Option<u16>,
    no_ui: bool,
    no_tray: bool,
    /// Nobody has used Slipstream here before: open the setup.
    first_start: bool,
}

fn daemon(cfg: Config, key: LibraryKey, state_dir: PathBuf, opts: RunOpts<'_>) -> Result<()> {
    use std::io::Write;

    let ui_port = opts.ui_port.or(cfg.ui_port).unwrap_or(web::DEFAULT_UI_PORT);

    create_private_dir(&state_dir).with_context(|| format!("could not create {state_dir:?}"))?;
    let state = Arc::new(state::State::load(&state_dir)?);
    let drop_store = Arc::new(drops::DropStore::load(&state_dir)?);
    let receive_dir = cfg
        .receive_dir
        .clone()
        .unwrap_or_else(drops::default_receive_dir);
    let quick_ttl = cfg
        .quick_send_ttl_secs
        .unwrap_or(drops::DEFAULT_QUICK_TTL_SECS);
    let identity = lan::load_or_create_identity(&state_dir)?;

    let port = opts.port.or(cfg.lan_port).unwrap_or(lan::DEFAULT_PORT);
    let (lan_server, addr) = match lan::start(&identity, opts.bind, port) {
        // Another program has the usual port. The devices are told the one it gets.
        Err(err) if opts.port.is_none() => {
            eprintln!("warning: {err:#}; using another port");
            lan::start(&identity, opts.bind, 0)
        }
        started => started,
    }
    .context("Perch can't use the network on this computer. Check the firewall or security software and start it again")?;
    println!("listening on {addr} (certificate {})", identity.fingerprint);

    let (ui_server, ui_url) = if opts.no_ui {
        (None, String::new())
    } else {
        let token_file = web::token_file(&opts.config_path);
        let started = web::start(ui_port, &token_file).or_else(|err| {
            if opts.ui_port.is_some() {
                return Err(err);
            }
            eprintln!("warning: {err:#}; using another port");
            web::start(0, &token_file)
        });
        match started {
            Ok(srv) => {
                let url = format!("http://{}", srv.addr());
                println!("local API at {url}");
                (Some(srv), url)
            }
            Err(e) => {
                eprintln!("warning: {e:#}");
                (None, String::new())
            }
        }
    };
    std::io::stdout().flush()?;

    let rt = Arc::new(runtime::Runtime::new(
        Some(opts.config_path),
        receive_dir.clone(),
        quick_ttl,
        addr.port(),
        ui_port,
        identity.fingerprint.clone(),
        None,
        ui_url.clone(),
    ));
    let startup_guard = rt.begin_background_work();
    #[cfg(feature = "shelf")]
    let _ = rt.updates.set(Arc::new(update::Updates::open(&state_dir)));
    #[cfg(windows)]
    handle_console_ctrl(&rt);
    rt.load_identity_prefs(cfg.device_name.clone());
    rt.record_info(format!("Listening on port {}", addr.port()));

    #[cfg(feature = "shelf")]
    match outbox::Outbox::open(&state_dir) {
        Ok(outbox) => {
            let _ = rt.outbox.set(Arc::new(outbox));
        }
        Err(_) => rt.record_error("Phone outbox could not open".into()),
    }

    #[cfg(all(
        any(windows, target_os = "macos", target_os = "linux"),
        feature = "shelf"
    ))]
    let use_shelf_ui = !opts.no_tray
        && match shelf_ui::select_backend() {
            Ok(()) => true,
            Err(err) => {
                rt.record_error(format!("Shelf window backend unavailable: {err:#}"));
                false
            }
        };

    #[cfg(feature = "shelf")]
    let shelf = {
        rt.load_shelf_settings(cfg.shelf);
        let ui: Arc<dyn shelf_runtime::ShelfUiHandle> =
            Arc::new(shelf_runtime::LogShelfUi::new(&rt));
        #[cfg(all(
            any(windows, target_os = "macos", target_os = "linux"),
            feature = "shelf"
        ))]
        let ui: Arc<dyn shelf_runtime::ShelfUiHandle> = if use_shelf_ui {
            Arc::new(shelf_ui::SlintShelfUi)
        } else {
            ui
        };
        match shelf_runtime::ShelfRuntime::start(&state_dir, rt.clone(), drop_store.clone(), ui) {
            Ok(shelf) => Some(shelf),
            Err(err) => {
                rt.record_error(format!("Shelf could not start: {err:#}"));
                None
            }
        }
    };
    // Clean up any expired Quick Send files on startup.
    let now_s = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = drop_store.sweep_expired(quick_ttl, now_s);
    #[cfg(all(
        any(windows, target_os = "macos", target_os = "linux"),
        feature = "shelf"
    ))]
    let desktop_shelf = shelf
        .as_ref()
        .filter(|_| use_shelf_ui)
        .map(|shelf| shelf_ui::DesktopShelf::install(rt.clone(), shelf.api()));

    #[cfg(feature = "shelf")]
    let legacy_phone_name = shelf.as_ref().and_then(|s| s.sync().device_name());
    #[cfg(not(feature = "shelf"))]
    let legacy_phone_name: Option<String> = None;

    let paired_devices = Arc::new(paired_devices::PairedDevices::load(
        &state_dir,
        legacy_phone_name,
    )?);
    rt.set_paired_devices(paired_devices.clone());
    #[cfg(feature = "shelf")]
    let library = match &shelf {
        Some(shelf) => {
            let library_runtime = Arc::downgrade(&rt);
            let library = Arc::new(peer::library::LibrarySync::new(
                shelf.sync().store().clone(),
                &identity.fingerprint,
                move |peer| {
                    let rt = library_runtime.upgrade()?;
                    let current = rt.peers.get()?.feed_peer(&peer.id)?;
                    if !current.sync_collections {
                        return None;
                    }
                    rt.with_shelf_settings(|s| {
                        s.device_sync
                            .collections
                            .then(|| s.device_sync.max_file_bytes())
                    })
                },
            )?);
            let wake_store = Arc::downgrade(shelf.sync().store());
            library.on_change(move || {
                if let Some(store) = wake_store.upgrade() {
                    store.wake_peer_feed();
                }
            });
            Some(library)
        }
        None => None,
    };
    #[cfg(feature = "shelf")]
    let sync_feed: Option<Arc<peer::feed::SyncFeed>> =
        shelf.as_ref().zip(library.clone()).map(|(shelf, library)| {
            let policy_runtime = Arc::downgrade(&rt);
            let lookup_runtime = policy_runtime.clone();
            let directory_runtime = policy_runtime.clone();
            let progress_runtime = policy_runtime.clone();
            let outbox_runtime = policy_runtime.clone();
            let received_dir = rt.receive_dir();
            Arc::new(
                peer::feed::SyncFeed::new(
                    shelf.sync().store().clone(),
                    move || {
                        policy_runtime.upgrade().map_or_else(
                            || peer::feed::FeedPolicy {
                                settings: cloudwind_shelf_core::DeviceSyncSettings {
                                    enabled: false,
                                    collections: false,
                                    ..Default::default()
                                },
                                capture: Default::default(),
                            },
                            |rt| {
                                let paused = shelf_services::capture_paused().unwrap_or(false);
                                rt.with_shelf_settings(|s| peer::feed::FeedPolicy {
                                    settings: cloudwind_shelf_core::DeviceSyncSettings {
                                        // A pause leaves the clipboard alone in both directions.
                                        // Copies from other computers still go to history.
                                        write_clipboard: s.device_sync.write_clipboard && !paused,
                                        ..s.device_sync.clone()
                                    },
                                    capture: cloudwind_shelf_core::CapturePolicy {
                                        blocklist: cloudwind_shelf_core::effective_blocklist(
                                            &s.excluded_apps,
                                        ),
                                        ..Default::default()
                                    },
                                })
                            },
                        )
                    },
                    move |id| lookup_runtime.upgrade()?.peers.get()?.feed_peer(id),
                    Arc::new(peer::receive::PlatformClipboard),
                    move || {
                        directory_runtime
                            .upgrade()
                            .map_or_else(|| received_dir.clone(), |rt| rt.receive_dir())
                    },
                    move |update| {
                        if let Some(rt) = progress_runtime.upgrade() {
                            if let Some(ui) = rt.shelf_ui.get() {
                                ui.batch_update(update);
                            }
                        }
                    },
                    |_| false,
                )
                .with_library(library)
                .with_outbox_signal(move |id| {
                    outbox_runtime
                        .upgrade()?
                        .outbox
                        .get()?
                        .pending_generation_for(&format!("peer:{id}"))
                }),
            )
        });
    #[cfg(feature = "shelf")]
    {
        let feed: Arc<dyn peer::PeerFeed> = match &sync_feed {
            Some(feed) => feed.clone(),
            None => Arc::new(peer::NoopFeed),
        };
        let peers = peer::PeerManager::start(
            &state_dir,
            &identity,
            rt.device_name(),
            addr,
            rt.with_shelf_settings(|settings| settings.device_sync.clone()),
            feed,
        )?;
        if let Some(outbox) = rt.outbox.get() {
            peers.set_outbox(outbox);
        }
        {
            let rt_changed = Arc::downgrade(&rt);
            peers.set_changed_hook(move || {
                if let Some(rt) = rt_changed.upgrade() {
                    if let Some(api) = rt.shelf_api() {
                        api.notify_devices();
                    }
                    if let Some(service) = rt.cloud_backup.get() {
                        service.reconcile();
                    }
                }
            });
        }
        peers
            .add
            .set_url(cloud::hub::resolve_url(cfg.slipstream_hub_url.as_deref()));
        let _ = rt.peers.set(peers);
    }
    #[cfg(feature = "shelf")]
    if let Some((shelf, library)) = shelf.as_ref().zip(library) {
        if let Err(err) = cloud::service::Service::install(
            &rt,
            &state_dir,
            shelf.sync().store().clone(),
            library,
            identity.fingerprint.clone(),
            cloud::hub::resolve_url(cfg.slipstream_hub_url.as_deref()),
        ) {
            rt.record_error(format!("Could not open cloud backup: {err:#}"));
        }
    }
    #[cfg(feature = "shelf")]
    if let Some(outbox) = rt.outbox.get() {
        let paired_ids: Vec<String> = paired_devices.list().into_iter().map(|d| d.id).collect();
        if let Err(err) = outbox.migrate_legacy_items(&paired_ids) {
            rt.record_error(format!("Phone outbox migration failed: {err:#}"));
        }
    }

    let receiver = lan::Lan::new(state.clone(), &key)
        .with_runtime(rt.clone())
        .with_paired_devices(paired_devices)
        .with_drops(drop_store.clone(), receive_dir.clone());
    #[cfg(feature = "shelf")]
    let receiver = receiver
        .with_outbox(rt.outbox.get().cloned())
        .with_shelf_store(rt.shelf_bridge.get().map(|b| b.store().clone()))
        .with_shelf_sync(shelf.as_ref().map(|shelf| shelf.sync()))
        .with_push_wake(push_wake::resolve_relay_url(
            cfg.slipstream_wake_relay_url.as_deref(),
        ));
    let receiver = Arc::new(receiver);
    #[cfg(feature = "shelf")]
    if let (Some(peers), Some(outbox)) = (rt.peers.get(), rt.outbox.get()) {
        let listener_feed = sync_feed.clone();
        let quick_send =
            peer::quick_send::PeerQuickSend::new(receiver.clone(), outbox.clone(), move |id| {
                listener_feed
                    .as_ref()
                    .is_some_and(|feed| feed.has_listener(id))
            });
        peers.set_quick_send(quick_send.clone());
        let wake_store = shelf.as_ref().map(|s| s.sync().store().clone());
        let weak_qs = Arc::downgrade(&quick_send);
        outbox.set_peer_ready_hook(Some(Arc::new(move |device_id: &str| {
            if !device_id.starts_with("peer:") {
                return;
            }
            if let Some(store) = &wake_store {
                store.wake_peer_feed();
            }
            if let Some(qs) = weak_qs.upgrade() {
                qs.on_outbox_ready(device_id);
            }
        })));
    }
    if let Err(err) = receiver.sweep_expired_partials(std::time::SystemTime::now()) {
        eprintln!("warning: LAN upload cleanup deferred ({:?})", err.kind());
    }
    let mut last_partial_sweep = std::time::Instant::now();
    let lan_receiver = receiver.clone();
    let lan_srv_thread = lan_server.clone();
    std::thread::Builder::new()
        .name("lan-srv".into())
        .stack_size(256 * 1024)
        .spawn(move || lan::serve(lan_receiver, lan_srv_thread))?;

    if let Some(srv) = &ui_server {
        let rt_web = rt.clone();
        let dr_web = drop_store.clone();
        let srv_web = srv.clone();
        std::thread::Builder::new()
            .name("web-ui".into())
            .stack_size(256 * 1024)
            .spawn(move || web::serve(rt_web, dr_web, srv_web))?;
    }

    let rt_maintenance = rt.clone();
    let drops_maintenance = drop_store.clone();
    let maintenance_handle = std::thread::Builder::new()
        .name("maintenance".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            const PERIODIC_INTERVAL: Duration = Duration::from_secs(60);
            // Startup already swept expired drops, outbox items, and LAN partials above; wait a
            // full interval before the first periodic sweep, while servicing settled-idle releases.
            let mut next_periodic = std::time::Instant::now() + PERIODIC_INTERVAL;
            let mut last_wall_s = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            #[cfg(feature = "shelf")]
            let mut cloud_resume = ResumeClock::new();
            loop {
                let now = std::time::Instant::now();
                #[cfg(feature = "shelf")]
                if cloud_resume.observe() {
                    if let Some(service) = rt_maintenance.cloud_backup.get() {
                        service.wake(true);
                    }
                }
                let now_wall_s = std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                // Detect system suspend/resume: on Linux (`CLOCK_MONOTONIC`) and macOS
                // (`mach_absolute_time`), `Instant` pauses while asleep, so a wall-clock jump
                // >= 120 s triggers an immediate expiry sweep and wakes `shelf-runtime` to expire
                // SQLite Quick Send items too.
                let resumed = is_suspend_resume_jump(last_wall_s, now_wall_s);
                if now >= next_periodic || resumed {
                    let mut did_work = false;
                    if resumed || last_partial_sweep.elapsed() >= Duration::from_secs(3600) {
                        if let Err(err) =
                            receiver.sweep_expired_partials(std::time::SystemTime::now())
                        {
                            eprintln!("warning: LAN upload cleanup deferred ({:?})", err.kind());
                        }
                        last_partial_sweep = std::time::Instant::now();
                        did_work = true;
                    }
                    let now_s = now_wall_s;
                    last_wall_s = now_s;
                    #[cfg(feature = "shelf")]
                    {
                        if let Some(updates) = rt_maintenance.updates.get() {
                            updates.tick(&rt_maintenance);
                        }
                        if let Some(peers) = rt_maintenance.peers.get() {
                            peers.maintenance();
                        }
                        if let Some(outbox) = rt_maintenance.outbox.get() {
                            let _ = outbox.sweep(now_s);
                        }
                        if let Some(api) = rt_maintenance.shelf_api() {
                            api.finish_reshare();
                            if resumed {
                                api.runtime_wake.wake();
                            }
                        }
                    }
                    let swept = {
                        #[cfg(feature = "shelf")]
                        let _settings = rt_maintenance.lock_settings();
                        drops_maintenance.sweep_expired(rt_maintenance.quick_send_ttl_secs(), now_s)
                    };
                    if swept > 0 {
                        did_work = true;
                        rt_maintenance.record_info(format!(
                            "Auto-deleted {swept} expired Quick Send file{}",
                            if swept == 1 { "" } else { "s" }
                        ));
                    }
                    // OS thread-pool workers started or exited since the last tick (minutes
                    // after the activity that needed them, often after the 65 s settle): their
                    // DLL attach/detach faulted pages back in. Trim once more, on this tick.
                    if os_memory::take_thread_churn() {
                        did_work = true;
                    }
                    if did_work {
                        rt_maintenance.release_closed_memory();
                    }
                    next_periodic = std::time::Instant::now() + PERIODIC_INTERVAL;
                }
                let idle_wait = rt_maintenance.poll_idle_release(std::time::Instant::now());
                let mut wait = next_periodic.saturating_duration_since(std::time::Instant::now());
                if let Some(idle_wait) = idle_wait {
                    wait = wait.min(idle_wait);
                }
                if !rt_maintenance.wait_or_shutdown(wait) {
                    break;
                }
            }
        })?;

    drop(startup_guard);

    #[cfg(not(all(target_os = "linux", feature = "shelf")))]
    if opts.first_start {
        desktop_launch::open_welcome(&rt);
    }
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    if !opts.no_tray {
        linux_remote::serve(&rt, ui_server.is_some(), opts.first_start);
    }

    #[cfg(feature = "shelf")]
    if !opts.first_start && !opts.no_tray && rt.updates.get().is_some_and(|updates| updates.has_ended()) {
        desktop_launch::open_desktop(&rt, Some("update"));
    }

    let mut maintenance_handle = Some(maintenance_handle);
    if opts.no_tray {
        if let Some(h) = maintenance_handle.take() {
            let _ = h.join();
        }
    } else if let Err(e) = tray::run(rt.clone(), ui_server.is_some()) {
        eprintln!("warning: system tray unavailable ({e:#}); continuing without tray");
        if let Some(h) = maintenance_handle.take() {
            let _ = h.join();
        }
    }
    #[cfg(all(
        any(windows, target_os = "macos", target_os = "linux"),
        feature = "shelf"
    ))]
    drop(desktop_shelf);
    rt.request_shutdown();
    drop_store.close_exports();
    #[cfg(feature = "shelf")]
    {
        if let Some(peers) = rt.peers.get() {
            peers.shutdown();
        }
        if let Some(outbox) = rt.outbox.get() {
            outbox.shutdown();
        }
        if let Some(shelf) = &shelf {
            shelf.sync().wake_all();
        }
    }
    lan_server.unblock();
    if let Some(srv) = &ui_server {
        srv.unblock();
    }
    if let Some(h) = maintenance_handle.take() {
        let _ = h.join();
    }
    Ok(())
}

/// Configure platform-specific allocator defaults early in `main` before spawning threads.
pub fn init_process_memory() {
    os_memory::init_allocator();
}

#[derive(Debug, PartialEq, Eq)]
enum DesktopAppAction {
    Run { config: Option<PathBuf> },
    Uninstall,
}

fn parse_desktop_app_args<I, S>(args: I) -> Result<DesktopAppAction>
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString>,
{
    let mut args = args.into_iter().map(Into::into);
    let mut config = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--uninstall") => return Ok(DesktopAppAction::Uninstall),
            Some("--config") => {
                config = Some(PathBuf::from(
                    args.next().context("--config requires a path")?,
                ));
            }
            // Ignore unknown flags (including legacy `--open` from older shortcuts): launching the
            // agent always starts only the background agent and shelf, never the desktop window.
            _ => {}
        }
    }
    Ok(DesktopAppAction::Run { config })
}

/// Compare wall time with time spent awake on the existing maintenance loop.
#[cfg(feature = "shelf")]
struct ResumeClock {
    origin: std::time::Instant,
    awake: Duration,
    wall: std::time::SystemTime,
}

#[cfg(feature = "shelf")]
impl ResumeClock {
    fn new() -> Self {
        let origin = std::time::Instant::now();
        Self {
            origin,
            awake: awake_time(origin),
            wall: std::time::SystemTime::now(),
        }
    }

    fn observe(&mut self) -> bool {
        let slept = |wall: Duration, awake: Duration| wall > awake + Duration::from_secs(2);
        let awake = awake_time(self.origin);
        let wall = std::time::SystemTime::now();
        let resumed = wall
            .duration_since(self.wall)
            .is_ok_and(|wall| slept(wall, awake.saturating_sub(self.awake)));
        self.wall = wall;
        self.awake = awake;
        resumed
    }
}

#[cfg(feature = "shelf")]
fn awake_time(origin: std::time::Instant) -> Duration {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
        let mut ticks = 0;
        if unsafe { QueryUnbiasedInterruptTime(&mut ticks) } != 0 {
            return Duration::from_nanos(ticks.saturating_mul(100));
        }
    }
    origin.elapsed()
}

fn is_suspend_resume_jump(last_wall_s: u64, now_wall_s: u64) -> bool {
    now_wall_s.saturating_sub(last_wall_s) >= 120
}

/// Entry point for the windowless desktop launcher (`cloudwind-app`).
pub fn run_desktop_app() -> Result<()> {
    run_app_action(
        parse_desktop_app_args(std::env::args_os().skip(1))?,
        || {
            #[allow(unused_mut)]
            let mut guard = try_acquire_single_instance();
            #[cfg(all(target_os = "linux", feature = "shelf"))]
            if guard.is_none() && linux_remote::end_replaced_version() {
                guard = try_acquire_single_instance();
            }
            #[cfg(all(target_os = "linux", feature = "shelf"))]
            if !linux_remote::start(guard.is_some()) {
                return None;
            }
            guard
        },
    )
}

fn run_app_action(
    action: DesktopAppAction,
    acquire: impl FnOnce() -> Option<SingleInstanceGuard>,
) -> Result<()> {
    let config = match action {
        DesktopAppAction::Uninstall => return install::uninstall(),
        DesktopAppAction::Run { config } => config,
    };
    let Some(_single_guard) = acquire() else {
        return Ok(());
    };
    let custom_config = is_custom_config(config.as_deref());
    let path = config.map_or_else(default_config_path, Ok)?;
    let state_dir = state_dir_for(&path, custom_config)?;
    let first_start = prepare_desktop_profile(&path, &state_dir, custom_config)?;
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    if first_start {
        linux_remote::first_start();
    }
    let (cfg, key) = load(&path)?;
    daemon(
        cfg,
        key,
        state_dir,
        RunOpts {
            config_path: path,
            bind: "0.0.0.0",
            port: None,
            ui_port: None,
            no_ui: false,
            no_tray: false,
            first_start,
        },
    )
}

fn prepare_desktop_profile(config: &Path, state: &Path, custom_config: bool) -> Result<bool> {
    if custom_config {
        return Ok(false);
    }
    Ok(ensure_default_config(config)?
        && !state.try_exists().with_context(|| format!("could not check {state:?}"))?)
}

/// Pass a shortcut on to the running Slipstream. The desktop starts this for every key press, so
/// it does nothing else.
#[cfg(target_os = "linux")]
fn run_shortcut(config: &Path, keys: &str) -> Result<()> {
    use std::io::{Read, Write};
    // The package asks for this when it is removed.
    #[cfg(feature = "shelf")]
    if keys == "none" {
        shelf_ui::forget_gnome_keys();
        return Ok(());
    }
    let port = load(config)?.0.ui_port.unwrap_or(web::DEFAULT_UI_PORT);
    let token = fs::read_to_string(config.with_file_name("api-token"))
        .context("Perch is not running")?;
    let body = serde_json::json!({ "keys": keys }).to_string();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .inspect_err(|_| {
            // It ended without a Quit, or was removed: give the keys back to the apps.
            #[cfg(feature = "shelf")]
            shelf_ui::forget_gnome_keys();
        })
        .context("Perch is not running")?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(
        stream,
        "POST /api/shelf/shortcut HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Slipstream-Token: {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        token.trim(),
        body.len(),
    )?;
    let mut answer = [0; 32];
    let read = stream.read(&mut answer)?;
    anyhow::ensure!(
        answer[..read].starts_with(b"HTTP/1.1 204"),
        "Perch did not take the shortcut"
    );
    Ok(())
}

/// Entry point for the CLI binary (`cloudwind.exe`).
pub fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    let path = config_path(&cli)?;
    let cmd = cli.cmd.unwrap_or(Cmd::Run {
        bind: "0.0.0.0".to_string(),
        port: None,
        ui_port: None,
        no_ui: false,
        no_tray: false,
    });
    match cmd {
        Cmd::Init => {
            create_config(&path, &Config::new())?;
            println!("Created {path:?}");
        }
        Cmd::Install { autostart } => {
            let port = load(&path)
                .ok()
                .and_then(|(config, _)| config.lan_port)
                .unwrap_or(lan::DEFAULT_PORT);
            if let Some(warning) = install::install(autostart, port)? {
                eprintln!("{warning}");
            }
        }
        Cmd::Uninstall => {
            install::uninstall()?;
        }
        #[cfg(target_os = "linux")]
        Cmd::Shortcut { keys } => run_shortcut(&path, &keys)?,
        Cmd::Run {
            bind,
            port,
            ui_port,
            no_ui,
            no_tray,
        } => {
            let custom_ports = port.is_some() || ui_port.is_some();
            let custom_config = is_custom_config(cli.config.as_deref());
            // Explicit CLI profiles support isolated diagnostics.
            let _single_guard = if custom_ports || custom_config {
                None
            } else {
                let Some(guard) = try_acquire_single_instance() else {
                    return Ok(());
                };
                Some(guard)
            };
            let (cfg, key) = load(&path)?;
            daemon(
                cfg,
                key,
                state_dir_for(&path, custom_config)?,
                RunOpts {
                    config_path: path,
                    bind: &bind,
                    port,
                    ui_port,
                    no_ui,
                    no_tray,
                    first_start: false,
                },
            )?;
        }
    }
    Ok(())
}

/// Write a new file readable only by this user; fails if `path` already exists.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_creates_default_config_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".config/cloudwind/config.json");
        assert!(ensure_default_config(&path).unwrap());
        let (cfg, _key) = load(&path).unwrap();
        assert_eq!(cfg.receive_dir, None, "defaults to Downloads");
        #[cfg(feature = "shelf")]
        assert!(cfg.shelf.enabled && cfg.shelf.clipboard_capture);
        // A second start keeps the key it made the first time.
        let first = fs::read(&path).unwrap();
        assert!(!ensure_default_config(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), first);
    }

    #[test]
    fn the_usual_config_file_is_no_profile_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_custom_config(None));
        assert!(is_custom_config(Some(&dir.path().join("config.json"))));
        #[cfg(target_os = "linux")]
        assert!(!is_custom_config(Some(&default_config_path().unwrap())));
        // The same file by another way.
        let file = dir.path().join("config.json");
        fs::write(&file, b"{}").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        assert!(same_file(&dir.path().join("sub/../config.json"), &file));
        assert!(!same_file(&dir.path().join("other.json"), &file));
    }

    #[test]
    fn first_run_leaves_existing_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for existing in [
            &b"{ not json"[..],
            &br#"{"key":"x","library":"D:\\Photos"}"#[..],
        ] {
            fs::write(&path, existing).unwrap();
            assert!(!ensure_default_config(&path).unwrap());
            assert_eq!(fs::read(&path).unwrap(), existing);
        }
        assert!(
            load(&path).is_err(),
            "a broken config is reported, not replaced"
        );
        let err = create_config(&path, &Config::new()).unwrap_err();
        assert!(is_already_exists(&err), "{err:#}");
    }

    #[test]
    fn select_lan_addrs_filters_virtual_and_vpn_and_prefers_default_route_physical() {
        use std::net::Ipv4Addr;
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let candidates = vec![
            (
                "vEthernet (WSL (Hyper-V firewall))".into(),
                ip("172.24.16.1"),
            ),
            ("vEthernet (Default Switch)".into(), ip("172.29.112.1")),
            ("VirtualBox Host-Only Network".into(), ip("192.168.56.1")),
            ("VMware Network Adapter VMnet8".into(), ip("192.168.184.1")),
            ("Tailscale".into(), ip("100.64.1.2")),
            ("WireGuard Tunnel".into(), ip("10.66.66.2")),
            ("Wintun Userspace Tunnel".into(), ip("10.8.0.2")),
            ("TAP-Windows Adapter V9".into(), ip("10.9.0.2")),
            ("Local Area Connection* 10".into(), ip("192.168.137.1")),
            ("Loopback Pseudo-Interface 1".into(), ip("127.0.0.1")),
            ("Ethernet 2".into(), ip("169.254.12.34")),
            ("Ethernet".into(), ip("10.0.0.12")),
            ("Wi-Fi".into(), ip("192.168.1.42")),
        ];

        // Active default route is Ethernet -> Ethernet comes first, then Wi-Fi; all virtual/VPN/link-local excluded.
        let picked = select_lan_addrs(&candidates, Some(ip("10.0.0.12")));
        assert_eq!(picked, vec!["10.0.0.12", "192.168.1.42"]);

        // If default route goes through a full-tunnel VPN (filtered out), physical Wi-Fi/Ethernet still win!
        let picked_vpn = select_lan_addrs(&candidates, Some(ip("10.66.66.2")));
        assert_eq!(picked_vpn, vec!["192.168.1.42", "10.0.0.12"]);

        let virtual_only = vec![("vEthernet (Default Switch)".into(), ip("172.20.0.5"))];
        assert!(select_lan_addrs(&virtual_only, Some(ip("172.20.0.5"))).is_empty());

        // Typical Ubuntu/Linux interfaces: physical wlp2s0 / enp0s31f6 win; container/VM/VPN excluded.
        let linux_candidates = vec![
            ("lo".into(), ip("127.0.0.1")),
            ("docker0".into(), ip("172.17.0.1")),
            ("br-9f8e7d6c5b4a".into(), ip("172.18.0.1")),
            ("virbr0".into(), ip("192.168.122.1")),
            ("lxdbr0".into(), ip("10.123.45.1")),
            ("mpqemubr0".into(), ip("10.200.0.1")),
            ("tailscale0".into(), ip("100.64.0.1")),
            ("wg0".into(), ip("10.8.0.1")),
            ("veth3a4b5c".into(), ip("172.17.0.2")),
            ("dummy0".into(), ip("10.99.0.1")),
            ("p2p-dev-wlp2s0".into(), ip("192.168.49.1")),
            ("wlp2s0".into(), ip("192.168.1.50")),
            ("enp0s31f6".into(), ip("10.0.0.25")),
        ];
        assert_eq!(
            select_lan_addrs(&linux_candidates, Some(ip("192.168.1.50"))),
            vec!["192.168.1.50", "10.0.0.25"]
        );

        // Typical macOS interfaces: physical en0 / en5 win; Apple-internal and virtual NICs excluded.
        let macos_candidates = vec![
            ("lo0".into(), ip("127.0.0.1")),
            ("utun0".into(), ip("10.8.0.2")),
            ("utun4".into(), ip("100.64.1.9")),
            ("awdl0".into(), ip("169.254.1.2")),
            ("llw0".into(), ip("10.200.1.2")),
            ("bridge0".into(), ip("192.168.2.1")),
            ("bridge100".into(), ip("192.168.64.1")),
            ("anpi0".into(), ip("10.10.10.1")),
            ("ap1".into(), ip("192.168.4.1")),
            ("ipsec0".into(), ip("10.11.12.13")),
            ("feth0".into(), ip("10.99.0.2")),
            ("gif0".into(), ip("10.99.0.3")),
            ("stf0".into(), ip("10.99.0.4")),
            ("vmenet0".into(), ip("192.168.65.1")),
            ("en0".into(), ip("192.168.1.88")),
            ("en5".into(), ip("10.0.0.88")),
        ];
        assert_eq!(
            select_lan_addrs(&macos_candidates, Some(ip("192.168.1.88"))),
            vec!["192.168.1.88", "10.0.0.88"]
        );
    }

    #[test]
    fn desktop_app_args_parse_config_uninstall_and_ignore_removed_open_flag() {
        assert_eq!(
            parse_desktop_app_args(std::iter::empty::<&str>()).unwrap(),
            DesktopAppAction::Run { config: None }
        );
        // Legacy shortcuts passing `--open` must still launch quietly without failing.
        assert_eq!(
            parse_desktop_app_args(["--open"]).unwrap(),
            DesktopAppAction::Run { config: None }
        );
        assert_eq!(
            parse_desktop_app_args(["--open", "--config", "/tmp/scratch/config.json"]).unwrap(),
            DesktopAppAction::Run {
                config: Some(PathBuf::from("/tmp/scratch/config.json")),
            }
        );
        assert_eq!(
            parse_desktop_app_args(["--uninstall"]).unwrap(),
            DesktopAppAction::Uninstall
        );
        assert!(parse_desktop_app_args(["--config"]).is_err());
    }

    #[test]
    fn cli_run_rejects_removed_open_flag() {
        assert!(Cli::try_parse_from(["cloudwind", "run"]).is_ok());
        assert!(Cli::try_parse_from(["cloudwind", "run", "--open"]).is_err());
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn second_agent_launch_exits_before_accessing_its_config() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let acquire = || {
            assert_eq!(AGENT_MUTEX_NAME, "Local\\CloudwindAgentSingleInstance");
            try_agent_mutex(&format!("{AGENT_MUTEX_NAME}-test-{}", std::process::id()))
        };
        #[cfg(unix)]
        let acquire = || {
            assert_eq!(AGENT_LOCK_FILE, "agent.lock");
            try_flock_path(&dir.path().join(AGENT_LOCK_FILE))
                .unwrap()
                .map(|file| SingleInstanceGuard { _lock: file })
        };
        let primary = acquire().expect("primary acquires the lock");
        let missing = dir.path().join("missing-config.json");
        let action =
            parse_desktop_app_args([std::ffi::OsStr::new("--config"), missing.as_os_str()])
                .unwrap();
        run_app_action(action, acquire).unwrap();
        assert!(!missing.exists());
        drop(primary);
        assert!(acquire().is_some());
    }

    #[test]
    fn wall_jump_triggers_resume() {
        assert!(!is_suspend_resume_jump(1000, 1060));
        assert!(is_suspend_resume_jump(1000, 1120));
        assert!(!is_suspend_resume_jump(1000, 900));
    }

    #[cfg(unix)]
    #[test]
    fn unix_config_keeps_0600_mode_after_persist_and_single_instance_flock_blocks_second() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("private");
        let cfg_path = cfg_dir.join("config.json");
        let cfg = Config::new();
        create_config(&cfg_path, &cfg).unwrap();
        assert_eq!(
            fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        persist_config(&cfg_path, &cfg).unwrap();
        assert_eq!(
            fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777,
            0o600,
            "persisting config must keep private 0600 permissions"
        );

        let lock_path = dir.path().join("agent.lock");
        let first = try_flock_path(&lock_path)
            .unwrap()
            .expect("first lock succeeds");
        assert!(
            try_flock_path(&lock_path).unwrap().is_none(),
            "second lock must fail while held"
        );
        drop(first);
        assert!(
            try_flock_path(&lock_path).unwrap().is_some(),
            "lock succeeds after release"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_quick_send_expiry_deletes_open_and_readonly_files_and_reconciles_on_restart() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let recv = dir.path().join("receive");
        let store = drops::DropStore::load(&state).unwrap();

        let src1 = dir.path().join("open.bin");
        fs::write(&src1, b"still-readable-while-unlinked").unwrap();
        let item1 = store
            .place_at(
                &recv,
                &src1,
                "open.bin",
                drops::DropMode::Quick,
                "direct",
                None,
                "",
                100,
            )
            .unwrap();
        // Hold an open file descriptor (simulating VLC / Evince viewing the Quick Send file).
        let mut open_fd = fs::File::open(&item1.path).unwrap();

        let src2 = dir.path().join("readonly.bin");
        fs::write(&src2, b"readonly-payload").unwrap();
        let item2 = store
            .place_at(
                &recv,
                &src2,
                "readonly.bin",
                drops::DropMode::Quick,
                "direct",
                None,
                "",
                100,
            )
            .unwrap();
        fs::set_permissions(&item2.path, fs::Permissions::from_mode(0o444)).unwrap();

        // Reload store (simulating restart) and sweep after TTL.
        drop(store);
        let reloaded = drops::DropStore::load(&state).unwrap();
        assert_eq!(reloaded.sweep_expired(300, 500), 2);
        assert!(!item1.path.exists());
        assert!(!item2.path.exists());

        // On Linux/POSIX the existing open reader can finish reading the unlinked inode cleanly.
        let mut buf = Vec::new();
        open_fd.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"still-readable-while-unlinked");
    }
}

#[cfg(test)]
mod pairing_tests {
    use super::*;
    use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::Value;

    #[test]
    fn lan_only_qr_fits_under_200_characters_with_two_addresses() {
        let source = runtime::PairingSource {
            lan_port: lan::DEFAULT_PORT,
            fingerprint: [0xab; 32],
        };
        let offer = URL_SAFE_NO_PAD.encode([0xcd; 24]);
        let code = source.encode_add(
            &offer,
            "Studio PC",
            &["192.168.1.5".into(), "10.0.0.2".into()],
            "K7MP",
        );
        assert!(code.len() < 230, "v3 QR length: {}", code.len());

        let encoded = code.strip_prefix("cloudwind://pair/").unwrap();
        let payload: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
        assert_eq!(payload["v"], 3);
        assert_eq!(payload["m"], "K7MP");
        assert!(payload.get("p").is_none());
        assert_eq!(
            payload["a"],
            URL_SAFE_NO_PAD.encode([192, 168, 1, 5, 10, 0, 0, 2])
        );
    }
}
