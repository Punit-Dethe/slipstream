//! Temporary Windows Paste Stack observer (`WH_KEYBOARD_LL` + `EVENT_SYSTEM_FOREGROUND`).
//!
//! **Memory-first discipline:** This hook and its 64 KiB thread are ONLY created when the user
//! explicitly arms a Paste Stack, and are immediately torn down (`UnhookWindowsHookEx`,
//! `UnhookWinEvent`, `WM_QUIT`, thread join) the instant the stack empties, disarms, or the user
//! switches apps. Zero hooks and zero threads exist at idle.

use std::{
    sync::{
        mpsc,
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use windows::Win32::{
    Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_V},
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, PostThreadMessageW,
            SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND,
            HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYUP,
        },
    },
};

use crate::{PasteWatchEvent, PlatformError, Result};

struct ActiveWatch {
    /// `None` watches every window (collect mode).
    target_hwnd: Option<usize>,
    on_event: Arc<dyn Fn(PasteWatchEvent) + Send + Sync>,
}

static ACTIVE: Mutex<Option<ActiveWatch>> = Mutex::new(None);

/// Stable target identifier for the current foreground window (`hwnd:<addr>`).
pub(crate) fn current_foreground_target_id() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    let raw = hwnd.0 as usize;
    (raw != 0).then(|| format!("hwnd:{raw}"))
}

fn parse_target_hwnd(target_id: &str) -> Option<usize> {
    target_id.strip_prefix("hwnd:")?.parse::<usize>().ok()
}

pub(crate) struct PasteWatchGuardInner {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl Drop for PasteWatchGuardInner {
    fn drop(&mut self) {
        if let Ok(mut slot) = ACTIVE.lock() {
            *slot = None;
        }
        if self.thread_id != 0 {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn watch_paste_advance(
    target_id: String,
    on_event: Arc<dyn Fn(PasteWatchEvent) + Send + Sync>,
) -> Result<PasteWatchGuardInner> {
    let any_app = target_id == crate::PASTE_WATCH_ANY_APP;
    let target_hwnd = if any_app {
        None
    } else {
        Some(parse_target_hwnd(&target_id).ok_or_else(|| {
            PlatformError::InvalidArgument(format!("invalid Windows target id: {target_id}"))
        })?)
    };
    {
        let mut slot = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(ActiveWatch {
            target_hwnd,
            on_event,
        });
    }

    let (ready_tx, ready_rx) = mpsc::channel::<std::result::Result<u32, PlatformError>>();
    let join = thread::Builder::new()
        .name("paste-stack-hook".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            let kbd_hook = unsafe {
                SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(ll_keyboard_proc),
                    Some(HINSTANCE::default()),
                    0,
                )
            };
            let kbd_hook = match kbd_hook {
                Ok(h) => h,
                Err(e) => {
                    if let Ok(mut slot) = ACTIVE.lock() {
                        *slot = None;
                    }
                    let _ = ready_tx.send(Err(PlatformError::Os {
                        op: "SetWindowsHookExW",
                        code: e.code().0 as i64,
                    }));
                    return;
                }
            };
            // Collect mode follows the user across apps: no foreground hook at all.
            let fg_hook = if any_app {
                HWINEVENTHOOK::default()
            } else {
                unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        Some(HMODULE::default()),
                        Some(win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                }
            };

            let _ = ready_tx.send(Ok(tid));

            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            if !fg_hook.is_invalid() {
                let _ = unsafe { UnhookWinEvent(fg_hook) };
            }
            if !kbd_hook.is_invalid() {
                let _ = unsafe { UnhookWindowsHookEx(kbd_hook) };
            }
        })?;

    match ready_rx.recv() {
        Ok(Ok(thread_id)) => Ok(PasteWatchGuardInner {
            thread_id,
            join: Some(join),
        }),
        Ok(Err(err)) => {
            let _ = join.join();
            Err(err)
        }
        Err(_) => {
            let _ = join.join();
            Err(PlatformError::Os {
                op: "paste-stack-hook",
                code: -1,
            })
        }
    }
}

fn emit(event: PasteWatchEvent) {
    let cb = ACTIVE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|a| Arc::clone(&a.on_event)));
    if let Some(cb) = cb {
        cb(event);
    }
}

unsafe extern "system" fn ll_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = (info.flags.0 & LLKHF_INJECTED.0) != 0;
        if !injected {
            let msg = wparam.0 as u32;
            let vk = info.vkCode as u16;
            // `None`: no watch; `Some(None)`: every app (collect mode). Read only for the two
            // keys that matter, never per keystroke.
            let target = || {
                ACTIVE
                    .lock()
                    .ok()
                    .and_then(|slot| slot.as_ref().map(|a| a.target_hwnd))
            };
            if msg == WM_KEYDOWN && vk == VK_ESCAPE.0 {
                // Esc is ordinary typing in collect mode; only a targeted stack cancels.
                if matches!(target(), Some(Some(_))) {
                    emit(PasteWatchEvent::Cancelled);
                }
            } else if (msg == WM_KEYUP || msg == WM_SYSKEYUP) && vk == VK_V.0 {
                let ctrl_down = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } < 0;
                let alt_down = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } < 0;
                if ctrl_down && !alt_down {
                    let fg = unsafe { GetForegroundWindow() }.0 as usize;
                    match target() {
                        Some(None) => emit(PasteWatchEvent::PasteTriggered),
                        Some(Some(target_hwnd)) if fg == target_hwnd => {
                            emit(PasteWatchEvent::PasteTriggered);
                        }
                        Some(Some(_)) => {
                            emit(PasteWatchEvent::ForegroundChanged(format!("hwnd:{fg}")));
                        }
                        None => {}
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND {
        return;
    }
    let fg = hwnd.0 as usize;
    if fg == 0 {
        return;
    }
    let target = ACTIVE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|a| a.target_hwnd));
    if let Some(target_hwnd) = target {
        if fg != target_hwnd {
            emit(PasteWatchEvent::ForegroundChanged(format!("hwnd:{fg}")));
        }
    }
}
