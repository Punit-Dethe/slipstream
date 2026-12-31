//! Receive journal, resumable transfers, and conditional clipboard installation.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use cloudwind_core::{
    base64::{engine::general_purpose::STANDARD, Engine},
    hash_reader,
};
use cloudwind_shelf_core::{
    capture::{DEFAULT_COPY_FILES_UP_TO_BYTES, DEFAULT_MAX_TEXT_BYTES},
    sqlite::peer_feed::{FeedCursor, PendingClip, MAX_FEED_ENTRIES},
    Item, Kind, Lane, NewItem, Origin, Payload, RichFormats, SourceApp,
};
use cloudwind_shelf_ui::TransferDirection;
use serde::{Deserialize, Serialize};

use super::feed::{
    local_error, lock, now_ms, protocol_error, query, reply, valid_hex, ClipKind, Entry, Page,
    ReadFn, SyncFeed, BLOB_IDLE, INLINE_LIMIT, LIVE_MS, RICH_LIMIT,
};
use super::{Peer, PeerConn, PeerError, PROTOCOL};
use crate::{lan_http::Request, shelf_runtime::BatchTransferUpdate};

const PROGRESS_THRESHOLD: u64 = 8 << 20;
const MAX_DOWNLOADS: usize = 3;
const MAX_CORRUPT_ATTEMPTS: u32 = 5;

pub(crate) trait ClipboardWriter: Send + Sync {
    fn token(&self) -> Option<u64>;
    fn write(&self, expected: u64, contents: &ClipboardGroup) -> bool;
}

#[derive(Default)]
pub(crate) struct ClipboardGroup {
    pub text: Option<String>,
    pub rich: RichFormats,
    pub files: Vec<PathBuf>,
    pub png: Option<PathBuf>,
}

pub(crate) struct PlatformClipboard;

impl ClipboardWriter for PlatformClipboard {
    fn token(&self) -> Option<u64> {
        cloudwind_platform::clipboard_token()
    }

    fn write(&self, expected: u64, group: &ClipboardGroup) -> bool {
        cloudwind_platform::write_peer_clipboard(
            expected,
            group.text.as_deref(),
            group.rich.html.as_deref(),
            group.rich.rtf.as_deref(),
            &group.files,
            group.png.as_deref(),
        )
        .unwrap_or(false)
    }
}

#[derive(Default)]
pub(super) struct ReceiveState {
    sources: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    newest: Mutex<Option<LiveGroup>>,
    downloads: AtomicUsize,
    progress: Mutex<HashMap<(String, String), Progress>>,
}

/// The state of this computer as a live copy arrives.
struct Arrival {
    /// What is on the clipboard.
    token: u64,
    /// When the copy was made. The news can be late, for example behind a large file.
    made: Option<Instant>,
}

struct LiveGroup {
    source: String,
    group: String,
    arrival: Arrival,
    outstanding: BTreeSet<u64>,
    items: BTreeMap<u64, (ClipKind, Item)>,
}

#[derive(Default)]
struct Progress {
    items: BTreeMap<u64, (u64, u64, Option<bool>)>,
    updated: Option<Instant>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Want {
    pub cursor: String,
    pub want: Vec<String>,
    #[serde(default)]
    pub sequences: BTreeMap<String, u64>,
    #[serde(default)]
    pub offsets: BTreeMap<String, u64>,
}

enum Transfer {
    Done,
    Partial(u64),
    Offset(u64),
    Corrupt,
    Gone,
    Paused,
}

struct Slot<'a>(&'a AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl ReceiveState {
    pub(super) fn source(&self, id: &str) -> Arc<Mutex<()>> {
        lock(&self.sources)
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    fn slot(&self) -> Option<Slot<'_>> {
        self.downloads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_DOWNLOADS).then_some(n + 1)
            })
            .ok()?;
        Some(Slot(&self.downloads))
    }
}

fn formats(entry: &Entry) -> Option<RichFormats> {
    let decode = |value: Option<&str>| -> Option<Option<Vec<u8>>> {
        match value {
            None => Some(None),
            Some(v) if v.len() <= RICH_LIMIT.div_ceil(3) * 4 => STANDARD.decode(v).ok().map(Some),
            _ => None,
        }
    };
    let html = decode(entry.formats.html.as_deref())?;
    let rtf = decode(entry.formats.rtf.as_deref())?;
    let size = html.as_ref().map_or(0, Vec::len) + rtf.as_ref().map_or(0, Vec::len);
    (size <= RICH_LIMIT).then_some(RichFormats { html, rtf })
}

