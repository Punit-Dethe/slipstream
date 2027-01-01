//! [`ShelfApi`]: what the shelf UI needs from the rest of the agent. Implemented by the agent
//! (WP-M) and by `fake::FakeShelfApi` for UI work.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{mpsc::Receiver, Arc},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{Result, ShelfError},
    model::{CategoryId, ItemId},
    retention::RetentionPolicy,
    store::{EventWake, ItemStore},
};

/// Default global hotkey (SHELF_PLAN 11.2).
/// Linux uses the family of the other defaults: `Ctrl+Shift+V` is how every terminal there pastes.
pub const DEFAULT_HOTKEY: &str = if cfg!(target_os = "linux") {
    "Alt+Shift+V"
} else {
    "Ctrl+Shift+V"
};
/// Default "capture the current selection into All" chord. `Alt+Shift` never types characters on
/// Windows/Linux and has no menu or AltGr clash; macOS uses `⌃⌥` (`Ctrl+Alt`) because `⌥` types
/// characters there (docs/research/FAST_CAPTURE_RETRIEVE.md §1.2).
pub const DEFAULT_CAPTURE_HOTKEY: &str = if cfg!(target_os = "macos") {
    "Ctrl+Alt+C"
} else {
    "Alt+Shift+C"
};
/// Default "screenshot a region into All" chord (same modifier family as capture).
pub const DEFAULT_SCREENSHOT_HOTKEY: &str = if cfg!(target_os = "macos") {
    "Ctrl+Alt+S"
} else {
    "Alt+Shift+S"
};
/// Default "start / stop Paste Stack collect mode" chord. macOS matches the Paste app (`⇧⌘C`) so
/// switchers feel at home; Windows/Linux use `Alt+Shift+P` because `Ctrl+Shift+C` is copy in
/// terminals and the DevTools inspector (docs/research/FAST_CAPTURE_RETRIEVE.md §1.2).
pub const DEFAULT_PASTE_STACK_HOTKEY: &str = if cfg!(target_os = "macos") {
    "Cmd+Shift+C"
} else {
    "Alt+Shift+P"
};
/// Wayland's GlobalShortcuts portal binds a fixed action list, so per-collection capture there
/// uses this many "Capture to slot N" actions whose target is picked in Settings.
pub const PORTAL_CAPTURE_SLOTS: usize = 3;
/// Default dwell time before resting at the screen edge opens the shelf.
pub const DEFAULT_HOVER_OPEN_DELAY_MS: u32 = 200;
/// Lower bound for the hover dwell delay (`0` = instant).
pub const MIN_HOVER_OPEN_DELAY_MS: u32 = 0;
/// Upper bound for the hover dwell delay (`2000` ms = 2 seconds).
pub const MAX_HOVER_OPEN_DELAY_MS: u32 = 2000;

/// Clamp a user-supplied hover-open dwell delay into the supported range.
pub fn clamp_hover_open_delay_ms(ms: u32) -> u32 {
    ms.clamp(MIN_HOVER_OPEN_DELAY_MS, MAX_HOVER_OPEN_DELAY_MS)
}

/// Identifies a send target.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub String);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Device type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceType {
    Mobile,
    #[default]
    Desktop,
}

/// A paired send target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    /// Display name, e.g. "Pixel 8".
    pub alias: String,
    pub device_type: DeviceType,
    /// Currently reachable on the network.
    pub online: bool,
    /// A paired target that accepts sends for later pickup.
    #[serde(default)]
    pub queues_offline: bool,
}

impl Device {
    pub fn can_send(&self) -> bool {
        self.online || self.queues_offline
    }

    /// The entry that stands for every paired phone, not one device.
    pub fn is_group(&self) -> bool {
        self.id.0 == "all-phones"
    }
}

/// Handle to one outgoing transfer started by [`ShelfApi::send_to_device`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SendHandle(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum SendState {
    /// Stored locally, waiting for the phone to check in.
    Queued,
    Sending,
    Done,
    Cancelled,
    Expired,
    Failed(String),
}

impl SendState {
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            SendState::Done | SendState::Cancelled | SendState::Expired | SendState::Failed(_)
        )
    }
}

/// Progress of one outgoing transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendProgress {
    pub state: SendState,
    pub bytes_sent: u64,
    pub bytes_total: u64,
    pub items_done: u32,
    pub items_total: u32,
}

impl SendProgress {
    /// 0.0 ..= 1.0 (1.0 when there is nothing to send).
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            1.0
        } else {
            (self.bytes_sent as f64 / self.bytes_total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// A screen edge: where the shelf mounts (`ShelfSettings::position`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShelfEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl ShelfEdge {
    /// Left and right mount a vertical (column) shelf; top and bottom a horizontal one.
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Shelf card size: three tiers (`Small` 156×124, `Default` 172×134, `Large` 188×144).
/// Legacy `"medium"` and `"compact"` values deserialize to `Default` for seamless upgrades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CardSize {
    #[serde(rename = "small")]
    Small,
    /// Standard size (172×134), labelled "Default" in the UI.
    #[default]
    #[serde(rename = "default", alias = "medium", alias = "compact")]
    Default,
    /// Full Figma catalog size (188×144), labelled "Large" in the UI.
    #[serde(rename = "large")]
    Large,
}

/// Visual attachment style for the shelf panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShelfStyle {
    /// Attached to the screen edge with concave outer flares (default).
    #[default]
    Docked,
    /// Detached from the screen edge by a small gap with all four corners rounded.
    Floating,
}

/// Shelf-only color scheme preference (the desktop app stays dark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShelfAppearance {
    #[default]
    Dark,
    Light,
    System,
}

/// Overall shelf size tier (5 steps; `Medium` matches the original shelf footprint).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShelfSize {
    ExtraSmall,
    Small,
    #[default]
    Medium,
    Large,
    ExtraLarge,
}

impl ShelfSize {
    /// 0..=4 index matching `ShelfWindow.shelf-size-tier`.
    pub fn tier_index(self) -> i32 {
        match self {
            Self::ExtraSmall => 0,
            Self::Small => 1,
            Self::Medium => 2,
            Self::Large => 3,
            Self::ExtraLarge => 4,
        }
    }

