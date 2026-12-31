//! Shared collection transport. The feed owns link scheduling and its parked long polls.
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use cloudwind_shelf_core::{
    sqlite::{LibraryBlob, LibraryPage, LibraryPending, SqliteStore, LIBRARY_PAGE_LIMIT},
    ShelfEvent,
};
use sha2::{Digest, Sha256};

use super::{
    feed::{lock, LibraryFeed, ReadFn},
    receive::{receive_blob_part, BlobPart},
    Peer, PeerBody, PeerConn, PeerError,
};
use crate::lan_http::Request;

const IDLE: Duration = Duration::from_secs(15);
const PAGE_BYTES: usize = 8 * 1024 * 1024;
type Hook = Arc<dyn Fn() + Send + Sync>;
type Permission = dyn Fn(&Peer) -> Option<u64> + Send + Sync;

pub(crate) struct LibrarySync {
    store: Arc<SqliteStore>,
    max_bytes: Box<Permission>,
    wake: Arc<Mutex<Option<Hook>>>,
    _events: Mutex<Receiver<ShelfEvent>>,
    transfers: Mutex<BTreeMap<PathBuf, Arc<Moving>>>,
    transfer_done: Condvar,
}

enum Download {
    Done,
    Busy,
}

/// An upload that has not moved for this long belongs to a connection that is gone, once the same
/// device sends the file again. Without that the new one is refused until the old one times out.
const STALLED: Duration = Duration::from_secs(1);

struct Moving {
    revoked: AtomicBool,
    /// A newer upload has the file now.
    replaced: AtomicBool,
    last: Mutex<Instant>,
}

struct Transfer<'a> {
    sync: &'a LibrarySync,
    path: &'a Path,
    moving: Arc<Moving>,
}

impl Transfer<'_> {
    fn active(&self) -> bool {
        !self.moving.revoked.load(Ordering::Acquire) && !self.replaced()
    }

    fn replaced(&self) -> bool {
        self.moving.replaced.load(Ordering::Acquire)
    }

    fn moved(&self) {
        *lock(&self.moving.last) = Instant::now();
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        let mut transfers = lock(&self.sync.transfers);
        if self.replaced() {
            return;
        }
        transfers.remove(self.path);
        if !self.active() {
            let _ = fs::remove_file(self.path);
            let parts = self.path.parent().unwrap();
            if !transfers.keys().any(|path| path.parent() == Some(parts)) {
                let _ = fs::remove_dir(parts);
            }
        }
        self.sync.transfer_done.notify_all();
    }
}

fn protocol() -> PeerError {
    PeerError::Offline(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid library response",
    ))
}

