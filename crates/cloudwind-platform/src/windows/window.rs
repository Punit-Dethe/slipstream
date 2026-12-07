use std::{ffi::c_void, mem};

use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_NONE,
        DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    },
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
    },
    UI::{
        Controls::MARGINS,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW,
            SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, MA_NOACTIVATE, STYLESTRUCT,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINDOWPOS, WM_MOUSEACTIVATE,
            WM_NCDESTROY, WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        },
    },
};

use super::{hwnd, last_error};
use crate::{Backdrop, Result, ShelfWindowHandle, SourceApp, StyleOpts};

/// Apply on the HWND's owning thread, before its first show. Backdrop and corner hints are
/// best effort. The UI supplies a tinted, rounded panel if the compositor cannot draw them.
pub(crate) fn apply_shelf_window_style(h: &ShelfWindowHandle, opts: StyleOpts) -> Result<()> {
    apply_style(h, opts, false)
}

pub(super) fn apply_layered_style(h: &ShelfWindowHandle) -> Result<()> {
    apply_style(
        h,
        StyleOpts {
            backdrop: Backdrop::None,
            rounded_corners: false,
            ..StyleOpts::default()
        },
        true,
    )?;
    // With a frameless layered HWND DWM has no frame to shadow or color.
    // Also suppress the Windows 11 border for active-window tracking and focus.
    set_dwm_attribute(hwnd(h)?, DWMWA_BORDER_COLOR as u32, DWMWA_COLOR_NONE as i32);
    Ok(())
}

fn apply_style(h: &ShelfWindowHandle, opts: StyleOpts, layered: bool) -> Result<()> {
    let hwnd = hwnd(h)?;
    unsafe {
        SetLastError(0);
        let styles = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if styles == 0 && GetLastError() != 0 {
            return Err(last_error("GetWindowLongPtrW"));
        }
        let mut wanted = 0;
        if opts.no_activate {
            wanted |= WS_EX_NOACTIVATE;
        }
        if opts.tool_window {
            wanted |= WS_EX_TOOLWINDOW;
        }
        if layered {
            wanted |= WS_EX_LAYERED;
        }
        if wanted == 0 {
            RemoveWindowSubclass(hwnd, Some(shelf_subclass), 0);
        } else if SetWindowSubclass(hwnd, Some(shelf_subclass), 0, wanted as usize) == 0 {
            return Err(last_error("SetWindowSubclass"));
        }
        let style = styles as u32 & !(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
        SetLastError(0);
        if SetWindowLongPtrW(hwnd, GWL_EXSTYLE, shelf_ex_style(style, wanted) as isize) == 0
            && GetLastError() != 0
        {
            return Err(last_error("SetWindowLongPtrW"));
        }

        let order = if opts.always_on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        if SetWindowPos(
            hwnd,
            order,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        ) == 0
        {
            return Err(last_error("SetWindowPos"));
        }
    }
    apply_backdrop(hwnd, opts.backdrop);
    let corners = if opts.rounded_corners {
        DWMWCP_ROUND
    } else {
        DWMWCP_DONOTROUND
    };
    set_dwm_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, corners);
    Ok(())
}

fn shelf_ex_style(mut style: u32, wanted: u32) -> u32 {
    if wanted & WS_EX_TOOLWINDOW != 0 {
        style &= !WS_EX_APPWINDOW;
    }
    style | wanted
}

