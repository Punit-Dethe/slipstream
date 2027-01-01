mod auth;
mod http;
mod probe;
#[cfg(test)]
mod tests;

pub use auth::{available, SignIn, SignInState};
pub use http::Shutdown;
#[doc(hidden)]
pub use probe::run as run_probe;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    sync::{Arc, Condvar, Mutex},
};

use cloudwind_shelf_core::sqlite::{
    cloud_drive::{Index, Reservation, Scan},
    SqliteStore,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use ureq3::{http::request::Builder, SendBody};
use url::Url;
use zeroize::Zeroizing;

use super::{Change, Changes, Listing, Object, ObjectStore, Upload, Usage};
use http::{header, invalid, DriveResponse as Response, Error};

const FILE_FIELDS: &str =
    "id,appProperties,trashed,mimeType,size,modifiedTime,sha256Checksum,ownedByMe";
const FOLDER: &str = "application/vnd.google-apps.folder";
const BINARY: &str = "application/octet-stream";
const README: &[u8] =
    b"Slipstream stores cloud backups and sync data here. Please do not edit these files.\n";
const SMALL_UPLOAD: u64 = 5 * 1024 * 1024;
const PAGE_LIMIT: u64 = 1024 * 1024;
const ID_BATCH: usize = 100;
const FOLDER_KEY: &str = "@folder";
const README_KEY: &str = "@readme";

#[derive(Default)]
struct KeyLocks {
    held: Mutex<BTreeSet<String>>,
    wake: Condvar,
}

struct KeyGuard<'a> {
    locks: &'a KeyLocks,
    key: String,
}

impl KeyLocks {
    fn lock(&self, key: &str) -> KeyGuard<'_> {
        let mut held = self.held.lock().unwrap();
        while held.contains(key) {
            held = self.wake.wait(held).unwrap();
        }
        held.insert(key.to_owned());
        KeyGuard {
            locks: self,
            key: key.to_owned(),
        }
    }
}

impl Drop for KeyGuard<'_> {
    fn drop(&mut self) {
        self.locks.held.lock().unwrap().remove(&self.key);
        self.locks.wake.notify_all();
    }
}

pub struct Drive {
    auth: Arc<SignIn>,
    generation: u64,
    index: Index,
    namespace: String,
    stop: Shutdown,
    folder: Mutex<Option<String>>,
    keys: KeyLocks,
    ids: Mutex<VecDeque<String>>,
    sessions: Mutex<BTreeMap<(String, String), Zeroizing<String>>>,
}

impl Drive {
    pub fn new(auth: Arc<SignIn>, shelf: Arc<SqliteStore>) -> io::Result<Self> {
        Self::with_namespace(auth, shelf, "slipstream-v1".into())
    }