fn size(entry: &Entry) -> Option<u64> {
    match (&entry.text, entry.size, &entry.sha256) {
        (Some(text), None, None)
            if !entry.kind.is_file()
                && !text.trim().is_empty()
                && text.len() <= INLINE_LIMIT
                && !text.contains('\0') =>
        {
            Some(text.len() as u64)
        }
        (None, Some(size), Some(sha))
            if valid_hex(sha, 64) && (entry.kind.is_file() || size > INLINE_LIMIT as u64) =>
        {
            Some(size)
        }
        _ => None,
    }
}

fn valid_uid(uid: &str) -> bool {
    valid_hex(uid, 32)
        || uid
            .strip_prefix("it-")
            .and_then(|s| s.split_once('-'))
            .is_some_and(|(seq, tail)| seq.parse::<u64>().is_ok() && valid_hex(tail, 12))
}

fn groups_valid(entries: &[Entry], end: u64) -> bool {
    if entries.len() > MAX_FEED_ENTRIES || entries.windows(2).any(|w| w[0].seq >= w[1].seq) {
        return false;
    }
    let mut seen = BTreeSet::new();
    for group in entries.chunk_by(|a, b| a.group == b.group) {
        if !valid_hex(&group[0].group, 32)
            || !seen.insert(&group[0].group)
            || group.iter().enumerate().any(|(index, entry)| {
                !valid_uid(&entry.uid)
                    || entry.group_size != group.len()
                    || entry.group_index != index
                    || entry.seq == 0
                    || entry.seq > end
            })
        {
            return false;
        }
    }
    true
}

fn origin(peer: &Peer, entry: &Entry) -> Origin {
    let mut origin = Origin::device(&peer.name);
    origin.desktop_peer = true;
    origin.app = entry
        .app
        .as_deref()
        .filter(|name| !name.is_empty() && name.len() <= 256)
        .map(|name| SourceApp {
            name: name.to_owned(),
            ..Default::default()
        });
    origin
}

fn text_item(peer: &Peer, entry: &Entry, text: &str, now: u64) -> Option<NewItem> {
    if text.trim().is_empty()
        || text.contains('\0')
        || cloudwind_shelf_core::secrets::detect_secret(text).is_some()
    {
        return None;
    }
    let mut item = NewItem::from_text(Lane::Clipboard, text, origin(peer, entry), now / 1_000);
    match (entry.kind, item.kind) {
        (ClipKind::Text, _) => {
            item.kind = Kind::Text;
            item.payload = Payload::Text(text.to_owned());
        }
        (ClipKind::Link, Kind::Link) | (ClipKind::Color, Kind::Color) => {}
        _ => return None,
    }
    Some(item)
}

fn safe_name(entry: &Entry) -> String {
    crate::files::safe_name(entry.name.as_deref().unwrap_or("clipboard-file"))
}

impl SyncFeed {
    fn receiver(&self, id: &str) -> Option<Peer> {
        let peer = (self.lookup)(id)?;
        (self.policy().settings.enabled && peer.is_computer() && peer.allow_receive).then_some(peer)
    }

    pub(super) fn apply_page(&self, source: &str, page: Page) -> Result<(), PeerError> {
        let arrival = self.arrival(&page);
        let guard = self.receive.source(source);
        let _serial = lock(&guard);
        self.apply_serial(source, page, arrival)
    }

    /// Taken before waiting for anything, so that whatever is copied here from now on counts as
    /// newer.
    fn arrival(&self, page: &Page) -> Option<Arrival> {
        let newest = page.entries.last()?;
        if page.live_group.is_none() || page.reset || !self.policy().settings.write_clipboard {
            return None;
        }
        let age = Duration::from_millis(newest.age_ms).saturating_add(page.on_the_way);
        Some(Arrival {
            token: self.clipboard.token()?,
            made: Instant::now().checked_sub(age),
        })
    }

