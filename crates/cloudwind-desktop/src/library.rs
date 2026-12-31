//! The Library: every card of the shelf by collection, type and place, from the agent's
//! `/api/shelf/*` API. Only the rows near the viewport exist as Slint elements, their pictures are
//! made at the size of a card on worker threads, and a long poll follows every change. The agent
//! does every write (the clipboard included, so its self-copy filter applies).
//!
//! Slint state lives on the UI thread in a thread-local [`Library`]. Network and image work runs
//! on a small worker pool; results come back through a [`Poster`] (the event loop in the app, a
//! manual queue in the screenshot example).

#[path = "library/actions.rs"]
mod actions;
#[path = "library/backend.rs"]
pub(crate) mod backend;
#[path = "library/cards.rs"]
mod cards;
#[allow(dead_code)] // the Shelf uses the rest of it
#[path = "../../cloudwind-shelf-ui/src/code_card.rs"]
mod code_card;
#[path = "../../cloudwind-shelf-ui/src/file_family.rs"]
mod file_family;
#[path = "library/format.rs"]
mod format;
#[path = "library/menu.rs"]
mod menu;
#[path = "library/pictures.rs"]
mod pictures;
#[path = "library/preview.rs"]
mod preview;
#[cfg(test)]
#[path = "library/tests.rs"]
mod page_tests;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

pub use backend::{Backend, HttpBackend};
use backend::{error_text, get_json, is_offline, CategoryDto, DeviceDto, Overview, Page, Summary};
pub(crate) use cards::item_card;
use pictures::{Cache, Corners, Pixels};
pub(crate) use pictures::decode_fit;

use crate::{LibCard, LibLine, LibMenuRow, LibSyncRow, LibTab, LibTag, LibraryState, MainWindow, SettingsState};

/// Runs a closure on the UI thread. Returns `false` once the UI is gone.
pub type Poster = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> bool + Send + Sync>;

/// The app's poster: Slint's event loop.
pub fn event_loop_poster() -> Poster {
    Arc::new(|f| slint::invoke_from_event_loop(f).is_ok())
}

const PAGE: usize = 100;
/// "Select all" loads the whole list, in pages of this size and up to this many items.
const WHOLE_PAGE: usize = 500;
const WHOLE_LIMIT: usize = 10_000;
const GAP: f32 = 12.0;
const MIN_CARD_W: f32 = 208.0;
/// Room under the last row, where the bar with the selection lies.
const BOTTOM_ROOM: f32 = 84.0;
/// The title and site under the picture of a link (`ui/library/card.slint`).
const LINK_TEXT_H: f32 = 62.0;
const CARD_RADIUS: f32 = 14.0;
const ICON_SIZE: f32 = 16.0;
const OVERSCAN_ROWS: usize = 1;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);
/// While the window is being resized the old pictures stay.
const RESIZE_REST: Duration = Duration::from_millis(150);

thread_local! {
    static LIB: RefCell<Option<Rc<Library>>> = const { RefCell::new(None) };
}

