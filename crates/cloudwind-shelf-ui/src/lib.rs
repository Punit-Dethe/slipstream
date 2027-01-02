//! Cloudwind shelf UI (Slint).
//!
//! This crate talks to the rest of the app only through [`ShelfApi`] and to the OS only through
//! `cloudwind-platform`.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use cloudwind_platform::{start_drag, ShelfWindowHandle};
#[cfg(target_os = "linux")]
use cloudwind_platform::linux::drag_in_progress;
#[cfg(target_os = "macos")]
use cloudwind_platform::macos::drag_in_progress;
use cloudwind_shelf_core::{
    secrets::SecretKind, suggest_search_filters, CardSize, Category, CategoryId, Counts, Device, DeviceId,
    Item, ItemId, ItemStore, Kind, Lane, Payload, Result, SearchFacets, SearchSuggestion,
    SearchSuggestionAction, SearchToken, SendHandle, SendProgress, SendState, ShelfApi, ShelfEdge,
    ShelfSize, StorageHealth, StorageHealthKind, TransformKind, TypeFilter,
};
pub use slint;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

pub mod adapter;
pub mod code_card;
mod downloads;
mod file_family;
mod locks;
pub mod format;
mod notch_motion;
mod notch_queue;
pub mod perf;
pub mod placeholder;
pub mod preview;
mod preview_view;
pub mod rich_card;
pub mod tab_drop;
mod video_view;
#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub use notch_motion::NotchMotion;
pub use notch_motion::{StatusNotchMotion, STATUS_NOTCH_CLOSE_SECS, STATUS_NOTCH_OPEN_SECS};
pub use notch_queue::{
    batch_progress_permille, NotchAction, NotchEvent, NotchPhase, NotchPresentation,
    StatusNotchScheduler, NOTCH_HOLD, NOTCH_HOVER_RECHECK,
};
#[doc(hidden)]
pub use video_view::{set_player_factory, PlayerFactory};

use adapter::{
    build_category_options, build_device_chips, build_filter_chips, build_search_suggestion_rows,
    build_search_token_chips, build_send_status, build_tab_chips_for_theme,
    category_color_swatch_info, category_swatch_rows, empty_send_status,
    empty_state_copy_with_tokens, item_to_card_data_with_link_previews, virtualized_window,
    ActiveTab, SelectionState, SEND_SUCCESS_LINGER,
};
use format::{drag_payload_for_items, make_category_id};
use placeholder::{ArtSize, ThumbnailCache};

slint::include_modules!();

/// Whether the shelf displays the normal browse/search view, the drag-drop target layout, or
/// the live compact Paste Stack card row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShelfMode {
    #[default]
    Normal,
    Drag,
    Stack,
}

impl From<ShelfMode> for UiShelfMode {
    fn from(m: ShelfMode) -> Self {
        match m {
            ShelfMode::Normal => UiShelfMode::Normal,
            ShelfMode::Drag => UiShelfMode::Drag,
            ShelfMode::Stack => UiShelfMode::Stack,
        }
    }
}

/// Visual theme for the shelf panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    OledDark,
    Light,
}

impl From<ThemeMode> for ShelfTheme {
    fn from(t: ThemeMode) -> Self {
        match t {
            ThemeMode::Dark => ShelfTheme::Dark,
            ThemeMode::OledDark => ShelfTheme::OledDark,
            ThemeMode::Light => ShelfTheme::Light,
        }
    }
}

/// How a toast looks and how long it stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// Neutral information ("Pair your phone to send").
    Info,
    /// Something worked. One word is enough: the user just asked for it.
    Success,
    /// Something failed; stays a little longer.
    Error,
    /// Items were deleted; offers Undo until the toast goes.
    Deleted,
}

impl ToastKind {
    fn id(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Error => "error",
            Self::Deleted => "deleted",
        }
    }

    fn duration(self) -> Duration {
        match self {
            Self::Success => Duration::from_millis(1400),
            Self::Info => Duration::from_millis(2200),
            Self::Error => Duration::from_millis(4000),
            Self::Deleted => UNDO_WINDOW,
        }
    }
}

/// What a finished action says: one word, or the number in front of it for several items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Done {
    Added,
    Saved,
    Removed,
    Deleted,
}

impl Done {
    fn text(self, count: usize) -> String {
        let (one, many) = match self {
            Self::Added => ("Added", "added"),
            Self::Saved => ("Saved", "saved"),
            Self::Removed => ("Removed", "removed"),
            Self::Deleted => ("Deleted", "deleted"),
        };
        if count > 1 {
            format!("{count} {many}")
        } else {
            one.to_owned()
        }
    }
}

/// How long a delete can be undone. The items stay in the store (hidden) until then.
pub const UNDO_WINDOW: Duration = Duration::from_secs(5);

/// Hide Ctrl+1..9 (`⌘1..9` on macOS) card number badges until the shortcut modifier is held.
/// Set to `false` to revert to always showing the badges while the shelf is open.
pub const HIDE_PICK_HINTS_UNTIL_MODIFIER: bool = true;

/// How long the brief "Copied" confirmation pill stays on a card after copying.
const COPIED_FLASH_DURATION: Duration = Duration::from_millis(650);

/// Snapshot of the primary shortcut modifier (`Ctrl` on Windows/Linux, `Cmd` on macOS) and digits
/// `1..=9` sampled from the OS while the shelf is open or drag-hovered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PickKeySample {
    /// True when the primary shortcut modifier is held alone (without Alt/Option or secondary mod).
    pub modifier: bool,
    /// Bitmask of currently pressed digits `1..=9` (bit 0 = '1', ..., bit 8 = '9').
    pub digits: u16,
}

impl PickKeySample {
    /// Returns the first 1-based digit (`1..=9`) that transitioned from up to down while
    /// `self.modifier` is held.
    pub fn newly_pressed_digit(self, previous: Self) -> Option<u8> {
        if !self.modifier {
            return None;
        }
        let rising = self.digits & !previous.digits;
        if rising == 0 {
            return None;
        }
        let bit = rising.trailing_zeros() as u8;
        (bit < 9).then_some(bit + 1)
    }
}

/// Number of card rows kept in Rust RAM around the visible viewport.
const CARD_WINDOW_SIZE: usize = 48;
/// Margin kept ahead of/behind the viewport before fetching a new SQLite page.
const CARD_WINDOW_MARGIN: usize = 16;
/// Cards beyond the instantiated slice (visible + overscan) whose artwork is prefetched and kept.
/// Artwork further away is released, so card rasters are bounded by the window, not by scrolling
/// history (docs/perf/J-scroll-memory.md).
const ARTWORK_MARGIN: usize = 2;
/// Scroll rest after which the store's page cache is given back. Deep OFFSET pages fill SQLite's
/// cache (up to 2 MiB) the further the row is scrolled; the next page reads from the OS cache.
const SCROLL_REST: Duration = Duration::from_millis(1000);

static NEXT_CONTROLLER_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SEND_BATCH_ID: AtomicU64 = AtomicU64::new(1);

type ShelfEventSink = (
    Weak<RefCell<ControllerState>>,
    slint::Weak<ShelfWindow>,
    Arc<AtomicBool>,
);

thread_local! {
    static SHELF_EVENT_SINKS: RefCell<HashMap<u64, ShelfEventSink>> =
        RefCell::new(HashMap::new());
}

fn schedule_shelf_events(controller_id: u64, pending: &Arc<AtomicBool>) {
    if pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let posted = Arc::clone(pending);
    if slint::invoke_from_event_loop(move || drain_shelf_events(controller_id, posted)).is_err() {
        pending.store(false, Ordering::Release);
    }
}

fn drain_shelf_events(controller_id: u64, pending: Arc<AtomicBool>) {
    // Publish an idle wake flag before draining. Events racing with the drain can post
    // another callback, preserving notifications that arrive after the channel is empty.
    pending.store(false, Ordering::Release);
    let entry = SHELF_EVENT_SINKS.with(|sinks| sinks.borrow().get(&controller_id).cloned());
    let Some((state, window, current)) = entry else {
        return;
    };
    if !Arc::ptr_eq(&pending, &current) {
        return;
    }
    let (Some(state_rc), Some(window)) = (state.upgrade(), window.upgrade()) else {
        return;
    };
    let store_changed = {
        let mut state = state_rc.borrow_mut();
        let Some(events) = &state.open_events else {
            return;
        };
        const MAX_BATCH: usize = 512;
        let store: Vec<_> = events.store.try_iter().take(MAX_BATCH).collect();
        let devices = events.devices.try_iter().take(MAX_BATCH).count();
        if !store.is_empty() {
            state.apply_store_events(&window, &store);
        }
        if devices != 0 {
            state.sync_devices(&window);
        }
        state.drain_async_thumbs();
        state.request_visible_shared_thumbs();
        if store.len() == MAX_BATCH || devices == MAX_BATCH {
            schedule_shelf_events(controller_id, &pending);
        }
        !store.is_empty()
    };
    if store_changed {
        ControllerState::sync_drop_reconcile_timer(&state_rc);
    }
}

struct OpenShelfEvents {
    wake: cloudwind_shelf_core::EventWake,
    store: std::sync::mpsc::Receiver<cloudwind_shelf_core::ShelfEvent>,
    devices: std::sync::mpsc::Receiver<()>,
}

type SendNoticeHook = Rc<dyn Fn(StatusNotice, &str)>;
type SendBatchHook = Rc<dyn Fn(NotchEvent)>;

/// One send that just started, or didn't.
pub struct StartedSend {
    pub device: DeviceId,
    pub alias: String,
    pub result: Result<SendHandle>,
}

struct TrackedSend {
    handle: SendHandle,
    alias: String,
    items: Option<SentItems>,
}

/// What a send was made of, to do it once more. Files dropped straight from another program
/// have none.
#[derive(Clone)]
struct SentItems {
    device: DeviceId,
    alias: String,
    ids: Vec<ItemId>,
    unlocked: bool,
}

#[derive(Clone)]
struct SendFailure {
    status: SendStatusData,
    item: Option<ItemId>,
    /// Every failed send so far; empty as soon as one of them can't be repeated in full.
    retry: Vec<SentItems>,
}

impl SendFailure {
    /// `partly_sent`: some of its items arrived, so sending all of them again would leave
    /// copies on the other device.
    fn new(
        before: Option<SendFailure>,
        mut status: SendStatusData,
        items: Option<SentItems>,
        partly_sent: bool,
    ) -> Self {
        let item = items.as_ref().and_then(|sent| sent.ids.first().cloned());
        let retry = match (before.map(|failure| failure.retry), items) {
            (_, None) => Vec::new(),
            _ if partly_sent => Vec::new(),
            (None, Some(sent)) => vec![sent],
            (Some(mut retry), Some(sent)) => {
                let known = retry
                    .iter()
                    .any(|old| old.device == sent.device && old.ids == sent.ids);
                if !retry.is_empty() && !known {
                    retry.push(sent);
                }
                retry
            }
        };
        status.can_retry = !retry.is_empty();
        Self {
            status,
            item,
            retry,
        }
    }
}

#[derive(Default)]
struct SendQueue {
    pending: VecDeque<TrackedSend>,
    completed: usize,
    delivered: u32,
    failed: u32,
    completed_bytes: u64,
    batch_id: Option<String>,
    batch_total_items: u32,
    target: Option<String>,
    failure: Option<SendFailure>,
    waiting: bool,
    wait_polls: u32,
    /// How many devices the whole queue, one drop on several of them, goes to. 0 otherwise.
    spread: usize,
    /// How many of them got it.
    reached: u32,
}

impl SendQueue {
    /// Who the queue goes to, in words, when that isn't one device.
    fn devices_label(count: usize) -> String {
        format!("{count} devices")
    }

}

/// Duration of each half of the pill-row staggered swap (fade-out phase, then fade-in phase).
/// Matches `pill-stagger-opacity` in `ui/app.slint` (160 ms total per phase, 20 ms stagger).
pub const PILL_SWAP_PHASE_MS: f32 = 160.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PillPhase {
    Idle,
    FadeOut,
    FadeIn,
}

struct PillSwap {
    showing_filters: bool,
    target_filters: bool,
    phase: PillPhase,
    elapsed_ms: f32,
    last_tick: Option<Instant>,
}

impl Default for PillSwap {
    fn default() -> Self {
        Self {
            showing_filters: false,
            target_filters: false,
            phase: PillPhase::Idle,
            elapsed_ms: PILL_SWAP_PHASE_MS,
            last_tick: None,
        }
    }
}

impl PillSwap {
    /// Request a transition to `target_filters`. Returns `true` if a timer should drive frames.
    fn request(&mut self, target_filters: bool, reduced_motion: bool) -> bool {
        if reduced_motion {
            self.snap_to(target_filters);
            return false;
        }
        if self.target_filters == target_filters
            && (self.phase == PillPhase::Idle || self.phase == PillPhase::FadeIn)
        {
            return self.phase != PillPhase::Idle;
        }
        self.target_filters = target_filters;
        match self.phase {
            PillPhase::Idle => {
                if self.showing_filters == target_filters {
                    return false;
                }
                self.phase = PillPhase::FadeOut;
                self.elapsed_ms = 0.0;
            }
            PillPhase::FadeOut => {
                if self.showing_filters == target_filters {
                    // User reversed mid fade-out: fade the current set smoothly back in.
                    self.phase = PillPhase::FadeIn;
                    self.elapsed_ms =
                        (PILL_SWAP_PHASE_MS - self.elapsed_ms).clamp(0.0, PILL_SWAP_PHASE_MS);
                }
            }
            PillPhase::FadeIn => {
                if self.showing_filters != target_filters {
                    // User reversed mid fade-in: fade the current set smoothly back out.
                    self.phase = PillPhase::FadeOut;
                    self.elapsed_ms =
                        (PILL_SWAP_PHASE_MS - self.elapsed_ms).clamp(0.0, PILL_SWAP_PHASE_MS);
                }
            }
        }
        self.last_tick = Some(Instant::now());
        true
    }

    fn snap_to(&mut self, showing_filters: bool) {
        self.showing_filters = showing_filters;
        self.target_filters = showing_filters;
        self.phase = PillPhase::Idle;
        self.elapsed_ms = PILL_SWAP_PHASE_MS;
        self.last_tick = None;
    }

    /// Advance by `dt_ms`. Returns `(swapped_visible_set, still_running)`.
    fn advance(&mut self, dt_ms: f32) -> (bool, bool) {
        if self.phase == PillPhase::Idle {
            return (false, false);
        }
        self.elapsed_ms += dt_ms.max(0.0);
        match self.phase {
            PillPhase::FadeOut => {
                if self.elapsed_ms >= PILL_SWAP_PHASE_MS {
                    let overflow = (self.elapsed_ms - PILL_SWAP_PHASE_MS).min(PILL_SWAP_PHASE_MS);
                    self.showing_filters = self.target_filters;
                    self.phase = PillPhase::FadeIn;
                    self.elapsed_ms = overflow;
                    if self.elapsed_ms >= PILL_SWAP_PHASE_MS {
                        self.phase = PillPhase::Idle;
                        self.last_tick = None;
                        return (true, false);
                    }
                    (true, true)
                } else {
                    (false, true)
                }
            }
            PillPhase::FadeIn => {
                if self.elapsed_ms >= PILL_SWAP_PHASE_MS {
                    self.elapsed_ms = PILL_SWAP_PHASE_MS;
                    self.phase = PillPhase::Idle;
                    self.last_tick = None;
                    (false, false)
                } else {
                    (false, true)
                }
            }
            PillPhase::Idle => (false, false),
        }
    }

    fn apply(&self, window: &ShelfWindow, tab_count: usize, filter_count: usize) {
        window.set_pill_showing_filters(self.showing_filters);
        window.set_pill_fading_out(self.phase == PillPhase::FadeOut);
        let progress = if self.phase == PillPhase::Idle {
            1.0
        } else {
            (self.elapsed_ms / PILL_SWAP_PHASE_MS).clamp(0.0, 1.0)
        };
        window.set_pill_phase_progress(progress);
        let anim_count = if self.showing_filters {
            filter_count
        } else {
            tab_count + 2
        };
        window.set_pill_anim_count(anim_count.max(1) as i32);
    }
}

/// A Quick Send drop of one or more concealed secrets waiting for drop-time OS authentication.
/// Something dropped on "More", until its device is picked.
enum PendingPick {
    Cards(Vec<ItemId>),
    Host(Box<dyn FnOnce(Vec<(DeviceId, String)>) -> Vec<StartedSend>>),
}

enum PendingSecretDrop {
    QuickSend {
        devices: Vec<(DeviceId, String)>,
        item_ids: Vec<ItemId>,
    },
}

/// One item waiting out the Undo window.
struct PendingDelete {
    item: Item,
    place: Option<String>,
    /// When `true`, deleting a categorized item from "All" (History) only hides it from
    /// "All" while keeping it inside its categories.
    hide_from_history_only: bool,
    /// When `Some(cat)`, deleting an item that belongs to multiple categories while viewing
    /// `cat` removes it only from `cat` (keeping it in its other categories).
    remove_from_category_only: Option<CategoryId>,
}

struct ControllerState {
    downloads: downloads::Downloads,
    locks: locks::Locks,
    api: Arc<dyn ShelfApi>,
    clock: Box<dyn Fn() -> u64>,
    active_tab: ActiveTab,
    search_query: String,
    search_tokens: Vec<SearchToken>,
    search_suggestions: Vec<SearchSuggestion>,
    search_suggestions_open: bool,
    search_facets_cache: Option<SearchFacets>,
    /// Icons of the apps among the suggestions, by name, while suggestions are shown.
    suggestion_icons: HashMap<String, Option<Arc<[u8]>>>,
    filter_mode: bool,
    type_filter: Option<TypeFilter>,
    // Cached present `TypeFilter`s for `active_tab`. Invalidated on tab change and store mutations.
    present_types_cache: Option<(ActiveTab, Vec<TypeFilter>)>,
    reduced_motion: bool,
    pill_swap: PillSwap,
    pill_timer: Timer,
    /// Restarted on every visible-range change; fires once scrolling has rested ([`SCROLL_REST`]).
    scroll_rest: Timer,
    total_items: usize,
    window_offset: usize,
    window_items: Vec<Item>,
    visible_model: Rc<VecModel<CardData>>,
    visible_ids: Vec<ItemId>,
    visible_bound: bool,
    visible_dirty: bool,
    visible_time_minute: u64,
    tabs_model: Rc<VecModel<TabChipData>>,
    tabs_bound: bool,
    cached_counts: Option<Counts>,
    ordered_selected_cache: Option<Vec<ItemId>>,
    categories: Vec<Category>,
    first_visible: usize,
    visible_count: usize,
    selection: SelectionState,
    thumbs: ThumbnailCache,
    rich_cache: rich_card::RichPreviewCache,
    /// Absolute card range whose artwork is kept: the Slint slice plus [`ARTWORK_MARGIN`].
    artwork_range: std::ops::Range<usize>,
    selected_device: Option<DeviceId>,
    /// What Quick Send opens into: the device used last, the others that can take a send, the rest.
    drop_devices: Vec<Device>,
    /// The drag is over Quick Send and its devices are out.
    send_open: bool,
    /// Ends the look at how a dropped card's send is going.
    send_queue: SendQueue,
    poll_timer: Timer,
    // Returns the shelf to its normal state shortly after a send succeeds.
    send_clear_timer: Timer,
    // Host hook run whenever the send status goes away (auto-clear or dismiss).
    // Host hook run once when a transfer finishes successfully, with the target's name.
    on_send_notice: Option<SendNoticeHook>,
    // Host hook receiving structured single and batch send notch events.
    on_send_batch: Option<SendBatchHook>,
    timestamp_timer: Timer,
    /// 1 s ticker active ONLY while the shelf is open and at least one secret is unlocked.
    secret_tick_timer: Timer,
    /// 2 s drop-file existence check active ONLY while the shelf is open and Drop has items.
    drop_reconcile_timer: Timer,
    open_events: Option<OpenShelfEvents>,
    saving: HashSet<ItemId>,
    secret_in_flight: bool,
    /// A reveal in flight was started by "Edit secret": open the editor instead of the
    /// 60 s reveal when it succeeds.
    pending_secret_edit: Option<ItemId>,
    /// A category or Quick Send drop of locked concealed secret(s) awaiting drop-time OS auth.
    pending_secret_drop: Option<PendingSecretDrop>,
    pending_pick: Option<PendingPick>,
    toast_timer: Timer,
    deferred_toast: Cell<Option<(ToastKind, String)>>,
    // Deleted item batches waiting out the Undo window (LIFO stack): hidden from the shelf,
    // removed from the store (or hidden from All) when the window ends or the shelf hides.
    pending_delete: Vec<Vec<PendingDelete>>,
    undo_timer: Timer,
    suspended: bool,
    dragging: bool,
    // The card being dragged (set while `dragging`), for drops onto a tab pill.
    drag_item: Option<Item>,
    // Everything the drag carries: the multi-selection (on-screen order) or just `drag_item`.
    drag_ids: Vec<ItemId>,
    // Smooth 140 ms fade-in/out driver for the in-shelf Quick Send box (F1).
    card_send_motion: Rc<notch_motion::CardSendMotion>,
    pulse_timer: Timer,
    theme: ThemeMode,
    /// Whether stored link previews (OG artwork, favicons, fetched titles) are displayed.
    link_previews_enabled: bool,
    // The preview panel (src/preview_view.rs). It never borrows this state.
    preview: Rc<preview_view::PreviewView>,
    // Shared Paste Stack state machine (also read/mutated by the native host when armed).
    paste_stack: Arc<std::sync::Mutex<cloudwind_shelf_core::PasteStack>>,
    /// True while the shelf is rendering the live compact Paste Stack card row (`ShelfMode::Stack`).
    stack_view_active: bool,
    /// Front card that just left `paste_stack` on a confirmed paste, held visually at slot 0 for
    /// ~150 ms so it visibly lifts and fades out one at a time (skipped under reduced motion).
    stack_exiting: Option<Item>,
    stack_exit_timer: Timer,
    stack_exit_finish_cb: Option<Box<dyn FnOnce()>>,
    /// Tracks queued IDs already shown in stack view so newly copied items animate in smoothly.
    stack_known_ids: Vec<ItemId>,
    stack_arrive_timer: Timer,
    // Both clicks must use the same Shift modifier so a range selection after a plain click
    // does not copy the card.
    last_card_click: Option<(ItemId, Instant, bool)>,
    double_click_interval: Duration,
    copied_flash_timer: Timer,
}

impl ControllerState {
    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn card_bg_rgb(&self) -> (u8, u8, u8) {
        if self.theme == ThemeMode::Light {
            (255, 255, 255)
        } else {
            (26, 26, 28)
        }
    }

    fn invalidate_present_types(&mut self) {
        self.present_types_cache = None;
        self.search_facets_cache = None;
    }

    fn invalidate_search_facets(&mut self) {
        self.search_facets_cache = None;
    }

    fn pending_delete_ids(&self) -> Vec<ItemId> {
        let active_tab = &self.active_tab;
        self.pending_delete
            .iter()
            .flat_map(|batch| {
                batch
                    .iter()
                    .filter(move |p| Self::pending_hides_in_tab(p, active_tab))
                    .map(|p| p.item.id.clone())
            })
            .collect()
    }

    fn pending_hides_in_tab(p: &PendingDelete, tab: &ActiveTab) -> bool {
        if p.hide_from_history_only {
            *tab == ActiveTab::History
        } else if let Some(ref cat) = p.remove_from_category_only {
            matches!(tab, ActiveTab::Category(active) if active == cat.as_str())
        } else {
            true
        }
    }

    fn pending_delete_count(&self) -> usize {
        self.pending_delete.iter().map(Vec::len).sum()
    }

    fn pending_all_hide_from_history(&self) -> bool {
        !self.pending_delete.is_empty()
            && self
                .pending_delete
                .iter()
                .flatten()
                .all(|p| p.hide_from_history_only)
    }

    fn pending_all_remove_from_category(&self) -> bool {
        !self.pending_delete.is_empty()
            && self
                .pending_delete
                .iter()
                .flatten()
                .all(|p| p.remove_from_category_only.is_some())
    }

    fn is_pending_hidden_in_tab(&self, id: &ItemId, tab: &ActiveTab) -> bool {
        self.pending_delete.iter().any(|batch| {
            batch
                .iter()
                .any(|p| &p.item.id == id && Self::pending_hides_in_tab(p, tab))
        })
    }

    fn active_filter(&self) -> Option<cloudwind_shelf_core::LibraryFilter> {
        self.active_tab.to_filter_with_tokens(
            self.type_filter,
            &self.search_tokens,
            &self.search_query,
            Some(self.now()),
        )
    }

    fn sync_search_tokens_ui(&self, window: &ShelfWindow) {
        let chips = build_search_token_chips(&self.search_tokens);
        window.set_search_tokens(ModelRc::new(VecModel::from(chips)));
    }

    fn dismiss_search_suggestions(&mut self, window: &ShelfWindow) {
        self.search_suggestions_open = false;
        self.search_suggestions.clear();
        self.suggestion_icons = HashMap::new();
        window.set_search_suggestions_open(false);
        window.set_search_suggestion_index(0);
        window.set_search_suggestion_navigated(false);
        window.set_search_suggestions(ModelRc::default());
    }

    /// Recompute inline Power Search suggestions for the current draft + active tokens.
    /// When `open_if_empty` is `true`, surfaces contextual next-step facets even when the text
    /// input is empty (e.g. immediately after promoting a chip or pressing Down).
    fn refresh_search_suggestions(&mut self, window: &ShelfWindow, open_if_empty: bool) {
        let draft = self.search_query.trim();
        if draft.is_empty() && !open_if_empty {
            self.dismiss_search_suggestions(window);
            return;
        }
        // Never show suggestions for explicit legacy `type:<kind>` syntax.
        if draft
            .split_whitespace()
            .next()
            .is_some_and(|w| w.to_ascii_lowercase().starts_with("type:"))
        {
            self.dismiss_search_suggestions(window);
            return;
        }
        if self.search_facets_cache.is_none() {
            let scoped = self
                .active_tab
                .to_filter_with_tokens(self.type_filter, &self.search_tokens, "", Some(self.now()))
                .unwrap_or_else(|| cloudwind_shelf_core::LibraryFilter {
                    tab: self.active_tab.to_library_tab(),
                    now: Some(self.now()),
                    ..Default::default()
                });
            let computed = self
                .api
                .store()
                .try_search_facets(&scoped)
                .unwrap_or_default();
            self.search_facets_cache = Some(computed);
        }
        let facets = self.search_facets_cache.as_ref().unwrap();
        let active_cat = match &self.active_tab {
            ActiveTab::Category(id) => Some(CategoryId(id.clone())),
            _ => None,
        };
        // Include any active Grid type pill as a virtual Kind token so we never suggest a
        // conflicting Type chip.
        let mut effective_tokens = self.search_tokens.clone();
        if let Some(tf) = self.type_filter {
            if !effective_tokens
                .iter()
                .any(|t| matches!(t, SearchToken::Kind(_)))
            {
                effective_tokens.push(SearchToken::Kind(tf));
            }
        }
        let suggestions = suggest_search_filters(
            draft,
            &effective_tokens,
            facets,
            &self.categories,
            active_cat.as_ref(),
            5,
        );
        let open = !suggestions.is_empty();
        let now = self.now();
        let rows = build_search_suggestion_rows(&suggestions, &self.search_query, |app| {
            let icon = self
                .suggestion_icons
                .entry(app.to_owned())
                .or_insert_with(|| {
                    let of_app = |item: &Item| {
                        let source = item.origin.app.as_ref()?;
                        source.icon_png.clone().filter(|_| source.name == app)
                    };
                    self.window_items.iter().find_map(of_app).or_else(|| {
                        let filter = ActiveTab::History.to_filter_with_tokens(
                            None,
                            &[SearchToken::App(app.to_owned())],
                            "",
                            Some(now),
                        )?;
                        let newest = self.api.store().try_list_filtered(&filter, 1, 0).ok()?;
                        newest.first().and_then(of_app)
                    })
                });
            icon.as_ref().and_then(|png| self.thumbs.icon_now(png))
        });
        self.search_suggestions = suggestions;
        self.search_suggestions_open = open;
        window.set_search_suggestions(ModelRc::new(VecModel::from(rows)));
        window.set_search_suggestion_index(0);
        window.set_search_suggestion_navigated(false);
        window.set_search_suggestions_open(open);
    }

    /// Add or replace a filter chip of the same facet dimension, clear the typed draft fragment,
    /// invalidate cached facets, and open contextual next-step suggestions.
    fn add_search_token(&mut self, window: &ShelfWindow, token: SearchToken, show_next: bool) {
        self.search_tokens
            .retain(|existing| existing.facet_kind() != token.facet_kind());
        if let SearchToken::Kind(tf) = token {
            self.type_filter = Some(tf);
        }
        self.search_tokens.push(token);
        self.search_query.clear();
        window.set_search_query("".into());
        refresh_search_jump(window, "");
        self.invalidate_search_facets();
        self.sync_search_tokens_ui(window);
        self.first_visible = 0;
        self.reload_items_only(window);
        self.refresh_search_suggestions(window, show_next);
    }

    fn remove_search_token_by_id(&mut self, window: &ShelfWindow, chip_id: &str) {
        let Some(pos) = self
            .search_tokens
            .iter()
            .position(|t| t.chip_id() == chip_id)
        else {
            return;
        };
        let removed = self.search_tokens.remove(pos);
        if matches!(removed, SearchToken::Kind(_)) {
            self.type_filter = None;
        }
        self.invalidate_search_facets();
        self.sync_search_tokens_ui(window);
        self.first_visible = 0;
        self.reload_items_only(window);
        if !self.search_query.trim().is_empty() || !self.search_tokens.is_empty() {
            self.refresh_search_suggestions(window, !self.search_tokens.is_empty());
        } else {
            self.dismiss_search_suggestions(window);
        }
    }

    fn pop_search_token(&mut self, window: &ShelfWindow) {
        let Some(removed) = self.search_tokens.pop() else {
            return;
        };
        if matches!(removed, SearchToken::Kind(_)) {
            self.type_filter = None;
        }
        self.invalidate_search_facets();
        self.sync_search_tokens_ui(window);
        self.first_visible = 0;
        self.reload_items_only(window);
        if !self.search_tokens.is_empty() {
            self.refresh_search_suggestions(window, true);
        } else {
            self.dismiss_search_suggestions(window);
        }
    }

    fn clear_search_and_tokens(&mut self, window: &ShelfWindow) {
        let had_kind_token = self
            .search_tokens
            .iter()
            .any(|t| matches!(t, SearchToken::Kind(_)));
        self.search_query.clear();
        self.search_tokens.clear();
        if had_kind_token && !self.filter_mode {
            self.type_filter = None;
        }
        self.invalidate_search_facets();
        window.set_search_query("".into());
        refresh_search_jump(window, "");
        self.sync_search_tokens_ui(window);
        self.dismiss_search_suggestions(window);
        self.first_visible = 0;
        self.reload_items_only(window);
    }

    /// Context recovery (`Ctrl+G` / `Cmd+G` / "Show in All"): clear active search & filters,
    /// jump to the card's chronological position in History / Quick Send / its category, and
    /// return the target index so the caller can scroll & focus after releasing the state borrow.
    fn show_in_context(&mut self, window: &ShelfWindow, id_hint: Option<&ItemId>) -> Option<usize> {
        let target_item = if let Some(id) = id_hint {
            self.api.store().try_get(id).ok().flatten()
        } else {
            self.item_at_loaded(self.selection.focused_index)
        };
        let item = target_item?;
        let dest_tab = match item.lane {
            Lane::QuickSend => ActiveTab::QuickSend,
            Lane::Clipboard if !item.hidden_from_history => ActiveTab::History,
            Lane::Clipboard | Lane::Locked => item
                .all_categories()
                .into_iter()
                .next()
                .map(|c| ActiveTab::Category(c.0))
                .unwrap_or(ActiveTab::History),
        };
        if dest_tab != self.active_tab {
            self.active_tab = dest_tab;
            self.invalidate_present_types();
        } else {
            self.invalidate_search_facets();
        }
        self.type_filter = None;
        self.search_query.clear();
        self.search_tokens.clear();
        window.set_search_query("".into());
        refresh_search_jump(window, "");
        self.sync_search_tokens_ui(window);
        self.dismiss_search_suggestions(window);

        let dest_filter = cloudwind_shelf_core::LibraryFilter {
            tab: self.active_tab.to_library_tab(),
            now: Some(self.now()),
            ..Default::default()
        };
        let exclude = self.pending_delete_ids();
        let target_index = self
            .api
            .store()
            .try_card_index(&dest_filter, &item.id, &exclude)
            .ok()
            .flatten()
            .unwrap_or(0);
        self.first_visible = target_index.saturating_sub(1);
        self.reload_items_only(window);
        self.selection.clear();
        self.selection.selected.insert(item.id.clone());
        self.selection.focused_index = target_index;
        self.selection.anchor_index = Some(target_index);
        self.invalidate_selection_order();
        self.sync_visible_cards(window);
        Some(target_index)
    }

    fn window_end(&self) -> usize {
        self.window_offset + self.window_items.len()
    }

    fn item_at(&self, index: usize) -> Option<&Item> {
        let rel = index.checked_sub(self.window_offset)?;
        self.window_items.get(rel)
    }

    fn ensure_window_covers(&mut self, start: usize, end: usize) -> bool {
        if start == end || (start >= self.window_offset && end <= self.window_end()) {
            return true;
        }
        let Some(filter) = self.active_filter() else {
            return false;
        };
        let offset = start.saturating_sub(CARD_WINDOW_MARGIN);
        let limit = CARD_WINDOW_SIZE.max(end - offset);
        let exclude = self.pending_delete_ids();
        match self
            .api
            .store()
            .try_list_cards_window(&filter, limit, offset, &exclude)
        {
            Ok(items) if offset + items.len() >= end => {
                self.window_offset = offset;
                self.window_items = items;
                true
            }
            _ => false,
        }
    }

    fn item_at_loaded(&self, index: usize) -> Option<Item> {
        if index >= self.total_items {
            return None;
        }
        if let Some(item) = self.item_at(index) {
            return Some(item.clone());
        }
        // Focus or preview can request an offscreen item before the viewport moves.
        // Keep the page that backs the current Slint rows available to thumbnail updates.
        let filter = self.active_filter()?;
        self.api
            .store()
            .try_list_cards_window(&filter, 1, index, &self.pending_delete_ids())
            .ok()?
            .into_iter()
            .next()
    }

    /// Fetch the full stored row (never the 1,024-byte `CARD_COLS` stub) plus zero-blob rich
    /// format kinds `(has_html, has_rtf)` for the preview panel.
    fn full_item_for_preview(&self, id: &ItemId) -> Option<(Item, (bool, bool))> {
        let item = self.api.with_readable_file(self.api.store().get(id)?);
        // If a Drop file was deleted externally from File Explorer, reconcile immediately so
        // it disappears cleanly instead of opening a broken preview.
        if item.lane == Lane::QuickSend {
            if let Payload::File { path, .. } = &item.payload {
                if matches!(path.try_exists(), Ok(false)) {
                    self.api.reconcile_drops();
                    if self.api.store().get(id).is_none() {
                        return None;
                    }
                }
            }
        }
        let rich_kinds = if item.has_rich && item.kind != Kind::Link {
            self.api.store().rich_format_kinds(&item.id)
        } else {
            (false, false)
        };
        Some((item, rich_kinds))
    }

    fn full_item_for_preview_at(&self, index: usize) -> Option<(Item, (bool, bool))> {
        let stub = self.item_at_loaded(index)?;
        self.full_item_for_preview(&stub.id)
    }

    fn index_of_id(&self, id: &ItemId) -> Option<usize> {
        if let Some(rel) = self.window_items.iter().position(|it| &it.id == id) {
            return Some(self.window_offset + rel);
        }
        let filter = self.active_filter()?;
        let exclude = self.pending_delete_ids();
        self.api
            .store()
            .try_card_index(&filter, id, &exclude)
            .ok()
            .flatten()
    }

    fn item_by_id(&self, id: &ItemId) -> Option<Item> {
        if let Some(it) = self.window_items.iter().find(|it| &it.id == id) {
            return Some(it.clone());
        }
        self.api.store().try_get_card(id).ok().flatten()
    }

    fn contains_item_id(&self, id: &ItemId) -> bool {
        if self.window_items.iter().any(|it| &it.id == id) {
            return true;
        }
        let Some(filter) = self.active_filter() else {
            return false;
        };
        let exclude = self.pending_delete_ids();
        self.api
            .store()
            .try_card_index(&filter, id, &exclude)
            .ok()
            .flatten()
            .is_some()
    }

