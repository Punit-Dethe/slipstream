//! Single-instance guard and window activation for `cloudwind-desktop`.
//!
//! Uses a per-API-endpoint Windows named mutex so clicking "Open Cloudwind" or "Send…"
//! while the desktop app is already open brings the existing window to the front and
//! switches it to the requested page instead of opening a duplicate window.

/// Normalize a requested page argument into one of the active top-level pages.
/// Legacy `"devices"` requests route into `"settings"`, where Devices now lives.
pub fn normalize_page(page: &str) -> &'static str {
    match page.trim() {
        "send" => "send",
        "devices" | "settings" => "settings",
        // Settings → Shortcuts (the shelf collection menu's "Shortcut…").
        "shortcuts" => "shortcuts",
        _ => "library",
    }
}

#[allow(dead_code)]
pub fn page_to_code(page: &str) -> usize {
    match normalize_page(page) {
        "send" => 1,
        "settings" => 3,
        "shortcuts" => 4,
        _ => 0,
    }
}

#[allow(dead_code)]
pub fn code_to_page(code: usize) -> &'static str {
    match code {
        1 => "send",
        2 | 3 => "settings",
        4 => "shortcuts",
        _ => "library",
    }
}

/// Derive a deterministic named-mutex identifier scoped to the target API endpoint
/// (so throwaway test agents on alternate ports do not collide with the main desktop app).
#[allow(dead_code)]
pub fn mutex_name_for_api(api_base: &str) -> String {
    let suffix: String = api_base
        .trim()
        .trim_end_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect();
    if suffix.is_empty() {
        "Local\\CloudwindDesktopSingleInstance".to_string()
    } else {
        format!("Local\\CloudwindDesktopSingleInstance_{suffix}")
    }
}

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

/// Try to become the sole `cloudwind-desktop` instance for `api_base`.
/// If another instance is already running, bring its window to the front, ask it to
/// switch to `page`, and return `None`.
pub fn try_acquire_or_activate(api_base: &str, page: &str) -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        win::try_acquire_or_activate(api_base, page)
    }
    #[cfg(unix)]
    {
        unix::try_acquire_or_activate(api_base, page).map(|inner| SingleInstanceGuard { inner })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (api_base, page);
        Some(SingleInstanceGuard {})
    }
}

#[cfg(windows)]
pub use win::install_activate_hook;

#[cfg(unix)]
impl SingleInstanceGuard {
    /// Start listening on the per-endpoint Unix socket so secondary launches switch page and focus us.
    pub fn install_activate_hook(&mut self, on_page: impl Fn(&'static str) + Send + Sync + 'static) {
        self.inner.install_activate_hook(on_page);
    }
}

#[cfg(windows)]
mod win {
    use std::sync::{Arc, OnceLock};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
        System::Threading::CreateMutexW,
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                FindWindowW, IsIconic, PostMessageW, RegisterWindowMessageW, SetForegroundWindow,
                ShowWindow, WM_NCDESTROY, SW_RESTORE, SW_SHOW,
            },
        },
    };

    use super::{code_to_page, mutex_name_for_api, page_to_code, SingleInstanceGuard};

    const WINDOW_TITLE: &str = "Slipstream";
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

    pub(super) fn try_acquire_or_activate(api_base: &str, page: &str) -> Option<SingleInstanceGuard> {
        let name = wide(&mutex_name_for_api(api_base));
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if h.is_null() {
                return Some(SingleInstanceGuard {
                    handle: std::ptr::null_mut(),
                });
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
        let title = wide(WINDOW_TITLE);
        let msg = activate_message_id();
        let code = page_to_code(page);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
                if msg != 0 {
                    let _ = PostMessageW(hwnd, msg, code, 0);
                }
            }
        }
    }

    /// Subclass `hwnd` so secondary launches can switch the active page and bring us forward.
    pub fn install_activate_hook(hwnd: isize, on_page: impl Fn(&'static str) + Send + Sync + 'static) {
        let _ = activate_message_id();
        let _ = ON_ACTIVATE.set(Arc::new(on_page));
        unsafe {
            let _ = SetWindowSubclass(hwnd as HWND, Some(activate_subclass_proc), SUBCLASS_ID, 0);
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
            on_page: impl Fn(&'static str) + Send + Sync + 'static,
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
                            let mut buf = [0u8; 64];
                            if let Ok(n) = stream.read(&mut buf) {
                                if let Ok(raw) = std::str::from_utf8(&buf[..n]) {
                                    let trimmed = raw.trim();
                                    if !trimmed.is_empty() {
                                        on_page(normalize_page(trimmed));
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

    fn endpoint_key(api_base: &str) -> String {
        let suffix: String = api_base
            .trim()
            .trim_end_matches('/')
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(64)
            .collect();
        if suffix.is_empty() {
            "default".to_owned()
        } else {
            suffix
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

    pub(super) fn try_acquire_in_dir(dir: &Path, api_base: &str, page: &str) -> Option<Guard> {
        let key = endpoint_key(api_base);
        let lock_path = dir.join(format!("desktop-{key}.lock"));
        let sock_path = dir.join(format!("desktop-{key}.sock"));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .open(&lock_path)
            .ok()?;
        let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            if let Ok(mut stream) = UnixStream::connect(&sock_path) {
                let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                let _ = stream.write_all(normalize_page(page).as_bytes());
                let _ = stream.flush();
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

    pub(super) fn try_acquire_or_activate(api_base: &str, page: &str) -> Option<Guard> {
        let dir = runtime_dir().ok()?;
        try_acquire_in_dir(&dir, api_base, page)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;

        #[test]
        fn unix_single_instance_locks_and_forwards_requested_page() {
            let dir = tempfile::tempdir().unwrap();
            let mut primary = try_acquire_in_dir(dir.path(), "http://127.0.0.1:49888", "library")
                .expect("primary instance acquires lock");
            let (tx, rx) = mpsc::channel();
            primary.install_activate_hook(move |page| {
                let _ = tx.send(page);
            });

            // Secondary launch for same endpoint returns None and activates the primary on "send".
            assert!(try_acquire_in_dir(dir.path(), "http://127.0.0.1:49888/", "send").is_none());
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "send");

            // Different endpoint does not collide.
            let other = try_acquire_in_dir(dir.path(), "http://127.0.0.1:49889", "settings");
            assert!(other.is_some());
            drop(other);
            drop(primary);

            // Re-acquiring after drop succeeds.
            assert!(try_acquire_in_dir(dir.path(), "http://127.0.0.1:49888", "library").is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_code_roundtrips_and_defaults_to_library() {
        for page in ["library", "send", "settings", "shortcuts"] {
            assert_eq!(code_to_page(page_to_code(page)), page);
        }
        assert_eq!(normalize_page("devices"), "settings");
        assert_eq!(code_to_page(2), "settings");
        assert_eq!(normalize_page("unknown"), "library");
        assert_eq!(code_to_page(99), "library");
    }

    #[test]
    fn mutex_name_is_scoped_per_api_endpoint() {
        let a = mutex_name_for_api("http://127.0.0.1:47616");
        let b = mutex_name_for_api("http://127.0.0.1:47716/");
        let a2 = mutex_name_for_api("http://127.0.0.1:47616/");
        assert_eq!(a, a2);
        assert_ne!(a, b);
        assert!(a.starts_with("Local\\CloudwindDesktopSingleInstance_"));
    }
}
