//! Background Shelf services (WP-M2b): clipboard capture, thumbnails and opt-in link previews.
//!
//! [`ShelfServices`] runs one `shelf-services` thread that follows the live Shelf settings:
//! - **Clipboard capture** (`enabled && clipboard_capture`, off by default): the platform
//!   clipboard watcher feeds [`execute_capture`] with a [`CapturePolicy`] built from the
//!   settings and the temporary pause flag. The pause hotkey
//!   ([`DEFAULT_PAUSE_HOTKEY`]) is one of the UI thread's global shortcuts (`crate::shortcuts`).
//!   Only non-content activity events are recorded (on/off, paused/resumed); clipboard text is
//!   never logged.
//! - **Thumbnails**: a [`ThumbCache`] (Windows shell thumbnails) for file-backed items, requested
//!   on `ShelfEvent::Added` and, bounded, for existing items missing a thumbnail at startup.
//! - **Link previews** (`link_preview_opt_in`, off by default): a [`LinkPreviewer`] for Link
//!   items on `Added` and when a History item without a preview is refreshed; turning the
//!   setting off cancels pending fetches. Failures are silent and
//!   only the link's host may appear in debug output (`CLOUDWIND_DEBUG=1`).
//!
//! Dropping [`ShelfServices`] stops the thread and every service it owns.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
        Arc, Mutex, Weak,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cloudwind_platform::ClipboardSnapshot;
use cloudwind_shelf_core::{
    capture::{
        execute_owned_capture, execute_owned_capture_in_category, CaptureFile, CaptureImage, CaptureInput, CaptureOutcome,
        SkipReason,
    },
    linkmeta::{log_host, sqlite_image_writer, LinkEvent, LinkPreviewConfig, LinkPreviewer},
    now_secs,
    sqlite::{SqliteStore, ThumbnailJob},
    thumbs::{decode_preview_image, RequestStatus, ThumbCache, Thumbnail},
    CapturePolicy, CategoryId, Item, ItemId, ItemStore, Payload, Query, ShelfEvent, DEFAULT_PAUSE_HOTKEY,
};

use crate::{
    runtime::{BackgroundWorkGuard, Runtime},
    wake::Wake,
};

const MAX_THUMB_BACKLOG: usize = 64;
const MAX_THUMB_BACKLOG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct ThumbBacklog {
    jobs: VecDeque<ThumbnailJob>,
    bytes: usize,
}

impl ThumbBacklog {
    fn push(&mut self, job: ThumbnailJob, front: bool) -> bool {
        let bytes = Self::job_bytes(&job);
        if self.jobs.iter().any(|(id, _, _)| id == &job.0) {
            return true;
        }
        if self.jobs.len() >= MAX_THUMB_BACKLOG || bytes > MAX_THUMB_BACKLOG_BYTES - self.bytes {
            return false;
        }
        self.bytes += bytes;
        if front {
            self.jobs.push_front(job);
        } else {
            self.jobs.push_back(job);
        }
        true
    }

    fn pop(&mut self) -> Option<ThumbnailJob> {
        let job = self.jobs.pop_front()?;
        self.bytes -= Self::job_bytes(&job);
        Some(job)
    }

    fn job_bytes(job: &ThumbnailJob) -> usize {
        job.0 .0.capacity() + job.1.capacity() + size_of::<ThumbnailJob>()
    }
}
/// Recent Link items considered when link previews are switched on.
const LINK_BACKFILL: usize = 32;
/// Retry interval while thumbnail jobs wait for room in the thumbnail queue.
const TICK: Duration = Duration::from_millis(50);
/// Otherwise the thread sleeps until a store event, a settings change, a window message (the
/// pause hotkey) or shutdown; this is only a safety net.
const IDLE_WAIT: Duration = Duration::from_secs(60);

/// `(source path, max side) -> RGBA thumbnail`.
pub(crate) type Thumbnailer = Box<dyn FnMut(&Path, u32) -> anyhow::Result<Thumbnail> + Send>;

pub(crate) struct ServiceOptions {
    pub(crate) thumbnailer: Thumbnailer,
    pub(crate) link_config: LinkPreviewConfig,
    /// Run the OS clipboard watcher and pause hotkey (off in tests that feed synthetic input).
    pub(crate) os_clipboard: bool,
}