    fn ids_in_range(&self, lo: usize, hi: usize) -> Vec<ItemId> {
        if lo > hi || lo >= self.total_items {
            return Vec::new();
        }
        let hi = hi.min(self.total_items - 1);
        if lo >= self.window_offset && hi < self.window_end() {
            return self.window_items[lo - self.window_offset..=hi - self.window_offset]
                .iter()
                .map(|it| it.id.clone())
                .collect();
        }
        let Some(filter) = self.active_filter() else {
            return Vec::new();
        };
        let exclude = self.pending_delete_ids();
        self.api
            .store()
            .try_list_card_ids(&filter, hi - lo + 1, lo, &exclude)
            .unwrap_or_default()
    }

    fn invalidate_selection_order(&mut self) {
        self.ordered_selected_cache = None;
    }

    /// Explicit selections in on-screen order (cached until selection or filter changes).
    fn explicit_selected_in_order(&mut self) -> Vec<ItemId> {
        if self.selection.selected.is_empty() {
            return Vec::new();
        }
        if let Some(cached) = &self.ordered_selected_cache {
            return cached.clone();
        }
        // Fast path: if every selected ID sits in the loaded window, no SQL query is needed.
        let in_window: Vec<ItemId> = self
            .window_items
            .iter()
            .filter(|it| self.selection.selected.contains(&it.id))
            .map(|it| it.id.clone())
            .collect();
        let ordered = if in_window.len() == self.selection.selected.len() {
            in_window
        } else if let Some(filter) = self.active_filter() {
            let exclude = self.pending_delete_ids();
            let all_ids = self
                .api
                .store()
                .try_list_card_ids(&filter, usize::MAX, 0, &exclude)
                .unwrap_or_default();
            all_ids
                .into_iter()
                .filter(|id| self.selection.selected.contains(id))
                .collect()
        } else {
            Vec::new()
        };
        self.ordered_selected_cache = Some(ordered.clone());
        ordered
    }

    fn ordered_selected_ids(&mut self) -> Vec<ItemId> {
        let mut out = self.explicit_selected_in_order();
        if out.is_empty() {
            if let Some(focused) = self.item_at_loaded(self.selection.focused_index) {
                out.push(focused.id);
            }
        }
        out
    }

    /// Make the card at `index` the whole selection (arrow keys keep focus and selection
    /// together). A card outside the loaded window keeps just the focus.
    fn select_single(&mut self, index: usize) {
        self.selection.clear();
        if let Some(item) = self.item_at_loaded(index) {
            self.selection.select_only(index, item.id);
        }
        self.selection.focused_index = index;
    }

    /// The cards a right-click menu action on `id` covers: the whole multi-selection when `id`
    /// is part of it, otherwise just `id`.
    fn menu_ids_for(&mut self, id: &ItemId) -> Vec<ItemId> {
        match self.multi_selected_ids() {
            Some(ids) if ids.contains(id) => ids,
            _ => vec![id.clone()],
        }
    }

    fn multi_selected_ids(&mut self) -> Option<Vec<ItemId>> {
        if !self.selection.is_multi() {
            return None;
        }
        let ids = self.explicit_selected_in_order();
        (ids.len() > 1).then_some(ids)
    }

    fn select_orders_for_slice(&mut self, start: usize, end: usize) -> Vec<i32> {
        let count = end.saturating_sub(start);
        // A single selected card carries no order badge; numbers appear from two upwards.
        if !self.selection.is_multi() || count == 0 {
            return vec![0; count];
        }
        // Fast path: all selected IDs are inside `window_items`.
        let found_in_window = self
            .window_items
            .iter()
            .filter(|it| self.selection.selected.contains(&it.id))
            .count();
        if found_in_window == self.selection.selected.len()
            && start >= self.window_offset
            && end <= self.window_end()
        {
            let rel_start = start - self.window_offset;
            let rel_end = end - self.window_offset;
            let mut order = self.window_items[..rel_start]
                .iter()
                .filter(|it| self.selection.selected.contains(&it.id))
                .count() as i32;
            return self.window_items[rel_start..rel_end]
                .iter()
                .map(|it| {
                    if self.selection.selected.contains(&it.id) {
                        order += 1;
                        order
                    } else {
                        0
                    }
                })
                .collect();
        }
        // Cross-window multi-select: look up positions from cached full on-screen order.
        let ordered = self.explicit_selected_in_order();
        let rel_start = start
            .saturating_sub(self.window_offset)
            .min(self.window_items.len());
        let rel_end = end
            .saturating_sub(self.window_offset)
            .min(self.window_items.len());
        self.window_items[rel_start..rel_end]
            .iter()
            .map(|it| {
                ordered
                    .iter()
                    .position(|id| id == &it.id)
                    .map(|p| (p + 1) as i32)
                    .unwrap_or(0)
            })
            .collect()
    }

    fn sync_selection_after_reload(&mut self) {
        self.invalidate_selection_order();
        if !self.selection.selected.is_empty() {
            if self.total_items == 0 {
                self.selection.clear();
            } else if self.window_offset == 0 && self.window_items.len() == self.total_items {
                let valid: std::collections::HashSet<&ItemId> =
                    self.window_items.iter().map(|i| &i.id).collect();
                self.selection.selected.retain(|id| valid.contains(id));
            } else if let Some(filter) = self.active_filter() {
                let exclude = self.pending_delete_ids();
                let valid: std::collections::HashSet<ItemId> = self
                    .api
                    .store()
                    .try_list_card_ids(&filter, usize::MAX, 0, &exclude)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                self.selection.selected.retain(|id| valid.contains(id));
            } else {
                self.selection.clear();
            }
        }
        self.selection.clamp_to_len(self.total_items);
    }

    fn compute_present_types(
        &self,
        store: &dyn ItemStore,
        tab: &ActiveTab,
    ) -> Result<Vec<TypeFilter>> {
        let lib_tab = tab.to_library_tab();
        if self.pending_delete.is_empty() {
            return store.try_present_types(&lib_tab);
        }
        // Soft-deleted items waiting out the 5s Undo window are still in the store, so discount them.
        let mut items = store.try_list_filtered(
            &cloudwind_shelf_core::LibraryFilter {
                tab: lib_tab,
                kind: None,
                search: String::new(),
                ..Default::default()
            },
            usize::MAX,
            0,
        )?;
        items.retain(|it| !self.is_pending_hidden_in_tab(&it.id, tab));
        Ok(TypeFilter::ALL
            .into_iter()
            .filter(|tf| items.iter().any(|it| tf.matches(it)))
            .collect())
    }

    fn ensure_present_types(&mut self, store: &dyn ItemStore) -> Result<Vec<TypeFilter>> {
        if let Some((cached_tab, types)) = &self.present_types_cache {
            if *cached_tab == self.active_tab {
                return Ok(types.clone());
            }
        }
        let types = self.compute_present_types(store, &self.active_tab)?;
        self.present_types_cache = Some((self.active_tab.clone(), types.clone()));
        Ok(types)
    }

    fn sync_filter_pills(&self, window: &ShelfWindow) {
        let present = self
            .present_types_cache
            .as_ref()
            .filter(|(tab, _)| *tab == self.active_tab)
            .map(|(_, types)| types.as_slice())
            .unwrap_or(&[]);
        let chips = build_filter_chips(present, self.type_filter);
        let filter_count = chips.len();
        window.set_filter_mode(self.filter_mode);
        window.set_active_type_filter(
            self.type_filter
                .map(TypeFilter::as_str)
                .unwrap_or("")
                .into(),
        );
        window.set_filter_pills(ModelRc::new(VecModel::from(chips)));
        self.pill_swap
            .apply(window, 1 + self.categories.len(), filter_count);
    }

    /// End the change between collections and kinds at once. Without the last step the pills
    /// would stay as faded as they were when something else stopped it.
    fn settle_pills(&mut self, window: &ShelfWindow) {
        self.pill_timer.stop();
        self.pill_swap.snap_to(self.filter_mode);
        let kinds = window.get_filter_pills().row_count();
        self.pill_swap
            .apply(window, 1 + self.categories.len(), kinds);
    }

    fn start_pill_transition(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        target_filters: bool,
    ) {
        let needs_timer = {
            let mut st = state_rc.borrow_mut();
            let was_showing = st.pill_swap.showing_filters;
            let reduced = st.reduced_motion;
            let running = st.pill_swap.request(target_filters, reduced);
            let filter_count = st
                .present_types_cache
                .as_ref()
                .filter(|(t, _)| *t == st.active_tab)
                .map(|(_, types)| types.len())
                .unwrap_or(0);
            st.pill_swap
                .apply(window, 1 + st.categories.len(), filter_count);
            if st.pill_swap.showing_filters != was_showing {
                window.invoke_reset_tab_scroll();
            }
            if !running {
                st.pill_timer.stop();
            }
            running
        };
        if !needs_timer {
            return;
        }
        let weak_state = Rc::downgrade(state_rc);
        let weak_win = window.as_weak();
        state_rc.borrow().pill_timer.start(
            TimerMode::Repeated,
            Duration::from_millis(16),
            move || {
                let (Some(state_rc), Some(w)) = (weak_state.upgrade(), weak_win.upgrade()) else {
                    return;
                };
                let (swapped, keep_running) = {
                    let mut st = state_rc.borrow_mut();
                    let now = Instant::now();
                    let dt_ms = st
                        .pill_swap
                        .last_tick
                        .replace(now)
                        .map(|last| now.saturating_duration_since(last).as_secs_f32() * 1000.0)
                        .unwrap_or(16.0);
                    let (swapped, keep_running) = st.pill_swap.advance(dt_ms);
                    let filter_count = st
                        .present_types_cache
                        .as_ref()
                        .filter(|(t, _)| *t == st.active_tab)
                        .map(|(_, types)| types.len())
                        .unwrap_or(0);
                    st.pill_swap
                        .apply(&w, 1 + st.categories.len(), filter_count);
                    if !keep_running {
                        st.pill_timer.stop();
                    }
                    (swapped, keep_running)
                };
                if swapped {
                    w.invoke_reset_tab_scroll();
                }
                let _ = keep_running;
            },
        );
    }

    fn open_filter_mode(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        if window.get_mode() == UiShelfMode::Drag || state_rc.borrow().dragging {
            return;
        }
        {
            let mut st = state_rc.borrow_mut();
            if st.filter_mode {
                return;
            }
            st.filter_mode = true;
            let store = st.api.store();
            let _ = st.ensure_present_types(store.as_ref());
            st.sync_filter_pills(window);
        }
        Self::start_pill_transition(state_rc, window, true);
    }

    fn close_filter_mode(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let cleared_filter = {
            let mut st = state_rc.borrow_mut();
            if !st.filter_mode && st.type_filter.is_none() && !st.pill_swap.showing_filters {
                return;
            }
            st.filter_mode = false;
            let had_filter = st.type_filter.take().is_some();
            if st
                .search_tokens
                .iter()
                .any(|t| matches!(t, SearchToken::Kind(_)))
            {
                st.search_tokens
                    .retain(|t| !matches!(t, SearchToken::Kind(_)));
                st.sync_search_tokens_ui(window);
            }
            st.invalidate_search_facets();
            if had_filter {
                st.first_visible = 0;
                st.reload_items_only(window);
            } else {
                st.sync_filter_pills(window);
            }
            had_filter
        };
        if cleared_filter {
            window.invoke_reset_scroll();
        }
        Self::start_pill_transition(state_rc, window, false);
    }

    fn reload_all(&mut self, window: &ShelfWindow) {
        self.invalidate_present_types();
        self.reload_inner(window, true);
    }

    fn reload_items_only(&mut self, window: &ShelfWindow) {
        let missing_cat = matches!(
            &self.active_tab,
            ActiveTab::Category(cid) if !self.categories.iter().any(|c| c.id.as_str() == cid)
        );
        self.reload_inner(window, missing_cat || self.cached_counts.is_none());
    }

    fn sync_tabs_model(&mut self, window: &ShelfWindow, counts: &Counts) {
        let is_light = self.theme == ThemeMode::Light;
        let mut tab_chips = build_tab_chips_for_theme(
            counts,
            &self.categories,
            &self.active_tab,
            |id| self.api.category_shared(id) == Some(false),
            |id| self.api.category_cloud(id) == Some(false),
            is_light,
        );
        for chip in tab_chips.iter_mut().filter(|chip| chip.is_category) {
            let id = CategoryId(chip.id.to_string());
            chip.lock = locks::lock_number(self.api.collection_lock(&id));
        }
        if !self.tabs_bound {
            self.tabs_model.set_vec(tab_chips);
            window.set_tabs(ModelRc::from(Rc::clone(&self.tabs_model)));
            self.tabs_bound = true;
            return;
        }
        if self.tabs_model.row_count() == tab_chips.len() {
            for (i, chip) in tab_chips.into_iter().enumerate() {
                if self.tabs_model.row_data(i).as_ref() != Some(&chip) {
                    self.tabs_model.set_row_data(i, chip);
                }
            }
        } else {
            self.tabs_model.set_vec(tab_chips);
        }
    }

    fn update_active_tab_in_model(&self) {
        let active_id = self.active_tab.tab_id();
        let len = self.tabs_model.row_count();
        for i in 0..len {
            if let Some(mut chip) = self.tabs_model.row_data(i) {
                let should_be_active = chip.id.as_str() == active_id;
                if chip.active != should_be_active {
                    chip.active = should_be_active;
                    self.tabs_model.set_row_data(i, chip);
                }
            }
        }
    }

    fn reload_inner(&mut self, window: &ShelfWindow, refresh_metadata: bool) {
        if self.suspended {
            return;
        }
        if self.stack_view_active {
            self.reload_stack_items(window);
            return;
        }
        let store = self.api.store();
        let read_result = (|| -> Result<_> {
            let (counts, categories) = if refresh_metadata {
                let mut counts = store.try_counts()?;
                if !self.pending_delete.is_empty() {
                    discount_pending(&mut counts, &self.pending_delete);
                }
                let categories = store.try_categories()?;
                (Some(counts), Some(categories))
            } else {
                (None, None)
            };
            let cats_ref = categories.as_deref().unwrap_or(&self.categories);
            let effective_tab = match &self.active_tab {
                ActiveTab::Category(cid) if !cats_ref.iter().any(|c| c.id.as_str() == cid) => {
                    ActiveTab::History
                }
                other => other.clone(),
            };
            let tab_changed = effective_tab != self.active_tab;
            if tab_changed {
                self.invalidate_present_types();
                self.type_filter = None;
            }
            let present_types = if self.filter_mode {
                let types = if let Some((cached_tab, types)) = &self.present_types_cache {
                    if *cached_tab == effective_tab {
                        types.clone()
                    } else {
                        self.compute_present_types(store.as_ref(), &effective_tab)?
                    }
                } else {
                    self.compute_present_types(store.as_ref(), &effective_tab)?
                };
                Some(types)
            } else {
                None
            };
            let effective_type_filter = match (self.type_filter, &present_types) {
                (Some(tf), Some(present)) if !present.contains(&tf) => None,
                (tf, _) => tf,
            };
            let exclude = self.pending_delete_ids();
            let desired_offset = self.first_visible.saturating_sub(CARD_WINDOW_MARGIN);
            let desired_limit = CARD_WINDOW_SIZE.max(self.visible_count + CARD_WINDOW_MARGIN * 2);
            let counts_ref = counts.as_ref().or(self.cached_counts.as_ref());
            let (total_items, window_offset, window_items) = match effective_tab
                .to_filter_with_tokens(
                    effective_type_filter,
                    &self.search_tokens,
                    &self.search_query,
                    Some(self.now()),
                ) {
                Some(filter) => {
                    // When no search or structured filter is active and we have fresh counts,
                    // we already know the exact total and can skip a duplicate COUNT(*).
                    let known_total = if exclude.is_empty()
                        && !filter.has_structured_facets()
                        && filter.search.trim().is_empty()
                    {
                        counts_ref.and_then(|c| match &filter.tab {
                            cloudwind_shelf_core::LibraryTab::History => Some(c.clipboard as usize),
                            cloudwind_shelf_core::LibraryTab::QuickSend => {
                                Some(c.quick_send as usize)
                            }
                            cloudwind_shelf_core::LibraryTab::Favorites => {
                                Some(c.favorites as usize)
                            }
                            cloudwind_shelf_core::LibraryTab::Category(cid) => {
                                Some(c.category(cid) as usize)
                            }
                            cloudwind_shelf_core::LibraryTab::All => None,
                        })
                    } else {
                        None
                    };
                    if let Some(total) = known_total {
                        if total == 0 {
                            (0, 0, Vec::new())
                        } else {
                            let clamped = if desired_offset >= total {
                                total.saturating_sub(desired_limit)
                            } else {
                                desired_offset
                            };
                            let items = store.try_list_cards_window(
                                &filter,
                                desired_limit,
                                clamped,
                                &exclude,
                            )?;
                            (total, clamped, items)
                        }
                    } else {
                        let page = store.try_list_cards_page(
                            &filter,
                            desired_limit,
                            desired_offset,
                            &exclude,
                        )?;
                        if page.total > 0 && desired_offset >= page.total {
                            let clamped = page.total.saturating_sub(desired_limit);
                            let items = store.try_list_cards_window(
                                &filter,
                                desired_limit,
                                clamped,
                                &exclude,
                            )?;
                            (page.total, clamped, items)
                        } else {
                            (page.total, desired_offset, page.items)
                        }
                    }
                }
                None => (0, 0, Vec::new()),
            };
            Ok((
                counts,
                categories,
                effective_tab,
                effective_type_filter,
                present_types,
                total_items,
                window_offset,
                window_items,
            ))
        })();
        let health = store.health();

        match read_result {
            Ok((
                counts,
                categories,
                effective_tab,
                effective_type_filter,
                present_types,
                total_items,
                window_offset,
                window_items,
            )) => {
                if let Some(cats) = categories {
                    self.categories = cats;
                }
                self.active_tab = effective_tab;
                self.type_filter = effective_type_filter;
                if let Some(types) = present_types {
                    self.present_types_cache = Some((self.active_tab.clone(), types));
                }
                self.total_items = total_items;
                self.window_offset = window_offset;
                // Keep existing rows across structural updates when their content is unchanged.
                self.visible_dirty |= window_items.iter().any(|item| {
                    self.visible_ids.contains(&item.id)
                        && self.window_items.iter().find(|old| old.id == item.id) != Some(item)
                });
                self.window_items = window_items;
                self.sync_selection_after_reload();

                let active_tab_id = self.active_tab.tab_id();
                if window.get_active_tab_id().as_str() != active_tab_id {
                    window.set_active_tab_id(active_tab_id.into());
                }

                if let Some(counts) = counts {
                    let fav = counts.favorites.min(i32::MAX as u32) as i32;
                    let qs = counts.quick_send.min(i32::MAX as u32) as i32;
                    let hist = counts.clipboard.min(i32::MAX as u32) as i32;
                    if window.get_favorites_count() != fav {
                        window.set_favorites_count(fav);
                    }
                    if window.get_quick_send_count() != qs {
                        window.set_quick_send_count(qs);
                    }
                    if window.get_history_count() != hist {
                        window.set_history_count(hist);
                    }
                    self.sync_tabs_model(window, &counts);
                    let cat_options = build_category_options(&counts, &self.categories);
                    window.set_categories(ModelRc::new(VecModel::from(cat_options)));
                    self.cached_counts = Some(counts);
                } else {
                    self.update_active_tab_in_model();
                }

                let total_i32 = self.total_items.min(i32::MAX as usize) as i32;
                if window.get_total_card_count() != total_i32 {
                    window.set_total_card_count(total_i32);
                }
                if self.total_items == 0 || !health.is_ok() {
                    if health.is_ok() {
                        self.sync_empty_state(window);
                    } else {
                        let (title, text) = storage_error_copy(&health, None);
                        window.set_empty_title(title.into());
                        window.set_empty_subtitle(text.into());
                        self.set_empty_action(window, locks::EmptyAction::None);
                    }
                }
                let notice = health.banner_text().unwrap_or_default();
                if window.get_storage_notice().as_str() != notice {
                    window.set_storage_notice(notice.into());
                }
                if window.get_storage_error() != !health.is_ok() {
                    window.set_storage_error(!health.is_ok());
                }

                if refresh_metadata
                    || self.filter_mode
                    || window.get_filter_mode()
                    || !window.get_active_type_filter().is_empty()
                {
                    self.sync_filter_pills(window);
                }
                if refresh_metadata {
                    self.sync_devices(window);
                }
                self.sync_visible_cards(window);
                let preview = Rc::clone(&self.preview);
                preview.retain_with(|id| self.contains_item_id(id));
            }
            Err(err) => {
                // Never treat a storage read error as an empty shelf or kick the user off a tab.
                let (title, body) = storage_error_copy(&health, Some(&err.user_message()));
                window.set_storage_notice(body.clone().into());
                window.set_storage_error(true);
                if self.total_items == 0 {
                    window.set_empty_title(title.into());
                    window.set_empty_subtitle(body.into());
                    self.set_empty_action(window, locks::EmptyAction::None);
                }
            }
        }
    }

    /// Patch rows whose membership and position are unchanged. Let the store resolve
    /// structural changes, including recopy ordering and Grain visibility.
    fn apply_store_events(
        &mut self,
        window: &ShelfWindow,
        events: &[cloudwind_shelf_core::ShelfEvent],
    ) {
        use cloudwind_shelf_core::ShelfEvent;
        if self.suspended || events.is_empty() {
            return;
        }
        if !self.preview.is_editing() {
            if let Some(id) = self.preview.target_id() {
                let previous = self.window_items.iter().find(|item| item.id == id);
                if events
                    .iter()
                    .any(|event| matches!(event, ShelfEvent::Changed(changed) if changed == &id))
                    && previous.is_some_and(|item| item.payload.is_pending())
                {
                    if let Some((item, rich)) = self.full_item_for_preview(&id) {
                        if !item.payload.is_pending() || item.thumb.is_some() {
                            self.preview.show_with_rich(&item, rich);
                            if item.kind == Kind::Video && !item.payload.is_pending() {
                                self.preview.video_toggle();
                            }
                        }
                    }
                }
            }
        }
        if self.stack_view_active {
            self.reload_stack_items(window);
            return;
        }
        if !self.search_query.trim().is_empty()
            || !self.search_tokens.is_empty()
            || events
                .iter()
                .any(|ev| !matches!(ev, ShelfEvent::Changed(_)))
        {
            self.reload_all(window);
            return;
        }
        let Some(filter) = self.active_filter() else {
            self.reload_all(window);
            return;
        };
        let store = self.api.store();
        let exclude = self.pending_delete_ids();
        let now = self.now();
        let bg_rgb = self.card_bg_rgb();
        for ev in events {
            let ShelfEvent::Changed(id) = ev else {
                continue;
            };
            self.rich_cache.invalidate(id);
            let old = self.window_items.iter().position(|item| &item.id == id);
            match (old, store.try_card_index(&filter, id, &exclude)) {
                (None, Ok(None)) => {}
                (None, Ok(Some(index))) if index >= self.window_end() => {}
                (Some(rel), Ok(Some(index))) if index == self.window_offset + rel => {
                    let Ok(Some(item)) = store.try_get_card(id) else {
                        self.reload_all(window);
                        return;
                    };
                    self.window_items[rel] = item;
                    if let Some(slot) = self.visible_ids.iter().position(|visible| visible == id) {
                        let order = self
                            .visible_model
                            .row_data(slot)
                            .map_or(0, |row| row.select_order);
                        let stack_order = self.stack_order_of(&self.window_items[rel].id);
                        let card = Self::build_card_data(
                            &self.api,
                            &self.saving,
                            &self.selection,
                            &mut self.thumbs,
                            &mut self.rich_cache,
                            self.total_items,
                            &self.window_items[rel],
                            index,
                            now,
                            bg_rgb,
                            order,
                            stack_order,
                            self.link_previews_enabled,
                        );
                        self.visible_model.set_row_data(slot, card);
                    }
                }
                _ => {
                    self.reload_all(window);
                    return;
                }
            }
        }
    }

    fn sync_devices(&mut self, window: &ShelfWindow) {
        let devices = self.api.devices();
        let sendable_count = devices.iter().filter(|d| d.can_send()).count();
        let sendable_mask = devices
            .iter()
            .take(30)
            .enumerate()
            .filter(|(_, d)| d.can_send())
            .fold(0, |mask, (index, _)| mask | 1 << index);
        let has_sendable = sendable_count > 0;
        let (chips, resolved, alias) = build_device_chips(&devices, self.selected_device.as_ref());
        self.selected_device = resolved;

        window.set_devices(ModelRc::new(VecModel::from(chips)));
        window.set_has_sendable_device(has_sendable);
        window.set_sendable_device_count(sendable_count.min(i32::MAX as usize) as i32);
        window.set_sendable_device_mask(sendable_mask);
        window.set_selected_device_alias(alias.into());

        let before = std::mem::take(&mut self.drop_devices);
        let mut targets: Vec<Device> = devices.into_iter().filter(|d| !d.is_group()).collect();
        // While they are out they keep their places.
        let held = self.send_open;
        targets.sort_by_key(|d| {
            let place = held.then(|| before.iter().position(|b| b.id == d.id)).flatten();
            (
                place.unwrap_or(usize::MAX),
                !(d.can_send() && self.selected_device.as_ref() == Some(&d.id)),
                !d.online,
                !d.can_send(),
            )
        });
        self.drop_devices = targets;
        self.sync_send_targets(window);
    }

