//! Feed serving and link-side pull/push orchestration.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cloudwind_core::{
    base64::{engine::general_purpose::STANDARD, Engine},
    hash_reader,
};
use cloudwind_shelf_core::{
    capture::{CaptureItemResult, CapturePolicy, DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_TEXT_BYTES},
    sqlite::{
        peer_feed::{FeedCapture, FeedCursor, FeedPosition},
        SqliteStore,
    },
    DeviceSyncSettings, Kind, Payload,
};
use serde::{Deserialize, Serialize};

use super::receive::{ClipboardWriter, ReceiveState, Want};
use super::{Peer, PeerBody, PeerConn, PeerError, PeerFeed, PeerOs, PeerResponse, PROTOCOL};
use crate::{lan_http::Request, shelf_runtime::BatchTransferUpdate};

const LISTENERS: usize = 8;
const WAIT: Duration = Duration::from_secs(45);
const PUSH_DELAY: Duration = Duration::from_secs(2);
pub(super) const BLOB_IDLE: Duration = Duration::from_secs(15);
pub(super) const JSON_LIMIT: u64 = 8 << 20;
pub(super) const INLINE_LIMIT: usize = 64 << 10;
pub(super) const RICH_LIMIT: usize = 1 << 20;
pub(super) const LIVE_MS: u64 = 15_000;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum ClipKind {
    Text,
    Link,
    Color,
    Image,
    File,
}

impl ClipKind {
    pub(super) fn allowed(self, settings: &DeviceSyncSettings, size: u64) -> bool {
        match self {
            Self::Text | Self::Color => settings.text && size <= DEFAULT_MAX_TEXT_BYTES as u64,
            Self::Link => settings.links && size <= DEFAULT_MAX_TEXT_BYTES as u64,
            Self::Image => settings.images && size <= DEFAULT_MAX_IMAGE_BYTES as u64,
            Self::File => settings.files && size <= settings.max_file_bytes(),
        }
    }

