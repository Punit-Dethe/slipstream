//! Live settings, recent activity and shutdown coordination for the LAN server,
//! maintenance thread, local desktop API and system tray.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
#[cfg(feature = "shelf")]
use cloudwind_shelf_core::ItemStore;
use serde::{Deserialize, Serialize};

use crate::drops::{temp_dir_for, MAX_QUICK_TTL_SECS, MIN_QUICK_TTL_SECS};

#[cfg(feature = "shelf")]
use {
    crate::shelf_bridge::ShelfBridge,
    cloudwind_shelf_core::{
        clamp_hover_open_delay_ms, CardSize, ShelfAppearance, ShelfEdge, ShelfSettings, ShelfSize,
        ShelfStyle, StorageHealth,
    },
    std::sync::MutexGuard,
};

const MAX_RECENT: usize = 50;
/// Quiet period after startup or a background burst finishes before releasing SQLite cache,
/// free heap pages, and cold working set while the shelf is closed.
pub(crate) const IDLE_RELEASE_QUIET: Duration = Duration::from_millis(2500);
/// One-shot follow-up release after hiding the shelf or finishing background work: Windows
/// threadpool workers (`TppWorkerThread` from TSF/COM/Shell/DWM/WinSock) idle out and exit
/// ~30–60 s after activity, running `DLL_THREAD_DETACH` across every loaded DLL and faulting
/// ~0.6–1.2 MiB back into Private WS. One quiet follow-up trim at 65 s reclaims those pages
/// without repeating or waking an already-settled idle process.
pub(crate) const POST_HIDE_SETTLE_QUIET: Duration = Duration::from_secs(65);

#[derive(Default)]
struct IdleReleaseState {
    busy: usize,
    shelf_open: bool,
    /// Short quiet debounce (2.5 s) after background work finishes.
    quick_deadline: Option<Instant>,
    /// Delayed one-shot settle (65 s) after shelf hide or background work, to reclaim
    /// late OS threadpool `DLL_THREAD_DETACH` pages. Never cancelled by short bursts.
    settle_deadline: Option<Instant>,
}

/// RAII guard for a background operation (startup, capture, thumbnailing, link preview, LAN
/// transfer, retention sweep, status notch). Dropping the last guard while the shelf is closed
/// schedules the closed-state memory release after [`IDLE_RELEASE_QUIET`].
pub(crate) struct BackgroundWorkGuard {
    runtime: Arc<Runtime>,
}

impl Drop for BackgroundWorkGuard {
    fn drop(&mut self) {
        self.runtime.finish_background_work();
    }
}

#[cfg(feature = "shelf")]
type SettingsWatcher = Box<dyn Fn() -> bool + Send + Sync>;

#[derive(Serialize, Clone, Debug)]
pub struct ActivityEvent {
    pub at: u64,
    /// `"quick"`, `"saved"`, `"error"`, or `"info"`.
    pub kind: String,
    pub message: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct StatusSnapshot {
    pub started_at: u64,
    pub now: u64,
    pub receive_dir: String,
    pub quick_send_count: usize,
    pub lan_port: u16,
    pub lan_ips: Vec<String>,
    pub cert_fingerprint: String,
    pub has_pairing_code: bool,
    #[cfg(feature = "shelf")]
    pub shelf_health: StorageHealth,
    pub recent: Vec<ActivityEvent>,
}

#[cfg(feature = "shelf")]
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct CollectionRef {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct SettingsSnapshot {
    pub start_on_login: bool,
    pub receive_dir: String,
    pub temp_dir: String,
    pub quick_send_ttl_secs: u64,
    pub lan_port: u16,
    pub ui_port: u16,
    pub config_path: String,
    pub installed: bool,
    pub install_dir: Option<String>,
    pub exe_path: String,
    pub version: String,
    pub device_name: String,
    pub default_device_name: String,
    #[cfg(feature = "shelf")]
    pub shelf: ShelfSettings,
    #[cfg(feature = "shelf")]
    pub shelf_allowed_edges: Vec<&'static str>,
    #[cfg(feature = "shelf")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessibility_granted: Option<bool>,
    /// Collections, for the per-collection rows of Settings → Shortcuts.
    #[cfg(feature = "shelf")]
    pub shelf_collections: Vec<CollectionRef>,
    /// The collection whose shortcut row Settings should reveal (set by the shelf's "Shortcut…"
    /// menu; handed out once by `GET /api/settings`).
    #[cfg(feature = "shelf")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcut_focus: Option<String>,
    /// Built-in password manager process names excluded from clipboard capture by default.
    #[cfg(feature = "shelf")]
    pub default_excluded_apps: Vec<&'static str>,
}

#[derive(Deserialize, Default, Debug)]
pub struct SettingsPatch {
    pub start_on_login: Option<bool>,
    pub receive_dir: Option<String>,
    pub quick_send_ttl_secs: Option<u64>,
    pub ui_port: Option<u16>,
    pub device_name: Option<String>,
    #[cfg(feature = "shelf")]
    pub shelf: Option<ShelfSettingsPatch>,
}

#[cfg(feature = "shelf")]
impl SettingsPatch {
    pub(crate) fn clipboard_history(on: bool) -> Self {
        Self {
            shelf: Some(ShelfSettingsPatch {
                clipboard_capture: Some(on),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

#[cfg(all(
    feature = "shelf",
    any(windows, target_os = "macos", target_os = "linux")
))]
impl SettingsPatch {
    /// Whether the patch changes the open-shelf shortcut itself.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn changes_open_hotkey(&self) -> bool {
        self.shelf
            .as_ref()
            .is_some_and(|patch| patch.hotkey.is_some())
    }

    pub(crate) fn changes_hotkey(&self) -> bool {
        self.shelf.as_ref().is_some_and(|patch| {
            patch.hotkey.is_some()
                || patch.enabled.is_some()
                || patch.clipboard_capture.is_some()
                || patch.open_all_hotkey.is_some()
                || patch.open_drop_hotkey.is_some()
                || patch.capture_hotkey.is_some()
                || patch.screenshot_hotkey.is_some()
                || patch.paste_stack_hotkey.is_some()
                || patch.paste_plain_hotkey.is_some()
                || patch.paste_primary_hotkey.is_some()
                || patch.paste_latest_local_hotkey.is_some()
                || patch.paste_latest_remote_hotkey.is_some()
                || patch.collection_shortcuts.is_some()
                || patch.portal_capture_slots.is_some()
        })
    }
}

#[cfg(feature = "shelf")]
#[derive(Deserialize, Default)]
pub struct ShelfSettingsPatch {
    device_sync: Option<crate::peer::DeviceSyncPatch>,
    enabled: Option<bool>,
    hotkey: Option<String>,
    position: Option<ShelfEdge>,
    hot_zone_enabled: Option<bool>,
    hot_zone_edge: Option<ShelfEdge>,
    hover_open_enabled: Option<bool>,
    hover_open_delay_ms: Option<u32>,
    auto_reveal: Option<bool>,
    clipboard_capture: Option<bool>,
    keep_grain_out_of_all: Option<bool>,
    retention: Option<ClipboardRetentionPatch>,
    link_preview_opt_in: Option<bool>,
    card_size: Option<CardSize>,
    show_previews: Option<bool>,
    show_card_details: Option<bool>,
    style: Option<ShelfStyle>,
    appearance: Option<ShelfAppearance>,
    shelf_size: Option<ShelfSize>,
    shelf_breadth: Option<u8>,
    card_text_size_delta: Option<i16>,
    card_text_weight: Option<u16>,
    card_tone: Option<u8>,
    shelf_bg_tone: Option<u8>,
    /// Global open-all / capture / screenshot / paste-stack shortcuts; an empty string turns one off.
    open_all_hotkey: Option<String>,
    open_drop_hotkey: Option<String>,
    capture_hotkey: Option<String>,
    screenshot_hotkey: Option<String>,
    paste_stack_hotkey: Option<String>,
    paste_plain_hotkey: Option<String>,
    paste_primary_hotkey: Option<String>,
    paste_latest_local_hotkey: Option<String>,
    paste_latest_remote_hotkey: Option<String>,
    /// Replaces the per-collection shortcut map.
    collection_shortcuts:
        Option<std::collections::BTreeMap<String, cloudwind_shelf_core::CollectionShortcuts>>,
    /// Wayland portal capture slots (collection IDs; empty = All).
    portal_capture_slots: Option<Vec<String>>,
    detect_secrets: Option<bool>,
    require_auth_for_secrets: Option<bool>,
    excluded_apps: Option<Vec<String>>,
}

#[cfg(feature = "shelf")]
impl std::fmt::Debug for ShelfSettingsPatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShelfSettingsPatch").finish_non_exhaustive()
    }
}

#[cfg(feature = "shelf")]
#[derive(Deserialize)]
struct ClipboardRetentionPatch {
    clipboard_max_items: Option<usize>,
    clipboard_max_age_secs: Option<u64>,
    clipboard_max_bytes: Option<u64>,
    preview_max_bytes: Option<u64>,
}

#[cfg(feature = "shelf")]
impl ShelfSettingsPatch {
    pub(crate) fn for_device_sync(device_sync: crate::peer::DeviceSyncPatch) -> Self {
        Self {
            device_sync: Some(device_sync),
            ..Self::default()
        }
    }