    pub fn from_tier_index(index: i32) -> Self {
        match index {
            0 => Self::ExtraSmall,
            1 => Self::Small,
            3 => Self::Large,
            4 => Self::ExtraLarge,
            _ => Self::Medium,
        }
    }

    /// Map a legacy 5-step tier onto the continuous `0..=100` Shelf breadth scale (50 = center).
    pub fn default_breadth(self) -> u8 {
        match self {
            Self::ExtraSmall => 17,
            Self::Small => 33,
            Self::Medium => 50,
            Self::Large => 67,
            Self::ExtraLarge => 83,
        }
    }

    /// Nearest legacy tier for a `0..=100` Shelf breadth value.
    pub fn from_breadth(breadth: u8) -> Self {
        match breadth.min(100) {
            0..=24 => Self::ExtraSmall,
            25..=41 => Self::Small,
            42..=58 => Self::Medium,
            59..=75 => Self::Large,
            _ => Self::ExtraLarge,
        }
    }
}

/// What a per-collection global shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutKind {
    /// Open the shelf straight on the collection.
    Open,
    /// Save the current selection (or clipboard) into the collection.
    Capture,
    /// Snip a screen region into the collection with the OS screenshot tool.
    Screenshot,
}

impl ShortcutKind {
    pub const ALL: [Self; 3] = [Self::Open, Self::Capture, Self::Screenshot];
}

/// Opt-in global shortcuts and capture visibility of one collection. None are bound by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollectionShortcuts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    /// When true, items captured or screenshotted via this collection's shortcuts stay only in
    /// this collection and are hidden from All (History).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_out_of_all: bool,
}

impl CollectionShortcuts {
    pub fn get(&self, kind: ShortcutKind) -> Option<&str> {
        match kind {
            ShortcutKind::Open => self.open.as_deref(),
            ShortcutKind::Capture => self.capture.as_deref(),
            ShortcutKind::Screenshot => self.screenshot.as_deref(),
        }
    }

    /// Set or clear (`None` or blank) one shortcut.
    pub fn set(&mut self, kind: ShortcutKind, spec: Option<String>) {
        let spec = spec
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        match kind {
            ShortcutKind::Open => self.open = spec,
            ShortcutKind::Capture => self.capture = spec,
            ShortcutKind::Screenshot => self.screenshot = spec,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_none()
            && self.capture.is_none()
            && self.screenshot.is_none()
            && !self.keep_out_of_all
    }
}

/// What a global capture/screenshot/open shortcut does. The shelf's own open shortcut and the
/// capture pause toggle are separate settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    /// Capture the selection into All (`None`) or a collection.
    Capture(Option<CategoryId>),
    /// Screenshot a region into All (`None`) or a collection.
    Screenshot(Option<CategoryId>),
    /// Start or stop Paste Stack collect mode (stacks the shelf selection when it is open).
    PasteStack,
    /// Strip formatting from the current clipboard item and paste plain text.
    PastePlainText,
    /// Paste only the primary representation (files, image, or plain text) of the clipboard item.
    PastePrimaryType,
    /// Paste the most recent item copied locally on this device.
    PasteLatestLocal,
    /// Paste the most recent item synced from another paired device.
    PasteLatestRemote,
    /// Open the shelf on All (`None`) or a collection (`Some`).
    Open(Option<CategoryId>),
    /// Open the shelf directly on Drop (Quick Send).
    OpenDrop,
}

impl ShortcutAction {
    /// Short label for conflict messages, e.g. `Capture to All`.
    pub fn describe(&self, name_of: impl Fn(&CategoryId) -> String) -> String {
        match self {
            Self::Capture(None) => "Capture to All".into(),
            Self::Screenshot(None) => "Screenshot to All".into(),
            Self::Open(None) => "Open All".into(),
            Self::OpenDrop => "Open Drop".into(),
            Self::PasteStack => "Paste stack".into(),
            Self::PastePlainText => "Paste as plain text".into(),
            Self::PastePrimaryType => "Paste primary type only".into(),
            Self::PasteLatestLocal => "Paste latest local item".into(),
            Self::PasteLatestRemote => "Paste latest remote item".into(),
            Self::Capture(Some(id)) => format!("Capture to {}", name_of(id)),
            Self::Screenshot(Some(id)) => format!("Screenshot to {}", name_of(id)),
            Self::Open(Some(id)) => format!("Open {}", name_of(id)),
        }
    }
}

/// Clipboard sync with paired computers (docs/DEVICE_SYNC.md, "Settings"). The type switches and
/// the size limit apply both when sending and when receiving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSyncSettings {
    pub enabled: bool,
    /// Put the newest live clip from another computer on this computer's clipboard.
    pub write_clipboard: bool,
    /// Plain text, rich text and colors.
    pub text: bool,
    pub links: bool,
    pub images: bool,
    pub files: bool,
    /// Keep shared collections the same on all paired computers (docs/COLLECTION_SYNC.md).
    pub collections: bool,
    pub max_file_mb: u32,
}

impl DeviceSyncSettings {
    pub const MIN_FILE_MB: u32 = 1;
    pub const MAX_FILE_MB: u32 = 4096;

    pub fn max_file_bytes(&self) -> u64 {
        u64::from(self.max_file_mb.clamp(Self::MIN_FILE_MB, Self::MAX_FILE_MB)) << 20
    }
}

impl Default for DeviceSyncSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            write_clipboard: true,
            text: true,
            links: true,
            images: true,
            files: true,
            collections: true,
            max_file_mb: 512,
        }
    }
}