    pub(super) fn is_file(self) -> bool {
        matches!(self, Self::Image | Self::File)
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Formats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtf: Option<String>,
}

impl Formats {
    fn is_empty(&self) -> bool {
        self.html.is_none() && self.rtf.is_none()
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Entry {
    pub seq: u64,
    pub uid: String,
    pub group: String,
    pub group_size: usize,
    pub group_index: usize,
    pub age_ms: u64,
    pub kind: ClipKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Formats::is_empty")]
    pub formats: Formats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Page {
    pub v: u32,
    pub cursor: String,
    #[serde(default)]
    pub reset: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    more: bool,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Only a group observed on a caught-up connection can be live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_group: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outbox: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<String>,
    /// How long the source held the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held_ms: Option<u64>,
    /// How long the request and its answer were on the way, noted by the receiver.
    #[serde(skip)]
    pub on_the_way: Duration,
}

#[derive(Deserialize, Serialize)]
struct Offer {
    v: u32,
    epoch: String,
    cursor: String,
    entries: Vec<Entry>,
    #[serde(default)]
    live_group: Option<String>,
}

pub(super) trait BlobReader: Read + Seek + Send {}
impl<T: Read + Seek + Send> BlobReader for T {}

pub(super) struct Blob {
    pub reader: Box<dyn BlobReader>,
    pub size: u64,
    pub sha: String,
}

pub(crate) trait LibraryFeed: Send + Sync {
    fn tip(&self, peer: &Peer) -> Option<String>;
    fn pull(&self, conn: &dyn PeerConn, tip: &str) -> Result<(), PeerError>;
    fn handle(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool;
    fn push(&self, _conn: &dyn PeerConn) -> Result<(), PeerError> { Ok(()) }
    fn upload(&self, _peer: &Peer, _hash: &str, _req: &mut Request<'_>) -> bool { false }
    fn forget(&self, _peer: &str) {}
    /// This content came with the clipboard. What the collections had loaded of it can go.
    fn arrived(&self, _hash: &str) {}
}

pub(crate) struct FeedPolicy {
    pub settings: DeviceSyncSettings,
    pub capture: CapturePolicy,
}

type PeerLookup = dyn Fn(&str) -> Option<Peer> + Send + Sync;
type Progress = dyn Fn(BatchTransferUpdate) + Send + Sync;

pub(crate) struct SyncFeed {
    pub(super) store: Arc<SqliteStore>,
    pub(super) policy: Box<dyn Fn() -> FeedPolicy + Send + Sync>,
    pub(super) lookup: Box<PeerLookup>,
    pub(super) clipboard: Arc<dyn ClipboardWriter>,
    pub(super) received_dir: Box<dyn Fn() -> PathBuf + Send + Sync>,
    pub(super) progress: Box<Progress>,
    outbox: Box<dyn Fn(&str) -> bool + Send + Sync>,
    outbox_gen: Option<Box<dyn Fn(&str) -> Option<u64> + Send + Sync>>,
    signaled_outbox: Mutex<HashMap<String, u64>>,
    pub(super) library: Option<Arc<dyn LibraryFeed>>,
    policy_generation: AtomicU64,
    listeners: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub(super) receive: ReceiveState,
}

impl SyncFeed {
    /// All dependencies are supplied by the agent. Lookup must return the *current* pairing.
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        policy: impl Fn() -> FeedPolicy + Send + Sync + 'static,
        lookup: impl Fn(&str) -> Option<Peer> + Send + Sync + 'static,
        clipboard: Arc<dyn ClipboardWriter>,
        received_dir: impl Fn() -> PathBuf + Send + Sync + 'static,
        progress: impl Fn(BatchTransferUpdate) + Send + Sync + 'static,
        outbox: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            policy: Box::new(policy),
            lookup: Box::new(lookup),
            clipboard,
            received_dir: Box::new(received_dir),
            progress: Box::new(progress),
            outbox: Box::new(outbox),
            outbox_gen: None,
            signaled_outbox: Mutex::default(),
            library: None,
            policy_generation: AtomicU64::new(0),
            listeners: Mutex::default(),
            receive: ReceiveState::default(),
        }
    }

    pub(crate) fn has_listener(&self, peer_id: &str) -> bool {
        lock(&self.listeners).contains_key(peer_id)
    }

    /// Supply a per-peer outbox generation signal (`Some(gen)` while items wait, `None` when
    /// empty) so `poll()` wakes immediately on new Quick Send items without spinning while a
    /// download is already in progress.
    pub(crate) fn with_outbox_signal(
        mut self,
        signal: impl Fn(&str) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.outbox_gen = Some(Box::new(signal));
        self
    }

    fn outbox_state(&self, id: &str) -> (bool, Option<u64>) {
        if let Some(signal) = &self.outbox_gen {
            let gen = signal(id);
            (gen.is_some(), gen)
        } else {
            ((self.outbox)(id), None)
        }
    }

    pub(crate) fn with_library(mut self, library: Arc<dyn LibraryFeed>) -> Self {
        self.library = Some(library);
        self
    }

    /// The live clipboard carries what goes to All, so it stops while All stays on this device.
    pub(super) fn policy(&self) -> FeedPolicy {
        let mut policy = (self.policy)();
        policy.settings.enabled = policy.settings.enabled && self.live_clips();
        policy
    }

    fn library_peer(&self, id: &str) -> Option<Peer> {
        let peer = (self.lookup)(id)?;
        (peer.sync_collections && self.policy().settings.collections).then_some(peer)
    }

    fn library_tip(&self, id: &str) -> Option<String> {
        self.library.as_ref()?.tip(&self.library_peer(id)?)
    }

    fn current_sender(&self, id: &str) -> Option<(Peer, FeedPolicy)> {
        let peer = (self.lookup)(id)?;
        let policy = self.policy();
        (peer.is_computer() && peer.allow_send && policy.settings.enabled).then_some((peer, policy))
    }

    fn describe(
        &self,
        peer: &Peer,
        policy: &FeedPolicy,
        seq: u64,
        now: u64,
        blob_only: bool,
    ) -> Option<(Entry, Option<Blob>)> {
        let captured = self.store.peer_feed_item(seq, now).ok()??;
        let item = captured.item;
        if (captured.remote && peer.os == PeerOs::Macos)
            || item
                .origin
                .app
                .as_ref()
                .is_some_and(|app| policy.capture.is_blocklisted_source(app))
        {
            return None;
        }
        let kind = match item.kind {
            Kind::Link => ClipKind::Link,
            Kind::Color => ClipKind::Color,
            Kind::Text => ClipKind::Text,
            _ if captured.bitmap => ClipKind::Image,
            _ => ClipKind::File,
        };
        let size = item.payload.size();
        if !kind.allowed(&policy.settings, size) {
            return None;
        }
        let mut entry = Entry {
            seq,
            uid: captured.uid,
            group: String::new(),
            group_size: 0,
            group_index: 0,
            age_ms: 0,
            kind,
            text: None,
            formats: Formats::default(),
            app: item.origin.app.map(|app| app.name),
            name: None,
            mime: None,
            size: None,
            sha256: None,
        };
        let blob = match item.payload {
            Payload::PendingFile { .. } => return None,
            Payload::File {
                path,
                name,
                mime,
                sha256,
                ..
            } => {
                if !path.metadata().ok()?.is_file() {
                    return None;
                }
                let mut file = File::open(&path).ok()?;
                let original = captured.file_modified.as_deref()?;
                let meta = file.metadata().ok()?;
                if !meta.is_file()
                    || meta.len() != size
                    || stamp(&meta).as_deref() != Some(original)
                {
                    return None;
                }
                let sha = match sha256 {
                    Some(sha) if valid_hex(&sha, 64) => sha,
                    _ => {
                        let (sha, actual) =
                            hash_reader((&mut file).take(size.saturating_add(1))).ok()?;
                        if actual != size
                            || stamp(&file.metadata().ok()?).as_deref() != Some(original)
                        {
                            return None;
                        }
                        file.rewind().ok()?;
                        sha
                    }
                };
                entry.name = Some(name);
                entry.mime = Some(mime);
                entry.size = Some(size);
                entry.sha256 = Some(sha.clone());
                blob_only.then(|| Blob {
                    reader: Box::new(file),
                    size,
                    sha,
                })
            }
            Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                // Privacy is independent of whether local shelf concealment is enabled.
                if cloudwind_shelf_core::secrets::detect_secret(&text).is_some() {
                    return None;
                }
                if !blob_only {
                    entry.formats = Formats {
                        html: captured.formats.html.as_deref().map(|v| {
                            let html =
                                cloudwind_platform::rich_text::cf_html_document(v).unwrap_or(v);
                            STANDARD.encode(html)
                        }),
                        rtf: captured.formats.rtf.map(|v| STANDARD.encode(v)),
                    };
                }
                if text.len() <= INLINE_LIMIT {
                    entry.text = Some(text);
                    None
                } else {
                    let (sha, _) = hash_reader(text.as_bytes()).ok()?;
                    entry.size = Some(size);
                    entry.sha256 = Some(sha.clone());
                    blob_only.then(|| Blob {
                        reader: Box::new(Cursor::new(text.into_bytes())),
                        size,
                        sha,
                    })
                }
            }
        };
        Some((entry, blob))
    }

    pub(super) fn page(
        &self,
        id: &str,
        after: Option<&FeedCursor>,
        caught_up: bool,
    ) -> Result<Page, PeerError> {
        let generation = self.policy_generation.load(Ordering::Acquire);
        let now = now_ms();
        let window = self
            .store
            .peer_feed_window(after, now)
            .map_err(local_error)?;
        let mut groups = Vec::new();
        let mut cursor = window.cursor.clone();
        if let Some((peer, policy)) = self.current_sender(id) {
            let mut bytes = 1024;
            let entry_bytes = |entry: &Entry| {
                // Inline text can JSON-escape to six bytes per input byte.
                (1024
                    + 6 * entry.text.as_ref().map_or(0, String::len)
                    + entry.formats.html.as_ref().map_or(0, String::len)
                    + entry.formats.rtf.as_ref().map_or(0, String::len)) as u64
            };
            for group in window.positions.chunk_by(|a, b| a.group == b.group) {
                let mut entries: Vec<_> = group
                    .iter()
                    .filter_map(|p| self.page_entry(&peer, &policy, p, now))
                    .collect();
                let size = entries.len();
                for (index, entry) in entries.iter_mut().enumerate() {
                    entry.group_size = size;
                    entry.group_index = index;
                }
                let mut group_bytes = entries.iter().map(entry_bytes).sum::<u64>();
                if group_bytes > JSON_LIMIT - 1024 {
                    // Formats are optional. Prefer the complete copy over an oversized reply.
                    for entry in &mut entries {
                        entry.formats = Formats::default();
                    }
                    group_bytes = entries.iter().map(entry_bytes).sum();
                }
                if bytes + group_bytes > JSON_LIMIT {
                    cursor.seq = group[0].seq - 1;
                    break;
                }
                bytes += group_bytes;
                if !entries.is_empty() {
                    groups.push(entries);
                }
            }
        }
        // A settings or permission change during file inspection invalidates the whole answer.
        if generation != self.policy_generation.load(Ordering::Acquire) {
            return Ok(Page {
                v: PROTOCOL,
                cursor: after
                    .map_or_else(|| format!("{}.0", window.cursor.epoch), ToString::to_string),
                reset: false,
                more: false,
                entries: Vec::new(),
                live_group: None,
                outbox: self.outbox_state(id).0,
                library: self.library_tip(id),
                held_ms: None,
                on_the_way: Duration::ZERO,
            });
        }
        let elapsed = now_ms().saturating_sub(now);
        for entry in groups.iter_mut().flatten() {
            entry.age_ms = entry.age_ms.saturating_add(elapsed);
        }
        let more = cursor.seq < window.cursor.seq;
        let live_group = (caught_up && !window.reset && !more)
            .then(|| groups.last()?.first())
            .flatten()
            .filter(|entry| entry.age_ms <= LIVE_MS)
            .map(|entry| entry.group.clone());
        Ok(Page {
            v: PROTOCOL,
            cursor: cursor.to_string(),
            reset: window.reset,
            more,
            entries: groups.into_iter().flatten().collect(),
            live_group,
            outbox: self.outbox_state(id).0,
            library: self.library_tip(id),
            held_ms: None,
            on_the_way: Duration::ZERO,
        })
    }

    fn page_entry(
        &self,
        peer: &Peer,
        policy: &FeedPolicy,
        pos: &FeedPosition,
        now: u64,
    ) -> Option<Entry> {
        let mut entry = self.describe(peer, policy, pos.seq, now, false)?.0;
        entry.group.clone_from(&pos.group);
        entry.age_ms = now.saturating_sub(pos.captured_ms);
        Some(entry)
    }

    fn poll(
        &self,
        id: &str,
        after: Option<&FeedCursor>,
        wait: Duration,
        clips: bool,
        library_after: Option<&str>,
        mut caught_up: bool,
    ) -> Result<Option<Page>, PeerError> {
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut listeners = lock(&self.listeners);
            if listeners.len() >= LISTENERS && !listeners.contains_key(id) {
                return Ok(None);
            }
            // The older poll of a device that has connected again only holds a dead connection.
            if let Some(older) = listeners.insert(id.to_owned(), cancelled.clone()) {
                older.store(true, Ordering::Release);
                drop(listeners);
                self.store.wake_peer_feed();
            }
        }
        let _listener = Listener {
            feed: self,
            id,
            cancelled: cancelled.clone(),
        };
        let start = Instant::now();
        let policy = self.policy_generation.load(Ordering::Acquire);
        loop {
            let generation = self.store.peer_feed_generation();
            if cancelled.load(Ordering::Acquire) || (self.lookup)(id).is_none() {
                return Err(PeerError::Stopped);
            }
            let (has_outbox, outbox_gen) = self.outbox_state(id);
            if !has_outbox {
                lock(&self.signaled_outbox).remove(id);
            }
            let outbox_wake = has_outbox
                && match outbox_gen {
                    Some(g) => !caught_up || lock(&self.signaled_outbox).get(id).copied() != Some(g),
                    None => true,
                };
            let page = if clips {
                self.page(id, after, caught_up)?
            } else {
                Page {
                    v: PROTOCOL,
                    cursor: after.map_or_else(String::new, ToString::to_string),
                    reset: false,
                    more: false,
                    entries: Vec::new(),
                    live_group: None,
                    outbox: has_outbox,
                    library: self.library_tip(id),
                    held_ms: None,
                    on_the_way: Duration::ZERO,
                }
            };
            if page.reset
                || outbox_wake
                || !page.entries.is_empty()
                || (clips && after.is_some_and(|c| c.to_string() != page.cursor))
                || start.elapsed() >= wait
                || (clips && self.current_sender(id).is_none() && page.library.is_none())
                || page.library.as_deref() != library_after
                || policy != self.policy_generation.load(Ordering::Acquire)
            {
                if page.outbox {
                    if let Some(g) = outbox_gen {
                        lock(&self.signaled_outbox).insert(id.to_owned(), g);
                    }
                }
                return Ok(Some(page));
            }
            caught_up = true;
            self.store
                .wait_peer_feed(generation, wait.saturating_sub(start.elapsed()));
        }
    }

    fn blob(&self, id: &str, seq: u64, sha: &str) -> Option<Blob> {
        if !valid_hex(sha, 64) {
            return None;
        }
        let (peer, policy) = self.current_sender(id)?;
        let blob = self.describe(&peer, &policy, seq, now_ms(), true)?.1?;
        (blob.sha == sha && self.current_sender(id).is_some()).then_some(blob)
    }

    fn get_blob(&self, id: &str, sha: &str, req: &mut Request<'_>) {
        let generation = self.policy_generation.load(Ordering::Acquire);
        let Some(seq) = query(&req.query, "seq").and_then(|s| s.parse().ok()) else {
            return reply(req, 400, &serde_json::json!({"error":"invalid_seq"}));
        };
        let Some(mut blob) = self
            .blob(id, seq, sha)
            .filter(|_| generation == self.policy_generation.load(Ordering::Acquire))
        else {
            return reply(req, 404, &serde_json::json!({"error":"clip_unavailable"}));
        };
        let range = req.header("Range");
        let offset = match range {
            None => 0,
            Some(value) => match value
                .strip_prefix("bytes=")
                .and_then(|v| v.strip_suffix('-'))
                .and_then(|v| v.parse::<u64>().ok())
            {
                Some(offset) if offset < blob.size => offset,
                _ => {
                    return req.respond_empty(
                        416,
                        &[("Content-Range", &format!("bytes */{}", blob.size))],
                    )
                }
            },
        };
        if blob.reader.seek(SeekFrom::Start(offset)).is_err() {
            return req.respond_empty(404, &[]);
        }
        let size = blob.size;
        let etag = format!("\"{sha}\"");
        let content_range = format!("bytes {offset}-{}/{size}", size.saturating_sub(1));
        let mut headers = vec![
            ("ETag", etag.as_str()),
            ("Accept-Ranges", "bytes"),
            ("Content-Type", "application/octet-stream"),
        ];
        if range.is_some() {
            headers.push(("Content-Range", &content_range));
        }
        let partial = range.is_some();
        let mut checked = |buf: &mut [u8]| {
            if generation != self.policy_generation.load(Ordering::Acquire)
                || self.current_sender(id).is_none()
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            blob.reader.read(buf)
        };
        req.respond_stream(
            if partial { 206 } else { 200 },
            &headers,
            size - offset,
            &mut ReadFn(&mut checked),
        );
    }

    fn push_step(
        &self,
        conn: &dyn PeerConn,
        cursor: &mut Option<FeedCursor>,
        caught_up: bool,
    ) -> Result<bool, PeerError> {
        let id = conn.peer().id;
        if self.current_sender(&id).is_none()
            || !conn.remote().accepts
            || lock(&self.listeners).contains_key(&id)
        {
            return Ok(false);
        }
        let page = self.page(&id, cursor.as_ref(), caught_up)?;
        let next = FeedCursor::parse(&page.cursor).ok_or_else(protocol_error)?;
        // Re-offer while there are pending transfers even when the peer has advanced.
        let offer = Offer {
            v: PROTOCOL,
            epoch: next.epoch.clone(),
            cursor: page.cursor,
            entries: page.entries,
            live_group: page.live_group,
        };
        let data = serde_json::to_vec(&offer).map_err(local_error)?;
        let response = conn.request("POST", "peer/feed", PeerBody::Json(&data), BLOB_IDLE)?;
        if response.status == 403 {
            return Ok(false);
        }
        let want: Want = read_json(response)?;
        let seen = FeedCursor::parse(&want.cursor);
        *cursor = seen
            .clone()
            .filter(|c| c.epoch == next.epoch && c.seq <= next.seq);
        if cursor.is_none() {
            // This starts a new feed if the other device has seen more than this one remembers.
            self.store
                .peer_feed_window(seen.as_ref(), now_ms())
                .map_err(local_error)?;
            return Ok(false);
        }
        for wanted in want.want.into_iter().take(200) {
            if conn.stopped() || lock(&self.listeners).contains_key(&id) {
                break;
            }
            let Some(seq) = want.sequences.get(&wanted).copied() else {
                continue;
            };
            let Some(mut blob) = self.blob(&id, seq, &wanted) else {
                // Tell one-way receivers the pending source blob has gone away.
                let _ = conn.request(
                    "DELETE",
                    &format!("peer/blob/{wanted}?seq={seq}"),
                    PeerBody::Empty,
                    BLOB_IDLE,
                )?;
                continue;
            };
            let mut offset = want.offsets.get(&wanted).copied().unwrap_or(0);
            // The receiver can have all the bytes without having committed the item yet.
            if offset > blob.size {
                offset = 0;
            }
            if blob.reader.seek(SeekFrom::Start(offset)).is_err() {
                continue;
            }
            let mut read = |buf: &mut [u8]| {
                if conn.stopped() || self.current_sender(&id).is_none() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                blob.reader.read(buf)
            };
            let len = blob.size - offset;
            let response = conn.request(
                "PUT",
                &format!(
                    "peer/blob/{wanted}?size={}&offset={offset}&seq={seq}",
                    blob.size
                ),
                PeerBody::Stream {
                    len,
                    reader: &mut ReadFn(&mut read),
                },
                BLOB_IDLE,
            )?;
            if !matches!(response.status, 200 | 202 | 403 | 404 | 409 | 422) {
                return Err(protocol_error());
            }
        }
        Ok(!page.more && cursor.as_ref() == Some(&next))
    }

    /// The next page, or nothing when the other device refuses.
    fn ask(&self, conn: &dyn PeerConn, path: &str) -> Result<Option<Page>, PeerError> {
        let asked = Instant::now();
        let response = conn.request("GET", path, PeerBody::Empty, WAIT + Duration::from_secs(5))?;
        if matches!(response.status, 403 | 429) {
            return Ok(None);
        }
        let mut page: Page = read_json(response)?;
        if page.v != PROTOCOL {
            return Err(protocol_error());
        }
        // The answer can wait on the line behind a large file.
        if let Some(held) = page.held_ms {
            page.on_the_way = asked.elapsed().saturating_sub(Duration::from_millis(held));
        }
        Ok(Some(page))
    }

    fn pull(&self, conn: &dyn PeerConn) -> Result<(), PeerError> {
        let mut library_after = None;
        let mut caught_up = false;
        while !conn.stopped() {
            let peer = conn.peer();
            let remote = conn.remote();
            let settings = self.policy().settings;
            let clips = settings.enabled && peer.allow_receive && remote.sends;
            let library = self
                .library
                .as_ref()
                .filter(|_| settings.collections && peer.sync_collections && remote.collections);
            if !clips && library.is_none() {
                return Ok(());
            }

            if clips {
                self.download_pending(conn)?;
            }
            let mut path = format!(
                "peer/feed?wait=45&clips={}&live={}",
                u8::from(clips),
                u8::from(caught_up)
            );
            if let Some(cursor) = self.cursor_for(&peer.id) {
                path.push_str(&format!("&after={cursor}"));
            }
            if let Some(tip) = library_after.as_deref() {
                path.push_str(&format!("&library={tip}"));
            }
            let Some(page) = self.ask(conn, &path)? else {
                return Ok(());
            };
            if page.outbox {
                conn.outbox_ready();
            }
            // A new copy goes first. Reading the collections can take as long as a large file, and
            // would fetch the files of this very copy a first time.
            let tip = page.library.clone();
            caught_up = clips && !page.more;
            if clips {
                self.apply_page(&peer.id, page)?;
                self.download_pending(conn)?;
            }
            if let (Some(library), Some(tip)) = (library, tip) {
                library.pull(conn, &tip)?;
                library_after = Some(tip);
            }
        }
        Ok(())
    }
}

impl PeerFeed for SyncFeed {
    fn live_clips(&self) -> bool {
        self.store
            .category_shared(&cloudwind_shelf_core::CategoryId("all".into()))
            != Some(false)
    }

