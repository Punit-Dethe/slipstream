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

use cloudwind_shelf_core::{Item, ItemId, Payload};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

use crate::{
    format::{file_extension_badge, file_family, format_size, format_ttl_countdown},
    preview::{
        classify, description_lines, estimate_lines, format_duration, image_dimensions,
        link_facts, link_media_box, looks_like_code_or_markup, media_box, panel_size,
        prepare_preview_text, run_job, truncate_chars, BodySpec, ColorFormats, LoadJob, MediaFacts, PanelSize,
        PreviewKind, PreviewMotion, ShelfLayout, Step, LINK_FAVICON, MAX_EDIT_CHARS,
        MAX_PREVIEW_CHARS, MAX_PREVIEW_LINES, PANEL_PAD, SVG_RENDER_H,
    },
    video_view::{ScrubPhase, VideoView, FOLLOW_DEBOUNCE},
    PreviewColorRow, PreviewData, ShelfWindow,
};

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
    expires_at: Instant,
}

fn format_hide_countdown(remaining: Duration) -> String {
    let secs = remaining.as_secs().max(1);
    format!("Hides in {secs}s")
}

/// A finished load, converted to Slint's pixel buffer on the worker (which is `Send`).
struct Loaded {
    generation: u64,
    buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    media: Option<MediaFacts>,
    markup: Option<String>,
    error: Option<String>,
}

fn finish_job(job: &LoadJob) -> Loaded {
    let result = run_job(job);
    let buffer = result.pixels.map(|px| {
        let (w, h) = (px.width(), px.height());
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(px.as_raw(), w, h);
        drop(px);
        buffer
    });
    Loaded {
        generation: result.generation,
        buffer,
        media: result.media,
        markup: result.markup,
        error: result.error,
    }
}

