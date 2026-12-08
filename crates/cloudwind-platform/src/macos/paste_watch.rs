//! Temporary macOS Paste Stack observer (listen-only `CGEventTap`, active ONLY while armed
//! and Accessibility permission is granted).
//!
//! Dropping [`PasteWatchGuardInner`] immediately disables/releases the event tap, stops its
//! private `CFRunLoop`, and joins the thread (0 B / 0 hooks at idle).

use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicBool, AtomicPtr, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use crate::{PasteWatchEvent, PlatformError, Result};

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
const K_CG_EVENT_KEY_UP: u32 = 11;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 1 << 20;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 1 << 19;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 1 << 18;
const K_VK_ANSI_V: i64 = 9;
const K_VK_ESCAPE: i64 = 53;

type CGEventTapCallBack = unsafe extern "C" fn(
    proxy: *mut c_void,
    event_type: u32,
    event: *mut c_void,
    user_info: *mut c_void,
) -> *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
    fn CGEventGetFlags(event: *mut c_void) -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: *mut c_void,
        order: isize,
    ) -> *mut c_void;
    fn CFMachPortInvalidate(port: *mut c_void);
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRemoveSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: bool) -> i32;
    fn CFRunLoopStop(rl: *mut c_void);
    fn CFRelease(cf: *const c_void);
}

struct TapContext {
    /// `0` watches every app (collect mode).
    target_pid: i32,
    on_event: Arc<dyn Fn(PasteWatchEvent) + Send + Sync>,
}

pub(crate) fn current_foreground_target_id() -> Option<String> {
    super::frontmost_pid().map(|pid| format!("pid:{pid}"))
}

pub(crate) struct PasteWatchGuardInner {
    stop: Arc<AtomicBool>,
    run_loop: Arc<AtomicPtr<c_void>>,
    join: Option<JoinHandle<()>>,
}

impl Drop for PasteWatchGuardInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let rl = self.run_loop.load(Ordering::Acquire);
        if !rl.is_null() {
            unsafe { CFRunLoopStop(rl) };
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
    if !super::paste::accessibility_granted() {
        return Err(PlatformError::Unsupported(
            "Accessibility permission is required for Paste Stack auto-advance",
        ));
    }
    let target_pid = if target_id == crate::PASTE_WATCH_ANY_APP {
        0
    } else {
        target_id
            .strip_prefix("pid:")
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|pid| *pid != 0)
            .ok_or_else(|| {
                PlatformError::InvalidArgument(format!("invalid macOS target id: {target_id}"))
            })?
    };

    let stop = Arc::new(AtomicBool::new(false));
    let run_loop = Arc::new(AtomicPtr::new(std::ptr::null_mut()));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

    let stop_bg = Arc::clone(&stop);
    let rl_bg = Arc::clone(&run_loop);
    let on_event_bg = Arc::clone(&on_event);
    let join = thread::Builder::new()
        .name("paste-stack-tap".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let ctx = Box::new(TapContext {
                target_pid,
                on_event: Arc::clone(&on_event_bg),
            });
            let ctx_ptr = Box::into_raw(ctx) as *mut c_void;
            let mask = (1u64 << K_CG_EVENT_KEY_DOWN) | (1u64 << K_CG_EVENT_KEY_UP);
            let tap = unsafe {
                CGEventTapCreate(
                    K_CG_HID_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                    mask,
                    event_tap_callback,
                    ctx_ptr,
                )
            };
            if tap.is_null() {
                unsafe { drop(Box::from_raw(ctx_ptr as *mut TapContext)) };
                let _ = ready_tx.send(Err(PlatformError::Unsupported(
                    "CGEventTapCreate failed (check Accessibility permission)",
                )));
                return;
            }
            let source = unsafe { CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0) };
            if source.is_null() {
                unsafe {
                    CFMachPortInvalidate(tap);
                    CFRelease(tap);
                    drop(Box::from_raw(ctx_ptr as *mut TapContext));
                }
                let _ = ready_tx.send(Err(PlatformError::Os {
                    op: "CFMachPortCreateRunLoopSource",
                    code: -1,
                }));
                return;
            }
            let rl = unsafe { CFRunLoopGetCurrent() };
            rl_bg.store(rl, Ordering::Release);
            unsafe {
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
            }
            let _ = ready_tx.send(Ok(()));

            while !stop_bg.load(Ordering::Acquire) {
                unsafe { CFRunLoopRunInMode(kCFRunLoopCommonModes, 0.2, false) };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                // Collect mode follows the user across apps: no foreground polling.
                if target_pid == 0 {
                    continue;
                }
                if let Some(pid) = super::frontmost_pid() {
                    if pid != target_pid {
                        on_event_bg(PasteWatchEvent::ForegroundChanged(format!("pid:{pid}")));
                        break;
                    }
                }
            }

            rl_bg.store(std::ptr::null_mut(), Ordering::Release);
            unsafe {
                CGEventTapEnable(tap, false);
                CFRunLoopRemoveSource(rl, source, kCFRunLoopCommonModes);
                CFMachPortInvalidate(tap);
                CFRelease(source);
                CFRelease(tap);
                drop(Box::from_raw(ctx_ptr as *mut TapContext));
            }
        })?;

    match ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => Ok(PasteWatchGuardInner {
            stop,
            run_loop,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            let _ = join.join();
            Err(PlatformError::Os {
                op: "paste-stack-tap",
                code: -1,
            })
        }
    }
}

unsafe extern "C" fn event_tap_callback(
    _proxy: *mut c_void,
    event_type: u32,
    event: *mut c_void,
    user_info: *mut c_void,
) -> *mut c_void {
    if !event.is_null() && !user_info.is_null() {
        let ctx = unsafe { &*(user_info as *const TapContext) };
        let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
        if event_type == K_CG_EVENT_KEY_DOWN && keycode == K_VK_ESCAPE {
            // Esc is ordinary typing in collect mode; only a targeted stack cancels.
            if ctx.target_pid != 0 {
                (ctx.on_event)(PasteWatchEvent::Cancelled);
            }
        } else if event_type == K_CG_EVENT_KEY_UP && keycode == K_VK_ANSI_V {
            let flags = unsafe { CGEventGetFlags(event) };
            let cmd = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0;
            let alt = (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0;
            let ctrl = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0;
            if cmd && !alt && !ctrl && ctx.target_pid == 0 {
                (ctx.on_event)(PasteWatchEvent::PasteTriggered);
            } else if cmd && !alt && !ctrl {
                match super::frontmost_pid() {
                    Some(pid) if pid == ctx.target_pid => {
                        (ctx.on_event)(PasteWatchEvent::PasteTriggered);
                    }
                    Some(pid) => {
                        (ctx.on_event)(PasteWatchEvent::ForegroundChanged(format!("pid:{pid}")));
                    }
                    None => {}
                }
            }
        }
    }
    event
}
