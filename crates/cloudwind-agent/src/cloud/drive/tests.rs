use std::{
    net::TcpStream,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use tiny_http::{Header, Method, Request as LocalRequest, Response as LocalResponse, Server};

use super::{
    auth::{Credentials, Endpoints},
    http::Http,
    *,
};

struct Mock {
    server: Arc<Server>,
    origin: Url,
    data: Arc<Mutex<Data>>,
    worker: Option<thread::JoinHandle<()>>,
}

struct Data {
    access: String,
    refresh: String,
    code: String,
    challenge: Option<String>,
    files: BTreeMap<String, Entry>,
    journal: Vec<Value>,
    uploads: BTreeMap<String, Entry>,
    next_id: usize,
    fail_create: bool,
    conflicts: usize,
    interrupt_chunk: bool,
    chunk_offsets: Vec<u64>,
    probes: usize,
    changes_calls: usize,
    publish_during_list: bool,
    reject_checkpoint: bool,
    rejected_access: bool,
    invalid_grant: bool,
    refreshes: usize,
    revocations: usize,
    quota_responses: VecDeque<&'static str>,
    unlimited: bool,
}

struct Entry {
    metadata: Value,
    bytes: Vec<u8>,
}

impl Entry {
    fn new(mut metadata: Value, bytes: Vec<u8>) -> Self {
        metadata["modifiedTime"] = json!("2026-12-20T08:00:00.124Z");
        metadata["size"] = json!(bytes.len().to_string());
        metadata["ownedByMe"] = json!(true);
        metadata["sha256Checksum"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        Self { metadata, bytes }
    }
}

impl Data {
    fn change(&mut self, id: &str, entry: &Value) {
        self.journal.push(json!({"fileId": id, "file": entry}));
    }

    fn insert(&mut self, entry: Entry) {
        let id = entry.metadata["id"].as_str().unwrap().to_owned();
        self.change(&id, &entry.metadata);
        self.files.insert(id, entry);
    }

    fn add(&mut self, id: &str, key: &str, bytes: &[u8]) {
        self.insert(Entry::new(
            json!({
                "id": id, "mimeType": BINARY, "appProperties": {"k": key, "s": "slipstream-v1"},
                "name": "managed by the mock", "parents": ["another-folder"],
            }),
            bytes.to_vec(),
        ));
    }

    fn remove(&mut self, id: &str) {
        if self.files.remove(id).is_some() {
            self.journal.push(json!({"fileId": id, "removed": true}));
        }
    }

    fn trash(&mut self, id: &str) {
        let file = &mut self.files.get_mut(id).unwrap().metadata;
        file["trashed"] = json!(true);
        let entry = file.clone();
        self.change(id, &entry);
    }
}

impl Mock {
    fn new() -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let origin = Url::parse(&format!("http://{}/", server.server_addr())).unwrap();
        let data = Arc::new(Mutex::new(Data {
            access: auth::random_string().unwrap(),
            refresh: auth::random_string().unwrap(),
            code: auth::random_string().unwrap(),
            challenge: None,
            files: BTreeMap::new(),
            journal: Vec::new(),
            uploads: BTreeMap::new(),
            next_id: 0,
            fail_create: false,
            conflicts: 0,
            interrupt_chunk: false,
            chunk_offsets: Vec::new(),
            probes: 0,
            changes_calls: 0,
            publish_during_list: false,
            reject_checkpoint: false,
            rejected_access: false,
            invalid_grant: false,
            refreshes: 0,
            revocations: 0,
            quota_responses: VecDeque::new(),
            unlimited: false,
        }));
        let worker = {
            let server = server.clone();
            let data = data.clone();
            let origin = origin.clone();
            thread::spawn(move || {
                while let Some(request) = server.recv().ok().filter(|r| r.url() != "/stop") {
                    serve(request, &origin, &mut data.lock().unwrap());
                }
            })
        };
        Self {
            server,
            origin,
            data,
            worker: Some(worker),
        }
    }

    fn auth(&self, vault: Option<std::path::PathBuf>) -> Arc<SignIn> {
        let url = |path| self.origin.join(path).unwrap();
        SignIn::with_config(
            Credentials::new("local-client".into(), auth::random_string().unwrap()).unwrap(),
            Endpoints {
                api: url("drive/v3/"),
                upload: url("upload/drive/v3/"),
                authorize: url("authorize"),
                token: url("token"),
                revoke: url("revoke"),
            },
            Http::new(Duration::from_millis(1)),
            vault,
        )
        .unwrap()
    }

    fn login(&self, sign_in: &Arc<SignIn>) {
        let (worker, authorization) = open_callback(sign_in);
        let fields = authorization.query_pairs().collect::<BTreeMap<_, _>>();
        assert!(fields["scope"] == "https://www.googleapis.com/auth/drive.file");
        assert!(fields["code_challenge_method"] == "S256");
        assert!(fields["access_type"] == "offline");
        let mut state = self.data.lock().unwrap();
        state.challenge = Some(fields["code_challenge"].to_string());
        let code = state.code.clone();
        drop(state);
        let response = callback(&fields["redirect_uri"], &fields["state"], &code);
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("You can close this window"));
        assert!(!response.contains(&code));
        worker.join().unwrap().unwrap();
        assert_eq!(
            sign_in.state(),
            SignInState::SignedIn {
                email: "dev@example.invalid".into()
            }
        );
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn header(request: &LocalRequest, wanted: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(wanted))
        .map(|h| h.value.as_str().to_string())
}

fn send(request: LocalRequest, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
    let mut response = LocalResponse::from_data(body).with_status_code(status);
    for &(name, value) in headers {
        response.add_header(Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap());
    }
    let _ = request.respond(response);
}

fn answer(request: LocalRequest, status: u16, json: Value) {
    send(
        request,
        status,
        &[("Content-Type", "application/json")],
        serde_json::to_vec(&json).unwrap(),
    );
}

fn serve(mut request: LocalRequest, origin: &Url, data: &mut Data) {
    let url = origin.join(request.url()).unwrap();
    let query = url.query_pairs().collect::<BTreeMap<_, _>>();
    let mut body = Vec::new();
    request.as_reader().read_to_end(&mut body).unwrap();
    match url.path() {
        "/token" => {
            let form = url::form_urlencoded::parse(&body).collect::<BTreeMap<_, _>>();
            if form["grant_type"] == "authorization_code" {
                assert!(form["code"] == data.code);
                let actual =
                    URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
                assert!(data.challenge.as_deref() == Some(actual.as_str()));
                assert!(form["redirect_uri"].starts_with("http://127.0.0.1:"));
                answer(
                    request,
                    200,
                    json!({"access_token": data.access, "refresh_token": data.refresh, "expires_in": 3600}),
                );
            } else {
                assert!(form["refresh_token"] == data.refresh);
                data.refreshes += 1;
                if data.invalid_grant {
                    answer(request, 400, json!({"error": "invalid_grant"}));
                } else {
                    data.access = auth::random_string().unwrap();
                    answer(
                        request,
                        200,
                        json!({"access_token": data.access, "expires_in": 3600}),
                    );
                }
            }
            return;
        }
        "/revoke" => {
            let form = url::form_urlencoded::parse(&body).collect::<BTreeMap<_, _>>();
            assert!(form["token"] == data.refresh);
            data.revocations += 1;
            send(request, 200, &[], vec![]);
            return;
        }
        _ => {}
    }
    if std::mem::take(&mut data.rejected_access)
        || header(&request, "Authorization").as_deref() != Some(&format!("Bearer {}", data.access))
    {
        answer(request, 401, json!({}));
        return;
    }

    match (request.method(), url.path()) {
        (&Method::Get, "/drive/v3/about") => {
            if query["fields"].starts_with("user") {
                answer(
                    request,
                    200,
                    json!({"user": {"emailAddress": "dev@example.invalid", "permissionId": "local-account"}}),
                );
            } else if let Some(reason) = data.quota_responses.pop_front() {
                let status = match reason {
                    "429" => 429,
                    "503" => 503,
                    _ => 403,
                };
                answer(
                    request,
                    status,
                    json!({"error": {"errors": [{"reason": reason}]}}),
                );
            } else {
                let quota = if data.unlimited {
                    json!({"usage":"20"})
                } else {
                    json!({"usage":"20", "limit":"1000"})
                };
                answer(request, 200, json!({"storageQuota": quota}));
            }
        }
        (&Method::Get, "/drive/v3/files/generateIds") => {
            data.next_id += 1;
            answer(
                request,
                200,
                json!({"ids": [format!("generated-{:05}", data.next_id)]}),
            );
        }
        (&Method::Get, "/drive/v3/files") => {
            let q = query["q"].as_ref();
            let offset = query
                .get("pageToken")
                .map_or(0, |v| v.parse::<usize>().unwrap());
            let mut files = data
                .files
                .values()
                .filter(|file| {
                    let props = &file.metadata["appProperties"];
                    let namespace = props["s"].as_str().unwrap();
                    let key = props["k"].as_str().unwrap();
                    q.contains(&prop("s", namespace))
                        && (!q.contains("key='k'") || q.contains(&prop("k", key)))
                        && (!q.contains("trashed = false") || file.metadata["trashed"] != true)
                })
                .skip(offset);
            let mut page = json!({"files": files.next().map(|entry| vec![entry.metadata.clone()]).unwrap_or_default()});
            if files.next().is_some() {
                page["nextPageToken"] = json!((offset + 1).to_string());
            }
            if std::mem::take(&mut data.publish_during_list) {
                data.add("between-requests", "state/raced", b"race");
            }
            answer(request, 200, page);
        }
        (&Method::Post, "/drive/v3/files") => {
            let meta = serde_json::from_slice(&body).unwrap();
            create(request, data, meta, Vec::new());
        }
        (&Method::Post, "/upload/drive/v3/files") if query["uploadType"] == "multipart" => {
            let content_type = header(&request, "Content-Type").unwrap();
            let boundary = content_type.split_once("boundary=").unwrap().1;
            let body = body
                .strip_prefix(
                    format!(
                        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .unwrap();
            let end = body.windows(2).position(|win| win == b"\r\n").unwrap();
            let metadata: Value = serde_json::from_slice(&body[..end]).unwrap();
            let body_start = body[end + 2..]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap()
                + end
                + 6;
            let content = body[body_start..]
                .strip_suffix(format!("\r\n--{boundary}--\r\n").as_bytes())
                .unwrap()
                .to_vec();
            create(request, data, metadata, content);
        }
        (&Method::Post, "/upload/drive/v3/files") => {
            assert!(query["uploadType"] == "resumable");
            let metadata: Value = serde_json::from_slice(&body).unwrap();
            let id = metadata["id"].as_str().unwrap().to_owned();
            if data.files.contains_key(&id) {
                data.conflicts += 1;
                answer(request, 409, json!({}));
            } else {
                data.uploads.insert(
                    id.clone(),
                    Entry {
                        metadata,
                        bytes: Vec::new(),
                    },
                );
                send(
                    request,
                    200,
                    &[(
                        "Location",
                        origin.join(&format!("session/{id}")).unwrap().as_str(),
                    )],
                    vec![],
                );
            }
        }
        (&Method::Put, path) if path.starts_with("/session/") => {
            let id = path.trim_start_matches("/session/");
            let entry = data.uploads.get_mut(id).unwrap();
            let range = header(&request, "Content-Range").unwrap();
            let (span, total) = range
                .strip_prefix("bytes ")
                .unwrap()
                .split_once('/')
                .unwrap();
            let total: usize = total.parse().unwrap();
            if span == "*" {
                data.probes += 1;
            } else {
                let start: u64 = span.split_once('-').unwrap().0.parse().unwrap();
                assert_eq!(start as usize, entry.bytes.len());
                assert!(body.len() <= CHUNK_BYTES);
                data.chunk_offsets.push(start);
                if std::mem::take(&mut data.interrupt_chunk) {
                    entry.bytes.extend_from_slice(&body[..1024 * 1024]);
                    send(request, 503, &[], vec![]);
                    return;
                }
                entry.bytes.extend_from_slice(&body);
            }
            if entry.bytes.len() == total {
                let entry = data.uploads.remove(id).unwrap();
                let entry = Entry::new(entry.metadata, entry.bytes);
                let meta = entry.metadata.clone();
                data.insert(entry);
                answer(request, 200, meta);
            } else if entry.bytes.is_empty() {
                send(request, 308, &[], vec![]);
            } else {
                send(
                    request,
                    308,
                    &[("Range", &format!("bytes=0-{}", entry.bytes.len() - 1))],
                    vec![],
                );
            }
        }
        (&Method::Get, "/drive/v3/changes/startPageToken") => {
            answer(
                request,
                200,
                json!({"startPageToken": data.journal.len().to_string()}),
            );
        }
        (&Method::Get, "/drive/v3/changes") => {
            data.changes_calls += 1;
            if std::mem::take(&mut data.reject_checkpoint) {
                answer(request, 410, json!({}));
                return;
            }
            let start: usize = query["pageToken"].parse().unwrap();
            let end = (start + 1).min(data.journal.len());
            let mut page = json!({"changes": data.journal[start..end]});
            if end == data.journal.len() {
                page["newStartPageToken"] = json!(end.to_string());
            } else {
                page["nextPageToken"] = json!(end.to_string());
            }
            answer(request, 200, page);
        }
        (method, path) if path.starts_with("/drive/v3/files/") => {
            let id = path.trim_start_matches("/drive/v3/files/");
            if let Some(entry) = data.files.get(id) {
                match method {
                    Method::Delete => {
                        data.remove(id);
                        send(request, 204, &[], vec![]);
                    }
                    Method::Get if query.get("alt").is_some_and(|value| value == "media") => {
                        if let Some(range) = header(&request, "Range") {
                            let pos: usize = range
                                .strip_prefix("bytes=")
                                .unwrap()
                                .trim_end_matches('-')
                                .parse()
                                .unwrap();
                            let len = entry.bytes.len();
                            send(
                                request,
                                206,
                                &[("Content-Range", &format!("bytes {pos}-{}/{len}", len - 1))],
                                entry.bytes[pos..].to_vec(),
                            );
                        } else {
                            send(request, 200, &[], entry.bytes.clone());
                        }
                    }
                    Method::Get => answer(request, 200, entry.metadata.clone()),
                    _ => unreachable!(),
                }
            } else {
                answer(request, 404, json!({}));
            }
        }
        _ => answer(request, 400, json!({})),
    }
}

fn create(request: LocalRequest, data: &mut Data, metadata: Value, bytes: Vec<u8>) {
    let id = metadata["id"].as_str().unwrap();
    if data.files.contains_key(id) {
        data.conflicts += 1;
        answer(request, 409, json!({}));
        return;
    }
    let object = metadata["appProperties"]["k"]
        .as_str()
        .is_some_and(valid_key);
    let entry = Entry::new(metadata, bytes);
    let meta = entry.metadata.clone();
    data.insert(entry);
    if object && std::mem::take(&mut data.fail_create) {
        send(request, 503, &[], vec![]);
    } else {
        answer(request, 200, meta);
    }
}

fn open_callback(sign_in: &Arc<SignIn>) -> (thread::JoinHandle<io::Result<()>>, Url) {
    let (sent, received) = mpsc::channel();
    let worker = sign_in
        .start_with(Duration::from_secs(5), move |url| {
            sent.send(Url::parse(url).unwrap()).unwrap();
            Ok(())
        })
        .unwrap();
    let url = received.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(sign_in.state(), SignInState::WaitingForBrowser);
    (worker, url)
}

fn callback(redirect: &str, state: &str, code: &str) -> String {
    let mut url = Url::parse(redirect).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    url.query_pairs_mut()
        .extend_pairs([("state", state), ("code", code)]);
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "GET /?{} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        url.query().unwrap()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

fn put(drive: &Drive, key: &str, bytes: &[u8]) -> Object {
    drive
        .put(
            key,
            Upload {
                bytes: bytes.len() as u64,
                reader: &mut Cursor::new(bytes),
            },
        )
        .unwrap()
}

fn checkpoint(drive: &Drive, previous: Option<&str>) -> (String, bool, Vec<Change>) {
    let change = drive.changed(previous).unwrap();
    (
        change.token,
        change.full,
        change.entries.collect::<io::Result<_>>().unwrap(),
    )
}

#[test]
fn uploads_recover_conflicts_and_chunk_interruptions_with_ranges() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();
    server.data.lock().unwrap().fail_create = true;
    let key = "item/escaped'\\key";
    assert_eq!(put(&drive, key, b"small payload").bytes, 13);
    assert_eq!(server.data.lock().unwrap().conflicts, 1);
    let mut small = String::new();
    drive
        .get(key, 6)
        .unwrap()
        .read_to_string(&mut small)
        .unwrap();
    assert_eq!(small, "payload");
    assert_eq!(put(&drive, "empty", b"").bytes, 0);

    let mut reader = tempfile::tempfile().unwrap();
    let size = 20 * 1024 * 1024;
    io::copy(&mut io::repeat(0x42).take(size), &mut reader).unwrap();
    server.data.lock().unwrap().interrupt_chunk = true;
    let large = drive
        .put(
            "large",
            Upload {
                bytes: size,
                reader: &mut reader,
            },
        )
        .unwrap();
    let state = server.data.lock().unwrap();
    assert_eq!(state.files.len(), 5);
    assert_eq!(state.probes, 1);
    assert_eq!(state.chunk_offsets, vec![0, 1 << 20, 9 << 20, 17 << 20]);
    assert_eq!(
        state
            .files
            .values()
            .filter(|f| f.metadata["name"] == "Slipstream")
            .count(),
        1
    );
    assert_eq!(
        state
            .files
            .values()
            .filter(|f| f.metadata["name"] == "Read me.txt")
            .count(),
        1
    );
    drop(state);
    assert_eq!(large.bytes, size);
    assert_eq!(
        io::copy(&mut drive.get("large", 1 << 20).unwrap(), &mut io::sink()).unwrap(),
        19 << 20
    );
    assert_eq!(
        drive
            .put(
                &"é".repeat(62),
                Upload {
                    bytes: 0,
                    reader: &mut Cursor::new(b"")
                }
            )
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn change_index_handles_catch_up_pagination_removals_and_restart() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), open()).unwrap();
    {
        let mut mock = server.data.lock().unwrap();
        mock.add("a", "state/first", b"a");
        mock.add("b", "state/second", b"b");
        mock.publish_during_list = true;
    }
    let (tip, full, entries) = checkpoint(&drive, None);
    assert!(full);
    assert_eq!(entries.len(), 3);
    let calls = server.data.lock().unwrap().changes_calls;
    assert!(checkpoint(&drive, Some(&tip)).2.is_empty());
    assert_eq!(calls, server.data.lock().unwrap().changes_calls);
    drop(drive);
    let drive = Drive::new(auth, open()).unwrap();
    {
        let mut mock = server.data.lock().unwrap();
        mock.remove("a");
        mock.trash("b");
        mock.add("c", "state/third", b"c");
    }
    let (next, full, entries) = checkpoint(&drive, Some(&tip));
    assert!(!full);
    assert!(
        matches!(&entries[..], [Change::Delete(a), Change::Delete(b), Change::Put(c)]
        if a == "state/first" && b == "state/second" && c.key == "state/third")
    );
    // The engine can crash before advancing its own checkpoint.
    assert!(checkpoint(&drive, Some(&tip)).1);
    {
        let mut mock = server.data.lock().unwrap();
        mock.add("d", "state/fourth", b"d");
        mock.reject_checkpoint = true;
    }
    let (_, full, entries) = checkpoint(&drive, Some(&next));
    assert!(full);
    assert_eq!(entries.len(), 3);
}

#[test]
fn duplicate_selection_and_cleanup_are_conservative() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let drive = Drive::new(
        auth,
        Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap()),
    )
    .unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.add("a", "duplicate", b"first");
        data.add("b", "duplicate", b"first");
        data.add("c", "duplicate", b"later");
    }
    let first = drive
        .list("dup")
        .unwrap()
        .collect::<io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(first.len(), 1);
    put(&drive, "duplicate", b"first");
    assert!(!server.data.lock().unwrap().files.contains_key("b"));
    {
        let mut data = server.data.lock().unwrap();
        assert!(data.files.contains_key("c"));
        let changed = data.files.get_mut("a").unwrap();
        changed.metadata["name"] = json!("renamed");
        changed.metadata["parents"] = json!(["moved"]);
    }
    let mut bytes = Vec::new();
    drive
        .get("duplicate", 0)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"first");
    let (tip, _, _) = checkpoint(&drive, None);
    server.data.lock().unwrap().remove("a");
    let (_, full, entries) = checkpoint(&drive, Some(&tip));
    assert!(!full);
    assert!(matches!(&entries[..], [Change::Put(object)] if object.key == "duplicate"));
    drive.delete("duplicate").unwrap();
    assert!(!server.data.lock().unwrap().files.contains_key("c"));
}

