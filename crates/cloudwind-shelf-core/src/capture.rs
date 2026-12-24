//! Pure, OS-free clipboard capture planning and execution (WP-I, `SHELF_PLAN.md` sections 6 & 9).
//!
//! Responsibilities:
//! - Policy evaluation ([`CapturePolicy`]): enabled switch, temporary pause toggle, case-insensitive
//!   password-manager process blocklist, size caps, and the file copy-vs-reference threshold.
//! - Pure mapping ([`plan_capture`]): converts an OS-agnostic [`CaptureInput`] into either
//!   [`CaptureDecision::Skip`] or a list of [`PlannedItem`]s (text/link/color via [`crate::detect_kind`],
//!   HTML-only fallback to plain text, RGBA image -> PNG write instruction, or file list -> copy or
//!   reference).
//! - Single-call execution ([`execute_capture`]): encodes images to PNG, copies small files into
//!   app-owned storage via [`OwnedFileWriter`] (temp-then-rename), computes SHA-256 hashes, and
//!   inserts into an [`ItemStore`] with 2-second de-duplication via [`crate::dedupe`].
//!
//! Privacy (plan section 9):
//! - Clipboard capture is strictly local and never logged. [`CaptureInput`] and [`PlannedItem`]
//!   redact text/HTML payloads in their `Debug` implementations (reporting byte lengths only).

use std::{
    borrow::Cow,
    fmt, fs,
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    error::{Result, ShelfError},
    kind::kind_for_file,
    model::{CategoryId, Item, Kind, Lane, NewItem, Origin, Payload, RichFormats, SourceApp},
    store::ItemStore,
};

/// Suggested default global hotkey for toggling clipboard capture pause (wired by WP-M2).
pub const DEFAULT_PAUSE_HOTKEY: &str = "Ctrl+Shift+Alt+P";

/// Default maximum UTF-8 byte length for captured text / HTML-derived text (1 MiB).
pub const DEFAULT_MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Default maximum byte length per rich clipboard format (`html` or `rtf`) stored lazily in
/// `item_formats` (2 MiB). Oversized rich payloads are dropped while plain text is still kept.
pub const DEFAULT_MAX_RICH_FORMAT_BYTES: usize = 2 * 1024 * 1024;

/// Default maximum raw RGBA byte length for captured clipboard images (64 MiB, covers up to 5K).
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Default total file-list size threshold below which copied files are duplicated into app-owned
/// shelf storage; larger lists are stored as external file references (50 MiB; `SHELF_PLAN.md` 11.1).
pub const DEFAULT_COPY_FILES_UP_TO_BYTES: u64 = 50 * 1024 * 1024;

/// Default password-manager process names blocked from clipboard capture (matched case-insensitively,
/// ignoring an optional `.exe` suffix).
pub const DEFAULT_BLOCKLIST: &[&str] = &[
    "1Password",
    "Bitwarden",
    "KeePass",
    "KeePassXC",
    "LastPass",
    "Dashlane",
    "Keeper",
    "KeeperPasswordManager",
    "Proton Pass",
    "ProtonPass",
    "Enpass",
    "RoboForm",
    "NordPass",
];

/// Returns the default password-manager blocklist as owned strings.
pub fn default_blocklist() -> Vec<String> {
    DEFAULT_BLOCKLIST.iter().map(|s| (*s).to_owned()).collect()
}

/// Merge [`DEFAULT_BLOCKLIST`] with user-configured `excluded_apps`, trimming whitespace and
/// deduplicating case-insensitively (ignoring `.exe` suffixes).
pub fn effective_blocklist(excluded_apps: &[String]) -> Vec<String> {
    let mut out = default_blocklist();
    let mut seen: Vec<String> = out.iter().map(|s| normalize_process_name(s)).collect();
    for raw in excluded_apps {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_process_name(trimmed);
        if !norm.is_empty() && !seen.contains(&norm) {
            seen.push(norm);
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Policy controlling whether and how clipboard updates are captured into the Clipboard lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapturePolicy {
    /// Master enable switch (off by default to match [`crate::ShelfSettings::clipboard_capture`]).
    pub enabled: bool,
    /// Temporary pause toggle (e.g. via tray menu or [`DEFAULT_PAUSE_HOTKEY`]).
    pub paused: bool,
    pub keep_capture_out_of_all: bool,
    pub local_capture_only: bool,
    /// Process names (case-insensitive, optional `.exe` stripped) whose clipboard updates are
    /// ignored. Defaults to [`default_blocklist`].
    pub blocklist: Vec<String>,
    /// Maximum UTF-8 byte length of captured text or HTML-derived plain text.
    pub max_text_bytes: usize,
    /// Maximum byte length of each rich clipboard format (`html` or `rtf`) persisted alongside
    /// plain text. Payloads above this cap are omitted while plain text is still stored.
    pub max_rich_format_bytes: usize,
    /// Maximum raw RGBA byte length of captured clipboard images (`width * height * 4`).
    pub max_image_bytes: usize,
    /// Copy file lists whose combined size is `<=` this limit into app-owned storage; store
    /// external file references otherwise.
    pub copy_files_up_to_bytes: u64,
    /// Detect sensitive content (API keys, passwords, credit cards, etc.) and store concealed.
    pub detect_secrets: bool,
    /// Keep text alongside file lists for automatic device-sync captures.
    pub mixed_files: bool,
}

impl Default for CapturePolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            keep_capture_out_of_all: false,
            local_capture_only: false,
            blocklist: default_blocklist(),
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
            max_rich_format_bytes: DEFAULT_MAX_RICH_FORMAT_BYTES,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
            copy_files_up_to_bytes: DEFAULT_COPY_FILES_UP_TO_BYTES,
            detect_secrets: true,
            mixed_files: false,
        }
    }
}

impl CapturePolicy {
    /// Whether capture is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Set the temporary pause state explicitly.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Pause clipboard capture until [`Self::resume`] or [`Self::toggle_pause`].
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Resume clipboard capture after [`Self::pause`].
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Flip the temporary pause state and return the new `paused` value.
    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    /// Whether capture will currently accept clipboard updates (`enabled && !paused`).
    pub fn is_active(&self) -> bool {
        self.enabled && !self.paused
    }

    /// Whether `app_name` matches any entry in [`Self::blocklist`] (case-insensitive, ignoring
    /// leading/trailing whitespace and an optional `.exe` suffix).
    pub fn is_blocklisted(&self, app_name: &str) -> bool {
        let needle = normalize_process_name(app_name);
        if needle.is_empty() {
            return false;
        }
        self.blocklist
            .iter()
            .any(|entry| normalize_process_name(entry) == needle)
    }

    /// Whether `source` matches any entry in [`Self::blocklist`] by either its display name or
    /// its executable/bundle key (e.g. `exe:C:\...\chrome.exe` matches `chrome.exe`).
    pub fn is_blocklisted_source(&self, source: &SourceApp) -> bool {
        if self.is_blocklisted(&source.name) {
            return true;
        }
        if let Some(key) = source.key.as_deref() {
            let stripped = key
                .strip_prefix("exe:")
                .or_else(|| key.strip_prefix("bundle:"))
                .or_else(|| key.strip_prefix("wmclass:"))
                .unwrap_or(key);
            if self.is_blocklisted(stripped) {
                return true;
            }
        }
        false
    }
}

fn normalize_process_name(raw: &str) -> String {
    let trimmed = raw.trim();
    // Strip directory components if a full path was supplied.
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

/// Raw RGBA8 clipboard image (mirrors `cloudwind_platform::Image` so `cloudwind-shelf-core`
/// stays OS-free).
#[derive(Clone, PartialEq, Eq)]
pub struct CaptureImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CaptureImage {
    /// Validate that `width > 0`, `height > 0`, and `rgba.len() == width * height * 4`.
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4));
        expected == Some(self.rgba.len())
    }
}

impl fmt::Debug for CaptureImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CaptureImage({}x{}, {} bytes)",
            self.width,
            self.height,
            self.rgba.len()
        )
    }
}

