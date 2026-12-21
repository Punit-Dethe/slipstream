//! Your devices on the Send page: unified computers & phones, adding a device,
//! incoming pairing code, removing/leaving, and sync settings (docs/DEVICE_GROUP.md
//! & docs/DEVICE_SYNC.md).
//!
//! Everything lives on the UI thread; requests run on short threads and post their answer back.
//! Polling only runs while the Send page is visible.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{
    api::{Api, CallError},
    send::fmt_ago,
    CloudDeviceView, ComputersState, DeviceView, DevicesState, MainWindow, NearbyComputerView,
};

const POLL_PAIRING: Duration = Duration::from_secs(1);
const POLL_IDLE: Duration = Duration::from_secs(3);
/// After an answer that a change here made outdated.
const POLL_AGAIN: Duration = Duration::from_millis(100);
const GET_TIMEOUT: Duration = Duration::from_secs(5);
/// The agent tries several addresses before it answers a pairing request.
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);

/// Phone info supplied by `/api/devices` when `/api/peers` returns 404 or no `kind` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackPhone {
    pub id: String,
    pub name: String,
    pub legacy: bool,
    pub last_seen: Option<u64>,
    pub online: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct ThisDevice {
    id: String,
    name: String,
    os: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Snapshot {
    #[serde(rename = "this")]
    this_device: ThisDevice,
    discovery: String,
    settings: SyncSettings,
    nearby: Vec<Nearby>,
    peers: Vec<PeerDevice>,
    incoming_pair: Option<Incoming>,
    cloud_devices: Vec<CloudDevice>,
}

#[derive(Deserialize, Clone)]
struct CloudDevice {
    id: String,
    revision: String,
    name: String,
    os: String,
    brings: Vec<String>,
    check: String,
    already_added: bool,
    waiting: bool,
}

#[derive(Deserialize, Clone)]
#[serde(default)]
struct SyncSettings {
    enabled: bool,
    /// Shared collections, independent of the clipboard switches below.
    collections: bool,
    write_clipboard: bool,
    text: bool,
    links: bool,
    images: bool,
    files: bool,
    max_file_mb: u32,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            collections: true,
            write_clipboard: true,
            text: true,
            links: true,
            images: true,
            files: true,
            max_file_mb: 512,
        }
    }
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Nearby {
    id: String,
    name: String,
    os: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct PeerDevice {
    id: String,
    /// `"computer"` or `"phone"`; `None` on older agents that return computers only.
    kind: Option<String>,
    name: String,
    os: String,
    state: String,
    last_seen: Option<u64>,
    legacy: bool,
    allow_send: bool,
    allow_receive: bool,
    sync_collections: bool,
    peer_accepts: bool,
    peer_sends: bool,
    peer_collections: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct JoiningDevice {
    name: String,
    os: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Incoming {
    session: String,
    name: String,
    code: String,
    expires_in: u64,
    also_joining: Vec<JoiningDevice>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PairStarted {
    session: String,
    name: String,
    expires_in: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Paired {
    peer: Nearby,
}

/// The code was right. Nothing has joined yet, so the user can see first who comes along.
#[derive(Deserialize, Default)]
#[serde(default)]
struct CodeAccepted {
    /// Only from an older agent, which joins at once.
    peer: Option<Nearby>,
    also_joining: Vec<JoiningDevice>,
}

/// What the user chose to pair with, kept to start over with a fresh code.
#[derive(Clone)]
struct Target {
    body: Value,
    name: String,
}

struct Controller {
    window: Weak<MainWindow>,
    api: Api,
    visible: Cell<bool>,
    poll: Timer,
    /// Ticks the visible countdowns; runs only while a code is on screen.
    clock: Timer,
    polling: Cell<bool>,
    /// Bumped by every change made here, so an answer read before it is not applied after it.
    revision: Cell<u64>,
    /// Bumped when a pairing attempt starts or is cancelled; late answers are ignored.
    attempt: Cell<u64>,
    target: RefCell<Option<Target>>,
    session: RefCell<Option<String>>,
    code_deadline: Cell<Option<Instant>>,
    incoming: RefCell<Option<String>>,
    incoming_deadline: Cell<Option<Instant>>,
    /// Latest successful `/api/peers` snapshot (`None` until loaded or when 404).
    last_snapshot: RefCell<Option<Snapshot>>,
    /// Fallback phone list & PC name from `/api/devices`.
    fallback_this_name: RefCell<String>,
    fallback_phones: RefCell<Vec<FallbackPhone>>,
    fallback_unpair_supported: Cell<bool>,
}

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&Controller, &MainWindow)) {
    let Some(controller) = CONTROLLER.with_borrow(Clone::clone) else {
        return;
    };
    let Some(window) = controller.window.upgrade() else {
        return;
    };
    f(&controller, &window);
}

pub fn attach(window: &MainWindow, api: Api) {
    let controller = Controller {
        window: window.as_weak(),
        api,
        visible: Cell::new(false),
        poll: Timer::default(),
        clock: Timer::default(),
        polling: Cell::new(false),
        revision: Cell::new(0),
        attempt: Cell::new(0),
        target: RefCell::new(None),
        session: RefCell::new(None),
        code_deadline: Cell::new(None),
        incoming: RefCell::new(None),
        incoming_deadline: Cell::new(None),
        last_snapshot: RefCell::new(None),
        fallback_this_name: RefCell::new(String::new()),
        fallback_phones: RefCell::new(Vec::new()),
        fallback_unpair_supported: Cell::new(false),
    };
    CONTROLLER.with_borrow_mut(|slot| *slot = Some(Rc::new(controller)));

    let s = window.global::<ComputersState>();
    s.set_this_os(current_os_name().into());
    s.set_devices(ModelRc::new(VecModel::<DeviceView>::default()));
    s.set_nearby(ModelRc::new(VecModel::<NearbyComputerView>::default()));
    s.set_cloud_devices(ModelRc::new(VecModel::<CloudDeviceView>::default()));
    s.on_decide_cloud_device(|id, revision, decision| {
        with(|c, _| {
            c.change_optional(
                "/api/peers/cloud-device".into(),
                json!({
                    "id": id.as_str(), "revision": revision.as_str(), "decision": decision.as_str(),
                }),
                |c, w, snapshot| {
                    if let Some(snapshot) = snapshot {
                        c.apply(w, snapshot);
                    }
                },
            );
        });
    });
    s.on_toggle_add(|| with(Controller::toggle_add));
    s.on_open_add(|| with(Controller::open_add));
    s.on_close_add(|| with(Controller::close_add));
    s.on_choose_add_computer(|| with(Controller::choose_add_computer));
    s.on_choose_add_phone(|| with(Controller::choose_add_phone));
    s.on_toggle_expand(|id| with(|_, w| toggle_expand(w, &id)));
    s.on_pair_nearby(|id, name| {
        with(|c, w| {
            c.start_pair(
                w,
                Target {
                    body: json!({ "id": id.as_str() }),
                    name: name.into(),
                },
            )
        });
    });
    s.on_pair_address(|address| {
        // "192.168.1.42 : 47615" is how the other computer shows it.
        let address: String = address.chars().filter(|c| !c.is_whitespace()).collect();
        if !address.is_empty() {
            let target = Target {
                body: json!({ "address": address }),
                name: address,
            };
            with(|c, w| c.start_pair(w, target));
        }
    });
    s.on_code_edited(|text| with(|c, w| c.code_edited(w, &text)));
    s.on_retry_pair(|| with(Controller::retry));
    s.on_cancel_pair(|| with(Controller::cancel_pair));
    s.on_cancel_incoming(|| with(Controller::cancel_incoming));
    s.on_set_allow(|id, key, on| {
        with(|c, _| {
            c.change(
                format!("/api/peers/{id}"),
                json!({ key.as_str(): on }),
                |_, _, _: Value| {},
            )
        });
    });
    s.on_set_option(|key, on| with(|c, _| c.save_setting(json!({ key.as_str(): on }))));
    s.on_set_max_file(|mb| with(|c, _| c.save_setting(json!({ "max_file_mb": mb }))));
    s.on_confirm_remove(|id, from_devices_api| {
        with(|c, w| c.confirm_remove(w, id, from_devices_api));
    });
    s.on_confirm_leave_group(|| with(Controller::confirm_leave));
}

/// The Send page was shown or left. Polling only runs while it is on screen.
pub fn set_visible(visible: bool) {
    with(|c, w| {
        c.visible.set(visible);
        if visible {
            c.fetch(true);
            c.sync_clock(w);
        } else {
            c.poll.stop();
            c.clock.stop();
        }
    });
}

/// One-shot fetch (used on Home/Settings so device counts stay accurate without polling).
pub fn fetch_once() {
    with(|c, _| c.fetch(false));
}

/// Feed `/api/devices` phone info for 404 and no-`kind` fallback, and this device's name.
pub fn set_devices_fallback(this_name: String, phones: Vec<FallbackPhone>, unpair_supported: bool) {
    with(|c, w| {
        *c.fallback_this_name.borrow_mut() = this_name;
        *c.fallback_phones.borrow_mut() = phones;
        c.fallback_unpair_supported.set(unpair_supported);
        c.rebuild_devices(w);
    });
}

fn toggle_expand(w: &MainWindow, id: &str) {
    let s = w.global::<ComputersState>();
    if s.get_expanded_device_id().as_str() == id {
        s.set_expanded_device_id("".into());
        if s.get_confirm_remove_id().as_str() == id {
            s.set_confirm_remove_id("".into());
        }
    } else {
        s.set_expanded_device_id(id.into());
        if s.get_confirm_remove_id().as_str() != id {
            s.set_confirm_remove_id("".into());
        }
    }
}

impl Controller {
    fn fetch(&self, keep_polling: bool) {
        if keep_polling && !self.visible.get() {
            return;
        }
        let minimized = self
            .window
            .upgrade()
            .is_some_and(|w| w.window().is_minimized());
        if minimized || self.polling.replace(true) {
            if keep_polling {
                self.schedule(POLL_IDLE);
            }
            return;
        }
        let revision = self.revision.get();
        let api = self.api.clone();
        thread::spawn(move || {
            let result: Result<Snapshot, CallError> = api.call("/api/peers", None, GET_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| {
                    c.polling.set(false);
                    c.fetched(w, revision, result, keep_polling);
                });
            });
        });
    }

    fn schedule(&self, delay: Duration) {
        if self.visible.get() {
            self.poll
                .start(TimerMode::SingleShot, delay, || with(|c, _| c.fetch(true)));
        }
    }

    fn fetched(
        &self,
        w: &MainWindow,
        revision: u64,
        result: Result<Snapshot, CallError>,
        keep_polling: bool,
    ) {
        let s = w.global::<ComputersState>();
        if revision != self.revision.get() {
            if keep_polling {
                self.schedule(POLL_AGAIN);
            }
            return;
        }
        match result {
            Ok(data) => self.apply(w, data),
            // An agent without this feature. Keep showing phones from `/api/devices`.
            Err(CallError::Status { code: 404, .. }) => {
                *self.last_snapshot.borrow_mut() = None;
                s.set_available(false);
                self.clear_incoming(&s);
                self.rebuild_devices(w);
                return;
            }
            Err(_) => {}
        }
        if keep_polling {
            let pairing = s.get_step() != "" || self.incoming.borrow().is_some();
            self.schedule(if pairing { POLL_PAIRING } else { POLL_IDLE });
        }
    }

    fn apply(&self, w: &MainWindow, data: Snapshot) {
        let s = w.global::<ComputersState>();
        s.set_available(true);
        s.set_can_search(data.discovery != "unavailable");
        update_rows(
            &s.get_cloud_devices(),
            data.cloud_devices
                .iter()
                .map(|card| CloudDeviceView {
                    id: card.id.clone().into(),
                    revision: card.revision.clone().into(),
                    name: card.name.clone().into(),
                    os: card.os.clone().into(),
                    brings: card.brings.join(", ").into(),
                    check: card.check.clone().into(),
                    already_added: card.already_added,
                    waiting: card.waiting,
                })
                .collect(),
        );
        apply_settings(&s, &data.settings);
        update_rows(
            &s.get_nearby(),
            data.nearby.iter().map(nearby_view).collect(),
        );

        match data.incoming_pair.clone() {
            Some(incoming) => {
                let deadline = Instant::now() + Duration::from_secs(incoming.expires_in);
                // Whole seconds arrive here; don't let them make the countdown stutter.
                let steady = self.incoming.borrow().as_deref() == Some(&incoming.session)
                    && self.incoming_deadline.get().is_some_and(|old| {
                        old.max(deadline) - old.min(deadline) < Duration::from_secs(2)
                    });
                if !steady {
                    self.incoming_deadline.set(Some(deadline));
                }
                s.set_incoming_name(device_display_name(&incoming.name, "computer").into());
                s.set_incoming_code(group_code(&incoming.code).into());
                s.set_incoming_also_joining(format_also_joining(&incoming.also_joining).into());
                self.incoming.replace(Some(incoming.session));
            }
            None => self.clear_incoming(&s),
        }

        *self.last_snapshot.borrow_mut() = Some(data);
        self.rebuild_devices(w);
        self.sync_clock(w);
    }

    fn rebuild_devices(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let snap = self.last_snapshot.borrow();
        let fallback_phones = self.fallback_phones.borrow();
        let fallback_name = self.fallback_this_name.borrow();
        let fallback_unpair = self.fallback_unpair_supported.get();

        let built = build_device_list(
            snap.as_ref(),
            &fallback_name,
            &fallback_phones,
            fallback_unpair,
            now,
        );

        s.set_this_name(built.this_name.into());
        s.set_this_os(built.this_os.into());
        s.set_can_leave(built.can_leave);
        if !built.can_leave {
            s.set_confirm_leave(false);
        }
        s.set_has_other_computers(built.has_other_computers);
        s.set_syncs_collections(built.syncs_collections);
        s.set_connected_count(built.connected_count as i32);

        let expanded = s.get_expanded_device_id().to_string();
        if !expanded.is_empty()
            && !built
                .devices
                .iter()
                .any(|d| d.id.as_str() == expanded && d.kind == "computer")
        {
            s.set_expanded_device_id("".into());
        }
        let confirm = s.get_confirm_remove_id().to_string();
        if !confirm.is_empty() && !built.devices.iter().any(|d| d.id.as_str() == confirm) {
            s.set_confirm_remove_id("".into());
        }

        update_rows(&s.get_devices(), built.devices);
    }

    fn clear_incoming(&self, s: &ComputersState) {
        self.incoming.replace(None);
        self.incoming_deadline.set(None);
        s.set_incoming_code("".into());
        s.set_incoming_also_joining("".into());
    }

    fn sync_clock(&self, w: &MainWindow) {
        self.tick(w);
        let counting = self.code_deadline.get().is_some() || self.incoming_deadline.get().is_some();
        if !counting || !self.visible.get() {
            self.clock.stop();
        } else if !self.clock.running() {
            self.clock
                .start(TimerMode::Repeated, Duration::from_secs(1), || {
                    with(Controller::sync_clock);
                });
        }
    }

    fn tick(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        let left = |deadline: Instant| deadline.saturating_duration_since(Instant::now());
        if let Some(deadline) = self.incoming_deadline.get() {
            if left(deadline).is_zero() {
                self.clear_incoming(&s);
            } else {
                s.set_incoming_countdown(countdown(left(deadline)).into());
            }
        }
        if let Some(deadline) = self.code_deadline.get() {
            if left(deadline).is_zero() && !s.get_pair_busy() {
                self.end_session(&s, EXPIRED);
            } else {
                s.set_pair_countdown(countdown(left(deadline)).into());
            }
        }
    }

    /// Run a change on the agent, then `done` with its answer. Errors become a notification, and
    /// the next poll puts the switches back to what the agent has.
    fn change<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        path: String,
        body: Value,
        done: impl FnOnce(&Controller, &MainWindow, T) + Send + 'static,
    ) {
        self.revision.set(self.revision.get() + 1);
        let api = self.api.clone();
        thread::spawn(move || {
            let result = api.call(&path, Some(&body), GET_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| {
                    c.revision.set(c.revision.get() + 1);
                    match result {
                        Ok(value) => done(c, w, value),
                        Err(_) => {
                            crate::notifications::show(&c.window, "Couldn't save the change", true);
                        }
                    }
                    c.fetch(c.visible.get());
                });
            });
        });
    }

    /// POST a change that may reply with a `Snapshot` JSON object or an empty `204` body.
    fn change_optional(
        &self,
        path: String,
        body: Value,
        done: impl FnOnce(&Controller, &MainWindow, Option<Snapshot>) + Send + 'static,
    ) {
        self.revision.set(self.revision.get() + 1);
        let api = self.api.clone();
        thread::spawn(move || {
            let result = api.post_optional_json(&path, &body, GET_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| {
                    c.revision.set(c.revision.get() + 1);
                    match result {
                        Ok(maybe_value) => {
                            let snap = maybe_value
                                .filter(|v| v.get("peers").is_some())
                                .and_then(|v| serde_json::from_value::<Snapshot>(v).ok());
                            done(c, w, snap);
                        }
                        Err(_) => {
                            crate::notifications::show(&c.window, "Couldn't save the change", true);
                        }
                    }
                    c.fetch(c.visible.get());
                });
            });
        });
    }

    fn save_setting(&self, body: Value) {
        self.change(
            "/api/peers/settings".into(),
            body,
            |_, w, settings: SyncSettings| {
                apply_settings(&w.global::<ComputersState>(), &settings);
            },
        );
    }

    fn confirm_remove(&self, w: &MainWindow, id: SharedString, from_devices_api: bool) {
        let s = w.global::<ComputersState>();
        s.set_confirm_remove_id("".into());
        s.set_confirm_leave(false);
        if from_devices_api {
            w.global::<DevicesState>().invoke_confirm_unpair_phone(id);
            return;
        }
        let id_str = id.to_string();
        self.change_optional(
            format!("/api/peers/{id_str}/remove"),
            json!({}),
            move |c, w, snap| {
                let s = w.global::<ComputersState>();
                if s.get_expanded_device_id().as_str() == id_str {
                    s.set_expanded_device_id("".into());
                }
                if let Some(data) = snap {
                    c.apply(w, data);
                }
                crate::devices::refresh(w);
                crate::notifications::show(&c.window, "Device removed", false);
            },
        );
    }

    fn confirm_leave(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        s.set_confirm_leave(false);
        s.set_confirm_remove_id("".into());
        self.change_optional("/api/peers/leave".into(), json!({}), |c, w, snap| {
            w.global::<ComputersState>()
                .set_expanded_device_id("".into());
            if let Some(data) = snap {
                c.apply(w, data);
            }
            crate::devices::refresh(w);
            crate::notifications::show(&c.window, "Left your devices", false);
        });
    }

    fn toggle_add(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        if s.get_add_mode() == "" {
            self.open_add(w);
        } else {
            self.close_add(w);
        }
    }

    fn open_add(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        if s.get_available() {
            s.set_pair_error("".into());
            s.set_pair_action("".into());
            s.set_pair_also_joining("".into());
            s.set_step("".into());
            s.set_add_mode("choose".into());
            w.global::<DevicesState>().set_pair_panel_open(false);
        } else {
            self.choose_add_phone(w);
        }
    }

    fn close_add(&self, w: &MainWindow) {
        self.attempt.set(self.attempt.get() + 1);
        self.drop_session();
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        s.set_pair_code("".into());
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_step("".into());
        s.set_add_mode("".into());
        w.global::<DevicesState>().set_pair_panel_open(false);
        self.sync_clock(w);
    }

    fn choose_add_computer(&self, w: &MainWindow) {
        w.global::<DevicesState>().set_pair_panel_open(false);
        let s = w.global::<ComputersState>();
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_add_mode("computer".into());
        s.set_step("list".into());
        self.fetch(self.visible.get());
    }

    fn choose_add_phone(&self, w: &MainWindow) {
        self.attempt.set(self.attempt.get() + 1);
        self.drop_session();
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        s.set_pair_code("".into());
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_step("".into());
        s.set_add_mode("phone".into());
        crate::devices::open_pair_qr(w);
        self.sync_clock(w);
    }

    fn start_pair(&self, w: &MainWindow, target: Target) {
        self.drop_session();
        let s = w.global::<ComputersState>();
        let attempt = self.attempt.get() + 1;
        self.attempt.set(attempt);
        w.global::<DevicesState>().set_pair_panel_open(false);
        s.set_add_mode("computer".into());
        s.set_step("list".into());
        s.set_pair_busy(true);
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_pair_name(target.name.as_str().into());
        let body = target.body.clone();
        self.target.replace(Some(target));
        let api = self.api.clone();
        thread::spawn(move || {
            let result: Result<PairStarted, CallError> =
                api.call("/api/peers/pair", Some(&body), PAIR_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| c.pair_started(w, attempt, result));
            });
        });
    }

    fn pair_started(&self, w: &MainWindow, attempt: u64, result: Result<PairStarted, CallError>) {
        if attempt != self.attempt.get() {
            // Cancelled meanwhile: take the code off the other screen.
            if let Ok(started) = result {
                self.cancel_session(started.session);
            }
            return;
        }
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        match result {
            Ok(started) => {
                if !started.name.trim().is_empty() {
                    s.set_pair_name(device_display_name(&started.name, "computer").into());
                }
                self.session.replace(Some(started.session));
                self.code_deadline.set(Some(
                    Instant::now() + Duration::from_secs(started.expires_in),
                ));
                s.set_pair_code("".into());
                s.set_pair_confirm(false);
                s.set_pair_also_joining("".into());
                s.set_step("code".into());
                self.sync_clock(w);
            }
            Err(error) => s.set_pair_error(pair_error(&error, &s.get_pair_name()).into()),
        }
    }

    fn code_edited(&self, w: &MainWindow, text: &str) {
        let s = w.global::<ComputersState>();
        let code = digits(text);
        if s.get_pair_code() != code.as_str() {
            s.set_pair_code(code.as_str().into());
        }
        s.set_pair_error("".into());
        s.set_pair_action("".into());
        if code.len() == 6 {
            self.submit_code(w, code);
        }
    }

    fn submit_code(&self, w: &MainWindow, code: String) {
        let s = w.global::<ComputersState>();
        let Some(session) = self.session.borrow().clone() else {
            return;
        };
        if s.get_pair_busy() {
            return;
        }
        s.set_pair_busy(true);
        let attempt = self.attempt.get();
        let api = self.api.clone();
        thread::spawn(move || {
            let path = format!("/api/peers/pair/{session}/code");
            let body = json!({ "code": code, "preview": true });
            let result = api.call(&path, Some(&body), PAIR_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| c.code_checked(w, attempt, result));
            });
        });
    }

    fn code_checked(
        &self,
        w: &MainWindow,
        attempt: u64,
        result: Result<CodeAccepted, CallError>,
    ) {
        let accepted = match result {
            Ok(CodeAccepted {
                peer: Some(peer), ..
            }) => return self.joined(w, attempt, Ok(Paired { peer })),
            Err(error) => return self.joined(w, attempt, Err(error)),
            Ok(accepted) => accepted,
        };
        if attempt != self.attempt.get() {
            return;
        }
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        s.set_pair_confirm(true);
        if accepted.also_joining.is_empty() {
            self.join(w);
        } else {
            s.set_pair_also_joining(format_also_joining(&accepted.also_joining).into());
            s.set_pair_action("Join".into());
        }
    }

    fn join(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        let Some(session) = self.session.borrow().clone() else {
            return;
        };
        if s.get_pair_busy() {
            return;
        }
        s.set_pair_busy(true);
        let attempt = self.attempt.get();
        let api = self.api.clone();
        thread::spawn(move || {
            let path = format!("/api/peers/pair/{session}/join");
            let result = api.call(&path, Some(&json!({})), PAIR_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| c.joined(w, attempt, result));
            });
        });
    }

    fn joined(&self, w: &MainWindow, attempt: u64, result: Result<Paired, CallError>) {
        if attempt != self.attempt.get() {
            self.fetch(self.visible.get());
            return;
        }
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        match result {
            Ok(paired) => {
                let name = match paired.peer.name.trim() {
                    "" => s.get_pair_name().to_string(),
                    name => name.to_owned(),
                };
                self.session.replace(None);
                self.code_deadline.set(None);
                self.revision.set(self.revision.get() + 1);
                s.set_pair_code("".into());
                s.set_pair_confirm(false);
                s.set_pair_action("".into());
                s.set_pair_also_joining("".into());
                s.set_step("".into());
                s.set_add_mode("".into());
                crate::notifications::show(&self.window, format!("Added {name}"), false);
                crate::devices::refresh(w);
                self.fetch(self.visible.get());
            }
            Err(error) => match code_error(&error, &s.get_pair_name()) {
                CodeError::Wrong(text) => {
                    s.set_pair_code("".into());
                    s.set_pair_error(text.into());
                }
                CodeError::Ended(text) => self.end_session(&s, &text),
                CodeError::Retry(text) => {
                    s.set_pair_error(text.into());
                    s.set_pair_action("Try again".into());
                }
            },
        }
        self.sync_clock(w);
    }

    /// The session is over on the other side too; offer a fresh code.
    fn end_session(&self, s: &ComputersState, text: &str) {
        self.session.replace(None);
        self.code_deadline.set(None);
        s.set_pair_code("".into());
        s.set_pair_confirm(false);
        s.set_pair_also_joining("".into());
        s.set_pair_countdown("".into());
        s.set_pair_error(text.into());
        s.set_pair_action("Get a new code".into());
    }

    fn retry(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        if self.session.borrow().is_some() {
            s.set_pair_error("".into());
            if s.get_pair_confirm() {
                return self.join(w);
            }
            s.set_pair_action("".into());
            self.submit_code(w, digits(&s.get_pair_code()));
        } else if let Some(target) = self.target.borrow().clone() {
            self.start_pair(w, target);
        }
    }

    /// Stop the current attempt and go back to the list.
    fn cancel_pair(&self, w: &MainWindow) {
        self.attempt.set(self.attempt.get() + 1);
        self.drop_session();
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        s.set_pair_code("".into());
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_step("list".into());
        self.sync_clock(w);
    }

    fn drop_session(&self) {
        self.code_deadline.set(None);
        if let Some(session) = self.session.take() {
            self.cancel_session(session);
        }
    }

    fn cancel_session(&self, session: String) {
        self.revision.set(self.revision.get() + 1);
        let api = self.api.clone();
        thread::spawn(move || {
            let _ = api.post_empty(&format!("/api/peers/pair/{session}/cancel"));
        });
    }

    fn cancel_incoming(&self, w: &MainWindow) {
        let session = self.incoming.borrow().clone();
        self.clear_incoming(&w.global::<ComputersState>());
        self.sync_clock(w);
        if let Some(session) = session {
            self.cancel_session(session);
        }
    }
}