    fn with_namespace(
        auth: Arc<SignIn>,
        shelf: Arc<SqliteStore>,
        namespace: String,
    ) -> io::Result<Self> {
        let (generation, account) = auth.binding()?;
        let scope = Sha256::digest(format!("{namespace}\0{}\0{account}", auth.credentials.id));
        let index = Index::new(shelf, format!("{scope:x}")).map_err(db)?;
        Ok(Self {
            auth,
            generation,
            index,
            namespace,
            stop: Shutdown::default(),
            folder: Mutex::new(None),
            keys: KeyLocks::default(),
            ids: Mutex::new(VecDeque::new()),
            sessions: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn shutdown_handle(&self) -> Shutdown {
        self.stop.clone()
    }

    pub(super) fn delete_backup(&self) -> io::Result<()> {
        let backup =
            |key: &str| key == README_KEY || key.starts_with(super::service::BACKUP_PREFIX);
        // Drive's list can lag behind, so files uploaded just now may be missing from it.
        let mut unlisted: BTreeSet<_> = self
            .index
            .uploads()
            .map_err(db)?
            .into_iter()
            .filter_map(|(key, id)| backup(&key).then_some(id))
            .collect();
        let mut ids = tempfile::tempfile()?;
        self.walk_files(&self.query(None, true), |files| {
            for file in files {
                if file.owned_by_me
                    && file.belongs(&self.namespace)
                    && file.mime_type.as_deref() != Some(FOLDER)
                    && file.key().is_some_and(backup)
                {
                    validate_id(&file.id)?;
                    unlisted.remove(&file.id);
                    writeln!(ids, "{}", file.id)?;
                }
            }
            Ok(())
        })?;
        ids.rewind()?;
        for id in BufReader::new(ids).lines() {
            self.purge_id(&id?)?;
        }
        for id in &unlisted {
            self.purge_id(id)?;
        }
        self.index.clear().map_err(db)?;
        *self.folder.lock().unwrap() = None;
        self.ids.lock().unwrap().clear();
        self.sessions.lock().unwrap().clear();
        Ok(())
    }

    fn request(
        &self,
        method: &str,
        url: &Url,
        mut send: impl FnMut(Builder) -> http::Result<Response>,
    ) -> http::Result<Response> {
        self.auth.request(self.generation, &self.stop, |token| {
            self.auth.http.retry(&self.stop, || {
                http::timed(method, url, || send(self.authorized(method, url, token)))
            })
        })
    }

    fn authorized(&self, method: &str, url: &Url, token: &str) -> Builder {
        ureq3::http::Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("Authorization", format!("Bearer {token}"))
    }

    fn send_json(&self, request: Builder, value: &Value) -> http::Result<Response> {
        self.auth.http.send(
            request.header("Content-Type", "application/json"),
            value.to_string().as_bytes(),
            true,
        )
    }

    fn json<T: serde::de::DeserializeOwned>(&self, url: &Url) -> http::Result<T> {
        let response = self.request("GET", url, |r| self.auth.http.send(r, (), true))?;
        Ok(http::drive_json(response, PAGE_LIMIT)?)
    }

    fn api(&self, path: &str) -> Url {
        self.auth.endpoints.api.join(path).unwrap()
    }

    fn file_url(&self, id: &str) -> io::Result<Url> {
        validate_id(id)?;
        let mut url = self.api("files/");
        url.path_segments_mut().unwrap().pop_if_empty().push(id);
        url.query_pairs_mut()
            .append_pair("supportsAllDrives", "true");
        Ok(url)
    }

    fn upload_url(&self, kind: &str) -> Url {
        let mut url = self.auth.endpoints.upload.join("files").unwrap();
        url.query_pairs_mut().extend_pairs([
            ("uploadType", kind),
            ("fields", FILE_FIELDS),
            ("supportsAllDrives", "true"),
        ]);
        url
    }

    fn metadata(&self, id: &str) -> io::Result<Option<File>> {
        let mut url = self.file_url(id)?;
        url.query_pairs_mut().append_pair("fields", FILE_FIELDS);
        match self.json(&url) {
            Err(e) if e.status(404) => Ok(None),
            result => Ok(Some(result?)),
        }
    }

    fn walk_files(
        &self,
        query: &str,
        mut visit: impl FnMut(Vec<File>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut url = self.api("files");
        url.query_pairs_mut().extend_pairs([
            ("q", query),
            ("spaces", "drive"),
            ("corpora", "user"),
            ("supportsAllDrives", "true"),
            ("includeItemsFromAllDrives", "true"),
            ("pageSize", "200"),
            (
                "fields",
                &format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})"),
            ),
        ]);
        let mut token = None::<String>;
        loop {
            let mut page_url = url.clone();
            if let Some(token) = &token {
                page_url.query_pairs_mut().append_pair("pageToken", token);
            }
            let page: FilePage = self.json(&page_url)?;
            if page.incomplete_search {
                return Err(invalid("Google Drive returned an incomplete listing"));
            }
            visit(page.files)?;
            let Some(next) = page.next_page_token else {
                return Ok(());
            };
            if Some(&next) == token.as_ref() {
                return Err(invalid("Google Drive repeated a file page token"));
            }
            token = Some(next);
        }
    }

    fn query(&self, key: Option<&str>, include_trash: bool) -> String {
        let mut query = prop("s", &self.namespace);
        if let Some(key) = key {
            query.push_str(" and ");
            query.push_str(&prop("k", key));
        }
        if !include_trash {
            query.push_str(" and trashed = false");
        }
        query
    }

    fn matches(&self, file: &File, key: &str) -> bool {
        file.belongs(&self.namespace)
            && file.key() == Some(key)
            && (file.mime_type.as_deref() == Some(FOLDER)) == (key == FOLDER_KEY)
    }

    fn winner(&self, key: &str) -> io::Result<Option<File>> {
        self.find_existing(key, false)
    }

    fn find_existing(&self, key: &str, prune_duplicates: bool) -> io::Result<Option<File>> {
        let mut winner: Option<File> = None;
        let mut extras = Vec::new();
        self.walk_files(&self.query(Some(key), false), |files| {
            for file in files {
                if !file.trashed && self.matches(&file, key) {
                    match &mut winner {
                        Some(current) if file.id < current.id => {
                            let displaced = std::mem::replace(current, file);
                            if prune_duplicates {
                                extras.push(displaced);
                            }
                        }
                        Some(_) => {
                            if prune_duplicates {
                                extras.push(file);
                            }
                        }
                        None => winner = Some(file),
                    }
                }
            }
            Ok(())
        })?;
        if let Some(winner) = winner {
            if prune_duplicates && !extras.is_empty() && winner.owned_by_me {
                if let Some(hash) = &winner.sha256_checksum {
                    for duplicate in extras {
                        if duplicate.id > winner.id
                            && duplicate.owned_by_me
                            && !duplicate.trashed
                            && duplicate.size == winner.size
                            && duplicate.sha256_checksum.as_ref() == Some(hash)
                        {
                            self.purge_id(&duplicate.id)?;
                        }
                    }
                }
            }
            return Ok(Some(winner));
        }
        if let Some(row) = self.index.reservation(key).map_err(db)? {
            if let Some(file) = self.metadata(&row.id)? {
                if !file.trashed && self.matches(&file, key) {
                    return Ok(Some(file));
                }
            }
        }
        let mut after = String::new();
        loop {
            let ids = self.index.ids(key, &after).map_err(db)?;
            if ids.is_empty() {
                return Ok(None);
            }
            for id in ids {
                if let Some(file) = self.metadata(&id)? {
                    if !file.trashed && self.matches(&file, key) {
                        return Ok(Some(file));
                    }
                }
                after = id;
            }
        }
    }

    fn next_id(&self) -> io::Result<String> {
        let mut pool = self.ids.lock().unwrap();
        if let Some(id) = pool.pop_front() {
            return Ok(id);
        }
        #[derive(Deserialize)]
        struct Ids {
            ids: Vec<String>,
        }
        let count = ID_BATCH.to_string();
        let mut url = self.api("files/generateIds");
        url.query_pairs_mut()
            .extend_pairs([("count", count.as_str()), ("space", "drive")]);
        let batch = self.json::<Ids>(&url)?.ids;
        let mut valid = Vec::with_capacity(batch.len());
        for id in batch {
            validate_id(&id)?;
            valid.push(id);
        }
        let mut iter = valid.into_iter();
        let first = iter
            .next()
            .ok_or_else(|| invalid("Google Drive did not reserve a file ID"))?;
        for id in iter {
            if pool.len() >= ID_BATCH {
                break;
            }
            pool.push_back(id);
        }
        Ok(first)
    }

    fn reserve(&self, key: &str) -> io::Result<Reservation> {
        let id = self.next_id()?;
        let row = self.index.reserve(key, &id).map_err(db)?;
        if row.id != id {
            let mut pool = self.ids.lock().unwrap();
            if pool.len() < ID_BATCH {
                pool.push_front(id);
            }
        }
        Ok(row)
    }

    fn properties(&self, key: &str) -> Value {
        json!({ "s": self.namespace, "k": key })
    }

    fn ensure_folder(&self) -> io::Result<String> {
        let mut cached = self.folder.lock().unwrap();
        self.ensure_folder_locked(&mut cached)
    }

    fn recreate_folder(&self, stale: &str) -> io::Result<Option<String>> {
        let mut cached = self.folder.lock().unwrap();
        if let Some(current) = cached.as_deref() {
            if current != stale {
                return Ok(Some(current.to_owned()));
            }
        }
        if !self.metadata(stale)?.is_none_or(|folder| folder.trashed) {
            return Ok(None);
        }
        if let Some(row) = self.index.reservation(FOLDER_KEY).map_err(db)? {
            self.index.forget_upload(FOLDER_KEY, &row.id).map_err(db)?;
        }
        *cached = None;
        self.ensure_folder_locked(&mut cached).map(Some)
    }

    fn ensure_folder_locked(&self, cached: &mut Option<String>) -> io::Result<String> {
        if let Some(folder) = cached {
            return Ok(folder.clone());
        }
        let folder = if let Some(folder) = self.winner(FOLDER_KEY)? {
            folder
        } else {
            if let Some(row) = self.index.reservation(FOLDER_KEY).map_err(db)? {
                if row.complete {
                    self.index.forget_upload(FOLDER_KEY, &row.id).map_err(db)?;
                }
            }
            let reservation = self.reserve(FOLDER_KEY)?;
            let body = json!({
                "id": reservation.id,
                "name": "Slipstream",
                "mimeType": FOLDER,
                "appProperties": self.properties(FOLDER_KEY),
            });
            let mut url = self.api("files");
            url.query_pairs_mut().append_pair("fields", FILE_FIELDS);
            let result = self.request("POST", &url, |r| self.send_json(r, &body));
            self.resolve_creation(FOLDER_KEY, &reservation.id, result)?
        };
        let mut reader = Cursor::new(README);
        match self.create(
            README_KEY,
            "Read me.txt",
            "text/plain",
            &folder.id,
            &mut Upload {
                bytes: README.len() as u64,
                reader: &mut reader,
            },
            false,
        ) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        *cached = Some(folder.id.clone());
        Ok(folder.id)
    }

    fn create(
        &self,
        key: &str,
        name: &str,
        mime: &str,
        folder: &str,
        data: &mut Upload<'_>,
        known_absent: bool,
    ) -> io::Result<File> {
        let mut reservation = self.index.reservation(key).map_err(db)?;
        if reservation.as_ref().is_some_and(|row| row.complete) {
            let id = &reservation.as_ref().unwrap().id;
            let existing = if known_absent {
                self.metadata(id)?
                    .filter(|file| !file.trashed && self.matches(file, key))
            } else {
                self.find_existing(key, valid_key(key))?
            };
            if let Some(file) = existing {
                verify_size(&file, data.bytes)?;
                return Ok(file);
            }
            self.index.forget_upload(key, id).map_err(db)?;
            reservation = None;
        }
        let reservation = match reservation {
            Some(row) => row,
            None => {
                if !known_absent {
                    if let Some(file) = self.find_existing(key, valid_key(key))? {
                        verify_size(&file, data.bytes)?;
                        return Ok(file);
                    }
                }
                self.reserve(key)?
            }
        };
        let metadata = json!({
            "id": reservation.id,
            "name": name,
            "mimeType": mime,
            "parents": [folder],
            "appProperties": self.properties(key),
        });
        let result = if data.bytes <= SMALL_UPLOAD {
            self.multipart(&metadata, mime, data)
        } else {
            self.resumable(key, &reservation, &metadata, mime, data)
        };
        let file = self.resolve_creation(key, &reservation.id, result)?;
        verify_size(&file, data.bytes)?;
        Ok(file)
    }

    fn resolve_creation(
        &self,
        key: &str,
        id: &str,
        result: http::Result<Response>,
    ) -> io::Result<File> {
        let file = match result {
            Err(error) if error.status(409) => self
                .metadata(id)?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?,
            result => http::drive_json(result?, PAGE_LIMIT)?,
        };
        if file.id != id || file.trashed || !self.matches(&file, key) {
            return Err(invalid("Google Drive returned unexpected upload metadata"));
        }
        let bytes = if key == FOLDER_KEY { 0 } else { file.bytes()? };
        self.index.upload_complete(key, id, bytes).map_err(db)?;
        self.sessions
            .lock()
            .unwrap()
            .remove(&(key.to_owned(), id.to_owned()));
        Ok(file)
    }

    fn multipart(
        &self,
        metadata: &Value,
        mime: &str,
        data: &mut Upload<'_>,
    ) -> http::Result<Response> {
        let boundary = auth::random_string()?;
        let start = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: {mime}\r\n\r\n"
        );
        let end = format!("\r\n--{boundary}--\r\n");
        let len = start.len() as u64 + data.bytes + end.len() as u64;
        let url = self.upload_url("multipart");
        self.request("POST", &url, |r| {
            data.reader
                .seek(SeekFrom::Start(0))
                .map_err(|error| io::Error::from(error.kind()))?;
            let mut source_err = None;
            let mut body = start
                .as_bytes()
                .chain(CheckedRead::with_source_error(
                    &mut *data.reader,
                    data.bytes,
                    self.stop.clone(),
                    &mut source_err,
                ))
                .chain(end.as_bytes());
            let result = self.auth.http.send(
                r.header(
                    "Content-Type",
                    format!("multipart/related; boundary={boundary}"),
                )
                .header("Content-Length", len),
                SendBody::from_reader(&mut body),
                false,
            );
            if let Some(kind) = source_err {
                return Err(Error::Io(io::Error::from(kind)));
            }
            result
        })
    }

    fn resumable(
        &self,
        key: &str,
        row: &Reservation,
        metadata: &Value,
        mime: &str,
        data: &mut Upload<'_>,
    ) -> http::Result<Response> {
        let session_key = (key.to_owned(), row.id.clone());
        let mut resume = row
            .session
            .as_deref()
            .and_then(|sealed| self.auth.unseal_session(sealed).ok().flatten())
            .or_else(|| self.sessions.lock().unwrap().get(&session_key).cloned())
            .and_then(|uri| self.session_url(&uri).ok());
        let mut attempts = 0;
        let mut restart = false;
        loop {
            let (uri, probe) = if let Some(uri) = resume.take() {
                (uri, true)
            } else {
                let start = self.request("POST", &self.upload_url("resumable"), |r| {
                    self.send_json(
                        r.header("X-Upload-Content-Type", mime)
                            .header("X-Upload-Content-Length", data.bytes),
                        metadata,
                    )
                })?;
                let location = header(&start, "Location")
                    .ok_or_else(|| invalid("Missing Drive upload session"))?;
                let uri = self.session_url(location)?;
                let sealed = self.auth.seal_session(uri.as_str())?;
                if sealed.is_some() {
                    self.index
                        .save_session(key, &row.id, sealed.as_deref())
                        .map_err(db)?;
                } else {
                    self.sessions
                        .lock()
                        .unwrap()
                        .insert(session_key.clone(), Zeroizing::new(uri.to_string()));
                }
                (uri, false)
            };
            match self.send_remaining(&uri, probe, data, &mut attempts) {
                Err(error) if (error.status(404) || error.status(410)) && !restart => {
                    self.index.save_session(key, &row.id, None).map_err(db)?;
                    self.sessions.lock().unwrap().remove(&session_key);
                    attempts = 0;
                    restart = true;
                }
                result => return result,
            }
        }
    }

    fn session_url(&self, raw: &str) -> io::Result<Url> {
        let url = Url::parse(raw).map_err(|_| invalid("Invalid Drive upload session"))?;
        if url.origin() != self.auth.endpoints.upload.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid("Unexpected Drive upload session origin"));
        }
        Ok(url)
    }

    fn send_remaining(
        &self,
        uri: &Url,
        mut probe: bool,
        data: &mut Upload<'_>,
        attempts: &mut u32,
    ) -> http::Result<Response> {
        let mut offset = 0;
        loop {
            self.stop.check()?;
            let sent = if probe {
                self.request("PUT", uri, |r| {
                    self.auth.http.send(
                        r.header("Content-Length", "0")
                            .header("Content-Range", format!("bytes */{}", data.bytes)),
                        (),
                        true,
                    )
                })
            } else {
                let count = data.bytes - offset;
                let header = format!("bytes {offset}-{}/{}", offset + count - 1, data.bytes);
                self.auth.request(self.generation, &self.stop, |token| {
                    data.reader
                        .seek(SeekFrom::Start(offset))
                        .map_err(|error| io::Error::from(error.kind()))?;
                    self.auth.http.wait_for_rate_limit(&self.stop)?;
                    let mut source_err = None;
                    let mut body = CheckedRead::with_source_error(
                        &mut *data.reader,
                        count,
                        self.stop.clone(),
                        &mut source_err,
                    );
                    let result = http::timed("PUT", uri, || {
                        self.auth.http.send(
                            self.authorized("PUT", uri, token)
                                .header("Content-Length", count)
                                .header("Content-Range", &header),
                            SendBody::from_reader(&mut body),
                            false,
                        )
                    });
                    if let Some(kind) = source_err {
                        return Err(Error::Io(io::Error::from(kind)));
                    }
                    result
                })
            };
            let response = match sent {
                Err(error)
                    if !probe
                        && error.retryable()
                        && self.auth.http.pause(attempts, Some(&error), &self.stop)? =>
                {
                    probe = true;
                    continue;
                }
                result => result?,
            };
            if response.status().as_u16() != 308 {
                return Ok(response);
            }
            let next = acknowledged(&response)?;
            if next >= data.bytes {
                return Err(invalid("Invalid Drive upload offset").into());
            }
            if next > offset {
                *attempts = 0;
            } else if !probe && !self.auth.http.pause(attempts, None, &self.stop)? {
                return Err(io::Error::other("Google Drive upload stopped making progress").into());
            }
            offset = next;
            probe = false;
        }
    }

    fn purge_id(&self, id: &str) -> io::Result<()> {
        let url = self.file_url(id)?;
        match self.request("DELETE", &url, |r| self.auth.http.send(r, (), true)) {
            Err(error) if error.status(404) => Ok(()),
            result if (200..=299).contains(&result.as_ref().map_or(0, |r| r.status().as_u16())) => {
                Ok(())
            }
            Ok(_) => Err(invalid("Unexpected Drive delete response")),
            Err(error) => Err(error.into()),
        }
    }

    fn purge_matching(&self, key: &str, matches: impl Fn(&File) -> bool) -> io::Result<()> {
        let mut ids = None;
        self.walk_files(&self.query(Some(key), true), |files| {
            for file in files {
                if self.matches(&file, key) && matches(&file) {
                    validate_id(&file.id)?;
                    if ids.is_none() {
                        ids = Some(tempfile::tempfile()?);
                    }
                    writeln!(ids.as_mut().unwrap(), "{}", file.id)?;
                }
            }
            Ok(())
        })?;
        if let Some(mut ids) = ids {
            ids.rewind()?;
            for id in BufReader::new(ids).lines() {
                self.purge_id(&id?)?;
            }
        }
        Ok(())
    }

    fn stage_listing(&self, prefix: &str, scan: &Scan<'_>) -> io::Result<()> {
        let mut layout = (None::<String>, false);
        self.walk_files(&self.query(None, false), |files| {
            for file in &files {
                if self.matches(file, FOLDER_KEY)
                    && layout.0.as_ref().is_none_or(|id| file.id < *id)
                {
                    layout.0 = Some(file.id.clone());
                }
                layout.1 |= self.matches(file, README_KEY);
            }
            let files = files
                .into_iter()
                .filter_map(|file| {
                    let key = self.object(&file).filter(|key| key.starts_with(prefix))?;
                    let object = file.object(key);
                    Some(object.map(|obj| (file.id, Some(obj))))
                })
                .collect::<io::Result<Vec<_>>>()?;
            scan.stage(&files).map_err(db)
        })?;
        if let (Some(id), true) = layout {
            validate_id(&id)?;
            self.folder.lock().unwrap().get_or_insert(id);
        }
        Ok(())
    }

    fn object<'a>(&self, file: &'a File) -> Option<&'a str> {
        let key = file.key()?;
        (file.belongs(&self.namespace)
            && !file.trashed
            && file.mime_type.as_deref() != Some(FOLDER)
            && valid_key(key))
        .then_some(key)
    }

    fn start_token(&self) -> io::Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Token {
            start_page_token: String,
        }
        let mut url = self.api("changes/startPageToken");
        url.query_pairs_mut()
            .append_pair("supportsAllDrives", "true");
        Ok(self.json::<Token>(&url)?.start_page_token)
    }

    fn stage_changes(&self, start: &str, scan: &Scan<'_>) -> http::Result<String> {
        let mut url = self.api("changes");
        url.query_pairs_mut().extend_pairs([
            ("includeRemoved", "true"),
            ("includeItemsFromAllDrives", "true"),
            ("supportsAllDrives", "true"),
            ("spaces", "drive"),
            ("pageSize", "200"),
            (
                "fields",
                &format!(
                    "nextPageToken,newStartPageToken,changes(fileId,removed,file({FILE_FIELDS}))"
                ),
            ),
        ]);
        let mut token = start.to_owned();
        loop {
            let mut page_url = url.clone();
            page_url.query_pairs_mut().append_pair("pageToken", &token);
            let page: ChangePage = self.json(&page_url)?;
            let mut staged = Vec::with_capacity(page.changes.len());
            for change in page.changes {
                let Some(id) = change.file_id else {
                    continue;
                };
                if change.removed {
                    staged.push((id, None));
                } else if let Some(file) = change.file {
                    let object = self.object(&file).map(|key| file.object(key)).transpose()?;
                    staged.push((id, object));
                }
            }
            scan.stage(&staged).map_err(db)?;
            if let Some(next) = page.next_page_token {
                if next == token {
                    return Err(invalid("Google Drive repeated a change page token").into());
                }
                token = next;
            } else {
                return page
                    .new_start_page_token
                    .ok_or_else(|| invalid("Missing Drive change checkpoint").into());
            }
        }
    }

    fn changes_from<'a>(
        &'a self,
        scan: Scan<'a>,
        previous: Option<&str>,
        start: &str,
    ) -> http::Result<Option<Changes<'a>>> {
        let tip = self.stage_changes(start, &scan)?;
        if !scan.prepare_changes(previous).map_err(db)? {
            return Ok(None);
        }
        let previous = previous.map(str::to_owned);
        let commit_tip = tip.clone();
        Ok(Some(Changes {
            token: tip,
            full: previous.is_none(),
            entries: Box::new(
                rows(scan, move |scan| {
                    if scan
                        .commit_changes(previous.as_deref(), &commit_tip)
                        .map_err(db)?
                    {
                        self.prune_duplicates(scan)?;
                    }
                    Ok(())
                })
                .map(|row| {
                    row.map(|(key, object)| object.map_or(Change::Delete(key), Change::Put))
                }),
            ),
        }))
    }
    fn prune_duplicates(&self, scan: &Scan<'_>) -> io::Result<()> {
        let mut after = String::new();
        loop {
            let pairs = scan.duplicate_batch(&after).map_err(db)?;
            if pairs.is_empty() {
                return Ok(());
            }
            for (key, winner, extra) in pairs {
                let _guard = self.keys.lock(&key);
                if let (Some(keep), Some(remove)) =
                    (self.metadata(&winner)?, self.metadata(&extra)?)
                {
                    if self.matches(&keep, &key)
                        && self.matches(&remove, &key)
                        && keep.owned_by_me
                        && remove.owned_by_me
                        && !keep.trashed
                        && !remove.trashed
                        && keep.size == remove.size
                        && keep.sha256_checksum.is_some()
                        && keep.sha256_checksum == remove.sha256_checksum
                    {
                        self.purge_id(&extra)?;
                    }
                }
                after = extra;
            }
        }
    }

    fn download(&self, id: &str, length: u64, offset: u64) -> http::Result<Box<dyn Read + Send>> {
        let mut url = self.file_url(id)?;
        url.query_pairs_mut().append_pair("alt", "media");
        let range = format!("bytes={offset}-");
        let result = self.request("GET", &url, |r| {
            let r = r.header("Accept-Encoding", "identity");
            let r = if offset == 0 {
                r
            } else {
                r.header("Range", &range)
            };
            self.auth.http.send(r, (), false)
        })?;
        if offset == 0 {
            let expected_len = length.to_string();
            if result.status() != 200
                || header(&result, "Content-Length").is_some_and(|len| len != expected_len)
            {
                return Err(invalid("Google Drive returned an unexpected download range").into());
            }
        } else {
            let expected = format!("bytes {offset}-{}/{length}", length - 1);
            if result.status() != 206 || header(&result, "Content-Range") != Some(&expected) {
                return Err(invalid("Google Drive returned an unexpected download range").into());
            }
        }
        Ok(Box::new(CheckedRead::new(
            result.into_body().into_reader(),
            length - offset,
            self.stop.clone(),
        )))
    }

    fn check_changes(&self, token: Option<&str>, direct: bool) -> io::Result<Changes<'_>> {
        let start = if direct {
            None
        } else {
            Some(self.start_token()?)
        };
        if let Some(token) = token {
            if self.index.checkpoint().map_err(db)?.as_deref() == Some(token) {
                if start.as_deref() == Some(token) {
                    return Ok(Changes {
                        token: token.to_owned(),
                        full: false,
                        entries: Box::new(std::iter::empty()),
                    });
                }
                match self.changes_from(self.index.scan().map_err(db)?, Some(token), token) {
                    Ok(Some(changes)) => return Ok(changes),
                    Ok(None) | Err(Error::Status(400 | 404 | 410, http::Reason::Other, _)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let start = start.map_or_else(|| self.start_token(), Ok)?;
        let scan = self.index.scan().map_err(db)?;
        self.stage_listing("", &scan)?;
        self.changes_from(scan, None, &start)?
            .ok_or_else(|| invalid("Drive inventory could not be committed"))
    }

    fn forget_upload(&self, key: &str, id: String) -> io::Result<()> {
        self.index.forget_upload(key, &id).map_err(db)?;
        self.sessions.lock().unwrap().remove(&(key.to_owned(), id));
        Ok(())
    }

    fn put_object(
        &self,
        key: &str,
        mut stream: Upload<'_>,
        known_absent: bool,
    ) -> io::Result<Object> {
        check_key(key)?;
        let _key_guard = self.keys.lock(key);
        let name = key
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("Backup data");
        let folder = self.ensure_folder()?;
        let file = match self.create(key, name, BINARY, &folder, &mut stream, known_absent) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(folder) = self.recreate_folder(&folder)? else {
                    return Err(error);
                };
                self.create(key, name, BINARY, &folder, &mut stream, known_absent)?
            }
            result => result?,
        };
        file.object(key)
    }
}

