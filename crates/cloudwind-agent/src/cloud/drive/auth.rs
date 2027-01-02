use std::{
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::{form_urlencoded, Url};
use zeroize::Zeroizing;

use super::http::{self, Error, Http, Reason, Shutdown};

const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const CLIENT_ID: Option<&str> = option_env!("SLIPSTREAM_GOOGLE_CLIENT_ID");
const CLIENT_SECRET: Option<&str> = option_env!("SLIPSTREAM_GOOGLE_CLIENT_SECRET");
const TIMEOUT: Duration = Duration::from_secs(180);

pub(super) struct Credentials {
    pub id: String,
    pub secret: Zeroizing<String>,
}

impl Credentials {
    pub fn new(id: String, secret: String) -> Option<Self> {
        let secret = Zeroizing::new(secret);
        if id.trim().is_empty() || secret.trim().is_empty() {
            return None;
        }
        Some(Self { id, secret })
    }

    pub fn configured() -> Option<Self> {
        Self::new(CLIENT_ID?.to_owned(), CLIENT_SECRET?.to_owned())
    }
}

pub fn available() -> bool {
    Credentials::configured().is_some()
}

pub(super) struct Endpoints {
    pub api: Url,
    pub upload: Url,
    pub authorize: Url,
    pub token: Url,
    pub revoke: Url,
}

impl Default for Endpoints {
    fn default() -> Self {
        let url = |s| Url::parse(s).unwrap();
        Self {
            api: url("https://www.googleapis.com/drive/v3/"),
            upload: url("https://www.googleapis.com/upload/drive/v3/"),
            authorize: url("https://accounts.google.com/o/oauth2/v2/auth"),
            token: url("https://oauth2.googleapis.com/token"),
            revoke: url("https://oauth2.googleapis.com/revoke"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignInState {
    SignedOut,
    WaitingForBrowser,
    SignedIn { email: String },
    NeedsSignInAgain,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Account {
    pub email_address: String,
    pub permission_id: String,
}

#[derive(Deserialize)]
struct About {
    user: Account,
}

#[derive(Deserialize, Serialize)]
enum SavedState {
    SignedIn {
        account: Account,
        refresh: Zeroizing<String>,
    },
    NeedsSignInAgain,
}

#[derive(Deserialize, Serialize)]
struct Saved {
    client_id: String,
    state: SavedState,
}

struct Access {
    token: Arc<Zeroizing<String>>,
    expires: Instant,
}

struct Session {
    account: Account,
    refresh: Zeroizing<String>,
    access: Option<Access>,
}

struct State {
    generation: u64,
    needs_sign_in: bool,
    waiting: Option<Shutdown>,
    session: Option<Session>,
    previous: Option<Session>,
}

pub struct SignIn {
    pub(super) credentials: Credentials,
    pub(super) endpoints: Endpoints,
    pub(super) http: Http,
    vault: Option<PathBuf>,
    state: Mutex<State>,
    refresh: Mutex<()>,
}

impl SignIn {
    /// Returns None when desktop OAuth credentials were left unconfigured.
    pub fn open(state_dir: &Path) -> io::Result<Option<Arc<Self>>> {
        Credentials::configured()
            .map(|credentials| {
                Self::with_config(
                    credentials,
                    Endpoints::default(),
                    Http::default(),
                    Some(state_dir.join("google-drive.sealed")),
                )
            })
            .transpose()
    }

    pub(super) fn with_config(
        credentials: Credentials,
        endpoints: Endpoints,
        http: Http,
        vault: Option<PathBuf>,
    ) -> io::Result<Arc<Self>> {
        let mut state = State {
            generation: 0,
            needs_sign_in: false,
            waiting: None,
            session: None,
            previous: None,
        };
        match vault.as_deref().map(load).transpose()? {
            Some(Loaded::Saved(saved)) if saved.client_id == credentials.id => match saved.state {
                SavedState::SignedIn { account, refresh } => {
                    state.session = Some(Session {
                        account,
                        refresh,
                        access: None,
                    });
                }
                SavedState::NeedsSignInAgain => state.needs_sign_in = true,
            },
            Some(Loaded::Unreadable) => state.needs_sign_in = true,
            Some(Loaded::Saved(_)) | Some(Loaded::Missing) | None => {}
        }
        Ok(Arc::new(Self {
            credentials,
            endpoints,
            http,
            vault,
            state: Mutex::new(state),
            refresh: Mutex::new(()),
        }))
    }

    pub fn state(&self) -> SignInState {
        let state = self.state.lock().unwrap();
        if state.waiting.is_some() {
            SignInState::WaitingForBrowser
        } else if let Some(session) = &state.session {
            SignInState::SignedIn {
                email: session.account.email_address.clone(),
            }
        } else if state.needs_sign_in {
            SignInState::NeedsSignInAgain
        } else {
            SignInState::SignedOut
        }
    }

    pub fn start_sign_in(self: &Arc<Self>) -> io::Result<JoinHandle<io::Result<()>>> {
        self.start_notifying(|_| {})
    }

    pub(crate) fn start_notifying(
        self: &Arc<Self>,
        done: impl FnOnce(&io::Result<()>) + Send + 'static,
    ) -> io::Result<JoinHandle<io::Result<()>>> {
        self.start_with_result(
            TIMEOUT,
            false,
            crate::runtime::open_sign_in_browser,
            done,
        )
    }

    pub(crate) fn start_switch(
        self: &Arc<Self>,
        done: impl FnOnce(&io::Result<()>) + Send + 'static,
    ) -> io::Result<()> {
        self.start_with_result(
            TIMEOUT,
            true,
            crate::runtime::open_sign_in_browser,
            done,
        )?;
        Ok(())
    }

    pub(crate) fn accept_switch(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.previous.is_some() {
            let session = state.session.as_ref().ok_or_else(http::sign_in_again)?;
            self.save(SavedState::SignedIn {
                account: session.account.clone(),
                refresh: session.refresh.clone(),
            })?;
            state.previous = None;
        }
        Ok(())
    }

    pub(crate) fn cancel_switch(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if let Some(previous) = state.previous.take() {
            state.session = Some(previous);
            state.generation = state.generation.wrapping_add(1);
            Ok(())
        } else {
            self.forget_locked(&mut state)
        }
    }

    #[cfg(test)]
    pub(super) fn start_with(
        self: &Arc<Self>,
        timeout: Duration,
        open: impl FnOnce(&str) -> io::Result<()> + Send + 'static,
    ) -> io::Result<JoinHandle<io::Result<()>>> {
        self.start_with_result(timeout, false, open, |_| {})
    }

    #[cfg(test)]
    pub(super) fn start_switch_with(
        self: &Arc<Self>,
        open: impl FnOnce(&str) -> io::Result<()> + Send + 'static,
    ) -> io::Result<JoinHandle<io::Result<()>>> {
        self.start_with_result(Duration::from_secs(5), true, open, |_| {})
    }

    fn start_with_result(
        self: &Arc<Self>,
        timeout: Duration,
        switching: bool,
        open: impl FnOnce(&str) -> io::Result<()> + Send + 'static,
        done: impl FnOnce(&io::Result<()>) + Send + 'static,
    ) -> io::Result<JoinHandle<io::Result<()>>> {
        let mut state = self.state.lock().unwrap();
        if state.waiting.is_some()
            || state.previous.is_some()
            || switching != state.session.is_some()
        {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut flow = Loopback::new(&self.endpoints.authorize, &self.credentials.id)?;
        let deadline = Instant::now() + timeout;
        let stop = Shutdown::default();
        let generation = state.generation.wrapping_add(1);
        let sign_in = Arc::clone(self);
        let worker_stop = stop.clone();
        let worker = thread::Builder::new()
            .name("google-sign-in".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let result = worker_stop
                    .check()
                    .and_then(|()| open(flow.url.as_str()))
                    .and_then(|()| {
                        let code = flow.receive(deadline, &worker_stop)?;
                        sign_in.exchange(&flow, &code, &worker_stop)
                    });
                let result = (|| {
                    let mut state = sign_in.state.lock().unwrap();
                    if state.generation != generation || worker_stop.check().is_err() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    state.waiting = None;
                    let session = result?;
                    if switching {
                        state.previous = state.session.take();
                    } else {
                        sign_in.save(SavedState::SignedIn {
                            account: session.account.clone(),
                            refresh: session.refresh.clone(),
                        })?;
                    }
                    state.session = Some(session);
                    state.needs_sign_in = false;
                    Ok(())
                })();
                done(&result);
                result
            })?;
        state.generation = generation;
        state.waiting = Some(stop);
        Ok(worker)
    }

    pub(crate) fn sign_in_again(&self) {
        let mut state = self.state.lock().unwrap();
        if state.session.take().is_some() {
            state.generation = state.generation.wrapping_add(1);
            state.needs_sign_in = true;
            let _ = self.save(SavedState::NeedsSignInAgain);
        }
    }

    pub(crate) fn group_account(&self) -> io::Result<String> {
        let (_, permission_id) = self.binding()?;
        Ok(crate::peer::members::account_id(&permission_id))
    }

    pub(crate) fn account_scope(&self) -> io::Result<String> {
        use sha2::Digest;
        let (_, account) = self.binding()?;
        Ok(format!(
            "{:x}",
            sha2::Sha256::digest(format!("{}\0{account}", self.credentials.id))
        ))
    }

    pub fn cancel_sign_in(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(stop) = state.waiting.take() {
            stop.stop();
            state.generation = state.generation.wrapping_add(1);
        }
    }

    pub fn sign_out(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        self.forget_locked(&mut state)
    }

    /// Revokes the Google project's grant, including tokens issued to other devices.
    /// Call this on a worker when the user explicitly chooses to disconnect the project.
    pub fn revoke_access(&self, stop: &Shutdown) -> io::Result<()> {
        let (generation, refresh) = {
            let state = self.state.lock().unwrap();
            let session = state.session.as_ref().ok_or_else(http::sign_in_again)?;
            (state.generation, session.refresh.clone())
        };
        let result = self.http.retry(stop, || {
            http::response(
                self.http
                    .agent
                    .post(self.endpoints.revoke.as_str())
                    .send_form(&[("token", refresh.as_str())]),
            )
        });
        if !matches!(result, Err(Error::Status(400, Reason::InvalidToken, _))) {
            result?;
        }
        let mut state = self.state.lock().unwrap();
        if state.generation == generation {
            self.forget_locked(&mut state)?;
        }
        Ok(())
    }

    fn forget_locked(&self, state: &mut State) -> io::Result<()> {
        if let Some(path) = &self.vault {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(storage_error()),
            }
        }
        if let Some(stop) = state.waiting.take() {
            stop.stop();
        }
        state.session = None;
        state.previous = None;
        state.needs_sign_in = false;
        state.generation = state.generation.wrapping_add(1);
        Ok(())
    }

    pub(super) fn binding(&self) -> io::Result<(u64, String)> {
        let state = self.state.lock().unwrap();
        let session = state.session.as_ref().ok_or_else(http::sign_in_again)?;
        Ok((state.generation, session.account.permission_id.clone()))
    }

    pub(super) fn ensure_bound(&self, generation: u64) -> io::Result<()> {
        self.state.lock().unwrap().session(generation).map(|_| ())
    }

    pub(super) fn request<T>(
        &self,
        generation: u64,
        stop: &Shutdown,
        mut send: impl FnMut(&str) -> http::Result<T>,
    ) -> http::Result<T> {
        stop.check()?;
        let token = self.access(generation, None, stop)?;
        let result = match send(&token) {
            Err(error) if error.status(401) => {
                let renewed = self.access(generation, Some(&token), stop)?;
                send(&renewed)
            }
            result => result,
        };
        stop.check()?;
        self.ensure_bound(generation)?;
        result
    }

    fn access(
        &self,
        generation: u64,
        rejected: Option<&Arc<Zeroizing<String>>>,
        stop: &Shutdown,
    ) -> io::Result<Arc<Zeroizing<String>>> {
        let cached = |session: &Session| {
            session
                .access
                .as_ref()
                .filter(|access| {
                    access.expires > Instant::now()
                        && rejected.is_none_or(|rejected| !Arc::ptr_eq(rejected, &access.token))
                })
                .map(|access| Arc::clone(&access.token))
        };
        if let Some(token) = cached(self.state.lock().unwrap().session(generation)?) {
            return Ok(token);
        }

        let _refresh = self.refresh.lock().unwrap();
        let refresh = {
            let state = self.state.lock().unwrap();
            let session = state.session(generation)?;
            if let Some(token) = cached(session) {
                return Ok(token);
            }
            session.refresh.clone()
        };
        let result = self.refresh_token(&refresh, stop);
        let mut state = self.state.lock().unwrap();
        state.session(generation)?;
        match result {
            Ok(tokens) => {
                let session = state.session.as_mut().unwrap();
                if let Some(refresh) = tokens.refresh_token {
                    self.save(SavedState::SignedIn {
                        account: session.account.clone(),
                        refresh: refresh.clone(),
                    })?;
                    session.refresh = refresh;
                }
                let access = Access::new(tokens.access_token, tokens.expires_in);
                let token = Arc::clone(&access.token);
                session.access = Some(access);
                Ok(token)
            }
            Err(Error::Status(_, Reason::InvalidGrant, _)) => {
                state.session = None;
                state.needs_sign_in = true;
                // Keep the state actionable even if protected storage became unavailable.
                let _ = self.save(SavedState::NeedsSignInAgain);
                Err(http::sign_in_again())
            }
            Err(error) => Err(error.into()),
        }
    }

    fn refresh_token(&self, refresh: &str, stop: &Shutdown) -> http::Result<Tokens> {
        self.tokens(
            stop,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh)],
        )
    }

    fn tokens(&self, stop: &Shutdown, fields: &[(&str, &str)]) -> http::Result<Tokens> {
        let mut fields = fields.to_vec();
        fields.extend([
            ("client_id", self.credentials.id.as_str()),
            ("client_secret", self.credentials.secret.as_str()),
        ]);
        let response = self.http.retry(stop, || {
            http::response(
                self.http
                    .agent
                    .post(self.endpoints.token.as_str())
                    .send_form(&fields),
            )
        })?;
        stop.check()?;
        let tokens: Tokens = http::json(response, 32 * 1024)?;
        if tokens.access_token.is_empty()
            || tokens.refresh_token.as_ref().is_some_and(|t| t.is_empty())
        {
            return Err(http::invalid("Google returned an empty credential").into());
        }
        Ok(tokens)
    }

    fn exchange(&self, flow: &Loopback, code: &str, stop: &Shutdown) -> io::Result<Session> {
        let mut tokens = self.tokens(
            stop,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", flow.redirect.as_str()),
                ("code_verifier", flow.verifier.as_str()),
            ],
        )?;
        if !has_drive_scope(tokens.scope.as_deref()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Perch needs permission for its own Drive files",
            ));
        }
        let mut refresh = tokens.refresh_token.take().ok_or_else(|| {
            http::invalid("Google did not return an offline credential. Sign in again.")
        })?;
        let mut about = self.endpoints.api.join("about").unwrap();
        about
            .query_pairs_mut()
            .append_pair("fields", "user(emailAddress,permissionId)");
        let request = |token: &str| {
            self.http.retry(stop, || {
                http::response(
                    self.http
                        .agent
                        .get(about.as_str())
                        .set("Authorization", &format!("Bearer {token}"))
                        .call(),
                )
            })
        };
        let response = match request(&tokens.access_token) {
            Err(error) if error.status(401) => {
                tokens = self.refresh_token(&refresh, stop)?;
                if let Some(rotated) = tokens.refresh_token.take() {
                    refresh = rotated;
                }
                request(&tokens.access_token)?
            }
            result => result?,
        };
        let account = http::json::<About>(response, 32 * 1024)?.user;
        if account.email_address.is_empty() || account.permission_id.is_empty() {
            return Err(http::invalid("Google did not identify the Drive account"));
        }
        Ok(Session {
            account,
            refresh,
            access: Some(Access::new(tokens.access_token, tokens.expires_in)),
        })
    }

    pub(super) fn seal_session(&self, uri: &str) -> io::Result<Option<Vec<u8>>> {
        self.vault
            .as_ref()
            .map(|_| seal(uri.as_bytes()))
            .transpose()
    }

    pub(super) fn unseal_session(&self, bytes: &[u8]) -> io::Result<Option<Zeroizing<String>>> {
        self.vault
            .as_ref()
            .map(|_| {
                let bytes = unseal(bytes)?;
                String::from_utf8(bytes)
                    .map(Zeroizing::new)
                    .map_err(|_| storage_error())
            })
            .transpose()
    }

    fn save(&self, state: SavedState) -> io::Result<()> {
        let Some(path) = &self.vault else {
            return Ok(());
        };
        let saved = Saved {
            client_id: self.credentials.id.clone(),
            state,
        };
        let plaintext = Zeroizing::new(serde_json::to_vec(&saved).map_err(|_| storage_error())?);
        let sealed = seal(&plaintext)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(|_| storage_error())?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| storage_error())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| storage_error())?;
        }
        temp.write_all(&sealed).map_err(|_| storage_error())?;
        temp.as_file().sync_all().map_err(|_| storage_error())?;
        temp.persist(path).map_err(|_| storage_error())?;
        Ok(())
    }
}