fn storage(_: cloudwind_shelf_core::ShelfError) -> PeerError {
    PeerError::Offline(io::Error::other("library storage unavailable"))
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

fn read_page(body: &mut dyn Read) -> Option<LibraryPage> {
    let mut bytes = Vec::new();
    body.take((PAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > PAGE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

impl LibrarySync {
    /// The permission callback supplies the current byte cap, or None when library sync is
    /// disabled globally, for this peer, or by the peer's hello. An authenticated peer is
    /// still required on every request.
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        device_id: &str,
        max_bytes: impl Fn(&Peer) -> Option<u64> + Send + Sync + 'static,
    ) -> cloudwind_shelf_core::Result<Self> {
        store.library_set_device(device_id)?;
        let wake = Arc::new(Mutex::new(None::<Hook>));
        let notify = wake.clone();
        let events = store
            .subscribe_bounded_with_wake(move || {
                let hook = notify.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(hook) = hook {
                    hook();
                }
            })
            .0;
        Ok(Self {
            store,
            max_bytes: Box::new(max_bytes),
            wake,
            _events: Mutex::new(events),
            transfers: Mutex::new(BTreeMap::new()),
            transfer_done: Condvar::new(),
        })
    }

    /// A feed wait registers a wake-only callback. It must return immediately, without doing
    /// store I/O. Re-read tip when the parked listener wakes.
    pub(crate) fn on_change(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(hook));
    }

    pub(crate) fn tip(&self) -> Option<String> {
        self.store.library_tip().ok()
    }

    #[cfg(test)]
    pub(crate) fn transfers_idle(&self) -> bool {
        lock(&self.transfers).is_empty()
    }

    fn permitted(&self, peer: &Peer) -> Option<u64> {
        peer.sync_collections
            .then(|| (self.max_bytes)(peer))
            .flatten()
    }

    /// Handle library routes and the item-addressed variant of the shared blob route.
    /// The feed continues to own the seq-addressed variant and blob PUT.
    pub(crate) fn serve(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool {
        let blob = route
            .strip_prefix("blob/")
            .zip(query_value(&req.query, "item"));
        if route != "library" && blob.is_none() {
            return false;
        }
        let Some(max) = self.permitted(peer) else {
            req.respond_json(403, r#"{"error":"collections_disabled"}"#);
            return true;
        };
        match (req.method.as_str(), blob) {
            ("GET", Some((hash, item))) => {
                let blob = self.store.library_blob(item, hash, max);
                match blob {
                    Ok(Some(blob)) => {
                        let range = req
                            .header("Range")
                            .map(|s| s.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-')));
                        let offset = match range {
                            Some(s) => s.and_then(|s| s.parse::<u64>().ok()),
                            None => query_value(&req.query, "offset")
                                .map_or(Some(0), |s| s.parse().ok()),
                        };
                        let ranged = range.is_some() || offset.is_some_and(|n| n != 0);
                        let Some(offset) =
                            offset.filter(|n| *n < blob.size || (*n == 0 && !ranged))
                        else {
                            let cr = format!("bytes */{}", blob.size);
                            req.respond_empty(
                                416,
                                &[("Content-Range", &cr), ("Accept-Ranges", "bytes")],
                            );
                            return true;
                        };
                        let etag = format!("\"{hash}\"");
                        let cr = ranged
                            .then(|| format!("bytes {offset}-{}/{}", blob.size - 1, blob.size));
                        let mut headers = vec![
                            ("Content-Type", "application/octet-stream"),
                            ("ETag", &etag),
                            ("Accept-Ranges", "bytes"),
                        ];
                        if let Some(cr) = &cr {
                            headers.push(("Content-Range", cr));
                        }
                        let mut body = blob.body;
                        if body.seek(SeekFrom::Start(offset)).is_err() {
                            req.respond_json(404, r#"{"error":"not_found"}"#);
                        } else {
                            let mut checked = |buf: &mut [u8]| {
                                if self.permitted(peer).is_none_or(|max| blob.size > max) {
                                    return Err(io::ErrorKind::PermissionDenied.into());
                                }
                                body.read(buf)
                            };
                            req.respond_stream(
                                if ranged { 206 } else { 200 },
                                &headers,
                                blob.size - offset,
                                &mut ReadFn(&mut checked),
                            );
                        }
                    }
                    Ok(None) => req.respond_json(404, r#"{"error":"not_found"}"#),
                    Err(_) => req.respond_json(500, r#"{"error":"internal"}"#),
                }
            }
            ("GET", None) => {
                let since = query_value(&req.query, "since");
                if let Ok(page) = self.store.library_changes(since, LIBRARY_PAGE_LIMIT) {
                    if let Ok(body) = serde_json::to_string(&page) {
                        req.respond_json(200, &body);
                    } else {
                        req.respond_json(500, r#"{"error":"internal"}"#);
                    }
                } else {
                    req.respond_json(500, r#"{"error":"internal"}"#);
                }
            }
            ("POST", None) => {
                let Some(page) = read_page(req) else {
                    req.close_after();
                    req.respond_json(400, r#"{"error":"bad_page"}"#);
                    return true;
                };
                if self.permitted(peer).is_none() {
                    req.respond_json(403, r#"{"error":"collections_disabled"}"#);
                    return true;
                }
                match self.store.apply_library_push(&peer.id, &page) {
                    Ok(want) => {
                        self.discard_unwanted_parts();
                        let permitted = page
                            .items
                            .iter()
                            .filter_map(|item| item.content.as_ref())
                            .filter(|c| c.v.size.is_some_and(|size| size <= max))
                            .filter_map(|c| c.v.sha256.as_deref())
                            .collect::<std::collections::BTreeSet<_>>();
                        let want: Vec<_> = want
                            .into_iter()
                            .filter(|h| permitted.contains(h.as_str()))
                            .collect();
                        req.respond_json(
                            200,
                            &serde_json::json!({"cursor":page.cursor,"want":want}).to_string(),
                        );
                    }
                    Err(cloudwind_shelf_core::ShelfError::InvalidInput(_)) => {
                        req.respond_json(400, r#"{"error":"bad_page"}"#)
                    }
                    Err(_) => req.respond_json(500, r#"{"error":"internal"}"#),
                }
            }
            _ => req.respond_empty(405, &[]),
        }
        true
    }

    pub(crate) fn pull(&self, conn: &dyn PeerConn, tip: Option<&str>) -> Result<(), PeerError> {
        let peer = conn.peer();
        if !conn.remote().collections || self.permitted(&peer).is_none() {
            return Ok(());
        }
        let mut cursor = self.store.library_cursor(&peer.id).map_err(storage)?;
        if tip.is_none() || cursor.as_deref() != tip {
            loop {
                if conn.stopped() {
                    return Err(PeerError::Stopped);
                }
                if self.permitted(&conn.peer()).is_none() {
                    return Ok(());
                }
                let path = cursor.as_ref().map_or_else(
                    || "peer/library".into(),
                    |since| format!("peer/library?since={since}"),
                );
                let mut reply = conn.request("GET", &path, PeerBody::Empty, IDLE)?;
                if reply.status != 200 {
                    return Err(protocol());
                }
                let page = read_page(&mut reply.body).ok_or_else(protocol)?;
                if page.more && cursor.as_deref() == Some(&page.cursor) {
                    return Err(protocol());
                }
                if conn.stopped() || self.permitted(&conn.peer()).is_none() {
                    return Ok(());
                }
                self.store
                    .apply_library_page(&peer.id, &page)
                    .map_err(storage)?;
                if !page.more {
                    break;
                }
                cursor = Some(page.cursor);
            }
            self.discard_unwanted_parts();
        }
        let mut last = String::new();
        loop {
            let pending = self
                .store
                .library_pending(&peer.id, &last, LIBRARY_PAGE_LIMIT)
                .map_err(storage)?;
            if pending.is_empty() {
                return Ok(());
            }
            for item in pending {
                let Some(max) = self.permitted(&conn.peer()) else {
                    return Ok(());
                };
                if conn.stopped() {
                    return Err(PeerError::Stopped);
                }
                if item.size <= max {
                    let _ = self.download(conn, &peer, &item, &|| true)?;
                }
                last = item.uid;
            }
        }
    }

    fn push_once(&self, conn: &dyn PeerConn) -> Result<(), PeerError> {
        let peer = conn.peer();
        let Some(max) = self.permitted(&peer).filter(|_| conn.remote().collections) else {
            return Ok(());
        };
        let since = self.store.library_sent_cursor(&peer.id).map_err(storage)?;
        if since.is_some() && since == self.tip() {
            return Ok(());
        }
        let page = self
            .store
            .library_changes(since.as_deref(), LIBRARY_PAGE_LIMIT)
            .map_err(storage)?;
        // Revisions hidden by a local private toggle still advance the cursor.
        if !page.collections.is_empty() || !page.items.is_empty() || page.full {
            #[derive(serde::Deserialize)]
            struct Want {
                cursor: String,
                want: Vec<String>,
            }
            let request = serde_json::to_vec(&page).map_err(|_| protocol())?;
            let response = conn.request("POST", "peer/library", PeerBody::Json(&request), IDLE)?;
            if response.status == 403 {
                return Ok(());
            }
            if response.status != 200 {
                return Err(protocol());
            }
            let want = serde_json::from_reader::<_, Want>(response.body.take(64 * 1024))
                .map_err(|_| protocol())?;
            if want.cursor != page.cursor || want.want.len() > LIBRARY_PAGE_LIMIT {
                return Err(protocol());
            }
            for hash in want.want {
                let Some(item) = page.items.iter().find(|i| {
                    i.content
                        .as_ref()
                        .is_some_and(|c| c.v.sha256.as_deref() == Some(&hash))
                }) else {
                    continue;
                };
                if let Some(blob) = self
                    .store
                    .library_blob(&item.uid, &hash, max)
                    .map_err(storage)?
                {
                    self.push_blob(conn, &hash, blob)?;
                }
            }
        }
        let _guard = lock(&self.transfers);
        if !conn.stopped() && self.permitted(&conn.peer()).is_some() {
            self.store
                .library_acknowledge_push(&peer.id, &page.cursor)
                .map_err(storage)?;
        }
        Ok(())
    }

    fn push_blob(
        &self,
        conn: &dyn PeerConn,
        hash: &str,
        mut blob: LibraryBlob,
    ) -> Result<(), PeerError> {
        #[derive(serde::Deserialize)]
        struct Offset {
            have: u64,
        }
        let mut offset = 0;
        for _ in 0..3 {
            if conn.stopped()
                || self
                    .permitted(&conn.peer())
                    .is_none_or(|max| blob.size > max)
            {
                return Ok(());
            }
            blob.body
                .seek(SeekFrom::Start(offset))
                .map_err(PeerError::Offline)?;
            let path = format!("peer/blob/{hash}?size={}&offset={offset}", blob.size);
            let mut checked = |buf: &mut [u8]| {
                if conn.stopped()
                    || self
                        .permitted(&conn.peer())
                        .is_none_or(|max| blob.size > max)
                {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                blob.body.read(buf)
            };
            let response = conn.request(
                "PUT",
                &path,
                PeerBody::Stream {
                    len: blob.size - offset,
                    reader: &mut ReadFn(&mut checked),
                },
                IDLE,
            )?;
            match response.status {
                200 | 403 | 404 => return Ok(()),
                202 | 409 => {
                    let reply = serde_json::from_reader::<_, Offset>(response.body.take(1024))
                        .map_err(|_| protocol())?;
                    if reply.have > blob.size || reply.have == offset {
                        return Err(protocol());
                    }
                    offset = reply.have;
                }
                _ => return Err(protocol()),
            }
        }
        Err(protocol())
    }

    fn parts(&self, peer: &str) -> PathBuf {
        let key = format!("{:x}", Sha256::digest(peer.as_bytes()));
        self.store.shelf_dir().join("library-parts").join(key)
    }

    /// What was cut off while its item was deleted or replaced elsewhere is not asked for again.
    fn discard_unwanted_parts(&self) {
        let Ok(dirs) = fs::read_dir(self.store.shelf_dir().join("library-parts")) else {
            return;
        };
        let hashes: std::collections::BTreeSet<String> = dirs
            .flatten()
            .filter_map(|dir| fs::read_dir(dir.path()).ok())
            .flat_map(|files| files.flatten())
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                let hash = name.strip_suffix(".part")?;
                Some(hash.strip_suffix("-push").unwrap_or(hash).to_owned())
            })
            .collect();
        for hash in hashes {
            self.discard_completed_parts(&hash);
        }
    }

    pub(crate) fn discard_completed_parts(&self, hash: &str) {
        let root = self.store.shelf_dir().join("library-parts");
        let Ok(dirs) = fs::read_dir(root) else {
            return;
        };
        let transfers = lock(&self.transfers);
        let names = [format!("{hash}.part"), format!("{hash}-push.part")];
        let parts: Vec<_> = dirs
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
            .flat_map(|dir| names.iter().map(move |name| dir.path().join(name)))
            .filter(|path| transfers.contains_key(path) || path.exists())
            .collect();
        if !parts.is_empty() && matches!(self.store.library_blob_is_pending(hash), Ok(false)) {
            for path in parts {
                if let Some(moving) = transfers.get(&path) {
                    // The transfer owns the open file. Let its guard unlink it.
                    moving.revoked.store(true, Ordering::Release);
                } else {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    fn begin_transfer<'a>(&'a self, path: &'a Path) -> Result<Option<Transfer<'a>>, PeerError> {
        self.begin(path, false)
    }

    /// An upload that comes again takes the place of its older one as soon as that does not move.
    fn begin_upload<'a>(&'a self, path: &'a Path) -> Result<Option<Transfer<'a>>, PeerError> {
        let start = Instant::now();
        loop {
            let transfer = self.begin(path, true)?;
            if transfer.is_some() || start.elapsed() > STALLED {
                return Ok(transfer);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn begin<'a>(&'a self, path: &'a Path, again: bool) -> Result<Option<Transfer<'a>>, PeerError> {
        let mut transfers = lock(&self.transfers);
        if let Some(moving) = transfers.get(path) {
            if !again || lock(&moving.last).elapsed() < STALLED {
                return Ok(None);
            }
            moving.replaced.store(true, Ordering::Release);
        }
        fs::create_dir_all(path.parent().unwrap()).map_err(PeerError::Offline)?;
        let moving = Arc::new(Moving {
            revoked: AtomicBool::new(false),
            replaced: AtomicBool::new(false),
            last: Mutex::new(Instant::now()),
        });
        transfers.insert(path.to_owned(), moving.clone());
        Ok(Some(Transfer {
            sync: self,
            path,
            moving,
        }))
    }

    pub(crate) fn fetch_from_lan(
        &self,
        peers: &super::PeerManager,
        item: &LibraryPending,
        allowed: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        self.fetch_from_connections(&peers.collection_connections(), item, allowed)
    }

    fn wait_for_active_transfer(
        &self,
        path: &Path,
        push_path: &Path,
        conn: &dyn PeerConn,
        allowed: &dyn Fn() -> bool,
    ) {
        let mut transfers = lock(&self.transfers);
        while allowed()
            && !conn.stopped()
            && (transfers.contains_key(path) || transfers.contains_key(push_path))
        {
            let (guard, _) = self
                .transfer_done
                .wait_timeout(transfers, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            transfers = guard;
        }
    }

    pub(crate) fn fetch_from_connections(
        &self,
        conns: &[Arc<dyn PeerConn>],
        item: &LibraryPending,
        allowed: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        for conn in conns {
            let peer = conn.peer();
            loop {
                if !allowed() {
                    return Ok(false);
                }
                if self.store.cloud_file_here(item).map_err(io::Error::other)? {
                    return Ok(true);
                }
                if conn.stopped() || self.permitted(&peer).is_none_or(|max| item.size > max) {
                    break;
                }
                let dir = self.parts(&peer.id);
                let path = dir.join(format!("{}.part", item.sha256));
                let push_path = dir.join(format!("{}-push.part", item.sha256));
                self.wait_for_active_transfer(&path, &push_path, conn.as_ref(), allowed);
                if self.store.cloud_file_here(item).map_err(io::Error::other)? {
                    return Ok(true);
                }
                if !allowed() {
                    return Ok(false);
                }
                match self.download(conn.as_ref(), &peer, item, allowed) {
                    Ok(Download::Busy) => continue,
                    Ok(Download::Done) => {
                        if self.store.cloud_file_here(item).map_err(io::Error::other)? {
                            return Ok(true);
                        }
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        Ok(false)
    }

    fn download(
        &self,
        conn: &dyn PeerConn,
        peer: &Peer,
        item: &LibraryPending,
        requested: &dyn Fn() -> bool,
    ) -> Result<Download, PeerError> {
        let path = self.parts(&peer.id).join(format!("{}.part", item.sha256));
        if !requested() || conn.stopped() || self.permitted(&conn.peer()).is_none() {
            return Ok(Download::Done);
        }
        let Some(transfer) = self.begin_transfer(&path)? else {
            return Ok(Download::Busy);
        };
        // A different route can finish between listing the pending files and opening a part.
        if !self.store.library_blob_is_pending(&item.sha256).map_err(storage)? {
            return Ok(Download::Done);
        }
        let mut offset = path.metadata().map_or(0, |m| m.len());
        if offset > item.size {
            fs::remove_file(&path).map_err(PeerError::Offline)?;
            offset = 0;
        }
        let mut body = if offset == item.size {
            Box::new(io::empty()) as Box<dyn Read + Send>
        } else {
            let resource = format!("peer/blob/{}?item={}", item.sha256, item.uid);
            let response = conn.request_range(&resource, offset, IDLE)?;
            match response.status {
                404 | 403 => return Ok(Download::Done),
                200 => {
                    if offset != 0 {
                        fs::remove_file(&path).map_err(PeerError::Offline)?;
                        offset = 0;
                    }
                }
                206 if response.content_range.as_deref()
                    == Some(format!("bytes {offset}-{}/{}", item.size - 1, item.size).as_str()) => {
                }
                _ => return Err(protocol()),
            }
            if response
                .content_length
                .is_some_and(|len| len != item.size - offset)
            {
                return Err(protocol());
            }
            response.body
        };
        let allowed = || {
            requested()
                && transfer.active()
                && !conn.stopped()
                && self
                    .permitted(&conn.peer())
                    .is_some_and(|max| item.size <= max)
        };
        match receive_blob_part(
            &path,
            offset,
            item.size,
            &item.sha256,
            &mut body,
            allowed,
            |_| {},
        )? {
            BlobPart::Complete(mut blob) => {
                let guard = lock(&self.transfers);
                if allowed() {
                    self.store
                        .library_complete(item, &mut blob)
                        .map_err(storage)?;
                    drop(blob);
                    fs::remove_file(&path).map_err(PeerError::Offline)?;
                }
                drop(guard);
                drop(transfer);
                self.discard_completed_parts(&item.sha256);
                Ok(Download::Done)
            }
            BlobPart::Partial(_) => Err(PeerError::Offline(io::Error::from(
                io::ErrorKind::UnexpectedEof,
            ))),
            BlobPart::Offset(_) | BlobPart::Corrupt | BlobPart::Paused => Ok(Download::Done),
        }
    }

    /// The shared blob PUT handler can use this after it has a complete, staged file.
    /// It accepts only hashes requested from this authenticated member.
    pub(crate) fn accept_blob(
        &self,
        peer: &Peer,
        hash: &str,
        size: u64,
        staged: &mut File,
    ) -> Result<bool, PeerError> {
        if self.permitted(peer).is_none_or(|max| size > max) {
            return Ok(false);
        }
        let mut applied = false;
        for item in self
            .store
            .library_pending_for_hash(&peer.id, hash, size)
            .map_err(storage)?
        {
            staged
                .seek(SeekFrom::Start(0))
                .map_err(PeerError::Offline)?;
            applied |= self
                .store
                .library_complete(&item, staged)
                .map_err(storage)?;
        }
        Ok(applied)
    }

    pub(crate) fn forget(&self, peer: &str) {
        let transfers = lock(&self.transfers);
        let parts = self.parts(peer);
        for (path, moving) in transfers.iter() {
            if path.parent() == Some(parts.as_path()) {
                moving.revoked.store(true, Ordering::Release);
            }
        }
        let _ = self.store.library_forget(peer);
        // Only this peer's flat, digest-named transfer directory belongs to us.
        if let Ok(entries) = fs::read_dir(&parts) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(parts);
    }
}

impl LibraryFeed for LibrarySync {
    fn arrived(&self, hash: &str) {
        self.discard_completed_parts(hash);
    }

    fn tip(&self, peer: &Peer) -> Option<String> {
        self.permitted(peer)?;
        self.tip()
    }

    fn pull(&self, conn: &dyn PeerConn, tip: &str) -> Result<(), PeerError> {
        self.pull(conn, Some(tip))
    }

    fn handle(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool {
        self.serve(peer, route, req)
    }

    fn upload(&self, peer: &Peer, hash: &str, req: &mut Request<'_>) -> bool {
        let Some(size) = query_value(&req.query, "size").and_then(|s| s.parse::<u64>().ok()) else {
            return false;
        };
        let Some(offset) = query_value(&req.query, "offset").and_then(|s| s.parse::<u64>().ok())
        else {
            return false;
        };
        if !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || hash.len() != 64
            || offset > size
            || req.body_len() > size - offset
            || self.permitted(peer).is_none_or(|max| size > max)
        {
            return false;
        }
        match self.store.library_pending_for_hash(&peer.id, hash, size) {
            Ok(pending) if pending.is_empty() => return false,
            Err(_) => {
                req.respond_empty(500, &[]);
                return true;
            }
            Ok(_) => {}
        }
        let path = self.parts(&peer.id).join(format!("{hash}-push.part"));
        let result: Result<u16, PeerError> = (|| {
            let Some(transfer) = self.begin_upload(&path)? else {
                req.close_after();
                return Ok(423);
            };
            if !self.store.library_blob_is_pending(hash).map_err(storage)? {
                req.close_after();
                return Ok(404);
            }
            let allowed =
                || transfer.active() && self.permitted(peer).is_some_and(|max| size <= max);
            if !allowed() {
                req.close_after();
                return Ok(403);
            }
            let result = receive_blob_part(&path, offset, size, hash, req, allowed, |_| transfer.moved())?;
            if transfer.replaced() {
                req.close_after();
                return Ok(423);
            }
            if let BlobPart::Complete(mut file) = result {
                let guard = lock(&self.transfers);
                if !allowed() {
                    req.close_after();
                    return Ok(403);
                }
                let applied = self.accept_blob(peer, hash, size, &mut file)?;
                drop(file);
                fs::remove_file(&path).map_err(PeerError::Offline)?;
                drop(guard);
                drop(transfer);
                self.discard_completed_parts(hash);
                return Ok(if applied { 200 } else { 404 });
            }
            match result {
                BlobPart::Partial(have) => {
                    req.respond_json(202, &serde_json::json!({"have":have}).to_string());
                    Ok(0)
                }
                BlobPart::Offset(have) => {
                    req.respond_json(409, &serde_json::json!({"have":have}).to_string());
                    Ok(0)
                }
                BlobPart::Corrupt => Ok(422),
                BlobPart::Paused => {
                    req.close_after();
                    Ok(403)
                }
                BlobPart::Complete(_) => unreachable!(),
            }
        })();
        match result {
            Ok(0) => {}
            Ok(status) => req.respond_empty(status, &[]),
            Err(_) => req.respond_empty(500, &[]),
        }
        true
    }

    fn push(&self, conn: &dyn PeerConn) -> Result<(), PeerError> {
        self.push_once(conn)
    }

    fn forget(&self, peer: &str) {
        self.forget(peer);
    }
}

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
