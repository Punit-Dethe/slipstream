//! Single-instance guard and window activation for `cloudwind-desktop`.
//!
//! A second launch activates the existing window and switches to the requested page.

/// Not a page: Quit in the tray asks the open window to close as well.
pub const QUIT: &str = "quit";

/// Normalize a requested page argument into one of the active top-level pages.
/// Legacy `"devices"` requests route into `"settings"`, where Devices now lives.
pub fn normalize_page(page: &str) -> &'static str {
    match page.trim() {
        "send" | "devices" => "send",
        "settings" => "settings",
        // Settings → Shortcuts (the shelf collection menu's "Shortcut…").
        "shortcuts" => "shortcuts",
        // The first setup.
        "welcome" => "welcome",
        // What is new.
        "update" => "update",
        QUIT => QUIT,
        _ => "library",
    }
}

#[allow(dead_code)]
pub fn page_to_code(page: &str) -> usize {
    match normalize_page(page) {
        "send" => 1,
        "settings" => 3,
        "shortcuts" => 4,
        QUIT => 5,
        "welcome" => 6,
        "update" => 7,
        _ => 0,
    }
}

#[allow(dead_code)]
pub fn code_to_page(code: usize) -> &'static str {
    match code {
        1 => "send",
        2 | 3 => "settings",
        4 => "shortcuts",
        5 => QUIT,
        6 => "welcome",
        7 => "update",
        _ => "library",
    }
}

// Keep the name used by the previous release for the default endpoint.
#[cfg(windows)]
const DESKTOP_MUTEX_NAME: &str = "Local\\CloudwindDesktopSingleInstance_http___127_0_0_1_47616";

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    inner: unix::Guard,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Try to become the sole `cloudwind-desktop` instance in this session.
/// If another instance is already running, bring its window to the front, ask it to
/// switch to `page`, and return `None`.
pub fn try_acquire_or_activate(page: &str) -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        win::try_acquire_or_activate(page)
    }
    #[cfg(unix)]
    {
        unix::try_acquire_or_activate(page).map(|inner| SingleInstanceGuard { inner })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = page;
        Some(SingleInstanceGuard {})
    }
}

#[cfg(windows)]
pub use win::install_activate_hook;

