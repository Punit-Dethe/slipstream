//! Global hotkeys multiplexed onto one message-only window per UI thread.
//!
//! Every [`register_global_hotkey`] on a thread shares a single `HWND_MESSAGE` window: hotkey IDs
//! `1..` dispatch to their callbacks from one subclass procedure. The same window also carries
//! the one-shot clipboard arm used by the screenshot shortcut ([`arm_clipboard`]), so N shortcuts
//! cost no extra window, thread or wakeup. The window exists only while something is registered.

use std::{
    cell::RefCell,
    marker::PhantomData,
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

const WM_CLIPBOARDUPDATE: u32 = 0x031D;

type Callback = Rc<dyn Fn()>;

#[derive(Default)]
struct Mux {
    hwnd: Option<HWND>,
    next_id: i32,
    hotkeys: Vec<(i32, Callback)>,
    clipboard: Option<Callback>,
}

impl Mux {
    fn window(&mut self) -> Result<HWND> {
        if let Some(hwnd) = self.hwnd {
            return Ok(hwnd);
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
            if SetWindowSubclass(hwnd, Some(dispatch), 0, 0) == 0 {
                let error = last_error("SetWindowSubclass (hotkey)");
                DestroyWindow(hwnd);
                return Err(error);
            }
            self.hwnd = Some(hwnd);
            Ok(hwnd)
        }
    }

    /// Destroy the window once nothing uses it any more.
    fn release_if_idle(&mut self) {
        if !self.hotkeys.is_empty() || self.clipboard.is_some() {
            return;
        }
        if let Some(hwnd) = self.hwnd.take() {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(dispatch), 0);
                DestroyWindow(hwnd);
            }
        }
    }
}

thread_local! {
    static MUX: RefCell<Mux> = RefCell::new(Mux { next_id: 1, ..Mux::default() });
}

/// Number of live message-only windows this thread uses for hotkeys (0 or 1).
pub(crate) fn mux_window_count() -> usize {
    MUX.with_borrow(|mux| usize::from(mux.hwnd.is_some()))
}

pub(crate) struct HotkeyGuardInner {
    id: i32,
    // Registered on, and must be dropped on, the owning UI thread.
    _thread: PhantomData<*const ()>,
}

impl Drop for HotkeyGuardInner {
    fn drop(&mut self) {
        // Keep the callback alive until after the borrow ends: dropping it may run user code.
        let _removed = MUX.with_borrow_mut(|mux| {
            let index = mux.hotkeys.iter().position(|(id, _)| *id == self.id)?;
            if let Some(hwnd) = mux.hwnd {
                unsafe { UnregisterHotKey(hwnd, self.id) };
            }
            let removed = mux.hotkeys.remove(index);
            mux.release_if_idle();
            Some(removed)
        });
    }
}

/// Register on the existing Win32 UI thread. The shared message-only HWND receives WM_HOTKEY via
/// that thread's normal message pump. Callers must pump messages and drop the guard on this same
/// thread. The callback runs inside dispatch and should queue UI work.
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
    MUX.with_borrow_mut(|mux| {
        let hwnd = mux.window()?;
        let id = mux.next_id;
        // IDs stay below 0xC000 (the application range for RegisterHotKey).
        mux.next_id = if mux.next_id >= 0xBFFF { 1 } else { mux.next_id + 1 };
        if unsafe { RegisterHotKey(hwnd, id, flags, key.into()) } == 0 {
            let error = last_error("RegisterHotKey");
            mux.release_if_idle();
            return Err(error);
        }
        mux.hotkeys.push((id, Rc::from(callback as Box<dyn Fn()>)));
        Ok(HotkeyGuardInner {
            id,
            _thread: PhantomData,
        })
    })
}

/// Keeps the one-shot clipboard listener armed on the shared hotkey window; removes it on drop.
pub(crate) struct ClipboardArmInner {
    _thread: PhantomData<*const ()>,
}

impl Drop for ClipboardArmInner {
    fn drop(&mut self) {
        let _removed = MUX.with_borrow_mut(|mux| {
            let removed = mux.clipboard.take();
            if let Some(hwnd) = mux.hwnd {
                unsafe {
                    let _ = windows::Win32::System::DataExchange::RemoveClipboardFormatListener(
                        windows::Win32::Foundation::HWND(hwnd),
                    );
                }
            }
            mux.release_if_idle();
            removed
        });
    }
}

/// Call `on_update` on every `WM_CLIPBOARDUPDATE` until the guard is dropped, using the thread's
/// shared hotkey window (one arm per thread; a new arm replaces the old callback).
pub(crate) fn arm_clipboard(on_update: Box<dyn Fn()>) -> Result<ClipboardArmInner> {
    MUX.with_borrow_mut(|mux| {
        let hwnd = mux.window()?;
        if mux.clipboard.is_none() {
            let added = unsafe {
                windows::Win32::System::DataExchange::AddClipboardFormatListener(
                    windows::Win32::Foundation::HWND(hwnd),
                )
            };
            if let Err(error) = added {
                mux.release_if_idle();
                return Err(PlatformError::Os {
                    op: "AddClipboardFormatListener",
                    code: error.code().0.into(),
                });
            }
        }
        mux.clipboard = Some(Rc::from(on_update));
        Ok(ClipboardArmInner {
            _thread: PhantomData,
        })
    })
}

unsafe extern "system" fn dispatch(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let callback = match msg {
        WM_HOTKEY => MUX.with_borrow(|mux| {
            mux.hotkeys
                .iter()
                .find(|(id, _)| *id as usize == wparam)
                .map(|(_, callback)| callback.clone())
        }),
        WM_CLIPBOARDUPDATE => MUX.with_borrow(|mux| mux.clipboard.clone()),
        _ => None,
    };
    if let Some(callback) = callback {
        if msg == WM_HOTKEY {
            crate::input_trace::mark("hotkey", hwnd as usize);
        }
        // The callback itself may drop its registration; the clone keeps it alive meanwhile.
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

    /// Several hotkeys share one message-only window, which goes away with the last guard.
    /// Uses unusual F-key chords and only registers/unregisters: no input is sent.
    #[test]
    fn hotkeys_share_one_window() {
        std::thread::spawn(|| {
            assert_eq!(mux_window_count(), 0);
            let specs = ["Ctrl+Shift+Alt+F21", "Ctrl+Shift+Alt+F22", "Ctrl+Shift+Alt+F23"];
            let guards: Vec<_> = specs
                .iter()
                .filter_map(|s| register_global_hotkey(&parse_hotkey(s).unwrap(), Box::new(|| {})).ok())
                .collect();
            if guards.is_empty() {
                // Every chord already taken by another app: nothing to check on this machine.
                return;
            }
            assert_eq!(mux_window_count(), 1);
            let arm = arm_clipboard(Box::new(|| {})).unwrap();
            assert_eq!(mux_window_count(), 1);
            drop(guards);
            assert_eq!(mux_window_count(), 1, "the clipboard arm keeps the window");
            drop(arm);
            assert_eq!(mux_window_count(), 0);
        })
        .join()
        .unwrap();
    }
}
