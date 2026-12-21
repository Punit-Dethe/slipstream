use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex, Weak,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use cloudwind_shelf_core::sqlite::{LibraryPending, SqliteStore};
use serde::{Deserialize, Serialize};

use super::{
    drive::{self, Drive, Shutdown, SignIn, SignInState},
    files, Engine, ItemFiles, LanFiles, Limits, ObjectStore, Status, Tick,
};
use crate::{peer::library::LibrarySync, runtime::Runtime, wake::Wake};

pub(super) const BACKUP_PREFIX: &str = "slipstream/v1/";
const PREFS: &str = "cloud_backup_preferences";
const RESET: u8 = 1;
const FLUSH: u8 = 2;
const FILES: u8 = 4;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Account {
    #[default]
    NotAvailable,
    SignedOut,
    WaitingForBrowser,
    SignedIn,
    SignInAgain,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Activity {
    #[default]
    Paused,
    Syncing,
    UpToDate,
    Offline,
    RateLimited,
    OverLimit,
    Error,
    Deleting,
    DeleteFailed,
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Snapshot {
    account: Account,
    email: Option<String>,
    enabled: bool,
    collections_enabled: bool,
    activity: Activity,
    last_sync: Option<i64>,
    backed_up: u64,
    waiting: u64,
    over_limit: u64,
    bytes_used: u64,
    drive_free: Option<u64>,
    limits: Limits,
    deletion_pending: bool,
    message: Option<&'static str>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    SignIn,
    Cancel,
    SyncNow,
    SignOut,
    DeleteBackup,
    SetEnabled {
        enabled: bool,
    },
    SetLimits {
        file_bytes: u64,
        total_bytes: u64,
        reserve_bytes: u64,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Prefs {
    enabled: bool,
    limits: Limits,
    deleting: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: true,
            limits: Limits::default(),
            deleting: None,
        }
    }
}

type SignInDone = Box<dyn FnOnce(&io::Result<()>) + Send>;

pub(crate) trait Login: Send + Sync + 'static {
    type Store: ObjectStore;
    fn state(&self) -> SignInState;
    fn start(&self, done: SignInDone) -> io::Result<()>;
    fn cancel(&self);
    fn sign_out(&self) -> io::Result<()>;
    fn sign_in_again(&self);
    fn scope(&self) -> io::Result<String>;
    fn connect(&self, shelf: Arc<SqliteStore>) -> io::Result<(Self::Store, Shutdown)>;
    fn delete_backup(store: &Self::Store) -> io::Result<()>;
}

impl Login for Arc<SignIn> {
    type Store = Drive;
    fn state(&self) -> SignInState {
        SignIn::state(self)
    }
    fn start(&self, done: SignInDone) -> io::Result<()> {
        self.start_notifying(done).map(drop)
    }
    fn cancel(&self) {
        self.cancel_sign_in();
    }
    fn sign_out(&self) -> io::Result<()> {
        SignIn::sign_out(self)
    }
    fn sign_in_again(&self) {
        SignIn::sign_in_again(self);
    }
    fn scope(&self) -> io::Result<String> {
        self.account_scope()
    }
    fn connect(&self, shelf: Arc<SqliteStore>) -> io::Result<(Drive, Shutdown)> {
        let drive = Drive::new(self.clone(), shelf)?;
        let stop = drive.shutdown_handle();
        Ok((drive, stop))
    }
    fn delete_backup(store: &Drive) -> io::Result<()> {
        store.delete_backup()
    }
}

struct Lan {
    runtime: Weak<Runtime>,
    library: Arc<LibrarySync>,
}

impl LanFiles for Lan {
    fn fetch(&self, item: &LibraryPending, allowed: &dyn Fn() -> bool) -> io::Result<bool> {
        let Some(runtime) = self.runtime.upgrade() else {
            return Ok(false);
        };
        let Some(peers) = runtime.peers.get() else {
            return Ok(false);
        };
        self.library.fetch_from_lan(peers, item, allowed)
    }
}

struct Job {
    stop: Shutdown,
    wake: Arc<Wake>,
    flags: AtomicU8,
    cancelled: AtomicBool,
    deleting: bool,
}

impl Job {
    fn signal(&self, flags: u8) {
        self.flags.fetch_or(flags, Ordering::Relaxed);
        self.wake.wake();
    }

    fn stop(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.stop.stop();
        self.wake.wake();
    }
}

#[derive(Default)]
struct State {
    prefs: Prefs,
    snapshot: Snapshot,
    job: Option<Arc<Job>>,
    blocked: bool,
    flush_on_start: bool,
    closed: bool,
}

#[derive(Default)]
struct Schedule {
    failures: u32,
    retry_at: i64,
}

impl Schedule {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Trying while offline costs nothing, and nothing else reports that the network is back.
    fn fail(&mut self, now: i64, offline: bool) {
        let longest = if offline { 60 } else { 900 };
        self.retry_at = now.saturating_add((5 << self.failures.min(8)).min(longest));
        self.failures = self.failures.saturating_add(1);
    }

    fn tick(&mut self, now: i64, due: i64, flags: u8) -> Option<bool> {
        if flags & RESET != 0 {
            self.reset();
        }
        if now >= self.retry_at && (now >= due || flags != 0) {
            Some(flags & FLUSH != 0)
        } else {
            None
        }
    }

    fn deadline(&self, due: i64) -> i64 {
        due.max(self.retry_at)
    }
}

pub(crate) struct Service<A: Login = Arc<SignIn>> {
    auth: Option<A>,
    runtime: Weak<Runtime>,
    shelf: Arc<SqliteStore>,
    device: String,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    lan: Arc<dyn LanFiles>,
    lan_only: Arc<dyn ItemFiles>,
    state: Mutex<State>,
}

impl Service {
    pub(crate) fn install(
        runtime: &Arc<Runtime>,
        state_dir: &Path,
        shelf: Arc<SqliteStore>,
        library: Arc<LibrarySync>,
        device: String,
    ) -> anyhow::Result<()> {
        let lan = Arc::new(Lan {
            runtime: Arc::downgrade(runtime),
            library,
        });
        let auth = if drive::available() {
            match SignIn::open(state_dir) {
                Ok(auth) => auth,
                Err(_) => {
                    runtime.record_error("Could not open Google sign-in".into());
                    None
                }
            }
        } else {
            None
        };
        let service = Self::new(runtime, shelf, device, auth, lan, unix_time)?;
        let _ = runtime.cloud_backup.set(service.clone());
        service.reconcile();
        Ok(())
    }
}

impl<A: Login> Service<A> {
    fn new(
        runtime: &Arc<Runtime>,
        shelf: Arc<SqliteStore>,
        device: String,
        auth: Option<A>,
        lan: Arc<dyn LanFiles>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        let prefs = shelf
            .try_meta(PREFS)?
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or_default();
        let lan_only = files::lan_only(shelf.clone(), lan.clone());
        *runtime.item_files.write().unwrap() = Some(lan_only.clone());
        Ok(Arc::new(Self {
            auth,
            runtime: Arc::downgrade(runtime),
            shelf,
            device,
            clock: Arc::new(clock),
            lan,
            lan_only,
            state: Mutex::new(State {
                prefs,
                ..State::default()
            }),
        }))
    }

    fn sign_in_state(&self) -> (Account, Option<String>) {
        match self.auth.as_ref().map(Login::state) {
            None => (Account::NotAvailable, None),
            Some(SignInState::SignedOut) => (Account::SignedOut, None),
            Some(SignInState::WaitingForBrowser) => (Account::WaitingForBrowser, None),
            Some(SignInState::SignedIn { email }) => (Account::SignedIn, Some(email)),
            Some(SignInState::NeedsSignInAgain) => (Account::SignInAgain, None),
        }
    }

    fn collections_enabled(&self) -> bool {
        self.runtime
            .upgrade()
            .is_some_and(|rt| rt.with_shelf_settings(|s| s.device_sync.collections))
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let collections_enabled = self.collections_enabled();
        let state = self.state.lock().unwrap();
        let (account, email) = self.sign_in_state();
        Snapshot {
            account,
            email,
            enabled: state.prefs.enabled,
            collections_enabled,
            limits: state.prefs.limits,
            deletion_pending: state.prefs.deleting.is_some(),
            message: if account == Account::SignedIn
                && state.prefs.deleting.as_ref().is_some_and(|account| {
                    self.auth
                        .as_ref()
                        .and_then(|auth| auth.scope().ok())
                        .as_ref()
                        != Some(account)
                }) {
                Some("Sign in to the Google account whose backup you were deleting.")
            } else {
                state.snapshot.message
            },
            ..state.snapshot.clone()
        }
    }

    fn save(&self, state: &mut State, prefs: Prefs) -> anyhow::Result<()> {
        self.shelf
            .set_meta(PREFS, &serde_json::to_string(&prefs)?)?;
        state.prefs = prefs;
        Ok(())
    }

    pub(crate) fn action(self: &Arc<Self>, action: Action) -> anyhow::Result<Snapshot> {
        let auth = self
            .auth
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Cloud backup is unavailable"))?;
        let collections = self.collections_enabled();
        {
            let mut state = self.state.lock().unwrap();
            anyhow::ensure!(!state.closed, "Slipstream is quitting");
            let mut prefs = state.prefs.clone();
            match action {
                Action::SignIn => {
                    let service = Arc::downgrade(self);
                    if prefs.deleting.is_none() && !prefs.enabled {
                        prefs.enabled = true;
                        self.save(&mut state, prefs)?;
                    }
                    auth.start(Box::new(move |result| {
                        if let Some(service) = service.upgrade() {
                            if let Err(err) = result {
                                if err.kind() != io::ErrorKind::Interrupted {
                                    service.state.lock().unwrap().snapshot.message =
                                        Some("Could not sign in to Google. Try again.");
                                }
                            }
                            service.reconcile();
                        }
                    }))?;
                    state.snapshot.message = None;
                }
                Action::Cancel => {
                    auth.cancel();
                    state.snapshot.message = None;
                }
                Action::SyncNow => {
                    anyhow::ensure!(
                        collections
                            && prefs.enabled
                            && prefs.deleting.is_none()
                            && matches!(auth.state(), SignInState::SignedIn { .. }),
                        "Cloud backup is paused"
                    );
                    if let Some(job) = state
                        .job
                        .as_ref()
                        .filter(|job| !job.cancelled.load(Ordering::Relaxed))
                    {
                        job.signal(RESET | FLUSH);
                    } else {
                        state.flush_on_start = true;
                    }
                    state.snapshot.activity = Activity::Syncing;
                }
                Action::SignOut => {
                    anyhow::ensure!(
                        state.snapshot.activity != Activity::Deleting,
                        "Backup deletion is still running"
                    );
                    let matching = auth
                        .scope()
                        .ok()
                        .is_some_and(|scope| prefs.deleting.as_deref() == Some(&scope));
                    auth.sign_out()?;
                    self.stop_job(&mut state);
                    if matching && prefs.deleting.take().is_some() {
                        self.save(&mut state, prefs)?;
                    }
                    state.snapshot = Snapshot::default();
                }
                Action::DeleteBackup => {
                    let scope = auth.scope()?;
                    anyhow::ensure!(
                        prefs
                            .deleting
                            .as_ref()
                            .is_none_or(|account| account == &scope),
                        "Sign in to the Google account whose backup you were deleting."
                    );
                    prefs.enabled = false;
                    prefs.deleting = Some(scope);
                    self.save(&mut state, prefs)?;
                    if !state.job.as_ref().is_some_and(|job| job.deleting) {
                        self.stop_job(&mut state);
                    }
                }
                Action::SetEnabled { enabled } => {
                    anyhow::ensure!(prefs.deleting.is_none(), "Finish deleting the backup first");
                    prefs.enabled = enabled;
                    self.save(&mut state, prefs)?;
                    if !enabled {
                        self.stop_job(&mut state);
                    }
                }
                Action::SetLimits {
                    file_bytes,
                    total_bytes,
                    reserve_bytes,
                } => {
                    prefs.limits = Limits {
                        file_bytes,
                        total_bytes,
                        reserve_bytes,
                        ..prefs.limits
                    };
                    self.save(&mut state, prefs)?;
                    if let Some(job) = &state.job {
                        job.signal(RESET);
                    }
                }
            }
            state.blocked = false;
        }
        self.reconcile();
        Ok(self.snapshot())
    }

    pub(crate) fn wake(&self, reset: bool) {
        if let Some(job) = &self.state.lock().unwrap().job {
            job.signal(if reset { RESET } else { 0 });
        }
    }

    fn stop_job(&self, state: &mut State) {
        if let Some(job) = &state.job {
            job.stop();
        }
        self.install_files(self.lan_only.clone());
        state.snapshot.activity = if !state.closed && state.prefs.deleting.is_some() {
            Activity::Deleting
        } else {
            Activity::Paused
        };
        state.flush_on_start = false;
    }

    pub(crate) fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        if let Some(auth) = &self.auth {
            auth.cancel();
        }
        self.stop_job(&mut state);
    }

    fn install_files(&self, files: Arc<dyn ItemFiles>) {
        if let Some(rt) = self.runtime.upgrade() {
            *rt.item_files.write().unwrap() = Some(files);
        }
    }

    pub(crate) fn reconcile(self: &Arc<Self>) {
        let Some(auth) = &self.auth else { return };
        let Some(rt) = self.runtime.upgrade() else {
            return;
        };
        let collections = rt.with_shelf_settings(|s| s.device_sync.collections);
        let mut state = self.state.lock().unwrap();
        if state.closed || rt.is_shutdown() {
            return;
        }
        if rt
            .peers
            .get()
            .is_some_and(|peers| peers.take_cloud_departure())
        {
            if auth.sign_out().is_err() {
                auth.sign_in_again();
                rt.record_error("Could not clear the saved Google sign-in".into());
            }
            self.stop_job(&mut state);
            state.snapshot = Snapshot::default();
            return;
        }
        let scope = auth.scope().ok();
        let deleting = scope.is_some() && scope == state.prefs.deleting;
        let sync =
            scope.is_some() && state.prefs.deleting.is_none() && state.prefs.enabled && collections;
        if let Some(job) = &state.job {
            if (job.deleting && deleting) || (!job.deleting && sync) {
                job.signal(0);
            } else {
                self.stop_job(&mut state);
            }
            return;
        }
        if !(deleting || sync) || state.blocked {
            return;
        }
        let scope = scope.unwrap();
        if let Err(error) = self.start(&mut state, auth, scope, deleting) {
            state.blocked = true;
            state.snapshot.activity = if deleting {
                Activity::DeleteFailed
            } else {
                Activity::Error
            };
            rt.record_error(format!("Could not start cloud backup ({})", error.kind()));
        }
    }

    fn start(
        self: &Arc<Self>,
        state: &mut State,
        auth: &A,
        scope: String,
        deleting: bool,
    ) -> io::Result<()> {
        let (store, stop) = auth.connect(self.shelf.clone())?;
        let job = Arc::new(Job {
            stop,
            wake: Wake::new(),
            flags: AtomicU8::new(if state.flush_on_start && !deleting {
                RESET | FLUSH
            } else {
                0
            }),
            cancelled: AtomicBool::new(false),
            deleting,
        });
        let service = self.clone();
        let run = job.clone();
        thread::Builder::new()
            .name("cloud-backup".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let result = if deleting {
                    service.delete(&store, &scope, &run)
                } else {
                    service.sync(store, &scope, &run)
                };
                let mut state = service.state.lock().unwrap();
                if let Err(err) = result {
                    if !run.cancelled.load(Ordering::Relaxed) {
                        state.blocked = true;
                        if let Some(auth) = &service.auth {
                            if io_kind(&err) == Some(io::ErrorKind::NotConnected) {
                                auth.sign_in_again();
                            }
                        }
                        state.snapshot.activity = if deleting {
                            Activity::DeleteFailed
                        } else {
                            Activity::Error
                        };
                    }
                }
                service.install_files(service.lan_only.clone());
                state.job = None;
                drop(state);
                service.reconcile();
            })?;
        state.snapshot.activity = if deleting {
            Activity::Deleting
        } else {
            Activity::Syncing
        };
        state.snapshot.message = None;
        state.flush_on_start = false;
        state.job = Some(job);
        Ok(())
    }

    fn delete(&self, store: &A::Store, scope: &str, job: &Job) -> anyhow::Result<()> {
        A::delete_backup(store)?;
        let mut state = self.state.lock().unwrap();
        if !job.cancelled.load(Ordering::Relaxed) {
            self.shelf.cloud_bind_account("")?;
            let mut prefs = state.prefs.clone();
            prefs.deleting = None;
            if let Some(auth) = &self.auth {
                if auth.scope().as_deref().ok() == Some(scope) {
                    auth.sign_out()?;
                }
            }
            self.save(&mut state, prefs)?;
            state.snapshot = Snapshot::default();
        }
        Ok(())
    }

    fn sync(&self, store: A::Store, scope: &str, job: &Arc<Job>) -> anyhow::Result<()> {
        self.shelf.cloud_bind_account(scope)?;
        let mut limits = self.state.lock().unwrap().prefs.limits;
        let clock = self.clock.clone();
        let mut engine = Engine::new(
            self.shelf.clone(),
            store,
            move || clock(),
            self.device.clone(),
            limits,
        )?;
        let mut last_refresh_policy = None;
        let files = engine.file_handle();
        files.set_lan_files(Some(self.lan.clone()));
        let weak_job = Arc::downgrade(job);
        files.on_work(move || {
            if let Some(job) = weak_job.upgrade() {
                job.signal(FILES);
            }
        });
        {
            let _state = self.state.lock().unwrap();
            if job.cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.install_files(Arc::new(files.clone()));
        }
        let wake = job.wake.hook();
        let (events, overflow) = self.shelf.subscribe_bounded_with_wake(move || {
            wake();
        });
        let result = (|| {
            let mut schedule = Schedule::default();
            let mut due = i64::MIN;
            let mut quota_due = i64::MIN;
            loop {
                if job.cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let Some(rt) = self.runtime.upgrade() else {
                    return Ok(());
                };
                let now = (self.clock)();
                let (all_on_lan, removed) = rt
                    .peers
                    .get()
                    .map(|p| p.cloud_devices())
                    .unwrap_or_default();
                let flags = job.flags.swap(0, Ordering::Relaxed);
                let new_limits = self.state.lock().unwrap().prefs.limits;
                if limits != new_limits {
                    limits = new_limits;
                    engine.set_limits(limits);
                    due = now;
                }
                if let Some(previous) = last_refresh_policy.replace(all_on_lan) {
                    if previous != all_on_lan {
                        engine.change_poll_interval(previous, all_on_lan);
                        due = engine.next_due(now)?;
                    }
                }
                if flags & RESET != 0 {
                    engine.poll_sooner(now);
                    due = now;
                }
                if events.try_iter().count() != 0 || overflow.swap(false, Ordering::Relaxed) {
                    if self.shelf.cloud_dirty_pending()? {
                        due = now;
                    }
                }
                if let Some(flush) = schedule.tick(now, due, flags) {
                    let tip = self.shelf.library_tip()?;
                    let result = if let Some(kind) = files.take_error().filter(|kind| {
                        *kind == io::ErrorKind::NotConnected
                            || flags & RESET == 0 && retry_activity(*kind).is_some()
                    }) {
                        Err(io::Error::from(kind).into())
                    } else {
                        engine.tick(Tick {
                            all_devices_on_lan: all_on_lan,
                            removed_devices: Some(&removed),
                            flush,
                        })
                    };
                    if tip != self.shelf.library_tip()? {
                        self.shelf.wake_peer_feed();
                    }
                    let (activity, status) = match result {
                        Ok(status) => {
                            schedule.reset();
                            due = engine.next_due(now)?;
                            let activity = if status.waiting != 0 || due <= now + 1 {
                                Activity::Syncing
                            } else if status.over_limit != 0 {
                                Activity::OverLimit
                            } else if status.error || status.unreadable_state {
                                Activity::Error
                            } else {
                                Activity::UpToDate
                            };
                            (activity, status)
                        }
                        Err(err) => {
                            let activity = match io_kind(&err) {
                                Some(io::ErrorKind::NotConnected) => return Err(err),
                                Some(kind) => retry_activity(kind).unwrap_or(Activity::Error),
                                None => Activity::Error,
                            };
                            schedule.fail(now, activity == Activity::Offline);
                            due = now;
                            (activity, engine.status())
                        }
                    };
                    let usage = if schedule.failures == 0 && now >= quota_due {
                        quota_due = now.saturating_add(900);
                        match engine.store().usage() {
                            Ok(usage) => Some(usage.available),
                            Err(err) if err.kind() == io::ErrorKind::NotConnected => {
                                return Err(err.into())
                            }
                            Err(_) => None,
                        }
                    } else {
                        None
                    };
                    let mut state = self.state.lock().unwrap();
                    if !job.cancelled.load(Ordering::Relaxed) {
                        let snapshot = &mut state.snapshot;
                        snapshot.activity = activity;
                        if activity == Activity::UpToDate {
                            snapshot.last_sync = Some(now);
                        }
                        if usage.is_some() || snapshot.backed_up != status.backed_up {
                            snapshot.bytes_used = self.shelf.cloud_backup_bytes()?;
                        }
                        if let Some(free) = usage {
                            snapshot.drive_free = free;
                        }
                        apply_counts(snapshot, status);
                    }
                }
                let delay = schedule.deadline(due).saturating_sub((self.clock)()).max(0) as u64;
                job.wake.wait(Duration::from_secs(delay));
            }
        })();
        job.stop.stop();
        files.stop();
        result
    }
}