impl State {
    fn session(&self, generation: u64) -> io::Result<&Session> {
        self.session
            .as_ref()
            .filter(|_| generation == self.generation)
            .ok_or_else(http::sign_in_again)
    }
}

impl Access {
    fn new(token: Zeroizing<String>, seconds: u64) -> Self {
        Self {
            token: Arc::new(token),
            expires: Instant::now() + Duration::from_secs(seconds.min(86_400).saturating_sub(30)),
        }
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: Zeroizing<String>,
    #[serde(default)]
    refresh_token: Option<Zeroizing<String>>,
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
}

fn has_drive_scope(scope: Option<&str>) -> bool {
    scope.is_some_and(|scopes| scopes.split_whitespace().any(|s| s == SCOPE))
}

fn storage_error() -> io::Error {
    io::Error::other("Could not use protected Google Drive credential storage")
}

fn seal(bytes: &[u8]) -> io::Result<Vec<u8>> {
    cloudwind_platform::seal_secret(bytes).map_err(|_| storage_error())
}

fn unseal(bytes: &[u8]) -> io::Result<Vec<u8>> {
    cloudwind_platform::unseal_secret(bytes).map_err(|_| storage_error())
}

enum Loaded {
    Missing,
    Unreadable,
    Saved(Saved),
}

fn load(path: &Path) -> io::Result<Loaded> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                "Could not read protected Google Drive credential storage",
            ));
        }
    };
    let mut data = Vec::new();
    Read::by_ref(&mut file)
        .take(64 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                "Could not read protected Google Drive credential storage",
            )
        })?;
    if data.len() > 64 * 1024 {
        return Ok(Loaded::Unreadable);
    }
    let Ok(plaintext) = unseal(&data).map(Zeroizing::new) else {
        return Ok(Loaded::Unreadable);
    };
    match serde_json::from_slice(&plaintext) {
        Ok(saved) => Ok(Loaded::Saved(saved)),
        Err(_) => Ok(Loaded::Unreadable),
    }
}