impl Default for ServiceOptions {
    fn default() -> Self {
        Self {
            thumbnailer: Box::new({
                #[cfg(windows)]
                let mut shell = crate::shell_thumbs::ShellThumbnailer::default();
                move |path, max| {
                    // Share the preview's bounded, colour-managed decoder. The Shell still
                    // handles other file types and images that need a system codec or
                    // profile, from a helper process so its DLLs never load into the agent.
                    if let Ok(image) = decode_preview_image(path, max) {
                        return Ok(image);
                    }
                    #[cfg(windows)]
                    {
                        Ok(Thumbnail::try_from(shell.thumbnail(path, max)?)?)
                    }
                    #[cfg(target_os = "linux")]
                    {
                        Ok(Thumbnail::try_from(cloudwind_platform::shell_thumbnail(path, max)?)?)
                    }
                    #[cfg(not(any(windows, target_os = "linux")))]
                    {
                        Ok(cloudwind_shelf_core::thumbs::decode_thumbnail(path, max)?)
                    }
                }
            }),
            link_config: LinkPreviewConfig::default(),
            os_clipboard: cfg!(any(windows, target_os = "macos", target_os = "linux")),
        }
    }
}

/// A copy that was not kept, or that other computers do not get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftOut {
    Text,
    Picture,
    Folder,
    File,
}

impl LeftOut {
    /// The same note stays away this long, so repeated copies do not nag.
    const QUIET: Duration = Duration::from_secs(60 * 60);

    /// `reaches` tells whether another computer takes this one's copies. It is only asked when
    /// a copied file or folder would stay behind.
    fn of(
        outcome: &CaptureOutcome,
        sync: &cloudwind_shelf_core::DeviceSyncSettings,
        reaches: impl FnOnce() -> bool,
    ) -> Option<Self> {
        let items = match outcome {
            CaptureOutcome::Skipped(SkipReason::TextTooLarge { .. }) => return Some(Self::Text),
            CaptureOutcome::Skipped(SkipReason::ImageTooLarge { .. }) => {
                return Some(Self::Picture)
            }
            CaptureOutcome::Skipped(_) => return None,
            CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } => items,
        };
        if !sync.enabled || !sync.files {
            return None;
        }
        let left_out = items.iter().find_map(|result| match &result.item.payload {
            Payload::File { path, .. } if Path::new(path).is_dir() => Some(Self::Folder),
            Payload::File { size, .. } if *size > sync.max_file_bytes() => Some(Self::File),
            _ => None,
        })?;
        reaches().then_some(left_out)
    }

    fn message(self) -> &'static str {
        match self {
            Self::Text => "Copied text is too long to keep",
            Self::Picture => "Copied picture is too large to keep",
            Self::Folder => "Folders are not sent to your other computers",
            Self::File => "File is too large for your other computers",
        }
    }
}

struct Shared {
    runtime: Arc<Runtime>,
    /// When each [`LeftOut`] note was last shown.
    left_out_shown: Mutex<[Option<std::time::Instant>; 4]>,
    store: Arc<SqliteStore>,
    capture_paused: AtomicBool,
    gate: CaptureGate,
    wake: Arc<Wake>,
    thumbs: Option<ThumbCache>,
    thumb_guards: Arc<Mutex<Vec<BackgroundWorkGuard>>>,
    previewer: Mutex<Option<LinkPreviewer>>,
    link_config: LinkPreviewConfig,
    /// Paste Stack collect mode's listener. Set only while collecting: the watcher's normal
    /// path pays one atomic load per saved copy and nothing else.
    stack_collector: Mutex<Option<StackCollector>>,
    /// Mirrors `stack_collector.is_some()` for the loop's per-tick capture check.
    stack_collecting: AtomicBool,
}

/// The services registered by the running agent, for [`toggle_capture_pause`].
static ACTIVE: Mutex<Option<Weak<Shared>>> = Mutex::new(None);

/// Receives the items each clipboard copy saved while Paste Stack collect mode is on.
pub(crate) type StackCollector = Arc<dyn Fn(u32, Vec<ItemId>) + Send + Sync>;

/// Start (`Some`) or stop (`None`) sending clipboard copies to Paste Stack collect mode. Collect
/// mode is an explicit request to save copies, so the watcher runs while it is on even when
/// automatic clipboard capture is off; excluded apps, privacy markers, secrets and the capture
/// pause still apply. Piggybacks on the existing watcher: no thread or hook of its own.
pub(crate) fn set_stack_collector(collector: Option<StackCollector>) {
    let shared = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(shared) = shared.and_then(|weak| weak.upgrade()) {
        shared.set_stack_collector(collector);
    }
}

/// Flip the clipboard-capture pause of the running Shelf (tray menu / UI). Returns the new
/// paused state, or `None` when the Shelf services are not running.
#[allow(dead_code)] // Wired by the tray / Slint UI (WP-M2a).
pub(crate) fn toggle_capture_pause() -> Option<bool> {
    let shared = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    Some(shared.upgrade()?.toggle_pause())
}