/// One file entry from a clipboard file list (`CF_HDROP`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFile {
    pub path: PathBuf,
    /// Size in bytes when the path is a known regular file. `None` for directories or when unknown
    /// (causes [`plan_capture`] to store a reference rather than copying).
    pub size: Option<u64>,
    /// Optional MIME type; inferred from the extension when `None` or empty.
    pub mime: Option<String>,
    /// Optional lowercase hex SHA-256 if already computed.
    pub sha256: Option<String>,
}

impl CaptureFile {
    /// Construct a file entry without touching the filesystem (ideal for pure tests).
    pub fn new(path: impl Into<PathBuf>, size: Option<u64>) -> Self {
        Self {
            path: path.into(),
            size,
            mime: None,
            sha256: None,
        }
    }

    /// Inspect `path` on disk to populate `size` for regular files (`None` for directories or
    /// unreadable paths). Intended for the agent when converting `ClipboardSnapshot::files`.
    pub fn from_disk(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let size = fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        Self::new(path, size)
    }

    /// Attach a known MIME type (builder style).
    pub fn with_mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = Some(mime.into());
        self
    }

    /// Attach a known SHA-256 hex digest (builder style).
    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }
}

/// OS-agnostic clipboard snapshot passed to [`plan_capture`] / [`execute_capture`].
///
/// Mirrors `cloudwind_platform::ClipboardSnapshot` so `cloudwind-shelf-core` does not depend on
/// `cloudwind-platform`. The agent converts `ClipboardSnapshot` into `CaptureInput` by mapping
/// `files` through [`CaptureFile::from_disk`] and `image` into [`CaptureImage`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CaptureInput {
    pub grain_dictation_id: Option<String>,
    /// OS clipboard sequence number (monotonic per session).
    pub sequence: u32,
    pub remote_clipboard: bool,
    pub text: Option<String>,
    /// Raw HTML payload (e.g. Windows `"HTML Format"` / `CF_HTML`, macOS `public.html`, Linux `text/html`).
    pub html: Option<String>,
    /// Raw RTF payload (e.g. Windows `"Rich Text Format"`, macOS `public.rtf`, Linux `text/rtf`).
    pub rtf: Option<Vec<u8>>,
    pub files: Vec<CaptureFile>,
    pub image: Option<CaptureImage>,
    /// Source application that produced the clipboard update, if known.
    pub source: Option<SourceApp>,
    /// `true` when the clipboard carried a privacy exclusion format (e.g.
    /// `ExcludeClipboardContentFromMonitorProcessing` or `CanIncludeInClipboardHistory = 0`).
    pub excluded: bool,
}

impl fmt::Debug for CaptureInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print clipboard text or HTML content (SHELF_PLAN section 9).
        f.debug_struct("CaptureInput")
            .field("sequence", &self.sequence)
            .field(
                "text",
                &self
                    .text
                    .as_ref()
                    .map(|s| format!("<redacted {} bytes>", s.len())),
            )
            .field(
                "html",
                &self
                    .html
                    .as_ref()
                    .map(|s| format!("<redacted {} bytes>", s.len())),
            )
            .field(
                "rtf",
                &self
                    .rtf
                    .as_ref()
                    .map(|b| format!("<redacted {} bytes>", b.len())),
            )
            .field("files", &self.files.len())
            .field("image", &self.image)
            .field("source", &self.source.as_ref().map(|a| &a.name))
            .field("excluded", &self.excluded)
            .finish()
    }
}

/// Why [`plan_capture`] declined to capture a clipboard update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    DuplicateGrainDictation,
    /// `policy.enabled` is `false`.
    Disabled,
    /// `policy.paused` is `true`.
    Paused,
    /// The snapshot carried an OS privacy exclusion marker (`input.excluded == true`).
    ExcludedByFormat,
    /// The source application matched `policy.blocklist`.
    BlocklistedApp(String),
    /// No capturable files, image, text, or HTML content (or whitespace-only text).
    Empty,
    /// Text (or HTML-derived text) exceeded `policy.max_text_bytes`.
    TextTooLarge { bytes: usize, max_bytes: usize },
    /// Image exceeded `policy.max_image_bytes`.
    ImageTooLarge { bytes: usize, max_bytes: usize },
    /// Image had zero dimensions or an RGBA buffer size mismatch.
    InvalidImage,
}

/// How a captured file should be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    /// Total file-list size is `<= policy.copy_files_up_to_bytes`: copy into app-owned storage.
    CopyToStorage,
    /// Total file-list size exceeds `policy.copy_files_up_to_bytes` (or size unknown): store a
    /// reference to the original path without copying.
    Reference,
}

/// One action planned by [`plan_capture`] for execution by [`execute_capture`] (or the agent).
#[derive(Clone, PartialEq, Eq)]
pub enum PlannedItem {
    /// A text, link, or color item ready to insert directly into [`Lane::Clipboard`].
    Direct(NewItem),
    /// A text or link item carrying optional rich HTML and/or RTF payloads stored lazily in
    /// `item_formats` after inserting the plain-text row.
    DirectRich {
        item: NewItem,
        rich: RichFormats,
    },
    /// Encode `image` to PNG, write it into app-owned shelf storage (temp-then-rename), compute
    /// its SHA-256, and insert it as [`Kind::Image`] in [`Lane::Clipboard`].
    WritePngImage {
        image: CaptureImage,
        suggested_name: String,
        origin: Origin,
        created_at: u64,
    },
    /// Store a file (either copying it into app-owned storage or referencing `source_path`),
    /// then insert it into [`Lane::Clipboard`].
    File {
        source_path: PathBuf,
        name: String,
        size: u64,
        mime: String,
        kind: Kind,
        sha256: Option<String>,
        mode: FileMode,
        origin: Origin,
        created_at: u64,
    },
}

impl fmt::Debug for PlannedItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlannedItem::Direct(item) => f
                .debug_struct("PlannedItem::Direct")
                .field("kind", &item.kind)
                .field("lane", &item.lane)
                .field("payload_bytes", &item.payload.size())
                .field("created_at", &item.created_at)
                .finish(),
            PlannedItem::DirectRich { item, rich } => f
                .debug_struct("PlannedItem::DirectRich")
                .field("kind", &item.kind)
                .field("lane", &item.lane)
                .field("payload_bytes", &item.payload.size())
                .field("html_bytes", &rich.html.as_ref().map(Vec::len))
                .field("rtf_bytes", &rich.rtf.as_ref().map(Vec::len))
                .field("created_at", &item.created_at)
                .finish(),
            PlannedItem::WritePngImage {
                image,
                suggested_name,
                created_at,
                ..
            } => f
                .debug_struct("PlannedItem::WritePngImage")
                .field("image", image)
                .field("suggested_name", suggested_name)
                .field("created_at", created_at)
                .finish(),
            PlannedItem::File {
                name,
                size,
                mime,
                kind,
                mode,
                created_at,
                ..
            } => f
                .debug_struct("PlannedItem::File")
                .field("name", name)
                .field("size", size)
                .field("mime", mime)
                .field("kind", kind)
                .field("mode", mode)
                .field("created_at", created_at)
                .finish(),
        }
    }
}

/// Output of [`plan_capture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureDecision {
    Skip(SkipReason),
    Capture(Vec<PlannedItem>),
}

/// Pure, OS-free decision function mapping one clipboard snapshot to capture actions.
///
/// Priority order when multiple formats are present on the clipboard:
/// 1. **Files** (`CF_HDROP`): Explorer file copies. All files in the list are copied to app storage
///    iff every file has a known size and their combined size is `<= policy.copy_files_up_to_bytes`;
///    otherwise all entries are stored as external references.
/// 2. **Plain text** (`CF_UNICODETEXT`), when non-empty and non-whitespace: classified via
///    [`crate::detect_kind`] into `Text`, `Link`, or `Color` (Excel/Word copies put text alongside
///    bitmap previews, so non-empty text takes precedence over images).
/// 3. **Image** (`PNG` / `CF_DIBV5` / `CF_DIB`): produces [`PlannedItem::WritePngImage`]. Takes
///    precedence over HTML fallback because browsers include `<img ...>` HTML when copying images.
/// 4. **HTML fallback** (`HTML Format`): when neither files, non-empty plain text, nor image are
///    present, converts the HTML fragment to plain text and classifies it via [`crate::detect_kind`].
pub fn plan_capture(input: &CaptureInput, policy: &CapturePolicy, now: u64) -> CaptureDecision {
    plan_capture_with_image(input, None, policy, now)
}