fn with_lib(f: impl FnOnce(&Rc<Library>)) {
    if let Some(lib) = LIB.with(|l| l.borrow().clone()) {
        f(&lib);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------------------------
// Worker pool

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Queue {
    high: VecDeque<Job>,
    low: VecDeque<Job>,
}

#[derive(Clone)]
struct Pool(Arc<(Mutex<Queue>, Condvar)>);

impl Pool {
    fn new(threads: usize) -> Self {
        let pool = Pool(Arc::default());
        for i in 0..threads {
            let inner = pool.0.clone();
            let _ = std::thread::Builder::new()
                .name(format!("library-{i}"))
                .stack_size(512 * 1024)
                .spawn(move || loop {
                    let job = {
                        let (lock, cv) = &*inner;
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            // Pictures: newest request first (what is on screen now).
                            if let Some(job) = q.high.pop_front().or_else(|| q.low.pop_back()) {
                                break job;
                            }
                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    job();
                });
        }
        pool
    }

    fn run(&self, high: bool, job: impl FnOnce() + Send + 'static) {
        let (lock, cv) = &*self.0;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if high {
            q.high.push_back(Box::new(job));
        } else {
            q.low.push_back(Box::new(job));
        }
        cv.notify_one();
    }
}

// ---------------------------------------------------------------------------------------------
// State

/// Items the person deleted. They leave the grid at once and the library a few seconds later.
struct Removal {
    ids: Vec<String>,
    /// `all` or the id of a collection; none: everywhere.
    place: Option<String>,
    /// Deleted by the agent: gone once a list of this generation arrives.
    done: Option<u64>,
}

/// What the button of an empty page does.
#[derive(Clone, Copy, Default, PartialEq)]
enum EmptyAction {
    #[default]
    None,
    Unlock,
    TurnOnHistory,
    ShowEverything,
}

#[derive(Default)]
struct State {
    tab: String,
    type_filter: String,
    /// "", "here" or "away".
    place: String,
    search: String,

    /// Bumped whenever the result set must be fetched again; late pages of an old generation
    /// are dropped.
    generation: u64,
    /// Items shown are from before a reload; the first page of the new generation replaces them.
    stale: bool,
    reset_items: bool,
    total: usize,
    items: Vec<Option<Summary>>,
    pending_pages: HashSet<usize>,
    loading: bool,
    offline: bool,
    storage_error: Option<String>,
    capture_off: bool,
    backed_up: bool,
    empty_action: EmptyAction,

    overview: Overview,
    devices: Vec<DeviceDto>,

    scroll_y: f32,
    width: f32,
    height: f32,
    scale: f32,
    resizing: bool,

    selected: HashSet<String>,
    /// Where the arrow keys start.
    cursor: Option<String>,
    /// Where a range that is chosen with Shift starts.
    anchor: Option<String>,
    /// Choose this row once its page arrives.
    select_index: Option<usize>,
    removals: Vec<Removal>,

    preview: Option<preview::Preview>,
    /// Show this row in the preview once its page arrives.
    preview_index: Option<usize>,
    room: (f32, f32),
    menu: Option<menu::Menu>,
    /// Go into the collection that is being named.
    for_new_collection: Vec<String>,

    pictures: Cache,
    lines: HashMap<String, (u64, ModelRc<LibLine>)>,
    icons: HashMap<String, Option<Image>>,
    icon_order: VecDeque<String>,
    picture_inflight: HashSet<String>,
    icon_inflight: HashSet<String>,
    saving: HashSet<String>,
    downloading: HashSet<String>,
}

impl State {
    fn is_removed(&self, id: &str) -> bool {
        self.removals.iter().any(|removal| {
            let here = match removal.place.as_deref() {
                None => true,
                Some("all") => self.tab == "history",
                Some(collection) => self.tab.strip_prefix("cat:") == Some(collection),
            };
            here && removal.ids.iter().any(|removed| removed == id)
        })
    }

    /// Rows of the list that are not shown, in order.
    fn gaps(&self) -> Vec<usize> {
        if self.removals.is_empty() {
            return Vec::new();
        }
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.as_ref().is_some_and(|item| self.is_removed(&item.id)))
            .map(|(row, _)| row)
            .collect()
    }

    fn row_of(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| item.as_ref().is_some_and(|item| item.id == id))
    }

    /// Its place in the grid.
    fn index_of(&self, id: &str) -> Option<usize> {
        let row = self.row_of(id)?;
        let gaps = self.gaps();
        if gaps.contains(&row) {
            return None;
        }
        Some(row - gaps.iter().filter(|gap| **gap < row).count())
    }

    fn shown_total(&self) -> usize {
        self.total.saturating_sub(self.gaps().len())
    }

    fn at_index(&self, index: usize) -> Option<&Summary> {
        self.items.get(row_at(&self.gaps(), index))?.as_ref()
    }

    fn summary(&self, id: &str) -> Option<&Summary> {
        self.items
            .iter()
            .flatten()
            .find(|item| item.id == id)
            .or_else(|| self.preview.as_ref().filter(|preview| preview.item.id == id).map(|preview| &preview.item))
    }

    fn collection(&self, tab: &str) -> Option<&CategoryDto> {
        let id = tab.strip_prefix("cat:")?;
        self.overview.categories.iter().find(|category| category.id == id)
    }

    fn icon(&self, item: &Summary) -> Option<Image> {
        self.icons.get(&item.icon_cache_key()?).cloned().flatten()
    }
}

/// The row of the list at `index` in the grid, which leaves out `gaps`.
fn row_at(gaps: &[usize], index: usize) -> usize {
    gaps.iter().fold(index, |row, gap| if *gap <= row { row + 1 } else { row })
}

impl Summary {
    fn icon_cache_key(&self) -> Option<String> {
        if !self.has_icon || self.source_device != "pc" {
            return None;
        }
        self.icon_key.map(|id| format!("icon:{id}")).or_else(|| self.source_app.clone())
    }

    fn is_file(&self) -> bool {
        matches!(self.kind.as_str(), "image" | "video" | "file")
    }
}

/// Every card has the same size, in whole pixels of the screen.
#[derive(Clone, Copy)]
struct Grid {
    cols: usize,
    card_w: f32,
    card_h: f32,
    gap: f32,
}

impl Grid {
    fn of(width: f32, scale: f32) -> Self {
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let gap = (GAP * scale).round() / scale;
        let width = width.max(MIN_CARD_W);
        let cols = (((width + gap) / (MIN_CARD_W + gap)).floor() as usize).max(1);
        let card_w = ((width - gap * (cols as f32 - 1.0)) / cols as f32 * scale).floor() / scale;
        let card_h = (card_w * 0.76 * scale).round() / scale;
        Grid { cols, card_w, card_h, gap }
    }

    fn stride(&self) -> f32 {
        self.card_h + self.gap
    }

    fn content_height(&self, total: usize) -> f32 {
        match total.div_ceil(self.cols) {
            0 => 0.0,
            rows => rows as f32 * self.stride() - self.gap + BOTTOM_ROOM,
        }
    }

    /// Size in pixels of the picture on a card, and which of its corners are round.
    fn picture(&self, kind: &str, scale: f32) -> ((u32, u32), Corners) {
        let px = |v: f32| ((v * scale).round() as u32).max(1);
        if kind == "link" {
            ((px(self.card_w), px(self.card_h - LINK_TEXT_H)), Corners::Top)
        } else {
            ((px(self.card_w), px(self.card_h)), Corners::All)
        }
    }

    /// How many letters of code fit in a line.
    fn code_columns(&self) -> usize {
        ((self.card_w - 30.0) / 6.35).max(8.0) as usize
    }
}

/// Change a model row by row, so that what is on the screen (a name being typed) stays.
fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, row) in rows.into_iter().enumerate() {
        match model.row_data(i) {
            None => model.push(row),
            Some(old) if old != row => model.set_row_data(i, row),
            Some(_) => {}
        }
    }
}

pub struct Library {
    window: Weak<MainWindow>,
    backend: Arc<dyn Backend>,
    post: Poster,
    pool: Pool,
    cards: Rc<VecModel<LibCard>>,
    places: Rc<VecModel<LibTab>>,
    collections: Rc<VecModel<LibTab>>,
    sync_rows: Rc<VecModel<LibSyncRow>>,
    menu_rows: Rc<VecModel<LibMenuRow>>,
    tags: Rc<VecModel<LibTag>>,
    /// Items whose pictures are on (or near) the screen; other picture jobs skip the work.
    wanted: Arc<Mutex<HashSet<String>>>,
    st: RefCell<State>,
    search_timer: Timer,
    resize_timer: Timer,
    delete_timer: Timer,
    secret_timer: Timer,
}

