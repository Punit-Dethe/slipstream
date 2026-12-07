//! Carbon global hotkeys. Every hotkey shares one application event handler (installed with the
//! first registration, removed with the last), so N shortcuts cost one handler and no thread.

use std::{cell::RefCell, ffi::c_void, marker::PhantomData, ptr::NonNull, rc::Rc};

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

const SIGNATURE: u32 = u32::from_be_bytes(*b"slip");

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

#[derive(Default)]
struct Registry {
    handler: Option<HandlerRef>,
    next_id: u32,
    hotkeys: Vec<(u32, Rc<dyn Fn()>)>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

impl Registry {
    fn ensure_handler(&mut self) -> Result<()> {
        if self.handler.is_some() {
            return Ok(());
        }
        let event = EventTypeSpec {
            class: u32::from_be_bytes(*b"keyb"),
            kind: 6, // kEventHotKeyPressed
        };
        let mut handler = std::ptr::null_mut();
        let status = unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                handle,
                1,
                &event,
                std::ptr::null_mut(),
                &mut handler,
            )
        };
        if status != 0 {
            return Err(PlatformError::Os {
                op: "InstallEventHandler",
                code: status.into(),
            });
        }
        self.handler = NonNull::new(handler);
        Ok(())
    }

    fn release_if_idle(&mut self) {
        if self.hotkeys.is_empty() {
            if let Some(handler) = self.handler.take() {
                unsafe { RemoveEventHandler(handler) };
            }
        }
    }
}

pub(crate) struct HotkeyGuardInner {
    id: u32,
    key: HandlerRef,
    _main: PhantomData<MainThreadMarker>,
}

impl Drop for HotkeyGuardInner {
    fn drop(&mut self) {
        unsafe { UnregisterEventHotKey(self.key) };
        // Drop the callback after the borrow ends: it may own other guards.
        let _removed = REGISTRY.with_borrow_mut(|registry| {
            let index = registry.hotkeys.iter().position(|(id, _)| *id == self.id);
            let removed = index.map(|index| registry.hotkeys.swap_remove(index));
            registry.release_if_idle();
            removed
        });
    }
}

unsafe extern "C" fn handle(_: EventRef, event: EventRef, _: EventRef) -> i32 {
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
    if status != 0 || id.signature != SIGNATURE {
        return -9874; // eventNotHandledErr
    }
    let callback = REGISTRY.with_borrow(|registry| {
        registry
            .hotkeys
            .iter()
            .find(|(candidate, _)| *candidate == id.id)
            .map(|(_, call)| call.clone())
    });
    let Some(callback) = callback else {
        return -9874;
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()));
    0
}

pub(crate) fn register_global_hotkey(
    spec: &HotkeySpec,
    call: Box<dyn Fn() + Send>,
) -> Result<HotkeyGuardInner> {
    MainThreadMarker::new().ok_or(PlatformError::Unsupported("Carbon hotkey off main thread"))?;
    let key = key_code(&spec.key).ok_or_else(|| {
        PlatformError::InvalidArgument(format!("no macOS virtual key for {}", spec.key))
    })?;
    let m = spec.modifiers;
    let modifiers = u32::from(m.win) << 8
        | u32::from(m.shift) << 9
        | u32::from(m.alt) << 11
        | u32::from(m.ctrl) << 12;
    REGISTRY.with_borrow_mut(|registry| {
        registry.ensure_handler()?;
        registry.next_id = registry.next_id.wrapping_add(1).max(1);
        let id = registry.next_id;
        let mut hotkey = std::ptr::null_mut();
        let status = unsafe {
            RegisterEventHotKey(
                key,
                modifiers,
                HotkeyId {
                    signature: SIGNATURE,
                    id,
                },
                GetApplicationEventTarget(),
                0,
                &mut hotkey,
            )
        };
        let Some(hotkey) = NonNull::new(hotkey).filter(|_| status == 0) else {
            registry.release_if_idle();
            return Err(PlatformError::Os {
                op: "RegisterEventHotKey",
                code: status.into(),
            });
        };
        let call: Rc<dyn Fn()> = Rc::from(call as Box<dyn Fn()>);
        registry.hotkeys.push((id, call));
        Ok(HotkeyGuardInner {
            id,
            key: hotkey,
            _main: PhantomData,
        })
    })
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