fn plan_capture_with_image(
    input: &CaptureInput,
    owned_image: Option<CaptureImage>,
    policy: &CapturePolicy,
    now: u64,
) -> CaptureDecision {
    if !policy.enabled {
        return CaptureDecision::Skip(SkipReason::Disabled);
    }
    if policy.paused {
        return CaptureDecision::Skip(SkipReason::Paused);
    }
    if input.excluded {
        return CaptureDecision::Skip(SkipReason::ExcludedByFormat);
    }
    if let Some(app) = input.source.as_ref() {
        if policy.is_blocklisted_source(app) {
            return CaptureDecision::Skip(SkipReason::BlocklistedApp(app.name.clone()));
        }
    }

    let origin = Origin::pc(input.source.clone());

    // 1. Files (`CF_HDROP`).
    if !input.files.is_empty() {
        let mode = choose_file_mode(&input.files, policy.copy_files_up_to_bytes);
        let mut planned = Vec::with_capacity(input.files.len());
        for f in &input.files {
            if f.path.as_os_str().is_empty() {
                continue;
            }
            let name = file_display_name(&f.path);
            let mime = f
                .mime
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| mime_for_file_name(&name).to_owned());
            let kind = kind_for_file(&mime, &name);
            planned.push(PlannedItem::File {
                source_path: f.path.clone(),
                name,
                size: f.size.unwrap_or(0),
                mime,
                kind,
                sha256: f.sha256.clone(),
                mode: if f.size.is_some() {
                    mode
                } else {
                    FileMode::Reference
                },
                origin: origin.clone(),
                created_at: now,
            });
        }
        if policy.mixed_files && !planned.is_empty() {
            if let Some(text) = input.text.as_deref().filter(|text| !text.trim().is_empty() && text.len() <= policy.max_text_bytes) {
                let mut item = NewItem::from_text(Lane::Clipboard, text, origin, now);
                if let Some(secret) = policy.detect_secrets.then(|| crate::secrets::detect_secret(text)).flatten() {
                    apply_secret_concealment(&mut item, text, secret, policy, now);
                    planned.push(PlannedItem::Direct(item));
                } else {
                    let rich = collect_rich_formats(input.html.as_deref(), input.rtf.as_deref(), policy.max_rich_format_bytes);
                    planned.push(if rich.is_empty() { PlannedItem::Direct(item) } else { PlannedItem::DirectRich { item, rich } });
                }
            }
        }
        return if planned.is_empty() {
            CaptureDecision::Skip(SkipReason::Empty)
        } else {
            CaptureDecision::Capture(planned)
        };
    }

    // 2. Plain text (`CF_UNICODETEXT`).
    if let Some(text) = input.text.as_deref() {
        if text.len() > policy.max_text_bytes {
            return CaptureDecision::Skip(SkipReason::TextTooLarge {
                bytes: text.len(),
                max_bytes: policy.max_text_bytes,
            });
        }
        if !text.trim().is_empty() {
            let mut item = NewItem::from_text(Lane::Clipboard, text, origin, now);
            if let Some(id) = &input.grain_dictation_id {
                item.origin.grain_dictation_id = Some(id.clone());
                // A dictation can look like a color or link. Keep its original text verbatim.
                match &mut item.payload {
                    Payload::Hex(value) | Payload::Url(value) if value != text => {
                        item.kind = Kind::Text;
                        item.payload = Payload::Text(text.to_owned());
                    }
                    _ => {}
                }
                return CaptureDecision::Capture(vec![PlannedItem::Direct(item)]);
            }
            if policy.detect_secrets {
                if let Some(secret_kind) = crate::secrets::detect_secret(text) {
                    apply_secret_concealment(&mut item, text, secret_kind, policy, now);
                    return CaptureDecision::Capture(vec![PlannedItem::Direct(item)]);
                }
            }
            if policy.mixed_files || (item.kind != Kind::Color && item.kind != Kind::Link) {
                let rich = collect_rich_formats(
                    input.html.as_deref(),
                    input.rtf.as_deref(),
                    policy.max_rich_format_bytes,
                );
                if !rich.is_empty() {
                    return CaptureDecision::Capture(vec![PlannedItem::DirectRich { item, rich }]);
                }
            }
            return CaptureDecision::Capture(vec![PlannedItem::Direct(item)]);
        }
    }

    // 3. Image (`PNG` / `CF_DIBV5` / `CF_DIB`).
    let image = owned_image
        .map(Cow::Owned)
        .or_else(|| input.image.as_ref().map(Cow::Borrowed));
    if let Some(image) = image {
        if !image.is_valid() {
            return CaptureDecision::Skip(SkipReason::InvalidImage);
        }
        if image.rgba.len() > policy.max_image_bytes {
            return CaptureDecision::Skip(SkipReason::ImageTooLarge {
                bytes: image.rgba.len(),
                max_bytes: policy.max_image_bytes,
            });
        }
        return CaptureDecision::Capture(vec![PlannedItem::WritePngImage {
            image: image.into_owned(),
            suggested_name: format!("clip-{now}.png"),
            origin,
            created_at: now,
        }]);
    }

    // 4. HTML-only fallback.
    if let Some(raw_html) = input.html.as_deref() {
        let plain = html_to_plain_text(raw_html);
        if plain.len() > policy.max_text_bytes {
            return CaptureDecision::Skip(SkipReason::TextTooLarge {
                bytes: plain.len(),
                max_bytes: policy.max_text_bytes,
            });
        }
        if !plain.trim().is_empty() {
            let mut item = NewItem::from_text(Lane::Clipboard, &plain, origin, now);
            if policy.detect_secrets {
                if let Some(secret_kind) = crate::secrets::detect_secret(&plain) {
                    apply_secret_concealment(&mut item, &plain, secret_kind, policy, now);
                    return CaptureDecision::Capture(vec![PlannedItem::Direct(item)]);
                }
            }
            if policy.mixed_files || (item.kind != Kind::Color && item.kind != Kind::Link) {
                let rich = collect_rich_formats(
                    Some(raw_html),
                    input.rtf.as_deref(),
                    policy.max_rich_format_bytes,
                );
                if !rich.is_empty() {
                    return CaptureDecision::Capture(vec![PlannedItem::DirectRich { item, rich }]);
                }
            }
            return CaptureDecision::Capture(vec![PlannedItem::Direct(item)]);
        }
    }

    CaptureDecision::Skip(SkipReason::Empty)
}

fn collect_rich_formats(
    html: Option<&str>,
    rtf: Option<&[u8]>,
    max_bytes: usize,
) -> RichFormats {
    let html = html
        .filter(|s| !s.trim().is_empty() && s.len() <= max_bytes)
        .map(|s| s.as_bytes().to_vec());
    let rtf = rtf
        .filter(|b| !b.is_empty() && b.len() <= max_bytes)
        .map(<[u8]>::to_vec);
    RichFormats { html, rtf }
}

fn apply_secret_concealment(
    item: &mut NewItem,
    raw_text: &str,
    secret_kind: crate::secrets::SecretKind,
    _policy: &CapturePolicy,
    _now: u64,
) {
    // Keep concealed secrets as Text so link previewers never contact URLs (e.g. SignInLink).
    // Secrets are protected in-place and never auto-deleted.
    item.kind = Kind::Text;
    item.payload = Payload::Text(raw_text.to_owned());
    item.secret_kind = Some(secret_kind);
    item.secret_concealed = true;
    item.expires_at = None;
}

fn choose_file_mode(files: &[CaptureFile], max_copy_bytes: u64) -> FileMode {
    let mut total: u64 = 0;
    for f in files {
        let Some(size) = f.size else { continue };
        match total.checked_add(size) {
            Some(next) if next <= max_copy_bytes => total = next,
            _ => return FileMode::Reference,
        }
    }
    FileMode::CopyToStorage
}