    fn sync_send_targets(&self, window: &ShelfWindow) {
        if self.pending_pick.is_some() {
            let mut rows = adapter::build_send_targets(&self.drop_devices, usize::MAX);
            // Scrolled to last otherwise, out of sight.
            if rows.last().is_some_and(|row| row.kind == "all") {
                rows.rotate_right(1);
            }
            let model = window.get_send_pick_targets();
            if !model.iter().eq(rows.iter().cloned()) {
                window.set_send_pick_targets(ModelRc::new(VecModel::from(rows)));
            }
        }
        let capacity = window.get_send_capacity().max(0) as usize;
        let rows = adapter::build_send_targets(&self.drop_devices, capacity);
        let model = window.get_send_targets();
        if model.row_count() == rows.len() && model.row_count() > 0 {
            for (i, row) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            }
        } else {
            window.set_send_targets(ModelRc::new(VecModel::from(rows)));
        }
    }

    /// The devices a send target stands for. Quick Send itself is the first one.
    fn send_target_devices(&self, target: &str) -> Vec<(DeviceId, String)> {
        let Some(device) = tab_drop::send_target_device(target) else {
            return Vec::new();
        };
        self.drop_devices
            .iter()
            .filter(|d| d.can_send())
            .filter(|d| device.is_empty() || device == tab_drop::SEND_TO_ALL || d.id.0 == device)
            .take(if device.is_empty() { 1 } else { usize::MAX })
            .map(|d| (d.id.clone(), d.alias.clone()))
            .collect()
    }

    /// The devices are out while the drag is over them.
    fn sync_send_spread(&self, window: &ShelfWindow) {
        self.sync_send_targets(window);
        self.card_send_motion.spread(self.send_open, self.reduced_motion);
    }

    /// Hold on to what was dropped on "More" and list every device.
    fn pick_device(&mut self, window: &ShelfWindow, pick: PendingPick) {
        self.pending_pick = Some(pick);
        self.sync_devices(window);
        window.set_send_picking(true);
    }

    fn cancel_pick(&mut self, window: &ShelfWindow) {
        self.pending_pick = None;
        window.set_send_picking(false);
        window.set_send_pick_targets(ModelRc::default());
    }

    fn device_picked(state: &Rc<RefCell<Self>>, window: &ShelfWindow, target: &str) {
        let pick = {
            let mut st = state.borrow_mut();
            let pick = st.pending_pick.take();
            st.cancel_pick(window);
            pick
        };
        match pick {
            Some(PendingPick::Cards(ids)) => Self::drop_on_quick_send(state, window, ids, target),
            Some(PendingPick::Host(send)) => {
                let devices = state.borrow_mut().take_send_target(window, target);
                let sends = send(devices).into_iter().map(|send| (send, None)).collect();
                Self::track_sends(state, window, sends);
            }
            None => {}
        }
    }

    /// The devices a drop on `target` goes to. A single one is where Quick Send goes from now on.
    fn take_send_target(&mut self, window: &ShelfWindow, target: &str) -> Vec<(DeviceId, String)> {
        self.sync_devices(window);
        let devices = self.send_target_devices(target);
        if let [(only, _)] = devices.as_slice() {
            self.selected_device = Some(only.clone());
            self.sync_devices(window);
        }
        devices
    }

    fn set_send_open(&mut self, window: &ShelfWindow, open: bool) {
        if self.send_open != open {
            self.send_open = open;
            window.set_send_open(open);
            self.sync_send_spread(window);
        }
        if !open {
            window.set_send_hot_target(-1);
        }
    }

    fn visible_timestamps_changed(&self, window: &ShelfWindow) -> bool {
        let now = self.now();
        let (start, end) =
            virtualized_window(self.total_items, self.first_visible, self.visible_count);
        let model = window.get_visible_cards();
        if model.row_count() != end.saturating_sub(start) {
            return true;
        }
        for index in start..end {
            let Some(item) = self.item_at(index) else {
                return true;
            };
            let row_idx = index - start;
            let Some(card) = model.row_data(row_idx) else {
                return true;
            };
            if item.lane == Lane::QuickSend {
                let compact_ttl = format::format_compact_ttl(item, now).unwrap_or_default();
                let ttl_text = compact_ttl.clone();
                let ttl_urgent = !ttl_text.is_empty()
                    && item
                        .effective_expires_at()
                        .is_some_and(|exp| exp.saturating_sub(now) < 3600);
                if card.ttl_text.as_str() != ttl_text || card.ttl_urgent != ttl_urgent {
                    return true;
                }
                if !compact_ttl.is_empty() && card.compact_time.as_str() != compact_ttl {
                    return true;
                }
                if !ttl_text.is_empty() {
                    continue;
                }
            }
            if card.relative_time.as_str() != format::format_relative_time(item.created_at, now)
                || card.compact_time.as_str() != format::format_compact_time(item.created_at, now)
            {
                return true;
            }
        }
        false
    }

    fn build_card_data(
        api: &Arc<dyn ShelfApi>,
        saving: &HashSet<ItemId>,
        selection: &SelectionState,
        thumbs: &mut ThumbnailCache,
        rich_cache: &mut rich_card::RichPreviewCache,
        total_items: usize,
        item: &Item,
        model_index: usize,
        now: u64,
        bg_rgb: (u8, u8, u8),
        order: i32,
        stack_order: i32,
        link_previews_enabled: bool,
    ) -> CardData {
        let selected = selection.selected.contains(&item.id);
        let focused = model_index == selection.focused_index && total_items > 0;
        let mut card = item_to_card_data_with_link_previews(
            item,
            model_index,
            now,
            selected,
            focused,
            bg_rgb,
            thumbs,
            link_previews_enabled,
        );
        if item.has_rich && !item.secret_concealed && !card.is_code && !card.is_svg {
            if let Some(lines) =
                rich_cache.get_or_parse(&item.id, || api.store().get_rich_formats(&item.id).ok())
            {
                let slint_lines: Vec<RichLine> = lines
                    .iter()
                    .map(|l| {
                        let spans: Vec<RichSpan> = l
                            .spans
                            .iter()
                            .map(|s| RichSpan {
                                text: s.text.as_str().into(),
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
                card.has_rich_preview = !slint_lines.is_empty();
                card.rich_lines = ModelRc::new(VecModel::from(slint_lines));
            }
        }
        card.can_save = api.can_save(item);
        if card.can_save {
            card.save_state = if saving.contains(&item.id) {
                "saving"
            } else if api.was_exported(&item.id) {
                "saved"
            } else {
                ""
            }
            .into();
        }
        card.has_library_copy =
            item.lane == Lane::QuickSend && item.expires_at.is_some() && api.has_library_copy(item);
        card.show_save_button = card.can_save;
        if item.secret_concealed {
            let state = api.protection_state(item);
            card.secret_unlocked = state.is_unlocked();
            card.secret_countdown = state
                .remaining()
                .map(|d| format!("{}s", d.as_secs().max(1)))
                .unwrap_or_default()
                .into();
        }
        card.select_order = order;
        card.stack_order = stack_order;
        card
    }

    /// Append cards in order, skipping cards already queued. Secrets are authenticated when staged.
    fn enqueue_for_stack(&self, ids: &[ItemId]) -> usize {
        let mut added = 0;
        let mut stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            if stack.position_of(id).is_none() {
                stack.enqueue(id.clone());
                added += 1;
            }
        }
        added
    }

    fn stack_order_of(&self, id: &ItemId) -> i32 {
        self.paste_stack
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .position_of(id)
            .map_or(0, |pos| pos.min(i32::MAX as usize) as i32)
    }

    /// Populate the virtualized card strip directly from the shared [`PasteStack`] in queue
    /// order (never introducing a second queue). While a confirmed paste is animating out, the
    /// popped front card stays visually at slot 0 for ~150 ms before remaining cards shift.
    fn reload_stack_items(&mut self, window: &ShelfWindow) {
        let (ids, armed, plain_text) = {
            let stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
            (
                stack.items().cloned().collect::<Vec<_>>(),
                stack.is_armed(),
                stack.plain_text(),
            )
        };
        let count = ids.len().min(i32::MAX as usize) as i32;
        if window.get_stack_count() != count {
            window.set_stack_count(count);
        }
        if window.get_stack_armed() != armed {
            window.set_stack_armed(armed);
        }
        if window.get_stack_plain_text() != plain_text {
            window.set_stack_plain_text(plain_text);
        }
        let store = self.api.store();
        let mut items = Vec::with_capacity(ids.len() + usize::from(self.stack_exiting.is_some()));
        if let Some(exiting) = self.stack_exiting.as_ref() {
            if !ids.contains(&exiting.id) {
                items.push(exiting.clone());
            }
        }
        for id in &ids {
            if let Some(item) = store
                .try_get_card(id)
                .ok()
                .flatten()
                .or_else(|| store.get(id))
            {
                items.push(item);
            }
        }
        // Animate newly copied items arriving at the end of the live stack card row.
        if !self.reduced_motion && ids.len() > self.stack_known_ids.len() {
            if let Some(new_id) = ids.last().filter(|id| !self.stack_known_ids.contains(id)) {
                let arrived = new_id.0.clone();
                window.set_arriving_item(arrived.as_str().into());
                window.set_arrival_pending(true);
                let weak = window.as_weak();
                self.stack_arrive_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(32),
                    move || {
                        if let Some(w) = weak.upgrade() {
                            if w.get_arriving_item().as_str() == arrived.as_str() {
                                w.set_arrival_pending(false);
                            }
                        }
                    },
                );
            }
        }
        self.stack_known_ids = ids;
        self.window_offset = 0;
        self.total_items = items.len();
        self.window_items = items;
        self.visible_dirty = true;
        let total_i32 = self.total_items.min(i32::MAX as usize) as i32;
        if window.get_total_card_count() != total_i32 {
            window.set_total_card_count(total_i32);
        }
        self.sync_visible_cards(window);
    }

    fn finish_stack_exit(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let on_finished = {
            let mut st = state_rc.borrow_mut();
            st.stack_exit_timer.stop();
            st.stack_exiting = None;
            window.set_stack_exit_active(false);
            window.set_exiting_stack_item("".into());
            if st.stack_view_active {
                st.reload_stack_items(window);
            }
            let cb = st.stack_exit_finish_cb.take();
            let should_finish = {
                let stack = st.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
                stack.is_empty() && !stack.is_collecting()
            };
            should_finish.then_some(cb).flatten()
        };
        if let Some(cb) = on_finished {
            cb();
        }
    }

    fn sync_paste_stack_ui(&mut self, window: &ShelfWindow) {
        let (count, armed, plain_text) = {
            let stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
            (
                stack.len().min(i32::MAX as usize) as i32,
                stack.is_armed(),
                stack.plain_text(),
            )
        };
        if window.get_stack_count() != count {
            window.set_stack_count(count);
        }
        if window.get_stack_armed() != armed {
            window.set_stack_armed(armed);
        }
        if window.get_stack_plain_text() != plain_text {
            window.set_stack_plain_text(plain_text);
        }
        if self.stack_view_active {
            self.reload_stack_items(window);
            return;
        }
        let stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
        for (slot, id) in self.visible_ids.iter().enumerate() {
            let so = stack
                .position_of(id)
                .map_or(0, |p| p.min(i32::MAX as usize) as i32);
            if let Some(mut card) = self.visible_model.row_data(slot) {
                if card.stack_order != so {
                    card.stack_order = so;
                    self.visible_model.set_row_data(slot, card);
                }
            }
        }
    }

    fn enter_stack_mode(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let preview = Rc::clone(&state_rc.borrow().preview);
        preview.close_now();
        window.set_show_about(false);
        window.set_category_menu_open(false);
        window.set_pill_menu_open(false);
        window.set_adding_category(false);
        window.set_new_category_name("".into());
        window.set_stack_exit_active(false);
        window.set_exiting_stack_item("".into());
        window.set_arrival_pending(false);
        window.set_arriving_item("".into());
        {
            let mut st = state_rc.borrow_mut();
            st.settle_pills(window);
            st.stack_exit_timer.stop();
            st.stack_arrive_timer.stop();
            st.stack_exiting = None;
            st.stack_exit_finish_cb = None;
            st.selection.clear();
            st.invalidate_selection_order();
            st.first_visible = 0;
            let known_ids = st
                .paste_stack
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .items()
                .cloned()
                .collect();
            st.stack_known_ids = known_ids;
            st.stack_view_active = true;
            window.set_selected_count(0);
            window.set_mode(UiShelfMode::Stack);
            st.reload_stack_items(window);
        }
        window.invoke_reset_scroll();
    }

    fn leave_stack_mode(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow, target: ShelfMode) {
        {
            let mut st = state_rc.borrow_mut();
            st.stack_exit_timer.stop();
            st.stack_arrive_timer.stop();
            st.stack_exiting = None;
            st.stack_exit_finish_cb = None;
            st.stack_known_ids.clear();
            st.stack_view_active = false;
            st.first_visible = 0;
            window.set_stack_exit_active(false);
            window.set_exiting_stack_item("".into());
            window.set_arrival_pending(false);
            window.set_arriving_item("".into());
            window.set_stack_drag_source(-1);
            window.set_stack_drag_target(-1);
            window.set_stack_drag_delta(0.0);
            window.set_mode(target.into());
            st.reload_all(window);
        }
        window.invoke_reset_scroll();
    }

    fn update_save_button(&self, id: &ItemId, status: &str) {
        if let Some(slot) = self.visible_ids.iter().position(|visible| visible == id) {
            if let Some(mut card) = self.visible_model.row_data(slot) {
                card.save_state = status.into();
                self.visible_model.set_row_data(slot, card);
            }
        }
    }

    fn drain_async_thumbs(&mut self) {
        if self.suspended {
            return;
        }
        let now = self.now();
        let bg_rgb = self.card_bg_rgb();
        for result in self.thumbs.drain_async() {
            let matches: Vec<_> = self
                .visible_ids
                .iter()
                .enumerate()
                .filter_map(|(slot, id)| {
                    self.window_items
                        .iter()
                        .enumerate()
                        .find(|(_, item)| &item.id == id && result.key.matches(item))
                        .map(|(rel, _)| (slot, rel))
                })
                .collect();
            let Some(&(_, first)) = matches.first() else {
                // A prefetched card just outside the slice: cache it for when it scrolls in.
                let lo = self.artwork_range.start.saturating_sub(self.window_offset);
                let hi = self.artwork_range.end.saturating_sub(self.window_offset);
                let window = self
                    .window_items
                    .get(lo..hi.min(self.window_items.len()))
                    .unwrap_or(&[]);
                if let Some(rel) = window.iter().position(|item| result.key.matches(item)) {
                    self.thumbs
                        .install_decoded(result, &self.window_items[lo + rel]);
                }
                continue;
            };
            self.thumbs
                .install_decoded(result, &self.window_items[first]);
            for (slot, rel) in matches {
                let order = self
                    .visible_model
                    .row_data(slot)
                    .map_or(0, |row| row.select_order);
                let stack_order = self.stack_order_of(&self.window_items[rel].id);
                let card = Self::build_card_data(
                    &self.api,
                    &self.saving,
                    &self.selection,
                    &mut self.thumbs,
                    &mut self.rich_cache,
                    self.total_items,
                    &self.window_items[rel],
                    self.window_offset + rel,
                    now,
                    bg_rgb,
                    order,
                    stack_order,
                    self.link_previews_enabled,
                );
                self.visible_model.set_row_data(slot, card);
            }
        }
    }

    fn request_visible_shared_thumbs(&mut self) {
        let Some(events) = &self.open_events else {
            return;
        };
        self.downloads
            .thumbnails
            .retain(|id| self.visible_ids.contains(id));
        let start = self
            .first_visible
            .saturating_sub(self.window_offset)
            .min(self.window_items.len());
        let end = start
            .saturating_add(self.visible_count)
            .min(self.window_items.len());
        for item in &self.window_items[start..end] {
            if item.payload.is_pending()
                && item.thumb.is_none()
                && !self.downloads.thumbnails.contains(&item.id)
                && self
                    .api
                    .request_shared_thumbnail(&item.id, Arc::clone(&events.wake))
            {
                self.downloads.thumbnails.insert(item.id.clone());
            }
        }
    }

    fn sync_visible_cards(&mut self, window: &ShelfWindow) {
        if self.suspended {
            return;
        }
        let metrics = window.global::<CardMetrics>();
        let scale = window.window().scale_factor().max(1.0);
        let (card_w, card_h) = (window.get_card_width() * scale, window.get_card_height() * scale);
        // As in card.slint: above the footer, the title line and its gap.
        let link_art_h = window.get_card_height()
            - metrics.get_footer_bottom()
            - metrics.get_footer_h()
            - metrics.get_body_line()
            - 10.0;
        if self
            .thumbs
            .set_favicon_px((metrics.get_center_icon() * scale).round() as u32)
            | self
                .thumbs
                .set_source_icon_px((metrics.get_icon() * scale).round() as u32)
            | self.thumbs.set_art_sizes(
                ArtSize::new(card_w, card_h, card_h),
                ArtSize::new(card_w, link_art_h * scale, card_h * 3.0),
            )
        {
            self.visible_dirty = true;
        }
        let now = self.now();
        let minute = now / 60;
        let bg_rgb = self.card_bg_rgb();
        let (start, end) =
            virtualized_window(self.total_items, self.first_visible, self.visible_count);

        if !self.ensure_window_covers(start, end) {
            return;
        }
        let rel_start = start
            .saturating_sub(self.window_offset)
            .min(self.window_items.len());
        let rel_end = end
            .saturating_sub(self.window_offset)
            .min(self.window_items.len());
        let actual_end = self.window_offset + rel_end;
        let orders = self.select_orders_for_slice(start, actual_end);
        let art_rel = rel_start.saturating_sub(ARTWORK_MARGIN)
            ..(rel_end + ARTWORK_MARGIN).min(self.window_items.len());
        self.artwork_range = self.window_offset + art_rel.start..self.window_offset + art_rel.end;
        let slice = &self.window_items[rel_start..rel_end];
        let stack_orders: Vec<i32> = {
            let stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
            slice
                .iter()
                .map(|it| {
                    stack
                        .position_of(&it.id)
                        .map_or(0, |p| p.min(i32::MAX as usize) as i32)
                })
                .collect()
        };
        self.thumbs
            .retain_queued(&self.window_items[art_rel.clone()]);

        if !self.visible_bound {
            window.set_visible_cards(ModelRc::from(Rc::clone(&self.visible_model)));
            self.visible_bound = true;
            self.visible_dirty = true;
        }

        let force_rebuild = self.visible_dirty || minute != self.visible_time_minute;
        let same_ids = !force_rebuild
            && self.visible_ids.len() == slice.len()
            && self
                .visible_ids
                .iter()
                .zip(slice.iter())
                .all(|(old_id, item)| old_id == &item.id);

        if same_ids {
            // Fast path A: same cards in place (click, focus move, multi-select toggle).
            // Mutate only the rows whose selection/focus/order actually changed.
            for (slot, ((item, &order), &stack_order)) in slice
                .iter()
                .zip(orders.iter())
                .zip(stack_orders.iter())
                .enumerate()
            {
                let model_index = (start + slot) as i32;
                let selected = self.selection.selected.contains(&item.id);
                let focused =
                    (start + slot) == self.selection.focused_index && self.total_items > 0;
                if let Some(mut card) = self.visible_model.row_data(slot) {
                    if card.model_index != model_index
                        || card.selected != selected
                        || card.focused != focused
                        || card.select_order != order
                        || card.stack_order != stack_order
                    {
                        card.model_index = model_index;
                        card.selected = selected;
                        card.focused = focused;
                        card.select_order = order;
                        card.stack_order = stack_order;
                        self.visible_model.set_row_data(slot, card);
                    }
                }
            }
        } else if !force_rebuild && !self.visible_ids.is_empty() && !slice.is_empty() {
            // Fast path B: check for contiguous sliding-window overlap (scrolling).
            let overlap = self.visible_ids.iter().enumerate().find_map(|(oi, oid)| {
                slice.iter().position(|it| &it.id == oid).and_then(|ni| {
                    let max_len = (self.visible_ids.len() - oi).min(slice.len() - ni);
                    let len = (0..max_len)
                        .take_while(|&k| self.visible_ids[oi + k] == slice[ni + k].id)
                        .count();
                    (len > 0).then_some((oi, ni, len))
                })
            });

            if let Some((old_pos, new_pos, len)) = overlap {
                // Trim exited suffix and prefix from the persistent VecModel.
                let old_len = self.visible_model.row_count();
                let keep_end = old_pos + len;
                for _ in keep_end..old_len {
                    self.visible_model
                        .remove(self.visible_model.row_count() - 1);
                }
                for _ in 0..old_pos {
                    self.visible_model.remove(0);
                }
                // Update selection/focus/index on the surviving overlapping rows if needed.
                for k in 0..len {
                    let model_index = (start + new_pos + k) as i32;
                    let item = &slice[new_pos + k];
                    let selected = self.selection.selected.contains(&item.id);
                    let focused = (start + new_pos + k) == self.selection.focused_index
                        && self.total_items > 0;
                    let order = orders[new_pos + k];
                    let stack_order = stack_orders[new_pos + k];
                    if let Some(mut card) = self.visible_model.row_data(k) {
                        if card.model_index != model_index
                            || card.selected != selected
                            || card.focused != focused
                            || card.select_order != order
                            || card.stack_order != stack_order
                        {
                            card.model_index = model_index;
                            card.selected = selected;
                            card.focused = focused;
                            card.select_order = order;
                            card.stack_order = stack_order;
                            self.visible_model.set_row_data(k, card);
                        }
                    }
                }
                // Insert newly entering leading cards (scrolling backward).
                for i in (0..new_pos).rev() {
                    let card = Self::build_card_data(
                        &self.api,
                        &self.saving,
                        &self.selection,
                        &mut self.thumbs,
                        &mut self.rich_cache,
                        self.total_items,
                        &slice[i],
                        start + i,
                        now,
                        bg_rgb,
                        orders[i],
                        stack_orders[i],
                        self.link_previews_enabled,
                    );
                    self.visible_model.insert(0, card);
                }
                // Push newly entering trailing cards (scrolling forward).
                for i in (new_pos + len)..slice.len() {
                    let card = Self::build_card_data(
                        &self.api,
                        &self.saving,
                        &self.selection,
                        &mut self.thumbs,
                        &mut self.rich_cache,
                        self.total_items,
                        &slice[i],
                        start + i,
                        now,
                        bg_rgb,
                        orders[i],
                        stack_orders[i],
                        self.link_previews_enabled,
                    );
                    self.visible_model.push(card);
                }
                self.visible_ids.clear();
                self.visible_ids
                    .extend(slice.iter().map(|it| it.id.clone()));
            } else {
                // Disjoint scroll jump: full swap.
                let mut cards = Vec::with_capacity(slice.len());
                for (idx, ((item, &order), &stack_order)) in slice
                    .iter()
                    .zip(orders.iter())
                    .zip(stack_orders.iter())
                    .enumerate()
                {
                    cards.push(Self::build_card_data(
                        &self.api,
                        &self.saving,
                        &self.selection,
                        &mut self.thumbs,
                        &mut self.rich_cache,
                        self.total_items,
                        item,
                        start + idx,
                        now,
                        bg_rgb,
                        order,
                        stack_order,
                        self.link_previews_enabled,
                    ));
                }
                self.visible_model.set_vec(cards);
                self.visible_ids.clear();
                self.visible_ids
                    .extend(slice.iter().map(|it| it.id.clone()));
            }
        } else {
            // General path C: initial load, empty list, or full reload.
            let mut cards = Vec::with_capacity(slice.len());
            for (idx, ((item, &order), &stack_order)) in slice
                .iter()
                .zip(orders.iter())
                .zip(stack_orders.iter())
                .enumerate()
            {
                cards.push(Self::build_card_data(
                    &self.api,
                    &self.saving,
                    &self.selection,
                    &mut self.thumbs,
                    &mut self.rich_cache,
                    self.total_items,
                    item,
                    start + idx,
                    now,
                    bg_rgb,
                    order,
                    stack_order,
                    self.link_previews_enabled,
                ));
            }
            self.visible_model.set_vec(cards);
            self.visible_ids.clear();
            self.visible_ids
                .extend(slice.iter().map(|it| it.id.clone()));
        }
        self.paint_downloads();
        let artwork_cards = &self.window_items[art_rel];
        self.thumbs.retain_window(artwork_cards);
        self.thumbs.prefetch(artwork_cards);
        self.request_visible_shared_thumbs();

        self.visible_dirty = false;
        self.visible_time_minute = minute;

        let sel_count = self.selection.selected.len() as i32;
        if window.get_selected_count() != sel_count {
            window.set_selected_count(sel_count);
        }
        let foc_idx = self.selection.focused_index as i32;
        if window.get_focused_card_index() != foc_idx {
            window.set_focused_card_index(foc_idx);
        }
        let (stack_count, stack_armed) = {
            let stack = self.paste_stack.lock().unwrap_or_else(|e| e.into_inner());
            (stack.len().min(i32::MAX as usize) as i32, stack.is_armed())
        };
        if window.get_stack_count() != stack_count {
            window.set_stack_count(stack_count);
        }
        if window.get_stack_armed() != stack_armed {
            window.set_stack_armed(stack_armed);
        }
    }

    fn show_toast(&self, window: &ShelfWindow, message: impl Into<String>) {
        self.toast(window, ToastKind::Info, message);
    }

    fn show_error(&self, window: &ShelfWindow, message: impl Into<String>) {
        self.toast(window, ToastKind::Error, message);
    }

    fn toast(&self, window: &ShelfWindow, kind: ToastKind, message: impl Into<String>) {
        let msg = message.into();
        // Whoever closed the system's question knows it.
        if msg == cloudwind_shelf_core::CANCELLED {
            return;
        }
        // Keep the visible Undo action (and Ctrl+Z) until its original deadline.
        if matches!(kind, ToastKind::Info | ToastKind::Success)
            && !self.pending_delete.is_empty()
            && !window.get_toast_action().is_empty()
        {
            self.deferred_toast.set(Some((kind, msg)));
            return;
        }
        if kind == ToastKind::Error {
            self.deferred_toast.set(None);
        }
        if window.get_toast_text().as_str() != msg.as_str() {
            window.set_toast_text(msg.into());
        }
        let kind_id = kind.id();
        if window.get_toast_kind().as_str() != kind_id {
            window.set_toast_kind(kind_id.into());
        }
        let action = if kind == ToastKind::Deleted {
            "Undo"
        } else {
            ""
        };
        if window.get_toast_action().as_str() != action {
            window.set_toast_action(action.into());
        }
        if !window.get_toast_shown() {
            window.set_toast_shown(true);
        }
        if kind == ToastKind::Deleted && !self.pending_delete.is_empty() {
            // The deletion timer owns the deadline, including the queued notice.
            self.toast_timer.stop();
            return;
        }
        let weak = window.as_weak();
        self.toast_timer
            .start(TimerMode::SingleShot, kind.duration(), move || {
                if let Some(w) = weak.upgrade() {
                    // Fade out; the text stays until the next toast so the fade has content.
                    w.set_toast_shown(false);
                    w.set_toast_action("".into());
                }
            });
    }

    fn finish_undo_toast(&self, window: &ShelfWindow) {
        if let Some((kind, message)) = self.deferred_toast.take() {
            self.toast(window, kind, message);
        } else if window.get_toast_kind().as_str() == ToastKind::Deleted.id() {
            self.hide_toast(window);
        }
    }

    fn hide_toast(&self, window: &ShelfWindow) {
        self.toast_timer.stop();
        window.set_toast_shown(false);
        window.set_toast_action("".into());
    }

    fn flash_copied_card(&self, window: &ShelfWindow, id: &ItemId) {
        window.set_copied_card_id(id.0.as_str().into());
        let weak = window.as_weak();
        let flashed = id.0.clone();
        self.copied_flash_timer
            .start(TimerMode::SingleShot, COPIED_FLASH_DURATION, move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_copied_card_id().as_str() == flashed.as_str() {
                        w.set_copied_card_id("".into());
                    }
                }
            });
    }

    fn clear_copied_flash(&self, window: &ShelfWindow) {
        self.copied_flash_timer.stop();
        if !window.get_copied_card_id().is_empty() {
            window.set_copied_card_id("".into());
        }
    }

    fn deleted_toast_message(
        total: usize,
        skipped_starred: bool,
        history_only: bool,
        category_only: bool,
    ) -> String {
        // "Removed" leaves the item somewhere else, "Deleted" does not.
        let done = if history_only || category_only {
            Done::Removed
        } else {
            Done::Deleted
        };
        let message = done.text(total);
        if skipped_starred {
            format!("{message} · starred kept")
        } else {
            message
        }
    }

    fn arm_undo_timer(st: &mut Self, state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let weak_state = Rc::downgrade(state_rc);
        let weak_window = window.as_weak();
        st.undo_timer
            .start(TimerMode::SingleShot, UNDO_WINDOW, move || {
                if let (Some(state), Some(w)) = (weak_state.upgrade(), weak_window.upgrade()) {
                    state.borrow_mut().commit_pending_delete(&w);
                }
            });
    }

    /// Hide `ids` now and delete them from the store (or hide categorized items from "All"
    /// when deleting in the History tab) when the Undo window ends.
    /// Consecutive deletes within the Undo window stack so repeated Undo restores each batch
    /// without flickering the toast. Starred items are protected everywhere and must be unstarred first.
    fn soft_delete(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow, ids: Vec<ItemId>) {
        Self::soft_delete_in_place(state_rc, window, ids, false);
    }

    fn soft_delete_in_place(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        ids: Vec<ItemId>,
        everywhere: bool,
    ) {
        let mut st = state_rc.borrow_mut();
        let store = st.api.store();
        let active_tab = st.active_tab.clone();
        let in_history_tab = active_tab == ActiveTab::History;
        let mut starred_count = 0usize;
        let mut locked_count = 0usize;
        let mut elsewhere_count = 0usize;
        let mut deletable = Vec::new();
        for id in &ids {
            if st.is_pending_hidden_in_tab(id, &active_tab) {
                continue;
            }
            if let Some(item) = store.get(id) {
                if item.favorite && item.lane != Lane::QuickSend {
                    starred_count += 1;
                } else if !st
                    .api
                    .protection_state(&item)
                    .allows(cloudwind_shelf_core::ItemAction::Delete)
                {
                    locked_count += 1;
                } else {
                    // A search in All also finds items that are only in categories.
                    let only_in_categories = in_history_tab
                        && !everywhere
                        && item.lane == Lane::Clipboard
                        && item.is_categorized()
                        && item.hidden_from_history;
                    if only_in_categories && item.is_in_multiple_places() {
                        elsewhere_count += 1;
                        continue;
                    }
                    let place = if everywhere || item.lane != Lane::Clipboard {
                        None
                    } else {
                        match &active_tab {
                            ActiveTab::History if only_in_categories => {
                                item.all_categories().first().map(|c| c.0.clone())
                            }
                            ActiveTab::History => Some("all".to_owned()),
                            ActiveTab::Category(cat) => Some(cat.clone()),
                            _ => None,
                        }
                    };
                    let hide_from_history_only = !everywhere
                        && in_history_tab
                        && !only_in_categories
                        && item.lane == Lane::Clipboard
                        && item.is_categorized();
                    let remove_from_category_only = match &active_tab {
                        ActiveTab::Category(cat) if !everywhere && item.is_in_multiple_places() => {
                            Some(CategoryId(cat.clone()))
                        }
                        _ => None,
                    };
                    deletable.push(PendingDelete {
                        item,
                        place,
                        hide_from_history_only,
                        remove_from_category_only,
                    });
                }
            }
        }
        if deletable.is_empty() {
            if starred_count > 0 || locked_count > 0 {
                let reason = if locked_count > 0 && starred_count == 0 {
                    "unlock to delete"
                } else {
                    "unstar to delete"
                };
                let pending_total = st.pending_delete_count();
                if pending_total > 0 {
                    let msg = if pending_total == 1 {
                        format!("Deleted · {reason}")
                    } else {
                        format!("{pending_total} deleted · {reason}")
                    };
                    st.toast(window, ToastKind::Deleted, msg);
                    Self::arm_undo_timer(&mut st, state_rc, window);
                } else {
                    let msg = if locked_count > 0 && starred_count == 0 {
                        if locked_count == 1 {
                            "Unlock to delete"
                        } else {
                            "Unlock items to delete"
                        }
                    } else if starred_count == 1 {
                        "Unstar to delete"
                    } else {
                        "Unstar items to delete"
                    };
                    st.show_toast(window, msg);
                }
            } else if elsewhere_count > 0 {
                st.show_toast(window, "Open a collection to delete this");
            } else {
                st.show_error(window, "Couldn't remove these items. Try again");
            }
            return;
        }
        st.pending_delete.push(deletable);
        st.selection.clear();
        st.reload_all(window);
        let message = Self::deleted_toast_message(
            st.pending_delete_count(),
            starred_count > 0 || locked_count > 0,
            st.pending_all_hide_from_history(),
            st.pending_all_remove_from_category(),
        );
        st.toast(window, ToastKind::Deleted, message);
        Self::arm_undo_timer(&mut st, state_rc, window);
    }

    /// Make all pending deletes final.
    fn commit_pending_delete(&mut self, window: &ShelfWindow) {
        self.undo_timer.stop();
        let batches = std::mem::take(&mut self.pending_delete);
        if batches.is_empty() {
            return;
        }
        let mut failed = None;
        for pending in batches.iter().flatten() {
            match self
                .api
                .delete_from_place(&pending.item.id, pending.place.as_deref())
            {
                Ok(()) if self.api.store().get(&pending.item.id).is_none() => {
                    self.preview.forget_secret(&pending.item.id);
                    self.paste_stack
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove_item(&pending.item.id);
                }
                Ok(()) => {}
                Err(err) => failed = Some(err),
            }
        }
        self.reload_all(window);
        if let Some(err) = failed {
            self.show_error(window, format!("Couldn't remove this. {}", err.user_message()));
        } else {
            self.finish_undo_toast(window);
        }
    }

    /// Bring back the most recently deleted batch. If earlier batches remain in the Undo stack,
    /// the toast stays open in place and extends the Undo window.
    fn undo_delete(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) -> bool {
        let mut st = state_rc.borrow_mut();
        if st.pending_delete.pop().is_none() {
            return false;
        }
        st.reload_all(window);
        let remaining = st.pending_delete_count();
        if remaining == 0 {
            st.undo_timer.stop();
            st.finish_undo_toast(window);
        } else {
            let message = Self::deleted_toast_message(
                remaining,
                false,
                st.pending_all_hide_from_history(),
                st.pending_all_remove_from_category(),
            );
            st.toast(window, ToastKind::Deleted, message);
            Self::arm_undo_timer(&mut st, state_rc, window);
        }
        true
    }

    /// Copy the focused (or selected) card and hand focus back, as Enter / double-click does (or
    /// keep the shelf open when `keep_open` is true, as Alt+Enter does). A multi-selection goes on
    /// the clipboard as one entry, in on-screen order.
    fn pick_focused(&mut self, window: &ShelfWindow, keep_open: bool) {
        let ids = self.ordered_selected_ids();
        if self.defer_files(window, &ids, downloads::Action::Copy) {
            return;
        }
        if let Some(ids) = self.multi_selected_ids() {
            if self.any_concealed(&ids) {
                self.spawn_secret_copy_items(window, ids, true, keep_open);
                return;
            }
            match self.api.copy_items_to_clipboard(&ids) {
                Ok(()) => {
                    window.set_pick_from_keyboard(true);
                    window.set_pick_keep_open(keep_open);
                    window.invoke_item_picked();
                }
                Err(err) => self.show_error(window, err.user_message()),
            }
            return;
        }
        let ids = self.ordered_selected_ids();
        if let Some(first) = ids.first() {
            if self.item_by_id(first).is_some_and(|it| it.secret_concealed) {
                self.spawn_secret_copy_items(window, vec![first.clone()], true, keep_open);
                return;
            }
            match self.api.copy_to_clipboard(first) {
                Ok(()) => {
                    self.flash_copied_card(window, first);
                    window.set_pick_from_keyboard(true);
                    window.set_pick_keep_open(keep_open);
                    window.invoke_item_picked();
                }
                Err(err) => self.show_error(window, err.user_message()),
            }
        }
    }

    /// Copy the focused (or selected) card as plain text only (never writing HTML/RTF) and hand
    /// focus back, as Shift+Enter / Shift+double-click does.
    fn pick_focused_plain(&mut self, window: &ShelfWindow) {
        let ids = self.ordered_selected_ids();
        if self.defer_files(window, &ids, downloads::Action::Copy) {
            return;
        }
        if let Some(ids) = self.multi_selected_ids() {
            if self.any_concealed(&ids) {
                self.spawn_secret_copy_items(window, ids, true, false);
                return;
            }
            match self.api.copy_items_to_clipboard(&ids) {
                Ok(()) => {
                    window.set_pick_from_keyboard(true);
                    window.set_pick_keep_open(false);
                    window.invoke_item_picked();
                }
                Err(err) => self.show_error(window, err.user_message()),
            }
            return;
        }
        let ids = self.ordered_selected_ids();
        if let Some(first) = ids.first() {
            if self.item_by_id(first).is_some_and(|it| it.secret_concealed) {
                self.spawn_secret_copy(window, first.clone(), true);
                return;
            }
            match self.api.copy_as_plain_text(first) {
                Ok(()) => {
                    self.flash_copied_card(window, first);
                    window.set_pick_from_keyboard(true);
                    window.set_pick_keep_open(false);
                    window.invoke_item_picked();
                }
                Err(err) => self.show_error(window, err.user_message()),
            }
        }
    }

    /// Authenticate, unseal, and copy a concealed secret on a short-lived worker thread so OS
    /// biometric/PIN prompts never freeze the shelf UI thread.
    fn spawn_secret_copy(&mut self, window: &ShelfWindow, id: ItemId, from_keyboard: bool) {
        self.spawn_secret_copy_items(window, vec![id], from_keyboard, false);
    }

    fn any_concealed(&mut self, ids: &[ItemId]) -> bool {
        let store = self.api.store();
        ids.iter().any(|id| {
            self.item_by_id(id)
                .or_else(|| store.get(id))
                .is_some_and(|it| it.secret_concealed)
        })
    }

    /// Copy one or several items (at least one concealed) on a worker thread: one OS prompt
    /// (or the 60 s window) covers every concealed card of the action.
    fn spawn_secret_copy_items(
        &mut self,
        window: &ShelfWindow,
        ids: Vec<ItemId>,
        from_keyboard: bool,
        keep_open: bool,
    ) {
        let Some(id) = ids.first().cloned() else {
            return;
        };
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let error = api
                .copy_items_to_clipboard(&ids)
                .err()
                .map(|err| err.user_message());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    if error.is_none() {
                        w.set_pick_from_keyboard(from_keyboard);
                        w.set_pick_keep_open(keep_open);
                    }
                    w.invoke_card_secret_copy_finished(
                        id.0.into(),
                        error.unwrap_or_default().into(),
                    );
                }
            });
        });
    }

    /// Authenticate (or use the 60 s window) and open a protected file or link on a worker
    /// thread. Finishes like a copy: the shelf hands focus to the opened app.
    fn spawn_secret_open(&mut self, window: &ShelfWindow, id: ItemId) {
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let error = api.open_protected(&id).err().map(|err| err.user_message());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    if error.is_none() {
                        w.set_pick_from_keyboard(false);
                        w.set_pick_keep_open(false);
                        w.set_pick_external_launch(true);
                    }
                    w.invoke_card_secret_copy_finished(
                        id.0.into(),
                        error.unwrap_or_default().into(),
                    );
                }
            });
        });
    }

    /// Authenticate via the OS and transition `id` into the backend `Unlocked` state for 60 s
    /// without closing the shelf.
    fn spawn_secret_unlock(&mut self, window: &ShelfWindow, id: ItemId) {
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let error = api
                .unlock_secrets(std::slice::from_ref(&id))
                .err()
                .map(|err| err.user_message());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_card_secret_unlock_finished(
                        id.0.into(),
                        error.unwrap_or_default().into(),
                    );
                }
            });
        });
    }

    /// Run a 1 s UI ticker ONLY while the shelf is open and at least one backend secret unlock
    /// timer is active. Updates card unlocked badges / countdowns and clears expired ones.
    fn sync_secret_tick_timer(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let should_tick = {
            let s = state_rc.borrow();
            !s.suspended && s.api.has_unlocked_secrets()
        };
        if !should_tick {
            state_rc.borrow().secret_tick_timer.stop();
            return;
        }
        if state_rc.borrow().secret_tick_timer.running() {
            return;
        }
        let weak_state = Rc::downgrade(state_rc);
        let weak_window = window.as_weak();
        state_rc.borrow().secret_tick_timer.start(
            TimerMode::Repeated,
            Duration::from_secs(1),
            move || {
                let (Some(st), Some(w)) = (weak_state.upgrade(), weak_window.upgrade()) else {
                    return;
                };
                let (still_active, preview) = {
                    let s = st.borrow();
                    if s.suspended {
                        s.secret_tick_timer.stop();
                        return;
                    }
                    s.refresh_visible_secret_states(&w);
                    (s.api.has_unlocked_secrets(), Rc::clone(&s.preview))
                };
                if preview.is_open() {
                    preview.advance_secret_reveal_at(Instant::now());
                }
                if !still_active {
                    st.borrow().secret_tick_timer.stop();
                }
            },
        );
    }

    /// Run a lightweight 2 s existence check for tracked Drop files ONLY while the shelf is open
    /// and Drop has at least one item. Stopped completely on suspend (0 idle RAM / 0 wakeups).
    fn sync_drop_reconcile_timer(state_rc: &Rc<RefCell<Self>>) {
        let should_run = {
            let s = state_rc.borrow();
            !s.suspended && s.cached_counts.as_ref().is_some_and(|c| c.quick_send > 0)
        };
        if !should_run {
            state_rc.borrow().drop_reconcile_timer.stop();
            return;
        }
        if state_rc.borrow().drop_reconcile_timer.running() {
            return;
        }
        let weak_state = Rc::downgrade(state_rc);
        state_rc.borrow().drop_reconcile_timer.start(
            TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                let Some(st) = weak_state.upgrade() else {
                    return;
                };
                let (suspended, has_drops, api) = {
                    let s = st.borrow();
                    (
                        s.suspended,
                        s.cached_counts.as_ref().is_some_and(|c| c.quick_send > 0),
                        Arc::clone(&s.api),
                    )
                };
                if suspended || !has_drops {
                    st.borrow().drop_reconcile_timer.stop();
                    return;
                }
                api.reconcile_drops();
            },
        );
    }

    /// Update `secret_unlocked` and `secret_countdown` on visible concealed cards in place
    /// (zero store queries, zero thumbnail churn).
    fn refresh_visible_secret_states(&self, window: &ShelfWindow) {
        let count = self.visible_model.row_count();
        for i in 0..count {
            let Some(mut card) = self.visible_model.row_data(i) else {
                continue;
            };
            if !card.secret_concealed {
                continue;
            }
            let id = ItemId(card.id.to_string());
            let remaining = self.api.secret_unlock_remaining(&id);
            let unlocked = self.api.secret_unlocked(&id);
            let countdown: slint::SharedString = remaining
                .map(|d| format!("{}s", d.as_secs().max(1)))
                .unwrap_or_default()
                .into();
            if card.secret_unlocked != unlocked || card.secret_countdown != countdown {
                card.secret_unlocked = unlocked;
                card.secret_countdown = countdown;
                self.visible_model.set_row_data(i, card);
            }
        }
        if window.get_category_menu_open() {
            let mut menu_card = window.get_menu_card();
            if menu_card.secret_concealed {
                let id = ItemId(menu_card.id.to_string());
                let remaining = self.api.secret_unlock_remaining(&id);
                let unlocked = self.api.secret_unlocked(&id);
                let countdown: slint::SharedString = remaining
                    .map(|d| format!("{}s", d.as_secs().max(1)))
                    .unwrap_or_default()
                    .into();
                if menu_card.secret_unlocked != unlocked || menu_card.secret_countdown != countdown
                {
                    menu_card.secret_unlocked = unlocked;
                    menu_card.secret_countdown = countdown;
                    window.set_menu_card(menu_card);
                }
            }
        }
    }

    /// Authenticate (or use the 60 s window) and restore a concealed item as a plain item.
    fn spawn_secret_unprotect(&mut self, window: &ShelfWindow, id: ItemId) {
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let error = api.unprotect_item(&id).err().map(|err| err.user_message());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_card_secret_unprotect_finished(
                        id.0.into(),
                        error.unwrap_or_default().into(),
                    );
                }
            });
        });
    }

    /// Seal the plain items among `ids` ("Protect"). Never prompts: encrypting reveals nothing.
    fn protect_items(&mut self, window: &ShelfWindow, ids: Vec<ItemId>) {
        let mut done = 0;
        let mut failed = None;
        let mut updated = Vec::new();
        for id in ids {
            if self
                .item_by_id(&id)
                .or_else(|| self.api.store().get(&id))
                .is_some_and(|it| it.secret_concealed)
            {
                continue;
            }
            match self.api.protect_item(&id) {
                Ok(item) => {
                    done += 1;
                    self.paste_stack
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove_item(&id);
                    updated.push(item);
                }
                Err(err) => failed = Some(err),
            }
        }
        self.reload_all(window);
        let preview = Rc::clone(&self.preview);
        if let Some(item) = updated
            .into_iter()
            .find(|it| preview.target_id().as_ref() == Some(&it.id))
        {
            if !preview.is_editing() {
                preview.show_with_rich(&item, (false, false));
            }
        }
        match (done, failed) {
            (_, Some(err)) => self.show_error(window, format!("Couldn't protect this. {}", err.user_message())),
            // The card itself shows that it is protected now.
            (_, None) => {}
        }
    }

    fn begin_secret_value_edit(
        &mut self,
        window: &ShelfWindow,
        item: &Item,
        focus_title: bool,
    ) -> bool {
        if focus_title
            || !item.secret_concealed
            || item.secret_kind == Some(SecretKind::ProtectedFile)
        {
            return false;
        }
        if !self.secret_in_flight {
            self.pending_secret_edit = Some(item.id.clone());
            self.spawn_secret_reveal(window, item.id.clone());
        }
        true
    }

    fn spawn_secret_drop_auth(
        &mut self,
        window: &ShelfWindow,
        locked_ids: Vec<ItemId>,
        pending: PendingSecretDrop,
    ) {
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        self.pending_secret_drop = Some(pending);
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let error = api
                .authorize_protected_drag(&locked_ids)
                .err()
                .map(|err| err.user_message());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_secret_drop_auth_finished(error.unwrap_or_default().into());
                }
            });
        });
    }

    fn apply_tab_drop(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        ids: &[ItemId],
        tab_id: &str,
    ) {
        let mut any_applied = false;
        for item in ids {
            let action = {
                let state = state_rc.borrow();
                let categories: Vec<CategoryId> =
                    state.categories.iter().map(|c| c.id.clone()).collect();
                state
                    .api
                    .store()
                    .get(item)
                    .and_then(|it| tab_drop::resolve(tab_id, &it, &categories))
            };
            let id: slint::SharedString = item.as_str().into();
            match action {
                Some(tab_drop::CardDrop::Promote) => {
                    let mut state = state_rc.borrow_mut();
                    match state.api.promote(item) {
                        Ok(()) => {
                            state.reload_all(window);
                            state.toast(window, ToastKind::Success, Done::Saved.text(1));
                            any_applied = true;
                        }
                        Err(err) => state.show_error(window, format!("Couldn't save this. {}", err.user_message())),
                    }
                }
                Some(tab_drop::CardDrop::Favorite) => {
                    window.invoke_card_favorite(id);
                    any_applied = true;
                }
                Some(tab_drop::CardDrop::Category(category)) => {
                    window.invoke_card_add_to_category(id, category.as_str().into());
                    any_applied = true;
                }
                None => {}
            }
        }
        if any_applied {
            window.set_pulse_tab(tab_id.into());
            let weak = window.as_weak();
            state_rc.borrow().pulse_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(180),
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_pulse_tab("".into());
                    }
                },
            );
        }
    }

    /// Deliberate drop onto Quick Send: snapshot and validate the chosen target device and live
    /// item IDs first; prompt only if a concealed secret lacks an active 60 s grant; then dispatch
    /// through the memory-only protected Quick Send route (`send_unlocked_to_device`).
    fn drop_on_quick_send(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        item_ids: Vec<ItemId>,
        target: &str,
    ) {
        let sends = {
            let mut st = state_rc.borrow_mut();
            if tab_drop::send_target_device(target) == Some(tab_drop::SEND_TO_MORE) {
                st.pick_device(window, PendingPick::Cards(item_ids));
                return;
            }
            let devices = st.take_send_target(window, target);
            if devices.is_empty() {
                st.show_toast(window, "Add a device to send");
                return;
            }
            let store = st.api.store();
            let mut valid_ids = Vec::with_capacity(item_ids.len());
            let mut locked_ids = Vec::new();
            for id in item_ids {
                let Some(item) = store.get(&id) else {
                    continue;
                };
                if item.secret_concealed && !st.api.secret_unlocked(&id) {
                    locked_ids.push(id.clone());
                }
                valid_ids.push(id);
            }
            if valid_ids.is_empty() {
                return;
            }
            if !locked_ids.is_empty() {
                st.spawn_secret_drop_auth(
                    window,
                    locked_ids,
                    PendingSecretDrop::QuickSend {
                        devices,
                        item_ids: valid_ids,
                    },
                );
                return;
            }
            st.send_unlocked_to(devices, &valid_ids)
        };
        Self::track_sends(state_rc, window, sends);
    }

    fn send_unlocked_to(
        &self,
        devices: Vec<(DeviceId, String)>,
        ids: &[ItemId],
    ) -> Vec<(StartedSend, Option<SentItems>)> {
        devices
            .into_iter()
            .map(|(device, alias)| {
                let result = self.api.send_unlocked_to_device(&device, ids);
                let sent = SentItems {
                    device: device.clone(),
                    alias: alias.clone(),
                    ids: ids.to_vec(),
                    unlocked: true,
                };
                let started = StartedSend {
                    device,
                    alias,
                    result,
                };
                (started, Some(sent))
            })
            .collect()
    }

    /// Build the native OS drag payload for a card drag.
    ///
    /// - Ordinary items: standard `Files` / `Text` / `Mixed` via `drag_payload_for_items`.
    /// - Already-unlocked protected files (and no locked secrets in the batch): existing
    ///   `protected_drag_path` external file drag behavior.
    /// - Any locked secret (text, link, note, or protected file) or unlocked non-file secret:
    ///   `DragPayload::Opaque(token)` containing only opaque item IDs and ZERO plaintext or file
    ///   paths so arbitrary external apps reject the drag while Slipstream's own drop target
    ///   routes internal category / Favorites / Quick Send drops and authenticates at drop time.
    fn build_card_drag_payload(
        &self,
        window: &ShelfWindow,
        ids: &[ItemId],
    ) -> Option<cloudwind_platform::DragPayload> {
        let store = self.api.store();
        let mut items: Vec<Item> = ids
            .iter()
            .map(|drag_id| {
                let card = self.item_by_id(drag_id);
                match card {
                    Some(item)
                        if item.payload.is_pending()
                            || matches!(item.payload, Payload::Text(_)) =>
                    {
                        store.get(&item.id)
                    }
                    other => other,
                }
            })
            .collect::<Option<Vec<_>>>()?;
        for item in items.iter_mut().filter(|it| it.lane == Lane::Locked) {
            if let Payload::File { path, .. } = &mut item.payload {
                match self.api.protected_drag_path(&item.id) {
                    Ok(copy) => *path = copy,
                    Err(err) => {
                        self.show_error(window, err.user_message());
                        return None;
                    }
                }
            }
        }
        let any_concealed = items.iter().any(|item| item.secret_concealed);
        let any_locked_secret = items
            .iter()
            .any(|item| item.secret_concealed && !self.api.secret_unlocked(&item.id));

        if any_concealed && !any_locked_secret {
            for item in items.iter_mut().filter(|item| item.secret_concealed) {
                if item.secret_kind == Some(SecretKind::ProtectedFile) {
                    let path = match self.api.protected_drag_path(&item.id) {
                        Ok(path) => path,
                        Err(err) => {
                            self.show_error(window, err.user_message());
                            return None;
                        }
                    };
                    item.kind = Kind::File;
                    item.payload = Payload::File {
                        path,
                        name: String::new(),
                        size: 0,
                        mime: String::new(),
                        sha256: None,
                    };
                } else {
                    match self.api.reveal_secret(&item.id) {
                        Ok(text) => {
                            if cloudwind_shelf_core::detect_kind(&text) == Kind::Link {
                                item.kind = Kind::Link;
                                item.payload = Payload::Url(text);
                            } else {
                                item.kind = Kind::Text;
                                item.payload = Payload::Text(text);
                            }
                        }
                        Err(err) => {
                            self.show_error(window, err.user_message());
                            return None;
                        }
                    }
                }
            }
            let refs: Vec<&Item> = items.iter().collect();
            drag_payload_for_items(&refs)
        } else if any_concealed {
            let token = ids
                .iter()
                .map(|id| id.0.as_str())
                .collect::<Vec<_>>()
                .join(",");
            Some(cloudwind_platform::DragPayload::Opaque(token))
        } else {
            let refs: Vec<&Item> = items.iter().collect();
            drag_payload_for_items(&refs)
        }
    }

    /// Authenticate and unseal a concealed secret on a worker thread for transient preview.
    fn spawn_secret_reveal(&mut self, window: &ShelfWindow, id: ItemId) {
        if self.secret_in_flight {
            return;
        }
        self.secret_in_flight = true;
        window.set_secret_auth_in_flight(true);
        window.invoke_secret_auth_started();
        self.preview.set_secret_verifying(&id, true);
        let api = Arc::clone(&self.api);
        let weak = window.as_weak();
        std::thread::spawn(move || {
            let (text, error) = match api.reveal_secret(&id) {
                Ok(text) => (text, String::new()),
                Err(err) => (String::new(), err.user_message()),
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.invoke_card_secret_reveal_finished(id.0.into(), text.into(), error.into());
                }
            });
        });
    }

    /// What dragging `id` carries: the whole multi-selection (on-screen order) when `id` is part
    /// of it, otherwise just `id`.
    fn drag_ids_for(&mut self, id: &ItemId) -> Vec<ItemId> {
        match self.multi_selected_ids() {
            Some(ids) if ids.contains(id) => ids,
            _ => vec![id.clone()],
        }
    }

    /// Mark `id` (carrying `ids`) as dragged and place the in-shelf send box on the side of the
    /// card row farther from the dragged card ([`tab_drop::send_zone_at_start`]).
    fn begin_card_drag(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        id: &ItemId,
        ids: Vec<ItemId>,
    ) {
        // Read layout geometry before borrowing state (bindings may call back into Rust).
        let stride = window.get_card_stride();
        let scroll = window.get_card_scroll_x();
        let pad = window.get_list_pad();
        let extent = window.get_card_viewport_extent();
        let card_len = if window.get_vertical() {
            window.get_card_height()
        } else {
            window.get_card_width()
        };
        let (index, reduced, card_send_motion) = {
            let mut s = state_rc.borrow_mut();
            let index = s.index_of_id(id);
            s.dragging = true;
            s.drag_item = s.item_by_id(id);
            s.drag_ids = ids;
            s.settle_pills(window);
            (index, s.reduced_motion, Rc::clone(&s.card_send_motion))
        };
        if let Some(i) = index {
            let start = pad + i as f32 * stride - scroll;
            window.set_card_send_at_start(tab_drop::send_zone_at_start(start, card_len, extent));
        }
        {
            let mut s = state_rc.borrow_mut();
            s.set_send_open(window, false);
            s.sync_send_spread(window);
        }
        window.set_card_drop_tab("".into());
        window.set_card_dragging(true);
        card_send_motion.show(reduced);
    }

    fn start_send(state_rc: &Rc<RefCell<Self>>, window: &ShelfWindow, item_ids: Vec<ItemId>) {
        Self::start_send_inner(state_rc, window, item_ids, false);
    }

    fn start_send_inner(
        state_rc: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        item_ids: Vec<ItemId>,
        allow_unlocked_secrets: bool,
    ) {
        let (started, sent) = {
            let mut st = state_rc.borrow_mut();
            st.sync_devices(window);
            let Some(dev_id) = st.selected_device.clone() else {
                st.show_toast(window, "Add a device to send");
                return;
            };
            let alias = window.get_selected_device_alias().to_string();
            // What is visible of a locked collection is unlocked.
            let from_locked = item_ids
                .iter()
                .filter_map(|id| st.item_by_id(id))
                .any(|item| item.lane == Lane::Locked);
            let sent = SentItems {
                device: dev_id,
                alias: alias.clone(),
                ids: item_ids,
                unlocked: allow_unlocked_secrets || from_locked,
            };
            (st.send_again(&sent), sent)
        };
        Self::track_sends(state_rc, window, vec![(started, Some(sent))]);
    }

    fn send_again(&self, sent: &SentItems) -> StartedSend {
        StartedSend {
            device: sent.device.clone(),
            alias: sent.alias.clone(),
            result: if sent.unlocked {
                self.api.send_unlocked_to_device(&sent.device, &sent.ids)
            } else {
                self.api.send_to_device(&sent.device, &sent.ids)
            },
        }
    }

    /// "Retry" on a failed send: every send that failed, in its order.
    fn retry_send(state: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let Some(failure) = state.borrow_mut().send_queue.failure.take() else {
            return;
        };
        let sends = failure
            .retry
            .into_iter()
            .map(|sent| (state.borrow().send_again(&sent), Some(sent)))
            .collect();
        Self::track_sends(state, window, sends);
    }

    /// Follow sends that belong together: one, or the same items to several devices.
    fn track_sends(
        state: &Rc<RefCell<Self>>,
        window: &ShelfWindow,
        sends: Vec<(StartedSend, Option<SentItems>)>,
    ) {
        if sends.is_empty() {
            return;
        }
        let mut st = state.borrow_mut();
        st.send_clear_timer.stop();
        let idle = st.send_queue.pending.is_empty();
        let started = sends.iter().any(|(send, _)| send.result.is_ok());
        if idle {
            // A failure still on screen stays part of what "Retry" repeats.
            let failure = st.send_queue.failure.take();
            st.send_queue = SendQueue::default();
            st.send_queue.failure = failure.filter(|_| !started);
            st.send_queue.batch_id = Some(format!(
                "send:{}",
                NEXT_SEND_BATCH_ID.fetch_add(1, Ordering::Relaxed)
            ));
        }
        let one_drop = sends.iter().enumerate().all(|(i, (send, items))| {
            let ids = |items: &Option<SentItems>| items.as_ref().map(|sent| sent.ids.clone());
            ids(items) == ids(&sends[0].1)
                && !sends[..i].iter().any(|(before, _)| before.device == send.device)
        });
        st.send_queue.spread = if idle && one_drop && sends.len() > 1 { sends.len() } else { 0 };
        for (send, items) in sends {
            let StartedSend { alias, result, .. } = send;
            let handle = match result {
                Ok(handle) => handle,
                Err(err) => {
                    let progress = SendProgress {
                        state: SendState::Failed(err.user_message()),
                        bytes_sent: 0,
                        bytes_total: 0,
                        items_done: 0,
                        items_total: 0,
                    };
                    let status = build_send_status(&alias, &progress);
                    let before = st.send_queue.failure.take();
                    let failure = SendFailure::new(before, status, items, false);
                    window.set_send_status(failure.status.clone());
                    st.send_queue.failure = Some(failure);
                    if let Some(hook) = &st.on_send_batch {
                        hook(NotchEvent::Single {
                            notice: StatusNotice::Failed,
                            device: alias,
                            item: None,
                        });
                    } else if let Some(hook) = &st.on_send_notice {
                        hook(StatusNotice::Failed, &alias);
                    }
                    continue;
                }
            };
            st.send_queue.pending.push_back(TrackedSend {
                handle,
                alias,
                items,
            });
        }
        if !started {
            return;
        }
        let queue = &st.send_queue;
        if idle {
            drop(st);
            Self::poll_send(state, window);
        } else {
            let mut status = window.get_send_status();
            update_queue_label(&mut status, queue.completed, queue.pending.len());
            window.set_send_status(status);
            if queue.failure.is_none() && queue.batch_total_items <= 1 {
                let waiting = queue.pending.len() - usize::from(!queue.waiting);
                if let Some(hook) = &st.on_send_batch {
                    hook(NotchEvent::Single {
                        notice: StatusNotice::Queued(waiting),
                        device: String::new(),
                        item: None,
                    });
                } else if let Some(hook) = &st.on_send_notice {
                    hook(StatusNotice::Queued(waiting), "");
                }
            }
        }
    }

    /// A drop on several devices: put the ones that are done or moving before those that wait for
    /// their device.
    fn poll_spread(&mut self) {
        if self.send_queue.spread == 0 {
            return;
        }
        let api = Arc::clone(&self.api);
        let queue = &mut self.send_queue;
        let pending = std::mem::take(&mut queue.pending);
        let mut ranked: Vec<(u8, TrackedSend)> = pending
            .into_iter()
            .map(|send| {
                let rank = match api.send_progress(&send.handle).state {
                    SendState::Queued => 2,
                    SendState::Sending => 1,
                    _ => 0,
                };
                (rank, send)
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        queue.pending = ranked.into_iter().map(|(_, send)| send).collect();
    }

    fn poll_send(state: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        let mut st = state.borrow_mut();
        st.poll_spread();
        let hook = st.on_send_notice.clone();
        let batch_hook = st.on_send_batch.clone();
        let api = st.api.clone();
        let queue = &mut st.send_queue;
        // The same items go to each of these.
        let spread = queue.spread as u32;
        while let Some(head) = queue.pending.front() {
            let progress = api.send_progress(&head.handle);
            let mut status = build_send_status(&head.alias, &progress);
            // Measure aggregate batch totals without polling non-head handles (avoids side effects).
            let extra_queued = (queue.pending.len() - 1) as u32;
            let pending_items = progress.items_total.max(1).saturating_add(extra_queued);
            let total_items = if spread > 0 {
                progress.items_total.max(1)
            } else {
                queue.delivered + queue.failed + pending_items
            }
            .max(queue.batch_total_items);
            queue.batch_total_items = total_items;

            if !progress.state.is_finished() {
                let count = queue.pending.len();
                let waiting = progress.state == SendState::Queued;
                if total_items > 1 {
                    let batch_id = queue
                        .batch_id
                        .get_or_insert_with(|| {
                            format!(
                                "send:{}",
                                NEXT_SEND_BATCH_ID.fetch_add(1, Ordering::Relaxed)
                            )
                        })
                        .clone();
                    let (done_items, bytes_done, bytes_total, target) = if spread > 0 {
                        (
                            progress.items_done,
                            progress.bytes_sent,
                            progress.bytes_total,
                            SendQueue::devices_label(spread as usize),
                        )
                    } else {
                        let target = queue.target.as_deref().unwrap_or(head.alias.as_str());
                        (
                            queue.delivered + progress.items_done,
                            queue.completed_bytes.saturating_add(progress.bytes_sent),
                            queue.completed_bytes.saturating_add(progress.bytes_total),
                            target.to_owned(),
                        )
                    };
                    if let Some(bh) = &batch_hook {
                        bh(NotchEvent::BatchProgress {
                            batch_id,
                            direction: TransferDirection::Sending,
                            device: target,
                            done: done_items,
                            total: total_items,
                            bytes_done,
                            bytes_total,
                        });
                    }
                } else if waiting && !queue.waiting && queue.failure.is_none() {
                    if let Some(bh) = &batch_hook {
                        bh(NotchEvent::Single {
                            notice: StatusNotice::Queued(count),
                            device: String::new(),
                            item: None,
                        });
                    } else if let Some(h) = &hook {
                        h(StatusNotice::Queued(count), "");
                    }
                }
                if waiting && !queue.waiting && queue.failure.is_none() && batch_hook.is_none() {
                    if let Some(h) = &hook {
                        h(StatusNotice::Queued(count), "");
                    }
                }
                queue.waiting = waiting;
                let delay = if waiting {
                    queue.wait_polls = (queue.wait_polls + 1).min(4);
                    450 << (queue.wait_polls - 1)
                } else if spread > 0 || total_items > 1 && batch_hook.is_some() {
                    queue.wait_polls = 0;
                    250
                } else {
                    queue.wait_polls = 0;
                    450
                };
                if spread > 0 {
                    status = build_send_status(&SendQueue::devices_label(spread as usize), &progress);
                } else {
                    update_queue_label(&mut status, queue.completed, count);
                }
                if let Some(failure) = &queue.failure {
                    status = failure.status.clone();
                }
                window.set_send_status(status);
                let weak = window.as_weak();
                let state = Rc::downgrade(state);
                st.poll_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(delay),
                    move || {
                        if let (Some(w), Some(state)) = (weak.upgrade(), state.upgrade()) {
                            Self::poll_send(&state, &w);
                        }
                    },
                );
                return;
            }

            let head = queue.pending.pop_front().expect("queue head");
            queue.completed += 1;
            queue.waiting = false;
            queue.wait_polls = 0;
            let head_total = progress.items_total.max(1);
            let head_done = progress.items_done;
            let head_failed = if status.is_error
                || matches!(progress.state, SendState::Expired | SendState::Cancelled)
            {
                head_total.saturating_sub(head_done)
            } else {
                0
            };
            queue.delivered += head_done;
            queue.failed += head_failed;
            queue.completed_bytes = queue.completed_bytes.saturating_add(progress.bytes_total);
            if head_done > 0 {
                queue.reached += 1;
                let target_slot = queue.target.get_or_insert_with(|| head.alias.clone());
                if *target_slot != head.alias {
                    target_slot.clear();
                }
            }
            if status.is_error {
                let before = queue.failure.take();
                queue.failure = Some(SendFailure::new(
                    before,
                    status.clone(),
                    head.items,
                    head_done > 0,
                ));
                if batch_hook.is_none() {
                    if let Some(h) = &hook {
                        h(StatusNotice::Failed, &head.alias);
                    }
                }
            }
            if !queue.pending.is_empty() {
                continue;
            }

            if spread > 0 {
                // One drop, whatever number of devices it went to.
                queue.delivered = queue.delivered.div_ceil(queue.reached.max(1));
                queue.failed = 0;
                if queue.reached > 1 {
                    queue.target = Some(SendQueue::devices_label(queue.reached as usize));
                }
                if let Some(failure) = &queue.failure {
                    queue.target = Some(failure.status.target_alias.to_string());
                }
            }
            let target = queue
                .target
                .as_deref()
                .unwrap_or(head.alias.as_str())
                .to_owned();
            let batch_id = queue
                .batch_id
                .clone()
                .unwrap_or_else(|| "send:0".to_owned());
            let is_batch = queue.batch_total_items > 1 && (spread == 0 || queue.failure.is_none());
            if is_batch {
                let total = queue.batch_total_items.max(queue.delivered + queue.failed);
                let failed = queue.failed;
                let succeeded = queue.delivered;
                if let Some(bh) = &batch_hook {
                    bh(NotchEvent::BatchComplete {
                        batch_id,
                        direction: TransferDirection::Sending,
                        device: target.clone(),
                        succeeded,
                        total,
                        failed,
                    });
                }
            } else if queue.failure.is_some() {
                if let Some(bh) = &batch_hook {
                    bh(NotchEvent::Single {
                        notice: StatusNotice::Failed,
                        device: target.clone(),
                        item: None,
                    });
                }
            }

            if let Some(failure) = &queue.failure {
                window.set_send_status(failure.status.clone());
                return;
            }
            if queue.delivered > 0 {
                let pill_target = queue.target.as_deref().unwrap_or_default();
                let notice = if queue.delivered == 1 {
                    StatusNotice::Sent
                } else {
                    StatusNotice::SentItems(queue.delivered)
                };
                status = build_send_status(
                    pill_target,
                    &SendProgress {
                        state: SendState::Done,
                        ..progress
                    },
                );
                let (lead, device) = status_notch_text(notice, pill_target);
                status.state_label = if device.is_empty() {
                    lead
                } else {
                    format!("{lead} {device}")
                }
                .into();
                if !is_batch {
                    if let Some(bh) = &batch_hook {
                        bh(NotchEvent::Single {
                            notice,
                            device: pill_target.to_owned(),
                            item: None,
                        });
                    }
                }
                if let Some(h) = &hook {
                    h(notice, pill_target);
                }
            }
            window.set_send_status(status);
            let weak = window.as_weak();
            let state = Rc::downgrade(state);
            st.send_clear_timer
                .start(TimerMode::SingleShot, SEND_SUCCESS_LINGER, move || {
                    if let (Some(w), Some(state)) = (weak.upgrade(), state.upgrade()) {
                        Self::clear_send_status(&state, &w);
                    }
                });
            return;
        }
    }

    fn clear_send_status(state: &Rc<RefCell<Self>>, window: &ShelfWindow) {
        {
            let mut st = state.borrow_mut();
            st.send_queue.failure = None;
            if !st.send_queue.pending.is_empty() {
                drop(st);
                Self::poll_send(state, window);
                return;
            }
            st.send_clear_timer.stop();
            st.send_queue = SendQueue::default();
            st.sync_devices(window);
        }
        window.set_send_status(empty_send_status());
    }
}