unsafe extern "system" fn shelf_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    wanted: usize,
) -> LRESULT {
    let no_activate = wanted as u32 & WS_EX_NOACTIVATE != 0;
    match msg {
        // Active window tracking can ask via WM_MOUSEACTIVATE despite WS_EX_NOACTIVATE.
        WM_MOUSEACTIVATE if no_activate => return MA_NOACTIVATE as LRESULT,
        WM_WINDOWPOSCHANGING if no_activate => {
            let position = unsafe { &mut *(lparam as *mut WINDOWPOS) };
            position.flags |= SWP_NOACTIVATE;
        }
        // winit replaces the extended style during its first show and later state updates.
        WM_STYLECHANGING if wparam as i32 == GWL_EXSTYLE => {
            let style = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
            style.styleNew = shelf_ex_style(style.styleNew, wanted as u32);
        }
        WM_NCDESTROY => {
            unsafe { RemoveWindowSubclass(hwnd, Some(shelf_subclass), id) };
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn set_dwm_attribute(hwnd: HWND, attribute: u32, value: i32) -> bool {
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute,
            (&raw const value).cast(),
            mem::size_of_val(&value) as u32,
        ) >= 0
    }
}

fn apply_backdrop(hwnd: HWND, backdrop: Backdrop) {
    let material = match backdrop {
        Backdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
        Backdrop::Mica => DWMSBT_MAINWINDOW,
        Backdrop::None | Backdrop::Blur => DWMSBT_NONE,
    };
    // Clear legacy accent before changing materials, including when re-styling a live window.
    set_legacy_accent(hwnd, 0);
    let modern = set_dwm_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE as u32, material);
    let margin = if modern && material != DWMSBT_NONE {
        -1
    } else {
        0
    };
    let frame = MARGINS {
        cxLeftWidth: margin,
        cxRightWidth: margin,
        cyTopHeight: margin,
        cyBottomHeight: margin,
    };
    let extended = unsafe { DwmExtendFrameIntoClientArea(hwnd, &frame) } >= 0;
    if modern && extended && backdrop != Backdrop::Blur {
        return;
    }
    match backdrop {
        // ACCENT_ENABLE_ACRYLICBLURBEHIND, then ACCENT_ENABLE_BLURBEHIND.
        Backdrop::Acrylic | Backdrop::Mica if set_legacy_accent(hwnd, 4) => {}
        Backdrop::Acrylic | Backdrop::Mica | Backdrop::Blur => {
            set_legacy_accent(hwnd, 3);
        }
        Backdrop::None => {}
    }
}

// Windows 10 has no documented system-backdrop API. Resolve accent policy at runtime so
// a missing export leaves the Slint tint usable. The gradient is a dark ABGR tint.
fn set_legacy_accent(hwnd: HWND, state: i32) -> bool {
    #[repr(C)]
    struct AccentPolicy {
        state: i32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }

    #[repr(C)]
    struct CompositionAttributeData {
        attribute: i32,
        data: *mut c_void,
        size: usize,
    }

    unsafe {
        let user32 = GetModuleHandleW(windows_sys::w!("user32.dll"));
        if user32.is_null() {
            return false;
        }
        let Some(set_attribute) =
            GetProcAddress(user32, c"SetWindowCompositionAttribute".as_ptr().cast())
        else {
            return false;
        };
        let set_attribute: unsafe extern "system" fn(HWND, *mut CompositionAttributeData) -> i32 =
            mem::transmute(set_attribute);
        let mut policy = AccentPolicy {
            state,
            flags: 0,
            gradient: 0xcc181412,
            animation: 0,
        };
        let mut data = CompositionAttributeData {
            attribute: 19, // WCA_ACCENT_POLICY
            data: (&raw mut policy).cast(),
            size: mem::size_of_val(&policy),
        };
        set_attribute(hwnd, &mut data) != 0
    }
}

pub(crate) fn foreground_app() -> Option<SourceApp> {
    super::app_source::foreground_source()?.resolve()
}

pub(crate) fn double_click_time() -> std::time::Duration {
    let ms = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
    std::time::Duration::from_millis(if ms == 0 { 500 } else { u64::from(ms) })
}

/// Read `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
/// Returns `true` when Windows apps use light mode (`1`), `false` for dark (`0`) or on error.
pub(crate) fn system_prefers_light() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value: u32 = 0;
    let mut size: u32 = mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows_sys::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows_sys::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &raw mut size,
        )
    };
    status == 0 && value != 0
}