/// Hook the Library page up to `window`. Starts the initial load and the live-update poll.
pub fn install(window: &MainWindow, backend: Arc<dyn Backend>, post: Poster) -> Rc<Library> {
    let lib = Rc::new(Library {
        window: window.as_weak(),
        backend,
        post,
        pool: Pool::new(4),
        cards: Rc::default(),
        places: Rc::default(),
        collections: Rc::default(),
        sync_rows: Rc::default(),
        menu_rows: Rc::default(),
        tags: Rc::default(),
        wanted: Arc::default(),
        st: RefCell::new(State {
            tab: "history".into(),
            scale: window.window().scale_factor(),
            loading: true,
            ..Default::default()
        }),
        search_timer: Timer::default(),
        resize_timer: Timer::default(),
        delete_timer: Timer::default(),
        secret_timer: Timer::default(),
    });
    LIB.with(|l| *l.borrow_mut() = Some(lib.clone()));

    let state = window.global::<LibraryState>();
    state.set_cards(ModelRc::from(lib.cards.clone()));
    state.set_places(ModelRc::from(lib.places.clone()));
    state.set_collections(ModelRc::from(lib.collections.clone()));
    state.set_sync_rows(ModelRc::from(lib.sync_rows.clone()));
    state.set_menu(ModelRc::from(lib.menu_rows.clone()));
    state.set_preview_tags(ModelRc::from(lib.tags.clone()));
    state.set_loading(true);
    state.on_viewport_changed(|y, w, h| with_lib(|l| l.viewport(y, w, h)));
    state.on_select_tab(|id| with_lib(|l| l.select_tab(&id)));
    state.on_select_type(|t| with_lib(|l| l.select_type(&t)));
    state.on_search_edited(|text| with_lib(|l| l.search_edited(&text)));
    state.on_card_clicked(|id, add, range| with_lib(|l| l.card_clicked(&id, add, range)));
    state.on_card_menu(|id, x, y| with_lib(|l| l.open_menu("card", &id, x, y)));
    state.on_card_drag(|id| with_lib(|l| l.drag_out(&id)));
    state.on_drop_on_tab(|id, tab| with_lib(|l| l.drop_on_tab(&id, &tab)));
    state.on_clear_selection(|| with_lib(|l| l.clear_selection()));
    state.on_action(|name, id| with_lib(|l| l.action(&name, &id)));
    state.on_key(|k, extend| with_lib(|l| l.key(&k, extend)));
    state.on_undo_delete(|| with_lib(|l| l.undo_delete()));
    state.on_empty_clicked(|| with_lib(|l| l.empty_clicked()));
    state.on_open_preview(|id| with_lib(|l| l.open_preview(&id)));
    state.on_close_preview(|| with_lib(|l| l.close_preview()));
    state.on_step_preview(|by| with_lib(|l| l.step_preview(by)));
    state.on_preview_room(|w, h| with_lib(|l| l.preview_room(w, h)));
    state.on_open_menu(|kind, owner, x, y| with_lib(|l| l.open_menu(&kind, &owner, x, y)));
    state.on_pick_menu(|id| with_lib(|l| l.pick_menu(&id)));
    state.on_menu_next(|from, by| {
        let mut next = -1;
        with_lib(|l| next = menu::next_row(&l.menu_rows, from, by));
        next
    });
    state.on_close_menu(|| with_lib(|l| l.close_menu()));
    state.on_name_collection(|id, name| with_lib(|l| l.name_collection(&id, &name)));
    state.on_set_synced(|id, on| with_lib(|l| l.set_synced(&id, on)));
    state.on_set_backed_up(|id, on, remove| with_lib(|l| l.set_backed_up(&id, on, remove)));
    state.on_open_new_clip(|| with_lib(|l| l.open_editor("new", "", "", "")));
    state.on_save_editor(|mode, id, title, body| with_lib(|l| l.save_editor(&mode, &id, &title, &body)));
    state.on_cancel_editor(|| with_lib(|l| l.close_editor()));

    lib.update_tabs();
    lib.reload(true);
    lib.load_settings();
    lib.load_devices();
    lib.start_live_updates();
    lib
}

pub fn refresh_after_reconnect() {
    with_lib(|lib| {
        lib.reload(true);
        lib.load_settings();
        lib.load_devices();
    });
}

/// The Library is on the screen (again).
pub fn entering() {
    with_lib(|lib| {
        lib.load_overview();
        lib.load_settings();
        lib.load_devices();
    });
}

/// Another page is shown: locked collections close.
pub fn leaving() {
    with_lib(|lib| {
        lib.close_preview();
        lib.close_locked();
    });
}

/// Now and then while the Library is shown: which devices are online, whether the backup is on.
pub fn refresh_status() {
    with_lib(|lib| {
        lib.load_devices();
        lib.update_tabs();
    });
}

/// What syncs, for the Devices page. Changes made elsewhere follow by themselves.
pub fn refresh_sync() {
    with_lib(|lib| lib.load_overview());
}

/// The window closes: what was deleted is deleted now, and locked collections close.
pub fn finish() {
    with_lib(|lib| lib.finish());
}

impl Library {
    fn ui(&self) -> Option<MainWindow> {
        self.window.upgrade()
    }

