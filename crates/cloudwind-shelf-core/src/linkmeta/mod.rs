//! Opt-in link previews (WP-J): page title and preview image for Link items.
//!
//! **Nothing here touches the network unless the caller creates a [`LinkPreviewer`] and the
//! user turned link previews on** (`ShelfSettings::link_preview_opt_in`). Wire the setting to
//! [`LinkPreviewer::set_enabled`]; turning it off cancels queued work and makes requests no-ops.
//!
//! What a fetch does (see `docs/SHELF_PLAN.md` section 9):
//! - only `http`/`https`, no credentials in the URL, connect timeout 3 s, 6 s for the page
//!   (redirects included) and 6 s for the image;
//! - refuses non-public targets (loopback, RFC 1918, link-local, CGNAT, multicast, `localhost`,
//!   IPv6 ULA/link-local, ...) **after DNS resolution**, on every hop (SSRF guard);
//! - no cookies, a fixed generic User-Agent, no `Accept-Language`, no proxy from the environment;
//! - at most 3 redirects, never `https` -> `http`;
//! - reads at most 512 KB of HTML (stops after `</head>`), parses `<title>`, `og:title`,
//!   `og:image` (relative URLs resolved, `<base href>` honoured) and `twitter:image`, with a
//!   declared favicon as the image fallback when there is no social image;
//! - fetches the image with a 2 MB cap, only `image/*` (not SVG) whose bytes sniff as PNG,
//!   JPEG, GIF, WebP, BMP, ICO or AVIF, and stores it through a caller-supplied [`ImageWriter`]
//!   (e.g. [`sqlite_image_writer`], temp-then-rename into the app-owned `thumbs/` folder).
//!
//! Failures are silent for the user: the completion event carries a [`LinkError`] whose
//! `Display` never contains the URL (links are user data). Log at debug level, and only the
//! host ([`log_host`]).

mod fetch;
pub mod html;
pub mod net;
#[cfg(test)]
mod tests;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::{ItemId, LinkMeta};

pub use fetch::{check_url, sniff_image_ext};
pub use html::{extract as extract_html_meta, HtmlMeta};
pub use net::{
    is_blocked_host_name, is_public_ip, GuardedResolver, HttpClient, HttpRequest, HttpResponse,
    LookupFn, UreqClient, USER_AGENT,
};

/// Limits and switches for link previews. [`Default`] is the production configuration.
#[derive(Debug, Clone)]
pub struct LinkPreviewConfig {
    pub connect_timeout: Duration,
    /// Total time for the page request, redirects and body included.
    pub page_timeout: Duration,
    /// Total time for the image request, redirects and body included.
    pub image_timeout: Duration,
    pub max_redirects: u32,
    pub max_html_bytes: usize,
    pub max_image_bytes: usize,
    /// Also fetch the `og:image` (otherwise only the title).
    pub fetch_images: bool,
    /// Pending requests beyond this are dropped (`request` returns `false`).
    pub queue_capacity: usize,
    /// **Disables the SSRF guard.** Only for tests against a loopback server; never set this
    /// from user-facing configuration.
    pub allow_non_public_targets: bool,
}

impl Default for LinkPreviewConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            page_timeout: Duration::from_secs(6),
            image_timeout: Duration::from_secs(6),
            max_redirects: 3,
            max_html_bytes: 512 * 1024,
            max_image_bytes: 2 * 1024 * 1024,
            fetch_images: true,
            queue_capacity: 32,
            allow_non_public_targets: false,
        }
    }
}

/// Why a preview could not be fetched. `Display` never includes the URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("cancelled")]
    Cancelled,
    #[error("invalid URL")]
    InvalidUrl,
    #[error("unsupported URL scheme")]
    UnsupportedScheme,
    #[error("refused non-public target")]
    BlockedTarget,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("refused redirect from https to http")]
    InsecureRedirect,
    #[error("bad redirect location")]
    BadRedirect,
    #[error("HTTP status {0}")]
    HttpStatus(u16),
    #[error("unsupported content type {0:?}")]
    UnsupportedContentType(String),
    #[error("response too large")]
    TooLarge,
    #[error("timed out")]
    Timeout,
    #[error("network error: {0}")]
    Network(String),
    #[error("could not store preview image: {0}")]
    Write(String),
}

/// Stores a preview image: `(file_name, bytes) -> final path`. Must write atomically
/// (temp file then rename) into an app-owned folder.
pub type ImageWriter = Arc<dyn Fn(&str, &[u8]) -> crate::Result<PathBuf> + Send + Sync>;

