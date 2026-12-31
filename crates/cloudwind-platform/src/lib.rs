//! Cloudwind shelf OS bindings (SHELF_PLAN 4.2).
//!
//! The public API is the same on every OS. Native calls dispatch to per-platform modules.
//! Unsupported operations report [`PlatformError::Unsupported`].
//!
//! Pure, OS-free decision logic lives in [`geometry`] and [`hotkey`] so it can be unit-tested
//! anywhere.
//!
//! Design notes:
//! - `SourceApp` comes from `cloudwind-shelf-core` (re-exported here). Shelf-core is UI/OS-free and
//!   light, so depending on it avoids a duplicate `AppInfo` type and a mapping step in the agent.
//! - [`DropSink`] is `Send + Sync` (the plan sketch said `Send`) because it is shared as
//!   `Arc<dyn DropSink>`, and an `Arc` is only `Send` when its contents are `Send + Sync`.
//! - Guards ([`DropGuard`], [`HotZone`], [`HotkeyGuard`], [`ClipGuard`]) unregister on drop.
//! - The Windows module is declared as `win` (file `src/windows/mod.rs`) so it never shadows the
//!   `windows` crate if WP-S1 chooses to use it.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use cloudwind_shelf_core::thumbs::Thumbnail;
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};
use thiserror::Error;

pub use cloudwind_shelf_core::SourceApp;

#[cfg(any(windows, target_os = "linux", test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod drag;
pub mod geometry;
pub mod hotkey;
pub mod hover;
pub mod rich_text;
pub mod selection;
pub mod video;
pub use rich_text::{format_cf_html, MAX_RICH_FORMAT_BYTES};
#[cfg(windows)]
pub mod input_trace;

pub use geometry::{
    anchored_rect, clamp_point_to_rect, clamp_window_size_logical, cocoa_point_to_top_down,
    cocoa_rect_to_top_down, edge_rect, effective_work_area, hot_zone_rect, monitor_for_point,
    resolve_screen_and_point, screen_top_cutout, shelf_buffer_bytes, top_center_rect,
    top_shelf_layout, work_extent_logical, Edge, EdgeCapabilities, Point, Rect, Size,
    TopOverlayLayout,
};
pub use hotkey::{parse_hotkey, HotkeySpec, Modifiers};

/// The edges the installed shelf backend can offer in settings. A window host can refine
/// these for the destination output before placing a window.
pub fn native_shelf_edges() -> EdgeCapabilities {
    #[cfg(target_os = "linux")]
    return linux::shelf_edges();
    #[cfg(not(target_os = "linux"))]
    if cfg!(any(windows, target_os = "macos")) {
        EdgeCapabilities::ALL
    } else {
        EdgeCapabilities::NONE
    }
}
pub use hover::{
    hover_activation_band, hover_activation_band_on, hover_approach_band, hover_approach_band_on,
    hover_exit_band, hover_exit_band_on, hover_keep_open_rect, hover_keep_open_rect_on,
    should_suppress_hover, top_overlay_hover_config, HoverBandConfig, DEFAULT_AUTO_CLOSE_DELAY,
};

#[cfg(windows)]
#[path = "windows/mod.rs"]
mod win;
#[cfg(windows)]
use win as imp;
#[cfg(windows)]
pub use win::{
    bump_display_epoch, client_area_animations, place_notch, place_notch_top_center,
    pick_folder, shelf_monitor, wait_for_compositor_frame, LayeredSurface,
};
#[cfg(windows)]
#[doc(hidden)]
pub use win::{open_video_in_process, source_app_icon_for_path};

#[cfg(not(windows))]
mod stub;
#[cfg(not(any(windows, target_os = "macos")))]
use stub as imp;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(any(target_os = "linux", test))]
mod linux_logic;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod grain;