/// Whether clipboard capture is currently paused (`None` when the services are not running).
#[allow(dead_code)] // Wired by the tray / Slint UI (WP-M2a).
pub(crate) fn capture_paused() -> Option<bool> {
    let shared = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    Some(shared.upgrade()?.capture_paused.load(Ordering::SeqCst))
}

pub(crate) struct ShelfServices {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    worker: Option<JoinHandle<()>>,
}

impl ShelfServices {
    /// Start with the production thumbnailer, link-preview limits and OS clipboard watcher.
    pub(crate) fn start(runtime: Arc<Runtime>, store: Arc<SqliteStore>) -> Self {
        Self::start_with(runtime, store, ServiceOptions::default())
    }

    pub(crate) fn start_with(
        runtime: Arc<Runtime>,
        store: Arc<SqliteStore>,
        options: ServiceOptions,
    ) -> Self {
        let thumb_guards: Arc<Mutex<Vec<BackgroundWorkGuard>>> = Arc::new(Mutex::new(Vec::new()));
        let thumbs = {
            let store = Arc::downgrade(&store);
            let mut inner_thumbnailer = options.thumbnailer;
            let worker_guards = Arc::clone(&thumb_guards);
            let worker_rt = Arc::clone(&runtime);
            let ready_rt = Arc::clone(&runtime);
            let thumbnailer = move |path: &Path, max: u32| {
                struct ReleaseOnDrop(Option<BackgroundWorkGuard>, Arc<Runtime>);
                impl Drop for ReleaseOnDrop {
                    fn drop(&mut self) {
                        self.0.take();
                        self.1.note_background_activity();
                    }
                }
                let guard = worker_guards
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop();
                let _release = ReleaseOnDrop(guard, Arc::clone(&worker_rt));
                inner_thumbnailer(path, max)
            };
            ThumbCache::new(
                store_thumbs_dir(&store),
                thumbnailer,
                move |id, path| {
                    let ok = store.upgrade().is_some_and(|s| set_thumb(&s, id, path));
                    ready_rt.note_background_activity();
                    ok
                },
            )
        };
        let thumbs = match thumbs {
            Ok(cache) => Some(cache),
            Err(err) => {
                runtime.record_error(format!("Shelf thumbnails unavailable: {err}"));
                None
            }
        };
        let wake = Wake::new();
        let shared = Arc::new(Shared {
            runtime,
            left_out_shown: Mutex::default(),
            store,
            capture_paused: AtomicBool::new(false),
            gate: CaptureGate::default(),
            wake: wake.clone(),
            thumbs,
            thumb_guards,
            previewer: Mutex::new(None),
            link_config: options.link_config,
            stack_collector: Mutex::new(None),
            stack_collecting: AtomicBool::new(false),
        });
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&shared));

        let (events, overflow) = shared.store.subscribe_bounded_with_wake({
            let hook = wake.hook();
            move || {
                hook();
            }
        });
        shared.runtime.watch_settings(wake.hook());
        let stop = Arc::new(AtomicBool::new(false));
        let startup_guard = shared.runtime.begin_background_work();
        let worker = {
            let shared = shared.clone();
            let stop = stop.clone();
            let wake = wake.clone();
            let os_clipboard = options.os_clipboard;
            thread::Builder::new()
                .name("shelf-services".into())
                .stack_size(512 * 1024)
                .spawn(move || run(shared, events, overflow, &wake, stop, os_clipboard, startup_guard))
        };
        let worker = match worker {
            Ok(worker) => Some(worker),
            Err(err) => {
                shared
                    .runtime
                    .record_error(format!("Shelf services could not start: {err}"));
                None
            }
        };
        Self {
            shared,
            stop,
            wake,
            worker,
        }
    }

    /// Flip the clipboard-capture pause; returns the new paused state.
    #[allow(dead_code)] // Used by tests; the tray goes through `toggle_capture_pause`.
    pub(crate) fn toggle_capture_pause(&self) -> bool {
        self.shared.toggle_pause()
    }

    /// Capture one clipboard update (what the OS watcher calls). Exposed for tests.
    #[cfg(test)]
    fn capture(&self, input: &CaptureInput) -> Option<CaptureOutcome> {
        self.shared.capture(input.clone(), &self.shared.policy())
    }
}

impl Drop for ShelfServices {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thumbs) = &self.shared.thumbs {
            thumbs.cancel_pending();
        }
        self.wake.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(previewer) = self
            .shared
            .previewer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            previewer.set_enabled(false);
        }
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if active
            .as_ref()
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&self.shared)))
        {
            *active = None;
        }
    }
}

