//! Drives the preview panel in a [`ShelfWindow`]: what a click does, loading the content off
//! the UI thread, the frame timer for the motion, and freeing everything on close.
//!
//! Memory rules (docs/SHELF_PREVIEW.md):
//! - at most one decoded preview is installed; a switch releases the old raster before the new
//!   one is installed, and at most one decode runs at a time (newer requests replace queued ones);
//! - rasters are decoded at the panel's physical size, never at the source resolution;
//! - closing the panel, hiding the shelf or turning previews off frees the raster, the text and
//!   the extra canvas; no thread, timer or decoder stays alive while the panel is closed.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{Item, ItemId, Payload, RichFormats};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

use crate::{
    code_card::{detect_code_language, tokenize_code_wrapped},
    format::{file_extension_badge, file_family, format_size},
    preview::{
        classify, description_lines, edit_media_box, estimate_lines, format_duration,
        image_dimensions, link_compact_h, link_facts_with_previews, link_media_box, link_text_h,
        looks_like_code_or_markup,
        media_box, panel_size, prepare_preview_text, run_job, truncate_chars, BodySpec,
        ColorFormats, LoadJob, MediaFacts, PanelSize, PreviewKind, PreviewMotion, ShelfLayout,
        Step, COLOR_BODY_H, FILE_BODY_H, LINK_THUMB_H, MAX_EDIT_CHARS, MAX_PREVIEW_CHARS,
        MAX_PREVIEW_LINES, PANEL_PAD, QL_WIDTH_COMPACT, QL_WIDTH_MEDIA, QL_WIDTH_MEDIUM,
        QL_WIDTH_TEXT_SHORT, QL_WIDTH_WIDE, SVG_BODY_H, SVG_RENDER_H,
    },
    rich_card::parse_rich_preview_with_budget,
    video_view::{ScrubPhase, VideoView, FOLLOW_DEBOUNCE},
    CodeLine, CodeSpan, PreviewColorRow, PreviewData, RichLine, RichSpan, ShelfWindow,
};

/// How long the Copy checkmark feedback stays visible inside the preview pill.
const COPIED_FEEDBACK_DURATION: Duration = Duration::from_millis(1400);
/// Maximum syntax-highlighted lines rendered in the Quick Look code/SVG viewer.
const MAX_HIGHLIGHT_CODE_LINES: usize = 250;
/// Maximum formatted lines rendered in the Quick Look rich-text viewer.
const MAX_PREVIEW_RICH_LINES: usize = 48;

/// How long an authenticated secret stays revealed in memory before auto-hiding.
pub(crate) const SECRET_REVEAL_WINDOW: Duration = Duration::from_secs(60);

/// In-memory plaintext buffer that overwrites its UTF-8 bytes with zeros on drop.
struct ZeroizedText(String);