/// Shelf settings, persisted in the agent's existing config (SHELF_PLAN 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelfSettings {
    /// Master switch for the shelf.
    pub enabled: bool,
    /// Global hotkey spec, e.g. `"Ctrl+Shift+V"` (parsed by the platform crate).
    pub hotkey: String,
    /// Where the shelf mounts: top center (default), bottom center, or the left or right
    /// edge. The drag hot zone and the hover trigger follow this edge.
    pub position: ShelfEdge,
    /// Open the shelf when a drag enters the shelf's screen edge.
    pub hot_zone_enabled: bool,
    /// Legacy: the drag strip used to have its own edge. It now follows `position`; the field
    /// is kept (and mirrored from `position`) so older configs and clients still parse.
    pub hot_zone_edge: ShelfEdge,
    /// Open the shelf in normal mode when the pointer rests at the center of its edge.
    pub hover_open_enabled: bool,
    /// How long the pointer must rest at the edge before opening, in milliseconds.
    pub hover_open_delay_ms: u32,
    /// Reveal the shelf when an item arrives from another device.
    pub auto_reveal: bool,
    /// Capture the PC clipboard into the Clipboard lane. A new install starts with it on. The
    /// default is off, so that a config from before it was written keeps what its user knows.
    pub clipboard_capture: bool,
    pub keep_grain_out_of_all: bool,
    pub retention: RetentionPolicy,
    /// Fetch link titles / preview images (outbound requests; opt-in only).
    pub link_preview_opt_in: bool,
    /// Size of the shelf's cards (the shelf re-lays out live when it changes).
    pub card_size: CardSize,
    /// Clicking a card opens its preview panel (images, videos, SVG, text, colours). On by
    /// default; configs written before the setting existed load as on. An open preview holds
    /// one raster at panel size and grows the shelf window (docs/SHELF_PREVIEW.md).
    pub show_previews: bool,
    /// The line at the bottom of each card: app icon, type and age. On by default; configs written
    /// before the setting existed load as on.
    pub show_card_details: bool,
    /// Docked to the screen edge (default) or floating detached with all four corners rounded.
    pub style: ShelfStyle,
    /// Shelf-only appearance: Dark (default), Light, or Match system.
    pub appearance: ShelfAppearance,
    /// Legacy shelf size tier (Extra small .. Extra large; Medium = default).
    pub shelf_size: ShelfSize,
    /// Continuous Shelf breadth (`0..=100`, where `50` is centered default). When absent
    /// (configs written before the slider existed), falls back to `shelf_size.default_breadth()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf_breadth: Option<u8>,
    /// Card text size adjustment in tenths of a logical pixel (`-10..=10`, `0` = default,
    /// 2 steps down to 2 steps up in `0.5px` increments).
    #[serde(default)]
    pub card_text_size_delta: i16,
    /// Card base font weight (`300..=500`, default `400`, 2 steps down to 2 steps up in 50-unit increments).
    #[serde(default = "default_card_text_weight")]
    pub card_text_weight: u16,
    /// Dark-mode card surface tone (`0..=3`: Dark `#16171a` → Graphite `#1e1f22`).
    #[serde(default = "default_card_tone")]
    pub card_tone: u8,
    /// Dark-mode shelf background tone (`0..=3`: Black `#000000` → Charcoal `#0d0e12`).
    #[serde(default)]
    pub shelf_bg_tone: u8,
    /// Global "open the shelf on All" chord. Empty turns it off (off by default).
    pub open_all_hotkey: String,
    /// Global "open the shelf on Drop (Quick Send)" chord. Empty turns it off (off by default).
    pub open_drop_hotkey: String,
    /// Global "capture the selection into All" chord. Empty turns it off. Works even while
    /// `clipboard_capture` is off: pressing it is an explicit request to save.
    pub capture_hotkey: String,
    /// Global "screenshot a region into All" chord. Empty turns it off.
    pub screenshot_hotkey: String,
    /// Global "start / stop Paste Stack collect mode" chord. Empty turns it off.
    pub paste_stack_hotkey: String,
    /// Global "paste as plain text" chord. Empty turns it off (off by default).
    pub paste_plain_hotkey: String,
    /// Global "paste primary type only" chord. Empty turns it off (off by default).
    pub paste_primary_hotkey: String,
    /// Global "paste latest local item" chord. Empty turns it off (off by default).
    pub paste_latest_local_hotkey: String,
    /// Global "paste latest remote item" chord. Empty turns it off (off by default).
    pub paste_latest_remote_hotkey: String,
    /// Opt-in per-collection shortcuts keyed by `CategoryId`. Per machine: never synced to
    /// phones (macOS and Windows modifiers differ).
    pub collection_shortcuts: BTreeMap<String, CollectionShortcuts>,
    /// Wayland only: the collections behind the fixed "Capture to slot 1..3" portal actions
    /// (an empty string leaves a slot unused).
    pub portal_capture_slots: Vec<String>,
    /// Detect sensitive content (API keys, passwords, credit cards, etc.) and store concealed.
    pub detect_secrets: bool,
    /// Require OS authentication (Windows Hello / Touch ID / polkit) to reveal or copy secrets.
    pub require_auth_for_secrets: bool,
    /// Clipboard sync with paired computers (docs/DEVICE_SYNC.md).
    pub device_sync: DeviceSyncSettings,
    /// User-configured app names excluded from clipboard capture (merged with `DEFAULT_BLOCKLIST`).
    pub excluded_apps: Vec<String>,
}

impl ShelfSettings {
    /// Every global capture/screenshot/open binding in a stable order: the two defaults first,
    /// then collections by ID. Blank specs are skipped. The open-shelf `hotkey` and the capture
    /// pause chord are not included.
    pub fn shortcut_bindings(&self) -> Vec<(String, ShortcutAction)> {
        let mut out = Vec::new();
        let mut push = |spec: &str, action| {
            let spec = spec.trim();
            if !spec.is_empty() {
                out.push((spec.to_owned(), action));
            }
        };
        push(&self.open_all_hotkey, ShortcutAction::Open(None));
        push(&self.open_drop_hotkey, ShortcutAction::OpenDrop);
        push(&self.capture_hotkey, ShortcutAction::Capture(None));
        push(&self.screenshot_hotkey, ShortcutAction::Screenshot(None));
        push(&self.paste_stack_hotkey, ShortcutAction::PasteStack);
        push(&self.paste_plain_hotkey, ShortcutAction::PastePlainText);
        push(&self.paste_primary_hotkey, ShortcutAction::PastePrimaryType);
        push(&self.paste_latest_local_hotkey, ShortcutAction::PasteLatestLocal);
        push(&self.paste_latest_remote_hotkey, ShortcutAction::PasteLatestRemote);
        for (id, keys) in &self.collection_shortcuts {
            let id = CategoryId(id.clone());
            for kind in ShortcutKind::ALL {
                if let Some(spec) = keys.get(kind) {
                    let action = match kind {
                        ShortcutKind::Open => ShortcutAction::Open(Some(id.clone())),
                        ShortcutKind::Capture => ShortcutAction::Capture(Some(id.clone())),
                        ShortcutKind::Screenshot => ShortcutAction::Screenshot(Some(id.clone())),
                    };
                    push(spec, action);
                }
            }
        }
        out
    }