impl ObjectStore for Drive {
    fn put(&self, key: &str, stream: Upload<'_>) -> io::Result<Object> {
        self.put_object(key, stream, false)
    }

    fn put_new(&self, key: &str, stream: Upload<'_>) -> io::Result<Object> {
        self.put_object(key, stream, true)
    }

    fn get(&self, key: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        check_key(key)?;
        let indexed = self.index.first_object(key).map_err(db)?;
        let reservation = self
            .index
            .reservation(key)
            .map_err(db)?
            .filter(|row| row.complete)
            .and_then(|row| Some((row.id, row.bytes?)));
        let reserved =
            reservation.filter(|row| indexed.as_ref().is_none_or(|first| first.0 != row.0));
        for (id, length) in indexed.into_iter().chain(reserved) {
            if offset > 0 && offset >= length {
                return Ok(Box::new(io::empty()));
            }
            match self.download(&id, length, offset) {
                Ok(reader) => return Ok(reader),
                Err(error) if error.status(404) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let file = self.winner(key)?.ok_or(io::ErrorKind::NotFound)?;
        let length = file.bytes()?;
        if offset > 0 && offset >= length {
            return Ok(Box::new(io::empty()));
        }
        Ok(self.download(&file.id, length, offset)?)
    }

    fn list(&self, prefix: &str) -> io::Result<Listing<'_, Object>> {
        let scan = self.index.scan().map_err(db)?;
        self.stage_listing(prefix, &scan)?;
        scan.finish_list().map_err(db)?;
        Ok(Box::new(rows(scan, |_| Ok(())).filter_map(|row| {
            row.map(|(_, object)| object).transpose()
        })))
    }

    fn known(&self, prefix: &str) -> io::Result<Option<Vec<String>>> {
        self.index.known(prefix).map_err(db)
    }

    fn changed(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
        self.check_changes(token, false)
    }

    fn changed_now(&self, token: Option<&str>) -> io::Result<Changes<'_>> {
        self.check_changes(token, true)
    }