struct BuiltDevices {
    this_name: String,
    this_os: String,
    can_leave: bool,
    has_other_computers: bool,
    /// Phones with an older app keep their own collection sync, which has no switch.
    syncs_collections: bool,
    connected_count: usize,
    devices: Vec<DeviceView>,
}

struct SortableDevice {
    connected: bool,
    last_seen: Option<u64>,
    name_key: String,
    id: String,
    view: DeviceView,
}

fn unified_peers_active(snap: &Snapshot) -> bool {
    snap.peers.iter().any(|p| p.kind.is_some())
}

fn build_device_list(
    snap: Option<&Snapshot>,
    fallback_this_name: &str,
    fallback_phones: &[FallbackPhone],
    fallback_unpair_supported: bool,
    now: u64,
) -> BuiltDevices {
    let this_name_raw = snap
        .map(|s| s.this_device.name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| fallback_this_name.trim());
    let this_name = if this_name_raw.is_empty() {
        "This device".to_owned()
    } else {
        this_name_raw.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let this_os = snap
        .map(|s| os_name(&s.this_device.os))
        .filter(|o| !o.is_empty())
        .unwrap_or_else(current_os_name)
        .to_owned();

    let mut items: Vec<SortableDevice> = Vec::new();
    let unified = snap.is_some_and(unified_peers_active);

    if let Some(snap) = snap {
        for peer in &snap.peers {
            let view = device_view(peer, now);
            items.push(SortableDevice {
                connected: view.connected,
                last_seen: peer.last_seen,
                name_key: view.name.as_str().to_lowercase(),
                id: peer.id.clone(),
                view,
            });
        }
    }

    // If `/api/peers` returned 404 or returned no `kind` fields, keep showing phones from `/api/devices`.
    if !unified {
        for phone in fallback_phones {
            let view = fallback_phone_view(phone, fallback_unpair_supported, now);
            items.push(SortableDevice {
                connected: view.connected,
                last_seen: phone.last_seen,
                name_key: view.name.as_str().to_lowercase(),
                id: phone.id.clone(),
                view,
            });
        }
    }

    items.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.last_seen.cmp(&a.last_seen))
            .then_with(|| a.name_key.cmp(&b.name_key))
            .then_with(|| a.id.cmp(&b.id))
    });

    let devices: Vec<DeviceView> = items.into_iter().map(|i| i.view).collect();
    let has_other_computers = devices.iter().any(|d| d.kind == "computer");
    let syncs_collections = unified && devices.iter().any(|d| !d.legacy) || has_other_computers;
    let connected_count = devices.iter().filter(|d| d.connected).count();
    let can_leave = unified && !devices.is_empty();

    BuiltDevices {
        this_name,
        this_os,
        can_leave,
        has_other_computers,
        syncs_collections,
        connected_count,
        devices,
    }
}