    fn apply_serial(
        &self,
        source: &str,
        page: Page,
        arrival: Option<Arrival>,
    ) -> Result<(), PeerError> {
        let cursor = FeedCursor::parse(&page.cursor).ok_or_else(protocol_error)?;
        if page.v != PROTOCOL || !groups_valid(&page.entries, cursor.seq) {
            return Err(protocol_error());
        }
        let Some(peer) = self.receiver(source) else {
            return Ok(());
        };
        let settings = self.policy().settings;
        let previous = self
            .store
            .peer_receive_cursor(source)
            .map_err(local_error)?;
        let after = previous
            .as_ref()
            .filter(|c| c.epoch == cursor.epoch)
            .map_or(0, |c| c.seq);
        if previous
            .as_ref()
            .is_some_and(|c| c.epoch == cursor.epoch && cursor.seq <= after)
        {
            return Ok(());
        }

        let now = now_ms();
        let mut pending = Vec::new();
        let mut texts = Vec::new();
        let mut present = BTreeSet::new();
        let candidate = page.live_group.as_deref().filter(|group| {
            !page.reset
                && page
                    .entries
                    .last()
                    .is_some_and(|last| last.group == *group && last.age_ms <= LIVE_MS)
        });
        let mut eligible_live = candidate.is_some();
        for entry in page.entries.iter().filter(|entry| entry.seq > after) {
            let live = candidate == Some(entry.group.as_str());
            let accepted = size(entry).is_some_and(|size| entry.kind.allowed(&settings, size));
            let captured_ms = now.saturating_sub(entry.age_ms);
            if accepted {
                if let Some(text) = &entry.text {
                    if let Some(item) = text_item(&peer, entry, text, captured_ms) {
                        texts.push((
                            entry.seq,
                            entry.uid.clone(),
                            item,
                            formats(entry).unwrap_or_default(),
                        ));
                        if live {
                            present.insert(entry.seq);
                        }
                        continue;
                    }
                } else if let Some(sha) = &entry.sha256 {
                    pending.push(PendingClip {
                        seq: entry.seq,
                        sha: sha.clone(),
                        failures: 0,
                        entry: serde_json::to_vec(&StoredClip {
                            entry,
                            captured_ms: Some(captured_ms),
                        })
                        .map_err(local_error)?,
                    });
                    if live {
                        present.insert(entry.seq);
                    }
                    continue;
                }
            }
            if live {
                eligible_live = false;
            }
        }

        // Hold the global clipboard-order lock across the commit and conditional paste. A
        // concurrent source cannot announce a newer group while the older one is being written.
        let mut newest = lock(&self.receive.newest);
        let items = self
            .store
            .commit_peer_feed(source, &cursor, texts, &pending)
            .map_err(local_error)?;
        if self
            .store
            .peer_receive_cursor(source)
            .map_err(local_error)?
            .as_ref()
            != Some(&cursor)
        {
            return Ok(());
        }
        if previous.is_some_and(|c| c.epoch != cursor.epoch) {
            self.clean_parts(source, None);
        }
        if let Some((group, arrival)) = candidate.zip(arrival).filter(|_| {
            eligible_live
                && !present.is_empty()
                && items.iter().filter(|(seq, _)| present.contains(seq)).count()
                    + pending.iter().filter(|clip| present.contains(&clip.seq)).count()
                    == present.len()
        }) {
            let mut live = LiveGroup {
                source: source.to_owned(),
                group: group.to_owned(),
                arrival,
                outstanding: present,
                items: BTreeMap::new(),
            };
            for (seq, item) in items {
                if live.outstanding.remove(&seq) {
                    let kind = page
                        .entries
                        .iter()
                        .find(|entry| entry.seq == seq)
                        .map_or(ClipKind::Text, |entry| entry.kind);
                    live.items.insert(seq, (kind, item));
                }
            }
            *newest = Some(live);
            self.write_if_complete(&mut newest);
        }
        drop(newest);
        self.register_progress(&peer, &page.entries, &pending);
        Ok(())
    }