    fn run(&self, conn: Arc<dyn PeerConn>) -> Result<(), PeerError> {
        let peer = conn.peer();
        let remote = conn.remote();
        let settings = self.policy().settings;
        let can_push_clips = settings.enabled && peer.allow_send && remote.accepts;
        let can_push_library = settings.collections && peer.sync_collections
            && remote.collections && self.library.is_some();
        if !can_push_clips && !can_push_library {
            return self.pull(&*conn);
        }
        let can_pull = (peer.allow_receive && remote.sends)
            || (peer.sync_collections
                && remote.collections
                && self.library.is_some()
                && self.policy().settings.collections);
        let push = |stop: &AtomicBool| -> Result<(), PeerError> {
            let heartbeat = Instant::now() + Duration::from_secs(60);
            let mut cursor = remote.feed_cursor.as_deref().and_then(FeedCursor::parse);
            let mut caught_up = false;
            let mut last_listening = Instant::now();
            while !stop.load(Ordering::Acquire)
                && (can_pull || Instant::now() < heartbeat)
                && !conn.stopped()
                && ((self.current_sender(&peer.id).is_some() && conn.remote().accepts)
                    || (self.library_peer(&peer.id).is_some() && conn.remote().collections))
            {
                let generation = self.store.peer_feed_generation();
                if lock(&self.listeners).contains_key(&peer.id) {
                    last_listening = Instant::now();
                    cursor = conn
                        .remote()
                        .feed_cursor
                        .as_deref()
                        .and_then(FeedCursor::parse);
                    caught_up = false;
                } else if last_listening.elapsed() >= PUSH_DELAY {
                    let result = (|| {
                        if self.current_sender(&peer.id).is_some() && conn.remote().accepts {
                            caught_up = self.push_step(&*conn, &mut cursor, caught_up)?;
                        }
                        if let Some(library) = self.library.as_ref().filter(|_| can_push_library) {
                            library.push(&*conn)?;
                        }
                        Ok(())
                    })();
                    // A healthy incoming poll can keep this link open indefinitely. Retry an
                    // interrupted push here so that the dial-only path can still make progress.
                    match result {
                        Err(PeerError::Offline(_)) if can_pull => {
                            conn.wait_stopped(PUSH_DELAY);
                            continue;
                        }
                        result => result?,
                    }
                }
                // The timed wake also probes a one-way peer after an interrupted push.
                self.store.wait_peer_feed(generation, PUSH_DELAY);
            }
            Ok(())
        };
        let stop = AtomicBool::new(false);
        if !can_pull {
            return push(&stop);
        }
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new()
                .name("peer-feed-push".into())
                .stack_size(256 * 1024)
                .spawn_scoped(scope, || push(&stop))
                .map_err(local_error)?;
            let result = self.pull(&*conn);
            stop.store(true, Ordering::Release);
            self.store.wake_peer_feed();
            result.and(thread.join().unwrap_or_else(|_| Err(protocol_error())))
        })
    }