fn apply_settings(s: &ComputersState, settings: &SyncSettings) {
    s.set_sync_on(settings.enabled);
    s.set_sync_collections(settings.collections);
    s.set_write_clipboard(settings.write_clipboard);
    s.set_sync_text(settings.text);
    s.set_sync_links(settings.links);
    s.set_sync_images(settings.images);
    s.set_sync_files(settings.files);
    s.set_max_file_mb(settings.max_file_mb as i32);
}

/// Change only the rows that differ, so a poll never disturbs a hovered or focused control.
fn update_rows<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: Vec<T>) {
    let Some(model) = model.as_any().downcast_ref::<VecModel<T>>() else {
        return;
    };
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, row) in rows.into_iter().enumerate() {
        match model.row_data(i) {
            None => model.push(row),
            Some(old) if old != row => model.set_row_data(i, row),
            Some(_) => {}
        }
    }
}

fn device_display_name(name: &str, kind: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        if kind == "phone" {
            "Phone".into()
        } else {
            "Computer".into()
        }
    } else {
        name
    }
}

fn os_name(os: &str) -> &'static str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        "ios" => "iOS",
        "android" => "Android",
        _ => "",
    }
}

fn current_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Windows"
    }
}

fn nearby_view(n: &Nearby) -> NearbyComputerView {
    let os = os_name(&n.os);
    NearbyComputerView {
        id: n.id.as_str().into(),
        name: device_display_name(&n.name, "computer").into(),
        os: if os.is_empty() { "Computer" } else { os }.into(),
    }
}