/// Errors from the platform layer.
#[derive(Debug, Error)]
pub enum PlatformError {
    /// This OS has no implementation of the feature (e.g. the shelf on Linux/macOS for now).
    #[error("{0} is not supported on this platform")]
    Unsupported(&'static str),
    /// Planned for this OS but not written yet.
    #[error("{0} is not implemented yet")]
    NotImplemented(&'static str),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// An OS call failed (`code` is e.g. an HRESULT or `GetLastError()` value).
    #[error("{op} failed (os error {code:#x})")]
    Os { op: &'static str, code: i64 },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = PlatformError> = std::result::Result<T, E>;

/// The native handle of the shelf window (from Slint's winit accessor or any
/// `raw-window-handle` 0.6 provider). Not `Send`: use it on the UI thread.
#[derive(Clone, Copy, PartialEq)]
pub struct ShelfWindowHandle(RawWindowHandle);

impl ShelfWindowHandle {
    pub fn new(raw: RawWindowHandle) -> Self {
        Self(raw)
    }

    pub fn from_window<W: HasWindowHandle + ?Sized>(w: &W) -> Result<Self, HandleError> {
        Ok(Self(w.window_handle()?.as_raw()))
    }

    pub fn raw(&self) -> RawWindowHandle {
        self.0
    }

    /// The Win32 `HWND` as an integer, if this is a Win32 handle.
    pub fn hwnd(&self) -> Option<isize> {
        match self.0 {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        }
    }
}

impl fmt::Debug for ShelfWindowHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ShelfWindowHandle").field(&self.0).finish()
    }
}

/// OS-level backdrop material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backdrop {
    None,
    /// Acrylic (Windows 10 1803+/11); falls back to `Blur` or `None` where unavailable.
    #[default]
    Acrylic,
    /// Mica (Windows 11).
    Mica,
    /// Plain DWM blur-behind.
    Blur,
}

/// How [`apply_shelf_window_style`] styles the shelf window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyleOpts {
    /// Never take keyboard focus (`WS_EX_NOACTIVATE`).
    pub no_activate: bool,
    /// No taskbar / Alt-Tab entry (`WS_EX_TOOLWINDOW`).
    pub tool_window: bool,
    pub always_on_top: bool,
    pub backdrop: Backdrop,
    /// OS rounded corners (Windows 11 `DWMWA_WINDOW_CORNER_PREFERENCE`).
    pub rounded_corners: bool,
}

impl Default for StyleOpts {
    fn default() -> Self {
        Self {
            no_activate: true,
            tool_window: true,
            always_on_top: true,
            backdrop: Backdrop::Acrylic,
            rounded_corners: true,
        }
    }
}

/// Which monitor [`place_top_center`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorChoice {
    /// The primary monitor (hotkey).
    #[default]
    Primary,
    /// The monitor under the mouse cursor (drag mode).
    UnderCursor,
    /// The monitor containing this physical screen point.
    ContainingPoint(Point),
}

/// One monitor as the shelf sees it, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorMetrics {
    /// Full display bounds (`rcMonitor`).
    pub monitor: Rect,
    /// The work area without any taskbar or app bar, including an auto-hide taskbar
    /// (see [`effective_work_area`]). The shelf, its hover band and its drag strip stay inside.
    pub work: Rect,
    /// Effective DPI / 96.
    pub scale: f32,
}

impl MonitorMetrics {
    /// The work area in logical pixels as (length along `edge`, depth across it).
    pub fn work_extent_logical(&self, edge: Edge) -> (f32, f32) {
        work_extent_logical(self.work, self.scale, edge)
    }
}

