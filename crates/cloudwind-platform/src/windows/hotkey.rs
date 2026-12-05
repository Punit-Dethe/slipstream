use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
    rc::Rc,
};

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WM_HOTKEY},
    },
};

use super::last_error;
use crate::{HotkeySpec, PlatformError, Result};

const HOTKEY_ID: i32 = 1;
type Callback = Rc<dyn Fn() + Send>;

pub(crate) struct HotkeyGuardInner {
    hwnd: HWND,
    // The subclass borrows this allocation until the guard removes it.
    _callback: Box<Callback>,
}

impl Drop for HotkeyGuardInner {
    fn drop(&mut self) {
        unsafe {
            UnregisterHotKey(self.hwnd, HOTKEY_ID);
            RemoveWindowSubclass(self.hwnd, Some(dispatch), 0);
            DestroyWindow(self.hwnd);
        }
    }
}

/// Register on the existing Win32 UI thread. The message-only HWND receives WM_HOTKEY
/// via that thread's normal message pump. Callers must pump messages and drop the guard
/// on this same thread. The callback runs inside dispatch and should queue UI work.
pub(crate) fn register_global_hotkey(
    spec: &HotkeySpec,
    callback: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    let key = virtual_key(spec).ok_or_else(|| {
        PlatformError::InvalidArgument(format!("unsupported Win32 hotkey {spec}"))
    })?;
    let modifiers = spec.modifiers;
    let mut flags = MOD_NOREPEAT;
    for (enabled, flag) in [
        (modifiers.ctrl, MOD_CONTROL),
        (modifiers.shift, MOD_SHIFT),
        (modifiers.alt, MOD_ALT),
        (modifiers.win, MOD_WIN),
    ] {
        if enabled {
            flags |= flag;
        }
    }
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        );
        if hwnd.is_null() {
            return Err(last_error("CreateWindowExW (hotkey)"));
        }
        let guard = HotkeyGuardInner {
            hwnd,
            _callback: Box::new(Rc::from(callback)),
        };
        if SetWindowSubclass(
            hwnd,
            Some(dispatch),
            0,
            (&raw const *guard._callback) as usize,
        ) == 0
        {
            return Err(last_error("SetWindowSubclass (hotkey)"));
        }
        if RegisterHotKey(hwnd, HOTKEY_ID, flags, key.into()) == 0 {
            return Err(last_error("RegisterHotKey"));
        }
        Ok(guard)
    }
}

unsafe extern "system" fn dispatch(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_HOTKEY && wparam == HOTKEY_ID as usize {
        crate::input_trace::mark("hotkey", hwnd as usize);
        // The callback itself may drop the registration. Hold a reference while invoking it.
        let callback = unsafe { (&*(data as *const Callback)).clone() };
        if catch_unwind(AssertUnwindSafe(|| callback())).is_err() {
            eprintln!("Cloudwind hotkey callback panicked");
        }
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn virtual_key(spec: &HotkeySpec) -> Option<u16> {
    Some(match spec.key.as_str() {
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => s.as_bytes()[0].into(),
        s if spec.is_function_key() => VK_F1 + s[1..].parse::<u16>().ok()? - 1,
        "Space" => VK_SPACE,
        "Tab" => VK_TAB,
        "Enter" => VK_RETURN,
        "Esc" => VK_ESCAPE,
        "Backspace" => VK_BACK,
        "Delete" => VK_DELETE,
        "Insert" => VK_INSERT,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PRIOR,
        "PageDown" => VK_NEXT,
        "Up" => VK_UP,
        "Down" => VK_DOWN,
        "Left" => VK_LEFT,
        "Right" => VK_RIGHT,
        // These are the Windows OEM keys. Their printed characters depend on the layout.
        "Backquote" => VK_OEM_3,
        "Minus" => VK_OEM_MINUS,
        "Equal" => VK_OEM_PLUS,
        "Comma" => VK_OEM_COMMA,
        "Period" => VK_OEM_PERIOD,
        "Slash" => VK_OEM_2,
        "Semicolon" => VK_OEM_1,
        "Quote" => VK_OEM_7,
        "BracketLeft" => VK_OEM_4,
        "BracketRight" => VK_OEM_6,
        "Backslash" => VK_OEM_5,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_hotkey;

    #[test]
    fn maps_canonical_keys_to_win32() {
        for (spec, key) in [
            ("Ctrl+Shift+V", b'V'.into()),
            ("Ctrl+0", b'0'.into()),
            ("F1", VK_F1),
            ("F24", VK_F24),
            ("Alt+PgDn", VK_NEXT),
            ("Ctrl+Backquote", VK_OEM_3),
        ] {
            assert_eq!(
                virtual_key(&parse_hotkey(spec).unwrap()),
                Some(key),
                "{spec}"
            );
        }
    }
}