/// An [`ImageWriter`] that writes into the store's `thumbs/` folder via
/// [`SqliteStore::write_owned_file`](crate::sqlite::SqliteStore::write_owned_file), so the image
/// is removed together with its item.
#[cfg(feature = "sqlite")]
pub fn sqlite_image_writer(store: Arc<crate::sqlite::SqliteStore>) -> ImageWriter {
    Arc::new(move |name, data| store.write_owned_file(name, data, true))
}

/// Events from the previewer. Delivered on the caller's thread (for [`Fetching`] and
/// [`Cancelled`] from `request`/`set_enabled`) or the worker thread (for [`Done`]); keep the
/// handler short and non-blocking.
///
/// [`Fetching`]: LinkEvent::Fetching
/// [`Cancelled`]: LinkEvent::Cancelled
/// [`Done`]: LinkEvent::Done
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// A request was accepted; the item is now "fetching" (show a spinner).
    Fetching(ItemId),
    /// The kill switch dropped this item's pending or in-flight request.
    Cancelled(ItemId),
    /// Finished. On `Ok`, store the meta (e.g. `SqliteStore::set_link_meta`). `image_error`
    /// says why the page's preview image was not stored (debug logging only).
    Done {
        item: ItemId,
        result: Result<LinkMeta, LinkError>,
        image_error: Option<LinkError>,
    },
}

/// Event handler.
pub type EventFn = Arc<dyn Fn(LinkEvent) + Send + Sync>;

/// The host of a link, for logs (never log the full URL). `"?"` if it does not parse.
pub fn log_host(raw_url: &str) -> String {
    url::Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "?".to_owned())
}

struct Job {
    item: ItemId,
    url: String,
    generation: u64,
}

struct State {
    enabled: bool,
    generation: u64,
    /// Items queued or in flight for the current generation.
    fetching: HashSet<ItemId>,
    /// Jobs waiting for the worker.
    queue: VecDeque<Job>,
    /// Queue slots reserved by `request()` while delivering `LinkEvent::Fetching` before enqueueing.
    reserved: usize,
    closed: bool,
}

struct Shared {
    /// Lock-free mirrors of `State::enabled` / `State::generation` (updated under `state`).
    enabled: AtomicBool,
    generation: AtomicU64,
    capacity: usize,
    state: Mutex<State>,
    cv: Condvar,
    on_event: EventFn,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

struct ReserveGuard<'a>(&'a Shared, bool);

impl Drop for ReserveGuard<'_> {
    fn drop(&mut self) {
        if self.1 {
            let mut st = self.0.state();
            st.reserved = st.reserved.saturating_sub(1);
        }
    }
}

/// Background link-preview fetcher: one worker thread, a bounded queue, per-item "fetching"
/// state, de-duplication and a kill switch.
pub struct LinkPreviewer {
    shared: Arc<Shared>,
    cfg: LinkPreviewConfig,
}

impl LinkPreviewer {
    /// Production previewer: [`UreqClient`] with the SSRF guard (unless the config disables it).
    pub fn new(
        enabled: bool,
        cfg: LinkPreviewConfig,
        writer: ImageWriter,
        on_event: EventFn,
    ) -> Self {
        let client = Arc::new(UreqClient::new(&cfg));
        Self::with_client(enabled, cfg, client, writer, on_event)
    }

    /// Previewer with an injected HTTP client (tests, or a different transport).
    pub fn with_client(
        enabled: bool,
        cfg: LinkPreviewConfig,
        client: Arc<dyn HttpClient>,
        writer: ImageWriter,
        on_event: EventFn,
    ) -> Self {
        let capacity = cfg.queue_capacity.max(1);
        let shared = Arc::new(Shared {
            enabled: AtomicBool::new(enabled),
            generation: AtomicU64::new(0),
            capacity,
            state: Mutex::new(State {
                enabled,
                generation: 0,
                fetching: HashSet::new(),
                queue: VecDeque::with_capacity(capacity),
                reserved: 0,
                closed: false,
            }),
            cv: Condvar::new(),
            on_event,
        });
        let worker_shared = Arc::clone(&shared);
        let worker_cfg = cfg.clone();
        std::thread::Builder::new()
            .name("cloudwind-linkmeta".into())
            .spawn(move || worker(worker_shared, worker_cfg, client, writer))
            .expect("spawn link preview worker");
        Self { shared, cfg }
    }

