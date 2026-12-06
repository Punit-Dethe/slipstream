use std::{ffi::c_void, ptr::NonNull};

use objc2::MainThreadMarker;

use crate::{HotkeySpec, PlatformError, Result};

type EventRef = *mut c_void;
type HandlerRef = NonNull<c_void>;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct HotkeyId {
    signature: u32,
    id: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventRef;
    fn RegisterEventHotKey(
        key: u32,
        modifiers: u32,
        id: HotkeyId,
        target: EventRef,
        options: u32,
        out: *mut EventRef,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: HandlerRef) -> i32;
    fn InstallEventHandler(
        target: EventRef,
        callback: unsafe extern "C" fn(EventRef, EventRef, EventRef) -> i32,
        count: u32,
        events: *const EventTypeSpec,
        data: EventRef,
        out: *mut EventRef,
    ) -> i32;
    fn RemoveEventHandler(handler: HandlerRef) -> i32;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        kind: u32,
        actual_kind: *mut u32,
        size: usize,
        actual_size: *mut usize,
        data: EventRef,
    ) -> i32;
}

struct Callback {
    id: HotkeyId,
    call: Box<dyn Fn() + Send>,
}

pub(crate) struct HotkeyGuardInner {
    key: HandlerRef,
    handler: HandlerRef,
    _callback: Box<Callback>,
    _main: MainThreadMarker,
}

impl Drop for HotkeyGuardInner {
    fn drop(&mut self) {
        unsafe {
            UnregisterEventHotKey(self.key);
            RemoveEventHandler(self.handler);
        }
    }
}

unsafe extern "C" fn handle(_: EventRef, event: EventRef, data: EventRef) -> i32 {
    let callback = unsafe { &*data.cast::<Callback>() };
    let mut id = HotkeyId::default();
    let status = unsafe {
        GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            std::ptr::null_mut(),
            std::mem::size_of::<HotkeyId>(),
            std::ptr::null_mut(),
            (&mut id as *mut HotkeyId).cast(),
        )
    };
    if status != 0 || id != callback.id {
        return -9874; // eventNotHandledErr
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (callback.call)()));
    0
}

pub(crate) fn register_global_hotkey(
    spec: &HotkeySpec,
    call: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    let main = MainThreadMarker::new()
        .ok_or(PlatformError::Unsupported("Carbon hotkey off main thread"))?;
    let key = key_code(&spec.key).ok_or_else(|| {
        PlatformError::InvalidArgument(format!("no macOS virtual key for {}", spec.key))
    })?;
    let m = spec.modifiers;
    let modifiers = u32::from(m.win) << 8
        | u32::from(m.shift) << 9
        | u32::from(m.alt) << 11
        | u32::from(m.ctrl) << 12;
    let id = HotkeyId {
        signature: u32::from_be_bytes(*b"slip"),
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
    };
    let mut callback = Box::new(Callback { id, call });
    let mut handler = std::ptr::null_mut();
    let mut hotkey = std::ptr::null_mut();
    let event = EventTypeSpec {
        class: u32::from_be_bytes(*b"keyb"),
        kind: 6,
    };
    unsafe {
        let target = GetApplicationEventTarget();
        let status = InstallEventHandler(
            target,
            handle,
            1,
            &event,
            (&mut *callback as *mut Callback).cast(),
            &mut handler,
        );
        if status != 0 {
            return Err(PlatformError::Os {
                op: "InstallEventHandler",
                code: status.into(),
            });
        }
        let handler = NonNull::new(handler).expect("Carbon installed a handler");
        let status = RegisterEventHotKey(key, modifiers, id, target, 0, &mut hotkey);
        if status != 0 {
            RemoveEventHandler(handler);
            return Err(PlatformError::Os {
                op: "RegisterEventHotKey",
                code: status.into(),
            });
        }
        Ok(HotkeyGuardInner {
            key: NonNull::new(hotkey).expect("Carbon registered a hotkey"),
            handler,
            _callback: callback,
            _main: main,
        })
    }
}

fn key_code(key: &str) -> Option<u32> {
    const ANSI: &[&str] = &[
        "A",
        "S",
        "D",
        "F",
        "H",
        "G",
        "Z",
        "X",
        "C",
        "V",
        "",
        "B",
        "Q",
        "W",
        "E",
        "R",
        "Y",
        "T",
        "1",
        "2",
        "3",
        "4",
        "6",
        "5",
        "Equal",
        "9",
        "7",
        "Minus",
        "8",
        "0",
        "BracketRight",
        "O",
        "U",
        "BracketLeft",
        "I",
        "P",
        "Enter",
        "L",
        "J",
        "Quote",
        "K",
        "Semicolon",
        "Backslash",
        "Comma",
        "Slash",
        "N",
        "M",
        "Period",
        "Tab",
        "Space",
        "Backquote",
        "Backspace",
        "",
        "Esc",
    ];
    if let Some(code) = ANSI.iter().position(|&candidate| candidate == key) {
        return Some(code as u32);
    }
    Some(match key {
        "F1" => 122,
        "F2" => 120,
        "F3" => 99,
        "F4" => 118,
        "F5" => 96,
        "F6" => 97,
        "F7" => 98,
        "F8" => 100,
        "F9" => 101,
        "F10" => 109,
        "F11" => 103,
        "F12" => 111,
        "F13" => 105,
        "F14" => 107,
        "F15" => 113,
        "F16" => 106,
        "F17" => 64,
        "F18" => 79,
        "F19" => 80,
        "F20" => 90,
        "Insert" => 114,
        "Home" => 115,
        "PageUp" => 116,
        "Delete" => 117,
        "End" => 119,
        "PageDown" => 121,
        "Left" => 123,
        "Right" => 124,
        "Down" => 125,
        "Up" => 126,
        _ => return None,
    })
}