    fn write_if_complete(&self, newest: &mut Option<LiveGroup>) {
        let Some(live) = newest.as_ref() else {
            return;
        };
        if !live.outstanding.is_empty() {
            return;
        }
        let Some(live) = newest.take() else {
            return;
        };
        if self.receiver(&live.source).is_none() || !self.policy().settings.write_clipboard {
            return;
        }
        // What was copied here after that copy was made is newer, even if the news came later still.
        let newer = |own| live.arrival.made.is_none_or(|made| own > made);
        if self.store.last_own_copy().is_some_and(newer) {
            return;
        }
        let settings = self.policy().settings;
        let mut clipboard = ClipboardGroup::default();
        for (kind, item) in live.items.into_values() {
            if !kind.allowed(&settings, item.payload.size()) {
                return;
            }
            match item.payload {
                Payload::PendingFile { .. } => return,
                Payload::File { path, .. } if kind == ClipKind::Image => clipboard.png = Some(path),
                Payload::File { path, .. } => clipboard.files.push(path),
                Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                    clipboard.text = Some(text);
                    if item.has_rich {
                        use cloudwind_shelf_core::ItemStore;
                        clipboard.rich = self.store.get_rich_formats(&item.id).unwrap_or_default();
                    }
                }
            }
        }
        let _ = self.clipboard.write(live.arrival.token, &clipboard);
    }

    fn part_dir(&self, source: &str) -> PathBuf {
        self.store.shelf_dir().join("peer-parts").join(source)
    }

    fn part(&self, source: &str, epoch: &str, seq: u64) -> PathBuf {
        self.part_dir(source).join(format!("{epoch}.{seq}.part"))
    }

    fn clean_parts(&self, source: &str, keep: Option<(&FeedCursor, &[PendingClip])>) {
        let dir = self.part_dir(source);
        if let Ok(entries) = fs::read_dir(&dir) {
            let retained: BTreeSet<_> = keep
                .into_iter()
                .flat_map(|(cursor, pending)| {
                    pending
                        .iter()
                        .map(|p| format!("{}.{}.part", cursor.epoch, p.seq))
                })
                .collect();
            for entry in entries.flatten() {
                if !retained.contains(entry.file_name().to_string_lossy().as_ref())
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }

    pub(super) fn forget_received(&self, source: &str) {
        if !valid_hex(source, 64) {
            return;
        }
        let serial = self.receive.source(source);
        let _guard = lock(&serial);
        let _ = self.store.forget_peer_feed(source);
        self.clean_parts(source, None);
        let mut live = lock(&self.receive.newest);
        if live
            .as_ref()
            .is_some_and(|current| current.source == source)
        {
            *live = None;
        }
        lock(&self.receive.progress).retain(|(id, _), _| id != source);
    }

    pub(super) fn accept_offer(&self, source: &str, page: Page) -> Result<Option<Want>, PeerError> {
        if !valid_hex(source, 64) || self.receiver(source).is_none() {
            return Ok(None);
        }
        let arrival = self.arrival(&page);
        let guard = self.receive.source(source);
        let _serial = lock(&guard);
        self.apply_serial(source, page, arrival)?;
        let cursor = self
            .store
            .peer_receive_cursor(source)
            .map_err(local_error)?
            .ok_or_else(protocol_error)?;
        let mut want = Want {
            cursor: cursor.to_string(),
            want: Vec::new(),
            sequences: BTreeMap::new(),
            offsets: BTreeMap::new(),
        };
        let pending = self.store.peer_pending(source).map_err(local_error)?;
        self.clean_parts(source, Some((&cursor, &pending)));
        for p in pending {
            let clip = pending_entry(&p)?;
            if !self.pending_allowed(source, &clip.entry) {
                self.drop_pending(source, &cursor, &p, &clip.entry)?;
                continue;
            }
            if want.sequences.contains_key(&p.sha) {
                continue;
            }
            let have = self
                .part(source, &cursor.epoch, p.seq)
                .metadata()
                .map_or(0, |m| m.len());
            want.want.push(p.sha.clone());
            want.offsets.insert(p.sha.clone(), have);
            want.sequences.insert(p.sha, p.seq);
        }
        Ok(Some(want))
    }

    pub(super) fn accept_blob(&self, source: &str, sha: &str, req: &mut Request<'_>) {
        match self.receive_blob_request(source, sha, req) {
            Ok(Transfer::Done) => req.respond_empty(200, &[]),
            Ok(Transfer::Partial(have)) => reply(req, 202, &serde_json::json!({"have":have})),
            Ok(Transfer::Offset(have)) => reply(req, 409, &serde_json::json!({"have":have})),
            Ok(Transfer::Corrupt) => reply(req, 422, &serde_json::json!({"error":"hash_mismatch"})),
            Ok(Transfer::Gone) => req.respond_empty(404, &[]),
            Ok(Transfer::Paused) => req.respond_empty(403, &[]),
            Err(_) => req.respond_empty(500, &[]),
        }
    }

    fn receive_blob_request(
        &self,
        source: &str,
        sha: &str,
        req: &mut Request<'_>,
    ) -> Result<Transfer, PeerError> {
        if !valid_hex(source, 64) || !valid_hex(sha, 64) || self.receiver(source).is_none() {
            return Ok(Transfer::Paused);
        }
        let slot = self.receive.slot();
        if slot.is_none() {
            return Ok(Transfer::Offset(0));
        }
        let seq = query(&req.query, "seq").and_then(|value| value.parse::<u64>().ok());
        let state = self.receive.source(source);
        let _serial = lock(&state);
        let Some(cursor) = self
            .store
            .peer_receive_cursor(source)
            .map_err(local_error)?
        else {
            return Ok(Transfer::Gone);
        };
        let pending = self.store.peer_pending(source).map_err(local_error)?;
        let Some(p) = pending
            .iter()
            .find(|p| p.sha == sha && seq.is_none_or(|seq| seq == p.seq))
        else {
            return Ok(Transfer::Gone);
        };
        let clip = pending_entry(p)?;
        let entry = &clip.entry;
        if req.method == "DELETE" || !self.pending_allowed(source, entry) {
            self.drop_pending(source, &cursor, p, entry)?;
            return Ok(Transfer::Gone);
        }
        let size = query(&req.query, "size").and_then(|v| v.parse::<u64>().ok());
        let offset = query(&req.query, "offset").and_then(|v| v.parse::<u64>().ok());
        if size != entry.size
            || offset.is_none()
            || offset > size
            || size
                .zip(offset)
                .is_none_or(|(size, offset)| size - offset < req.body_len())
        {
            return Ok(Transfer::Gone);
        }
        let result = self.transfer(source, &cursor, p, &clip, offset.unwrap_or(0), req);
        self.record_result(source, &cursor, p, entry, result)
    }

    pub(super) fn download_pending(&self, conn: &dyn PeerConn) -> Result<(), PeerError> {
        let source = conn.peer().id;
        if !valid_hex(&source, 64) {
            return Err(protocol_error());
        }
        let state = self.receive.source(&source);
        let _serial = lock(&state);
        let Some(cursor) = self
            .store
            .peer_receive_cursor(&source)
            .map_err(local_error)?
        else {
            return Ok(());
        };
        let pending = self.store.peer_pending(&source).map_err(local_error)?;
        if !pending.is_empty() {
            self.clean_parts(&source, Some((&cursor, &pending)));
        }
        for p in pending {
            if conn.stopped() || self.receiver(&source).is_none() {
                break;
            }
            let clip = pending_entry(&p)?;
            let entry = &clip.entry;
            if !self.pending_allowed(&source, entry) {
                self.drop_pending(&source, &cursor, &p, entry)?;
                continue;
            }
            let Some(_slot) = self.receive.slot() else {
                return Err(PeerError::Offline(io::ErrorKind::WouldBlock.into()));
            };
            let path = self.part(&source, &cursor.epoch, p.seq);
            let size = entry.size.unwrap_or(0);
            let mut offset = path.metadata().map_or(0, |m| m.len());
            if offset > size {
                let _ = fs::remove_file(&path);
                offset = 0;
            }
            let result = (|| {
                if size != 0 && offset == size {
                    return self.transfer(&source, &cursor, &p, &clip, offset, &mut io::empty());
                }
                let route = format!("peer/blob/{}?seq={}", p.sha, p.seq);
                let response = conn.request_range(&route, offset, BLOB_IDLE)?;
                match response.status {
                    404 => return Ok(Transfer::Gone),
                    403 => return Ok(Transfer::Paused),
                    200 if offset == 0 => {}
                    206 if offset != 0
                        && response.content_range.as_deref()
                            == Some(&format!("bytes {offset}-{}/{size}", size - 1)) => {}
                    _ => return Err(protocol_error()),
                }
                if response.content_length != Some(size - offset)
                    || response
                        .etag
                        .as_deref()
                        .is_some_and(|tag| tag.trim_matches('"') != p.sha)
                {
                    return Err(protocol_error());
                }
                let mut body = response.body;
                let mut checked = |buf: &mut [u8]| {
                    if conn.stopped() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    body.read(buf)
                };
                self.transfer(
                    &source,
                    &cursor,
                    &p,
                    &clip,
                    offset,
                    &mut ReadFn(&mut checked),
                )
            })();
            let result = match result {
                Ok(Transfer::Partial(_)) => {
                    Err(PeerError::Offline(io::ErrorKind::UnexpectedEof.into()))
                }
                other => other,
            };
            if matches!(
                self.record_result(&source, &cursor, &p, entry, result)?,
                Transfer::Corrupt
            ) {
                return Err(PeerError::Offline(io::ErrorKind::UnexpectedEof.into()));
            }
        }
        Ok(())
    }

    fn pending_allowed(&self, source: &str, entry: &Entry) -> bool {
        self.receiver(source).is_some()
            && entry
                .size
                .is_some_and(|size| entry.kind.allowed(&self.policy().settings, size))
    }

    fn record_result(
        &self,
        source: &str,
        cursor: &FeedCursor,
        p: &PendingClip,
        entry: &Entry,
        result: Result<Transfer, PeerError>,
    ) -> Result<Transfer, PeerError> {
        // The cursor already advanced. Ordinary I/O failures must leave the pending row and
        // its usable prefix intact so the next connection can still receive the item.
        let corrupt = matches!(result, Ok(Transfer::Corrupt));
        if matches!(result, Ok(Transfer::Gone)) || (corrupt && p.failures + 1 >= MAX_CORRUPT_ATTEMPTS)
        {
            self.drop_pending(source, cursor, p, entry)?;
        } else if corrupt {
            self.store
                .fail_peer_blob(source, p.seq, false)
                .map_err(local_error)?;
        }
        result
    }

    fn drop_pending(
        &self,
        source: &str,
        cursor: &FeedCursor,
        p: &PendingClip,
        entry: &Entry,
    ) -> Result<(), PeerError> {
        self.store
            .fail_peer_blob(source, p.seq, true)
            .map_err(local_error)?;
        let _ = fs::remove_file(self.part(source, &cursor.epoch, p.seq));
        let mut newest = lock(&self.receive.newest);
        if newest
            .as_ref()
            .is_some_and(|live| live.source == source && live.group == entry.group)
        {
            *newest = None;
        }
        drop(newest);
        self.transfer_progress(source, entry, 0, Some(false));
        Ok(())
    }

    fn transfer(
        &self,
        source: &str,
        cursor: &FeedCursor,
        p: &PendingClip,
        clip: &StoredClip<Entry>,
        offset: u64,
        body: &mut dyn Read,
    ) -> Result<Transfer, PeerError> {
        let entry = &clip.entry;
        let size = entry.size.ok_or_else(protocol_error)?;
        let part = self.part(source, &cursor.epoch, p.seq);
        fs::create_dir_all(self.part_dir(source)).map_err(local_error)?;
        let mut file = match receive_blob_part(
            &part,
            offset,
            size,
            &p.sha,
            body,
            || self.pending_allowed(source, entry),
            |have| self.transfer_progress(source, entry, have, None),
        )? {
            BlobPart::Complete(file) => file,
            BlobPart::Partial(have) => return Ok(Transfer::Partial(have)),
            BlobPart::Offset(have) => return Ok(Transfer::Offset(have)),
            BlobPart::Corrupt => return Ok(Transfer::Corrupt),
            BlobPart::Paused => return Ok(Transfer::Paused),
        };
        let sha = p.sha.clone();
        if !self.pending_allowed(source, entry) {
            return Ok(Transfer::Paused);
        }
        let Some(peer) = self.receiver(source) else {
            return Ok(Transfer::Paused);
        };
        file.rewind().map_err(local_error)?;
        let mut published = None;
        let captured_ms = clip
            .captured_ms
            .unwrap_or_else(|| now_ms().saturating_sub(entry.age_ms));
        let created_at = captured_ms / 1_000;
        let item = if entry.kind.is_file() {
            let name = safe_name(entry);
            let mime = if entry.kind == ClipKind::Image {
                "image/png"
            } else {
                entry
                    .mime
                    .as_deref()
                    .filter(|m| m.len() <= 128 && !m.contains(['\0', '\n', '\r']))
                    .unwrap_or("application/octet-stream")
            };
            if entry.kind == ClipKind::Image && !valid_png(&mut file) {
                return Ok(Transfer::Gone);
            }
            file.rewind().map_err(local_error)?;
            let path = if size <= DEFAULT_COPY_FILES_UP_TO_BYTES || entry.kind == ClipKind::Image {
                self.store
                    .write_owned_file_from(&name, &mut file, size)
                    .map_err(local_error)?
                    .0
            } else {
                let root = (self.received_dir)();
                fs::create_dir_all(&root).map_err(local_error)?;
                let mut staged = tempfile::NamedTempFile::new_in(&root).map_err(local_error)?;
                io::copy(&mut (&mut file).take(size), &mut staged).map_err(local_error)?;
                staged.as_file().sync_all().map_err(local_error)?;
                let dest = root.join(&name);
                let dest = if dest.exists() {
                    root.join(format!("{}-{name}", &p.sha[..12]))
                } else {
                    dest
                };
                match staged.persist_noclobber(&dest) {
                    Ok(_) => dest,
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                        let unique = tempfile::Builder::new()
                            .prefix("clipboard-")
                            .suffix(&format!("-{name}"))
                            .tempfile_in(&root)
                            .map_err(local_error)?;
                        let (_, path) = unique.keep().map_err(local_error)?;
                        match err.file.persist(&path) {
                            Ok(_) => path,
                            Err(err) => {
                                let _ = fs::remove_file(&path);
                                return Err(local_error(err));
                            }
                        }
                    }
                    Err(err) => return Err(local_error(err)),
                }
            };
            cloudwind_core::origin::mark_received(&path);
            let mut item = NewItem::from_file(
                Lane::Clipboard,
                &path,
                size,
                mime,
                Some(sha),
                origin(&peer, entry),
                created_at,
            );
            if let Payload::File { name: stored, .. } = &mut item.payload {
                *stored = name;
            }
            published = Some(path);
            item
        } else {
            let mut text = String::new();
            if (&mut file)
                .take(DEFAULT_MAX_TEXT_BYTES as u64)
                .read_to_string(&mut text)
                .is_err()
            {
                return Ok(Transfer::Gone);
            }
            let Some(item) = text_item(&peer, entry, &text, captured_ms) else {
                return Ok(Transfer::Gone);
            };
            item
        };
        let result = if self.pending_allowed(source, entry) {
            self.store
                .finish_peer_blob(
                    source,
                    p.seq,
                    &entry.uid,
                    item,
                    formats(entry).unwrap_or_default(),
                )
                .map_err(local_error)
        } else {
            Ok(None)
        };
        if let Some(path) = published {
            if !matches!(&result, Ok(Some(Item { payload: Payload::File { path: used, .. }, .. })) if *used == path)
            {
                let _ = fs::remove_file(path);
            }
        }
        let Some(item) = result? else {
            drop(file);
            if self.pending_allowed(source, entry) {
                self.drop_pending(source, cursor, p, entry)?;
                return Ok(Transfer::Gone);
            }
            return Ok(Transfer::Paused);
        };
        drop(file);
        let _ = fs::remove_file(part);
        if let Some(library) = &self.library {
            library.arrived(&p.sha);
        }
        let mut newest = lock(&self.receive.newest);
        if let Some(live) = newest
            .as_mut()
            .filter(|live| live.source == source && live.group == entry.group)
        {
            if live.outstanding.remove(&p.seq) {
                live.items.insert(p.seq, (entry.kind, item));
            }
            self.write_if_complete(&mut newest);
        }
        drop(newest);
        self.transfer_progress(source, entry, size, Some(true));
        Ok(Transfer::Done)
    }

    fn register_progress(&self, peer: &Peer, entries: &[Entry], pending: &[PendingClip]) {
        for group in entries.chunk_by(|a, b| a.group == b.group) {
            let items: BTreeMap<_, _> = group
                .iter()
                .filter(|entry| entry.kind.is_file() && pending.iter().any(|p| p.seq == entry.seq))
                .map(|entry| (entry.seq, (entry.size.unwrap_or(0), 0, None)))
                .collect();
            let bytes_total = items.values().map(|(size, _, _)| size).sum();
            if bytes_total <= PROGRESS_THRESHOLD {
                continue;
            }
            let total = items.len() as u32;
            let key = (peer.id.clone(), group[0].group.clone());
            let batch_id = format!("{}-{}", key.0, key.1);
            lock(&self.receive.progress).insert(
                key,
                Progress {
                    items,
                    updated: Some(Instant::now()),
                },
            );
            (self.progress)(BatchTransferUpdate::Progress {
                batch_id,
                device: peer.name.clone(),
                direction: TransferDirection::Receiving,
                done: 0,
                total,
                bytes_done: 0,
                bytes_total,
            });
        }
    }

    fn transfer_progress(&self, source: &str, entry: &Entry, bytes: u64, success: Option<bool>) {
        let key = (source.to_owned(), entry.group.clone());
        let mut progress = lock(&self.receive.progress);
        let Some(group) = progress.get_mut(&key) else {
            return;
        };
        let Some((_, bytes_done, done)) = group.items.get_mut(&entry.seq) else {
            return;
        };
        *bytes_done = bytes;
        *done = success;
        let total = group.items.len() as u32;
        let succeeded = group
            .items
            .values()
            .filter(|(_, _, done)| *done == Some(true))
            .count() as u32;
        let failed = group
            .items
            .values()
            .filter(|(_, _, done)| *done == Some(false))
            .count() as u32;
        let batch_id = format!("{}-{}", key.0, key.1);
        let device = (self.lookup)(source).map_or_else(String::new, |peer| peer.name);
        let direction = TransferDirection::Receiving;
        let update = if succeeded + failed == total {
            progress.remove(&key);
            BatchTransferUpdate::Complete {
                batch_id,
                device,
                direction,
                succeeded,
                total,
                failed,
            }
        } else if success.is_some()
            || group
                .updated
                .is_none_or(|when| when.elapsed() >= Duration::from_millis(150))
        {
            group.updated = Some(Instant::now());
            BatchTransferUpdate::Progress {
                batch_id,
                device,
                direction,
                done: succeeded + failed,
                total,
                bytes_done: group.items.values().map(|(_, bytes, _)| bytes).sum(),
                bytes_total: group.items.values().map(|(size, _, _)| size).sum(),
            }
        } else {
            return;
        };
        drop(progress);
        (self.progress)(update);
    }
}