/// An RGBA8 image (row-major, no padding).
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    /// Checks that `rgba.len() == width * height * 4`.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        let want = width as usize * height as usize * 4;
        if rgba.len() != want {
            return Err(PlatformError::InvalidArgument(format!(
                "image buffer is {} bytes, expected {want} for {width}x{height}",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

impl From<Thumbnail> for Image {
    fn from(image: Thumbnail) -> Self {
        Self {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        }
    }
}

impl TryFrom<Image> for Thumbnail {
    type Error = PlatformError;

    fn try_from(image: Image) -> Result<Self> {
        let Image { width, height, rgba } = image;
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        let invalid = || PlatformError::InvalidArgument("invalid thumbnail pixel buffer".into());
        if expected != Some(rgba.len()) {
            return Err(invalid());
        }
        Thumbnail::from_raw(width, height, rgba).ok_or_else(invalid)
    }
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

/// What a drag-out carries (SHELF_PLAN 2.2 table: files as a file list, everything else as text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragPayload {
    Files(Vec<PathBuf>),
    Text(String),
    /// Several items with both files and text: a file list plus the joined text, so the drop
    /// target takes whichever it understands.
    Mixed { files: Vec<PathBuf>, text: String },
    /// Opaque internal placeholder (e.g., concealed secret item IDs): carries only a private
    /// format with no plaintext or file paths so external apps reject the drop, while the Shelf's
    /// own drop target accepts internal category / Favorites / Quick Send drops and authenticates
    /// at drop time.
    Opaque(String),
}

/// Result of a drag-out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutcome {
    /// The native drag session is in progress and reports completion asynchronously.
    Started,
    Copied,
    Moved,
    Linked,
    /// Dropped nowhere or cancelled with Esc.
    Cancelled,
}

/// What is being dragged in. Built without reading large data eagerly: on enter/over it may only
/// list `formats` and file paths; text and URL are filled in at least on drop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncomingDrag {
    #[cfg(windows)]
    pub(crate) source: Option<imp::SourceProcess>,
    pub files: Vec<PathBuf>,
    pub text: Option<String>,
    pub url: Option<String>,
    /// A bitmap format (CF_DIB / PNG) is available. Pixels are read only on drop.
    pub has_image: bool,
    pub image: Option<Image>,
    /// Clipboard format names offered by the source, for diagnostics.
    pub formats: Vec<String>,
}

impl IncomingDrag {
    /// Resolve the best-effort source on the caller's worker thread.
    #[cfg(windows)]
    pub fn take_source_app(&mut self) -> Option<SourceApp> {
        self.source.take()?.resolve()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.text.is_none() && self.url.is_none() && self.image.is_none()
    }
}

/// Receives drag-in events for a window registered with [`register_drop_target`]. Positions are
/// window-relative physical pixels. Called on the UI thread.
pub trait DropSink: Send + Sync {
    fn on_enter(&self, p: IncomingDrag);
    fn on_over(&self, pos: Point);
    fn on_leave(&self);
    fn on_drop(&self, p: IncomingDrag, pos: Point);
    /// Whether to accept a payload at this position within the native window.
    fn accepts_drop_at(&self, _pos: Point) -> bool {
        true
    }
}

/// Keeps a drop target registered; revokes it on drop.
#[must_use = "the drop target is revoked when the guard is dropped"]
pub struct DropGuard {
    #[cfg(target_os = "linux")]
    _inner: linux::DropGuardInner,
    #[cfg(not(target_os = "linux"))]
    _inner: imp::DropGuardInner,
}

/// An OLE drop-target strip at a screen edge; destroyed on drop.
#[must_use = "the hot zone is destroyed when dropped"]
pub struct HotZone {
    _inner: imp::HotZoneInner,
}

#[cfg(windows)]
impl HotZone {
    /// Keep the strip behind the shelf's own drop target in the topmost band.
    pub fn set_below(&self, window: Option<&ShelfWindowHandle>) -> Result<()> {
        self._inner.set_below(window)
    }

    /// Check whether the active strip covers a screen point.
    pub fn contains(&self, point: Point) -> bool {
        self._inner.contains(point)
    }
}

/// Keeps a global hotkey registered; unregisters on drop.
#[must_use = "the hotkey is unregistered when the guard is dropped"]
pub struct HotkeyGuard {
    _inner: imp::HotkeyGuardInner,
}

/// Keeps the clipboard listener alive; stops it on drop.
#[must_use = "the clipboard watcher stops when the guard is dropped"]
pub struct ClipGuard {
    #[cfg(target_os = "linux")]
    _inner: linux::Watch,
    #[cfg(not(target_os = "linux"))]
    _inner: imp::ClipGuardInner,
}

/// Configuration for [`create_hover_zone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverZoneConfig {
    /// How long the pointer must rest in the top-center band before opening.
    pub open_delay: Duration,
    /// How long the pointer must stay outside the shelf bounds (+ margin) before auto-closing.
    pub close_delay: Duration,
    /// Logical-pixel geometry for activation, exit hysteresis, approach zone and close margin.
    pub band: HoverBandConfig,
}

impl Default for HoverZoneConfig {
    fn default() -> Self {
        Self {
            open_delay: Duration::from_millis(cloudwind_shelf_core::DEFAULT_HOVER_OPEN_DELAY_MS.into()),
            close_delay: DEFAULT_AUTO_CLOSE_DELAY,
            band: HoverBandConfig::default(),
        }
    }
}

/// Snapshot of the shelf window state queried by [`HoverZone`] on active ticks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoverWindowState {
    /// Whether the shelf window is currently visible (from any trigger).
    pub visible: bool,
    /// Whether the current open session was initiated by top-center hover (so auto-close applies).
    pub opened_by_hover: bool,
    /// Whether the user is engaged (search focused, popup/menu open, drag or send active).
    pub engaged: bool,
    /// Native window handle (Win32 `HWND` as `isize`), if created.
    pub hwnd: Option<isize>,
    /// Physical size of the visible notch, centered along and flush with the HWND's `edge`.
    pub notch_size: Option<Size>,
    /// The edge the shelf is mounted on (its hover band, keep-open bounds and notch anchor).
    pub edge: Edge,
}

