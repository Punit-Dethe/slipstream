use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    sync::Arc,
    time::Instant,
};

use cloudwind_shelf_core::DeviceSyncSettings;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::{
    lan_http::Request,
    runtime::{Runtime, SettingsPatch, ShelfSettingsPatch},
};

use super::{
    link::{Hello, PeerManager, View},
    pairing::{
        self, Confirm, Device, Exchange, Failure, IncomingPair, Session, Start, MAX_CONTROL_BODY,
    },
    store::{Auth, Record},
    PROTOCOL,
};

#[derive(Deserialize, Default)]
pub(crate) struct DeviceSyncPatch {
    enabled: Option<bool>,
    write_clipboard: Option<bool>,
    text: Option<bool>,
    links: Option<bool>,
    images: Option<bool>,
    files: Option<bool>,
    collections: Option<bool>,
    max_file_mb: Option<u32>,
}

impl DeviceSyncPatch {
    pub(crate) fn apply(self, settings: &mut DeviceSyncSettings) -> anyhow::Result<()> {
        if let Some(max) = self.max_file_mb {
            anyhow::ensure!(
                (DeviceSyncSettings::MIN_FILE_MB..=DeviceSyncSettings::MAX_FILE_MB).contains(&max),
                "max_file_mb must be between 1 and 4096"
            );
            settings.max_file_mb = max;
        }
        for (value, target) in [
            (self.enabled, &mut settings.enabled),
            (self.write_clipboard, &mut settings.write_clipboard),
            (self.text, &mut settings.text),
            (self.links, &mut settings.links),
            (self.images, &mut settings.images),
            (self.files, &mut settings.files),
            (self.collections, &mut settings.collections),
        ] {
            if let Some(value) = value {
                *target = value;
            }
        }
        Ok(())
    }
}

fn bad_request() -> Failure {
    Failure::new(400, "bad_request")
}
fn not_found() -> Failure {
    Failure::new(404, "not_found")
}
fn store_unavailable() -> Failure {
    Failure::new(500, "peer_store_unavailable")
}

fn lan_json<T: DeserializeOwned>(req: &mut Request<'_>) -> Result<T, Failure> {
    let mut data = Zeroizing::new(Vec::new());
    req.take(MAX_CONTROL_BODY + 1)
        .read_to_end(&mut data)
        .map_err(|_| bad_request())?;
    if data.len() as u64 > MAX_CONTROL_BODY {
        return Err(Failure::new(413, "payload_too_large"));
    }
    serde_json::from_slice(&data).map_err(|_| bad_request())
}

fn reply<T: Serialize>(req: &mut Request<'_>, response: Result<Option<T>, Failure>) {
    match response {
        Ok(Some(value)) => req.respond_json(200, &serde_json::to_string(&value).unwrap()),
        Ok(None) => req.respond_empty(204, &[]),
        Err(error) => {
            if error.status == 401 {
                req.close_after();
            }
            req.respond_json(error.status, &serde_json::to_string(&error).unwrap());
        }
    }
}

impl PeerManager {
    pub(crate) fn handle_quick_lan(
        &self,
        lan: &crate::lan::Lan,
        req: &mut Request<'_>,
        path: &str,
        query: &str,
        outbox: Option<&crate::outbox::Outbox>,
    ) -> bool {
        let outbox_route = path
            .strip_prefix("/lan/v1/outbox")
            .filter(|suffix| suffix.is_empty() || suffix.starts_with('/'));
        let push_text = req.method == "POST" && path == "/lan/v1/quick";
        let push_file = req.method == "PUT" && path.starts_with("/lan/v1/file/");
        if outbox_route.is_none() && !push_text && !push_file {
            return false;
        }
        let peer = match self.authorize(req) {
            Ok(peer) => peer,
            Err(error) if error.error == "device_revoked" => {
                reply::<Value>(req, Err(error));
                return true;
            }
            Err(_) => return false, // Phone authentication still owns this route.
        };
        let id = format!("peer:{}", peer.id);
        if let Some(suffix) = outbox_route {
            if let Some(outbox) = outbox {
                // Desktop receivers already have the feed listener. Keep this list immediate.
                lan.handle_outbox(outbox, &id, req, suffix, "");
            } else {
                reply::<Value>(req, Err(Failure::new(503, "outbox_unavailable")));
            }
        } else if push_text {
            let (status, body) = lan.handle_quick(&id, Some(&peer.name), req);
            req.respond_json(status, &body);
        } else if crate::lan::parse_query(query)
            .iter()
            .find(|(key, _)| key == "delivery")
            .is_some_and(|(_, mode)| mode == "quick")
        {
            let sha = path.trim_start_matches("/lan/v1/file/");
            let (status, body) = lan.handle_put(&id, Some(&peer.name), req, sha, query);
            req.respond_json(status, &body);
        } else {
            reply::<Value>(req, Err(not_found()));
        }
        self.contact(&peer, None, None, true);
        true
    }