/// Order for Tab cycling, as on screen: Quick Send, Favorites, then the `tabs` pills (All and the
/// collections), wrapping around.
fn cycled_tab(active: &str, tabs: &[String], step: i32) -> String {
    let order: Vec<&str> = ["quick-send", "favorites"]
        .into_iter()
        .chain(tabs.iter().map(String::as_str))
        .collect();
    let len = order.len() as i32;
    let at = order
        .iter()
        .position(|id| *id == active)
        .map_or(1, |i| i as i32);
    order[(at + step).rem_euclid(len) as usize].to_owned()
}

/// The collection a search query names: the first whose name starts with the query, ignoring
/// case (`tabs` holds `(id, label)` pairs; All is not a target).
fn search_jump_target<'a>(
    query: &str,
    tabs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<(&'a str, &'a str)> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    tabs.into_iter()
        .filter(|(id, _)| *id != "history")
        .find(|(_, label)| label.to_lowercase().starts_with(&query))
}

fn refresh_search_jump(window: &ShelfWindow, query: &str) {
    let tabs: Vec<(slint::SharedString, slint::SharedString)> = window
        .get_tabs()
        .iter()
        .map(|tab| (tab.id, tab.label))
        .collect();
    let target = search_jump_target(
        query,
        tabs.iter().map(|(id, label)| (id.as_str(), label.as_str())),
    );
    let (id, label) = target.unwrap_or_default();
    window.set_search_jump_id(id.into());
    window.set_search_jump_label(label.into());
}

/// The next number after `from` (going down when `step` is negative) whose bit is set in
/// `mask`, wrapping around at `count`. Numbers past the mask always count. -1 if none is left.
fn cursor_step(mask: i32, count: i32, from: i32, step: i32) -> i32 {
    let allowed = |n: i32| n >= 31 || mask & (1 << n) != 0;
    let mut at = from;
    for _ in 0..count {
        at = if step < 0 { at - 1 } else { at + 1 };
        if at >= count {
            at = 0;
        } else if at < 0 {
            at = count - 1;
        }
        if allowed(at) {
            return at;
        }
    }
    -1
}

fn reorder_target(pills: &[Option<(f32, f32)>], count: usize, source: usize, center: f32) -> usize {
    // Model index zero is All. The other built-in pills sit outside this model.
    if source == 0 || source >= count {
        return source;
    }
    let mut target = 1;
    for (index, geometry) in pills.iter().take(count).enumerate().skip(1) {
        if index != source && geometry.is_some_and(|(x, width)| center > x + width / 2.0) {
            target += 1;
        }
    }
    target
}

fn update_queue_label(status: &mut SendStatusData, completed: usize, pending: usize) {
    let label = if status.queued {
        status.detail = "".into();
        format!("{pending}  Added to queue")
    } else if completed + pending > 1 && !status.finished {
        let sending = format!("Dropping {} of {}", completed + 1, completed + pending);
        status.verb = sending.clone().into();
        sending
    } else {
        return;
    };
    status.state_label = label.into();
    status.full_text = status.state_label.clone();
}

fn storage_error_copy(health: &StorageHealth, fallback_err: Option<&str>) -> (String, String) {
    let title = match health.kind {
        StorageHealthKind::ReadOnlyOrLocked => "Can't save to your library",
        StorageHealthKind::DiskFull => "The disk is full",
        StorageHealthKind::Corrupt => "Your library is damaged",
        StorageHealthKind::NewerSchema => "Update Perch",
        StorageHealthKind::Ok => "Can't open your library",
    };
    let body = health.banner_text().unwrap_or_else(|| {
        fallback_err.map(str::to_owned).unwrap_or_else(|| {
            "Nothing was deleted. Restart Perch to try again.".to_owned()
        })
    });
    (title.to_owned(), body)
}

/// Backend-independent (Slint core), so the hidden shelf frees its dropped cards and overlays on
/// every OS, not only with the Windows platform.
fn flush_item_tree(window: &ShelfWindow) {
    let inner = i_slint_core::window::WindowInner::from_pub(window.window());
    if let Some(root) = inner.try_component() {
        i_slint_core::item_tree::ensure_item_tree_instantiated(&root);
    }
}

/// Drives a [`ShelfWindow`] against a [`ShelfApi`], keeping the UI synchronized with the store.
pub struct ShelfController {
    id: u64,
    window: ShelfWindow,
    state: Rc<RefCell<ControllerState>>,
    // x/width of each `tabs` pill relative to the tab row, reported by Slint.
    pill_geometry: Rc<RefCell<Vec<Option<(f32, f32)>>>>,
    subscribe_live: bool,
}

impl Drop for ShelfController {
    fn drop(&mut self) {
        SHELF_EVENT_SINKS.with(|m| m.borrow_mut().remove(&self.id));
    }
}

impl ShelfController {
    /// Attach a controller using wall-clock time and start listening for live `store.subscribe()`
    /// events.
    pub fn attach(window: ShelfWindow, api: Arc<dyn ShelfApi>) -> Self {
        Self::attach_inner(window, api, Box::new(cloudwind_shelf_core::now_secs), true)
    }

    /// Attach a controller with a deterministic timestamp (for tests and reproducible screenshots)
    /// without spawning a background subscriber thread.
    pub fn attach_deterministic(window: ShelfWindow, api: Arc<dyn ShelfApi>, now: u64) -> Self {
        let ctrl = Self::attach_inner(window, api, Box::new(move || now), false);
        ctrl.preview().set_fixed_now(Some(now));
        ctrl
    }

    fn attach_inner(
        window: ShelfWindow,
        api: Arc<dyn ShelfApi>,
        clock: Box<dyn Fn() -> u64>,
        subscribe_live: bool,
    ) -> Self {
        window.set_app_version(env!("CARGO_PKG_VERSION").into());
        window.on_about_icon(app_icon);
        window.global::<Theme>().set_variant(ShelfTheme::Dark);
        window.invoke_sync_palette();
        let (muted_swatches, tonal_swatches) = category_swatch_rows();
        window.set_color_swatches_muted(ModelRc::new(VecModel::from(muted_swatches)));
        window.set_color_swatches_tonal(ModelRc::new(VecModel::from(tonal_swatches)));
        window.on_category_color_info(|hex| category_color_swatch_info(hex.as_str()));

        let card_send_motion = notch_motion::CardSendMotion::new(&window);

        let state = Rc::new(RefCell::new(ControllerState {
            api: Arc::clone(&api),
            downloads: downloads::Downloads::default(),
            locks: locks::Locks::default(),
            clock,
            active_tab: ActiveTab::History,
            search_query: String::new(),
            search_tokens: Vec::new(),
            search_suggestions: Vec::new(),
            search_suggestions_open: false,
            search_facets_cache: None,
            suggestion_icons: HashMap::new(),
            filter_mode: false,
            type_filter: None,
            present_types_cache: None,
            reduced_motion: false,
            pill_swap: PillSwap::default(),
            pill_timer: Timer::default(),
            scroll_rest: Timer::default(),
            total_items: 0,
            window_offset: 0,
            window_items: Vec::new(),
            visible_model: Rc::new(VecModel::default()),
            visible_ids: Vec::new(),
            visible_bound: false,
            visible_dirty: true,
            visible_time_minute: 0,
            tabs_model: Rc::new(VecModel::default()),
            tabs_bound: false,
            cached_counts: None,
            ordered_selected_cache: None,
            categories: Vec::new(),
            first_visible: 0,
            visible_count: 8,
            selection: SelectionState::default(),
            thumbs: ThumbnailCache::new(),
            rich_cache: rich_card::RichPreviewCache::new(),
            artwork_range: 0..0,
            selected_device: None,
            drop_devices: Vec::new(),
            send_open: false,
            send_queue: SendQueue::default(),
            poll_timer: Timer::default(),
            send_clear_timer: Timer::default(),
            on_send_notice: None,
            on_send_batch: None,
            timestamp_timer: Timer::default(),
            secret_tick_timer: Timer::default(),
            drop_reconcile_timer: Timer::default(),
            open_events: None,
            saving: HashSet::new(),
            secret_in_flight: false,
            pending_secret_edit: None,
            pending_secret_drop: None,
            pending_pick: None,
            toast_timer: Timer::default(),
            deferred_toast: Cell::default(),
            pending_delete: Vec::new(),
            undo_timer: Timer::default(),
            suspended: false,
            dragging: false,
            drag_item: None,
            drag_ids: Vec::new(),
            card_send_motion,
            pulse_timer: Timer::default(),
            theme: ThemeMode::Dark,
            link_previews_enabled: true,
            // Tests and screenshots load previews inline; the agent decodes on a worker.
            preview: preview_view::PreviewView::new(&window, !subscribe_live),
            paste_stack: Arc::new(std::sync::Mutex::new(
                cloudwind_shelf_core::PasteStack::new(),
            )),
            stack_view_active: false,
            stack_exiting: None,
            stack_exit_timer: Timer::default(),
            stack_exit_finish_cb: None,
            stack_known_ids: Vec::new(),
            stack_arrive_timer: Timer::default(),
            last_card_click: None,
            double_click_interval: cloudwind_platform::double_click_time(),
            copied_flash_timer: Timer::default(),
        }));

        state.borrow_mut().downloads.owner = Rc::downgrade(&state);
        Self::wire_callbacks(&window, &state);
        // Kept apart from `state`: Slint reports pill geometry during layout, which can run
        // while `state` is borrowed.
        let pill_geometry: Rc<RefCell<Vec<Option<(f32, f32)>>>> = Rc::default();
        {
            let pills = Rc::clone(&pill_geometry);
            window.on_tab_pill_geometry(move |index, x, width| {
                let Ok(index) = usize::try_from(index) else {
                    return;
                };
                let mut pills = pills.borrow_mut();
                if pills.len() <= index {
                    pills.resize(index + 1, None);
                }
                pills[index] = Some((x, width));
            });
        }
        {
            let pills = Rc::clone(&pill_geometry);
            let weak = window.as_weak();
            window.on_tab_reorder_target(move |source, center| {
                let Some(w) = weak.upgrade() else {
                    return source;
                };
                let count = w.get_tabs().row_count();
                reorder_target(&pills.borrow(), count, source as usize, center) as i32
            });
        }
        window.on_cursor_step(cursor_step);
        {
            let weak = window.as_weak();
            window.on_tab_index(move |id| {
                weak.upgrade()
                    .and_then(|w| w.get_tabs().iter().position(|tab| tab.id == id))
                    .map_or(-1, |index| index as i32)
            });
        }
        {
            let state = Rc::downgrade(&state);
            let weak = window.as_weak();
            window.on_category_reordered(move |id, anchor| {
                if let (Some(st), Some(w)) = (state.upgrade(), weak.upgrade()) {
                    let mut st = st.borrow_mut();
                    let result = st.api.store().reorder_category(
                        &CategoryId(id.to_string()),
                        &CategoryId(anchor.to_string()),
                    );
                    match result {
                        Ok(()) => st.reload_all(&w),
                        Err(err) => st.show_error(&w, err.user_message()),
                    }
                }
            });
        }
        let controller = Self {
            id: NEXT_CONTROLLER_ID.fetch_add(1, Ordering::Relaxed),
            window,
            state,
            pill_geometry,
            subscribe_live,
        };
        controller.resume();
        controller
    }

    /// Refresh and subscribe while the window is open. Store and device updates wake
    /// the UI thread, where one callback applies the available events.
    pub fn resume(&self) {
        let mut state = self.state.borrow_mut();
        state.suspended = false;
        state.restore_ready_copy(&self.window);
        if self.subscribe_live && state.open_events.is_none() {
            let pending = Arc::new(AtomicBool::new(false));
            let controller_id = self.id;
            SHELF_EVENT_SINKS.with(|sinks| {
                sinks.borrow_mut().insert(
                    controller_id,
                    (
                        Rc::downgrade(&self.state),
                        self.window.as_weak(),
                        Arc::clone(&pending),
                    ),
                );
            });
            let wake: cloudwind_shelf_core::EventWake =
                Arc::new(move || schedule_shelf_events(controller_id, &pending));
            state.thumbs.enable_async(Arc::clone(&wake));
            state.open_events = Some(OpenShelfEvents {
                store: state.api.store().subscribe_with_wake(Arc::clone(&wake)),
                devices: state.api.subscribe_devices_with_wake(Arc::clone(&wake)),
                wake,
            });
            let window = self.window.as_weak();
            let weak = Rc::downgrade(&self.state);
            state
                .timestamp_timer
                .start(TimerMode::Repeated, Duration::from_secs(60), move || {
                    let (Some(window), Some(state)) = (window.upgrade(), weak.upgrade()) else {
                        return;
                    };
                    let mut state = state.borrow_mut();
                    if state.visible_timestamps_changed(&window) {
                        state.sync_visible_cards(&window);
                    }
                });
        }
        state.reload_all(&self.window);
        state.resume_locks(&self.window);
        let has_drops = state
            .cached_counts
            .as_ref()
            .is_some_and(|c| c.quick_send > 0);
        drop(state);
        ControllerState::sync_secret_tick_timer(&self.state, &self.window);
        ControllerState::sync_drop_reconcile_timer(&self.state);
        // Defer external drop-file existence checks slightly so opening the shelf never blocks
        // its first frame on filesystem stat calls, and never run after the shelf hides or when
        // Drop is empty.
        if has_drops {
            let weak = Rc::downgrade(&self.state);
            Timer::single_shot(Duration::from_millis(120), move || {
                if let Some(st) = weak.upgrade() {
                    let api = {
                        let s = st.borrow();
                        if s.suspended {
                            return;
                        }
                        Arc::clone(&s.api)
                    };
                    api.reconcile_drops();
                }
            });
        }
    }

    /// Freeze the preview's canvas and stop loading while the shelf fades.
    /// Returns whether the shelf needs the shared fade.
    pub fn begin_hide(&self) -> bool {
        {
            let mut state = self.state.borrow_mut();
            state.last_card_click = None;
            state.copied_flash_timer.stop();
        }
        self.window.set_slint_pick_modifier_held(false);
        self.window.set_os_pick_modifier_held(false);
        self.preview().begin_shelf_hide()
    }