fn file_display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn mime_for_file_name(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" => "text/plain",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Trait for writing app-owned files crash-safely (temp-then-rename), satisfied by
/// [`crate::sqlite::SqliteStore`] (when feature `sqlite` is enabled) and by any closure
/// `Fn(&str, &[u8]) -> Result<PathBuf>` in tests.
pub trait OwnedFileWriter {
    fn write_owned_file(&self, file_name: &str, data: &[u8]) -> Result<PathBuf>;

    fn stream_owned_file(
        &self,
        _name: &str,
        _source: &mut dyn Read,
        _size: u64,
    ) -> Result<(PathBuf, String)> {
        Err(ShelfError::Unsupported("streaming clipboard files".into()))
    }

    /// Remove a file this writer produced whose row was not inserted (failed or deduplicated).
    fn discard_written_file(&self, path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(feature = "sqlite")]
impl OwnedFileWriter for crate::sqlite::SqliteStore {
    fn write_owned_file(&self, file_name: &str, data: &[u8]) -> Result<PathBuf> {
        let size = data.len() as u64;
        let mut data = data;
        self.write_owned_file_from(file_name, &mut data, size)
            .map(|(path, _)| path)
    }

    fn stream_owned_file(
        &self,
        name: &str,
        source: &mut dyn Read,
        size: u64,
    ) -> Result<(PathBuf, String)> {
        self.write_owned_file_from(name, source, size)
    }
    fn discard_written_file(&self, path: &Path) {
        self.discard_blob(path);
    }
}

impl<F> OwnedFileWriter for F
where
    F: Fn(&str, &[u8]) -> Result<PathBuf>,
{
    fn write_owned_file(&self, file_name: &str, data: &[u8]) -> Result<PathBuf> {
        self(file_name, data)
    }
}

/// Outcome of storing one [`PlannedItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureItemResult {
    pub item: Item,
    /// `true` if a new row was created; `false` if de-duplicated against an existing item within
    /// [`crate::DEDUPE_WINDOW_SECS`].
    pub inserted: bool,
}

/// Outcome of [`execute_capture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    Skipped(SkipReason),
    Stored(Vec<CaptureItemResult>),
    Partial {
        items: Vec<CaptureItemResult>,
        failed_files: usize,
    },
}

/// Capture into the uncategorized History stream.
pub fn execute_capture<S: ItemStore + ?Sized, W: OwnedFileWriter + ?Sized>(
    store: &S,
    writer: &W,
    input: &CaptureInput,
    policy: &CapturePolicy,
    now: u64,
) -> Result<CaptureOutcome> {
    execute_capture_in_category(store, writer, input, policy, now, None)
}

/// Capture into the destination collection before applying duplicate detection.
pub fn execute_capture_in_category<S: ItemStore + ?Sized, W: OwnedFileWriter + ?Sized>(
    store: &S,
    writer: &W,
    input: &CaptureInput,
    policy: &CapturePolicy,
    now: u64,
    category: Option<CategoryId>,
) -> Result<CaptureOutcome> {
    execute_plan(
        store,
        writer,
        plan_capture(input, policy, now),
        policy,
        category,
    )
}

/// Consume a listener snapshot so capture can reuse its decoded pixel buffer.
pub fn execute_owned_capture<S: ItemStore + ?Sized, W: OwnedFileWriter + ?Sized>(
    store: &S,
    writer: &W,
    input: CaptureInput,
    policy: &CapturePolicy,
    now: u64,
) -> Result<CaptureOutcome> {
    execute_owned_capture_in_category(store, writer, input, policy, now, None)
}

/// [`execute_owned_capture`] into a destination collection (`None` = History / All).
pub fn execute_owned_capture_in_category<S: ItemStore + ?Sized, W: OwnedFileWriter + ?Sized>(
    store: &S,
    writer: &W,
    mut input: CaptureInput,
    policy: &CapturePolicy,
    now: u64,
    category: Option<CategoryId>,
) -> Result<CaptureOutcome> {
    let image = input.image.take();
    execute_plan(
        store,
        writer,
        plan_capture_with_image(&input, image, policy, now),
        policy,
        category,
    )
}

/// Run the local listener capture, publishing ordinary single text values atomically.
#[cfg(feature = "sqlite")]
pub fn execute_peer_capture(
    store: &crate::sqlite::SqliteStore,
    mut input: CaptureInput,
    policy: &CapturePolicy,
    now_ms: u64,
) -> Result<(CaptureOutcome, bool)> {
    let remote = input.remote_clipboard;
    let image = input.image.take();
    let decision = plan_capture_with_image(&input, image, policy, now_ms / 1_000);
    if let CaptureDecision::Capture(mut actions) = decision {
        if actions.len() == 1 && actions.first().is_some_and(|action| {
            let item = match action {
                PlannedItem::Direct(item) | PlannedItem::DirectRich { item, .. } => item,
                _ => return false,
            };
            item.origin.grain_dictation_id.is_none() && item.secret_kind.is_none()
                && item.payload.as_text().is_some_and(|text| crate::secrets::detect_secret(text).is_none())
        }) {
            let (item, rich) = match actions.pop().expect("single capture action") {
                PlannedItem::Direct(item) => (item, RichFormats::default()),
                PlannedItem::DirectRich { item, rich } => (item, rich),
                _ => unreachable!(),
            };
            let (item, inserted) = store.capture_peer_text(item, rich, remote, now_ms)?;
            return Ok((CaptureOutcome::Stored(vec![CaptureItemResult { item, inserted }]), true));
        }
        return execute_plan(store, store, CaptureDecision::Capture(actions), policy, None)
            .map(|outcome| (outcome, false));
    }
    execute_plan(store, store, decision, policy, None).map(|outcome| (outcome, false))
}

fn execute_plan<S: ItemStore + ?Sized, W: OwnedFileWriter + ?Sized>(
    store: &S,
    writer: &W,
    decision: CaptureDecision,
    policy: &CapturePolicy,
    category: Option<CategoryId>,
) -> Result<CaptureOutcome> {
    let planned = match decision {
        CaptureDecision::Skip(reason) => return Ok(CaptureOutcome::Skipped(reason)),
        CaptureDecision::Capture(items) => items,
    };
    let mut results = Vec::with_capacity(planned.len());
    let mut failed_files = 0;
    let mut remaining = policy.copy_files_up_to_bytes;

    for action in planned {
        let store_item = |item: NewItem, owned: Option<&Path>| {
            let result = store.insert_for_capture(
                item.in_category(category.clone()),
                policy.keep_capture_out_of_all,
                policy.local_capture_only,
            );
            if !matches!(&result, Ok((_, true))) {
                if let Some(path) = owned {
                    writer.discard_written_file(path);
                }
            }
            result.map(|(item, inserted)| CaptureItemResult { item, inserted })
        };
        let result = match action {
            PlannedItem::Direct(item) if item.origin.grain_dictation_id.is_some() => {
                let Some(item) = store.insert_grain_dictation(item)? else {
                    return Ok(CaptureOutcome::Skipped(SkipReason::DuplicateGrainDictation));
                };
                CaptureItemResult { item, inserted: true }
            }
            PlannedItem::Direct(item) => store_item(item, None)?,
            PlannedItem::DirectRich { item, rich } => {
                let mut res = store_item(item, None)?;
                if !rich.is_empty() {
                    store.set_rich_formats(
                        &res.item.id,
                        rich.html.as_deref(),
                        rich.rtf.as_deref(),
                    )?;
                    res.item.has_rich = true;
                }
                res
            }
            PlannedItem::WritePngImage {
                image,
                suggested_name,
                origin,
                created_at,
            } => {
                let bytes = encode_rgba_to_png(&image)?;
                let path = writer.write_owned_file(&suggested_name, &bytes)?;
                let item = capture_file_item(
                    &path,
                    "clip.png",
                    bytes.len() as u64,
                    "image/png".into(),
                    Some(sha256_hex(&bytes)),
                    origin,
                    created_at,
                );
                store_item(item, Some(&path))?
            }
            PlannedItem::File {
                source_path,
                name,
                mime,
                mode,
                origin,
                created_at,
                ..
            } => {
                let captured = (|| {
                    let meta = fs::metadata(&source_path)?;
                    let size = if meta.is_file() { meta.len() } else { 0 };
                    if mode == FileMode::CopyToStorage && meta.is_file() && size <= remaining {
                        let mut file = fs::File::open(&source_path)?;
                        remaining -= size;
                        let (path, hash) = writer.stream_owned_file(&name, &mut file, size)?;
                        #[cfg(feature = "sqlite")]
                        cloudwind_core::origin::copy_mark(&source_path, &path);
                        let item = capture_file_item(
                            &path,
                            &name,
                            size,
                            mime,
                            Some(hash),
                            origin,
                            created_at,
                        );
                        store_item(item, Some(&path))
                    } else {
                        let item = capture_file_item(
                            &source_path,
                            &name,
                            size,
                            mime,
                            None,
                            origin,
                            created_at,
                        );
                        store_item(item, None)
                    }
                })();
                match captured {
                    Ok(result) => result,
                    Err(_) => {
                        failed_files += 1;
                        continue;
                    }
                }
            }
        };
        results.push(result);
    }

    Ok(if failed_files == 0 {
        CaptureOutcome::Stored(results)
    } else {
        CaptureOutcome::Partial {
            items: results,
            failed_files,
        }
    })
}