fn store_thumbs_dir(store: &Weak<SqliteStore>) -> PathBuf {
    store.upgrade().map(|s| s.thumbs_dir()).unwrap_or_default()
}

fn run(
    shared: Arc<Shared>,
    events: Receiver<ShelfEvent>,
    overflow: Arc<AtomicBool>,
    wake: &Wake,
    stop: Arc<AtomicBool>,
    os_clipboard: bool,
    startup_guard: BackgroundWorkGuard,
) {
    let mut backlog = ThumbBacklog::default();
    let mut recovery = shared.thumbs.as_ref().map(|_| 0);
    let mut startup_guard = Some(startup_guard);
    let mut backlog_guard: Option<BackgroundWorkGuard> = None;
    let mut capture_on = false;
    let mut previews_on = false;
    #[cfg(windows)]
    let mut native = native::Capture::default();
    #[cfg(windows)]
    let mut native_active = false;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = os_clipboard;
    #[cfg(target_os = "linux")]
    let mut clipboard = None;
    #[cfg(target_os = "linux")]
    let mut clipboard_active = false;
    #[cfg(target_os = "macos")]
    let mut clipboard = None;

    while !stop.load(Ordering::SeqCst) && !shared.runtime.is_shutdown() {
        let collecting = shared.stack_collecting.load(Ordering::SeqCst);
        let (want_capture, want_previews) = shared.runtime.with_shelf_settings(|s| {
            (
                s.enabled && (s.clipboard_capture || collecting),
                s.link_preview_opt_in,
            )
        });

        if want_capture != capture_on {
            capture_on = want_capture;
            shared.runtime.record_info(if capture_on {
                format!("Clipboard capture on ({DEFAULT_PAUSE_HOTKEY} pauses it)")
            } else {
                "Clipboard capture off".into()
            });
        }

        // While paused there is no watcher at all: no listener window, no `cloudwind-clipboard` /
        // `cloudwind-capture` threads, and copies are never read (a paused image copy used to be
        // read and decoded to RGBA before the policy dropped it). Shortcut captures read the
        // clipboard directly and don't need it.
        #[cfg(windows)]
        if os_clipboard {
            let active = capture_on && !shared.capture_paused.load(Ordering::SeqCst);
            if active != native_active {
                native_active = active;
                native.set(&shared, active);
            }
        }

        #[cfg(target_os = "linux")]
        if os_clipboard {
            let active = capture_on && !shared.capture_paused.load(Ordering::SeqCst);
            if active != clipboard_active {
                clipboard_active = active;
                clipboard = if active {
                    let target = shared.clone();
                    match cloudwind_platform::watch_clipboard(Box::new(move |snapshot| {
                        let input = capture_input(snapshot);
                        if !target.gate.suppresses(&input) {
                            target.capture(input, &target.policy());
                        }
                    })) {
                        Ok(guard) => Some(guard),
                        Err(error) => {
                            shared.runtime.record_error(format!("Background clipboard capture unavailable: {error}"));
                            None
                        }
                    }
                } else {
                    None
                };
            }
        }

        if want_previews != previews_on {
            previews_on = want_previews;
            shared.set_link_previews(previews_on);
        }

        if backlog.jobs.is_empty() {
            if let Some(after) = recovery {
                let (next, jobs) = shared
                    .store
                    .pending_thumbnail_jobs(after)
                    .unwrap_or_default();
                recovery = next;
                for job in jobs {
                    backlog.push(job, false);
                }
            }
        }
        shared.drain_thumb_backlog(&mut backlog);

        #[cfg(windows)]
        native::pump_messages();

        for event in events.try_iter().take(256) {
            if let ShelfEvent::Added(id) = event {
                if !shared.on_added(&id, &mut backlog) {
                    overflow.store(true, Ordering::Release);
                }
            }
        }
        if recovery.is_none() && overflow.swap(false, Ordering::AcqRel) && shared.thumbs.is_some() {
            recovery = Some(0);
        }

        if backlog.jobs.is_empty() && recovery.is_none() {
            backlog_guard = None;
            startup_guard.take();
        } else if backlog_guard.is_none() {
            backlog_guard = Some(shared.runtime.begin_background_work());
        }

        if stop.load(Ordering::SeqCst) {
            break;
        }
        let timeout = if backlog.jobs.is_empty() && recovery.is_none() {
            IDLE_WAIT
        } else {
            TICK
        };
        #[cfg(windows)]
        if os_clipboard {
            // The pause hotkey is registered on this thread: wake for its messages too.
            wake.wait_or_message(timeout);
            continue;
        }
        #[cfg(target_os = "macos")]
        let timeout = if os_clipboard && shared.policy().is_active() {
            use std::time::Instant;

            let now = Instant::now();
            if clipboard.is_none_or(|(_, due)| now >= due) {
                objc2::rc::autoreleasepool(|_| {
                    let count = cloudwind_platform::macos::clipboard_change_count();
                    if clipboard.is_some_and(|(previous, _)| previous != count) {
                        if let Some(snapshot) = cloudwind_platform::macos::read_clipboard(count) {
                            let input = capture_input(snapshot);
                            if !shared.gate.suppresses(&input) {
                                shared.capture(input, &shared.policy());
                            }
                        }
                    }
                    let interval = if collecting { 100 } else { 500 };
                    clipboard = Some((count, now + Duration::from_millis(interval)));
                });
            }
            timeout.min(clipboard.unwrap().1.saturating_duration_since(Instant::now()))
        } else {
            clipboard = None;
            timeout
        };
        wake.wait(timeout);
    }
    #[cfg(windows)]
    drop(native);
    #[cfg(target_os = "linux")]
    drop(clipboard);
}