    fn delete_verified(&self, key: &str, sha256: &str) -> io::Result<Option<bool>> {
        check_key(key)?;
        let _guard = self.keys.lock(key);
        let reservation = self.index.reservation(key).map_err(db)?;
        let indexed = self.index.first_object(key).map_err(db)?;
        let file = match (reservation.as_ref(), indexed.as_ref()) {
            (Some(row), None) => self.metadata(&row.id)?,
            (Some(row), Some((id, _))) if row.id == *id => self.metadata(id)?,
            (None, Some((id, _))) => self.metadata(id)?,
            (None, None) => self.winner(key)?,
            _ => return Ok(None),
        };
        if let Some(file) = file {
            if !self.matches(&file, key) {
                return Ok(Some(false));
            }
            match file.sha256_checksum.as_deref() {
                Some(actual) if actual != sha256 => return Ok(Some(false)),
                None => return Ok(None),
                _ => self.purge_id(&file.id)?,
            }
        }
        if let Some(row) = reservation {
            self.forget_upload(key, row.id)?;
        }
        Ok(Some(true))
    }

    fn delete(&self, key: &str) -> io::Result<()> {
        check_key(key)?;
        let _key_guard = self.keys.lock(key);
        self.purge_matching(key, |_| true)?;
        if let Some(row) = self.index.reservation(key).map_err(db)? {
            if self
                .metadata(&row.id)?
                .is_some_and(|file| self.matches(&file, key))
            {
                self.purge_id(&row.id)?;
            }
            self.index.forget_upload(key, &row.id).map_err(db)?;
            self.sessions
                .lock()
                .unwrap()
                .remove(&(key.to_owned(), row.id));
        }
        let mut after = String::new();
        loop {
            let ids = self.index.ids(key, &after).map_err(db)?;
            if ids.is_empty() {
                return Ok(());
            }
            for id in ids {
                if self
                    .metadata(&id)?
                    .is_some_and(|file| self.matches(&file, key))
                {
                    self.purge_id(&id)?;
                }
                after = id;
            }
        }
    }