    /// Whether items captured or screenshotted directly into `id` should be hidden from All.
    pub fn collection_keeps_out_of_all(&self, id: &CategoryId) -> bool {
        self.collection_shortcuts
            .get(id.as_str())
            .is_some_and(|keys| keys.keep_out_of_all)
    }

    /// Drop shortcuts and portal slots of collections that no longer exist. Returns whether
    /// anything changed.
    pub fn prune_collection_shortcuts(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        let before = (self.collection_shortcuts.len(), self.portal_capture_slots.clone());
        self.collection_shortcuts
            .retain(|id, keys| exists(id) && !keys.is_empty());
        for slot in &mut self.portal_capture_slots {
            if !slot.is_empty() && !exists(slot) {
                slot.clear();
            }
        }
        before != (self.collection_shortcuts.len(), self.portal_capture_slots.clone())
    }
}

impl Default for ShelfSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: DEFAULT_HOTKEY.to_owned(),
            position: ShelfEdge::Top,
            hot_zone_enabled: true,
            hot_zone_edge: ShelfEdge::Top,
            hover_open_enabled: true,
            hover_open_delay_ms: DEFAULT_HOVER_OPEN_DELAY_MS,
            auto_reveal: true,
            clipboard_capture: false,
            keep_grain_out_of_all: true,
            retention: RetentionPolicy::default(),
            link_preview_opt_in: false,
            card_size: CardSize::Default,
            show_previews: true,
            show_card_details: true,
            style: ShelfStyle::default(),
            appearance: ShelfAppearance::default(),
            shelf_size: ShelfSize::default(),
            shelf_breadth: None,
            card_text_size_delta: 0,
            card_text_weight: DEFAULT_CARD_TEXT_WEIGHT,
            card_tone: DEFAULT_CARD_TONE,
            shelf_bg_tone: DEFAULT_SHELF_BG_TONE,
            open_all_hotkey: String::new(),
            open_drop_hotkey: String::new(),
            capture_hotkey: DEFAULT_CAPTURE_HOTKEY.to_owned(),
            screenshot_hotkey: DEFAULT_SCREENSHOT_HOTKEY.to_owned(),
            paste_stack_hotkey: DEFAULT_PASTE_STACK_HOTKEY.to_owned(),
            paste_plain_hotkey: String::new(),
            paste_primary_hotkey: String::new(),
            paste_latest_local_hotkey: String::new(),
            paste_latest_remote_hotkey: String::new(),
            collection_shortcuts: BTreeMap::new(),
            portal_capture_slots: Vec::new(),
            detect_secrets: true,
            require_auth_for_secrets: true,
            device_sync: DeviceSyncSettings::default(),
            excluded_apps: Vec::new(),
        }
    }
}

impl ShelfSettings {
    /// Effective `0..=100` shelf breadth (50 = centered default), honouring explicit slider
    /// values while falling back cleanly to the legacy `shelf_size` tier.
    pub fn effective_shelf_breadth(&self) -> u8 {
        self.shelf_breadth
            .unwrap_or_else(|| self.shelf_size.default_breadth())
            .min(100)
    }

    /// Effective card text size offset in tenths of a logical pixel (`-10..=10`).
    pub fn effective_card_text_size_delta(&self) -> i16 {
        self.card_text_size_delta.clamp(-10, 10)
    }

    /// Effective card base font weight (`300..=500`, default `400`).
    pub fn effective_card_text_weight(&self) -> u16 {
        self.card_text_weight.clamp(300, 500)
    }

    /// Effective dark-mode card surface tone (`0..=3`: Dark → Graphite).
    pub fn effective_card_tone(&self) -> u8 {
        self.card_tone.min(3)
    }

    /// Effective dark-mode shelf background tone (`0..=3`: Black → Charcoal).
    pub fn effective_shelf_bg_tone(&self) -> u8 {
        self.shelf_bg_tone.min(3)
    }
}

pub const DEFAULT_CARD_TEXT_WEIGHT: u16 = 400;
pub const DEFAULT_CARD_TONE: u8 = 3;
pub const DEFAULT_SHELF_BG_TONE: u8 = 0;

fn default_card_text_weight() -> u16 {
    DEFAULT_CARD_TEXT_WEIGHT
}

fn default_card_tone() -> u8 {
    DEFAULT_CARD_TONE
}

/// Everything the UI needs from the agent. The UI never talks to the OS or the network directly
/// except through this trait and the platform crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Waiting,
    Transferring(u16),
    Here,
    Unavailable,
    Error,
}

impl DownloadState {
    pub fn active(self) -> bool {
        matches!(self, Self::Waiting | Self::Transferring(_))
    }
}

pub type FileDownload = Box<dyn Fn() -> Vec<DownloadState> + Send>;

/// How the lock of a collection stands on this device (docs/LOCKED_COLLECTIONS.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollectionLock {
    #[default]
    None,
    Closed,
    Open,
    /// Locked on another device whose key has not arrived here yet.
    NoKey,
}

pub trait ShelfApi: Send + Sync {
    /// Starts a file request. Progress is in the same order as the supplied IDs.
    fn download_files(&self, _ids: &[ItemId]) -> Option<FileDownload> {
        None
    }

    fn prioritize_collection_files(&self, _category: &CategoryId) {}

    fn request_shared_thumbnail(&self, _id: &ItemId, _wake: EventWake) -> bool {
        false
    }

