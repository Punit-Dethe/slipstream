//! macOS side of [`crate::selection`]: ⌘C / ⌘V via `CGEventPostToPid`, pasteboard change count,
//! and `screencapture`.

use std::{ffi::c_void, path::Path};

use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSRunningApplication, NSWorkspace,
};

use crate::{
    selection::ForegroundWindow,
    ClipboardSnapshot, Modifiers, PlatformError, Result,
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPostToPid(pid: i32, event: *mut c_void);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
}

const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_OPTION: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;

pub(crate) fn foreground() -> Option<ForegroundWindow> {
    objc2::rc::autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let pid = app.processIdentifier();
        let name = app
            .localizedName()
            .map(|name| name.to_string())
            .unwrap_or_default();
        Some(ForegroundWindow {
            id: pid as isize,
            pid: pid as u32,
            name,
            // ⌘C in Terminal / iTerm copies; it never sends SIGINT.
            terminal: false,
            input_blocked: !unsafe { CGPreflightPostEventAccess() },
        })
    })
}

pub(crate) fn foreground_id() -> Option<isize> {
    super::frontmost_pid().map(|pid| pid as isize)
}

pub(crate) fn held_modifiers() -> Modifiers {
    // kCGEventSourceStateCombinedSessionState
    let flags = unsafe { CGEventSourceFlagsState(0) };
    Modifiers {
        ctrl: flags & FLAG_CONTROL != 0,
        shift: flags & FLAG_SHIFT != 0,
        alt: flags & FLAG_OPTION != 0,
        win: flags & FLAG_COMMAND != 0,
    }
}

fn post_keys(pid: Option<i32>, keys: &[(u16, bool, u64)]) -> bool {
    unsafe {
        let events: Vec<_> = keys
            .iter()
            .map(|&(key, down, flags)| {
                let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
                if !event.is_null() {
                    CGEventSetFlags(event, flags);
                }
                event
            })
            .collect();
        // Create every event before posting any, so a failure cannot leave a key down.
        let ready = events.iter().all(|event| !event.is_null());
        for event in events.into_iter().filter(|event| !event.is_null()) {
            if ready {
                match pid {
                    Some(pid) => CGEventPostToPid(pid, event),
                    None => CGEventPost(0, event), // kCGHIDEventTap
                }
            }
            CFRelease(event);
        }
        ready
    }
}

pub(crate) fn release_modifiers(held: Modifiers) {
    let mut keys = Vec::new();
    // Left and right key codes: Control 59/62, Shift 56/60, Option 58/61, Command 55/54.
    for (on, codes) in [
        (held.ctrl, [59, 62]),
        (held.shift, [56, 60]),
        (held.alt, [58, 61]),
        (held.win, [55, 54]),
    ] {
        if on {
            keys.extend(codes.map(|code| (code, false, 0)));
        }
    }
    if !keys.is_empty() {
        post_keys(None, &keys);
    }
}

fn command_chord(key: u16) -> Result<()> {
    if !unsafe { CGPreflightPostEventAccess() } {
        return Err(PlatformError::Unsupported("synthetic input without Accessibility"));
    }
    let pid = super::frontmost_pid().ok_or(PlatformError::Unsupported("no frontmost app"))?;
    if post_keys(Some(pid), &[(key, true, FLAG_COMMAND), (key, false, FLAG_COMMAND)]) {
        Ok(())
    } else {
        Err(PlatformError::Os {
            op: "CGEventCreateKeyboardEvent",
            code: 0,
        })
    }
}

pub(crate) fn send_copy() -> Result<()> {
    command_chord(8) // kVK_ANSI_C
}

pub(crate) fn send_paste() -> Result<()> {
    command_chord(9) // kVK_ANSI_V
}

pub(crate) fn clipboard_sequence() -> u64 {
    NSPasteboard::generalPasteboard().changeCount() as u64
}

pub(crate) fn read_clipboard_now() -> Option<ClipboardSnapshot> {
    super::read_clipboard(NSPasteboard::generalPasteboard().changeCount())
}

pub(crate) fn activate_window(id: isize) -> bool {
    let pid = id as i32;
    if super::frontmost_pid() == Some(pid) {
        return true;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    for _ in 0..10 {
        if super::frontmost_pid() == Some(pid) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}

pub(crate) fn screen_capture_permitted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// `screencapture -i -x <path>`: the system region / window picker, no shutter sound. Esc exits
/// without writing the file.
pub(crate) fn capture_screen_region(path: &Path) -> Result<bool> {
    let _ = std::fs::remove_file(path);
    let status = std::process::Command::new("/usr/sbin/screencapture")
        .arg("-i")
        .arg("-x")
        .arg(path)
        .status()?;
    let written = std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0);
    if !status.success() && !written {
        return Ok(false);
    }
    Ok(written)
}