    /// Suspend store refreshes and release models and cached images when hidden.
    pub fn suspend(&self) {
        self.window.set_reorder_source(-1);
        self.window.set_reorder_target(-1);
        self.window.set_stack_drag_source(-1);
        self.window.set_stack_drag_target(-1);
        self.window.set_stack_drag_delta(0.0);
        let mut state = self.state.borrow_mut();
        state.last_card_click = None;
        state.clear_copied_flash(&self.window);
        self.window.set_slint_pick_modifier_held(false);
        self.window.set_os_pick_modifier_held(false);
        // A hidden shelf can't offer Undo any more.
        state.deferred_toast.set(None);
        state.commit_pending_delete(&self.window);
        state.suspend_locks();
        state.hide_toast(&self.window);
        state.pill_timer.stop();
        state.stack_exit_timer.stop();
        state.stack_arrive_timer.stop();
        state.stack_exiting = None;
        state.stack_exit_finish_cb = None;
        state.stack_known_ids.clear();
        state.stack_view_active = false;
        self.window.set_stack_exit_active(false);
        self.window.set_exiting_stack_item("".into());
        self.window.set_arrival_pending(false);
        self.window.set_arriving_item("".into());
        // A send in flight keeps its `poll_timer`: closing the shelf never stops a transfer, and
        // its status (and the host's success hook) still update while hidden.
        state.selection.clear();
        self.window.set_selected_count(0);
        // Type-filter mode and the selected filter are sticky for the session: they survive a
        // hide/show and only the grid pill leaves filter mode. Only the presence cache and
        // the pill model are dropped here; `resume` recomputes them from the store.
        state.present_types_cache = None;
        state.search_facets_cache = None;
        state.dismiss_search_suggestions(&self.window);
        let showing_filters = state.filter_mode;
        state.pill_swap.snap_to(showing_filters);
        state
            .pill_swap
            .apply(&self.window, 1 + state.categories.len(), 0);
        self.window.set_filter_pills(ModelRc::default());
        self.window.set_card_dragging(false);
        state.set_send_open(&self.window, false);
        state.card_send_motion.snap_hidden();
        state.cancel_pick(&self.window);
        // Free the preview's raster, text and canvas with the rest (wipes frontend plaintext
        // while keeping the backend's 60 s unlock timer authoritative across shelf hide/show).
        state.preview.finish_shelf_hide();
        state.pending_secret_drop = None;
        state.secret_tick_timer.stop();
        state.drop_reconcile_timer.stop();
        state.suspended = true;
        state.downloads.pressed = None;
        state.downloads.thumbnails = HashSet::new();
        state.detach_download();
        state.timestamp_timer.stop();
        state.open_events = None;
        state.total_items = 0;
        state.window_offset = 0;
        state.window_items = Vec::new();
        state.visible_ids = Vec::new();
        state.visible_model.set_vec(Vec::new());
        state.visible_bound = false;
        state.visible_dirty = true;
        state.cached_counts = None;
        state.ordered_selected_cache = None;
        let is_light = state.theme == ThemeMode::Light;
        state.thumbs = ThumbnailCache::new();
        state.thumbs.set_light_theme(is_light);
        state.rich_cache = rich_card::RichPreviewCache::new();
        state.search_suggestions = Vec::new();
        if state.search_tokens.is_empty() {
            state.search_tokens = Vec::new();
        }
        SHELF_EVENT_SINKS.with(|m| m.borrow_mut().remove(&self.id));
        self.window.set_visible_cards(ModelRc::default());
        state.tabs_model.set_vec(Vec::new());
        state.tabs_bound = false;
        self.window.set_tabs(ModelRc::default());
        self.window.set_categories(ModelRc::default());
        self.window.set_devices(ModelRc::default());
        self.window.set_send_targets(ModelRc::default());
        self.window.set_category_menu_open(false);
        self.window.set_pill_menu_open(false);
        self.window.set_show_about(false);
        self.window.set_adding_category(false);
        self.window.set_menu_card(CardData::default());
        // Slint Repeaters and Conditionals reconcile their child component vectors lazily on the
        // next item-tree traversal. Because the hidden window stops painting, traverse once now so
        // dropped ShelfCards (and their thumbnail/icon SharedPixelBuffers), tabs, and overlays are
        // actually freed while closed.
        flush_item_tree(&self.window);
    }

    pub fn is_dragging(&self) -> bool {
        self.state.borrow().dragging
    }

    /// Perf-harness counters (docs/perf/HARNESS.md): `[materialised cards, rows held in the Rust
    /// card window, cached artwork rasters, their bytes, cached source icons]`.
    #[doc(hidden)]
    pub fn perf_card_counters(&self) -> [usize; 5] {
        let state = self.state.borrow();
        [
            state.visible_model.row_count(),
            state.window_items.len(),
            state.thumbs.len() - state.thumbs.icon_count(),
            state.thumbs.cached_thumb_bytes(),
            state.thumbs.icon_count(),
        ]
    }

    /// While one of our own cards is being dragged, the drop target under the window point
    /// (logical pixels): a droppable tab pill (Favorites or a category), or
    /// [`tab_drop::CARD_SEND_TARGET`] for the in-shelf Quick Send box when a phone can take it, or
    /// one of the devices it has opened into.
    pub fn card_drop_tab_at(&self, x: f32, y: f32) -> Option<String> {
        if self.dragged_item().is_none()
            || self.window.get_mode() != UiShelfMode::Normal
            || self.window.get_show_about()
        {
            return None;
        }
        let (row, pills) = self.tab_row_geometry();
        let favorites_row = self.favorites_row_geometry();
        let send_target = self.send_target_at(x, y);
        let state = self.state.borrow();
        let categories: Vec<CategoryId> = state.categories.iter().map(|c| c.id.clone()).collect();
        let store = state.api.store();
        let dragged_items: Vec<Item> = if state.drag_ids.is_empty() {
            state.drag_item.iter().cloned().collect()
        } else {
            state
                .drag_ids
                .iter()
                .filter_map(|id| state.item_by_id(id).or_else(|| store.get(id)))
                .collect()
        };
        if dragged_items.is_empty() {
            return None;
        }
        for item in &dragged_items {
            if let Some(tab) = tab_drop::drop_target_at(&row, &pills, &categories, item, x, y) {
                return Some(tab.to_owned());
            }
            if let Some((row, pills)) = &favorites_row {
                if let Some(tab) = tab_drop::drop_target_at(row, pills, &categories, item, x, y) {
                    return Some(tab.to_owned());
                }
            }
        }
        // Any dragged item — including locked concealed secrets — can target Quick Send while a
        // sendable paired device exists; authentication happens only after an intentional drop.
        send_target
    }

    /// Quick Send or the device under (x, y). Moving onto it opens it into its devices when there
    /// are several; moving off folds them back.
    fn send_target_at(&self, x: f32, y: f32) -> Option<String> {
        let w = &self.window;
        let over = usize::try_from(w.invoke_send_target_at(x, y)).ok();
        let mut state = self.state.borrow_mut();
        let several = state.drop_devices.iter().filter(|d| d.can_send()).count() > 1;
        state.set_send_open(w, over.is_some() && several);
        let index = over?;
        let target = if index == 0 {
            (state.drop_devices.first()?.can_send()).then(|| tab_drop::CARD_SEND_TARGET.to_owned())
        } else {
            let target = w.get_send_targets().row_data(index)?;
            target.sendable.then(|| target.id.to_string())
        };
        w.set_send_hot_target(target.as_ref().map_or(-1, |_| index as i32));
        target
    }

    /// The drag is no longer over the shelf.
    pub fn close_send_targets(&self) {
        self.state.borrow_mut().set_send_open(&self.window, false);
    }

    /// Something from another app was dropped on the send target `target` (from
    /// [`Self::drop_target_at`]): `send` it to the devices that stands for, now or once one of
    /// them is picked. The shelf must be back in normal mode.
    pub fn send_dropped(
        &self,
        target: &str,
        send: impl FnOnce(Vec<(DeviceId, String)>) -> Vec<StartedSend> + 'static,
    ) {
        if tab_drop::send_target_device(target) == Some(tab_drop::SEND_TO_MORE) {
            let pick = PendingPick::Host(Box::new(send));
            self.state.borrow_mut().pick_device(&self.window, pick);
            return;
        }
        let devices = self.state.borrow_mut().take_send_target(&self.window, target);
        if devices.is_empty() {
            self.show_toast_kind(ToastKind::Error, "Add a device to send");
            return;
        }
        self.track_sends(send(devices));
    }

    /// Drag mode (something dragged in from another app): the drop target under the window
    /// point (logical pixels). A History or collection pill in the tab row wins, then
    /// `"quick-send"` for the Quick Send box or `"history"` for the dashed drop zone; `""`
    /// when the point accepts nothing.
    pub fn drop_target_at(&self, x: f32, y: f32) -> String {
        if self.window.get_mode() != UiShelfMode::Drag || self.window.get_show_about() {
            return String::new();
        }
        let (row, pills) = self.tab_row_geometry();
        let pill = {
            let state = self.state.borrow();
            let categories: Vec<CategoryId> =
                state.categories.iter().map(|c| c.id.clone()).collect();
            tab_drop::import_target_at(&row, &pills, &categories, x, y).map(str::to_owned)
        };
        let send = self.send_target_at(x, y);
        if let Some(target) = pill.or(send) {
            return target;
        }
        self.window.invoke_drop_target_at(x, y).to_string()
    }

    /// The tab row's window geometry and its droppable pills (Favorites, History and every
    /// category), in logical pixels.
    fn tab_row_geometry(&self) -> (tab_drop::RowGeometry, Vec<tab_drop::PillRect>) {
        // Read layout-dependent geometry before borrowing state or the pill list: evaluating
        // it may run the tab row's geometry callbacks.
        let w = &self.window;
        let row = tab_drop::RowGeometry {
            origin_x: w.get_tab_row_x(),
            origin_y: w.get_tab_row_y(),
            height: w.get_tab_row_height(),
            clip_left: w.get_tab_clip_x(),
            clip_right: (w.get_tab_clip_x() + w.get_tab_clip_width() - w.get_tab_pinned_cover())
                .max(w.get_tab_clip_x()),
        };
        let tabs = w.get_tabs();
        // Left/right shelves keep Favorites on the fixed upper row (`favorites_row_geometry`).
        let mut pills = Vec::with_capacity(tabs.row_count() + 1);
        if !w.get_vertical() {
            pills.push(tab_drop::PillRect {
                id: tab_drop::FAVORITES_TAB.to_owned(),
                x: w.get_fav_pill_x(),
                width: w.get_fav_pill_width(),
            });
        }
        let geometry = self.pill_geometry.borrow().clone();
        pills.extend(
            tabs.iter()
                .zip(geometry.iter())
                .filter_map(|(tab, geometry)| {
                    let (x, width) = (*geometry)?;
                    Some(tab_drop::PillRect {
                        id: tab.id.to_string(),
                        x,
                        width,
                    })
                }),
        );
        (row, pills)
    }

    /// Left/right shelves: the upper pill row, which doesn't scroll, as a one-pill row holding
    /// Favorites. `None` on top/bottom shelves, where Favorites is part of the scrolling row.
    fn favorites_row_geometry(&self) -> Option<(tab_drop::RowGeometry, Vec<tab_drop::PillRect>)> {
        let w = &self.window;
        if !w.get_vertical() {
            return None;
        }
        let (x, width) = (w.get_fav_pill_window_x(), w.get_fav_pill_width());
        let row = tab_drop::RowGeometry {
            origin_x: x,
            origin_y: w.get_fav_pill_window_y(),
            height: w.get_tab_row_height(),
            clip_left: x,
            clip_right: x + width,
        };
        let pill = tab_drop::PillRect {
            id: tab_drop::FAVORITES_TAB.to_owned(),
            x: 0.0,
            width,
        };
        Some((row, vec![pill]))
    }

    /// Track a card drag over the shelf window. Returns true when the highlighted pill changed
    /// (the caller repaints, since OLE owns the message loop during the drag).
    pub fn card_drag_over(&self, x: f32, y: f32) -> bool {
        let was = (self.window.get_send_open(), self.window.get_send_hot_target());
        let target = self.card_drop_tab_at(x, y).unwrap_or_default();
        self.set_card_drop_tab(&target)
            || was != (self.window.get_send_open(), self.window.get_send_hot_target())
    }

    /// The card drag left the shelf window or ended. Returns true when a highlight was cleared.
    pub fn card_drag_leave(&self) -> bool {
        let was_open = self.window.get_send_open();
        self.close_send_targets();
        self.set_card_drop_tab("") || was_open
    }

    fn set_card_drop_tab(&self, target: &str) -> bool {
        if self.window.get_card_drop_tab() == target {
            return false;
        }
        self.window.set_card_drop_tab(target.into());
        true
    }

    /// Test hook: build the native drag payload that dragging `id` would pass to `start_drag`
    /// (verifies locked secrets produce `DragPayload::Opaque` with zero plaintext or temp files).
    #[doc(hidden)]
    pub fn drag_payload_for_test(&self, id: &ItemId) -> Option<cloudwind_platform::DragPayload> {
        let mut state = self.state.borrow_mut();
        let ids = state.drag_ids_for(id);
        state.build_card_drag_payload(&self.window, &ids)
    }

    /// Test hook: mark `id` as the card being dragged (or clear it) without starting an OLE drag.
    #[doc(hidden)]
    pub fn set_dragged_card_for_test(&self, id: Option<&ItemId>) {
        let ids = id.and_then(|id| {
            let mut state = self.state.borrow_mut();
            state.contains_item_id(id).then(|| state.drag_ids_for(id))
        });
        match (id, ids) {
            (Some(id), Some(ids)) => {
                ControllerState::begin_card_drag(&self.state, &self.window, id, ids)
            }
            _ => {
                let (reduced, card_send_motion) = {
                    let mut state = self.state.borrow_mut();
                    state.dragging = false;
                    state.drag_item = None;
                    state.drag_ids.clear();
                    (state.reduced_motion, Rc::clone(&state.card_send_motion))
                };
                self.close_send_targets();
                self.window.set_card_drop_tab("".into());
                self.window.set_card_dragging(false);
                card_send_motion.hide(reduced);
            }
        }
    }

    /// Deterministically advance the drag-to-send box fade-in/out by `dt` (for tests and
    /// mid-animation screenshots). Returns whether the transition is still running.
    pub fn step_card_send(&self, dt: Duration) -> bool {
        let motion = Rc::clone(&self.state.borrow().card_send_motion);
        motion.step(dt)
    }

    /// Everything the current card drag carries (the multi-selection, or the one card), in
    /// on-screen order. Empty when no card is being dragged.
    pub fn dragged_items(&self) -> Vec<ItemId> {
        let state = self.state.borrow();
        if state.dragging {
            state.drag_ids.clone()
        } else {
            Vec::new()
        }
    }

    /// Apply a drop of `ids` (from [`Self::dragged_items`]) on `target`, a value from
    /// [`Self::card_drop_tab_at`]: `"quick-send"` sends them to the selected phone (prompting at
    /// drop time for any locked concealed secret, then using the protected memory-only route); a
    /// tab pill moves/stars sealed items by ID without prompting (the secret stays sealed).
    pub fn drop_cards_on_target(&self, ids: &[ItemId], target: &str) {
        if ids.is_empty() {
            return;
        }
        if tab_drop::send_target_device(target).is_some() {
            ControllerState::drop_on_quick_send(&self.state, &self.window, ids.to_vec(), target);
            return;
        }
        let actionable_ids: Vec<ItemId> = {
            let state = self.state.borrow();
            let categories: Vec<CategoryId> =
                state.categories.iter().map(|c| c.id.clone()).collect();
            let store = state.api.store();
            ids.iter()
                .filter(|id| {
                    store
                        .get(id)
                        .and_then(|it| tab_drop::resolve(target, &it, &categories))
                        .is_some()
                })
                .cloned()
                .collect()
        };
        if actionable_ids.is_empty() {
            return;
        }
        ControllerState::apply_tab_drop(&self.state, &self.window, &actionable_ids, target);
    }

    /// The card being dragged right now, if any.
    pub fn dragged_item(&self) -> Option<ItemId> {
        let state = self.state.borrow();
        state
            .dragging
            .then(|| state.drag_item.as_ref().map(|it| it.id.clone()))
            .flatten()
    }

    /// Apply a card dropped on a tab pill. Uses the same Save, category and Star callbacks as the card menu. A drop that would change nothing is ignored.
    pub fn drop_card_on_tab(&self, item: &ItemId, tab_id: &str) {
        let action = {
            let state = self.state.borrow();
            let categories: Vec<CategoryId> =
                state.categories.iter().map(|c| c.id.clone()).collect();
            state
                .api
                .store()
                .get(item)
                .and_then(|it| tab_drop::resolve(tab_id, &it, &categories))
        };
        let id: slint::SharedString = item.as_str().into();
        match action {
            Some(tab_drop::CardDrop::Promote) => {
                let mut state = self.state.borrow_mut();
                match state.api.promote(item) {
                    Ok(()) => {
                        state.reload_all(&self.window);
                        state.toast(&self.window, ToastKind::Success, Done::Saved.text(1));
                    }
                    Err(err) => {
                        state.show_error(&self.window, format!("Couldn't save this. {}", err.user_message()))
                    }
                }
            }
            Some(tab_drop::CardDrop::Favorite) => self.window.invoke_card_favorite(id),
            Some(tab_drop::CardDrop::Category(category)) => self
                .window
                .invoke_card_add_to_category(id, category.as_str().into()),
            None => return,
        }
        self.pulse_tab(tab_id);
    }