fn apply_counts(snapshot: &mut Snapshot, status: Status) {
    snapshot.waiting = status.waiting;
    snapshot.backed_up = status.backed_up;
    snapshot.over_limit = status.over_limit;
}

fn retry_activity(kind: io::ErrorKind) -> Option<Activity> {
    match kind {
        io::ErrorKind::NetworkDown
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::ConnectionRefused
        | io::ErrorKind::TimedOut => Some(Activity::Offline),
        io::ErrorKind::ResourceBusy => Some(Activity::RateLimited),
        io::ErrorKind::StorageFull => Some(Activity::OverLimit),
        _ => None,
    }
}

fn io_kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error
        .chain()
        .find_map(|err| err.downcast_ref::<io::Error>().map(io::Error::kind))
}

fn unix_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs() as i64)
}

pub(crate) fn handle(
    stream: &mut std::net::TcpStream,
    runtime: &Runtime,
    method: &str,
    body: &[u8],
) {
    handle_service(stream, runtime.cloud_backup.get(), method, body);
}

fn handle_service<A: Login>(
    stream: &mut std::net::TcpStream,
    service: Option<&Arc<Service<A>>>,
    method: &str,
    body: &[u8],
) {
    use crate::web::write_response;
    let result = match method {
        "GET" => Ok(service.map_or_else(Snapshot::default, |service| service.snapshot())),
        "POST" => serde_json::from_slice::<Action>(body)
            .map_err(|_| anyhow::anyhow!("Invalid cloud backup action"))
            .and_then(|action| {
                service
                    .ok_or_else(|| anyhow::anyhow!("Cloud backup is unavailable"))?
                    .action(action)
            }),
        _ => {
            write_response(stream, "405 Method Not Allowed", "application/json", b"{}");
            return;
        }
    };
    let (status, body) = match result {
        Ok(snapshot) => ("200 OK", serde_json::to_vec(&snapshot).unwrap()),
        Err(err) => (
            "400 Bad Request",
            serde_json::to_vec(&serde_json::json!({ "error": err.to_string() })).unwrap(),
        ),
    };
    write_response(stream, status, "application/json", &body);
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