fn capture_file_item(
    path: &Path,
    name: &str,
    size: u64,
    mime: String,
    sha256: Option<String>,
    origin: Origin,
    created_at: u64,
) -> NewItem {
    let mut item = NewItem::from_file(
        Lane::Clipboard,
        path,
        size,
        mime,
        sha256,
        origin,
        created_at,
    );
    if let Payload::File {
        name: stored_name, ..
    } = &mut item.payload
    {
        *stored_name = name.to_owned();
    }
    item
}

/// Encode an RGBA8 [`CaptureImage`] into PNG bytes.
pub fn encode_rgba_to_png(image: &CaptureImage) -> Result<Vec<u8>> {
    if !image.is_valid() {
        return Err(ShelfError::InvalidInput(format!(
            "invalid image dimensions {}x{} for {} RGBA bytes",
            image.width,
            image.height,
            image.rgba.len()
        )));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ShelfError::Other(e.into()))?;
        writer
            .write_image_data(&image.rgba)
            .map_err(|e| ShelfError::Other(e.into()))?;
    }
    Ok(out)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Extract plain text from raw HTML or Windows `"HTML Format"` (`CF_HTML`).
///
/// Handles the `CF_HTML` header (`StartFragment`/`EndFragment`/`StartHTML`/`EndHTML` byte offsets
/// and `<!--StartFragment-->`..`<!--EndFragment-->` markers), drops `<script>`/`<style>` blocks and
/// HTML comments, converts common block/break tags to newlines, strips remaining tags, and decodes
/// common HTML entities.
pub fn html_to_plain_text(raw: &str) -> String {
    let fragment = extract_cf_html_fragment(raw);
    let stripped = strip_html_tags(fragment);
    let decoded = decode_html_entities(&stripped);
    normalize_plain_text(&decoded)
}

fn extract_cf_html_fragment(raw: &str) -> &str {
    // 1. Parse Windows CF_HTML header offsets if present.
    if raw.starts_with("Version:") {
        let mut start_frag: Option<usize> = None;
        let mut end_frag: Option<usize> = None;
        let mut start_html: Option<usize> = None;
        let mut end_html: Option<usize> = None;

        for line in raw.lines().take(16) {
            let trimmed = line.trim();
            if trimmed.starts_with('<') || trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let parsed = v.trim().parse::<usize>().ok();
                match k.trim() {
                    "StartFragment" => start_frag = parsed,
                    "EndFragment" => end_frag = parsed,
                    "StartHTML" => start_html = parsed,
                    "EndHTML" => end_html = parsed,
                    _ => {}
                }
            }
        }
        if let (Some(s), Some(e)) = (start_frag, end_frag) {
            if s <= e && e <= raw.len() && raw.is_char_boundary(s) && raw.is_char_boundary(e) {
                return &raw[s..e];
            }
        }
        if let (Some(s), Some(e)) = (start_html, end_html) {
            if s <= e && e <= raw.len() && raw.is_char_boundary(s) && raw.is_char_boundary(e) {
                return &raw[s..e];
            }
        }
    }

    // 2. Fall back to <!--StartFragment--> ... <!--EndFragment--> markers if present.
    const START_MARK: &str = "<!--StartFragment-->";
    const END_MARK: &str = "<!--EndFragment-->";
    if let Some(s_idx) = raw.find(START_MARK) {
        let content_start = s_idx + START_MARK.len();
        if let Some(rel_end) = raw[content_start..].find(END_MARK) {
            return &raw[content_start..content_start + rel_end];
        }
    }

    raw
}

fn strip_html_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment: <!-- ... -->
            if input[i..].starts_with("<!--") {
                if let Some(end) = input[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                } else {
                    break;
                }
            }
            // Find end of tag (respecting single/double quoted attributes).
            let tag_end = find_tag_end(bytes, i + 1);
            let Some(end_idx) = tag_end else {
                // Unclosed '<': emit literally.
                out.push('<');
                i += 1;
                continue;
            };
            let tag_inner = input[i + 1..end_idx].trim();
            let tag_name = extract_tag_name(tag_inner);
            let is_closing = tag_inner.starts_with('/');

            if !is_closing && (tag_name == "script" || tag_name == "style") {
                let close_needle = format!("</{tag_name}");
                let after_open = end_idx + 1;
                if let Some(close_pos) = find_ascii_case_insensitive(&input[after_open..], &close_needle)
                {
                    let close_start = after_open + close_pos;
                    if let Some(close_gt) = find_tag_end(bytes, close_start + 1) {
                        i = close_gt + 1;
                        continue;
                    }
                }
                // Unterminated script/style: drop the rest.
                break;
            }

            if is_line_break_tag(tag_name.as_str(), is_closing) {
                out.push('\n');
            }
            i = end_idx + 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

