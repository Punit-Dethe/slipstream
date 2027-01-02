//! Your devices on the Send page: unified computers & phones, adding a device,
//! removing or leaving, and sync settings (docs/DEVICE_GROUP.md
//! & docs/DEVICE_SYNC.md).
//!
//! Everything lives on the UI thread; requests run on short threads and post their answer back.
//! Polling only runs while the Send page is visible.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::{
    api::{Api, CallError},
    send::fmt_ago,
    ComputersState, DeviceView, DevicesState, MainWindow,
};

const POLL_PAIRING: Duration = Duration::from_secs(1);
const POLL_IDLE: Duration = Duration::from_secs(3);
/// After an answer that a change here made outdated.
const POLL_AGAIN: Duration = Duration::from_millis(100);
const GET_TIMEOUT: Duration = Duration::from_secs(5);
/// The agent tries several addresses before it answers a pairing request.
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);
const LEGACY_PHONE_NOTE: &str = "Update the app to sync with all your devices";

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
    settings: SyncSettings,
    peers: Vec<PeerDevice>,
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
struct PairedDevice {
    name: String,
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
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Invitation {
    code: String,
    qr: String,
    joined: Option<String>,
    joined_seq: u64,
    replacing: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Paired {
    peer: PairedDevice,
    off_network: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CodeAccepted {
    session: String,
    name: String,
    also_joining: Vec<JoiningDevice>,
    confirm: bool,
}

struct Controller {
    window: Weak<MainWindow>,
    api: Api,
    visible: Cell<bool>,
    poll: Timer,
    /// Refreshes the invitation while its card is visible.
    clock: Timer,
    polling: Cell<bool>,
    /// Bumped by every change made here, so an answer read before it is not applied after it.
    revision: Cell<u64>,
    /// Bumped when a pairing attempt starts or is cancelled; late answers are ignored.
    attempt: Cell<u64>,
    session: RefCell<Option<String>>,
    card_request: Cell<bool>,
    card_open: Cell<bool>,
    pair_requests: crate::setup::Serial,
    last_joined_seq: Cell<u64>,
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
        session: RefCell::new(None),
        card_request: Cell::new(false),
        card_open: Cell::new(false),
        pair_requests: Default::default(),
        last_joined_seq: Cell::new(0),
        last_snapshot: RefCell::new(None),
        fallback_this_name: RefCell::new(String::new()),
        fallback_phones: RefCell::new(Vec::new()),
        fallback_unpair_supported: Cell::new(false),
    };
    CONTROLLER.with_borrow_mut(|slot| *slot = Some(Rc::new(controller)));

    let s = window.global::<ComputersState>();
    s.set_this_os(current_os_name().into());
    s.set_devices(ModelRc::new(VecModel::<DeviceView>::default()));
    s.on_toggle_add(|| with(Controller::toggle_add));
    s.on_open_add(|| with(Controller::open_add));
    s.on_open_code(|| with(Controller::open_code));
    s.on_close_add(|| with(Controller::close_add));
    s.on_select_device(|id| with(|_, w| select_device(w, &id)));
    s.on_pair_address(|address| {
        let address: String = address.chars().filter(|c| !c.is_whitespace()).collect();
        if !address.is_empty() {
            with(|c, w| c.submit_code(w, Some(address)));
        }
    });
    s.on_code_edited(|text| with(|c, w| c.code_edited(w, &text)));
    s.on_retry_pair(|| with(Controller::retry));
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
    window
        .global::<DevicesState>()
        .on_new_pair_code(|| with(Controller::fresh_card));
}

/// The Send page was shown or left. Polling only runs while it is on screen.
pub fn set_visible(visible: bool) {
    with(|c, w| {
        c.visible.set(visible);
        if visible {
            c.fetch();
            c.sync_card_clock(w);
        } else {
            c.poll.stop();
            c.close_add(w);
        }
    });
}

pub fn close_add() {
    with(Controller::close_add);
}

pub fn finish() {
    with(|controller, window| {
        controller.visible.set(false);
        controller.poll.stop();
        controller.close_add(window);
        controller.pair_requests.finish();
    });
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

/// Open the row of `id`, "this" for this computer. Open questions about another one close.
fn select_device(w: &MainWindow, id: &str) {
    let s = w.global::<ComputersState>();
    s.set_selected_device_id(id.into());
    s.set_confirm_leave(false);
    if s.get_confirm_remove_id().as_str() != id {
        s.set_confirm_remove_id("".into());
    }
}

impl Controller {
    fn fetch(&self) {
        if !self.visible.get() {
            return;
        }
        let minimized = self
            .window
            .upgrade()
            .is_some_and(|w| w.window().is_minimized());
        if minimized || self.polling.replace(true) {
            self.schedule(POLL_IDLE);
            return;
        }
        let revision = self.revision.get();
        let api = self.api.clone();
        thread::spawn(move || {
            let result: Result<Snapshot, CallError> = api.call("/api/peers", None, GET_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| {
                    c.polling.set(false);
                    c.fetched(w, revision, result);
                });
            });
        });
    }

    fn schedule(&self, delay: Duration) {
        if self.visible.get() {
            self.poll
                .start(TimerMode::SingleShot, delay, || with(|c, _| c.fetch()));
        }
    }

    fn fetched(
        &self,
        w: &MainWindow,
        revision: u64,
        result: Result<Snapshot, CallError>,
    ) {
        if !self.visible.get() {
            return;
        }
        let s = w.global::<ComputersState>();
        if revision != self.revision.get() {
            self.schedule(POLL_AGAIN);
            return;
        }
        match result {
            Ok(data) => self.apply(w, data),
            // An agent without this feature. Keep showing phones from `/api/devices`.
            Err(CallError::Status { code: 404, .. }) => {
                *self.last_snapshot.borrow_mut() = None;
                s.set_available(false);
                self.rebuild_devices(w);
                return;
            }
            Err(_) => {}
        }
        self.schedule(POLL_IDLE);
    }

    fn apply(&self, w: &MainWindow, data: Snapshot) {
        let s = w.global::<ComputersState>();
        s.set_available(true);
        apply_settings(&s, &data.settings);
        *self.last_snapshot.borrow_mut() = Some(data);
        self.rebuild_devices(w);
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

        let selected = s.get_selected_device_id();
        if selected != "this" && !built.devices.iter().any(|d| d.id == selected) {
            s.set_selected_device_id("".into());
        }
        let confirm = s.get_confirm_remove_id().to_string();
        if !confirm.is_empty() && !built.devices.iter().any(|d| d.id.as_str() == confirm) {
            s.set_confirm_remove_id("".into());
        }

        let mut devices = built.devices;
        crate::send::set_targets(w, &mut devices);
        update_rows(&s.get_devices(), devices);
    }

    fn sync_card_clock(&self, w: &MainWindow) {
        let open = w.global::<ComputersState>().get_add_mode() == "show";
        if !open || !self.visible.get() {
            self.clock.stop();
        } else if !self.clock.running() {
            self.clock.start(TimerMode::Repeated, POLL_PAIRING, || {
                with(|controller, window| controller.fetch_card(window, !controller.card_open.get(), false));
            });
        }
    }

    fn fresh_card(&self, w: &MainWindow) {
        if w.global::<ComputersState>().get_add_mode() != "show" {
            return;
        }
        self.attempt.set(self.attempt.get() + 1);
        self.card_request.set(false);
        self.fetch_card(w, true, true);
    }

    fn fetch_card(&self, w: &MainWindow, opening: bool, fresh: bool) {
        if w.global::<ComputersState>().get_add_mode() != "show" || self.card_request.replace(true)
        {
            return;
        }
        let attempt = self.attempt.get();
        let api = self.api.clone();
        self.pair_requests.send(move || {
            let (path, body) = if opening {
                ("/api/peers/add/open", Some(json!({ "fresh": fresh })))
            } else {
                ("/api/peers/add", None)
            };
            let result: Result<Invitation, CallError> = api.call(path, body.as_ref(), GET_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| {
                    if c.attempt.get() != attempt {
                        return;
                    }
                    c.card_request.set(false);
                    let state = w.global::<DevicesState>();
                    match result {
                        Ok(card) => {
                            c.card_open.set(true);
                            if card.joined_seq > c.last_joined_seq.get() {
                                c.last_joined_seq.set(card.joined_seq);
                                if let Some(name) = card.joined.as_deref() {
                                    let display = device_display_name(name, "device");
                                    crate::notifications::show(
                                        &c.window,
                                        format!("{display} joined your devices"),
                                        false,
                                    );
                                    crate::devices::refresh(w);
                                    c.fetch();
                                }
                            }
                            state.set_pair_replacing(card.replacing);
                            state.set_pair_joined_name(
                                card.joined
                                    .as_deref()
                                    .map(|name| device_display_name(name, "device"))
                                    .unwrap_or_default()
                                    .into(),
                            );
                            if !card.replacing && (state.get_pair_display_code() != card.code.as_str()
                                || state.get_pair_code() != card.qr.as_str())
                            {
                                if let Some(qr) = crate::devices::render_qr_image(&card.qr, 6) {
                                    state.set_pair_qr(qr);
                                    state.set_pair_code(card.qr.into());
                                    state.set_pair_display_code(card.code.into());
                                    state.set_pair_available(true);
                                }
                            }
                            state.set_pair_error("".into());
                        }
                        Err(error) => {
                            if matches!(error, CallError::Status { code: 404, .. }) {
                                c.card_open.set(false);
                            }
                            state.set_pair_available(false);
                            state.set_pair_qr(Default::default());
                            state.set_pair_code("".into());
                            state.set_pair_display_code("".into());
                            state.set_pair_error("Couldn't load the pairing code. Trying again…".into());
                        }
                    }
                })
            });
        });
    }

    fn close_invitation(&self) {
        let api = self.api.clone();
        self.pair_requests.send(move || {
            let _ = api.post_empty("/api/peers/add/close");
        });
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
                    c.fetch();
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
                        Err(error) => {
                            crate::notifications::show(&c.window, change_error(&error), true);
                        }
                    }
                    c.fetch();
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
                if s.get_selected_device_id().as_str() == id_str {
                    s.set_selected_device_id("".into());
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
                .set_selected_device_id("".into());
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
        if w.global::<ComputersState>().get_add_mode() == "show" {
            return;
        }
        self.close_add(w);
        let s = w.global::<ComputersState>();
        s.set_add_mode("show".into());
        self.fetch_card(w, true, false);
        self.sync_card_clock(w);
    }

    fn open_code(&self, w: &MainWindow) {
        self.close_add(w);
        let s = w.global::<ComputersState>();
        s.set_add_mode("enter".into());
        s.set_step("code".into());
    }

    fn close_add(&self, w: &MainWindow) {
        self.attempt.set(self.attempt.get() + 1);
        self.card_request.set(false);
        self.card_open.set(false);
        let s = w.global::<ComputersState>();
        if s.get_add_mode() == "show" {
            self.close_invitation();
        }
        if s.get_add_mode() == "enter" {
            self.cancel_entry();
        }
        s.set_pair_busy(false);
        s.set_pair_code("".into());
        s.set_pair_error("".into());
        s.set_pair_confirm(false);
        s.set_pair_action("".into());
        s.set_pair_also_joining("".into());
        s.set_pair_result("".into());
        s.set_address("".into());
        s.set_step("".into());
        s.set_add_mode("".into());
        let card = w.global::<DevicesState>();
        card.set_pair_available(false);
        card.set_pair_replacing(false);
        card.set_pair_joined_name("".into());
        card.set_pair_code("".into());
        card.set_pair_display_code("".into());
        card.set_pair_error("".into());
        card.set_pair_qr(Default::default());
        self.clock.stop();
    }

    fn code_edited(&self, w: &MainWindow, text: &str) {
        let s = w.global::<ComputersState>();
        let normalized = normalize_code(text);
        let formatted = format_code(&normalized);
        if s.get_pair_code() != formatted.as_str() {
            s.set_pair_code(formatted.as_str().into());
        }
        s.set_pair_error("".into());
        s.set_pair_action("".into());
        if normalized.len() == 8 && s.get_step() != "address" {
            self.submit_code(w, None);
        }
    }

    fn submit_code(&self, w: &MainWindow, address: Option<String>) {
        let s = w.global::<ComputersState>();
        let code = normalize_code(&s.get_pair_code());
        if s.get_pair_busy() || code.len() != 8 {
            return;
        }
        s.set_pair_busy(true);
        s.set_pair_error("".into());
        s.set_pair_action("".into());
        let attempt = self.attempt.get();
        let api = self.api.clone();
        self.pair_requests.send(move || {
            let result: Result<CodeAccepted, CallError> = api.call(
                "/api/peers/add/enter",
                Some(&json!({ "code": code, "address": address })),
                PAIR_TIMEOUT,
            );
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| c.code_checked(w, attempt, result))
            });
        });
    }

    fn code_checked(&self, w: &MainWindow, attempt: u64, result: Result<CodeAccepted, CallError>) {
        if attempt != self.attempt.get() {
            return;
        }
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        let accepted = match result {
            Ok(accepted) => accepted,
            Err(error) => {
                self.join_error(&s, error);
                return;
            }
        };
        self.session.replace(Some(accepted.session));
        s.set_step("code".into());
        s.set_pair_name(device_display_name(&accepted.name, "computer").into());
        s.set_pair_also_joining(format_also_joining(&accepted.also_joining).into());
        s.set_pair_confirm(accepted.confirm);
        if accepted.confirm {
            s.set_pair_action("Join".into());
        } else {
            self.join(w);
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
        self.pair_requests.send(move || {
            let result: Result<Paired, CallError> = api.call(
                "/api/peers/add/join",
                Some(&json!({ "session": session })),
                PAIR_TIMEOUT,
            );
            let _ =
                slint::invoke_from_event_loop(move || with(|c, w| c.joined(w, attempt, result)));
        });
    }

    fn joined(&self, w: &MainWindow, attempt: u64, result: Result<Paired, CallError>) {
        if attempt != self.attempt.get() {
            return;
        }
        let s = w.global::<ComputersState>();
        s.set_pair_busy(false);
        match result {
            Ok(paired) => {
                let name = device_display_name(&paired.peer.name, "computer");
                self.close_add(w);
                if paired.off_network {
                    s.set_add_mode("enter".into());
                    s.set_step("done".into());
                    s.set_pair_result("They sync when both are on the same Wi-Fi. To sync from anywhere, sign in with Google on both.".into());
                }
                crate::notifications::show(
                    &self.window,
                    format!("{name} joined your devices"),
                    false,
                );
                crate::devices::refresh(w);
                self.fetch();
            }
            Err(error) => self.join_error(&s, error),
        }
    }

    fn join_error(&self, state: &ComputersState, error: CallError) {
        let on_address = state.get_step() == "address";
        let (message, action) = add_error(&error, on_address);
        if matches!(
            error_code(&error),
            "wrong_code" | "offer_closed" | "account_conflict"
        ) {
            self.session.take();
            state.set_pair_code("".into());
            state.set_pair_confirm(false);
            state.set_pair_also_joining("".into());
            state.set_step("code".into());
        }
        state.set_pair_error(message.into());
        state.set_pair_action(action.into());
    }

    fn retry(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        match s.get_pair_action().as_str() {
            "Enter its address" => {
                s.set_step("address".into());
                s.set_pair_error("".into());
                s.set_pair_action("".into());
            }
            "Join" | "Try again" if self.session.borrow().is_some() => self.join(w),
            _ => self.submit_code(w, None),
        }
    }

    fn cancel_entry(&self) {
        self.session.take();
        let api = self.api.clone();
        self.pair_requests.send(move || {
            let _ = api.post_empty("/api/peers/add/cancel");
        });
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
        this_name_raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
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

/// The rows for a list that is on screen: the same model again where there is one, because a new
/// model rebuilds every row and takes the keyboard focus away.
pub(crate) fn rows_in_place<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    rows: Vec<T>,
) -> ModelRc<T> {
    if current.as_any().downcast_ref::<VecModel<T>>().is_none() {
        return ModelRc::new(VecModel::from(rows));
    }
    update_rows(&current, rows);
    current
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

fn collapsed_note(p: &PeerDevice, kind: &str, connected: bool) -> String {
    if kind == "phone" {
        return if p.legacy {
            LEGACY_PHONE_NOTE.to_owned()
        } else {
            String::new()
        };
    }
    if matches!(
        p.state.as_str(),
        "needs_pairing" | "incompatible" | "paused"
    ) {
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

/// A phone's time is only known while Slipstream runs: 0 (or nothing) after a restart, so nothing is said then.
fn offline_detail(os: &str, last_seen: Option<u64>, now: u64) -> String {
    match (os.is_empty(), last_seen.filter(|at| *at > 0)) {
        (false, Some(at)) => format!("{os} · last seen {}", fmt_ago(Some(at), now).to_lowercase()),
        (false, None) => os.to_owned(),
        (true, Some(at)) => format!("Last seen {}", fmt_ago(Some(at), now).to_lowercase()),
        (true, None) => String::new(),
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
        "connected" => ("Connected", "green", os.to_owned()),
        "online" => ("Online", "green", os.to_owned()),
        "account_conflict" => ("Uses another Google account", "neutral", os.to_owned()),
        "connecting" => ("Connecting…", "neutral", os.to_owned()),
        "needs_pairing" => ("Pair again", "red", os.to_owned()),
        "incompatible" => (
            "Needs update",
            "neutral",
            format!("Update Perch on {name}"),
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
        target: Default::default(),
        id: p.id.as_str().into(),
        kind: kind.into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        note: collapsed_note(p, kind, connected).into(),
        connected,
        needs_pairing: kind == "computer" && p.state == "needs_pairing",
        legacy: p.legacy,
        iphone: os == "iOS",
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
        (
            "Offline",
            "neutral",
            offline_detail("", phone.last_seen, now),
        )
    };
    DeviceView {
        target: Default::default(),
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
        iphone: false,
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

fn normalize_code(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte.to_ascii_uppercase() {
            b'O' => b'0',
            b'I' | b'L' => b'1',
            byte => byte,
        })
        .filter(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(byte))
        .take(8)
        .map(char::from)
        .collect()
}

fn format_code(normalized: &str) -> String {
    if normalized.len() > 4 {
        format!("{}-{}", &normalized[..4], &normalized[4..])
    } else {
        normalized.to_owned()
    }
}

fn format_also_joining(devices: &[JoiningDevice]) -> String {
    let names: Vec<_> = devices
        .iter()
        .map(|device| device.name.as_str())
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("Also joining: {}", names.join(", "))
    }
}

fn error_code(error: &CallError) -> &str {
    match error {
        CallError::Status { error, .. } => error,
        CallError::Failed => "",
    }
}

fn change_error(error: &CallError) -> &'static str {
    match error_code(error) {
        "key_kept" => {
            "Device removed, but it can still connect to your other devices over the internet. \
             Perch will try again to change the connection key."
        }
        _ => "Couldn't save the change",
    }
}

fn add_error(error: &CallError, on_address: bool) -> (&'static str, &'static str) {
    match error_code(error) {
        "wrong_code" => ("That code doesn't match. Check it on the other computer.", ""),
        "offer_closed" => (
            "That code is no longer shown. Open Add a device on the other computer again.",
            "",
        ),
        "account_conflict" => (
            "These devices use different Google accounts. Sign in with the same one on both.",
            "",
        ),
        "unreachable" if on_address => (
            "Couldn't reach that computer. Check its address and that both are on the same Wi-Fi.",
            "",
        ),
        "unreachable" => (
            "Couldn't reach the other device. Check the internet connection, or connect both to the same Wi-Fi.",
            "Enter its address",
        ),
        "bad_request" if on_address => (
            "Enter the other computer's address, like 192.168.1.42.",
            "",
        ),
        "self" => ("That's this device.", ""),
        _ => ("Couldn't add the device. Try again.", "Try again"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIFIED_PAYLOAD: &str = r#"{
        "this":{"id":"aa","name":"Studio PC","os":"windows","extra_field":true},
        "settings":{"enabled":true,"collections":true,"write_clipboard":false,"text":true,"links":true,"images":true,
                    "files":false,"max_file_mb":256,"future_toggle":1},
        "peers":[
          {"id":"c2","kind":"computer","name":"Laptop","os":"windows","state":"offline","last_seen":700,
           "allow_send":true,"allow_receive":false,"sync_collections":true,"peer_accepts":false,"peer_sends":false},
          {"id":"p1","kind":"phone","name":"Punit's iPhone","os":"ios","state":"connected","last_seen":995,"legacy":false},
          {"id":"p2","kind":"phone","name":"Old Android","os":"android","state":"offline","last_seen":900,"legacy":true},
          {"id":"c1","kind":"computer","name":"Studio Mac","os":"macos","state":"connected","last_seen":1000,
           "allow_send":true,"allow_receive":true,"sync_collections":true,
           "peer_accepts":false,"peer_sends":true,"peer_collections":false,"unknown_nested":{"a":1}}
        ]}"#;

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
        assert_eq!(
            (mac.kind.as_str(), mac.status.as_str(), mac.tone.as_str()),
            ("computer", "Connected", "green")
        );
        assert_eq!(mac.detail, "macOS");
        assert_eq!(mac.send_note, "Studio Mac isn't receiving right now");
        assert_eq!(mac.receive_note, "");
        assert_eq!(
            mac.collections_note,
            "Studio Mac isn't syncing collections right now"
        );
        assert_eq!(mac.note, "Collections off · Not receiving clipboard");

        let iphone = &built.devices[1];
        assert_eq!(
            (
                iphone.kind.as_str(),
                iphone.status.as_str(),
                iphone.detail.as_str()
            ),
            ("phone", "Connected", "iOS")
        );
        assert_eq!(iphone.note, "");

        let old_android = &built.devices[2];
        assert_eq!(old_android.kind, "phone");
        assert_eq!(old_android.status, "Offline");
        assert_eq!(old_android.detail, "Android · last seen 1 min ago");
        assert_eq!(
            old_android.note,
            "Update the app to sync with all your devices"
        );

        let laptop = &built.devices[3];
        assert_eq!(laptop.status, "Offline");
        assert_eq!(laptop.detail, "Windows · last seen 5 min ago");
        assert_eq!(offline_detail("Android", Some(0), 1_798_752_829), "Android");
        assert_eq!(offline_detail("", None, 1000), "");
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
        assert_eq!(
            built_404.devices[1].note,
            "Update the app to sync with all your devices"
        );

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
        assert_eq!(label("incompatible").1, "Update Perch on Mac");
        assert_eq!(label("paused").0, "Sync is off");
        assert_eq!(label("offline").1, "");
        assert_eq!(label("account_conflict").0, "Uses another Google account");
    }

    #[test]
    fn typed_and_pasted_codes_normalize_format_and_match_fixture() {
        assert_eq!(normalize_code("k7mp-4xq2"), "K7MP4XQ2");
        assert_eq!(normalize_code("o1il-4x q2"), "01114XQ2");
        assert_eq!(format_code("K7MP"), "K7MP");
        assert_eq!(format_code("K7MP4"), "K7MP-4");
        assert_eq!(format_code("K7MP4XQ2"), "K7MP-4XQ2");

        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/fixtures/add_device.json");
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture_path).unwrap()).unwrap();
        for case in fixture["codes"].as_array().unwrap() {
            let raw = case["input"].as_str().unwrap();
            let normalized = normalize_code(raw);
            if let Some(expected) = case["normalized"].as_str() {
                assert_eq!(normalized, expected, "input {raw:?}");
                assert_eq!(
                    format_code(&normalized),
                    format!("{}-{}", &expected[..4], &expected[4..])
                );
            }
        }

        let accepted: CodeAccepted = serde_json::from_str(
            r#"{"session":"abc","name":"Studio Mac","confirm":true,"also_joining":[{"name":"iPhone","os":"ios"},{"name":"Work Laptop","os":"windows"}]}"#,
        )
        .unwrap();
        assert!(accepted.confirm);
        assert_eq!(accepted.name, "Studio Mac");
        assert_eq!(
            format_also_joining(&accepted.also_joining),
            "Also joining: iPhone, Work Laptop"
        );
        assert_eq!(format_also_joining(&[]), "");
    }

    #[test]
    fn add_errors_say_what_to_do_in_plain_words() {
        let (msg, action) = add_error(&status(403, r#"{"error":"wrong_code"}"#), false);
        assert_eq!(
            msg,
            "That code doesn't match. Check it on the other computer."
        );
        assert_eq!(action, "");

        let (msg, action) = add_error(&status(410, r#"{"error":"offer_closed"}"#), false);
        assert_eq!(
            msg,
            "That code is no longer shown. Open Add a device on the other computer again."
        );
        assert_eq!(action, "");

        let (msg, action) = add_error(&status(409, r#"{"error":"account_conflict"}"#), false);
        assert_eq!(
            msg,
            "These devices use different Google accounts. Sign in with the same one on both."
        );
        assert_eq!(action, "");

        let (msg, action) = add_error(&status(503, r#"{"error":"unreachable"}"#), false);
        assert!(msg.contains("Couldn't reach the other device"));
        assert_eq!(action, "Enter its address");

        // Already on the manual address step: don't repeat "Enter its address".
        let (_, addr_action) = add_error(&status(503, r#"{"error":"unreachable"}"#), true);
        assert_eq!(addr_action, "");

        let (bad_addr, bad_action) = add_error(&status(400, r#"{"error":"bad_request"}"#), true);
        assert!(bad_addr.contains("192.168.1.42"));
        assert_eq!(bad_action, "");

        let (self_msg, _) = add_error(&status(400, r#"{"error":"self"}"#), false);
        assert_eq!(self_msg, "That's this device.");

        let (_, retry_action) = add_error(&CallError::Failed, false);
        assert_eq!(retry_action, "Try again");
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
    fn older_agent_remove_leave_and_add_endpoints_are_handled() {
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

        let invitation: Invitation = serve(
            "200 OK",
            r#"{"code":"K7MP-4XQ2","qr":"cloudwind://pair/abc","joined":"Studio Mac","joined_seq":2,"replacing":true}"#,
        )
        .call("/api/peers/add", None, GET_TIMEOUT)
        .unwrap();
        assert_eq!(invitation.code, "K7MP-4XQ2");
        assert_eq!(invitation.joined.as_deref(), Some("Studio Mac"));
        assert_eq!(invitation.joined_seq, 2);
        assert!(invitation.replacing);

        let result: Result<Paired, _> = serve("403 Forbidden", r#"{"error":"wrong_code"}"#).call(
            "/api/peers/add/enter",
            Some(&json!({ "code": "K7MP4XQ2" })),
            GET_TIMEOUT,
        );
        let Err(error) = result else {
            panic!("expected an error")
        };
        assert_eq!(
            add_error(&error, false),
            (
                "That code doesn't match. Check it on the other computer.",
                ""
            )
        );
    }
}