fn thumb_job(item: &Item) -> Option<ThumbnailJob> {
    if !item.kind.has_picture() || item.thumb.as_ref().is_some_and(|t| t.is_file()) {
        return None;
    }
    match &item.payload {
        Payload::File { path, .. } => Some((item.id.clone(), path.clone(), item.kind)),
        _ => None,
    }
}

/// Thumbnail-ready callback: point the item at its new PNG. `false` (item gone) makes the cache
/// delete the file.
fn set_thumb(store: &SqliteStore, id: &ItemId, path: &Path) -> bool {
    store.set_thumb(id, Some(path)).is_ok()
}

fn unpreviewed_url(item: &Item) -> Option<&str> {
    if item.secret_concealed {
        return None;
    }
    let Payload::Url(url) = &item.payload else {
        return None;
    };
    item.link_meta
        .as_ref()
        .is_none_or(|meta| meta.title.is_none() && meta.image.is_none())
        .then_some(url.as_str())
}

impl Shared {
    /// Store a clipboard update and retry missing previews when History reuses a row.
    /// Never logs content; errors are reported without details.
    fn capture(&self, input: CaptureInput, policy: &CapturePolicy) -> Option<CaptureOutcome> {
        // Marked entries can be our own writes of received copies, so they do not count.
        if !input.excluded {
            self.store.note_own_copy();
        }
        let collector = self.stack_collector();
        let sequence = input.sequence;
        let _work = self.runtime.begin_background_work();
        let captured_ms = crate::peer::feed::now_ms();
        let remote = input.remote_clipboard;
        let bitmap = input.files.is_empty() && input.image.is_some();
        let publish = self.runtime.with_shelf_settings(|s| s.device_sync.enabled && s.clipboard_capture);
        let result = if publish {
            cloudwind_shelf_core::capture::execute_peer_capture(&self.store, input, policy, captured_ms)
        } else {
            execute_owned_capture(&*self.store, &*self.store, input, policy, captured_ms / 1000)
                .map(|outcome| (outcome, true))
        };
        match result {
            Ok((outcome, already_published)) => {
                if publish && !already_published {
                    if let CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } = &outcome {
                        crate::peer::feed::publish_capture(&self.store, items, remote, bitmap, captured_ms);
                    }
                }
                self.note_left_out(&outcome);
                match &outcome {
                    CaptureOutcome::Stored(items) => {
                        #[cfg(windows)]
                        cloudwind_platform::input_trace::mark("clipboard-stored", items.len());
                        // Newly inserted items are handled through the store's Added event.
                        for result in items.iter().filter(|result| !result.inserted) {
                            self.request_link_preview(&result.item);
                        }
                    }
                    CaptureOutcome::Partial { failed_files, .. } => {
                        self.runtime.record_error(format!(
                            "Clipboard capture could not save {failed_files} file(s)"
                        ));
                    }
                    CaptureOutcome::Skipped(_) => {}
                }
                if let Some(collector) = collector {
                    Self::send_to_stack(&collector, sequence, &outcome);
                }
                Some(outcome)
            }
            Err(_) => {
                self.runtime.record_error("Clipboard capture could not save an item".into());
                None
            }
        }
    }

    /// A quiet note when a copy was too large to keep, or stays on this computer although live
    /// copies are on.
    fn note_left_out(&self, outcome: &CaptureOutcome) {
        let sync = self.runtime.with_shelf_settings(|s| s.device_sync.clone());
        let reaches = || {
            self.store.category_shared(&CategoryId("all".into())) != Some(false)
                && (self.runtime.peers.get())
                    .is_some_and(|peers| peers.clipboard_reaches_computer())
        };
        let Some(left_out) = LeftOut::of(outcome, &sync, reaches) else {
            return;
        };
        let Some(ui) = self.runtime.shelf_ui.get() else {
            return;
        };
        {
            let mut shown = self.left_out_shown.lock().unwrap_or_else(|e| e.into_inner());
            let last = &mut shown[left_out as usize];
            if last.is_some_and(|at| at.elapsed() < LeftOut::QUIET) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        ui.capture_feedback(crate::shelf_runtime::CaptureFeedback {
            target: None,
            target_name: String::new(),
            result: crate::shelf_runtime::CaptureResult::Failed(left_out.message().into()),
        });
    }

    fn set_stack_collector(&self, collector: Option<StackCollector>) {
        let mut slot = self
            .stack_collector
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = collector;
        self.stack_collecting.store(slot.is_some(), Ordering::SeqCst);
        // The loop starts or stops the OS watcher to match.
        self.wake.wake();
    }

    fn stack_collector(&self) -> Option<StackCollector> {
        if !self.stack_collecting.load(Ordering::SeqCst) {
            return None;
        }
        self.stack_collector.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn send_to_stack(collector: &StackCollector, sequence: u32, outcome: &CaptureOutcome) {
        let items = match outcome {
            CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } => items,
            CaptureOutcome::Skipped(_) => return,
        };
        let ids: Vec<ItemId> = items.iter().map(|result| result.item.id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        collector(sequence, ids);
    }

    fn toggle_pause(&self) -> bool {
        let paused = !self.capture_paused.fetch_xor(true, Ordering::SeqCst);
        // The services loop starts or stops the OS clipboard watcher to match.
        self.wake.wake();
        self.runtime.record_info(if paused {
            format!("Clipboard capture paused ({DEFAULT_PAUSE_HOTKEY} resumes it)")
        } else {
            "Clipboard capture resumed".into()
        });
        paused
    }

    fn policy(&self) -> CapturePolicy {
        let paused = self.capture_paused.load(Ordering::SeqCst);
        self.runtime.with_shelf_settings(|s| CapturePolicy {
            enabled: s.enabled
                && (s.clipboard_capture || self.stack_collecting.load(Ordering::SeqCst)),
            paused,
            blocklist: cloudwind_shelf_core::effective_blocklist(&s.excluded_apps),
            detect_secrets: s.detect_secrets,
            mixed_files: s.device_sync.enabled && s.clipboard_capture,
            ..CapturePolicy::default()
        })
    }

    fn on_added(&self, id: &ItemId, backlog: &mut ThumbBacklog) -> bool {
        let Some(item) = self.store.get(id) else {
            return true;
        };
        let mut queued = true;
        if let Some(job) = thumb_job(&item) {
            queued = backlog.push(job, true);
            self.drain_thumb_backlog(backlog);
        }
        self.request_link_preview(&item);
        queued
    }

    fn request_link_preview(&self, item: &Item) {
        if let Some(url) = unpreviewed_url(item) {
            if let Some(previewer) = self.previewer().as_ref() {
                previewer.request(item.id.clone(), url);
            }
        }
    }

    fn drain_thumb_backlog(&self, backlog: &mut ThumbBacklog) {
        let Some(thumbs) = &self.thumbs else {
            *backlog = ThumbBacklog::default();
            return;
        };
        while let Some((id, path, kind)) = backlog.pop() {
            let mut guards = self.thumb_guards.lock().unwrap_or_else(|e| e.into_inner());
            let status = thumbs.request(id.clone(), path.clone(), kind);
            if status == RequestStatus::Queued {
                guards.push(self.runtime.begin_background_work());
            }
            drop(guards);
            match status {
                RequestStatus::Full => {
                    backlog.push((id, path, kind), true);
                    return;
                }
                RequestStatus::Closed => {
                    *backlog = ThumbBacklog::default();
                    return;
                }
                RequestStatus::Queued | RequestStatus::InFlight | RequestStatus::Skipped => {}
            }
        }
    }

    fn previewer(&self) -> std::sync::MutexGuard<'_, Option<LinkPreviewer>> {
        self.previewer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_link_previews(&self, on: bool) {
        let mut slot = self.previewer();
        match slot.as_ref() {
            Some(previewer) => previewer.set_enabled(on),
            None if on => {
                *slot = Some(LinkPreviewer::new(
                    true,
                    self.link_config.clone(),
                    sqlite_image_writer(self.store.clone()),
                    link_event_handler(Arc::downgrade(&self.store), Arc::downgrade(&self.runtime)),
                ));
            }
            None => {}
        }
        if let (true, Some(previewer)) = (on, slot.as_ref()) {
            // Backfill the most recent links saved while previews were off.
            self.store
                .list(&Query::All, LINK_BACKFILL * 4, 0)
                .iter()
                .filter_map(|item| Some((&item.id, unpreviewed_url(item)?)))
                .take(LINK_BACKFILL)
                .for_each(|(id, url)| {
                    previewer.request(id.clone(), url);
                });
        }
    }
}

fn link_event_handler(
    store: Weak<SqliteStore>,
    runtime: Weak<Runtime>,
) -> Arc<dyn Fn(LinkEvent) + Send + Sync> {
    let active: Mutex<HashMap<ItemId, BackgroundWorkGuard>> = Mutex::new(HashMap::new());
    Arc::new(move |event| match event {
        LinkEvent::Fetching(item) => {
            if let Some(rt) = runtime.upgrade() {
                active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(item, rt.begin_background_work());
            }
        }
        LinkEvent::Cancelled(item) => {
            let guard = active.lock().unwrap_or_else(|e| e.into_inner()).remove(&item);
            drop(guard);
        }
        LinkEvent::Done {
            item,
            result,
            image_error,
        } => {
            if let Some(store) = store.upgrade() {
                let host = || match store.get(&item).map(|i| i.payload) {
                    Some(Payload::Url(url)) => log_host(&url),
                    _ => "?".into(),
                };
                match result {
                    Ok(meta) => {
                        if let Some(err) = image_error {
                            debug_log(|| format!("link preview image for {} skipped: {err}", host()));
                        }
                        let image = meta.image.clone();
                        let favicon = meta.favicon.clone();
                        if store.set_link_meta(&item, Some(meta)).is_err() {
                            // The item was deleted while fetching: do not leave its images behind.
                            if let Some(image) = image {
                                store.discard_blob(&image);
                            }
                            if let Some(favicon) = favicon {
                                store.discard_blob(&favicon);
                            }
                        }
                    }
                    Err(err) => debug_log(|| format!("link preview for {} failed: {err}", host())),
                }
            }
            let guard = active.lock().unwrap_or_else(|e| e.into_inner()).remove(&item);
            drop(guard);
        }
    })
}

/// Convert a platform clipboard snapshot into the OS-free capture input.
pub(crate) fn capture_input(snap: ClipboardSnapshot) -> CaptureInput {
    CaptureInput {
        sequence: snap.sequence,
        remote_clipboard: snap.remote_clipboard,
        grain_dictation_id: snap.grain_dictation_id,
        text: snap.text,
        html: snap.html,
        rtf: snap.rtf,
        files: snap.files.into_iter().map(CaptureFile::from_disk).collect(),
        image: snap.image.map(|image| CaptureImage {
            width: image.width,
            height: image.height,
            rgba: image.rgba,
        }),
        source: snap.source,
        excluded: snap.excluded,
    }
}

/// Debug-only diagnostics (`CLOUDWIND_DEBUG` set). Callers never pass clipboard content or full
/// links.
fn debug_log(message: impl FnOnce() -> String) {
    if std::env::var_os("CLOUDWIND_DEBUG").is_some() {
        eprintln!("[shelf] {}", message());
    }
}

/// How long the watcher ignores a snapshot equal to what a capture shortcut just took.
const CLAIM_WINDOW: Duration = Duration::from_secs(3);

/// Keeps the automatic clipboard watcher from also capturing what a capture shortcut copies
/// (docs/research/FAST_CAPTURE_RETRIEVE.md §3.4): while a shortcut's synthetic copy and restore
/// run the watcher skips everything, afterwards it skips the same content for a few seconds, and
/// while a screenshot is armed it leaves images to the shortcut.
#[derive(Clone, Copy)]
struct Claimed {
    fingerprint: u64,
    sequence: Option<u32>,
    at: std::time::Instant,
}

#[derive(Default)]
struct CaptureGate {
    busy: AtomicBool,
    screenshot_armed: AtomicBool,
    claimed: Mutex<Option<Claimed>>,
}

impl CaptureGate {
    fn suppresses(&self, input: &CaptureInput) -> bool {
        if self.busy.load(Ordering::Acquire) {
            return true;
        }
        if input.image.is_some() && self.screenshot_armed.load(Ordering::Acquire) {
            return true;
        }
        let claimed = *self.claimed.lock().unwrap_or_else(|e| e.into_inner());
        claimed.is_some_and(|c| {
            c.fingerprint == fingerprint(input)
                && (c.at.elapsed() < CLAIM_WINDOW
                    || c.sequence.is_some_and(|seq| seq == input.sequence))
        })
    }
}

/// Content hash of a capture input (text, HTML, file list, image pixels).
fn fingerprint(input: &CaptureInput) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    input.text.hash(&mut hasher);
    input.html.hash(&mut hasher);
    input.rtf.hash(&mut hasher);
    for file in &input.files {
        file.path.hash(&mut hasher);
    }
    if let Some(image) = &input.image {
        (image.width, image.height).hash(&mut hasher);
        image.rgba.hash(&mut hasher);
    }
    hasher.finish()
}