    fn apply(self, s: &mut ShelfSettings) -> Result<()> {
        if let Some(device_sync) = self.device_sync {
            device_sync.apply(&mut s.device_sync)?;
        }
        if let Some(hotkey) = self.hotkey {
            cloudwind_platform::parse_hotkey(&hotkey)?;
            s.hotkey = hotkey.trim().to_owned();
        }
        for (field, slot) in [
            (self.open_all_hotkey, &mut s.open_all_hotkey),
            (self.open_drop_hotkey, &mut s.open_drop_hotkey),
            (self.capture_hotkey, &mut s.capture_hotkey),
            (self.screenshot_hotkey, &mut s.screenshot_hotkey),
            (self.paste_stack_hotkey, &mut s.paste_stack_hotkey),
            (self.paste_plain_hotkey, &mut s.paste_plain_hotkey),
            (self.paste_primary_hotkey, &mut s.paste_primary_hotkey),
            (
                self.paste_latest_local_hotkey,
                &mut s.paste_latest_local_hotkey,
            ),
            (
                self.paste_latest_remote_hotkey,
                &mut s.paste_latest_remote_hotkey,
            ),
        ] {
            if let Some(spec) = field {
                *slot = checked_shortcut(&spec)?;
            }
        }
        if let Some(mut map) = self.collection_shortcuts {
            for shortcuts in map.values_mut() {
                for kind in cloudwind_shelf_core::ShortcutKind::ALL {
                    let spec = shortcuts.get(kind).map(str::to_owned).unwrap_or_default();
                    shortcuts.set(kind, Some(checked_shortcut(&spec)?));
                }
            }
            map.retain(|_, shortcuts| !shortcuts.is_empty());
            s.collection_shortcuts = map;
        }
        if let Some(slots) = self.portal_capture_slots {
            s.portal_capture_slots = slots
                .into_iter()
                .take(cloudwind_shelf_core::PORTAL_CAPTURE_SLOTS)
                .collect();
        }
        s.enabled = self.enabled.unwrap_or(s.enabled);
        s.hot_zone_enabled = self.hot_zone_enabled.unwrap_or(s.hot_zone_enabled);
        s.hot_zone_edge = self.hot_zone_edge.unwrap_or(s.hot_zone_edge);
        if let Some(position) = self.position {
            // The drag strip follows the position; keep the legacy field in step for old clients.
            s.position = position;
            s.hot_zone_edge = position;
        }
        s.hover_open_enabled = self.hover_open_enabled.unwrap_or(s.hover_open_enabled);
        if let Some(delay_ms) = self.hover_open_delay_ms {
            s.hover_open_delay_ms = clamp_hover_open_delay_ms(delay_ms);
        }
        s.auto_reveal = self.auto_reveal.unwrap_or(s.auto_reveal);
        s.clipboard_capture = self.clipboard_capture.unwrap_or(s.clipboard_capture);
        s.keep_grain_out_of_all = self
            .keep_grain_out_of_all
            .unwrap_or(s.keep_grain_out_of_all);
        s.link_preview_opt_in = self.link_preview_opt_in.unwrap_or(s.link_preview_opt_in);
        s.card_size = self.card_size.unwrap_or(s.card_size);
        s.show_previews = self.show_previews.unwrap_or(s.show_previews);
        s.show_card_details = self.show_card_details.unwrap_or(s.show_card_details);
        s.style = self.style.unwrap_or(s.style);
        s.appearance = self.appearance.unwrap_or(s.appearance);
        if let Some(breadth) = self.shelf_breadth {
            let clamped = breadth.min(100);
            s.shelf_breadth = Some(clamped);
            s.shelf_size = ShelfSize::from_breadth(clamped);
        } else if let Some(size) = self.shelf_size {
            s.shelf_size = size;
            s.shelf_breadth = None;
        }
        if let Some(delta) = self.card_text_size_delta {
            s.card_text_size_delta = delta.clamp(-10, 10);
        }
        if let Some(weight) = self.card_text_weight {
            s.card_text_weight = weight.clamp(300, 500);
        }
        if let Some(tone) = self.card_tone {
            s.card_tone = tone.min(3);
        }
        if let Some(bg_tone) = self.shelf_bg_tone {
            s.shelf_bg_tone = bg_tone.min(3);
        }
        s.detect_secrets = self.detect_secrets.unwrap_or(s.detect_secrets);
        s.require_auth_for_secrets = self
            .require_auth_for_secrets
            .unwrap_or(s.require_auth_for_secrets);
        if let Some(apps) = self.excluded_apps {
            let mut cleaned = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for raw in apps {
                let name: String = raw
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect();
                let name = name.trim().to_owned();
                if name.is_empty() {
                    continue;
                }
                let key = name
                    .to_ascii_lowercase()
                    .strip_suffix(".exe")
                    .unwrap_or(&name.to_ascii_lowercase())
                    .to_owned();
                if seen.insert(key) {
                    cleaned.push(name);
                    if cleaned.len() >= 100 {
                        break;
                    }
                }
            }
            s.excluded_apps = cleaned;
        }
        if let Some(retention) = self.retention {
            if retention.clipboard_max_items == Some(0)
                || retention
                    .clipboard_max_age_secs
                    .is_some_and(|secs| secs < cloudwind_shelf_core::MIN_CLIPBOARD_MAX_AGE_SECS)
            {
                bail!("History must keep at least 1 item for at least 1 day");
            }
            if let Some(items) = retention.clipboard_max_items {
                s.retention.clipboard_max_items = items;
            }
            if let Some(secs) = retention.clipboard_max_age_secs {
                s.retention.clipboard_max_age_secs = secs;
            }
            if let Some(bytes) = retention.clipboard_max_bytes {
                s.retention.clipboard_max_bytes = bytes;
            }
            if let Some(bytes) = retention.preview_max_bytes {
                s.retention.preview_max_bytes = bytes;
            }
        }
        Ok(())
    }
}

struct Live {
    recent: VecDeque<ActivityEvent>,
    receive_dir: PathBuf,
    ui_port: u16,
    device_name: Option<String>,
    #[cfg(feature = "shelf")]
    shelf: ShelfSettings,
    #[cfg(feature = "shelf")]
    shelf_health: StorageHealth,
}

#[derive(Clone)]
pub struct PairingSource {
    pub lan_port: u16,
    pub fingerprint: [u8; 32],
}

impl PairingSource {
    pub fn encode_add(&self, token: &str, name: &str, addrs: &[String], meeting: &str) -> String {
        use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use serde_json::json;

        let address_bytes: Vec<u8> = addrs
            .iter()
            .filter_map(|addr| addr.parse::<std::net::Ipv4Addr>().ok())
            .flat_map(|addr| addr.octets())
            .collect();
        let mut payload = json!({
            "v": 3,
            "f": URL_SAFE_NO_PAD.encode(self.fingerprint),
            "t": token,
            "n": name,
            "a": URL_SAFE_NO_PAD.encode(address_bytes),
            "m": meeting,
        });
        if self.lan_port != crate::lan::DEFAULT_PORT {
            payload["p"] = json!(self.lan_port);
        }
        format!(
            "cloudwind://pair/{}",
            URL_SAFE_NO_PAD.encode(payload.to_string())
        )
    }
}

pub struct Runtime {
    pub started_at: u64,
    pub config_path: Option<PathBuf>,
    pub lan_port: u16,
    pub cert_fingerprint: String,
    pub pairing_code: Option<String>,
    pub ui_url: String,
    quick_send_ttl_secs: AtomicU64,
    live: Mutex<Live>,
    tray_thread_id: AtomicU32,
    tray_autostart_dirty: AtomicBool,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
    idle_release: Mutex<IdleReleaseState>,
    shutdown: AtomicBool,
    pub(crate) paired_devices: OnceLock<Arc<crate::paired_devices::PairedDevices>>,
    #[cfg(feature = "shelf")]
    pub(crate) peers: OnceLock<Arc<crate::peer::PeerManager>>,
    /// Replaced when the user signs in or out, so take it anew for each request.
    #[cfg(feature = "shelf")]
    pub(crate) item_files: std::sync::RwLock<Option<Arc<dyn crate::cloud::ItemFiles>>>,
    #[cfg(feature = "shelf")]
    pub(crate) cloud_backup: OnceLock<Arc<crate::cloud::service::Service>>,
    #[cfg(feature = "shelf")]
    pub(crate) updates: OnceLock<Arc<crate::update::Updates>>,
    #[cfg(feature = "shelf")]
    settings_lock: Mutex<()>,
    /// Run after a settings change or a shutdown request; a hook returning `false` is dropped.
    #[cfg(feature = "shelf")]
    settings_watchers: Mutex<Vec<SettingsWatcher>>,
    #[cfg(feature = "shelf")]
    shortcut_focus: Mutex<Option<String>>,
    #[cfg(feature = "shelf")]
    pub(crate) shelf_bridge: OnceLock<Arc<ShelfBridge>>,
    /// The shelf runtime owns the API, which itself holds an Arc to this runtime.
    #[cfg(feature = "shelf")]
    pub(crate) shelf_api: OnceLock<std::sync::Weak<crate::shelf_api::AgentShelfApi>>,
    #[cfg(feature = "shelf")]
    pub(crate) outbox: OnceLock<Arc<crate::outbox::Outbox>>,
    #[cfg(feature = "shelf")]
    pub(crate) incoming_batches: Arc<crate::incoming_batch::IncomingBatchTracker>,
    #[cfg(all(
        feature = "shelf",
        any(windows, target_os = "macos", target_os = "linux")
    ))]
    pub(crate) shelf_ui: OnceLock<Arc<dyn crate::shelf_runtime::ShelfUiHandle>>,
}