    pub(crate) fn handle_lan(self: &Arc<Self>, route: &str, req: &mut Request<'_>) {
        if let Some(pair) = route.strip_prefix("pair/") {
            let result = if req.method == "POST" {
                self.handle_pair(pair, req)
            } else {
                Err(not_found())
            };
            reply(req, result);
            return;
        }
        let peer = match self.authorize(req) {
            Ok(peer) => peer,
            Err(error) => {
                reply::<Value>(req, Err(error));
                return;
            }
        };
        match (req.method.as_str(), route) {
            ("POST", "hello") => {
                let result = (|| {
                    let hello: Hello = lan_json(req)?;
                    if hello.v != PROTOCOL {
                        return Err(Failure::new(409, "incompatible"));
                    }
                    if hello.port == 0 {
                        return Err(bad_request());
                    }
                    let address = remote_ip(req);
                    self.contact(&peer, Some(&hello), address, true);
                    let updated = self.store.get(&peer.id).unwrap_or(peer);
                    Ok(Some(self.hello(&updated)))
                })();
                reply(req, result);
            }
            ("POST", "bye") => {
                self.bye(&peer.id);
                req.respond_empty(204, &[]);
            }
            ("POST", "unpair") => reply::<Value>(
                req,
                self.unpair(&peer, false)
                    .map(|_| None)
                    .map_err(|_| store_unavailable()),
            ),
            (_, _) if matches!(route, "feed" | "library") || route.starts_with("blob/") => {
                let settings = self.settings();
                let collections = settings.collections && peer.sync_collections;
                let collection_blob = req.query.split('&').any(|pair| pair.starts_with("item="));
                let can_send = settings.enabled && peer.allow_send;
                let can_receive = settings.enabled && peer.allow_receive;
                let allowed = match (req.method.as_str(), route) {
                    ("GET" | "POST", "library") => collections,
                    (_, "library") => false,
                    ("GET", "feed") => can_send || collections,
                    ("GET", _) if collection_blob => collections,
                    ("GET", _) => can_send,
                    ("POST", "feed") => can_receive,
                    ("PUT", _) if collection_blob => collections,
                    ("PUT" | "DELETE", _) => can_receive,
                    _ => false,
                };
                if !allowed {
                    reply::<Value>(req, Err(Failure::new(403, "permission_denied")));
                    return;
                }
                let _poll = if req.method == "GET" && route == "feed" {
                    match self.poll_slot(&peer.id) {
                        Some(slot) => Some(slot),
                        None => {
                            req.close_after();
                            reply::<Value>(req, Err(Failure::new(409, "feed_listener_busy")));
                            return;
                        }
                    }
                } else {
                    None
                };
                self.contact(&peer, None, None, true);
                let mut context = peer.peer(settings.enabled);
                context.sync_collections &= settings.collections;
                if !self.feed.handle(&context, route, req) {
                    reply::<Value>(req, Err(not_found()));
                }
            }
            _ => reply::<Value>(req, Err(not_found())),
        }
    }

