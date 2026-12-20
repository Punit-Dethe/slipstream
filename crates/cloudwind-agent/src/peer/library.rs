//! Shared collection transport. The feed owns link scheduling and its parked long polls.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{mpsc::Receiver, Arc, Mutex},
    time::Duration,
};

use cloudwind_shelf_core::{
    sqlite::{LibraryPage, LibraryPending, SqliteStore, LIBRARY_PAGE_LIMIT},
    ShelfEvent,
};
use sha2::{Digest, Sha256};

use super::{Peer, PeerBody, PeerConn, PeerError};
use crate::lan_http::Request;

const IDLE: Duration = Duration::from_secs(15);
const PAGE_BYTES: usize = 8 * 1024 * 1024;
const TRANSFER_CHUNK: usize = 64 * 1024;
type Hook = Arc<dyn Fn() + Send + Sync>;
type Permission = dyn Fn(&Peer) -> Option<u64> + Send + Sync;

pub(crate) struct LibrarySync {
    store: Arc<SqliteStore>,
    max_bytes: Box<Permission>,
    wake: Arc<Mutex<Option<Hook>>>,
    _events: Mutex<Receiver<ShelfEvent>>,
    // A peer has one pull driver. Serialize partial-file publication and removal, including
    // revocation, without holding a lock across network reads.
    transfers: Mutex<()>,
}

fn protocol() -> PeerError {
    PeerError::Offline(io::Error::new(io::ErrorKind::InvalidData, "invalid library response"))
}

fn storage(_: cloudwind_shelf_core::ShelfError) -> PeerError {
    PeerError::Offline(io::Error::other("library storage unavailable"))
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').filter_map(|p| p.split_once('=')).find_map(|(k, v)| (k == key).then_some(v))
}

