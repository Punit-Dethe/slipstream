//! New versions: looks for them, tells about one once, and puts it in place when the user says so.
//! docs/UPDATES.md has the whole picture.
//!
//! Nothing runs and nothing is held in between: the maintenance thread asks once a minute whether
//! it is time, and a look or a download is a short-lived thread.

mod manifest;
mod put;

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::runtime::Runtime;
use manifest::{File, Manifest, Note};

/// Who may sign an update. The other half is outside the repository.
const KEY: &str = match option_env!("PERCH_UPDATE_KEY") {
    Some(key) => key,
    None => "BDMHMRuDTU7eezBup0I//5vqztvjTCTHa4jOYdA4NCMs86NTszQrIV/sLnM0X32Vvjkf8cxNmMD05hx5RY+NJeM=",
};
/// Set while building to try an update from another place.
const RELEASES: &str = match option_env!("PERCH_UPDATE_FROM") {
    Some(from) => from,
    None => "https://github.com/Punit-Dethe/slipstream/releases",
};
const CURRENT: &str = env!("CARGO_PKG_VERSION");

const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const AFTER_A_FAILURE: Duration = Duration::from_secs(60 * 60);

/// What outlives a restart.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    automatic: bool,
    /// The version the user was told about.
    told: String,
    /// The version that is being put in place, and what is new in it.
    putting: Option<Release>,
}

