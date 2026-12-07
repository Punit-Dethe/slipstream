use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use windows::{
    core::{w, BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, HWND, LPARAM},
        Storage::{
            FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
            Packaging::Appx::GetApplicationUserModelId,
        },
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Threading::{
                GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::WindowsAndMessaging::{
            EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
        },
    },
};

use cloudwind_shelf_core::capture::{encode_rgba_to_png, CaptureImage};

use crate::SourceApp;

const CACHE_CAPACITY: usize = 24;

type AppKey = (PathBuf, Option<String>);
thread_local! {
    static CACHE: RefCell<VecDeque<(AppKey, SourceApp)>> = const { RefCell::new(VecDeque::new()) };
}

/// Pin the process while the event is live so a queued job cannot resolve a recycled PID.
#[derive(Debug, Clone)]
pub struct SourceProcess(Arc<OwnedHandle>);

impl PartialEq for SourceProcess {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SourceProcess {}

impl SourceProcess {
    pub(super) fn open(pid: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        Some(Self(Arc::new(unsafe {
            OwnedHandle::from_raw_handle(handle.0)
        })))
    }

    pub fn resolve(self) -> Option<SourceApp> {
        self.resolve_with_package_requirement(false)
    }

    pub(super) fn resolve_with_package_requirement(
        self,
        require_package: bool,
    ) -> Option<SourceApp> {
        let process = HANDLE(self.0.as_raw_handle());
        let path = process_path(process)?;
        let aumid = app_user_model_id(process);
        if require_package && aumid.is_none() {
            return None;
        }
        let key = (path, aumid);
        if let Some(hit) = CACHE.with_borrow_mut(|cache| {
            let index = cache.iter().position(|(identity, _)| identity == &key)?;
            let entry = cache.remove(index)?;
            let hit = entry.1.clone();
            cache.push_back(entry);
            Some(hit)
        }) {
            return Some(hit);
        }

        let (path, aumid) = (&key.0, key.1.as_deref());
        let stem = path.file_stem()?.to_str()?;
        // A generic Shell broker does not identify the packaged app.
        if aumid.is_none() && is_generic_broker(stem) {
            return None;
        }
        let (package_name, image) = super::thumbs::source_artwork(path, aumid);
        let name = package_name
            .or_else(|| file_description(path))
            .unwrap_or_else(|| stem.to_owned());
        let icon_png = image.and_then(|image| {
            encode_rgba_to_png(&CaptureImage {
                width: image.width,
                height: image.height,
                rgba: image.rgba,
            })
            .ok()
        });
        let app = SourceApp {
            name,
            key: Some(stable_app_key(path, aumid)),
            icon_png: icon_png.map(Into::into),
        };
        CACHE.with_borrow_mut(|cache| {
            if cache.len() == CACHE_CAPACITY {
                cache.pop_front();
            }
            cache.push_back((key, app.clone()));
        });
        Some(app)
    }