    /// Queue a preview fetch for `item`. Returns `true` if it was queued; `false` if previews
    /// are disabled, the URL is not an acceptable `http(s)` link, the item is already queued or
    /// in flight (de-duplication), or the queue is full. Emits [`LinkEvent::Fetching`] when
    /// queued (guaranteed to be delivered before [`LinkEvent::Done`] for this request).
    pub fn request(&self, item: ItemId, url: &str) -> bool {
        if !self.is_enabled() || check_url(url, &self.cfg).is_err() {
            return false;
        }
        let generation = {
            let mut st = self.shared.state();
            if !st.enabled
                || st.closed
                || st.queue.len() + st.reserved >= self.shared.capacity
                || !st.fetching.insert(item.clone())
            {
                return false;
            }
            st.reserved += 1;
            st.generation
        };
        let mut guard = ReserveGuard(&self.shared, true);
        // Deliver `Fetching` before making the job visible to the worker, so a fast worker can
        // never emit `Done` ahead of `Fetching`.
        (self.shared.on_event)(LinkEvent::Fetching(item.clone()));
        {
            let mut st = self.shared.state();
            st.reserved -= 1;
            guard.1 = false;
            if st.generation == generation && !st.closed {
                st.queue.push_back(Job {
                    item,
                    url: url.to_owned(),
                    generation,
                });
                self.shared.cv.notify_one();
            }
        }
        true
    }

    /// Whether `item` is queued or being fetched (for a per-card spinner).
    pub fn is_fetching(&self, item: &ItemId) -> bool {
        self.shared.state().fetching.contains(item)
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::SeqCst)
    }

    /// The kill switch. `false` cancels all queued and in-flight work (each gets
    /// [`LinkEvent::Cancelled`], and no image is written afterwards) and turns `request` into a
    /// no-op. `true` re-enables new requests.
    pub fn set_enabled(&self, enabled: bool) {
        if enabled {
            let mut st = self.shared.state();
            st.enabled = true;
            self.shared.enabled.store(true, Ordering::SeqCst);
            return;
        }
        let dropped: Vec<ItemId> = {
            let mut st = self.shared.state();
            st.enabled = false;
            st.generation += 1;
            self.shared.enabled.store(false, Ordering::SeqCst);
            self.shared.generation.store(st.generation, Ordering::SeqCst);
            st.queue.clear();
            st.fetching.drain().collect()
        };
        for item in dropped {
            (self.shared.on_event)(LinkEvent::Cancelled(item));
        }
    }
}

impl Drop for LinkPreviewer {
    fn drop(&mut self) {
        // Silently abandon pending work; the worker exits as soon as it wakes.
        let mut st = self.shared.state();
        st.enabled = false;
        st.generation += 1;
        self.shared.enabled.store(false, Ordering::SeqCst);
        self.shared.generation.store(st.generation, Ordering::SeqCst);
        st.queue.clear();
        st.closed = true;
        self.shared.cv.notify_all();
    }
}

/// File name stem for an item's preview image (`link-<sanitized id>`).
fn image_stem(item: &ItemId) -> String {
    let id: String = item
        .0
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    format!("link-{id}")
}

fn worker(
    shared: Arc<Shared>,
    cfg: LinkPreviewConfig,
    client: Arc<dyn HttpClient>,
    writer: ImageWriter,
) {
    loop {
        let job = {
            let mut st = shared.state();
            loop {
                if let Some(job) = st.queue.pop_front() {
                    break job;
                }
                if st.closed {
                    return;
                }
                st = shared.cv.wait(st).unwrap_or_else(|p| p.into_inner());
            }
        };
        let current = || shared.generation.load(Ordering::SeqCst) == job.generation;
        if !current() {
            continue; // cancelled while queued; already reported
        }
        let cancelled = || !current();
        let res = fetch::fetch_link(
            client.as_ref(),
            &cfg,
            &writer,
            &image_stem(&job.item),
            &job.url,
            &cancelled,
        );
        // Only the generation that queued the job may finish it.
        {
            let mut st = shared.state();
            if st.generation != job.generation {
                continue;
            }
            st.fetching.remove(&job.item);
        }
        let (result, image_error) = match res {
            Ok(f) => (
                Ok(LinkMeta {
                    title: f.title,
                    description: f.description,
                    image: f.image,
                    image_kind: f.image_kind,
                    favicon: f.favicon,
                    fetched_at: crate::now_secs(),
                }),
                f.image_error,
            ),
            Err(e) => (Err(e), None),
        };
        (shared.on_event)(LinkEvent::Done {
            item: job.item,
            result,
            image_error,
        });
    }
}