    fn upload_parallelism(&self) -> usize {
        4
    }

    fn close_idle(&self) {
        self.auth.http.close_idle();
    }

    fn usage(&self) -> io::Result<Usage> {
        #[derive(Deserialize)]
        struct Quota {
            limit: Option<String>,
            usage: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct About {
            storage_quota: Quota,
        }
        let mut url = self.api("about");
        url.query_pairs_mut()
            .append_pair("fields", "storageQuota(limit,usage)");
        let quota = self.json::<About>(&url)?.storage_quota;
        let available = quota
            .limit
            .map(|limit| -> io::Result<u64> {
                Ok(parse_bytes(&limit)?.saturating_sub(parse_bytes(&quota.usage)?))
            })
            .transpose()?;
        Ok(Usage { available })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: String,
    mime_type: Option<String>,
    #[serde(default)]
    trashed: bool,
    #[serde(default)]
    owned_by_me: bool,
    #[serde(default)]
    app_properties: BTreeMap<String, String>,
    size: Option<String>,
    modified_time: Option<String>,
    sha256_checksum: Option<String>,
}

impl File {
    fn key(&self) -> Option<&str> {
        self.app_properties.get("k").map(String::as_str)
    }

    fn belongs(&self, namespace: &str) -> bool {
        self.app_properties
            .get("s")
            .is_some_and(|value| value == namespace)
    }

    fn bytes(&self) -> io::Result<u64> {
        parse_bytes(
            self.size
                .as_deref()
                .ok_or_else(|| invalid("Google Drive file size is missing"))?,
        )
    }

    fn object(&self, key: &str) -> io::Result<Object> {
        let modified = self
            .modified_time
            .as_deref()
            .and_then(|date| OffsetDateTime::parse(date, &Rfc3339).ok())
            .ok_or_else(|| invalid("Invalid Google Drive modification time"))?
            .unix_timestamp();
        Ok(Object {
            key: key.into(),
            bytes: self.bytes()?,
            modified,
            sha256: self.sha256_checksum.clone(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilePage {
    #[serde(default)]
    files: Vec<File>,
    next_page_token: Option<String>,
    #[serde(default)]
    incomplete_search: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePage {
    #[serde(default)]
    changes: Vec<DriveChange>,
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveChange {
    file_id: Option<String>,
    #[serde(default)]
    removed: bool,
    file: Option<File>,
}

fn rows<'a>(
    scan: Scan<'a>,
    mut on_complete: impl FnMut(&Scan<'a>) -> io::Result<()> + 'a,
) -> impl Iterator<Item = io::Result<(String, Option<Object>)>> + 'a {
    let mut after = String::new();
    let mut rows = VecDeque::new();
    let mut finished = false;
    std::iter::from_fn(move || {
        if rows.is_empty() && !finished {
            match scan.batch(&after).map_err(db) {
                Ok(batch) if batch.is_empty() => {
                    finished = true;
                    if let Err(error) = on_complete(&scan) {
                        return Some(Err(error));
                    }
                }
                Ok(batch) => rows = batch.into(),
                Err(error) => {
                    finished = true;
                    return Some(Err(error));
                }
            }
        }
        rows.pop_front().map(|row| {
            after.clone_from(&row.0);
            Ok(row)
        })
    })
}

fn prop(key: &str, value: &str) -> String {
    let value = value.replace('\\', "\\\\").replace('\'', "\\'");
    format!("appProperties has {{ key='{key}' and value='{value}' }}")
}

fn valid_key(key: &str) -> bool {
    // Drive counts UTF-8 bytes of both "k" and its value.
    !key.is_empty() && key.len() < 124 && key != FOLDER_KEY && key != README_KEY
}

fn check_key(key: &str) -> io::Result<()> {
    if valid_key(key) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Drive object key or key exceeds 123 UTF-8 bytes",
        ))
    }
}

fn validate_id(id: &str) -> io::Result<()> {
    if !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(invalid("Invalid Google Drive file ID"))
    }
}

fn parse_bytes(value: &str) -> io::Result<u64> {
    value
        .parse()
        .map_err(|_| invalid("Invalid Google Drive byte count"))
}

fn verify_size(file: &File, bytes: u64) -> io::Result<()> {
    if file.bytes()? == bytes {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Drive object already has a different size",
        ))
    }
}

fn acknowledged(response: &Response) -> io::Result<u64> {
    let Some(range) = header(response, "Range") else {
        return Ok(0);
    };
    range
        .strip_prefix("bytes=0-")
        .and_then(|last| last.parse::<u64>().ok())
        .and_then(|last| last.checked_add(1))
        .ok_or_else(|| invalid("Invalid Drive upload range"))
}

fn db(error: cloudwind_shelf_core::ShelfError) -> io::Error {
    io::Error::other(error)
}

struct CheckedRead<'a, R> {
    reader: R,
    remaining: u64,
    stop: Shutdown,
    source_err: Option<&'a mut Option<io::ErrorKind>>,
}

impl<R> CheckedRead<'static, R> {
    fn new(reader: R, remaining: u64, stop: Shutdown) -> Self {
        Self {
            reader,
            remaining,
            stop,
            source_err: None,
        }
    }
}

