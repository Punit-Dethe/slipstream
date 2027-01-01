use std::{
    io,
    path::Path,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cloudwind_shelf_core::sqlite::{LibraryPending, SqliteStore};
use serde::{Deserialize, Serialize};

use super::{
    Engine, ItemFiles, LanFiles, Limits, ObjectStore, Status, Tick,
    devices::{self, Devices, Publication},
    drive::{self, Drive, Shutdown, SignIn, SignInState},
    files, hub,
};
use crate::{peer::library::LibrarySync, runtime::Runtime, wake::Wake};

pub(super) const BACKUP_PREFIX: &str = "slipstream/v1/";
const PREFS: &str = "cloud_backup_preferences";
const RESET: u8 = 1;
const FLUSH: u8 = 2;
const FILES: u8 = 4;
const OPENED: u8 = 8;
const FAST: u8 = 16;
const ACTIVE_SECONDS: i64 = 600;
const FAST_SECONDS: i64 = 180;

#[derive(Clone, Copy)]
struct Polling {
    active_until: i64,
    fast_until: i64,
}

impl Polling {
    fn new() -> Self {
        Self {
            active_until: i64::MIN,
            fast_until: i64::MIN,
        }
    }

    fn update(&mut self, now: i64, flags: u8, activity: bool) -> bool {
        let after_quiet = flags & OPENED != 0 && now >= self.active_until;
        if activity || flags & (OPENED | FAST) != 0 {
            self.active_until = now.saturating_add(ACTIVE_SECONDS);
        }
        if flags & FAST != 0 {
            self.fast_until = now.saturating_add(FAST_SECONDS);
        }
        after_quiet || flags & (FAST | RESET) != 0
    }

    fn interval(&self, now: i64) -> i64 {
        if now < self.fast_until {
            5
        } else if now < self.active_until {
            60
        } else {
            300
        }
    }

    fn boundary(&self, now: i64) -> i64 {
        [self.active_until, self.fast_until]
            .into_iter()
            .filter(|&time| time > now)
            .min()
            .unwrap_or(i64::MAX)
    }
}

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
    Switching,
    Restoring,
}