    fn handle(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool {
        let id = &peer.id;
        let names_item = req.method != "PUT" && query(&req.query, "item").is_some();
        if route == "library" || (route.starts_with("blob/") && names_item) {
            if let Some((library, peer)) = self.library.as_ref().zip(self.library_peer(id)) {
                return library.handle(&peer, route, req);
            }
            req.respond_empty(403, &[]);
            return true;
        }
        if req.method == "PUT" {
            if let Some((library, current, hash)) = self.library.as_ref()
                .zip(self.library_peer(id)).and_then(|(library, peer)|
                    route.strip_prefix("blob/").map(|hash| (library, peer, hash))) {
                if query(&req.query, "seq").is_none() && library.upload(&current, hash, req) {
                    return true;
                }
            }
        }
        if !peer.is_computer() && (route == "feed" || route.starts_with("blob/")) {
            req.respond_empty(403, &[]);
            return true;
        }
        match (req.method.as_str(), route) {
            ("GET", "feed") => {
                let start = Instant::now();
                let after = query(&req.query, "after").and_then(FeedCursor::parse);
                let wait = query(&req.query, "wait")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                let clips = query(&req.query, "clips") != Some("0");
                let library = query(&req.query, "library");
                let caught_up = query(&req.query, "live") == Some("1");
                match self.poll(
                    id,
                    after.as_ref(),
                    Duration::from_secs(wait).min(WAIT),
                    clips,
                    library,
                    caught_up,
                ) {
                    Ok(Some(mut page)) => {
                        page.held_ms = Some(start.elapsed().as_millis() as u64);
                        reply(req, 200, &page)
                    }
                    Ok(None) => req.respond_empty(429, &[]),
                    Err(PeerError::Stopped) => req.respond_empty(401, &[]),
                    Err(_) => req.respond_empty(500, &[]),
                }
            }
            ("POST", "feed") => {
                if req.body_len() > JSON_LIMIT {
                    req.respond_empty(413, &[]);
                    return true;
                }
                let result = serde_json::from_reader::<_, Offer>(io::BufReader::new(&mut *req))
                    .ok()
                    .filter(|offer| {
                        FeedCursor::parse(&offer.cursor).is_some_and(|c| c.epoch == offer.epoch)
                    });
                match result {
                    Some(offer) => match self.accept_offer(
                        id,
                        Page {
                            v: offer.v,
                            cursor: offer.cursor,
                            entries: offer.entries,
                            live_group: offer.live_group,
                            reset: false,
                            more: false,
                            outbox: false,
                            library: None,
                            held_ms: None,
                            on_the_way: Duration::ZERO,
                        },
                    ) {
                        Ok(Some(want)) => reply(req, 200, &want),
                        Ok(None) => req.respond_empty(403, &[]),
                        Err(_) => req.respond_empty(400, &[]),
                    },
                    None => req.respond_empty(400, &[]),
                }
            }
            ("GET", path) if path.starts_with("blob/") => self.get_blob(id, &path[5..], req),
            ("PUT" | "DELETE", path) if path.starts_with("blob/") => {
                self.accept_blob(id, &path[5..], req)
            }
            _ => return false,
        }
        true
    }

    fn cursor_for(&self, peer_id: &str) -> Option<String> {
        self.store
            .peer_receive_cursor(peer_id)
            .ok()
            .flatten()
            .map(|c| c.to_string())
    }

    fn forget(&self, peer_id: &str) {
        lock(&self.signaled_outbox).remove(peer_id);
        if let Some(cancelled) = lock(&self.listeners).get(peer_id) {
            cancelled.store(true, Ordering::Release);
        }
        self.store.wake_peer_feed();
        self.forget_received(peer_id);
        if let Some(library) = &self.library {
            library.forget(peer_id);
        }
    }

    fn settings_changed(&self) {
        self.policy_generation.fetch_add(1, Ordering::Release);
        self.store.wake_peer_feed();
    }
}

struct Listener<'a> {
    feed: &'a SyncFeed,
    id: &'a str,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Listener<'_> {
    fn drop(&mut self) {
        let mut listeners = lock(&self.feed.listeners);
        if listeners
            .get(self.id)
            .is_some_and(|c| Arc::ptr_eq(c, &self.cancelled))
        {
            listeners.remove(self.id);
        }
    }
}

pub(crate) struct ReadFn<'a>(pub &'a mut dyn FnMut(&mut [u8]) -> io::Result<usize>);
impl Read for ReadFn<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (self.0)(buf)
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn stamp(meta: &std::fs::Metadata) -> Option<String> {
    let modified = meta.modified().ok()?;
    let value = modified
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_else(|e| format!("-{}", e.duration().as_nanos()));
    Some(value)
}

