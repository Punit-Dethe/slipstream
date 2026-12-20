//! Computers on the Send page: paired computers, pairing a new one, the code of an incoming
//! pairing and the clipboard sync settings (docs/DEVICE_SYNC.md, "Local API").
//!
//! Everything lives on the UI thread; requests run on short threads and post their answer back.
//! Nothing runs while the Send page is hidden.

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
    ComputerView, ComputersState, MainWindow, NearbyComputerView,
};

const POLL_PAIRING: Duration = Duration::from_secs(1);
const POLL_IDLE: Duration = Duration::from_secs(3);
/// After an answer that a change here made outdated.
const POLL_AGAIN: Duration = Duration::from_millis(100);
const GET_TIMEOUT: Duration = Duration::from_secs(5);
/// The agent tries several addresses before it answers a pairing request.
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize, Default)]
#[serde(default)]
struct Snapshot {
    discovery: String,
    settings: SyncSettings,
    nearby: Vec<Nearby>,
    peers: Vec<Computer>,
    incoming_pair: Option<Incoming>,
}

#[derive(Deserialize)]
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

#[derive(Deserialize, Default)]
#[serde(default)]
struct Nearby {
    id: String,
    name: String,
    os: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Computer {
    id: String,
    name: String,
    os: String,
    state: String,
    last_seen: Option<u64>,
    allow_send: bool,
    allow_receive: bool,
    sync_collections: bool,
    peer_accepts: bool,
    peer_sends: bool,
    peer_collections: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Incoming {
    session: String,
    name: String,
    code: String,
    expires_in: u64,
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
    };
    CONTROLLER.with_borrow_mut(|slot| *slot = Some(Rc::new(controller)));

    let s = window.global::<ComputersState>();
    s.set_computers(ModelRc::new(VecModel::<ComputerView>::default()));
    s.set_nearby(ModelRc::new(VecModel::<NearbyComputerView>::default()));
    s.on_toggle_add(|| with(Controller::toggle_add));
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
    s.on_confirm_unpair(|id| {
        with(|c, _| {
            c.change(
                format!("/api/peers/{id}/unpair"),
                json!({}),
                |c, w, data: Snapshot| {
                    w.global::<ComputersState>()
                        .set_confirm_unpair_id("".into());
                    c.apply(w, data);
                    crate::notifications::show(&c.window, "Computer unpaired", false);
                },
            );
        });
    });
}

/// The Send page was shown or left. Polling only runs while it is on screen.
pub fn set_visible(visible: bool) {
    with(|c, w| {
        c.visible.set(visible);
        if visible {
            c.fetch();
            c.sync_clock(w);
        } else {
            c.poll.stop();
            c.clock.stop();
        }
    });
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

    fn fetched(&self, w: &MainWindow, revision: u64, result: Result<Snapshot, CallError>) {
        let s = w.global::<ComputersState>();
        if revision != self.revision.get() {
            self.schedule(POLL_AGAIN);
            return;
        }
        match result {
            Ok(data) => self.apply(w, data),
            // An agent without this feature. Ask again when the page is opened next.
            Err(CallError::Status { code: 404, .. }) => {
                s.set_available(false);
                return;
            }
            Err(_) => {}
        }
        let pairing = s.get_step() != "" || self.incoming.borrow().is_some();
        self.schedule(if pairing { POLL_PAIRING } else { POLL_IDLE });
    }

    fn apply(&self, w: &MainWindow, data: Snapshot) {
        let s = w.global::<ComputersState>();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        s.set_available(true);
        s.set_can_search(data.discovery != "unavailable");
        apply_settings(&s, &data.settings);
        update_rows(
            &s.get_nearby(),
            data.nearby.iter().map(nearby_view).collect(),
        );
        update_rows(
            &s.get_computers(),
            data.peers.iter().map(|p| computer_view(p, now)).collect(),
        );

        match data.incoming_pair {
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
                s.set_incoming_name(display_name(&incoming.name).into());
                s.set_incoming_code(group_code(&incoming.code).into());
                self.incoming.replace(Some(incoming.session));
            }
            None => self.clear_incoming(&s),
        }
        self.sync_clock(w);
    }