pub fn default_device_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        #[cfg(windows)]
        let raw = {
            use windows_sys::Win32::System::WindowsProgramming::GetComputerNameW;
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if unsafe { GetComputerNameW(name.as_mut_ptr(), &mut len) } != 0 {
                String::from_utf16_lossy(&name[..len as usize])
            } else {
                String::new()
            }
        };
        #[cfg(unix)]
        let raw = {
            let mut bytes = [0u8; 256];
            let result = unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) };
            if result == 0 {
                let len = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(bytes.len());
                String::from_utf8_lossy(&bytes[..len]).into_owned()
            } else {
                String::new()
            }
        };
        #[cfg(not(any(windows, unix)))]
        let raw = String::new();
        clean_host_name(&raw)
    })
    .clone()
}

fn clean_host_name(raw: &str) -> String {
    let mut trimmed = raw.trim();
    if let Some(stripped) = trimmed
        .strip_suffix(".local")
        .or_else(|| trimmed.strip_suffix(".LOCAL"))
    {
        trimmed = stripped.trim();
    }
    let mut name: String = trimmed.chars().filter(|c| !c.is_control()).collect();
    name.truncate(name.floor_char_boundary(64));
    if name.is_empty()
        || name.eq_ignore_ascii_case("localhost")
        || name.eq_ignore_ascii_case("localhost.localdomain")
    {
        "My PC".into()
    } else {
        name
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config_path: Option<PathBuf>,
        receive_dir: PathBuf,
        quick_send_ttl_secs: u64,
        lan_port: u16,
        ui_port: u16,
        cert_fingerprint: String,
        pairing_code: Option<String>,
        ui_url: String,
    ) -> Self {
        Self {
            started_at: now_secs(),
            config_path,
            lan_port,
            cert_fingerprint,
            pairing_code,
            ui_url,
            quick_send_ttl_secs: AtomicU64::new(
                quick_send_ttl_secs.clamp(MIN_QUICK_TTL_SECS, MAX_QUICK_TTL_SECS),
            ),
            live: Mutex::new(Live {
                recent: VecDeque::new(),
                receive_dir,
                ui_port,
                device_name: None,
                #[cfg(feature = "shelf")]
                shelf: ShelfSettings::default(),
                #[cfg(feature = "shelf")]
                shelf_health: StorageHealth::ok(),
            }),
            tray_thread_id: AtomicU32::new(0),
            tray_autostart_dirty: AtomicBool::new(false),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
            idle_release: Mutex::new(IdleReleaseState::default()),
            shutdown: AtomicBool::new(false),
            paired_devices: OnceLock::new(),
            #[cfg(feature = "shelf")]
            peers: OnceLock::new(),
            #[cfg(feature = "shelf")]
            item_files: std::sync::RwLock::new(None),
            #[cfg(feature = "shelf")]
            cloud_backup: OnceLock::new(),
            #[cfg(feature = "shelf")]
            settings_lock: Mutex::new(()),
            #[cfg(feature = "shelf")]
            settings_watchers: Mutex::new(Vec::new()),
            #[cfg(feature = "shelf")]
            updates: OnceLock::new(),
            #[cfg(feature = "shelf")]
            shortcut_focus: Mutex::new(None),
            #[cfg(feature = "shelf")]
            shelf_bridge: OnceLock::new(),
            #[cfg(feature = "shelf")]
            shelf_api: OnceLock::new(),
            #[cfg(feature = "shelf")]
            outbox: OnceLock::new(),
            #[cfg(feature = "shelf")]
            incoming_batches: Arc::new(crate::incoming_batch::IncomingBatchTracker::new()),
            #[cfg(all(
                feature = "shelf",
                any(windows, target_os = "macos", target_os = "linux")
            ))]
            shelf_ui: OnceLock::new(),
        }
    }

    pub fn set_paired_devices(&self, devices: Arc<crate::paired_devices::PairedDevices>) {
        let _ = self.paired_devices.set(devices);
    }

    pub fn paired_devices(&self) -> Option<&Arc<crate::paired_devices::PairedDevices>> {
        self.paired_devices.get()
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn paired_phone_ids(&self) -> Vec<String> {
        let peers = self.peers.get();
        let mut ids: Vec<_> = self
            .paired_devices()
            .into_iter()
            .flat_map(|paired| paired.list())
            .filter(|phone| peers.is_none_or(|peers| peers.upgraded_phone(&phone.id).is_none()))
            .map(|phone| phone.id)
            .collect();
        if let Some(peers) = peers {
            ids.extend(
                peers
                    .group_phones()
                    .into_iter()
                    .filter(|phone| !peers.members.set_aside(&phone.id))
                    .map(|phone| phone.id),
            );
        }
        ids
    }

    pub fn has_pairing_code(&self) -> bool {
        self.pairing_code.is_some()
    }

    pub fn register_tray_thread(&self, tid: u32) {
        self.tray_thread_id.store(tid, Ordering::Release);
    }

    pub fn notify_tray_autostart_changed(&self) {
        self.tray_autostart_dirty.store(true, Ordering::Release);
        self.wake_tray_thread();
    }

    /// Wake the plain tray message loop (used when there is no shelf window).
    fn wake_tray_thread(&self) {
        #[cfg(windows)]
        {
            let tid = self.tray_thread_id.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                        tid,
                        windows_sys::Win32::UI::WindowsAndMessaging::WM_APP,
                        0,
                        0,
                    );
                }
            }
        }
    }

    pub fn take_tray_autostart_dirty(&self) -> bool {
        self.tray_autostart_dirty.swap(false, Ordering::AcqRel)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn shelf_api(&self) -> Option<Arc<crate::shelf_api::AgentShelfApi>> {
        self.shelf_api.get().and_then(std::sync::Weak::upgrade)
    }

    pub fn receive_dir(&self) -> PathBuf {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .receive_dir
            .clone()
    }

    pub fn load_identity_prefs(&self, device_name: Option<String>) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.device_name = device_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control));
    }

    pub fn device_name(&self) -> String {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.device_name.clone().unwrap_or_else(default_device_name)
    }

    pub fn quick_send_ttl_secs(&self) -> u64 {
        self.quick_send_ttl_secs.load(Ordering::Relaxed)
    }

    pub fn record_drop(&self, name: &str, is_quick: bool) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let kind = if is_quick { "quick" } else { "saved" };
        let prefix = if is_quick { "Quick Send" } else { "Save to PC" };
        push_event(&mut g.recent, kind, format!("{prefix} / {name}"));
    }

    pub fn record_error(&self, msg: String) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        push_event(&mut g.recent, "error", msg);
    }

    pub fn record_info(&self, msg: String) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        push_event(&mut g.recent, "info", msg);
    }

    pub fn snapshot(&self, quick_send_count: usize, lan_ips: Vec<String>) -> StatusSnapshot {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        StatusSnapshot {
            started_at: self.started_at,
            now: now_secs(),
            receive_dir: g.receive_dir.display().to_string(),
            quick_send_count,
            lan_port: self.lan_port,
            lan_ips,
            cert_fingerprint: self.cert_fingerprint.clone(),
            has_pairing_code: self.has_pairing_code(),
            #[cfg(feature = "shelf")]
            shelf_health: self
                .shelf_bridge
                .get()
                .map(|b| b.store().health())
                .unwrap_or_else(|| g.shelf_health.clone()),
            recent: g.recent.iter().cloned().collect(),
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn set_shelf_health(&self, health: StorageHealth) {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shelf_health = health;
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn shelf_health(&self) -> StorageHealth {
        if let Some(bridge) = self.shelf_bridge.get() {
            return bridge.store().health();
        }
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shelf_health
            .clone()
    }

    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        #[cfg(feature = "shelf")]
        let shelf_collections = self
            .shelf_api()
            .map(|api| {
                cloudwind_shelf_core::ShelfApi::store(&*api)
                    .categories()
                    .into_iter()
                    .map(|category| CollectionRef {
                        id: category.id.0,
                        name: category.name,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "shelf")]
        let shelf = {
            let mut shelf = g.shelf.clone();
            shelf.retention.quick_send_ttl_secs = self.quick_send_ttl_secs();
            shelf
        };
        SettingsSnapshot {
            start_on_login: crate::autostart::is_enabled(),
            receive_dir: g.receive_dir.display().to_string(),
            temp_dir: temp_dir_for(&g.receive_dir).display().to_string(),
            quick_send_ttl_secs: self.quick_send_ttl_secs(),
            lan_port: self.lan_port,
            ui_port: g.ui_port,
            config_path: self
                .config_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            installed: crate::install::is_installed(),
            install_dir: crate::install::install_dir().map(|p| p.display().to_string()),
            exe_path: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            device_name: g.device_name.clone().unwrap_or_else(default_device_name),
            default_device_name: default_device_name(),
            #[cfg(feature = "shelf")]
            shelf,
            #[cfg(feature = "shelf")]
            shelf_collections,
            #[cfg(feature = "shelf")]
            shortcut_focus: None,
            #[cfg(feature = "shelf")]
            default_excluded_apps: cloudwind_shelf_core::DEFAULT_BLOCKLIST.to_vec(),
            #[cfg(feature = "shelf")]
            shelf_allowed_edges: {
                use cloudwind_platform::{native_shelf_edges, Edge};

                let allowed = native_shelf_edges();
                [
                    (Edge::Top, "top"),
                    (Edge::Bottom, "bottom"),
                    (Edge::Left, "left"),
                    (Edge::Right, "right"),
                ]
                .into_iter()
                .filter_map(|(edge, name)| allowed.allows(edge).then_some(name))
                .collect()
            },
            #[cfg(feature = "shelf")]
            accessibility_granted: {
                #[cfg(target_os = "macos")]
                {
                    Some(cloudwind_platform::macos::accessibility_granted())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    None
                }
            },
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn lock_settings(&self) -> MutexGuard<'_, ()> {
        self.settings_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ask the next Settings load to reveal `collection`'s shortcut row.
    #[cfg(feature = "shelf")]
    pub(crate) fn focus_shortcut_row(&self, collection: String) {
        *self
            .shortcut_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(collection);
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn take_shortcut_focus(&self) -> Option<String> {
        self.shortcut_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Forget the shortcuts and Wayland portal slots of collections that no longer exist (call
    /// without holding [`Self::lock_settings`]).
    #[cfg(feature = "shelf")]
    pub(crate) fn prune_collection_shortcuts(&self) {
        let Some(api) = self.shelf_api() else { return };
        let ids: std::collections::HashSet<String> = cloudwind_shelf_core::ShelfApi::store(&*api)
            .categories()
            .into_iter()
            .map(|category| category.id.0)
            .collect();
        let mut settings = self.with_shelf_settings(Clone::clone);
        if !settings.prune_collection_shortcuts(|id| ids.contains(id)) {
            return;
        }
        let patch = SettingsPatch {
            shelf: Some(ShelfSettingsPatch {
                collection_shortcuts: Some(settings.collection_shortcuts),
                portal_capture_slots: Some(settings.portal_capture_slots),
                ..ShelfSettingsPatch::default()
            }),
            ..SettingsPatch::default()
        };
        if let Err(error) = self.update_settings(patch) {
            self.record_error(format!(
                "Could not remove a deleted collection's shortcuts: {error:#}"
            ));
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn load_shelf_settings(&self, mut settings: ShelfSettings) {
        settings.hover_open_delay_ms = clamp_hover_open_delay_ms(settings.hover_open_delay_ms);
        self.live.lock().unwrap_or_else(|e| e.into_inner()).shelf = settings;
        self.notify_settings_changed();
    }

    /// Call `hook` after every settings change and on shutdown, until it returns `false`. The
    /// hook must be quick and must not call back into the runtime's settings.
    #[cfg(feature = "shelf")]
    pub(crate) fn watch_settings(&self, hook: impl Fn() -> bool + Send + Sync + 'static) {
        self.settings_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(hook));
    }

    #[cfg(feature = "shelf")]
    fn notify_settings_changed(&self) {
        if let Some(bridge) = self.shelf_bridge.get() {
            let keep_out = self.with_shelf_settings(|s| s.keep_grain_out_of_all);
            bridge.store().set_keep_grain_out_of_all(keep_out);
        }
        self.settings_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|hook| hook());
        if let Some(service) = self.cloud_backup.get() {
            if self.is_shutdown() {
                service.shutdown();
            } else {
                service.reconcile();
            }
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn shelf_settings(&self) -> ShelfSettings {
        let mut s = self.with_shelf_settings(Clone::clone);
        s.retention.quick_send_ttl_secs = self.quick_send_ttl_secs();
        s
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_shelf_settings<T>(&self, read: impl FnOnce(&ShelfSettings) -> T) -> T {
        read(&self.live.lock().unwrap_or_else(|e| e.into_inner()).shelf)
    }

    pub fn update_settings(&self, patch: SettingsPatch) -> Result<SettingsSnapshot> {
        self.update_settings_checked(
            patch,
            #[cfg(feature = "shelf")]
            |_| Ok(()),
        )
    }

    pub(crate) fn update_settings_checked(
        &self,
        patch: SettingsPatch,
        #[cfg(feature = "shelf")] check_shelf: impl FnOnce(&ShelfSettings) -> Result<()>,
    ) -> Result<SettingsSnapshot> {
        #[cfg(feature = "shelf")]
        let _settings = self.lock_settings();
        #[cfg(feature = "shelf")]
        let new_shelf = if let Some(shelf_patch) = patch.shelf {
            let mut shelf = self.shelf_settings();
            shelf_patch.apply(&mut shelf)?;
            Some(shelf)
        } else {
            None
        };
        let mut persist_cfg = false;
        #[cfg(feature = "shelf")]
        if new_shelf.is_some() {
            persist_cfg = true;
        }
        let mut new_receive_dir: Option<PathBuf> = None;
        let mut new_quick_ttl: Option<u64> = None;
        let mut new_ui_port: Option<u16> = None;
        let mut new_device_name: Option<Option<String>> = None;

        if let Some(ref recv) = patch.receive_dir {
            let trimmed = recv.trim();
            if trimmed.is_empty() {
                bail!("Choose a folder for received files");
            }
            let p = PathBuf::from(trimmed);
            std::fs::create_dir_all(&p)?;
            new_receive_dir = Some(p);
            persist_cfg = true;
        }

        if let Some(ttl) = patch.quick_send_ttl_secs {
            if !(MIN_QUICK_TTL_SECS..=MAX_QUICK_TTL_SECS).contains(&ttl) {
                bail!("Quick Send auto-delete must be between 5 minutes and 30 days");
            }
            #[cfg(not(feature = "shelf"))]
            self.quick_send_ttl_secs.store(ttl, Ordering::Relaxed);
            new_quick_ttl = Some(ttl);
            persist_cfg = true;
        }

        if let Some(port) = patch.ui_port {
            if port < 1024 {
                bail!("Enter a port between 1024 and 65535");
            }
            new_ui_port = Some(port);
            persist_cfg = true;
        }

        if let Some(ref name) = patch.device_name {
            let trimmed = name.trim();
            if trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
                bail!("This name is too long. Choose a shorter one");
            }
            new_device_name = Some(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            });
            persist_cfg = true;
        }

        #[cfg(feature = "shelf")]
        if let Some(shelf) = &new_shelf {
            check_shelf(shelf)?;
        }

        if let Some(enable) = patch.start_on_login {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            crate::autostart::set_enabled(enable, self.config_path.as_deref())?;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            crate::autostart::set_enabled(enable)?;
            self.notify_tray_autostart_changed();
        }

        if persist_cfg {
            if let Some(cfg_path) = &self.config_path {
                crate::update_config_file(
                    cfg_path,
                    new_receive_dir.as_deref(),
                    new_quick_ttl,
                    new_ui_port,
                    new_device_name.as_ref().map(|o| o.as_deref()),
                    #[cfg(feature = "shelf")]
                    new_shelf.as_ref(),
                )?;
            }
            #[cfg(feature = "shelf")]
            if let Some(ttl) = new_quick_ttl {
                if let Some(bridge) = self.shelf_bridge.get() {
                    if let Err(err) = bridge.set_quick_ttl(ttl) {
                        self.record_error(format!(
                            "Shelf could not update Quick Send expiry: {err:#}"
                        ));
                    }
                }
                self.quick_send_ttl_secs.store(ttl, Ordering::Relaxed);
            }
            let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "shelf")]
            if let Some(shelf) = new_shelf {
                g.shelf = shelf;
            }
            if let Some(p) = new_receive_dir {
                g.receive_dir = p;
            }
            if let Some(port) = new_ui_port {
                g.ui_port = port;
            }
            if let Some(name) = new_device_name {
                g.device_name = name;
            }
        }

        #[cfg(feature = "shelf")]
        self.notify_settings_changed();
        #[cfg(feature = "shelf")]
        if let Some(peers) = self.peers.get() {
            peers.preferences(
                self.device_name(),
                self.with_shelf_settings(|s| s.device_sync.clone()),
            );
        }
        Ok(self.settings_snapshot())
    }

    /// Mark a background operation in progress so idle memory release waits until it finishes
    /// and the agent stays quiet for [`IDLE_RELEASE_QUIET`].
    pub(crate) fn begin_background_work(self: &Arc<Self>) -> BackgroundWorkGuard {
        let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
        state.busy += 1;
        state.quick_deadline = None;
        state.settle_deadline = None;
        drop(state);
        BackgroundWorkGuard {
            runtime: Arc::clone(self),
        }
    }

    fn finish_background_work(&self) {
        let should_wake = {
            let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            state.busy = state.busy.saturating_sub(1);
            if state.busy == 0 && !state.shelf_open {
                let now = Instant::now();
                state.quick_deadline = Some(now + IDLE_RELEASE_QUIET);
                state.settle_deadline = Some(now + POST_HIDE_SETTLE_QUIET);
                true
            } else {
                false
            }
        };
        if should_wake {
            self.wake_maintenance();
        }
    }

    /// Track whether the desktop shelf window is opening, visible, or animating closed.
    /// Opening cancels any pending idle release so background trims never touch an open shelf.
    /// Closing arms a one-shot follow-up release after [`POST_HIDE_SETTLE_QUIET`] to reclaim pages
    /// faulted by OS threadpool workers exiting after hide.
    #[cfg_attr(not(all(windows, feature = "shelf")), allow(dead_code))]
    pub(crate) fn set_shelf_open(&self, open: bool) {
        #[cfg(feature = "shelf")]
        if open {
            if let Some(service) = self.cloud_backup.get() {
                service.opened();
            }
        }
        let should_wake = {
            let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            let was_open = state.shelf_open;
            state.shelf_open = open;
            if open {
                state.quick_deadline = None;
                state.settle_deadline = None;
                false
            } else if was_open && state.busy == 0 {
                state.settle_deadline = Some(Instant::now() + POST_HIDE_SETTLE_QUIET);
                true
            } else {
                false
            }
        };
        if should_wake {
            self.wake_maintenance();
        }
    }

    /// Record a short background event (e.g. a completed thumbnail write, LAN connection exit, or
    /// transfer) so idle memory release runs once work stays quiet for [`IDLE_RELEASE_QUIET`],
    /// followed by one delayed [`POST_HIDE_SETTLE_QUIET`] pass for OS threadpool exits.
    pub(crate) fn note_background_activity(&self) {
        let should_wake = {
            let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            if state.busy == 0 && !state.shelf_open {
                let now = Instant::now();
                state.quick_deadline = Some(now + IDLE_RELEASE_QUIET);
                state.settle_deadline = Some(now + POST_HIDE_SETTLE_QUIET);
                true
            } else {
                false
            }
        };
        if should_wake {
            self.wake_maintenance();
        }
    }

    /// Like [`Self::note_background_activity`] for a regular exchange that starts no threads: one
    /// release after it, without putting off a pending settle pass.
    #[cfg(feature = "shelf")]
    pub(crate) fn note_brief_activity(&self) {
        let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
        if state.busy == 0 && !state.shelf_open {
            state.quick_deadline = Some(Instant::now() + IDLE_RELEASE_QUIET);
            drop(state);
            self.wake_maintenance();
        }
    }

    /// Run the closed-state memory release path (SQLite page cache + free heap pages + cold WS)
    /// only when the shelf is closed and no background work is active.
    pub(crate) fn release_closed_memory(&self) -> bool {
        {
            let state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            if state.busy > 0 || state.shelf_open {
                return false;
            }
        }
        #[cfg(feature = "shelf")]
        if let Some(bridge) = self.shelf_bridge.get() {
            bridge.store().release_memory();
        }
        {
            let state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            if state.busy > 0 || state.shelf_open {
                return false;
            }
        }
        trim_memory();
        true
    }

    /// Check the debounced idle-release deadlines. Runs [`Self::release_closed_memory`] if either
    /// stage is due; returns the next remaining wait duration if another stage is still armed.
    pub(crate) fn poll_idle_release(&self, now: Instant) -> Option<Duration> {
        let (due, next_wait) = {
            let mut state = self.idle_release.lock().unwrap_or_else(|e| e.into_inner());
            if state.busy > 0 || state.shelf_open {
                state.quick_deadline = None;
                state.settle_deadline = None;
                return None;
            }
            let mut due = false;
            if state.quick_deadline.is_some_and(|d| now >= d) {
                state.quick_deadline = None;
                due = true;
            }
            if state.settle_deadline.is_some_and(|d| now >= d) {
                state.settle_deadline = None;
                due = true;
            }
            let next = match (state.quick_deadline, state.settle_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            (due, next.map(|d| d.saturating_duration_since(now)))
        };
        if due {
            self.release_closed_memory();
        }
        next_wait
    }

    fn wake_maintenance(&self) {
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        *w = true;
        self.wake_cv.notify_all();
    }

    /// Wait up to `dur` for a wake or shutdown.
    /// Returns `false` if shutdown was requested.
    pub fn wait_or_shutdown(&self, dur: Duration) -> bool {
        if self.is_shutdown() {
            return false;
        }
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        if *w {
            *w = false;
            return !self.is_shutdown();
        }
        let (mut w, _) = self
            .wake_cv
            .wait_timeout(w, dur)
            .unwrap_or_else(|e| e.into_inner());
        *w = false;
        !self.is_shutdown()
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(feature = "shelf")]
        self.notify_settings_changed();
        self.wake_tray_thread();
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        *w = true;
        self.wake_cv.notify_all();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

fn push_event(recent: &mut VecDeque<ActivityEvent>, kind: &str, message: String) {
    recent.push_front(ActivityEvent {
        at: now_secs(),
        kind: kind.to_string(),
        message,
    });
    while recent.len() > MAX_RECENT {
        recent.pop_back();
    }
}

/// [`trim_memory`] once transfers have been quiet for a moment. Trimming after every received file
/// emptied the working set between back-to-back requests, so each next file faulted everything back
/// in (about 20 ms per small file, docs/LAN_SPEED.md). One trim after the burst keeps the RAM win.
pub fn trim_memory_when_idle() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static PENDING: AtomicBool = AtomicBool::new(false);
    const QUIET_MS: u64 = 3000;
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    };
    LAST.store(now(), Ordering::Relaxed);
    if PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("trim-idle".into())
        .stack_size(64 * 1024)
        .spawn(move || loop {
            let quiet = now().saturating_sub(LAST.load(Ordering::Relaxed));
            if quiet >= QUIET_MS {
                PENDING.store(false, Ordering::Release);
                trim_memory();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(QUIET_MS - quiet));
        });
    if spawned.is_err() {
        PENDING.store(false, Ordering::Release);
    }
}

/// Give free heap memory back to the OS and trim cold working-set pages, after the shelf hides and
/// when transfers go quiet. Hot pages fault back in quickly if needed. The OS calls are per
/// platform in `os_memory.rs` (Windows: heap compact/decommit + working-set trim; glibc Linux:
/// `malloc_trim`; macOS: malloc zone pressure relief).
pub fn trim_memory() {
    crate::os_memory::release_free_heap();
    crate::os_memory::trim_working_set();
}

/// Normalize a Windows filesystem path for Shell APIs (`ShellExecuteW`,
/// `SHOpenFolderAndSelectItems`, `explorer.exe /select`): strip `\\?\` / `\\?\UNC\` verbatim
/// prefixes, convert `/` to `\`, collapse duplicate internal separators while keeping a UNC
/// `\\` prefix, and drop a trailing `\` unless it is a drive root like `C:\`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn normalize_windows_path_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (unc, body) = if let Some(rest) = trimmed
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| trimmed.strip_prefix(r"\\?\unc\"))
    {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        (false, rest)
    } else if let Some(rest) = trimmed
        .strip_prefix(r"\\")
        .or_else(|| trimmed.strip_prefix("//"))
    {
        (true, rest)
    } else {
        (false, trimmed)
    };
    let mut out = String::with_capacity(trimmed.len());
    if unc {
        out.push_str(r"\\");
    }
    let mut prev_sep = unc;
    for ch in body.chars() {
        let ch = if ch == '/' { '\\' } else { ch };
        if ch == '\\' {
            if prev_sep {
                continue;
            }
            prev_sep = true;
        } else {
            prev_sep = false;
        }
        out.push(ch);
    }
    while out.ends_with('\\') {
        let is_drive_root =
            out.len() == 3 && out.as_bytes()[0].is_ascii_alphabetic() && out.as_bytes()[1] == b':';
        if is_drive_root || out == r"\\" {
            break;
        }
        out.pop();
    }
    out
}

/// Resolve and normalize a path for Windows Explorer / `SHOpenFolderAndSelectItems`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn normalize_windows_reveal_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        }
    });
    normalize_windows_path_str(&resolved.to_string_lossy())
}

/// Format the raw argument string passed to `explorer.exe` when falling back from
/// `SHOpenFolderAndSelectItems`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn windows_explorer_select_arg(normalized: &str) -> String {
    let escaped = normalized.replace('"', "");
    format!("/select,\"{escaped}\"")
}

/// One OS call made by [`open_target`] / [`reveal_in_folder`]. Built by pure functions (one per
/// OS) so tests assert the exact verb, program, path and arguments without launching anything.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum OsCall {
    /// Windows `ShellExecuteW(NULL, "open", file, NULL, NULL, SW_SHOWNORMAL)`.
    ShellOpen { file: String },
    /// Windows `SHOpenFolderAndSelectItems(ILCreateFromPathW(path))`, falling back to
    /// `explorer.exe <explorer_arg>` (`/select,"<path>"`) when the shell call fails.
    ShellSelect { path: String, explorer_arg: String },
    /// macOS / Linux: run `program args…` on a worker thread and reap it.
    Spawn {
        program: &'static str,
        args: Vec<std::ffi::OsString>,
    },
    /// Linux `org.freedesktop.FileManager1.ShowItems([uri], "")`; when no file manager answers,
    /// `xdg-open <fallback_dir>` opens the parent folder (without a selection).
    ShowItems { uri: String, fallback_dir: PathBuf },
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn windows_open_call(target: &str) -> OsCall {
    let file = if target.contains("://") {
        target.to_owned()
    } else {
        normalize_windows_path_str(target)
    };
    OsCall::ShellOpen { file }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn windows_reveal_call(normalized: String) -> Option<OsCall> {
    if normalized.is_empty() {
        return None;
    }
    Some(OsCall::ShellSelect {
        explorer_arg: windows_explorer_select_arg(&normalized),
        path: normalized,
    })
}

#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) fn unix_open_call(program: &'static str, target: &str) -> OsCall {
    OsCall::Spawn {
        program,
        args: vec![target.into()],
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn macos_reveal_call(canonical: &Path) -> OsCall {
    OsCall::Spawn {
        program: "/usr/bin/open",
        args: vec!["-R".into(), canonical.as_os_str().to_owned()],
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn linux_reveal_call(canonical: &Path) -> OsCall {
    OsCall::ShowItems {
        uri: crate::xdg::encode_file_uri_bytes(canonical.as_os_str().as_encoded_bytes()),
        fallback_dir: canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| canonical.to_path_buf()),
    }
}

/// The call [`open_target`] makes on this OS.
pub(crate) fn open_call(target: &str) -> OsCall {
    #[cfg(windows)]
    {
        windows_open_call(target)
    }
    #[cfg(target_os = "macos")]
    {
        unix_open_call("/usr/bin/open", target)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unix_open_call("xdg-open", target)
    }
}

/// The call [`reveal_in_folder`] makes on this OS, on a canonical path (symlinks resolved; no
/// `\\?\` prefix or `/` separators on Windows, which Explorer rejects by opening a default
/// folder instead of selecting the file). `None` for an empty path.
pub(crate) fn reveal_call(path: &Path) -> Option<OsCall> {
    if path.as_os_str().is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        windows_reveal_call(normalize_windows_reveal_path(path))
    }
    #[cfg(unix)]
    {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        #[cfg(target_os = "macos")]
        {
            Some(macos_reveal_call(&canonical))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Some(linux_reveal_call(&canonical))
        }
    }
}

/// Let whatever window the call brings up (the app, Explorer) take the foreground: the shelf is
/// in front now and hides right after, so Windows would otherwise refuse the switch.
#[cfg(windows)]
fn allow_foreground_handoff() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    unsafe {
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

fn run_os_call(call: OsCall) {
    match call {
        #[cfg(windows)]
        OsCall::ShellOpen { file } => {
            let _ = shell_open(&file);
        }
        #[cfg(windows)]
        OsCall::ShellSelect { path, explorer_arg } => {
            allow_foreground_handoff();
            let _ = std::thread::Builder::new()
                .name("reveal-folder".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    if !windows_shell_select_item(&path) {
                        use std::os::windows::process::CommandExt;
                        let _ = std::process::Command::new(
                            PathBuf::from(
                                std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
                            )
                            .join("explorer.exe"),
                        )
                            .raw_arg(explorer_arg)
                            .spawn();
                    }
                });
        }
        #[cfg(unix)]
        OsCall::Spawn { program, args } => {
            let _ = std::thread::Builder::new()
                .name("open-target".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let refs: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_os_str()).collect();
                    spawn_and_reap(program, &refs);
                });
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        OsCall::ShowItems { uri, fallback_dir } => {
            let _ = std::thread::Builder::new()
                .name("reveal-folder".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    #[cfg(all(target_os = "linux", feature = "shelf"))]
                    if dbus_show_item(&uri) {
                        return;
                    }
                    let _ = &uri;
                    spawn_and_reap("xdg-open", &[fallback_dir.as_os_str()]);
                });
        }
        #[allow(unreachable_patterns)]
        _ => {}
    }
}

/// Open a URL, folder, or file in the OS default handler without invoking a shell (`cmd.exe`),
/// so filenames containing `&`, `%`, `^`, or spaces are never interpreted as shell metacharacters.
pub fn open_target(target: &str) {
    run_os_call(open_call(target));
}

#[cfg(windows)]
fn shell_open(file: &str) -> std::io::Result<()> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    allow_foreground_handoff();
    let operation: Vec<_> = "open".encode_utf16().chain([0]).collect();
    let file: Vec<_> = file.encode_utf16().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), operation.as_ptr(), file.as_ptr(),
                      std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    if result as isize <= 32 {
        return Err(std::io::Error::other("Could not open the system handler"));
    }
    Ok(())
}

#[cfg(feature = "shelf")]
pub(crate) fn open_sign_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    return shell_open(url);
    #[cfg(unix)]
    {
        let OsCall::Spawn { program, args } = open_call(url) else { unreachable!() };
        let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
        let mut child = spawn_opener(program, &args)?;
        // Some Linux openers run the browser themselves. Do not wait for that browser to close.
        std::thread::sleep(Duration::from_millis(100));
        match child.try_wait()? {
            Some(status) if !status.success() => Err(std::io::Error::other("Could not open the browser")),
            Some(_) => Ok(()),
            None => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(())
            }
        }
    }
}

