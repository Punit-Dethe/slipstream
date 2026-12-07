//! Synthetic Ctrl+C / Ctrl+V and the foreground checks around them (capture shortcuts and
//! auto-paste). Nothing here runs at idle: every call is made on demand from a shortcut.

use std::{ffi::OsStr, path::Path, thread, time::Duration};

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    },
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
        VK_RSHIFT, VK_RWIN, VK_SHIFT,
    },
    WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
        SetForegroundWindow,
    },
};

use super::app_source::process_path;
use crate::{selection::ForegroundWindow, Modifiers, PlatformError, Result};

fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000 != 0 }
}

/// Modifier keys physically held right now.
pub(crate) fn held_modifiers() -> Modifiers {
    Modifiers {
        ctrl: key_down(VK_CONTROL),
        shift: key_down(VK_SHIFT),
        alt: key_down(VK_MENU),
        win: key_down(VK_LWIN) || key_down(VK_RWIN),
    }
}

fn keyboard(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != inputs.len() {
        return Err(super::last_error("SendInput"));
    }
    Ok(())
}

/// Synthetic key-ups for the modifiers in `held` (never presses anything).
pub(crate) fn release_modifiers(held: Modifiers) {
    let mut inputs = Vec::new();
    for (on, keys) in [
        (held.ctrl, &[VK_LCONTROL, VK_RCONTROL][..]),
        (held.shift, &[VK_LSHIFT, VK_RSHIFT][..]),
        (held.alt, &[VK_LMENU, VK_RMENU][..]),
        (held.win, &[VK_LWIN, VK_RWIN][..]),
    ] {
        if on {
            inputs.extend(keys.iter().filter(|&&vk| key_down(vk)).map(|&vk| keyboard(vk, true)));
        }
    }
    if !inputs.is_empty() {
        let _ = send(&inputs);
    }
}

/// Ctrl+`key` as one atomic `SendInput` batch, so nothing can interleave a stuck Ctrl.
pub(crate) fn send_ctrl_chord(key: u8) -> Result<()> {
    let key = u16::from(key);
    send(&[
        keyboard(VK_CONTROL, false),
        keyboard(key, false),
        keyboard(key, true),
        keyboard(VK_CONTROL, true),
    ])
}

fn window_class(hwnd: windows_sys::Win32::Foundation::HWND) -> String {
    let mut class = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) }.max(0);
    String::from_utf16_lossy(&class[..len as usize])
}

/// Mandatory integrity RID of a process token (e.g. 0x2000 medium, 0x3000 high).
fn integrity(process: HANDLE) -> Option<u32> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut buf = [0u8; 128];
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok.ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        (count > 0).then(|| *GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

/// The foreground window, or `None` for the desktop / no window.
pub(crate) fn foreground() -> Option<ForegroundWindow> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let class = window_class(hwnd);
    let mut name = String::new();
    // UIPI silently drops SendInput into a process with a higher integrity level (an elevated
    // app). A process we cannot even query is treated the same way.
    let mut input_blocked = true;
    if pid != 0 {
        if let Ok(process) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            if let Some(path) = process_path(process) {
                name = Path::new(&path)
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .unwrap_or_default()
                    .to_owned();
            }
            let own = integrity(unsafe { GetCurrentProcess() });
            let theirs = integrity(process);
            input_blocked = matches!((own, theirs), (Some(own), Some(theirs)) if theirs > own)
                || theirs.is_none();
            let _ = unsafe { CloseHandle(process) };
        }
    }
    let terminal = crate::selection::is_terminal_app(&name)
        || crate::selection::is_terminal_window_class(&class);
    Some(ForegroundWindow {
        id: hwnd as isize,
        pid,
        name,
        terminal,
        input_blocked,
    })
}

/// Bring a previously remembered window back to the foreground (after the shelf hid). The
/// shelf's process currently owns the foreground, so Windows allows the switch.
pub(crate) fn activate_window(id: isize) -> bool {
    let hwnd = id as windows_sys::Win32::Foundation::HWND;
    unsafe {
        if IsWindow(hwnd) == 0 {
            return false;
        }
        if GetForegroundWindow() == hwnd {
            return true;
        }
        SetForegroundWindow(hwnd);
        // The switch is asynchronous for some apps; give it a frame.
        for _ in 0..6 {
            if GetForegroundWindow() == hwnd {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        GetForegroundWindow() == hwnd
    }
}

pub(crate) fn foreground_id() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_null()).then_some(hwnd as isize)
}

pub(crate) fn clipboard_sequence() -> u64 {
    u64::from(unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() })
}

/// Open `ms-screenclip:` (Snip & Sketch / Snipping Tool region capture). It returns at once and
/// reports neither the result nor a cancel: the caller arms a one-shot clipboard listener.
pub(crate) fn launch_screen_clip() -> Result<()> {
    use windows::{core::w, Win32::UI::Shell::ShellExecuteW, Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL};
    let result = unsafe { ShellExecuteW(None, w!("open"), w!("ms-screenclip:"), None, None, SW_SHOWNORMAL) };
    // ShellExecute returns a value greater than 32 on success.
    if result.0 as isize <= 32 {
        return Err(PlatformError::Os {
            op: "ShellExecuteW (ms-screenclip:)",
            code: result.0 as i64,
        });
    }
    Ok(())
}

/// Whether the Windows screen snipping UI owns the foreground (used to notice a cancelled snip).
pub(crate) fn screen_clip_in_foreground() -> bool {
    foreground().is_some_and(|window| crate::selection::is_screen_clip_app(&window.name))
}