impl ZeroizedText {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for ZeroizedText {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8 and overwrite the heap buffer before freeing.
        unsafe {
            let bytes = self.0.as_bytes_mut();
            for byte in bytes.iter_mut() {
                std::ptr::write_volatile(byte, 0);
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        }
        self.0.clear();
    }
}

struct RevealedSecretEntry {
    text: ZeroizedText,
    /// Optional synthetic expiry used ONLY by deterministic unit tests (`reveal_secret_for_test`).
    /// In live operation, expiry and remaining duration come exclusively from the backend.
    test_expires_at: Option<Instant>,
}

fn format_hide_countdown(remaining: Duration) -> String {
    let secs = remaining.as_secs().max(1);
    format!("Hiding in {secs}s")
}

fn secret_remaining_fraction(remaining: Duration) -> f32 {
    (remaining.as_secs_f32() / SECRET_REVEAL_WINDOW.as_secs_f32()).clamp(0.0, 1.0)
}

/// Debounce window before re-decoding zoomed image rasters during live wheel-zooming.
const ZOOM_DEBOUNCE: Duration = Duration::from_millis(60);

/// A finished load, converted to Slint's pixel buffer on the worker (which is `Send`).
struct Loaded {
    generation: u64,
    zoom_seq: u64,
    buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    favicon_buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    svg_dark_canvas: bool,
    media: Option<MediaFacts>,
    markup: Option<String>,
    error: Option<String>,
}

fn raster_prefers_dark_canvas(px: &image::RgbaImage) -> bool {
    let mut lum_sum = 0.0f64;
    let mut alpha_sum = 0.0f64;
    for chunk in px.as_raw().chunks_exact(4).step_by(4) {
        let a = f64::from(chunk[3]) / 255.0;
        if a > 0.08 {
            let lum = (0.2126 * f64::from(chunk[0])
                + 0.7152 * f64::from(chunk[1])
                + 0.0722 * f64::from(chunk[2]))
                / 255.0;
            lum_sum += lum * a;
            alpha_sum += a;
        }
    }
    alpha_sum > 0.0 && (lum_sum / alpha_sum) > 0.72
}

fn finish_job(job: &LoadJob, zoom_seq: u64) -> Loaded {
    let result = run_job(job);
    let svg_dark_canvas = (job.kind == PreviewKind::Svg)
        && result.pixels.as_ref().is_some_and(raster_prefers_dark_canvas);
    let buffer = result.pixels.map(|px| {
        let (w, h) = (px.width(), px.height());
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(px.as_raw(), w, h);
        drop(px);
        buffer
    });
    let favicon_buffer = result.favicon_pixels.map(|px| {
        let (w, h) = (px.width(), px.height());
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(px.as_raw(), w, h);
        drop(px);
        buffer
    });
    Loaded {
        generation: result.generation,
        zoom_seq,
        buffer,
        favicon_buffer,
        svg_dark_canvas,
        media: result.media,
        markup: result.markup,
        error: result.error,
    }
}

/// One decode at a time; the newest waiting request replaces older ones.
#[derive(Default)]
struct Loader {
    in_flight: Option<Receiver<Loaded>>,
    queued: Option<(LoadJob, u64)>,
}

/// What the panel is showing (or heading to).
#[derive(Clone)]
struct Target {
    id: ItemId,
    spec: BodySpec,
    footer: bool,
}

struct Inner {
    shelf_hiding: bool,
    enabled: bool,
    link_previews_enabled: bool,
    is_light: bool,
    reduced_motion: bool,
    /// Load inline instead of on a worker (tests and screenshots).
    sync_loading: bool,
    motion: PreviewMotion,
    generation: u64,
    target: Option<Target>,
    /// The next content, waiting for the old one to fade out (and for its raster).
    pending: Option<PreviewData>,
    pending_ready: bool,
    /// What the window shows now.
    shown: PreviewData,
    loader: Loader,
    zoom_load: Option<LoadJob>,
    /// Monotonic token per in-place raster request (zoom/relayout/edit) so stale in-flight
    /// results cannot overwrite a newer state without bumping `PreviewData.revision`.
    zoom_seq: u64,
    last_zoom: f32,
    last_scale: f32,
    pending_zoom: Option<f32>,
    last_tick: Option<Instant>,
    last_click: Option<(ItemId, Instant)>,
    double_click: Duration,
    panel: PanelSize,
    reserve: f32,
    animating: bool,
    /// Fixed Unix seconds for deterministic screenshots/tests (`None` = live wall clock).
    fixed_now: Option<u64>,
    /// In-memory-only revealed secrets keyed by item ID (zeroized on expiry, Hide, delete, or shelf close).
    reveal_cache: HashMap<ItemId, RevealedSecretEntry>,
    /// Redacted metadata of the currently previewed concealed secret (never holds plaintext).
    target_secret_item: Option<Item>,
    /// Inline editor state inside the preview panel.
    editing: bool,
    edit_is_new: bool,
    edit_body_editable: bool,
    /// The body the editor opened with (zeroized on drop: it may be a decrypted secret).
    edit_original_body: Option<ZeroizedText>,
    /// The editor holds a decrypted secret value (saving re-seals it).
    edit_secret: bool,
    return_to_view_on_exit: bool,
}

/// The preview controller attached to one shelf window.
pub(crate) struct PreviewView {
    window: slint::Weak<ShelfWindow>,
    inner: RefCell<Inner>,
    timer: Timer,
    /// One-shot timer firing at the earliest active 60s secret reveal deadline (zero threads).
    reveal_expiry_timer: Timer,
    /// 1s UI-thread countdown ticker active ONLY while a revealed secret is visibly displayed.
    reveal_tick_timer: Timer,
    /// One-shot timer clearing the brief Copy / Color-row Copied checkmark feedback.
    copy_feedback_timer: Timer,
    /// One-shot debounce timer for live scroll-zoom image re-decodes.
    zoom_timer: Timer,
    compositor_backed: Cell<Option<bool>>,
    canvas_hook: RefCell<Option<Rc<dyn Fn()>>>,
    /// Decides whether the header offers "Show in folder" (see `ShelfApi::can_reveal`).
    reveal_filter: RefCell<Option<Rc<dyn Fn(&Item) -> bool>>>,
    /// Authoritative backend protection state (`Locked` vs `Unlocked { remaining }`).
    secret_state_loader: RefCell<Option<Rc<dyn Fn(&Item) -> cloudwind_shelf_core::ProtectionState>>>,
    /// Unseals an already-unlocked secret from the backend without prompting or resetting its timer.
    secret_unseal_loader: RefCell<Option<Rc<dyn Fn(&ItemId) -> Option<String>>>>,
    /// Lazily loads stored HTML/RTF rich formats only when previewing a rich-text item.
    rich_loader: RefCell<Option<Rc<dyn Fn(&ItemId) -> Option<RichFormats>>>>,
    /// Inline playback for video previews (src/video_view.rs).
    video: Rc<VideoView>,
    this: Weak<PreviewView>,
}

impl PreviewView {
    pub(crate) fn new(window: &ShelfWindow, sync_loading: bool) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            video: VideoView::new(window),
            window: window.as_weak(),
            inner: RefCell::new(Inner {
                shelf_hiding: false,
                enabled: true,
                link_previews_enabled: true,
                is_light: false,
                reduced_motion: false,
                sync_loading,
                motion: PreviewMotion::default(),
                generation: 0,
                target: None,
                pending: None,
                pending_ready: false,
                shown: PreviewData::default(),
                loader: Loader::default(),
                zoom_load: None,
                zoom_seq: 0,
                last_zoom: 1.0,
                last_scale: 1.0,
                pending_zoom: None,
                last_tick: None,
                last_click: None,
                double_click: cloudwind_platform::double_click_time(),
                panel: PanelSize {
                    width: 0.0,
                    height: 0.0,
                },
                reserve: 0.0,
                animating: false,
                fixed_now: None,
                reveal_cache: HashMap::new(),
                target_secret_item: None,
                editing: false,
                edit_is_new: false,
                edit_body_editable: false,
                edit_original_body: None,
                edit_secret: false,
                return_to_view_on_exit: false,
            }),
            timer: Timer::default(),
            reveal_expiry_timer: Timer::default(),
            reveal_tick_timer: Timer::default(),
            copy_feedback_timer: Timer::default(),
            zoom_timer: Timer::default(),
            compositor_backed: Cell::new(None),
            canvas_hook: RefCell::new(None),
            reveal_filter: RefCell::new(None),
            secret_state_loader: RefCell::new(None),
            secret_unseal_loader: RefCell::new(None),
            rich_loader: RefCell::new(None),
            this: this.clone(),
        })
    }

    /// Lazily load stored rich HTML/RTF formats when opening a Rich Text preview.
    pub(crate) fn set_rich_loader(&self, loader: Rc<dyn Fn(&ItemId) -> Option<RichFormats>>) {
        self.rich_loader.replace(Some(loader));
    }

    /// Briefly show the Figma Copied checkmark inside the header Copy button.
    pub(crate) fn flash_copied(&self) {
        self.set_copy_feedback(true, -1);
    }

    /// Briefly show the Figma Copied checkmark on a specific Color format row button.
    pub(crate) fn flash_copied_color(&self, row_index: i32) {
        self.set_copy_feedback(false, row_index);
    }

    fn set_copy_feedback(&self, header_copied: bool, color_row: i32) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        {
            let mut inner = self.inner.borrow_mut();
            if !inner.shown.active {
                return;
            }
            inner.shown.copied_feedback = header_copied;
            inner.shown.copied_color_row = color_row;
            window.set_preview(inner.shown.clone());
        }
        let this = self.this.clone();
        self.copy_feedback_timer.start(
            TimerMode::SingleShot,
            COPIED_FEEDBACK_DURATION,
            move || {
                if let Some(view) = this.upgrade() {
                    if let Some(w) = view.window.upgrade() {
                        let mut inner = view.inner.borrow_mut();
                        if inner.shown.copied_feedback || inner.shown.copied_color_row >= 0 {
                            inner.shown.copied_feedback = false;
                            inner.shown.copied_color_row = -1;
                            w.set_preview(inner.shown.clone());
                        }
                    }
                }
            },
        );
    }

    pub(crate) fn set_fixed_now(&self, now: Option<u64>) {
        self.inner.borrow_mut().fixed_now = now;
    }

    /// Run `hook` whenever the canvas the window needs changes (the host resizes the window).
    pub(crate) fn on_canvas_changed(&self, hook: Rc<dyn Fn()>) {
        self.canvas_hook.replace(Some(hook));
    }

    /// Ask `filter` whether a file preview offers "Show in folder".
    pub(crate) fn set_reveal_filter(&self, filter: Rc<dyn Fn(&Item) -> bool>) {
        self.reveal_filter.replace(Some(filter));
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        let was = std::mem::replace(&mut self.inner.borrow_mut().enabled, enabled);
        if was && !enabled {
            self.close_now();
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.inner.borrow().enabled
    }

    pub(crate) fn set_reduced_motion(&self, reduced: bool) {
        self.inner.borrow_mut().reduced_motion = reduced;
    }

    pub(crate) fn set_light_theme(&self, is_light: bool) {
        self.inner.borrow_mut().is_light = is_light;
    }

    pub(crate) fn set_link_previews_enabled(&self, enabled: bool) {
        self.inner.borrow_mut().link_previews_enabled = enabled;
    }

    pub(crate) fn set_double_click_interval(&self, interval: Duration) {
        self.inner.borrow_mut().double_click = interval;
    }

    pub(crate) fn is_open(&self) -> bool {
        self.inner.borrow().motion.is_open()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.inner.borrow().motion.is_closed()
    }

    pub(crate) fn is_editing(&self) -> bool {
        let inner = self.inner.borrow();
        inner.motion.is_open() && inner.editing
    }

    pub(crate) fn edit_is_new(&self) -> bool {
        self.inner.borrow().edit_is_new
    }


    /// Whether `body` differs from what the editor opened with (no plaintext copy is handed out).
    pub(crate) fn edit_body_changed(&self, body: &str) -> bool {
        let inner = self.inner.borrow();
        inner.edit_body_editable
            && inner.edit_original_body.as_ref().map(ZeroizedText::as_str) != Some(body)
    }

    /// Whether the open editor holds a decrypted secret value.
    pub(crate) fn edit_is_secret(&self) -> bool {
        let inner = self.inner.borrow();
        inner.editing && inner.edit_secret
    }

    pub(crate) fn return_to_view_on_exit(&self) -> bool {
        self.inner.borrow().return_to_view_on_exit
    }

    pub(crate) fn target_id(&self) -> Option<ItemId> {
        let inner = self.inner.borrow();
        inner
            .motion
            .is_open()
            .then(|| inner.target.as_ref().map(|t| t.id.clone()))
            .flatten()
    }

    /// Bytes of decoded raster the preview holds (installed plus waiting).
    pub(crate) fn held_bytes(&self) -> usize {
        let inner = self.inner.borrow();
        let bytes = |data: &PreviewData| {
            let main = if data.has_image {
                let size = data.image.size();
                size.width as usize * size.height as usize * 4
            } else {
                0
            };
            let fav = if data.has_link_favicon {
                let size = data.link_favicon.size();
                size.width as usize * size.height as usize * 4
            } else {
                0
            };
            main + fav
        };
        bytes(&inner.shown) + inner.pending.as_ref().map_or(0, bytes) + self.video.held_bytes()
    }

    /// The preview shows a video (Space plays and pauses it instead of closing the panel).
    #[allow(dead_code)]
    pub(crate) fn video_active(&self) -> bool {
        self.is_open() && self.video.is_active()
    }

    pub(crate) fn video_toggle(&self) {
        self.video.toggle();
    }

    pub(crate) fn video_tick(&self) {
        self.video.tick();
    }

    pub(crate) fn video_toggle_mute(&self) {
        self.video.toggle_mute();
    }

    /// The seek bar: `phase` 0 = press, 1 = drag, 2 = release.
    pub(crate) fn video_scrub(&self, fraction: f32, phase: i32) {
        let phase = match phase {
            0 => ScrubPhase::Begin,
            1 => ScrubPhase::Move,
            _ => ScrubPhase::End,
        };
        self.video.scrub(fraction, phase);
    }

    /// The extra canvas depth the panel needs right now (logical px).
    pub(crate) fn reserve(&self) -> f32 {
        self.inner.borrow().reserve
    }

    /// A card's eye icon was clicked: show its preview, switch to it, or (clicking the previewed card
    /// again) close. Cards without a preview close an open panel. A rapid second click on the
    /// same card is ignored so an accidental double-click does not immediately close the preview
    /// (double-clicking a card no longer opens external apps or copies).
    #[allow(dead_code)]
    pub(crate) fn click(&self, item: &Item) {
        self.click_with_rich(item, (false, false));
    }

    pub(crate) fn click_with_rich(&self, item: &Item, rich_kinds: (bool, bool)) {
        let now = Instant::now();
        let (enabled, second_click, same) = {
            let mut inner = self.inner.borrow_mut();
            let second = inner
                .last_click
                .as_ref()
                .is_some_and(|(id, at)| *id == item.id && now.duration_since(*at) < inner.double_click);
            inner.last_click = Some((item.id.clone(), now));
            let same = inner.motion.is_open()
                && !inner.editing
                && inner.target.as_ref().is_some_and(|t| t.id == item.id);
            (inner.enabled, second, same)
        };
        if !enabled || second_click {
            return;
        }
        if same || classify(item).is_none() {
            self.close();
        } else {
            self.show_with_rich(item, rich_kinds);
        }
    }

    /// Store an authenticated secret's transient plaintext for display and sync its countdown
    /// directly from the backend's authoritative unlock state.
    pub(crate) fn store_revealed_secret(&self, item: &Item, plaintext: String, now: Instant) {
        self.store_revealed_secret_inner(item, plaintext, None, now);
    }

    /// Deterministic test hook: store a revealed secret with an explicit synthetic expiry instant.
    pub(crate) fn store_revealed_secret_for_test(
        &self,
        item: &Item,
        plaintext: String,
        now: Instant,
    ) {
        self.store_revealed_secret_inner(
            item,
            plaintext,
            Some(now + SECRET_REVEAL_WINDOW),
            now,
        );
    }

    fn store_revealed_secret_inner(
        &self,
        item: &Item,
        plaintext: String,
        test_expires_at: Option<Instant>,
        now: Instant,
    ) {
        if !self.inner.borrow().enabled {
            return;
        }
        let open_on_item = {
            let mut inner = self.inner.borrow_mut();
            inner.reveal_cache.insert(
                item.id.clone(),
                RevealedSecretEntry {
                    text: ZeroizedText(plaintext),
                    test_expires_at,
                },
            );
            inner.motion.is_open()
                && inner.target.as_ref().is_some_and(|t| t.id == item.id)
        };
        self.arm_reveal_expiry_timer(now);
        if open_on_item {
            self.show_inner_at(item, (false, false), None, true, now);
        }
    }

    /// Wire the backend's authoritative protection state query and non-prompting unseal hook.
    pub(crate) fn set_secret_state_hooks(
        &self,
        state_loader: Rc<dyn Fn(&Item) -> cloudwind_shelf_core::ProtectionState>,
        unseal_loader: Rc<dyn Fn(&ItemId) -> Option<String>>,
    ) {
        *self.secret_state_loader.borrow_mut() = Some(state_loader);
        *self.secret_unseal_loader.borrow_mut() = Some(unseal_loader);
    }

    /// Query remaining unlock time for `item` from the backend (or synthetic test expiry).
    /// Returns `Some(remaining)` while unlocked, or `None` when locked/expired.
    fn backend_remaining_for(&self, item: &Item, now: Instant) -> Option<Option<Duration>> {
        if let Some(test_exp) = self
            .inner
            .borrow()
            .reveal_cache
            .get(&item.id)
            .and_then(|e| e.test_expires_at)
        {
            return test_exp
                .checked_duration_since(now)
                .filter(|d| !d.is_zero())
                .map(Some);
        }
        let loader = self.secret_state_loader.borrow().clone()?;
        match loader(item) {
            cloudwind_shelf_core::ProtectionState::Unlocked { remaining } => Some(remaining),
            _ => None,
        }
    }

    /// Mark whether OS auth is currently verifying a reveal request for `id`.
    pub(crate) fn set_secret_verifying(&self, id: &ItemId, verifying: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let mut inner = self.inner.borrow_mut();
        if inner.shown.id.as_str() == id.as_str() && inner.shown.kind.as_str() == "secret" {
            inner.shown.secret_verifying = verifying;
            window.set_preview(inner.shown.clone());
        }
        if let Some(pending) = inner.pending.as_mut() {
            if pending.id.as_str() == id.as_str() && pending.kind.as_str() == "secret" {
                pending.secret_verifying = verifying;
            }
        }
    }

    /// Manually hide a revealed secret early (zeroizing it immediately) and return its open
    /// preview to the locked state.
    pub(crate) fn hide_revealed_secret(&self, id: &ItemId) {
        let item_to_reshow = {
            let mut inner = self.inner.borrow_mut();
            inner.reveal_cache.remove(id);
            let same = inner.motion.is_open()
                && inner.target.as_ref().is_some_and(|t| t.id == *id);
            if same {
                inner.target_secret_item.clone()
            } else {
                None
            }
        };
        self.arm_reveal_expiry_timer(Instant::now());
        if let Some(item) = item_to_reshow {
            self.show(&item);
        } else {
            self.sync_reveal_tick_timer();
        }
    }

    /// Remove and zeroize a single secret from the reveal cache (e.g. when deleted).
    pub(crate) fn forget_secret(&self, id: &ItemId) {
        self.inner.borrow_mut().reveal_cache.remove(id);
        self.arm_reveal_expiry_timer(Instant::now());
        self.sync_reveal_tick_timer();
    }

    /// Whether `id` currently has an active (unexpired) reveal entry at `now`.
    pub(crate) fn is_secret_revealed_at(&self, id: &ItemId, now: Instant) -> bool {
        let test_exp = {
            let inner = self.inner.borrow();
            let Some(entry) = inner.reveal_cache.get(id) else {
                return false;
            };
            entry.test_expires_at
        };
        if let Some(exp) = test_exp {
            return exp > now;
        }
        let target_item = self.inner.borrow().target_secret_item.clone();
        if let Some(item) = target_item.filter(|it| it.id == *id) {
            return self.backend_remaining_for(&item, now).is_some();
        }
        // Fallback: synthesize a minimal concealed check item if not currently targeted.
        let loader = self.secret_state_loader.borrow().clone();
        if let Some(loader) = loader {
            let mut probe = Item {
                id: id.clone(),
                lane: cloudwind_shelf_core::Lane::Clipboard,
                kind: cloudwind_shelf_core::Kind::Text,
                payload: Payload::Text(String::new()),
                created_at: 0,
                last_used_at: None,
                expires_at: None,
                favorite: false,
                category: None,
                categories: Vec::new(),
                origin: cloudwind_shelf_core::Origin::pc(None),
                thumb: None,
                link_meta: None,
                has_rich: false,
                custom_title: None,
                secret_kind: None,
                secret_concealed: true,
                hidden_from_history: false,
            };
            probe.secret_concealed = true;
            return loader(&probe).is_unlocked();
        }
        true
    }

    /// Advance secret reveal expiry and countdown text to `now` (called by timers and tests).
    pub(crate) fn advance_secret_reveal_at(&self, now: Instant) {
        let Some(window) = self.window.upgrade() else {
            self.reveal_expiry_timer.stop();
            self.reveal_tick_timer.stop();
            return;
        };
        let target_secret = self.inner.borrow().target_secret_item.clone();
        let target_state = target_secret
            .as_ref()
            .and_then(|item| self.backend_remaining_for(item, now));
        let expired_open_item = {
            let mut inner = self.inner.borrow_mut();
            let had_target_revealed = inner.target.as_ref().is_some_and(|t| {
                inner.shown.kind.as_str() == "secret"
                    && inner.shown.secret_revealed
                    && inner.shown.id.as_str() == t.id.as_str()
            });
            inner
                .reveal_cache
                .retain(|_, entry| entry.test_expires_at.is_none_or(|exp| exp > now));
            if let Some(item) = &target_secret {
                if target_state.is_none() {
                    inner.reveal_cache.remove(&item.id);
                }
            }
            if had_target_revealed {
                if let Some(rem_opt) = target_state {
                    if let Some(remaining) = rem_opt {
                        inner.shown.secret_countdown = format_hide_countdown(remaining).into();
                        inner.shown.secret_remaining_frac = secret_remaining_fraction(remaining);
                    } else {
                        inner.shown.secret_countdown = Default::default();
                        inner.shown.secret_remaining_frac = 1.0;
                    }
                    window.set_preview(inner.shown.clone());
                    None
                } else {
                    inner.shown.body_text = Default::default();
                    inner.shown.secret_revealed = false;
                    inner.shown.secret_countdown = Default::default();
                    inner.shown.secret_remaining_frac = 0.0;
                    window.set_preview(inner.shown.clone());
                    inner.target_secret_item.clone()
                }
            } else {
                None
            }
        };
        self.arm_reveal_expiry_timer(now);
        if let Some(item) = expired_open_item {
            self.show_inner_at(&item, (false, false), None, true, now);
        } else {
            self.sync_reveal_tick_timer();
        }
    }

    /// Clear and zeroize all in-memory revealed secrets (called when the shelf hides).
    pub(crate) fn clear_revealed_secrets(&self) {
        self.reveal_expiry_timer.stop();
        self.reveal_tick_timer.stop();
        let mut inner = self.inner.borrow_mut();
        inner.reveal_cache.clear();
        inner.target_secret_item = None;
        if inner.shown.kind.as_str() == "secret" {
            inner.shown.body_text = Default::default();
            inner.shown.secret_revealed = false;
            inner.shown.secret_countdown = Default::default();
            if let Some(window) = self.window.upgrade() {
                window.set_preview(inner.shown.clone());
            }
        }
        if let Some(pending) = inner.pending.as_mut() {
            if pending.kind.as_str() == "secret" {
                pending.body_text = Default::default();
                pending.secret_revealed = false;
                pending.secret_countdown = Default::default();
            }
        }
    }

    /// Arm the single-shot expiry timer for the active secret's backend unlock deadline.
    fn arm_reveal_expiry_timer(&self, now: Instant) {
        let target_wait = self
            .inner
            .borrow()
            .target_secret_item
            .clone()
            .and_then(|item| self.backend_remaining_for(&item, now))
            .flatten();
        let test_wait = self
            .inner
            .borrow()
            .reveal_cache
            .values()
            .filter_map(|entry| entry.test_expires_at)
            .min()
            .map(|deadline| deadline.saturating_duration_since(now));
        let wait = match (target_wait, test_wait) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match wait {
            Some(wait) => {
                let this = self.this.clone();
                self.reveal_expiry_timer
                    .start(TimerMode::SingleShot, wait, move || {
                        if let Some(view) = this.upgrade() {
                            view.advance_secret_reveal_at(Instant::now());
                        }
                    });
            }
            None => self.reveal_expiry_timer.stop(),
        }
    }

    /// Run the 1s countdown ticker ONLY while a revealed secret is visibly open in the preview.
    fn sync_reveal_tick_timer(&self) {
        let should_tick = {
            let inner = self.inner.borrow();
            !inner.shelf_hiding
                && inner.motion.is_open()
                && inner.target.as_ref().is_some_and(|t| {
                    inner.reveal_cache.contains_key(&t.id)
                })
                && (inner.shown.secret_revealed
                    || inner.pending.as_ref().is_some_and(|p| p.secret_revealed))
        };
        if !should_tick {
            self.reveal_tick_timer.stop();
            return;
        }
        if self.reveal_tick_timer.running() {
            return;
        }
        let this = self.this.clone();
        self.reveal_tick_timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(view) = this.upgrade() {
                    view.advance_secret_reveal_at(Instant::now());
                }
            });
    }

    /// Space: toggle the preview of the focused card.
    #[allow(dead_code)]
    pub(crate) fn toggle(&self, item: Option<&Item>) {
        self.toggle_with_rich(item.map(|it| (it, (false, false))));
    }

    pub(crate) fn toggle_with_rich(&self, item: Option<(&Item, (bool, bool))>) {
        if !self.enabled() {
            return;
        }
        if self.is_open() {
            self.close();
        } else if let Some((item, rich_kinds)) = item.filter(|(it, _)| classify(it).is_some()) {
            self.show_with_rich(item, rich_kinds);
        }
    }

    /// Keyboard focus moved while the panel is open: follow it.
    #[allow(dead_code)]
    pub(crate) fn follow(&self, item: Option<&Item>) {
        self.follow_with_rich(item.map(|it| (it, (false, false))));
    }

    pub(crate) fn follow_with_rich(&self, item: Option<(&Item, (bool, bool))>) {
        if !self.is_open() || self.is_editing() {
            return;
        }
        match item {
            Some((item, rich_kinds)) if classify(item).is_some() => {
                if self.target_id().as_ref() != Some(&item.id) {
                    self.show_inner(item, rich_kinds, Some(FOLLOW_DEBOUNCE), true);
                }
            }
            _ => self.close(),
        }
    }

    /// The shelf's items changed: close if the previewed item is gone (deleted, filtered out).
    pub(crate) fn retain_with(&self, contains: impl FnOnce(&ItemId) -> bool) {
        {
            let inner = self.inner.borrow();
            if inner.editing && inner.edit_is_new {
                return;
            }
        }
        if let Some(id) = self.target_id() {
            if !contains(&id) {
                self.close();
            }
        }
    }

    /// Show `item` (open, or switch with a cross-fade). A video starts its player at once.
    #[allow(dead_code)]
    pub(crate) fn show(&self, item: &Item) {
        self.show_with_rich(item, (false, false));
    }

    pub(crate) fn show_with_rich(&self, item: &Item, rich_kinds: (bool, bool)) {
        self.show_inner(item, rich_kinds, None, true);
    }

    /// Open the preview panel in New Clip edit mode (empty title + body).
    pub(crate) fn open_new_clip(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        self.video.stop();
        let layout = read_layout(&window);
        let spec = BodySpec::Editor {
            is_new: true,
            body_editable: true,
            preferred_w: QL_WIDTH_MEDIA,
            media_dims: None,
            base_body_h: 0.0,
        };
        let size = panel_size(&layout, spec, false);
        window.set_preview_edit_title(Default::default());
        window.set_preview_edit_body(Default::default());
        window.set_preview_edit_initial_title(Default::default());
        window.set_preview_edit_initial_body(Default::default());
        window.set_preview_edit_confirm_discard(false);
        self.zoom_timer.stop();
        {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding {
                return;
            }
            inner.generation += 1;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            inner.last_zoom = 1.0;
            inner.pending_zoom = None;
            let generation = inner.generation;
            let data = PreviewData {
                active: true,
                id: Default::default(),
                revision: generation as i32,
                kind: PreviewKind::Text.as_str().into(),
                type_label: PreviewKind::Text.label().into(),
                editing: true,
                edit_is_new: true,
                edit_body_editable: true,
                ..PreviewData::default()
            };
            inner.editing = true;
            inner.edit_is_new = true;
            inner.edit_body_editable = true;
            inner.edit_original_body = None;
            inner.edit_secret = false;
            inner.return_to_view_on_exit = false;
            inner.target = None;
            inner.zoom_load = None;
            inner.loader.queued = None;
            inner.panel = size;
            inner.reserve = inner.reserve.max(layout.reserve_for(size));
            if inner.motion.is_open() {
                inner.pending = None;
                inner.pending_ready = false;
                inner.shown = data;
                window.set_preview(inner.shown.clone());
                inner.motion.resize(size.height);
            } else {
                inner.pending = Some(data);
                inner.pending_ready = true;
                inner.motion.request(size.height);
                inner.motion.content_ready();
                let step = inner.motion.advance(0.0);
                Self::handle_step(&mut inner, &window, step);
            }
            inner.animating = !inner.reduced_motion;
        }
        self.after_change(&window);
        window.invoke_focus_preview_editor(false);
    }

    /// Open the preview panel in edit / rename mode for `item` (works for every item type,
    /// including non-previewable files and even when passive previews are disabled).
    pub(crate) fn open_edit(
        &self,
        item: &Item,
        rich_kinds: (bool, bool),
        focus_title: bool,
        return_to_view: bool,
    ) {
        self.open_edit_with(item, rich_kinds, focus_title, return_to_view, None);
    }

    /// Open the editor on a concealed item with its decrypted value (after OS auth or inside
    /// the 60 s window). The value lives only in the editor and a zeroized copy for change
    /// detection; leaving the editor clears both.
    pub(crate) fn open_edit_secret(&self, item: &Item, value: String) {
        self.open_edit_with(item, (false, false), false, true, Some(ZeroizedText(value)));
    }

    fn open_edit_with(
        &self,
        item: &Item,
        rich_kinds: (bool, bool),
        focus_title: bool,
        return_to_view: bool,
        mut secret_value: Option<ZeroizedText>,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        self.video.stop();
        let layout = read_layout(&window);
        let scale = window.window().scale_factor();
        let kind = classify(item).unwrap_or(PreviewKind::File);
        let initial_title = item.custom_title.clone().unwrap_or_default();
        let edit_secret = item.secret_concealed && secret_value.is_some();
        // Concealed secrets edit their value only once decrypted (`open_edit_secret`); protected
        // files rename only.
        let (edit_body_editable, initial_body, edit_body_notice, is_code) = if item.secret_concealed {
            match secret_value.as_mut() {
                Some(value) => (
                    true,
                    std::mem::take(&mut value.0),
                    "Saving encrypts the new value again on this device.".to_owned(),
                    false,
                ),
                None => (
                    false,
                    String::new(),
                    "The protected contents stay sealed. Only the title changes.".to_owned(),
                    false,
                ),
            }
        } else {
            match &item.payload {
                Payload::Text(t) => {
                    let chars = t.chars().count();
                    if chars <= MAX_EDIT_CHARS {
                        (true, t.clone(), String::new(), looks_like_code_or_markup(t))
                    } else {
                        (
                            false,
                            String::new(),
                            format!(
                                "This clip is too large to edit inline ({} characters). You can still edit its title.",
                                thousands(chars)
                            ),
                            false,
                        )
                    }
                }
                Payload::Url(u) => (true, u.clone(), String::new(), false),
                Payload::File { .. } | Payload::PendingFile { .. } | Payload::Hex(_) => {
                    (false, String::new(), String::new(), false)
                }
            }
        };

        let (existing_image, existing_svg_dark, existing_link_favicon) = {
            let inner = self.inner.borrow();
            if inner.shown.id.as_str() == item.id.as_str() {
                (
                    inner.shown.has_image.then(|| inner.shown.image.clone()),
                    inner.shown.svg_dark_canvas,
                    inner
                        .shown
                        .has_link_favicon
                        .then(|| inner.shown.link_favicon.clone()),
                )
            } else {
                (None, false, None)
            }
        };

        let mut data = PreviewData {
            active: true,
            id: item.id.as_str().into(),
            kind: kind.as_str().into(),
            type_label: kind.label().into(),
            is_code,
            has_rich: item.has_rich,
            rich_label: format_rich_label(item.has_rich, rich_kinds).into(),
            copied_color_row: -1,
            svg_dark_canvas: existing_svg_dark,
            editing: true,
            edit_is_new: false,
            edit_body_editable,
            edit_body_notice: edit_body_notice.into(),
            ..PreviewData::default()
        };

        let mut media_dims: Option<(u32, u32)> = None;
        let mut job: Option<LoadJob> = None;
        let mut preferred_w = QL_WIDTH_WIDE;
        let mut base_body_h = 0.0f32;

        match kind {
            PreviewKind::Image | PreviewKind::Video | PreviewKind::Svg => {
                preferred_w = if kind == PreviewKind::Svg {
                    QL_WIDTH_COMPACT
                } else {
                    QL_WIDTH_MEDIA
                };
                if let Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. } =
                    &item.payload
                {
                    data.title = name.as_str().into();
                    data.size_text = format_size(*size).into();
                } else if let Payload::Text(t) = &item.payload {
                    data.size_text = format_size(t.len() as u64).into();
                }
                let path = file_path(item);
                if kind == PreviewKind::Image {
                    media_dims = path.as_deref().and_then(image_dimensions);
                    if let Some((w, h)) = media_dims {
                        data.dims_text = format!("{w} × {h}").into();
                    }
                }
                if kind == PreviewKind::Svg {
                    base_body_h = SVG_BODY_H;
                }
                let edit_spec = BodySpec::Editor {
                    is_new: false,
                    body_editable: edit_body_editable,
                    preferred_w,
                    media_dims,
                    base_body_h,
                };
                let edit_size = panel_size(&layout, edit_spec, false);
                let (box_w, box_h) = edit_media_box(edit_size, scale);
                let reuse_image = existing_image.filter(|img| {
                    if kind != PreviewKind::Image {
                        return true;
                    }
                    let s = img.size();
                    s.width <= box_w + 2 && s.height <= box_h + 2
                });
                if let Some(img) = reuse_image {
                    data.image = img;
                    data.has_image = true;
                } else if path.is_some() && !edit_body_editable {
                    data.loading = true;
                    job = Some(LoadJob {
                        generation: 0,
                        kind,
                        path,
                        svg_text: None,
                        favicon: None,
                        box_w,
                        box_h,
                        src_dims: media_dims,
                    });
                }
            }
            PreviewKind::Color => {
                preferred_w = QL_WIDTH_COMPACT;
                base_body_h = COLOR_BODY_H;
                if let Payload::Hex(h) = &item.payload {
                    if let Some(c) = ColorFormats::from_hex(h) {
                        let (r, g, b) = c.rgb;
                        data.swatch = slint::Color::from_argb_u8(c.alpha, r, g, b);
                        data.swatch_dark_text = c.prefers_dark_text();
                        data.color_rows = build_color_rows(&c);
                    }
                }
            }
            PreviewKind::File => {
                preferred_w = QL_WIDTH_COMPACT;
                base_body_h = FILE_BODY_H;
                if let Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. } =
                    &item.payload
                {
                    let ext = file_extension_badge(name);
                    let fam = file_family(&ext);
                    if fam == "audio" {
                        data.type_label = "Audio".into();
                    }
                    data.title = name.as_str().into();
                    data.dims_text = ext.as_str().into();
                    data.size_text = format_size(*size).into();
                    data.file_ext = ext.into();
                    data.file_family = fam.into();
                }
            }
            PreviewKind::Link => {
                let link_previews_enabled = self.inner.borrow().link_previews_enabled;
                if let Some(facts) = link_facts_with_previews(item, link_previews_enabled) {
                    data.title = item
                        .custom_title
                        .clone()
                        .or_else(|| facts.title.clone())
                        .unwrap_or_else(|| facts.host.clone())
                        .into();
                    data.link_url = facts.url.as_str().into();
                    data.link_host = facts.host.as_str().into();
                    let w = if facts.has_thumbnail() {
                        QL_WIDTH_WIDE
                    } else {
                        QL_WIDTH_MEDIUM
                    };
                    preferred_w = w;
                    let content_w = (layout.resolved_width(w) - 2.0 * PANEL_PAD).max(1.0);
                    let desc_lines = description_lines(facts.description.as_deref(), content_w);
                    if let Some(desc) = &facts.description {
                        data.link_description = desc.as_str().into();
                        data.link_desc_lines = i32::from(desc_lines);
                    }
                    if let Some(fav) = existing_link_favicon {
                        data.link_favicon = fav;
                        data.has_link_favicon = true;
                    }
                    if facts.has_thumbnail() {
                        data.link_thumb = true;
                        base_body_h = LINK_THUMB_H + link_text_h(desc_lines);
                        if let Some(img) = existing_image {
                            data.image = img;
                            data.has_image = true;
                        }
                    } else {
                        base_body_h = link_compact_h(desc_lines);
                    }
                }
            }
            PreviewKind::Text => {
                if let Payload::Text(t) = &item.payload {
                    let prep = prepare_preview_text(t);
                    let total_lines = prep.total_lines;
                    let total_chars = prep.total_chars;
                    let lines_chip = format!(
                        "{} {}",
                        thousands(total_lines),
                        if total_lines == 1 { "line" } else { "lines" }
                    );
                    if is_code {
                        data.has_rich = false;
                        data.rich_label = Default::default();
                        data.type_label = "Code".into();
                        let lang = detect_code_language(t);
                        if lang != "Code" {
                            data.dims_text = lang.into();
                        }
                        data.size_text = lines_chip.into();
                    } else if item.has_rich {
                        data.type_label = "Text".into();
                        data.dims_text = lines_chip.into();
                    } else {
                        data.type_label = "Text".into();
                        data.dims_text = lines_chip.into();
                        data.size_text = format!(
                            "{} {}",
                            thousands(total_chars),
                            if total_chars == 1 { "character" } else { "characters" }
                        )
                        .into();
                    }

                    // Always give editable text/rich-text/code clips the full maximum (photo-size)
                    // editing canvas so users have unrestricted room regardless of how much they type.
                    if edit_body_editable {
                        preferred_w = QL_WIDTH_MEDIA;
                        base_body_h = crate::preview::TEXT_MAX_H;
                    } else {
                        preferred_w = QL_WIDTH_TEXT_SHORT;
                        base_body_h = 120.0;
                    }
                }
            }
            PreviewKind::Secret => {
                preferred_w = QL_WIDTH_COMPACT;
                data.type_label = item.secret_kind.map(|k| k.label()).unwrap_or("Secret").into();
                base_body_h = 120.0;
            }
        }

        let spec = BodySpec::Editor {
            is_new: false,
            body_editable: edit_body_editable,
            preferred_w,
            media_dims,
            base_body_h,
        };
        let size = panel_size(&layout, spec, false);

        // Zeroized when dropped: it may be a decrypted secret.
        let initial_body = ZeroizedText(initial_body);
        if self.inner.borrow().shelf_hiding {
            return;
        }
        window.set_preview_edit_title(initial_title.as_str().into());
        window.set_preview_edit_body(initial_body.as_str().into());
        window.set_preview_edit_initial_title(initial_title.as_str().into());
        window.set_preview_edit_initial_body(initial_body.as_str().into());
        window.set_preview_edit_confirm_discard(false);

        self.zoom_timer.stop();
        {
            let mut inner = self.inner.borrow_mut();
            inner.edit_secret = edit_secret;
            inner.generation += 1;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            let generation = inner.generation;
            let zoom_seq = inner.zoom_seq;
            inner.last_zoom = 1.0;
            inner.last_scale = scale;
            inner.pending_zoom = None;
            data.revision = generation as i32;
            inner.editing = true;
            inner.edit_is_new = false;
            inner.edit_body_editable = edit_body_editable;
            inner.edit_original_body = edit_body_editable.then_some(initial_body);
            inner.return_to_view_on_exit = return_to_view && classify(item).is_some();
            inner.target = Some(Target {
                id: item.id.clone(),
                spec,
                footer: false,
            });
            inner.zoom_load = None;
            inner.loader.queued = None;
            inner.panel = size;
            inner.reserve = inner.reserve.max(layout.reserve_for(size));
            if inner.motion.is_open() {
                inner.pending = None;
                inner.pending_ready = false;
                inner.shown = data;
                window.set_preview(inner.shown.clone());
                inner.motion.resize(size.height);
            } else {
                inner.pending = Some(data);
                inner.pending_ready = true;
                inner.motion.request(size.height);
                inner.motion.content_ready();
                let step = inner.motion.advance(0.0);
                Self::handle_step(&mut inner, &window, step);
            }
            if let Some(mut job) = job {
                job.generation = generation;
                if inner.sync_loading {
                    let loaded = finish_job(&job, zoom_seq);
                    Self::accept_loaded(&mut inner, &window, &layout, loaded);
                } else if inner.loader.in_flight.is_some() {
                    inner.loader.queued = Some((job, zoom_seq));
                } else {
                    inner.loader.in_flight = Some(spawn_load(job, zoom_seq));
                }
            }
            inner.animating = !inner.reduced_motion;
        }
        self.after_change(&window);
        window.invoke_focus_preview_editor(focus_title || !edit_body_editable);
    }

    /// Show `item`; a video starts its player after `video_delay` (arrow-key follow).
    fn show_inner(
        &self,
        item: &Item,
        rich_kinds: (bool, bool),
        video_delay: Option<Duration>,
        can_edit: bool,
    ) {
        self.show_inner_at(item, rich_kinds, video_delay, can_edit, Instant::now());
    }

    fn show_inner_at(
        &self,
        item: &Item,
        rich_kinds: (bool, bool),
        video_delay: Option<Duration>,
        can_edit: bool,
        now: Instant,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let Some(kind) = classify(item) else {
            self.close();
            return;
        };
        let layout = read_layout(&window);
        let scale = window.window().scale_factor();
        let is_code_text = kind == PreviewKind::Text
            && matches!(&item.payload, Payload::Text(t) if looks_like_code_or_markup(t));
        let rich_formats = if kind == PreviewKind::Text && item.has_rich && !is_code_text {
            self.rich_loader
                .borrow()
                .as_ref()
                .and_then(|loader| loader(&item.id))
        } else {
            None
        };
        let backend_secret_remaining = if kind == PreviewKind::Secret {
            self.backend_remaining_for(item, now)
        } else {
            None
        };
        // If the backend already has this non-file secret in the Unlocked state (e.g. unlocked
        // via Copy, Unlock menu, or before reopening the preview/shelf), load its plaintext
        // without prompting or resetting the backend timer.
        if kind == PreviewKind::Secret
            && item.secret_kind != Some(cloudwind_shelf_core::secrets::SecretKind::ProtectedFile)
        {
            if backend_secret_remaining.is_some() {
                let needs_load = !self.inner.borrow().reveal_cache.contains_key(&item.id);
                if needs_load {
                    let unseal = self.secret_unseal_loader.borrow().clone();
                    if let Some(text) = unseal.and_then(|f| f(&item.id)) {
                        self.inner.borrow_mut().reveal_cache.insert(
                            item.id.clone(),
                            RevealedSecretEntry {
                                text: ZeroizedText(text),
                                test_expires_at: None,
                            },
                        );
                    }
                }
            } else {
                // Backend says Locked: ensure no stale plaintext remains cached for this item.
                self.inner.borrow_mut().reveal_cache.remove(&item.id);
            }
        }
        let (mut info, spec, footer, job) = {
            let mut inner = self.inner.borrow_mut();
            if (!inner.enabled && !inner.editing) || inner.shelf_hiding {
                return;
            }
            if kind == PreviewKind::Secret {
                inner
                    .reveal_cache
                    .retain(|_, entry| entry.test_expires_at.is_none_or(|exp| exp > now));
            }
            let _ = inner.fixed_now;
            let revealed = if kind == PreviewKind::Secret {
                backend_secret_remaining.and_then(|rem_opt| {
                    inner.reveal_cache.get(&item.id).map(|entry| {
                        (
                            entry.text.as_str(),
                            rem_opt.unwrap_or(SECRET_REVEAL_WINDOW),
                            rem_opt.is_some(),
                        )
                    })
                })
            } else {
                None
            };
            build_request(
                item,
                kind,
                rich_kinds,
                rich_formats.as_ref(),
                can_edit,
                &layout,
                scale,
                inner.is_light,
                inner.link_previews_enabled,
                revealed,
            )
        };
        if info.can_reveal {
            let filter = self.reveal_filter.borrow().clone();
            if let Some(filter) = filter {
                info.can_reveal = filter(item);
            }
        }
        self.zoom_timer.stop();
        {
            let mut inner = self.inner.borrow_mut();
            if (!inner.enabled && !inner.editing) || inner.shelf_hiding {
                return;
            }
            let was_editing = inner.editing;
            inner.editing = false;
            inner.edit_is_new = false;
            inner.edit_body_editable = false;
            inner.edit_original_body = None;
            inner.edit_secret = false;
            inner.return_to_view_on_exit = false;
            if was_editing {
                clear_window_edit_fields(&window);
            }
            inner.generation += 1;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            let generation = inner.generation;
            let zoom_seq = inner.zoom_seq;
            inner.last_zoom = 1.0;
            inner.last_scale = scale;
            inner.pending_zoom = None;
            info.revision = generation as i32;
            let size = panel_size(&layout, spec, footer);
            inner.panel = size;
            inner.target = Some(Target {
                id: item.id.clone(),
                spec,
                footer,
            });
            inner.target_secret_item = (kind == PreviewKind::Secret).then(|| item.clone());
            inner.motion.request(size.height);
            inner.animating = !inner.reduced_motion;
            inner.pending = Some(info);
            inner.pending_ready = false;
            inner.zoom_load = job.as_ref().filter(|job| job.kind == PreviewKind::Image).cloned();
            inner.reserve = inner.reserve.max(layout.reserve_for(size));
            match job {
                Some(mut job) => {
                    job.generation = generation;
                    if inner.sync_loading {
                        let loaded = finish_job(&job, zoom_seq);
                        Self::accept_loaded(&mut inner, &window, &layout, loaded);
                    } else if inner.loader.in_flight.is_some() {
                        inner.loader.queued = Some((job, zoom_seq));
                    } else {
                        inner.loader.in_flight = Some(spawn_load(job, zoom_seq));
                    }
                }
                None => {
                    inner.pending_ready = true;
                    inner.motion.content_ready();
                }
            }
        }
        // Warm the player while the panel opens, so Play starts at once (nothing plays yet).
        match (kind, file_path(item)) {
            (PreviewKind::Video, Some(path)) if !item.payload.is_pending() => {
                self.video
                    .prepare(&item.id, path, video_box(&layout, scale), video_delay);
            }
            _ => self.video.stop(),
        }
        self.after_change(&window);
        self.arm_reveal_expiry_timer(now);
        self.sync_reveal_tick_timer();
    }

    /// Re-decode the current image to match `zoom` (both zooming in for detail and zooming back
    /// out to crisp 1:1 Catmull-Rom physical pixels), debounced during live scrolling and
    /// coalesced through the single preview worker.
    pub(crate) fn sharpen(&self, zoom: f32) {
        let zoom = if zoom.is_finite() { zoom.clamp(1.0, 4.0) } else { 1.0 };
        let sync = {
            let mut inner = self.inner.borrow_mut();
            if inner.pending.is_some()
                || !inner.shown.active
                || !inner.shown.has_image
                || inner.zoom_load.is_none()
            {
                return;
            }
            // Invalidate any stale in-flight/queued zoom decode immediately so rapid zoom-in ->
            // zoom-out can never install an outdated raster while the debounce timer is pending.
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            inner.loader.queued = None;
            inner.last_zoom = zoom;
            inner.pending_zoom = Some(zoom);
            inner.sync_loading
        };
        if sync {
            self.zoom_timer.stop();
            self.flush_pending_zoom();
            return;
        }
        let this = self.this.clone();
        self.zoom_timer
            .start(TimerMode::SingleShot, ZOOM_DEBOUNCE, move || {
                if let Some(view) = this.upgrade() {
                    view.flush_pending_zoom();
                }
            });
    }

    fn flush_pending_zoom(&self) {
        let zoom = self.inner.borrow_mut().pending_zoom.take();
        if let Some(zoom) = zoom {
            self.apply_zoom_decode(zoom);
        }
    }

    fn apply_zoom_decode(&self, zoom: f32) {
        // At most 25 MiB for the retained RGBA8 raster, and never upscale past source pixels.
        const MAX_ZOOM_SIDE: u32 = 2560;
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let zoom = if zoom.is_finite() { zoom.clamp(1.0, 4.0) } else { 1.0 };
        let scale = window.window().scale_factor();
        {
            let mut inner = self.inner.borrow_mut();
            if inner.pending.is_some() || !inner.shown.active || !inner.shown.has_image {
                return;
            }
            let Some(mut job) = inner.zoom_load.clone() else {
                return;
            };
            let footer = inner.target.as_ref().is_none_or(|t| t.footer);
            let (base_w, base_h) = media_box(inner.panel, footer, scale);
            let req_w = ((base_w as f32 * zoom).round() as u32).clamp(1, MAX_ZOOM_SIDE);
            let req_h = ((base_h as f32 * zoom).round() as u32).clamp(1, MAX_ZOOM_SIDE);
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            let zoom_seq = inner.zoom_seq;
            inner.loader.queued = None;
            let raster = inner.shown.image.size();
            if let Some((sw, sh)) = job.src_dims.filter(|(w, h)| *w > 0 && *h > 0) {
                let (exp_w, exp_h) = fit_box_dims(sw, sh, req_w, req_h);
                if raster.width.abs_diff(exp_w) <= 1 && raster.height.abs_diff(exp_h) <= 1 {
                    return;
                }
            }
            job.box_w = req_w;
            job.box_h = req_h;
            job.generation = inner.generation;
            if inner.sync_loading {
                let loaded = finish_job(&job, zoom_seq);
                Self::accept_loaded(&mut inner, &window, &read_layout(&window), loaded);
            } else if inner.loader.in_flight.is_some() {
                inner.loader.queued = Some((job, zoom_seq));
            } else {
                inner.loader.in_flight = Some(spawn_load(job, zoom_seq));
            }
        }
        self.ensure_timer();
    }

    /// Close with the slide-out; the content is freed when it has gone.
    pub(crate) fn close(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding || !inner.motion.is_open() {
                return;
            }
            // Playback stops at once; the poster slides away with the panel.
            self.video.stop();
            self.reveal_tick_timer.stop();
            self.copy_feedback_timer.stop();
            self.zoom_timer.stop();
            inner.motion.close();
            inner.animating = !inner.reduced_motion;
            inner.generation += 1;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            inner.last_zoom = 1.0;
            inner.pending_zoom = None;
            inner.pending = None;
            inner.loader.queued = None;
            // Esc now goes to the shelf; the panel keeps its content while it slides away.
            inner.editing = false;
            inner.edit_is_new = false;
            inner.edit_body_editable = false;
            inner.edit_original_body = None;
            inner.edit_secret = false;
            inner.return_to_view_on_exit = false;
            inner.shown.active = false;
            inner.shown.editing = false;
            clear_window_edit_fields(&window);
            window.set_preview(inner.shown.clone());
        }
        self.after_change(&window);
    }

    /// Hold the displayed frame and canvas until the shelf's fade completes.
    /// Closing the shelf ends any active 60-second secret reveal window early and wipes plaintext.
    pub(crate) fn begin_shelf_hide(&self) -> bool {
        self.video.stop();
        self.copy_feedback_timer.stop();
        self.zoom_timer.stop();
        self.clear_revealed_secrets();
        let mut inner = self.inner.borrow_mut();
        inner.shelf_hiding = true;
        inner.animating = false;
        inner.pending = None;
        inner.pending_zoom = None;
        inner.last_zoom = 1.0;
        inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
        inner.loader = Loader::default();
        inner.last_tick = None;
        self.timer.stop();
        inner.reserve > 0.0
    }

    pub(crate) fn finish_shelf_hide(&self) {
        self.clear_revealed_secrets();
        {
            let mut inner = self.inner.borrow_mut();
            inner.shelf_hiding = false;
            inner.last_click = None;
        }
        self.close_now();
    }

    /// Close at once and free everything (the shelf hides, the mode or edge changes).
    pub(crate) fn close_now(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        self.video.stop();
        self.copy_feedback_timer.stop();
        self.zoom_timer.stop();
        let changed = {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding {
                return;
            }
            let idle = inner.motion == PreviewMotion::default()
                && inner.reserve == 0.0
                && inner.target.is_none()
                && !inner.shown.active;
            inner.generation += 1;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            inner.last_zoom = 1.0;
            inner.pending_zoom = None;
            inner.motion = PreviewMotion::default();
            inner.animating = false;
            Self::handle_step(
                &mut inner,
                &window,
                Step {
                    closed: true,
                    ..Step::default()
                },
            );
            Self::apply(&inner, &window);
            !idle
        };
        self.timer.stop();
        if changed {
            self.notify_canvas();
        }
    }

    /// The shelf's size or DPI changed (card size / monitor): fit the open panel to it and
    /// re-decode an open image raster if its display box changed.
    pub(crate) fn relayout(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let refresh_zoom = {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding {
                return;
            }
            let Some(target) = inner.target.clone().filter(|_| inner.motion.is_open()) else {
                return;
            };
            let layout = read_layout(&window);
            let scale = window.window().scale_factor();
            let prev_panel = inner.panel;
            let prev_scale = inner.last_scale;
            let size = panel_size(&layout, target.spec, target.footer);
            inner.panel = size;
            inner.last_scale = scale;
            inner.motion.resize(size.height);
            inner.animating = !inner.reduced_motion;
            inner.reserve = inner.reserve.max(layout.reserve_for(size));
            let geometry_changed =
                size != prev_panel || (scale - prev_scale).abs() > f32::EPSILON;
            if geometry_changed
                && !inner.editing
                && inner.pending.is_none()
                && inner.shown.active
                && inner.shown.has_image
                && inner.zoom_load.is_some()
            {
                inner.pending_zoom = None;
                Some(inner.last_zoom)
            } else {
                None
            }
        };
        if let Some(zoom) = refresh_zoom {
            self.zoom_timer.stop();
            self.apply_zoom_decode(zoom);
        }
        self.after_change(&window);
    }

    /// Advance the motion by `dt` (tests and mid-animation screenshots). Stops the wall-clock
    /// timer so stepping never races real time. Returns whether it is still animating.
    pub(crate) fn step(&self, dt: Duration) -> bool {
        self.timer.stop();
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let (running, canvas) = {
            let mut inner = self.inner.borrow_mut();
            inner.last_tick = None;
            self.tick_inner(&mut inner, &window, dt.as_secs_f32() * 1000.0)
        };
        if canvas {
            self.notify_canvas();
        }
        running
    }

    fn after_change(&self, window: &ShelfWindow) {
        let reduced = self.inner.borrow().reduced_motion;
        let canvas_before = self.inner.borrow().reserve;
        if reduced {
            let canvas = {
                let mut inner = self.inner.borrow_mut();
                let (_, canvas) = self.tick_inner(&mut inner, window, 1.0e9);
                let (_, canvas2) = self.tick_inner(&mut inner, window, 1.0e9);
                canvas || canvas2
            };
            if canvas || self.inner.borrow().reserve != canvas_before {
                self.notify_canvas();
            }
            self.ensure_timer();
            return;
        }
        {
            let inner = self.inner.borrow();
            Self::apply(&inner, window);
        }
        self.notify_canvas();
        self.ensure_timer();
    }

    fn ensure_timer(&self) {
        let (animating, loading) = {
            let inner = self.inner.borrow();
            let animating = !inner.reduced_motion && inner.animating;
            (animating, inner.loader.in_flight.is_some())
        };
        if !animating && !loading {
            self.timer.stop();
            self.inner.borrow_mut().last_tick = None;
            return;
        }
        if animating && self.compositor_backed.get().is_none() {
            if let Some(window) = self.window.upgrade() {
                self.compositor_backed.set(Some(self.register(&window)));
            }
        }
        let compositor = self.compositor_backed.get() == Some(true);
        if animating && compositor {
            {
                let mut inner = self.inner.borrow_mut();
                if inner.last_tick.is_none() {
                    inner.last_tick = Some(Instant::now());
                }
            }
            #[cfg(windows)]
            if let Some(window) = self.window.upgrade() {
                if let Ok(handle) =
                    cloudwind_platform::ShelfWindowHandle::from_window(&window.window().window_handle())
                {
                    crate::windows::request_frame_for_handle(&handle);
                }
            }
        }
        // Run the fallback timer when not compositor-backed (macOS/Linux/tests) OR while waiting
        // on a background decode without active animation (so we never spin the compositor clock).
        let needs_timer = loading || (animating && !compositor);
        if !needs_timer {
            self.timer.stop();
            return;
        }
        if self.timer.running() {
            return;
        }
        {
            let mut inner = self.inner.borrow_mut();
            if inner.last_tick.is_none() {
                inner.last_tick = Some(Instant::now());
            }
        }
        let this = self.this.clone();
        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(16), move || {
                if let Some(view) = this.upgrade() {
                    view.on_frame_at(Instant::now());
                }
            });
    }

    #[cfg(windows)]
    fn register(&self, window: &ShelfWindow) -> bool {
        let Ok(handle) =
            cloudwind_platform::ShelfWindowHandle::from_window(&window.window().window_handle())
        else {
            return false;
        };
        let weak: Weak<dyn crate::notch_motion::FrameDriver> = self.this.clone();
        crate::windows::register_frame_driver(&handle, weak)
    }

    #[cfg(not(windows))]
    fn register(&self, _window: &ShelfWindow) -> bool {
        false
    }

    fn on_frame_at(&self, now: Instant) {
        let Some(window) = self.window.upgrade() else {
            self.timer.stop();
            return;
        };
        let (running, loading, canvas) = {
            let mut inner = self.inner.borrow_mut();
            let dt = inner
                .last_tick
                .replace(now)
                .map(|last| now.saturating_duration_since(last).as_secs_f32() * 1000.0)
                .unwrap_or(16.0);
            let dt = if inner.reduced_motion { 1.0e9 } else { dt };
            let (running, canvas) = self.tick_inner(&mut inner, &window, dt);
            inner.animating = running && !inner.reduced_motion;
            if !running && inner.loader.in_flight.is_none() {
                inner.last_tick = None;
            }
            (inner.animating, inner.loader.in_flight.is_some(), canvas)
        };
        if canvas {
            self.notify_canvas();
        }
        let compositor = self.compositor_backed.get() == Some(true);
        if !loading && (!running || compositor) {
            self.timer.stop();
        }
    }

    /// Poll the loader, advance the motion and push the state to the window. Returns
    /// `(still animating, canvas size changed)`.
    fn tick_inner(&self, inner: &mut Inner, window: &ShelfWindow, dt_ms: f32) -> (bool, bool) {
        if inner.shelf_hiding {
            return (false, false);
        }
        let reserve_before = inner.reserve;
        // Poll the worker.
        let polled = inner.loader.in_flight.as_ref().map(|rx| rx.try_recv());
        match polled {
            Some(Ok(loaded)) => {
                inner.loader.in_flight = inner
                    .loader
                    .queued
                    .take()
                    .map(|(job, zseq)| spawn_load(job, zseq));
                let layout = read_layout(window);
                Self::accept_loaded(inner, window, &layout, loaded);
            }
            Some(Err(TryRecvError::Disconnected)) => {
                inner.loader.in_flight = inner
                    .loader
                    .queued
                    .take()
                    .map(|(job, zseq)| spawn_load(job, zseq));
            }
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        let step = inner.motion.advance(dt_ms);
        Self::handle_step(inner, window, step);
        if !step.running && inner.motion.is_open() {
            // Settled: give back canvas the panel no longer uses.
            let layout = read_layout(window);
            inner.reserve = layout.reserve_for(inner.panel);
        }
        Self::apply(inner, window);
        (step.running, inner.reserve != reserve_before)
    }

    fn handle_step(inner: &mut Inner, window: &ShelfWindow, step: Step) {
        if step.install {
            if let Some(mut next) = inner.pending.take() {
                next.active = true;
                inner.shown = next;
                window.set_preview(inner.shown.clone());
            }
        }
        if step.closed {
            inner.target = None;
            inner.target_secret_item = None;
            inner.zoom_load = None;
            inner.last_zoom = 1.0;
            inner.pending_zoom = None;
            inner.zoom_seq = inner.zoom_seq.wrapping_add(1);
            inner.pending = None;
            inner.pending_ready = false;
            inner.loader = Loader::default();
            inner.editing = false;
            inner.edit_is_new = false;
            inner.edit_body_editable = false;
            inner.edit_original_body = None;
            inner.edit_secret = false;
            inner.return_to_view_on_exit = false;
            inner.shown = PreviewData::default();
            inner.panel = PanelSize {
                width: 0.0,
                height: 0.0,
            };
            inner.reserve = 0.0;
            clear_window_edit_fields(window);
            window.set_preview(PreviewData::default());
        }
    }

    fn accept_loaded(inner: &mut Inner, window: &ShelfWindow, layout: &ShelfLayout, loaded: Loaded) {
        if loaded.generation != inner.generation {
            return;
        }
        let Some(pending) = inner.pending.as_mut() else {
            if loaded.zoom_seq != inner.zoom_seq {
                return;
            }
            if let Some(buffer) = loaded.buffer {
                let current = inner.shown.image.size();
                if !inner.shown.has_image
                    || buffer.width() != current.width
                    || buffer.height() != current.height
                {
                    inner.shown.image = Image::default();
                    window.set_preview(inner.shown.clone());
                    inner.shown.image = Image::from_rgba8(buffer);
                    inner.shown.has_image = true;
                    inner.shown.loading = false;
                    window.set_preview(inner.shown.clone());
                }
            } else if inner.shown.loading {
                inner.shown.loading = false;
                window.set_preview(inner.shown.clone());
            }
            return;
        };
        // Release outgoing rasters before incoming ones are installed: never two at once.
        if inner.shown.has_image || inner.shown.has_link_favicon {
            inner.shown.has_image = false;
            inner.shown.image = Image::default();
            inner.shown.has_link_favicon = false;
            inner.shown.link_favicon = Image::default();
            window.set_preview(inner.shown.clone());
        }
        pending.loading = false;
        if let Some(buffer) = loaded.buffer {
            pending.image = Image::from_rgba8(buffer);
            pending.has_image = true;
            pending.svg_dark_canvas = loaded.svg_dark_canvas;
            crate::perf::mark("preview_pixels");
        }
        if let Some(fav_buf) = loaded.favicon_buffer {
            pending.link_favicon = Image::from_rgba8(fav_buf);
            pending.has_link_favicon = true;
        }
        if let Some(err) = loaded.error {
            pending.error_text = match pending.kind.as_str() {
                "video" | "image" => "No preview available".into(),
                // A link whose image is gone falls back to the host's initial / "No preview".
                "link" => Default::default(),
                _ => err.into(),
            };
        }
        if let Some(markup) = loaded.markup {
            let prep = prepare_preview_text(&markup);
            pending.body_text = prep.shown.as_str().into();
            pending.text_chunks = chunks_model(&prep.chunks);
            let panel_w = if inner.panel.width > 0.0 {
                inner.panel.width
            } else {
                layout.resolved_width(BodySpec::Svg.preferred_width())
            };
            let (code_model, _) = build_code_lines_model(&prep.shown, code_wrap_cols(panel_w));
            pending.code_lines = code_model;
        }
        if let Some(media) = loaded.media {
            if media.width > 0 && media.height > 0 {
                pending.dims_text = format!("{} × {}", media.width, media.height).into();
            }
            if media.duration_ms > 0 {
                pending.duration_text = format_duration(media.duration_ms).into();
            }
            if let Some(target) = inner.target.as_mut() {
                if media.width > 0 && media.height > 0 {
                    target.spec = if pending.editing {
                        BodySpec::Editor {
                            is_new: false,
                            body_editable: false,
                            preferred_w: QL_WIDTH_MEDIA,
                            media_dims: Some((media.width, media.height)),
                            base_body_h: 0.0,
                        }
                    } else {
                        BodySpec::Media(Some((media.width, media.height)))
                    };
                    let size = panel_size(layout, target.spec, target.footer);
                    inner.panel = size;
                    inner.motion.resize(size.height);
                    inner.animating = !inner.reduced_motion;
                    inner.reserve = inner.reserve.max(layout.reserve_for(size));
                }
            }
        }
        inner.pending_ready = true;
        inner.motion.content_ready();
        if !inner.reduced_motion {
            inner.animating = true;
        }
    }

    fn apply(inner: &Inner, window: &ShelfWindow) {
        window.set_preview_reveal(inner.motion.reveal());
        window.set_preview_content(inner.motion.content());
        window.set_preview_panel_width(inner.panel.width);
        window.set_preview_panel_height(inner.motion.height());
        window.set_preview_reserve(inner.reserve);
    }

    fn notify_canvas(&self) {
        let hook = self.canvas_hook.borrow().clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(windows)]
impl crate::notch_motion::FrameDriver for PreviewView {
    fn is_running(&self) -> bool {
        let inner = self.inner.borrow();
        !inner.shelf_hiding && !inner.reduced_motion && inner.animating
    }

    fn advance_frame(&self, now: Instant) {
        self.on_frame_at(now);
    }
}

fn spawn_load(job: LoadJob, zoom_seq: u64) -> Receiver<Loaded> {
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("shelf-preview".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let _ = tx.send(finish_job(&job, zoom_seq));
        });
    if spawned.is_err() {
        // The receiver reports Disconnected and the panel shows "No preview".
    }
    rx
}