/// Host callbacks for [`create_hover_zone`]. Methods are called from the hover watcher thread and
/// should return promptly without blocking.
pub trait HoverZoneHost: Send + Sync {
    fn window_state(&self) -> HoverWindowState;
    fn on_hover_open(&self, point: Point);
    fn on_hover_close(&self);
}

/// Watches the top-center screen edge for deliberate hover-to-open and tracks hover auto-close;
/// stops cleanly on drop.
#[must_use = "the hover zone stops when dropped"]
pub struct HoverZone {
    _inner: imp::HoverZoneInner,
}

impl HoverZone {
    /// Update the hover-open dwell delay live without restarting the watcher.
    pub fn set_open_delay(&self, delay: Duration) {
        self._inner.set_open_delay(delay);
    }
}

/// One clipboard change, as captured by [`watch_clipboard`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    /// Universal Clipboard supplied this copy.
    pub remote_clipboard: bool,
    /// Validated Grain dictation UUID from the same clipboard transaction as the text.
    pub grain_dictation_id: Option<String>,
    /// OS clipboard sequence number (monotonic per session).
    pub sequence: u32,
    pub text: Option<String>,
    pub html: Option<String>,
    pub rtf: Option<Vec<u8>>,
    pub files: Vec<PathBuf>,
    pub image: Option<Image>,
    /// The foreground app when the change happened.
    pub source: Option<SourceApp>,
    /// The producer asked not to be recorded (e.g. Windows
    /// `ExcludeClipboardContentFromMonitorProcessing` or `CanIncludeInClipboardHistory = 0`).
    /// Capture code must drop such snapshots; the content fields are left empty.
    pub excluded: bool,
}

/// Style the shelf window: no activation, tool window, topmost, OS backdrop, rounded corners.
pub fn apply_shelf_window_style(h: &ShelfWindowHandle, opts: StyleOpts) -> Result<()> {
    imp::apply_shelf_window_style(h, opts)
}

/// Move/resize the window to the top-center of the chosen monitor's work area (DPI-aware;
/// `size` is in logical pixels). See [`top_center_rect`].
pub fn place_top_center(h: &ShelfWindowHandle, size: Size, monitor: MonitorChoice) -> Result<()> {
    imp::place_top_center(h, size, monitor)
}

/// Start a native drag-out on the window's UI thread while the primary mouse button is held.
/// Windows runs a modal event loop until completion. macOS and Linux start an asynchronous session
/// (see their `drag_in_progress`).
/// Files are offered for copy.
pub fn start_drag(
    h: &ShelfWindowHandle,
    p: DragPayload,
    preview: Option<Image>,
) -> Result<DragOutcome> {
    #[cfg(target_os = "linux")]
    {
        let _ = preview; // a small neutral picture is drawn instead
        linux::start_drag(h, p)
    }
    #[cfg(not(target_os = "linux"))]
    imp::start_drag(h, p, preview)
}

/// Register the window as an OS drop target on its UI thread. On Windows this requires an STA
/// and exclusive ownership of the window's OLE drop registration. Drop the guard before the
/// window is destroyed.
pub fn register_drop_target(h: &ShelfWindowHandle, sink: Arc<dyn DropSink>) -> Result<DropGuard> {
    #[cfg(target_os = "linux")]
    return linux::register_drop_target(h, sink).map(|i| DropGuard { _inner: i });
    #[cfg(not(target_os = "linux"))]
    imp::register_drop_target(h, sink).map(|i| DropGuard { _inner: i })
}

/// Create the hot-zone strip on the UI thread; `on_drag_enter` fires when an OLE drag enters it.
pub fn create_hot_zone(
    edge: Edge,
    thickness_px: u32,
    on_drag_enter: Box<dyn Fn() + Send>,
) -> Result<HotZone> {
    imp::create_hot_zone(edge, thickness_px, on_drag_enter).map(|i| HotZone { _inner: i })
}