#[cfg(unix)]
fn spawn_and_reap(program: &str, args: &[&std::ffi::OsStr]) {
    if let Ok(mut child) = spawn_opener(program, args) {
        let _ = child.wait();
    }
}

#[cfg(unix)]
fn spawn_opener(program: &str, args: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Without it a program that runs already would open this behind the other windows.
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    if let Some(token) = cloudwind_platform::linux::activation_token() {
        command.env("XDG_ACTIVATION_TOKEN", &token).env("DESKTOP_STARTUP_ID", token);
    }
    command.spawn()
}

#[cfg(all(target_os = "linux", feature = "shelf"))]
fn dbus_show_item(uri: &str) -> bool {
    if !crate::xdg::has_session_bus() {
        return false;
    }
    futures_lite::future::block_on(async {
        let conn = zbus::connection::Builder::session()
            .ok()?
            // A file manager that has to start first takes a few seconds.
            .method_timeout(Duration::from_secs(10))
            .build()
            .await
            .ok()?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
        )
        .await
        .ok()?;
        let uris = [uri];
        let token = cloudwind_platform::linux::activation_token().unwrap_or_default();
        proxy
            .call::<_, _, ()>("ShowItems", &(&uris[..], token))
            .await
            .ok()?;
        Some(())
    })
    .is_some()
}