fn read_page(body: &mut dyn Read) -> Option<LibraryPage> {
    let mut bytes = Vec::new();
    body.take((PAGE_BYTES + 1) as u64).read_to_end(&mut bytes).ok()?;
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
        let events = store.subscribe_bounded_with_wake(move || {
            let hook = notify.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(hook) = hook {
                hook();
            }
        }).0;
        Ok(Self { store, max_bytes: Box::new(max_bytes), wake, _events: Mutex::new(events), transfers: Mutex::new(()) })
    }

    /// A feed wait registers a wake-only callback. It must return immediately, without doing
    /// store I/O. Re-read tip when the parked listener wakes.
    pub(crate) fn on_change(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(hook));
    }

    pub(crate) fn tip(&self) -> Option<String> {
        self.store.library_tip().ok()
    }

    fn permitted(&self, peer: &Peer) -> Option<u64> {
        peer.sync_collections.then(|| (self.max_bytes)(peer)).flatten()
    }

    /// Handle library routes and the item-addressed variant of the shared blob route.
    /// The feed continues to own the seq-addressed variant and blob PUT.
    pub(crate) fn serve(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool {
        let blob = route.strip_prefix("blob/").zip(query_value(&req.query, "item"));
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
                        let range = req.header("Range").map(|s| s.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-')));
                        let offset = match range {
                            Some(s) => s.and_then(|s| s.parse::<u64>().ok()),
                            None => query_value(&req.query, "offset").map_or(Some(0), |s| s.parse().ok()),
                        };
                        let ranged = range.is_some() || offset.is_some_and(|n| n != 0);
                        let Some(offset) = offset.filter(|n| *n < blob.size || (*n == 0 && !ranged)) else {
                            let cr = format!("bytes */{}", blob.size);
                            req.respond_empty(416, &[("Content-Range", &cr), ("Accept-Ranges", "bytes")]);
                            return true;
                        };
                        let etag = format!("\"{hash}\"");
                        let cr = ranged.then(|| format!("bytes {offset}-{}/{}", blob.size - 1, blob.size));
                        let mut headers = vec![("Content-Type", "application/octet-stream"), ("ETag", &etag),
                                               ("Accept-Ranges", "bytes")];
                        if let Some(cr) = &cr {
                            headers.push(("Content-Range", cr));
                        }
                        let mut body = blob.body;
                        if body.seek(SeekFrom::Start(offset)).is_err() {
                            req.respond_json(404, r#"{"error":"not_found"}"#);
                        } else {
                            req.respond_stream(if ranged { 206 } else { 200 }, &headers, blob.size - offset, &mut body);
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
                        let permitted = page.items.iter().filter_map(|item| item.content.as_ref())
                            .filter(|c| c.v.size.is_some_and(|size| size <= max))
                            .filter_map(|c| c.v.sha256.as_deref())
                            .collect::<std::collections::BTreeSet<_>>();
                        let want: Vec<_> = want.into_iter().filter(|h| permitted.contains(h.as_str())).collect();
                        req.respond_json(200, &serde_json::json!({"cursor":page.cursor,"want":want}).to_string());
                    }
                    Err(cloudwind_shelf_core::ShelfError::InvalidInput(_)) => req.respond_json(400, r#"{"error":"bad_page"}"#),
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
                if self.permitted(&conn.peer()).is_none() { return Ok(()) }
                let path = cursor.as_ref().map_or_else(|| "peer/library".into(), |since| format!("peer/library?since={since}"));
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
                self.store.apply_library_page(&peer.id, &page).map_err(storage)?;
                if !page.more {
                    break;
                }
                cursor = Some(page.cursor);
            }
        }
        let mut last = String::new();
        loop {
            let pending = self.store.library_pending(&peer.id, &last, LIBRARY_PAGE_LIMIT).map_err(storage)?;
            if pending.is_empty() {
                return Ok(());
            }
            for item in pending {
                let Some(max) = self.permitted(&conn.peer()) else { return Ok(()) };
                if conn.stopped() {
                    return Err(PeerError::Stopped);
                }
                if item.size <= max {
                    self.download(conn, &peer, &item)?;
                }
                last = item.uid;
            }
        }
    }

    fn parts(&self, peer: &str) -> PathBuf {
        let key = format!("{:x}", Sha256::digest(peer.as_bytes()));
        self.store.shelf_dir().join("library-parts").join(key)
    }

    fn download(&self, conn: &dyn PeerConn, peer: &Peer, item: &LibraryPending) -> Result<(), PeerError> {
        let parts = self.parts(&peer.id);
        let path = parts.join(format!("{}.part", item.sha256));
        let (mut file, mut offset) = {
            let _guard = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
            if conn.stopped() || self.permitted(&conn.peer()).is_none() {
                return Ok(());
            }
            fs::create_dir_all(&parts).map_err(PeerError::Offline)?;
            let file = OpenOptions::new().create(true).append(true).open(&path).map_err(PeerError::Offline)?;
            let mut offset = file.metadata().map_err(PeerError::Offline)?.len();
            if offset > item.size {
                file.set_len(0).map_err(PeerError::Offline)?;
                offset = 0;
            }
            (file, offset)
        };
        if offset < item.size {
            let resource = format!("peer/blob/{}?item={}", item.sha256, item.uid);
            let mut response = conn.request_range(&resource, offset, IDLE)?;
            match response.status {
                404 | 403 => return Ok(()),
                200 => {
                    if offset != 0 {
                        file.set_len(0).map_err(PeerError::Offline)?;
                        offset = 0;
                    }
                }
                206 if response.content_range.as_deref() == Some(format!("bytes {offset}-{}/{}", item.size - 1, item.size).as_str()) => {}
                _ => return Err(protocol()),
            }
            if response.content_length.is_some_and(|len| len != item.size - offset) {
                return Err(protocol());
            }
            let mut buf = vec![0; TRANSFER_CHUNK];
            while offset < item.size {
                if conn.stopped() || self.permitted(&conn.peer()).is_none() {
                    return Err(PeerError::Stopped);
                }
                let take = buf.len().min((item.size - offset) as usize);
                let read = response.body.read(&mut buf[..take]).map_err(PeerError::Offline)?;
                if read == 0 {
                    return Err(PeerError::Offline(io::Error::from(io::ErrorKind::UnexpectedEof)));
                }
                file.write_all(&buf[..read]).map_err(PeerError::Offline)?;
                offset += read as u64;
            }
        }
        drop(file);
        let _guard = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        if conn.stopped() || self.permitted(&conn.peer()).is_none() {
            return Ok(());
        }
        let mut blob = File::open(&path).map_err(PeerError::Offline)?;
        self.store.library_complete(item, &mut blob).map_err(storage)?;
        drop(blob);
        fs::remove_file(path).map_err(PeerError::Offline)
    }

    /// The shared blob PUT handler can use this after it has a complete, staged file.
    /// It accepts only hashes requested from this authenticated member.
    pub(crate) fn accept_blob(&self, peer: &Peer, hash: &str, size: u64, staged: &mut File) -> Result<bool, PeerError> {
        if self.permitted(peer).is_none_or(|max| size > max) {
            return Ok(false);
        }
        let mut applied = false;
        for item in self.store.library_pending_for_hash(&peer.id, hash, size).map_err(storage)? {
            staged.seek(SeekFrom::Start(0)).map_err(PeerError::Offline)?;
            applied |= self.store.library_complete(&item, staged).map_err(storage)?;
        }
        Ok(applied)
    }

    pub(crate) fn forget(&self, peer: &str) {
        let _guard = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.store.library_forget(peer);
        // Only this peer's flat, digest-named transfer directory belongs to us.
        let parts = self.parts(peer);
        if let Ok(entries) = fs::read_dir(&parts) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(parts);
    }
}

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