    fn pulse_tab(&self, tab_id: &str) {
        self.window.set_pulse_tab(tab_id.into());
        let weak = self.window.as_weak();
        self.state.borrow().pulse_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(180),
            move || {
                if let Some(w) = weak.upgrade() {
                    w.set_pulse_tab("".into());
                }
            },
        );
    }

    pub fn selected_device(&self) -> Option<DeviceId> {
        self.state.borrow().selected_device.clone()
    }

    pub fn select_device(&self, id: &DeviceId) {
        let mut state = self.state.borrow_mut();
        state.selected_device = Some(id.clone());
        state.sync_devices(&self.window);
    }

    /// Display progress for the transfers started by one native drop.
    pub fn track_sends(&self, sends: Vec<StartedSend>) {
        let sends = sends.into_iter().map(|send| (send, None)).collect();
        ControllerState::track_sends(&self.state, &self.window, sends);
    }

    pub fn on_send_notice(&self, hook: impl Fn(StatusNotice, &str) + 'static) {
        self.state.borrow_mut().on_send_notice = Some(Rc::new(hook));
    }

    pub fn on_closed_download(&self, hook: impl Fn(NotchEvent) + Send + Sync + 'static) {
        self.state.borrow_mut().downloads.notify_closed = Some(Arc::new(hook));
    }

    pub fn on_send_batch(&self, hook: impl Fn(NotchEvent) + 'static) {
        self.state.borrow_mut().on_send_batch = Some(Rc::new(hook));
    }

    pub fn show_send_failure(&self) {
        let failure = self.state.borrow().send_queue.failure.clone();
        if let Some(SendFailure { status, item, .. }) = failure {
            if let Some(id) = item {
                let item = self.state.borrow().api.store().get(&id);
                if let Some(item) = item {
                    let tab = item.category.as_ref().map_or(
                        if item.lane == Lane::QuickSend {
                            "quick-send"
                        } else {
                            "history"
                        },
                        CategoryId::as_str,
                    );
                    self.window.set_search_query("".into());
                    self.window.invoke_search_changed("".into());
                    self.select_tab(tab);
                    self.select_type_filter(None);
                    let mut st = self.state.borrow_mut();
                    if let Some(index) = st.index_of_id(&id) {
                        st.selection.focused_index = index;
                        st.sync_visible_cards(&self.window);
                        drop(st);
                        self.window.invoke_ensure_card_visible(index as i32);
                    }
                }
            }
            self.window.set_send_status(status);
        }
    }

    /// Whether a success is waiting to clear itself (for tests).
    pub fn send_auto_clear_pending(&self) -> bool {
        self.state.borrow().send_clear_timer.running()
    }

    pub fn show_toast(&self, message: impl Into<String>) {
        self.state.borrow().show_toast(&self.window, message);
    }

    /// Show a toast of a given kind (`Deleted` toasts are only meaningful from the controller,
    /// which owns the Undo state).
    pub fn show_toast_kind(&self, kind: ToastKind, message: impl Into<String>) {
        self.state.borrow().toast(&self.window, kind, message);
    }

    /// Whether a delete is waiting out its Undo window (for tests).
    pub fn undo_pending(&self) -> bool {
        !self.state.borrow().pending_delete.is_empty()
    }

    /// End the Undo window now, deleting the pending items (for tests and hosts).
    pub fn commit_pending_delete(&self) {
        self.state.borrow_mut().commit_pending_delete(&self.window);
    }

    /// Shared Paste Stack state machine for native hosts to arm/advance/disarm.
    pub fn paste_stack(&self) -> Arc<std::sync::Mutex<cloudwind_shelf_core::PasteStack>> {
        Arc::clone(&self.state.borrow().paste_stack)
    }

    /// Refresh the Paste Stack pill count, armed label, visible card `#N` badges, and (when in
    /// `ShelfMode::Stack`) the live stack card row.
    pub fn sync_paste_stack(&self) {
        self.state.borrow_mut().sync_paste_stack_ui(&self.window);
    }

    /// Update Paste Stack host status (whether OS paste-advance is available and any short status
    /// note such as "Preparing a concealed secret…" or the Wayland fallback message).
    pub fn set_stack_status(&self, can_advance: bool, note: &str) {
        self.window.set_stack_can_advance(can_advance);
        self.window.set_stack_status_note(note.into());
    }

    /// Notify the live Stack Shelf that `popped_id` was confirmed pasted and left the front of
    /// the shared [`PasteStack`]. Animates that single card exiting before shifting remaining
    /// cards (or completes immediately under reduced motion / outside Stack mode). When
    /// `finished` is `true`, invokes `on_finished` once the final card finishes exiting.
    pub fn notify_stack_item_pasted(
        &self,
        popped_id: &ItemId,
        finished: bool,
        mut on_finished: Option<Box<dyn FnOnce()>>,
    ) {
        let should_animate = {
            let mut st = self.state.borrow_mut();
            if !st.stack_view_active || st.reduced_motion {
                st.stack_exit_timer.stop();
                st.stack_exiting = None;
                st.stack_exit_finish_cb = None;
                self.window.set_stack_exit_active(false);
                self.window.set_exiting_stack_item("".into());
                st.sync_paste_stack_ui(&self.window);
                false
            } else {
                let exiting = st
                    .window_items
                    .iter()
                    .find(|it| &it.id == popped_id)
                    .cloned()
                    .or_else(|| {
                        let store = st.api.store();
                        store
                            .try_get_card(popped_id)
                            .ok()
                            .flatten()
                            .or_else(|| store.get(popped_id))
                    });
                st.stack_exiting = exiting;
                st.stack_exit_finish_cb = if finished { on_finished.take() } else { None };
                self.window
                    .set_exiting_stack_item(popped_id.0.as_str().into());
                self.window.set_stack_exit_active(true);
                st.reload_stack_items(&self.window);
                let state_rc = Rc::clone(&self.state);
                let weak = self.window.as_weak();
                st.stack_exit_timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(150),
                    move || {
                        if let Some(w) = weak.upgrade() {
                            ControllerState::finish_stack_exit(&state_rc, &w);
                        }
                    },
                );
                true
            }
        };
        if !should_animate && finished {
            if let Some(cb) = on_finished {
                cb();
            }
        }
    }

    /// Test hook: deterministically complete an in-flight stack card exit animation without waiting.
    #[doc(hidden)]
    pub fn step_stack_exit_for_test(&self) {
        ControllerState::finish_stack_exit(&self.state, &self.window);
    }

    /// Use `stack` as this shelf's Paste Stack. Native hosts own one stack for the whole
    /// session so collect mode works before the shelf window exists and outlives it.
    pub fn set_paste_stack(&self, stack: Arc<std::sync::Mutex<cloudwind_shelf_core::PasteStack>>) {
        self.state.borrow_mut().paste_stack = stack;
        self.sync_paste_stack();
    }

    /// Queue the explicitly selected cards (on-screen order, skipping concealed secrets and
    /// cards already queued) for the Paste Stack shortcut. Returns how many were added; a
    /// focused but unselected card does not count.
    pub fn stack_explicit_selection(&self) -> usize {
        let mut s = self.state.borrow_mut();
        let ids = s.explicit_selected_in_order();
        if s.defer_files(&self.window, &ids, downloads::Action::Stack) {
            return 0;
        }
        let added = s.enqueue_for_stack(&ids);
        s.sync_paste_stack_ui(&self.window);
        added
    }

    fn wire_callbacks(window: &ShelfWindow, state: &Rc<RefCell<ControllerState>>) {
        locks::wire(window, state);
        window.on_is_search_text(|text| {
            // Slint encodes named keys (arrows, function keys, etc.) as private-use chars.
            !text.is_empty()
                && text
                    .chars()
                    .all(|ch| !ch.is_control() && !('\u{f700}'..='\u{f748}').contains(&ch))
        });

        // Search (combines with current tab, active filter chips, and type filter; never invalidates presence cache)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_search_changed(move |query| {
                if let Some(w) = weak.upgrade() {
                    refresh_search_jump(&w, &query);
                    {
                        let mut s = st.borrow_mut();
                        s.search_query = query.to_string();
                        s.first_visible = 0;
                        s.reload_items_only(&w);
                        s.refresh_search_suggestions(&w, false);
                    }
                    w.invoke_reset_scroll();
                    #[cfg(windows)]
                    cloudwind_platform::input_trace::mark("search-updated", 0);
                }
            });
        }

        // Inline Power Search filter chips & suggestions
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_search_token_removed(move |chip_id| {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut()
                        .remove_search_token_by_id(&w, chip_id.as_str());
                    w.invoke_reset_scroll();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_search_token_popped(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().pop_search_token(&w);
                    w.invoke_reset_scroll();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_search_suggestion_accepted(move |action_id| {
                if let Some(w) = weak.upgrade() {
                    let id = action_id.as_str();
                    if let Some(cat_id) = id.strip_prefix("cat:") {
                        w.invoke_tab_selected(cat_id.into());
                        w.invoke_focus_cards();
                        return;
                    }
                    let token = {
                        let s = st.borrow();
                        s.search_suggestions
                            .iter()
                            .find(|sug| sug.action_id() == id)
                            .and_then(|sug| match &sug.action {
                                SearchSuggestionAction::AddToken(t) => Some(t.clone()),
                                SearchSuggestionAction::JumpCategory { .. } => None,
                            })
                            .or_else(|| SearchToken::from_chip_id(id))
                    };
                    if let Some(token) = token {
                        st.borrow_mut().add_search_token(&w, token, true);
                        w.invoke_reset_scroll();
                        w.invoke_focus_search();
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_open_search_suggestions(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().refresh_search_suggestions(&w, true);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_dismiss_search_suggestions(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().dismiss_search_suggestions(&w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_clear_search_all(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().clear_search_and_tokens(&w);
                    w.invoke_reset_scroll();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_show_in_context(move |id| {
                if let Some(w) = weak.upgrade() {
                    let hint = (!id.is_empty()).then(|| ItemId(id.to_string()));
                    let target = st.borrow_mut().show_in_context(&w, hint.as_ref());
                    if let Some(idx) = target {
                        w.invoke_ensure_card_visible(idx as i32);
                        w.invoke_focus_cards();
                    }
                }
            });
        }

        // Lane cycling: Tab / Shift+Tab cycle the lanes; Cmd+digits pick cards on macOS.
        window.set_mac_keys(cfg!(target_os = "macos"));
        window.set_pick_hints_require_modifier(HIDE_PICK_HINTS_UNTIL_MODIFIER);
        {
            let weak = window.as_weak();
            window.on_cycle_tab(move |step| {
                if let Some(w) = weak.upgrade() {
                    let tabs: Vec<String> =
                        w.get_tabs().iter().map(|tab| tab.id.to_string()).collect();
                    let next = cycled_tab(&w.get_active_tab_id(), &tabs, step);
                    w.invoke_tab_selected(next.into());
                }
            });
        }

        // Tab switch
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_tab_selected(move |tab_id| {
                if let Some(w) = weak.upgrade() {
                    {
                        let mut s = st.borrow_mut();
                        let next = ActiveTab::from_tab_id(tab_id.as_str());
                        if next == ActiveTab::QuickSend {
                            s.api.reconcile_drops();
                        }
                        if next != s.active_tab {
                            if let ActiveTab::Category(category) = &next {
                                s.api
                                    .prioritize_collection_files(&CategoryId(category.clone()));
                            }
                            s.active_tab = next;
                            s.type_filter = None;
                            s.invalidate_present_types();
                        }
                        s.search_query.clear();
                        s.search_tokens.clear();
                        s.invalidate_search_facets();
                        s.first_visible = 0;
                        s.last_card_click = None;
                        w.set_search_query("".into());
                        refresh_search_jump(&w, "");
                        s.sync_search_tokens_ui(&w);
                        s.dismiss_search_suggestions(&w);
                        s.reload_items_only(&w);
                        // Someone who chooses a locked collection wants to see what is in it.
                        if s.active_lock() == cloudwind_shelf_core::CollectionLock::Closed {
                            s.lock_action(&w, "open", "");
                        }
                    }
                    w.invoke_reset_scroll();
                }
            });
        }

        // Grid (Type-Filter) toggle
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_filter_toggle_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    let is_open = st.borrow().filter_mode;
                    if is_open {
                        ControllerState::close_filter_mode(&st, &w);
                    } else {
                        ControllerState::open_filter_mode(&st, &w);
                    }
                }
            });
        }

        // Type-filter pill click (select, or click again to clear)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_type_filter_clicked(move |type_id| {
                if let Some(w) = weak.upgrade() {
                    let Some(tf) = TypeFilter::parse(type_id.as_str()) else {
                        return;
                    };
                    {
                        let mut s = st.borrow_mut();
                        let next = if s.type_filter == Some(tf) {
                            None
                        } else {
                            Some(tf)
                        };
                        s.type_filter = next;
                        // Keep any inline Kind token in sync with the Grid type filter pills.
                        if s.search_tokens
                            .iter()
                            .any(|t| matches!(t, SearchToken::Kind(_)))
                        {
                            s.search_tokens
                                .retain(|t| !matches!(t, SearchToken::Kind(_)));
                            if let Some(k) = next {
                                s.search_tokens.insert(0, SearchToken::Kind(k));
                            }
                            s.sync_search_tokens_ui(&w);
                        }
                        s.invalidate_search_facets();
                        s.first_visible = 0;
                        s.reload_items_only(&w);
                    }
                    w.invoke_reset_scroll();
                }
            });
        }

        // Inline add-category flow
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_add_category_submitted(move |raw_name| {
                let name = raw_name.trim().to_owned();
                if name.is_empty() {
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    let added = {
                        let mut s = st.borrow_mut();
                        let existing = s.api.store().categories();
                        let id = make_category_id(&name, &existing);
                        let next_pos = existing
                            .iter()
                            .map(|c| c.position)
                            .max()
                            .map(|m| m + 1)
                            .unwrap_or(0);
                        let cat = Category {
                            id: id.clone(),
                            name: name.clone(),
                            position: next_pos,
                            color: None,
                        };
                        match s.api.store().upsert_category(cat) {
                            Ok(()) => {
                                s.active_tab = ActiveTab::Category(id.0);
                                s.search_query.clear();
                                w.set_search_query("".into());
                                // The new pill appears selected; no toast needed.
                                let _ = &name;
                                s.reload_all(&w);
                                true
                            }
                            Err(err) => {
                                s.show_error(&w, format!("Couldn't make this collection. {}", err.user_message()));
                                false
                            }
                        }
                    };
                    if added {
                        w.invoke_reset_scroll();
                        w.invoke_scroll_tabs_to_end();
                    }
                }
            });
        }

        // Category pill right-click menu: set/clear colour (S8)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_category_set_color(move |cat_id, color_hex| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let cid = CategoryId(cat_id.to_string());
                    let color = if color_hex.trim().is_empty() {
                        None
                    } else {
                        Some(color_hex.to_string())
                    };
                    match s.api.set_category_color(&cid, color) {
                        Ok(()) => {
                            s.reload_all(&w);
                            if w.get_pill_menu_open() && w.get_pill_menu_cat_id() == cat_id {
                                let stored = s
                                    .categories
                                    .iter()
                                    .find(|c| c.id == cid)
                                    .and_then(|c| c.color.as_deref())
                                    .unwrap_or("");
                                w.set_pill_menu_color(stored.into());
                            }
                        }
                        Err(err) => {
                            s.show_error(&w, format!("Couldn't change the color. {}", err.user_message()));
                        }
                    }
                }
            });
        }

        // Category pill right-click menu: Private toggle (S7)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_category_toggle_private(move |cat_id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let cid = CategoryId(cat_id.to_string());
                    let currently_shared = s.api.category_shared(&cid).unwrap_or(true);
                    let next_shared = !currently_shared;
                    match s.api.set_category_shared(&cid, next_shared) {
                        Ok(()) => {
                            s.reload_all(&w);
                            if w.get_pill_menu_open() && w.get_pill_menu_cat_id() == cat_id {
                                w.set_pill_menu_private(!next_shared);
                            }
                            s.show_toast(
                                &w,
                                if next_shared {
                                    "Sync on"
                                } else {
                                    "Sync off"
                                },
                            );
                        }
                        Err(err) => {
                            s.show_error(&w, format!("Couldn't change this. {}", err.user_message()));
                        }
                    }
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_category_set_cloud(move |cat_id, cloud| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let id = CategoryId(cat_id.to_string());
                    match s.api.set_category_cloud(&id, cloud) {
                        Ok(()) => {
                            s.reload_all(&w);
                            if w.get_pill_menu_open() && w.get_pill_menu_cat_id() == cat_id {
                                w.set_pill_menu_cloud_off(s.api.category_cloud(&id) == Some(false));
                            }
                        }
                        Err(err) => s.show_error(&w, format!("Couldn't change this. {}", err.user_message())),
                    }
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_category_backup_off(move |cat_id, remove_from_drive| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let id = CategoryId(cat_id.to_string());
                    match s.api.turn_off_category_backup(&id, remove_from_drive) {
                        Ok(()) => s.reload_all(&w),
                        Err(err) => s.show_error(&w, format!("Couldn't change this. {}", err.user_message())),
                    }
                }
            });
        }

        // Category pill right-click menu: Delete category (S7; items stay uncategorized)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_category_delete(move |cat_id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let cid = CategoryId(cat_id.to_string());
                    if s.api.collection_lock(&cid) != cloudwind_shelf_core::CollectionLock::None {
                        s.lock_action(&w, "delete", &cat_id);
                        return;
                    }
                    match s.api.delete_category(&cid) {
                        Ok(()) => {
                            s.reload_all(&w);
                            s.show_toast(&w, "Collection deleted");
                        }
                        Err(err) => {
                            s.show_error(&w, format!("Couldn't delete this collection. {}", err.user_message()));
                        }
                    }
                }
            });
        }

        // Horizontal virtualization window update
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_visible_range_changed(move |first, count| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let next_first = first.max(0) as usize;
                    let next_count = count.max(1) as usize;
                    if s.first_visible != next_first || s.visible_count != next_count {
                        s.first_visible = next_first;
                        s.visible_count = next_count;

                        s.sync_visible_cards(&w);
                        let api = Arc::clone(&s.api);
                        s.scroll_rest
                            .start(TimerMode::SingleShot, SCROLL_REST, move || {
                                api.store().release_memory();
                            });
                    }
                }
            });
        }

        // Card click (single select, double-click copy, Ctrl-toggle, Shift-range)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_clicked(move |_id, index, ctrl, shift| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    if index >= 0 {
                        let idx = index as usize;
                        if let Some(clicked_id) = s.item_at_loaded(idx).map(|it| it.id) {
                            let now = Instant::now();
                            let is_double_click = !ctrl
                                && !s.double_click_interval.is_zero()
                                && s.last_card_click.as_ref().is_some_and(
                                    |(prev_id, prev_at, prev_shift)| {
                                        prev_id == &clicked_id
                                            && shift == *prev_shift
                                            && now.saturating_duration_since(*prev_at)
                                                <= s.double_click_interval
                                    },
                                );
                            if is_double_click {
                                if s.stack_view_active {
                                    // Inside the live Paste Stack view, double-clicking a card
                                    // stages/pastes that item out of turn without closing the stack.
                                    s.last_card_click = None;
                                    let plain = shift
                                        || s.paste_stack
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .plain_text();
                                    let is_text = s.item_by_id(&clicked_id).is_some_and(|it| {
                                        matches!(it.kind, Kind::Text | Kind::Link)
                                    });
                                    let res = if plain && is_text {
                                        s.api.copy_as_plain_text(&clicked_id)
                                    } else {
                                        s.api.copy_to_clipboard(&clicked_id)
                                    };
                                    match res {
                                        Ok(()) => {
                                            s.flash_copied_card(&w, &clicked_id);
                                            let out_id = clicked_id.0.clone();
                                            drop(s);
                                            w.invoke_stack_paste_item(out_id.into());
                                        }
                                        Err(err) => s.show_error(&w, err.user_message()),
                                    }
                                    return;
                                }
                                // Double-click copies via the exact same path as Enter (auto-paste
                                // where applicable, shelf-close behaviour, and secret auth rules).
                                // Shift+double-click copies as plain text (matching Shift+Enter).
                                // Never opens the preview.
                                s.last_card_click = None;
                                s.selection.select_only(idx, clicked_id);
                                s.invalidate_selection_order();
                                s.sync_visible_cards(&w);
                                if shift {
                                    s.pick_focused_plain(&w);
                                } else {
                                    s.pick_focused(&w, false);
                                }
                                return;
                            }
                            if ctrl {
                                s.last_card_click = None;
                            } else {
                                s.last_card_click = Some((clicked_id.clone(), now, shift));
                            }
                            let total = s.total_items;
                            // Compute range IDs before mutating selection if Shift is held.
                            let shift_ids = if shift {
                                let anchor = s
                                    .selection
                                    .anchor_index
                                    .unwrap_or(idx)
                                    .min(total.saturating_sub(1));
                                let (lo, hi) = if anchor <= idx {
                                    (anchor, idx)
                                } else {
                                    (idx, anchor)
                                };
                                s.ids_in_range(lo, hi)
                            } else {
                                Vec::new()
                            };
                            s.selection.click_with_range(
                                total,
                                idx,
                                ctrl,
                                shift,
                                &clicked_id,
                                |_, _| shift_ids,
                            );
                            s.invalidate_selection_order();
                            let ids = s.ordered_selected_ids();
                            s.request_files(&w, &ids);
                            s.sync_visible_cards(&w);
                            // A click only selects. An open preview follows the clicked card,
                            // as it follows the arrow keys; the eye icon and Space open it.
                            // Concealed secrets follow too: they preview in the locked state.
                            let preview = Rc::clone(&s.preview);
                            if preview.is_open() && !preview.is_editing() {
                                let item = s.full_item_for_preview_at(idx);
                                drop(s);
                                preview.follow_with_rich(item.as_ref().map(|(it, r)| (it, *r)));
                            }
                        }
                    }
                }
            });
        }

        // Card eye icon: show, switch or hide the preview of that card (keeps the selection).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_preview_clicked(move |_id, index| {
                let Some(w) = weak.upgrade() else { return };
                let Ok(idx) = usize::try_from(index) else {
                    return;
                };
                let mut s = st.borrow_mut();
                s.last_card_click = None;
                let Some((item, rich_kinds)) = s.full_item_for_preview_at(idx) else {
                    return;
                };
                s.request_files(&w, std::slice::from_ref(&item.id));
                s.selection.focused_index = idx;
                s.sync_visible_cards(&w);
                let preview = Rc::clone(&s.preview);
                // Concealed secrets open in the locked state; the preview's Reveal button
                // authenticates. With previews off, the eye copies the secret instead.
                if item.secret_concealed && !preview.enabled() {
                    s.spawn_secret_copy(&w, item.id, false);
                } else {
                    drop(s);
                    preview.click_with_rich(&item, rich_kinds);
                }
            });
        }

        // Open action (context menu "Open" and preview header "Open")
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_open(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    if let Some(item) = s.api.store().get(&item_id) {
                        if item.payload.is_pending() {
                            s.request_files(&w, std::slice::from_ref(&item_id));
                            s.show_toast(&w, "Downloading");
                            return;
                        }
                        if item.secret_concealed {
                            if matches!(
                                item.secret_kind,
                                Some(
                                    SecretKind::ProtectedFile
                                        | SecretKind::ProtectedLink
                                        | SecretKind::SignInLink
                                )
                            ) {
                                s.spawn_secret_open(&w, item_id);
                            } else {
                                s.spawn_secret_copy(&w, item_id, false);
                            }
                            return;
                        }
                        let external_launch = match item.kind {
                            // The app opening (or the shelf handing focus back) is the feedback.
                            Kind::Image | Kind::Video | Kind::File | Kind::Link => {
                                if let Err(err) = s.api.open(&item_id) {
                                    s.show_error(&w, err.user_message());
                                    return;
                                }
                                true
                            }
                            Kind::Text | Kind::Color => {
                                if let Err(err) = s.api.copy_to_clipboard(&item_id) {
                                    s.show_error(&w, err.user_message());
                                    return;
                                }
                                false
                            }
                        };
                        w.set_pick_from_keyboard(false);
                        w.set_pick_keep_open(false);
                        w.set_pick_external_launch(external_launch);
                        w.invoke_item_picked();
                    }
                }
            });
        }

        // Copy action
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_copy(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    if s.defer_files(&w, std::slice::from_ref(&item_id), downloads::Action::Copy) {
                        return;
                    }
                    if s.item_by_id(&item_id)
                        .or_else(|| s.api.store().get(&item_id))
                        .is_some_and(|it| it.secret_concealed)
                    {
                        s.spawn_secret_copy(&w, item_id, false);
                        return;
                    }
                    match s.api.copy_to_clipboard(&item_id) {
                        // The shelf closes and focus returns to the app: no toast.
                        Ok(()) => {
                            s.flash_copied_card(&w, &item_id);
                            w.set_pick_keep_open(false);
                            w.invoke_item_picked();
                        }
                        Err(err) => s.show_error(&w, err.user_message()),
                    }
                }
            });
        }

        // Right-click Copy: copies the whole multi-selection if the card is part of it,
        // otherwise copies just that card (mouse copy: no auto-paste).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_menu_copy(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    let ids = s.menu_ids_for(&item_id);
                    if s.defer_files(&w, &ids, downloads::Action::Copy) {
                        return;
                    }
                    if ids.len() > 1 {
                        if s.any_concealed(&ids) {
                            s.spawn_secret_copy_items(&w, ids, false, false);
                            return;
                        }
                        match s.api.copy_items_to_clipboard(&ids) {
                            Ok(()) => {
                                w.set_pick_keep_open(false);
                                w.invoke_item_picked();
                            }
                            Err(err) => s.show_error(&w, err.user_message()),
                        }
                        return;
                    }
                    if s.item_by_id(&item_id)
                        .or_else(|| s.api.store().get(&item_id))
                        .is_some_and(|it| it.secret_concealed)
                    {
                        s.spawn_secret_copy(&w, item_id, false);
                        return;
                    }
                    match s.api.copy_to_clipboard(&item_id) {
                        Ok(()) => {
                            s.flash_copied_card(&w, &item_id);
                            w.set_pick_keep_open(false);
                            w.invoke_item_picked();
                        }
                        Err(err) => s.show_error(&w, err.user_message()),
                    }
                }
            });
        }

        // Copy as plain text action (never writes HTML/RTF)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_copy_plain(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    if s.defer_files(&w, std::slice::from_ref(&item_id), downloads::Action::Copy) {
                        return;
                    }
                    if s.item_by_id(&item_id)
                        .or_else(|| s.api.store().get(&item_id))
                        .is_some_and(|it| it.secret_concealed)
                    {
                        s.spawn_secret_copy(&w, item_id, false);
                        return;
                    }
                    match s.api.copy_as_plain_text(&item_id) {
                        Ok(()) => {
                            s.toast(&w, ToastKind::Success, "Copied as plain text");
                            w.invoke_item_picked();
                        }
                        Err(err) => s.show_error(&w, err.user_message()),
                    }
                }
            });
        }

        // Quick Transform & copy action
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_transform(move |id, transform_id| {
                if let Some(w) = weak.upgrade() {
                    let s = st.borrow();
                    let Some(transform) = TransformKind::from_id(transform_id.as_str()) else {
                        return;
                    };
                    match s.api.copy_transformed(&ItemId(id.to_string()), transform) {
                        Ok(()) => {
                            s.toast(&w, ToastKind::Success, transform.toast_label());
                            w.invoke_item_picked();
                        }
                        Err(err) => s.show_error(&w, err.user_message()),
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_secret_copy_finished(move |id, error| {
                let Some(w) = weak.upgrade() else { return };
                st.borrow_mut().secret_in_flight = false;
                w.set_secret_auth_in_flight(false);
                if error.is_empty() {
                    let keep_open = w.get_pick_keep_open();
                    {
                        let s = st.borrow();
                        s.flash_copied_card(&w, &ItemId(id.to_string()));
                        s.refresh_visible_secret_states(&w);
                    }
                    ControllerState::sync_secret_tick_timer(&st, &w);
                    w.invoke_secret_auth_finished(keep_open);
                    w.invoke_item_picked();
                } else {
                    w.set_pick_from_keyboard(false);
                    w.set_pick_keep_open(false);
                    w.invoke_secret_auth_finished(true);
                    st.borrow().show_error(&w, error.to_string());
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_secret_reveal_finished(move |id, text, error| {
                let Some(w) = weak.upgrade() else { return };
                let item_id = ItemId(id.to_string());
                let (item, preview) = {
                    let mut state = st.borrow_mut();
                    state.secret_in_flight = false;
                    w.set_secret_auth_in_flight(false);
                    w.invoke_secret_auth_finished(true);
                    let preview = Rc::clone(&state.preview);
                    preview.set_secret_verifying(&item_id, false);
                    let for_edit = state.pending_secret_edit.take().as_ref() == Some(&item_id);
                    if !error.is_empty() {
                        state.show_error(&w, error.to_string());
                        return;
                    }
                    let item = state
                        .item_by_id(&item_id)
                        .or_else(|| state.api.store().get(&item_id));
                    (item.map(|it| (it, for_edit)), preview)
                };
                match item {
                    Some((item, true)) => {
                        w.set_show_about(false);
                        w.set_category_menu_open(false);
                        w.set_pill_menu_open(false);
                        preview.open_edit_secret(&item, text.to_string());
                        w.invoke_request_text_focus();
                    }
                    Some((item, false)) => {
                        preview.store_revealed_secret(&item, text.to_string(), Instant::now());
                        st.borrow().refresh_visible_secret_states(&w);
                        ControllerState::sync_secret_tick_timer(&st, &w);
                    }
                    None => {}
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_unlock(move |id| {
                let Some(w) = weak.upgrade() else { return };
                st.borrow_mut()
                    .spawn_secret_unlock(&w, ItemId(id.to_string()));
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_secret_unlock_finished(move |id, error| {
                let Some(w) = weak.upgrade() else { return };
                let item_id = ItemId(id.to_string());
                let (refresh_preview, preview) = {
                    let mut s = st.borrow_mut();
                    s.secret_in_flight = false;
                    w.set_secret_auth_in_flight(false);
                    w.invoke_secret_auth_finished(true);
                    if !error.is_empty() {
                        s.show_error(&w, error.to_string());
                        return;
                    }
                    s.refresh_visible_secret_states(&w);
                    let preview = Rc::clone(&s.preview);
                    let refresh = (preview.target_id().as_ref() == Some(&item_id))
                        .then(|| s.full_item_for_preview(&item_id))
                        .flatten();
                    (refresh, preview)
                };
                ControllerState::sync_secret_tick_timer(&st, &w);
                if let Some((item, rich_kinds)) = refresh_preview {
                    preview.show_with_rich(&item, rich_kinds);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_lock(move |id| {
                let Some(w) = weak.upgrade() else { return };
                let item_id = ItemId(id.to_string());
                let preview = {
                    let s = st.borrow();
                    s.api.lock_secret(&item_id);
                    s.refresh_visible_secret_states(&w);
                    Rc::clone(&s.preview)
                };
                preview.hide_revealed_secret(&item_id);
                ControllerState::sync_secret_tick_timer(&st, &w);
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_protect({
                let st = Rc::clone(&st);
                let weak = weak.clone();
                move |id, protect| {
                    let Some(w) = weak.upgrade() else { return };
                    let item_id = ItemId(id.to_string());
                    let mut s = st.borrow_mut();
                    if protect {
                        let ids = s.menu_ids_for(&item_id);
                        s.protect_items(&w, ids);
                    } else {
                        s.spawn_secret_unprotect(&w, item_id);
                    }
                }
            });
            window.on_card_secret_unprotect_finished({
                let st = Rc::clone(&st);
                let weak = weak.clone();
                move |id, error| {
                    let Some(w) = weak.upgrade() else { return };
                    let item_id = ItemId(id.to_string());
                    let mut s = st.borrow_mut();
                    s.secret_in_flight = false;
                    w.set_secret_auth_in_flight(false);
                    w.invoke_secret_auth_finished(true);
                    if !error.is_empty() {
                        s.show_error(&w, error.to_string());
                        return;
                    }
                    let preview = Rc::clone(&s.preview);
                    preview.forget_secret(&item_id);
                    s.reload_all(&w);
                    let restore = (preview.target_id().as_ref() == Some(&item_id))
                        .then(|| s.full_item_for_preview(&item_id))
                        .flatten();
                    drop(s);
                    if let Some((item, rich_kinds)) = restore {
                        preview.show_with_rich(&item, rich_kinds);
                    }
                }
            });
        }

        // Favorite toggle
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_favorite(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    if let Some(item) = s.api.store().get(&item_id) {
                        // The star fills (or empties) in place on the card; no toast.
                        match s.api.set_favorite(&item_id, !item.favorite) {
                            Ok(()) => s.reload_all(&w),
                            Err(err) => {
                                s.show_error(&w, format!("Couldn't change the star. {}", err.user_message()))
                            }
                        }
                    }
                }
            });
        }

        // Delete single card (in Stack mode: remove from Stack only, never delete from History).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_delete(move |id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let in_stack = {
                        let mut s = st.borrow_mut();
                        if s.stack_view_active {
                            s.paste_stack
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove_item(&item_id);
                            s.reload_stack_items(&w);
                            true
                        } else {
                            false
                        }
                    };
                    if in_stack {
                        w.invoke_stack_mutated();
                    } else {
                        ControllerState::soft_delete(&st, &w, vec![item_id]);
                    }
                }
            });
        }
        // Right-click Delete: the whole selection when the card is part of it.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_menu_delete(move |id| {
                if let Some(w) = weak.upgrade() {
                    let ids = st.borrow_mut().menu_ids_for(&ItemId(id.to_string()));
                    ControllerState::soft_delete(&st, &w, ids);
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_menu_delete_everywhere(move |id| {
                if let Some(w) = weak.upgrade() {
                    ControllerState::soft_delete_in_place(&st, &w, vec![ItemId(id.into())], true);
                }
            });
        }

        // Sync category menu checkmarks whenever the card menu opens.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_menu_opened(move |item_id| {
                let Some(w) = weak.upgrade() else { return };
                let s = st.borrow();
                let item_id = ItemId(item_id.to_string());
                let item = s.api.store().get(&item_id);
                if let Some(it) = &item {
                    if it.secret_concealed {
                        let mut menu_card = w.get_menu_card();
                        let ps = s.api.protection_state(it);
                        menu_card.secret_unlocked = ps.is_unlocked();
                        menu_card.secret_countdown = ps
                            .remaining()
                            .map(|d| format!("{}s", d.as_secs().max(1)))
                            .unwrap_or_default()
                            .into();
                        w.set_menu_card(menu_card);
                    }
                }
                let model = w.get_categories();
                let count = model.row_count();
                for idx in 0..count {
                    if let Some(mut opt) = model.row_data(idx) {
                        let cid = CategoryId(opt.id.to_string());
                        let checked = item.as_ref().is_some_and(|it| it.has_category(&cid));
                        if opt.checked != checked {
                            opt.checked = checked;
                            model.set_row_data(idx, opt);
                        }
                    }
                }
            });
        }

        // Add card(s) to category (drag-and-drop onto a category pill; preserves existing categories)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_add_to_category(move |item_id, category_id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    if category_id.is_empty() {
                        return;
                    }
                    let cid = CategoryId(category_id.to_string());
                    let ids = s.menu_ids_for(&ItemId(item_id.to_string()));
                    let saving = ids.iter().any(|id| {
                        s.api.store().get(id).is_some_and(|item| {
                            item.lane == Lane::QuickSend && item.expires_at.is_some()
                        })
                    });
                    let done = if saving { Done::Saved } else { Done::Added };
                    let result = ids.iter().try_for_each(|id| s.api.add_category(id, &cid));
                    match result {
                        Ok(()) => {
                            s.reload_all(&w);
                            s.toast(&w, ToastKind::Success, done.text(ids.len()));
                        }
                        Err(err) => {
                            let action = if saving { "save" } else { "add" };
                            s.show_error(&w, format!("Couldn't {action} this. {}", err.user_message()));
                        }
                    }
                }
            });
        }

        // Toggle / set card category from the Categories context submenu
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_move_to_category(move |item_id, category_id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let ids = s.menu_ids_for(&ItemId(item_id.to_string()));
                    if category_id.is_empty() {
                        let result = ids.iter().try_for_each(|id| {
                            if s.api
                                .store()
                                .get(id)
                                .is_some_and(|item| item.lane == Lane::QuickSend)
                            {
                                s.api.promote(id)
                            } else {
                                s.api.set_hidden_from_history(id, false)
                            }
                        });
                        match result {
                            Ok(()) => {
                                s.reload_all(&w);
                                s.toast(&w, ToastKind::Success, Done::Added.text(ids.len()));
                            }
                            Err(err) => {
                                s.show_error(&w, format!("Couldn't add this to All. {}", err.user_message()));
                            }
                        }
                        return;
                    }
                    let cid = CategoryId(category_id.to_string());
                    // Single item already in `cid`: toggle membership off without touching other categories.
                    let removing = ids.len() == 1
                        && s.api
                            .store()
                            .get(&ids[0])
                            .is_some_and(|item| item.has_category(&cid));
                    if removing {
                        match s.api.delete_from_place(&ids[0], Some(cid.as_str())) {
                            Ok(()) => {
                                s.reload_all(&w);
                                s.toast(&w, ToastKind::Success, Done::Removed.text(1));
                            }
                            Err(err) => {
                                s.show_error(&w, format!("Couldn't remove this from the collection. {}", err.user_message()));
                            }
                        }
                        return;
                    }
                    let saving = ids.iter().any(|id| {
                        s.api.store().get(id).is_some_and(|item| {
                            item.lane == Lane::QuickSend && item.expires_at.is_some()
                        })
                    });
                    let done = if saving { Done::Saved } else { Done::Added };
                    let result = ids.iter().try_for_each(|id| s.api.add_category(id, &cid));
                    match result {
                        Ok(()) => {
                            s.reload_all(&w);
                            s.toast(&w, ToastKind::Success, done.text(ids.len()));
                        }
                        Err(err) => {
                            let action = if saving { "save" } else { "add" };
                            s.show_error(&w, format!("Couldn't {action} this. {}", err.user_message()));
                        }
                    }
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_save(move |id| {
                let mut state = st.borrow_mut();
                let id = ItemId(id.to_string());
                if state.api.was_exported(&id) || !state.saving.insert(id.clone()) {
                    return;
                }
                state.update_save_button(&id, "saving");
                let api = Arc::clone(&state.api);
                let weak = weak.clone();
                std::thread::spawn(move || {
                    let error = api.save_to_device(&id).err().map(|err| err.user_message());
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.invoke_card_save_finished(
                                id.0.into(),
                                error.unwrap_or_default().into(),
                            );
                        }
                    });
                });
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_save_finished(move |id, error| {
                let Some(w) = weak.upgrade() else { return };
                let mut state = st.borrow_mut();
                let id = ItemId(id.to_string());
                state.saving.remove(&id);
                if error.is_empty() {
                    state.update_save_button(&id, "saved");
                } else {
                    state.update_save_button(&id, "");
                    state.show_error(&w, format!("Couldn't save this file. {error}"));
                }
            });
        }

        // Card menu & preview header "Show in folder" -> reveal the backing file in the OS file
        // manager and close the shelf so the file manager window ends up in front.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_reveal(move |id| {
                if let Some(w) = weak.upgrade() {
                    let s = st.borrow();
                    let item_id = ItemId(id.to_string());
                    if let Some(item) = s.api.store().get(&item_id) {
                        if !s.api.can_reveal(&item) {
                            return;
                        }
                        s.api.reveal(&item_id);
                        drop(s);
                        w.set_pick_from_keyboard(false);
                        w.set_pick_keep_open(false);
                        w.set_pick_external_launch(true);
                        w.invoke_item_picked();
                    }
                }
            });
        }
        // Whether "Show in folder" is offered: asked once when a card menu or file preview
        // opens (holds the API, not the state, so a test hook opening the menu can't re-borrow).
        {
            let api = Arc::clone(&state.borrow().api);
            window.on_card_can_reveal(move |id| {
                api.store()
                    .get(&ItemId(id.to_string()))
                    .is_some_and(|item| api.can_reveal(&item))
            });
            let api = Arc::clone(&state.borrow().api);
            let rich_api = Arc::clone(&api);
            let state_api = Arc::clone(&api);
            let unseal_api = Arc::clone(&api);
            {
                let preview = &state.borrow().preview;
                preview.set_reveal_filter(Rc::new(move |item| api.can_reveal(item)));
                preview.set_rich_loader(Rc::new(move |id| {
                    rich_api.store().get_rich_formats(id).ok()
                }));
                preview.set_secret_state_hooks(
                    Rc::new(move |item| state_api.protection_state(item)),
                    Rc::new(move |id| {
                        unseal_api
                            .secret_unlocked(id)
                            .then(|| unseal_api.reveal_secret(id).ok())
                            .flatten()
                    }),
                );
            }
        }

        // Send card (or selection if card is part of multi-select)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_send(move |id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let (ids, allow_unlocked_secrets) = {
                        let mut s = st.borrow_mut();
                        let ids = if s.selection.selected.contains(&item_id)
                            && s.selection.selected.len() > 1
                        {
                            s.ordered_selected_ids()
                        } else {
                            vec![item_id]
                        };
                        let store = s.api.store();
                        let allow = ids.iter().all(|id| {
                            store
                                .get(id)
                                .is_none_or(|it| !it.secret_concealed || s.api.secret_unlocked(id))
                        });
                        (ids, allow)
                    };
                    ControllerState::start_send_inner(&st, &w, ids, allow_unlocked_secrets);
                }
            });
        }

        // Send card (or selection) to a specifically chosen device from the Send submenu.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_send_to(move |id, dev_id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let target = DeviceId(dev_id.to_string());
                    let (ids, allow_unlocked_secrets) = {
                        let mut s = st.borrow_mut();
                        s.selected_device = Some(target);
                        s.sync_devices(&w);
                        let ids = if s.selection.selected.contains(&item_id)
                            && s.selection.selected.len() > 1
                        {
                            s.ordered_selected_ids()
                        } else {
                            vec![item_id]
                        };
                        let store = s.api.store();
                        let allow = ids.iter().all(|id| {
                            store
                                .get(id)
                                .is_none_or(|it| !it.secret_concealed || s.api.secret_unlocked(id))
                        });
                        (ids, allow)
                    };
                    ControllerState::start_send_inner(&st, &w, ids, allow_unlocked_secrets);
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_protected_drag_auth_finished(move |error| {
                let Some(w) = weak.upgrade() else { return };
                let mut s = st.borrow_mut();
                s.secret_in_flight = false;
                w.set_secret_auth_in_flight(false);
                w.invoke_secret_auth_finished(true);
                if error.is_empty() {
                    // The OS dialog consumed the original gesture. The next drag uses this grant.
                    s.toast(&w, ToastKind::Info, "Unlocked. Drag again");
                } else {
                    s.show_error(&w, error.to_string());
                }
            });
        }

        // Drop-time secret authorization callback (category / Favorites / Quick Send drops).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_secret_drop_auth_finished(move |error| {
                let Some(w) = weak.upgrade() else { return };
                let pending = {
                    let mut s = st.borrow_mut();
                    s.secret_in_flight = false;
                    w.set_secret_auth_in_flight(false);
                    w.invoke_secret_auth_finished(true);
                    if !error.is_empty() {
                        s.pending_secret_drop = None;
                        s.show_error(&w, error.to_string());
                        return;
                    }
                    s.refresh_visible_secret_states(&w);
                    s.pending_secret_drop.take()
                };
                ControllerState::sync_secret_tick_timer(&st, &w);
                match pending {
                    Some(PendingSecretDrop::QuickSend {
                        mut devices,
                        item_ids,
                    }) => {
                        let sends = {
                            let mut s = st.borrow_mut();
                            s.sync_devices(&w);
                            devices.retain(|(id, _)| {
                                s.drop_devices.iter().any(|d| d.id == *id && d.can_send())
                            });
                            if devices.is_empty() {
                                s.show_error(&w, "This device is no longer connected to Perch");
                                return;
                            }
                            s.send_unlocked_to(devices, &item_ids)
                        };
                        ControllerState::track_sends(&st, &w, sends);
                    }
                    None => {}
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_pressed(move |id| {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let item_id = ItemId(id.to_string());
                    let ids = s.drag_ids_for(&item_id);
                    s.downloads.pressed = Some(item_id);
                    s.request_files(&w, &ids);
                }
            });
            let st = Rc::clone(state);
            window.on_card_released(move || st.borrow_mut().downloads.pressed = None);
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_download_retry(move || {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    let ids = std::mem::take(&mut s.downloads.retry);
                    if !ids.is_empty() {
                        let action = if s.downloads.retry_stack {
                            downloads::Action::Stack
                        } else {
                            downloads::Action::Copy
                        };
                        s.defer_files(&w, &ids, action);
                    }
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_download_finished(move |message| {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut()
                        .announce_download(&w, message.as_str(), None);
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_download_copy_ready(move || {
                let Some(w) = weak.upgrade() else { return };
                let (api, ids) = {
                    let mut s = st.borrow_mut();
                    let ids = std::mem::take(&mut s.downloads.copy_ready);
                    (Arc::clone(&s.api), ids)
                };
                if ids.is_empty() {
                    return;
                }
                w.set_download_can_copy(false);
                let weak = w.as_weak();
                std::thread::spawn(move || {
                    let copied = api.copy_items_to_clipboard(&ids).is_ok();
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        let message = match (copied, ids.len()) {
                            (true, 1) => "File ready. Paste it",
                            (true, _) => "Files ready. Paste them",
                            (false, _) => "Files are unavailable",
                        };
                        w.invoke_download_finished(message.into());
                    });
                });
            });
        }

        // Pointer drag-out -> cloudwind_platform::start_drag
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_card_drag_started(move |id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let (payload, ids) = {
                        let mut s = st.borrow_mut();
                        let ids = s.drag_ids_for(&item_id);
                        if s.defer_files(&w, &ids, downloads::Action::Drag(item_id.clone())) {
                            return;
                        }
                        let payload = s.build_card_drag_payload(&w, &ids);
                        (payload, ids)
                    };

                    let Some(payload) = payload else {
                        return;
                    };

                    if st.borrow().dragging {
                        return;
                    }
                    st.borrow_mut().last_card_click = None;
                    ControllerState::begin_card_drag(&st, &w, &item_id, ids);
                    let preview = Rc::clone(&st.borrow().preview);
                    preview.close_now();
                    let weak = w.as_weak();
                    let state = Rc::clone(&st);
                    // OLE pumps a modal loop. Let Slint complete pointer dispatch first.
                    Timer::single_shot(Duration::ZERO, move || {
                        let finish_drag =
                            |weak: &slint::Weak<ShelfWindow>,
                             state: &Rc<RefCell<ControllerState>>| {
                                if let Some(w) = weak.upgrade() {
                                    w.window().dispatch_event(
                                        slint::platform::WindowEvent::PointerReleased {
                                            position: slint::LogicalPosition::new(-1.0, -1.0),
                                            button: slint::platform::PointerEventButton::Left,
                                        },
                                    );
                                    w.set_card_drop_tab("".into());
                                    w.set_card_dragging(false);
                                }
                                let (reduced, card_send_motion) = {
                                    let mut s = state.borrow_mut();
                                    if let Some(w) = weak.upgrade() {
                                        s.set_send_open(&w, false);
                                    }
                                    s.dragging = false;
                                    s.drag_item = None;
                                    s.drag_ids.clear();
                                    (s.reduced_motion, Rc::clone(&s.card_send_motion))
                                };
                                card_send_motion.hide(reduced);
                            };
                        let mut async_started = false;
                        if let Some(w) = weak.upgrade() {
                            let win_handle = w.window().window_handle();
                            match ShelfWindowHandle::from_window(&win_handle) {
                                Ok(handle) => {
                                    #[cfg(windows)]
                                    let drag_res = windows::with_modal_frames(&handle, || {
                                        start_drag(&handle, payload, None)
                                    });
                                    #[cfg(not(windows))]
                                    let drag_res = start_drag(&handle, payload, None);
                                    match drag_res {
                                        Ok(cloudwind_platform::DragOutcome::Started) => {
                                            async_started = true;
                                        }
                                        Ok(_) => {}
                                        Err(_) => {
                                            state
                                                .borrow()
                                                .show_error(&w, "This can't be dragged right now");
                                        }
                                    }
                                }
                                Err(_) => {
                                    state.borrow().show_error(&w, "This can't be dragged right now")
                                }
                            }
                        }
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        if async_started {
                            let poll = Rc::new(RefCell::new(Some(Timer::default())));
                            let poll_ref = Rc::clone(&poll);
                            let weak_poll = weak.clone();
                            // Weak: Slint drops this closure while it holds its list of timers, and
                            // the state owns timers too. The shelf may close during the drag.
                            let state_poll = Rc::downgrade(&state);
                            if let Some(timer) = poll.borrow().as_ref() {
                                timer.start(
                                    TimerMode::Repeated,
                                    Duration::from_millis(32),
                                    move || {
                                        if !drag_in_progress() {
                                            poll_ref.borrow_mut().take();
                                            if let Some(state) = state_poll.upgrade() {
                                                finish_drag(&weak_poll, &state);
                                            }
                                        }
                                    },
                                );
                            }
                            return;
                        }
                        let _ = async_started;
                        finish_drag(&weak, &state);
                    });
                }
            });
        }

        // Batch send / delete / clear selection
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_send_selected_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    let ids = st.borrow_mut().ordered_selected_ids();
                    if !ids.is_empty() {
                        ControllerState::start_send(&st, &w, ids);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_delete_selected_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    let ids = st.borrow_mut().ordered_selected_ids();
                    ControllerState::soft_delete(&st, &w, ids);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_clear_selection_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    let mut s = st.borrow_mut();
                    s.last_card_click = None;
                    s.selection.clear();
                    s.invalidate_selection_order();
                    s.sync_visible_cards(&w);
                }
            });
        }

        // Keyboard navigation
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_navigate(move |delta| {
                if let Some(w) = weak.upgrade() {
                    let (next_idx, item, preview) = {
                        let mut s = st.borrow_mut();
                        let total = s.total_items;
                        let idx = s.selection.move_focus_len(total, delta);
                        if let Some(i) = idx {
                            s.select_single(i);
                            let ids = s.ordered_selected_ids();
                            s.request_files(&w, &ids);
                            s.invalidate_selection_order();
                            s.sync_visible_cards(&w);
                        }
                        let preview = Rc::clone(&s.preview);
                        let item = if preview.is_open() && !preview.is_editing() {
                            idx.and_then(|i| s.full_item_for_preview_at(i))
                        } else {
                            None
                        };
                        (idx, item, preview)
                    };
                    if let Some(idx) = next_idx {
                        w.invoke_ensure_card_visible(idx as i32);
                        // An open preview follows the keyboard focus.
                        if preview.is_open() && !preview.is_editing() {
                            preview.follow_with_rich(item.as_ref().map(|(it, r)| (it, *r)));
                        }
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_jump(move |to_end| {
                if let Some(w) = weak.upgrade() {
                    let (next_idx, item, preview) = {
                        let mut s = st.borrow_mut();
                        let total = s.total_items;
                        let idx = s.selection.jump_focus_len(total, to_end);
                        if let Some(i) = idx {
                            s.select_single(i);
                            let ids = s.ordered_selected_ids();
                            s.request_files(&w, &ids);
                            s.invalidate_selection_order();
                            s.sync_visible_cards(&w);
                        }
                        let preview = Rc::clone(&s.preview);
                        let item = if preview.is_open() && !preview.is_editing() {
                            idx.and_then(|i| s.full_item_for_preview_at(i))
                        } else {
                            None
                        };
                        (idx, item, preview)
                    };
                    if let Some(idx) = next_idx {
                        w.invoke_ensure_card_visible(idx as i32);
                        if preview.is_open() && !preview.is_editing() {
                            preview.follow_with_rich(item.as_ref().map(|(it, r)| (it, *r)));
                        }
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_enter(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().pick_focused(&w, false);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_enter_keep_open(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().pick_focused(&w, true);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_enter_plain(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().pick_focused_plain(&w);
                }
            });
        }
        // Preview panel: Space toggles it for the focused card; its header reuses the card
        // actions (Copy = the card's copy and paste-back path, Open = card-open).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_preview_toggle(move || {
                let Some(w) = weak.upgrade() else { return };
                let (item, preview) = {
                    let mut s = st.borrow_mut();
                    let idx = s.selection.focused_index;
                    let item = s.full_item_for_preview_at(idx);
                    if let Some((item, _)) = &item {
                        s.request_files(&w, std::slice::from_ref(&item.id));
                    }
                    (item, Rc::clone(&s.preview))
                };
                if preview.is_editing() {
                    return;
                }
                // Space always opens or closes the preview (including video previews); playback
                // is toggled via the play/pause button or video surface click.
                preview.toggle_with_rich(item.as_ref().map(|(it, r)| (it, *r)));
            });
        }
        // Inline video playback in the preview (src/video_view.rs).
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_video_toggle(move || {
                let mut s = st.borrow_mut();
                let preview = Rc::clone(&s.preview);
                if let Some(id) = preview.target_id() {
                    if s.item_by_id(&id)
                        .is_some_and(|item| item.payload.is_pending())
                    {
                        if let Some(w) = weak.upgrade() {
                            s.request_files(&w, &[id]);
                        }
                        return;
                    }
                }
                preview.video_toggle();
            });
            let st = Rc::clone(state);
            window.on_preview_video_mute(move || {
                let preview = Rc::clone(&st.borrow().preview);
                preview.video_toggle_mute();
            });
            let st = Rc::clone(state);
            window.on_preview_video_scrub(move |fraction, phase| {
                let preview = Rc::clone(&st.borrow().preview);
                preview.video_scrub(fraction, phase);
            });
        }
        {
            let st = Rc::clone(state);
            let zoom_state = Rc::clone(state);
            window.on_preview_sharpen(move |zoom| {
                let preview = Rc::clone(&zoom_state.borrow().preview);
                preview.sharpen(zoom);
            });
            window.on_preview_close(move || {
                let preview = Rc::clone(&st.borrow().preview);
                preview.close();
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_reveal_secret(move || {
                let Some(w) = weak.upgrade() else { return };
                let target_id = {
                    let s = st.borrow();
                    s.preview.target_id()
                };
                if let Some(id) = target_id {
                    let is_file = {
                        let s = st.borrow();
                        s.item_by_id(&id)
                            .or_else(|| s.api.store().get(&id))
                            .is_some_and(|it| it.secret_kind == Some(SecretKind::ProtectedFile))
                    };
                    if is_file {
                        st.borrow_mut().spawn_secret_open(&w, id);
                        return;
                    }
                    let already = st
                        .borrow()
                        .preview
                        .is_secret_revealed_at(&id, Instant::now());
                    if !already {
                        st.borrow_mut().spawn_secret_reveal(&w, id);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_hide_secret(move || {
                let (target_id, preview) = {
                    let s = st.borrow();
                    let target_id = s.preview.target_id();
                    if let Some(id) = &target_id {
                        s.api.lock_secret(id);
                    }
                    if let Some(w) = weak.upgrade() {
                        s.refresh_visible_secret_states(&w);
                    }
                    (target_id, Rc::clone(&s.preview))
                };
                if let Some(id) = target_id {
                    preview.hide_revealed_secret(&id);
                }
                if let Some(w) = weak.upgrade() {
                    ControllerState::sync_secret_tick_timer(&st, &w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_copy(move || {
                if let Some(w) = weak.upgrade() {
                    let id = w.get_preview().id;
                    if !id.is_empty() {
                        let preview = Rc::clone(&st.borrow().preview);
                        preview.flash_copied();
                        w.invoke_card_copy(id);
                    }
                }
            });
        }
        {
            let weak = window.as_weak();
            window.on_preview_copy_plain(move || {
                if let Some(w) = weak.upgrade() {
                    let id = w.get_preview().id;
                    if !id.is_empty() {
                        w.invoke_card_copy_plain(id);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_copy_color(move |row_idx, transform_id| {
                if let Some(w) = weak.upgrade() {
                    let id = w.get_preview().id;
                    if id.is_empty() {
                        return;
                    }
                    let kind = match transform_id.as_str() {
                        "color_hex" => Some(cloudwind_shelf_core::TransformKind::ColorHex),
                        "color_rgb" => Some(cloudwind_shelf_core::TransformKind::ColorRgb),
                        "color_hsl" => Some(cloudwind_shelf_core::TransformKind::ColorHsl),
                        _ => None,
                    };
                    let Some(kind) = kind else {
                        return;
                    };
                    let (api, preview) = {
                        let s = st.borrow();
                        (Arc::clone(&s.api), Rc::clone(&s.preview))
                    };
                    let item_id = ItemId(id.to_string());
                    match api.copy_transformed(&item_id, kind) {
                        Ok(()) => {
                            preview.flash_copied_color(row_idx);
                        }
                        Err(e) => {
                            st.borrow_mut().toast(&w, ToastKind::Error, e.to_string());
                        }
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_edit(move |focus_title| {
                if let Some(w) = weak.upgrade() {
                    let (preview, found) = {
                        let s = st.borrow();
                        let preview = Rc::clone(&s.preview);
                        let found = preview
                            .target_id()
                            .and_then(|id| s.full_item_for_preview(&id));
                        (preview, found)
                    };
                    if let Some((item, rich_kinds)) = found {
                        if st
                            .borrow_mut()
                            .begin_secret_value_edit(&w, &item, focus_title)
                        {
                            return;
                        }
                        preview.open_edit(&item, rich_kinds, focus_title, true);
                        w.invoke_request_text_focus();
                    }
                }
            });
        }
        {
            let weak = window.as_weak();
            window.on_preview_reveal_file(move || {
                if let Some(w) = weak.upgrade() {
                    let id = w.get_preview().id;
                    if !id.is_empty() {
                        w.invoke_card_reveal(id);
                    }
                }
            });
        }
        {
            let weak = window.as_weak();
            window.on_preview_open(move || {
                if let Some(w) = weak.upgrade() {
                    let id = w.get_preview().id;
                    if !id.is_empty() {
                        w.invoke_card_open(id);
                    }
                }
            });
        }
        // Ctrl+1..9: copy the Nth visible card and hand focus back, like Enter.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_pick(move |index| {
                if let Some(w) = weak.upgrade() {
                    let Ok(index) = usize::try_from(index) else {
                        return;
                    };
                    let mut s = st.borrow_mut();
                    if index >= s.total_items {
                        return;
                    }
                    s.selection.clear();
                    s.selection.focused_index = index;
                    s.invalidate_selection_order();
                    s.pick_focused(&w, false);
                }
            });
        }
        // The toast's action button (Undo) and Ctrl+Z.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_toast_action_clicked(move || {
                if let Some(w) = weak.upgrade() {
                    ControllerState::undo_delete(&st, &w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_delete(move || {
                if let Some(w) = weak.upgrade() {
                    let ids = st.borrow_mut().ordered_selected_ids();
                    if !ids.is_empty() {
                        ControllerState::soft_delete(&st, &w, ids);
                    }
                }
            });
        }
        {
            let weak = window.as_weak();
            window.on_request_close(move || {
                if let Some(w) = weak.upgrade() {
                    let _ = w.hide();
                }
            });
        }

        // Drag-mode actions
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_drop_on_history(move || {
                if let Some(w) = weak.upgrade() {
                    let s = st.borrow();
                    w.set_mode(UiShelfMode::Normal);
                    s.toast(&w, ToastKind::Success, Done::Saved.text(1));
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_drop_on_category(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.set_mode(UiShelfMode::Normal);
                    st.borrow().toast(&w, ToastKind::Success, Done::Saved.text(1));
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_drop_on_quick_send(move || {
                if let Some(w) = weak.upgrade() {
                    let ids = {
                        let mut s = st.borrow_mut();
                        let sel = s.ordered_selected_ids();
                        if !sel.is_empty() {
                            sel
                        } else {
                            s.api
                                .store()
                                .list(&cloudwind_shelf_core::Query::All, 1, 0)
                                .into_iter()
                                .map(|i| i.id)
                                .collect()
                        }
                    };
                    if !ids.is_empty() {
                        ControllerState::start_send(&st, &w, ids);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_retry_send(move || {
                if let Some(w) = weak.upgrade() {
                    ControllerState::retry_send(&st, &w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_send_picked(move |target| {
                if let Some(w) = weak.upgrade() {
                    ControllerState::device_picked(&st, &w, &target);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_send_pick_cancel(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().cancel_pick(&w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_dismiss_send_status(move || {
                if let Some(w) = weak.upgrade() {
                    let status = w.get_send_status();
                    if !status.active {
                        return;
                    }
                    if status.finished {
                        ControllerState::clear_send_status(&st, &w);
                    } else {
                        let s = st.borrow();
                        if let Some(send) = s.send_queue.pending.front() {
                            if let Err(err) = s.api.cancel_send(&send.handle) {
                                s.show_error(&w, err.user_message());
                            }
                        }
                    }
                }
            });
        }
        // Preview panel clip editor (New clip / Edit clip / Rename)
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_open_new_clip(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_show_about(false);
                    w.set_category_menu_open(false);
                    w.set_pill_menu_open(false);
                    let preview = Rc::clone(&st.borrow().preview);
                    preview.open_new_clip();
                    w.invoke_request_text_focus();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_open_edit_clip(move |id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let (preview, found) = {
                        let s = st.borrow();
                        (Rc::clone(&s.preview), s.full_item_for_preview(&item_id))
                    };
                    let Some((item, rich_kinds)) = found else {
                        return;
                    };
                    // Concealed secrets open the editor title-only (`open_edit` never loads the
                    // value or prompts; the preview Edit button handles value edits).
                    let was_previewing_same = preview.is_open()
                        && !preview.is_editing()
                        && preview.target_id().as_ref() == Some(&item.id);
                    w.set_show_about(false);
                    w.set_category_menu_open(false);
                    w.set_pill_menu_open(false);
                    preview.open_edit(&item, rich_kinds, false, was_previewing_same);
                    w.invoke_request_text_focus();
                }
            });
        }
        // Ctrl+E (Cmd+E on macOS): open focused/selected (or previewed) item in preview editor.
        // Ctrl+R (Cmd+R on macOS): open in rename mode with the title field focused.
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_key_edit_focused(move |focus_title| {
                if let Some(w) = weak.upgrade() {
                    let (preview, found) = {
                        let mut s = st.borrow_mut();
                        let preview = Rc::clone(&s.preview);
                        if preview.is_editing() {
                            return;
                        }
                        let target_id = if preview.is_open() {
                            preview.target_id()
                        } else {
                            None
                        }
                        .or_else(|| s.ordered_selected_ids().into_iter().next());
                        let found = target_id.and_then(|id| s.full_item_for_preview(&id));
                        (preview, found)
                    };
                    let Some((item, rich_kinds)) = found else {
                        return;
                    };
                    if st
                        .borrow_mut()
                        .begin_secret_value_edit(&w, &item, focus_title)
                    {
                        return;
                    }
                    let was_previewing_same = preview.is_open()
                        && !preview.is_editing()
                        && preview.target_id().as_ref() == Some(&item.id);
                    w.set_show_about(false);
                    w.set_category_menu_open(false);
                    w.set_pill_menu_open(false);
                    preview.open_edit(&item, rich_kinds, focus_title, was_previewing_same);
                    w.invoke_request_text_focus();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_edit_cancel(move || {
                if let Some(w) = weak.upgrade() {
                    let (preview, restore) = {
                        let s = st.borrow();
                        let preview = Rc::clone(&s.preview);
                        let restore = if preview.return_to_view_on_exit() {
                            preview
                                .target_id()
                                .and_then(|id| s.full_item_for_preview(&id))
                        } else {
                            None
                        };
                        (preview, restore)
                    };
                    if let Some((item, rich_kinds)) = restore {
                        preview.show_with_rich(&item, rich_kinds);
                    } else {
                        preview.close();
                    }
                    w.invoke_focus_cards();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_preview_edit_save(move |title, body| {
                if let Some(w) = weak.upgrade() {
                    let title_opt = {
                        let t = title.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_owned())
                        }
                    };
                    let (preview, is_new, body_changed, is_secret, return_to_view, target_id) = {
                        let s = st.borrow();
                        let p = Rc::clone(&s.preview);
                        (
                            Rc::clone(&p),
                            p.edit_is_new(),
                            p.edit_body_changed(body.as_str()),
                            p.edit_is_secret(),
                            p.return_to_view_on_exit(),
                            p.target_id(),
                        )
                    };
                    let outcome = {
                        let mut s = st.borrow_mut();
                        if is_new {
                            let cat = match &s.active_tab {
                                ActiveTab::Category(c) => Some(CategoryId(c.clone())),
                                _ => None,
                            };
                            match s.api.create_text_clip(body.to_string(), title_opt, cat) {
                                Ok(_) => {
                                    s.reload_all(&w);
                                    s.toast(&w, ToastKind::Success, Done::Saved.text(1));
                                    Ok(None)
                                }
                                Err(err) => {
                                    s.show_error(&w, err.user_message());
                                    Err(())
                                }
                            }
                        } else if let Some(id) = target_id {
                            // A secret's new value is re-sealed; the plain path never sees it.
                            let sealed = if is_secret && body_changed {
                                s.api.update_secret(&id, body.to_string()).map(|_| ())
                            } else {
                                Ok(())
                            };
                            let text_arg = if body_changed && !is_secret {
                                Some(body.to_string())
                            } else {
                                None
                            };
                            match sealed
                                .and_then(|()| s.api.update_item(&id, text_arg, Some(title_opt)))
                            {
                                Ok(updated) => {
                                    s.reload_all(&w);
                                    s.toast(&w, ToastKind::Success, Done::Saved.text(1));
                                    let restore = if return_to_view
                                        && preview::classify(&updated).is_some()
                                    {
                                        let rich_kinds = if updated.has_rich {
                                            s.api.store().rich_format_kinds(&updated.id)
                                        } else {
                                            (false, false)
                                        };
                                        Some((updated, rich_kinds))
                                    } else {
                                        None
                                    };
                                    Ok(restore)
                                }
                                Err(err) => {
                                    s.show_error(&w, err.user_message());
                                    Err(())
                                }
                            }
                        } else {
                            Err(())
                        }
                    };
                    if let Ok(restore) = outcome {
                        if let Some((item, rich_kinds)) = restore {
                            preview.show_with_rich(&item, rich_kinds);
                        } else {
                            preview.close();
                        }
                        w.invoke_focus_cards();
                    }
                }
            });
        }

        // Paste Stack controls
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_toggle_card(move |id| {
                if let Some(w) = weak.upgrade() {
                    let item_id = ItemId(id.to_string());
                    let ids = st.borrow_mut().menu_ids_for(&item_id);
                    if st
                        .borrow_mut()
                        .defer_files(&w, &ids, downloads::Action::Stack)
                    {
                        return;
                    }
                    if ids.len() > 1 {
                        // Right-click on a multi-selection: queue all of it (in on-screen order).
                        let mut s = st.borrow_mut();
                        s.enqueue_for_stack(&ids);
                        s.sync_paste_stack_ui(&w);
                        return;
                    }
                    let mut s = st.borrow_mut();
                    // The number on the card shows it.
                    s.paste_stack
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .toggle(item_id);
                    s.sync_paste_stack_ui(&w);
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            // Alt+S: queue the selection (or the focused card) in on-screen order and arm at once.
            window.on_stack_add_selection(move || {
                if let Some(w) = weak.upgrade() {
                    let ready = {
                        let mut s = st.borrow_mut();
                        let ids = s.ordered_selected_ids();
                        if s.defer_files(&w, &ids, downloads::Action::Stack) {
                            return;
                        }
                        s.enqueue_for_stack(&ids);
                        s.sync_paste_stack_ui(&w);
                        let len = s
                            .paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .len();
                        len > 0
                    };
                    // Native hosts hide the shelf, refocus the previous app and install the
                    // temporary paste watcher; each Ctrl+V there pastes the next item.
                    if ready {
                        w.invoke_stack_arm();
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            // Right-click -> "Create stack": queue the card (or the selection it belongs to) and
            // arm at once, like Alt+S.
            window.on_stack_create(move |id| {
                if let Some(w) = weak.upgrade() {
                    let ready = {
                        let mut s = st.borrow_mut();
                        let ids = s.menu_ids_for(&ItemId(id.to_string()));
                        if s.defer_files(&w, &ids, downloads::Action::Stack) {
                            return;
                        }
                        s.enqueue_for_stack(&ids);
                        s.sync_paste_stack_ui(&w);
                        let len = s
                            .paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .len();
                        len > 0
                    };
                    if ready {
                        w.invoke_stack_arm();
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_clear(move || {
                if let Some(w) = weak.upgrade() {
                    let was_stack = {
                        let mut s = st.borrow_mut();
                        s.paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clear();
                        let was = s.stack_view_active;
                        if !was {
                            s.sync_paste_stack_ui(&w);
                        }
                        was
                    };
                    if was_stack {
                        ControllerState::leave_stack_mode(&st, &w, ShelfMode::Normal);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_disarm(move || {
                // Native hosts also tear down the OS paste watcher (paste_stack_host).
                if let Some(w) = weak.upgrade() {
                    let was_stack = {
                        let mut s = st.borrow_mut();
                        s.paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .disarm();
                        let was = s.stack_view_active;
                        if !was {
                            s.sync_paste_stack_ui(&w);
                        }
                        was
                    };
                    if was_stack {
                        ControllerState::leave_stack_mode(&st, &w, ShelfMode::Normal);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_arm(move || {
                // Default handler for standalone / test windows; native hosts override this to
                // transition in place to compact Stack mode, refocus the target app, and install
                // the temporary OS paste watcher.
                if let Some(w) = weak.upgrade() {
                    let first = {
                        let s = st.borrow();
                        let first = s
                            .paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .arm("standalone");
                        if let Some(ref first_id) = first {
                            if let Err(err) = s.api.copy_to_clipboard(first_id) {
                                s.show_error(&w, err.user_message());
                                return;
                            }
                        }
                        first
                    };
                    if first.is_some() {
                        ControllerState::enter_stack_mode(&st, &w);
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_reverse(move || {
                if let Some(w) = weak.upgrade() {
                    {
                        let mut s = st.borrow_mut();
                        s.paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .reverse();
                        s.sync_paste_stack_ui(&w);
                    }
                    w.invoke_stack_mutated();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_toggle_plain_text(move || {
                if let Some(w) = weak.upgrade() {
                    {
                        let mut s = st.borrow_mut();
                        let plain = s
                            .paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .toggle_plain_text();
                        w.set_stack_plain_text(plain);
                        s.sync_paste_stack_ui(&w);
                    }
                    w.invoke_stack_mutated();
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_stack_move(move |from, to| {
                if let Some(w) = weak.upgrade() {
                    let moved = if from >= 0 && to >= 0 {
                        let mut s = st.borrow_mut();
                        let ok = s
                            .paste_stack
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .move_item(from as usize, to as usize);
                        if ok {
                            s.sync_paste_stack_ui(&w);
                        }
                        ok
                    } else {
                        false
                    };
                    if moved {
                        w.invoke_stack_mutated();
                    }
                }
            });
        }
        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            // Standalone/test default for "+ Add": expand back to Normal shelf while keeping
            // the live stack intact. Native hosts override this to activate/expand the window.
            window.on_stack_open_shelf(move || {
                if let Some(w) = weak.upgrade() {
                    if st.borrow().stack_view_active {
                        ControllerState::leave_stack_mode(&st, &w, ShelfMode::Normal);
                    }
                }
            });
        }

        {
            let st = Rc::clone(state);
            let weak = window.as_weak();
            window.on_store_refresh(move || {
                if let Some(w) = weak.upgrade() {
                    st.borrow_mut().reload_all(&w);
                }
            });
        }
    }

    pub fn window(&self) -> &ShelfWindow {
        &self.window
    }

    /// Switch between Normal browse mode, Drag drop-target mode, and live compact Paste Stack mode.
    pub fn set_mode(&self, mode: ShelfMode) {
        if mode == ShelfMode::Stack {
            ControllerState::enter_stack_mode(&self.state, &self.window);
            return;
        }
        let was_stack = self.state.borrow().stack_view_active;
        if mode == ShelfMode::Drag {
            // The drop targets take the shelf; the preview would only be in the way.
            let preview = Rc::clone(&self.state.borrow().preview);
            preview.close_now();
            let mut st = self.state.borrow_mut();
            st.settle_pills(&self.window);
            st.sync_devices(&self.window);
        }
        if was_stack {
            ControllerState::leave_stack_mode(&self.state, &self.window, mode);
        } else {
            self.window.set_mode(mode.into());
        }
    }

    /// Mount the shelf on `edge`, sized for a work area of `work_along` x `work_depth` logical
    /// pixels (along and across that edge; see `cloudwind_platform::work_extent_logical`).
    /// Read the canvas size afterwards: it always fits that work area. Switching between a row
    /// (top/bottom) and a column (left/right) resets the card scroll, which changes axis.
    pub fn set_position(&self, edge: ShelfEdge, work_along: f32, work_depth: f32) {
        let w = &self.window;
        let notch_edge = match edge {
            ShelfEdge::Top => NotchEdge::Top,
            ShelfEdge::Bottom => NotchEdge::Bottom,
            ShelfEdge::Left => NotchEdge::Left,
            ShelfEdge::Right => NotchEdge::Right,
        };
        let axis_changed = w.get_vertical() != edge.is_vertical();
        if w.get_edge() != notch_edge {
            let preview = Rc::clone(&self.state.borrow().preview);
            preview.close_now();
        }
        w.set_edge(notch_edge);
        if work_along.is_finite() && work_along > 0.0 {
            w.set_work_along(work_along);
        }
        if work_depth.is_finite() && work_depth > 0.0 {
            w.set_work_depth(work_depth);
        }
        if axis_changed {
            w.invoke_reset_scroll();
        }
        let preview = Rc::clone(&self.state.borrow().preview);
        preview.relayout();
    }

    /// Switch visual theme (`Dark`, `OledDark`, `Light`) and keep `AboutSlint`'s palette,
    /// category pill tints, and card contrast colours in sync.
    pub fn set_theme(&self, theme: ThemeMode) {
        let prev = self.state.borrow().theme;
        let is_light = theme == ThemeMode::Light;
        self.state.borrow_mut().theme = theme;
        self.window.global::<Theme>().set_variant(theme.into());
        self.window.invoke_sync_palette();
        let refresh_link_preview = {
            let mut st = self.state.borrow_mut();
            st.thumbs.set_light_theme(is_light);
            st.preview.set_light_theme(is_light);
            if prev != theme {
                if let Some(counts) = st.cached_counts.clone() {
                    st.sync_tabs_model(&self.window, &counts);
                }
            }
            st.visible_dirty = true;
            st.sync_visible_cards(&self.window);
            if prev != theme && st.preview.is_open() && !st.preview.is_editing() {
                st.preview.target_id().and_then(|id| {
                    st.api
                        .store()
                        .get(&id)
                        .filter(|it| it.kind == Kind::Link)
                        .map(|it| (Rc::clone(&st.preview), it))
                })
            } else {
                None
            }
        };
        if let Some((preview, item)) = refresh_link_preview {
            preview.show_with_rich(&item, (false, false));
        }
    }

    /// Current shelf visual theme.
    pub fn theme(&self) -> ThemeMode {
        self.state.borrow().theme
    }

    /// Switch between edge-docked drawer (`floating = false`) and detached floating panel
    /// (`floating = true`, offset by `edge_gap` logical px from the screen edge; `0.0` on
    /// Wayland uses a symmetric 16px shadow gutter). The host resizes and re-places the window
    /// to match the updated `shelf-canvas-width` / `shelf-canvas-height`.
    pub fn set_shelf_style(&self, floating: bool, edge_gap: f32) {
        let gap = if floating { edge_gap.max(0.0) } else { 0.0 };
        let changed = self.window.get_floating() != floating
            || (self.window.get_edge_gap() - gap).abs() > 0.01;
        if !changed {
            return;
        }
        self.window.set_floating(floating);
        self.window.set_edge_gap(gap);
        let preview = Rc::clone(&self.state.borrow().preview);
        preview.relayout();
    }

    /// Whether the shelf is currently configured as a detached floating panel.
    pub fn shelf_floating(&self) -> bool {
        self.window.get_floating()
    }

    /// Apply one of the 5 legacy shelf size tiers (`ExtraSmall` .. `ExtraLarge`, default `Medium`).
    /// Maps onto the continuous `0..=100` Shelf breadth scale so all callers stay consistent.
    pub fn set_shelf_size(&self, size: ShelfSize) {
        self.set_shelf_breadth(size.default_breadth());
    }

    /// Current legacy shelf size tier.
    pub fn shelf_size(&self) -> ShelfSize {
        ShelfSize::from_breadth(self.shelf_breadth())
    }

    /// Apply continuous Shelf breadth (`0..=100`, `50` = center default). Only scales how far
    /// the shelf stretches along its mounted edge — never alters card dimensions.
    pub fn set_shelf_breadth(&self, breadth: u8) {
        let clamped = breadth.min(100);
        let norm = clamped as f32 / 100.0;
        let tier = ShelfSize::from_breadth(clamped).tier_index();
        if (self.window.get_shelf_breadth() - norm).abs() < 0.0001
            && self.window.get_shelf_size_tier() == tier
        {
            return;
        }
        self.window.set_shelf_size_tier(tier);
        self.window.set_shelf_breadth(norm);
        let focused = self.state.borrow().selection.focused_index;
        self.window.invoke_reset_scroll();
        self.window.invoke_ensure_card_visible(focused as i32);
        let mut st = self.state.borrow_mut();
        st.visible_dirty = true;
        st.sync_visible_cards(&self.window);
        let preview = Rc::clone(&st.preview);
        drop(st);
        preview.relayout();
    }

    /// Current Shelf breadth (`0..=100`, `50` = center default).
    pub fn shelf_breadth(&self) -> u8 {
        (self.window.get_shelf_breadth().clamp(0.0, 1.0) * 100.0).round() as u8
    }

    /// Apply live card typography (`text_size_delta` in tenths of a px `-10..=10`, `text_weight`
    /// setting in `300..=500`, default `400`; Small cards automatically apply `+50` → `450`).
    /// Returns `true` if either property changed.
    pub fn set_card_typography(&self, text_size_delta_tenths: i16, text_weight: u16) -> bool {
        let delta_px = text_size_delta_tenths.clamp(-10, 10) as f32 / 10.0;
        let weight = text_weight.clamp(300, 500) as i32;
        let metrics = self.window.global::<CardMetrics>();
        let changed = (metrics.get_text_size_delta() - delta_px).abs() > 0.001
            || metrics.get_text_weight_setting() != weight;
        if changed {
            metrics.set_text_size_delta(delta_px);
            metrics.set_text_weight_setting(weight);
        }
        changed
    }

    /// Apply dark-mode card surface tone (`0..=3`: Dark `#16171a` → Graphite `#1e1f22`).
    /// Returns `true` if the value changed.
    pub fn set_card_tone(&self, tone: u8) -> bool {
        let clamped = tone.min(3) as i32;
        let theme = self.window.global::<Theme>();
        if theme.get_card_tone() == clamped {
            return false;
        }
        theme.set_card_tone(clamped);
        true
    }

    /// Show or hide the line at the bottom of every card: app icon, type and age.
    pub fn set_card_details(&self, show: bool) {
        self.window.global::<Theme>().set_card_details(show);
    }

    /// Apply dark-mode shelf background tone (`0..=3`: Black `#000000` → Charcoal `#0d0e12`).
    /// Returns `true` if the value changed.
    pub fn set_shelf_bg_tone(&self, tone: u8) -> bool {
        let clamped = tone.min(3) as i32;
        let theme = self.window.global::<Theme>();
        if theme.get_shelf_bg_tone() == clamped {
            return false;
        }
        theme.set_shelf_bg_tone(clamped);
        true
    }

    /// Apply the card size (Small / Default / Large). The shelf re-lays out at once in
    /// both row (top/bottom) and column (left/right) layouts; the host resizes and re-places its
    /// window to the new `shelf-canvas-width` / `shelf-canvas-height`.
    pub fn set_card_size(&self, size: CardSize) {
        let value = card_size_index(size);
        let metrics = self.window.global::<CardMetrics>();
        if metrics.get_size() == value {
            return;
        }
        metrics.set_size(value);
        let focused = self.state.borrow().selection.focused_index;
        self.window.invoke_reset_scroll();
        self.window.invoke_ensure_card_visible(focused as i32);
        let mut st = self.state.borrow_mut();
        st.visible_dirty = true;
        st.sync_visible_cards(&self.window);
        let preview = Rc::clone(&st.preview);
        drop(st);
        preview.relayout();
    }

    pub fn card_size(&self) -> CardSize {
        match self.window.global::<CardMetrics>().get_size() {
            0 => CardSize::Small,
            2 => CardSize::Large,
            _ => CardSize::Default,
        }
    }

    /// Enable or disable reduced motion (zeroes transition durations).
    pub fn set_reduced_motion(&self, reduced: bool) {
        self.state.borrow_mut().reduced_motion = reduced;
        self.state.borrow().preview.set_reduced_motion(reduced);
        self.window.global::<Theme>().set_reduced_motion(reduced);
    }

    fn preview(&self) -> Rc<preview_view::PreviewView> {
        Rc::clone(&self.state.borrow().preview)
    }

    /// Turn card previews on or off ("Show previews" in the shelf settings). Off closes and
    /// frees an open preview, and a click only selects again.
    pub fn set_previews_enabled(&self, enabled: bool) {
        self.preview().set_enabled(enabled);
        self.window.set_previews_enabled(enabled);
    }

    pub fn previews_enabled(&self) -> bool {
        self.preview().enabled()
    }

    /// Show or hide stored link previews (OG artwork, favicons, fetched titles) on shelf cards
    /// and in Quick Look, matching the `link_preview_opt_in` setting even for links fetched
    /// before the toggle was turned off.
    pub fn set_link_previews_enabled(&self, enabled: bool) {
        let refresh_link_preview = {
            let mut st = self.state.borrow_mut();
            if st.link_previews_enabled == enabled {
                return;
            }
            st.link_previews_enabled = enabled;
            st.preview.set_link_previews_enabled(enabled);
            st.visible_dirty = true;
            st.sync_visible_cards(&self.window);
            if st.preview.is_open() && !st.preview.is_editing() {
                st.preview.target_id().and_then(|id| {
                    st.api
                        .store()
                        .get(&id)
                        .filter(|it| it.kind == Kind::Link)
                        .map(|it| (Rc::clone(&st.preview), it))
                })
            } else {
                None
            }
        };
        if let Some((preview, item)) = refresh_link_preview {
            preview.show_with_rich(&item, (false, false));
        }
    }

    /// Run `hook` when the canvas size changes because the preview opened, closed or resized.
    /// The host then resizes (and re-places) its window to `shelf-canvas-width/height`.
    pub fn on_preview_canvas_changed(&self, hook: impl Fn() + 'static) {
        self.preview().on_canvas_changed(Rc::new(hook));
    }

    /// Whether the preview panel is open (or opening).
    pub fn preview_open(&self) -> bool {
        self.preview().is_open()
    }

    /// Whether the panel is fully gone (not even sliding out).
    pub fn preview_closed(&self) -> bool {
        self.preview().is_closed()
    }

    /// The item the panel shows, if open.
    pub fn preview_item(&self) -> Option<ItemId> {
        self.preview().target_id()
    }

    /// Close the preview with its slide-out (Esc, the close button).
    pub fn close_preview(&self) {
        self.preview().close();
    }

    /// Play or pause the previewed video, as its Play button or Space does.
    pub fn toggle_preview_video(&self) {
        self.preview().video_toggle();
    }

    /// The previewed video's playback state: "" (none), "idle", "loading", "paused",
    /// "playing", "ended" or "unsupported".
    pub fn preview_video_state(&self) -> String {
        self.window.get_preview_video().state.to_string()
    }

    /// Test hook: poll the video player once, as a compositor frame does.
    #[doc(hidden)]
    pub fn step_preview_video(&self) {
        self.preview().video_tick();
    }

    /// Extra canvas depth (logical px) the preview needs right now (0 when closed).
    pub fn preview_reserve(&self) -> f32 {
        self.preview().reserve()
    }

    /// Bytes of decoded preview raster held right now (0 when closed).
    pub fn preview_held_bytes(&self) -> usize {
        self.preview().held_bytes()
    }

    /// Click the card at `index` as the pointer does (selects it; never opens the preview).
    pub fn click_card(&self, index: usize) {
        let id = self
            .state
            .borrow_mut()
            .item_at_loaded(index)
            .map(|it| it.id.as_str().into())
            .unwrap_or_default();
        self.window
            .invoke_card_clicked(id, index.min(i32::MAX as usize) as i32, false, false);
    }

    /// Click the eye icon of the card at `index` (shows, switches or hides its preview).
    pub fn preview_card(&self, index: usize) {
        let id = self
            .state
            .borrow_mut()
            .item_at_loaded(index)
            .map(|it| it.id.as_str().into())
            .unwrap_or_default();
        self.window
            .invoke_card_preview_clicked(id, index.min(i32::MAX as usize) as i32);
    }

    /// Test hook: how close two clicks on one card must be to count as a double-click.
    #[doc(hidden)]
    pub fn set_preview_double_click_interval(&self, interval: Duration) {
        self.preview().set_double_click_interval(interval);
    }

    /// Test hook: override the OS double-click interval used for card double-click-to-copy.
    #[doc(hidden)]
    pub fn set_card_double_click_interval(&self, interval: Duration) {
        self.state.borrow_mut().double_click_interval = interval;
    }

    /// Advance the preview motion by `dt` (tests, mid-animation screenshots). Returns whether
    /// it is still animating.
    pub fn step_preview(&self, dt: Duration) -> bool {
        self.preview().step(dt)
    }

    /// Test/screenshot hook: populate the 60-second in-memory secret reveal cache directly
    /// (without invoking OS auth) at timestamp `now`.
    #[doc(hidden)]
    pub fn reveal_secret_for_test(&self, id: &ItemId, plaintext: String, now: Instant) {
        let item = {
            let s = self.state.borrow();
            s.item_by_id(id).or_else(|| s.api.store().get(id))
        };
        if let Some(item) = item {
            self.preview()
                .store_revealed_secret_for_test(&item, plaintext, now);
        }
    }

    /// Test/screenshot hook: open the secret value editor as if OS auth (or the 60 s window)
    /// had just returned `value` for `id`.
    #[doc(hidden)]
    pub fn edit_secret_for_test(&self, id: &ItemId, value: String) {
        let item = {
            let s = self.state.borrow();
            s.item_by_id(id).or_else(|| s.api.store().get(id))
        };
        if let Some(item) = item {
            self.preview().open_edit_secret(&item, value);
        }
    }

    /// Test/screenshot hook: advance secret reveal countdown/expiry deterministically to `now`.
    #[doc(hidden)]
    pub fn advance_secret_reveal_at(&self, now: Instant) {
        self.preview().advance_secret_reveal_at(now);
    }

    /// Test hook: whether `id` currently has an active in-memory reveal entry at `now`.
    #[doc(hidden)]
    pub fn is_secret_revealed_at(&self, id: &ItemId, now: Instant) -> bool {
        self.preview().is_secret_revealed_at(id, now)
    }

    /// Open or close type-filter mode (same path as clicking the Grid pill / clear "×" / Esc).
    pub fn set_filter_mode(&self, open: bool) {
        if open {
            ControllerState::open_filter_mode(&self.state, &self.window);
        } else {
            ControllerState::close_filter_mode(&self.state, &self.window);
        }
    }

    /// Toggle type-filter mode.
    pub fn toggle_filter_mode(&self) {
        let open = !self.state.borrow().filter_mode;
        self.set_filter_mode(open);
    }

    /// Whether type-filter mode is currently open.
    pub fn filter_mode(&self) -> bool {
        self.state.borrow().filter_mode
    }

    /// Select (or clear with `None`) a type filter programmatically.
    pub fn select_type_filter(&self, filter: Option<TypeFilter>) {
        {
            let mut s = self.state.borrow_mut();
            s.type_filter = filter;
            if s.search_tokens
                .iter()
                .any(|t| matches!(t, SearchToken::Kind(_)))
            {
                s.search_tokens
                    .retain(|t| !matches!(t, SearchToken::Kind(_)));
                if let Some(k) = filter {
                    s.search_tokens.insert(0, SearchToken::Kind(k));
                }
                s.sync_search_tokens_ui(&self.window);
            }
            s.invalidate_search_facets();
            s.first_visible = 0;
            s.reload_items_only(&self.window);
        }
        self.window.invoke_reset_scroll();
    }

    /// Currently active type filter, if any.
    pub fn active_type_filter(&self) -> Option<TypeFilter> {
        self.state.borrow().type_filter
    }

    /// The `TypeFilter` kinds currently shown for the active tab (computes and caches if needed).
    pub fn present_type_filters(&self) -> Vec<TypeFilter> {
        let mut s = self.state.borrow_mut();
        let store = s.api.store();
        s.ensure_present_types(store.as_ref()).unwrap_or_default()
    }

    /// Advance the pill-row staggered swap animation deterministically by `dt` (for tests and
    /// mid-animation screenshots). Stops the wall-clock timer so manual stepping never races with
    /// real time. Returns whether the animation is still running.
    pub fn step_pill_transition(&self, dt: Duration) -> bool {
        let (swapped, keep_running) = {
            let mut st = self.state.borrow_mut();
            st.pill_timer.stop();
            let (swapped, keep_running) = st.pill_swap.advance(dt.as_secs_f32() * 1000.0);
            let filter_count = st
                .present_types_cache
                .as_ref()
                .filter(|(t, _)| *t == st.active_tab)
                .map(|(_, types)| types.len())
                .unwrap_or(0);
            st.pill_swap
                .apply(&self.window, 1 + st.categories.len(), filter_count);
            (swapped, keep_running)
        };
        if swapped {
            self.window.invoke_reset_tab_scroll();
        }
        keep_running
    }

    /// Select a tab programmatically (e.g. `"history"`, `"quick-send"`, `"favorites"`, or a category ID).
    pub fn select_tab(&self, tab_id: &str) {
        {
            let mut s = self.state.borrow_mut();
            let next = ActiveTab::from_tab_id(tab_id);
            if let ActiveTab::Category(category) = &next {
                s.api
                    .prioritize_collection_files(&CategoryId(category.clone()));
            }
            if next != s.active_tab {
                s.active_tab = next;
                s.type_filter = None;
                s.invalidate_present_types();
            }
            s.search_query.clear();
            s.search_tokens.clear();
            s.invalidate_search_facets();
            s.first_visible = 0;
            s.last_card_click = None;
            self.window.set_search_query("".into());
            refresh_search_jump(&self.window, "");
            s.sync_search_tokens_ui(&self.window);
            s.dismiss_search_suggestions(&self.window);
            s.reload_items_only(&self.window);
        }
        self.window.invoke_reset_scroll();
    }

    /// Apply a search query programmatically (combines with the current tab, active filter chips,
    /// and active type filter).
    pub fn set_search(&self, query: &str) {
        refresh_search_jump(&self.window, query);
        {
            let mut s = self.state.borrow_mut();
            s.search_query = query.to_owned();
            s.first_visible = 0;
            self.window.set_search_query(query.into());
            s.reload_items_only(&self.window);
            s.refresh_search_suggestions(&self.window, false);
        }
        self.window.invoke_reset_scroll();
    }

    /// Active inline Power Search filter tokens.
    pub fn search_tokens(&self) -> Vec<SearchToken> {
        self.state.borrow().search_tokens.clone()
    }

    /// Programmatically add an inline Power Search filter token (clearing the draft text and
    /// surfacing contextual next-step suggestions).
    pub fn add_search_token(&self, token: SearchToken) {
        self.state
            .borrow_mut()
            .add_search_token(&self.window, token, true);
        self.window.invoke_reset_scroll();
    }

    /// Programmatically remove an inline Power Search filter token by its chip ID (e.g. `"type:link"`).
    pub fn remove_search_token(&self, chip_id: &str) {
        self.state
            .borrow_mut()
            .remove_search_token_by_id(&self.window, chip_id);
        self.window.invoke_reset_scroll();
    }

    /// Clear search text, inline filter tokens, and suggestions.
    pub fn clear_search_all(&self) {
        self.state
            .borrow_mut()
            .clear_search_and_tokens(&self.window);
        self.window.invoke_reset_scroll();
    }

    /// Open contextual Power Search suggestions for the current tab / active chips.
    pub fn open_search_suggestions(&self) {
        self.state
            .borrow_mut()
            .refresh_search_suggestions(&self.window, true);
    }

    /// Context recovery (`Ctrl+G` / `Cmd+G`): jump from a search/filter result straight to its
    /// chronological position in All / Drop / its category and focus it.
    pub fn show_in_context(&self, id: Option<&ItemId>) -> bool {
        let target = self.state.borrow_mut().show_in_context(&self.window, id);
        if let Some(idx) = target {
            self.window.invoke_ensure_card_visible(idx as i32);
            self.window.invoke_focus_cards();
            true
        } else {
            false
        }
    }

    /// Select specific indices (e.g. for multi-select screenshots/tests).
    pub fn select_indices(&self, indices: &[usize]) {
        let mut s = self.state.borrow_mut();
        s.selection.clear();
        let chosen: Vec<(usize, ItemId)> = indices
            .iter()
            .filter_map(|&idx| s.item_at_loaded(idx).map(|it| (idx, it.id)))
            .collect();
        for (idx, id) in chosen {
            s.selection.selected.insert(id);
            s.selection.focused_index = idx;
            s.selection.anchor_index = Some(idx);
        }
        s.invalidate_selection_order();
        s.sync_visible_cards(&self.window);
    }

    /// Force the hover action bar open on a card by index (for deterministic screenshots).
    pub fn set_force_hover_index(&self, index: Option<usize>) {
        let id = index
            .and_then(|i| self.state.borrow().item_at_loaded(i).map(|it| it.id.0))
            .unwrap_or_default();
        self.window.set_force_hover_card_id(id.into());
    }

    /// Set send-status overlay directly (e.g. for deterministic progress screenshots or external
    /// transfer updates).
    pub fn set_send_progress(&self, target_alias: &str, progress: Option<&SendProgress>) {
        match progress {
            Some(p) => self
                .window
                .set_send_status(build_send_status(target_alias, p)),
            None => self.window.set_send_status(empty_send_status()),
        }
    }

    /// Force a full store & device reload into the window.
    pub fn refresh(&self) {
        self.state.borrow_mut().reload_all(&self.window);
    }

    /// Benchmark/test hook: feed a batch of store events through the same path as the live
    /// subscriber loop.
    #[doc(hidden)]
    pub fn process_store_events_for_bench(&self, events: &[cloudwind_shelf_core::ShelfEvent]) {
        self.state
            .borrow_mut()
            .apply_store_events(&self.window, events);
    }

    /// Release cached thumbnail textures (called when hiding the shelf to meet the RAM budget).
    pub fn release_textures(&self) {
        let mut state = self.state.borrow_mut();
        state.thumbs.clear();
        state.rich_cache = rich_card::RichPreviewCache::new();
    }
}

fn card_size_index(size: CardSize) -> i32 {
    match size {
        CardSize::Small => 0,
        CardSize::Default => 1,
        CardSize::Large => 2,
    }
}

/// Take items waiting out the Undo window out of the tab counts too.
fn discount_pending(counts: &mut Counts, pending: &[Vec<PendingDelete>]) {
    for p in pending.iter().flatten() {
        let it = &p.item;
        if p.hide_from_history_only {
            if !it.hidden_from_history {
                counts.clipboard = counts.clipboard.saturating_sub(1);
            }
            continue;
        }
        if let Some(ref cat) = p.remove_from_category_only {
            if let Some(n) = counts.by_category.get_mut(cat) {
                *n = n.saturating_sub(1);
            }
            continue;
        }
        // Locked items count only in their collection.
        if it.lane != Lane::Locked {
            counts.all = counts.all.saturating_sub(1);
        }
        match it.lane {
            Lane::QuickSend => counts.quick_send = counts.quick_send.saturating_sub(1),
            Lane::Clipboard => {
                if !it.hidden_from_history {
                    counts.clipboard = counts.clipboard.saturating_sub(1);
                }
            }
            Lane::Locked => {}
        }
        if it.lane == Lane::Clipboard && it.favorite {
            counts.favorites = counts.favorites.saturating_sub(1);
        }
        for cat in it.all_categories() {
            if let Some(n) = counts.by_category.get_mut(&cat) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

/// Direction of a multi-item LAN transfer announced by the status notch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Receiving,
    Sending,
}

/// What the small status notch announces while the shelf is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusNotice {
    /// Something arrived from another device (single item).
    Received,
    /// Multiple unbatched arrivals coalesced from an older peer.
    ReceivedItems(u32),
    /// A Quick Send finished (single item).
    Sent,
    SentItems(u32),
    Queued(usize),
    Failed,
    /// Multi-item transfer currently in progress, with a determinate progress ring.
    BatchProgress {
        direction: TransferDirection,
        done: u32,
        total: u32,
        /// Smoothed progress in `0..=1000` (permille).
        progress_permille: u16,
    },
    /// Multi-item transfer completion summary (all succeeded, partial failure, or all failed).
    BatchComplete {
        direction: TransferDirection,
        succeeded: u32,
        total: u32,
        failed: u32,
    },
    /// A capture or screenshot shortcut saved `count` items into the collection named by the
    /// notice's `device` text (`All` or a collection name). Rapid captures coalesce.
    Captured {
        count: u32,
        screenshot: bool,
    },
    /// A capture shortcut saved nothing; for [`CaptureNote::Failed`] the `device` text is the
    /// message.
    CaptureNote(CaptureNote),
    FileDownload(u16),
    FileReady,
    /// Paste Stack armed with `count` items staged (item #1 on clipboard).
    PasteStackArmed(u32),
    /// Paste Stack advanced to the next item with `remaining` items left.
    PasteStackRemaining(u32),
    /// Paste Stack finished pasting the final item and auto-disarmed.
    PasteStackDone,
    /// Paste Stack disarmed early (Esc or foreground app switch).
    PasteStackDisarmed,
    /// The device named by the notice's `device` text joined your devices.
    DeviceJoined,
    /// The version of Perch in the notice's `device` text can be had.
    UpdateReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureNote {
    /// Nothing selected and nothing on the clipboard.
    Nothing,
    /// A password manager or privacy marker: deliberately not saved.
    Private,
    Failed,
}

/// The notch's two text runs: `("Received from", "Pixel 8")`, or just `("Received", "")` when the
/// device has no usable name (this PC's own `"pc"` origin counts as none).
pub fn status_notch_text(notice: StatusNotice, device: &str) -> (String, String) {
    let device = device.split_whitespace().collect::<Vec<_>>().join(" ");
    let named = !device.is_empty() && device != cloudwind_shelf_core::Origin::THIS_PC;
    let (lead, bare) = match notice {
        StatusNotice::Captured { count, screenshot } => {
            let lead = match (count, screenshot) {
                (1, true) => "Saved screenshot to".to_owned(),
                (1, false) => "Saved to".to_owned(),
                (count, true) => format!("Saved {count} screenshots to"),
                (count, false) => format!("Saved {count} items to"),
            };
            let target = if device.is_empty() {
                "All".to_owned()
            } else {
                device
            };
            return (lead, target);
        }
        StatusNotice::CaptureNote(note) => {
            let text = match note {
                CaptureNote::Nothing => "Nothing to capture".to_owned(),
                CaptureNote::Private => "Private content not saved".to_owned(),
                CaptureNote::Failed if device.is_empty() => "Couldn't capture".to_owned(),
                CaptureNote::Failed => device,
            };
            return (text, String::new());
        }
        StatusNotice::FileDownload(_) | StatusNotice::FileReady => {
            return (device, String::new());
        }
        StatusNotice::PasteStackArmed(count) => {
            return (format!("Paste stack armed ({count})"), String::new());
        }
        StatusNotice::PasteStackRemaining(remaining) => {
            return ("Paste stack:".to_owned(), format!("{remaining} left"));
        }
        StatusNotice::PasteStackDone => {
            return ("Paste stack done".to_owned(), String::new());
        }
        StatusNotice::PasteStackDisarmed => {
            return ("Paste stack disarmed".to_owned(), String::new());
        }
        StatusNotice::DeviceJoined => {
            let name = if device.is_empty() {
                "A device"
            } else {
                &device
            };
            return (format!("{name} joined your devices"), String::new());
        }
        StatusNotice::UpdateReady => {
            return (format!("Perch {device} is here"), String::new());
        }
        StatusNotice::Received => ("Received from".into(), "Received".into()),
        StatusNotice::ReceivedItems(count) => (
            format!("Received {count} files from"),
            format!("{count} files received"),
        ),
        StatusNotice::Sent => ("Sent to".into(), "Sent".into()),
        StatusNotice::SentItems(count) => (
            format!("Sent {count} items to"),
            format!("Sent {count} items"),
        ),
        StatusNotice::Queued(count) => return (format!("{count}  Added to queue"), String::new()),
        StatusNotice::Failed => ("Couldn't send to".into(), "Couldn't send".into()),
        StatusNotice::BatchProgress {
            direction: TransferDirection::Receiving,
            total,
            ..
        } => (
            format!("Receiving {total} files from"),
            format!("Receiving {total} files"),
        ),
        StatusNotice::BatchProgress {
            direction: TransferDirection::Sending,
            total,
            ..
        } => (
            format!("Sending {total} files to"),
            format!("Sending {total} files"),
        ),
        StatusNotice::BatchComplete {
            direction,
            succeeded,
            total,
            failed,
        } => {
            let past = match direction {
                TransferDirection::Receiving => "received",
                TransferDirection::Sending => "sent",
            };
            let inf = match direction {
                TransferDirection::Receiving => "receive",
                TransferDirection::Sending => "send",
            };
            let text = if failed == 0 {
                format!("All {total} files {past}")
            } else if succeeded == 0 {
                format!("Couldn't {inf} {total} files")
            } else {
                format!("{succeeded} of {total} {past}, {failed} failed")
            };
            return (text, String::new());
        }
    };
    if named {
        (lead, device)
    } else {
        (bare, String::new())
    }
}

fn app_icon() -> slint::Image {
    placeholder::decode_png_image(include_bytes!("../../../assets/brand/slipstream-icon-64.png"))
        .unwrap_or_default()
}

/// Fill a top-centred status notch with a fixed logical canvas size.
pub fn configure_status_notch(
    notch: &StatusNotch,
    notice: StatusNotice,
    device: &str,
    reduced_motion: bool,
) {
    let (lead, device, device_first) = match notice {
        StatusNotice::DeviceJoined => {
            let name = device.split_whitespace().collect::<Vec<_>>().join(" ");
            let name = if name.is_empty() {
                "A device".to_owned()
            } else {
                name
            };
            ("joined your devices".to_owned(), name, true)
        }
        StatusNotice::UpdateReady => ("is here".to_owned(), format!("Perch {device}"), true),
        _ => {
            let (lead, device) = status_notch_text(notice, device);
            (lead, device, false)
        }
    };
    notch.set_edge(NotchEdge::Top);
    // The ring alone shows batch progress (no "4/12" readout; owner, 2026-12-07).
    let (icon, progress) = match notice {
        StatusNotice::Queued(_) => (1, 0.0),
        StatusNotice::Failed => (2, 0.0),
        StatusNotice::BatchProgress {
            progress_permille, ..
        } => (3, (f32::from(progress_permille) / 1000.0).clamp(0.0, 1.0)),
        StatusNotice::BatchComplete {
            succeeded, failed, ..
        } if failed > 0 && succeeded > 0 => (4, 1.0),
        StatusNotice::BatchComplete { failed, .. } if failed > 0 => (2, 0.0),
        StatusNotice::FileDownload(progress) => (3, f32::from(progress) / 1000.0),
        StatusNotice::FileReady => {
            if lead.starts_with("File unavailable") {
                (4, 1.0)
            } else {
                (0, 0.0)
            }
        }
        StatusNotice::CaptureNote(CaptureNote::Failed) => (2, 0.0),
        StatusNotice::CaptureNote(_) => (4, 1.0),
        StatusNotice::PasteStackArmed(_) | StatusNotice::PasteStackRemaining(_) => (1, 0.0),
        StatusNotice::PasteStackDone => (0, 0.0),
        StatusNotice::PasteStackDisarmed => (4, 1.0),
        StatusNotice::DeviceJoined => (5, 0.0),
        StatusNotice::UpdateReady => (6, 0.0),
        _ => (0, 0.0),
    };
    notch.set_notice_icon(icon);
    notch.set_app_icon(if icon == 6 { app_icon() } else { slint::Image::default() });
    notch.set_transfer_progress(progress);
    notch.set_lead(lead.into());
    notch.set_device(device.into());
    notch.set_device_first(device_first);
    notch.set_reduced_motion(reduced_motion);
}

/// Most queued items the stack panel lists (matches `StatusNotch.stack-max-rows`); the rest
/// show as "+N more".
pub const STACK_PANEL_ROWS: usize = 4;

/// What the collect-mode stack panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StackPanelView {
    pub count: usize,
    pub rows: Vec<StackPanelRow>,
    pub more: usize,
    pub hint: String,
    pub footer: String,
}

/// The panel's line for one queued item: its title, or only the type for a concealed secret.
fn locked_stack_row(title: Option<&str>) -> StackPanelRow {
    StackPanelRow {
        text: format::elide_one_line(title.unwrap_or("Locked item"), 48).into(),
        concealed: true,
    }
}

pub fn stack_panel_row(item: Option<&Item>) -> StackPanelRow {
    let Some(item) = item else {
        return StackPanelRow {
            text: "Unavailable".into(),
            concealed: false,
        };
    };
    if item.lane == Lane::Locked {
        return locked_stack_row(item.custom_title.as_deref());
    }
    if item.secret_concealed {
        let label = item
            .custom_title
            .clone()
            .unwrap_or_else(|| item.secret_kind.map_or("Secret", |k| k.label()).to_owned());
        return StackPanelRow {
            text: format::elide_one_line(&label, 48).into(),
            concealed: true,
        };
    }
    let text = item
        .custom_title
        .clone()
        .unwrap_or_else(|| format::item_primary_text(item));
    StackPanelRow {
        text: format::elide_one_line(&text, 64).into(),
        concealed: false,
    }
}

/// Build the stack panel for `ids` (paste order). `can_advance` is false where the OS does not
/// let us see the paste key (Wayland, macOS without Accessibility).
pub fn stack_panel_view(
    store: &dyn ItemStore,
    ids: &[ItemId],
    can_advance: bool,
) -> StackPanelView {
    let paste_key = if cfg!(target_os = "macos") {
        "\u{2318}V"
    } else {
        "Ctrl+V"
    };
    let rows = ids
        .iter()
        .take(STACK_PANEL_ROWS)
        .map(|id| match store.get(id) {
            None if store.is_locked(id) => locked_stack_row(None),
            item => stack_panel_row(item.as_ref()),
        })
        .collect();
    let footer = if ids.is_empty() {
        String::new()
    } else if can_advance {
        format!("{paste_key} pastes 1 \u{00b7} copy to add more")
    } else {
        "Pasting won't advance the stack on this system".to_owned()
    };
    StackPanelView {
        count: ids.len(),
        rows,
        more: ids.len().saturating_sub(STACK_PANEL_ROWS),
        hint: "Copy anything to add it to the stack".to_owned(),
        footer,
    }
}

/// Put a [`StatusNotch`] into stack mode showing `view` (call before sizing a new window: the
/// stack canvas is taller).
pub fn configure_stack_panel(notch: &StatusNotch, view: &StackPanelView, reduced_motion: bool) {
    notch.set_edge(NotchEdge::Top);
    notch.set_stack_mode(true);
    notch.set_stack_count(view.count.min(i32::MAX as usize) as i32);
    notch.set_stack_more(view.more.min(i32::MAX as usize) as i32);
    notch.set_stack_hint(view.hint.as_str().into());
    notch.set_stack_footer(view.footer.as_str().into());
    notch.set_stack_rows(ModelRc::new(VecModel::from(view.rows.clone())));
    notch.set_reduced_motion(reduced_motion);
}

/// Apply the shelf theme (`Dark`/`Light`) to a [`StatusNotch`] window so status notifications
/// match the shelf's colour palette without altering the notch's position or docked shape.
pub fn configure_status_notch_theme(notch: &StatusNotch, theme: ThemeMode) {
    notch.global::<Theme>().set_variant(theme.into());
}

/// Show the shelf window and run the Slint event loop until it closes. Must be called on the
/// thread that owns the UI event loop (see SHELF_PLAN 4.4).
pub fn run_shelf(api: Arc<dyn ShelfApi>) -> anyhow::Result<()> {
    let window = ShelfWindow::new()?;
    let controller = ShelfController::attach(window, api);
    controller.window().run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_platform::DragPayload;
    use cloudwind_shelf_core::{
        fake::FakeShelfApi, Category, CategoryId, Item, ItemId, Lane, NewItem, Origin,
    };

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn status_notch_uses_top_edge_on_open_and_update() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };

        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<std::rc::Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }

        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let notch = StatusNotch::new().unwrap();
        notch.set_edge(NotchEdge::Right);
        configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", false);
        assert_eq!(notch.get_edge(), NotchEdge::Top);
        let canvas = (notch.get_canvas_width(), notch.get_canvas_height());
        assert!(canvas.0 > canvas.1);

        configure_status_notch(
            &notch,
            StatusNotice::Captured {
                count: 1,
                screenshot: false,
            },
            "Inspiration",
            false,
        );
        assert_eq!(notch.get_edge(), NotchEdge::Top);
        assert_eq!(
            (notch.get_canvas_width(), notch.get_canvas_height()),
            canvas
        );
    }

    #[test]
    fn collection_pill_click_and_drag_use_different_paths() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
        };

        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }

        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let api = Arc::new(FakeShelfApi::with_now(NOW));
        let ui = ShelfWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        let ctrl = ShelfController::attach_deterministic(ui, api.clone(), NOW);
        ctrl.set_reduced_motion(true);
        let ui = ctrl.window();
        ui.show().unwrap();
        let categories = api.store().categories();
        let center = |id: &CategoryId| {
            let (row, pills) = ctrl.tab_row_geometry();
            let pill = pills.iter().find(|pill| pill.id == id.0).unwrap();
            row.origin_x + pill.x + pill.width / 2.0
        };
        let from = center(&categories[0].id);
        let at =
            |x| slint::LogicalPosition::new(x, ui.get_tab_row_y() + ui.get_tab_row_height() / 2.0);
        let win = ui.window();
        let moved = |x| win.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
        let press = |x, button| {
            win.dispatch_event(WindowEvent::PointerPressed {
                position: at(x),
                button,
            })
        };
        let release = |x, button| {
            win.dispatch_event(WindowEvent::PointerReleased {
                position: at(x),
                button,
            })
        };

        moved(from);
        press(from, PointerEventButton::Right);
        release(from, PointerEventButton::Right);
        assert!(ui.get_pill_menu_open());
        ui.set_pill_menu_open(false);

        press(from, PointerEventButton::Left);
        moved(from + 3.0);
        assert_eq!(ui.get_reorder_source(), -1);
        release(from + 3.0, PointerEventButton::Left);
        assert_eq!(ui.get_active_tab_id().as_str(), categories[0].id.as_str());

        let from = center(&categories[0].id);
        let to = center(&categories[2].id) + 10.0;
        moved(from);
        press(from, PointerEventButton::Left);
        moved(to);
        assert_eq!(ui.get_reorder_source(), 1);
        assert!(ui.get_reorder_target() >= 3);
        release(to, PointerEventButton::Left);
        assert_eq!(ui.get_reorder_source(), -1);
        assert_eq!(ui.get_tabs().row_data(0).unwrap().id.as_str(), "history");
        assert_eq!(api.store().categories()[2].id, categories[0].id);
    }

    #[test]
    fn slow_export_leaves_event_loop_free_and_updates_save_control() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            EventLoopProxy, Platform, PlatformError, WindowAdapter,
        };
        use std::sync::{mpsc, Mutex};

        type Job = Box<dyn FnOnce() + Send>;
        struct Headless(mpsc::Sender<Job>);
        impl EventLoopProxy for Headless {
            fn quit_event_loop(&self) -> std::result::Result<(), slint::EventLoopError> {
                Ok(())
            }
            fn invoke_from_event_loop(
                &self,
                job: Job,
            ) -> std::result::Result<(), slint::EventLoopError> {
                self.0
                    .send(job)
                    .map_err(|_| slint::EventLoopError::EventLoopTerminated)
            }
        }
        impl Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
            fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
                Some(Box::new(Headless(self.0.clone())))
            }
        }

        let (jobs, events) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless(jobs))).unwrap();
        let (started, worker_started) = mpsc::channel();
        let (release, worker_release) = mpsc::channel();
        let worker_release = Mutex::new(worker_release);
        let api = Arc::new(
            FakeShelfApi::with_store(
                Arc::new(cloudwind_shelf_core::fake::FakeStore::new()),
                vec![],
            )
            .with_exporter(move |_| {
                started.send(()).unwrap();
                if worker_release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or(false)
                {
                    Ok(())
                } else {
                    Err(cloudwind_shelf_core::ShelfError::InvalidInput(
                        "disk full".into(),
                    ))
                }
            }),
        );
        let item = api
            .store()
            .insert(
                NewItem::from_file(
                    Lane::QuickSend,
                    "video.mp4",
                    3_000_000_000,
                    "video/mp4",
                    None,
                    Origin::device("Phone"),
                    NOW,
                )
                .expiring_at(Some(NOW + 3600)),
            )
            .unwrap();
        let ui = ShelfWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        let ctrl = ShelfController::attach_deterministic(ui, api, NOW);
        ctrl.set_reduced_motion(true);
        ctrl.window().show().unwrap();
        ctrl.select_tab("quick-send");
        let ui = ctrl.window();
        let status = || ui.get_visible_cards().row_data(0).unwrap().save_state;
        let next_event = || events.recv_timeout(Duration::from_secs(3)).unwrap()();

        assert_eq!(status(), "");
        ui.invoke_card_save(item.id.0.clone().into());
        worker_started.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(status(), "saving");
        ui.invoke_card_save(item.id.0.clone().into());
        assert!(worker_started.try_recv().is_err());

        let (heartbeat, alive) = mpsc::channel();
        slint::invoke_from_event_loop(move || heartbeat.send(()).unwrap()).unwrap();
        next_event();
        assert!(alive.try_recv().is_ok());
        assert_eq!(status(), "saving");

        release.send(false).unwrap();
        next_event();
        assert_eq!(status(), "");
        ui.invoke_card_save(item.id.0.clone().into());
        worker_started.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(status(), "saving");
        release.send(true).unwrap();
        next_event();
        assert_eq!(status(), "saved");
        ctrl.suspend();
        ctrl.resume();
        assert_eq!(status(), "saved");
        ui.invoke_card_save(item.id.0.into());
        assert!(worker_started.try_recv().is_err());
    }

    #[test]
    fn tab_cycles_lanes_and_search_names_a_collection() {
        let tabs = vec!["history".to_owned(), "grain".to_owned(), "insp".to_owned()];
        assert_eq!(cycled_tab("history", &tabs, 1), "grain");
        assert_eq!(cycled_tab("insp", &tabs, 1), "quick-send");
        assert_eq!(cycled_tab("quick-send", &tabs, -1), "insp");
        assert_eq!(cycled_tab("favorites", &tabs, 1), "history");
        assert_eq!(cycled_tab("gone", &tabs, 1), "history");

        let pills = [("history", "All"), ("grain", "Grain"), ("gr2", "Groceries")];
        assert_eq!(search_jump_target(" gR", pills), Some(("grain", "Grain")));
        assert_eq!(
            search_jump_target("groc", pills),
            Some(("gr2", "Groceries"))
        );
        assert_eq!(search_jump_target("al", pills), None);
        assert_eq!(search_jump_target("", pills), None);
    }

    #[test]
    fn cursor_step_skips_rows_that_are_missing_and_wraps() {
        let mask = 0b1011_0010; // rows 1, 4, 5 and 7
        assert_eq!(cursor_step(mask, 8, -1, 1), 1);
        assert_eq!(cursor_step(mask, 8, 1, 1), 4);
        assert_eq!(cursor_step(mask, 8, 7, 1), 1);
        assert_eq!(cursor_step(mask, 8, 1, -1), 7);
        assert_eq!(cursor_step(mask, 8, 8, -1), 7);
        assert_eq!(cursor_step(0, 8, 0, 1), -1);
        assert_eq!(cursor_step(i32::MAX, 40, 30, 1), 31);
        assert_eq!(cursor_step(i32::MAX, 40, 39, 1), 0);
        assert_eq!(cursor_step(i32::MAX, 0, -1, 1), -1);
    }

    #[test]
    fn reorder_target_clamps_to_collections_and_uses_original_centers() {
        let pills = [
            Some((0., 30.)),
            Some((40., 55.)),
            Some((100., 80.)),
            Some((190., 40.)),
        ];
        assert_eq!(reorder_target(&pills, pills.len(), 0, 200.0), 0);
        assert_eq!(reorder_target(&pills, pills.len(), 2, 10.0), 1);
        assert_eq!(reorder_target(&pills, pills.len(), 1, 130.0), 1);
        assert_eq!(reorder_target(&pills, pills.len(), 1, 141.0), 2);
        assert_eq!(reorder_target(&pills, pills.len(), 1, 400.0), 3);
    }

    #[test]
    fn queue_notch_copy_matches_each_state() {
        assert_eq!(
            status_notch_text(StatusNotice::Queued(2), "Pixel 8"),
            ("2  Added to queue".into(), String::new())
        );
        assert_eq!(
            status_notch_text(StatusNotice::SentItems(3), "Pixel 8"),
            ("Sent 3 items to".into(), "Pixel 8".into())
        );
        assert_eq!(
            status_notch_text(StatusNotice::Failed, "Pixel 8"),
            ("Couldn't send to".into(), "Pixel 8".into())
        );
    }

    #[test]
    fn status_notch_text_names_the_device_or_falls_back() {
        let text = status_notch_text;
        assert_eq!(
            text(StatusNotice::Received, " Pixel   8 "),
            ("Received from".into(), "Pixel 8".into())
        );
        assert_eq!(
            text(StatusNotice::Sent, "Pixel 8"),
            ("Sent to".into(), "Pixel 8".into())
        );
        assert_eq!(
            text(StatusNotice::Received, "pc"),
            ("Received".into(), String::new())
        );
        assert_eq!(
            text(StatusNotice::Sent, "  "),
            ("Sent".into(), String::new())
        );
        assert_eq!(
            text(StatusNotice::DeviceJoined, "Studio Mac").0,
            "Studio Mac joined your devices"
        );
    }

    #[test]
    fn fake_api_fits_run_shelf_signature() {
        let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(NOW));
        let _entry: fn(Arc<dyn ShelfApi>) -> anyhow::Result<()> = run_shelf;
        assert!(api.store().counts().all > 0);
    }

    #[test]
    fn relative_time_formatting() {
        use format::format_relative_time;
        assert_eq!(format_relative_time(NOW, NOW), "just now");
        assert_eq!(format_relative_time(NOW + 100, NOW), "just now");
        assert_eq!(format_relative_time(NOW - 59, NOW), "just now");
        assert_eq!(format_relative_time(NOW - 60, NOW), "1 min ago");
        assert_eq!(format_relative_time(NOW - 23 * 60, NOW), "23 min ago");
        assert_eq!(format_relative_time(NOW - 3 * 3600, NOW), "3h ago");
        assert_eq!(format_relative_time(NOW - 2 * 86_400, NOW), "2d ago");
        assert_eq!(format_relative_time(NOW - 65 * 86_400, NOW), "2mo ago");
        assert_eq!(format_relative_time(NOW - 400 * 86_400, NOW), "1y ago");
    }

    #[test]
    fn size_formatting_locale_neutral() {
        use format::format_size;
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(4_096), "4.0 KB");
        assert_eq!(format_size(182_400), "178 KB");
        assert_eq!(format_size(3_670_016), "3.5 MB");
        assert_eq!(format_size(48_234_496), "46.0 MB");
        assert_eq!(format_size(104_857_600), "100 MB");
        assert_eq!(format_size(1_610_612_736), "1.5 GB");
    }

    #[test]
    fn ttl_countdown_and_exemptions() {
        use format::format_ttl_countdown;

        let make = |expires_at: Option<u64>, fav: bool, cat: Option<&str>| {
            let mut n = NewItem::from_text(Lane::QuickSend, "hi", Origin::device("Pixel 8"), NOW)
                .expiring_at(expires_at)
                .favorited(fav);
            if let Some(c) = cat {
                n = n.in_category(Some(CategoryId(c.into())));
            }
            Item::from_new(ItemId("t1".into()), n)
        };

        assert_eq!(format_ttl_countdown(&make(None, false, None), NOW), None);
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW - 1), false, None), NOW).as_deref(),
            Some("expiring")
        );
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 30), false, None), NOW).as_deref(),
            Some("expires in <1m")
        );
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 45 * 60), false, None), NOW).as_deref(),
            Some("expires in 45m")
        );
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 3 * 3600 + 200), false, None), NOW).as_deref(),
            Some("expires in 3h")
        );
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 2 * 86_400), false, None), NOW).as_deref(),
            Some("expires in 2d")
        );
        // Favorites and categorized items are exempt from expiry
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 3600), true, None), NOW),
            None
        );
        assert_eq!(
            format_ttl_countdown(&make(Some(NOW + 3600), false, Some("cat-prompts")), NOW),
            None
        );
    }

    #[test]
    fn color_contrast_choice() {
        use format::{parse_hex_rgba, use_dark_text_on_color};
        let dark_bg = (35, 35, 39);
        let light_bg = (255, 255, 255);

        assert!(!use_dark_text_on_color(
            parse_hex_rgba("#0080FF").unwrap(),
            dark_bg
        ));
        assert!(!use_dark_text_on_color(
            parse_hex_rgba("#1E1E1E").unwrap(),
            dark_bg
        ));
        assert!(!use_dark_text_on_color(
            parse_hex_rgba("#7C3AED").unwrap(),
            dark_bg
        ));
        assert!(use_dark_text_on_color(
            parse_hex_rgba("#F5F5F4").unwrap(),
            dark_bg
        ));
        assert!(use_dark_text_on_color(
            parse_hex_rgba("#fff").unwrap(),
            dark_bg
        ));
        // Semi-transparent green (#22C55E80) adapts to the underlying theme surface
        let translucent = parse_hex_rgba("#22C55E80").unwrap();
        assert!(!use_dark_text_on_color(translucent, dark_bg));
        assert!(use_dark_text_on_color(translucent, light_bg));
    }

    #[test]
    fn drag_payload_mapping_follows_plan_table() {
        let img = Item::from_new(
            ItemId("img".into()),
            NewItem::from_file(
                Lane::QuickSend,
                "/tmp/photo.jpg",
                100,
                "image/jpeg",
                None,
                Origin::device("Pixel 8"),
                NOW,
            ),
        );
        let vid = Item::from_new(
            ItemId("vid".into()),
            NewItem::from_file(
                Lane::QuickSend,
                "/tmp/clip.mp4",
                200,
                "video/mp4",
                None,
                Origin::device("Pixel 8"),
                NOW,
            ),
        );
        let file = Item::from_new(
            ItemId("pdf".into()),
            NewItem::from_file(
                Lane::Clipboard,
                "/tmp/pass.pdf",
                300,
                "application/pdf",
                None,
                Origin::pc(None),
                NOW,
            ),
        );
        let text = Item::from_new(
            ItemId("txt".into()),
            NewItem::from_text(Lane::Clipboard, "hello world", Origin::pc(None), NOW),
        );
        let link = Item::from_new(
            ItemId("lnk".into()),
            NewItem::from_text(
                Lane::Clipboard,
                "https://slint.dev/docs",
                Origin::pc(None),
                NOW,
            ),
        );
        let color = Item::from_new(
            ItemId("clr".into()),
            NewItem::from_text(Lane::Clipboard, "#0080ff", Origin::pc(None), NOW),
        );

        assert_eq!(
            drag_payload_for_items(&[&img]),
            Some(DragPayload::Files(vec!["/tmp/photo.jpg".into()]))
        );
        assert_eq!(
            drag_payload_for_items(&[&vid]),
            Some(DragPayload::Files(vec!["/tmp/clip.mp4".into()]))
        );
        assert_eq!(
            drag_payload_for_items(&[&file]),
            Some(DragPayload::Files(vec!["/tmp/pass.pdf".into()]))
        );
        assert_eq!(
            drag_payload_for_items(&[&text]),
            Some(DragPayload::Text("hello world".into()))
        );
        assert_eq!(
            drag_payload_for_items(&[&link]),
            Some(DragPayload::Text("https://slint.dev/docs".into()))
        );
        assert_eq!(
            drag_payload_for_items(&[&color]),
            Some(DragPayload::Text("#0080FF".into()))
        );
        // Multi-select files and text
        assert_eq!(
            drag_payload_for_items(&[&img, &file]),
            Some(DragPayload::Files(vec![
                "/tmp/photo.jpg".into(),
                "/tmp/pass.pdf".into()
            ]))
        );
        assert_eq!(
            drag_payload_for_items(&[&text, &color]),
            Some(DragPayload::Text("hello world\n#0080FF".into()))
        );
        // Mixed: both formats, each in the given order.
        assert_eq!(
            drag_payload_for_items(&[&text, &file, &link, &img]),
            Some(DragPayload::Mixed {
                files: vec!["/tmp/pass.pdf".into(), "/tmp/photo.jpg".into()],
                text: "hello world\nhttps://slint.dev/docs".into(),
            })
        );
        assert_eq!(drag_payload_for_items(&[]), None);
    }

    #[test]
    fn domain_extension_and_category_id_helpers() {
        use format::{extract_domain, file_extension_badge, make_category_id};

        assert_eq!(
            extract_domain("https://www.rust-lang.org/learn"),
            "rust-lang.org"
        );
        assert_eq!(
            extract_domain("https://en.wikipedia.org/wiki/Cloud"),
            "en.wikipedia.org"
        );
        assert_eq!(extract_domain("http://localhost:8080/api"), "localhost");

        assert_eq!(file_extension_badge("Boarding pass.pdf"), "PDF");
        assert_eq!(file_extension_badge("Q4 report.xlsx"), "XLSX");
        assert_eq!(file_extension_badge("noext"), "FILE");

        let existing = vec![Category {
            id: "cat-notes".into(),
            name: "Notes".into(),
            position: 0,
            color: None,
        }];
        assert_eq!(
            make_category_id("Design Refs", &existing).as_str(),
            "cat-design-refs"
        );
        assert_eq!(make_category_id("Notes", &existing).as_str(), "cat-notes-2");
    }

    #[test]
    fn virtualization_keeps_window_bounded_at_500_items() {
        let (s0, e0) = virtualized_window(500, 0, 8);
        assert_eq!((s0, e0), (0, 10));

        let (sm, em) = virtualized_window(500, 250, 8);
        assert_eq!((sm, em), (248, 260));
        assert!(em - sm <= 14);

        let (se, ee) = virtualized_window(500, 496, 8);
        assert_eq!((se, ee), (494, 500));

        assert_eq!(virtualized_window(0, 0, 8), (0, 0));
    }

    #[test]
    fn selection_single_ctrl_shift_and_navigation() {
        let items: Vec<Item> = (0..5)
            .map(|i| {
                Item::from_new(
                    ItemId(format!("id-{i}")),
                    NewItem::from_text(
                        Lane::Clipboard,
                        format!("t{i}"),
                        Origin::pc(None),
                        NOW - i as u64,
                    ),
                )
            })
            .collect();
        let mut sel = SelectionState::default();

        sel.click(&items, 1, false, true);
        assert_eq!(sel.selected.len(), 1);
        assert!(sel.selected.contains(&ItemId("id-1".into())));

        // Shift-click range 1..=3
        sel.click(&items, 3, false, true);
        assert_eq!(sel.selected.len(), 3);
        assert!(sel.selected.contains(&ItemId("id-1".into())));
        assert!(sel.selected.contains(&ItemId("id-2".into())));
        assert!(sel.selected.contains(&ItemId("id-3".into())));

        // Ctrl-click toggles item 2 off
        sel.click(&items, 2, true, false);
        assert_eq!(sel.selected.len(), 2);
        assert!(!sel.selected.contains(&ItemId("id-2".into())));

        // Arrow navigation moves keyboard focus and the single selection together.
        assert_eq!(sel.move_focus(&items, 1), Some(3));
        assert_eq!(sel.selected.len(), 1);
        assert!(sel.selected.contains(&ItemId("id-3".into())));

        // A plain click replaces the selection with that one card.
        sel.click(&items, 0, true, false);
        sel.click(&items, 1, false, false);
        assert_eq!(sel.selected.len(), 1);
        assert!(sel.selected.contains(&ItemId("id-1".into())));
        assert!(!sel.is_multi());

        assert_eq!(sel.jump_focus(&items, false), Some(0));
        assert_eq!(sel.jump_focus(&items, true), Some(4));
    }

    #[test]
    fn png_icon_decode_roundtrip() {
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer
                .write_image_data(&[
                    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
                ])
                .unwrap();
        }
        let img = placeholder::decode_png_image(&png_bytes).expect("decode png");
        assert_eq!((img.size().width, img.size().height), (2, 2));
    }

    #[test]
    fn pick_key_sample_detects_rising_digits_only_with_modifier() {
        let idle = PickKeySample::default();
        let ctrl_only = PickKeySample {
            modifier: true,
            digits: 0,
        };
        let digit1_no_ctrl = PickKeySample {
            modifier: false,
            digits: 1 << 0,
        };
        let ctrl_digit1 = PickKeySample {
            modifier: true,
            digits: 1 << 0,
        };
        let ctrl_digit5 = PickKeySample {
            modifier: true,
            digits: 1 << 4,
        };
        let ctrl_digits_1_and_9 = PickKeySample {
            modifier: true,
            digits: (1 << 0) | (1 << 8),
        };

        assert_eq!(digit1_no_ctrl.newly_pressed_digit(idle), None);
        assert_eq!(ctrl_only.newly_pressed_digit(idle), None);
        // Pressing digit after Ctrl fires on the rising edge, not while held.
        assert_eq!(ctrl_digit1.newly_pressed_digit(ctrl_only), Some(1));
        assert_eq!(ctrl_digit1.newly_pressed_digit(ctrl_digit1), None);
        // Fast Ctrl+5 inside one poll tick still fires.
        assert_eq!(ctrl_digit5.newly_pressed_digit(idle), Some(5));
        // Holding '1' BEFORE pressing Ctrl must not spuriously fire.
        assert_eq!(ctrl_digit1.newly_pressed_digit(digit1_no_ctrl), None);
        // Pressing '9' while '1' stays held fires 9.
        assert_eq!(
            ctrl_digits_1_and_9.newly_pressed_digit(ctrl_digit1),
            Some(9)
        );
    }
}