/// The shelf's current layout, read from the window.
pub(crate) fn read_layout(window: &ShelfWindow) -> ShelfLayout {
    let shelf_depth = window.get_shelf_depth();
    let near_offset = window.get_near_offset();
    ShelfLayout {
        vertical: window.get_vertical(),
        shelf_along: window.get_shelf_along(),
        shelf_depth,
        canvas_depth: near_offset + shelf_depth + 16.0,
        work_depth: window.get_work_depth(),
    }
}

/// The largest box (physical px) a video can fill in this shelf's panel: the resolved media
/// preview width by its tallest media body. The player fits the video's own aspect inside it,
/// so landscape clips come out at the exact 1:1 physical pixels drawn in `PreviewMedia`.
fn video_box(layout: &ShelfLayout, scale: f32) -> (u32, u32) {
    let tallest = PanelSize {
        width: layout.resolved_width(QL_WIDTH_MEDIA),
        height: layout.max_panel_height(),
    };
    media_box(tallest, true, scale)
}

fn fit_box_dims(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let (mw, mh) = (max_width.min(width), max_height.min(height));
    let round_scale = |side: u32, bound: u32, divisor: u32| {
        ((u64::from(side) * u64::from(bound) + u64::from(divisor / 2)) / u64::from(divisor))
            .max(1) as u32
    };
    if u64::from(mw) * u64::from(height) <= u64::from(mh) * u64::from(width) {
        (mw, round_scale(height, mw, width))
    } else {
        (round_scale(width, mh, height), mh)
    }
}

