//! Slipstream push wake: when the phone outbox gets items for a phone that is not talking to us,
//! ask the `slipstream-wake` relay (relay/, a Cloudflare Worker) to send that phone a
//! high-priority FCM data message `{t:"wake", p:<device id>}`. The phone then connects over the
//! LAN and pulls the outbox as usual. Nothing but the wake signal leaves the LAN.
//!
//! Cost model: no thread or HTTP client exists until items are queued for a phone with a push
//! registration. Each wake episode runs on one short-lived thread per phone (grace, wake, wait
//! for the phone, back off) and then exits. Later batches while an episode runs are coalesced
//! into it. See docs/PUSH_WAKE_SETUP.md and docs/LAN_PROTOCOL.md.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak},
    time::{Duration, Instant},
};

use crate::paired_devices::{PairedDevices, PushRegistration};

/// Decision log, `<state>/lan/push_wake.log`: one line per wake decision and registration change,
/// so "why didn't my phone wake?" has an answer. Never holds tokens or tickets; phones appear as a
/// short hash of their pairing id. Kept under ~64 KB (one `.old` generation).
pub(crate) const LOG_FILE: &str = "push_wake.log";
const LOG_MAX_BYTES: u64 = 64 * 1024;

pub(crate) fn log_event(path: Option<&Path>, device_id: &str, msg: &str) {
    use sha2::{Digest, Sha256};
    use std::io::Write as _;
    let Some(path) = path else {
        return;
    };
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    let digest = Sha256::digest(device_id.as_bytes());
    let line = format!(
        "{} phone#{:02x}{:02x}{:02x} {msg}\n",
        utc_stamp(crate::paired_devices::now_secs()),
        digest[0],
        digest[1],
        digest[2]
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// `YYYY-MM-DD HH:MM:SSZ` (UTC) without a date crate.
fn utc_stamp(unix: u64) -> String {
    let (days, secs) = (unix / 86_400, unix % 86_400);
    // Civil-from-days (Howard Hinnant), valid for every date after 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Build-time default relay URL (`SLIPSTREAM_WAKE_RELAY_URL=https://… cargo build`), used when
/// `config.json` has no `slipstream_wake_relay_url`. An empty config value turns push wake off.
const BUILD_RELAY_URL: Option<&str> = option_env!("SLIPSTREAM_WAKE_RELAY_URL");

/// Picks the relay URL: the config value when present (empty disables), else the build default.
pub(crate) fn resolve_relay_url(configured: Option<&str>) -> Option<String> {
    normalize_relay_url(configured.or(BUILD_RELAY_URL).unwrap_or(""))
}

/// `https://…` only (plain `http://` is accepted for `localhost`/`127.0.0.1` testing).
pub(crate) fn normalize_relay_url(raw: &str) -> Option<String> {
    let url = raw.trim().trim_end_matches('/');
    let lower = url.to_ascii_lowercase();
    let scheme_ok = lower.starts_with("https://")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost");
    (scheme_ok && url.len() <= 512 && !url.chars().any(|c| c.is_whitespace() || c.is_control()))
        .then(|| url.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeOutcome {
    /// The relay handed the wake to FCM.
    Sent,
    /// FCM says the token is dead: forget it until the phone sends a new one.
    Gone,
    RateLimited,
    /// Relay error (its HTTP status) or unreachable (`0`). Retried within the episode.
    Failed(u16),
}

/// Sends one wake: `(relay base URL, registration, opaque pairing id)`.
pub(crate) type WakeSender =
    Arc<dyn Fn(&str, &PushRegistration, &str) -> WakeOutcome + Send + Sync>;

/// What push wake needs to know about the queue (the phone outbox in production).
pub(crate) trait WakeQueue: Send + Sync {
    fn has_pending_for(&self, device_id: &str) -> bool;
    fn has_event_listener(&self, device_id: &str) -> bool;
}

impl WakeQueue for crate::outbox::Outbox {
    fn has_pending_for(&self, device_id: &str) -> bool {
        crate::outbox::Outbox::has_pending_for(self, device_id)
    }
    fn has_event_listener(&self, device_id: &str) -> bool {
        crate::outbox::Outbox::has_event_listener(self, device_id)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// Time for an open app or Instant receive listener to fetch the items before waking.
    pub grace: Duration,
    /// How long a phone that is listening has to react. One that does not has gone: a closed app
    /// or a lost network leaves its last request parked here for up to 45 s.
    pub listener_grace: Duration,
    /// When the phone has not contacted the PC for this long (or never since the PC started) it is
    /// not running the app, so the wake goes out at once instead of after `grace`. `None` always
    /// waits out `grace`.
    pub idle_skip_grace_after: Option<Duration>,
    /// How long to wait after the first wake. A phone reacts within 3 s, also from deep sleep.
    /// One that does not has mostly not got the message, so it is sent once more.
    pub first_timeout: Duration,
    /// How long to wait for the woken phone to reach the outbox after that.
    pub connect_timeout: Duration,
    /// Minimum spacing between wakes for one phone; also the first backoff step.
    pub min_interval: Duration,
    pub max_backoff: Duration,
    /// Wakes per episode before giving up to the phone's periodic check.
    pub max_attempts: u32,
    /// Longest an episode waits for its backoff to expire before giving up.
    pub max_hold: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            // Short grace when the phone just contacted us (open app turning around between
            // long-polls). A parked `/outbox?wait=` or `/events?wait=` skips wake immediately;
            // a silent phone skips even this 250 ms grace.
            grace: Duration::from_millis(250),
            listener_grace: Duration::from_secs(1),
            idle_skip_grace_after: Some(Duration::from_secs(5)),
            first_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(20),
            min_interval: Duration::from_secs(10),
            // Cap backoff at `max_hold` (60 s) so a new user send is never silently dropped
            // for 30 minutes after an earlier missed wake (there is no idle periodic poller).
            max_backoff: Duration::from_secs(60),
            max_attempts: 3,
            max_hold: Duration::from_secs(60),
        }
    }
}

#[derive(Default)]
struct DeviceState {
    running: bool,
    /// More items arrived while an episode was finishing; run it again.
    dirty: bool,
    /// When items last became ready; contact after this means the phone is on it.
    ready_at: Option<Instant>,
    failures: u32,
    next_allowed: Option<Instant>,
}

#[derive(Default)]
struct State {
    /// Last outbox / events request per phone.
    contact: HashMap<String, Instant>,
    devices: HashMap<String, DeviceState>,
}

pub(crate) struct PushWake {
    relay: String,
    paired: Arc<PairedDevices>,
    group: OnceLock<Weak<crate::peer::PeerManager>>,
    queue: Weak<dyn WakeQueue>,
    sender: WakeSender,
    timing: Timing,
    /// [`LOG_FILE`] path; `None` logs nothing (tests).
    log: Option<PathBuf>,
    state: Mutex<State>,
    cv: Condvar,
}

impl PushWake {
    pub(crate) fn new(
        relay: String,
        paired: Arc<PairedDevices>,
        queue: Weak<dyn WakeQueue>,
        sender: WakeSender,
        timing: Timing,
        log: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            relay,
            paired,
            group: OnceLock::new(),
            queue,
            sender,
            timing,
            log,
            state: Mutex::new(State::default()),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn set_group(&self, group: &Arc<crate::peer::PeerManager>) {
        let _ = self.group.set(Arc::downgrade(group));
    }

    fn log(&self, device_id: &str, msg: &str) {
        log_event(self.log.as_deref(), device_id, msg);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The phone reached the outbox or event routes: it is awake and will drain.
    pub(crate) fn note_contact(&self, device_id: &str) {
        let now = Instant::now();
        let mut s = self.lock();
        match s.contact.get_mut(device_id) {
            Some(at) => *at = now,
            None => {
                s.contact.insert(device_id.to_owned(), now);
            }
        }
        if let Some(d) = s.devices.get_mut(device_id) {
            d.failures = 0;
            d.next_allowed = None;
        }
        drop(s);
        self.cv.notify_all();
    }

    /// Items became visible to `device_id`. Runs under the outbox lock: only signals or spawns.
    pub(crate) fn on_ready(self: &Arc<Self>, device_id: &str) {
        {
            let mut s = self.lock();
            let d = s.devices.entry(device_id.to_owned()).or_default();
            if d.running {
                d.dirty = true;
                d.ready_at = Some(Instant::now());
                return;
            }
            d.running = true;
            d.dirty = false;
            d.ready_at = Some(Instant::now());
        }
        let me = self.clone();
        let dev = device_id.to_owned();
        let spawned = std::thread::Builder::new()
            .name("push-wake".into())
            .stack_size(256 * 1024)
            .spawn(move || loop {
                me.run_episode(&dev);
                if !me.finish(&dev) {
                    break;
                }
            });
        if spawned.is_err() {
            if let Some(d) = self.lock().devices.get_mut(device_id) {
                d.running = false;
            }
        }
    }

    /// Ends an episode; returns `true` if more items arrived meanwhile and it should run again.
    fn finish(&self, device_id: &str) -> bool {
        let mut s = self.lock();
        let Some(d) = s.devices.get_mut(device_id) else {
            return false;
        };
        if d.dirty {
            d.dirty = false;
            return true;
        }
        d.running = false;
        false
    }

    /// Waits up to `dur` for the phone to contact us after `since`. Returns `true` on contact.
    fn wait_for_contact(&self, device_id: &str, since: Instant, dur: Duration) -> bool {
        let contacted = |s: &State| s.contact.get(device_id).is_some_and(|at| *at >= since);
        let s = self.lock();
        let (s, _) = self
            .cv
            .wait_timeout_while(s, dur, |s| !contacted(s))
            .unwrap_or_else(|e| e.into_inner());
        contacted(&s)
    }

    fn note_sent(&self, device_id: &str, at: Instant) {
        let mut s = self.lock();
        let d = s.devices.entry(device_id.to_owned()).or_default();
        d.next_allowed = Some(at + self.timing.min_interval);
    }

    fn note_failure(&self, device_id: &str) {
        let mut s = self.lock();
        let d = s.devices.entry(device_id.to_owned()).or_default();
        d.failures = d.failures.saturating_add(1);
        let shift = d.failures.saturating_sub(1).min(16);
        let backoff = self
            .timing
            .min_interval
            .saturating_mul(1u32 << shift)
            .min(self.timing.max_backoff);
        d.next_allowed = Some(Instant::now() + backoff);
    }

    fn run_episode(&self, device_id: &str) {
        let started = self
            .lock()
            .devices
            .get(device_id)
            .and_then(|d| d.ready_at)
            .unwrap_or_else(Instant::now);
        // An open app or Instant receive listener picks new items up within this window. A phone
        // that has been silent for a while is not running the app, so do not make it wait.
        let silent = self.timing.idle_skip_grace_after.is_some_and(|cut| {
            self.lock()
                .contact
                .get(device_id)
                .is_none_or(|at| started.saturating_duration_since(*at) > cut)
        });
        if silent {
            self.log(
                device_id,
                "phone has been silent, waking it without waiting",
            );
        } else if self.wait_for_contact(device_id, started, self.timing.grace) {
            self.log(
                device_id,
                "phone connected by itself (app open), no wake needed",
            );
            return;
        }
        let mut attempts = 0;
        let mut left = false;
        loop {
            {
                let Some(queue) = self.queue.upgrade() else {
                    return;
                };
                if !queue.has_pending_for(device_id) {
                    self.log(device_id, "nothing pending any more, no wake needed");
                    return;
                }
                if !left && queue.has_event_listener(device_id) {
                    drop(queue);
                    if self.wait_for_contact(device_id, started, self.timing.listener_grace) {
                        self.log(device_id, "phone is listening, no wake needed");
                        return;
                    }
                    self.log(device_id, "phone was listening but does not react, waking it");
                    left = true;
                    continue;
                }
            }
            let group = self.group.get().and_then(Weak::upgrade);
            let registration = group
                .as_ref()
                .and_then(|peers| peers.group_phone(device_id))
                .and_then(|phone| phone.push)
                .or_else(|| self.paired.push_registration(device_id));
            let Some(reg) = registration else {
                self.log(
                    device_id,
                    "no push registration from this phone, cannot wake it (items wait until the app is opened)",
                );
                return;
            };
            let now = Instant::now();
            let next = self
                .lock()
                .devices
                .get(device_id)
                .and_then(|d| d.next_allowed);
            if let Some(next) = next.filter(|n| *n > now) {
                // Backing off: wait it out if short, else leave it to the phone's periodic check.
                let hold = next - now;
                if hold > self.timing.max_hold {
                    self.log(
                        device_id,
                        &format!(
                            "backing off after unanswered wakes ({} s left), gave up for now",
                            hold.as_secs()
                        ),
                    );
                    return;
                }
                if self.wait_for_contact(device_id, started, hold) {
                    self.log(device_id, "phone connected");
                    return;
                }
                continue;
            }
            if attempts >= self.timing.max_attempts {
                self.log(
                    device_id,
                    &format!("no answer after {attempts} wake(s), gave up for now"),
                );
                return;
            }
            attempts += 1;
            let sent_at = Instant::now();
            match (self.sender)(&self.relay, &reg, device_id) {
                WakeOutcome::Sent => {
                    self.note_sent(device_id, sent_at);
                    self.log(device_id, "wake sent (relay accepted it)");
                    // A phone that did not answer before is likely off or away.
                    let again = attempts == 1
                        && self
                            .lock()
                            .devices
                            .get(device_id)
                            .is_some_and(|d| d.failures == 0);
                    let patience = if again {
                        self.timing.first_timeout
                    } else {
                        self.timing.connect_timeout
                    };
                    if self.wait_for_contact(device_id, sent_at, patience) {
                        let ms = sent_at.elapsed().as_millis();
                        self.log(
                            device_id,
                            &format!("phone connected {ms} ms after the wake"),
                        );
                        return;
                    }
                    self.log(
                        device_id,
                        &format!(
                            "phone did not connect within {} s of the wake",
                            patience.as_secs()
                        ),
                    );
                    if !again {
                        self.note_failure(device_id);
                    }
                }
                WakeOutcome::Gone => {
                    self.log(device_id, "relay returned 410 (FCM token dead), registration forgotten until the phone sends a new one");
                    self.paired.clear_push_if_token(device_id, &reg.fcm_token);
                    if let Some(peers) = group {
                        if peers
                            .group_phone(device_id)
                            .and_then(|member| member.push)
                            .is_some_and(|current| current.fcm_token == reg.fcm_token)
                        {
                            let _ = peers.mesh_phone_push(device_id, None);
                        }
                    }
                    return;
                }
                WakeOutcome::RateLimited => {
                    // The items must not be forgotten: asked again after the pause, like any error.
                    self.log(device_id, "relay returned 429 (rate limited)");
                    self.note_failure(device_id);
                }
                WakeOutcome::Failed(status) => {
                    if status == 0 {
                        self.log(device_id, "relay unreachable");
                    } else {
                        self.log(device_id, &format!("relay returned {status}"));
                    }
                    // Often transient (the PC just woke, Wi-Fi coming up): retry after the
                    // backoff while it stays within `max_hold`, up to `max_attempts`.
                    self.note_failure(device_id);
                }
            }
        }
    }
}

/// Production sender: `POST <relay>/v1/wake {"token","ticket","pc"}`.
/// Reuses a warm TLS connection across rapid sends within 60 s, then drops it so steady-state
/// idle RAM stays zero.
pub(crate) fn http_sender() -> WakeSender {
    const AGENT_IDLE_TTL: Duration = Duration::from_secs(60);
    let cached: Arc<Mutex<Option<(ureq::Agent, Instant)>>> = Arc::new(Mutex::new(None));
    Arc::new(move |relay: &str, reg: &PushRegistration, pc: &str| {
        let agent = {
            let mut slot = cached.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((existing, last_used)) = slot.as_ref() {
                if last_used.elapsed() < AGENT_IDLE_TTL {
                    existing.clone()
                } else {
                    *slot = None;
                    ureq::AgentBuilder::new()
                        .timeout_connect(Duration::from_secs(5))
                        .timeout(Duration::from_secs(15))
                        .user_agent("slipstream-pc")
                        .build()
                }
            } else {
                ureq::AgentBuilder::new()
                    .timeout_connect(Duration::from_secs(5))
                    .timeout(Duration::from_secs(15))
                    .user_agent("slipstream-pc")
                    .build()
            }
        };
        let body = serde_json::json!({ "token": reg.fcm_token, "ticket": reg.ticket, "pc": pc });
        let outcome = match agent.post(&format!("{relay}/v1/wake")).send_json(body) {
            Ok(_) => WakeOutcome::Sent,
            Err(ureq::Error::Status(410, _)) => WakeOutcome::Gone,
            Err(ureq::Error::Status(429, _)) => WakeOutcome::RateLimited,
            Err(ureq::Error::Status(code, _)) => WakeOutcome::Failed(code),
            Err(_) => WakeOutcome::Failed(0),
        };
        let mut slot = cached.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(outcome, WakeOutcome::Sent) {
            *slot = Some((agent, Instant::now()));
        } else {
            // Drop potentially stale/broken pooled socket on error.
            *slot = None;
        }
        outcome
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    struct FakeQueue {
        pending: AtomicBool,
        listener: AtomicBool,
    }
    impl WakeQueue for FakeQueue {
        fn has_pending_for(&self, _: &str) -> bool {
            self.pending.load(Ordering::SeqCst)
        }
        fn has_event_listener(&self, _: &str) -> bool {
            self.listener.load(Ordering::SeqCst)
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        paired: Arc<PairedDevices>,
        queue: Arc<FakeQueue>,
        sent: Arc<Mutex<Vec<(String, String, String)>>>,
        wake: Arc<PushWake>,
        dev: String,
    }

    fn fast() -> Timing {
        Timing {
            grace: Duration::from_millis(60),
            listener_grace: Duration::from_millis(60),
            idle_skip_grace_after: None,
            first_timeout: Duration::from_millis(150),
            connect_timeout: Duration::from_millis(150),
            min_interval: Duration::from_millis(40),
            max_backoff: Duration::from_millis(400),
            max_attempts: 3,
            max_hold: Duration::from_millis(200),
        }
    }

    fn rig(outcome: WakeOutcome, timing: Timing, register: bool) -> Rig {
        rig_seq(vec![outcome], timing, register)
    }

    /// The relay answers `outcomes` in order, then repeats the last one.
    fn rig_seq(outcomes: Vec<WakeOutcome>, timing: Timing, register: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let paired = Arc::new(PairedDevices::load(dir.path(), None).unwrap());
        let (dev, _) = paired.insert_device(Some("Phone"), 2).unwrap();
        if register {
            let reg = PushRegistration::new("fcm-token-0123456789abcdef", TICKET, 3).unwrap();
            assert!(paired.set_push(&dev.id, Some(reg)));
        }
        let queue = Arc::new(FakeQueue {
            pending: AtomicBool::new(true),
            listener: AtomicBool::new(false),
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let sender: WakeSender = Arc::new(move |relay, reg, pc| {
            let mut log = log.lock().unwrap();
            log.push((relay.to_owned(), reg.fcm_token.clone(), pc.to_owned()));
            outcomes[(log.len() - 1).min(outcomes.len() - 1)]
        });
        let q: Arc<dyn WakeQueue> = queue.clone();
        let log_path = dir.path().join(LOG_FILE);
        let wake = PushWake::new(
            "https://relay.test".into(),
            paired.clone(),
            Arc::downgrade(&q),
            sender,
            timing,
            Some(log_path),
        );
        Rig {
            _dir: dir,
            paired,
            queue,
            sent,
            wake,
            dev: dev.id,
        }
    }

    fn log_text(r: &Rig) -> String {
        std::fs::read_to_string(r._dir.path().join(LOG_FILE)).unwrap_or_default()
    }

    fn wait_idle(r: &Rig) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while r.wake.lock().devices.get(&r.dev).is_some_and(|d| d.running) {
            assert!(Instant::now() < deadline, "episode did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn sent(r: &Rig) -> usize {
        r.sent.lock().unwrap().len()
    }

    #[test]
    fn relay_url_must_be_https_or_loopback() {
        assert_eq!(
            normalize_relay_url(" https://slipstream-wake.example.workers.dev/ ").as_deref(),
            Some("https://slipstream-wake.example.workers.dev")
        );
        assert_eq!(
            normalize_relay_url("http://127.0.0.1:8787").as_deref(),
            Some("http://127.0.0.1:8787")
        );
        assert!(normalize_relay_url("http://example.com").is_none());
        assert!(normalize_relay_url("").is_none());
        assert!(normalize_relay_url("https://a b").is_none());
        // An empty config value disables push wake even if the build has a default.
        assert!(resolve_relay_url(Some("")).is_none());
        assert_eq!(
            resolve_relay_url(Some("https://r.example")).as_deref(),
            Some("https://r.example")
        );
    }

    #[test]
    fn wakes_once_when_the_phone_is_silent_then_stops_when_it_connects() {
        let mut t = fast();
        t.connect_timeout = Duration::from_secs(5);
        let r = rig(WakeOutcome::Sent, t, true);
        r.wake.on_ready(&r.dev);
        // Two more batches while the episode runs are coalesced into it.
        r.wake.on_ready(&r.dev);
        r.wake.on_ready(&r.dev);
        let deadline = Instant::now() + Duration::from_secs(5);
        while sent(&r) == 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        // The woken phone reaches the outbox and drains it.
        r.wake.note_contact(&r.dev);
        r.queue.pending.store(false, Ordering::SeqCst);
        wait_idle(&r);
        let log = r.sent.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![(
                "https://relay.test".into(),
                "fcm-token-0123456789abcdef".into(),
                r.dev.clone()
            )]
        );
    }

    #[test]
    fn a_silent_phone_is_woken_without_waiting_out_the_grace_period() {
        let timing = Timing {
            grace: Duration::from_secs(5),
            idle_skip_grace_after: Some(Duration::from_millis(50)),
            ..fast()
        };
        let r = rig(WakeOutcome::Sent, timing, true);
        let t0 = Instant::now();
        r.wake.on_ready(&r.dev);
        while sent(&r) == 0 && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sent(&r), 1);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "woke only after {:?}",
            t0.elapsed()
        );

        // Recent contact: the open app gets the whole grace period to fetch the items itself.
        let timing = Timing {
            grace: Duration::from_millis(300),
            idle_skip_grace_after: Some(Duration::from_secs(30)),
            ..fast()
        };
        let r = rig(WakeOutcome::Sent, timing, true);
        r.wake.note_contact(&r.dev);
        r.wake.on_ready(&r.dev);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&r), 0, "must still be inside the grace period");
        wait_idle(&r);
        assert!(sent(&r) >= 1);
    }

    #[test]
    fn no_wake_when_the_phone_is_already_connected_or_has_no_registration() {
        // Contact during the grace period (app open / Instant receive picked it up).
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.wake.on_ready(&r.dev);
        r.wake.note_contact(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);

        // The phone is listening and asks for the items.
        let timing = Timing {
            listener_grace: Duration::from_secs(5),
            ..fast()
        };
        let r = rig(WakeOutcome::Sent, timing, true);
        r.queue.listener.store(true, Ordering::SeqCst);
        r.wake.on_ready(&r.dev);
        std::thread::sleep(Duration::from_millis(100));
        r.wake.note_contact(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);

        // Nothing pending any more (delivered during the grace period).
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.queue.pending.store(false, Ordering::SeqCst);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);

        // Old phone / no Google Play services: no registration, behaves exactly as before.
        let r = rig(WakeOutcome::Sent, fast(), false);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);
    }

    #[test]
    fn a_phone_that_left_while_listening_is_woken() {
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.queue.listener.store(true, Ordering::SeqCst);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert!(sent(&r) >= 1);
        assert!(log_text(&r).contains("does not react"));
    }

    #[test]
    fn unanswered_wakes_are_bounded_and_back_off() {
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        // One wake, one soon after in case it got lost, one more after the backoff, then give up.
        assert_eq!(sent(&r), 3);
        let failures = r
            .wake
            .lock()
            .devices
            .get(&r.dev)
            .map(|d| d.failures)
            .unwrap();
        assert_eq!(failures, 2);

        // A new batch right away is held by the backoff (80 ms) and gets one more try at most.
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert!(sent(&r) <= 6);

        // With a long backoff the next episode gives up immediately (fallback: periodic check).
        let mut t = fast();
        t.max_hold = Duration::from_millis(1);
        t.min_interval = Duration::from_secs(60);
        t.max_backoff = Duration::from_secs(600);
        let r = rig(WakeOutcome::Failed(502), t, true);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1, "backoff must suppress the next wake");
        // Contact from the phone clears the backoff.
        r.wake.note_contact(&r.dev);
        assert!(r
            .wake
            .lock()
            .devices
            .get(&r.dev)
            .unwrap()
            .next_allowed
            .is_none());
    }

    #[test]
    fn dead_token_is_forgotten() {
        let r = rig(WakeOutcome::Gone, fast(), true);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1);
        assert!(r.paired.push_registration(&r.dev).is_none());
        // Nothing more is sent until the phone registers again.
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1);
    }

    /// The owner's report: a paired phone whose push registration never reached the PC. The PC
    /// cannot wake it and says so in the decision log (it used to return silently).
    #[test]
    fn missing_registration_is_logged_and_nothing_is_sent() {
        let r = rig(WakeOutcome::Sent, fast(), false);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);
        let log = log_text(&r);
        assert!(
            log.contains("no push registration from this phone"),
            "{log}"
        );
        assert!(
            !log.contains(&r.dev),
            "the log names phones by a short hash only"
        );
    }

    /// Google can deliver a wake late or not at all.
    #[test]
    fn a_lost_wake_is_soon_sent_again_but_not_to_a_phone_that_is_away() {
        let mut t = fast();
        t.first_timeout = Duration::from_millis(100);
        t.connect_timeout = Duration::from_secs(1);
        let r = rig(WakeOutcome::Sent, t, true);
        let start = Instant::now();
        r.wake.on_ready(&r.dev);
        while sent(&r) < 2 {
            assert!(start.elapsed() < Duration::from_secs(5), "not sent again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() < Duration::from_millis(900), "{:?}", start.elapsed());
        wait_idle(&r);
        assert_eq!(sent(&r), 3);

        // Nobody answered. The next one has the usual pace from the start.
        std::thread::sleep(t.max_backoff);
        r.wake.on_ready(&r.dev);
        while sent(&r) < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(sent(&r), 4);
        r.wake.note_contact(&r.dev);
        r.queue.pending.store(false, Ordering::SeqCst);
        wait_idle(&r);
    }

    /// A transient relay failure (PC just woke, Wi-Fi still coming up) is retried within the
    /// episode instead of waiting for the next send or the app to be opened.
    #[test]
    fn transient_relay_failure_is_retried() {
        let mut t = fast();
        t.connect_timeout = Duration::from_secs(5);
        let r = rig_seq(vec![WakeOutcome::Failed(0), WakeOutcome::Sent], t, true);
        r.wake.on_ready(&r.dev);
        let deadline = Instant::now() + Duration::from_secs(5);
        while sent(&r) < 2 {
            assert!(Instant::now() < deadline, "the failed wake was not retried");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.wake.note_contact(&r.dev);
        r.queue.pending.store(false, Ordering::SeqCst);
        wait_idle(&r);
        assert_eq!(sent(&r), 2);
        let log = log_text(&r);
        assert!(log.contains("relay unreachable"), "{log}");
        assert!(log.contains("wake sent"), "{log}");
        assert!(log.contains("phone connected"), "{log}");
        assert!(!log.contains("fcm-token"), "never log the token");
    }

    #[test]
    fn a_wake_that_came_too_soon_is_sent_again() {
        let mut t = fast();
        t.connect_timeout = Duration::from_secs(5);
        let r = rig_seq(vec![WakeOutcome::RateLimited, WakeOutcome::Sent], t, true);
        r.wake.on_ready(&r.dev);
        let deadline = Instant::now() + Duration::from_secs(5);
        while sent(&r) < 2 {
            assert!(Instant::now() < deadline, "the refused wake was not sent again");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.wake.note_contact(&r.dev);
        wait_idle(&r);
    }

    #[test]
    fn decision_log_lines_and_rotation() {
        assert_eq!(utc_stamp(0), "1970-01-01 00:00:00Z");
        // The owner's pairing time: 2026-12-08 23:52:26 IST.
        assert_eq!(utc_stamp(1_796_754_146), "2026-12-08 18:22:26Z");
        assert_eq!(utc_stamp(951_782_400), "2000-02-29 00:00:00Z");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOG_FILE);
        log_event(Some(&path), "dev-0123456789abcdef", "wake sent");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.ends_with(" wake sent\n") && text.contains(" phone#"),
            "{text}"
        );
        assert!(!text.contains("dev-0123456789abcdef"));
        std::fs::write(&path, vec![b'x'; LOG_MAX_BYTES as usize + 1]).unwrap();
        log_event(Some(&path), "dev-0123456789abcdef", "after rotation");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("after rotation"));
        assert!(path.with_extension("log.old").exists());
        log_event(None, "dev-x", "ignored");
    }

    #[test]
    fn no_thread_or_state_until_items_are_ready() {
        let r = rig(WakeOutcome::Sent, fast(), true);
        assert!(r.wake.lock().devices.is_empty());
        r.wake.note_contact(&r.dev);
        assert!(r.wake.lock().devices.is_empty());
        assert_eq!(sent(&r), 0);
    }
}