/// Start the top-center hover trigger and hover auto-close monitor. Safe to create from any thread.
pub fn create_hover_zone(
    config: HoverZoneConfig,
    host: Arc<dyn HoverZoneHost>,
) -> Result<HoverZone> {
    imp::create_hover_zone(config, host).map(|i| HoverZone { _inner: i })
}

/// Register a global hotkey such as `"Ctrl+Shift+V"` (see [`parse_hotkey`]).
pub fn register_global_hotkey(spec: &str, cb: Box<dyn Fn() + Send>) -> Result<HotkeyGuard> {
    let spec = parse_hotkey(spec)?;
    imp::register_global_hotkey(&spec, cb).map(|i| HotkeyGuard { _inner: i })
}

/// Thumbnail for a file, at most `max` pixels on the long side.
/// On Windows, use Explorer's thumbnail providers (including video posters), then try image
/// decoding. On Linux, decode images, then use the desktop's thumbnail cache and programs. On macOS,
/// use image decoding alone. A file without a picture is an error.
/// Call from a background thread, as both Shell extraction and decoding can block.
pub fn shell_thumbnail(path: &Path, max: u32) -> Result<Image> {
    if max == 0 {
        return Err(PlatformError::InvalidArgument(
            "thumbnail size must be > 0".into(),
        ));
    }
    #[cfg(target_os = "linux")]
    return linux::shell_thumbnail(path, max);
    #[cfg(not(target_os = "linux"))]
    imp::shell_thumbnail(path, max)
}

/// A video's frame size and duration, as Explorer's property system reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
}

/// Frame size and duration of a media file without decoding it (Windows property store:
/// `System.Video.FrameWidth` / `FrameHeight` and `System.Media.Duration`, the file's own header on
/// Linux). `None` when neither is known, and always on macOS. Call from a background thread.
pub fn media_info(path: &Path) -> Option<MediaInfo> {
    #[cfg(target_os = "linux")]
    return linux::media_info(path);
    #[cfg(not(target_os = "linux"))]
    imp::media_info(path)
}

/// Call `cb` on every clipboard change until the guard is dropped.
pub fn watch_clipboard(cb: Box<dyn Fn(ClipboardSnapshot) + Send>) -> Result<ClipGuard> {
    #[cfg(target_os = "linux")]
    return linux::watch_clipboard(cb).map(|_inner| ClipGuard { _inner });
    #[cfg(not(target_os = "linux"))]
    imp::watch_clipboard(cb).map(|i| ClipGuard { _inner: i })
}

/// The app that currently has the foreground window, for "source app" on clips.
pub fn foreground_app() -> Option<SourceApp> {
    imp::foreground_app()
}

/// Identity of the current desktop clipboard, for conditional peer writes.
pub fn clipboard_token() -> Option<u64> {
    #[cfg(target_os = "linux")]
    return linux::clipboard_token();
    #[cfg(any(windows, target_os = "macos"))]
    return imp::clipboard_token();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    None
}

/// Publish all peer clipboard representations if the clipboard still has the expected token.
pub fn write_peer_clipboard(
    expected: u64, text: Option<&str>, html: Option<&[u8]>, rtf: Option<&[u8]>,
    files: &[PathBuf], png: Option<&std::path::Path>,
) -> Result<bool> {
    #[cfg(target_os = "linux")]
    return linux::write_peer_clipboard(expected, text, html, rtf, files, png);
    #[cfg(any(windows, target_os = "macos"))]
    return imp::write_peer_clipboard(expected, text, html, rtf, files, png);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Ok(false)
}

/// Replace the clipboard with plain Unicode text.
pub fn set_clipboard_text(text: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::set_clipboard_mixed(Some(text), &[]);
    #[cfg(not(target_os = "linux"))]
    imp::set_clipboard_text(text)
}

/// Replace the clipboard with plain Unicode text plus optional HTML and/or RTF representations
/// in a single atomic clipboard write (with self-copy suppression).
pub fn write_rich_text(plain: &str, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::write_rich_text(plain, html, rtf);
    #[cfg(not(target_os = "linux"))]
    imp::write_rich_text(plain, html, rtf)
}

/// Replace the clipboard with a file list for copying.
pub fn set_clipboard_files(paths: &[PathBuf]) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::set_clipboard_mixed(None, paths);
    #[cfg(not(target_os = "linux"))]
    imp::set_clipboard_files(paths)
}

