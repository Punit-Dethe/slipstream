//! Library page controller (WP-D1): loads the shelf from the agent's `/api/shelf/*` API, keeps a
//! virtualized card grid (only rows near the viewport exist as Slint elements), decodes
//! thumbnails at card size on worker threads, follows live changes with a long poll, and turns
//! card / panel / keyboard actions into API calls. The agent does every write (clipboard
//! included, so its self-copy filter applies).
//!
//! Threading: Slint state lives on the UI thread in a thread-local [`Library`]. Network and
//! image work runs on a small worker pool; results come back through a [`Poster`] (the event
//! loop in the app, a manual queue in the screenshot example).

#[path = "library/backend.rs"]
pub(crate) mod backend;
#[path = "library/format.rs"]
mod format;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    io::Cursor,
    rc::Rc,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use serde_json::{json, Value};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
    Timer, VecModel, Weak,
};

pub use backend::{Backend, HttpBackend};
use backend::{error_text, get_json, is_offline, Detail, DeviceDto, Overview, Page, Summary};

use crate::{LibCard, LibDetail, LibOption, LibTab, LibraryState, MainWindow};

/// Runs a closure on the UI thread. Returns `false` once the UI is gone.
pub type Poster = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> bool + Send + Sync>;

/// The app's poster: Slint's event loop.
pub fn event_loop_poster() -> Poster {
    Arc::new(|f| slint::invoke_from_event_loop(f).is_ok())
}

const PAGE: usize = 100;
const GAP: f32 = 12.0;
const MIN_CARD_W: f32 = 196.0;
/// Room on the right of the grid for the scrollbar.
const SCROLLBAR_ROOM: f32 = 10.0;
const OVERSCAN_ROWS: usize = 1;
const THUMB_CACHE: usize = 160;
const CARD_TEXT_CHARS: usize = 420;
/// The detail panel shows at most this much text (copy still gets everything).
const DETAIL_TEXT_CHARS: usize = 100_000;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);

thread_local! {
    static LIB: RefCell<Option<Rc<Library>>> = const { RefCell::new(None) };
}

