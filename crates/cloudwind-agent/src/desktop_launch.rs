//! Launching the on-demand native desktop UI (`cloudwind-desktop.exe`) from the agent.
//! The desktop app is the only UI: the agent itself shows none and its local API serves JSON only.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(windows)]
pub const DESKTOP_EXE_NAME: &str = "cloudwind-desktop.exe";
#[cfg(not(windows))]
pub const DESKTOP_EXE_NAME: &str = "cloudwind-desktop";

use crate::runtime::Runtime;

pub const DEFAULT_PAGE: &str = "library";

/// Normalize an optional page selector to one of the known desktop pages.
pub fn normalize_page(page: Option<&str>) -> &'static str {
    match page.map(str::trim) {
        Some("send") => "send",
        Some("devices") => "devices",
        Some("settings") => "settings",
        Some("shortcuts") => "shortcuts",
        // What is new in the next version, or in this one after an update.
        Some("update") => "update",
        // The first setup.
        Some("welcome") => "welcome",
        // Closes the window that is open.
        Some("quit") => "quit",
        _ => DEFAULT_PAGE,
    }
}

/// Build the CLI argument list passed to `cloudwind-desktop`:
/// `--api <api_url> --page <page> [--token-file <path>]`.
pub fn build_launch_args(api_url: &str, page: Option<&str>, token_file: Option<&Path>) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--api".to_string(),
        api_url.trim_end_matches('/').to_string(),
        "--page".to_string(),
        normalize_page(page).to_string(),
    ]
    .map(OsString::from)
    .into();
    if let Some(path) = token_file {
        args.push("--token-file".into());
        args.push(path.into());
    }
    args
}

/// Look for `cloudwind-desktop(.exe)` inside `dir`.
pub fn desktop_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(DESKTOP_EXE_NAME);
    candidate.is_file().then_some(candidate)
}

/// Look for `cloudwind-desktop(.exe)` next to the currently running agent executable.
pub fn desktop_exe_near_current() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok()?;
    desktop_exe_in_dir(cur.parent()?)
}

/// Open the native desktop app on `page`, pointing at the local API of `runtime`. If `cloudwind-desktop(.exe)` is
/// missing or fails to start, tell the user (a message box on Windows) instead of silently doing
/// nothing.
pub(crate) fn close_desktop(runtime: &Runtime) {
    if let Some(exe) = desktop_exe_near_current().filter(|_| !runtime.ui_url.trim().is_empty()) {
        let _ = Command::new(exe)
            .args(build_launch_args(&runtime.ui_url, Some("quit"), None))
            .stdin(std::process::Stdio::null())
            .spawn();
    }
}

pub fn open_desktop(runtime: &Runtime, page: Option<&str>) {
    if let Err(problem) = launch(runtime, page, desktop_exe_near_current()) {
        eprintln!("warning: {problem}");
        show_launch_problem(problem);
    }
}

/// A missing desktop app is fine on an unattended first start.
pub(crate) fn open_welcome(runtime: &Runtime) -> bool {
    let Some(exe) = desktop_exe_near_current() else { return false };
    match launch(runtime, Some("welcome"), Some(exe)) {
        Ok(()) => !runtime.ui_url.trim().is_empty(),
        Err(problem) => {
            eprintln!("warning: {problem}");
            false
        }
    }
}

fn launch(runtime: &Runtime, page: Option<&str>, exe: Option<PathBuf>) -> Result<(), String> {
    let api_url = runtime.ui_url.as_str();
    let token_file = runtime.config_path.as_deref().map(crate::web::token_file);
    if api_url.trim().is_empty() {
        return Ok(());
    }
    let problem = match exe {
        Some(exe) => match start_desktop(&exe, build_launch_args(api_url, page, token_file.as_deref())) {
            Ok(mut child) => {
                // Reap the child on Unix so closing the desktop window does not leave a zombie.
                #[cfg(unix)]
                let _ = std::thread::Builder::new()
                    .name("desktop-reap".into())
                    .stack_size(64 * 1024)
                    .spawn(move || {
                        let _ = child.wait();
                    });
                #[cfg(not(unix))]
                let _ = &mut child;
                return Ok(());
            }
            Err(e) => format!("Could not start the Perch desktop app ({}): {e}", exe.display()),
        },
        None => format!(
            "The Perch desktop app ({DESKTOP_EXE_NAME}) was not found next to the Perch agent. \
             Reinstall Perch to restore it."
        ),
    };
    Err(problem)
}

fn start_desktop(exe: &Path, args: Vec<OsString>) -> std::io::Result<std::process::Child> {
    let mut command = Command::new(exe);
    command.args(args).stdin(std::process::Stdio::null());
    #[cfg(all(target_os = "linux", feature = "shelf"))]
    crate::linux_remote::pass_token(&mut command);
    command.spawn()
}

#[cfg(windows)]
fn show_launch_problem(message: String) {
    // On its own short-lived thread so the tray / caller never blocks on the dialog.
    let _ = std::thread::Builder::new()
        .name("desktop-launch-msg".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
            let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
            let title: Vec<u16> = "Perch".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING) };
        });
}

#[cfg(not(windows))]
fn show_launch_problem(_message: String) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_launch_args_and_normalizes_page() {
        assert_eq!(
            build_launch_args("http://127.0.0.1:47616/", None, None),
            vec!["--api", "http://127.0.0.1:47616", "--page", "library"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("send"), None),
            vec!["--api", "http://127.0.0.1:47716", "--page", "send"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("devices"), None),
            vec!["--api", "http://127.0.0.1:47716", "--page", "devices"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("settings"), None),
            vec!["--api", "http://127.0.0.1:47716", "--page", "settings"]
        );
        assert_eq!(
            build_launch_args("http://127.0.0.1:47716", Some("unknown"), None),
            vec!["--api", "http://127.0.0.1:47716", "--page", "library"]
        );
    }

    #[test]
    fn finds_desktop_exe_only_when_present_as_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(desktop_exe_in_dir(dir.path()).is_none());
        let exe = dir.path().join(DESKTOP_EXE_NAME);
        std::fs::write(&exe, b"stub").unwrap();
        assert_eq!(desktop_exe_in_dir(dir.path()).as_deref(), Some(exe.as_path()));
    }

    #[test]
    fn prepares_a_new_default_profile_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let state = dir.path().join("state");

        assert!(!crate::prepare_desktop_profile(&config, &state, true).unwrap());
        assert!(!config.exists());
        assert!(crate::prepare_desktop_profile(&config, &state, false).unwrap());
        let defaults = std::fs::read(&config).unwrap();
        assert!(!crate::prepare_desktop_profile(&config, &state, false).unwrap());
        assert_eq!(std::fs::read(&config).unwrap(), defaults);

        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&state).unwrap();
        assert!(!crate::prepare_desktop_profile(&config, &state, false).unwrap());
        assert!(config.is_file());
    }
}