/// Verified parts can be used by the collection receiver before publishing its own metadata.
pub(crate) enum BlobPart {
    Complete(File),
    Partial(u64),
    Offset(u64),
    Corrupt,
    Paused,
}

/// Append at the exact durable offset, then verify the complete blob from disk. A cancelled or
/// interrupted transfer keeps its prefix. A corrupt part is removed so the next attempt starts at 0.
pub(crate) fn receive_blob_part(
    part: &Path,
    offset: u64,
    size: u64,
    expected_sha: &str,
    body: &mut dyn Read,
    allowed: impl Fn() -> bool,
    mut progress: impl FnMut(u64),
) -> Result<BlobPart, PeerError> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(part)
        .map_err(local_error)?;
    let have = file.metadata().map_err(local_error)?.len();
    if have != offset || offset > size {
        return Ok(BlobPart::Offset(have));
    }
    file.seek(SeekFrom::Start(offset)).map_err(local_error)?;
    let mut buffer = vec![0u8; 64 << 10];
    let mut have = offset;
    while have < size {
        if !allowed() {
            return Ok(BlobPart::Paused);
        }
        let cap = buffer
            .len()
            .min((size - have).try_into().unwrap_or(usize::MAX));
        let n = body.read(&mut buffer[..cap]).map_err(local_error)?;
        if !allowed() {
            return Ok(BlobPart::Paused);
        }
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n]).map_err(local_error)?;
        have += n as u64;
        progress(have);
    }
    if have < size {
        return Ok(BlobPart::Partial(have));
    }
    file.sync_all().map_err(local_error)?;
    file.rewind().map_err(local_error)?;
    let (sha, actual) = hash_reader(&mut file).map_err(local_error)?;
    if sha != expected_sha || actual != size {
        drop(file);
        let _ = fs::remove_file(part);
        return Ok(BlobPart::Corrupt);
    }
    file.rewind().map_err(local_error)?;
    Ok(BlobPart::Complete(file))
}

#[derive(Serialize, Deserialize)]
struct StoredClip<T> {
    #[serde(flatten)]
    entry: T,
    // The wire age is relative to receipt, so persist the estimated capture time with the journal.
    #[serde(default)]
    captured_ms: Option<u64>,
}

fn pending_entry(p: &PendingClip) -> Result<StoredClip<Entry>, PeerError> {
    serde_json::from_slice(&p.entry).map_err(|_| protocol_error())
}

fn valid_png(file: &mut File) -> bool {
    let mut header = [0u8; 24];
    if file.read_exact(&mut header).is_err()
        || &header[..8] != b"\x89PNG\r\n\x1a\n"
        || &header[12..16] != b"IHDR"
    {
        return false;
    }
    let width = u32::from_be_bytes(header[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(header[20..24].try_into().unwrap());
    width > 0 && height > 0 && u64::from(width).saturating_mul(height.into()) <= (64 << 20) / 4
}