fn file_path(item: &Item) -> Option<PathBuf> {
    match &item.payload {
        Payload::File { path, .. } => Some(path.clone()),
        Payload::PendingFile { .. } => item.thumb.clone(),
        _ => None,
    }
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn clear_window_edit_fields(window: &ShelfWindow) {
    window.set_preview_edit_title(Default::default());
    window.set_preview_edit_body(Default::default());
    window.set_preview_edit_initial_title(Default::default());
    window.set_preview_edit_initial_body(Default::default());
    window.set_preview_edit_confirm_discard(false);
}

fn chunks_model(chunks: &[String]) -> ModelRc<slint::SharedString> {
    let items: Vec<slint::SharedString> = chunks.iter().map(|c| c.as_str().into()).collect();
    ModelRc::new(VecModel::from(items))
}

/// Monospace column budget for `PreviewCodeScroller` (13.5px mono, ~8.4px/char) inside a panel of
/// logical width `panel_w`, leaving room for panel padding, code container padding, and scrollbar.
fn code_wrap_cols(panel_w: f32) -> usize {
    let usable_w = (panel_w - 2.0 * PANEL_PAD - 44.0).max(160.0);
    ((usable_w / 8.4).floor() as usize).clamp(32, 110)
}

fn build_code_lines_model(text: &str, wrap_cols: usize) -> (ModelRc<CodeLine>, u32) {
    let total_lines = text.lines().count();
    // Bounded syntax highlighting for snappy, low-RAM previews; very large clips fall back to
    // chunked monospace `PreviewTextScroller`.
    if total_lines == 0 || total_lines > MAX_HIGHLIGHT_CODE_LINES {
        return (ModelRc::default(), 0);
    }
    let tokenized = tokenize_code_wrapped(text, MAX_HIGHLIGHT_CODE_LINES, wrap_cols);
    if tokenized.is_empty() {
        return (ModelRc::default(), 0);
    }
    let visual_count = tokenized.len() as u32;
    let lines: Vec<CodeLine> = tokenized
        .into_iter()
        .map(|runs| {
            let spans: Vec<CodeSpan> = runs
                .into_iter()
                .map(|r| CodeSpan {
                    text: r.text.into(),
                    role: r.role as i32,
                })
                .collect();
            CodeLine {
                spans: ModelRc::new(VecModel::from(spans)),
            }
        })
        .collect();
    (ModelRc::new(VecModel::from(lines)), visual_count)
}

fn build_rich_lines_model(formats: &RichFormats, content_w: f32) -> (ModelRc<RichLine>, u32) {
    // 15.5px Segoe UI averages ~8.2px per unit; 21px Bold heading averages ~11.2px per unit.
    let body_units = (content_w / 8.2).clamp(24.0, 92.0);
    let heading_units = (content_w / 11.2).clamp(18.0, 66.0);
    let Some(parsed) = parse_rich_preview_with_budget(
        formats,
        MAX_PREVIEW_RICH_LINES,
        body_units,
        heading_units,
    ) else {
        return (ModelRc::default(), 0);
    };
    let count = parsed.len() as u32;
    let lines: Vec<RichLine> = parsed
        .into_iter()
        .map(|l| {
            let spans: Vec<RichSpan> = l
                .spans
                .into_iter()
                .map(|s| RichSpan {
                    text: s.text.into(),
                    bold: s.bold,
                    italic: s.italic,
                    underline: s.underline,
                    is_link: s.is_link,
                    serif: s.serif,
                })
                .collect();
            RichLine {
                is_heading: l.is_heading,
                is_serif: l.is_serif,
                spans: ModelRc::new(VecModel::from(spans)),
            }
        })
        .collect();
    (ModelRc::new(VecModel::from(lines)), count)
}

fn build_color_rows(c: &ColorFormats) -> ModelRc<PreviewColorRow> {
    let rows = vec![
        PreviewColorRow {
            label: "HEX".into(),
            value: c.hex.clone().into(),
            transform: "color_hex".into(),
        },
        PreviewColorRow {
            label: "RGB".into(),
            value: c.rgb_display().into(),
            transform: "color_rgb".into(),
        },
        PreviewColorRow {
            label: "HSL".into(),
            value: c.hsl_display().into(),
            transform: "color_hsl".into(),
        },
    ];
    ModelRc::new(VecModel::from(rows))
}

fn format_rich_label(has_rich: bool, rich_kinds: (bool, bool)) -> &'static str {
    if !has_rich {
        return "";
    }
    match rich_kinds {
        (true, true) => "Rich text",
        (true, false) => "HTML",
        (false, true) => "RTF",
        (false, false) => "Rich text",
    }
}