fn with_lib(f: impl FnOnce(&Rc<Library>)) {
    if let Some(lib) = LIB.with(|l| l.borrow().clone()) {
        f(&lib);
    }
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
                            // Thumbnails: newest request first (what is on screen now).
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
// Image decoding

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Decode and shrink to the target box. `cover`: the result covers the box (cards crop it);
/// otherwise it fits inside (detail preview).
pub(crate) fn decode_fit(bytes: &[u8], max_w: u32, max_h: u32, cover: bool) -> anyhow::Result<Pixels> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode()?;
    let (w, h) = (img.width().max(1) as f32, img.height().max(1) as f32);
    let (fx, fy) = (max_w as f32 / w, max_h as f32 / h);
    let f = if cover { fx.max(fy) } else { fx.min(fy) }.min(1.0);
    let img = if f < 1.0 {
        let tw = ((w * f).ceil() as u32).max(1);
        let th = ((h * f).ceil() as u32).max(1);
        if cover {
            img.thumbnail(tw, th)
        } else {
            img.resize_exact(tw, th, image::imageops::FilterType::CatmullRom)
        }
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok(Pixels::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

// ---------------------------------------------------------------------------------------------
// State

#[derive(Default)]
struct State {
    tab: String,
    type_filter: String,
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

    overview: Overview,

    scroll_y: f32,
    width: f32,
    height: f32,
    scale: f32,

    selected: Option<String>,
    /// Select this index once its page arrives (keyboard moves into unloaded rows, deletes).
    select_index: Option<usize>,
    detail: Option<String>,

    thumbs: HashMap<String, (Option<Image>, u64)>,
    saving: HashSet<String>,
    downloading: HashSet<String>,
    icons: HashMap<String, Option<Image>>,
    icon_order: std::collections::VecDeque<String>,
    thumb_inflight: HashSet<String>,
    icon_inflight: HashSet<String>,
    tick: u64,

}

#[derive(Clone, Copy)]
struct Grid {
    cols: usize,
    card_w: f32,
    card_h: f32,
}

impl Grid {
    fn of(width: f32) -> Self {
        let usable = (width - SCROLLBAR_ROOM).max(MIN_CARD_W);
        let cols = (((usable + GAP) / (MIN_CARD_W + GAP)).floor() as usize).max(1);
        let card_w = (usable - GAP * (cols as f32 - 1.0)) / cols as f32;
        let card_h = (card_w * 0.74).clamp(140.0, 188.0);
        Grid { cols, card_w, card_h }
    }

    fn stride(&self) -> f32 {
        self.card_h + GAP
    }

    fn rows(&self, total: usize) -> usize {
        total.div_ceil(self.cols)
    }

    fn content_height(&self, total: usize) -> f32 {
        let rows = self.rows(total);
        if rows == 0 {
            0.0
        } else {
            rows as f32 * self.stride() - GAP + 16.0
        }
    }
}

pub struct Library {
    window: Weak<MainWindow>,
    backend: Arc<dyn Backend>,
    post: Poster,
    pool: Pool,
    cards: Rc<VecModel<LibCard>>,
    /// Ids whose thumbnails are on (or near) the screen; stale thumbnail jobs skip the work.
    wanted: Arc<Mutex<HashSet<String>>>,
    st: RefCell<State>,
    search_timer: Timer,
    delete_timer: Timer,
    pending_delete: RefCell<Vec<(String, Option<String>)>>,
}

/// Hook the Library page up to `window`. Starts the initial load and the live-update poll.
pub fn install(window: &MainWindow, backend: Arc<dyn Backend>, post: Poster) -> Rc<Library> {
    let lib = Rc::new(Library {
        window: window.as_weak(),
        backend,
        post,
        pool: Pool::new(4),
        cards: Rc::new(VecModel::default()),
        wanted: Arc::default(),
        st: RefCell::new(State {
            tab: "history".into(),
            scale: window.window().scale_factor(),
            loading: true,
            ..Default::default()
        }),
        search_timer: Timer::default(),
        delete_timer: Timer::default(),
        pending_delete: RefCell::default(),
    });
    LIB.with(|l| *l.borrow_mut() = Some(lib.clone()));

    let state = window.global::<LibraryState>();
    state.set_cards(ModelRc::from(lib.cards.clone()));
    state.set_loading(true);
    state.on_viewport_changed(|y, w, h| with_lib(|l| l.viewport(y, w, h)));
    state.on_select_tab(|id| with_lib(|l| l.select_tab(&id)));
    state.on_select_type(|t| with_lib(|l| l.select_type(&t)));
    state.on_search_edited(|text| with_lib(|l| l.search_edited(&text)));
    state.on_card_clicked(|id, _index| with_lib(|l| l.card_clicked(&id)));
    state.on_card_selected(|id| with_lib(|l| l.card_selected(&id)));
    state.on_card_drag(|id| with_lib(|l| l.drag_out(&id)));
    state.on_drop_on_tab(|id, tab| with_lib(|l| {
        if let Some((action, arg)) = resolve_tab_drop(&tab) {
            l.action(action, &id, arg);
        }
    }));
    state.on_action(|name, id, arg| with_lib(|l| l.action(&name, &id, &arg)));
    state.on_key(|k| with_lib(|l| l.key(&k)));
    state.on_undo_delete(|| with_lib(|l| l.undo_delete()));
    state.on_add_category(|name| with_lib(|l| l.add_category(&name)));
    state.on_rename_category(|id, name| with_lib(|l| l.rename_category(&id, &name)));
    state.on_delete_category(|id| with_lib(|l| l.delete_category(&id)));
    state.on_set_category_private(|id, private| with_lib(|l| l.set_category_private(&id, private)));
    state.on_close_detail(|| with_lib(|l| l.close_detail()));
    state.on_load_devices(|| with_lib(|l| l.load_devices()));
    state.on_open_new_clip(|| with_lib(|l| l.open_new_clip()));
    state.on_open_edit_clip(|id| with_lib(|l| l.open_edit_clip(&id)));
    state.on_save_editor(|mode, id, title, body| {
        with_lib(|l| l.save_editor(&mode, &id, &title, &body))
    });
    state.on_cancel_editor(|| with_lib(|l| l.cancel_editor()));

    lib.update_tabs();
    lib.reload(true);
    lib.load_settings();
    lib.start_live_updates();
    lib
}

pub fn refresh_after_reconnect() {
    with_lib(|lib| {
        lib.reload(true);
        lib.load_settings();
    });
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

    fn list_path(&self, page: usize) -> String {
        let st = self.st.borrow();
        format!(
            "/api/shelf/items?tab={}&type={}&q={}&offset={}&limit={PAGE}",
            backend::encode(&st.tab),
            backend::encode(&st.type_filter),
            backend::encode(&st.search),
            page * PAGE
        )
    }

    /// Fetch the result set again. `reset_scroll` for a new filter; live refreshes keep the
    /// position. The current cards stay up until the first new page arrives (no flicker).
    fn reload(&self, reset_scroll: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.generation += 1;
            st.stale = true;
            st.reset_items = reset_scroll;
            st.pending_pages.clear();
            st.loading = true;
            if reset_scroll {
                st.scroll_y = 0.0;
            }
        }
        if reset_scroll {
            self.scroll_to(0.0);
        }
        self.load_overview();
        let (first, last) = self.visible_index_range();
        let pages: Vec<usize> = (first / PAGE..=last.max(first) / PAGE).collect();
        for p in pages {
            self.request_page(p);
        }
        if self.st.borrow().detail.is_some() {
            self.load_detail();
        }
    }

    fn request_page(&self, page: usize) {
        let generation = {
            let mut st = self.st.borrow_mut();
            if !st.pending_pages.insert(page) {
                return;
            }
            st.generation
        };
        let path = self.list_path(page);
        self.spawn(
            true,
            move |b| get_json::<Page>(b, &path),
            move |l, res| l.page_ready(generation, page, res),
        );
    }

    fn page_ready(&self, generation: u64, page: usize, res: anyhow::Result<Page>) {
        {
            let mut st = self.st.borrow_mut();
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
                    }
                    st.total = p.total;
                    st.items.resize(p.total, None);
                    for (i, item) in p.items.into_iter().enumerate() {
                        let index = p.offset + i;
                        if st.items.get(index).and_then(Option::as_ref).is_some_and(|old| {
                            old.id == item.id && old.pending_file && !item.pending_file
                        }) && st.thumbs.get(&item.id).is_some_and(|entry| entry.0.is_none()) {
                            st.thumbs.remove(&item.id);
                        }
                        if let Some(slot) = st.items.get_mut(index) {
                            *slot = Some(item);
                        }
                    }
                    st.loading = !st.pending_pages.is_empty() && st.items.iter().all(Option::is_none);
                    st.offline = false;
                    st.storage_error = None;
                    if let Some(i) = st.select_index {
                        if let Some(Some(s)) = st.items.get(i.min(st.total.saturating_sub(1))) {
                            st.selected = Some(s.id.clone());
                            st.select_index = None;
                        } else if st.total == 0 {
                            st.select_index = None;
                        }
                    }
                }
                Err(e) => {
                    st.loading = false;
                    st.offline = is_offline(&e);
                    if st.offline {
                        st.storage_error = None;
                        st.items.clear();
                        st.total = 0;
                        st.stale = false;
                    } else {
                        st.storage_error = Some(error_text(&e));
                        st.stale = false;
                    }
                }
            }
        }
        self.after_selection_change(false);
        self.update_health_banner();
        self.render();
        self.update_empty();
    }

    fn load_overview(&self) {
        self.spawn(
            true,
            |b| get_json::<Overview>(b, "/api/shelf/overview"),
            |l, res| {
                if let Ok(ov) = res {
                    let deleted_tab = {
                        let mut st = l.st.borrow_mut();
                        st.overview = ov;
                        st.overview.available
                            && st.tab.strip_prefix("cat:").is_some_and(|id| {
                                !st.overview.categories.iter().any(|c| c.id == id)
                            })
                    };
                    if deleted_tab {
                        l.select_tab("history");
                    }
                    l.update_health_banner();
                    l.update_tabs();
                    l.update_category_options();
                    l.update_empty();
                }
            },
        );
    }

    fn update_health_banner(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let (banner, is_error) = if st.offline {
            (String::new(), false)
        } else if let Some(health) = st.overview.storage_health.as_ref() {
            match health.banner_text() {
                Some(text) => (text, !health.is_ok()),
                None => match &st.storage_error {
                    Some(err) => (format!("Couldn't read Shelf storage: {err}"), true),
                    None => (String::new(), false),
                },
            }
        } else if let Some(err) = &st.storage_error {
            (format!("Couldn't read Shelf storage: {err}"), true)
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
                                let offline = is_offline(&e);
                                if !post(Box::new(move || with_lib(|l| l.set_offline(offline)))) {
                                    return;
                                }
                            }
                            std::thread::sleep(Duration::from_secs(2));
                        }
                    }
                }
            });
    }

    fn set_offline(&self, offline: bool) {
        if !offline {
            return;
        }
        {
            let mut st = self.st.borrow_mut();
            st.offline = true;
            st.loading = false;
            st.items.clear();
            st.total = 0;
        }
        self.close_detail();
        self.update_health_banner();
        self.render();
        self.update_empty();
    }

    // ---- grid ---------------------------------------------------------------------------

    /// Update the display scale factor after the window moves between monitors of different DPI.
    /// Evicts cached thumbnails when moving to a higher-DPI monitor so cards re-decode crisp.
    pub fn set_scale(&self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let changed = {
            let mut st = self.st.borrow_mut();
            if (st.scale - scale).abs() < 0.01 {
                false
            } else {
                let upscaled = scale > st.scale + 0.05;
                st.scale = scale;
                if upscaled {
                    st.thumbs.clear();
                    st.thumb_inflight.clear();
                }
                true
            }
        };
        if changed {
            self.render();
        }
    }

    fn viewport(&self, y: f32, w: f32, h: f32) {
        bench::frame();
        let scale = self.ui().map_or(1.0, |ui| ui.window().scale_factor());
        {
            let mut st = self.st.borrow_mut();
            st.scroll_y = y;
            st.width = w;
            st.height = h;
            st.scale = scale;
        }
        self.render();
    }

    fn grid(&self) -> Grid {
        Grid::of(self.st.borrow().width)
    }

    /// First and last item index of the rows near the viewport (inclusive).
    fn visible_index_range(&self) -> (usize, usize) {
        let st = self.st.borrow();
        let g = Grid::of(st.width);
        let first_row = ((st.scroll_y / g.stride()).floor().max(0.0) as usize).saturating_sub(OVERSCAN_ROWS);
        let last_row = ((st.scroll_y + st.height.max(1.0)) / g.stride()).floor().max(0.0) as usize + OVERSCAN_ROWS;
        (first_row * g.cols, (last_row + 1) * g.cols - 1)
    }

    /// Rebuild the visible card slots. Slots are a ring keyed by `index % slot_count`, so a
    /// scroll by one row only rewrites that row's slots.
    fn render(&self) {
        let Some(ui) = self.ui() else { return };
        let state = ui.global::<LibraryState>();
        let (first, last) = self.visible_index_range();
        let g = self.grid();
        let mut missing_pages = Vec::new();
        let mut thumbs_needed = Vec::new();
        let mut icons_needed = Vec::new();
        let (thumb_px, stale) = {
            let mut st = self.st.borrow_mut();
            if st.width <= 0.0 {
                return;
            }
            state.set_content_height(g.content_height(st.total));
            state.set_total(st.total as i32);
            state.set_loading(st.loading);
            state.set_offline(st.offline);

            let window_rows = (st.height / g.stride()).ceil() as usize + 1 + 2 * OVERSCAN_ROWS;
            let slot_count = window_rows * g.cols;
            if self.cards.row_count() != slot_count {
                self.cards.set_vec(vec![LibCard::default(); slot_count]);
            }
            let last = last.min(st.total.saturating_sub(1));
            let range = if st.total == 0 { 0..0 } else { first..last + 1 };
            let mut used = vec![false; slot_count];
            let mut wanted = HashSet::new();
            let now = now_secs();
            st.tick += 1;
            let tick = st.tick;
            let thumb_px = ((g.card_w * st.scale).ceil() as u32, (g.card_h * st.scale).ceil() as u32);
            for idx in range {
                let slot = idx % slot_count;
                used[slot] = true;
                let row = idx / g.cols;
                let col = idx % g.cols;
                let x = col as f32 * (g.card_w + GAP);
                let y = row as f32 * g.stride();
                let card = match st.items.get(idx).cloned().flatten() {
                    Some(s) => {
                        if s.has_thumb {
                            wanted.insert(s.id.clone());
                            match st.thumbs.get_mut(&s.id) {
                                Some(entry) => entry.1 = tick,
                                None => {
                                    if !st.thumb_inflight.contains(&s.id) {
                                        thumbs_needed.push(s.id.clone());
                                    }
                                }
                            }
                        }
                        if let Some(app) = s.icon_cache_key() {
                            if !st.icons.contains_key(&app) && st.icon_inflight.insert(app.clone()) {
                                icons_needed.push((app, s.id.clone()));
                            }
                        }
                        let selected = st.selected.as_deref() == Some(s.id.as_str());
                        card_for(&s, idx, &st, now, selected)
                    }
                    None => {
                        let page = idx / PAGE;
                        if !st.pending_pages.contains(&page) && !missing_pages.contains(&page) {
                            missing_pages.push(page);
                        }
                        LibCard { index: idx as i32, ..Default::default() }
                    }
                };
                let card = LibCard { x: x.into(), y: y.into(), w: g.card_w.into(), h: g.card_h.into(), ..card };
                if self.cards.row_data(slot).as_ref() != Some(&card) {
                    self.cards.set_row_data(slot, card);
                }
            }
            for (slot, used) in used.into_iter().enumerate() {
                if !used && self.cards.row_data(slot).is_some_and(|c| c.w > 0.0) {
                    self.cards.set_row_data(slot, LibCard::default());
                }
            }
            *self.wanted.lock().unwrap_or_else(|e| e.into_inner()) = wanted;
            st.thumb_inflight.extend(thumbs_needed.iter().cloned());
            (thumb_px, st.stale)
        };
        for id in thumbs_needed {
            self.request_thumb(id, thumb_px);
        }
        for (app, id) in icons_needed {
            self.request_icon(app, id);
        }
        if !stale {
            for page in missing_pages {
                self.request_page(page);
            }
        }
    }

    fn request_thumb(&self, id: String, (w, h): (u32, u32)) {
        let wanted = self.wanted.clone();
        let id2 = id.clone();
        self.spawn(
            false,
            move |b| {
                if !wanted.lock().unwrap_or_else(|e| e.into_inner()).contains(&id2) {
                    return None; // scrolled away before we got to it
                }
                Some(load_card_thumbnail(b, &id2, w, h))
            },
            move |l, res| l.thumb_ready(id, res),
        );
    }

    fn thumb_ready(&self, id: String, res: Option<anyhow::Result<Pixels>>) {
        {
            let mut st = self.st.borrow_mut();
            st.thumb_inflight.remove(&id);
            let Some(res) = res else { return };
            let tick = st.tick;
            st.thumbs.insert(id, (res.ok().map(Image::from_rgba8), tick));
            if st.thumbs.len() > THUMB_CACHE {
                let wanted = self.wanted.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let mut by_age: Vec<(u64, String)> = st
                    .thumbs
                    .iter()
                    .filter(|(k, _)| !wanted.contains(*k))
                    .map(|(k, v)| (v.1, k.clone()))
                    .collect();
                by_age.sort();
                let excess = st.thumbs.len() - THUMB_CACHE;
                for (_, k) in by_age.into_iter().take(excess) {
                    st.thumbs.remove(&k);
                }
            }
        }
        self.render();
    }

    fn request_icon(&self, app: String, id: String) {
        self.spawn(
            false,
            move |b| b.get(&format!("/api/shelf/items/{id}/icon")).and_then(|bytes| decode_fit(&bytes, 64, 64, false)),
            move |l, res| {
                {
                    let mut st = l.st.borrow_mut();
                    st.icon_inflight.remove(&app);
                    // Keep a bounded set of recently loaded icons, including failed decodes.
                    const MAX_ICONS: usize = 128;
                    if st.icons.len() == MAX_ICONS {
                        if let Some(oldest) = st.icon_order.pop_front() {
                            st.icons.remove(&oldest);
                        }
                    }
                    st.icon_order.push_back(app.clone());
                    st.icons.insert(app, res.ok().map(Image::from_rgba8));
                }
                l.render();
                l.refresh_detail_icon();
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

    fn scroll_into_view(&self, idx: usize) {
        let g = self.grid();
        let (top, height) = {
            let st = self.st.borrow();
            (st.scroll_y, st.height)
        };
        let y = (idx / g.cols) as f32 * g.stride();
        if y < top {
            self.scroll_to(y);
        } else if y + g.card_h > top + height {
            self.scroll_to(y + g.card_h - height + 8.0);
        }
    }

    // ---- tabs, filters, search ----------------------------------------------------------

    fn update_tabs(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let c = &st.overview.counts;
        let mut tabs = vec![
            tab("history", "All", c.history, &st.tab, false),
            tab("favorites", "Favorites", c.favorites, &st.tab, false),
            tab("quick_send", "Quick Send", c.quick_send, &st.tab, false),
        ];
        for cat in &st.overview.categories {
            tabs.push(LibTab {
                private: !cat.shared,
                ..tab(&format!("cat:{}", cat.id), &cat.name, cat.count, &st.tab, true)
            });
        }
        let state = ui.global::<LibraryState>();
        state.set_tabs(ModelRc::new(VecModel::from(tabs)));
        state.set_type_filter(st.type_filter.clone().into());
    }

    fn select_tab(&self, id: &str) {
        if self.st.borrow().tab == id {
            return;
        }
        self.st.borrow_mut().tab = id.to_owned();
        if let Some(id) = id.strip_prefix("cat:") {
            let path = format!("/api/shelf/categories/{id}/prioritize");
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

    fn search_edited(&self, text: &str) {
        self.st.borrow_mut().search = text.to_owned();
        self.search_timer.start(slint::TimerMode::SingleShot, SEARCH_DEBOUNCE, || {
            with_lib(|l| l.reload(true));
        });
    }

    fn update_empty(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let unhealthy = st
            .overview
            .storage_health
            .as_ref()
            .filter(|h| !h.is_ok());
        let (title, body) = if st.offline {
            ("Slipstream isn't running", "Start Slipstream. This window reconnects on its own.".to_owned())
        } else if let Some(health) = unhealthy {
            let title = match health.kind.as_str() {
                "read_only_or_locked" => "Shelf storage is locked or read-only",
                "disk_full" => "Disk is full",
                "corrupt" => "Shelf database is unreadable",
                "newer_schema" => "Update Slipstream",
                _ => "Shelf storage unavailable",
            };
            (title, health.banner_text().unwrap_or_default())
        } else if !st.overview.available || st.storage_error.is_some() {
            (
                "Couldn't read Shelf storage",
                st.storage_error
                    .clone()
                    .unwrap_or_else(|| "Slipstream couldn't read the shelf database. Your items were not deleted.".to_owned()),
            )
        } else if !st.search.trim().is_empty() {
            ("No matches", format!("Nothing you copied matches \u{201c}{}\u{201d}.", st.search.trim()))
        } else if !st.type_filter.is_empty() {
            ("Nothing of this type here", "Try another type or tab.".to_owned())
        } else {
            match st.tab.as_str() {
                "history" if st.capture_off => (
                    "Clipboard history is off",
                    "Turn on clipboard history in Settings to keep what you copy.".to_owned(),
                ),
                "history" | "all" => (
                    "Nothing copied yet",
                    "Copy something and it shows up here.".to_owned(),
                ),
                "favorites" => (
                    "No favorites yet",
                    "Star an item to keep it here.".to_owned(),
                ),
                "quick_send" => (
                    "Nothing from your devices",
                    "Items sent from your devices land here.".to_owned(),
                ),
                _ => (
                    "This category is empty",
                    "Right-click an item and choose Categories.".to_owned(),
                ),
            }
        };
        let state = ui.global::<LibraryState>();
        state.set_empty_title(title.into());
        state.set_empty_body(body.into());
    }

    // ---- selection and detail -----------------------------------------------------------

    fn index_of(&self, id: &str) -> Option<usize> {
        self.st.borrow().items.iter().position(|s| s.as_ref().is_some_and(|s| s.id == id))
    }

    fn summary(&self, id: &str) -> Option<Summary> {
        self.st.borrow().items.iter().flatten().find(|s| s.id == id).cloned()
    }

    fn download_pending(&self, id: &str, copy: bool) -> bool {
        if !self.summary(id).is_some_and(|item| item.pending_file) {
            return false;
        }
        let verb = if copy { "copy" } else { "download" };
        let path = format!("/api/shelf/items/{id}/{verb}");
        let id = id.to_owned();
        if !copy && self.st.borrow().downloading.contains(&id) {
            return true;
        }
        self.st.borrow_mut().downloading.insert(id.clone());
        self.render();
        self.spawn(
            true,
            move |b| b.post(&path, &json!({})),
            move |l, result| {
                l.st.borrow_mut().downloading.remove(&id);
                let open = l.st.borrow().detail.as_deref() == Some(id.as_str());
                match result {
                    Ok(bytes) if copy => {
                        if serde_json::from_slice::<Value>(&bytes)
                            .is_ok_and(|v| v["copied"] == true)
                        {
                            l.toast("File ready. Paste it");
                        }
                    }
                    Err(_) if copy || open => l.error_toast("File unavailable. Check your other devices."),
                    _ => {}
                }
                if open {
                    l.load_detail();
                }
                l.render();
            },
        );
        true
    }

    fn card_clicked(&self, id: &str) {
        self.st.borrow_mut().selected = Some(id.to_owned());
        self.open_detail(id);
        self.after_selection_change(false);
        self.render();
    }

    fn card_selected(&self, id: &str) {
        self.st.borrow_mut().selected = Some(id.to_owned());
        self.download_pending(id, false);
        self.after_selection_change(true);
        self.render();
    }

    fn select_index(&self, idx: usize) {
        let total = self.st.borrow().total;
        if total == 0 {
            return;
        }
        let idx = idx.min(total - 1);
        let id = self.st.borrow().items.get(idx).cloned().flatten().map(|s| s.id);
        {
            let mut st = self.st.borrow_mut();
            match &id {
                Some(id) => {
                    st.selected = Some(id.clone());
                    st.select_index = None;
                }
                None => st.select_index = Some(idx),
            }
        }
        self.scroll_into_view(idx);
        if let Some(id) = id {
            self.download_pending(&id, false);
        }
        self.after_selection_change(true);
        self.render();
    }

    /// Keep the panel and the category check marks in step with the selection.
    fn after_selection_change(&self, follow_panel: bool) {
        let (selected, detail) = {
            let st = self.st.borrow();
            (st.selected.clone(), st.detail.clone())
        };
        if follow_panel && detail.is_some() {
            if let Some(id) = &selected {
                if detail.as_deref() != Some(id.as_str()) {
                    self.open_detail(id);
                }
            }
        }
        self.update_category_options();
    }

    fn update_category_options(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let selected_item = st
            .selected
            .as_ref()
            .and_then(|id| st.items.iter().flatten().find(|s| &s.id == id));
        let has_any = selected_item.is_some_and(|s| !s.categories.is_empty() || s.category.is_some());
        let has_cat = |cid: &str| {
            selected_item.is_some_and(|s| {
                s.categories.iter().any(|c| c == cid) || s.category.as_deref() == Some(cid)
            })
        };
        let mut opts = vec![LibOption {
            id: "".into(),
            label: "None (All)".into(),
            detail: "".into(),
            enabled: true,
            checked: !has_any,
        }];
        for c in &st.overview.categories {
            opts.push(LibOption {
                id: c.id.clone().into(),
                label: c.name.clone().into(),
                detail: c.count.to_string().into(),
                enabled: true,
                checked: has_cat(&c.id),
            });
        }
        ui.global::<LibraryState>().set_categories(ModelRc::new(VecModel::from(opts)));
        if let Some(d) = &st.detail {
            let names: Vec<String> = st
                .items
                .iter()
                .flatten()
                .find(|s| &s.id == d)
                .map(|s| {
                    let mut ids = s.categories.clone();
                    if let Some(primary) = &s.category {
                        if !ids.iter().any(|c| c == primary) {
                            ids.insert(0, primary.clone());
                        }
                    }
                    ids.into_iter()
                        .filter_map(|cid| {
                            st.overview
                                .categories
                                .iter()
                                .find(|x| x.id == cid)
                                .map(|x| x.name.clone())
                        })
                        .collect()
                })
                .unwrap_or_default();
            let name = if names.is_empty() {
                "No category".into()
            } else {
                names.join(", ")
            };
            let state = ui.global::<LibraryState>();
            let mut detail = state.get_detail();
            if detail.id.as_str() == d {
                detail.category_name = name.into();
                state.set_detail(detail);
            }
        }
    }

    fn open_detail(&self, id: &str) {
        let Some(ui) = self.ui() else { return };
        let summary = self.summary(id);
        self.st.borrow_mut().detail = Some(id.to_owned());
        self.download_pending(id, false);
        let state = ui.global::<LibraryState>();
        if let Some(s) = summary {
            let st = self.st.borrow();
            state.set_detail(detail_from(&s, None, &st));
        }
        state.set_detail_open(true);
        self.load_detail();
    }

    fn load_detail(&self) {
        let Some(id) = self.st.borrow().detail.clone() else { return };
        let path = format!("/api/shelf/items/{id}");
        self.spawn(true, move |b| get_json::<Detail>(b, &path), move |l, res| l.detail_ready(&id, res));
    }

    fn detail_ready(&self, id: &str, res: anyhow::Result<Detail>) {
        if self.st.borrow().detail.as_deref() != Some(id) {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let d = match res {
            Ok(d) => d,
            Err(e) => {
                if e.downcast_ref::<backend::ApiError>().is_some_and(|a| a.status == 404) {
                    self.close_detail();
                }
                return;
            }
        };
        let state = ui.global::<LibraryState>();
        let keep_preview = state.get_detail();
        let mut detail = {
            let st = self.st.borrow();
            detail_from(&d.summary, Some(&d), &st)
        };
        if keep_preview.id.as_str() == id
            && keep_preview.has_preview
            && keep_preview.pending_file == detail.pending_file
        {
            detail.has_preview = true;
            detail.preview = keep_preview.preview;
        }
        if keep_preview.id.as_str() == id && keep_preview.secret_concealed && keep_preview.secret_revealed {
            detail.secret_revealed = true;
            detail.body = keep_preview.body;
        }
        let preview_path = match d.summary.kind.as_str() {
            "image" => Some("preview"),
            "video" | "file" if d.summary.has_thumb => Some("thumb"),
            "link" if d.summary.has_thumb => Some("preview"),
            _ => None,
        };
        state.set_detail(detail);
        self.update_category_options();
        if let Some(which) = preview_path.filter(|_| {
            !keep_preview.has_preview
                || keep_preview.id.as_str() != id
                || keep_preview.pending_file != d.summary.pending_file
        }) {
            let scale = self.st.borrow().scale;
            let (w, h) = ((380.0 * scale) as u32, (360.0 * scale) as u32);
            let path = format!("/api/shelf/items/{id}/{which}");
            let cover = d.summary.kind == "link";
            let id = id.to_owned();
            self.spawn(
                true,
                move |b| b.get(&path).and_then(|bytes| decode_fit(&bytes, w, h, cover)),
                move |l, res| {
                    let Ok(px) = res else { return };
                    if l.st.borrow().detail.as_deref() != Some(id.as_str()) {
                        return;
                    }
                    if let Some(ui) = l.ui() {
                        let state = ui.global::<LibraryState>();
                        let mut detail = state.get_detail();
                        detail.has_preview = true;
                        detail.preview = Image::from_rgba8(px);
                        state.set_detail(detail);
                    }
                },
            );
        }
    }

    fn refresh_detail_icon(&self) {
        let Some(ui) = self.ui() else { return };
        let state = ui.global::<LibraryState>();
        let mut detail = state.get_detail();
        if detail.has_icon {
            return;
        }
        let st = self.st.borrow();
        let icon = st
            .detail
            .as_ref()
            .and_then(|id| st.items.iter().flatten().find(|s| &s.id == id))
            .and_then(Summary::icon_cache_key)
            .and_then(|app| st.icons.get(&app).cloned().flatten());
        if let Some(icon) = icon {
            detail.has_icon = true;
            detail.icon = icon;
            state.set_detail(detail);
        }
    }

    fn close_detail(&self) {
        self.st.borrow_mut().detail = None;
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_detail_open(false);
            state.set_detail(LibDetail::default());
        }
    }

    // ---- keyboard -----------------------------------------------------------------------

    fn key(&self, k: &str) {
        let (selected_idx, total, cols, rows_visible) = {
            let st = self.st.borrow();
            let g = Grid::of(st.width);
            let idx = st
                .selected
                .as_ref()
                .and_then(|id| st.items.iter().position(|s| s.as_ref().is_some_and(|s| &s.id == id)))
                .or(st.select_index);
            (idx, st.total, g.cols, ((st.height / g.stride()).floor() as usize).max(1))
        };
        let selected_id = self.st.borrow().selected.clone();
        let target = |delta: isize| -> usize {
            match selected_idx {
                None => 0,
                Some(i) => (i as isize + delta).clamp(0, total.saturating_sub(1) as isize) as usize,
            }
        };
        match k {
            "escape" => {
                if self.st.borrow().detail.is_some() {
                    self.close_detail();
                } else if !self.st.borrow().search.is_empty() {
                    self.st.borrow_mut().search.clear();
                    if let Some(ui) = self.ui() {
                        ui.global::<LibraryState>().set_search(SharedString::new());
                    }
                    self.reload(true);
                } else {
                    self.st.borrow_mut().selected = None;
                    self.render();
                }
            }
            "enter" => {
                if let Some(id) = selected_id {
                    self.action("copy", &id, "");
                }
            }
            "delete" => {
                if let Some(id) = selected_id {
                    self.action("delete", &id, "");
                }
            }
            "first" => self.select_index(0),
            "left" => self.select_index(target(-1)),
            "right" => self.select_index(target(1)),
            "up" => self.select_index(target(-(cols as isize))),
            "down" => self.select_index(target(cols as isize)),
            "pageup" => self.select_index(target(-((cols * rows_visible) as isize))),
            "pagedown" => self.select_index(target((cols * rows_visible) as isize)),
            "home" => self.select_index(0),
            "end" => self.select_index(total.saturating_sub(1)),
            _ => {}
        }
    }

    // ---- actions ------------------------------------------------------------------------

    fn toast(&self, text: impl Into<SharedString>) {
        crate::notifications::show(&self.window, text, false);
    }

    fn error_toast(&self, text: impl Into<SharedString>) {
        crate::notifications::show(&self.window, text, true);
    }

    /// POST an item action; toast `ok_text` (or the error) and refresh the list on success.
    fn post_item(&self, id: &str, verb: &str, body: Value, ok_text: Option<String>, refresh: bool) {
        let path = format!("/api/shelf/items/{id}/{verb}");
        self.spawn(
            true,
            move |b| b.post(&path, &body),
            move |l, res| match res {
                Ok(_) => {
                    if let Some(t) = ok_text {
                        l.toast(t);
                    }
                    if refresh {
                        l.reload(false);
                    }
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn queue_delete(&self, id: &str, place: Option<&str>) {
        let mut pending = self.pending_delete.borrow_mut();
        let action = (id.to_owned(), place.map(str::to_owned));
        if !pending.contains(&action) {
            pending.push(action);
        }
        drop(pending);
        if let Some(window) = self.ui() {
            window.global::<LibraryState>().set_delete_pending(true);
        }
        self.delete_timer
            .start(slint::TimerMode::SingleShot, Duration::from_secs(5), || {
                with_lib(|library| {
                    let pending = std::mem::take(&mut *library.pending_delete.borrow_mut());
                    if let Some(window) = library.ui() {
                        window.global::<LibraryState>().set_delete_pending(false);
                    }
                    for (id, place) in pending {
                        library.post_item(
                            &id,
                            "delete",
                            json!({ "place": place }),
                            Some("Deleted".into()),
                            true,
                        );
                    }
                });
            });
    }

    fn undo_delete(&self) {
        let mut pending = self.pending_delete.borrow_mut();
        pending.pop();
        if pending.is_empty() {
            self.delete_timer.stop();
            if let Some(window) = self.ui() {
                window.global::<LibraryState>().set_delete_pending(false);
            }
        }
    }

    fn save_item(&self, id: &str) {
        if self.summary(id).is_some_and(|item| item.exported)
            || !self.st.borrow_mut().saving.insert(id.to_owned())
        {
            return;
        }
        self.render();
        self.refresh_save_state(id, "saving");
        let id = id.to_owned();
        let path = format!("/api/shelf/items/{id}/save");
        self.spawn(true, move |b| b.post_export(&path, &json!({})), move |lib, result| {
            lib.st.borrow_mut().saving.remove(&id);
            match result {
                Ok(_) => {
                    lib.set_local(&id, |item| item.exported = true);
                    lib.refresh_save_state(&id, "saved");
                }
                Err(err) => {
                    lib.error_toast(error_text(&err));
                    lib.refresh_save_state(&id, "");
                }
            }
            lib.render();
        });
    }

    fn refresh_save_state(&self, id: &str, status: &str) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            let mut detail = state.get_detail();
            if detail.id == id {
                detail.save_state = status.into();
                state.set_detail(detail);
            }
        }
    }

    fn open_new_clip(&self) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_editor_mode("new".into());
            state.set_editor_item_id("".into());
            state.set_editor_title("".into());
            state.set_editor_body("".into());
            state.set_editor_open(true);
        }
    }

    fn cancel_editor(&self) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_editor_open(false);
        }
    }

    fn open_edit_clip(&self, id: &str) {
        let Some(summary) = self.summary(id) else {
            return;
        };
        let is_text = !summary.secret_concealed && matches!(summary.kind.as_str(), "text" | "code");
        let title = summary.custom_title.clone().unwrap_or_default();
        if !is_text {
            if let Some(ui) = self.ui() {
                let state = ui.global::<LibraryState>();
                state.set_editor_mode("rename".into());
                state.set_editor_item_id(id.into());
                state.set_editor_title(title.into());
                state.set_editor_body("".into());
                state.set_editor_open(true);
            }
            return;
        }
        let id_for_fetch = id.to_owned();
        let id_for_done = id.to_owned();
        let fallback_body = summary.text.clone();
        self.spawn(
            true,
            move |b| {
                backend::get_json::<Detail>(
                    b,
                    &format!("/api/shelf/items/{}", backend::encode(&id_for_fetch)),
                )
            },
            move |lib, res| {
                let (t, body) = match res {
                    Ok(detail) => (
                        detail.summary.custom_title.unwrap_or(title),
                        detail.full_text,
                    ),
                    Err(_) => (title, fallback_body),
                };
                if let Some(ui) = lib.ui() {
                    let state = ui.global::<LibraryState>();
                    state.set_editor_mode("edit".into());
                    state.set_editor_item_id(id_for_done.into());
                    state.set_editor_title(t.into());
                    state.set_editor_body(body.into());
                    state.set_editor_open(true);
                }
            },
        );
    }

    fn copy_secret(&self, id: &str) {
        let path = format!("/api/shelf/items/{id}/copy");
        self.spawn(
            true,
            move |b| b.post_export(&path, &json!({})),
            move |l, res| match res {
                Ok(_) => l.toast("Copied secret"),
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn save_editor(&self, mode: &str, id: &str, title: &str, body: &str) {
        let trimmed_title = title.trim();
        let title_val = if trimmed_title.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(trimmed_title.to_owned())
        };
        match mode {
            "new" => {
                if body.trim().is_empty() {
                    self.error_toast("Clip text cannot be empty");
                    return;
                }
                let category = self
                    .st
                    .borrow()
                    .tab
                    .strip_prefix("cat:")
                    .map(str::to_owned);
                let payload = json!({
                    "text": body,
                    "custom_title": title_val,
                    "category": category,
                });
                self.cancel_editor();
                self.spawn(
                    true,
                    move |b| b.post("/api/shelf/items", &payload).map(|_| ()),
                    move |lib, res| match res {
                        Ok(()) => {
                            lib.toast("Clip saved");
                            lib.reload(false);
                        }
                        Err(e) => lib.error_toast(error_text(&e)),
                    },
                );
            }
            "edit" | "rename" => {
                if id.is_empty() {
                    return;
                }
                if mode == "edit" && body.trim().is_empty() {
                    self.error_toast("Clip text cannot be empty");
                    return;
                }
                let payload = if mode == "edit" {
                    json!({ "text": body, "custom_title": title_val })
                } else {
                    json!({ "custom_title": title_val })
                };
                let id_owned = id.to_owned();
                let toast_msg = if mode == "edit" {
                    "Clip updated"
                } else {
                    "Title updated"
                };
                self.cancel_editor();
                self.spawn(
                    true,
                    move |b| {
                        let path = format!("/api/shelf/items/{}/update", backend::encode(&id_owned));
                        b.post(&path, &payload)
                            .and_then(|bytes| Ok(serde_json::from_slice::<Detail>(&bytes)?))
                    },
                    move |lib, res| match res {
                        Ok(updated) => {
                            let id = updated.summary.id.clone();
                            lib.set_local(&id, |s| *s = updated.summary.clone());
                            if lib.st.borrow().detail.as_deref() == Some(id.as_str()) {
                                if let Some(ui) = lib.ui() {
                                    let st = lib.st.borrow();
                                    ui.global::<LibraryState>()
                                        .set_detail(detail_from(&updated.summary, Some(&updated), &st));
                                }
                            }
                            lib.toast(toast_msg);
                            lib.reload(false);
                        }
                        Err(e) => lib.error_toast(error_text(&e)),
                    },
                );
            }
            _ => {}
        }
    }

    fn reveal_secret(&self, id: &str) {
        let item_id = id.to_owned();
        let path = format!("/api/shelf/items/{id}/reveal-secret");
        self.spawn(
            true,
            move |b| {
                let raw = b.post_export(&path, &json!({}))?;
                #[derive(serde::Deserialize)]
                struct Revealed {
                    text: String,
                }
                Ok::<String, anyhow::Error>(serde_json::from_slice::<Revealed>(&raw)?.text)
            },
            move |l, res| match res {
                Ok(text) => {
                    if l.st.borrow().detail.as_deref() != Some(item_id.as_str()) {
                        return;
                    }
                    if let Some(ui) = l.ui() {
                        let state = ui.global::<LibraryState>();
                        let mut detail = state.get_detail();
                        if detail.id.as_str() == item_id && detail.secret_concealed {
                            detail.body = text.into();
                            detail.secret_revealed = true;
                            state.set_detail(detail);
                        }
                    }
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn hide_secret(&self, id: &str) {
        self.post_item(id, "lock", json!({}), None, true);
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            let mut detail = state.get_detail();
            if detail.id.as_str() == id && detail.secret_concealed {
                detail.body = SharedString::new();
                detail.secret_revealed = false;
                state.set_detail(detail);
            }
        }
    }

    fn action(&self, name: &str, id: &str, arg: &str) {
        if id.is_empty() {
            return;
        }
        let is_concealed = self.summary(id).is_some_and(|s| s.secret_concealed)
            || self.ui().is_some_and(|ui| {
                let d = ui.global::<LibraryState>().get_detail();
                d.id.as_str() == id && d.secret_concealed
            });
        match name {
            "copy" => {
                if self.download_pending(id, true) {
                    return;
                }
                if is_concealed {
                    self.copy_secret(id);
                } else {
                    self.post_item(id, "copy", json!({}), Some("Copied".into()), false);
                }
            }
            "reveal-secret" => self.reveal_secret(id),
            "hide-secret" => self.hide_secret(id),
            // Protect seals a plain item; Unprotect verifies (Windows Hello / Touch ID /
            // polkit, or the item's 60 s window) in the agent before restoring it.
            "protect" if !is_concealed => {
                self.post_item(id, "protect", json!({}), Some("Protected".into()), true);
            }
            "unprotect" if is_concealed => {
                self.post_item(id, "unprotect", json!({}), Some("Unprotected".into()), true);
            }
            "open" => {
                if is_concealed {
                    self.copy_secret(id);
                } else {
                    self.post_item(id, "open", json!({}), None, false);
                }
            }
            "reveal" => {
                if !is_concealed {
                    self.post_item(id, "reveal", json!({}), None, false);
                }
            }
            "save" => self.save_item(id),
            "promote" => self.post_item(id, "promote", json!({}), Some("Saved to All".into()), true),
            "favorite" | "unfavorite" => {
                if self.summary(id).is_some_and(|item| item.lane == "quick_send") {
                    return;
                }
                let on = name == "favorite";
                self.set_local(id, |s| s.favorite = on);
                self.post_item(id, "favorite", json!({ "favorite": on }), None, true);
            }
            "delete" | "delete-everywhere" => {
                if self
                    .summary(id)
                    .is_some_and(|item| item.lane != "quick_send" && item.favorite)
                {
                    self.error_toast("Unstar this item before deleting it");
                    return;
                }
                if is_concealed && self.summary(id).is_some_and(|s| !s.secret_unlocked) {
                    self.error_toast("Unlock this secret before deleting it");
                    return;
                }
                let idx = self.index_of(id);
                {
                    let mut st = self.st.borrow_mut();
                    if st.selected.as_deref() == Some(id) {
                        st.selected = None;
                        st.select_index = idx;
                    }
                }
                if self.st.borrow().detail.as_deref() == Some(id) {
                    self.close_detail();
                }
                let tab = self.st.borrow().tab.clone();
                let place = if name == "delete-everywhere" {
                    None
                } else if tab == "history" {
                    Some("all")
                } else {
                    tab.strip_prefix("cat:")
                };
                self.queue_delete(id, place);
            }
            "add_cat" => {
                if arg.is_empty() {
                    return;
                }
                let name = self
                    .st
                    .borrow()
                    .overview
                    .categories
                    .iter()
                    .find(|c| c.id == arg)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| "category".into());
                self.post_item(
                    id,
                    "category",
                    json!({ "add": arg }),
                    Some(format!("Added to {name}")),
                    true,
                );
            }
            "move" => {
                if arg.is_empty() {
                    self.post_item(
                        id,
                        "category",
                        json!({ "category": Value::Null }),
                        Some("Removed from categories".into()),
                        true,
                    );
                    return;
                }
                let (name, already_in) = {
                    let st = self.st.borrow();
                    let name = st
                        .overview
                        .categories
                        .iter()
                        .find(|c| c.id == arg)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "category".into());
                    let already_in = st
                        .items
                        .iter()
                        .flatten()
                        .find(|s| s.id == id)
                        .is_some_and(|s| {
                            s.categories.iter().any(|c| c == arg)
                                || s.category.as_deref() == Some(arg)
                        });
                    (name, already_in)
                };
                if already_in {
                    self.post_item(
                        id,
                        "category",
                        json!({ "remove": arg }),
                        Some(format!("Removed from {name}")),
                        true,
                    );
                } else {
                    self.post_item(
                        id,
                        "category",
                        json!({ "add": arg }),
                        Some(format!("Added to {name}")),
                        true,
                    );
                }
            }
            "send" => {
                if is_concealed {
                    self.error_toast("Concealed secrets cannot be sent to other devices");
                    return;
                }
                let alias = {
                    let ui = self.ui();
                    ui.and_then(|ui| {
                        ui.global::<LibraryState>()
                            .get_devices()
                            .iter()
                            .find(|d| d.id.as_str() == arg)
                            .map(|d| d.label.to_string())
                    })
                    .unwrap_or_else(|| "device".into())
                };
                self.post_item(id, "send", json!({ "device": arg }), Some(format!("Sending to {alias}")), false);
            }
            _ => {}
        }
    }

    /// Optimistic local edit of a loaded item (the live refresh confirms it).
    fn set_local(&self, id: &str, f: impl Fn(&mut Summary)) {
        {
            let mut st = self.st.borrow_mut();
            for s in st.items.iter_mut().flatten() {
                if s.id == id {
                    f(s);
                }
            }
        }
        if self.st.borrow().detail.as_deref() == Some(id) {
            if let (Some(ui), Some(s)) = (self.ui(), self.summary(id)) {
                let state = ui.global::<LibraryState>();
                let mut d = state.get_detail();
                d.favorite = s.favorite;
                state.set_detail(d);
            }
        }
        self.render();
    }

    fn add_category(&self, name: &str) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        let body = json!({ "name": name });
        self.spawn(
            true,
            move |b| b.post("/api/shelf/categories", &body),
            move |l, res| match res {
                Ok(_) => {
                    l.toast(format!("Added {name}"));
                    l.load_overview();
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn rename_category(&self, tab_id: &str, name: &str) {
        let Some(id) = tab_id.strip_prefix("cat:").map(str::to_owned) else { return };
        let body = json!({ "name": name.trim() });
        self.spawn(
            true,
            move |b| b.post(&format!("/api/shelf/categories/{}/rename", backend::encode(&id)), &body),
            |l, res| match res {
                Ok(_) => l.load_overview(),
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn delete_category(&self, tab_id: &str) {
        let Some(id) = tab_id.strip_prefix("cat:").map(str::to_owned) else { return };
        self.spawn(
            true,
            move |b| b.post(&format!("/api/shelf/categories/{}/delete", backend::encode(&id)), &json!({})),
            |l, res| match res {
                Ok(_) => {
                    l.toast("Category deleted. Its items are uncategorized.");
                    l.load_overview();
                    l.reload(false);
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    /// Private categories are only on this computer; shared ones (the default) sync to phones and
    /// other computers.
    fn set_category_private(&self, tab_id: &str, private: bool) {
        let Some(id) = tab_id.strip_prefix("cat:").map(str::to_owned) else { return };
        let body = json!({ "shared": !private });
        self.spawn(
            true,
            move |b| b.post(&format!("/api/shelf/categories/{}/shared", backend::encode(&id)), &body),
            move |l, res| match res {
                Ok(_) => {
                    l.toast(if private { "Only on this device" } else { "Shared with your devices" });
                    l.load_overview();
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    fn load_devices(&self) {
        self.spawn(
            true,
            |b| get_json::<Vec<DeviceDto>>(b, "/api/shelf/devices"),
            |l, res| {
                let Some(ui) = l.ui() else { return };
                let opts: Vec<LibOption> = res
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| LibOption {
                        id: d.id.into(),
                        label: d.alias.into(),
                        detail: if d.online { "" } else if d.can_send { "Later" } else { "Offline" }.into(),
                        enabled: d.can_send,
                        checked: false,
                    })
                    .collect();
                ui.global::<LibraryState>().set_devices(ModelRc::new(VecModel::from(opts)));
            },
        );
    }

    // ---- drag out -----------------------------------------------------------------------

    fn drag_out(&self, id: &str) {
        if self.download_pending(id, true) {
            return;
        }
        let Some(s) = self.summary(id) else { return };
        if s.secret_concealed {
            return;
        }
        // A quick local call: the payload must be ready before the OS drag starts.
        let detail = get_json::<Detail>(self.backend.as_ref(), &format!("/api/shelf/items/{id}"));
        let payload = match detail {
            Ok(d) if matches!(s.kind.as_str(), "image" | "video" | "file") => match d.path {
                Some(p) if d.file_exists => DragData::File(p.into()),
                _ => return self.error_toast("The file is no longer there"),
            },
            Ok(d) => DragData::Text(d.full_text),
            Err(e) => return self.error_toast(error_text(&e)),
        };
        self.start_drag(payload);
    }

    #[cfg(windows)]
    fn start_drag(&self, data: DragData) {
        use cloudwind_platform::{start_drag, DragPayload, ShelfWindowHandle};
        let payload = match data {
            DragData::File(p) => DragPayload::Files(vec![p]),
            DragData::Text(t) => DragPayload::Text(t),
        };
        let weak = self.window.clone();
        // OLE runs a modal loop; let Slint finish dispatching the pointer event first.
        Timer::single_shot(Duration::ZERO, move || {
            let Some(w) = weak.upgrade() else { return };
            let handle = w.window().window_handle();
            match ShelfWindowHandle::from_window(&handle) {
                Ok(h) => {
                    if let Err(err) = start_drag(&h, payload, None) {
                        with_lib(|l| l.error_toast(format!("Drag failed: {err}")));
                    }
                }
                Err(_) => with_lib(|l| l.error_toast("Drag-out is unavailable")),
            }
            // DoDragDrop swallowed the button release.
            w.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(-1.0, -1.0),
                button: slint::platform::PointerEventButton::Left,
            });
        });
    }

    #[cfg(not(windows))]
    fn start_drag(&self, _data: DragData) {
        self.toast("Drag-out is only available on Windows");
    }
}

/// `CLOUDWIND_LIBRARY_BENCH=1`: print how often the grid moved per second while scrolling (the
/// scroll animation reports once per rendered frame) and how long `render` took.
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

#[allow(dead_code)] // fields are only read on Windows
enum DragData {
    File(std::path::PathBuf),
    Text(String),
}

// ---------------------------------------------------------------------------------------------
// Model conversion

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn resolve_tab_drop(tab_id: &str) -> Option<(&'static str, &str)> {
    if matches!(tab_id, "history" | "all") {
        return Some(("promote", ""));
    }
    if tab_id == "favorites" {
        return Some(("favorite", ""));
    }

    tab_id
        .strip_prefix("cat:")
        .filter(|id| !id.is_empty())
        .map(|id| ("add_cat", id))
}

fn tab(id: &str, label: &str, count: u32, active: &str, is_category: bool) -> LibTab {
    LibTab {
        id: id.into(),
        label: label.into(),
        count: count.min(i32::MAX as u32) as i32,
        active: id == active,
        is_category,
        private: false,
    }
}

impl Summary {
    fn icon_cache_key(&self) -> Option<String> {
        if !self.has_icon || self.source_device != "pc" {
            return None;
        }
        self.icon_key.map(|id| format!("icon:{id}")).or_else(|| self.source_app.clone())
    }
}

fn source_name(s: &Summary) -> String {
    if s.source_device == "pc" {
        s.source_app.clone().unwrap_or_else(|| "Clipboard".into())
    } else if let Some(app) = computer_app(s) {
        format!("{app} · {}", s.source_device)
    } else {
        s.source_device.clone()
    }
}

/// The app an item synced from another computer was copied in (phone items have none).
fn computer_app(s: &Summary) -> Option<&str> {
    s.source_app.as_deref().filter(|app| s.source_device != "pc" && *app != "Clipboard")
}

fn card_for(s: &Summary, idx: usize, st: &State, now: u64, selected: bool) -> LibCard {
    let icon = s.icon_cache_key().and_then(|a| st.icons.get(&a).cloned().flatten());
    let thumb = st.thumbs.get(&s.id).and_then(|(img, _)| img.clone());
    let mut card = item_card(s, now, thumb);
    card.index = idx as i32;
    card.downloading = st.downloading.contains(&s.id);
    if st.saving.contains(&s.id) {
        card.save_state = "saving".into();
    }
    card.selected = selected;
    card.has_icon = icon.is_some();
    card.icon = icon.unwrap_or_default();
    card
}

pub(crate) fn load_card_thumbnail(b: &dyn Backend, id: &str, w: u32, h: u32) -> anyhow::Result<Pixels> {
    let bytes = b.get(&format!("/api/shelf/items/{id}/thumb"))?;
    decode_fit(&bytes, w, h, true)
}

fn export_state(exported: bool) -> &'static str {
    if exported { "saved" } else { "" }
}

pub(crate) fn item_card(s: &Summary, now: u64, thumb: Option<Image>) -> LibCard {
    let source = source_name(s);
    let (mono, badge_rgb) = format::badge(&source);
    let mut card = LibCard {
        pending_file: s.pending_file,
        id: s.id.clone().into(),
        kind: if s.secret_concealed {
            "secret".into()
        } else {
            s.kind.clone().into()
        },
        custom_title: s.custom_title.as_deref().unwrap_or("").into(),
        has_thumb: !s.secret_concealed && thumb.is_some(),
        thumb: if s.secret_concealed { Image::default() } else { thumb.unwrap_or_default() },
        time: format::relative_time(s.created_at, now).into(),
        ttl: match (s.secret_concealed, s.lane.as_str(), s.expires_at) {
            (false, "quick_send", Some(at)) => format::ttl_left(at, now).into(),
            _ => SharedString::new(),
        },
        source: source.into(),
        source_mono: mono.into(),
        source_color: rgb(badge_rgb),
        favorite: s.lane != "quick_send" && s.favorite,
        is_quick_send: s.lane == "quick_send",
        multiple_places: s.multiple_places,
        save_state: export_state(s.exported).into(),
        can_save: !s.secret_concealed && s.lane == "quick_send" && s.expires_at.is_some() && s.mime.is_some(),
        secret_concealed: s.secret_concealed,
        secret_label: s
            .secret_label
            .clone()
            .unwrap_or_else(|| if s.secret_concealed { "Secret".into() } else { String::new() })
            .into(),
        ..Default::default()
    };
    if s.secret_concealed {
        card.title = card.secret_label.clone();
        return card;
    }
    match s.kind.as_str() {
        "text" | "code" => card.title = format::preview(&s.text, CARD_TEXT_CHARS).into(),
        "link" => {
            let domain = format::domain(&s.text);
            match s.link_title.as_ref().filter(|t| !t.trim().is_empty()) {
                Some(t) => {
                    card.title = t.trim().into();
                    card.subtitle = domain.into();
                }
                None => {
                    card.title = domain.into();
                    card.subtitle = s.text.trim().into();
                }
            }
        }
        "color" => {
            let rgba = format::parse_hex(&s.text).unwrap_or((0, 0, 0, 255));
            card.title = s.text.clone().into();
            card.swatch = Color::from_argb_u8(rgba.3, rgba.0, rgba.1, rgba.2);
            card.swatch_dark_text = format::dark_text_on(rgba);
        }
        _ => {
            // image, video, file
            if s.kind == "file" || s.lane == "quick_send" {
                card.title = s.text.clone().into();
            }
            let ext = format::extension(&s.text);
            card.ext_color = rgb(format::extension_rgb(&ext));
            card.file_ext = ext.into();
            card.size = format::size(s.size).into();
        }
    }
    card
}

fn detail_from(s: &Summary, d: Option<&Detail>, st: &State) -> LibDetail {
    let now = now_secs();
    let source = source_name(s);
    let (mono, badge_rgb) = format::badge(&source);
    let icon = s.icon_cache_key().and_then(|a| st.icons.get(&a).cloned().flatten());
    let category_name = s
        .category
        .as_ref()
        .and_then(|c| st.overview.categories.iter().find(|x| &x.id == c))
        .map_or_else(|| "No category".to_owned(), |c| c.name.clone());
    let full = d.map_or(s.text.as_str(), |d| d.full_text.as_str());
    let file_like = !s.secret_concealed && matches!(s.kind.as_str(), "image" | "video" | "file");
    let mut out = LibDetail {
        pending_file: s.pending_file,
        id: s.id.clone().into(),
        kind: if s.secret_concealed {
            "secret".into()
        } else {
            s.kind.clone().into()
        },
        custom_title: s.custom_title.as_deref().unwrap_or("").into(),
        loading: !s.secret_concealed && d.is_none() && matches!(s.kind.as_str(), "text" | "code"),
        created: format::local_datetime(s.created_at).into(),
        source: if s.source_device == "pc" || s.source_app.is_some() {
            source.clone().into()
        } else {
            format!("Sent from {source}").into()
        },
        source_mono: mono.into(),
        source_color: rgb(badge_rgb),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        device: s.source_device.clone().into(),
        category_name: category_name.into(),
        favorite: s.lane != "quick_send" && s.favorite,
        is_quick_send: s.lane == "quick_send",
        save_state: if st.saving.contains(&s.id) { "saving" } else { export_state(s.exported) }.into(),
        ttl: match (s.secret_concealed, s.lane.as_str(), s.expires_at) {
            (false, "quick_send", Some(at)) => format!("Expires: {}", format::ttl_left(at, now)).into(),
            _ => SharedString::new(),
        },
        can_open: !s.pending_file
            && !s.secret_concealed
            && (matches!(s.kind.as_str(), "link") || file_like),
        can_reveal: !s.secret_concealed && file_like && d.is_some_and(|d| d.can_reveal),
        can_save: !s.secret_concealed
            && s.lane == "quick_send"
            && s.expires_at.is_some()
            && s.mime.is_some(),
        secret_concealed: s.secret_concealed,
        secret_label: s
            .secret_label
            .clone()
            .unwrap_or_else(|| if s.secret_concealed { "Secret".into() } else { String::new() })
            .into(),
        secret_revealed: false,
        ..Default::default()
    };
    if s.pending_file {
        out.note = if st.downloading.contains(&s.id) {
            "Downloading?".into()
        } else {
            "On your other devices. Select to retry.".into()
        };
    }
    if s.secret_concealed {
        out.title = out.secret_label.clone();
        return out;
    }
    match s.kind.as_str() {
        "text" | "code" => {
            let shown = match full.char_indices().nth(DETAIL_TEXT_CHARS) {
                Some((i, _)) => {
                    out.note = "Showing the beginning. Copy gets the whole text.".into();
                    &full[..i]
                }
                None => full,
            };
            if d.is_some_and(|d| d.truncated) {
                out.note = "This text is very long. Copy gets the whole text.".into();
            }
            out.body = shown.into();
            let lines = full.lines().count().max(1);
            out.size = format!("{} characters, {} line{}", full.chars().count(), lines, if lines == 1 { "" } else { "s" }).into();
        }
        "link" => {
            out.url = full.trim().into();
            out.domain = format::domain(full).into();
            out.title = s
                .link_title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format::domain(full))
                .into();
        }
        "color" => {
            let rgba = format::parse_hex(full).unwrap_or((0, 0, 0, 255));
            out.hex = full.trim().into();
            out.rgb = if rgba.3 == 255 {
                format!("{}, {}, {}", rgba.0, rgba.1, rgba.2)
            } else {
                format!("{}, {}, {}, {:.2}", rgba.0, rgba.1, rgba.2, rgba.3 as f32 / 255.0)
            }
            .into();
            out.swatch = Color::from_argb_u8(rgba.3, rgba.0, rgba.1, rgba.2);
            out.swatch_dark_text = format::dark_text_on(rgba);
        }
        _ => {
            out.title = s.text.clone().into();
            let ext = format::extension(&s.text);
            out.ext_color = rgb(format::extension_rgb(&ext));
            out.file_ext = ext.into();
            out.size = format!("{} · {}", s.text, format::size(s.size)).into();
            if let Some(d) = d {
                out.path = d.path.clone().unwrap_or_default().into();
                out.file_exists = d.file_exists;
                out.can_open = d.file_exists;
                out.can_reveal = d.file_exists;
                out.file_status = match (d.file_exists, d.file_provenance.as_deref()) {
                    (false, _) => "File is unavailable",
                    (true, Some("referenced")) => "Referenced in place",
                    (true, Some("owned")) => "Managed by Slipstream",
                    _ => "",
                }
                .into();
            } else {
                out.file_exists = true;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn category_drop_targets() {
        assert_eq!(super::resolve_tab_drop("cat:work"), Some(("add_cat", "work")));
        assert_eq!(super::resolve_tab_drop("favorites"), Some(("favorite", "")));
        assert_eq!(super::resolve_tab_drop("all"), Some(("promote", "")));
        assert_eq!(super::resolve_tab_drop("history"), Some(("promote", "")));
        for tab in ["quick-send", "cat:", ""] {
            assert_eq!(super::resolve_tab_drop(tab), None);
        }
    }

    use super::*;

    #[test]
    fn grid_reflows_with_width() {
        let g = Grid::of(700.0);
        assert_eq!(g.cols, 3);
        assert!(g.card_w >= MIN_CARD_W);
        assert_eq!(Grid::of(100.0).cols, 1);
        assert_eq!(Grid::of(1300.0).cols, 6);
        assert_eq!(g.rows(7), 3);
        assert_eq!(g.content_height(0), 0.0);
    }
}
