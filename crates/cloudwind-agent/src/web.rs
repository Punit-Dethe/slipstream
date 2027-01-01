//! Minimal 1-thread local-only HTTP/1.1 API server on 127.0.0.1 for the desktop app
//! (`cloudwind-desktop`). It serves JSON only; there is no browser dashboard.
//!
//! Uses a plain `TcpListener` instead of `tiny_http` to avoid spawning 5 permanent
//! background threads and their stacks/channels for a low-traffic local UI.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, Result};

use crate::{
    drops::{temp_dir_for, DropStore},
    runtime::{open_target, reveal_in_folder, Runtime, SettingsPatch},
};

pub const DEFAULT_UI_PORT: u16 = 47616;
const MAX_HEADER_LINES: usize = 64;
const MAX_POST_BODY: usize = 16 * 1024;
const MAX_HEAD: usize = 16 * 1024;
/// For a whole request. It comes from this computer, so it is there at once.
const REQUEST_TIME: Duration = Duration::from_secs(5);
#[cfg(feature = "shelf")]
const MAX_SEND_BODY: usize = 2 * 1024 * 1024;
#[cfg(feature = "shelf")]
const PHONE_OUTBOX: &str = "/api/outbox";
#[cfg(feature = "shelf")]
const SHELF_CATEGORIES: &str = "/api/shelf/categories";

/// Header with the token from [`token_file`]. Every request needs it.
const TOKEN_HEADER: &str = "x-slipstream-token";

pub struct WebServer {
    listener: TcpListener,
    addr: SocketAddr,
    token: String,
}

impl WebServer {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Wake the blocking `accept()` loop during shutdown.
    pub fn unblock(&self) {
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
    }
}

/// Where the running agent leaves the token for its local API: next to the config file, readable
/// by this user only.
pub fn token_file(config: &Path) -> PathBuf {
    config.with_file_name("api-token")
}

/// Listen on 127.0.0.1 and write a new token for this run. The port is open to every account on
/// the computer; the token file is not.
pub fn start(port: u16, token_file: &Path) -> Result<Arc<WebServer>> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| anyhow!("cannot start the local API on 127.0.0.1:{port}: {e}"))?;
    let addr = listener.local_addr()?;
    let token = crate::files::random_id() + &crate::files::random_id();
    let tmp = token_file.with_file_name(format!("api-token.{}.tmp", crate::files::random_id()));
    crate::write_private(&tmp, token.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, token_file))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            anyhow!("cannot write the local API token to {}: {e}", token_file.display())
        })?;
    Ok(Arc::new(WebServer { listener, addr, token }))
}

/// A server on a free port that accepts requests without a token.
#[cfg(test)]
pub fn start_open() -> Result<Arc<WebServer>> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    Ok(Arc::new(WebServer { listener, addr, token: String::new() }))
}