/// Replace the clipboard with text, a file list, or both in one write (several shelf items
/// copied at once). The target app picks the format it understands.
pub fn set_clipboard_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::set_clipboard_mixed(text, paths);
    #[cfg(not(target_os = "linux"))]
    imp::set_clipboard_mixed(text, paths)
}

/// Replace the clipboard with sensitive secret text, tagged with OS privacy exclusion markers
/// (`ExcludeClipboardContentFromMonitorProcessing` + `CanIncludeInClipboardHistory = 0` on
/// Windows, `org.nspasteboard.ConcealedType` + `TransientType` on macOS,
/// `x-kde-passwordManagerHint` + transient marker on Linux) so clipboard managers and Slipstream's
/// own watcher never re-capture it.
pub fn set_clipboard_secret_text(text: &str) -> Result<()> {
    set_clipboard_secret_mixed(Some(text), &[])
}

/// Copy protected text and/or files with the same privacy markers as secret text.
pub fn set_clipboard_secret_mixed(text: Option<&str>, paths: &[PathBuf]) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::set_clipboard_secret_mixed(text, paths);
    #[cfg(not(target_os = "linux"))]
    imp::set_clipboard_secret_mixed(text, paths)
}

/// Encrypt a secret payload at rest using the OS-backed keystore/DPAPI.
pub fn seal_secret(plaintext: &[u8]) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    return linux::seal_secret(plaintext);
    #[cfg(not(target_os = "linux"))]
    imp::seal_secret(plaintext)
}

/// Decrypt a secret payload sealed by [`seal_secret`].
pub fn unseal_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    return linux::unseal_secret(sealed);
    #[cfg(not(target_os = "linux"))]
    imp::unseal_secret(sealed)
}

/// Prompt for OS user verification (Windows Hello / CredUI on Windows, Touch ID / passcode on
/// macOS, polkit / confirmation fallback on Linux) before revealing or copying a concealed secret.
/// Always call from a worker thread so the UI never freezes.
pub fn authenticate_secret_access(reason: &str) -> Result<bool> {
    #[cfg(target_os = "linux")]
    return linux::authenticate_secret_access(reason);
    #[cfg(not(target_os = "linux"))]
    imp::authenticate_secret_access(reason)
}

/// OS-backed [`cloudwind_shelf_core::SecretSealer`] delegating to [`seal_secret`] / [`unseal_secret`].
#[derive(Debug, Default, Clone, Copy)]
pub struct OsSecretSealer;

impl cloudwind_shelf_core::SecretSealer for OsSecretSealer {
    fn seal(&self, plaintext: &[u8]) -> cloudwind_shelf_core::Result<Vec<u8>> {
        seal_secret(plaintext)
            .map_err(|err| cloudwind_shelf_core::ShelfError::Other(err.into()))
    }

    fn unseal(&self, sealed: &[u8]) -> cloudwind_shelf_core::Result<Vec<u8>> {
        unseal_secret(sealed)
            .map_err(|err| cloudwind_shelf_core::ShelfError::Other(err.into()))
    }
}

/// Construct the OS-backed [`cloudwind_shelf_core::SecretSealer`] for persistent storage.
pub fn secret_sealer() -> Arc<dyn cloudwind_shelf_core::SecretSealer> {
    Arc::new(OsSecretSealer)
}

/// The OS double-click interval (falls back to 250 ms where no OS query exists).
pub fn double_click_time() -> Duration {
    imp::double_click_time()
}

/// Whether the OS currently prefers a light app appearance (`AppsUseLightTheme` on Windows,
/// `NSApplication.effectiveAppearance` on macOS). Falls back to `false` (dark) when unavailable;
/// Linux reads the XDG Desktop Portal `org.freedesktop.appearance` / `color-scheme` setting in
/// the agent host via [`parse_portal_color_scheme`].
pub fn system_prefers_light() -> bool {
    imp::system_prefers_light()
}

/// Interpret the XDG Desktop Portal `org.freedesktop.appearance` `color-scheme` integer:
/// `1` = prefer dark (`Some(false)`), `2` = prefer light (`Some(true)`), `0` = no preference
/// (GNOME's default light style; `Some(true)`), anything else = `None`.
pub fn parse_portal_color_scheme(value: u32) -> Option<bool> {
    match value {
        1 => Some(false),
        0 | 2 => Some(true),
        _ => None,
    }
}