    fn clear_incoming(&self, s: &ComputersState) {
        self.incoming.replace(None);
        self.incoming_deadline.set(None);
        s.set_incoming_code("".into());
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

    fn toggle_add(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        if s.get_step() == "" {
            s.set_pair_error("".into());
            s.set_step("list".into());
            self.fetch();
        } else {
            self.cancel_pair(w);
            s.set_step("".into());
        }
    }

    fn start_pair(&self, w: &MainWindow, target: Target) {
        self.drop_session();
        let s = w.global::<ComputersState>();
        let attempt = self.attempt.get() + 1;
        self.attempt.set(attempt);
        s.set_step("list".into());
        s.set_pair_busy(true);
        s.set_pair_error("".into());
        s.set_pair_action("".into());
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
                    s.set_pair_name(display_name(&started.name).into());
                }
                self.session.replace(Some(started.session));
                self.code_deadline.set(Some(
                    Instant::now() + Duration::from_secs(started.expires_in),
                ));
                s.set_pair_code("".into());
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
            let result = api.call(&path, Some(&json!({ "code": code })), PAIR_TIMEOUT);
            let _ = slint::invoke_from_event_loop(move || {
                with(|c, w| c.code_answered(w, attempt, result));
            });
        });
    }

    fn code_answered(&self, w: &MainWindow, attempt: u64, result: Result<Paired, CallError>) {
        if attempt != self.attempt.get() {
            self.fetch();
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
                s.set_step("".into());
                crate::notifications::show(&self.window, format!("Paired with {name}"), false);
                self.fetch();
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
        s.set_pair_countdown("".into());
        s.set_pair_error(text.into());
        s.set_pair_action("Get a new code".into());
    }

    fn retry(&self, w: &MainWindow) {
        let s = w.global::<ComputersState>();
        if self.session.borrow().is_some() {
            s.set_pair_error("".into());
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
        s.set_pair_action("".into());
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

fn display_name(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        "Computer".into()
    } else {
        name
    }
}

fn os_name(os: &str) -> &'static str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        _ => "Computer",
    }
}

fn nearby_view(n: &Nearby) -> NearbyComputerView {
    NearbyComputerView {
        id: n.id.as_str().into(),
        name: display_name(&n.name).into(),
        os: os_name(&n.os).into(),
    }
}