/// Exclusive use of the capture shortcuts' clipboard work. Dropping it reopens the watcher.
pub(crate) struct ShortcutCapture {
    shared: Arc<Shared>,
}

/// Start a shortcut capture, or `None` while another one runs or the services are stopped.
pub(crate) fn begin_shortcut_capture() -> Option<ShortcutCapture> {
    let shared = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()?.upgrade()?;
    if shared.gate.busy.swap(true, Ordering::AcqRel) {
        return None;
    }
    Some(ShortcutCapture { shared })
}

/// Leave images to an armed screenshot shortcut (Windows snips arrive on the clipboard, and GNOME
/// puts a copy there next to the file).
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn set_screenshot_armed(armed: bool) {
    let shared = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(shared) = shared.and_then(|weak| weak.upgrade()) {
        shared.gate.screenshot_armed.store(armed, Ordering::Release);
    }
}

impl ShortcutCapture {
    /// Store `input` into `category` (`None` = All) regardless of the automatic capture setting
    /// and pause, keeping the password-manager blocklist and privacy markers.
    pub(crate) fn capture(
        &self,
        input: CaptureInput,
        category: Option<cloudwind_shelf_core::CategoryId>,
    ) -> anyhow::Result<CaptureOutcome> {
        let sequence = (cfg!(any(windows, target_os = "macos")) && input.sequence != 0)
            .then_some(input.sequence);
        *self.shared.gate.claimed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Claimed {
            fingerprint: fingerprint(&input),
            sequence,
            at: std::time::Instant::now(),
        });
        let policy = self.shared.runtime.with_shelf_settings(|s| CapturePolicy {
            enabled: true,
            paused: false,
            local_capture_only: self.shared.capture_paused.load(Ordering::SeqCst),
            keep_capture_out_of_all: category
                .as_ref()
                .is_some_and(|cid| s.collection_keeps_out_of_all(cid)),
            blocklist: cloudwind_shelf_core::effective_blocklist(&s.excluded_apps),
            detect_secrets: s.detect_secrets,
            ..CapturePolicy::default()
        });
        let _work = self.shared.runtime.begin_background_work();
        let outcome = execute_owned_capture_in_category(
            &*self.shared.store,
            &*self.shared.store,
            input,
            &policy,
            now_secs(),
            category,
        )?;
        if let CaptureOutcome::Stored(items) | CaptureOutcome::Partial { items, .. } = &outcome {
            for result in items {
                if !result.inserted {
                    self.shared.request_link_preview(&result.item);
                }
            }
        }
        Ok(outcome)
    }
}