/// Event emitted by the temporary Paste Stack observer while a stack is actively armed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteWatchEvent {
    /// User released `Ctrl+V` (or `Cmd+V` on macOS) in the armed target app.
    PasteTriggered,
    /// User pressed `Esc` to disarm the Paste Stack.
    Cancelled,
    /// Foreground window/app changed away from the armed target.
    ForegroundChanged(String),
}

/// `target_id` for [`watch_paste_advance`] that watches every app (Paste Stack collect mode):
/// each `Ctrl+V` / `Cmd+V` anywhere reports [`PasteWatchEvent::PasteTriggered`], and neither
/// `Esc` nor a foreground switch is reported.
pub const PASTE_WATCH_ANY_APP: &str = "*";

/// RAII guard for a temporary Paste Stack observer. Dropping it tears down the OS hook and
/// stops its worker thread immediately (0 idle overhead when disarmed).
pub struct PasteWatchGuard {
    #[cfg(windows)]
    _inner: win::PasteWatchGuardInner,
    #[cfg(target_os = "macos")]
    _inner: macos::PasteWatchGuardInner,
    #[cfg(target_os = "linux")]
    _inner: linux::PasteWatchGuardInner,
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    _inner: stub::PasteWatchGuardInner,
}

/// Stable identifier of the current foreground window/app for Paste Stack app-switch detection.
pub fn current_foreground_target_id() -> Option<String> {
    #[cfg(windows)]
    {
        win::current_foreground_target_id()
    }
    #[cfg(target_os = "macos")]
    {
        macos::current_foreground_target_id()
    }
    #[cfg(target_os = "linux")]
    {
        linux::current_foreground_target_id()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        stub::current_foreground_target_id()
    }
}

/// Install a temporary, listen-only Paste Stack observer for `target_id`, or for every app with
/// [`PASTE_WATCH_ANY_APP`].
///
/// Never blocks or delays the user's paste. Dropping the returned [`PasteWatchGuard`]
/// immediately uninstalls the OS hook and stops its thread.
pub fn watch_paste_advance(
    target_id: String,
    on_event: Arc<dyn Fn(PasteWatchEvent) + Send + Sync>,
) -> Result<PasteWatchGuard> {
    #[cfg(windows)]
    let _inner = win::watch_paste_advance(target_id, on_event)?;
    #[cfg(target_os = "macos")]
    let _inner = macos::watch_paste_advance(target_id, on_event)?;
    #[cfg(target_os = "linux")]
    let _inner = linux::watch_paste_advance(target_id, on_event)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _inner = stub::watch_paste_advance(target_id, on_event)?;
    Ok(PasteWatchGuard { _inner })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroIsize;

    #[test]
    fn image_size_checked() {
        assert!(Image::new(2, 2, vec![0; 16]).is_ok());
        assert!(matches!(
            Image::new(2, 2, vec![0; 15]),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert_eq!(
            format!("{:?}", Image::new(1, 1, vec![0; 4]).unwrap()),
            "Image(1x1)"
        );
    }

    #[test]
    fn window_handle_hwnd() {
        let raw = RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(
            NonZeroIsize::new(42).unwrap(),
        ));
        let h = ShelfWindowHandle::new(raw);
        assert_eq!(h.hwnd(), Some(42));
        assert_eq!(h.raw(), raw);
    }

    #[test]
    fn defaults() {
        let s = StyleOpts::default();
        assert!(s.no_activate && s.tool_window && s.always_on_top && s.rounded_corners);
        assert_eq!(MonitorChoice::default(), MonitorChoice::Primary);
        assert!(IncomingDrag::default().is_empty());
        assert!(double_click_time() >= Duration::from_millis(50));
        assert_eq!(parse_portal_color_scheme(1), Some(false));
        assert_eq!(parse_portal_color_scheme(2), Some(true));
        assert_eq!(parse_portal_color_scheme(0), Some(true));
        assert_eq!(parse_portal_color_scheme(99), None);
    }

    #[test]
    fn unimplemented_calls_error_cleanly() {
        let raw = RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(
            NonZeroIsize::new(1).unwrap(),
        ));
        let h = ShelfWindowHandle::new(raw);
        assert!(apply_shelf_window_style(&h, StyleOpts::default()).is_err());
        assert!(register_global_hotkey("not a hotkey", Box::new(|| {})).is_err());
        assert!(matches!(
            shell_thumbnail(Path::new("x"), 0),
            Err(PlatformError::InvalidArgument(_))
        ));
    }
}