    /// Run `work` on the pool and hand its result to `done` on the UI thread.
    fn spawn<T: Send + 'static>(
        &self,
        high: bool,
        work: impl FnOnce(&dyn Backend) -> T + Send + 'static,
        done: impl FnOnce(&Rc<Library>, T) + Send + 'static,
    ) {
        let backend = self.backend.clone();
        let post = self.post.clone();
        self.pool.run(high, move || {
            let result = work(backend.as_ref());
            post(Box::new(move || with_lib(|l| done(l, result))));
        });
    }

    // ---- loading ------------------------------------------------------------------------

    fn list_path(&self, offset: usize, limit: usize) -> String {
        let st = self.st.borrow();
        format!(
            "/api/shelf/items?tab={}&type={}&where={}&q={}&offset={offset}&limit={limit}",
            backend::encode(&st.tab),
            backend::encode(&st.type_filter),
            st.place,
            backend::encode(&st.search),
        )
    }

    /// Fetch the result set again. `reset_scroll` for a new filter; live refreshes keep the
    /// position. The current cards stay up until the first new page arrives (no flicker).
    fn reload(&self, reset_scroll: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.generation += 1;
            st.stale = true;
            // A live refresh right after a new filter must not undo that.
            st.reset_items |= reset_scroll;
            st.pending_pages.clear();
            st.loading = true;
            if reset_scroll {
                st.scroll_y = 0.0;
                st.selected.clear();
                st.cursor = None;
                st.anchor = None;
                st.select_index = None;
            }
        }
        if reset_scroll {
            self.scroll_to(0.0);
            self.update_selection();
        }
        self.load_overview();
        let (first, last) = self.visible_rows();
        for page in first / PAGE..=last.max(first) / PAGE {
            self.request_page(page);
        }
        self.load_detail();
    }

    fn request_page(&self, page: usize) {
        let generation = {
            let mut st = self.st.borrow_mut();
            if !st.pending_pages.insert(page) {
                return;
            }
            st.generation
        };
        let path = self.list_path(page * PAGE, PAGE);
        self.spawn(
            true,
            move |b| get_json::<Page>(b, &path),
            move |l, res| l.page_ready(generation, page, res),
        );
    }

    fn page_ready(&self, generation: u64, page: usize, res: anyhow::Result<Page>) {
        let mut step = None;
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            if generation != st.generation {
                return;
            }
            st.pending_pages.remove(&page);
            match res {
                Ok(p) => {
                    if st.stale {
                        if st.reset_items || st.total != p.total {
                            st.items = vec![None; p.total];
                        }
                        st.stale = false;
                        st.reset_items = false;
                        st.removals.retain(|removal| removal.done.is_none_or(|done| done > generation));
                    }
                    st.total = p.total;
                    st.items.resize(p.total, None);
                    for (i, item) in p.items.into_iter().enumerate() {
                        let Some(slot) = st.items.get_mut(p.offset + i) else { break };
                        // The file has arrived: there may be a picture now.
                        if slot.as_ref().is_some_and(|old| old.id == item.id && old.pending_file && !item.pending_file)
                            && !st.pictures.has_picture(&item.id)
                        {
                            st.pictures.remove(&item.id);
                        }
                        *slot = Some(item);
                    }
                    st.loading = !st.pending_pages.is_empty() && st.items.iter().all(Option::is_none);
                    st.offline = false;
                    st.storage_error = None;
                    if let Some(index) = st.select_index {
                        let total = st.shown_total();
                        if let Some(id) = st.at_index(index.min(total.saturating_sub(1))).map(|item| item.id.clone()) {
                            st.selected = HashSet::from([id.clone()]);
                            st.cursor = Some(id.clone());
                            st.anchor = Some(id);
                            st.select_index = None;
                        } else if total == 0 {
                            st.select_index = None;
                        }
                    }
                    step = st.preview_index.filter(|index| st.at_index(*index).is_some());
                }
                Err(e) => {
                    st.loading = false;
                    st.stale = false;
                    st.offline = is_offline(&e);
                    if st.offline {
                        st.storage_error = None;
                        st.items.clear();
                        st.total = 0;
                    } else {
                        st.storage_error = Some(error_text(&e));
                    }
                }
            }
        }
        self.update_selection();
        self.update_health_banner();
        self.render();
        self.update_empty();
        match step {
            Some(index) => self.preview_at(index),
            None => self.update_steps(),
        }
    }

    fn load_overview(&self) {
        self.spawn(
            true,
            |b| get_json::<Overview>(b, "/api/shelf/overview"),
            |l, res| {
                let Ok(overview) = res else { return };
                let (gone, opened) = {
                    let mut st = l.st.borrow_mut();
                    let closed = |st: &State| st.collection(&st.tab).map(CategoryDto::closed);
                    let before = closed(&st);
                    st.overview = overview;
                    let after = closed(&st);
                    (
                        st.overview.available && st.tab.starts_with("cat:") && after.is_none(),
                        before.is_some() && after.is_some() && before != after,
                    )
                };
                if gone {
                    l.select_tab("history");
                } else if opened {
                    l.reload(true);
                }
                l.update_health_banner();
                l.update_tabs();
                l.update_tags();
                l.update_menu();
                l.update_empty();
            },
        );
    }

    fn update_health_banner(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let health = st.overview.storage_health.as_ref();
        let (banner, is_error) = if st.offline {
            (String::new(), false)
        } else if let Some((health, text)) = health.and_then(|health| Some((health, health.banner_text()?))) {
            (text, !health.is_ok())
        } else if let Some(err) = &st.storage_error {
            (format!("Couldn't open your library. {err}"), true)
        } else {
            (String::new(), false)
        };
        let state = ui.global::<LibraryState>();
        state.set_health_banner(banner.into());
        state.set_health_error(is_error);
    }

    fn load_settings(&self) {
        self.spawn(
            true,
            |b| get_json::<Value>(b, "/api/settings"),
            |l, res| {
                if let Ok(v) = res {
                    l.st.borrow_mut().capture_off = v["shelf"]["clipboard_capture"] == json!(false);
                    l.update_empty();
                }
            },
        );
    }

    fn load_devices(&self) {
        self.spawn(
            false,
            |b| get_json::<Vec<DeviceDto>>(b, "/api/shelf/devices"),
            |l, res| {
                let devices = res.unwrap_or_default();
                if let Some(ui) = l.ui() {
                    let online = devices.iter().filter(|device| device.online).count();
                    ui.global::<LibraryState>().set_devices_online(online as i32);
                }
                l.st.borrow_mut().devices = devices;
                l.update_menu();
            },
        );
    }

    fn start_live_updates(&self) {
        let backend = self.backend.clone();
        let post = self.post.clone();
        let _ = std::thread::Builder::new()
            .name("library-live".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut rev = 0u64;
                let mut was_down = false;
                loop {
                    match backend.wait_events(rev) {
                        Ok(now) => {
                            let changed = now != rev && rev != 0;
                            rev = now;
                            if changed || was_down {
                                was_down = false;
                                if !post(Box::new(|| with_lib(|l| l.reload(false)))) {
                                    return;
                                }
                                // The next long poll returns the latest revision, folding
                                // intervening changes into one refresh.
                                std::thread::sleep(Duration::from_millis(350));
                            }
                        }
                        Err(e) => {
                            if !was_down {
                                was_down = true;
                                if is_offline(&e) && !post(Box::new(|| with_lib(|l| l.set_offline()))) {
                                    return;
                                }
                            }
                            std::thread::sleep(Duration::from_secs(2));
                        }
                    }
                }
            });
    }

    fn set_offline(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.offline = true;
            st.loading = false;
            st.items.clear();
            st.total = 0;
        }
        self.close_preview();
        self.close_menu();
        self.update_selection();
        self.update_health_banner();
        self.render();
        self.update_empty();
    }

    // ---- grid ---------------------------------------------------------------------------

    /// The window moved to a screen of another density.
    pub fn set_scale(&self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        {
            let mut st = self.st.borrow_mut();
            if (st.scale - scale).abs() < 0.01 {
                return;
            }
            st.scale = scale;
            st.icons.clear();
            st.icon_order.clear();
        }
        self.render();
        self.load_picture();
    }

    fn viewport(&self, y: f32, w: f32, h: f32) {
        bench::frame();
        let scale = self.ui().map_or(1.0, |ui| ui.window().scale_factor());
        {
            let mut st = self.st.borrow_mut();
            if st.width > 0.0 && st.width != w {
                st.resizing = true;
                self.resize_timer.start(TimerMode::SingleShot, RESIZE_REST, || {
                    with_lib(|l| {
                        l.st.borrow_mut().resizing = false;
                        l.render();
                    });
                });
            }
            st.scroll_y = y;
            st.width = w;
            st.height = h;
            st.scale = scale;
        }
        self.render();
    }

    fn grid(&self) -> Grid {
        let st = self.st.borrow();
        Grid::of(st.width, st.scale)
    }

    /// First and last row of the list near the viewport (inclusive).
    fn visible_rows(&self) -> (usize, usize) {
        let st = self.st.borrow();
        let (first, last) = visible(&st, Grid::of(st.width, st.scale));
        let gaps = st.gaps();
        (row_at(&gaps, first), row_at(&gaps, last))
    }

    /// Rebuild the visible card slots. Slots are a ring keyed by `index % slot_count`, so a
    /// scroll by one row only rewrites that row's slots.
    fn render(&self) {
        let Some(ui) = self.ui() else { return };
        let state = ui.global::<LibraryState>();
        let mut missing_pages = Vec::new();
        let mut pictures_needed = Vec::new();
        let mut icons_needed = Vec::new();
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            if st.width <= 0.0 {
                return;
            }
            let g = Grid::of(st.width, st.scale);
            let gaps = st.gaps();
            let total = st.total.saturating_sub(gaps.len());
            state.set_content_height(g.content_height(total).into());
            state.set_total(total as i32);
            state.set_loading(st.loading);

            let window_rows = (st.height / g.stride()).ceil() as usize + 1 + 2 * OVERSCAN_ROWS;
            let slot_count = window_rows * g.cols;
            if self.cards.row_count() != slot_count {
                self.cards.set_vec(vec![LibCard::default(); slot_count]);
            }
            let (first, last) = visible(st, g);
            let range = if total == 0 { 0..0 } else { first..last.min(total - 1) + 1 };
            let mut used = vec![false; slot_count];
            let mut wanted = HashSet::new();
            let now = now_secs();
            let columns = g.code_columns();
            for index in range {
                let slot = index % slot_count;
                used[slot] = true;
                let row = row_at(&gaps, index);
                let mut card = match st.items.get(row).and_then(Option::as_ref) {
                    Some(item) => {
                        let mut picture = None;
                        if item.has_thumb && !item.secret_concealed && item.kind != "file" {
                            wanted.insert(item.id.clone());
                            let (size, corners) = g.picture(&item.kind, st.scale);
                            let (made, needed) = st.pictures.get(&item.id, size);
                            if needed
                                && !(st.resizing && made.is_some())
                                && st.picture_inflight.insert(item.id.clone())
                            {
                                pictures_needed.push((item.id.clone(), size, corners));
                            }
                            picture = made;
                        }
                        if let Some(app) = item.icon_cache_key() {
                            if !st.icons.contains_key(&app) && st.icon_inflight.insert(app.clone()) {
                                icons_needed.push((app, item.id.clone()));
                            }
                        }
                        let mut card = item_card(item, now, picture);
                        if item.kind == "code" && !item.secret_concealed {
                            wanted.insert(item.id.clone());
                            let mut hasher = DefaultHasher::new();
                            (columns, &item.text).hash(&mut hasher);
                            let key = hasher.finish();
                            let lines = st.lines.entry(item.id.clone()).or_default();
                            if lines.0 != key {
                                *lines = (key, cards::code_lines(&item.text, columns));
                            }
                            card.lines = lines.1.clone();
                        }
                        let icon = item.icon_cache_key().and_then(|app| st.icons.get(&app).cloned().flatten());
                        card.has_icon = icon.is_some();
                        card.icon = icon.unwrap_or_default();
                        card.downloading = st.downloading.contains(&item.id);
                        if st.saving.contains(&item.id) {
                            card.save_state = "saving".into();
                        }
                        card.selected = st.selected.contains(&item.id);
                        card
                    }
                    None => {
                        let page = row / PAGE;
                        if !st.pending_pages.contains(&page) && !missing_pages.contains(&page) {
                            missing_pages.push(page);
                        }
                        LibCard::default()
                    }
                };
                card.index = index as i32;
                card.x = ((index % g.cols) as f32 * (g.card_w + g.gap)).into();
                card.y = ((index / g.cols) as f32 * g.stride()).into();
                card.w = g.card_w.into();
                card.h = g.card_h.into();
                cards::set_card(&self.cards, slot, card);
            }
            for (slot, used) in used.into_iter().enumerate() {
                if !used {
                    cards::set_card(&self.cards, slot, LibCard::default());
                }
            }
            if st.lines.len() > 200 {
                st.lines.retain(|id, _| wanted.contains(id));
            }
            *self.wanted.lock().unwrap_or_else(|e| e.into_inner()) = wanted;
            if st.stale {
                missing_pages.clear();
            }
        }
        for (id, size, corners) in pictures_needed {
            self.request_picture(id, size, corners);
        }
        for (app, id) in icons_needed {
            self.request_icon(app, id);
        }
        for page in missing_pages {
            self.request_page(page);
        }
    }

    fn request_picture(&self, id: String, size: (u32, u32), corners: Corners) {
        let wanted = self.wanted.clone();
        let radius = CARD_RADIUS * self.st.borrow().scale;
        let id2 = id.clone();
        self.spawn(
            false,
            move |b| {
                if !wanted.lock().unwrap_or_else(|e| e.into_inner()).contains(&id2) {
                    return None; // scrolled away before we got to it
                }
                Some(
                    b.get(&format!("/api/shelf/items/{id2}/thumb"))
                        .and_then(|bytes| pictures::decode_card(&bytes, size.0, size.1, radius, corners)),
                )
            },
            move |l, res| {
                {
                    let mut st = l.st.borrow_mut();
                    st.picture_inflight.remove(&id);
                    let Some(res) = res else { return };
                    st.pictures.put(id, size, res.ok());
                    let wanted = l.wanted.lock().unwrap_or_else(|e| e.into_inner());
                    st.pictures.trim(|id| wanted.contains(id));
                }
                l.render();
            },
        );
    }

    fn request_icon(&self, app: String, id: String) {
        let size = (ICON_SIZE * self.st.borrow().scale).round() as u32;
        self.spawn(
            false,
            move |b| b.get(&format!("/api/shelf/items/{id}/icon")).and_then(|bytes| decode_fit(&bytes, size, size, false)),
            move |l, res| {
                {
                    let mut st = l.st.borrow_mut();
                    st.icon_inflight.remove(&app);
                    // Keep a bounded set of recently loaded icons, including failed decodes.
                    const MAX_ICONS: usize = 128;
                    if st.icons.len() >= MAX_ICONS {
                        if let Some(oldest) = st.icon_order.pop_front() {
                            st.icons.remove(&oldest);
                        }
                    }
                    st.icon_order.push_back(app.clone());
                    st.icons.insert(app, res.ok().map(Image::from_rgba8));
                }
                l.render();
                l.show_preview();
            },
        );
    }

    fn scroll_to(&self, y: f32) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_scroll_to(y.max(0.0).into());
            state.set_scroll_serial(state.get_scroll_serial().wrapping_add(1));
        }
    }

    fn scroll_into_view(&self, index: usize) {
        let g = self.grid();
        let (top, height) = {
            let st = self.st.borrow();
            (st.scroll_y, st.height)
        };
        // Above the bar with the selection.
        let room = height - BOTTOM_ROOM;
        let y = (index / g.cols) as f32 * g.stride();
        if y < top {
            self.scroll_to(y);
        } else if y + g.card_h > top + room {
            self.scroll_to(y + g.card_h - room);
        }
    }

    // ---- collections, filters, search ---------------------------------------------------

    fn update_tabs(&self) {
        let Some(ui) = self.ui() else { return };
        let settings = ui.global::<SettingsState>();
        let backed_up = settings.get_cloud_account() == "signed_in" && settings.get_cloud_enabled();
        let changed = std::mem::replace(&mut self.st.borrow_mut().backed_up, backed_up) != backed_up;
        {
            let st = self.st.borrow();
            let counts = &st.overview.counts;
            let place = |id: &str, count| cards::place(id, place_name(id), count, &st.tab);
            sync_model(
                &self.places,
                vec![
                    place("history", counts.history),
                    place("favorites", counts.favorites),
                    place("quick_send", counts.quick_send),
                ],
            );
            sync_model(
                &self.collections,
                st.overview
                    .categories
                    .iter()
                    .map(|category| cards::collection(category, &st.tab))
                    .collect(),
            );
            sync_model(&self.sync_rows, cards::sync_rows(&st.overview));
            let state = ui.global::<LibraryState>();
            state.set_sync_summary(cards::sync_summary(&st.overview).into());
            let title = st.collection(&st.tab).map_or_else(|| place_name(&st.tab), |category| &category.name);
            state.set_title(title.into());
            state.set_tab(st.tab.clone().into());
            state.set_type_filter(st.type_filter.clone().into());
            state.set_place_filter(st.place.clone().into());
        }
        if changed {
            self.show_preview();
        }
    }

    fn select_tab(&self, id: &str) {
        self.close_preview();
        if self.st.borrow().tab == id {
            self.scroll_to(0.0);
            return;
        }
        self.close_locked();
        {
            let mut st = self.st.borrow_mut();
            st.tab = id.to_owned();
            st.type_filter.clear();
            st.place.clear();
            st.search.clear();
        }
        if let Some(ui) = self.ui() {
            ui.global::<LibraryState>().set_search(SharedString::new());
        }
        if let Some(id) = id.strip_prefix("cat:") {
            let path = format!("/api/shelf/categories/{}/prioritize", backend::encode(id));
            self.spawn(false, move |b| b.post(&path, &json!({})), |_, _| {});
        }
        self.update_tabs();
        self.reload(true);
    }

    fn select_type(&self, t: &str) {
        if self.st.borrow().type_filter == t {
            return;
        }
        self.st.borrow_mut().type_filter = t.to_owned();
        self.update_tabs();
        self.reload(true);
    }

    fn select_place(&self, place: &str) {
        self.st.borrow_mut().place = place.to_owned();
        self.update_tabs();
        self.reload(true);
    }

    fn search_edited(&self, text: &str) {
        self.st.borrow_mut().search = text.to_owned();
        self.search_timer.start(TimerMode::SingleShot, SEARCH_DEBOUNCE, || {
            with_lib(|l| l.reload(true));
        });
    }

    fn update_empty(&self) {
        let Some(ui) = self.ui() else { return };
        let mut st = self.st.borrow_mut();
        let collection = st.collection(&st.tab);
        let searched = !st.search.trim().is_empty();
        let mut action = EmptyAction::None;
        let (title, body) = if let Some(health) = st.overview.storage_health.as_ref().filter(|h| !h.is_ok()) {
            let title = match health.kind.as_str() {
                "read_only_or_locked" => "Can't save to your library",
                "disk_full" => "The disk is full",
                "corrupt" => "Your library is damaged",
                "newer_schema" => "Update Slipstream",
                _ => "Can't open your library",
            };
            (title.to_owned(), health.banner_text().unwrap_or_default())
        } else if !st.overview.available || st.storage_error.is_some() {
            (
                "Can't open your library".to_owned(),
                st.storage_error
                    .clone()
                    .unwrap_or_else(|| "Nothing was deleted. Restart Slipstream to try again.".to_owned()),
            )
        } else if let Some(category) = collection.filter(|category| category.closed()) {
            let body = if category.lock == "no_key" {
                "Its key is still on the way from your other devices. It comes with the next sync.".to_owned()
            } else {
                action = EmptyAction::Unlock;
                format!("Open it with {}. It locks again when you leave it.", unlock_name())
            };
            (format!("{} is locked", category.name), body)
        } else if searched {
            ("No matches".to_owned(), format!("Nothing here matches \u{201c}{}\u{201d}.", st.search.trim()))
        } else if !st.type_filter.is_empty() || !st.place.is_empty() {
            action = EmptyAction::ShowEverything;
            let body = if st.place == "away" { "Everything here is on this computer." } else { "Nothing here is of this kind." };
            ("Nothing to show".to_owned(), body.to_owned())
        } else {
            let (title, body) = match st.tab.as_str() {
                "history" if st.capture_off => {
                    action = EmptyAction::TurnOnHistory;
                    (
                        "Clipboard history is off",
                        "Turn it on to find what you copy here again. It stays on your own devices.",
                    )
                }
                "history" => ("Nothing copied yet", "Copy something and it shows up here."),
                "favorites" => ("Nothing starred yet", "Star an item to find it here."),
                "quick_send" => ("Nothing from your devices", "What your devices send you lands here."),
                _ => ("Nothing in here yet", "Drag items onto its name, or right-click them and choose Collections."),
            };
            (title.to_owned(), body.to_owned())
        };
        st.empty_action = action;
        let state = ui.global::<LibraryState>();
        state.set_empty_title(title.into());
        state.set_empty_body(body.into());
        state.set_empty_action(
            match action {
                EmptyAction::None => "",
                EmptyAction::Unlock => "Unlock",
                EmptyAction::TurnOnHistory => "Turn on clipboard history",
                EmptyAction::ShowEverything => "Show everything",
            }
            .into(),
        );
    }

    fn empty_clicked(&self) {
        let action = self.st.borrow().empty_action;
        match action {
            EmptyAction::None => {}
            EmptyAction::Unlock => {
                let tab = self.st.borrow().tab.clone();
                self.unlock_collection(&tab);
            }
            EmptyAction::TurnOnHistory => self.spawn(
                true,
                |b| b.post("/api/settings", &json!({ "shelf": { "clipboard_capture": true } })),
                |l, res| match res {
                    Ok(_) => l.load_settings(),
                    Err(e) => l.error_toast(error_text(&e)),
                },
            ),
            EmptyAction::ShowEverything => {
                {
                    let mut st = self.st.borrow_mut();
                    st.type_filter.clear();
                    st.place.clear();
                }
                self.update_tabs();
                self.reload(true);
            }
        }
    }

    // ---- selection ----------------------------------------------------------------------

    /// What the bar and the keyboard need to know about the chosen cards.
    fn update_selection(&self) {
        let Some(ui) = self.ui() else { return };
        let mut guard = self.st.borrow_mut();
        let st = &mut *guard;
        if !st.selected.is_empty() && !st.stale && st.items.iter().all(Option::is_some) {
            let there: HashSet<&str> = st.items.iter().flatten().map(|item| item.id.as_str()).collect();
            st.selected.retain(|id| there.contains(id.as_str()));
        }
        let can_send = !st
            .items
            .iter()
            .flatten()
            .any(|item| item.secret_concealed && st.selected.contains(&item.id));
        let at = st.cursor.as_deref().and_then(|id| st.index_of(id));
        let state = ui.global::<LibraryState>();
        state.set_selected_count(st.selected.len() as i32);
        state.set_selection_can_send(can_send);
        state.set_cursor_at(at.map_or(-1, |index| index as i32));
    }

    fn card_clicked(&self, id: &str, add: bool, range: bool) {
        if range {
            self.select_range(id, add);
        } else {
            let mut st = self.st.borrow_mut();
            if add {
                if !st.selected.remove(id) {
                    st.selected.insert(id.to_owned());
                }
            } else {
                st.selected = HashSet::from([id.to_owned()]);
            }
            st.cursor = Some(id.to_owned());
            st.anchor = Some(id.to_owned());
            st.select_index = None;
        }
        self.update_selection();
        self.render();
    }

    /// Everything between the anchor and `id`.
    fn select_range(&self, id: &str, add: bool) {
        let mut st = self.st.borrow_mut();
        let to = st.index_of(id);
        let from = st.anchor.as_deref().and_then(|anchor| st.index_of(anchor)).or(to);
        let (Some(from), Some(to)) = (from, to) else { return };
        let gaps = st.gaps();
        let ids: Vec<String> = (from.min(to)..=from.max(to))
            .filter_map(|index| st.items.get(row_at(&gaps, index))?.as_ref())
            .map(|item| item.id.clone())
            .collect();
        if !add {
            st.selected.clear();
        }
        st.selected.extend(ids);
        if st.anchor.is_none() {
            st.anchor = Some(id.to_owned());
        }
        st.cursor = Some(id.to_owned());
    }

    fn clear_selection(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.selected.clear();
            st.anchor = None;
            st.select_index = None;
        }
        self.update_selection();
        self.render();
    }

    fn select_all(&self) {
        let (generation, total, whole) = {
            let st = self.st.borrow();
            (st.generation, st.total, st.items.iter().all(Option::is_some))
        };
        let choose = |l: &Library| {
            {
                let mut guard = l.st.borrow_mut();
                let st = &mut *guard;
                let gaps: HashSet<usize> = st.gaps().into_iter().collect();
                st.selected = st
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(row, _)| !gaps.contains(row))
                    .filter_map(|(_, item)| item.as_ref().map(|item| item.id.clone()))
                    .collect();
            }
            l.update_selection();
            l.render();
        };
        if whole {
            return choose(self);
        }
        let paths: Vec<String> = (0..total.min(WHOLE_LIMIT))
            .step_by(WHOLE_PAGE)
            .map(|offset| self.list_path(offset, WHOLE_PAGE))
            .collect();
        self.spawn(
            true,
            move |b| paths.iter().map(|path| get_json::<Page>(b, path)).collect::<anyhow::Result<Vec<_>>>(),
            move |l, res| {
                let Ok(pages) = res else { return };
                {
                    let mut st = l.st.borrow_mut();
                    if st.generation != generation {
                        return;
                    }
                    for page in pages {
                        for (i, item) in page.items.into_iter().enumerate() {
                            if let Some(slot) = st.items.get_mut(page.offset + i) {
                                *slot = Some(item);
                            }
                        }
                    }
                }
                choose(l);
            },
        );
    }

    fn select_index(&self, index: usize, extend: bool) {
        let id = {
            let mut st = self.st.borrow_mut();
            let total = st.shown_total();
            if total == 0 {
                return;
            }
            let index = index.min(total - 1);
            let id = st.at_index(index).map(|item| item.id.clone());
            st.select_index = if id.is_none() { Some(index) } else { None };
            id
        };
        self.scroll_into_view(index);
        if let Some(id) = id {
            self.card_clicked(&id, false, extend);
        }
    }

    // ---- keyboard -----------------------------------------------------------------------

    fn key(&self, k: &str, extend: bool) {
        let (at, total, cols, rows) = {
            let st = self.st.borrow();
            let g = Grid::of(st.width, st.scale);
            let at = st.cursor.as_deref().and_then(|id| st.index_of(id)).or(st.select_index);
            (at, st.shown_total(), g.cols, ((st.height / g.stride()).floor() as usize).max(1))
        };
        let go = |by: isize| {
            let to = at.map_or(0, |at| (at as isize + by).clamp(0, total.saturating_sub(1) as isize) as usize);
            self.select_index(to, extend);
        };
        let page = (cols * rows) as isize;
        match k {
            "left" => go(-1),
            "right" => go(1),
            "up" => go(-(cols as isize)),
            "down" => go(cols as isize),
            "pageup" => go(-page),
            "pagedown" => go(page),
            "first" | "home" => self.select_index(0, extend),
            "end" => self.select_index(total.saturating_sub(1), extend),
            "all" => self.select_all(),
            "enter" => self.action("copy", ""),
            "delete" => self.action("delete", ""),
            "space" => self.open_preview(""),
            "edit" => {
                let id = {
                    let st = self.st.borrow();
                    let selected = || st.selected.iter().next().filter(|_| st.selected.len() == 1).cloned();
                    st.preview.as_ref().map(|preview| preview.item.id.clone()).or_else(selected)
                };
                if let Some(id) = id {
                    self.edit(&id);
                }
            }
            "escape" => {
                let searched = {
                    let mut st = self.st.borrow_mut();
                    st.selected.is_empty() && !std::mem::take(&mut st.search).is_empty()
                };
                if searched {
                    if let Some(ui) = self.ui() {
                        ui.global::<LibraryState>().set_search(SharedString::new());
                    }
                    self.reload(true);
                } else {
                    self.clear_selection();
                }
            }
            _ => {}
        }
    }
}