/// Reveal a specific file in the OS file manager with it selected (Windows Explorer, macOS
/// Finder, Linux FileManager1); see [`reveal_call`].
pub fn reveal_in_folder(path: &Path) {
    if let Some(call) = reveal_call(path) {
        run_os_call(call);
    }
}

#[cfg(windows)]
fn windows_shell_select_item(normalized: &str) -> bool {
    use std::iter::once;
    use windows_sys::Win32::{
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems},
    };
    let wide: Vec<u16> = normalized.encode_utf16().chain(once(0)).collect();
    unsafe {
        let co_hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let pidl = ILCreateFromPathW(wide.as_ptr());
        let ok = if !pidl.is_null() {
            let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
            ILFree(pidl);
            hr >= 0
        } else {
            false
        };
        if co_hr >= 0 {
            CoUninitialize();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_runtime() -> Arc<Runtime> {
        Arc::new(Runtime::new(
            None,
            std::env::temp_dir(),
            3600,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ))
    }

    #[test]
    fn idle_release_waits_for_all_guards_and_quiet_window() {
        let rt = test_runtime();
        let g1 = rt.begin_background_work();
        let g2 = rt.begin_background_work();
        assert!(!rt.release_closed_memory());
        assert_eq!(rt.poll_idle_release(Instant::now()), None);

        drop(g1);
        assert!(!rt.release_closed_memory());
        assert_eq!(rt.poll_idle_release(Instant::now()), None);

        drop(g2);
        let remaining = rt
            .poll_idle_release(Instant::now())
            .expect("dropping last guard should arm idle release");
        assert!(remaining <= IDLE_RELEASE_QUIET);

        // Once the quick quiet period passes, poll runs it and keeps the one-shot settle armed.
        let after_quick = Instant::now() + IDLE_RELEASE_QUIET + Duration::from_millis(10);
        let settle_rem = rt
            .poll_idle_release(after_quick)
            .expect("delayed post-activity settle should remain armed after quick release");
        assert!(settle_rem <= POST_HIDE_SETTLE_QUIET);

        // Once the delayed settle passes, both stages are disarmed (zero further idle wakeups).
        let after_settle = Instant::now() + POST_HIDE_SETTLE_QUIET + Duration::from_millis(10);
        assert_eq!(rt.poll_idle_release(after_settle), None);
        assert_eq!(rt.poll_idle_release(after_settle), None);
    }

    #[test]
    fn idle_release_skips_and_cancels_while_shelf_open() {
        let rt = test_runtime();
        rt.note_background_activity();
        assert!(rt.poll_idle_release(Instant::now()).is_some());

        rt.set_shelf_open(true);
        assert!(!rt.release_closed_memory());
        assert_eq!(
            rt.poll_idle_release(Instant::now() + IDLE_RELEASE_QUIET),
            None
        );

        // Activity while open does not arm a release.
        let g = rt.begin_background_work();
        drop(g);
        assert_eq!(rt.poll_idle_release(Instant::now()), None);

        rt.set_shelf_open(false);
        let follow_up = rt
            .poll_idle_release(Instant::now())
            .expect("closing an open shelf should arm one-shot post-hide settle");
        assert!(follow_up <= POST_HIDE_SETTLE_QUIET);
        assert!(rt.release_closed_memory());
        let after = Instant::now() + POST_HIDE_SETTLE_QUIET + Duration::from_millis(10);
        assert_eq!(rt.poll_idle_release(after), None);
        // Closing again when already closed does not re-arm.
        rt.set_shelf_open(false);
        assert_eq!(rt.poll_idle_release(Instant::now()), None);

        // Short background activity right after closing keeps both quick and delayed settles armed.
        rt.set_shelf_open(true);
        rt.set_shelf_open(false);
        rt.note_background_activity();
        let after_quick = Instant::now() + IDLE_RELEASE_QUIET + Duration::from_millis(10);
        let remaining = rt
            .poll_idle_release(after_quick)
            .expect("delayed settle must remain armed after short burst");
        assert!(remaining <= POST_HIDE_SETTLE_QUIET);
        let after_settle = Instant::now() + POST_HIDE_SETTLE_QUIET + Duration::from_millis(10);
        assert_eq!(rt.poll_idle_release(after_settle), None);
        assert_eq!(rt.poll_idle_release(after_settle), None);
    }

    #[test]
    fn windows_reveal_path_normalization_strips_verbatim_and_fixes_slashes() {
        assert_eq!(
            normalize_windows_path_str(
                r"C:\Users\alice\.config/cloudwind\state\shelf\blob-1\clip.png"
            ),
            r"C:\Users\alice\.config\cloudwind\state\shelf\blob-1\clip.png"
        );
        assert_eq!(
            normalize_windows_path_str(r"\\?\C:\Users\alice\My Videos\demo, clip (1).mp4"),
            r"C:\Users\alice\My Videos\demo, clip (1).mp4"
        );
        assert_eq!(
            normalize_windows_path_str(r"\\?\UNC\fileserver\share\dir/photo.jpg"),
            r"\\fileserver\share\dir\photo.jpg"
        );
        assert_eq!(
            normalize_windows_path_str(r"\\fileserver\share//nested//日本語 — café.png"),
            r"\\fileserver\share\nested\日本語 — café.png"
        );
        assert_eq!(normalize_windows_path_str(r"C:\"), r"C:\");
        assert_eq!(
            normalize_windows_path_str(r"C:\Users\alice\"),
            r"C:\Users\alice"
        );
        assert_eq!(
            windows_explorer_select_arg(r"C:\Users\alice\My Videos\demo, clip (1).mp4"),
            r#"/select,"C:\Users\alice\My Videos\demo, clip (1).mp4""#
        );
    }

    #[test]
    fn os_call_builders_pass_exact_paths_and_arguments() {
        // Windows: ShellExecuteW("open", file) gets a backslash-only path; URLs pass through.
        assert_eq!(
            windows_open_call(r"C:\Users\alice\.config/cloudwind\state\shelf\clip.png"),
            OsCall::ShellOpen {
                file: r"C:\Users\alice\.config\cloudwind\state\shelf\clip.png".into()
            }
        );
        assert_eq!(
            windows_open_call("https://example.org/docs/guide"),
            OsCall::ShellOpen {
                file: "https://example.org/docs/guide".into()
            }
        );
        // Windows: SHOpenFolderAndSelectItems on the path; explorer.exe /select,"…" fallback.
        assert_eq!(
            windows_reveal_call(r"C:\Users\alice\My Videos\demo, clip (1).mp4".into()),
            Some(OsCall::ShellSelect {
                path: r"C:\Users\alice\My Videos\demo, clip (1).mp4".into(),
                explorer_arg: r#"/select,"C:\Users\alice\My Videos\demo, clip (1).mp4""#.into(),
            })
        );
        assert_eq!(windows_reveal_call(String::new()), None);
        // macOS: /usr/bin/open <target> and /usr/bin/open -R <file>.
        assert_eq!(
            unix_open_call("/usr/bin/open", "/Users/alice/My Videos/clip.mp4"),
            OsCall::Spawn {
                program: "/usr/bin/open",
                args: vec!["/Users/alice/My Videos/clip.mp4".into()],
            }
        );
        assert_eq!(
            macos_reveal_call(Path::new("/Users/alice/My Videos/clip.mp4")),
            OsCall::Spawn {
                program: "/usr/bin/open",
                args: vec!["-R".into(), "/Users/alice/My Videos/clip.mp4".into()],
            }
        );
        // Linux: FileManager1.ShowItems(["file://…"]) with xdg-open <parent> as the fallback.
        assert_eq!(
            linux_reveal_call(Path::new("/home/alice/My File #1.png")),
            OsCall::ShowItems {
                uri: "file:///home/alice/My%20File%20%231.png".into(),
                fallback_dir: PathBuf::from("/home/alice"),
            }
        );
        assert_eq!(reveal_call(Path::new("")), None);

        // This OS, on a real file: the platform call gets the canonical path.
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("My Folder").join("café, shot (1).png");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, b"png").unwrap();
        #[cfg(windows)]
        {
            // A mixed-slash path like the old default_config_path() produced on Windows.
            let mixed = PathBuf::from(format!(
                "{}/My Folder\\café, shot (1).png",
                dir.path().display()
            ));
            let Some(OsCall::ShellSelect { path, explorer_arg }) = reveal_call(&mixed) else {
                panic!("expected ShellSelect");
            };
            assert!(
                !path.starts_with(r"\\?\"),
                "must strip verbatim prefix: {path}"
            );
            assert!(
                !path.contains('/'),
                "must contain no forward slashes: {path}"
            );
            assert!(
                path.ends_with(r"\My Folder\café, shot (1).png"),
                "got {path}"
            );
            assert_eq!(explorer_arg, format!("/select,\"{path}\""));
            assert_eq!(
                open_call(&mixed.to_string_lossy()),
                OsCall::ShellOpen {
                    file: normalize_windows_path_str(&mixed.to_string_lossy())
                }
            );
        }
        #[cfg(target_os = "macos")]
        assert_eq!(
            reveal_call(&nested),
            Some(macos_reveal_call(&std::fs::canonicalize(&nested).unwrap()))
        );
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(
            reveal_call(&nested),
            Some(linux_reveal_call(&std::fs::canonicalize(&nested).unwrap()))
        );
    }
}

#[cfg(test)]
mod desktop_settings_tests {
    #[test]
    fn default_device_name_uses_a_neutral_fallback_and_valid_utf8() {
        assert_eq!(super::clean_host_name(" \t "), "My PC");
        assert_eq!(super::clean_host_name("localhost"), "My PC");
        assert_eq!(super::clean_host_name("localhost.localdomain"), "My PC");
        assert_eq!(super::clean_host_name("localhost.local"), "My PC");
        assert_eq!(super::clean_host_name("MacBook-Pro.local"), "MacBook-Pro");
        assert_eq!(super::clean_host_name("  Studio-PC  "), "Studio-PC");
        assert_eq!(super::clean_host_name(&"開".repeat(30)).len(), 63);
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn secret_and_excluded_apps_settings_patch_roundtrips() {
        let patch: super::SettingsPatch = serde_json::from_value(serde_json::json!({
            "shelf": {
                "detect_secrets": false,
                "require_auth_for_secrets": false,
                "excluded_apps": ["  Slack.exe ", "slack.exe", "KeePassXC\n", ""]
            }
        }))
        .unwrap();
        let shelf = patch.shelf.unwrap();
        assert_eq!(shelf.detect_secrets, Some(false));
        assert_eq!(shelf.require_auth_for_secrets, Some(false));
        assert_eq!(
            shelf.excluded_apps,
            Some(vec![
                "  Slack.exe ".into(),
                "slack.exe".into(),
                "KeePassXC\n".into(),
                "".into()
            ])
        );
    }
}

/// A global shortcut from Settings: blank turns it off, otherwise it must parse and use a
/// modifier. Returned in canonical form.
#[cfg(feature = "shelf")]
fn checked_shortcut(spec: &str) -> Result<String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(String::new());
    }
    let parsed = cloudwind_platform::parse_hotkey(spec)?;
    if !parsed.modifiers.any() {
        bail!("Choose a shortcut with at least one modifier");
    }
    Ok(parsed.to_string())
}