fn find_tag_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn extract_tag_name(tag_inner: &str) -> String {
    let s = tag_inner.strip_prefix('/').unwrap_or(tag_inner).trim_start();
    s.chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_line_break_tag(name: &str, is_closing: bool) -> bool {
    if name == "br" {
        return true;
    }
    is_closing
        && matches!(
            name,
            "p" | "div"
                | "li"
                | "tr"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "blockquote"
                | "pre"
        )
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let n_bytes = needle_lower.as_bytes();
    if n_bytes.is_empty() || haystack.len() < n_bytes.len() {
        return None;
    }
    let h_bytes = haystack.as_bytes();
    for i in 0..=h_bytes.len() - n_bytes.len() {
        if h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes) {
            return Some(i);
        }
    }
    None
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&pos| pos > 0 && pos <= 10) {
            let entity = &after[..semi];
            if let Some(ch) = decode_entity(entity) {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        s if s.starts_with('#') => {
            let num = &s[1..];
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
        _ => None,
    }
}

fn normalize_plain_text(s: &str) -> String {
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in normalized.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            if !lines.is_empty() && blank_run == 0 {
                lines.push("");
                blank_run += 1;
            }
        } else {
            blank_run = 0;
            lines.push(trimmed_end);
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeStore;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn active_policy() -> CapturePolicy {
        CapturePolicy {
            enabled: true,
            ..CapturePolicy::default()
        }
    }

    fn text_input(s: &str) -> CaptureInput {
        CaptureInput {
            sequence: 1,
            text: Some(s.to_owned()),
            source: Some(SourceApp {
                name: "Notepad".into(),
                key: Some(r"exe:c:\windows\system32\notepad.exe".into()),
                icon_png: None,
            }),
            ..Default::default()
        }
    }

    fn sample_image(w: u32, h: u32) -> CaptureImage {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x * 40) as u8, (y * 60) as u8, 200, 255]);
            }
        }
        CaptureImage {
            width: w,
            height: h,
            rgba,
        }
    }

    #[test]
    fn policy_defaults_and_pause_toggle() {
        let mut p = CapturePolicy::default();
        assert!(!p.enabled);
        assert!(!p.is_paused());
        assert!(!p.is_active());
        assert_eq!(p.copy_files_up_to_bytes, 50 * 1024 * 1024);
        assert_eq!(DEFAULT_PAUSE_HOTKEY, "Ctrl+Shift+Alt+P");

        p.enabled = true;
        assert!(p.is_active());
        assert!(p.toggle_pause());
        assert!(p.is_paused());
        assert!(!p.is_active());
        assert!(!p.toggle_pause());
        assert!(!p.is_paused());
        assert!(p.is_active());

        p.pause();
        assert!(p.is_paused());
        p.resume();
        assert!(!p.is_paused());
        p.set_paused(true);
        assert!(p.is_paused());
    }

    #[test]
    fn default_blocklist_covers_password_managers_case_insensitively() {
        let p = CapturePolicy::default();
        for name in [
            "1Password",
            "1password.exe",
            "BITWARDEN",
            "KeePass.EXE",
            "keepassxc",
            "LastPass",
            "Dashlane",
            "Keeper",
            "KeeperPasswordManager.exe",
            "Proton Pass",
            "ProtonPass.exe",
            "Enpass",
            "RoboForm",
            "NordPass",
            r"C:\Program Files\KeePassXC\KeePassXC.exe",
        ] {
            assert!(p.is_blocklisted(name), "expected blocklisted: {name}");
        }
        assert!(!p.is_blocklisted("Notepad"));
        assert!(!p.is_blocklisted("chrome.exe"));
        assert!(!p.is_blocklisted(""));
    }

    #[test]
    fn plan_skips_when_disabled_paused_excluded_or_blocklisted() {
        let input = text_input("hello");

        let mut p = CapturePolicy::default();
        assert_eq!(
            plan_capture(&input, &p, 100),
            CaptureDecision::Skip(SkipReason::Disabled)
        );

        p.enabled = true;
        p.pause();
        assert_eq!(
            plan_capture(&input, &p, 100),
            CaptureDecision::Skip(SkipReason::Paused)
        );

        p.resume();
        let mut excluded = input.clone();
        excluded.excluded = true;
        assert_eq!(
            plan_capture(&excluded, &p, 100),
            CaptureDecision::Skip(SkipReason::ExcludedByFormat)
        );

        let mut pw = input;
        pw.source = Some(SourceApp {
            name: "KeePassXC.exe".into(),
            key: None,
            icon_png: None,
        });
        assert_eq!(
            plan_capture(&pw, &p, 100),
            CaptureDecision::Skip(SkipReason::BlocklistedApp("KeePassXC.exe".into()))
        );
    }

    #[test]
    fn plan_maps_text_link_and_color() {
        let p = active_policy();

        // Plain text
        match plan_capture(&text_input("hello world"), &p, 10) {
            CaptureDecision::Capture(items) => {
                assert_eq!(items.len(), 1);
                let PlannedItem::Direct(n) = &items[0] else {
                    panic!("expected Direct");
                };
                assert_eq!(n.kind, Kind::Text);
                assert_eq!(n.lane, Lane::Clipboard);
                assert_eq!(n.payload, Payload::Text("hello world".into()));
                assert_eq!(n.expires_at, None);
                assert_eq!(n.origin.device, Origin::THIS_PC);
                assert_eq!(n.origin.app.as_ref().unwrap().name, "Notepad");
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Link
        match plan_capture(&text_input("  https://example.com/docs  "), &p, 11) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::Direct(n) = &items[0] else {
                    panic!("expected Direct");
                };
                assert_eq!(n.kind, Kind::Link);
                assert_eq!(n.payload, Payload::Url("https://example.com/docs".into()));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Color
        match plan_capture(&text_input(" #0080ff\n"), &p, 12) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::Direct(n) = &items[0] else {
                    panic!("expected Direct");
                };
                assert_eq!(n.kind, Kind::Color);
                assert_eq!(n.payload, Payload::Hex("#0080FF".into()));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn plan_handles_empty_whitespace_and_oversize_text() {
        let mut p = active_policy();
        p.max_text_bytes = 16;

        assert_eq!(
            plan_capture(&CaptureInput::default(), &p, 1),
            CaptureDecision::Skip(SkipReason::Empty)
        );
        assert_eq!(
            plan_capture(&text_input(""), &p, 1),
            CaptureDecision::Skip(SkipReason::Empty)
        );
        assert_eq!(
            plan_capture(&text_input("   \t\r\n  "), &p, 1),
            CaptureDecision::Skip(SkipReason::Empty)
        );
        assert_eq!(
            plan_capture(&text_input("12345678901234567"), &p, 1),
            CaptureDecision::Skip(SkipReason::TextTooLarge {
                bytes: 17,
                max_bytes: 16
            })
        );
    }

    #[test]
    fn plan_html_only_fallback_and_cf_html_fragment() {
        let p = active_policy();

        let body = "<html><body><!--StartFragment--><p>Hello &amp; <b>world</b></p><script>evil()</script><!--EndFragment--></body></html>";
        let start_frag = body.find("<p>").unwrap();
        let end_frag = body.find("<!--EndFragment-->").unwrap();
        let header = format!(
            "Version:0.9\r\nStartHTML:00000000\r\nEndHTML:00000000\r\nStartFragment:{:08}\r\nEndFragment:{:08}\r\n",
            0, 0
        );
        let offset = header.len();
        let cf_html = format!(
            "Version:0.9\r\nStartHTML:{:08}\r\nEndHTML:{:08}\r\nStartFragment:{:08}\r\nEndFragment:{:08}\r\n{body}",
            offset,
            offset + body.len(),
            offset + start_frag,
            offset + end_frag,
        );

        let input = CaptureInput {
            html: Some(cf_html),
            ..Default::default()
        };
        match plan_capture(&input, &p, 20) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::DirectRich { item: n, rich } = &items[0] else {
                    panic!("expected DirectRich");
                };
                assert_eq!(n.kind, Kind::Text);
                assert_eq!(n.payload, Payload::Text("Hello & world".into()));
                assert!(rich.html.is_some());
                assert!(rich.rtf.is_none());
            }
            other => panic!("unexpected: {other:?}"),
        }

        // HTML containing only a URL detects as Link and strips HTML anchor markup so pasting
        // inserts the raw URL rather than a titled hyperlink (`[Title](URL)`).
        let link_html = CaptureInput {
            html: Some(r#"<a href="https://rust-lang.org">https://rust-lang.org</a>"#.into()),
            ..Default::default()
        };
        match plan_capture(&link_html, &p, 21) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::Direct(n) = &items[0] else {
                    panic!("expected plain Direct for Link (no rich HTML)");
                };
                assert_eq!(n.kind, Kind::Link);
                assert_eq!(n.payload, Payload::Url("https://rust-lang.org".into()));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Browser-copied URL with CF_HTML anchor (`<a href="...">Spotify – Web Player</a>`)
        // must discard the rich HTML so pasting always outputs the plain URL.
        let browser_link = CaptureInput {
            text: Some("https://open.spotify.com/artist/4gzpq5DPGxSnKTe4SA8HAU".into()),
            html: Some(
                r#"<a href="https://open.spotify.com/artist/4gzpq5DPGxSnKTe4SA8HAU">Spotify – Web Player</a>"#
                    .into(),
            ),
            ..Default::default()
        };
        match plan_capture(&browser_link, &p, 21) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::Direct(n) = &items[0] else {
                    panic!("expected plain Direct for browser-copied Link");
                };
                assert_eq!(n.kind, Kind::Link);
                assert_eq!(
                    n.payload,
                    Payload::Url("https://open.spotify.com/artist/4gzpq5DPGxSnKTe4SA8HAU".into())
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        // HTML with only whitespace/tags skips as Empty.
        let empty_html = CaptureInput {
            html: Some("<div><br/>  &nbsp; </div>".into()),
            ..Default::default()
        };
        assert_eq!(
            plan_capture(&empty_html, &p, 22),
            CaptureDecision::Skip(SkipReason::Empty)
        );
    }

    #[test]
    fn plan_image_and_size_caps_and_browser_html_precedence() {
        let mut p = active_policy();
        let img = sample_image(4, 3); // 48 bytes

        // Browser "Copy image" includes HTML alongside the image; image must win over HTML.
        let input = CaptureInput {
            html: Some(r#"<img src="https://example.com/a.png">"#.into()),
            image: Some(img.clone()),
            ..Default::default()
        };
        match plan_capture(&input, &p, 30) {
            CaptureDecision::Capture(items) => {
                assert_eq!(items.len(), 1);
                match &items[0] {
                    PlannedItem::WritePngImage {
                        image,
                        suggested_name,
                        created_at,
                        ..
                    } => {
                        assert_eq!(image, &img);
                        assert_eq!(suggested_name, "clip-30.png");
                        assert_eq!(*created_at, 30);
                    }
                    other => panic!("expected WritePngImage, got {other:?}"),
                }
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Oversize image rejected.
        p.max_image_bytes = 32;
        assert_eq!(
            plan_capture(&input, &p, 31),
            CaptureDecision::Skip(SkipReason::ImageTooLarge {
                bytes: 48,
                max_bytes: 32
            })
        );

        // Invalid image dimensions / buffer mismatch rejected.
        let bad = CaptureInput {
            image: Some(CaptureImage {
                width: 4,
                height: 4,
                rgba: vec![0; 10],
            }),
            ..Default::default()
        };
        assert_eq!(
            plan_capture(&bad, &active_policy(), 32),
            CaptureDecision::Skip(SkipReason::InvalidImage)
        );
    }

    #[test]
    fn plan_files_under_equal_and_over_50mb_threshold() {
        let p = active_policy();
        let mb = 1024 * 1024u64;

        // Under 50 MB total -> CopyToStorage
        let under = CaptureInput {
            files: vec![
                CaptureFile::new("/tmp/photo.png", Some(20 * mb)),
                CaptureFile::new("/tmp/clip.mp4", Some(30 * mb)),
            ],
            ..Default::default()
        };
        match plan_capture(&under, &p, 40) {
            CaptureDecision::Capture(items) => {
                assert_eq!(items.len(), 2);
                assert!(matches!(
                    &items[0],
                    PlannedItem::File {
                        kind: Kind::Image,
                        mode: FileMode::CopyToStorage,
                        mime,
                        ..
                    } if mime == "image/png"
                ));
                assert!(matches!(
                    &items[1],
                    PlannedItem::File {
                        kind: Kind::Video,
                        mode: FileMode::CopyToStorage,
                        mime,
                        ..
                    } if mime == "video/mp4"
                ));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Over 50 MB total -> Reference
        let over = CaptureInput {
            files: vec![
                CaptureFile::new("/tmp/a.pdf", Some(30 * mb)),
                CaptureFile::new("/tmp/b.zip", Some(20 * mb + 1)),
            ],
            ..Default::default()
        };
        match plan_capture(&over, &p, 41) {
            CaptureDecision::Capture(items) => {
                assert_eq!(items.len(), 2);
                assert!(items.iter().all(|it| matches!(
                    it,
                    PlannedItem::File {
                        kind: Kind::File,
                        mode: FileMode::Reference,
                        ..
                    }
                )));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Unknown size (e.g. directory) -> Reference
        let unknown = CaptureInput {
            files: vec![CaptureFile::new("/tmp/folder", None)],
            ..Default::default()
        };
        match plan_capture(&unknown, &p, 42) {
            CaptureDecision::Capture(items) => {
                assert!(matches!(
                    &items[0],
                    PlannedItem::File {
                        mode: FileMode::Reference,
                        ..
                    }
                ));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn debug_impls_never_leak_clipboard_text() {
        let secret = "super-secret-password-value";
        let input = CaptureInput {
            text: Some(secret.into()),
            html: Some(format!("<p>{secret}</p>")),
            ..Default::default()
        };
        let debug_in = format!("{input:?}");
        assert!(!debug_in.contains(secret), "{debug_in}");
        assert!(debug_in.contains("redacted"), "{debug_in}");

        let CaptureDecision::Capture(planned) = plan_capture(&input, &active_policy(), 1) else {
            panic!("expected Capture");
        };
        let debug_plan = format!("{planned:?}");
        assert!(!debug_plan.contains(secret), "{debug_plan}");
    }

    #[test]
    fn execute_capture_dedupes_text_and_images_within_window() {
        let store = FakeStore::new();
        let dir = tempfile::tempdir().unwrap();
        let write_count = AtomicUsize::new(0);
        let writer = |name: &str, bytes: &[u8]| -> Result<PathBuf> {
            let n = write_count.fetch_add(1, Ordering::SeqCst);
            let p = dir.path().join(format!("{n}-{name}"));
            fs::write(&p, bytes)?;
            Ok(p)
        };
        let p = active_policy();

        // Text inserted at t=100, duplicated at t=101 (within 2s); copied again at t=104 (outside
        // 2s) it is still the same History item, moved to the top (Ditto/CopyQ/Maccy behaviour).
        let r1 = execute_capture(&store, &writer, &text_input("hello"), &p, 100).unwrap();
        let CaptureOutcome::Stored(v1) = r1 else {
            panic!("expected Stored");
        };
        assert!(v1[0].inserted);

        let r2 = execute_capture(&store, &writer, &text_input("hello"), &p, 101).unwrap();
        let CaptureOutcome::Stored(v2) = r2 else {
            panic!("expected Stored");
        };
        assert!(!v2[0].inserted);
        assert_eq!(v2[0].item.id, v1[0].item.id);
        assert_eq!(store.counts().clipboard, 1);

        let r3 = execute_capture(&store, &writer, &text_input("hello"), &p, 104).unwrap();
        let CaptureOutcome::Stored(v3) = r3 else {
            panic!("expected Stored");
        };
        assert!(!v3[0].inserted);
        assert_eq!(v3[0].item.id, v1[0].item.id);
        assert_eq!(v3[0].item.created_at, 104);
        assert_eq!(store.counts().clipboard, 1);

        // Image inserted at t=200, same image at t=201 keeps only one owned PNG.
        let img_in = CaptureInput {
            image: Some(sample_image(3, 2)),
            ..Default::default()
        };
        let ir1 = execute_capture(&store, &writer, &img_in, &p, 200).unwrap();
        let CaptureOutcome::Stored(iv1) = ir1 else {
            panic!("expected Stored");
        };
        assert!(iv1[0].inserted);
        assert_eq!(iv1[0].item.kind, Kind::Image);
        assert_eq!(write_count.load(Ordering::SeqCst), 1);

        // Verify valid PNG on disk.
        let Payload::File { path, mime, .. } = &iv1[0].item.payload else {
            panic!("expected File payload");
        };
        assert_eq!(mime, "image/png");
        let png_bytes = fs::read(path).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let ir2 = execute_capture(&store, &writer, &img_in, &p, 201).unwrap();
        let CaptureOutcome::Stored(iv2) = ir2 else {
            panic!("expected Stored");
        };
        assert!(!iv2[0].inserted);
        assert_eq!(iv2[0].item.id, iv1[0].item.id);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn execute_capture_copies_small_files_and_references_large_files() {
        let src_dir = tempfile::tempdir().unwrap();
        let shelf_dir = tempfile::tempdir().unwrap();
        let store = crate::sqlite::SqliteStore::open_in_state_dir(shelf_dir.path()).unwrap();

        let small = src_dir.path().join("note.txt");
        fs::write(&small, b"small file").unwrap();

        let large = src_dir.path().join("big.bin");
        fs::write(&large, [7u8; 256]).unwrap();

        let mut p = active_policy();
        p.copy_files_up_to_bytes = 100;

        // Small file -> copied into shelf_dir.
        let small_in = CaptureInput {
            files: vec![
                CaptureFile::from_disk(src_dir.path().join("missing.txt")),
                CaptureFile::from_disk(&small),
            ],
            ..Default::default()
        };
        let CaptureOutcome::Partial {
            items: s_res,
            failed_files: 1,
        } = execute_capture(&store, &store, &small_in, &p, 300).unwrap()
        else {
            panic!("expected Stored");
        };
        assert!(s_res[0].inserted);
        let Payload::File {
            path: stored_path,
            sha256,
            ..
        } = &s_res[0].item.payload
        else {
            panic!("expected File");
        };
        assert!(stored_path.starts_with(shelf_dir.path()));
        assert_eq!(fs::read(stored_path).unwrap(), b"small file");
        assert!(sha256.is_some());

        // Large file -> referenced in place (not copied into shelf_dir).
        let large_in = CaptureInput {
            files: vec![CaptureFile::from_disk(&large)],
            ..Default::default()
        };
        let CaptureOutcome::Stored(l_res) =
            execute_capture(&store, &store, &large_in, &p, 301).unwrap()
        else {
            panic!("expected Stored");
        };
        assert!(l_res[0].inserted);
        let Payload::File {
            path: ref_path,
            size,
            ..
        } = &l_res[0].item.payload
        else {
            panic!("expected File");
        };
        assert_eq!(ref_path, &large);
        assert_eq!(*size, 256);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn execute_capture_works_directly_with_sqlite_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::sqlite::SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let p = active_policy();

        let img_in = CaptureInput {
            image: Some(sample_image(2, 2)),
            ..Default::default()
        };
        let CaptureOutcome::Stored(res) =
            execute_capture(&store, &store, &img_in, &p, 500).unwrap()
        else {
            panic!("expected Stored");
        };
        assert!(res[0].inserted);
        let Payload::File { path, .. } = &res[0].item.payload else {
            panic!("expected File");
        };
        assert!(path.starts_with(store.shelf_dir()));
        assert!(path.exists());
    }

    #[test]
    fn plan_and_execute_capture_preserves_rich_formats_and_enforces_size_cap() {
        let mut p = active_policy();
        p.max_rich_format_bytes = 64;

        // Plain text + HTML + RTF within cap -> DirectRich with both payloads.
        let rich_input = CaptureInput {
            text: Some("Bold title".into()),
            html: Some("<b>Bold title</b>".into()),
            rtf: Some(b"{\\rtf1\\ansi {\\b Bold title}}".to_vec()),
            ..Default::default()
        };
        match plan_capture(&rich_input, &p, 100) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::DirectRich { item, rich } = &items[0] else {
                    panic!("expected DirectRich");
                };
                assert_eq!(item.payload, Payload::Text("Bold title".into()));
                assert_eq!(rich.html.as_deref(), Some(&b"<b>Bold title</b>"[..]));
                assert_eq!(
                    rich.rtf.as_deref(),
                    Some(&b"{\\rtf1\\ansi {\\b Bold title}}"[..])
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Oversized HTML dropped while RTF within cap is kept (plain text still captured).
        let huge_html_input = CaptureInput {
            text: Some("Normal text".into()),
            html: Some(format!("<p>{}</p>", "x".repeat(128))),
            rtf: Some(b"{\\rtf1 hi}".to_vec()),
            ..Default::default()
        };
        match plan_capture(&huge_html_input, &p, 101) {
            CaptureDecision::Capture(items) => {
                let PlannedItem::DirectRich { item, rich } = &items[0] else {
                    panic!("expected DirectRich");
                };
                assert_eq!(item.payload, Payload::Text("Normal text".into()));
                assert!(rich.html.is_none(), "HTML above cap must be omitted");
                assert_eq!(rich.rtf.as_deref(), Some(&b"{\\rtf1 hi}"[..]));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Both HTML and RTF over cap -> falls back to plain Direct item.
        let both_oversized = CaptureInput {
            text: Some("Still captured".into()),
            html: Some("a".repeat(100)),
            rtf: Some(vec![b'b'; 100]),
            ..Default::default()
        };
        match plan_capture(&both_oversized, &p, 102) {
            CaptureDecision::Capture(items) => {
                assert!(matches!(items[0], PlannedItem::Direct(_)));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Execute capture persists rich formats into FakeStore (and SqliteStore when enabled).
        let fake = FakeStore::new();
        let writer = |_name: &str, _data: &[u8]| -> Result<PathBuf> { unreachable!() };
        let CaptureOutcome::Stored(res) =
            execute_capture(&fake, &writer, &rich_input, &p, 103).unwrap()
        else {
            panic!("expected Stored");
        };
        assert!(res[0].inserted);
        assert!(res[0].item.has_rich);
        let stored_rich = fake.get_rich_formats(&res[0].item.id).unwrap();
        assert_eq!(stored_rich.html.as_deref(), Some(&b"<b>Bold title</b>"[..]));
        assert_eq!(
            stored_rich.rtf.as_deref(),
            Some(&b"{\\rtf1\\ansi {\\b Bold title}}"[..])
        );
    }

    #[test]
    fn effective_blocklist_merges_and_deduplicates_user_apps() {
        let merged = effective_blocklist(&[
            "  MyVault  ".into(),
            "1Password".into(), // already in DEFAULT_BLOCKLIST (case-insensitive)
            "myvault".into(),   // duplicate user entry
            "".into(),
            "Slack.exe".into(),
        ]);
        assert!(merged.iter().any(|s| s.eq_ignore_ascii_case("1Password")));
        assert_eq!(
            merged
                .iter()
                .filter(|s| s.eq_ignore_ascii_case("MyVault"))
                .count(),
            1
        );
        assert!(merged.iter().any(|s| s == "Slack.exe"));
    }

    #[test]
    fn user_excluded_app_skips_capture() {
        let mut p = active_policy();
        p.blocklist = effective_blocklist(&["Signal".into(), "chrome.exe".into()]);
        let inp = CaptureInput {
            text: Some("hello from signal".into()),
            source: Some(SourceApp {
                name: "Signal".into(),
                key: None,
                icon_png: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            plan_capture(&inp, &p, 100),
            CaptureDecision::Skip(SkipReason::BlocklistedApp("Signal".into()))
        );

        // Also matches executable basename in `SourceApp.key` when display name differs.
        let by_exe = CaptureInput {
            text: Some("hello from chrome".into()),
            source: Some(SourceApp {
                name: "Google Chrome".into(),
                key: Some(r"exe:C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
                icon_png: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            plan_capture(&by_exe, &p, 101),
            CaptureDecision::Skip(SkipReason::BlocklistedApp("Google Chrome".into()))
        );
    }

    #[test]
    fn plan_capture_detects_and_conceals_secrets_without_expiry() {
        let p = active_policy();
        let inp = CaptureInput {
            text: Some("ghp_1234567890abcdef1234567890abcdef1234".into()),
            ..Default::default()
        };
        let CaptureDecision::Capture(items) = plan_capture(&inp, &p, 1000) else {
            panic!("expected Capture");
        };
        let PlannedItem::Direct(item) = &items[0] else {
            panic!("expected Direct");
        };
        assert!(item.secret_concealed);
        assert_eq!(item.secret_kind, Some(crate::SecretKind::ApiKey));
        assert_eq!(item.expires_at, None);
        assert_eq!(item.kind, Kind::Text);

        // Magic sign-in link must stay Kind::Text (never Kind::Link) so link previewers never fetch it.
        let link_in = CaptureInput {
            text: Some("https://app.example.com/auth/callback?token=abcdef1234567890abcdef".into()),
            ..Default::default()
        };
        let CaptureDecision::Capture(items) = plan_capture(&link_in, &p, 2000) else {
            panic!("expected Capture");
        };
        let PlannedItem::Direct(item) = &items[0] else {
            panic!("expected Direct");
        };
        assert!(item.secret_concealed);
        assert_eq!(item.secret_kind, Some(crate::SecretKind::SignInLink));
        assert_eq!(item.kind, Kind::Text);

        // When detect_secrets is false, capture stores plaintext normally.
        let mut p_off = active_policy();
        p_off.detect_secrets = false;
        let CaptureDecision::Capture(items) = plan_capture(&inp, &p_off, 3000) else {
            panic!("expected Capture");
        };
        let PlannedItem::Direct(item) = &items[0] else {
            panic!("expected Direct");
        };
        assert!(!item.secret_concealed);
        assert_eq!(item.secret_kind, None);
        assert_eq!(item.expires_at, None);
    }
}