/// One decode at a time; the newest waiting request replaces older ones.
#[derive(Default)]
struct Loader {
    in_flight: Option<Receiver<Loaded>>,
    queued: Option<LoadJob>,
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
    compositor_backed: Cell<Option<bool>>,
    canvas_hook: RefCell<Option<Rc<dyn Fn()>>>,
    /// Decides whether the header offers "Show in folder" (see `ShelfApi::can_reveal`).
    reveal_filter: RefCell<Option<Rc<dyn Fn(&Item) -> bool>>>,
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
            compositor_backed: Cell::new(None),
            canvas_hook: RefCell::new(None),
            reveal_filter: RefCell::new(None),
            this: this.clone(),
        })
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
            if data.has_image {
                let size = data.image.size();
                size.width as usize * size.height as usize * 4
            } else {
                0
            }
        };
        bytes(&inner.shown) + inner.pending.as_ref().map_or(0, bytes) + self.video.held_bytes()
    }

    /// The preview shows a video (Space plays and pauses it instead of closing the panel).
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

    /// Store an authenticated secret in the 60-second in-memory reveal window and display it
    /// immediately if the preview is open on `item`.
    pub(crate) fn store_revealed_secret(&self, item: &Item, plaintext: String, now: Instant) {
        if !self.inner.borrow().enabled {
            return;
        }
        let open_on_item = {
            let mut inner = self.inner.borrow_mut();
            inner.reveal_cache.retain(|_, entry| entry.expires_at > now);
            inner.reveal_cache.insert(
                item.id.clone(),
                RevealedSecretEntry {
                    text: ZeroizedText(plaintext),
                    expires_at: now + SECRET_REVEAL_WINDOW,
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

    /// Whether `id` currently has an active (unexpired) 60-second reveal window.
    pub(crate) fn is_secret_revealed_at(&self, id: &ItemId, now: Instant) -> bool {
        self.inner
            .borrow()
            .reveal_cache
            .get(id)
            .is_some_and(|entry| entry.expires_at > now)
    }

    /// Update header metadata (renamed title, Kept badge/expiry) when an open secret is edited.
    pub(crate) fn refresh_secret_metadata(&self, item: &Item) {
        let open_on_item = {
            let inner = self.inner.borrow();
            inner.motion.is_open()
                && !inner.editing
                && inner.target.as_ref().is_some_and(|t| t.id == item.id)
        };
        if open_on_item {
            self.show(item);
        }
    }

    /// Advance secret reveal expiry and countdown text to `now` (called by timers and tests).
    pub(crate) fn advance_secret_reveal_at(&self, now: Instant) {
        let Some(window) = self.window.upgrade() else {
            self.reveal_expiry_timer.stop();
            self.reveal_tick_timer.stop();
            return;
        };
        let expired_open_item = {
            let mut inner = self.inner.borrow_mut();
            let had_target_revealed = inner.target.as_ref().is_some_and(|t| {
                inner.shown.kind.as_str() == "secret"
                    && inner.shown.secret_revealed
                    && inner.shown.id.as_str() == t.id.as_str()
            });
            inner.reveal_cache.retain(|_, entry| entry.expires_at > now);
            if had_target_revealed {
                if let Some(target_id) = inner.target.as_ref().map(|t| t.id.clone()) {
                    if let Some(entry) = inner.reveal_cache.get(&target_id) {
                        let remaining = entry.expires_at.saturating_duration_since(now);
                        inner.shown.secret_countdown = format_hide_countdown(remaining).into();
                        window.set_preview(inner.shown.clone());
                        None
                    } else {
                        inner.shown.body_text = Default::default();
                        inner.shown.secret_revealed = false;
                        inner.shown.secret_countdown = Default::default();
                        window.set_preview(inner.shown.clone());
                        inner.target_secret_item.clone()
                    }
                } else {
                    None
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

    /// Arm the single-shot expiry timer for the earliest remaining secret reveal deadline.
    fn arm_reveal_expiry_timer(&self, now: Instant) {
        let next_deadline = self
            .inner
            .borrow()
            .reveal_cache
            .values()
            .map(|entry| entry.expires_at)
            .min();
        match next_deadline {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(now);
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
            body_editable: true,
            media_dims: None,
        };
        let size = panel_size(&layout, spec, false);
        window.set_preview_edit_title(Default::default());
        window.set_preview_edit_body(Default::default());
        window.set_preview_edit_initial_title(Default::default());
        window.set_preview_edit_initial_body(Default::default());
        window.set_preview_edit_confirm_discard(false);
        {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding {
                return;
            }
            inner.generation += 1;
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
                    "Saving encrypts the new value again on this PC.".to_owned(),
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
                Payload::File { .. } | Payload::Hex(_) => (false, String::new(), String::new(), false),
            }
        };

        let existing_image = {
            let inner = self.inner.borrow();
            if inner.shown.id.as_str() == item.id.as_str() && inner.shown.has_image {
                Some(inner.shown.image.clone())
            } else {
                None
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
            editing: true,
            edit_is_new: false,
            edit_body_editable,
            edit_body_notice: edit_body_notice.into(),
            ..PreviewData::default()
        };

        let mut media_dims: Option<(u32, u32)> = None;
        let mut job: Option<LoadJob> = None;

        if !edit_body_editable {
            match kind {
                PreviewKind::Image | PreviewKind::Video | PreviewKind::Svg => {
                    if let Payload::File { name, size, .. } = &item.payload {
                        data.title = name.as_str().into();
                        data.size_text = format_size(*size).into();
                    }
                    let path = file_path(item);
                    if kind == PreviewKind::Image {
                        media_dims = path.as_deref().and_then(image_dimensions);
                    }
                    if let Some(img) = existing_image {
                        data.image = img;
                        data.has_image = true;
                    } else if path.is_some() {
                        let width = layout.panel_width();
                        let content_w = (width - 2.0 * PANEL_PAD).max(1.0);
                        let box_w = (content_w * scale).round() as u32;
                        let box_h = (220.0 * scale).round() as u32;
                        data.loading = true;
                        job = Some(LoadJob {
                            generation: 0,
                            kind,
                            path,
                            svg_text: None,
                            box_w,
                            box_h,
                            src_dims: media_dims,
                        });
                    }
                }
                PreviewKind::Color => {
                    if let Payload::Hex(h) = &item.payload {
                        if let Some(c) = ColorFormats::from_hex(h) {
                            let (r, g, b) = c.rgb;
                            data.swatch = slint::Color::from_argb_u8(c.alpha, r, g, b);
                            data.dims_text = c.hex.into();
                        }
                    }
                }
                PreviewKind::File => {
                    if let Payload::File { name, size, .. } = &item.payload {
                        let ext = file_extension_badge(name);
                        let fam = file_family(&ext);
                        if fam == "audio" {
                            data.type_label = "Audio".into();
                        }
                        data.title = name.as_str().into();
                        data.size_text = format_size(*size).into();
                        data.file_ext = ext.into();
                        data.file_family = fam.into();
                    }
                }
                PreviewKind::Secret => {
                    data.type_label = item.secret_kind.map(|k| k.label()).unwrap_or("Secret").into();
                }
                PreviewKind::Text | PreviewKind::Link => {}
            }
        }

        let spec = BodySpec::Editor {
            body_editable: edit_body_editable,
            media_dims,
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

        {
            let mut inner = self.inner.borrow_mut();
            inner.edit_secret = edit_secret;
            inner.generation += 1;
            let generation = inner.generation;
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
                    let loaded = finish_job(&job);
                    Self::accept_loaded(&mut inner, &window, &layout, loaded);
                } else if inner.loader.in_flight.is_some() {
                    inner.loader.queued = Some(job);
                } else {
                    inner.loader.in_flight = Some(spawn_load(job));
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
        let (mut info, spec, footer, job) = {
            let mut inner = self.inner.borrow_mut();
            if (!inner.enabled && !inner.editing) || inner.shelf_hiding {
                return;
            }
            if kind == PreviewKind::Secret {
                inner.reveal_cache.retain(|_, entry| entry.expires_at > now);
            }
            let now_secs = inner.fixed_now.unwrap_or_else(cloudwind_shelf_core::now_secs);
            let revealed = if kind == PreviewKind::Secret {
                inner.reveal_cache.get(&item.id).map(|entry| {
                    (
                        entry.text.as_str(),
                        entry.expires_at.saturating_duration_since(now),
                    )
                })
            } else {
                None
            };
            build_request(item, kind, rich_kinds, can_edit, &layout, scale, revealed, now_secs)
        };
        if info.can_reveal {
            let filter = self.reveal_filter.borrow().clone();
            if let Some(filter) = filter {
                info.can_reveal = filter(item);
            }
        }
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
            let generation = inner.generation;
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
                        let loaded = finish_job(&job);
                        Self::accept_loaded(&mut inner, &window, &layout, loaded);
                    } else if inner.loader.in_flight.is_some() {
                        inner.loader.queued = Some(job);
                    } else {
                        inner.loader.in_flight = Some(spawn_load(job));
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
            (PreviewKind::Video, Some(path)) => {
                self.video.prepare(&item.id, path, video_box(&layout, scale), video_delay);
            }
            _ => self.video.stop(),
        }
        self.after_change(&window);
        self.sync_reveal_tick_timer();
    }

    /// Upgrade the current image once on demand, using the ordinary preview worker.
    pub(crate) fn sharpen(&self) {
        // At most 25 MiB for the retained RGBA8 raster, and never upscale a source.
        const MAX_ZOOM_SIDE: u32 = 2560;
        let Some(window) = self.window.upgrade() else {
            return;
        };
        {
            let mut inner = self.inner.borrow_mut();
            if inner.pending.is_some() || !inner.shown.active || !inner.shown.has_image {
                return;
            }
            let Some(mut job) = inner.zoom_load.take() else {
                return;
            };
            let (w, h) = media_box(inner.panel, true, window.window().scale_factor());
            let raster = inner.shown.image.size();
            if raster.width.max(raster.height) >= MAX_ZOOM_SIDE
                || job.src_dims.is_some_and(|(w, h)| w <= raster.width && h <= raster.height)
            {
                return;
            }
            job.box_w = w.saturating_mul(4).min(MAX_ZOOM_SIDE);
            job.box_h = h.saturating_mul(4).min(MAX_ZOOM_SIDE);
            job.generation = inner.generation;
            if inner.sync_loading {
                let loaded = finish_job(&job);
                Self::accept_loaded(&mut inner, &window, &read_layout(&window), loaded);
            } else {
                inner.loader.in_flight = Some(spawn_load(job));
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
            inner.motion.close();
            inner.animating = !inner.reduced_motion;
            inner.generation += 1;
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
        self.clear_revealed_secrets();
        let mut inner = self.inner.borrow_mut();
        inner.shelf_hiding = true;
        inner.animating = false;
        inner.pending = None;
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

    /// The shelf's size changed (card size): fit the open panel to it.
    pub(crate) fn relayout(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        {
            let mut inner = self.inner.borrow_mut();
            if inner.shelf_hiding {
                return;
            }
            let Some(target) = inner.target.clone().filter(|_| inner.motion.is_open()) else {
                return;
            };
            let layout = read_layout(&window);
            let size = panel_size(&layout, target.spec, target.footer);
            inner.panel = size;
            inner.motion.resize(size.height);
            inner.animating = !inner.reduced_motion;
            inner.reserve = inner.reserve.max(layout.reserve_for(size));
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
                inner.loader.in_flight = inner.loader.queued.take().map(spawn_load);
                let layout = read_layout(window);
                Self::accept_loaded(inner, window, &layout, loaded);
            }
            Some(Err(TryRecvError::Disconnected)) => {
                inner.loader.in_flight = inner.loader.queued.take().map(spawn_load);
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
            if let Some(buffer) = loaded.buffer {
                let current = inner.shown.image.size();
                if !inner.shown.has_image
                    || buffer.width() > current.width
                    || buffer.height() > current.height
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
        // Release the outgoing raster before the incoming one is installed: never two at once.
        if inner.shown.has_image {
            inner.shown.has_image = false;
            inner.shown.image = Image::default();
            window.set_preview(inner.shown.clone());
        }
        pending.loading = false;
        if let Some(buffer) = loaded.buffer {
            pending.image = Image::from_rgba8(buffer);
            pending.has_image = true;
            crate::perf::mark("preview_pixels");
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
                            body_editable: false,
                            media_dims: Some((media.width, media.height)),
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

fn spawn_load(job: LoadJob) -> Receiver<Loaded> {
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("shelf-preview".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let _ = tx.send(finish_job(&job));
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

/// The largest box (physical px) a video can fill in this shelf's panel: the panel's content
/// width by its tallest media body. The player fits the video's own aspect inside it, so a
/// landscape clip comes out at exactly the width it's shown at.
fn video_box(layout: &ShelfLayout, scale: f32) -> (u32, u32) {
    let tallest = PanelSize {
        width: layout.panel_width(),
        height: layout.max_panel_height(),
    };
    media_box(tallest, true, scale)
}

fn file_path(item: &Item) -> Option<PathBuf> {
    match &item.payload {
        Payload::File { path, .. } => Some(path.clone()),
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

/// The header and body for `item`, how its height is decided, and the decode job if it needs
/// one.
fn build_request(
    item: &Item,
    kind: PreviewKind,
    rich_kinds: (bool, bool),
    can_edit: bool,
    layout: &ShelfLayout,
    scale: f32,
    revealed_secret: Option<(&str, Duration)>,
    now_secs: u64,
) -> (PreviewData, BodySpec, bool, Option<LoadJob>) {
    let mut data = PreviewData {
        active: true,
        id: item.id.as_str().into(),
        kind: kind.as_str().into(),
        type_label: kind.label().into(),
        has_rich: item.has_rich,
        rich_label: format_rich_label(item.has_rich, rich_kinds).into(),
        can_copy: true,
        // Concealed secrets can still open the editor, title only (see `open_edit`).
        can_edit,
        ..PreviewData::default()
    };
    let file_backed = item.kind.is_file_backed();
    if let Payload::File { name, size, .. } = &item.payload {
        data.title = item.custom_title.as_deref().unwrap_or(name.as_str()).into();
        data.size_text = format_size(*size).into();
        data.can_reveal = true;
        data.can_open = true;
    }
    let width = layout.panel_width();
    let content_w = (width - 2.0 * PANEL_PAD).max(1.0);
    let path = file_path(item);
    let job = |src_dims: Option<(u32, u32)>, size: PanelSize, footer: bool| {
        let (box_w, box_h) = if kind == PreviewKind::Svg {
            let w = ((content_w - 24.0).max(1.0) * scale).round() as u32;
            let h = ((SVG_RENDER_H - 24.0) * scale).round() as u32;
            (w, h)
        } else {
            media_box(size, footer, scale)
        };
        LoadJob {
            generation: 0,
            kind,
            path: path.clone(),
            svg_text: None,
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
            data.can_play = true;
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
            let has_title = !data.title.is_empty();
            let size = panel_size(layout, BodySpec::Svg, has_title);
            let mut job = job(None, size, has_title);
            if let Payload::Text(text) = &item.payload {
                let prep = prepare_preview_text(text);
                data.body_text = prep.shown.as_str().into();
                data.text_chunks = chunks_model(&prep.chunks);
                data.size_text = format_size(text.len() as u64).into();
                job.svg_text = Some(text.clone());
                job.path = None;
            }
            (data, BodySpec::Svg, has_title, Some(job))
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
            data.is_code = looks_like_code_or_markup(text);
            data.size_text = format!(
                "{} {}",
                thousands(prep.total_chars),
                if prep.total_chars == 1 { "character" } else { "characters" }
            )
            .into();
            data.dims_text = format!(
                "{} {}",
                thousands(prep.total_lines),
                if prep.total_lines == 1 { "line" } else { "lines" }
            )
            .into();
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
            let mut lines = estimate_lines(&prep.shown, content_w);
            if prep.truncated() {
                lines += 2;
            }
            (data, BodySpec::Text(lines), has_title, None)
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
                data.dims_text = c.hex.clone().into();
                let rows = [
                    ("HEX", c.hex),
                    ("RGB", c.rgb_text),
                    ("CMYK", c.cmyk),
                    ("HSL", c.hsl),
                ]
                .into_iter()
                .map(|(label, value)| PreviewColorRow {
                    label: label.into(),
                    value: value.into(),
                })
                .collect::<Vec<_>>();
                data.color_rows = ModelRc::new(VecModel::from(rows));
            }
            (data, BodySpec::Color, has_title, None)
        }
        PreviewKind::Link => {
            let Some(facts) = link_facts(item) else {
                return (data, BodySpec::LinkCompact(0), false, None);
            };
            data.can_open = true;
            data.dims_text = facts.host.as_str().into();
            data.title = item
                .custom_title
                .clone()
                .or_else(|| facts.title.clone())
                .unwrap_or_else(|| facts.host.clone())
                .into();
            data.link_url = facts.url.as_str().into();
            data.link_host = facts.host.as_str().into();
            let desc_lines = description_lines(facts.description.as_deref(), content_w);
            if let Some(desc) = &facts.description {
                data.link_description = desc.as_str().into();
                data.link_desc_lines = i32::from(desc_lines);
            }
            let image_job = |kind_box: (u32, u32), src_dims: Option<(u32, u32)>| LoadJob {
                generation: 0,
                kind,
                path: facts.image.clone(),
                svg_text: None,
                box_w: kind_box.0,
                box_h: kind_box.1,
                src_dims,
            };
            if facts.has_thumbnail() {
                // A page preview: bounded decode at the panel's width, like an image.
                data.link_thumb = true;
                data.loading = true;
                let dims = facts.image.as_deref().and_then(image_dimensions);
                let spec = BodySpec::LinkThumb(dims, desc_lines);
                let size = panel_size(layout, spec, false);
                let job = image_job(link_media_box(size, desc_lines, scale), dims);
                (data, spec, false, Some(job))
            } else {
                // Only a favicon (or nothing): a small logo beside the title.
                let job = facts.image.as_ref().map(|_| {
                    let side = (LINK_FAVICON * scale).round() as u32;
                    image_job((side, side), None)
                });
                (data, BodySpec::LinkCompact(desc_lines), false, job)
            }
        }
        PreviewKind::Secret => {
            let label = item
                .secret_kind
                .map(|k| k.label())
                .unwrap_or("Secret");
            let kept = item.expires_at.is_none();
            data.type_label = label.into();
            data.secret_kept = kept;
            data.secret_is_file =
                item.secret_kind == Some(cloudwind_shelf_core::secrets::SecretKind::ProtectedFile);
            if let Some(custom) = item.custom_title.as_deref() {
                data.title = custom.into();
                data.dims_text = custom.into();
            } else {
                data.title = label.into();
            }
            data.size_text = if kept {
                "Kept".into()
            } else {
                format_ttl_countdown(item, now_secs)
                    .map(|t| match t.strip_prefix("expires in ") {
                        Some(rest) => format!("Expires in {rest}"),
                        None if t == "expired" => "Expired".to_owned(),
                        None => t,
                    })
                    .unwrap_or_default()
                    .into()
            };
            if let Some((plaintext, remaining)) = revealed_secret {
                let (shown, _) = truncate_chars(plaintext, MAX_PREVIEW_CHARS);
                data.secret_revealed = true;
                data.body_text = shown.into();
                data.secret_countdown = format_hide_countdown(remaining).into();
                let lines = estimate_lines(shown, (content_w - 20.0).max(40.0));
                (data, BodySpec::SecretRevealed(lines), false, None)
            } else {
                data.secret_revealed = false;
                (data, BodySpec::SecretHidden, false, None)
            }
        }
        PreviewKind::File => (data, BodySpec::Text(3), false, None),
    }
}