struct Loopback {
    listener: Option<TcpListener>,
    redirect: Url,
    url: Url,
    verifier: Zeroizing<String>,
    state: Zeroizing<String>,
}

impl Loopback {
    fn new(authorize: &Url, id: &str) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let redirect = Url::parse(&format!("http://{}/", listener.local_addr()?)).unwrap();
        let verifier = Zeroizing::new(random_string()?);
        let state = Zeroizing::new(random_string()?);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = authorize.clone();
        url.query_pairs_mut().extend_pairs([
            ("client_id", id),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("access_type", "offline"),
            ("prompt", "consent select_account"),
        ]);
        Ok(Self {
            listener: Some(listener),
            redirect,
            url,
            verifier,
            state,
        })
    }

    fn receive(&mut self, deadline: Instant, stop: &Shutdown) -> io::Result<Zeroizing<String>> {
        let listener = self.listener.take().unwrap();
        loop {
            let mut stream = loop {
                stop.check()?;
                let remaining = time_left(deadline)?;
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        stop.wait(remaining.min(Duration::from_millis(50)))?;
                    }
                    Err(e) => return Err(e),
                }
            };
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(Duration::from_millis(250)))?;
            let read_deadline = deadline.min(Instant::now() + Duration::from_secs(5));
            let mut raw = Zeroizing::new([0u8; 8192]);
            let mut len = 0;
            let parsed = loop {
                stop.check()?;
                let Some(left) = read_deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    time_left(deadline)?;
                    break None;
                };
                stream.set_read_timeout(Some(left.min(Duration::from_millis(100))))?;
                match stream.read(&mut raw[len..]) {
                    Ok(0) if len == 0 => break None,
                    Ok(0) => break Some(Err(http::invalid("Incomplete Google sign-in callback"))),
                    Ok(n) => len += n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue
                    }
                    Err(e) => return Err(e),
                }
                let mut headers = [httparse::EMPTY_HEADER; 48];
                let mut request = httparse::Request::new(&mut headers);
                match request.parse(&raw[..len]) {
                    Ok(httparse::Status::Complete(_)) => {
                        if matches!(
                            (request.method, request.path),
                            (Some("GET"), Some("/favicon.ico"))
                        ) {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            break None;
                        }
                        break Some(
                            if let (Some("GET"), Some(target)) = (request.method, request.path) {
                                callback(target, &self.state)
                            } else {
                                Err(http::invalid("Invalid Google sign-in callback"))
                            },
                        );
                    }
                    Ok(httparse::Status::Partial) if len < raw.len() => {}
                    _ => break Some(Err(http::invalid("Invalid Google sign-in callback"))),
                }
            };
            let Some(result) = parsed else {
                continue;
            };
            drop(listener);
            let (status, class, title, line) = if result.is_ok() {
                ("200 OK", "yes", "That’s it!", "You can close this tab. Perch takes it from here.")
            } else {
                ("400 Bad Request", "no", "Nothing was changed", "Close this tab, and try again in Perch whenever you like.")
            };
            let body = include_str!("signed_in.html")
                .replacen("{class}", class, 1)
                .replacen("{title}", title, 1)
                .replacen("{line}", line, 1);
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            return result;
        }
    }
}