impl Default for Saved {
    fn default() -> Self {
        Self { automatic: true, told: String::new(), putting: None }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Release {
    version: String,
    date: String,
    notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    /// This is the newest version, as far as we know.
    #[default]
    Idle,
    Available,
    Downloading,
    Installing,
    /// This start is the first one of the new version.
    Done,
    Failed,
}

#[derive(Default)]
struct Now {
    saved: Saved,
    phase: Phase,
    looking: bool,
    release: Release,
    file: Option<File>,
    progress: f32,
    error: String,
    next: Option<Instant>,
}

/// What the desktop app shows.
#[derive(Serialize)]
pub(crate) struct Snapshot {
    current: &'static str,
    automatic: bool,
    state: Phase,
    looking: bool,
    version: String,
    date: String,
    notes: Vec<Note>,
    progress: f32,
    error: String,
    /// This copy cannot replace itself: the button opens the download page.
    by_hand: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Action {
    Look,
    Install,
    Automatic { on: bool },
}

pub(crate) struct Updates {
    saved: PathBuf,
    folder: PathBuf,
    now: Mutex<Now>,
}

impl Updates {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let saved = state_dir.join("update.json");
        let mut now = Now {
            saved: std::fs::read(&saved)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            ..Now::default()
        };
        let updates = Self { saved, folder: state_dir.join("update"), now: Mutex::default() };
        if let Some(release) = now.saved.putting.take() {
            if release.version == CURRENT {
                now.phase = Phase::Done;
            } else {
                now.phase = Phase::Failed;
                now.error = NOT_IN_PLACE.into();
            }
            now.release = release;
            updates.save(&now);
        }
        *updates.now() = now;
        updates
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn save(&self, now: &Now) {
        let bytes = serde_json::to_vec_pretty(&now.saved).unwrap_or_default();
        let fresh = self.saved.with_extension("json.new");
        if let Err(error) = std::fs::write(&fresh, bytes).and_then(|()| std::fs::rename(&fresh, &self.saved)) {
            eprintln!("warning: could not save the update state: {error}");
        }
    }

    /// Whether this start ends an update, which its card then tells.
    pub(crate) fn has_ended(&self) -> bool {
        matches!(self.now().phase, Phase::Done | Phase::Failed)
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let now = self.now();
        Snapshot {
            current: CURRENT,
            automatic: now.saved.automatic,
            state: now.phase,
            looking: now.looking,
            version: now.release.version.clone(),
            date: now.release.date.clone(),
            notes: now.release.notes.clone(),
            progress: now.progress,
            error: now.error.clone(),
            by_hand: now.file.is_none(),
        }
    }

    /// Once a minute, from the maintenance thread.
    pub(crate) fn tick(self: &Arc<Self>, runtime: &Arc<Runtime>) {
        let due = {
            let now = self.now();
            now.saved.automatic && now.next.is_none_or(|next| Instant::now() >= next)
        };
        if due {
            self.look(runtime, true);
        }
    }

    fn look(self: &Arc<Self>, runtime: &Arc<Runtime>, tell: bool) {
        {
            let mut now = self.now();
            if now.looking || matches!(now.phase, Phase::Downloading | Phase::Installing) {
                return;
            }
            now.looking = true;
            // What an update before this start left behind. Not later: a download may begin meanwhile.
            let _ = std::fs::remove_dir_all(&self.folder);
        }
        put::clean_up();
        let updates = self.clone();
        self.spawn(runtime, move |runtime| {
            let found = newest(&client(), RELEASES, KEY);
            let told = updates.found(found, tell);
            if let Some(version) = told {
                tell_about(runtime, version);
            }
        });
    }

    /// Takes in what a look found. Returns the version to tell the user about.
    fn found(&self, found: Result<Manifest>, tell: bool) -> Option<String> {
        let mut now = self.now();
        now.looking = false;
        if matches!(now.phase, Phase::Downloading | Phase::Installing) {
            // The user took the version we already had.
            return None;
        }
        let manifest = match found {
            Ok(manifest) => manifest,
            Err(error) => {
                eprintln!("warning: could not look for updates: {error:#}");
                now.next = Some(Instant::now() + AFTER_A_FAILURE);
                if !tell && now.phase != Phase::Available {
                    now.error = "Couldn't look for updates. Check the internet connection".into();
                }
                return None;
            }
        };
        now.next = Some(Instant::now() + EVERY);
        now.error.clear();
        if !manifest::is_newer(&manifest.version, CURRENT) {
            if now.phase != Phase::Done {
                now.phase = Phase::Idle;
            }
            return None;
        }
        now.phase = Phase::Available;
        now.file = put::kind().and_then(|kind| manifest.files.get(kind).cloned());
        now.release = Release { version: manifest.version, date: manifest.date, notes: manifest.notes };
        if !tell || now.saved.told == now.release.version {
            return None;
        }
        now.saved.told = now.release.version.clone();
        self.save(&now);
        Some(now.release.version.clone())
    }

    fn install(self: &Arc<Self>, runtime: &Arc<Runtime>) {
        let (file, release) = {
            let mut now = self.now();
            if !matches!(now.phase, Phase::Available | Phase::Failed) {
                return;
            }
            let Some(file) = now.file.clone() else {
                drop(now);
                crate::runtime::open_target(&format!("{RELEASES}/latest"));
                return;
            };
            now.phase = Phase::Downloading;
            now.progress = 0.0;
            now.error.clear();
            (file, now.release.clone())
        };
        let updates = self.clone();
        self.spawn(runtime, move |runtime| {
            let from = format!("{RELEASES}/download/slipstream-v{}/{}", release.version, file.name);
            let result = download(&client(), &from, &file, &updates.folder, |progress| {
                updates.now().progress = progress;
            });
            let problem = match result {
                Err(error) => {
                    eprintln!("warning: could not download the update: {error:#}");
                    "The download stopped"
                }
                Ok(path) => {
                    {
                        let mut now = updates.now();
                        now.phase = Phase::Installing;
                        now.saved.putting = Some(release);
                        updates.save(&now);
                    }
                    let Err(error) = put::in_place(runtime, &path, &file.sha256) else { return };
                    eprintln!("warning: could not put the update in place: {error:#}");
                    NOT_IN_PLACE
                }
            };
            let mut now = updates.now();
            now.phase = Phase::Failed;
            now.error = problem.into();
            if now.saved.putting.take().is_some() {
                updates.save(&now);
            }
        });
    }

    fn spawn(
        &self,
        runtime: &Arc<Runtime>,
        work: impl FnOnce(&Arc<Runtime>) + Send + 'static,
    ) {
        let runtime = runtime.clone();
        let started = std::thread::Builder::new()
            .name("update".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let _work = runtime.begin_background_work();
                work(&runtime);
            });
        if started.is_err() {
            let mut now = self.now();
            now.looking = false;
            if now.phase == Phase::Downloading {
                now.phase = Phase::Available;
            }
        }
    }
}

const NOT_IN_PLACE: &str = "The new version could not be put in place";

/// The notice at the edge of the screen. The version stays in the desktop app after it.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn tell_about(runtime: &Arc<Runtime>, version: String) {
    if let Some(ui) = runtime.shelf_ui.get() {
        ui.update_ready(version);
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn tell_about(_runtime: &Arc<Runtime>, _version: String) {}

/// `GET` and `POST /api/update`.
pub(crate) fn handle(
    stream: &mut std::net::TcpStream,
    runtime: &Arc<Runtime>,
    method: &str,
    body: &[u8],
) {
    use crate::web::write_response;
    let json = "application/json; charset=utf-8";
    let Some(updates) = runtime.updates.get() else {
        return write_response(stream, "404 Not Found", json, br#"{"error":"not_found"}"#);
    };
    if method == "POST" {
        match serde_json::from_slice(body) {
            Ok(Action::Look) => updates.look(runtime, false),
            Ok(Action::Install) => updates.install(runtime),
            Ok(Action::Automatic { on }) => {
                let mut now = updates.now();
                now.saved.automatic = on;
                updates.save(&now);
            }
            Err(_) => {
                return write_response(stream, "400 Bad Request", json, br#"{"error":"invalid_json"}"#)
            }
        }
    }
    let snapshot = serde_json::to_vec(&updates.snapshot()).unwrap_or_default();
    write_response(stream, "200 OK", json, &snapshot);
}

fn client() -> ureq3::Agent {
    ureq3::Agent::config_builder()
        // GitHub sends on to where it keeps the files.
        .max_redirects(5)
        .https_only(RELEASES.starts_with("https:"))
        .max_idle_connections(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent("Perch")
        .tls_config(
            ureq3::tls::TlsConfig::builder()
                .root_certs(ureq3::tls::RootCerts::PlatformVerifier)
                .unversioned_rustls_crypto_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .build(),
        )
        .build()
        .into()
}

fn newest(client: &ureq3::Agent, releases: &str, key: &str) -> Result<Manifest> {
    let get = |name: &str| -> Result<Vec<u8>> {
        let mut answer = client.get(format!("{releases}/latest/download/{name}")).call()?;
        Ok(answer.body_mut().with_config().limit(manifest::MAX_BYTES).read_to_vec()?)
    };
    let bytes = get("update.json")?;
    let signature = String::from_utf8(get("update.json.sig")?).context("update signature")?;
    manifest::read(&bytes, &signature, key)
}

/// Downloads `file` into an empty `folder` and checks it there.
fn download(
    client: &ureq3::Agent,
    from: &str,
    file: &File,
    folder: &Path,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf> {
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder)?;
    let path = folder.join(&file.name);
    let mut answer = client.get(from).call()?;
    let mut body = answer.body_mut().as_reader();
    let mut out = std::fs::File::create(&path)?;
    let mut hash = Sha256::new();
    let mut chunk = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let read = body.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > file.size {
            bail!("the download is larger than it should be");
        }
        hash.update(&chunk[..read]);
        out.write_all(&chunk[..read])?;
        progress(size as f32 / file.size as f32);
    }
    out.sync_all()?;
    let digest: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if size != file.size || !digest.eq_ignore_ascii_case(&file.sha256) {
        let _ = std::fs::remove_file(&path);
        bail!("the download is not the file of the release");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const KEY: &str = include_str!("../../../../docs/fixtures/update/public-key.txt");
    const JSON: &[u8] = include_bytes!("../../../../docs/fixtures/update/update.json");
    const SIGNATURE: &[u8] = include_bytes!("../../../../docs/fixtures/update/update.json.sig");

    fn manifest() -> Manifest {
        manifest::read(JSON, std::str::from_utf8(SIGNATURE).unwrap(), KEY.trim()).unwrap()
    }

    /// Answers each request with the bytes for its path, after one redirect as GitHub does.
    fn serve(answers: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let answer = if let Some(kept) = path.strip_prefix("/kept") {
                    match answers.iter().find(|(name, _)| *name == kept) {
                        Some((_, bytes)) => {
                            let mut answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).into_bytes();
                            answer.extend(bytes);
                            answer
                        }
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    }
                } else {
                    format!("HTTP/1.1 302 Found\r\nLocation: /kept{path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
                };
                let _ = stream.write_all(&answer);
            }
        });
        base
    }

    fn plain_client() -> ureq3::Agent {
        ureq3::Agent::config_builder().max_redirects(5).build().into()
    }

    #[test]
    fn finds_the_newest_release_and_checks_who_signed_it() {
        let base = serve(vec![
            ("/latest/download/update.json", JSON.to_vec()),
            ("/latest/download/update.json.sig", SIGNATURE.to_vec()),
        ]);
        assert_eq!(newest(&plain_client(), &base, KEY.trim()).unwrap().version, "9.8.7");
        assert!(newest(&plain_client(), &base, super::KEY).is_err());
        // No release yet, or one without the two files.
        assert!(newest(&plain_client(), &serve(vec![]), KEY.trim()).is_err());
    }

    #[test]
    fn keeps_a_download_only_when_it_is_the_file_of_the_release() {
        let good = b"a new version".to_vec();
        let base = serve(vec![
            ("/good", good.clone()),
            ("/other", b"a bad version".to_vec()),
            ("/long", b"a new version and more".to_vec()),
            ("/short", b"a new".to_vec()),
        ]);
        let file = File {
            name: "setup.exe".into(),
            size: good.len() as u64,
            sha256: Sha256::digest(&good).iter().map(|b| format!("{b:02x}")).collect(),
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("update");
        let mut last = 0.0;
        let path = download(&plain_client(), &format!("{base}/good"), &file, &folder, |p| last = p).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), good);
        assert_eq!(last, 1.0);
        for wrong in ["other", "long", "short", "missing"] {
            let result = download(&plain_client(), &format!("{base}/{wrong}"), &file, &folder, |_| ());
            assert!(result.is_err(), "{wrong}");
        }
    }

    #[test]
    fn tells_about_a_version_once_and_remembers_the_switch() {
        let dir = tempfile::tempdir().unwrap();
        let updates = Updates::open(dir.path());
        assert!(updates.snapshot().automatic && !updates.has_ended());
        assert_eq!(updates.found(Ok(manifest()), true).as_deref(), Some("9.8.7"));
        assert_eq!(updates.found(Ok(manifest()), true), None);
        assert_eq!(updates.snapshot().state, Phase::Available);

        let again = Updates::open(dir.path());
        assert_eq!(again.found(Ok(manifest()), true), None);
        {
            let mut now = again.now();
            now.saved.automatic = false;
            again.save(&now);
        }
        assert!(!Updates::open(dir.path()).snapshot().automatic);
        // No connection: what we know stays.
        assert_eq!(again.found(Err(anyhow::anyhow!("offline")), true), None);
        assert_eq!(again.snapshot().state, Phase::Available);
    }

    #[test]
    fn a_look_that_ends_late_leaves_a_running_update_alone() {
        let dir = tempfile::tempdir().unwrap();
        let updates = Updates::open(dir.path());
        updates.found(Ok(manifest()), true);
        for phase in [Phase::Downloading, Phase::Installing] {
            updates.now().phase = phase;
            updates.now().looking = true;
            let mut newer = manifest();
            newer.version = "9.9.0".into();
            assert_eq!(updates.found(Ok(newer), true), None);
            let now = updates.snapshot();
            assert!(now.state == phase && now.version == "9.8.7" && !now.looking);
        }
    }

    #[test]
    fn the_start_after_an_update_tells_how_it_went_once() {
        let dir = tempfile::tempdir().unwrap();
        for (version, state) in [(CURRENT, Phase::Done), ("9.8.7", Phase::Failed)] {
            let updates = Updates::open(dir.path());
            {
                let mut now = updates.now();
                now.saved.putting = Some(Release { version: version.into(), ..Release::default() });
                updates.save(&now);
            }
            let after = Updates::open(dir.path());
            assert!(after.has_ended());
            assert_eq!(after.snapshot().state, state);
            assert!(!Updates::open(dir.path()).has_ended());
        }
    }

    #[test]
    fn a_signed_older_version_is_no_update() {
        let dir = tempfile::tempdir().unwrap();
        let updates = Updates::open(dir.path());
        let mut older = manifest();
        older.version = "0.0.1".into();
        assert_eq!(updates.found(Ok(older), true), None);
        assert_eq!(updates.snapshot().state, Phase::Idle);
    }
}