    pub(super) fn identity(&self, pid: u32) -> Option<ProcessIdentity> {
        let process = HANDLE(self.0.as_raw_handle());
        let path = process_path(process)?;
        let aumid = app_user_model_id(process);
        let parent_pid = process_parent_pid(process);
        Some(ProcessIdentity {
            pid,
            parent_pid,
            normalized_path: normalize_exe_path(&path),
            aumid,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProcessIdentity {
    pub(super) pid: u32,
    pub(super) parent_pid: Option<u32>,
    pub(super) normalized_path: String,
    pub(super) aumid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppMatch {
    None,
    /// Owner and foreground belong to the same application; resolve `owner`.
    Owner,
    /// Owner is a same-folder child/parent helper of `foreground`; resolve `foreground`.
    Foreground,
}

pub(super) fn is_generic_broker(stem: &str) -> bool {
    ["RuntimeBroker", "ApplicationFrameHost", "dllhost", "svchost"]
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name))
}

/// Normalize a Windows executable path for stable case-insensitive comparison and keys.
pub(super) fn normalize_exe_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    let stripped = if let Some(unc) = trimmed
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| trimmed.strip_prefix(r"\\?\unc\"))
    {
        format!(r"\\{unc}")
    } else {
        trimmed
            .strip_prefix(r"\\?\")
            .unwrap_or(trimmed)
            .to_owned()
    };
    stripped.replace('/', "\\").to_ascii_lowercase()
}

/// Stable app identity key stored alongside [`SourceApp`].
pub(super) fn stable_app_key(path: &Path, aumid: Option<&str>) -> String {
    if let Some(aumid) = aumid.map(str::trim).filter(|id| !id.is_empty()) {
        format!("aumid:{}", aumid.to_ascii_lowercase())
    } else {
        format!("exe:{}", normalize_exe_path(path))
    }
}

fn exe_stem(normalized_path: &str) -> &str {
    let file = normalized_path.rsplit('\\').next().unwrap_or(normalized_path);
    file.strip_suffix(".exe").unwrap_or(file)
}

fn exe_dir(normalized_path: &str) -> Option<&str> {
    let (dir, _) = normalized_path.rsplit_once('\\')?;
    (!dir.is_empty()).then_some(dir)
}

fn is_shell_or_system_launcher(stem: &str) -> bool {
    [
        "explorer",
        "cmd",
        "powershell",
        "pwsh",
        "conhost",
        "openconsole",
        "windowsterminal",
        "wt",
    ]
    .iter()
    .any(|name| stem.eq_ignore_ascii_case(name))
}

fn is_system_dir(dir: &str) -> bool {
    dir.ends_with(r":\windows")
        || dir.ends_with(r":\windows\system32")
        || dir.ends_with(r":\windows\syswow64")
}

/// Pure decision function: determine whether a clipboard owner process and the foreground
/// process belong to the same application (handling multi-process browsers, packaged AUMIDs,
/// and same-directory parent/child helpers without letting background apps borrow focus).
pub(super) fn same_app_identity(owner: &ProcessIdentity, foreground: &ProcessIdentity) -> AppMatch {
    if owner.pid == foreground.pid {
        return AppMatch::Owner;
    }

    if let (Some(oa), Some(fa)) = (owner.aumid.as_deref(), foreground.aumid.as_deref()) {
        if !oa.is_empty() && oa.eq_ignore_ascii_case(fa) {
            return AppMatch::Owner;
        }
    }

    let owner_stem = exe_stem(&owner.normalized_path);
    let fg_stem = exe_stem(&foreground.normalized_path);
    if is_generic_broker(owner_stem) || is_generic_broker(fg_stem) {
        return AppMatch::None;
    }

    if !owner.normalized_path.is_empty() && owner.normalized_path == foreground.normalized_path {
        return AppMatch::Owner;
    }

    let parent_child = owner.parent_pid == Some(foreground.pid)
        || foreground.parent_pid == Some(owner.pid);
    if parent_child
        && !is_shell_or_system_launcher(owner_stem)
        && !is_shell_or_system_launcher(fg_stem)
    {
        if let (Some(owner_dir), Some(fg_dir)) = (
            exe_dir(&owner.normalized_path),
            exe_dir(&foreground.normalized_path),
        ) {
            if owner_dir == fg_dir && !is_system_dir(owner_dir) {
                return AppMatch::Foreground;
            }
        }
    }

    AppMatch::None
}

pub(super) fn window_pid(hwnd: HWND) -> Option<u32> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

pub(super) fn foreground_source() -> Option<SourceProcess> {
    window_pid(unsafe { GetForegroundWindow() }).and_then(SourceProcess::open)
}

/// Older packaged windows can be embedded in an ApplicationFrameHost window.
pub(super) fn foreground_hosts_pid(foreground: HWND, pid: u32) -> bool {
    let mut class = [0; 32];
    let len = unsafe { GetClassNameW(foreground, &mut class) } as usize;
    if !class[..len]
        .iter()
        .copied()
        .eq("ApplicationFrameWindow".encode_utf16())
    {
        return false;
    }

    struct Search {
        pid: u32,
        found: bool,
    }

    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        let search = unsafe { &mut *(param.0 as *mut Search) };
        search.found = window_pid(hwnd) == Some(search.pid);
        BOOL::from(!search.found)
    }

    let mut search = Search { pid, found: false };
    // Enumeration is synchronous and the state is confined to this callback.
    let _ = unsafe {
        EnumChildWindows(
            Some(foreground),
            Some(visit),
            LPARAM((&mut search as *mut Search) as isize),
        )
    };
    search.found
}

pub(super) fn external_drag_source() -> Option<SourceProcess> {
    window_pid(unsafe { GetForegroundWindow() })
        .filter(|&pid| pid != unsafe { GetCurrentProcessId() })
        .and_then(SourceProcess::open)
}

pub(super) fn process_path(process: HANDLE) -> Option<PathBuf> {
    fn query(process: HANDLE, buf: &mut [u16]) -> windows::core::Result<PathBuf> {
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )?;
        }
        Ok(OsString::from_wide(&buf[..len as usize]).into())
    }

    query(process, &mut [0; 512])
        .or_else(|err| {
            if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
                return Err(err);
            }
            query(process, &mut vec![0; 32_768])
        })
        .ok()
}

fn app_user_model_id(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let result =
        unsafe { GetApplicationUserModelId(process, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (result == ERROR_SUCCESS && len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

/// Read the inherited parent PID using `NtQueryInformationProcess(ProcessBasicInformation)`,
/// which works on `PROCESS_QUERY_LIMITED_INFORMATION` handles without enumerating all processes.
fn process_parent_pid(process: HANDLE) -> Option<u32> {
    #[repr(C)]
    struct ProcessBasicInformation {
        exit_status: i32,
        peb_base_address: *mut std::ffi::c_void,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }

    type NtQueryInformationProcessFn = unsafe extern "system" fn(
        HANDLE,
        u32,
        *mut std::ffi::c_void,
        u32,
        *mut u32,
    ) -> i32;

    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, windows::core::s!("NtQueryInformationProcess"))?;
        let query: NtQueryInformationProcessFn = std::mem::transmute(proc);
        let mut info = std::mem::zeroed::<ProcessBasicInformation>();
        let mut returned = 0u32;
        let status = query(
            process,
            0, // ProcessBasicInformation
            (&raw mut info).cast(),
            size_of::<ProcessBasicInformation>() as u32,
            &mut returned,
        );
        if status < 0 {
            return None;
        }
        u32::try_from(info.inherited_from_unique_process_id)
            .ok()
            .filter(|&pid| pid != 0)
    }
}

fn file_description(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let filename = PCWSTR(wide.as_ptr());
    let size = unsafe { GetFileVersionInfoSizeW(filename, None) };
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(filename, None, size, data.as_mut_ptr().cast()) }.ok()?;

    let translations = version_value(&data, w!(r"\VarFileInfo\Translation"), 1).unwrap_or_default();
    translations
        .chunks_exact(4)
        .map(|pair| {
            (
                u16::from_le_bytes([pair[0], pair[1]]),
                u16::from_le_bytes([pair[2], pair[3]]),
            )
        })
        .chain([(0x0409, 1200), (0x0409, 1252)])
        .find_map(|(language, codepage)| {
            let key = format!(r"\StringFileInfo\{language:04x}{codepage:04x}\FileDescription");
            let wide: Vec<u16> = key.encode_utf16().chain([0]).collect();
            let bytes = version_value(&data, PCWSTR(wide.as_ptr()), 2)?;
            let chars: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|&c| c != 0)
                .collect();
            let name = String::from_utf16_lossy(&chars);
            let name = name.trim();
            (!name.is_empty()).then(|| name.to_owned())
        })
}

// VerQueryValueW returns a pointer into the input version resource.
fn version_value(data: &[u8], key: PCWSTR, unit_size: usize) -> Option<&[u8]> {
    let mut ptr = std::ptr::null_mut();
    let mut len = 0;
    unsafe { VerQueryValueW(data.as_ptr().cast(), key, &mut ptr, &mut len) }
        .as_bool()
        .then_some(())?;
    let start = (ptr as usize).checked_sub(data.as_ptr() as usize)?;
    let end = start.checked_add((len as usize).checked_mul(unit_size)?)?;
    data.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(pid: u32, parent_pid: Option<u32>, path: &str, aumid: Option<&str>) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            parent_pid,
            normalized_path: normalize_exe_path(Path::new(path)),
            aumid: aumid.map(str::to_owned),
        }
    }

    #[test]
    fn normalize_exe_path_strips_extended_prefix_and_lowercases() {
        assert_eq!(
            normalize_exe_path(Path::new(r"\\?\C:\Program Files\Zen Browser\zen.exe")),
            r"c:\program files\zen browser\zen.exe"
        );
        assert_eq!(
            normalize_exe_path(Path::new(r"\\?\UNC\server\share\App\app.exe")),
            r"\\server\share\app\app.exe"
        );
        assert_eq!(
            normalize_exe_path(Path::new("C:/Tools/Zen/Zen.EXE")),
            r"c:\tools\zen\zen.exe"
        );
    }

    #[test]
    fn same_app_identity_handles_multiprocess_and_helpers() {
        let zen_main = id(100, Some(1), r"C:\Program Files\Zen Browser\zen.exe", None);
        let zen_child = id(
            101,
            Some(100),
            r"\\?\C:\Program Files\Zen Browser\ZEN.EXE",
            None,
        );
        assert_eq!(same_app_identity(&zen_child, &zen_main), AppMatch::Owner);

        let zen_plugin = id(
            102,
            Some(100),
            r"C:\Program Files\Zen Browser\plugin-container.exe",
            None,
        );
        assert_eq!(
            same_app_identity(&zen_plugin, &zen_main),
            AppMatch::Foreground
        );

        let packaged_a = id(
            200,
            Some(1),
            r"C:\Program Files\WindowsApps\App\main.exe",
            Some("Vendor.App_123!App"),
        );
        let packaged_b = id(
            201,
            Some(200),
            r"C:\Program Files\WindowsApps\App\worker.exe",
            Some("vendor.app_123!app"),
        );
        assert_eq!(same_app_identity(&packaged_b, &packaged_a), AppMatch::Owner);
    }

    #[test]
    fn same_app_identity_rejects_unrelated_and_shell_launched_background_apps() {
        let explorer = id(10, Some(1), r"C:\Windows\explorer.exe", None);
        let notepad = id(20, Some(10), r"C:\Windows\notepad.exe", None);
        assert_eq!(same_app_identity(&notepad, &explorer), AppMatch::None);

        let terminal = id(30, Some(1), r"C:\Apps\WindowsTerminal.exe", None);
        let script = id(31, Some(30), r"C:\Apps\helper.exe", None);
        assert_eq!(same_app_identity(&script, &terminal), AppMatch::None);

        let broker_a = id(40, Some(1), r"C:\Windows\System32\RuntimeBroker.exe", None);
        let broker_b = id(41, Some(1), r"C:\Windows\System32\RuntimeBroker.exe", None);
        assert_eq!(same_app_identity(&broker_a, &broker_b), AppMatch::None);

        let bg = id(50, Some(1), r"C:\Program Files\BgTool\bg.exe", None);
        let zen = id(100, Some(1), r"C:\Program Files\Zen Browser\zen.exe", None);
        assert_eq!(same_app_identity(&bg, &zen), AppMatch::None);
    }
}
