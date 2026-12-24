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
    link::{Hello, PeerManager},
    members::{Kind, Member, MAX_LIST_BODY},
    pairing::{self, Device, Failure, Session, MAX_CONTROL_BODY},
    sessions::{self, ChallengeRequest, Login, MemberList},
    store::Record,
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
fn remove_failed(error: anyhow::Error) -> Failure {
    if error.is::<super::link::KeyKept>() {
        Failure::new(500, "key_kept")
    } else {
        store_unavailable()
    }
}

fn lan_json<T: DeserializeOwned>(req: &mut Request<'_>) -> Result<T, Failure> {
    bounded_json(req, MAX_CONTROL_BODY)
}

pub(super) fn bounded_json<T: DeserializeOwned>(
    req: &mut Request<'_>,
    limit: u64,
) -> Result<T, Failure> {
    let mut data = Zeroizing::new(Vec::new());
    req.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| bad_request())?;
    if data.len() as u64 > limit {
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
    pub(crate) fn mesh_session(&self, req: &Request<'_>) -> Option<Result<Member, Failure>> {
        let token = req.header("Authorization")?.strip_prefix("Bearer ")?;
        sessions::is_session(token).then(|| {
            let member = self
                .sessions
                .authorize(token, Instant::now(), &self.members)?;
            if self.members.set_aside(&member.id) {
                return Err(Failure::new(403, "account_conflict"));
            }
            Ok(member)
        })
    }

    pub(crate) fn handle_mesh(
        self: &Arc<Self>,
        lan: &crate::lan::Lan,
        route: &str,
        req: &mut Request<'_>,
    ) {
        let result = (|| {
            if req.method != "POST" {
                return Err(not_found());
            }
            match route {
                "challenge" => {
                    let source = req.peer_addr().map_err(|_| bad_request())?.ip();
                    let request: ChallengeRequest = lan_json(req)?;
                    self.sessions
                        .challenge(&request.id, source, Instant::now(), &self.members)
                        .map(|nonce| Some(json!(nonce)))
                }
                "session" => {
                    let source = req.peer_addr().map_err(|_| bad_request())?.ip();
                    let request: Login = bounded_json(req, 24 * 1024)?;
                    let (lease, member, admitted) =
                        self.sessions
                            .login(request, source, Instant::now(), &self.members)?;
                    if member.kind == Kind::Phone {
                        self.note_phone(&member.id);
                    }
                    if admitted {
                        self.membership_changed(Some(&member.id))
                            .map_err(|_| store_unavailable())?;
                    }
                    Ok(Some(json!(lease)))
                }
                "members" => {
                    let token = req
                        .header("Authorization")
                        .and_then(|value| value.strip_prefix("Bearer "))
                        .ok_or_else(|| Failure::new(401, "session_expired"))?;
                    let member = self
                        .sessions
                        .authorize(token, Instant::now(), &self.members)?;
                    if member.kind == Kind::Phone {
                        lan.finish_mesh_upgrade(self, &member.id)?;
                    }
                    let request: MemberList = bounded_json(req, MAX_LIST_BODY)?;
                    if request.members.len() > super::members::LIMIT {
                        return Err(bad_request());
                    }
                    let changed = self
                        .members
                        .merge(&member.id, &request.members)
                        .map_err(|_| store_unavailable())?;
                    let accounts_changed = self
                        .members
                        .merge_accounts(request.accounts)
                        .map_err(|_| store_unavailable())?;
                    let key_changed = self
                        .members
                        .accept_hub(&member.id, request.hub)
                        .map_err(|_| store_unavailable())?;
                    if !changed.is_empty() || accounts_changed || key_changed {
                        self.membership_changed(Some(&member.id))
                            .map_err(|_| store_unavailable())?;
                    }
                    Ok(Some(json!(MemberList::for_device(
                        &self.members,
                        &member.id,
                        self.members.list()
                    ))))
                }
                "upgrade" => lan.mesh_upgrade(self, req).map(Some),
                _ => Err(not_found()),
            }
        })();
        reply(req, result);
    }

    pub(crate) fn mesh_phone_join(
        self: &Arc<Self>,
        key: String,
        os: String,
        name: String,
        push: Option<crate::paired_devices::PushRegistration>,
        list: &[Member],
        legacy: Option<&str>,
        accounts: super::members::Accounts,
    ) -> Result<Value, Failure> {
        let id = super::members::key_id(Kind::Phone, &key)
            .ok_or_else(|| Failure::new(400, "invalid_member"))?;
        if self.members.pairing_conflicts(&accounts, list, &id) {
            return Err(Failure::new(409, "account_conflict"));
        }
        let member = self
            .members
            .join_phone(key, os, name, push, list, legacy)
            .map_err(|_| Failure::new(400, "invalid_member"))?;
        self.members
            .merge_accounts(accounts)
            .map_err(|_| store_unavailable())?;
        self.membership_changed(None)
            .map_err(|_| store_unavailable())?;
        Ok(
            json!({ "v": 1, "member": member, "members": self.members.list(),
            "accounts": self.members.accounts(), "hub": self.members.hub_for(&id) }),
        )
    }

    pub(crate) fn mesh_phone_push(
        self: &Arc<Self>,
        id: &str,
        push: Option<crate::paired_devices::PushRegistration>,
    ) -> Result<(), Failure> {
        if self
            .members
            .update_phone(id, None, Some(push))
            .map_err(|_| store_unavailable())?
        {
            self.membership_changed(None)
                .map_err(|_| store_unavailable())?;
        }
        Ok(())
    }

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
        if outbox_route == Some("/events") {
            return false;
        }
        let push_text = req.method == "POST" && path == "/lan/v1/quick";
        let push_file = req.method == "PUT" && path.starts_with("/lan/v1/file/");
        if outbox_route.is_none() && !push_text && !push_file {
            return false;
        }
        let peer = match self.mesh_session(req) {
            Some(Ok(peer)) if peer.kind == Kind::Computer => peer,
            Some(Err(error)) => {
                reply::<Value>(req, Err(error));
                return true;
            }
            _ => return false,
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
            let (status, body) = lan.handle_quick(&id, Some(&peer.name.v), req);
            req.respond_json(status, &body);
        } else if crate::lan::parse_query(query)
            .iter()
            .find(|(key, _)| key == "delivery")
            .is_some_and(|(_, mode)| mode == "quick")
        {
            let sha = path.trim_start_matches("/lan/v1/file/");
            let (status, body) = lan.handle_put(&id, Some(&peer.name.v), req, sha, query);
            req.respond_json(status, &body);
        } else {
            reply::<Value>(req, Err(not_found()));
        }
        if let Some(record) = self.store.get(&peer.id) {
            self.contact(&record, None, None, true);
        }
        true
    }

    pub(crate) fn handle_lan(self: &Arc<Self>, route: &str, req: &mut Request<'_>) {
        let member = match self
            .mesh_session(req)
            .unwrap_or_else(|| Err(Failure::new(401, "session_expired")))
        {
            Ok(member) => member,
            Err(error) => {
                reply::<Value>(req, Err(error));
                return;
            }
        };
        // A file of a collection names its item, or answers the `want` of a library push. Clip
        // feed files always carry their `seq`.
        let has = |name: &str| req.query.split('&').any(|pair| pair.starts_with(name));
        let collection_blob = if req.method == "PUT" {
            !has("seq=")
        } else {
            has("item=")
        };
        if member.kind == Kind::Phone
            && !(route == "library" || route.starts_with("blob/") && collection_blob)
        {
            reply::<Value>(req, Err(Failure::new(403, "permission_denied")));
            return;
        }
        let peer = self
            .store
            .get(&member.id)
            .unwrap_or_else(|| Record::for_member(&member));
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
            (_, _) if matches!(route, "feed" | "library") || route.starts_with("blob/") => {
                let settings = self.settings();
                let collections = settings.collections && peer.sync_collections;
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
                if member.kind == Kind::Phone {
                    self.note_phone(&member.id);
                } else {
                    self.contact(&peer, None, None, true);
                }
                let mut context = peer.peer(settings.enabled);
                context.sync_collections &= settings.collections;
                if !self.feed.handle(&context, route, req) {
                    reply::<Value>(req, Err(not_found()));
                }
            }
            _ => reply::<Value>(req, Err(not_found())),
        }
    }

    fn snapshot(&self, runtime: &Runtime) -> Snapshot {
        let hub_online = |id: &str| {
            #[cfg(feature = "shelf")]
            if let Some(service) = runtime.cloud_backup.get() {
                return service.hub_online(id);
            }
            let _ = id;
            false
        };
        let records = self.store.list();
        let mut peers: Vec<_> = records
            .iter()
            .map(|record| {
                let mut view = json!(self.view(record));
                if self.members.set_aside(&record.id) {
                    view["state"] = json!("account_conflict");
                } else if view["state"] != "connected" && hub_online(&record.id) {
                    view["state"] = json!("online");
                }
                view
            })
            .collect();
        for member in self
            .members
            .list()
            .into_iter()
            .filter(|member| member.kind == Kind::Phone && member.live())
        {
            let seen = self.phone_seen(&member.id);
            let state = if self.members.set_aside(&member.id) {
                "account_conflict"
            } else if crate::paired_devices::now_secs().saturating_sub(seen)
                < crate::paired_devices::ONLINE_SECS
            {
                "connected"
            } else if hub_online(&member.id) {
                "online"
            } else {
                "offline"
            };
            peers.push(json!({
                "id": member.id, "name": member.name.v, "kind": member.kind, "os": member.os,
                "state": state, "last_seen": seen, "legacy": false
            }));
        }
        if let Some(phones) = runtime.paired_devices() {
            let now = crate::paired_devices::now_secs();
            for phone in phones
                .list()
                .into_iter()
                .filter(|phone| self.members.upgrade(&phone.id).is_none())
            {
                peers.push(json!({
                    "id": phone.id, "name": phone.display_name(), "kind": "phone", "os": "other",
                    "state": if phone.is_online(now) { "connected" } else { "offline" },
                    "last_seen": phone.last_seen.unwrap_or(0), "legacy": true
                }));
            }
        }
        let availability = if self.discovery.lock().unwrap().available() {
            "on"
        } else {
            "unavailable"
        };
        Snapshot {
            this: self.device(),
            discovery: availability,
            settings: self.settings(),
            peers,
        }
    }
}