fn format_also_joining(devices: &[JoiningDevice]) -> String {
    let names: Vec<String> = devices
        .iter()
        .map(|d| {
            let name = d.name.split_whitespace().collect::<Vec<_>>().join(" ");
            if !name.is_empty() {
                name
            } else {
                match os_name(&d.os) {
                    "" => "Device".into(),
                    os => os.into(),
                }
            }
        })
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("Also joining: {}", names.join(", "))
    }
}

const LEGACY_PHONE_NOTE: &str = "Update the app to sync with all your devices";

fn collapsed_note(p: &PeerDevice, kind: &str, connected: bool) -> String {
    if kind == "phone" {
        return if p.legacy {
            LEGACY_PHONE_NOTE.to_owned()
        } else {
            String::new()
        };
    }
    if matches!(p.state.as_str(), "needs_pairing" | "incompatible" | "paused") {
        return String::new();
    }
    let send_off = !p.allow_send || (connected && !p.peer_accepts);
    let recv_off = !p.allow_receive || (connected && !p.peer_sends);
    let coll_off = !p.sync_collections || (connected && !p.peer_collections);

    let mut parts: Vec<&'static str> = Vec::new();
    if coll_off {
        if !p.sync_collections || send_off || recv_off {
            parts.push("Collections off");
        } else {
            parts.push("Collections off on other side");
        }
    }
    match (send_off, recv_off) {
        (true, true) => parts.push("Clipboard off"),
        (true, false) => {
            if !p.allow_send {
                parts.push("Send clipboard off");
            } else {
                parts.push("Not receiving clipboard");
            }
        }
        (false, true) => {
            if !p.allow_receive {
                parts.push("Receive clipboard off");
            } else {
                parts.push("Not sending clipboard");
            }
        }
        (false, false) => {}
    }
    parts.join(" · ")
}

