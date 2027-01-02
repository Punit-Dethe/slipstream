use std::{
    net::TcpStream,
    sync::{mpsc, Barrier, Condvar},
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
    granted_scope: Option<String>,
    challenge: Option<String>,
    files: BTreeMap<String, Entry>,
    list_lags: bool,
    journal: Vec<Value>,
    uploads: BTreeMap<String, Entry>,
    next_id: usize,
    fail_create: bool,
    bad_next_checksum: bool,
    fail_delete: bool,
    stop_on_fail_create: Option<Shutdown>,
    conflicts: usize,
    interrupt_chunk: bool,
    interrupt_final_chunk: bool,
    expire_next_session_probe: bool,
    stop_after_chunks: Option<(usize, Shutdown)>,
    chunk_offsets: Vec<u64>,
    probes: usize,
    changes_calls: usize,
    change_page: usize,
    fail_changes_at_offset: Option<usize>,
    publish_during_list: bool,
    reject_checkpoint: bool,
    rejected_access: bool,
    always_reject_access: bool,
    invalid_grant: bool,
    refreshes: usize,
    revocations: usize,
    quota_responses: VecDeque<&'static str>,
    retry_after_responses: VecDeque<(u16, &'static str, Option<Shutdown>)>,
    unlimited: bool,
    extra_error_secret: Option<String>,
    requests: usize,
    generate_id_calls: usize,
    enforce_parents: bool,
    stall_session_chunk: Option<(mpsc::Sender<()>, Arc<(Mutex<bool>, Condvar)>)>,
    slow_download: Option<(usize, Duration)>,
    stall_download: bool,
    stall_multipart_response: Option<Duration>,
    blob_gate: Option<(mpsc::Sender<()>, Arc<(Mutex<bool>, Condvar)>)>,
    delay_about: Option<Duration>,
    get_barrier: Option<Arc<Barrier>>,
    permission_id: Option<&'static str>,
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
            permission_id: None,
            access: auth::random_string().unwrap(),
            refresh: auth::random_string().unwrap(),
            code: auth::random_string().unwrap(),
            granted_scope: Some("https://www.googleapis.com/auth/drive.file".into()),
            challenge: None,
            files: BTreeMap::new(),
            list_lags: false,
            journal: Vec::new(),
            uploads: BTreeMap::new(),
            next_id: 0,
            fail_create: false,
            bad_next_checksum: false,
            fail_delete: false,
            stop_on_fail_create: None,
            conflicts: 0,
            interrupt_chunk: false,
            interrupt_final_chunk: false,
            expire_next_session_probe: false,
            stop_after_chunks: None,
            chunk_offsets: Vec::new(),
            probes: 0,
            changes_calls: 0,
            change_page: 1,
            fail_changes_at_offset: None,
            publish_during_list: false,
            reject_checkpoint: false,
            rejected_access: false,
            always_reject_access: false,
            invalid_grant: false,
            refreshes: 0,
            revocations: 0,
            quota_responses: VecDeque::new(),
            retry_after_responses: VecDeque::new(),
            unlimited: false,
            extra_error_secret: None,
            requests: 0,
            generate_id_calls: 0,
            enforce_parents: false,
            stall_session_chunk: None,
            slow_download: None,
            stall_download: false,
            stall_multipart_response: None,
            blob_gate: None,
            delay_about: None,
            get_barrier: None,
        }));
        let worker = {
            let server = server.clone();
            let data = data.clone();
            let origin = origin.clone();
            thread::spawn(move || {
                while let Some(request) = server.recv().ok().filter(|r| r.url() != "/stop") {
                    let origin = origin.clone();
                    let data = data.clone();
                    thread::spawn(move || serve(request, &origin, &data));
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
        self.auth_with_http(Http::new(Duration::from_millis(1)), vault)
    }

    fn auth_with_http(&self, http: Http, vault: Option<std::path::PathBuf>) -> Arc<SignIn> {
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
            http,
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
        assert!(response.contains("You can close this tab") && !response.contains("{title}"));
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

fn serve(mut request: LocalRequest, origin: &Url, data_lock: &Mutex<Data>) {
    let url = origin.join(request.url()).unwrap();
    let query = url.query_pairs().collect::<BTreeMap<_, _>>();
    let mut body = Vec::new();
    let incomplete = request.as_reader().read_to_end(&mut body).is_err()
        || header(&request, "Content-Length")
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|expected| body.len() != expected);
    if incomplete && !url.path().starts_with("/session/") {
        return;
    }
    let mut data = data_lock.lock().unwrap();
    match url.path() {
        "/token" => {
            let form = url::form_urlencoded::parse(&body).collect::<BTreeMap<_, _>>();
            if form["grant_type"] == "authorization_code" {
                assert!(form["code"] == data.code);
                let actual =
                    URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
                assert!(data.challenge.as_deref() == Some(actual.as_str()));
                assert!(form["redirect_uri"].starts_with("http://127.0.0.1:"));
                let mut payload = json!({
                    "access_token": data.access,
                    "refresh_token": data.refresh,
                    "expires_in": 3600
                });
                if let Some(scope) = &data.granted_scope {
                    payload["scope"] = json!(scope);
                }
                answer(request, 200, payload);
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
    if data.always_reject_access
        || std::mem::take(&mut data.rejected_access)
        || header(&request, "Authorization").as_deref() != Some(&format!("Bearer {}", data.access))
    {
        let body = if let Some(secret) = &data.extra_error_secret {
            json!({"error": "invalid_token", "detail": secret})
        } else {
            json!({})
        };
        answer(request, 401, body);
        return;
    }

    data.requests += 1;

    match (request.method(), url.path()) {
        (&Method::Get, "/drive/v3/about") => {
            if query["fields"].starts_with("user") {
                answer(
                    request,
                    200,
                    json!({"user": {"emailAddress": "dev@example.invalid", "permissionId": data.permission_id.unwrap_or("local-account")}}),
                );
            } else if let Some(delay) = data.delay_about {
                drop(data);
                thread::sleep(delay);
                answer(
                    request,
                    200,
                    json!({"storageQuota": {"usage": "20", "limit": "1000"}}),
                );
            } else if let Some((status, retry_after, stop)) = data.retry_after_responses.pop_front()
            {
                if let Some(stop) = stop {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(50));
                        stop.stop();
                    });
                }
                send(request, status, &[("Retry-After", retry_after)], vec![]);
            } else if let Some(reason) = data.quota_responses.pop_front() {
                let status = match reason {
                    "429" => 429,
                    "503" => 503,
                    _ => 403,
                };
                let mut payload = json!({"error": {"errors": [{"reason": reason}]}});
                if let Some(secret) = &data.extra_error_secret {
                    payload["error"]["message"] = json!(secret);
                }
                answer(request, status, payload);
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
            data.generate_id_calls += 1;
            let count: usize = query.get("count").map_or(1, |value| value.parse().unwrap());
            let mut ids = Vec::with_capacity(count);
            for _ in 0..count {
                data.next_id += 1;
                ids.push(format!("generated-{:05}", data.next_id));
            }
            answer(request, 200, json!({"ids": ids}));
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
                    !data.list_lags
                        && q.contains(&prop("s", namespace))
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
            create(request, &mut data, meta, Vec::new());
        }
        (&Method::Post, "/upload/drive/v3/files") if query["uploadType"] == "multipart" => {
            if let Some(delay) = data.stall_multipart_response {
                drop(data);
                thread::sleep(delay);
                send(request, 503, &[], vec![]);
                return;
            }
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
            if metadata["appProperties"]["k"]
                .as_str()
                .is_some_and(|key| key.starts_with(crate::cloud::wire::BLOB))
            {
                if let Some((entered, gate)) = data.blob_gate.clone() {
                    drop(data);
                    let _ = entered.send(());
                    let _guard = gate
                        .1
                        .wait_while(gate.0.lock().unwrap(), |open| !*open)
                        .unwrap();
                    data = data_lock.lock().unwrap();
                }
            }
            create(request, &mut data, metadata, content);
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
            let range = header(&request, "Content-Range").unwrap();
            let (span, total) = range
                .strip_prefix("bytes ")
                .unwrap()
                .split_once('/')
                .unwrap();
            let total: usize = total.parse().unwrap();
            if span != "*" {
                if let Some((entered, gate)) = data.stall_session_chunk.take() {
                    drop(data);
                    let _ = entered.send(());
                    let (lock, cvar) = &*gate;
                    let _guard = cvar
                        .wait_while(lock.lock().unwrap(), |released| !*released)
                        .unwrap();
                    data = data_lock.lock().unwrap();
                }
            }
            if span == "*" {
                data.probes += 1;
                if std::mem::take(&mut data.expire_next_session_probe) {
                    data.uploads.remove(id);
                    send(request, 410, &[], vec![]);
                    return;
                }
            }
            let data = &mut *data;
            let Some(entry) = data.uploads.get_mut(id) else {
                send(request, 410, &[], vec![]);
                return;
            };
            if span != "*" {
                let start: u64 = span.split_once('-').unwrap().0.parse().unwrap();
                assert_eq!(start as usize, entry.bytes.len());
                data.chunk_offsets.push(start);
                if std::mem::take(&mut data.interrupt_chunk) || data.stop_after_chunks.is_some() {
                    entry.bytes.extend_from_slice(&body[..1024 * 1024]);
                    if let Some((_, stop)) = data.stop_after_chunks.take() {
                        stop.stop();
                    }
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
                if std::mem::take(&mut data.interrupt_final_chunk) {
                    send(request, 503, &[], vec![]);
                } else {
                    answer(request, 200, meta);
                }
            } else if entry.bytes.is_empty() {
                send(request, 308, &[], vec![]);
            } else {
                let ack = entry.bytes.len() - 1;
                if let Some((limit, _)) = &data.stop_after_chunks {
                    if data.chunk_offsets.len() >= *limit {
                        let (_, stop) = data.stop_after_chunks.take().unwrap();
                        stop.stop();
                    }
                }
                send(
                    request,
                    308,
                    &[("Range", &format!("bytes=0-{ack}"))],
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
            if data.fail_changes_at_offset == Some(start) {
                send(request, 500, &[], vec![]);
                return;
            }
            let end = (start + data.change_page).min(data.journal.len());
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
                        if std::mem::take(&mut data.fail_delete) {
                            answer(request, 400, json!({}));
                            return;
                        }
                        data.remove(id);
                        send(request, 204, &[], vec![]);
                    }
                    Method::Get if query.get("alt").is_some_and(|value| value == "media") => {
                        let slow = data.slow_download;
                        let stall = data.stall_download;
                        let barrier = data.get_barrier.clone();
                        let range = header(&request, "Range");
                        let bytes = entry.bytes.clone();
                        drop(data);
                        if let Some(barrier) = barrier {
                            barrier.wait();
                        }
                        if let Some(range) = range {
                            let pos: usize = range
                                .strip_prefix("bytes=")
                                .unwrap()
                                .trim_end_matches('-')
                                .parse()
                                .unwrap();
                            let len = bytes.len();
                            send(
                                request,
                                206,
                                &[("Content-Range", &format!("bytes {pos}-{}/{len}", len - 1))],
                                bytes[pos..].to_vec(),
                            );
                        } else if stall {
                            let len = bytes.len();
                            let reader = DripReader {
                                bytes,
                                pos: 0,
                                chunk: 128 * 1024,
                                delay: Duration::from_secs(3),
                            };
                            let response =
                                LocalResponse::new(200.into(), vec![], reader, Some(len), None);
                            let _ = request.respond(response);
                        } else if let Some((chunk, delay)) = slow {
                            let len = bytes.len();
                            let reader = DripReader {
                                bytes,
                                pos: 0,
                                chunk,
                                delay,
                            };
                            let response =
                                LocalResponse::new(200.into(), vec![], reader, Some(len), None);
                            let _ = request.respond(response);
                        } else {
                            send(request, 200, &[], bytes);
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
    if data.enforce_parents {
        if let Some(parent) = metadata["parents"]
            .as_array()
            .and_then(|parents| parents.first())
            .and_then(Value::as_str)
        {
            if data
                .files
                .get(parent)
                .is_none_or(|folder| folder.metadata["trashed"] == true)
            {
                answer(request, 404, json!({}));
                return;
            }
        }
    }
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
    let mut meta = entry.metadata.clone();
    data.insert(entry);
    if object && std::mem::take(&mut data.bad_next_checksum) {
        meta["sha256Checksum"] = json!("0".repeat(64));
    }
    if object && std::mem::take(&mut data.fail_create) {
        if let Some(stop) = data.stop_on_fail_create.take() {
            stop.stop();
        }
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

#[test]
fn cancelling_account_selection_restores_the_previous_desktop_sign_in() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let old = auth.account_scope().unwrap();
    let (sent, received) = mpsc::channel();
    let worker = auth
        .start_switch_with(move |url| {
            sent.send(Url::parse(url).unwrap()).unwrap();
            Ok(())
        })
        .unwrap();
    let url = received.recv_timeout(Duration::from_secs(2)).unwrap();
    let fields = url.query_pairs().collect::<BTreeMap<_, _>>();
    {
        let mut data = server.data.lock().unwrap();
        data.challenge = Some(fields["code_challenge"].to_string());
        data.permission_id = Some("second-account");
    }
    let code = server.data.lock().unwrap().code.clone();
    let _ = callback(&fields["redirect_uri"], &fields["state"], &code);
    worker.join().unwrap().unwrap();
    assert_ne!(auth.account_scope().unwrap(), old);
    auth.cancel_switch().unwrap();
    assert_eq!(auth.account_scope().unwrap(), old);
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
    assert_eq!(state.chunk_offsets, vec![0, 1 << 20]);
    assert_eq!(
        state
            .files
            .values()
            .filter(|f| f.metadata["name"] == "Perch")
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
                &"ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬ÃƒÂ¢Ã¢â‚¬Å¾Ã‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€šÃ‚Â ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¾Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¾ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬ÃƒÂ¢Ã¢â‚¬Å¾Ã‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã‚Â¦ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Â¦Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â©".repeat(62),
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
fn delete_backup_removes_uploads_missing_from_the_list() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, store).unwrap();
    for key in ["slipstream/v1/state/fresh", "unrelated"] {
        drive
            .put(
                key,
                Upload {
                    bytes: 1,
                    reader: &mut Cursor::new(b"x"),
                },
            )
            .unwrap();
    }
    server.data.lock().unwrap().list_lags = true;
    drive.delete_backup().unwrap();
    assert!(drive.index.uploads().unwrap().is_empty());
    let mock = server.data.lock().unwrap();
    let left = mock
        .files
        .values()
        .map(|file| file.metadata["appProperties"]["k"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(left, BTreeSet::from([FOLDER_KEY, "unrelated"]));
}

#[test]
fn delete_backup_removes_only_owned_namespace_objects_including_trash() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, store).unwrap();
    {
        let mut mock = server.data.lock().unwrap();
        mock.add("backup", "slipstream/v1/state/backup", b"x");
        mock.add("trashed", "slipstream/v1/blob/trash", b"x");
        mock.trash("trashed");
        mock.add("other-key", "unrelated", b"x");
        mock.add("other-owner", "slipstream/v1/blob/shared", b"x");
        mock.files.get_mut("other-owner").unwrap().metadata["ownedByMe"] = json!(false);
        mock.add("other-namespace", "slipstream/v1/blob/other", b"x");
        mock.files.get_mut("other-namespace").unwrap().metadata["appProperties"]["s"] =
            json!("separate-namespace");
        mock.add("folder", FOLDER_KEY, b"");
        mock.files.get_mut("folder").unwrap().metadata["mimeType"] = json!(FOLDER);
        mock.add("readme", README_KEY, b"");
    }
    drive.delete_backup().unwrap();
    drive.delete_backup().unwrap();
    let mock = server.data.lock().unwrap();
    assert_eq!(
        mock.files.keys().map(String::as_str).collect::<Vec<_>>(),
        ["folder", "other-key", "other-namespace", "other-owner"]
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
        io::ErrorKind::NotConnected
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
        io::ErrorKind::NotConnected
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
        http.retry::<()>(&worker_stop, || {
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

#[test]
fn small_upload_restart_and_resumable_session_expiry_avoid_duplicates() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());

    // 1. Small upload committed on server, response lost, Drive stopped before retry.
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.fail_create = true;
        data.stop_on_fail_create = Some(drive.shutdown_handle());
    }
    let err = drive
        .put(
            "state/lost",
            Upload {
                bytes: 5,
                reader: &mut Cursor::new(b"hello"),
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    let ids_before = server.data.lock().unwrap().next_id;
    drop(drive);

    // After restart, the reserved ID is reused, hits 409, and resolves without a duplicate.
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();
    assert_eq!(put(&drive, "state/lost", b"hello").bytes, 5);
    {
        let data = server.data.lock().unwrap();
        assert_eq!(data.next_id, ids_before);
        assert_eq!(data.conflicts, 1);
        assert_eq!(
            data.files
                .values()
                .filter(|f| f.metadata["appProperties"]["k"] == "state/lost")
                .count(),
            1
        );
    }

    // 2. Resumable upload whose final chunk commits on server, response is lost (503),
    // and probing finds the session gone (410) -> restarts POST with same ID -> 409 -> resolves.
    let size = 10 * 1024 * 1024;
    let mut reader = tempfile::tempfile().unwrap();
    io::copy(&mut io::repeat(0x55).take(size), &mut reader).unwrap();
    server.data.lock().unwrap().interrupt_final_chunk = true;
    let obj = drive
        .put(
            "blob/final-lost",
            Upload {
                bytes: size,
                reader: &mut reader,
            },
        )
        .unwrap();
    assert_eq!(obj.bytes, size);
    {
        let data = server.data.lock().unwrap();
        assert_eq!(data.conflicts, 2);
        assert_eq!(
            data.files
                .values()
                .filter(|f| f.metadata["appProperties"]["k"] == "blob/final-lost")
                .count(),
            1
        );
    }

    // 3. Resumable upload whose session expires mid-upload (410) restarts with the same ID.
    let mut reader = tempfile::tempfile().unwrap();
    io::copy(&mut io::repeat(0x66).take(size), &mut reader).unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.interrupt_chunk = true;
        data.expire_next_session_probe = true;
    }
    let obj = drive
        .put(
            "blob/expired-session",
            Upload {
                bytes: size,
                reader: &mut reader,
            },
        )
        .unwrap();
    assert_eq!(obj.bytes, size);
    assert_eq!(
        server
            .data
            .lock()
            .unwrap()
            .files
            .values()
            .filter(|f| f.metadata["appProperties"]["k"] == "blob/expired-session")
            .count(),
        1
    );

    // 4. An edited Read me.txt does not block future puts after a restart.
    {
        let mut data = server.data.lock().unwrap();
        let readme = data
            .files
            .values_mut()
            .find(|f| f.metadata["appProperties"]["k"] == README_KEY)
            .unwrap();
        readme.bytes = b"edited by user".to_vec();
        readme.metadata["size"] = json!(readme.bytes.len().to_string());
    }
    drop(drive);
    let drive = Drive::new(auth, shelf).unwrap();
    assert_eq!(put(&drive, "state/after-readme-edit", b"ok").bytes, 2);
}

#[test]
fn change_checkpoint_advances_only_after_handover_and_full_paging() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();
    server.data.lock().unwrap().add("a", "state/a", b"a");
    let (tip, full, _) = checkpoint(&drive, None);
    assert!(full);

    {
        let mut data = server.data.lock().unwrap();
        data.add("b", "state/b", b"b");
        data.add("c", "state/c", b"c");
        data.remove("a");
    }

    // Dropping Changes before reading all entries must NOT advance the stored checkpoint.
    {
        let mut changes = drive.changed(Some(&tip)).unwrap();
        assert!(!changes.full);
        assert!(changes.entries.next().is_some());
    }
    assert_eq!(
        drive.index.checkpoint().unwrap().as_deref(),
        Some(tip.as_str())
    );

    // Mid-pagination error on page 2 must NOT advance the stored checkpoint either.
    let fail_offset = tip.parse::<usize>().unwrap() + 1;
    server.data.lock().unwrap().fail_changes_at_offset = Some(fail_offset);
    assert!(drive.changed(Some(&tip)).is_err());
    assert_eq!(
        drive.index.checkpoint().unwrap().as_deref(),
        Some(tip.as_str())
    );

    // Once the fault clears and all entries are consumed, it succeeds incrementally and advances.
    server.data.lock().unwrap().fail_changes_at_offset = None;
    let (next, full, entries) = checkpoint(&drive, Some(&tip));
    assert!(!full);
    assert_eq!(entries.len(), 3);
    assert_eq!(
        drive.index.checkpoint().unwrap().as_deref(),
        Some(next.as_str())
    );
}

#[test]
fn persistent_401_refreshes_once_and_revocation_deletes_nothing() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf).unwrap();
    put(&drive, "state/keep", b"precious");
    let (tip, _, _) = checkpoint(&drive, None);
    let files_before = server.data.lock().unwrap().files.len();

    // Persistent 401 refreshes the token only once, not in a loop.
    server.data.lock().unwrap().always_reject_access = true;
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(server.data.lock().unwrap().refreshes, 1);

    // Revoked refresh token (invalid_grant) moves to NeedsSignInAgain and deletes nothing.
    {
        let mut data = server.data.lock().unwrap();
        data.always_reject_access = false;
        data.rejected_access = true;
        data.invalid_grant = true;
    }
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(auth.state(), SignInState::NeedsSignInAgain);
    assert_eq!(server.data.lock().unwrap().files.len(), files_before);
    assert_eq!(
        drive.index.checkpoint().unwrap().as_deref(),
        Some(tip.as_str())
    );
    assert!(!drive.index.ids("state/keep", "").unwrap().is_empty());
    assert_eq!(
        drive.delete("state/keep").unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(server.data.lock().unwrap().files.len(), files_before);
}

#[test]
fn retry_after_header_and_offline_kind_and_shutdown() {
    assert_eq!(http::parse_retry_after("0"), Some(Duration::ZERO));
    assert_eq!(http::parse_retry_after(" 3 "), Some(Duration::from_secs(3)));
    assert_eq!(
        http::parse_retry_after("999999"),
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        http::parse_retry_after("Sun, 20 Dec 2020 00:00:00 GMT"),
        Some(Duration::ZERO)
    );
    let future = time::OffsetDateTime::now_utc() + time::Duration::seconds(10);
    let weekday = &future.weekday().to_string()[..3];
    let month = &future.month().to_string()[..3];
    let formatted = format!(
        "{weekday}, {:02} {month} {:04} {:02}:{:02}:{:02} GMT",
        future.day(),
        future.year(),
        future.hour(),
        future.minute(),
        future.second()
    );
    let parsed = http::parse_retry_after(&formatted).unwrap();
    assert!(parsed >= Duration::from_secs(5) && parsed <= Duration::from_secs(11));
    assert_eq!(http::parse_retry_after("not-a-date"), None);

    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();

    // Retry-After: 1 on 429 is respected even when base backoff is 1 ms.
    server
        .data
        .lock()
        .unwrap()
        .retry_after_responses
        .push_back((429, "1", None));
    let started = Instant::now();
    assert_eq!(drive.usage().unwrap().available, Some(980));
    assert!(started.elapsed() >= Duration::from_millis(900));

    // Long Retry-After wait stops promptly on shutdown.
    server
        .data
        .lock()
        .unwrap()
        .retry_after_responses
        .push_back((503, "60", Some(drive.shutdown_handle())));
    let started = Instant::now();
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert!(started.elapsed() < Duration::from_millis(700));

    // Being offline reports its own distinct ErrorKind (NetworkUnreachable).
    let drive = Drive::new(auth, shelf).unwrap();
    drop(server);
    let offline = drive.usage().unwrap_err().kind();
    assert_eq!(offline, io::ErrorKind::NetworkUnreachable);
    assert_ne!(offline, io::ErrorKind::StorageFull);
    assert_ne!(offline, io::ErrorKind::PermissionDenied);
    assert_ne!(offline, io::ErrorKind::WouldBlock);
    assert_ne!(offline, io::ErrorKind::Interrupted);
    assert_ne!(offline, io::ErrorKind::ConnectionAborted);
}

#[test]
fn loopback_ignores_favicon_and_preconnect_and_reports_decline() {
    let server = Mock::new();
    let sign_in = server.auth(None);
    let (worker, url) = open_callback(&sign_in);
    let fields = url.query_pairs().collect::<BTreeMap<_, _>>();
    let redirect = Url::parse(&fields["redirect_uri"]).unwrap();
    let port = redirect.port().unwrap();

    // Speculative empty TCP preconnect from a browser should be ignored.
    drop(TcpStream::connect(("127.0.0.1", port)).unwrap());

    // Browser /favicon.ico probe gets 404 and does not abort sign-in.
    let mut fav = TcpStream::connect(("127.0.0.1", port)).unwrap();
    fav.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write!(
        fav,
        "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut fav_reply = String::new();
    fav.read_to_string(&mut fav_reply).unwrap();
    assert!(fav_reply.starts_with("HTTP/1.1 404"));

    // Declined consent with valid state returns PermissionDenied and SignedOut.
    let mut declined = TcpStream::connect(("127.0.0.1", port)).unwrap();
    declined
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let q = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("state", &fields["state"])
        .append_pair("error", "access_denied")
        .finish();
    write!(
        declined,
        "GET /?{q} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    declined.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 400"));
    assert_eq!(
        worker.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(sign_in.state(), SignInState::SignedOut);
}

#[test]
fn errors_never_leak_tokens_secrets_or_email_and_credentials_are_build_time() {
    let expected_available = option_env!("SLIPSTREAM_GOOGLE_CLIENT_ID")
        .is_some_and(|v| !v.trim().is_empty())
        && option_env!("SLIPSTREAM_GOOGLE_CLIENT_SECRET").is_some_and(|v| !v.trim().is_empty());
    assert_eq!(available(), expected_available);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        SignIn::open(dir.path()).unwrap().is_some(),
        expected_available
    );
    assert!(Credentials::new("".into(), "secret".into()).is_none());
    assert!(Credentials::new("id".into(), "   ".into()).is_none());

    let secret = "SUPER_SECRET_CLIENT_VALUE_98765";
    let server = Mock::new();
    let url = |path| server.origin.join(path).unwrap();
    let auth = SignIn::with_config(
        Credentials::new("local-client".into(), secret.into()).unwrap(),
        Endpoints {
            api: url("drive/v3/"),
            upload: url("upload/drive/v3/"),
            authorize: url("authorize"),
            token: url("token"),
            revoke: url("revoke"),
        },
        Http::new(Duration::from_millis(1)),
        None,
    )
    .unwrap();
    server.login(&auth);
    let (access, refresh, code) = {
        let mut data = server.data.lock().unwrap();
        data.extra_error_secret = Some(format!(
            "{secret} {} {} dev@example.invalid https://evil.invalid/upload?upload_id=SECRET",
            data.access, data.refresh
        ));
        (data.access.clone(), data.refresh.clone(), data.code.clone())
    };
    let forbidden = [
        secret,
        access.as_str(),
        refresh.as_str(),
        code.as_str(),
        "dev@example.invalid",
        "upload_id=SECRET",
    ];
    let check_clean = |err: io::Error| {
        let text = format!("{err} {err:?}");
        for needle in forbidden {
            assert!(!text.contains(needle), "leaked secret in error: {text}");
        }
    };

    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf).unwrap();

    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .push_back("storageQuotaExceeded");
    check_clean(drive.usage().unwrap_err());

    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .push_back("forbidden");
    check_clean(drive.usage().unwrap_err());

    check_clean(
        drive
            .session_url("https://evil.invalid/upload?upload_id=SECRET")
            .unwrap_err(),
    );

    {
        let mut data = server.data.lock().unwrap();
        data.rejected_access = true;
        data.invalid_grant = true;
    }
    check_clean(drive.usage().unwrap_err());

    drop(server);
    let server2 = Mock::new();
    let auth2 = server2.auth(None);
    server2.login(&auth2);
    let drive2 = Drive::new(
        auth2,
        Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap()),
    )
    .unwrap();
    drop(server2);
    check_clean(drive2.usage().unwrap_err());
}

#[cfg(windows)]
#[test]
fn windows_resumable_session_resumes_across_restart_and_revocation_persists() {
    let server = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("credential");
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let auth = server.auth(Some(vault.clone()));
    server.login(&auth);

    // Stop after the first 8 MiB chunk so the sealed resumable session is saved in SQLite.
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();
    let size = 18 * 1024 * 1024;
    let mut reader = tempfile::tempfile().unwrap();
    io::copy(&mut io::repeat(0x33).take(size), &mut reader).unwrap();
    server.data.lock().unwrap().stop_after_chunks = Some((1, drive.shutdown_handle()));
    let err = drive
        .put(
            "blob/restart-resume",
            Upload {
                bytes: size,
                reader: &mut reader,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    // Verify the saved session in SQLite is sealed (does not contain plaintext session URL).
    let reservation = drive
        .index
        .reservation("blob/restart-resume")
        .unwrap()
        .unwrap();
    assert!(!reservation.complete);
    let sealed = reservation.session.as_ref().unwrap();
    assert!(!sealed
        .windows(b"/session/".len())
        .any(|w| w == b"/session/"));
    let ids_before = server.data.lock().unwrap().next_id;
    drop(drive);

    // A new Drive instance probes the saved session and continues from 8 MiB without restarting.
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();
    let mut reader = tempfile::tempfile().unwrap();
    io::copy(&mut io::repeat(0x33).take(size), &mut reader).unwrap();
    let obj = drive
        .put(
            "blob/restart-resume",
            Upload {
                bytes: size,
                reader: &mut reader,
            },
        )
        .unwrap();
    assert_eq!(obj.bytes, size);
    {
        let data = server.data.lock().unwrap();
        assert_eq!(data.next_id, ids_before);
        assert_eq!(data.probes, 1);
        assert_eq!(data.chunk_offsets, vec![0, 1 << 20]);
    }

    // Revocation persists NeedsSignInAgain across SignIn reload without deleting files.
    {
        let mut data = server.data.lock().unwrap();
        data.rejected_access = true;
        data.invalid_grant = true;
    }
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(auth.state(), SignInState::NeedsSignInAgain);
    drop(drive);
    drop(auth);
    let reloaded = server.auth(Some(vault));
    assert_eq!(reloaded.state(), SignInState::NeedsSignInAgain);
}

#[test]
fn missing_drive_scope_fails_sign_in_without_storing_anything() {
    let server = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("google-drive.sealed");
    let sign_in = server.auth(Some(vault.clone()));

    for granted in [None, Some("openid email".to_owned())] {
        server.data.lock().unwrap().granted_scope = granted;
        let (worker, url) = open_callback(&sign_in);
        let fields = url.query_pairs().collect::<BTreeMap<_, _>>();
        let code = {
            let mut state = server.data.lock().unwrap();
            state.challenge = Some(fields["code_challenge"].to_string());
            state.code.clone()
        };
        let reply = callback(&fields["redirect_uri"], &fields["state"], &code);
        assert!(reply.starts_with("HTTP/1.1 200"));
        let err = worker.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            err.to_string(),
            "Perch needs permission for its own Drive files"
        );
        assert_eq!(sign_in.state(), SignInState::SignedOut);
        assert!(!vault.exists());
    }
}

#[test]
fn unreadable_sealed_vault_needs_sign_in_again_without_deleting_file() {
    let server = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("google-drive.sealed");
    let damaged = b"corrupted-or-foreign-machine-ciphertext";
    std::fs::write(&vault, damaged).unwrap();

    // Unseal failure opens cleanly in NeedsSignInAgain and leaves the old file intact.
    let auth = server.auth(Some(vault.clone()));
    assert_eq!(auth.state(), SignInState::NeedsSignInAgain);
    assert_eq!(std::fs::read(&vault).unwrap(), damaged);

    // Real open/read error (e.g. a directory where the file should be) still fails.
    let bad_dir = dir.path().join("not-a-file");
    std::fs::create_dir(&bad_dir).unwrap();
    let url = |path| server.origin.join(path).unwrap();
    let open_err = SignIn::with_config(
        Credentials::new("local-client".into(), auth::random_string().unwrap()).unwrap(),
        Endpoints {
            api: url("drive/v3/"),
            upload: url("upload/drive/v3/"),
            authorize: url("authorize"),
            token: url("token"),
            revoke: url("revoke"),
        },
        Http::new(Duration::from_millis(1)),
        Some(bad_dir),
    )
    .err()
    .unwrap();
    assert_ne!(open_err.kind(), io::ErrorKind::NotFound);

    // On Windows, also verify sealed-but-unparseable JSON and replacement on new sign-in.
    #[cfg(windows)]
    {
        let bad_json = cloudwind_platform::seal_secret(b"{not valid json").unwrap();
        std::fs::write(&vault, &bad_json).unwrap();
        let auth = server.auth(Some(vault.clone()));
        assert_eq!(auth.state(), SignInState::NeedsSignInAgain);
        assert_eq!(std::fs::read(&vault).unwrap(), bad_json);

        server.login(&auth);
        assert!(matches!(auth.state(), SignInState::SignedIn { .. }));
        assert_ne!(std::fs::read(&vault).unwrap(), bad_json);
    }
}

struct DripReader {
    bytes: Vec<u8>,
    pos: usize,
    chunk: usize,
    delay: Duration,
}

impl Read for DripReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.bytes.len() {
            return Ok(0);
        }
        if self.pos > 0 && self.pos % self.chunk == 0 {
            thread::sleep(self.delay);
        }
        let until_boundary = self.chunk - (self.pos % self.chunk);
        let n = (self.bytes.len() - self.pos)
            .min(until_boundary)
            .min(buf.len());
        buf[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct SlowUploadReader {
    bytes: Vec<u8>,
    pos: usize,
    chunk: usize,
    delay: Duration,
}

impl Read for SlowUploadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.bytes.len() {
            return Ok(0);
        }
        thread::sleep(self.delay);
        let n = (self.bytes.len() - self.pos).min(self.chunk).min(buf.len());
        buf[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Seek for SlowUploadReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::Current(delta) => self.pos as i64 + delta,
            SeekFrom::End(delta) => self.bytes.len() as i64 + delta,
        };
        if next < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = next as usize;
        Ok(self.pos as u64)
    }
}

#[test]
fn concurrent_puts_and_delete_do_not_block_on_large_upload_or_duplicate_folder() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Arc::new(Drive::new(auth, shelf).unwrap());

    // Warm up folder and create a key to delete while a large upload is stalled.
    put(&drive, "state/to-delete", b"delete me");

    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    server.data.lock().unwrap().stall_session_chunk = Some((entered_tx, gate.clone()));

    let large_drive = drive.clone();
    let large_worker = thread::spawn(move || {
        let size = 10 * 1024 * 1024;
        let mut reader = tempfile::tempfile().unwrap();
        io::copy(&mut io::repeat(0x7a).take(size), &mut reader).unwrap();
        large_drive
            .put(
                "blob/stalled-large",
                Upload {
                    bytes: size,
                    reader: &mut reader,
                },
            )
            .unwrap()
    });

    // Wait until the large upload is stalled inside the mock server.
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // While the large upload is stalled, a small put and a delete both finish cleanly.
    assert_eq!(put(&drive, "state/fast-small", b"fast").bytes, 4);
    drive.delete("state/to-delete").unwrap();
    assert!(!server
        .data
        .lock()
        .unwrap()
        .files
        .values()
        .any(|f| f.metadata["appProperties"]["k"] == "state/to-delete"));

    // Concurrent puts of the SAME key serialize cleanly and leave a single file.
    let same_a = drive.clone();
    let same_b = drive.clone();
    let t1 = thread::spawn(move || put(&same_a, "state/same-key", b"same"));
    let t2 = thread::spawn(move || put(&same_b, "state/same-key", b"same"));
    assert_eq!(t1.join().unwrap().bytes, 4);
    assert_eq!(t2.join().unwrap().bytes, 4);
    assert_eq!(
        server
            .data
            .lock()
            .unwrap()
            .files
            .values()
            .filter(|f| f.metadata["appProperties"]["k"] == "state/same-key")
            .count(),
        1
    );

    // Release the stalled large upload and verify it completes.
    {
        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    assert_eq!(large_worker.join().unwrap().bytes, 10 * 1024 * 1024);

    // Trash the cached folder and run 3 concurrent puts: folder must be recreated ONCE.
    {
        let mut data = server.data.lock().unwrap();
        data.enforce_parents = true;
        let folder_ids: Vec<String> = data
            .files
            .iter()
            .filter(|(_, f)| f.metadata["appProperties"]["k"] == FOLDER_KEY)
            .map(|(id, _)| id.clone())
            .collect();
        for id in folder_ids {
            data.trash(&id);
        }
    }
    let handles: Vec<_> = ["state/r1", "state/r2", "state/r3"]
        .into_iter()
        .map(|key| {
            let d = drive.clone();
            thread::spawn(move || put(&d, key, b"after-recreate"))
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap().bytes, 14);
    }
    let live_folders = server
        .data
        .lock()
        .unwrap()
        .files
        .values()
        .filter(|f| f.metadata["appProperties"]["k"] == FOLDER_KEY && f.metadata["trashed"] != true)
        .count();
    assert_eq!(live_folders, 1);
}

#[test]
fn transfers_use_progress_timeouts_not_overall_deadline() {
    let server = Mock::new();
    let short = Duration::from_millis(250);
    let progress = Duration::from_millis(550);
    let auth = server.auth_with_http(
        Http::with_timeouts(
            Duration::from_millis(1),
            Duration::from_secs(2),
            short,
            progress,
        ),
        None,
    );
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();

    // Seed an object larger than tiny_http's write buffer so chunks flush incrementally.
    let payload = vec![0x5a; 10 * 32 * 1024];
    put(&drive, "blob/slow-dl", &payload);

    // 1. Slow but steady download lasting > both short and progress limits succeeds.
    server.data.lock().unwrap().slow_download = Some((32 * 1024, Duration::from_millis(80)));
    let started = Instant::now();
    let mut actual = Vec::new();
    drive
        .get("blob/slow-dl", 0)
        .unwrap()
        .read_to_end(&mut actual)
        .unwrap();
    assert!(started.elapsed() > progress);
    assert_eq!(actual, payload);
    server.data.lock().unwrap().slow_download = None;

    // 2. Slow but steady upload lasting > both short and progress limits succeeds.
    let upload_data = vec![0x6b; 10 * 4096];
    let mut slow_reader = SlowUploadReader {
        bytes: upload_data.clone(),
        pos: 0,
        chunk: 4096,
        delay: Duration::from_millis(80),
    };
    let started = Instant::now();
    let obj = drive
        .put(
            "blob/slow-ul",
            Upload {
                bytes: upload_data.len() as u64,
                reader: &mut slow_reader,
            },
        )
        .unwrap();
    assert!(started.elapsed() > progress);
    assert_eq!(obj.bytes, upload_data.len() as u64);

    // 3. Short JSON call still respects the overall short limit.
    server.data.lock().unwrap().delay_about = Some(Duration::from_millis(400));
    assert!(drive.usage().is_err());
    server.data.lock().unwrap().delay_about = None;

    // 4. Stalled download fails at the progress timeout.
    server.data.lock().unwrap().stall_download = true;
    let started = Instant::now();
    let mut reader = drive.get("blob/slow-dl", 0).unwrap();
    let mut buf = Vec::new();
    let err = reader.read_to_end(&mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(2));
    server.data.lock().unwrap().stall_download = false;

    // 5. Stalled upload stops promptly on shutdown without retrying 4 times.
    let drive_stop = Drive::new(auth, shelf).unwrap();
    server.data.lock().unwrap().stall_multipart_response = Some(Duration::from_secs(3));
    let stop = drive_stop.shutdown_handle();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        stop.stop();
    });
    let started = Instant::now();
    let err = drive_stop
        .put(
            "blob/stalled-ul",
            Upload {
                bytes: 5,
                reader: &mut Cursor::new(b"stall"),
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn the_key_in_use_is_found_without_listing_everything() {
    use crate::{cloud::hub::KeySync, peer::members::GroupKey};
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(
        SqliteStore::open_in_state_dir(dir.path())
            .unwrap()
            .with_sealer(Arc::new(cloudwind_shelf_core::TestSealer::default())),
    );
    let drive = Drive::new(auth, shelf.clone()).unwrap();
    let latest = crate::cloud::devices::wall_ms();
    let start = |key: &GroupKey| {
        let mut keys = KeySync::new("account");
        keys.refresh_with_local(&drive, &shelf, "pc", true, Some(key.clone()), latest, |_| {})
            .unwrap();
        keys.selected_name().unwrap().to_owned()
    };
    let requests = || std::mem::take(&mut server.data.lock().unwrap().requests);
    let first = GroupKey::fresh(1);
    assert_eq!(start(&first), first.name);
    let token = checkpoint(&drive, None).0;
    requests();
    assert_eq!(start(&first), first.name);
    assert_eq!(requests(), 1);

    // Another computer made a newer one. Whether that is known here yet or not, a key is only
    // taken over after everything was listed.
    let newer = GroupKey::fresh(2);
    drive.delete(&format!("{}{}.json", crate::cloud::hub::KEY_PREFIX, first.name)).unwrap();
    let mut other = KeySync::new("other");
    other
        .refresh_with_local(&drive, &shelf, "other", false, Some(newer.clone()), latest, |_| {})
        .unwrap();
    assert_eq!(start(&first), newer.name);
    checkpoint(&drive, Some(&token));
    assert_eq!(start(&first), newer.name);
}

#[test]
fn indexed_get_uses_single_request_and_falls_back_on_404() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();

    {
        let mut data = server.data.lock().unwrap();
        data.add("a-smallest", "blob/photo", b"photo-bytes-a");
        data.add("b-fallback", "blob/photo", b"photo-bytes-fallback-b");
    }
    let _ = checkpoint(&drive, None);

    // Indexed full download: exactly 1 request (straight to alt=media, no files.list).
    server.data.lock().unwrap().requests = 0;
    let mut full = Vec::new();
    drive
        .get("blob/photo", 0)
        .unwrap()
        .read_to_end(&mut full)
        .unwrap();
    assert_eq!(full, b"photo-bytes-a");
    assert_eq!(server.data.lock().unwrap().requests, 1);

    // Indexed ranged download: also exactly 1 request.
    server.data.lock().unwrap().requests = 0;
    let mut ranged = Vec::new();
    drive
        .get("blob/photo", 6)
        .unwrap()
        .read_to_end(&mut ranged)
        .unwrap();
    assert_eq!(ranged, b"bytes-a");
    assert_eq!(server.data.lock().unwrap().requests, 1);

    // When the indexed ID disappears on Drive (404), get falls back to winner().
    server.data.lock().unwrap().remove("a-smallest");
    let mut fallback = Vec::new();
    drive
        .get("blob/photo", 0)
        .unwrap()
        .read_to_end(&mut fallback)
        .unwrap();
    assert_eq!(fallback, b"photo-bytes-fallback-b");
}

#[test]
fn fresh_small_put_uses_two_requests_with_batched_ids() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();

    // Warm up folder + initial 100-ID batch.
    put(&drive, "state/warmup", b"warm");
    assert_eq!(server.data.lock().unwrap().generate_id_calls, 1);

    // Fresh small puts with a filled ID queue take exactly 2 requests each:
    // 1 pre-upload files.list search + 1 multipart upload.
    {
        let mut data = server.data.lock().unwrap();
        data.requests = 0;
        data.generate_id_calls = 0;
    }
    assert_eq!(put(&drive, "state/fresh-1", b"one").bytes, 3);
    assert_eq!(server.data.lock().unwrap().requests, 2);
    assert_eq!(server.data.lock().unwrap().generate_id_calls, 0);

    assert_eq!(put(&drive, "state/fresh-2", b"two").bytes, 3);
    assert_eq!(server.data.lock().unwrap().requests, 4);
    assert_eq!(server.data.lock().unwrap().generate_id_calls, 0);
}

struct PauseReader {
    size: u64,
    pos: u64,
    pause_at: u64,
    fill: u8,
}

impl Read for PauseReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.pause_at {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let max = (self.pause_at - self.pos).min(self.size - self.pos);
        let n = buf.len().min(max as usize);
        buf[..n].fill(self.fill);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PauseReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::Current(delta) => self.pos as i64 + delta,
            SeekFrom::End(delta) => self.size as i64 + delta,
        };
        if next < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

struct FailingSeekReader;

impl Read for FailingSeekReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl Seek for FailingSeekReader {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "seek failed"))
    }
}

#[test]
fn source_reader_would_block_and_seek_errors_return_immediately_and_resume() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();

    // Warm up folder and ID queue.
    put(&drive, "state/warmup", b"w");

    // 1. Resumable upload paused via WouldBlock halfway through chunk 2 returns immediately
    // with no probes or retries, keeping the saved session so the next put resumes.
    let size = 18 * 1024 * 1024;
    let mut paused = PauseReader {
        size,
        pos: 0,
        pause_at: 10 * 1024 * 1024,
        fill: 0x44,
    };
    server.data.lock().unwrap().requests = 0;
    let err = drive
        .put(
            "blob/paused",
            Upload {
                bytes: size,
                reader: &mut paused,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    {
        let data = server.data.lock().unwrap();
        // A source pause must leave the saved session without spending retries.
        assert!(data.requests <= 3);
        assert_eq!(data.probes, 0);
    }

    // Next put asks Drive how much of the interrupted request arrived.
    let mut full = tempfile::tempfile().unwrap();
    io::copy(&mut io::repeat(0x44).take(size), &mut full).unwrap();
    let obj = drive
        .put(
            "blob/paused",
            Upload {
                bytes: size,
                reader: &mut full,
            },
        )
        .unwrap();
    assert_eq!(obj.bytes, size);
    {
        let data = server.data.lock().unwrap();
        assert_eq!(data.probes, 1);
        assert_eq!(data.chunk_offsets.len(), 2);
        assert_eq!(data.chunk_offsets[0], 0);
        assert!((1..=10 << 20).contains(&data.chunk_offsets[1]));
        assert_eq!(
            data.files
                .values()
                .filter(|f| f.metadata["appProperties"]["k"] == "blob/paused")
                .count(),
            1
        );
    }

    // 2. Small multipart upload paused via WouldBlock returns immediately with no retries.
    server.data.lock().unwrap().requests = 0;
    let mut paused_small = PauseReader {
        size: 100,
        pos: 0,
        pause_at: 40,
        fill: 0x22,
    };
    let err = drive
        .put(
            "state/paused-small",
            Upload {
                bytes: 100,
                reader: &mut paused_small,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    // Only the pre-upload files.list finished on server; upload aborted immediately.
    assert_eq!(server.data.lock().unwrap().requests, 1);

    // 3. Source seek error returns its exact ErrorKind immediately without retrying.
    server.data.lock().unwrap().requests = 0;
    let err = drive
        .put(
            "state/seek-err",
            Upload {
                bytes: 10,
                reader: &mut FailingSeekReader,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(server.data.lock().unwrap().requests, 1);
}

#[test]
fn error_kinds_match_engine_contract() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth.clone(), shelf.clone()).unwrap();

    // 429 after exhausting retries -> ResourceBusy (not WouldBlock).
    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .extend(["429"; 5]);
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::ResourceBusy
    );

    // 403 rateLimitExceeded after exhausting retries -> ResourceBusy.
    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .extend(["rateLimitExceeded"; 5]);
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::ResourceBusy
    );

    // Plain 403 -> PermissionDenied.
    server
        .data
        .lock()
        .unwrap()
        .quota_responses
        .push_back("forbidden");
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );

    // Storage quota exceeded -> StorageFull.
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

    // Missing object -> NotFound.
    assert_eq!(
        drive.get("state/does-not-exist", 0).err().unwrap().kind(),
        io::ErrorKind::NotFound
    );

    // Signed out -> NotConnected.
    auth.sign_out().unwrap();
    assert_eq!(
        drive.usage().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );

    // Re-login then revoke -> NotConnected.
    server.login(&auth);
    let drive2 = Drive::new(auth.clone(), shelf.clone()).unwrap();
    {
        let mut data = server.data.lock().unwrap();
        data.rejected_access = true;
        data.invalid_grant = true;
    }
    assert_eq!(
        drive2.usage().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );

    // Offline -> NetworkUnreachable.
    server.data.lock().unwrap().invalid_grant = false;
    server.login(&auth);
    let drive3 = Drive::new(auth, shelf).unwrap();
    drop(server);
    assert_eq!(
        drive3.usage().unwrap_err().kind(),
        io::ErrorKind::NetworkUnreachable
    );
}

#[test]
fn get_right_after_put_uses_completed_reservation_in_one_request() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Drive::new(auth, shelf).unwrap();

    // Put without running changed(): key is in drive_uploads (complete=1), NOT in drive_objects.
    put(&drive, "state/just-written", b"state-payload");
    assert!(drive
        .index
        .first_object("state/just-written")
        .unwrap()
        .is_none());

    // Immediate read-back needs exactly 1 request (uses completed reservation ID).
    server.data.lock().unwrap().requests = 0;
    let mut full = Vec::new();
    drive
        .get("state/just-written", 0)
        .unwrap()
        .read_to_end(&mut full)
        .unwrap();
    assert_eq!(full, b"state-payload");
    assert_eq!(server.data.lock().unwrap().requests, 1);

    // Ranged read-back also needs exactly 1 request.
    server.data.lock().unwrap().requests = 0;
    let mut tail = Vec::new();
    drive
        .get("state/just-written", 6)
        .unwrap()
        .read_to_end(&mut tail)
        .unwrap();
    assert_eq!(tail, b"payload");
    assert_eq!(server.data.lock().unwrap().requests, 1);

    // If the reserved ID disappears on Drive (404), get falls back to index/search.
    let reserved_id = drive
        .index
        .reservation("state/just-written")
        .unwrap()
        .unwrap()
        .id;
    {
        let mut data = server.data.lock().unwrap();
        data.remove(&reserved_id);
        data.add("z-replacement", "state/just-written", b"replacement");
    }
    let mut fallback = Vec::new();
    drive
        .get("state/just-written", 0)
        .unwrap()
        .read_to_end(&mut fallback)
        .unwrap();
    assert_eq!(fallback, b"replacement");
}

#[test]
fn concurrent_gets_run_in_parallel_without_serialization() {
    let server = Mock::new();
    let auth = server.auth(None);
    server.login(&auth);
    let dir = tempfile::tempdir().unwrap();
    let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
    let drive = Arc::new(Drive::new(auth, shelf).unwrap());

    let keys = ["blob/p1", "blob/p2", "blob/p3", "blob/p4"];
    {
        let mut data = server.data.lock().unwrap();
        for (i, key) in keys.iter().enumerate() {
            data.add(&format!("id-{i}"), key, format!("data-{i}").as_bytes());
        }
    }
    let _ = checkpoint(&drive, None);

    // Require all 4 downloads to be inside the server simultaneously to pass the barrier.
    server.data.lock().unwrap().get_barrier = Some(Arc::new(Barrier::new(4)));
    let handles: Vec<_> = keys
        .into_iter()
        .enumerate()
        .map(|(i, key)| {
            let d = drive.clone();
            thread::spawn(move || {
                let mut buf = Vec::new();
                d.get(key, 0).unwrap().read_to_end(&mut buf).unwrap();
                assert_eq!(buf, format!("data-{i}").as_bytes());
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
}

struct SyncFixture {
    server: Mock,
    auth: Arc<SignIn>,
    shelf: Arc<SqliteStore>,
    now: Arc<std::sync::atomic::AtomicI64>,
    _dir: tempfile::TempDir,
}

impl SyncFixture {
    fn new() -> Self {
        let server = Mock::new();
        let auth = server.auth(None);
        server.login(&auth);
        let dir = tempfile::tempdir().unwrap();
        let shelf = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let time = OffsetDateTime::parse("2026-12-20T08:00:00Z", &Rfc3339).unwrap();
        Self {
            server,
            auth,
            shelf,
            _dir: dir,
            now: Arc::new(std::sync::atomic::AtomicI64::new(time.unix_timestamp())),
        }
    }

    fn engine(&self) -> crate::cloud::Engine<Drive, impl Fn() -> i64 + use<>> {
        let now = self.now.clone();
        crate::cloud::Engine::new(
            self.shelf.clone(),
            Drive::new(self.auth.clone(), self.shelf.clone()).unwrap(),
            move || now.load(std::sync::atomic::Ordering::Relaxed),
            "test-pc".into(),
            crate::cloud::Limits {
                reserve_bytes: 0,
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn requests(&self) -> usize {
        std::mem::take(&mut self.server.data.lock().unwrap().requests)
    }
}

#[test]
fn engine_edit_delete_and_idle_request_counts() {
    use crate::cloud::Tick;
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};

    let test = SyncFixture::new();
    let mut engine = test.engine();
    let shelf = &test.shelf;
    test.server.data.lock().unwrap().change_page = 200;
    let category = shelf
        .sync_create_category(&format!("test-{:032x}", 1), "Sync", None)
        .unwrap()
        .category
        .id;
    let text = |body| {
        NewItem::from_text(Lane::Clipboard, body, Origin::pc(None), 1)
            .in_category(Some(category.clone()))
    };
    let item = shelf.insert_with_status(text("before"), false).unwrap().0;
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    engine.tick(flush).unwrap();
    engine.file_handle().wait_idle();

    // Synchronize our local publications before timing a clean poll.
    engine.wake();
    engine.tick(Tick::default()).unwrap();
    engine.file_handle().wait_idle();
    test.requests();
    test.now.fetch_add(60, std::sync::atomic::Ordering::Relaxed);
    engine.tick(Tick::default()).unwrap();
    assert_eq!(test.requests(), 1); // startPageToken
    engine.wake();
    engine.tick(Tick::default()).unwrap();
    assert_eq!(test.requests(), 1); // changes.list

    shelf
        .update_item(&item.id, Some("after".into()), None)
        .unwrap();
    engine.tick(flush).unwrap();
    assert_eq!(test.requests(), 4); // changes, multipart, previous checksum, delete

    shelf.delete(&item.id).unwrap();
    engine.tick(flush).unwrap();
    assert_eq!(test.requests(), 4);
}

#[test]
fn new_blob_uses_one_upload_without_a_search_or_readback() {
    use crate::cloud::Tick;
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};
    let test = SyncFixture::new();
    test.server.data.lock().unwrap().change_page = 200;
    let mut engine = test.engine();
    let shelf = &test.shelf;
    let category = shelf
        .sync_create_category(&format!("test-{:032x}", 1), "Sync", None)
        .unwrap()
        .category
        .id;
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    engine.tick(flush).unwrap();
    test.requests();
    let bytes = b"different content for every shared file";
    let (path, hash) = shelf
        .write_owned_file_from("new.pdf", &mut &bytes[..], bytes.len() as u64)
        .unwrap();
    let file = NewItem::from_file(
        Lane::Clipboard,
        path,
        bytes.len() as u64,
        "application/pdf",
        Some(hash),
        Origin::pc(None),
        1,
    )
    .in_category(Some(category));
    shelf.insert_with_status(file, false).unwrap();
    engine.tick(flush).unwrap();
    engine.file_handle().wait_idle();
    assert_eq!(test.requests(), 4); // changes, state upload, quota, blob upload
}

#[test]
fn wrong_upload_checksum_does_not_commit_a_state_write() {
    use crate::cloud::Tick;
    let test = SyncFixture::new();
    let mut engine = test.engine();
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    engine.tick(flush).unwrap();
    test.shelf
        .sync_create_category(&format!("test-{:032x}", 1), "Sync", None)
        .unwrap();
    test.server.data.lock().unwrap().bad_next_checksum = true;
    let status = engine.tick(flush).unwrap();
    assert!(status.unreadable_state);
    assert!(test.shelf.cloud_writes().unwrap().is_empty());
    assert_eq!(status.backed_up, 0);
}

#[test]
fn failed_cleanup_after_publish_is_resumed_on_restart() {
    use crate::cloud::Tick;
    use cloudwind_shelf_core::ItemStore;
    let test = SyncFixture::new();
    let mut engine = test.engine();
    let flush = Tick {
        flush: true,
        ..Tick::default()
    };
    test.shelf
        .sync_create_category(&format!("test-{:032x}", 1), "Before", None)
        .unwrap();
    let mut category = test.shelf.categories().pop().unwrap();
    engine.tick(flush).unwrap();
    let original = test.shelf.cloud_writes().unwrap().pop().unwrap();
    category.name = "After".into();
    test.shelf.upsert_category(category).unwrap();
    test.server.data.lock().unwrap().fail_delete = true;
    assert!(engine.tick(flush).is_err());
    let writes = test.shelf.cloud_writes().unwrap();
    assert_eq!(writes.iter().filter(|write| write.phase == 1).count(), 1);
    assert!(writes
        .iter()
        .any(|write| write.key == original.key && write.phase == 2));
    drop(engine);

    let mut engine = test.engine();
    engine.tick(flush).unwrap();
    assert_eq!(test.shelf.cloud_writes().unwrap().len(), 1);
    assert!(!test
        .server
        .data
        .lock()
        .unwrap()
        .files
        .values()
        .any(|entry| entry.metadata["appProperties"]["k"] == original.key));
}

#[test]
fn duplicate_known_absent_puts_converge_to_the_same_winner() {
    let test = SyncFixture::new();
    let b = tempfile::tempdir().unwrap();
    let other = Arc::new(SqliteStore::open_in_state_dir(b.path()).unwrap());
    let (a, b) = (
        Drive::new(test.auth.clone(), test.shelf.clone()).unwrap(),
        Drive::new(test.auth.clone(), other).unwrap(),
    );
    put(&a, "probe/preload", b"warm");
    let (a_token, _, _) = checkpoint(&a, None);
    let (b_token, _, _) = checkpoint(&b, None);
    let body = b"same contents";
    let key = format!("blob/{:x}", Sha256::digest(body));
    for drive in [&a, &b] {
        drive
            .put_new(
                &key,
                Upload {
                    bytes: body.len() as u64,
                    reader: &mut Cursor::new(body),
                },
            )
            .unwrap();
    }
    assert_eq!(
        test.server
            .data
            .lock()
            .unwrap()
            .files
            .values()
            .filter(|entry| entry.metadata["appProperties"]["k"] == key)
            .count(),
        2
    );
    checkpoint(&a, Some(&a_token));
    checkpoint(&b, Some(&b_token));
    assert_eq!(
        a.index.first_object(&key).unwrap(),
        b.index.first_object(&key).unwrap()
    );
    let mut read = Vec::new();
    b.get(&key, 0).unwrap().read_to_end(&mut read).unwrap();
    assert_eq!(read, body);
    assert_eq!(
        test.server
            .data
            .lock()
            .unwrap()
            .files
            .values()
            .filter(|entry| entry.metadata["appProperties"]["k"] == key)
            .count(),
        1
    );
}

#[test]
fn parallel_requests_back_off_and_stop_after_a_429_storm() {
    let test = SyncFixture::new();
    let drive = Drive::new(test.auth.clone(), test.shelf.clone()).unwrap();
    test.server.data.lock().unwrap().quota_responses = ["429"; 15].into();
    test.requests();
    let started = Instant::now();
    let results = crate::cloud::parallel(vec![(); 3], |()| drive.usage());
    assert_eq!(test.requests(), 15);
    assert!(results.into_iter().all(|result| matches!(result,
        Err(err) if err.kind() == io::ErrorKind::ResourceBusy)));
    assert!(started.elapsed() >= Duration::from_millis(15));
}

#[test]
fn parallel_blob_uploads_reserve_space_before_sending() {
    use crate::cloud::{Limits, Tick};
    use cloudwind_shelf_core::{ItemStore, Lane, NewItem, Origin};
    let test = SyncFixture::new();
    let mut engine = test.engine();
    engine.set_limits(Limits {
        total_bytes: 400,
        reserve_bytes: 0,
        ..Default::default()
    });
    let shelf = &test.shelf;
    let category = shelf
        .sync_create_category(&format!("test-{:032x}", 1), "Sync", None)
        .unwrap()
        .category
        .id;
    for fill in 1..=4 {
        let bytes = [fill; 200];
        let (path, hash) = shelf
            .write_owned_file_from("budget.pdf", &mut &bytes[..], 200)
            .unwrap();
        let file = NewItem::from_file(
            Lane::Clipboard,
            path,
            200,
            "application/pdf",
            Some(hash),
            Origin::pc(None),
            1,
        )
        .in_category(Some(category.clone()));
        shelf.insert_with_status(file, false).unwrap();
    }
    let (send, entered) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    test.server.data.lock().unwrap().blob_gate = Some((send, gate.clone()));
    engine
        .tick(Tick {
            flush: true,
            ..Tick::default()
        })
        .unwrap();
    let first = entered.recv_timeout(Duration::from_secs(3));
    let second = entered.recv_timeout(Duration::from_secs(3));
    let third = entered.recv_timeout(Duration::from_millis(50));
    let files = engine.file_handle();
    let (stopped, done) = mpsc::channel();
    let worker = thread::spawn(move || {
        files.stop();
        stopped.send(()).unwrap();
    });
    let waited = done.recv_timeout(Duration::from_millis(50)).is_err();
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    worker.join().unwrap();
    assert!(first.is_ok() && second.is_ok() && third.is_err());
    assert!(waited);
    assert_eq!(engine.status().backed_up, 2);
    assert_eq!(engine.status().over_limit, 2);
}
