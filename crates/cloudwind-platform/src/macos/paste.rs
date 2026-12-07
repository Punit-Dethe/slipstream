use std::ffi::c_void;

use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPostToPid(pid: i32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
}

/// Read-only check for macOS Accessibility permission (required for automatic paste-back).
/// Never displays a system prompt.
pub fn accessibility_granted() -> bool {
    unsafe { CGPreflightPostEventAccess() }
}

pub fn restore_previous_app(pid: i32) {
    if super::frontmost_pid() == Some(std::process::id() as i32) {
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            app.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    }
}

/// Paste only into the original app if it still owns the foreground.
pub fn paste_into_previous_app(pid: i32) -> bool {
    if super::frontmost_pid() != Some(pid) || !unsafe { CGPreflightPostEventAccess() } {
        return false;
    }
    // Create both events before posting either, so failure cannot leave a key down.
    unsafe {
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), 9, true);
        let up = CGEventCreateKeyboardEvent(std::ptr::null(), 9, false);
        let ready = !down.is_null() && !up.is_null();
        for event in [down, up].into_iter().filter(|e| !e.is_null()) {
            if ready {
                CGEventSetFlags(event, 1 << 20);
                CGEventPostToPid(pid, event);
            }
            CFRelease(event);
        }
        ready
    }
}