fn text_view_spec(
    prep: &crate::preview::PreparedPreviewText,
    is_code: bool,
    has_rich: bool,
    rich_line_count: Option<u32>,
    layout: &ShelfLayout,
) -> BodySpec {
    if is_code {
        let mut lines = prep.shown.lines().count().max(1) as u32;
        let max_line_chars = prep
            .shown
            .lines()
            .take(120)
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0) as u32;
        if prep.truncated() {
            lines += 1;
        }
        return BodySpec::Code {
            lines,
            max_line_chars,
        };
    }
    if has_rich {
        if let Some(rich_count) = rich_line_count {
            let mut lines = rich_count.max(1);
            if prep.truncated() {
                lines += 1;
            }
            return BodySpec::RichText {
                lines,
                chars: prep.total_chars as u32,
            };
        }
    }
    // Two-pass 2-mode width decision:
    // 1. Check wrapped lines at the compact short-text width (`QL_WIDTH_TEXT_SHORT`).
    // 2. If > 3 lines, jump straight to full width (`QL_WIDTH_MEDIA`) and recompute exact lines
    //    at that wider content box so there is never wasted vertical padding at the bottom.
    let short_w = layout.resolved_width(QL_WIDTH_TEXT_SHORT);
    let short_content_w = (short_w - 2.0 * PANEL_PAD - 34.0).max(120.0);
    let short_lines = estimate_lines(&prep.shown, short_content_w);
    let mut final_lines = if short_lines > 3 {
        let wide_w = layout.resolved_width(QL_WIDTH_MEDIA);
        let wide_content_w = (wide_w - 2.0 * PANEL_PAD - 34.0).max(120.0);
        // Keep >= 4 so `BodySpec::Text` stays on `QL_WIDTH_MEDIA`.
        estimate_lines(&prep.shown, wide_content_w).max(4)
    } else {
        short_lines
    };
    if prep.truncated() {
        final_lines += 1;
    }
    if has_rich {
        BodySpec::RichText {
            lines: final_lines,
            chars: prep.total_chars as u32,
        }
    } else {
        BodySpec::Text(final_lines)
    }
}