    pub(super) fn authorize(&self, req: &Request<'_>) -> Result<Record, Failure> {
        let bearer = req
            .header("Authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("");
        match self.store.authenticate(bearer) {
            Auth::Peer(peer) => Ok(peer),
            Auth::Revoked => Err(Failure::new(401, "device_revoked")),
            Auth::Denied => Err(Failure::new(401, "unauthorized")),
        }
    }

    fn handle_pair(
        self: &Arc<Self>,
        route: &str,
        req: &mut Request<'_>,
    ) -> Result<Option<Value>, Failure> {
        self.expire_pair();
        match route {
            "start" => {
                let start: Start = lan_json(req)?;
                let ip = remote_ip(req).ok_or_else(bad_request)?;
                let device = self.device();
                let started =
                    self.pairing
                        .lock()
                        .unwrap()
                        .start(start, ip, &device, Instant::now())?;
                self.kick_discovery();
                self.notify_pair();
                Ok(Some(json!(started)))
            }
            "exchange" => {
                let exchange: Exchange = lan_json(req)?;
                let id = self.device().id;
                self.pairing
                    .lock()
                    .unwrap()
                    .exchange(exchange, &id)
                    .map(|reply| Some(json!(reply)))
            }
            "confirm" => {
                let confirm: Confirm = lan_json(req)?;
                let mut pairing = self.pairing.lock().unwrap();
                let had_incoming = pairing.incoming().is_some();
                let result = pairing.confirm(confirm, &self.store);
                let ended = had_incoming && pairing.incoming().is_none();
                drop(pairing);
                if ended && !matches!(&result, Ok((_, Some(_)))) {
                    self.kick_discovery();
                    self.notify_pair();
                }
                let (reply, paired) = result?;
                if let Some(record) = paired {
                    self.paired(&record);
                }
                Ok(Some(json!(reply)))
            }
            "cancel" => {
                let session: Session = lan_json(req)?;
                self.pairing
                    .lock()
                    .unwrap()
                    .cancel_incoming(&session.session);
                self.kick_discovery();
                self.notify_pair();
                Ok(None)
            }
            _ => Err(not_found()),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let records = self.store.list();
        let peers: Vec<_> = records.iter().map(|record| self.view(record)).collect();
        let discovery = self.discovery.lock().unwrap();
        let nearby: Vec<_> = discovery
            .nearby
            .values()
            .filter(|entry| !records.iter().any(|record| record.id == entry.id))
            .map(|entry| json!({ "id": entry.id, "name": entry.name, "os": entry.os }))
            .collect();
        let availability = if discovery.available() {
            "on"
        } else {
            "unavailable"
        };
        drop(discovery);
        let incoming = self.pairing.lock().unwrap().incoming();
        Snapshot {
            this: self.device(),
            discovery: availability,
            settings: self.settings(),
            nearby,
            peers,
            incoming_pair: incoming,
        }
    }
}

#[derive(Serialize)]
struct Snapshot {
    this: Device,
    discovery: &'static str,
    settings: DeviceSyncSettings,
    nearby: Vec<Value>,
    peers: Vec<View>,
    incoming_pair: Option<IncomingPair>,
}

fn remote_ip(req: &Request<'_>) -> Option<Ipv4Addr> {
    match req.peer_addr().ok()? {
        SocketAddr::V4(addr) => Some(*addr.ip()),
        SocketAddr::V6(addr) => addr.ip().to_ipv4_mapped(),
    }
}

#[derive(Deserialize)]
struct PairTarget {
    id: Option<String>,
    address: Option<String>,
}

fn pair_address(address: &str, default_port: u16) -> Option<SocketAddr> {
    let endpoint = address.parse::<SocketAddrV4>().ok().or_else(|| {
        address
            .parse::<Ipv4Addr>()
            .ok()
            .map(|ip| SocketAddrV4::new(ip, default_port))
    })?;
    (endpoint.port() != 0 && (endpoint.ip().is_private() || endpoint.ip().is_loopback()))
        .then_some(endpoint.into())
}

#[derive(Deserialize)]
struct Code {
    code: Zeroizing<String>,
}

#[derive(Deserialize)]
struct Permissions {
    allow_send: Option<bool>,
    allow_receive: Option<bool>,
    sync_collections: Option<bool>,
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body).map_err(|_| Failure::new(400, "invalid_json"))
}

fn local(
    manager: &Arc<PeerManager>,
    runtime: &Runtime,
    method: &str,
    route: &str,
    body: &[u8],
) -> Result<Option<Zeroizing<String>>, Failure> {
    fn encoded(value: impl Serialize) -> Option<Zeroizing<String>> {
        Some(Zeroizing::new(serde_json::to_string(&value).unwrap()))
    }
    manager.expire_pair();
    match (method, route) {
        ("GET", "") => {
            manager.keep_browsing();
            Ok(encoded(manager.snapshot()))
        }
        ("POST", "/settings") => {
            runtime
                .update_settings(SettingsPatch {
                    shelf: Some(ShelfSettingsPatch::for_device_sync(parse(body)?)),
                    ..Default::default()
                })
                .map_err(|_| Failure::new(400, "invalid_settings"))?;
            Ok(encoded(manager.settings()))
        }
        ("POST", "/pair") => {
            let target: PairTarget = parse(body)?;
            let (endpoints, pin) = match (target.id, target.address) {
                (Some(id), None) => {
                    if id == manager.device().id {
                        return Err(Failure::new(400, "self"));
                    }
                    let discovery = manager.discovery.lock().unwrap();
                    let nearby = discovery.nearby.get(&id).ok_or_else(pairing::unreachable)?;
                    (nearby.endpoints.clone(), Some(id))
                }
                (None, Some(address)) => (
                    vec![pair_address(&address, crate::lan::DEFAULT_PORT).ok_or_else(bad_request)?],
                    None,
                ),
                _ => return Err(bad_request()),
            };
            let started = pairing::start_outgoing(
                &manager.pairing,
                &endpoints,
                pin.as_deref(),
                &manager.device(),
                manager.port(),
            );
            manager.kick_discovery();
            started.map(|started| {
                encoded(json!({
                    "session": started.session,
                    "name": started.name,
                    "os": started.os,
                    "expires_in": started.expires_in,
                }))
            })
        }
        ("POST", path) => {
            let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
            match parts.as_slice() {
                ["pair", session, "code"] => {
                    let code: Code = parse(body)?;
                    let result = pairing::submit_code(
                        &manager.pairing,
                        &manager.store,
                        &manager.device().id,
                        session,
                        &code.code,
                    );
                    manager.kick_discovery();
                    let record = result?;
                    manager.paired(&record);
                    Ok(encoded(json!({ "peer": manager.view(&record) })))
                }
                ["pair", session, "cancel"] => {
                    pairing::cancel(&manager.pairing, session);
                    manager.kick_discovery();
                    manager.notify_pair();
                    Ok(None)
                }
                [id] if pairing::valid_hex(id, 64) => {
                    let permissions: Permissions = parse(body)?;
                    manager
                        .permissions(
                            id,
                            permissions.allow_send,
                            permissions.allow_receive,
                            permissions.sync_collections,
                        )
                        .map_err(|_| store_unavailable())?
                        .map(encoded)
                        .ok_or_else(not_found)
                }
                [id, "unpair"] => {
                    let record = manager.store.get(id).ok_or_else(not_found)?;
                    manager
                        .unpair(&record, true)
                        .map_err(|_| store_unavailable())?;
                    Ok(encoded(manager.snapshot()))
                }
                _ => Err(not_found()),
            }
        }
        _ => Err(not_found()),
    }
}

pub(crate) fn handle_local(
    stream: &mut TcpStream,
    runtime: &Runtime,
    method: &str,
    route: &str,
    body: &[u8],
) {
    let result = runtime
        .peers
        .get()
        .ok_or_else(|| Failure::new(503, "lan_unavailable"))
        .and_then(|manager| local(manager, runtime, method, route, body));
    let (status, body) = match result {
        Ok(Some(value)) => ("200 OK", value),
        Ok(None) => ("204 No Content", Zeroizing::new(String::new())),
        Err(error) => {
            let status = match error.status {
                400 => "400 Bad Request",
                403 => "403 Forbidden",
                404 => "404 Not Found",
                409 => "409 Conflict",
                410 => "410 Gone",
                429 => "429 Too Many Requests",
                503 => "503 Service Unavailable",
                _ => "500 Internal Server Error",
            };
            (
                status,
                Zeroizing::new(serde_json::to_string(&error).unwrap()),
            )
        }
    };
    crate::web::write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        body.as_bytes(),
    );
}