#[cfg(unix)]
impl SingleInstanceGuard {
    /// Start listening on the Unix socket so secondary launches switch page and focus us.
    pub fn install_activate_hook(&mut self, on_page: impl Fn(&'static str, Option<String>) + Send + Sync + 'static) {
        self.inner.install_activate_hook(on_page);
    }
}

#[cfg(windows)]
mod win {
    use std::{sync::{Arc, OnceLock}, time::Duration};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
        System::Threading::{CreateMutexExW, SYNCHRONIZATION_SYNCHRONIZE},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                FindWindowExW, GetPropW, IsIconic, PostMessageW, RegisterWindowMessageW, RemovePropW,
                SetForegroundWindow, SetPropW,
                ShowWindow, WM_NCDESTROY, SW_RESTORE, SW_SHOW,
            },
        },
    };

    use super::{code_to_page, DESKTOP_MUTEX_NAME, page_to_code, SingleInstanceGuard};

    const WINDOW_PROPERTY: &str = "CloudwindDesktopWindow";
    const SUBCLASS_ID: usize = 0x4357_4432; // "CWD2"

    static ACTIVATE_MSG: OnceLock<u32> = OnceLock::new();
    static ON_ACTIVATE: OnceLock<Arc<dyn Fn(&'static str) + Send + Sync>> = OnceLock::new();

    fn activate_message_id() -> u32 {
        *ACTIVATE_MSG.get_or_init(|| {
            let name = wide("CloudwindDesktopActivateV1");
            unsafe { RegisterWindowMessageW(name.as_ptr()) }
        })
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn try_acquire_or_activate(page: &str) -> Option<SingleInstanceGuard> {
        let name = wide(DESKTOP_MUTEX_NAME);
        unsafe {
            let h = CreateMutexExW(std::ptr::null(), name.as_ptr(), 0, SYNCHRONIZATION_SYNCHRONIZE);
            if h.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                focus_existing_window(page);
                return None;
            }
            Some(SingleInstanceGuard { handle: h })
        }
    }

    fn focus_existing_window(page: &str) {
        let property = wide(WINDOW_PROPERTY);
        let msg = activate_message_id();
        let code = page_to_code(page);
        // The first launch owns the mutex before its window and activation hook are ready.
        for _ in 0..40 {
            unsafe {
                let mut hwnd = std::ptr::null_mut();
                loop {
                    hwnd = FindWindowExW(std::ptr::null_mut(), hwnd, std::ptr::null(), std::ptr::null());
                    if hwnd.is_null() {
                        break;
                    }
                    if !GetPropW(hwnd, property.as_ptr()).is_null() {
                        if page != super::QUIT {
                            let _ = SetForegroundWindow(hwnd);
                        }
                        let _ = PostMessageW(hwnd, msg, code, 0);
                        return;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Subclass `hwnd` so secondary launches can switch the active page and bring us forward.
    pub fn install_activate_hook(hwnd: isize, on_page: impl Fn(&'static str) + Send + Sync + 'static) {
        let _ = activate_message_id();
        let _ = ON_ACTIVATE.set(Arc::new(on_page));
        unsafe {
            if SetWindowSubclass(hwnd as HWND, Some(activate_subclass_proc), SUBCLASS_ID, 0) != 0 {
                SetPropW(hwnd as HWND, wide(WINDOW_PROPERTY).as_ptr(), std::ptr::dangling_mut());
            }
        }
    }

    unsafe extern "system" fn activate_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass_id: usize,
        _ref_data: usize,
    ) -> LRESULT {
        let activate_msg = activate_message_id();
        if activate_msg != 0 && msg == activate_msg {
            if code_to_page(wparam) == super::QUIT {
                let _ = slint::quit_event_loop();
                return 0;
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
            if let Some(cb) = ON_ACTIVATE.get() {
                cb(code_to_page(wparam));
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            RemovePropW(hwnd, wide(WINDOW_PROPERTY).as_ptr());
            let _ = RemoveWindowSubclass(hwnd, Some(activate_subclass_proc), subclass_id);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

#[cfg(unix)]
mod unix {
    use std::{
        fs::{self, File, OpenOptions},
        io::{Read, Write},
        os::{
            fd::AsRawFd,
            unix::{
                fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
                net::{UnixListener, UnixStream},
            },
        },
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    use super::normalize_page;

    pub(super) struct Guard {
        _lock: File,
        sock_path: PathBuf,
        listener: Option<UnixListener>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let _ = UnixStream::connect(&self.sock_path);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
            let _ = fs::remove_file(&self.sock_path);
        }
    }

    impl Guard {
        pub(super) fn install_activate_hook(
            &mut self,
            on_page: impl Fn(&'static str, Option<String>) + Send + Sync + 'static,
        ) {
            let Some(listener) = self.listener.take() else {
                return;
            };
            let stop = Arc::clone(&self.stop);
            if let Ok(handle) = thread::Builder::new()
                .name("desktop-activate".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    for conn in listener.incoming() {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if let Ok(mut stream) = conn {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                            let mut buf = [0u8; 512];
                            if let Ok(n) = stream.read(&mut buf) {
                                if let Ok(raw) = std::str::from_utf8(&buf[..n]) {
                                    let (page, token) = raw.split_once('\n').unwrap_or((raw, ""));
                                    let trimmed = page.trim();
                                    let token = (!token.is_empty()).then(|| token.to_owned());
                                    if trimmed == super::QUIT {
                                        let _ = slint::quit_event_loop();
                                    } else if !trimmed.is_empty() {
                                        on_page(normalize_page(trimmed), token);
                                    }
                                }
                            }
                        }
                    }
                })
            {
                self.worker = Some(handle);
            }
        }
    }

    fn runtime_dir() -> std::io::Result<PathBuf> {
        let uid = unsafe { libc::geteuid() };
        #[cfg(target_os = "macos")]
        let base = std::env::var("TMPDIR")
            .ok()
            .filter(|s| s.starts_with('/'))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .map(|p| p.join("slipstream"))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("slipstream-{uid}")));
        #[cfg(not(target_os = "macos"))]
        let base = std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| s.starts_with('/'))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .map(|p| p.join("slipstream"))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("slipstream-{uid}")));
        match fs::symlink_metadata(&base) {
            Ok(meta) => {
                if !meta.file_type().is_dir() || meta.uid() != uid {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "runtime dir not owned by current user",
                    ));
                }
                if (meta.permissions().mode() & 0o077) != 0 {
                    let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&base)?;
            }
            Err(err) => return Err(err),
        }
        Ok(base)
    }

    pub(super) fn try_acquire_in_dir(dir: &Path, page: &str) -> Option<Guard> {
        let lock_path = dir.join("desktop.lock");
        let sock_path = dir.join("desktop.sock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .open(&lock_path)
            .ok()?;
        let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                // A secondary launch can arrive between acquiring the lock and binding its socket.
                for _ in 0..20 {
                    if let Ok(mut stream) = UnixStream::connect(&sock_path) {
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        // The click that started this one is what lets the window come to the front.
                        let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
                        let _ = stream.write_all(format!("{}\n{token}", normalize_page(page)).as_bytes());
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
            return None;
        }
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).ok();
        if listener.is_some() {
            let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
        }
        Some(Guard {
            _lock: lock,
            sock_path,
            listener,
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        })
    }

    pub(super) fn try_acquire_or_activate(page: &str) -> Option<Guard> {
        let dir = runtime_dir().ok()?;
        try_acquire_in_dir(&dir, page)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;

        #[test]
        fn unix_single_instance_locks_and_forwards_requested_page() {
            let dir = tempfile::tempdir().unwrap();
            let mut primary = try_acquire_in_dir(dir.path(), "library")
                .expect("primary instance acquires lock");
            let (tx, rx) = mpsc::channel();
            primary.install_activate_hook(move |page, _| {
                let _ = tx.send(page);
            });

            // The secondary launch activates the primary on "send".
            assert!(try_acquire_in_dir(dir.path(), "send").is_none());
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "send");

            drop(primary);

            // Re-acquiring after drop succeeds.
            assert!(try_acquire_in_dir(dir.path(), "library").is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_code_roundtrips_and_defaults_to_library() {
        for page in ["library", "send", "settings", "shortcuts", crate::welcome::PAGE, crate::update::PAGE, QUIT] {
            assert_eq!(code_to_page(page_to_code(page)), page);
        }
        assert_eq!(normalize_page("devices"), "send");
        assert_eq!(code_to_page(2), "settings");
        assert_eq!(normalize_page("unknown"), "library");
        assert_eq!(code_to_page(99), "library");
    }

}