fn offline_detail(os: &str, last_seen: Option<u64>, now: u64) -> String {
    match (os.is_empty(), last_seen) {
        (false, Some(at)) => format!("{os} · last seen {}", fmt_ago(Some(at), now).to_lowercase()),
        (false, None) => format!("{os} · not seen yet"),
        (true, Some(at)) => format!("Last seen {}", fmt_ago(Some(at), now).to_lowercase()),
        (true, None) => "Not seen yet".to_owned(),
    }
}

fn device_view(p: &PeerDevice, now: u64) -> DeviceView {
    let kind = match p.kind.as_deref() {
        Some("phone") => "phone",
        _ => "computer",
    };
    let name = device_display_name(&p.name, kind);
    let os = os_name(&p.os);
    let connected = p.state == "connected" || p.state == "online";
    let (status, tone, detail) = match p.state.as_str() {
        "connected" | "online" => ("Connected", "green", os.to_owned()),
        "connecting" => ("Connecting…", "neutral", os.to_owned()),
        "needs_pairing" => ("Pair again", "red", os.to_owned()),
        "incompatible" => (
            "Needs update",
            "neutral",
            format!("Update Slipstream on {name}"),
        ),
        "paused" => ("Sync is off", "neutral", os.to_owned()),
        _ => ("Offline", "neutral", offline_detail(os, p.last_seen, now)),
    };
    let refused = |refuses: bool, text: &str| -> SharedString {
        if kind == "computer" && connected && refuses {
            format!("{name} {text}").into()
        } else {
            SharedString::new()
        }
    };
    DeviceView {
        id: p.id.as_str().into(),
        kind: kind.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        note: collapsed_note(p, kind, connected).into(),
        connected,
        needs_pairing: kind == "computer" && p.state == "needs_pairing",
        legacy: p.legacy,
        from_devices_api: false,
        can_remove: true,
        sync_collections: p.sync_collections,
        allow_send: p.allow_send,
        allow_receive: p.allow_receive,
        collections_note: refused(
            p.sync_collections && !p.peer_collections,
            "isn't syncing collections right now",
        ),
        send_note: refused(p.allow_send && !p.peer_accepts, "isn't receiving right now"),
        receive_note: refused(p.allow_receive && !p.peer_sends, "isn't sending right now"),
        name: name.into(),
    }
}