#[derive(Serialize)]
struct Snapshot {
    this: Device,
    discovery: &'static str,
    settings: DeviceSyncSettings,
    peers: Vec<Value>,
}

fn remote_ip(req: &Request<'_>) -> Option<Ipv4Addr> {
    match req.peer_addr().ok()? {
        SocketAddr::V4(addr) => Some(*addr.ip()),
        SocketAddr::V6(addr) => addr.ip().to_ipv4_mapped(),
    }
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
    manager.add.tick(manager);
    match (method, route) {
        ("POST", "/add/open") => {
            #[derive(Deserialize, Default)]
            struct Open {
                #[serde(default)]
                fresh: bool,
            }
            let open: Open = if body.is_empty() {
                Open::default()
            } else {
                parse(body)?
            };
            manager.add.open(manager, open.fresh).map(encoded)
        }
        ("GET", "/add") => manager
            .add
            .status(manager)
            .map(encoded)
            .ok_or_else(not_found),
        ("POST", "/add/close") => {
            manager.add.close(manager);
            Ok(None)
        }
        ("POST", "/add/enter") => {
            #[derive(Deserialize)]
            struct Enter {
                code: Zeroizing<String>,
                address: Option<String>,
            }
            let request: Enter = parse(body)?;
            let address = request
                .address
                .as_deref()
                .map(|value| pair_address(value, crate::lan::DEFAULT_PORT).ok_or_else(bad_request))
                .transpose()?;
            manager
                .add
                .enter(manager, &request.code, address)
                .map(encoded)
        }
        ("POST", "/add/join") => {
            let request: Session = parse(body)?;
            let (id, off_network) = manager.add.finish(manager, &request.session)?;
            let record = manager.store.get(&id).ok_or_else(not_found)?;
            Ok(encoded(json!({
                "peer": manager.view(&record),
                "off_network": off_network && !manager.members.cloud_with(&id),
            })))
        }
        ("POST", "/add/cancel") => {
            manager.add.cancel();
            Ok(None)
        }
        ("GET", "") => Ok(encoded(manager.snapshot(runtime))),
        ("POST", "/settings") => {
            runtime
                .update_settings(SettingsPatch {
                    shelf: Some(ShelfSettingsPatch::for_device_sync(parse(body)?)),
                    ..Default::default()
                })
                .map_err(|_| Failure::new(400, "invalid_settings"))?;
            Ok(encoded(manager.settings()))
        }
        ("POST", path) => {
            let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
            match parts.as_slice() {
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
                [id, "remove" | "unpair"] => {
                    if *id == manager.members.key.id {
                        return Err(bad_request());
                    }
                    if !manager.remove_member(id).map_err(remove_failed)? {
                        let phones = runtime.paired_devices().ok_or_else(not_found)?;
                        if !phones.revoke(id).map_err(|_| store_unavailable())? {
                            return Err(not_found());
                        }
                    }
                    Ok(encoded(manager.snapshot(runtime)))
                }
                ["leave"] => {
                    manager
                        .remove_member(&manager.members.key.id)
                        .map_err(|_| store_unavailable())?;
                    Ok(encoded(manager.snapshot(runtime)))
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