/// A sign-in to a different Google account than this device last used, waiting for the user's
/// answer to the warning (ACCOUNT_AND_ALL.md section 3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Switch {
    /// The devices this device will leave.
    devices: Vec<String>,
    group_conflict: bool,
    /// Changes made here that have not reached another device yet.
    unsent: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Snapshot {
    account: Account,
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    switch: Option<Switch>,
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
    ChooseAccount,
    Cancel,
    SyncNow,
    Opened,
    SignOut,
    DeleteBackup,
    DeleteBackupOnly,
    SetEnabled {
        enabled: bool,
    },
    SetLimits {
        file_bytes: u64,
        total_bytes: u64,
        reserve_bytes: u64,
    },
    /// Answer the switch warning: optionally save a copy to `copy`, then leave the old group,
    /// wipe this device and join the new account.
    SwitchAccount {
        copy: Option<String>,
    },
    CancelSwitch,
    /// Replace this device's data with a saved copy. Allowed while no sync with Google runs.
    RestoreCopy {
        path: String,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Prefs {
    enabled: bool,
    limits: Limits,
    /// The account this device last synced with. A sign-in to another one is a switch.
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    deleting: Option<String>,
    delete_only: bool,
    deletion_complete: bool,
    introduction: Option<(String, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_introduction: Option<(String, u64)>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: true,
            limits: Limits::default(),
            account: None,
            deleting: None,
            delete_only: false,
            deletion_complete: false,
            introduction: None,
            pending_introduction: None,
        }
    }
}

type SignInDone = Box<dyn FnOnce(&io::Result<()>) + Send>;

pub(crate) trait Login: Send + Sync + 'static {
    type Store: ObjectStore;
    fn state(&self) -> SignInState;
    fn start(&self, done: SignInDone) -> io::Result<()>;
    fn start_switch(&self, done: SignInDone) -> io::Result<()> {
        self.start(done)
    }
    fn accept_switch(&self) -> io::Result<()> {
        Ok(())
    }
    fn cancel_switch(&self) -> io::Result<()> {
        self.sign_out()
    }
    fn cancel(&self);
    fn sign_out(&self) -> io::Result<()>;
    fn sign_in_again(&self);
    fn scope(&self) -> io::Result<String>;
    fn group_account(&self) -> io::Result<String> {
        self.scope().map(|id| crate::peer::members::account_id(&id))
    }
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

    fn start_switch(&self, done: SignInDone) -> io::Result<()> {
        SignIn::start_switch(self, done)
    }

    fn accept_switch(&self) -> io::Result<()> {
        SignIn::accept_switch(self)
    }

    fn cancel_switch(&self) -> io::Result<()> {
        SignIn::cancel_switch(self)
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
    fn group_account(&self) -> io::Result<String> {
        SignIn::group_account(self)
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

    fn epoch(&self) -> u64 {
        self.runtime
            .upgrade()
            .and_then(|runtime| {
                runtime
                    .peers
                    .get()
                    .map(|peers| peers.collection_links_epoch())
            })
            .unwrap_or(0)
    }

    fn discard_completed_parts(&self, hash: &str) {
        self.library.discard_completed_parts(hash);
    }
}

struct Job {
    stop: Shutdown,
    wake: Arc<Wake>,
    flags: AtomicU8,
    cancelled: AtomicBool,
    deleting: bool,
    collections: bool,
    devices: Option<Arc<Devices>>,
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
    fast_on_start: bool,
    signing_in: Option<u64>,
    signing_out: bool,
    leaving: bool,
    /// A switch or a restore is replacing this device's data; nothing syncs meanwhile.
    replacing: bool,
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
    hub_url: OnceLock<url::Url>,
    hub: OnceLock<hub::Hub>,
    state: Mutex<State>,
    job_done: Condvar,
}

impl Service {
    pub(crate) fn install(
        runtime: &Arc<Runtime>,
        state_dir: &Path,
        shelf: Arc<SqliteStore>,
        library: Arc<LibrarySync>,
        device: String,
        hub_url: Option<url::Url>,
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
        if let Some(url) = hub_url {
            let _ = service.hub_url.set(url);
            if let Some(peers) = runtime.peers.get() {
                let removed = Arc::downgrade(&service);
                let network = removed.clone();
                peers.set_cloud_hooks(
                    move || {
                        if let Some(service) = removed.upgrade() {
                            service.rotate_hub();
                        }
                    },
                    move || {
                        if let Some(service) = network.upgrade() {
                            service.wake(true);
                        }
                    },
                );
            }
        }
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
            hub_url: OnceLock::new(),
            hub: OnceLock::new(),
            state: Mutex::new(State {
                prefs,
                ..State::default()
            }),
            job_done: Condvar::new(),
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
        let scope = self.auth.as_ref().and_then(|auth| auth.scope().ok());
        let switching = account == Account::SignedIn
            && !state.replacing
            && self.switching_to(&state, scope.as_deref());
        let mut snapshot = Snapshot {
            account,
            email,
            switch: None,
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
            } else if self
                .runtime
                .upgrade()
                .and_then(|rt| rt.peers.get().cloned())
                .is_some_and(|peers| peers.members.set_aside(&self.device))
            {
                Some("Your other devices use a different Google account.")
            } else {
                state.snapshot.message
            },
            ..state.snapshot.clone()
        };
        drop(state);
        // Read outside the state lock: the device list takes its own lock.
        snapshot.switch = switching.then(|| self.switch_details());
        snapshot
    }

    fn last_account(&self, state: &State) -> Option<String> {
        state.prefs.account.clone().or_else(|| {
            // Devices that synced before switches were known.
            self.shelf
                .try_meta("cloud_account")
                .ok()
                .flatten()
                .filter(|account| !account.is_empty())
        })
    }

    /// Signed in to a different Google account than the one this device last synced with.
    fn switching_to(&self, state: &State, scope: Option<&str>) -> bool {
        scope.is_some_and(|scope| {
            state.prefs.deleting.is_none()
                && (self.last_account(state).is_some_and(|last| last != scope)
                    || self.group_switch())
        })
    }

    fn group_switch(&self) -> bool {
        let Some(account) = self
            .auth
            .as_ref()
            .and_then(|auth| auth.group_account().ok())
        else {
            return false;
        };
        let rt = self.runtime.upgrade();
        let Some(peers) = rt.as_ref().and_then(|rt| rt.peers.get()) else {
            return false;
        };
        peers.members.own_account().as_ref() != Some(&account)
            && peers
                .members
                .group_account()
                .is_some_and(|group| group != account)
    }

    fn switch_details(&self) -> Switch {
        let devices = self
            .runtime
            .upgrade()
            .and_then(|rt| {
                rt.peers.get().map(|peers| {
                    let own = peers.members.own().id;
                    let mut names: Vec<String> = peers
                        .members
                        .list()
                        .into_iter()
                        .filter(|member| member.live() && member.id != own)
                        .map(|member| member.name.v)
                        .collect();
                    names.sort();
                    names
                })
            })
            .unwrap_or_default();
        Switch {
            devices,
            group_conflict: self.group_switch(),
            unsent: self.shelf.unsent_changes().unwrap_or(0),
        }
    }

    fn save(&self, state: &mut State, prefs: Prefs) -> anyhow::Result<()> {
        self.shelf
            .set_meta(PREFS, &serde_json::to_string(&prefs)?)?;
        state.prefs = prefs;
        Ok(())
    }

    pub(crate) fn action(self: &Arc<Self>, action: Action) -> anyhow::Result<Snapshot> {
        if matches!(action, Action::Opened) {
            self.opened();
            return Ok(self.snapshot());
        }
        if let Action::RestoreCopy { path } = action {
            // Restoring never needs Google.
            self.restore(path)?;
            return Ok(self.snapshot());
        }
        let auth = self.auth.as_ref().ok_or_else(|| {
            anyhow::anyhow!("Google backup isn't running. Restart Perch and try again")
        })?;
        let collections = self.collections_enabled();
        {
            let mut state = self.state.lock().unwrap();
            anyhow::ensure!(!state.closed, "Perch is quitting");
            anyhow::ensure!(
                !state.replacing,
                "Perch is replacing the data on this computer"
            );
            let mut prefs = state.prefs.clone();
            anyhow::ensure!(
                !state.signing_out || matches!(action, Action::SignOut),
                "Signing out of Google"
            );
            match action {
                Action::Opened | Action::RestoreCopy { .. } => unreachable!(),
                Action::SwitchAccount { copy } => {
                    let scope = auth.scope()?;
                    anyhow::ensure!(
                        self.switching_to(&state, Some(&scope)),
                        "This computer already uses this Google account"
                    );
                    self.stop_job(&mut state);
                    state.replacing = true;
                    state.snapshot.activity = Activity::Switching;
                    state.snapshot.message = None;
                    let service = self.clone();
                    let started = thread::Builder::new()
                        .name("account-switch".into())
                        .stack_size(512 * 1024)
                        .spawn(move || service.switch_account(scope, copy));
                    if let Err(err) = started {
                        state.replacing = false;
                        state.snapshot.activity = Activity::Paused;
                        return Err(err.into());
                    }
                }
                Action::CancelSwitch => {
                    anyhow::ensure!(
                        self.switching_to(&state, auth.scope().ok().as_deref()),
                        "There is no account switch to cancel"
                    );
                    // Only the new sign-in is forgotten; this device's data stays as it was.
                    auth.cancel_switch()?;
                    state.snapshot = Snapshot::default();
                }
                Action::SignIn | Action::ChooseAccount => {
                    anyhow::ensure!(
                        state.signing_in.is_none(),
                        "Finish signing in in your browser"
                    );
                    let choosing = matches!(action, Action::ChooseAccount);
                    anyhow::ensure!(
                        !choosing || prefs.deleting.is_none(),
                        "Finish deleting the backup first"
                    );
                    anyhow::ensure!(
                        !self.switching_to(&state, auth.scope().ok().as_deref()),
                        "Finish or cancel the account switch first"
                    );
                    let service = Arc::downgrade(self);
                    if !choosing && prefs.deleting.is_none() && !prefs.enabled {
                        prefs.enabled = true;
                        self.save(&mut state, prefs)?;
                    }
                    let request = rand::random();
                    let done: SignInDone = Box::new(move |result| {
                        if let Some(service) = service.upgrade() {
                            service.sign_in_finished(request, result);
                        }
                    });
                    if choosing {
                        self.stop_job(&mut state);
                        auth.start_switch(done)?;
                    } else {
                        auth.start(done)?;
                    }
                    state.signing_in = Some(request);
                    state.snapshot.message = None;
                }
                Action::Cancel => {
                    state.signing_in = None;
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
                // The way out when the deletion can never finish, such as for a closed Google account.
                Action::SignOut if prefs.deleting.is_some() => {
                    anyhow::ensure!(state.job.is_none(), "The backup is still being deleted");
                    auth.sign_out()?;
                    prefs.deleting = None;
                    prefs.delete_only = false;
                    prefs.deletion_complete = false;
                    self.save(&mut state, prefs)?;
                    state.snapshot = Snapshot::default();
                }
                Action::SignOut => {
                    if self
                        .runtime
                        .upgrade()
                        .is_some_and(|rt| rt.peers.get().is_some())
                        && auth.scope().is_ok()
                    {
                        state.signing_out = true;
                    } else {
                        auth.sign_out()?;
                        self.stop_job(&mut state);
                        state.snapshot = Snapshot::default();
                    }
                }
                Action::DeleteBackup | Action::DeleteBackupOnly => {
                    let scope = auth.scope()?;
                    anyhow::ensure!(
                        prefs
                            .deleting
                            .as_ref()
                            .is_none_or(|account| account == &scope),
                        "Sign in to the Google account whose backup you were deleting."
                    );
                    anyhow::ensure!(
                        !self.switching_to(&state, Some(&scope)),
                        "Finish or cancel the account switch first"
                    );
                    if prefs.deleting.is_none() {
                        prefs.delete_only = matches!(action, Action::DeleteBackupOnly);
                    }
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

    fn sign_in_finished(self: &Arc<Self>, request: u64, result: &io::Result<()>) {
        let mut state = self.state.lock().unwrap();
        if state.signing_in != Some(request) || state.closed {
            return;
        }
        state.signing_in = None;
        match result {
            Ok(()) if state.prefs.deleting.is_none() => {
                if let Some(scope) = self.auth.as_ref().and_then(|auth| auth.scope().ok()) {
                    // A different account waits for the answer to the switch warning.
                    if !self.switching_to(&state, Some(&scope)) {
                        if self
                            .auth
                            .as_ref()
                            .is_some_and(|auth| auth.accept_switch().is_err())
                        {
                            state.snapshot.message =
                                Some("Couldn't save the Google sign-in. Try again.");
                            if let Some(auth) = &self.auth {
                                let _ = auth.cancel_switch();
                            }
                        } else {
                            self.introduce(&mut state, scope);
                        }
                    }
                }
                state.fast_on_start = true;
            }
            Err(err) if err.kind() != io::ErrorKind::Interrupted => {
                state.snapshot.message = Some("Couldn't sign in to Google. Try again.");
            }
            Ok(()) => {
                if let Some(auth) = &self.auth {
                    if auth.scope().ok() != state.prefs.deleting {
                        let _ = auth.sign_out();
                        state.snapshot.message = Some(
                            "Sign in with the same Google account to finish deleting the backup.",
                        );
                    }
                }
            }
            _ => {}
        }
        drop(state);
        self.reconcile();
    }

    /// Record the explicit sign-in that makes this device one of the account's devices.
    fn introduce(&self, state: &mut State, scope: String) {
        let rt = self.runtime.upgrade();
        let peers = rt.as_ref().and_then(|rt| rt.peers.get());
        let saved: anyhow::Result<()> = (|| {
            let mut prefs = state.prefs.clone();
            prefs.account = Some(scope.clone());
            if self.hub_url.get().is_some() && peers.is_some_and(|peers| peers.members.own().live())
            {
                prefs.pending_introduction = Some((scope, devices::wall_ms()));
            } else {
                let since = peers.map_or_else(
                    || Ok(devices::wall_ms()),
                    |peers| peers.members.cloud_sign_in(peers.members.now_ms()),
                )?;
                prefs.introduction = Some((scope, since));
                prefs.pending_introduction = None;
            }
            Ok(self.save(state, prefs)?)
        })();
        if let (Err(_), Some(rt)) = (saved, rt) {
            rt.record_error("Could not save device sign-in".into());
        }
    }

    /// The answer "remove and switch" to the warning, on its own thread.
    fn switch_account(self: &Arc<Self>, scope: String, copy: Option<String>) {
        let state = self.state.lock().unwrap();
        drop(
            self.job_done
                .wait_while(state, |state| state.job.is_some())
                .unwrap(),
        );
        let device = self
            .runtime
            .upgrade()
            .map_or_else(String::new, |rt| rt.device_name());
        let prefs = Prefs {
            enabled: true,
            limits: self.state.lock().unwrap().prefs.limits,
            account: Some(scope.clone()),
            pending_introduction: Some((scope, devices::wall_ms())),
            ..Prefs::default()
        };
        let result: Result<(), &'static str> = (|| {
            let saved = serde_json::to_string(&prefs)
                .map_err(|_| "Could not save the new Google account.")?;
            if let Some(path) = &copy {
                self.shelf.write_copy(Path::new(path), &device).map_err(
                    |_| "Could not save the copy, so nothing was removed. Try another folder.",
                )?;
            }
            if let Some(auth) = &self.auth {
                auth.accept_switch()
                    .map_err(|_| "Could not save the new Google sign-in. Try again.")?;
            }
            if let Some(peers) = self
                .runtime
                .upgrade()
                .and_then(|rt| rt.peers.get().cloned())
            {
                let own = peers.members.own();
                let others = peers
                    .members
                    .list()
                    .iter()
                    .any(|member| member.live() && member.id != own.id);
                if own.live() && others {
                    // The signed removal goes to the devices on the local network now and
                    // reaches the rest through them; the old group's records are dropped.
                    peers.remove_member(&own.id).map_err(
                        |_| "Could not leave your other devices, so nothing was removed.",
                    )?;
                }
                // The removal is not for the new account's Drive.
                peers.take_cloud_departure();
                peers.take_cloud_leave();
                forget_device_caches(peers.members.state_dir());
            }
            self.shelf
                .clear_for_new_account(&[(PREFS, saved.as_str())])
                .map_err(|_| "Could not remove everything from this computer. Try again.")?;
            Ok(())
        })();
        let mut state = self.state.lock().unwrap();
        state.replacing = false;
        state.snapshot.activity = Activity::Paused;
        match result {
            Ok(()) => {
                state.prefs = prefs;
                state.fast_on_start = true;
                state.blocked = false;
                state.snapshot.message = None;
            }
            Err(message) => state.snapshot.message = Some(message),
        }
        drop(state);
        self.reconcile();
    }

    fn restore(self: &Arc<Self>, path: String) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        anyhow::ensure!(!state.closed, "Perch is quitting");
        anyhow::ensure!(
            !state.replacing,
            "Perch is replacing the data on this computer"
        );
        let scope = self.auth.as_ref().and_then(|auth| auth.scope().ok());
        anyhow::ensure!(
            !self.switching_to(&state, scope.as_deref()),
            "Finish or cancel switching Google accounts first"
        );
        anyhow::ensure!(
            state.job.is_none()
                && !state.signing_out
                && state.signing_in.is_none()
                && state.prefs.deleting.is_none(),
            "Sign out of Google or turn cloud backup off to restore a copy"
        );
        state.replacing = true;
        state.snapshot.activity = Activity::Restoring;
        state.snapshot.message = None;
        drop(state);
        let service = self.clone();
        let started = thread::Builder::new()
            .name("restore-copy".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let result = service.shelf.restore_copy(Path::new(&path), &[PREFS]);
                let mut state = service.state.lock().unwrap();
                state.replacing = false;
                state.snapshot.activity = Activity::Paused;
                state.snapshot.message = Some(match result {
                    Ok(_) => "Restored this computer from the copy.",
                    Err(cloudwind_shelf_core::ShelfError::InvalidInput(reason))
                        if reason.contains("newer") =>
                    {
                        "This copy was made by a newer Perch. Update Perch first."
                    }
                    Err(cloudwind_shelf_core::ShelfError::InvalidInput(_)) => {
                        "This file is not a Perch copy, or it is damaged."
                    }
                    Err(_) => "Could not restore the copy. Nothing was changed.",
                });
                drop(state);
                service.reconcile();
            });
        if let Err(err) = started {
            let mut state = self.state.lock().unwrap();
            state.replacing = false;
            state.snapshot.activity = Activity::Paused;
            return Err(err.into());
        }
        Ok(())
    }

    pub(crate) fn opened(&self) {
        if let Some(hub) = self
            .hub
            .get()
            .map(hub::Hub::socket)
            .filter(|hub| !hub.connected())
        {
            hub.reconnect();
        }
        if let Some(job) = &self.state.lock().unwrap().job {
            job.signal(OPENED);
        }
    }

    pub(crate) fn wake(&self, reset: bool) {
        if reset {
            if let Some(hub) = self.hub.get() {
                hub.socket().reconnect();
            }
        }
        if let Some(job) = &self.state.lock().unwrap().job {
            job.signal(if reset { RESET } else { 0 });
        }
    }

    pub(crate) fn hub_online(&self, id: &str) -> bool {
        let rt = self.runtime.upgrade();
        if rt
            .as_ref()
            .and_then(|rt| rt.peers.get())
            .is_some_and(|peers| peers.members.set_aside(id))
        {
            return false;
        }
        self.hub.get().is_some_and(|hub| hub.socket().online(id))
    }

    fn rotate_hub(&self) {
        let Some(rt) = self.runtime.upgrade() else {
            return;
        };
        let Some(peers) = rt.peers.get() else {
            return;
        };
        if let Some(hub) = self.hub.get() {
            hub.socket()
                .set_members(&peers.members.hub_records(false), &peers.members.accounts());
        }
        // The hub thread can have made the key already; one new key is enough.
        if peers.members.ensure_hub(false).is_err() {
            rt.record_error(crate::peer::KeyKept.to_string());
        }
    }

    fn update_hub(self: &Arc<Self>, rt: &Runtime, cloud: bool, collections: bool) {
        let Some(url) = self.hub_url.get() else {
            return;
        };
        let peers = rt.peers.get();
        if let Some(peers) = peers {
            peers.members.enable_hub(self.shelf.clone());
            let _ = peers.members.ensure_hub(false);
        }
        let paired = peers.is_some_and(|peers| {
            let own = peers.members.own();
            own.live()
                && !peers.members.set_aside(&own.id)
                && peers
                    .members
                    .list()
                    .iter()
                    .any(|record| record.live() && record.id != own.id)
        });
        if (cloud || paired) && self.hub.get().is_none() {
            let weak = Arc::downgrade(self);
            let shelf = self.shelf.clone();
            let group = peers.map(Arc::downgrade).unwrap_or_default();
            let clock_group = group.clone();
            if let Ok(connection) = hub::Hub::start_group(
                url.clone(),
                self.shelf.clone(),
                collections,
                group,
                move || {
                    if let Some(service) = weak.upgrade() {
                        if let Ok(state) = service.state.try_lock() {
                            if let Some(job) = &state.job {
                                job.wake.wake();
                            }
                        }
                        if let Some(rt) = service.runtime.upgrade() {
                            rt.note_background_activity();
                            if let Some(api) = rt.shelf_api() {
                                api.notify_devices();
                            }
                        }
                    }
                },
                move |offset| {
                    let _ = shelf.set_library_clock_offset(offset);
                    if let Some(peers) = clock_group.upgrade() {
                        let _ = peers.members.set_clock_offset(offset);
                    }
                },
            ) {
                let runtime = self.runtime.clone();
                connection.socket().on_ponged(move || {
                    if let Some(rt) = runtime.upgrade() {
                        rt.note_brief_activity();
                    }
                });
                let _ = self.hub.set(connection);
            }
        }
        let Some(hub) = self.hub.get().map(hub::Hub::socket) else {
            return;
        };
        hub.set_cloud(cloud, collections);
        if !(paired || cloud) {
            hub.clear_room();
        } else if let Some(peers) = peers {
            // First, so that the devices in the old room still hear of a removal.
            hub.set_members(&peers.members.hub_records(false), &peers.members.accounts());
            if let Some(raw) = peers.members.own_hub().and_then(|key| key.open()) {
                hub.set_room(Arc::new(hub::Room::new(&raw, &self.device)));
            }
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
        if let Some(hub) = self.hub.get() {
            hub.socket().stop();
        }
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
        let Some(rt) = self.runtime.upgrade() else {
            return;
        };
        let collections = rt.with_shelf_settings(|s| s.device_sync.collections);
        let mut state = self.state.lock().unwrap();
        if state.closed || state.signing_in.is_some() || rt.is_shutdown() {
            return;
        }
        if state.prefs.deletion_complete && state.job.is_none() && !state.blocked {
            if let Err(error) = self.finish_deletion(&mut state) {
                record_backup_error(&rt, "finishing backup deletion", &error);
                state.snapshot.activity = Activity::DeleteFailed;
                state.snapshot.message =
                    Some("Couldn't finish deleting the backup. Retry deletion.");
                state.blocked = true;
                return;
            }
        }
        if state.replacing {
            self.update_hub(&rt, false, collections);
            return;
        }
        let scope = self.auth.as_ref().and_then(|auth| auth.scope().ok());
        if self.switching_to(&state, scope.as_deref()) {
            self.update_hub(&rt, false, collections);
            // Nothing syncs with the new account, or leaves for the old one, until the user
            // answers the warning.
            if state.job.is_some() {
                self.stop_job(&mut state);
            }
            return;
        }
        let pending_join = scope.as_deref().is_some_and(|scope| {
            state
                .prefs
                .pending_introduction
                .as_ref()
                .is_some_and(|(account, _)| account == scope)
        });
        if let Some(peers) = rt.peers.get().filter(|peers| peers.take_cloud_departure()) {
            let leaving = peers.take_cloud_leave();
            // A sign-in can have readmitted this device while the notification was pending, or a
            // restarted account switch may still be waiting to introduce this device to the new
            // account after leaving the old local group.
            if !peers.members.own().live() && !pending_join {
                state.signing_out = scope.is_some();
                state.leaving = state.signing_out && leaving;
                if !state.signing_out {
                    self.stop_job(&mut state);
                    return;
                }
            }
        }
        let deleting = scope.is_some() && scope == state.prefs.deleting;
        if let Some(peers) = rt.peers.get() {
            let account =
                if state.signing_out || matches!(self.sign_in_state().0, Account::SignedOut) {
                    Some(None)
                } else {
                    self.auth
                        .as_ref()
                        .and_then(|auth| auth.group_account().ok())
                        .map(Some)
                };
            if let Some(account) = account {
                if peers.members.own_account() != account
                    && peers.members.set_account(account).unwrap_or(false)
                {
                    peers.group_metadata_changed();
                }
            }
        }
        let set_aside = rt
            .peers
            .get()
            .is_some_and(|peers| peers.members.set_aside(&peers.members.own().id));
        let sync = !set_aside
            && !state.signing_out
            && scope.is_some()
            && state.prefs.deleting.is_none()
            && state.prefs.enabled
            && (collections || rt.peers.get().is_some() || self.hub_url.get().is_some());
        self.update_hub(&rt, sync, collections);
        if scope.is_none() || state.signing_out {
            // Nothing would notice any more that the clock has been set.
            let _ = self.shelf.set_library_clock_offset(0);
            if let Some(peers) = rt.peers.get() {
                let _ = peers.members.clear_clock_offset();
            }
        }
        if let Some(job) = &state.job {
            if state.signing_out
                || (job.deleting && deleting)
                || (!job.deleting && sync && job.collections == collections)
            {
                job.signal(0);
            } else {
                self.stop_job(&mut state);
            }
            return;
        }
        if !(deleting || sync || state.signing_out) || (state.blocked && !state.signing_out) {
            return;
        }
        let Some(scope) = scope else {
            state.signing_out = false;
            return;
        };
        if sync && !state.signing_out && state.prefs.account.as_deref() != Some(scope.as_str()) {
            let mut prefs = state.prefs.clone();
            prefs.account = Some(scope.clone());
            if self.save(&mut state, prefs).is_err() {
                rt.record_error("Could not save the Google account of this computer".into());
            }
        }
        let Some(auth) = &self.auth else {
            return;
        };
        if let Err(error) = self.start(&mut state, auth, scope, deleting, collections) {
            if state.signing_out {
                self.finish_sign_out(&mut state, auth, false);
                return;
            }
            state.blocked = true;
            state.snapshot.activity = if deleting {
                Activity::DeleteFailed
            } else {
                Activity::Error
            };
            let error = error.into();
            state.snapshot.message = Some(backup_problem(&error, deleting));
            record_backup_error(&rt, "starting cloud backup", &error);
        }
    }

    fn start(
        self: &Arc<Self>,
        state: &mut State,
        auth: &A,
        scope: String,
        deleting: bool,
        collections: bool,
    ) -> io::Result<()> {
        let (store, stop) = auth.connect(self.shelf.clone())?;
        let signing_out = state.signing_out;
        let devices = if deleting || signing_out {
            None
        } else {
            self.runtime
                .upgrade()
                .and_then(|rt| rt.peers.get().cloned())
                .map(|peers| Devices::new(peers, collections.then_some(scope.as_str())))
                .transpose()?
                .map(Arc::new)
        };
        let mut flags = 0;
        if !deleting && !signing_out {
            if state.flush_on_start {
                flags |= RESET | FLUSH;
            }
            if state.fast_on_start {
                flags |= FAST;
            }
        }
        let job = Arc::new(Job {
            stop,
            wake: Wake::new(),
            flags: AtomicU8::new(flags),
            cancelled: AtomicBool::new(false),
            deleting,
            collections,
            devices,
        });
        let service = self.clone();
        let run = job.clone();
        thread::Builder::new()
            .name("cloud-backup".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let result = if signing_out {
                    service.sign_out(&store, &scope);
                    Ok(())
                } else if deleting {
                    service.delete(&store, &scope, &run)
                } else {
                    service.sync(store, &scope, &run)
                };
                let mut state = service.state.lock().unwrap();
                if let Err(err) = result {
                    if !run.cancelled.load(Ordering::Relaxed) {
                        state.blocked = true;
                        if let Some(rt) = service.runtime.upgrade() {
                            record_backup_error(
                                &rt,
                                if deleting {
                                    "deleting the backup"
                                } else {
                                    "running cloud backup"
                                },
                                &err,
                            );
                        }
                        state.snapshot.message = Some(backup_problem(&err, deleting));
                        if io_kind(&err) == Some(io::ErrorKind::NotConnected) {
                            if let Some(auth) = &service.auth {
                                auth.sign_in_again();
                            }
                            if !deleting {
                                if let Some(rt) = service.runtime.upgrade() {
                                    rt.record_error(
                                        "Sign in to Google again to resume cloud backup.".into(),
                                    );
                                    if let Some(ui) = rt.shelf_ui.get() {
                                        ui.capture_feedback(
                                            crate::shelf_runtime::CaptureFeedback {
                                                target: None,
                                                target_name: String::new(),
                                                result: crate::shelf_runtime::CaptureResult::Failed(
                                                    "Sign in to Google again".into(),
                                                ),
                                            },
                                        );
                                    }
                                }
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
                service.job_done.notify_all();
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
        state.fast_on_start = false;
        state.job = Some(job);
        Ok(())
    }

    fn finish_sign_out(&self, state: &mut State, auth: &A, removed: bool) {
        state.signing_out = false;
        state.leaving = false;
        let cleared = auth.sign_out().is_ok();
        if !cleared {
            auth.sign_in_again();
        }
        self.stop_job(state);
        state.snapshot = Snapshot::default();
        state.snapshot.message = if !cleared {
            Some("The Google sign-in couldn't be removed from this computer. Sign out again.")
        } else if !removed {
            Some("Signed out. Your other devices may still list this one for a while.")
        } else {
            None
        };
    }

    fn sign_out(&self, store: &A::Store, scope: &str) {
        if self
            .runtime
            .upgrade()
            .and_then(|rt| rt.peers.get().cloned())
            .is_some_and(|peers| !peers.members.own().live())
        {
            let _ = hub::KeySync::forget(&self.shelf, scope);
        }
        let leaving = self.state.lock().unwrap().leaving;
        let removed = Publication::load(&self.shelf, scope)
            .and_then(|mut publication| {
                if leaving {
                    let runtime = self
                        .runtime
                        .upgrade()
                        .ok_or_else(|| anyhow::anyhow!("Perch is quitting"))?;
                    let peers = runtime
                        .peers
                        .get()
                        .ok_or_else(|| anyhow::anyhow!("Devices unavailable"))?;
                    publication.publish(
                        store,
                        &self.shelf,
                        scope,
                        &peers.members,
                        peers.members.now_ms(),
                    )
                } else {
                    publication.remove(store, &self.shelf, scope)
                }
            })
            .is_ok();
        if let Some(auth) = &self.auth {
            self.finish_sign_out(&mut self.state.lock().unwrap(), auth, removed);
        }
    }

    fn delete(&self, store: &A::Store, scope: &str, job: &Job) -> anyhow::Result<()> {
        A::delete_backup(store)?;
        let mut state = self.state.lock().unwrap();
        if !job.cancelled.load(Ordering::Relaxed) {
            self.shelf.cloud_bind_account("")?;
            Publication::default().save(&self.shelf, scope)?;
            hub::KeySync::forget(&self.shelf, scope)?;
            if let Some(peers) = self
                .runtime
                .upgrade()
                .and_then(|rt| rt.peers.get().cloned())
            {
                forget_device_caches(peers.members.state_dir());
            }
            let mut prefs = state.prefs.clone();
            // Persist remote completion before changing credentials. Recovery after a crash does
            // not require a sign-in just to repeat work that already finished.
            prefs.deletion_complete = true;
            self.save(&mut state, prefs)?;
            self.finish_deletion(&mut state)?;
        }
        Ok(())
    }

    fn finish_deletion(&self, state: &mut State) -> anyhow::Result<()> {
        let mut prefs = state.prefs.clone();
        if !prefs.delete_only {
            if let Some(auth) = &self.auth {
                auth.sign_out()?;
            }
            prefs.introduction = None;
            prefs.pending_introduction = None;
        }
        prefs.deleting = None;
        prefs.deletion_complete = false;
        prefs.delete_only = false;
        self.save(state, prefs)?;
        state.snapshot = Snapshot::default();
        Ok(())
    }
    fn refresh_hub_key(
        &self,
        keys: &mut hub::KeySync,
        store: &A::Store,
        job: &Job,
        socket: &hub::Socket,
        rotate: bool,
    ) -> anyhow::Result<()> {
        let peers = job.devices.as_ref().map(|devices| &devices.peers);
        let local = peers.and_then(|peers| peers.members.own_hub());
        let latest = peers.map_or_else(
            || devices::wall_ms().saturating_add(devices::CLOCK_SKEW_MS),
            |peers| peers.members.latest_ms(),
        );
        let room = keys.refresh_with_local(
            store,
            &self.shelf,
            &self.device,
            rotate,
            local,
            latest,
            |key| socket.published(key),
        )?;
        if job.cancelled.load(Ordering::Relaxed) || self.state.lock().unwrap().signing_out {
            return Ok(());
        }
        if let Some(peers) = peers {
            if peers
                .members
                .accept_hub(&self.device, keys.selected_key(&self.shelf))?
            {
                peers.membership_changed(None)?;
            }
        } else {
            socket.set_room(room);
        }
        Ok(())
    }

    fn sync(&self, store: A::Store, scope: &str, job: &Arc<Job>) -> anyhow::Result<()> {
        if job.collections {
            self.shelf.cloud_bind_account(scope)?;
        }
        let mut limits = self.state.lock().unwrap().prefs.limits;
        let clock = self.clock.clone();
        let mut engine = Engine::new(
            self.shelf.clone(),
            store,
            move || clock(),
            self.device.clone(),
            limits,
        )?;
        if let Some(devices) = &job.devices {
            engine.set_devices(devices.clone());
        }
        if !job.collections {
            engine.pause_library();
        }
        let socket = self.hub.get().map(hub::Hub::socket);
        if let Some(socket) = socket {
            engine.attach_hub(socket.clone());
        }
        let mut key_sync = socket.map(|_| hub::KeySync::new(scope));
        let mut key_retry = key_sync.is_some();
        // With a key of its own, this computer first hears which devices were removed. A key
        // found after that is one they do not know.
        let connects = job
            .devices
            .as_ref()
            .is_some_and(|devices| devices.peers.members.own_hub().is_some());
        if let (Some(keys), Some(socket)) = (&mut key_sync, socket) {
            if !connects
                && !job.cancelled.load(Ordering::Relaxed)
                && !self.state.lock().unwrap().signing_out
            {
                key_retry = self
                    .refresh_hub_key(keys, engine.store(), job, socket, false)
                    .is_err();
                engine.store().close_idle();
            }
        }
        let clock_until = socket.map(|_| Instant::now() + Duration::from_secs(5));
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
            if job.collections {
                self.install_files(Arc::new(files.clone()));
            }
        }
        let wake = job.wake.hook();
        let (events, overflow) = self.shelf.subscribe_bounded_with_wake(move || {
            wake();
        });
        let result = (|| {
            let mut schedule = Schedule::default();
            let mut pending_flush = 0;
            let mut due = i64::MIN;
            let mut quota_due = i64::MIN;
            let mut polling = Polling::new();
            let mut resolved_revision = None;
            let mut published = None;
            let mut looks = hub::LookRetries::default();
            loop {
                if job.cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let Some(rt) = self.runtime.upgrade() else {
                    return Ok(());
                };
                let now = (self.clock)();
                let flags = job.flags.swap(0, Ordering::Relaxed) | pending_flush;
                pending_flush = flags & FLUSH;
                let (new_limits, signing_out, since, waiting_for_clock) = {
                    let mut state = self.state.lock().unwrap();
                    let mut waiting = false;
                    if !state.signing_out {
                        if let Some((_, wall)) = state
                            .prefs
                            .pending_introduction
                            .as_ref()
                            .filter(|(account, _)| account == scope)
                        {
                            waiting = clock_until.is_some_and(|deadline| Instant::now() < deadline)
                                && !socket.is_some_and(|socket| socket.connected());
                            if !waiting {
                                let since = if let Some(devices) = &job.devices {
                                    let members = &devices.peers.members;
                                    let offset =
                                        members.now_ms() as i64 - devices::wall_ms() as i64;
                                    members.cloud_sign_in(wall.saturating_add_signed(offset))?
                                } else {
                                    *wall
                                };
                                let mut prefs = state.prefs.clone();
                                prefs.pending_introduction = None;
                                prefs.introduction = Some((scope.to_owned(), since));
                                self.save(&mut state, prefs)?;
                            }
                        }
                    }
                    (
                        state.prefs.limits,
                        state.signing_out,
                        state
                            .prefs
                            .introduction
                            .as_ref()
                            .filter(|(account, _)| account == scope)
                            .map(|(_, since)| *since),
                        waiting,
                    )
                };
                if signing_out {
                    files.stop();
                    self.sign_out(engine.store(), scope);
                    return Ok(());
                }
                if limits != new_limits {
                    limits = new_limits;
                    engine.set_limits(limits);
                    due = now;
                }
                let activity =
                    events.try_iter().count() != 0 || overflow.swap(false, Ordering::Relaxed);
                let polling_check = polling.update(now, flags, activity);
                // Without the new key after a removal, changes only travel through Drive.
                let connected = socket.is_some_and(|socket| socket.connected())
                    && !job
                        .devices
                        .as_ref()
                        .is_some_and(|devices| devices.peers.members.awaits_key());
                let (connected_look, named_look) = if let Some(socket) = socket {
                    let (connected_look, keys) = socket.take_looks();
                    if !keys.is_empty() {
                        engine.want_hub_keys(keys)?;
                        looks.request(Instant::now());
                    } else if connected_look && socket.awaiting_member() {
                        looks.request(Instant::now());
                    }
                    (
                        connected_look,
                        looks.deadline().is_some_and(|at| at <= Instant::now()),
                    )
                } else {
                    (false, false)
                };
                let check = connected_look
                    || named_look
                    || polling_check && (!connected || flags & RESET != 0);
                if connected_look {
                    schedule.reset();
                }
                let interval_changed = engine.set_poll_interval(if connected {
                    900
                } else {
                    polling.interval(now)
                });
                if check {
                    engine.poll_sooner(now);
                }
                let revision = job
                    .devices
                    .as_ref()
                    .map(|devices| devices.peers.members.revision());
                if revision != resolved_revision {
                    if let Some(devices) = &job.devices {
                        devices.dirty();
                    }
                }
                if !waiting_for_clock
                    && (published != revision.map(|rev| (rev, since))
                        || revision != resolved_revision)
                    || check
                {
                    due = now;
                } else if interval_changed && schedule.failures == 0 {
                    due = engine.next_due(now)?;
                }
                if activity && job.collections && self.shelf.cloud_dirty_pending()? {
                    due = now;
                }
                if let Some(flush) = schedule.tick(now, due, flags & !OPENED) {
                    // Its memory is released when the pass is over and the app stays quiet.
                    let _work = rt.begin_background_work();
                    let prior_publication = published;
                    let tip = self.shelf.library_tip()?;
                    let removed = rt.peers.get().map(|peers| peers.removed_devices());
                    let result = if let Some(kind) = files.take_error().filter(|kind| {
                        *kind == io::ErrorKind::NotConnected
                            || flags & RESET == 0 && retry_activity(*kind).is_some()
                    }) {
                        Err(io::Error::from(kind).into())
                    } else {
                        engine
                            .tick(Tick {
                                removed_devices: removed.as_ref(),
                                flush,
                                ..Tick::default()
                            })
                            .and_then(|status| {
                                if let Some(devices) =
                                    job.devices.as_ref().filter(|_| !waiting_for_clock)
                                {
                                    let now = devices.peers.members.now_ms();
                                    let mut publication = Publication::load(&self.shelf, scope)?;
                                    publication.since = publication.since.max(since.unwrap_or(1));
                                    let joined = devices
                                        .resolve(now, publication.since)
                                        .inspect_err(|_| devices.dirty())?;
                                    resolved_revision = revision;
                                    if self.state.lock().unwrap().signing_out {
                                        return Ok(status);
                                    }
                                    if let Some(ui) = rt.shelf_ui.get() {
                                        for name in joined {
                                            ui.device_joined(name);
                                        }
                                    }
                                    let target = (devices.peers.members.revision(), since);
                                    let present = publication
                                        .current_key()
                                        .is_some_and(|key| devices.has_own(key));
                                    if published != Some(target) || !present {
                                        publication.publish_observed(
                                            engine.store(),
                                            &self.shelf,
                                            scope,
                                            &devices.peers.members,
                                            Some(devices),
                                            now,
                                            |key| {
                                                if let Some(socket) = socket {
                                                    socket.published(key);
                                                }
                                            },
                                        )?;
                                        published = Some(target);
                                        engine.store().close_idle();
                                    }
                                }
                                Ok(status)
                            })
                    };
                    let looked = std::mem::take(&mut engine.hub_looked);
                    if let (Some(keys), Some(socket)) = (&mut key_sync, socket) {
                        let rotation = !waiting_for_clock
                            && result.is_ok()
                            && keys.rotation_requested(&self.shelf)?;
                        if !self.state.lock().unwrap().signing_out
                            && !job.cancelled.load(Ordering::Relaxed)
                            && (looked
                                && (key_retry || engine.hub_key_changed || keys.needs_cleanup())
                                || job
                                    .devices
                                    .as_ref()
                                    .and_then(|d| d.peers.members.hub_name())
                                    .as_deref()
                                    .is_some_and(|name| keys.selected_name() != Some(name))
                                || rotation && (looked || published != prior_publication))
                        {
                            engine.hub_key_changed = false;
                            key_retry = self
                                .refresh_hub_key(
                                    keys,
                                    engine.store(),
                                    job,
                                    socket,
                                    !waiting_for_clock && result.is_ok(),
                                )
                                .is_err();
                            engine.store().close_idle();
                        }
                    }
                    if named_look && looked {
                        looks.checked(
                            !engine.hub_wanted.is_empty()
                                || socket.is_some_and(|socket| socket.awaiting_member()),
                        );
                        if looks.deadline().is_none() {
                            engine.hub_wanted.clear();
                        }
                    }
                    if tip != self.shelf.library_tip()? {
                        self.shelf.wake_peer_feed();
                    }
                    let (activity, status, message) = match result {
                        Ok(status) => {
                            schedule.reset();
                            pending_flush = 0;
                            due = engine.next_due(now)?;
                            let activity = if status.over_limit != 0 {
                                Activity::OverLimit
                            } else if status.error || status.unreadable_state {
                                Activity::Error
                            } else if status.waiting != 0 || due <= now + 1 {
                                Activity::Syncing
                            } else {
                                Activity::UpToDate
                            };
                            let message = if status.unreadable_state {
                                Some(
                                    "Some Google Drive backup data couldn't be read. Perch will try again.",
                                )
                            } else {
                                status.file_problem.map(|kind| {
                                    backup_problem(&io::Error::from(kind).into(), false)
                                })
                            };
                            (activity, status, message)
                        }
                        Err(err) => {
                            let activity = match io_kind(&err) {
                                Some(io::ErrorKind::NotConnected) => return Err(err),
                                Some(kind) => retry_activity(kind).unwrap_or(Activity::Error),
                                None => Activity::Error,
                            };
                            schedule.fail(now, activity == Activity::Offline);
                            due = now;
                            record_backup_error(&rt, "syncing with Google Drive", &err);
                            (activity, engine.status(), Some(backup_problem(&err, false)))
                        }
                    };
                    let usage = if job.collections && schedule.failures == 0 && now >= quota_due {
                        quota_due = now.saturating_add(900);
                        match engine.store().usage() {
                            Ok(usage) => Some(usage.available),
                            Err(err) if err.kind() == io::ErrorKind::NotConnected => {
                                return Err(err.into());
                            }
                            Err(_) => None,
                        }
                    } else {
                        None
                    };
                    let mut state = self.state.lock().unwrap();
                    if !job.cancelled.load(Ordering::Relaxed) {
                        let snapshot = &mut state.snapshot;
                        snapshot.message = message;
                        snapshot.activity = if !job.collections && activity == Activity::UpToDate {
                            Activity::Paused
                        } else {
                            activity
                        };
                        if job.collections && activity == Activity::UpToDate {
                            // The engine reads the clock itself, later than `now`.
                            snapshot.last_sync = Some((self.clock)());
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
                if self.state.lock().unwrap().signing_out {
                    continue;
                }
                let boundary = if connected {
                    i64::MAX
                } else {
                    polling.boundary(now)
                };
                let delay = schedule
                    .deadline(due)
                    .min(boundary)
                    .saturating_sub((self.clock)())
                    .max(0) as u64;
                let mut delay = Duration::from_secs(delay);
                if let Some(at) = looks.deadline().filter(|_| schedule.failures == 0) {
                    delay = delay.min(at.saturating_duration_since(Instant::now()));
                }
                if let Some(until) = clock_until.filter(|_| waiting_for_clock) {
                    delay = delay.min(until.saturating_duration_since(Instant::now()));
                }
                job.wake.wait(delay);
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

fn backup_problem(error: &anyhow::Error, deleting: bool) -> &'static str {
    match (io_kind(error), deleting) {
        (Some(io::ErrorKind::NotConnected), true) => "Sign in again to finish deleting the backup.",
        (Some(io::ErrorKind::NotConnected), false) => "Sign in again to resume cloud backup.",
        (Some(io::ErrorKind::StorageFull), false) => {
            "Free space in Google Drive to resume backup."
        }
        (Some(io::ErrorKind::PermissionDenied), false) => {
            "Google Drive denied access. Check your Google account permissions."
        }
        (Some(io::ErrorKind::PermissionDenied), true) => {
            "Google Drive denied deletion. Check permissions and retry."
        }
        (Some(kind), true) if retry_activity(kind) == Some(Activity::Offline) => {
            "Offline. Reconnect and retry backup deletion."
        }
        (Some(io::ErrorKind::ResourceBusy), true) => {
            "Google Drive is busy. Retry backup deletion shortly."
        }
        (_, true) => "Backup deletion is unfinished. Retry deletion.",
        (Some(kind), false) if retry_activity(kind) == Some(Activity::Offline) => {
            "Offline. Perch will try again."
        }
        (Some(io::ErrorKind::ResourceBusy), false) => {
            "Google Drive is busy. Perch will try again shortly."
        }
        (_, false) if database_error(error).is_some() => {
            "Couldn't read or save backup data on this computer. Try Sync now."
        }
        (_, false) => "Cloud backup couldn't finish. Try Sync now.",
    }
}

fn database_error(error: &anyhow::Error) -> Option<&cloudwind_shelf_core::ShelfError> {
    error.chain().find_map(|cause| {
        cause
            .downcast_ref::<cloudwind_shelf_core::ShelfError>()
            .or_else(|| cause.downcast_ref::<io::Error>()?.get_ref()?.downcast_ref())
    })
}

/// Never send Google response bodies, request URLs, or paths through the diagnostic log.
pub(super) fn backup_error_detail(error: &anyhow::Error) -> String {
    if let Some(error) = database_error(error) {
        return format!("local backup storage: {error:#}");
    }
    io_kind(error).map_or_else(
        || "internal backup operation failed".into(),
        |kind| kind.to_string(),
    )
}

fn record_backup_error(runtime: &Runtime, operation: &str, error: &anyhow::Error) {
    let detail = format!("Error {operation}: {}", backup_error_detail(error));
    eprintln!("{detail}");
    runtime.record_error(detail);
}

fn io_kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error
        .chain()
        .find_map(|err| err.downcast_ref::<io::Error>().map(io::Error::kind))
}

/// Drop the saved device introductions read from every account's Drive.
fn forget_device_caches(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("cloud-devices-")
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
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
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Google backup isn't running. Restart Perch and try again"
                        )
                    })?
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
