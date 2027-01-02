//! What a second start asks of the Slipstream that is running: the entries of the launcher icon
//! (right-click in the dock), and the shelf when it is simply started again. Desktops without a
//! tray have no other way in, and no other way to quit.
//!
//! One Unix socket in the private runtime folder; a thread sleeps in `accept`.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use crate::{desktop_launch, runtime::Runtime};

/// The right to bring a window to the front, from the click that asked for it (xdg-activation).
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn set_token(token: &str) {
    let token = (!token.is_empty()).then(|| token.to_owned());
    *TOKEN.lock().unwrap_or_else(|poison| poison.into_inner()) = token;
}

/// Give it to a program we start, in place of the one we were started with ourselves.
pub(crate) fn pass_token(command: &mut std::process::Command) {
    command.env_remove("DESKTOP_STARTUP_ID").env_remove("XDG_ACTIVATION_TOKEN");
    if let Some(token) = TOKEN.lock().unwrap_or_else(|poison| poison.into_inner()).take() {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
}

static LISTENER: OnceLock<UnixListener> = OnceLock::new();
/// What this start itself was asked for.
static FIRST: OnceLock<Request> = OnceLock::new();
/// A package update replaced our file while we ran, and this was asked for since.
static REPLACED: OnceLock<Option<Request>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Shelf,
    Open,
    Send,
    Quit,
}

impl Request {
    const ALL: [(&'static str, Self); 4] = [
        ("shelf", Self::Shelf),
        ("open", Self::Open),
        ("send", Self::Send),
        ("quit", Self::Quit),
    ];

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(known, _)| *known == name).map(|(_, request)| *request)
    }

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|(_, request)| *request == self).map_or("", |(name, _)| name)
    }

    /// `--do <name>`, as in packaging/app.slipstream.agent.desktop.
    pub(crate) fn from_args(args: impl Iterator<Item = std::ffi::OsString>) -> Option<Self> {
        let mut args = args.skip_while(|arg| arg != "--do");
        args.next()?;
        Self::parse(args.next()?.to_str()?)
    }
}

fn socket() -> std::io::Result<PathBuf> {
    Ok(crate::xdg::runtime_dir()?.join("agent.sock"))
}

/// 0.2.0 has no socket: after an update it would run on, and starting Slipstream would do nothing.
/// End the one whose program file is gone. `true` when there was one.
pub(crate) fn end_replaced_version() -> bool {
    if UnixStream::connect(socket().unwrap_or_default()).is_ok() {
        return false;
    }
    let gone = |entry: &std::fs::DirEntry| {
        let exe = std::fs::read_link(entry.path().join("exe"));
        exe.is_ok_and(|exe| exe.to_string_lossy().ends_with("/cloudwind-app (deleted)"))
    };
    let pid = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(gone)
        .find_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok());
    let Some(pid) = pid else { return false };
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if unsafe { libc::kill(pid, 0) } != 0 {
            break;
        }
    }
    true
}

/// Called with whether this start holds the single-instance lock. `false`: it has nothing more to
/// do.
pub(crate) fn start(primary: bool) -> bool {
    let request = Request::from_args(std::env::args_os());
    match request {
        _ if !primary => {
            if let Err(error) = ask(request.unwrap_or(Request::Shelf)) {
                eprintln!("warning: Perch is running and does not answer: {error}");
            }
            return false;
        }
        Some(Request::Quit) => return false,
        Some(request) => {
            let _ = FIRST.set(request);
        }
        None => {}
    }
    claim();
    true
}

/// Hand `request` to the Slipstream that is running.
fn ask(request: Request) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(socket()?)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    stream.write_all(format!("{}\n{token}", request.name()).as_bytes())
}

fn claim() {
    let Ok(path) = socket() else { return };
    // This start holds the lock: what is left here is from an earlier one.
    let _ = std::fs::remove_file(&path);
    match UnixListener::bind(&path) {
        Ok(listener) => {
            let _ = LISTENER.set(listener);
        }
        Err(error) => eprintln!("warning: a second start can't reach this one: {error}"),
    }
}