pub(super) fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn query<'a>(qs: &'a str, key: &str) -> Option<&'a str> {
    qs.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

pub(super) fn local_error(_: impl std::fmt::Display) -> PeerError {
    PeerError::Offline(io::Error::other(
        "clipboard sync storage or transport failed",
    ))
}

pub(super) fn protocol_error() -> PeerError {
    PeerError::Offline(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid clipboard sync response",
    ))
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(
    response: PeerResponse,
) -> Result<T, PeerError> {
    if response.status != 200 || response.content_length.is_some_and(|n| n > JSON_LIMIT) {
        return Err(protocol_error());
    }
    serde_json::from_reader(io::BufReader::new(response.body.take(JSON_LIMIT + 1)))
        .map_err(|_| protocol_error())
}

pub(super) fn reply(req: &mut Request<'_>, status: u16, data: &impl Serialize) {
    match serde_json::to_string(data) {
        Ok(json) => req.respond_json(status, &json),
        Err(_) => req.respond_empty(500, &[]),
    }
}

/// Called only after a local OS capture completes. Shortcut category saves have their own path.
pub(crate) fn publish_capture(
    store: &SqliteStore,
    items: &[CaptureItemResult],
    remote: bool,
    bitmap: bool,
    captured_ms: u64,
) {
    let candidates: Vec<_> = items
        .iter()
        .filter_map(|result| {
            let item = &result.item;
            let modified = match &item.payload {
                Payload::File { path, size, .. } => {
                    let meta = Path::new(path).metadata().ok()?;
                    if !meta.is_file() || meta.len() != *size {
                        return None;
                    }
                    Some(stamp(&meta)?)
                }
                payload
                    if payload.as_text().is_some_and(|text| {
                        cloudwind_shelf_core::secrets::detect_secret(text).is_some()
                    }) =>
                {
                    return None
                }
                _ => None,
            };
            Some((&item.id, bitmap && item.kind == Kind::Image, modified))
        })
        .collect();
    let rows: Vec<_> = candidates
        .iter()
        .map(|(id, bitmap, modified)| FeedCapture {
            id,
            bitmap: *bitmap,
            file_modified: modified.as_deref(),
        })
        .collect();
    let _ = store.append_peer_capture(&rows, remote, captured_ms);
}

#[cfg(test)]
mod tests;