impl Drop for ShortcutCapture {
    fn drop(&mut self) {
        self.shared.gate.busy.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
mod native {
    use std::{ptr::null_mut, sync::Arc};

    use cloudwind_platform::{watch_clipboard, ClipGuard};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };

    use super::{capture_input, Shared};

    /// The clipboard watcher, owned by the services thread. The pause hotkey lives with the other
    /// global shortcuts on the UI thread (`crate::shortcuts`).
    #[derive(Default)]
    pub(super) struct Capture {
        watcher: Option<ClipGuard>,
    }

    impl Capture {
        pub(super) fn set(&mut self, shared: &Arc<Shared>, on: bool) {
            self.watcher.take();
            if !on {
                return;
            }
            let weak = Arc::downgrade(shared);
            match watch_clipboard(Box::new(move |snapshot| {
                let Some(shared) = weak.upgrade() else { return };
                let policy = shared.policy();
                if !policy.is_active() || shared.runtime.is_shutdown() {
                    return;
                }
                let input = capture_input(snapshot);
                if !shared.gate.suppresses(&input) {
                    shared.capture(input, &policy);
                }
            })) {
                Ok(guard) => self.watcher = Some(guard),
                Err(err) => shared
                    .runtime
                    .record_error(format!("Clipboard capture unavailable: {err}")),
            }
        }
    }

    pub(super) fn pump_messages() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(test)]
mod tests;