/// Do what this start was asked for, and answer later ones until the process ends.
pub(crate) fn serve(runtime: &Arc<Runtime>, has_ui: bool, first_start: bool) {
    let first = FIRST.get().copied();
    if first_start || first.is_some() {
        let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
        set_token(&token);
        let welcomed = first_start && has_ui && desktop_launch::open_welcome(runtime);
        if let Some(request) = after_welcome(first_start, welcomed, first) {
            set_token(&token);
            perform(runtime, has_ui, request);
        }
        set_token("");
    }
    let Some(listener) = LISTENER.get() else { return };
    let runtime = Arc::downgrade(runtime);
    let _ = std::thread::Builder::new()
        .name("second-start".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut asked = String::new();
                if stream.take(512).read_to_string(&mut asked).is_err() {
                    continue;
                }
                let Some(runtime) = runtime.upgrade() else { return };
                let (name, token) = asked.split_once('\n').unwrap_or((&asked, ""));
                if let Some(request) = Request::parse(name) {
                    set_token(token);
                    perform(&runtime, has_ui, request);
                }
            }
        });
}

/// The very first start. No installer asks anything on Linux, so start with the desktop from now
/// on (a switch in General turns it off). The setup opens by itself; without the desktop app the
/// shelf shows, or it looks as if nothing happened.
pub(crate) fn first_start() {
    if let Err(error) = crate::autostart::set_enabled(true, None) {
        eprintln!("warning: Perch will not start at login: {error:#}");
    }
}

fn after_welcome(first_start: bool, welcomed: bool, request: Option<Request>) -> Option<Request> {
    match (first_start, welcomed) {
        (true, true) => None,
        (true, false) => Some(Request::Shelf),
        _ => request,
    }
}

/// Call last in `main`: goes on as the new version, if there is one.
pub fn start_new_version() {
    use std::os::unix::process::CommandExt;
    let (Some(request), Some(new)) = (REPLACED.get(), new_version()) else { return };
    let mut arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(at) = arguments.iter().position(|argument| argument == "--do") {
        arguments.drain(at..arguments.len().min(at + 2));
    }
    let asked = request.map(|request| ["--do", request.name()]);
    let error = std::process::Command::new(new)
        .args(arguments)
        .args(asked.iter().flatten())
        .exec();
    eprintln!("warning: could not start the new version: {error}");
}

/// The file now at the place we were started from, when it is not the one we run.
fn new_version() -> Option<PathBuf> {
    let link = std::fs::read_link("/proc/self/exe").ok()?;
    let path = PathBuf::from(link.to_str()?.strip_suffix(" (deleted)")?);
    path.is_file().then_some(path)
}

/// An update put new files in the place of ours.
pub(crate) fn restart_as_new_version(runtime: &Arc<Runtime>) {
    let _ = REPLACED.set(None);
    desktop_launch::close_desktop(runtime);
    runtime.request_shutdown();
}

pub(crate) fn perform(runtime: &Arc<Runtime>, has_ui: bool, request: Request) {
    if request != Request::Quit && new_version().is_some() && REPLACED.set(Some(request)).is_ok() {
        desktop_launch::close_desktop(runtime);
        runtime.request_shutdown();
        return;
    }
    match request {
        Request::Shelf => {
            if runtime.with_shelf_settings(|s| s.enabled) {
                if let Some(ui) = runtime.shelf_ui.get() {
                    ui.show(crate::shelf_runtime::ShowReason::Hotkey);
                }
            }
        }
        Request::Open if has_ui => desktop_launch::open_desktop(runtime, Some("library")),
        Request::Send if has_ui => desktop_launch::open_desktop(runtime, Some("send")),
        Request::Open | Request::Send => {}
        Request::Quit => {
            desktop_launch::close_desktop(runtime);
            crate::shelf_ui::forget_gnome_keys();
            runtime.request_shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{after_welcome, Request};

    #[test]
    fn desktop_launch_welcome_takes_the_place_of_the_first_launcher_request() {
        for request in [None, Some(Request::Open), Some(Request::Send), Some(Request::Shelf)] {
            assert_eq!(after_welcome(true, true, request), None);
            assert_eq!(after_welcome(true, false, request), Some(Request::Shelf));
            assert_eq!(after_welcome(false, false, request), request);
        }
    }

    #[test]
    fn the_launcher_entries_name_requests_we_know() {
        let entry = include_str!("../../../packaging/app.slipstream.agent.desktop");
        let asked: Vec<_> = entry
            .lines()
            .filter_map(|line| line.strip_prefix("Exec=cloudwind-app --do "))
            .map(|name| Request::from_args(["--do".into(), name.into()].into_iter()))
            .collect();
        assert_eq!(asked, [Some(Request::Open), Some(Request::Send), Some(Request::Quit)]);
        assert_eq!(Request::from_args(std::iter::empty()), None);
        assert_eq!(Request::from_args(["--do".into()].into_iter()), None);
    }
}