fn fallback_phone_view(phone: &FallbackPhone, unpair_supported: bool, now: u64) -> DeviceView {
    let name = device_display_name(&phone.name, "phone");
    let (status, tone, detail) = if phone.online {
        ("Connected", "green", String::new())
    } else {
        ("Offline", "neutral", offline_detail("", phone.last_seen, now))
    };
    DeviceView {
        id: phone.id.as_str().into(),
        kind: "phone".into(),
        name: name.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        note: if phone.legacy {
            LEGACY_PHONE_NOTE.into()
        } else {
            SharedString::new()
        },
        connected: phone.online,
        needs_pairing: false,
        legacy: phone.legacy,
        from_devices_api: true,
        can_remove: unpair_supported,
        sync_collections: false,
        allow_send: false,
        allow_receive: false,
        collections_note: SharedString::new(),
        send_note: SharedString::new(),
        receive_note: SharedString::new(),
    }
}

/// The first six digits of what was typed or pasted (`"482 193"` works).
fn digits(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).take(6).collect()
}

fn group_code(code: &str) -> String {
    match code.split_at_checked(3) {
        Some((a, b)) if !b.is_empty() => format!("{a} {b}"),
        _ => code.to_owned(),
    }
}

fn countdown(left: Duration) -> String {
    let secs = left.as_millis().div_ceil(1000);
    format!("Expires in {}:{:02}", secs / 60, secs % 60)
}

const EXPIRED: &str = "This code has expired.";

fn unreachable(name: &str) -> String {
    format!(
        "Couldn't reach {name}. Check that both computers are on the same network and that a \
         firewall isn't blocking Slipstream. On Windows, the network must be set to Private."
    )
}

fn error_code(error: &CallError) -> &str {
    match error {
        CallError::Status { error, .. } => error,
        CallError::Failed => "",
    }
}

fn pair_error(error: &CallError, name: &str) -> String {
    match error_code(error) {
        "unreachable" => unreachable(name),
        "pairing_busy" => format!("{name} is already pairing. Try again in a moment."),
        "pairing_locked" => {
            format!("Too many tries. Open Send in Slipstream on {name}, or wait a few minutes.")
        }
        "incompatible" => {
            format!("Update Slipstream on {name} and on this device, then try again.")
        }
        "self" => "That's this device.".into(),
        _ => "Couldn't start pairing. Try again.".into(),
    }
}