/// First and last card near the viewport (inclusive).
fn visible(st: &State, g: Grid) -> (usize, usize) {
    let row = |y: f32| (y / g.stride()).floor().max(0.0) as usize;
    let first = row(st.scroll_y).saturating_sub(OVERSCAN_ROWS);
    let last = row(st.scroll_y + st.height.max(1.0)) + OVERSCAN_ROWS;
    (first * g.cols, (last + 1) * g.cols - 1)
}

fn place_name(id: &str) -> &'static str {
    match id {
        "favorites" => "Starred",
        "quick_send" => "Quick Send",
        _ => "All",
    }
}

fn unlock_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Touch ID or your password"
    } else if cfg!(windows) {
        "Windows Hello"
    } else {
        "your password"
    }
}

/// The small card of the Send page.
pub(crate) fn load_card_thumbnail(b: &dyn Backend, id: &str, w: u32, h: u32) -> anyhow::Result<Pixels> {
    let bytes = b.get(&format!("/api/shelf/items/{id}/thumb"))?;
    decode_fit(&bytes, w, h, true)
}

/// `CLOUDWIND_LIBRARY_BENCH=1`: print how often the grid moved per second while scrolling (the
/// scroll animation reports once per rendered frame).
mod bench {
    use std::{cell::RefCell, time::Instant};