impl<'a, R> CheckedRead<'a, R> {
    fn with_source_error(
        reader: R,
        remaining: u64,
        stop: Shutdown,
        source_err: &'a mut Option<io::ErrorKind>,
    ) -> Self {
        Self {
            reader,
            remaining,
            stop,
            source_err: Some(source_err),
        }
    }
}

impl<R: Read> Read for CheckedRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.remaining == 0 {
            return Ok(0);
        }
        // Interrupted is retried automatically by std::io::copy and ureq.
        if self.stop.check().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "Google Drive I/O stopped",
            ));
        }
        let len = buf
            .len()
            .min(self.remaining.try_into().unwrap_or(usize::MAX));
        let bytes = match self.reader.read(&mut buf[..len]) {
            Ok(bytes) => bytes,
            Err(error) => {
                if self.stop.check().is_err() {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "Google Drive I/O stopped",
                    ));
                }
                let kind = if matches!(
                    error
                        .get_ref()
                        .and_then(|err| err.downcast_ref::<ureq3::Error>()),
                    Some(ureq3::Error::Timeout(_))
                ) {
                    io::ErrorKind::TimedOut
                } else {
                    error.kind()
                };
                if kind != io::ErrorKind::Interrupted {
                    if let Some(slot) = &mut self.source_err {
                        slot.get_or_insert(kind);
                    }
                }
                return Err(io::Error::from(kind));
            }
        };
        if bytes == 0 {
            if let Some(slot) = &mut self.source_err {
                slot.get_or_insert(io::ErrorKind::UnexpectedEof);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.remaining -= bytes as u64;
        Ok(bytes)
    }
}