fn computer_view(p: &Computer, now: u64) -> ComputerView {
    let name = display_name(&p.name);
    let os = os_name(&p.os);
    let connected = p.state == "connected";
    let (status, tone, detail) = match p.state.as_str() {
        "connected" => ("Connected", "green", os.to_owned()),
        "connecting" => ("Connecting…", "neutral", os.to_owned()),
        "needs_pairing" => ("Pair again", "red", os.to_owned()),
        "incompatible" => (
            "Needs update",
            "neutral",
            format!("Update Slipstream on {name}"),
        ),
        "paused" => ("Sync is off", "neutral", os.to_owned()),
        _ => {
            let seen = match p.last_seen {
                Some(at) => format!("last seen {}", fmt_ago(Some(at), now).to_lowercase()),
                None => "not seen yet".to_owned(),
            };
            ("Offline", "neutral", format!("{os} · {seen}"))
        }
    };
    let refused = |refuses: bool, text: &str| -> SharedString {
        if connected && refuses {
            format!("{name} {text}").into()
        } else {
            SharedString::new()
        }
    };
    ComputerView {
        id: p.id.as_str().into(),
        status: status.into(),
        tone: tone.into(),
        detail: detail.into(),
        connected,
        needs_pairing: p.state == "needs_pairing",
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
            format!("Update Slipstream on {name} and on this computer, then try again.")
        }
        "self" => "That's this computer.".into(),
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

    const PAYLOAD: &str = r#"{
        "this":{"id":"aa","name":"Studio PC","os":"windows"},"discovery":"on",
        "settings":{"enabled":true,"collections":true,"write_clipboard":false,"text":true,"links":true,"images":true,
                    "files":false,"max_file_mb":256},
        "nearby":[{"id":"bb","name":"Living  room","os":"linux"}],
        "peers":[
          {"id":"c1","name":"Studio Mac","os":"macos","state":"connected","last_seen":1000,
           "allow_send":true,"allow_receive":true,"sync_collections":true,
           "peer_accepts":false,"peer_sends":true,"peer_collections":false},
          {"id":"c2","name":"Laptop","os":"windows","state":"offline","last_seen":700,
           "allow_send":true,"allow_receive":false,"peer_accepts":false,"peer_sends":false}],
        "incoming_pair":{"session":"s1","name":"Work PC","os":"windows","code":"048213",
                         "expires_in":97}}"#;

    fn status(code: u16, body: &str) -> CallError {
        let body: Value = serde_json::from_str(body).unwrap();
        CallError::Status {
            code,
            error: body["error"].as_str().unwrap_or("").into(),
            body,
        }
    }

    #[test]
    fn documented_payload_becomes_plain_rows() {
        let data: Snapshot = serde_json::from_str(PAYLOAD).unwrap();
        assert!(!data.settings.write_clipboard && !data.settings.files);
        assert_eq!(data.settings.max_file_mb, 256);
        assert_eq!(nearby_view(&data.nearby[0]).name, "Living room");
        let incoming = data.incoming_pair.unwrap();
        assert_eq!(group_code(&incoming.code), "048 213");

        let mac = computer_view(&data.peers[0], 1010);
        assert_eq!(
            (mac.status.as_str(), mac.tone.as_str()),
            ("Connected", "green")
        );
        assert_eq!(mac.send_note, "Studio Mac isn't receiving right now");
        assert_eq!(mac.receive_note, "");
        assert!(mac.sync_collections && data.settings.collections);
        assert_eq!(
            mac.collections_note,
            "Studio Mac isn't syncing collections right now"
        );
        // What the other side allows is only known while connected.
        let laptop = computer_view(&data.peers[1], 1010);
        assert_eq!(laptop.status, "Offline");
        assert_eq!(laptop.detail, "Windows · last seen 5 min ago");
        assert_eq!(laptop.send_note, "");
    }

    #[test]
    fn every_state_has_a_plain_label() {
        let label = |state: &str| {
            let p = Computer {
                name: "Mac".into(),
                state: state.into(),
                ..Default::default()
            };
            let v = computer_view(&p, 0);
            (v.status.to_string(), v.detail.to_string())
        };
        assert_eq!(label("connecting").0, "Connecting…");
        assert_eq!(label("needs_pairing").0, "Pair again");
        assert_eq!(label("incompatible").1, "Update Slipstream on Mac");
        assert_eq!(label("paused").0, "Sync is off");
        assert_eq!(label("offline").1, "Computer · not seen yet");
    }

    #[test]
    fn typed_and_pasted_codes() {
        assert_eq!(digits("482 193"), "482193");
        assert_eq!(digits(" 48-21\n93 7"), "482193");
        assert_eq!(digits("abc"), "");
        assert_eq!(countdown(Duration::from_millis(96_200)), "Expires in 1:37");
        assert_eq!(countdown(Duration::from_secs(5)), "Expires in 0:05");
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
    fn older_agent_and_error_codes_are_told_apart() {
        let result: Result<Snapshot, _> =
            serve("404 Not Found", "").call("/api/peers", None, GET_TIMEOUT);
        assert!(matches!(result, Err(CallError::Status { code: 404, .. })));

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