#[derive(Debug, PartialEq)]
enum CodeError {
    /// Type it again.
    Wrong(String),
    /// Only a new code helps.
    Ended(String),
    /// Send the same code again.
    Retry(String),
}

fn code_error(error: &CallError, name: &str) -> CodeError {
    let left = match error {
        CallError::Status { body, .. } => body["attempts_left"].as_u64(),
        CallError::Failed => None,
    };
    match (error_code(error), left) {
        ("wrong_code", Some(0)) => CodeError::Ended("Wrong code. No tries left.".into()),
        ("wrong_code", Some(1)) => CodeError::Wrong("Wrong code. 1 try left.".into()),
        ("wrong_code", Some(n)) => CodeError::Wrong(format!("Wrong code. {n} tries left.")),
        ("wrong_code", None) => CodeError::Wrong("Wrong code.".into()),
        ("expired", _) => CodeError::Ended(EXPIRED.into()),
        ("unreachable", _) => CodeError::Retry(unreachable(name)),
        _ if matches!(error, CallError::Status { code: 404, .. }) => {
            CodeError::Ended("Pairing was cancelled.".into())
        }
        _ => CodeError::Retry("Couldn't check the code.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIFIED_PAYLOAD: &str = r#"{
        "this":{"id":"aa","name":"Studio PC","os":"windows","extra_field":true},
        "discovery":"on",
        "settings":{"enabled":true,"collections":true,"write_clipboard":false,"text":true,"links":true,"images":true,
                    "files":false,"max_file_mb":256,"future_toggle":1},
        "nearby":[{"id":"bb","name":"Living  room","os":"linux"}],
        "peers":[
          {"id":"c2","kind":"computer","name":"Laptop","os":"windows","state":"offline","last_seen":700,
           "allow_send":true,"allow_receive":false,"sync_collections":true,"peer_accepts":false,"peer_sends":false},
          {"id":"p1","kind":"phone","name":"Punit's iPhone","os":"ios","state":"connected","last_seen":995,"legacy":false},
          {"id":"p2","kind":"phone","name":"Old Android","os":"android","state":"offline","last_seen":900,"legacy":true},
          {"id":"c1","kind":"computer","name":"Studio Mac","os":"macos","state":"connected","last_seen":1000,
           "allow_send":true,"allow_receive":true,"sync_collections":true,
           "peer_accepts":false,"peer_sends":true,"peer_collections":false,"unknown_nested":{"a":1}}
        ],
        "incoming_pair":{"session":"s1","name":"Work PC","os":"windows","code":"048213",
                         "expires_in":97,"also_joining":[{"name":"iPhone","os":"ios"},{"name":"Work Laptop","os":"windows"}]}}"#;

    fn status(code: u16, body: &str) -> CallError {
        let body: Value = serde_json::from_str(body).unwrap();
        CallError::Status {
            code,
            error: body["error"].as_str().unwrap_or("").into(),
            body,
        }
    }

    #[test]
    fn unified_payload_orders_devices_and_populates_notes() {
        let data: Snapshot = serde_json::from_str(UNIFIED_PAYLOAD).unwrap();
        assert!(!data.settings.write_clipboard && !data.settings.files);
        assert_eq!(data.settings.max_file_mb, 256);
        assert_eq!(nearby_view(&data.nearby[0]).name, "Living room");

        let incoming = data.incoming_pair.as_ref().unwrap();
        assert_eq!(group_code(&incoming.code), "048 213");
        assert_eq!(
            format_also_joining(&incoming.also_joining),
            "Also joining: iPhone, Work Laptop"
        );
        assert_eq!(format_also_joining(&[]), "");

        // Fallback phones are ignored once `/api/peers` returns `kind` fields.
        let fallback = vec![FallbackPhone {
            id: "dup".into(),
            name: "Duplicate Phone".into(),
            legacy: false,
            last_seen: Some(1000),
            online: true,
        }];
        let built = build_device_list(Some(&data), "Fallback PC", &fallback, true, 1010);
        assert_eq!(built.this_name, "Studio PC");
        assert_eq!(built.this_os, "Windows");
        assert!(built.can_leave);
        assert!(built.has_other_computers);
        assert_eq!(built.connected_count, 2);

        // Order: connected first (by last_seen desc), then others by last_seen desc.
        let ids: Vec<&str> = built.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["c1", "p1", "p2", "c2"]);

        let mac = &built.devices[0];
        assert_eq!((mac.kind.as_str(), mac.status.as_str(), mac.tone.as_str()), ("computer", "Connected", "green"));
        assert_eq!(mac.detail, "macOS");
        assert_eq!(mac.send_note, "Studio Mac isn't receiving right now");
        assert_eq!(mac.receive_note, "");
        assert_eq!(mac.collections_note, "Studio Mac isn't syncing collections right now");
        assert_eq!(mac.note, "Collections off · Not receiving clipboard");

        let iphone = &built.devices[1];
        assert_eq!((iphone.kind.as_str(), iphone.status.as_str(), iphone.detail.as_str()), ("phone", "Connected", "iOS"));
        assert_eq!(iphone.note, "");

        let old_android = &built.devices[2];
        assert_eq!(old_android.kind, "phone");
        assert_eq!(old_android.status, "Offline");
        assert_eq!(old_android.detail, "Android · last seen 1 min ago");
        assert_eq!(old_android.note, "Update the app to sync with all your devices");

        let laptop = &built.devices[3];
        assert_eq!(laptop.status, "Offline");
        assert_eq!(laptop.detail, "Windows · last seen 5 min ago");
        assert_eq!(laptop.send_note, "");
        assert_eq!(laptop.note, "Receive clipboard off");
    }

    #[test]
    fn collapsed_note_is_quiet_when_all_on_and_short_when_clipboard_off() {
        let mut p = PeerDevice {
            id: "c1".into(),
            kind: Some("computer".into()),
            name: "Mac".into(),
            os: "macos".into(),
            state: "connected".into(),
            allow_send: true,
            allow_receive: true,
            sync_collections: true,
            peer_accepts: true,
            peer_sends: true,
            peer_collections: true,
            ..Default::default()
        };
        assert_eq!(device_view(&p, 0).note, "");

        p.allow_send = false;
        p.allow_receive = false;
        assert_eq!(device_view(&p, 0).note, "Clipboard off");

        p.sync_collections = false;
        assert_eq!(device_view(&p, 0).note, "Collections off · Clipboard off");
    }

    #[test]
    fn fallback_to_devices_phones_on_404_or_missing_kind() {
        let fallback = vec![
            FallbackPhone {
                id: "ph1".into(),
                name: "Pixel 9".into(),
                legacy: false,
                last_seen: Some(900),
                online: true,
            },
            FallbackPhone {
                id: "ph2".into(),
                name: "Old iPhone".into(),
                legacy: true,
                last_seen: Some(600),
                online: false,
            },
        ];

        // 404: snap is None
        let built_404 = build_device_list(None, "Studio PC", &fallback, true, 1000);
        assert_eq!(built_404.this_name, "Studio PC");
        assert!(!built_404.can_leave);
        assert!(!built_404.has_other_computers);
        assert_eq!(built_404.devices.len(), 2);
        assert_eq!(built_404.devices[0].id, "ph1");
        assert!(built_404.devices[0].from_devices_api);
        assert_eq!(built_404.devices[1].note, "Update the app to sync with all your devices");

        // Older `/api/peers` returning no `kind` fields: merge computers + `/api/devices` phones.
        let old_peers: Snapshot = serde_json::from_str(
            r#"{"peers":[{"id":"c1","name":"Studio Mac","os":"macos","state":"connected","last_seen":950,
                "allow_send":true,"allow_receive":true,"sync_collections":true,
                "peer_accepts":true,"peer_sends":true,"peer_collections":true}]}"#,
        )
        .unwrap();
        let built_mixed = build_device_list(Some(&old_peers), "Studio PC", &fallback, true, 1000);
        assert!(!built_mixed.can_leave);
        assert!(built_mixed.has_other_computers);
        let ids: Vec<&str> = built_mixed.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["c1", "ph1", "ph2"]);
        assert!(!built_mixed.devices[0].from_devices_api);
        assert!(built_mixed.devices[1].from_devices_api);
    }

    #[test]
    fn every_state_has_a_plain_label() {
        let label = |state: &str| {
            let p = PeerDevice {
                kind: Some("computer".into()),
                name: "Mac".into(),
                state: state.into(),
                ..Default::default()
            };
            let v = device_view(&p, 0);
            (v.status.to_string(), v.detail.to_string())
        };
        assert_eq!(label("connecting").0, "Connecting…");
        assert_eq!(label("needs_pairing").0, "Pair again");
        assert_eq!(label("incompatible").1, "Update Slipstream on Mac");
        assert_eq!(label("paused").0, "Sync is off");
        assert_eq!(label("offline").1, "Not seen yet");
    }

    #[test]
    fn typed_and_pasted_codes_and_who_comes_along() {
        assert_eq!(digits("482 193"), "482193");
        assert_eq!(digits(" 48-21\n93 7"), "482193");
        assert_eq!(digits("abc"), "");
        assert_eq!(countdown(Duration::from_millis(96_200)), "Expires in 1:37");
        assert_eq!(countdown(Duration::from_secs(5)), "Expires in 0:05");

        let accepted: CodeAccepted = serde_json::from_str(
            r#"{"session":"abc","also_joining":[{"name":"iPhone","os":"ios"},{"name":"Work Laptop","os":"windows"}]}"#,
        )
        .unwrap();
        assert_eq!(
            format_also_joining(&accepted.also_joining),
            "Also joining: iPhone, Work Laptop"
        );
    }

    #[test]
    fn pairing_errors_say_what_to_do() {
        let wrong = |left: u32| {
            let body = format!(r#"{{"error":"wrong_code","attempts_left":{left}}}"#);
            code_error(&status(403, &body), "Mac")
        };
        assert_eq!(
            wrong(4),
            CodeError::Wrong("Wrong code. 4 tries left.".into())
        );
        assert_eq!(wrong(1), CodeError::Wrong("Wrong code. 1 try left.".into()));
        assert!(matches!(wrong(0), CodeError::Ended(_)));
        let expired = status(410, r#"{"error":"expired"}"#);
        assert!(matches!(code_error(&expired, "Mac"), CodeError::Ended(_)));
        assert!(matches!(
            code_error(&CallError::Failed, "Mac"),
            CodeError::Retry(_)
        ));
        let text = pair_error(&status(502, r#"{"error":"unreachable"}"#), "Mac");
        assert!(["same network", "firewall", "Private"]
            .iter()
            .all(|hint| text.contains(hint)));
        assert_eq!(pair_error(&status(400, r#"{"error":"self"}"#), "Mac"), "That's this device.");
    }

    #[test]
    fn polling_keeps_unchanged_rows_in_place() {
        let model = ModelRc::new(VecModel::from(vec![1, 2, 3]));
        update_rows(&model, vec![1, 5]);
        assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5]);
        update_rows(&model, vec![1, 5, 6]);
        assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5, 6]);
    }

    /// Answer one request with a canned response.
    fn serve(status: &str, body: &str) -> Api {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(format!("http://{}", listener.local_addr().unwrap()));
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            // Read the whole request: closing with unread bytes resets the connection.
            let mut length = 0;
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let _ = reader.get_mut().write_all(response.as_bytes());
        });
        api
    }

    #[test]
    fn older_agent_remove_leave_and_error_codes_are_handled() {
        let result: Result<Snapshot, _> =
            serve("404 Not Found", "").call("/api/peers", None, GET_TIMEOUT);
        assert!(matches!(result, Err(CallError::Status { code: 404, .. })));

        // Both 204 No Content and JSON Snapshot replies work for /remove and /leave.
        let empty = serve("204 No Content", "")
            .post_optional_json("/api/peers/c1/remove", &json!({}), GET_TIMEOUT)
            .unwrap();
        assert!(empty.is_none());

        let with_body = serve("200 OK", r#"{"peers":[]}"#)
            .post_optional_json("/api/peers/leave", &json!({}), GET_TIMEOUT)
            .unwrap();
        assert!(with_body.is_some());

        let result: Result<Paired, _> = serve(
            "403 Forbidden",
            r#"{"error":"wrong_code","attempts_left":3}"#,
        )
        .call("/code", Some(&json!({ "code": "000000" })), GET_TIMEOUT);
        let Err(error) = result else {
            panic!("expected an error")
        };
        assert_eq!(
            code_error(&error, "Mac"),
            CodeError::Wrong("Wrong code. 3 tries left.".into())
        );
    }
}