fn callback(target: &str, expected: &str) -> io::Result<Zeroizing<String>> {
    let query = target
        .strip_prefix("/?")
        .ok_or_else(|| http::invalid("Invalid Google sign-in callback"))?;
    let mut state = None;
    let mut code = None;
    let mut denied = false;
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "state" if state.is_none() => state = Some(Zeroizing::new(value.into_owned())),
            "code" if code.is_none() => code = Some(Zeroizing::new(value.into_owned())),
            "state" | "code" => return Err(http::invalid("Duplicate Google sign-in parameter")),
            "error" => denied = true,
            _ => {}
        }
    }
    if !state.is_some_and(|state| bool::from(state.as_bytes().ct_eq(expected.as_bytes()))) {
        return Err(http::invalid("Google sign-in state did not match"));
    }
    if denied {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Google sign-in was declined",
        ));
    }
    code.filter(|code| !code.is_empty())
        .ok_or_else(|| http::invalid("Google sign-in code is missing"))
}

fn time_left(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Google sign-in timed out"))
}

pub(super) fn random_string() -> io::Result<String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng
        .try_fill_bytes(&mut *bytes)
        .map_err(|_| io::Error::other("Could not get OS randomness"))?;
    Ok(URL_SAFE_NO_PAD.encode(&*bytes))
}
