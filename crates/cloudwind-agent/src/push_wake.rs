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
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

use crate::paired_devices::{PairedDevices, PushRegistration};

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
    Failed,
}

/// Sends one wake: `(relay base URL, registration, opaque pairing id)`.
pub(crate) type WakeSender = Arc<dyn Fn(&str, &PushRegistration, &str) -> WakeOutcome + Send + Sync>;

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
    /// How long to wait for the woken phone to reach the outbox.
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
            grace: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(45),
            min_interval: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30 * 60),
            max_attempts: 2,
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
    queue: Weak<dyn WakeQueue>,
    sender: WakeSender,
    timing: Timing,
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
    ) -> Arc<Self> {
        Arc::new(Self {
            relay,
            paired,
            queue,
            sender,
            timing,
            state: Mutex::new(State::default()),
            cv: Condvar::new(),
        })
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
        // An open app or Instant receive listener picks new items up within this window.
        if self.wait_for_contact(device_id, started, self.timing.grace) {
            return;
        }
        let mut attempts = 0;
        loop {
            {
                let Some(queue) = self.queue.upgrade() else {
                    return;
                };
                if !queue.has_pending_for(device_id) || queue.has_event_listener(device_id) {
                    return;
                }
            }
            let Some(reg) = self.paired.push_registration(device_id) else {
                return;
            };
            let now = Instant::now();
            let next = self.lock().devices.get(device_id).and_then(|d| d.next_allowed);
            if let Some(next) = next.filter(|n| *n > now) {
                // Backing off: wait it out if short, else leave it to the phone's periodic check.
                let hold = next - now;
                if hold > self.timing.max_hold || self.wait_for_contact(device_id, started, hold) {
                    return;
                }
                continue;
            }
            if attempts >= self.timing.max_attempts {
                return;
            }
            attempts += 1;
            let sent_at = Instant::now();
            match (self.sender)(&self.relay, &reg, device_id) {
                WakeOutcome::Sent => {
                    self.note_sent(device_id, sent_at);
                    if self.wait_for_contact(device_id, sent_at, self.timing.connect_timeout) {
                        return;
                    }
                    self.note_failure(device_id);
                }
                WakeOutcome::Gone => {
                    self.paired.clear_push_if_token(device_id, &reg.fcm_token);
                    return;
                }
                WakeOutcome::RateLimited | WakeOutcome::Failed => {
                    self.note_failure(device_id);
                    return;
                }
            }
        }
    }
}

/// Production sender: `POST <relay>/v1/wake {"token","ticket","pc"}` with a client built per wake.
pub(crate) fn http_sender() -> WakeSender {
    Arc::new(|relay: &str, reg: &PushRegistration, pc: &str| {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .user_agent("slipstream-pc")
            .build();
        let body = serde_json::json!({ "token": reg.fcm_token, "ticket": reg.ticket, "pc": pc });
        match agent.post(&format!("{relay}/v1/wake")).send_json(body) {
            Ok(_) => WakeOutcome::Sent,
            Err(ureq::Error::Status(410, _)) => WakeOutcome::Gone,
            Err(ureq::Error::Status(429, _)) => WakeOutcome::RateLimited,
            Err(_) => WakeOutcome::Failed,
        }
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
            connect_timeout: Duration::from_millis(150),
            min_interval: Duration::from_millis(40),
            max_backoff: Duration::from_millis(400),
            max_attempts: 2,
            max_hold: Duration::from_millis(200),
        }
    }

    fn rig(outcome: WakeOutcome, timing: Timing, register: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let paired = Arc::new(PairedDevices::load(dir.path(), None).unwrap());
        let offer = paired.create_offer(1).unwrap();
        let (dev, _) = paired.redeem_offer(&offer, Some("Phone"), 2).unwrap().unwrap();
        if register {
            let reg = PushRegistration::new("fcm-token-0123456789abcdef", TICKET, 3).unwrap();
            assert!(paired.set_push(&dev.id, Some(reg)));
        }
        let queue = Arc::new(FakeQueue { pending: AtomicBool::new(true), listener: AtomicBool::new(false) });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let sender: WakeSender = Arc::new(move |relay, reg, pc| {
            log.lock().unwrap().push((relay.to_owned(), reg.fcm_token.clone(), pc.to_owned()));
            outcome
        });
        let q: Arc<dyn WakeQueue> = queue.clone();
        let wake = PushWake::new("https://relay.test".into(), paired.clone(), Arc::downgrade(&q), sender, timing);
        Rig { _dir: dir, paired, queue, sent, wake, dev: dev.id }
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
        assert_eq!(normalize_relay_url(" https://slipstream-wake.example.workers.dev/ ").as_deref(),
            Some("https://slipstream-wake.example.workers.dev"));
        assert_eq!(normalize_relay_url("http://127.0.0.1:8787").as_deref(), Some("http://127.0.0.1:8787"));
        assert!(normalize_relay_url("http://example.com").is_none());
        assert!(normalize_relay_url("").is_none());
        assert!(normalize_relay_url("https://a b").is_none());
        // An empty config value disables push wake even if the build has a default.
        assert!(resolve_relay_url(Some("")).is_none());
        assert_eq!(resolve_relay_url(Some("https://r.example")).as_deref(), Some("https://r.example"));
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
        assert_eq!(log, vec![("https://relay.test".into(), "fcm-token-0123456789abcdef".into(), r.dev.clone())]);
    }

    #[test]
    fn no_wake_when_the_phone_is_already_connected_or_has_no_registration() {
        // Contact during the grace period (app open / Instant receive picked it up).
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.wake.on_ready(&r.dev);
        r.wake.note_contact(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 0);

        // An Instant receive listener is parked.
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.queue.listener.store(true, Ordering::SeqCst);
        r.wake.on_ready(&r.dev);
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
    fn unanswered_wakes_are_bounded_and_back_off() {
        let r = rig(WakeOutcome::Sent, fast(), true);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        // Two attempts per episode, spaced by the backoff, then give up.
        assert_eq!(sent(&r), 2);
        let failures = r.wake.lock().devices.get(&r.dev).map(|d| d.failures).unwrap();
        assert_eq!(failures, 2);

        // A new batch right away is held by the backoff (80 ms) and gets one more try at most.
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert!(sent(&r) <= 4);

        // With a long backoff the next episode gives up immediately (fallback: periodic check).
        let mut t = fast();
        t.max_hold = Duration::from_millis(1);
        t.min_interval = Duration::from_secs(60);
        t.max_backoff = Duration::from_secs(600);
        let r = rig(WakeOutcome::Failed, t, true);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1);
        r.wake.on_ready(&r.dev);
        wait_idle(&r);
        assert_eq!(sent(&r), 1, "backoff must suppress the next wake");
        // Contact from the phone clears the backoff.
        r.wake.note_contact(&r.dev);
        assert!(r.wake.lock().devices.get(&r.dev).unwrap().next_allowed.is_none());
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

    #[test]
    fn no_thread_or_state_until_items_are_ready() {
        let r = rig(WakeOutcome::Sent, fast(), true);
        assert!(r.wake.lock().devices.is_empty());
        r.wake.note_contact(&r.dev);
        assert!(r.wake.lock().devices.is_empty());
        assert_eq!(sent(&r), 0);
    }
}