    fn store(&self) -> Arc<dyn ItemStore>;
    /// Paired send targets.
    fn devices(&self) -> Vec<Device>;
    /// Notification that the device list or availability should be read again.
    fn subscribe_devices(&self) -> Receiver<()> {
        self.subscribe_devices_with_wake(Arc::new(|| {}))
    }

    /// Notify the consumer after publishing a change. The callback must be nonblocking
    /// and must not call back into the device registry.
    fn subscribe_devices_with_wake(&self, wake: EventWake) -> Receiver<()>;
    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle>;
    /// Send items to `dev` from an intentional Quick Send drop. Concealed items are only sent
    /// when they currently hold an active unlock grant (`secret_unlocked(id)`); locked or expired
    /// grants are rejected without prompting. Non-drop callers (such as HTTP/LAN APIs) must keep
    /// using [`Self::send_to_device`], which always refuses concealed secrets.
    fn send_unlocked_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        self.send_to_device(dev, items)
    }
    fn send_progress(&self, h: &SendHandle) -> SendProgress;
    fn cancel_send(&self, h: &SendHandle) -> Result<()>;
    /// Save a Quick Send item permanently.
    fn promote(&self, id: &ItemId) -> Result<()>;

    /// Export a temporary file to the configured receive folder.
    fn save_to_device(&self, _id: &ItemId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("file export".into()))
    }

    fn was_exported(&self, _id: &ItemId) -> bool {
        false
    }

    fn can_save(&self, item: &crate::Item) -> bool {
        item.lane == crate::Lane::QuickSend
            && item.expires_at.is_some()
            && matches!(item.payload, crate::Payload::File { .. })
    }

    fn has_library_copy(&self, _item: &crate::Item) -> bool {
        false
    }

    /// Remove an item through the backend that owns its payload.
    fn delete(&self, id: &ItemId) -> Result<()>;
    fn set_favorite(&self, id: &ItemId, favorite: bool) -> Result<()> {
        if favorite && self.store().get(id).is_some_and(|item| item.lane == crate::Lane::QuickSend) {
            return Err(crate::ShelfError::InvalidInput("Only library items can be starred".into()));
        }
        self.store().set_favorite(id, favorite)
    }

    fn set_category(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        self.store().set_category(id, category)
    }
    /// Add `id` to `category` without removing it from any other categories.
    fn add_category(&self, id: &ItemId, category: &CategoryId) -> Result<()> {
        self.store().add_category(id, category)
    }
    /// Remove `id` from `category`, keeping its other categories intact.
    fn delete_from_place(&self, id: &ItemId, place: Option<&str>) -> Result<()> {
        let item = self
            .store()
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item.lane != crate::Lane::QuickSend && item.favorite {
            return Err(ShelfError::InvalidInput(
                "Unstar this item before deleting it".into(),
            ));
        }
        if !self
            .protection_state(&item)
            .allows(crate::ItemAction::Delete)
        {
            return Err(ShelfError::InvalidInput(
                "Unlock this item before deleting it".into(),
            ));
        }
        match place.filter(|_| item.lane == crate::Lane::Clipboard) {
            Some("all") if item.is_categorized() => self.set_hidden_from_history(id, true),
            Some(category) if category != "all" => {
                self.remove_category(id, &CategoryId(category.into()))
            }
            _ => self.delete(id),
        }
    }

    /// Delete everything in a collection, which itself stays: only there, so that what is also in
    /// All or another collection stays in those, or `everywhere`. Starred and protected items are
    /// left as they are. Returns how many those were. May take a moment.
    fn clear_category(&self, category: &CategoryId, everywhere: bool) -> Result<usize> {
        let filter = crate::LibraryFilter {
            tab: crate::LibraryTab::Category(category.clone()),
            ..Default::default()
        };
        let mut kept = 0;
        for id in self
            .store()
            .try_list_card_ids(&filter, usize::MAX, 0, &[])?
        {
            let Some(item) = self.store().try_get(&id)? else {
                continue;
            };
            let allowed = self
                .protection_state(&item)
                .allows(crate::ItemAction::Delete);
            if item.favorite || !allowed {
                kept += 1;
                continue;
            }
            let place = (!everywhere).then_some(category.as_str());
            match self.delete_from_place(&id, place) {
                // Another device or its time limit was faster.
                Err(ShelfError::ItemNotFound(_)) => {}
                other => other?,
            }
        }
        Ok(kept)
    }

    fn remove_category(&self, id: &ItemId, category: &CategoryId) -> Result<()> {
        self.store().remove_category(id, category)
    }

    /// Hide or restore a categorized item in "All" (History) while keeping it in its category.
    fn set_hidden_from_history(&self, id: &ItemId, hidden: bool) -> Result<()> {
        self.store().set_hidden_from_history(id, hidden)
    }

    /// Edit a text item's body text and/or any item's custom title.
    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<crate::Item> {
        self.store().update_item(id, text, custom_title)
    }

    /// Manually create a new text clip (with optional custom title) in History or a collection.
    fn create_text_clip(
        &self,
        text: String,
        custom_title: Option<String>,
        category: Option<CategoryId>,
    ) -> Result<crate::Item> {
        if text.trim().is_empty() {
            return Err(crate::ShelfError::InvalidInput(
                "Clip text cannot be empty".into(),
            ));
        }
        let item = crate::NewItem::from_text(
            crate::Lane::Clipboard,
            text,
            crate::Origin::pc(None),
            crate::now_secs(),
        )
        .in_category(category)
        .with_custom_title(custom_title);
        self.store().insert(item)
    }
    /// Whether a shared category is eligible for cloud backup.
    fn category_cloud(&self, _id: &CategoryId) -> Option<bool> {
        None
    }
    /// Set the replicated backup choice for a shared category.
    fn set_category_cloud(&self, _id: &CategoryId, _cloud: bool) -> Result<()> {
        Err(crate::ShelfError::Unsupported("collection backup".into()))
    }
    /// Turn backup off, answering "Keep what's in Drive" (`remove_from_drive` false) or "Remove it
    /// from Drive" (true).
    fn turn_off_category_backup(&self, id: &CategoryId, remove_from_drive: bool) -> Result<()> {
        if remove_from_drive {
            return Err(crate::ShelfError::Unsupported("removing from Drive".into()));
        }
        self.set_category_cloud(id, false)
    }
    /// Whether a category syncs with the user's devices. `None` if unknown or unsupported.
    fn category_shared(&self, _id: &CategoryId) -> Option<bool> {
        None
    }
    /// Share a category with the paired phone (the default) or make it private (PC only).
    fn set_category_shared(&self, _id: &CategoryId, _shared: bool) -> Result<()> {
        Err(crate::ShelfError::Unsupported("shared categories".into()))
    }
    /// Set or clear a category's pill background colour (`#RRGGBB` or `None` for the default).
    fn set_category_color(&self, _id: &CategoryId, _color: Option<String>) -> Result<()> {
        Err(crate::ShelfError::Unsupported("category colours".into()))
    }
    /// Delete a category. Its items are kept and become uncategorized.
    fn delete_category(&self, _id: &CategoryId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("deleting categories".into()))
    }
    fn settings(&self) -> ShelfSettings;
    /// Open the item with its default app (files) or browser (links).
    fn open(&self, id: &ItemId) -> Result<()>;
    /// Show the item's file in Explorer.
    fn reveal(&self, id: &ItemId);
    /// Whether "Show in folder" makes sense for `item`: a plain (not concealed) file with a
    /// user-visible location. Implementations hide it for files held in the app's own storage
    /// (pasted images, screenshots) and for missing files. Called when a menu or preview opens,
    /// never per card.
    fn can_reveal(&self, item: &crate::Item) -> bool {
        !item.secret_concealed && matches!(item.payload, crate::Payload::File { .. })
    }
    /// Text / URL / hex as text (including rich HTML/RTF when stored); files as a file list.
    /// For concealed secrets, implementations authenticate via the OS and write using sensitive
    /// clipboard markers so clipboard managers do not re-capture the value.
    fn copy_to_clipboard(&self, id: &ItemId) -> Result<()>;
    /// Copy the item as plain text only (never writes rich HTML/RTF formats).
    fn copy_as_plain_text(&self, id: &ItemId) -> Result<()> {
        self.copy_to_clipboard(id)
    }
    /// Apply a quick transform to a Text, Link, or Color item and copy the result to the clipboard.
    fn copy_transformed(&self, _id: &ItemId, _transform: crate::TransformKind) -> Result<()> {
        Err(crate::ShelfError::Unsupported("quick transforms".into()))
    }
    /// Authenticate (when `require_auth_for_secrets` is enabled) and unseal a concealed secret
    /// for transient display in a preview panel. Never caches the plaintext.
    fn reveal_secret(&self, _id: &ItemId) -> Result<String> {
        Err(crate::ShelfError::Unsupported("secret reveal".into()))
    }
    /// "Protect": seal an existing plain item (text, rich text, link, colour or file) so it
    /// behaves like a detected secret. Needs no authentication: it reveals nothing.
    fn protect_item(&self, id: &ItemId) -> Result<crate::Item> {
        self.store().protect_item(id)
    }
    /// Authenticate (or use the 60 s session) and open a protected file (short-lived plaintext
    /// copy in app storage) or protected link. Blocks during the OS prompt: call off the UI thread.
    fn open_protected(&self, _id: &ItemId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("opening protected items".into()))
    }
    /// Verify the user before a protected file drag. Call off the UI thread.
    fn authorize_protected_drag(&self, _ids: &[ItemId]) -> Result<()> {
        Err(crate::ShelfError::Unsupported("dragging protected files".into()))
    }
    /// Prepare an already authorized protected file for a native drag gesture without prompting.
    fn protected_drag_path(&self, _id: &ItemId) -> Result<std::path::PathBuf> {
        Err(crate::ShelfError::Unsupported("dragging protected files".into()))
    }
    /// "Unprotect": authenticate (or use the item's 60 s session) and restore the plain item.
    fn unprotect_item(&self, _id: &ItemId) -> Result<crate::Item> {
        Err(crate::ShelfError::Unsupported("unprotecting items".into()))
    }
    /// Replace a concealed item's value and re-seal it. The editor only opens after
    /// [`Self::reveal_secret`] succeeded, so saving does not prompt again.
    fn update_secret(&self, id: &ItemId, value: String) -> Result<crate::Item> {
        self.store().update_secret_value(id, value)
    }
    /// Whether `id` is inside its 60 s post-authentication window (never prompts).
    fn secret_unlocked(&self, _id: &ItemId) -> bool {
        false
    }
    /// Authoritative remaining unlock time for `id` from the backend timer (`None` when locked
    /// or when OS auth is disabled). Never prompts.
    fn secret_unlock_remaining(&self, _id: &ItemId) -> Option<std::time::Duration> {
        None
    }
    /// Whether any concealed item currently holds an active timed unlock grant on the backend.
    fn has_unlocked_secrets(&self) -> bool {
        false
    }
    /// Authoritative protection state for `item` (backend-owned state + timer).
    fn protection_state(&self, item: &crate::Item) -> crate::ProtectionState {
        if !item.secret_concealed {
            return crate::ProtectionState::Unprotected;
        }
        if !self.settings().require_auth_for_secrets {
            return crate::ProtectionState::Unlocked { remaining: None };
        }
        if let Some(remaining) = self.secret_unlock_remaining(&item.id) {
            crate::ProtectionState::Unlocked {
                remaining: Some(remaining),
            }
        } else if self.secret_unlocked(&item.id) {
            crate::ProtectionState::Unlocked { remaining: None }
        } else {
            crate::ProtectionState::Locked
        }
    }
    /// Authenticate via the OS (if any concealed item in `ids` is locked) and transition them
    /// into the backend `Unlocked` state for [`crate::SECRET_SESSION_WINDOW`].
    fn unlock_secrets(&self, ids: &[ItemId]) -> Result<()> {
        self.authorize_protected_drag(ids)
    }
    /// Immediately re-lock a single protected item on the backend.
    fn lock_secret(&self, _id: &ItemId) {}
    /// Keep what is copied from now on.
    fn turn_on_clipboard_history(&self) -> Result<()> {
        Err(crate::ShelfError::Unsupported("clipboard history".into()))
    }
    /// How the lock of a collection stands on this device.
    fn collection_lock(&self, _id: &CategoryId) -> CollectionLock {
        CollectionLock::None
    }
    /// Lock a collection. The first lock asks for the unlock. Blocks during the OS prompt: call off
    /// the UI thread, as all of these.
    fn lock_collection(&self, _id: &CategoryId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("locking collections".into()))
    }
    /// Take the lock off. Asks for the unlock unless the collections are open.
    fn remove_collection_lock(&self, _id: &CategoryId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("locking collections".into()))
    }
    /// Ask for the unlock and open every locked collection until the shelf closes.
    fn open_locked_collections(&self) -> Result<()> {
        Err(crate::ShelfError::Unsupported("locking collections".into()))
    }
    /// Lock them again and forget what was decrypted. Never blocks.
    fn close_locked_collections(&self) {}
    /// The item with a file that can be read, if it is in an open locked collection. For the
    /// preview; the copy goes away when the collections close.
    fn with_readable_file(&self, item: crate::Item) -> crate::Item {
        item
    }
    /// End every 60 s secret window.
    fn end_secret_sessions(&self) {}
    /// Reconcile tracked drop files against disk (removing entries whose files were deleted
    /// externally). Cheap and side-effect-free when all files still exist.
    fn reconcile_drops(&self) {}
    /// Several items as one clipboard write, in the given order: text joined by line breaks,
    /// files as one file list, both formats for a mixed selection
    /// ([`crate::combine_for_clipboard`]). One id is the same as [`Self::copy_to_clipboard`].
    fn copy_items_to_clipboard(&self, ids: &[ItemId]) -> Result<()> {
        match ids {
            [id] => self.copy_to_clipboard(id),
            _ => Err(crate::ShelfError::Unsupported("copying several items".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_and_partial_deserialize() {
        let s = ShelfSettings::default();
        assert!(s.enabled && s.hot_zone_enabled && s.hover_open_enabled && s.auto_reveal);
        assert_eq!(s.hover_open_delay_ms, DEFAULT_HOVER_OPEN_DELAY_MS);
        assert_eq!(clamp_hover_open_delay_ms(0), MIN_HOVER_OPEN_DELAY_MS);
        assert_eq!(clamp_hover_open_delay_ms(220), 220);
        assert_eq!(clamp_hover_open_delay_ms(9_999), MAX_HOVER_OPEN_DELAY_MS);
        assert!(!s.clipboard_capture && !s.link_preview_opt_in);
        assert_eq!(s.hotkey, DEFAULT_HOTKEY);
        assert_eq!(s.retention.clipboard_max_items, 1_000);
        let p: ShelfSettings = serde_json::from_str(
            r#"{"hotkey":"Alt+Space","retention":{"clipboard_max_items":10}}"#,
        )
        .unwrap();
        assert_eq!(p.hotkey, "Alt+Space");
        assert_eq!(p.retention.clipboard_max_items, 10);
        assert_eq!(p.retention.clipboard_max_age_secs, 15 * 86_400);
        assert!(p.enabled);
        assert!(p.hover_open_enabled);
        assert_eq!(p.hover_open_delay_ms, DEFAULT_HOVER_OPEN_DELAY_MS);
        assert_eq!(p.hot_zone_edge, ShelfEdge::Top);
        assert_eq!(p.position, ShelfEdge::Top);
        assert_eq!(p.card_size, CardSize::Default, "old configs load as Default");
        assert!(p.show_previews, "old configs load with previews on");
        assert!(s.show_previews);
        let off: ShelfSettings = serde_json::from_str(r#"{"show_previews":false}"#).unwrap();
        assert!(!off.show_previews);
        assert!(s.show_card_details, "old configs load with the bottom line on");
        let off: ShelfSettings = serde_json::from_str(r#"{"show_card_details":false}"#).unwrap();
        assert!(!off.show_card_details);
        let legacy_medium: ShelfSettings =
            serde_json::from_str(r#"{"card_size":"medium"}"#).unwrap();
        assert_eq!(
            legacy_medium.card_size,
            CardSize::Default,
            "legacy 'medium' configs keep today's Default size"
        );
        let compact: ShelfSettings = serde_json::from_str(r#"{"card_size":"compact"}"#).unwrap();
        assert_eq!(compact.card_size, CardSize::Default);
        let default_explicit: ShelfSettings =
            serde_json::from_str(r#"{"card_size":"default"}"#).unwrap();
        assert_eq!(default_explicit.card_size, CardSize::Default);
        let large: ShelfSettings = serde_json::from_str(r#"{"card_size":"large"}"#).unwrap();
        assert_eq!(large.card_size, CardSize::Large);
        assert_eq!(serde_json::to_value(CardSize::Small).unwrap(), "small");
        assert_eq!(serde_json::to_value(CardSize::Default).unwrap(), "default");
        assert_eq!(serde_json::to_value(CardSize::Large).unwrap(), "large");
        assert!(serde_json::from_str::<ShelfSettings>(r#"{"card_size":"huge"}"#).is_err());
        // Legacy text_size / text_weight keys in older config files are silently ignored.
        let legacy_typo: ShelfSettings =
            serde_json::from_str(r#"{"text_size":"large","text_weight":"bold"}"#).unwrap();
        assert_eq!(legacy_typo.card_size, CardSize::Default);
    }

    #[test]
    fn position_round_trips_and_old_configs_default_to_top() {
        // A config written before `position` existed, even one with a non-top drag edge.
        let old: ShelfSettings =
            serde_json::from_str(r#"{"enabled":true,"hot_zone_edge":"left"}"#).unwrap();
        assert_eq!(old.position, ShelfEdge::Top);
        for (edge, name) in [
            (ShelfEdge::Top, "top"),
            (ShelfEdge::Bottom, "bottom"),
            (ShelfEdge::Left, "left"),
            (ShelfEdge::Right, "right"),
        ] {
            let s = ShelfSettings {
                position: edge,
                ..ShelfSettings::default()
            };
            let json = serde_json::to_value(&s).unwrap();
            assert_eq!(json["position"], name);
            let back: ShelfSettings = serde_json::from_value(json).unwrap();
            assert_eq!(back.position, edge);
            assert_eq!(
                edge.is_vertical(),
                matches!(edge, ShelfEdge::Left | ShelfEdge::Right)
            );
        }
        let bad_style = serde_json::from_str::<ShelfSettings>(r#"{"style":"island"}"#);
        assert!(bad_style.is_err());
        let def: ShelfSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(def.style, ShelfStyle::Docked);
        assert_eq!(def.appearance, ShelfAppearance::Dark);
        assert_eq!(def.shelf_size, ShelfSize::Medium);
        for (style, name) in [(ShelfStyle::Docked, "docked"), (ShelfStyle::Floating, "floating")] {
            let s = ShelfSettings { style, ..ShelfSettings::default() };
            let json = serde_json::to_value(&s).unwrap();
            assert_eq!(json["style"], name);
            assert_eq!(serde_json::from_value::<ShelfSettings>(json).unwrap().style, style);
        }
        for (appearance, name) in [
            (ShelfAppearance::Dark, "dark"),
            (ShelfAppearance::Light, "light"),
            (ShelfAppearance::System, "system"),
        ] {
            let s = ShelfSettings { appearance, ..ShelfSettings::default() };
            let json = serde_json::to_value(&s).unwrap();
            assert_eq!(json["appearance"], name);
            assert_eq!(serde_json::from_value::<ShelfSettings>(json).unwrap().appearance, appearance);
        }
        for (tier, name, idx) in [
            (ShelfSize::ExtraSmall, "extra_small", 0),
            (ShelfSize::Small, "small", 1),
            (ShelfSize::Medium, "medium", 2),
            (ShelfSize::Large, "large", 3),
            (ShelfSize::ExtraLarge, "extra_large", 4),
        ] {
            assert_eq!(tier.tier_index(), idx);
            assert_eq!(ShelfSize::from_tier_index(idx), tier);
            let s = ShelfSettings { shelf_size: tier, ..ShelfSettings::default() };
            let json = serde_json::to_value(&s).unwrap();
            assert_eq!(json["shelf_size"], name);
            assert_eq!(serde_json::from_value::<ShelfSettings>(json).unwrap().shelf_size, tier);
        }
        assert!(serde_json::from_str::<ShelfSettings>(r#"{"position":"middle"}"#).is_err());
    }

    #[test]
    fn shortcut_defaults_and_bindings() {
        let old: ShelfSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(old.capture_hotkey, DEFAULT_CAPTURE_HOTKEY);
        assert_eq!(old.screenshot_hotkey, DEFAULT_SCREENSHOT_HOTKEY);
        assert_eq!(old.paste_stack_hotkey, DEFAULT_PASTE_STACK_HOTKEY);
        if cfg!(target_os = "macos") {
            assert_eq!(DEFAULT_CAPTURE_HOTKEY, "Ctrl+Alt+C");
            assert_eq!(DEFAULT_SCREENSHOT_HOTKEY, "Ctrl+Alt+S");
            assert_eq!(DEFAULT_PASTE_STACK_HOTKEY, "Cmd+Shift+C");
        } else {
            assert_eq!(DEFAULT_CAPTURE_HOTKEY, "Alt+Shift+C");
            assert_eq!(DEFAULT_SCREENSHOT_HOTKEY, "Alt+Shift+S");
            assert_eq!(DEFAULT_PASTE_STACK_HOTKEY, "Alt+Shift+P");
        }
        assert!(old.collection_shortcuts.is_empty());

        let mut s = ShelfSettings {
            screenshot_hotkey: " ".into(),
            ..ShelfSettings::default()
        };
        let mut keys = CollectionShortcuts::default();
        keys.set(ShortcutKind::Capture, Some(" Alt+Shift+I ".into()));
        keys.set(ShortcutKind::Open, Some(String::new()));
        assert_eq!(keys.open, None);
        s.collection_shortcuts.insert("insp".into(), keys);
        assert_eq!(
            s.shortcut_bindings(),
            vec![
                (DEFAULT_CAPTURE_HOTKEY.to_owned(), ShortcutAction::Capture(None)),
                (DEFAULT_PASTE_STACK_HOTKEY.to_owned(), ShortcutAction::PasteStack),
                (
                    "Alt+Shift+I".to_owned(),
                    ShortcutAction::Capture(Some(CategoryId("insp".into())))
                ),
            ]
        );
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(
            json["collection_shortcuts"]["insp"],
            serde_json::json!({ "capture": "Alt+Shift+I" })
        );
        let back: ShelfSettings = serde_json::from_value(json).unwrap();
        assert_eq!(back, s);

        s.portal_capture_slots = vec!["insp".into(), "gone".into()];
        assert!(s.prune_collection_shortcuts(|id| id == "insp"));
        assert_eq!(s.portal_capture_slots, vec!["insp".to_owned(), String::new()]);
        assert!(!s.prune_collection_shortcuts(|id| id == "insp"));
        assert!(s.prune_collection_shortcuts(|_| false));
        assert!(s.collection_shortcuts.is_empty());
        assert_eq!(
            ShortcutAction::Open(Some(CategoryId("g".into()))).describe(|_| "Grain".into()),
            "Open Grain"
        );
        assert_eq!(
            ShortcutAction::Open(None).describe(|_| "Grain".into()),
            "Open All"
        );
    }

    #[test]
    fn progress_fraction() {
        let mut p = SendProgress {
            state: SendState::Sending,
            bytes_sent: 5,
            bytes_total: 10,
            items_done: 0,
            items_total: 1,
        };
        assert_eq!(p.fraction(), 0.5);
        p.bytes_total = 0;
        assert_eq!(p.fraction(), 1.0);
        assert!(SendState::Failed("x".into()).is_finished());
        assert!(!SendState::Sending.is_finished());
    }
}