/// Compares every byte, so the time taken says nothing about how much was right.
fn token_matches(sent: Option<&str>, token: &str) -> bool {
    let sent = sent.unwrap_or_default();
    sent.len() == token.len()
        && sent.bytes().zip(token.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

pub fn serve(runtime: Arc<Runtime>, drops: Arc<DropStore>, server: Arc<WebServer>) {
    for conn in server.listener.incoming() {
        if runtime.is_shutdown() {
            break;
        }
        if let Ok(stream) = conn {
            let _work = runtime.begin_background_work();
            handle_conn(stream, &runtime, &drops, &server.token);
        }
    }
}

/// The only clients are the native desktop app and local scripts: they send a loopback `Host`
/// header and no `Origin`. Browsers attach `Origin` to every cross-origin request and every POST,
/// so refusing any `Origin` keeps web pages (including ones on other localhost ports) out, and the
/// `Host` check blocks DNS rebinding. Programs of other accounts are kept out by the token.
fn is_local_app_request(host: Option<&str>, origin: Option<&str>, port: u16) -> bool {
    let Some(host) = host else { return false };
    let local_host = ["127.0.0.1", "localhost"].iter().any(|name| {
        host.eq_ignore_ascii_case(&format!("{name}:{port}"))
            || (port == 80 && host.eq_ignore_ascii_case(name))
    });
    local_host && origin.is_none()
}

pub(crate) fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[derive(serde::Deserialize)]
struct DropIdReq {
    id: String,
}

#[derive(serde::Deserialize, Default)]
struct OpenReceivedReq {
    #[serde(default)]
    temp: bool,
}

#[derive(serde::Serialize)]
struct ThisPcInfo {
    name: String,
    default_name: String,
    lan_ips: Vec<String>,
    lan_port: u16,
    cert_fingerprint: String,
}

#[derive(serde::Serialize)]
struct PairedPhoneInfo {
    id: String,
    name: String,
    paired: bool,
    known: bool,
    online: bool,
    queues_offline: bool,
    last_seen: Option<u64>,
    can_send: bool,
    unpair_supported: bool,
}

#[derive(serde::Serialize)]
struct PairedPhoneRecordView {
    id: String,
    name: String,
    reported_name: Option<String>,
    legacy: bool,
    paired_at: u64,
    last_seen: Option<u64>,
    online: bool,
}

#[derive(serde::Serialize)]
struct DevicesResponse {
    this_pc: ThisPcInfo,
    phone: PairedPhoneInfo,
    paired_phones: Vec<PairedPhoneRecordView>,
    shelf_available: bool,
}

/// What the desktop app shows for `err`.
fn plain(err: &anyhow::Error) -> String {
    #[cfg(feature = "shelf")]
    return cloudwind_shelf_core::plain_message(err);
    #[cfg(not(feature = "shelf"))]
    err.to_string()
}

#[cfg(feature = "shelf")]
#[derive(serde::Deserialize)]
struct SendReq {
    device_id: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    text: Option<String>,
}

#[cfg(feature = "shelf")]
#[derive(serde::Deserialize)]
struct HandleReq {
    handle: String,
}

#[cfg(feature = "shelf")]
fn guess_mime_for_path(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "rs" | "json" | "toml" | "yaml" | "yml" | "csv") => "text/plain",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

fn build_devices_response(runtime: &Runtime) -> DevicesResponse {
    let now = crate::paired_devices::now_secs();
    let this_pc = ThisPcInfo {
        name: runtime.device_name(),
        default_name: crate::runtime::default_device_name(),
        lan_ips: crate::local_addrs(),
        lan_port: runtime.lan_port,
        cert_fingerprint: runtime.cert_fingerprint.clone(),
    };

    let paired_records = runtime
        .paired_devices()
        .map(|pd| pd.list())
        .unwrap_or_default();
    let paired_phones: Vec<PairedPhoneRecordView> = paired_records
        .iter()
        .map(|d| PairedPhoneRecordView {
            id: d.id.clone(),
            name: d.display_name(),
            reported_name: d.reported_name.clone(),
            legacy: d.legacy,
            paired_at: d.paired_at,
            last_seen: d.last_seen,
            online: d.is_online(now),
        })
        .collect();
    #[cfg(feature = "shelf")]
    let paired_phones = if let Some(peers) = runtime.peers.get() {
        let mut phones = paired_phones;
        phones.retain(|phone| peers.upgraded_phone(&phone.id).is_none());
        phones.extend(
            peers
                .group_phones()
                .into_iter()
                .filter(|phone| !peers.members.set_aside(&phone.id))
                .map(|phone| {
                    let seen = peers.phone_seen(&phone.id);
                    PairedPhoneRecordView {
                        id: phone.id,
                        name: phone.name.v.clone(),
                        reported_name: Some(phone.name.v),
                        legacy: false,
                        paired_at: 0,
                        last_seen: (seen > 0).then_some(seen),
                        online: now.saturating_sub(seen) < crate::paired_devices::ONLINE_SECS,
                    }
                }),
        );
        phones
    } else {
        paired_phones
    };
    let records_primary_name = paired_phones.first().map(|d| d.name.clone());
    let records_last_seen = paired_phones.iter().filter_map(|d| d.last_seen).max();
    let records_any_online = paired_phones.iter().any(|d| d.online);
    let has_records = !paired_phones.is_empty();
    let unpair_supported = runtime.paired_devices().is_some();

    #[cfg(feature = "shelf")]
    let (phone, shelf_available) = {
        let outbox = runtime.outbox.get();
        let phone_online_opt = outbox.and_then(|o| o.phone_at(crate::outbox::now_secs()));
        let last_seen = records_last_seen.or_else(|| outbox.and_then(|o| o.last_seen()));
        let phone_name = records_primary_name
            .clone()
            .or_else(|| outbox.and_then(|o| o.phone_name()))
            .unwrap_or_else(|| "Your phone".to_string());
        let phone = PairedPhoneInfo {
            id: paired_phones
                .first()
                .map(|d| d.id.clone())
                .unwrap_or_else(|| crate::outbox::LEGACY_TARGET_ID.to_string()),
            name: phone_name,
            paired: has_records || runtime.has_pairing_code(),
            known: has_records || phone_online_opt.is_some() || last_seen.is_some(),
            online: records_any_online || phone_online_opt == Some(true),
            queues_offline: true,
            last_seen,
            can_send: has_records || phone_online_opt.is_some(),
            unpair_supported,
        };
        (phone, true)
    };

    #[cfg(not(feature = "shelf"))]
    let (phone, shelf_available) = {
        let last_seen = records_last_seen;
        let phone = PairedPhoneInfo {
            id: "cloudwind-phone".to_string(),
            name: records_primary_name.unwrap_or_else(|| "Your phone".to_string()),
            paired: has_records || runtime.has_pairing_code(),
            known: has_records || last_seen.is_some(),
            online: records_any_online,
            queues_offline: true,
            last_seen,
            can_send: false,
            unpair_supported,
        };
        (phone, false)
    };

    DevicesResponse {
        this_pc,
        phone,
        paired_phones,
        shelf_available,
    }
}

fn handle_conn(
    mut stream: TcpStream,
    runtime: &Arc<Runtime>,
    drops: &Arc<DropStore>,
    token: &str,
) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    // Another account can connect without the token: what it sends is limited in time and size.
    let Ok(socket) = stream.try_clone() else {
        return;
    };
    #[cfg(feature = "shelf")]
    let largest_body = MAX_SEND_BODY;
    #[cfg(not(feature = "shelf"))]
    let largest_body = MAX_POST_BODY;
    let socket = crate::lan_http::Timed::until(socket, std::time::Instant::now() + REQUEST_TIME);
    let mut reader = BufReader::with_capacity(4096, socket.take((MAX_HEAD + largest_body) as u64));

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let mut origin: Option<String> = None;
    let mut host = None;
    let mut sent_token: Option<String> = None;
    let mut content_len: usize = 0;
    let mut line = String::new();
    for _ in 0..MAX_HEADER_LINES {
        line.clear();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("origin") {
                origin = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
            if k.eq_ignore_ascii_case("host") {
                host = Some(v.trim().to_owned());
            }
            if k.eq_ignore_ascii_case(TOKEN_HEADER) {
                sent_token = Some(v.trim().to_owned());
            }
        }
    }

    let max_body = {
        #[cfg(feature = "shelf")]
        {
            if path == "/api/send" {
                MAX_SEND_BODY
            } else {
                MAX_POST_BODY
            }
        }
        #[cfg(not(feature = "shelf"))]
        {
            MAX_POST_BODY
        }
    };
    let body = zeroize::Zeroizing::new(
        if method == "POST" && content_len > 0 && content_len <= max_body {
            let mut buf = vec![0u8; content_len];
            if reader.read_exact(&mut buf).is_ok() {
                buf
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        },
    );
    drop(reader);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

    let local_app = stream
        .local_addr()
        .is_ok_and(|addr| is_local_app_request(host.as_deref(), origin.as_deref(), addr.port()));
    if !local_app {
        write_response(
            &mut stream,
            "403 Forbidden",
            "application/json; charset=utf-8",
            br#"{"error":"forbidden_origin"}"#,
        );
        return;
    }
    if !token_matches(sent_token.as_deref(), token) {
        write_response(
            &mut stream,
            "401 Unauthorized",
            "application/json; charset=utf-8",
            br#"{"error":"token_required"}"#,
        );
        return;
    }
    #[cfg(feature = "shelf")]
    if let Some(route) = path
        .strip_prefix("/api/peers")
        .filter(|route| route.is_empty() || route.starts_with('/'))
    {
        crate::peer::handle_local(&mut stream, runtime, method, route, &body);
        return;
    }
    #[cfg(feature = "shelf")]
    if path == "/api/cloud-backup" {
        crate::cloud::service::handle(&mut stream, runtime, method, &body);
        return;
    }
    #[cfg(feature = "shelf")]
    if crate::web_shelf::owns(method, path) {
        let query = raw_target.split_once('?').map_or("", |(_, q)| q);
        crate::web_shelf::handle(stream, runtime, method, path, query, &body);
        return;
    }

    match (method, path) {
        ("GET", "/") => {
            write_response(
                &mut stream,
                "200 OK",
                "text/plain; charset=utf-8",
                b"Slipstream local API (JSON only). Open the Slipstream desktop app.\n",
            );
        }
        ("GET", "/api/status") => {
            let quick_n = drops.quick_count(runtime.quick_send_ttl_secs());
            let snap = runtime.snapshot(quick_n, crate::local_addrs());
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
            );
        }
        ("GET", "/api/drops") => {
            let snap = drops.snapshot(&runtime.receive_dir(), runtime.quick_send_ttl_secs());
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
            );
        }
        ("POST", "/api/drops/save") => {
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            let runtime = Arc::clone(runtime);
            let drops = Arc::clone(drops);
            std::thread::spawn(move || {
                let _work = runtime.begin_background_work();
                let recv = runtime.receive_dir();
                let ttl = runtime.quick_send_ttl_secs();
                match drops.export_quick(&req.id, &recv, ttl) {
                    Ok(_) => {
                        let snap = drops.snapshot(&recv, ttl);
                        let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                        write_response(
                            &mut stream,
                            "200 OK",
                            "application/json; charset=utf-8",
                            &out,
                        );
                    }
                    Err(e) => {
                        let err = serde_json::json!({ "error": plain(&e) }).to_string();
                        write_response(
                            &mut stream,
                            "400 Bad Request",
                            "application/json; charset=utf-8",
                            err.as_bytes(),
                        );
                    }
                }
            });
        }
        ("POST", "/api/drops/delete") => {
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            match drops.delete_quick(&req.id) {
                Ok(_) => {
                    let snap =
                        drops.snapshot(&runtime.receive_dir(), runtime.quick_send_ttl_secs());
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        &out,
                    );
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": plain(&e) }).to_string();
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/drops/open") => {
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            match drops.existing_path(&req.id) {
                Ok(path) => {
                    open_target(&path.display().to_string());
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        br#"{"ok":true}"#,
                    );
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": plain(&e) }).to_string();
                    write_response(
                        &mut stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/drops/reveal") => {
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            match drops.existing_path(&req.id) {
                Ok(path) => {
                    reveal_in_folder(&path);
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        br#"{"ok":true}"#,
                    );
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": plain(&e) }).to_string();
                    write_response(
                        &mut stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/open-received") => {
            let req: OpenReceivedReq = serde_json::from_slice(&body).unwrap_or_default();
            let dir = if req.temp {
                temp_dir_for(&runtime.receive_dir())
            } else {
                runtime.receive_dir()
            };
            let _ = std::fs::create_dir_all(&dir);
            open_target(&dir.display().to_string());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                br#"{"ok":true}"#,
            );
        }
        ("GET", "/api/settings") => {
            #[allow(unused_mut)]
            let mut snap = runtime.settings_snapshot();
            #[cfg(feature = "shelf")]
            {
                snap.shortcut_focus = runtime.take_shortcut_focus();
            }
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
            );
        }
        ("POST", "/api/settings") => {
            let patch: SettingsPatch = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(_) => {
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        br#"{"error":"invalid_json"}"#,
                    );
                    return;
                }
            };
            #[cfg(all(
                feature = "shelf",
                any(windows, target_os = "macos", target_os = "linux")
            ))]
            let updated = if patch.changes_hotkey() && runtime.shelf_ui.get().is_some() {
                crate::shelf_ui::update_hotkey(patch)
            } else {
                runtime.update_settings(patch)
            };
            #[cfg(not(all(
                feature = "shelf",
                any(windows, target_os = "macos", target_os = "linux")
            )))]
            let updated = runtime.update_settings(patch);
            match updated {
                Ok(snap) => {
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        &out,
                    );
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": plain(&e) }).to_string();
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                }
            }
        }
        // Shared / private categories (docs/SHELF_SYNC.md); the desktop app surfaces the toggle.
        #[cfg(feature = "shelf")]
        ("GET", SHELF_CATEGORIES) if runtime.shelf_bridge.get().is_some() => {
            let body =
                crate::shelf_sync::web_categories(runtime.shelf_bridge.get().unwrap().store());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        #[cfg(feature = "shelf")]
        ("POST", p)
            if p.starts_with(SHELF_CATEGORIES)
                && p.ends_with("/shared")
                && runtime.shelf_bridge.get().is_some() =>
        {
            let id = &p[SHELF_CATEGORIES.len()..p.len() - "/shared".len()];
            let id = id
                .strip_prefix('/')
                .filter(|id| !id.is_empty() && !id.contains('/'));
            let (status, json) = match id {
                Some(id) => crate::shelf_sync::web_set_shared(
                    runtime.shelf_bridge.get().unwrap().store(),
                    id,
                    &body,
                ),
                None => (404, r#"{"error":"not_found"}"#.to_owned()),
            };
            let status = match status {
                200 => "200 OK",
                400 => "400 Bad Request",
                404 => "404 Not Found",
                _ => "500 Internal Server Error",
            };
            write_response(
                &mut stream,
                status,
                "application/json; charset=utf-8",
                json.as_bytes(),
            );
        }
        #[cfg(feature = "shelf")]
        ("GET", PHONE_OUTBOX) if runtime.outbox.get().is_some() => {
            let outbox = runtime.outbox.get().unwrap();
            match outbox.summaries() {
                Ok(items) => {
                    let body = serde_json::to_vec(&items).unwrap();
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        &body,
                    );
                }
                Err(_) => write_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    br#"{"error":"outbox_unavailable"}"#,
                ),
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", path) if path.starts_with("/api/outbox/") && runtime.outbox.get().is_some() => {
            let outbox = runtime.outbox.get().unwrap();
            let id = path
                .strip_prefix("/api/outbox/")
                .and_then(|p| p.strip_suffix("/cancel"))
                .filter(|id| !id.is_empty() && !id.contains('/'));
            match id {
                Some(id) if outbox.cancel_item(id).is_ok() => {
                    write_response(&mut stream, "204 No Content", "application/json", b"")
                }
                Some(_) => write_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    br#"{"error":"outbox_unavailable"}"#,
                ),
                None => write_response(
                    &mut stream,
                    "404 Not Found",
                    "application/json; charset=utf-8",
                    br#"{"error":"not_found"}"#,
                ),
            }
        }
        ("GET", "/api/devices") => {
            let resp = build_devices_response(runtime);
            let body = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                &body,
            );
        }
        ("POST", p) if p.starts_with("/api/devices/phones/") && p.ends_with("/unpair") => {
            let Some(id) = p
                .strip_prefix("/api/devices/phones/")
                .and_then(|s| s.strip_suffix("/unpair"))
                .filter(|id| !id.is_empty() && !id.contains('/'))
            else {
                write_response(
                    &mut stream,
                    "404 Not Found",
                    "application/json; charset=utf-8",
                    br#"{"error":"not_found"}"#,
                );
                return;
            };
            let Some(pd) = runtime.paired_devices() else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"pairing_store_unavailable"}"#,
                );
                return;
            };
            let revoke = || {
                #[cfg(feature = "shelf")]
                if let Some(peers) = runtime
                    .peers
                    .get()
                    .filter(|peers| peers.group_phone(id).is_some())
                {
                    return peers.remove_member(id);
                }
                pd.revoke(id)
            };
            match revoke() {
                Ok(true) => {
                    runtime.record_info("Unpaired a phone and revoked its LAN access".into());
                    #[cfg(feature = "shelf")]
                    {
                        if let Some(outbox) = runtime.outbox.get() {
                            let _ = outbox.purge_device(id);
                            if pd.is_empty() {
                                outbox.clear_phone_seen();
                            }
                        }
                        if let Some(api) = runtime.shelf_api() {
                            api.notify_devices();
                        }
                    }
                    let resp = build_devices_response(runtime);
                    let out = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        &out,
                    );
                }
                Ok(false) => {
                    write_response(
                        &mut stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        br#"{"error":"device_not_found"}"#,
                    );
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": plain(&e) }).to_string();
                    write_response(
                        &mut stream,
                        "500 Internal Server Error",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send") => {
            use crate::outbox::{Outgoing, ALL_PHONES_ID, LEGACY_TARGET_ID};
            use crate::paired_devices::LEGACY_DEVICE_ID;
            use cloudwind_shelf_core::{detect_kind, DeviceId, Kind};

            if content_len > MAX_SEND_BODY {
                write_response(
                    &mut stream,
                    "413 Payload Too Large",
                    "application/json; charset=utf-8",
                    br#"{"error":"payload_too_large"}"#,
                );
                return;
            }
            let Ok(req) = serde_json::from_slice::<SendReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            let mut outgoing = Vec::new();
            for raw_path in &req.files {
                let path = std::path::PathBuf::from(raw_path.trim());
                if !path.is_file() {
                    let err = serde_json::json!({ "error": "This file can't be opened. Check that it's still there" })
                        .to_string();
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        err.as_bytes(),
                    );
                    return;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file".to_string());
                let mime = guess_mime_for_path(&path).to_string();
                outgoing.push(Outgoing::File { path, name, mime });
            }
            if let Some(text) = req.text {
                if !text.is_empty() {
                    if detect_kind(&text) == Kind::Link {
                        outgoing.push(Outgoing::Link(text.trim().to_string()));
                    } else {
                        outgoing.push(Outgoing::Text(text));
                    }
                }
            }
            if outgoing.is_empty() {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"Nothing to send"}"#,
                );
                return;
            }
            let send_result = if let Some(api) = runtime.shelf_api() {
                api.send_items(&DeviceId(req.device_id.clone()), outgoing)
                    .map(|h| h.0)
                    .map_err(|e| e.user_message())
            } else if let Some(outbox) = runtime.outbox.get() {
                let targets: Result<Vec<String>, String> = if req.device_id.starts_with("peer:") {
                    runtime
                        .peers
                        .get()
                        .filter(|peers| peers.quick_target(&req.device_id))
                        .map(|_| vec![req.device_id.clone()])
                        .ok_or_else(|| "This device is no longer connected to Slipstream".into())
                } else if runtime.paired_devices().is_some() || runtime.peers.get().is_some() {
                    let records = runtime.paired_phone_ids();
                    if records.is_empty() {
                        Err("Add a device first".into())
                    } else if req.device_id == ALL_PHONES_ID {
                        Ok(records)
                    } else if req.device_id == LEGACY_TARGET_ID && records.len() == 1 {
                        Ok(vec![records[0].clone()])
                    } else if records.contains(&req.device_id) {
                        Ok(vec![req.device_id.clone()])
                    } else {
                        Err("This device is no longer connected to Slipstream".into())
                    }
                } else if outbox.phone_at(crate::outbox::now_secs()).is_some()
                    && (req.device_id == LEGACY_DEVICE_ID
                        || req.device_id == LEGACY_TARGET_ID
                        || req.device_id == ALL_PHONES_ID)
                {
                    Ok(vec![LEGACY_DEVICE_ID.to_string()])
                } else {
                    Err("Open Slipstream on the phone once, then send again".into())
                };
                targets.and_then(|ids| {
                    outbox
                        .enqueue_for(&ids, outgoing)
                        .map(|id| format!("outbox:{id}"))
                        .map_err(|e| plain(&e))
                })
            } else {
                Err("Slipstream is still starting. Try again in a moment".into())
            };
            match send_result {
                Ok(handle) => {
                    let out = serde_json::json!({ "ok": true, "handle": handle }).to_string();
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        out.as_bytes(),
                    );
                }
                Err(msg) => {
                    let out = serde_json::json!({ "error": msg }).to_string();
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        out.as_bytes(),
                    );
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send/cancel") => {
            use cloudwind_shelf_core::{SendHandle, ShelfApi};
            let Ok(req) = serde_json::from_slice::<HandleReq>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    br#"{"error":"invalid_json"}"#,
                );
                return;
            };
            let res = if let Some(api) = runtime.shelf_api() {
                api.cancel_send(&SendHandle(req.handle))
                    .map_err(|e| e.user_message())
            } else {
                Err("Slipstream is still starting. Try again in a moment".into())
            };
            match res {
                Ok(()) => write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    br#"{"ok":true}"#,
                ),
                Err(msg) => {
                    let out = serde_json::json!({ "error": msg }).to_string();
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json; charset=utf-8",
                        out.as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/install") => match crate::install::install(false, runtime.lan_port) {
            Ok(warning) => {
                let mut snap =
                    serde_json::to_value(runtime.settings_snapshot()).unwrap_or_default();
                if let Some(warning) = warning {
                    snap["firewall_warning"] = serde_json::Value::String(warning);
                }
                let out = snap.to_string().into_bytes();
                write_response(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    &out,
                );
            }
            Err(e) => {
                let err = serde_json::json!({ "error": plain(&e) }).to_string();
                write_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    err.as_bytes(),
                );
            }
        },
        _ => {
            write_response(
                &mut stream,
                "404 Not Found",
                "application/json; charset=utf-8",
                br#"{"error":"not_found"}"#,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_start_writes_a_new_private_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = token_file(&dir.path().join("config.json"));
        assert_eq!(file, dir.path().join("api-token"));
        let first = start(0, &file).unwrap().token.clone();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
        assert_eq!(first.len(), 64);
        let second = start(0, &file).unwrap().token.clone();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), second);
        assert_ne!(first, second);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        assert!(token_matches(Some(&second), &second));
        assert!(!token_matches(Some(&first), &second));
        assert!(!token_matches(Some(&second[..63]), &second));
        assert!(!token_matches(Some(""), &second));
        assert!(!token_matches(None, &second));
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn shelf_settings_are_local_and_persist() {
        use serde_json::{json, Value};

        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.json");
        std::fs::write(
            &config,
            json!({
                "key": cloudwind_core::LibraryKey::generate().to_base64(),
                "library": d.path().join("photos"),
            })
            .to_string(),
        )
        .unwrap();
        let (old_config, _) = crate::load(&config).unwrap();
        assert_eq!(
            old_config.shelf,
            cloudwind_shelf_core::ShelfSettings::default()
        );
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let runtime = Arc::new(Runtime::new(
            Some(config.clone()),
            d.path().join("received"),
            86_400,
            0,
            0,
            String::new(),
            None,
            String::new(),
        ));
        let rejected = serde_json::from_value(json!({"shelf": {"hotkey": "Alt+K"}})).unwrap();
        let error = runtime.update_settings_checked(rejected, |_| anyhow::bail!("shortcut in use"));
        assert!(error.is_err());
        assert_eq!(runtime.shelf_settings().hotkey, old_config.shelf.hotkey);
        assert_eq!(
            crate::load(&config).unwrap().0.shelf.hotkey,
            old_config.shelf.hotkey
        );
        let server = start_open().unwrap();
        let base = format!("http://{}", server.addr());
        let serve_runtime = runtime.clone();
        let serve_server = server.clone();
        let worker = std::thread::spawn(move || serve(serve_runtime, drops, serve_server));
        let settings_url = format!("{base}/api/settings");
        let get = |url| ureq::get(url).call().unwrap().into_json::<Value>().unwrap();
        let patch = || ureq::post(&settings_url);

        assert_eq!(get(&settings_url)["shelf"]["hover_open_enabled"], true);
        assert_eq!(get(&settings_url)["shelf"]["card_size"], "default");
        assert_eq!(get(&settings_url)["shelf"]["show_previews"], true);
        assert_eq!(
            get(&settings_url)["shelf"]["hover_open_delay_ms"],
            cloudwind_shelf_core::DEFAULT_HOVER_OPEN_DELAY_MS
        );
        let forbidden = ureq::post(&settings_url)
            .set("Origin", "https://remote.example")
            .send_json(json!({"shelf": {"enabled": false}}));
        assert!(matches!(forbidden, Err(ureq::Error::Status(403, _))));
        let invalid = patch().send_json(json!({"shelf": {"hotkey": "No such key"}}));
        assert!(matches!(invalid, Err(ureq::Error::Status(400, _))));
        let updated = patch()
            .send_json(json!({
                "quick_send_ttl_secs": 3600,
                "shelf": {
                    "hotkey": "Alt+Space", "hot_zone_edge": "left",
                    "hover_open_enabled": false, "hover_open_delay_ms": 50,
                    "retention": {"clipboard_max_items": 42}, "card_size": "large",
                    "show_previews": false,
                    "style": "floating", "appearance": "system", "shelf_size": "extra_large",
                }
            }))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(updated["shelf"]["hot_zone_edge"], "left");
        assert_eq!(updated["shelf"]["card_size"], "large");
        assert_eq!(updated["shelf"]["show_previews"], false);
        assert_eq!(updated["shelf"]["style"], "floating");
        assert_eq!(updated["shelf"]["appearance"], "system");
        assert_eq!(updated["shelf"]["shelf_size"], "extra_large");
        assert_eq!(updated["shelf"]["hover_open_enabled"], false);
        assert_eq!(updated["shelf"]["hover_open_delay_ms"], 50);
        assert_eq!(updated["shelf"]["retention"]["clipboard_max_items"], 42);
        assert_eq!(updated["shelf"]["retention"]["quick_send_ttl_secs"], 3600);
        assert_eq!(
            updated["shelf"]["retention"]["clipboard_max_age_secs"],
            15 * 86_400
        );
        let reloaded = crate::load(&config).unwrap().0.shelf;
        assert!(!reloaded.hover_open_enabled);
        assert_eq!(reloaded.card_size, cloudwind_shelf_core::CardSize::Large);
        assert!(!reloaded.show_previews);
        assert_eq!(reloaded.style, cloudwind_shelf_core::ShelfStyle::Floating);
        assert_eq!(
            reloaded.appearance,
            cloudwind_shelf_core::ShelfAppearance::System
        );
        assert_eq!(
            reloaded.shelf_size,
            cloudwind_shelf_core::ShelfSize::ExtraLarge
        );
        assert_eq!(reloaded.hover_open_delay_ms, 50);
        assert_eq!(reloaded.position, cloudwind_shelf_core::ShelfEdge::Top);
        let moved = patch()
            .send_json(json!({"shelf": {"position": "right"}}))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(moved["shelf"]["position"], "right");
        assert_eq!(moved["shelf"]["hot_zone_edge"], "right");
        assert!(patch()
            .send_json(json!({"shelf": {"position": "middle"}}))
            .is_err());
        // Card size API accepts all three sizes plus legacy "compact"/"medium" (mapped to Default),
        // and rejects unknown values with 400.
        let compact = patch()
            .send_json(json!({"shelf": {"card_size": "compact"}}))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(compact["shelf"]["card_size"], "default");
        assert_eq!(
            crate::load(&config).unwrap().0.shelf.card_size,
            cloudwind_shelf_core::CardSize::Default
        );
        let legacy_medium = patch()
            .send_json(json!({"shelf": {"card_size": "medium"}}))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(legacy_medium["shelf"]["card_size"], "default");
        assert_eq!(
            crate::load(&config).unwrap().0.shelf.card_size,
            cloudwind_shelf_core::CardSize::Default
        );
        let bad_size = patch().send_json(json!({"shelf": {"card_size": "huge"}}));
        assert!(matches!(bad_size, Err(ureq::Error::Status(400, _))));
        assert_eq!(
            crate::load(&config).unwrap().0.shelf.position,
            cloudwind_shelf_core::ShelfEdge::Right
        );
        let clamped_high = patch()
            .send_json(json!({"shelf": {"hover_open_enabled": true, "hover_open_delay_ms": 5000}}))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(clamped_high["shelf"]["hover_open_enabled"], true);
        assert_eq!(
            clamped_high["shelf"]["hover_open_delay_ms"],
            cloudwind_shelf_core::MAX_HOVER_OPEN_DELAY_MS
        );

        let (stored, _) = crate::load(&config).unwrap();
        assert_eq!(stored.shelf.hotkey, "Alt+Space");
        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    /// The port is open to every account on the computer and answers one connection at a time, so a
    /// request that never ends must not be waited for, nor kept in memory.
    #[test]
    fn a_request_that_never_ends_is_given_up() {
        let d = tempfile::tempdir().unwrap();
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let rt = Arc::new(Runtime::new(
            None,
            d.path().join("recv"),
            86_400,
            47615,
            47616,
            "deadbeef".repeat(8),
            None,
            "http://127.0.0.1:0".into(),
        ));
        let server = start(0, &d.path().join("api-token")).unwrap();
        let addr = server.addr();
        // A byte now and then, and as fast as possible: neither ever sends a newline.
        for (chunk, pause) in [(1, 500), (64 * 1024, 0)] {
            let sender = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                let (bytes, began, mut sent) = (vec![b'a'; chunk], std::time::Instant::now(), 0);
                while began.elapsed() < Duration::from_secs(12) && stream.write_all(&bytes).is_ok() {
                    sent += bytes.len();
                    std::thread::sleep(Duration::from_millis(pause));
                }
                sent
            });
            let (stream, _) = server.listener.accept().unwrap();
            let began = std::time::Instant::now();
            handle_conn(stream, &rt, &drops, &server.token);
            assert!(began.elapsed() < Duration::from_secs(8), "held for {:?}", began.elapsed());
            let sent = sender.join().unwrap();
            assert!(sent < 64 * 1024 * 1024, "took in {sent} bytes");
        }
    }

    #[test]
    fn serves_status_settings_drops_and_pair_code() {
        let d = tempfile::tempdir().unwrap();
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let recv = d.path().join("Downloads").join("Cloudwind");
        let rt = Arc::new(Runtime::new(
            None,
            recv.clone(),
            86_400,
            47615,
            47616,
            "deadbeef".repeat(8),
            Some("cloudwind://pair/testpayload".into()),
            "http://127.0.0.1:0".into(),
        ));
        rt.record_drop("IMG_0001.jpg", true);

        // Seed one Quick Send item.
        let tmp = d.path().join("q.tmp");
        std::fs::write(&tmp, b"quick bytes").unwrap();
        let q_item = drops
            .place(
                &recv,
                &tmp,
                "invoice.pdf",
                crate::drops::DropMode::Quick,
                "direct",
                None,
                "11",
            )
            .unwrap();

        let token_file = d.path().join("api-token");
        let server = start(0, &token_file).unwrap();
        let addr = server.addr();
        for token in [None, Some("0".repeat(64))] {
            let rt = rt.clone();
            let drops = drops.clone();
            let server = server.clone();
            let refused = std::thread::spawn(move || {
                let mut request = ureq::get(&format!("http://{addr}/api/drops"));
                if let Some(token) = token {
                    request = request.set("X-Slipstream-Token", &token);
                }
                request.call()
            });
            let (stream, _) = server.listener.accept().unwrap();
            handle_conn(stream, &rt, &drops, &server.token);
            assert!(matches!(
                refused.join().unwrap(),
                Err(ureq::Error::Status(401, _))
            ));
        }
        let ureq = ureq::AgentBuilder::new()
            .middleware({
                let token = server.token.clone();
                move |request: ureq::Request, next: ureq::MiddlewareNext<'_>| {
                    next.handle(request.set("X-Slipstream-Token", &token))
                }
            })
            .build();
        let rt2 = rt.clone();
        let dr2 = drops.clone();
        let srv2 = server.clone();
        std::thread::spawn(move || serve(rt2, dr2, srv2));

        let base = format!("http://{addr}");
        let root = ureq.get(&format!("{base}/")).call().unwrap();
        assert_eq!(root.content_type(), "text/plain");
        assert!(root.into_string().unwrap().contains("desktop app"));
        assert!(matches!(
            ureq.get(&format!("{base}/index.html")).call(),
            Err(ureq::Error::Status(404, _))
        ));

        let status: serde_json::Value = ureq.get(&format!("{base}/api/status"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(status["quick_send_count"], 1);
        assert_eq!(status["recent"][0]["message"], "Quick Send / IMG_0001.jpg");

        // Drops API: list -> save -> keeps the drop in place in the unified folder (no Temp subdir, no duplicate).
        let listed: serde_json::Value = ureq.get(&format!("{base}/api/drops"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(listed["quick"].as_array().unwrap().len(), 1);
        assert_eq!(listed["saved"].as_array().unwrap().len(), 0);

        let after_save: serde_json::Value = ureq.post(&format!("{base}/api/drops/save"))
            .send_json(serde_json::json!({ "id": q_item.id }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(after_save["quick"].as_array().unwrap().len(), 0);
        assert_eq!(after_save["saved"].as_array().unwrap().len(), 1);
        assert!(recv.join("invoice.pdf").exists());
        assert!(!recv.join("Temp").exists());

        let settings: serde_json::Value = ureq.get(&format!("{base}/api/settings"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(settings["quick_send_ttl_secs"], 86_400);

        let updated: serde_json::Value = ureq.post(&format!("{base}/api/settings"))
            .send_json(
                serde_json::json!({ "sync_interval_secs": 120, "quick_send_ttl_secs": 43_200 }),
            )
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(updated["quick_send_ttl_secs"], 43_200);
        assert_eq!(rt.quick_send_ttl_secs(), 43_200);

        let pair = ureq.get(&format!("{base}/api/pair")).call();
        assert!(matches!(pair, Err(ureq::Error::Status(404, _))));

        let bad_origin = ureq.post(&format!("{base}/api/settings"))
            .set("Origin", "https://evil.example")
            .call();
        assert!(matches!(bad_origin, Err(ureq::Error::Status(403, _))));
        // With no browser page left, even a localhost Origin (another local web app) is refused.
        let local_page = ureq.get(&format!("{base}/api/settings"))
            .set("Origin", &base)
            .call();
        assert!(matches!(local_page, Err(ureq::Error::Status(403, _))));
        let rebinding = ureq.get(&format!("{base}/api/status"))
            .set("Host", "attacker.example")
            .call();
        assert!(matches!(rebinding, Err(ureq::Error::Status(403, _))));

        rt.request_shutdown();
        server.unblock();
    }

    #[test]
    fn devices_endpoint_and_identity_settings_persist() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "key": cloudwind_core::LibraryKey::generate().to_base64(),
                "library": d.path().join("photos"),
                // Retired setting from the web dashboard: still loads, dropped on the next save.
                "theme": "dark",
            })
            .to_string(),
        )
        .unwrap();
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let rt = Arc::new(Runtime::new(
            Some(config.clone()),
            d.path().join("received"),
            86_400,
            47615,
            47616,
            "abcd".repeat(16),
            Some("cloudwind://pair/test".into()),
            "http://127.0.0.1:0".into(),
        ));
        let server = start_open().unwrap();
        let base = format!("http://{}", server.addr());
        let (rt2, dr2, srv2) = (rt.clone(), drops.clone(), server.clone());
        let worker = std::thread::spawn(move || serve(rt2, dr2, srv2));

        // Update device_name via /api/settings; an old client's retired `theme` is ignored.
        let updated: serde_json::Value = ureq::post(&format!("{base}/api/settings"))
            .send_json(serde_json::json!({ "device_name": "Studio Workstation", "theme": "neon" }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(updated["device_name"], "Studio Workstation");
        assert!(updated.get("theme").is_none());

        let bad_origin = ureq::get(&format!("{base}/api/devices"))
            .set("Origin", "https://evil.example")
            .call();
        assert!(matches!(bad_origin, Err(ureq::Error::Status(403, _))));

        // GET /api/devices reflects custom PC name and paired phone metadata
        let devices: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(devices["this_pc"]["name"], "Studio Workstation");
        assert_eq!(devices["phone"]["id"], "cloudwind-phone");
        assert_eq!(devices["phone"]["name"], "Your phone");
        assert_eq!(devices["phone"]["paired"], true);

        // Reloading config from disk preserves device_name; the retired theme key is gone.
        let (reloaded, _) = crate::load(&config).unwrap();
        assert_eq!(reloaded.device_name.as_deref(), Some("Studio Workstation"));
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert!(saved.get("theme").is_none());

        // Attach paired_devices store and test unpair endpoints + origin guards
        let pd = Arc::new(crate::paired_devices::PairedDevices::load(d.path(), None).unwrap());
        let (dev, tok) = pd
            .insert_device(Some("Pixel 9"), crate::paired_devices::now_secs())
            .unwrap();
        rt.set_paired_devices(pd.clone());

        let with_phone: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(with_phone["phone"]["unpair_supported"], true);
        assert_eq!(with_phone["paired_phones"].as_array().unwrap().len(), 1);
        assert_eq!(with_phone["paired_phones"][0]["name"], "Pixel 9");

        let bad_unpair_origin = ureq::post(&format!("{base}/api/devices/phones/{}/unpair", dev.id))
            .set("Origin", "https://evil.example")
            .call();
        assert!(matches!(
            bad_unpair_origin,
            Err(ureq::Error::Status(403, _))
        ));

        let unpaired: serde_json::Value =
            ureq::post(&format!("{base}/api/devices/phones/{}/unpair", dev.id))
                .call()
                .unwrap()
                .into_json()
                .unwrap();
        assert!(unpaired["paired_phones"].as_array().unwrap().is_empty());
        assert_eq!(
            pd.authenticate(&tok, "legacy", crate::paired_devices::now_secs()),
            crate::paired_devices::AuthOutcome::Revoked
        );

        rt.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn send_endpoint_enqueues_to_phone_outbox_and_enforces_local_origin() {
        let d = tempfile::tempdir().unwrap();
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let rt = Arc::new(Runtime::new(
            None,
            d.path().join("received"),
            86_400,
            47615,
            47616,
            "abcd".repeat(16),
            Some("cloudwind://pair/test".into()),
            "http://127.0.0.1:0".into(),
        ));
        let outbox = Arc::new(crate::outbox::Outbox::open(d.path()).unwrap());
        outbox.record_seen(crate::outbox::now_secs());
        let _ = rt.outbox.set(outbox);

        let server = start_open().unwrap();
        let base = format!("http://{}", server.addr());
        let (rt2, dr2, srv2) = (rt.clone(), drops.clone(), server.clone());
        let worker = std::thread::spawn(move || serve(rt2, dr2, srv2));

        // Remote origin rejected
        let blocked = ureq::post(&format!("{base}/api/send"))
            .set("Origin", "https://remote.example")
            .send_json(serde_json::json!({ "device_id": "cloudwind-phone", "text": "hello" }));
        assert!(matches!(blocked, Err(ureq::Error::Status(403, _))));

        // Empty payload rejected
        let empty = ureq::post(&format!("{base}/api/send"))
            .send_json(serde_json::json!({ "device_id": "cloudwind-phone" }));
        assert!(matches!(empty, Err(ureq::Error::Status(400, _))));

        // Send a file and a URL to paired phone
        let sample = d.path().join("report.pdf");
        std::fs::write(&sample, b"%PDF-1.7 sample").unwrap();
        let sent: serde_json::Value = ureq::post(&format!("{base}/api/send"))
            .send_json(serde_json::json!({
                "device_id": "cloudwind-phone",
                "files": [sample.display().to_string()],
                "text": "https://example.com/docs"
            }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(sent["ok"], true);
        assert!(sent["handle"].as_str().unwrap().starts_with("outbox:"));

        // /api/outbox lists both items, and /api/devices marks phone online & sendable
        let devices: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(devices["phone"]["online"], true);
        assert_eq!(devices["phone"]["can_send"], true);

        let queued: serde_json::Value = ureq::get(&format!("{base}/api/outbox"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(queued.as_array().unwrap().len(), 2);

        // Cancel both items via /api/outbox/<id>/cancel
        for entry in queued.as_array().unwrap() {
            let id = entry["id"].as_str().unwrap();
            let resp = ureq::post(&format!("{base}/api/outbox/{id}/cancel"))
                .call()
                .unwrap();
            assert_eq!(resp.status(), 204);
        }
        let after: serde_json::Value = ureq::get(&format!("{base}/api/outbox"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert!(after.as_array().unwrap().is_empty());

        assert!(matches!(
            ureq::get(&format!("{base}/api/send/transfers")).call(),
            Err(ureq::Error::Status(404, _))
        ));

        rt.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }
}