    thread_local! {
        static STATS: RefCell<Option<(Instant, u32, Instant)>> = const { RefCell::new(None) };
    }

    pub fn frame() {
        if std::env::var_os("CLOUDWIND_LIBRARY_BENCH").is_none() {
            return;
        }
        STATS.with(|s| {
            let mut s = s.borrow_mut();
            let now = Instant::now();
            let (start, frames, last) = s.get_or_insert((now, 0, now));
            if now.duration_since(*last).as_millis() > 250 {
                // idle gap: start a new burst
                *start = now;
                *frames = 0;
            }
            *frames += 1;
            *last = now;
            let secs = now.duration_since(*start).as_secs_f32();
            if *frames % 60 == 0 && secs > 0.0 {
                eprintln!("library scroll: {:.0} frames/s over {:.1}s", *frames as f32 / secs, secs);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_have_one_size_in_whole_pixels() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for width in [420.0, 700.0, 912.0, 1300.0, 2300.0] {
                let g = Grid::of(width, scale);
                assert!(g.card_w >= MIN_CARD_W - 1.0);
                let used = g.card_w * g.cols as f32 + g.gap * (g.cols - 1) as f32;
                assert!(used <= width + 0.01 && used > width - g.cols as f32, "{width} at {scale}: {used}");
                for px in [g.card_w * scale, g.card_h * scale, g.gap * scale] {
                    assert!((px - px.round()).abs() < 0.01, "{width} at {scale}: {px}");
                }
            }
        }
        assert_eq!((Grid::of(100.0, 1.0).cols, Grid::of(912.0, 1.0).cols), (1, 4));
        assert_eq!(Grid::of(700.0, 1.0).content_height(0), 0.0);
    }

    #[test]
    fn deleted_items_leave_no_hole() {
        let item = |id: &str| -> Option<Summary> {
            Some(
                serde_json::from_value(json!({
                    "id": id, "kind": "text", "lane": "clipboard", "created_at": 1, "expires_at": null,
                    "favorite": false, "category": null, "text": id, "size": 1, "link_title": null,
                    "link_description": null, "link_image_kind": null, "has_thumb": false, "mime": null,
                    "source_app": null, "has_icon": false, "source_device": "pc",
                }))
                .unwrap(),
            )
        };
        let mut st = State {
            tab: "history".into(),
            items: vec![item("a"), item("b"), item("c"), None, item("e")],
            total: 5,
            ..Default::default()
        };
        st.removals.push(Removal { ids: vec!["a".into(), "c".into()], place: Some("all".into()), done: None });
        assert_eq!((st.gaps(), st.shown_total()), (vec![0, 2], 3));
        assert_eq!(st.at_index(0).unwrap().id, "b");
        assert!(st.at_index(1).is_none());
        assert_eq!(st.at_index(2).unwrap().id, "e");
        assert_eq!((st.index_of("e"), st.index_of("a")), (Some(2), None));
        st.tab = "cat:x".into();
        assert_eq!(st.shown_total(), 5, "only removed from All");
    }
}