/// The header and body for `item`, how its height is decided, and the decode job if it needs
/// one.
#[allow(clippy::too_many_arguments)]
fn build_request(
    item: &Item,
    kind: PreviewKind,
    rich_kinds: (bool, bool),
    rich_formats: Option<&RichFormats>,
    can_edit: bool,
    layout: &ShelfLayout,
    scale: f32,
    is_light: bool,
    link_previews_enabled: bool,
    revealed_secret: Option<(&str, Duration, bool)>,
) -> (PreviewData, BodySpec, bool, Option<LoadJob>) {
    let has_rich = item.has_rich && item.kind != cloudwind_shelf_core::Kind::Link;
    let mut data = PreviewData {
        active: true,
        id: item.id.as_str().into(),
        kind: kind.as_str().into(),
        type_label: kind.label().into(),
        has_rich,
        rich_label: format_rich_label(has_rich, rich_kinds).into(),
        copied_color_row: -1,
        can_copy: true,
        // Concealed secrets can still open the editor, title only (see `open_edit`).
        can_edit,
        ..PreviewData::default()
    };
    data.pending_file = item.payload.is_pending();
    let file_backed = item.kind.is_file_backed();
    if let Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. } =
        &item.payload
    {
        data.title = item.custom_title.as_deref().unwrap_or(name.as_str()).into();
        data.size_text = format_size(*size).into();
        data.can_reveal = !item.payload.is_pending();
        data.can_open = !item.payload.is_pending();
    }
    let path = file_path(item);
    let job = |src_dims: Option<(u32, u32)>, size: PanelSize, footer: bool| {
        let (box_w, box_h) = if kind == PreviewKind::Svg {
            let content_w = (size.width - 2.0 * PANEL_PAD).max(1.0);
            let w = ((content_w - 32.0).max(1.0) * scale).round() as u32;
            let h = ((SVG_RENDER_H - 32.0) * scale).round() as u32;
            (w, h)
        } else {
            media_box(size, footer, scale)
        };
        LoadJob {
            generation: 0,
            kind: if item.payload.is_pending() {
                PreviewKind::Image
            } else {
                kind
            },
            path: path.clone(),
            svg_text: None,
            favicon: None,
            box_w,
            box_h,
            src_dims,
        }
    };
    match kind {
        PreviewKind::Image => {
            let dims = path.as_deref().and_then(image_dimensions);
            if let Some((w, h)) = dims {
                data.dims_text = format!("{w} × {h}").into();
            }
            data.loading = true;
            let spec = BodySpec::Media(dims);
            let size = panel_size(layout, spec, true);
            let job = job(dims, size, true);
            (data, spec, true, Some(job))
        }
        PreviewKind::Video => {
            data.loading = true;
            data.can_play = !item.payload.is_pending();
            let spec = BodySpec::Media(None);
            let size = panel_size(layout, spec, true);
            let job = job(None, size, true);
            (data, spec, true, Some(job))
        }
        PreviewKind::Svg => {
            data.loading = true;
            data.type_label = "SVG".into();
            if !file_backed {
                if let Some(custom) = item.custom_title.as_deref() {
                    data.title = custom.into();
                }
            }
            let size = panel_size(layout, BodySpec::Svg, false);
            let mut job = job(None, size, false);
            if let Payload::Text(text) = &item.payload {
                let prep = prepare_preview_text(text);
                data.body_text = prep.shown.as_str().into();
                data.text_chunks = chunks_model(&prep.chunks);
                let (code_model, _) =
                    build_code_lines_model(&prep.shown, code_wrap_cols(size.width));
                data.code_lines = code_model;
                data.size_text = format_size(text.len() as u64).into();
                job.svg_text = Some(text.clone());
                job.path = None;
            }
            (data, BodySpec::Svg, false, Some(job))
        }
        PreviewKind::Text => {
            let text = match &item.payload {
                Payload::Text(t) => t.as_str(),
                _ => "",
            };
            if let Some(custom) = item.custom_title.as_deref() {
                data.title = custom.into();
            }
            let has_title = !data.title.is_empty();
            let prep = prepare_preview_text(text);
            data.body_text = prep.shown.as_str().into();
            data.text_chunks = chunks_model(&prep.chunks);
            let is_code = looks_like_code_or_markup(text);
            data.is_code = is_code;

            if prep.truncated_by_chars {
                data.note = format!(
                    "Showing the first {} of {} characters. Copy takes all of it.",
                    thousands(MAX_PREVIEW_CHARS),
                    thousands(prep.total_chars)
                )
                .into();
            } else if prep.truncated_by_lines {
                data.note = format!(
                    "Showing the first {} of {} lines. Copy takes all of it.",
                    thousands(MAX_PREVIEW_LINES),
                    thousands(prep.total_lines)
                )
                .into();
            }

            let lines_chip = format!(
                "{} {}",
                thousands(prep.total_lines),
                if prep.total_lines == 1 { "line" } else { "lines" }
            );

            if is_code {
                // Code copied from IDEs/browsers often includes CF_HTML alongside plain text;
                // match the shelf card and always present it as syntax-highlighted Code.
                data.has_rich = false;
                data.rich_label = Default::default();
                data.type_label = "Code".into();
                let lang = detect_code_language(text);
                if lang != "Code" {
                    data.dims_text = lang.into();
                }
                data.size_text = lines_chip.into();
                let mut spec = text_view_spec(&prep, true, false, None, layout);
                let target_w = layout.resolved_width(spec.preferred_width());
                let (code_model, visual_lines) =
                    build_code_lines_model(&prep.shown, code_wrap_cols(target_w));
                data.code_lines = code_model;
                if visual_lines > 0 {
                    if let BodySpec::Code {
                        ref mut lines,
                        ..
                    } = spec
                    {
                        *lines = visual_lines + u32::from(prep.truncated());
                    }
                }
                (data, spec, has_title, None)
            } else if item.has_rich {
                data.type_label = "Text".into();
                data.dims_text = lines_chip.into();
                let probe_spec = text_view_spec(&prep, false, true, None, layout);
                let target_w = layout.resolved_width(probe_spec.preferred_width());
                let content_w = (target_w - 2.0 * PANEL_PAD - 34.0).max(120.0);
                if let Some(fmts) = rich_formats {
                    let (rich_model, rich_count) = build_rich_lines_model(fmts, content_w);
                    if rich_count > 0 {
                        data.has_rich_preview = true;
                        data.rich_lines = rich_model;
                        let spec = text_view_spec(&prep, false, true, Some(rich_count), layout);
                        return (data, spec, has_title, None);
                    }
                }
                (data, probe_spec, has_title, None)
            } else {
                data.type_label = "Text".into();
                data.dims_text = lines_chip.into();
                data.size_text = format!(
                    "{} {}",
                    thousands(prep.total_chars),
                    if prep.total_chars == 1 { "character" } else { "characters" }
                )
                .into();
                let spec = text_view_spec(&prep, false, false, None, layout);
                (data, spec, has_title, None)
            }
        }
        PreviewKind::Color => {
            let hex = match &item.payload {
                Payload::Hex(h) => h.as_str(),
                _ => "",
            };
            if let Some(custom) = item.custom_title.as_deref() {
                data.title = custom.into();
            }
            let has_title = !data.title.is_empty();
            if let Some(c) = ColorFormats::from_hex(hex) {
                let (r, g, b) = c.rgb;
                data.swatch = slint::Color::from_argb_u8(c.alpha, r, g, b);
                data.swatch_dark_text = c.prefers_dark_text();
                data.color_rows = build_color_rows(&c);
            }
            (data, BodySpec::Color, has_title, None)
        }
        PreviewKind::Link => {
            let Some(facts) = link_facts_with_previews(item, link_previews_enabled) else {
                return (data, BodySpec::LinkCompact(0), false, None);
            };
            data.can_open = true;
            data.title = item
                .custom_title
                .clone()
                .or_else(|| facts.title.clone())
                .unwrap_or_else(|| facts.host.clone())
                .into();
            data.link_url = facts.url.as_str().into();
            data.link_host = facts.host.as_str().into();
            let target_w = layout.resolved_width(if facts.has_thumbnail() {
                QL_WIDTH_WIDE
            } else {
                QL_WIDTH_MEDIUM
            });
            let content_w = (target_w - 2.0 * PANEL_PAD).max(1.0);
            let desc_lines = description_lines(facts.description.as_deref(), content_w);
            if let Some(desc) = &facts.description {
                data.link_description = desc.as_str().into();
                data.link_desc_lines = i32::from(desc_lines);
            }
            let fav_px = (16.0 * scale.max(1.0)).round() as u32;
            let fav_job = item
                .link_meta
                .as_ref()
                .and_then(|meta| crate::placeholder::pick_link_favicon_path(meta, is_light))
                .map(|(p, explicit)| (p.to_path_buf(), fav_px.clamp(16, 64), is_light, explicit));
            if facts.has_thumbnail() {
                // Page preview thumbnail + optional site favicon beside the domain.
                data.link_thumb = true;
                data.loading = true;
                let dims = facts.image.as_deref().and_then(image_dimensions);
                let spec = BodySpec::LinkThumb(dims, desc_lines);
                let size = panel_size(layout, spec, false);
                let (box_w, box_h) = link_media_box(size, desc_lines, scale);
                let job = LoadJob {
                    generation: 0,
                    kind,
                    path: facts.image.clone(),
                    svg_text: None,
                    favicon: fav_job,
                    box_w,
                    box_h,
                    src_dims: dims,
                };
                (data, spec, false, Some(job))
            } else {
                // Non-preview link: show site favicon beside the domain when available, else globe.
                let job = fav_job.map(|fav| LoadJob {
                    generation: 0,
                    kind,
                    path: None,
                    svg_text: None,
                    favicon: Some(fav),
                    box_w: 64,
                    box_h: 64,
                    src_dims: None,
                });
                (data, BodySpec::LinkCompact(desc_lines), false, job)
            }
        }
        PreviewKind::Secret => {
            let label = item
                .secret_kind
                .map(|k| k.label())
                .unwrap_or("Secret");
            data.type_label = label.into();
            data.secret_is_file =
                item.secret_kind == Some(cloudwind_shelf_core::secrets::SecretKind::ProtectedFile);
            if let Some(custom) = item.custom_title.as_deref() {
                data.title = custom.into();
                data.dims_text = custom.into();
            } else {
                data.title = label.into();
            }
            if let Some((plaintext, remaining, timed)) = revealed_secret {
                let (shown, _) = truncate_chars(plaintext, MAX_PREVIEW_CHARS);
                data.secret_revealed = true;
                data.body_text = shown.into();
                if timed {
                    data.secret_countdown = format_hide_countdown(remaining).into();
                    data.secret_remaining_frac = secret_remaining_fraction(remaining);
                } else {
                    data.secret_countdown = Default::default();
                    data.secret_remaining_frac = 1.0;
                }
                let content_w = (layout.resolved_width(QL_WIDTH_COMPACT) - 2.0 * PANEL_PAD - 32.0).max(40.0);
                let lines = estimate_lines(shown, content_w);
                (data, BodySpec::SecretRevealed(lines), false, None)
            } else {
                data.secret_revealed = false;
                (data, BodySpec::SecretHidden, false, None)
            }
        }
        PreviewKind::File => {
            if let Payload::File { name, size, .. } | Payload::PendingFile { name, size, .. } =
                &item.payload
            {
                let ext = file_extension_badge(name);
                let fam = file_family(&ext);
                if fam == "audio" {
                    data.type_label = "Audio".into();
                } else {
                    data.type_label = "File".into();
                }
                data.title = item.custom_title.as_deref().unwrap_or(name.as_str()).into();
                data.dims_text = ext.as_str().into();
                data.size_text = format_size(*size).into();
                data.file_ext = ext.into();
                data.file_family = fam.into();
            }
            let thumbnail = item.thumb.as_ref().map(|path| {
                let size = panel_size(layout, BodySpec::File, false);
                LoadJob {
                    kind: PreviewKind::Image,
                    path: Some(path.clone()),
                    ..job(None, size, false)
                }
            });
            (data, BodySpec::File, false, thumbnail)
        }
    }
}