#[test]
fn refresh_rate_limits_quota_and_sign_out() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.rejected_access = true;
        data.quota_responses
            .extend(["rateLimitExceeded", "429", "503"]);
    }
    assert_eq!(drive.usage().unwrap().available, Some(980));
    assert_eq!(server.data.lock().unwrap().refreshes, 1);
    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .push_back("storageQuotaExceeded");
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    server.data.lock().unwrap().unlimited = true;
    assert_eq!(drive.usage().unwrap().available, None);

    auth.sign_out().unwrap();
    assert_eq!(auth.state(), SignInState::SignedOut);
    assert_eq!(server.data.lock().unwrap().revocations, 0);
    server.login(&auth);
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    auth.revoke_access(&Shutdown::default()).unwrap();
    assert_eq!(auth.state(), SignInState::SignedOut);
    assert_eq!(server.data.lock().unwrap().revocations, 1);
    server.login(&auth);
    let drive = Drive::new(auth.clone(), shelf).unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.rejected_access = true;
        data.invalid_grant = true;
    }
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(auth.state(), SignInState::NeedsSignInAgain);
    assert!(drive.usage().is_err());
    assert_eq!(server.data.lock().unwrap().refreshes, 2);
}

#[test]
fn loopback_rejects_wrong_state_and_can_cancel_or_timeout() {
    let server = Mock::new();
    let sign_in = server.auth(None);
    let (worker, url) = open_callback(&sign_in);
    let fields = url.query_pairs().collect::<BTreeMap<_, _>>();
    let reply = callback(&fields["redirect_uri"], "wrong-state", "unused");
    assert!(reply.starts_with("HTTP/1.1 400"));
    assert_eq!(
        worker.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let redirect = Url::parse(&fields["redirect_uri"]).unwrap();
    assert!(TcpStream::connect_timeout(
        &redirect.socket_addrs(|| None).unwrap()[0],
        Duration::from_millis(200)
    )
    .is_err());

    let (worker, _) = open_callback(&sign_in);
    sign_in.cancel_sign_in();
    assert_eq!(
        worker.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    let worker = sign_in
        .start_with(Duration::from_millis(30), |_| Ok(()))
        .unwrap();
    assert_eq!(
        worker.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(sign_in.state(), SignInState::SignedOut);
}

#[test]
fn backoff_stops_promptly() {
    let stop = Shutdown::default();
    let worker_stop = stop.clone();
    let (sent, recv) = mpsc::channel();
    let worker = thread::spawn(move || {
        let http = Http::default();
        http.retry(&worker_stop, || {
            sent.send(()).unwrap();
            Err(Error::Status(429, http::Reason::Other, None))
        })
        .err()
    });
    recv.recv().unwrap();
    let now = Instant::now();
    stop.stop();
    assert!(
        matches!(worker.join().unwrap(), Some(Error::Io(error)) if error.kind() == io::ErrorKind::Interrupted)
    );
    assert!(now.elapsed() < Duration::from_millis(700));
}

#[cfg(windows)]
#[test]
fn windows_credentials_are_sealed_and_reload_without_an_access_token() {
    let server = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credential");
    let auth = server.auth(Some(path.clone()));
    server.login(&auth);
    let data = std::fs::read(&path).unwrap();
    let saved = cloudwind_platform::unseal_secret(&data).unwrap();
    let state = server.data.lock().unwrap();
    assert!(!data
        .windows(state.refresh.len())
        .any(|bytes| bytes == state.refresh.as_bytes()));
    assert!(!saved
        .windows(state.access.len())
        .any(|bytes| bytes == state.access.as_bytes()));
    drop(state);
    drop(auth);
    let auth = server.auth(Some(path.clone()));
    assert!(matches!(auth.state(), SignInState::SignedIn { .. }));
    let drive = Drive::new(
        auth.clone(),
        Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap()),
    )
    .unwrap();
    drive.usage().unwrap();
    assert_eq!(server.data.lock().unwrap().refreshes, 1);
    auth.sign_out().unwrap();
    assert!(!path.exists());
}
